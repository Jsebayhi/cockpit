use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cockpit_core::{
    AcpProfileConfig, AttentionState, ProfileId, SessionId, SessionKind, SpawnState,
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as TokioBufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{watch, Semaphore};
use tokio::task::AbortHandle;

use crate::state::AppState;

pub const MAX_SPAWN_DEPTH: u8 = 1;
pub const MAX_CHILDREN_PER_PARENT: usize = 3;
pub const MAX_CHILDREN_DAEMON_WIDE: usize = 8;
pub const DEFAULT_SPAWN_TTL_SECS: u64 = 1800;
pub const MAX_CAP_LINE_BYTES: usize = 262_144;
pub const CAP_REAPER_INTERVAL_SECS: u64 = 30;
pub const CAP_CLIENT_RETRY_BUDGET_MS: u64 = 3000;
pub const MAX_CAP_CONNECTIONS_PER_SESSION: usize = 16;
pub const CAP_IO_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_EXITED_CHILDREN_PER_PARENT: usize = 8;
pub const MAX_CAP_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

#[must_use]
pub fn should_bind_cap_socket(spawn_depth: u8, allowed_spawn_profiles: &[ProfileId]) -> bool {
    spawn_depth < MAX_SPAWN_DEPTH && !allowed_spawn_profiles.is_empty()
}

pub fn strip_cockpit_env_keys(env: &mut HashMap<String, String>) {
    env.retain(|k, _| !k.trim().to_ascii_uppercase().starts_with("COCKPIT_"));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapErrorCode {
    Denied,
    NotFound,
    Busy,
    Invalid,
    Timeout,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CapRequest {
    Spawn {
        profile: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        prompt: Option<String>,
        #[serde(default)]
        wait: Option<bool>,
    },
    Send {
        handle: String,
        prompt: String,
    },
    Status {
        handle: String,
    },
    Read {
        handle: String,
        #[serde(default)]
        tail: Option<usize>,
        #[serde(default)]
        after_seq: Option<u64>,
    },
    Stop {
        handle: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CapResponse {
    Ok {
        ok: bool,
        data: serde_json::Value,
    },
    Err {
        ok: bool,
        error: String,
        code: CapErrorCode,
    },
}

impl CapResponse {
    #[must_use]
    pub fn ok(data: serde_json::Value) -> Self {
        Self::Ok { ok: true, data }
    }

    #[must_use]
    pub fn err(code: CapErrorCode, error: impl Into<String>) -> Self {
        Self::Err {
            ok: false,
            error: error.into(),
            code,
        }
    }

    #[must_use]
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok { ok: true, .. })
    }

    #[must_use]
    pub fn error_code(&self) -> Option<CapErrorCode> {
        match self {
            Self::Err { code, .. } => Some(*code),
            Self::Ok { .. } => None,
        }
    }
}

pub struct CapRegistry {
    cap_dir: Option<PathBuf>,
    listeners: Mutex<HashMap<SessionId, (AbortHandle, watch::Sender<bool>)>>,
    pending_spawns: Mutex<HashMap<SessionId, AbortHandle>>,
    idle_since: Mutex<HashMap<SessionId, Instant>>,
}

impl CapRegistry {
    #[must_use]
    pub fn new(cap_dir: Option<PathBuf>) -> Self {
        Self {
            cap_dir,
            listeners: Mutex::new(HashMap::new()),
            pending_spawns: Mutex::new(HashMap::new()),
            idle_since: Mutex::new(HashMap::new()),
        }
    }

    pub fn register_pending_spawn(&self, child_id: SessionId, handle: AbortHandle) {
        if let Ok(mut map) = self.pending_spawns.lock() {
            if let Some(prev) = map.insert(child_id, handle) {
                prev.abort();
            }
        }
    }

    pub fn clear_pending_spawn(&self, child_id: SessionId) {
        if let Ok(mut map) = self.pending_spawns.lock() {
            map.remove(&child_id);
        }
    }

    pub fn abort_pending_spawn(&self, child_id: SessionId) {
        if let Ok(mut map) = self.pending_spawns.lock() {
            if let Some(handle) = map.remove(&child_id) {
                handle.abort();
            }
        }
    }

    #[must_use]
    pub fn cap_dir(&self) -> Option<&Path> {
        self.cap_dir.as_deref()
    }

    #[must_use]
    pub fn socket_path(&self, session_id: SessionId) -> Option<PathBuf> {
        self.cap_dir
            .as_ref()
            .map(|dir| dir.join(format!("{}.sock", session_id.0)))
    }

    #[must_use]
    pub fn is_bound(&self, session_id: SessionId) -> bool {
        self.listeners
            .lock()
            .map(|map| map.contains_key(&session_id))
            .unwrap_or(false)
    }

    pub fn bind_session(
        &self,
        app: &Arc<AppState>,
        session_id: SessionId,
    ) -> Result<PathBuf, std::io::Error> {
        let Some(ref dir) = self.cap_dir else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "capability runtime directory is not configured",
            ));
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            builder.create(dir)?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
            let sock_path = dir.join(format!("{}.sock", session_id.0));
            if std::fs::symlink_metadata(&sock_path).is_ok() {
                let _ = std::fs::remove_file(&sock_path);
            }
            let listener = UnixListener::bind(&sock_path)?;
            std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))?;
            let my_uid = std::fs::metadata("/proc/self")?.uid();
            let conn_sem = Arc::new(Semaphore::new(MAX_CAP_CONNECTIONS_PER_SESSION));
            let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

            let app_weak = Arc::downgrade(app);
            let path_for_task = sock_path.clone();
            let join = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        changed = shutdown_rx.changed() => {
                            if changed.is_err() || *shutdown_rx.borrow() {
                                break;
                            }
                        }
                        accept_res = listener.accept() => {
                            match accept_res {
                                Ok((stream, _)) => {
                                    let peer_ok = stream
                                        .peer_cred()
                                        .map(|cred| cred.uid() == my_uid)
                                        .unwrap_or(false);
                                    if !peer_ok {
                                        drop(stream);
                                        continue;
                                    }
                                    let Ok(permit) = Arc::clone(&conn_sem).try_acquire_owned() else {
                                        drop(stream);
                                        continue;
                                    };
                                    let Some(strong_app) = app_weak.upgrade() else {
                                        drop(permit);
                                        break;
                                    };
                                    let conn_shutdown = shutdown_rx.clone();
                                    tokio::spawn(async move {
                                        let _permit = permit;
                                        handle_connection(strong_app, session_id, stream, conn_shutdown).await;
                                    });
                                }
                                Err(err) => {
                                    tracing::debug!(
                                        session_id = ?session_id,
                                        path = %path_for_task.display(),
                                        error = %err,
                                        "cap socket accept loop stopped"
                                    );
                                    break;
                                }
                            }
                        }
                    }
                }
            });

            if let Ok(mut map) = self.listeners.lock() {
                if let Some((prev_handle, prev_tx)) =
                    map.insert(session_id, (join.abort_handle(), shutdown_tx))
                {
                    let _ = prev_tx.send(true);
                    prev_handle.abort();
                }
            }
            Ok(sock_path)
        }
        #[cfg(not(unix))]
        {
            let _ = (app, session_id);
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "capability sockets require unix",
            ))
        }
    }

    pub fn unbind_sessions(&self, ids: &[SessionId]) {
        if ids.is_empty() {
            return;
        }
        if let Ok(mut map) = self.listeners.lock() {
            for sid in ids {
                if let Some((handle, tx)) = map.remove(sid) {
                    let _ = tx.send(true);
                    handle.abort();
                }
            }
        }
        if let Ok(mut idle) = self.idle_since.lock() {
            for sid in ids {
                idle.remove(sid);
            }
        }
        if let Some(ref dir) = self.cap_dir {
            for sid in ids {
                let path = dir.join(format!("{}.sock", sid.0));
                let _ = std::fs::remove_file(path);
            }
        }
    }

    pub fn sweep_stale_sockets(&self, live_ids: &HashSet<SessionId>) {
        let Some(ref dir) = self.cap_dir else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("sock") {
                continue;
            }
            let keep = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|stem| uuid::Uuid::parse_str(stem).ok())
                .map(SessionId)
                .is_some_and(|sid| live_ids.contains(&sid));
            if !keep {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    pub async fn rebind_surviving_sessions(&self, app: &Arc<AppState>) {
        let eligible: Vec<SessionId> = app
            .read_state_async(|guard| {
                guard
                    .sessions()
                    .iter()
                    .filter(|s| should_bind_cap_socket(s.spawn_depth, &s.allowed_spawn_profiles))
                    .map(|s| s.id)
                    .collect()
            })
            .await
            .unwrap_or_default();
        for sid in eligible {
            if let Err(err) = self.bind_session(app, sid) {
                tracing::warn!(session_id = ?sid, error = %err, "failed to rebind cap socket");
            }
        }
    }

    pub fn touch_idle_tracker(&self, session_id: SessionId, is_idle: bool) -> Option<Duration> {
        let mut map = self.idle_since.lock().ok()?;
        if !is_idle {
            map.remove(&session_id);
            return None;
        }
        let now = Instant::now();
        let since = map.entry(session_id).or_insert(now);
        Some(now.saturating_duration_since(*since))
    }

    pub fn clear_idle_tracker(&self, session_id: SessionId) {
        if let Ok(mut map) = self.idle_since.lock() {
            map.remove(&session_id);
        }
    }
}

