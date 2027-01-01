use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::Json;
use base64::Engine as _;
use cockpit_acp::{
    read_transcript_page, AcpConfigUpdate, AcpError, AcpEvent, AcpPromptImage, AcpSnapshot,
    PendingPermissionView, PermissionReply, TranscriptPage, MAX_PROMPT_IMAGES,
};
use cockpit_core::{SessionId, SessionKind};
use serde::Deserialize;
use uuid::Uuid;

use super::ApiError;
use crate::state::{AppState, IngressChannel, LanRevokeRx};
use crate::whiteboard;

#[derive(Deserialize)]
pub struct AcpEventsQuery {
    pub after_seq: Option<u64>,
}

#[derive(Deserialize)]
pub struct AcpTranscriptQuery {
    pub before_seq: Option<u64>,
    pub limit: Option<usize>,
}

#[derive(Deserialize)]
pub struct AcpInlineImage {
    pub mime_type: String,
    pub data_base64: String,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Deserialize)]
pub struct AcpLoadSessionRequest {
    pub acp_session_id: String,
}

#[derive(Deserialize)]
pub struct AcpPromptRequest {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub whiteboard_versions: Vec<u64>,
    #[serde(default)]
    pub images: Vec<AcpInlineImage>,
}

fn sanitize_image_label(raw: Option<String>) -> Option<String> {
    raw.map(|s| {
        s.chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect::<String>()
            .trim()
            .to_owned()
    })
    .filter(|s| !s.is_empty())
}

pub(crate) fn map_acp_error(err: AcpError) -> ApiError {
    match err {
        AcpError::NotFound => ApiError::new(StatusCode::NOT_FOUND, err.to_string()),
        AcpError::Busy | AcpError::PermissionNotFound | AcpError::AlreadyClosed => {
            ApiError::new(StatusCode::CONFLICT, err.to_string())
        }
        AcpError::InvalidPermissionOption | AcpError::InvalidConfig(_) => {
            ApiError::new(StatusCode::BAD_REQUEST, err.to_string())
        }
        AcpError::LimitReached(_) => ApiError::new(StatusCode::TOO_MANY_REQUESTS, err.to_string()),
        AcpError::UnsupportedCapability(_) => {
            ApiError::new(StatusCode::NOT_IMPLEMENTED, err.to_string())
        }
        AcpError::Protocol(_) | AcpError::Io(_) => {
            ApiError::new(StatusCode::BAD_GATEWAY, err.to_string())
        }
        AcpError::Timeout(_) => ApiError::new(StatusCode::GATEWAY_TIMEOUT, err.to_string()),
    }
}

async fn resolve_live_acp_handle(
    app: &Arc<AppState>,
    session_id: SessionId,
) -> Result<cockpit_acp::AcpHandle, ApiError> {
    let kind = app
        .read_state_async(move |guard| {
            guard
                .sessions()
                .iter()
                .find(|s| s.id == session_id)
                .map(|s| s.kind)
        })
        .await?;
    match kind {
        None => Err(ApiError::new(StatusCode::NOT_FOUND, "session not found")),
        Some(SessionKind::Tmux) => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "endpoint only applies to ACP sessions",
        )),
        Some(SessionKind::Acp) => app
            .acp
            .get(session_id)
            .await
            .ok_or_else(|| ApiError::new(StatusCode::CONFLICT, "acp session is not running")),
    }
}

async fn is_known_acp_session(
    app: &Arc<AppState>,
    session_id: SessionId,
) -> Result<bool, ApiError> {
    let in_state = app
        .read_state_async(move |guard| {
            guard
                .sessions()
                .iter()
                .any(|s| s.id == session_id && s.kind == SessionKind::Acp)
                || guard
                    .suspended_sessions()
                    .iter()
                    .any(|s| s.session.id == session_id && s.session.kind == SessionKind::Acp)
                || guard
                    .recoverable_sessions()
                    .iter()
                    .any(|s| s.id == session_id && s.kind == SessionKind::Acp)
        })
        .await?;
    if in_state {
        return Ok(true);
    }
    let in_archive = app
        .archives
        .lock()
        .map_err(|_| ApiError::internal("archive lock poisoned"))?
        .get(session_id)
        .is_some_and(|e| e.session.kind == SessionKind::Acp);
    Ok(in_archive)
}