enum CapLine {
    Eof,
    Line,
    TooLong,
}

async fn read_cap_line<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<CapLine, std::io::Error> {
    buf.clear();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if buf.is_empty() {
                Ok(CapLine::Eof)
            } else {
                Ok(CapLine::Line)
            };
        }
        if let Some(pos) = available.iter().position(|b| *b == b'\n') {
            let chunk_len = pos.saturating_add(1);
            if buf.len().saturating_add(chunk_len) > max_bytes {
                return Ok(CapLine::TooLong);
            }
            if let Some(slice) = available.get(..chunk_len) {
                buf.extend_from_slice(slice);
            }
            reader.consume(chunk_len);
            return Ok(CapLine::Line);
        }
        let avail_len = available.len();
        if buf.len().saturating_add(avail_len) > max_bytes {
            return Ok(CapLine::TooLong);
        }
        buf.extend_from_slice(available);
        reader.consume(avail_len);
    }
}

async fn handle_connection(
    app: Arc<AppState>,
    parent_id: SessionId,
    stream: UnixStream,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = TokioBufReader::new(read_half);
    let mut line_buf = Vec::with_capacity(1024);

    loop {
        let read_res = tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            res = tokio::time::timeout(
                CAP_IO_TIMEOUT,
                read_cap_line(&mut reader, &mut line_buf, MAX_CAP_LINE_BYTES),
            ) => res,
        };
        match read_res {
            Ok(Ok(CapLine::Eof)) | Ok(Err(_)) | Err(_) => break,
            Ok(Ok(CapLine::TooLong)) => {
                let resp =
                    CapResponse::err(CapErrorCode::Invalid, "request exceeds maximum line size");
                let _ =
                    tokio::time::timeout(CAP_IO_TIMEOUT, write_response(&mut write_half, &resp))
                        .await;
                break;
            }
            Ok(Ok(CapLine::Line)) => {}
        }
        let trimmed = line_buf
            .iter()
            .copied()
            .take_while(|b| *b != b'\n' && *b != b'\r')
            .collect::<Vec<u8>>();
        if trimmed.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        let resp = match serde_json::from_slice::<CapRequest>(&trimmed) {
            Ok(req) => handle_cap_request(&app, parent_id, req).await,
            Err(err) => CapResponse::err(CapErrorCode::Invalid, format!("invalid request: {err}")),
        };
        let write_res = tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            res = tokio::time::timeout(
                CAP_IO_TIMEOUT,
                write_response(&mut write_half, &resp),
            ) => res,
        };
        if !matches!(write_res, Ok(Ok(()))) {
            break;
        }
    }
}

async fn write_response<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    resp: &CapResponse,
) -> Result<(), std::io::Error> {
    let mut bytes = serde_json::to_vec(resp).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await
}

struct SpawnPlan {
    workspace_id: cockpit_core::WorkspaceId,
    navigation_context_id: cockpit_core::NavigationContextId,
    child_id: SessionId,
    cap_handle: String,
    child_name: String,
    acp_cfg: AcpProfileConfig,
    env: HashMap<String, String>,
    notify_on: Vec<AttentionState>,
    auto_approve_tools: Vec<String>,
    permission_role_ids: Vec<cockpit_core::RoleId>,
    effective_auto_approve_tools: Vec<String>,
    profile_id: ProfileId,
    cwd: PathBuf,
    prompt: Option<String>,
    parent_depth: u8,
}

fn resolve_profile<'a>(
    profiles: &'a [cockpit_core::SessionProfile],
    selector: &str,
) -> Result<&'a cockpit_core::SessionProfile, CapResponse> {
    let trimmed = selector.trim();
    if trimmed.is_empty() {
        return Err(CapResponse::err(
            CapErrorCode::Invalid,
            "profile selector must not be empty",
        ));
    }
    if let Ok(uuid) = uuid::Uuid::parse_str(trimmed) {
        let target = ProfileId(uuid);
        if let Some(p) = profiles.iter().find(|p| p.id == target) {
            return Ok(p);
        }
    }
    let mut matches = profiles.iter().filter(|p| p.name == trimmed);
    let Some(first) = matches.next() else {
        return Err(CapResponse::err(
            CapErrorCode::NotFound,
            format!("profile '{trimmed}' not found"),
        ));
    };
    if matches.next().is_some() {
        return Err(CapResponse::err(
            CapErrorCode::Invalid,
            format!("profile name '{trimmed}' is ambiguous; use profile UUID"),
        ));
    }
    Ok(first)
}

fn resolve_child_for_parent(
    guard: &cockpit_core::CockpitState,
    parent_id: SessionId,
    handle: &str,
) -> Option<(SessionId, String, Option<SpawnState>, AttentionState)> {
    let trimmed = handle.trim();
    guard
        .sessions()
        .iter()
        .find(|s| {
            s.parent_session_id == Some(parent_id) && s.cap_handle.as_deref() == Some(trimmed)
        })
        .map(|s| (s.id, s.name.clone(), s.spawn_state, s.attention))
}