pub async fn get_acp_snapshot(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<Json<AcpSnapshot>, ApiError> {
    let handle = resolve_live_acp_handle(&app, SessionId(raw_id)).await?;
    Ok(Json(handle.snapshot().await))
}

pub async fn get_acp_events_sse(
    channel: Option<axum::Extension<IngressChannel>>,
    lan_revoke: Option<axum::Extension<LanRevokeRx>>,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Query(query): Query<AcpEventsQuery>,
) -> Result<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let handle = resolve_live_acp_handle(&app, SessionId(raw_id)).await?;
    let lan_revoke_rx = if matches!(channel, Some(axum::Extension(IngressChannel::HomeLan))) {
        let revoke = lan_revoke
            .map(|axum::Extension(r)| r.0)
            .unwrap_or_else(|| app.lan_session_epoch.subscribe());
        if revoke.has_changed().unwrap_or(true) || app.auth_snapshot().lan_auth.is_none() {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "LAN session revoked",
            ));
        }
        Some(revoke)
    } else {
        None
    };

    let rx = handle.subscribe();
    let (mut replay, gap): (VecDeque<AcpEvent>, bool) = match query.after_seq {
        Some(seq) => {
            let (events, gap) = handle.events_after_with_gap(seq).await;
            (events.into_iter().collect(), gap)
        }
        None => (VecDeque::new(), false),
    };
    if gap {
        replay.push_front(AcpEvent {
            seq: 0,
            ts_ms: 0,
            kind: "resync_required".to_owned(),
            payload: serde_json::json!({}),
        });
    }
    let last_sent_seq = query.after_seq.unwrap_or(0);

    let stream = futures_util::stream::unfold(
        (replay, rx, lan_revoke_rx, last_sent_seq),
        |(mut replay, mut rx, mut revoke, mut last_seq)| async move {
            if revoke
                .as_ref()
                .is_some_and(|r| r.has_changed().unwrap_or(true))
            {
                return None;
            }
            while let Some(ev) = replay.pop_front() {
                if ev.kind == "resync_required" || ev.seq > last_seq {
                    if ev.seq > last_seq {
                        last_seq = ev.seq;
                    }
                    if let Ok(data) = serde_json::to_string(&ev) {
                        return Some((
                            Ok(Event::default().data(data)),
                            (replay, rx, revoke, last_seq),
                        ));
                    }
                }
            }
            loop {
                tokio::select! {
                    biased;
                    _ = async {
                        match &mut revoke {
                            Some(r) => {
                                let _ = r.changed().await;
                            }
                            None => std::future::pending::<()>().await,
                        }
                    } => return None,
                    msg = rx.recv() => match msg {
                        Ok(ev) => {
                            if ev.seq <= last_seq {
                                continue;
                            }
                            last_seq = ev.seq;
                            if let Ok(data) = serde_json::to_string(&ev) {
                                return Some((
                                    Ok(Event::default().data(data)),
                                    (replay, rx, revoke, last_seq),
                                ));
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            let resync = serde_json::json!({
                                "seq": 0,
                                "ts_ms": 0,
                                "kind": "resync_required",
                                "payload": {}
                            });
                            return Some((
                                Ok(Event::default().data(resync.to_string())),
                                (replay, rx, revoke, last_seq),
                            ));
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                    }
                }
            }
        },
    );

    Ok(Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(20))
            .text("keepalive"),
    ))
}