async fn run_spawn_init(
    app: Arc<AppState>,
    parent_id: SessionId,
    plan: SpawnPlan,
) -> Result<String, String> {
    let child_id = plan.child_id;
    let acp_cfg = plan.acp_cfg.clone();
    let cwd = plan.cwd.clone();
    let mut env = plan.env.clone();
    strip_cockpit_env_keys(&mut env);

    let start_res = app
        .acp
        .create_session(cockpit_acp::AcpSessionLaunch {
            session_id: child_id,
            config: acp_cfg,
            cwd,
            env,
            resume_acp_session_id: None,
            fork_acp_session_id: None,
            auto_approve_tools: plan.effective_auto_approve_tools.clone(),
        })
        .await;

    let start = match start_res {
        Ok(start) => start,
        Err(err) => {
            let _ = app
                .mutate_and_save_async(move |staged| {
                    staged.set_session_spawn_state(child_id, Some(SpawnState::Exited))
                })
                .await;
            prune_exited_children(&app, parent_id).await;
            app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
            return Err(err.to_string());
        }
    };

    let acp_session_id = start.handle.snapshot().await.acp_session_id;
    let acp_id_for_save = acp_session_id.clone();
    let rev_counter = app.auto_approve_rev.clone();
    let still_starting = app
        .mutate_and_save_async(move |staged| {
            let Some(session) = staged.sessions().iter().find(|s| s.id == child_id) else {
                return Err(());
            };
            if session.spawn_state != Some(SpawnState::Starting) {
                return Err(());
            }
            let _ = staged.update_session_runtime_tracking(child_id, None, Some(acp_id_for_save));
            staged
                .set_session_spawn_state(child_id, Some(SpawnState::Ready))
                .map_err(|_| ())?;
            let synced = staged
                .effective_session_auto_approve_tools(child_id)
                .map(|effective| {
                    let rev = rev_counter
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                        .saturating_add(1);
                    (effective, rev)
                });
            Ok(synced)
        })
        .await;
    match still_starting {
        Ok(Some((effective, rev))) => {
            let _ = start
                .handle
                .set_auto_approve_tools_rev(effective, rev)
                .await;
        }
        Ok(None) => {}
        Err(_) => {
            let _ = app.acp.terminate_session(child_id).await;
            return Err("spawned child was stopped or removed before init completed".to_owned());
        }
    }
    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());

    if let Some(prompt) = plan.prompt.filter(|p| !p.trim().is_empty()) {
        if let Err(err) = start.handle.send_prompt(&prompt).await {
            tracing::warn!(session_id = ?child_id, error = %err, "initial spawn prompt failed");
        }
    }

    Ok(acp_session_id)
}

pub async fn handle_cap_request(
    app: &Arc<AppState>,
    parent_id: SessionId,
    req: CapRequest,
) -> CapResponse {
    match req {
        CapRequest::Spawn {
            profile,
            name,
            cwd,
            prompt,
            wait,
        } => {
            if !app.acp.can_spawn_live().await {
                return CapResponse::err(CapErrorCode::Busy, "live ACP session limit reached");
            }

            let plan_res = app
                .read_state_async(move |guard| -> Result<SpawnPlan, CapResponse> {
                    let Some(parent) = guard.sessions().iter().find(|s| s.id == parent_id) else {
                        return Err(CapResponse::err(
                            CapErrorCode::Denied,
                            "parent session is not active",
                        ));
                    };
                    if parent.parent_session_id.is_some() || parent.spawn_depth >= MAX_SPAWN_DEPTH {
                        return Err(CapResponse::err(
                            CapErrorCode::Denied,
                            "spawn depth limit reached",
                        ));
                    }
                    let target_profile = resolve_profile(guard.profiles(), &profile)?;
                    if !parent.allowed_spawn_profiles.contains(&target_profile.id) {
                        return Err(CapResponse::err(
                            CapErrorCode::Denied,
                            format!(
                                "profile '{}' is not in allowed_spawn_profiles for this session",
                                target_profile.name
                            ),
                        ));
                    }
                    if target_profile.kind != SessionKind::Acp {
                        return Err(CapResponse::err(
                            CapErrorCode::Denied,
                            "only ACP profiles may be spawned as sub-agents",
                        ));
                    }
                    let Some(acp_cfg) = target_profile.acp.clone() else {
                        return Err(CapResponse::err(
                            CapErrorCode::Denied,
                            "selected ACP profile is missing acp configuration",
                        ));
                    };

                    let live_children_for_parent = guard
                        .sessions()
                        .iter()
                        .filter(|s| {
                            s.parent_session_id == Some(parent_id)
                                && s.spawn_state != Some(SpawnState::Exited)
                        })
                        .count();
                    if live_children_for_parent >= MAX_CHILDREN_PER_PARENT {
                        return Err(CapResponse::err(
                            CapErrorCode::Busy,
                            "per-parent spawned child limit reached",
                        ));
                    }
                    let total_live_children = guard
                        .sessions()
                        .iter()
                        .filter(|s| {
                            s.parent_session_id.is_some()
                                && s.spawn_state != Some(SpawnState::Exited)
                        })
                        .count();
                    if total_live_children >= MAX_CHILDREN_DAEMON_WIDE {
                        return Err(CapResponse::err(
                            CapErrorCode::Busy,
                            "daemon-wide spawned child limit reached",
                        ));
                    }

                    let Some(ws) = guard.find_workspace(parent.workspace_id) else {
                        return Err(CapResponse::err(
                            CapErrorCode::NotFound,
                            "parent workspace not found",
                        ));
                    };
                    let ws_root_raw = PathBuf::from(ws.root_path());
                    let canon_ws_root = std::fs::canonicalize(&ws_root_raw).map_err(|_| {
                        CapResponse::err(CapErrorCode::Denied, "workspace root is unavailable")
                    })?;

                    let base_dir = parent
                        .working_dir
                        .as_deref()
                        .filter(|d| !d.trim().is_empty())
                        .map(PathBuf::from)
                        .unwrap_or_else(|| canon_ws_root.clone());
                    let requested_dir =
                        match cwd.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
                            Some(raw) => {
                                let p = PathBuf::from(raw);
                                if p.is_absolute() {
                                    p
                                } else {
                                    base_dir.join(p)
                                }
                            }
                            None => base_dir,
                        };
                    let canon_cwd = std::fs::canonicalize(&requested_dir).map_err(|_| {
                        CapResponse::err(
                            CapErrorCode::Invalid,
                            format!("cwd '{}' does not exist", requested_dir.display()),
                        )
                    })?;
                    if !canon_cwd.is_dir() || !canon_cwd.starts_with(&canon_ws_root) {
                        return Err(CapResponse::err(
                            CapErrorCode::Denied,
                            "cwd must reside inside parent workspace root",
                        ));
                    }

                    let child_id = SessionId::new();
                    let simple = child_id.0.simple().to_string();
                    let cap_handle: String = simple.chars().take(8).collect();
                    let child_name = name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map_or_else(
                            || format!("sub:{}:{cap_handle}", target_profile.name),
                            |s| s.chars().take(120).collect(),
                        );

                    let mut env = target_profile.env.clone();
                    strip_cockpit_env_keys(&mut env);

                    Ok(SpawnPlan {
                        workspace_id: parent.workspace_id,
                        navigation_context_id: parent.navigation_context_id,
                        child_id,
                        cap_handle,
                        child_name,
                        acp_cfg,
                        env,
                        notify_on: target_profile.notify_on.clone(),
                        auto_approve_tools: target_profile.auto_approve_tools.clone(),
                        permission_role_ids: target_profile.permission_role_ids.clone(),
                        effective_auto_approve_tools: guard
                            .effective_profile_auto_approve_tools(target_profile),
                        profile_id: target_profile.id,
                        cwd: canon_cwd,
                        prompt,
                        parent_depth: parent.spawn_depth,
                    })
                })
                .await;

            let plan = match plan_res {
                Ok(Ok(p)) => p,
                Ok(Err(resp)) => return resp,
                Err(_) => return CapResponse::err(CapErrorCode::Internal, "state lock poisoned"),
            };

            let child_id = plan.child_id;
            let cap_handle = plan.cap_handle.clone();
            let ws_id = plan.workspace_id;
            let nav_id = plan.navigation_context_id;
            let child_name = plan.child_name.clone();
            let acp_cfg = plan.acp_cfg.clone();
            let env_for_save = plan.env.clone();
            let notify_on = plan.notify_on.clone();
            let auto_approve_for_save = plan.auto_approve_tools.clone();
            let permission_role_ids_for_save = plan.permission_role_ids.clone();
            let profile_id_for_save = plan.profile_id;
            let cwd_str = plan.cwd.to_string_lossy().into_owned();
            let child_depth = plan.parent_depth.saturating_add(1);
            let handle_for_save = cap_handle.clone();

            let reg_res = app
                .mutate_and_save_async(move |staged| -> Result<(), CapResponse> {
                    if !staged.sessions().iter().any(|s| s.id == parent_id) {
                        return Err(CapResponse::err(
                            CapErrorCode::Denied,
                            "parent session is not active",
                        ));
                    }
                    let live_children_for_parent = staged
                        .sessions()
                        .iter()
                        .filter(|s| {
                            s.parent_session_id == Some(parent_id)
                                && s.spawn_state != Some(SpawnState::Exited)
                        })
                        .count();
                    if live_children_for_parent >= MAX_CHILDREN_PER_PARENT {
                        return Err(CapResponse::err(
                            CapErrorCode::Busy,
                            "per-parent spawned child limit reached",
                        ));
                    }
                    let total_live_children = staged
                        .sessions()
                        .iter()
                        .filter(|s| {
                            s.parent_session_id.is_some()
                                && s.spawn_state != Some(SpawnState::Exited)
                        })
                        .count();
                    if total_live_children >= MAX_CHILDREN_DAEMON_WIDE {
                        return Err(CapResponse::err(
                            CapErrorCode::Busy,
                            "daemon-wide spawned child limit reached",
                        ));
                    }
                    staged
                        .register_acp_session_in_context(
                            child_id, ws_id, nav_id, child_name, acp_cfg,
                        )
                        .map_err(|e| {
                            CapResponse::err(
                                CapErrorCode::Internal,
                                format!("failed to register spawned session: {e:?}"),
                            )
                        })?;
                    staged
                        .set_session_notify_on(child_id, notify_on)
                        .map_err(|e| CapResponse::err(CapErrorCode::Internal, format!("{e:?}")))?;
                    staged
                        .set_session_launch_metadata(
                            child_id,
                            Vec::new(),
                            Some(cwd_str),
                            env_for_save,
                            None,
                        )
                        .map_err(|e| CapResponse::err(CapErrorCode::Internal, format!("{e:?}")))?;
                    staged
                        .set_session_allowed_spawn_profiles(child_id, Vec::new())
                        .map_err(|e| CapResponse::err(CapErrorCode::Internal, format!("{e:?}")))?;
                    staged
                        .set_session_auto_approve_tools(child_id, auto_approve_for_save)
                        .map_err(|e| CapResponse::err(CapErrorCode::Internal, format!("{e:?}")))?;
                    staged
                        .set_session_permission_role_ids(child_id, permission_role_ids_for_save)
                        .map_err(|e| CapResponse::err(CapErrorCode::Internal, format!("{e:?}")))?;
                    staged
                        .set_session_profile_id(child_id, Some(profile_id_for_save))
                        .map_err(|e| CapResponse::err(CapErrorCode::Internal, format!("{e:?}")))?;
                    staged
                        .set_session_spawn_lineage(
                            child_id,
                            Some(parent_id),
                            child_depth,
                            Some(SpawnState::Starting),
                            Some(handle_for_save),
                            Some(DEFAULT_SPAWN_TTL_SECS),
                        )
                        .map_err(|e| CapResponse::err(CapErrorCode::Internal, format!("{e:?}")))?;
                    Ok(())
                })
                .await;

            if let Err(err) = reg_res {
                return match err {
                    crate::state::StateMutateError::Action(resp) => resp,
                    other => CapResponse::err(
                        CapErrorCode::Internal,
                        format!("failed to register spawned session: {other:?}"),
                    ),
                };
            }
            app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());

            if wait == Some(true) {
                match run_spawn_init(Arc::clone(app), parent_id, plan).await {
                    Ok(acp_session_id) => CapResponse::ok(serde_json::json!({
                        "handle": cap_handle,
                        "session_id": child_id,
                        "acp_session_id": acp_session_id,
                        "state": "ready",
                    })),
                    Err(err) => CapResponse::err(CapErrorCode::Internal, err),
                }
            } else {
                let app_bg = Arc::clone(app);
                let join = tokio::spawn(async move {
                    let _ = run_spawn_init(Arc::clone(&app_bg), parent_id, plan).await;
                    app_bg.cap.clear_pending_spawn(child_id);
                });
                app.cap
                    .register_pending_spawn(child_id, join.abort_handle());
                CapResponse::ok(serde_json::json!({
                    "handle": cap_handle,
                    "session_id": child_id,
                    "state": "starting",
                }))
            }
        }
        CapRequest::Send { handle, prompt } => {
            if prompt.trim().is_empty() {
                return CapResponse::err(CapErrorCode::Invalid, "prompt must not be empty");
            }
            let lookup = app
                .read_state_async(move |guard| resolve_child_for_parent(guard, parent_id, &handle))
                .await;
            let Some((child_id, _, spawn_state, _)) = lookup.ok().flatten() else {
                return CapResponse::err(CapErrorCode::NotFound, "spawned child not found");
            };
            match spawn_state {
                Some(SpawnState::Starting) => {
                    return CapResponse::err(CapErrorCode::Busy, "spawned child is still starting");
                }
                Some(SpawnState::Exited) => {
                    return CapResponse::err(CapErrorCode::Invalid, "spawned child has exited");
                }
                _ => {}
            }
            let Some(acp_handle) = app.acp.get(child_id).await else {
                return CapResponse::err(CapErrorCode::Invalid, "spawned child is not running");
            };
            app.cap.clear_idle_tracker(child_id);
            match acp_handle.send_prompt(&prompt).await {
                Ok(()) => CapResponse::ok(serde_json::json!({
                    "session_id": child_id,
                    "accepted": true,
                })),
                Err(cockpit_acp::AcpError::Busy) => {
                    CapResponse::err(CapErrorCode::Busy, "child session is busy")
                }
                Err(err) => CapResponse::err(CapErrorCode::Internal, err.to_string()),
            }
        }
        CapRequest::Status { handle } => {
            let h = handle.clone();
            let lookup = app
                .read_state_async(move |guard| resolve_child_for_parent(guard, parent_id, &h))
                .await;
            let Some((child_id, name, spawn_state, attention)) = lookup.ok().flatten() else {
                return CapResponse::err(CapErrorCode::NotFound, "spawned child not found");
            };
            let snap = match app.acp.get(child_id).await {
                Some(acp_handle) => Some(acp_handle.snapshot().await),
                None => None,
            };
            let state_str = match spawn_state {
                Some(SpawnState::Starting) => "starting",
                Some(SpawnState::Ready) => "ready",
                Some(SpawnState::Exited) => "exited",
                None => "unknown",
            };
            let (acp_status, prompt_in_flight, pending_permissions_count) = match snap {
                Some(s) => {
                    let in_flight = s.status == "working";
                    (Some(s.status), in_flight, s.pending_permissions.len())
                }
                None => (None, false, 0),
            };
            CapResponse::ok(serde_json::json!({
                "handle": handle,
                "session_id": child_id,
                "name": name,
                "state": state_str,
                "attention": attention,
                "acp_status": acp_status,
                "prompt_in_flight": prompt_in_flight,
                "pending_permissions_count": pending_permissions_count,
            }))
        }
        CapRequest::Read {
            handle,
            tail,
            after_seq,
        } => {
            let h = handle.clone();
            let lookup = app
                .read_state_async(move |guard| resolve_child_for_parent(guard, parent_id, &h))
                .await;
            let Some((child_id, _, _, _)) = lookup.ok().flatten() else {
                return CapResponse::err(CapErrorCode::NotFound, "spawned child not found");
            };
            let limit = tail.unwrap_or(50).clamp(1, 200);
            if let Some(acp_handle) = app.acp.get(child_id).await {
                let mut events = acp_handle.events_after(after_seq.unwrap_or(0)).await;
                if events.len() > limit {
                    let drop_count = events.len().saturating_sub(limit);
                    events.drain(0..drop_count);
                }
                return CapResponse::ok(serde_json::json!({
                    "handle": handle,
                    "session_id": child_id,
                    "events": events,
                }));
            }
            let tdir = app.transcripts_dir.clone();
            let page = tokio::task::spawn_blocking(move || {
                cockpit_acp::read_transcript_page(&tdir, child_id, None, limit)
            })
            .await;
            match page {
                Ok(Ok(p)) => {
                    let mut entries = p.entries;
                    if let Some(after) = after_seq {
                        entries.retain(|e| e.seq > after);
                    }
                    CapResponse::ok(serde_json::json!({
                        "handle": handle,
                        "session_id": child_id,
                        "events": entries,
                    }))
                }
                _ => CapResponse::ok(serde_json::json!({
                    "handle": handle,
                    "session_id": child_id,
                    "events": [],
                })),
            }
        }
        CapRequest::Stop { handle } => {
            let h = handle.clone();
            let lookup = app
                .read_state_async(move |guard| resolve_child_for_parent(guard, parent_id, &h))
                .await;
            let Some((child_id, _, _, _)) = lookup.ok().flatten() else {
                return CapResponse::err(CapErrorCode::NotFound, "spawned child not found");
            };
            app.cap.abort_pending_spawn(child_id);
            let _ = app.acp.terminate_session(child_id).await;
            app.cap.clear_idle_tracker(child_id);
            let _ = app
                .mutate_and_save_async(move |staged| {
                    staged.set_session_spawn_state(child_id, Some(SpawnState::Exited))
                })
                .await;
            prune_exited_children(app, parent_id).await;
            app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
            CapResponse::ok(serde_json::json!({
                "handle": handle,
                "session_id": child_id,
                "state": "exited",
            }))
        }
    }
}