pub async fn get_acp_transcript(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Query(query): Query<AcpTranscriptQuery>,
) -> Result<Json<TranscriptPage>, ApiError> {
    let session_id = SessionId(raw_id);
    if !is_known_acp_session(&app, session_id).await? {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "acp session not found",
        ));
    }
    let limit = query.limit.unwrap_or(100).clamp(1, 200);
    let before_seq = query.before_seq;
    let dir = app.transcripts_dir.clone();
    let page = tokio::task::spawn_blocking(move || {
        read_transcript_page(&dir, session_id, before_seq, limit)
    })
    .await
    .map_err(|_| ApiError::internal("transcript read task failed"))?
    .map_err(|err| ApiError::internal(format!("failed to read transcript: {err}")))?;
    Ok(Json(page))
}

pub async fn post_acp_prompt(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<AcpPromptRequest>,
) -> Result<StatusCode, ApiError> {
    let session_id = SessionId(raw_id);
    let total_images = req
        .whiteboard_versions
        .len()
        .saturating_add(req.images.len());
    if total_images > MAX_PROMPT_IMAGES {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("at most {MAX_PROMPT_IMAGES} images allowed per prompt"),
        ));
    }
    if req.text.trim().is_empty() && total_images == 0 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "prompt must contain text or at least one image",
        ));
    }

    let handle = resolve_live_acp_handle(&app, session_id).await?;
    let mut prompt_images = Vec::with_capacity(total_images);

    if total_images > 0 {
        let ws_id = app
            .read_state_async(move |guard| {
                guard
                    .sessions()
                    .iter()
                    .find(|s| s.id == session_id)
                    .map(|s| s.workspace_id)
            })
            .await?
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "session not found"))?;
        let supports_image_prompt = handle.snapshot().await.supports_image_prompt;
        let cache_root = app.whiteboard_cache_dir.clone();
        let wb_versions = req.whiteboard_versions;
        let inline_images = req.images;
        let app_for_io = Arc::clone(&app);

        prompt_images =
            tokio::task::spawn_blocking(move || -> Result<Vec<AcpPromptImage>, ApiError> {
                let mut out =
                    Vec::with_capacity(wb_versions.len().saturating_add(inline_images.len()));
                for version in wb_versions {
                    let (png_path, bytes) = {
                        let _guard = app_for_io
                            .whiteboard_lock
                            .lock()
                            .map_err(|_| ApiError::internal("whiteboard lock poisoned"))?;
                        let (path, _) =
                            whiteboard::version_png_path(&cache_root, ws_id, session_id, version)?;
                        let (raw, _) =
                            whiteboard::read_version_png(&cache_root, ws_id, session_id, version)?;
                        (path, raw)
                    };
                    out.push(AcpPromptImage {
                        mime_type: "image/png".to_owned(),
                        data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
                        label: Some(format!("Whiteboard v{version}")),
                        path_fallback: Some(png_path.to_string_lossy().into_owned()),
                    });
                }
                for img in inline_images {
                    let bytes = whiteboard::decode_base64(&img.data_base64)?;
                    let ext = whiteboard::validate_image_bytes(&img.mime_type, &bytes)?;
                    let path_fallback = if supports_image_prompt {
                        None
                    } else {
                        let _guard = app_for_io
                            .whiteboard_lock
                            .lock()
                            .map_err(|_| ApiError::internal("whiteboard lock poisoned"))?;
                        let saved = whiteboard::save_acp_attachment(
                            &cache_root,
                            ws_id,
                            session_id,
                            ext,
                            &bytes,
                        )?;
                        Some(saved.to_string_lossy().into_owned())
                    };
                    let data_base64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    out.push(AcpPromptImage {
                        mime_type: img.mime_type,
                        data_base64,
                        label: sanitize_image_label(img.label),
                        path_fallback,
                    });
                }
                Ok(out)
            })
            .await
            .map_err(|e| ApiError::internal(e.to_string()))??;
    }

    handle
        .send_prompt_with_images(&req.text, &prompt_images)
        .await
        .map_err(map_acp_error)?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn post_acp_cancel(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let handle = resolve_live_acp_handle(&app, SessionId(raw_id)).await?;
    handle.cancel().await.map_err(map_acp_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(serde::Deserialize)]
pub struct PermissionReplyRequest {
    #[serde(flatten)]
    pub reply: PermissionReply,
    #[serde(default)]
    pub grant_scope: Option<String>,
    #[serde(default)]
    pub grant_rule: Option<String>,
    #[serde(default)]
    pub grant_profile_id: Option<Uuid>,
    #[serde(default)]
    pub grant_role_id: Option<Uuid>,
}

pub async fn post_acp_permission(
    State(app): State<Arc<AppState>>,
    AxumPath((raw_id, permission_id)): AxumPath<(Uuid, Uuid)>,
    Json(req): Json<PermissionReplyRequest>,
) -> Result<StatusCode, ApiError> {
    let session_id = SessionId(raw_id);
    let handle = resolve_live_acp_handle(&app, session_id).await?;
    let grant_scope = match req.grant_scope.as_deref().map(str::trim) {
        None | Some("") => None,
        Some("session") => Some("session".to_owned()),
        Some("profile") => Some("profile".to_owned()),
        Some("role") => Some("role".to_owned()),
        Some(_) => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid grant_scope; expected 'session', 'profile', or 'role'",
            ));
        }
    };
    let mut target_profile_id: Option<cockpit_core::ProfileId> = None;
    let mut target_role_id: Option<cockpit_core::RoleId> = None;
    if grant_scope.as_deref() == Some("profile") || grant_scope.as_deref() == Some("role") {
        let guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        let Some(session_meta) = guard.sessions().iter().find(|s| s.id == session_id) else {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "session not found"));
        };
        if session_meta.parent_session_id.is_some() {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "sub-agent sessions cannot grant profile-level or role-level auto-approve",
            ));
        }
        if grant_scope.as_deref() == Some("profile") {
            let pid = req
                .grant_profile_id
                .map(cockpit_core::ProfileId)
                .or(session_meta.profile_id)
                .ok_or_else(|| {
                    ApiError::new(
                        StatusCode::BAD_REQUEST,
                        "grant_profile_id is required when granting a profile-level rule",
                    )
                })?;
            if !guard.profiles().iter().any(|p| p.id == pid) {
                return Err(ApiError::new(StatusCode::NOT_FOUND, "profile not found"));
            }
            target_profile_id = Some(pid);
        } else {
            let rid = req.grant_role_id.map(cockpit_core::RoleId).ok_or_else(|| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "grant_role_id is required when granting a role-level rule",
                )
            })?;
            if guard.permission_role(rid).is_none() {
                return Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    "permission role not found",
                ));
            }
            target_role_id = Some(rid);
        }
    }
    let grant_rule_raw = req
        .grant_rule
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (tool_kind, is_allow_option, normalized_rule) = handle
        .reply_permission(permission_id, req.reply, grant_rule_raw)
        .await
        .map_err(map_acp_error)?;
    let rule_to_persist = if let Some(rule) = normalized_rule {
        Some(rule)
    } else if is_allow_option && !tool_kind.is_empty() {
        Some(tool_kind)
    } else {
        None
    };
    if let (Some(scope), Some(rule)) = (grant_scope, rule_to_persist) {
        let rev_counter = app.auto_approve_rev.clone();
        let updates = app
            .mutate_and_save_async(
                move |guard| -> Result<Vec<(SessionId, Vec<String>, u64)>, ApiError> {
                    let mut affected_sessions: Vec<SessionId> = vec![session_id];
                    if scope == "profile" {
                        if let Some(pid) = target_profile_id {
                            if !guard.profiles().iter().any(|p| p.id == pid) {
                                return Err(ApiError::new(
                                    StatusCode::CONFLICT,
                                    "target profile was deleted before rule could be persisted",
                                ));
                            }
                        }
                        guard.add_session_auto_approve_tool(session_id, &rule)?;
                        if let Some(pid) = target_profile_id {
                            guard
                                .add_profile_auto_approve_tool(pid, &rule)
                                .ok_or_else(|| {
                                    ApiError::new(
                                        StatusCode::CONFLICT,
                                        "target profile was deleted before rule could be persisted",
                                    )
                                })?;
                        }
                    } else if scope == "role" {
                        let rid = target_role_id.ok_or_else(|| {
                            ApiError::new(
                                StatusCode::BAD_REQUEST,
                                "grant_role_id is required when granting a role-level rule",
                            )
                        })?;
                        if guard.permission_role(rid).is_none() {
                            return Err(ApiError::new(
                                StatusCode::CONFLICT,
                                "target permission role was deleted before rule could be persisted",
                            ));
                        }
                        let (_, role_affected) = guard
                            .add_role_auto_approve_tool(rid, &rule)
                            .map_err(|_| {
                                ApiError::new(
                                    StatusCode::CONFLICT,
                                    "target permission role was deleted before rule could be persisted",
                                )
                            })?;
                        let session_has_role = guard
                            .sessions()
                            .iter()
                            .find(|s| s.id == session_id)
                            .is_some_and(|s| s.permission_role_ids.contains(&rid));
                        if !session_has_role {
                            guard.add_session_auto_approve_tool(session_id, &rule)?;
                        }
                        for sid in role_affected {
                            if !affected_sessions.contains(&sid) {
                                affected_sessions.push(sid);
                            }
                        }
                    } else {
                        guard.add_session_auto_approve_tool(session_id, &rule)?;
                    }
                    let mut updates = Vec::with_capacity(affected_sessions.len());
                    for sid in affected_sessions {
                        if let Some(effective) = guard.effective_session_auto_approve_tools(sid) {
                            let rev = rev_counter
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                                .saturating_add(1);
                            updates.push((sid, effective, rev));
                        }
                    }
                    Ok(updates)
                },
            )
            .await?;
        super::roles::propagate_effective_rules(&app, updates).await;
        app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(serde::Deserialize)]