pub async fn cascade_stop_children(
    app: &Arc<AppState>,
    parent_id: SessionId,
    remove_records: bool,
) {
    let children: Vec<(SessionId, cockpit_core::WorkspaceId)> = app
        .read_state_async(move |guard| {
            guard
                .sessions()
                .iter()
                .filter(|s| s.parent_session_id == Some(parent_id))
                .map(|s| (s.id, s.workspace_id))
                .collect()
        })
        .await
        .unwrap_or_default();
    if children.is_empty() {
        return;
    }

    let child_ids: Vec<SessionId> = children.iter().map(|(id, _)| *id).collect();
    for &cid in &child_ids {
        app.cap.abort_pending_spawn(cid);
        if remove_records {
            if let Some(handle) = app.acp.get(cid).await {
                handle.mark_transcript_deleted().await;
            }
        }
        let _ = app.acp.terminate_session(cid).await;
        if remove_records {
            let _ = cockpit_acp::delete_transcript(&app.transcripts_dir, cid);
        }
    }

    let ids_for_state = child_ids.clone();
    let _ = app
        .mutate_and_save_async(move |staged| -> Result<(), cockpit_core::DomainError> {
            for cid in ids_for_state {
                if remove_records {
                    let _ = staged.remove_session(cid);
                } else {
                    let _ = staged.set_session_spawn_state(cid, Some(SpawnState::Exited));
                }
            }
            Ok(())
        })
        .await;

    if remove_records {
        let cache_root = app.whiteboard_cache_dir.clone();
        let app_lock = Arc::clone(app);
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(_guard) = app_lock.whiteboard_lock.lock() {
                for (cid, ws_id) in children {
                    crate::whiteboard::delete_session_board(&cache_root, ws_id, cid);
                }
            }
        })
        .await;
    }

    app.cleanup_ephemeral_session_maps(&child_ids);
}

pub async fn prune_exited_children(app: &Arc<AppState>, parent_id: SessionId) {
    let to_prune: Vec<SessionId> = app
        .mutate_and_save_async(
            move |staged| -> Result<Vec<SessionId>, cockpit_core::DomainError> {
                let mut exited: Vec<SessionId> = staged
                    .sessions()
                    .iter()
                    .filter(|s| {
                        s.parent_session_id == Some(parent_id)
                            && s.spawn_state == Some(SpawnState::Exited)
                    })
                    .map(|s| s.id)
                    .collect();
                if exited.len() <= MAX_EXITED_CHILDREN_PER_PARENT {
                    return Ok(Vec::new());
                }
                let excess = exited.len().saturating_sub(MAX_EXITED_CHILDREN_PER_PARENT);
                exited.truncate(excess);
                for &cid in &exited {
                    let _ = staged.remove_session(cid);
                }
                Ok(exited)
            },
        )
        .await
        .unwrap_or_default();

    for cid in to_prune {
        let _ = cockpit_acp::delete_transcript(&app.transcripts_dir, cid);
    }
}

pub async fn run_cap_reaper(app: Arc<AppState>, mut shutdown_rx: watch::Receiver<bool>) {
    let mut ticker = tokio::time::interval(Duration::from_secs(CAP_REAPER_INTERVAL_SECS));
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = ticker.tick() => {
                let candidates: Vec<(SessionId, Option<SessionId>, u64)> = app
                    .read_state_async(|guard| {
                        guard
                            .sessions()
                            .iter()
                            .filter(|s| {
                                s.parent_session_id.is_some()
                                    && s.spawn_state == Some(SpawnState::Ready)
                            })
                            .map(|s| {
                                (
                                    s.id,
                                    s.parent_session_id,
                                    s.spawn_ttl_secs.unwrap_or(DEFAULT_SPAWN_TTL_SECS),
                                )
                            })
                            .collect()
                    })
                    .await
                    .unwrap_or_default();

                let mut expired = Vec::new();
                for (sid, parent_id, ttl_secs) in candidates {
                    let Some(handle) = app.acp.get(sid).await else {
                        app.cap.clear_idle_tracker(sid);
                        continue;
                    };
                    let snap = handle.snapshot().await;
                    let is_idle = snap.status == "idle" && snap.pending_permissions.is_empty();
                    if let Some(elapsed) = app.cap.touch_idle_tracker(sid, is_idle) {
                        if elapsed >= Duration::from_secs(ttl_secs) {
                            expired.push((sid, parent_id));
                        }
                    }
                }

                for (sid, parent_id) in expired {
                    app.cap.abort_pending_spawn(sid);
                    let _ = app.acp.terminate_session(sid).await;
                    app.cap.clear_idle_tracker(sid);
                    let _ = app
                        .mutate_and_save_async(move |staged| {
                            staged.set_session_spawn_state(sid, Some(SpawnState::Exited))
                        })
                        .await;
                    if let Some(pid) = parent_id {
                        prune_exited_children(&app, pid).await;
                    }
                    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
                }
            }
        }
    }
}