pub struct PolicyEvaluateRequest {
    pub command: String,
    #[serde(default)]
    pub rules: Vec<String>,
    #[serde(default)]
    pub role_ids: Vec<Uuid>,
    #[serde(default)]
    pub session_cwd: Option<String>,
}

#[derive(serde::Serialize)]
pub struct PolicyEvaluateResponse {
    #[serde(flatten)]
    pub trace: cockpit_core::shell_policy::ShellEvalTrace,
    pub matched_source: Option<String>,
}

pub async fn post_acp_policy_evaluate(
    State(app): State<Arc<AppState>>,
    Json(req): Json<PolicyEvaluateRequest>,
) -> Result<Json<PolicyEvaluateResponse>, ApiError> {
    let role_ids =
        cockpit_core::dedup_role_ids(req.role_ids.into_iter().map(cockpit_core::RoleId).collect());
    let direct_rules = req.rules;
    let (effective_rules, rule_sources) = app
        .read_state_async(move |guard| {
            let mut sources: Vec<(String, String)> = Vec::new();
            let mut role_rule_lists: Vec<Vec<String>> = Vec::with_capacity(role_ids.len());
            for rid in &role_ids {
                if let Some(role) = guard.permission_role(*rid) {
                    let label = format!("Role: {}", role.name);
                    for r in cockpit_core::normalize_effective_rules(role.rules.clone()) {
                        sources.push((r.clone(), label.clone()));
                    }
                    role_rule_lists.push(role.rules.clone());
                }
            }
            for r in cockpit_core::normalize_effective_rules(direct_rules.clone()) {
                sources.push((r, "Direct rule".to_owned()));
            }
            let mut all_slices: Vec<&[String]> =
                role_rule_lists.iter().map(Vec::as_slice).collect();
            all_slices.push(direct_rules.as_slice());
            let effective = cockpit_core::merge_effective_rules(&all_slices);
            (effective, sources)
        })
        .await?;
    let trace = cockpit_core::shell_policy::trace_shell_command(
        &req.command,
        &effective_rules,
        req.session_cwd.as_deref(),
    );
    let matched_source = trace.matched_rule.as_deref().and_then(|matched| {
        let mut labels: Vec<String> = Vec::new();
        for (rule, label) in &rule_sources {
            if rule == matched && !labels.contains(label) {
                labels.push(label.clone());
            }
        }
        if labels.is_empty() {
            None
        } else {
            Some(labels.join(", "))
        }
    });
    Ok(Json(PolicyEvaluateResponse {
        trace,
        matched_source,
    }))
}

pub async fn post_acp_config(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<AcpConfigUpdate>,
) -> Result<Json<AcpSnapshot>, ApiError> {
    let session_id = SessionId(raw_id);
    let handle = resolve_live_acp_handle(&app, session_id).await?;
    handle
        .apply_config(req.clone())
        .await
        .map_err(map_acp_error)?;
    let snapshot = handle.snapshot().await;
    let thought_level = if req.config_id.as_deref() == Some("thought_level") {
        req.value.clone()
    } else {
        None
    };
    let model = req.model_id.clone().or(snapshot.current_model.clone());
    let mode = req.mode_id.clone().or(snapshot.current_mode.clone());
    let _ = app
        .mutate_and_save_async(move |guard| {
            guard.update_session_acp_config(session_id, model, mode, thought_level)
        })
        .await;
    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
    Ok(Json(snapshot))
}

pub async fn post_acp_load(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<AcpLoadSessionRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session_id = SessionId(raw_id);
    let handle = resolve_live_acp_handle(&app, session_id).await?;
    let loaded_id = handle
        .load_session(req.acp_session_id.trim().to_owned())
        .await
        .map_err(map_acp_error)?;
    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
    Ok(Json(serde_json::json!({
        "ok": true,
        "acp_session_id": loaded_id
    })))
}