pub fn send_cap_request_blocking(
    socket_path: &Path,
    req: &CapRequest,
) -> Result<CapResponse, String> {
    let start = Instant::now();
    let retry_budget = Duration::from_millis(CAP_CLIENT_RETRY_BUDGET_MS);
    let mut stream = loop {
        match StdUnixStream::connect(socket_path) {
            Ok(s) => break s,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                ) && start.elapsed() < retry_budget =>
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(err) => {
                return Err(format!(
                    "failed to connect to capability socket '{}': {err}",
                    socket_path.display()
                ));
            }
        }
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let mut payload = serde_json::to_vec(req).map_err(|e| format!("encode error: {e}"))?;
    payload.push(b'\n');
    stream
        .write_all(&payload)
        .map_err(|e| format!("write error: {e}"))?;
    stream.flush().map_err(|e| format!("flush error: {e}"))?;

    let reader = BufReader::new(stream);
    let mut bounded = reader.take(MAX_CAP_RESPONSE_BYTES);
    let mut line = String::new();
    let n = bounded
        .read_line(&mut line)
        .map_err(|e| format!("read error: {e}"))?;
    if n == 0 {
        return Err("capability socket closed without response".to_owned());
    }
    if !line.ends_with('\n') && u64::try_from(n).unwrap_or(u64::MAX) >= MAX_CAP_RESPONSE_BYTES {
        return Err("capability response exceeded maximum size".to_owned());
    }
    serde_json::from_str::<CapResponse>(line.trim())
        .map_err(|e| format!("invalid response JSON: {e}"))
}