pub async fn get_acp_sessions(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let handle = resolve_live_acp_handle(&app, SessionId(raw_id)).await?;
    let list = handle.list_agent_sessions().await.map_err(map_acp_error)?;
    Ok(Json(list))
}

#[derive(serde::Serialize)]
pub struct GlobalPendingPermissionView {
    pub session_id: Uuid,
    pub session_name: String,
    pub permission: PendingPermissionView,
}

#[derive(serde::Serialize)]
pub struct GlobalPendingPermissionsResponse {
    pub permissions: Vec<GlobalPendingPermissionView>,
}

pub async fn get_acp_permissions(
    State(app): State<Arc<AppState>>,
) -> Result<Json<GlobalPendingPermissionsResponse>, ApiError> {
    let live_ids = app.acp.live_session_ids().await;
    if live_ids.is_empty() {
        return Ok(Json(GlobalPendingPermissionsResponse {
            permissions: Vec::new(),
        }));
    }
    let session_names: HashMap<SessionId, String> = app
        .read_state_async(move |guard| {
            guard
                .sessions()
                .iter()
                .map(|s| (s.id, s.name.clone()))
                .collect()
        })
        .await?;
    let mut permissions = Vec::new();
    for sid in live_ids {
        let Some(handle) = app.acp.get(sid).await else {
            continue;
        };
        let session_name = session_names
            .get(&sid)
            .cloned()
            .unwrap_or_else(|| "ACP Session".to_owned());
        let snapshot = handle.snapshot().await;
        for permission in snapshot.pending_permissions {
            permissions.push(GlobalPendingPermissionView {
                session_id: sid.0,
                session_name: session_name.clone(),
                permission,
            });
        }
    }
    permissions.sort_by(|a, b| {
        a.session_name
            .to_lowercase()
            .cmp(&b.session_name.to_lowercase())
            .then_with(|| a.permission.id.cmp(&b.permission.id))
    });
    Ok(Json(GlobalPendingPermissionsResponse { permissions }))
}
