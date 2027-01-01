//! Shared application state for `cockpitd`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};

use cockpit_core::{
    acp_next_attention, AttentionState, CockpitState, SessionId, ViewportGeometry, ViewportLease,
    WorkspaceId,
};
use cockpit_session::{AtomicStateStore, SessionRuntime, StateStoreError};
use tokio::sync::{broadcast, watch};

use crate::browser::BrowserManager;
use crate::plugins::PluginLocks;

/// Unspoofable listener-level ingress channel attached via Axum `Extension` per listener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngressChannel {
    /// Arrived on the loopback `127.0.0.1` listener (local host browser).
    Loopback,
    /// Arrived on the Home LAN HTTPS listener (`<private-lan-ip>:<lan-port>`).
    HomeLan,
    /// Arrived on the dedicated `remote-ingress.sock` Unix socket (external tunnel/proxy).
    RemoteProxy,
}

/// Pre-auth `lan_session_epoch` watch receiver attached by `enforce_channel_auth` for `HomeLan`.
#[derive(Clone)]
pub struct LanRevokeRx(pub watch::Receiver<u64>);

/// Independent authentication & ingress configuration for Remote Proxy plugins and Home LAN HTTPS.
#[derive(Debug, Clone, Default)]
pub struct AuthConfig {
    /// When `Some`, `RemoteProxy` (`remote-ingress.sock`) requests must carry `Tailscale-User-Login` matching this user.
    pub remote_allowed_user: Option<String>,
    /// When `Some`, Home LAN HTTPS requests must present a signed `__Host-cockpit_lan` cookie.
    pub lan_auth: Option<crate::lan::LanAuthCredentials>,
    /// Advertised Home LAN HTTPS URL (e.g. `https://192.168.1.42:7443`) when LAN mode is active.
    pub lan_url: Option<String>,
    /// Pinned home router gateway MAC when LAN mode is active.
    pub gateway_mac: Option<String>,
}

/// Error returned when a `CockpitState` read lock is poisoned or task fails.
#[derive(Debug, Clone, Copy)]
pub struct StateLockError;

/// Error returned by transactional [`AppState::mutate_and_save_async`].
#[derive(Debug)]
pub enum StateMutateError<E> {
    LockPoisoned,
    Action(E),
    Store(StateStoreError),
}

/// Error returned by [`AppState::with_runtime_async`].
#[derive(Debug)]
pub enum RuntimeTaskError<E> {
    LockPoisoned,
    TaskFailed,
    Action(E),
}

/// Per-peer brute-force throttle entry for `POST /api/v1/auth/pair`.
#[derive(Debug, Default)]
pub struct PeerThrottleState {
    pub failed_attempts: u32,
    pub lockout_level: u32,
    pub locked_until: Option<tokio::time::Instant>,
}

/// Bounded per-IP brute-force throttle for `POST /api/v1/auth/pair`.
#[derive(Debug, Default)]
pub struct LanPairThrottle {
    pub peers: HashMap<std::net::IpAddr, PeerThrottleState>,
}

/// Shared daemon state injected into Axum handlers.
pub struct AppState {
    pub state: Arc<Mutex<CockpitState>>,
    pub runtime: Arc<Mutex<Box<dyn SessionRuntime + Send>>>,
    pub store: AtomicStateStore,
    pub leases: Mutex<HashMap<SessionId, ViewportLease>>,
    pub auth: RwLock<AuthConfig>,
    /// Reflects whether the Home LAN HTTPS listener is currently bound and healthy.
    pub lan_active: Arc<AtomicBool>,
    /// Cancellation sender for the currently running Home LAN HTTPS listener (if any).
    pub lan_shutdown_tx: Mutex<Option<watch::Sender<bool>>>,
    /// Monotonic epoch incremented on LAN teardown or password rotation to close active LAN WS/SSE streams.
    pub lan_session_epoch: watch::Sender<u64>,
    /// Per-plugin single-flight lock registry.
    pub plugin_locks: PluginLocks,
    /// Broadcast channel for real-time cross-client SSE events (e.g. `file_changed`).
    pub events_tx: broadcast::Sender<String>,
    /// Lazy-spawned host Chrome CDP manager for `BrowsingContext` Web Tabs.
    pub browser: Arc<BrowserManager>,
    /// Ephemeral per-session restore warnings (e.g. reopened fresh without a captured ID).
    pub restore_warnings: Mutex<HashMap<SessionId, String>>,
    /// Global brute-force lockout state for LAN password pairing.
    pub lan_pair_throttle: Mutex<LanPairThrottle>,
    /// Caps concurrent Argon2id verifications on `/api/v1/auth/pair` to prevent CPU/RAM DoS.
    pub lan_pair_semaphore: Arc<tokio::sync::Semaphore>,
    /// Loopback port.
    pub loopback_port: u16,
    /// Seconds of inactivity after `Working` before a session transitions to `Idle`.
    pub idle_threshold_secs: u64,
    /// Dedicated XDG cache directory for per-session versioned Whiteboards.
    pub whiteboard_cache_dir: PathBuf,
    /// Single-flight lock serializing Whiteboard cache writes and GC.
    pub whiteboard_lock: Mutex<()>,
    /// Decoupled persisted archive store (`archives.json`).
    pub archives: Arc<Mutex<crate::archive::ArchiveStore>>,
    /// Persisted VAPID keypair + Web Push subscriptions (`vapid.json`, `push_subscriptions.json`).
    pub push: Arc<Mutex<crate::push::PushStore>>,
    /// Per-session single-flight locks serializing suspend/resume/archive/delete transitions.
    pub lifecycle_locks: Mutex<HashMap<SessionId, std::sync::Weak<tokio::sync::Mutex<()>>>>,
    /// Per-(session, attention_state) cooldown timestamps preventing rapid repeat notifications.
    pub last_notified: Mutex<HashMap<(SessionId, AttentionState), std::time::Instant>>,
    pub acp: Arc<cockpit_acp::AcpRuntime>,
    pub cap: Arc<crate::cap::CapRegistry>,
    pub transcripts_dir: PathBuf,
    pub permission_notified: Mutex<HashSet<uuid::Uuid>>,
    pub auto_approve_rev: Arc<std::sync::atomic::AtomicU64>,
    pub static_dir: Option<PathBuf>,
}

fn read_idle_threshold_secs() -> u64 {
    std::env::var("COCKPIT_IDLE_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(30, |v| v.max(1))
}

impl AppState {
    pub fn new(
        initial_state: CockpitState,
        runtime: Box<dyn SessionRuntime + Send>,
        store: AtomicStateStore,
        auth: AuthConfig,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(128);
        let (lan_session_epoch, _) = watch::channel(0_u64);
        let whiteboard_cache_dir = crate::paths::whiteboard_cache_dir().unwrap_or_else(|| {
            store
                .path()
                .parent()
                .map_or_else(|| PathBuf::from("."), PathBuf::from)
                .join("whiteboards-cache")
        });
        let state_dir = store
            .path()
            .parent()
            .map_or_else(|| PathBuf::from("."), PathBuf::from);
        let archives = Arc::new(Mutex::new(crate::archive::ArchiveStore::load(
            state_dir.join("archives.json"),
        )));
        let transcripts_dir = state_dir.join("acp-transcripts");
        let acp = Arc::new(cockpit_acp::AcpRuntime::new(transcripts_dir.clone(), None));
        let cap = Arc::new(crate::cap::CapRegistry::new(crate::paths::cap_runtime_dir()));
        let push = Arc::new(Mutex::new(crate::push::PushStore::load(state_dir)));
        Self {
            state: Arc::new(Mutex::new(initial_state)),
            runtime: Arc::new(Mutex::new(runtime)),
            store,
            leases: Mutex::new(HashMap::new()),
            auth: RwLock::new(auth),
            lan_active: Arc::new(AtomicBool::new(false)),
            lan_shutdown_tx: Mutex::new(None),
            lan_session_epoch,
            plugin_locks: PluginLocks::default(),
            events_tx,
            browser: Arc::new(BrowserManager::new()),
            restore_warnings: Mutex::new(HashMap::new()),
            lan_pair_throttle: Mutex::new(LanPairThrottle::default()),
            lan_pair_semaphore: Arc::new(tokio::sync::Semaphore::new(2)),
            loopback_port: 7000,
            idle_threshold_secs: read_idle_threshold_secs(),
            whiteboard_cache_dir,
            whiteboard_lock: Mutex::new(()),
            archives,
            push,
            lifecycle_locks: Mutex::new(HashMap::new()),
            last_notified: Mutex::new(HashMap::new()),
            acp,
            cap,
            transcripts_dir,
            permission_notified: Mutex::new(HashSet::new()),
            auto_approve_rev: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            static_dir: crate::paths::resolve_static_dir(),
        }
    }

    /// Returns a per-session async mutex serializing concurrent lifecycle transitions.
    #[must_use]
    pub fn session_lifecycle_lock(&self, id: SessionId) -> Arc<tokio::sync::Mutex<()>> {
        if let Ok(mut map) = self.lifecycle_locks.lock() {
            if map.len() > 64 {
                map.retain(|_, w| w.strong_count() > 0);
            }
            if let Some(existing) = map.get(&id).and_then(std::sync::Weak::upgrade) {
                return existing;
            }
            let fresh = Arc::new(tokio::sync::Mutex::new(()));
            map.insert(id, Arc::downgrade(&fresh));
            return fresh;
        }
        Arc::new(tokio::sync::Mutex::new(()))
    }

    /// Removes ephemeral per-session entries across leases, restore warnings, cooldowns, and dead weak locks.
    pub fn cleanup_ephemeral_session_maps(&self, ids: &[SessionId]) {
        if ids.is_empty() {
            return;
        }
        if let Ok(mut leases) = self.leases.lock() {
            for sid in ids {
                leases.remove(sid);
            }
        }
        if let Ok(mut warnings) = self.restore_warnings.lock() {
            for sid in ids {
                warnings.remove(sid);
            }
        }
        if let Ok(mut notified) = self.last_notified.lock() {
            notified.retain(|(sid, _), _| !ids.contains(sid));
        }
        if let Ok(mut locks) = self.lifecycle_locks.lock() {
            locks.retain(|sid, w| !ids.contains(sid) && w.strong_count() > 0);
        }
        self.cap.unbind_sessions(ids);
    }

    #[must_use]
    pub fn with_cap_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.cap = Arc::new(crate::cap::CapRegistry::new(dir));
        self
    }

    #[must_use]
    pub fn with_static_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.static_dir = dir;
        self
    }

    #[must_use]
    pub fn with_acp_shim(self, shim_dir: PathBuf, shim_exe: PathBuf) -> Self {
        self.acp.set_shim(shim_dir, shim_exe);
        self
    }

    /// Overrides the Whiteboard cache root (used by hermetic integration tests).
    #[must_use]
    pub fn with_whiteboard_cache_dir(mut self, dir: PathBuf) -> Self {
        self.whiteboard_cache_dir = dir;
        self
    }

    #[must_use]
    pub fn with_transcripts_dir(mut self, dir: PathBuf) -> Self {
        self.transcripts_dir = dir.clone();
        self.acp = Arc::new(cockpit_acp::AcpRuntime::new(dir, None));
        self
    }

    pub fn attach_acp_bridge(self: &Arc<Self>) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<cockpit_acp::AcpNotifyEvent>();
        let weak_app = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let Some(worker_app) = weak_app.upgrade() else {
                    break;
                };
                match event {
                    cockpit_acp::AcpNotifyEvent::ResumeIdUpdated {
                        session_id,
                        acp_session_id,
                    } => {
                        if let Err(err) = worker_app
                            .mutate_and_save_async(
                                move |guard| -> Result<(), cockpit_core::DomainError> {
                                    guard
                                        .update_session_runtime_tracking(
                                            session_id,
                                            None,
                                            Some(acp_session_id),
                                        )
                                        .map(|_| ())
                                },
                            )
                            .await
                        {
                            tracing::error!(
                                session_id = ?session_id,
                                error = ?err,
                                "failed to persist ACP resume_id update"
                            );
                        }
                    }
                    cockpit_acp::AcpNotifyEvent::Lifecycle { session_id, signal } => {
                        let current = worker_app
                            .read_state_async(move |guard| {
                                guard
                                    .sessions()
                                    .iter()
                                    .find(|s| s.id == session_id)
                                    .map(|s| s.attention)
                            })
                            .await
                            .ok()
                            .flatten();
                        if let Some(current_state) = current {
                            let next = acp_next_attention(current_state, signal);
                            if next != current_state {
                                let _ = worker_app
                                    .update_session_attention_async(session_id, next)
                                    .await;
                            }
                        }
                        if matches!(
                            signal,
                            cockpit_core::AcpLifecycleSignal::ProcessExited { .. }
                        ) {
                            let should_mark_exited = worker_app
                                .read_state_async(move |guard| {
                                    guard
                                        .sessions()
                                        .iter()
                                        .find(|s| s.id == session_id)
                                        .is_some_and(|s| {
                                            s.parent_session_id.is_some()
                                                && s.spawn_state
                                                    != Some(cockpit_core::SpawnState::Exited)
                                        })
                                })
                                .await
                                .unwrap_or(false);
                            if should_mark_exited {
                                worker_app.cap.clear_idle_tracker(session_id);
                                let _ = worker_app
                                    .mutate_and_save_async(move |staged| {
                                        staged.set_session_spawn_state(
                                            session_id,
                                            Some(cockpit_core::SpawnState::Exited),
                                        )
                                    })
                                    .await;
                                worker_app.emit_event(
                                    serde_json::json!({ "type": "state_changed" }).to_string(),
                                );
                            }
                        }
                    }
                    cockpit_acp::AcpNotifyEvent::PermissionRequested {
                        session_id,
                        permission_id,
                        title,
                    } => {
                        let first_time = match worker_app.permission_notified.lock() {
                            Ok(mut set) => {
                                if set.len() >= 512 {
                                    set.clear();
                                }
                                set.insert(permission_id)
                            }
                            Err(_) => false,
                        };
                        if !first_time {
                            continue;
                        }
                        let meta = worker_app
                            .read_state_async(move |guard| {
                                guard
                                    .sessions()
                                    .iter()
                                    .find(|s| s.id == session_id)
                                    .map(|s| (s.workspace_id, s.name.clone(), s.notify_on.clone()))
                            })
                            .await
                            .ok()
                            .flatten();
                        if let Some((workspace_id, name, notify_on)) = meta {
                            let should_notify = notify_on.contains(&AttentionState::NeedsInput);
                            let payload = serde_json::json!({
                                "type": "acp_permission_requested",
                                "session_id": session_id,
                                "workspace_id": workspace_id,
                                "name": name,
                                "permission_id": permission_id,
                                "title": title,
                                "should_notify": should_notify,
                            });
                            worker_app.emit_event(payload.to_string());
                            let _ = worker_app
                                .update_session_attention_async(
                                    session_id,
                                    AttentionState::NeedsInput,
                                )
                                .await;
                            if should_notify {
                                if let Some(handle) = worker_app.acp.get(session_id).await {
                                    if let Some(perm) = handle
                                        .snapshot()
                                        .await
                                        .pending_permissions
                                        .into_iter()
                                        .find(|p| p.id == permission_id)
                                    {
                                        let push_store = Arc::clone(&worker_app.push);
                                        let options = perm.options;
                                        tokio::spawn(async move {
                                            crate::push::dispatch_permission_push(
                                                push_store,
                                                session_id,
                                                name,
                                                permission_id,
                                                Some(title),
                                                options,
                                            )
                                            .await;
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let cb: cockpit_acp::actor::AcpNotifyCallback = Arc::new(move |event| {
            let _ = tx.send(event);
        });
        self.acp.set_notify_callback(Some(cb));
    }

    /// Broadcasts a JSON-encoded event to all connected SSE clients (best-effort, non-blocking).
    pub fn emit_event(&self, payload: String) {
        let _ = self.events_tx.send(payload);
    }

    /// Bumps `lan_session_epoch` so active `HomeLan` WebSocket and SSE streams disconnect immediately.
    pub fn revoke_lan_sessions(&self) {
        self.lan_session_epoch
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
    }

    /// Updates `session_id`'s `AttentionState` on Tokio's blocking pool and emits a `session_attention` SSE event if changed.
    pub async fn update_session_attention_async(
        &self,
        session_id: SessionId,
        attention: AttentionState,
    ) -> Result<Option<AttentionState>, StateMutateError<cockpit_core::DomainError>> {
        self.update_session_attention_with_origin_async(session_id, attention, false)
            .await
    }

    /// Updates `session_id`'s `AttentionState` with explicit bell-origin handling for `Idle` notifications.
    pub async fn update_session_attention_with_origin_async(
        &self,
        session_id: SessionId,
        attention: AttentionState,
        from_bell: bool,
    ) -> Result<Option<AttentionState>, StateMutateError<cockpit_core::DomainError>> {
        let state = Arc::clone(&self.state);
        let transition: Option<(WorkspaceId, String, AttentionState, bool)> =
            tokio::task::spawn_blocking(move || {
                let mut guard = state.lock().map_err(|_| StateMutateError::LockPoisoned)?;
                let Some((workspace_id, name, current_attention, notify_on)) = guard
                    .sessions()
                    .iter()
                    .find(|s| s.id == session_id)
                    .map(|s| {
                        (
                            s.workspace_id,
                            s.name.clone(),
                            s.attention,
                            s.notify_on.clone(),
                        )
                    })
                else {
                    return Err(StateMutateError::Action(
                        cockpit_core::DomainError::SessionNotFound {
                            session: session_id,
                        },
                    ));
                };
                if from_bell
                    && matches!(attention, AttentionState::Idle | AttentionState::NeedsInput)
                    && current_attention == attention
                {
                    let should_notify = notify_on.contains(&attention);
                    return Ok(Some((workspace_id, name, current_attention, should_notify)));
                }
                Ok(guard
                    .set_session_attention(session_id, attention)
                    .map_err(StateMutateError::Action)?
                    .map(|previous| {
                        let should_notify = match attention {
                            AttentionState::NeedsInput => {
                                notify_on.contains(&AttentionState::NeedsInput)
                            }
                            AttentionState::Idle => {
                                (previous == AttentionState::Working || from_bell)
                                    && notify_on.contains(&AttentionState::Idle)
                            }
                            AttentionState::Working => notify_on.contains(&AttentionState::Working),
                            AttentionState::Errored => notify_on.contains(&AttentionState::Errored),
                            AttentionState::ReadyForReview => false,
                        };
                        (workspace_id, name, previous, should_notify)
                    }))
            })
            .await
            .map_err(|_| StateMutateError::LockPoisoned)??;

        if let Some((workspace_id, name, previous, mut should_notify)) = transition {
            if should_notify {
                const NOTIFICATION_COOLDOWN: std::time::Duration =
                    std::time::Duration::from_secs(30);
                if let Ok(mut map) = self.last_notified.lock() {
                    let now = std::time::Instant::now();
                    if map.get(&(session_id, attention)).is_some_and(|prev_at| {
                        now.saturating_duration_since(*prev_at) < NOTIFICATION_COOLDOWN
                    }) {
                        should_notify = false;
                    } else {
                        map.insert((session_id, attention), now);
                    }
                }
            }
            let payload = serde_json::json!({
                "type": "session_attention",
                "session_id": session_id,
                "workspace_id": workspace_id,
                "name": name,
                "attention": attention,
                "previous": previous,
                "should_notify": should_notify,
            });
            self.emit_event(payload.to_string());
            if should_notify {
                let push_store = Arc::clone(&self.push);
                tokio::spawn(async move {
                    crate::push::dispatch_attention_push(push_store, session_id, name, attention)
                        .await;
                });
            }
            return Ok(Some(previous));
        }
        Ok(None)
    }

    pub fn with_loopback_port(mut self, port: u16) -> Self {
        self.loopback_port = port;
        self
    }

    /// Snapshots the current auth config safely.
    #[must_use]
    pub fn auth_snapshot(&self) -> AuthConfig {
        self.auth.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// Returns a default 120x40 geometry for newly initialized leases.
    pub fn default_geometry() -> Result<ViewportGeometry, cockpit_core::DomainError> {
        ViewportGeometry::new(120, 40)
    }

    /// Async wrapper around `CockpitState` read access on Tokio's blocking thread pool.
    pub async fn read_state_async<T: Send + 'static>(
        &self,
        f: impl FnOnce(&CockpitState) -> T + Send + 'static,
    ) -> Result<T, StateLockError> {
        let state = Arc::clone(&self.state);
        tokio::task::spawn_blocking(move || {
            let guard = state.lock().map_err(|_| StateLockError)?;
            Ok(f(&guard))
        })
        .await
        .map_err(|_| StateLockError)?
    }

    /// Async wrapper around `CockpitState::mutate_and_save` that offloads `fsync` + `rename`
    /// onto Tokio's blocking thread pool.
    pub async fn mutate_and_save_async<T: Send + 'static, E: Send + 'static>(
        &self,
        f: impl FnOnce(&mut CockpitState) -> Result<T, E> + Send + 'static,
    ) -> Result<T, StateMutateError<E>> {
        let state = Arc::clone(&self.state);
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = state.lock().map_err(|_| StateMutateError::LockPoisoned)?;
            let mut staged = guard.clone();
            let outcome = f(&mut staged).map_err(StateMutateError::Action)?;
            store.save(&staged).map_err(StateMutateError::Store)?;
            *guard = staged;
            Ok(outcome)
        })
        .await
        .map_err(|_| StateMutateError::LockPoisoned)?
    }

    /// Runs a synchronous `SessionRuntime` operation on Tokio's blocking thread pool.
    pub async fn with_runtime_async<T: Send + 'static, E: Send + 'static>(
        &self,
        f: impl FnOnce(&mut dyn SessionRuntime) -> Result<T, E> + Send + 'static,
    ) -> Result<T, RuntimeTaskError<E>> {
        let runtime = Arc::clone(&self.runtime);
        tokio::task::spawn_blocking(move || {
            let mut guard = runtime.lock().map_err(|_| RuntimeTaskError::LockPoisoned)?;
            f(&mut **guard).map_err(RuntimeTaskError::Action)
        })
        .await
        .map_err(|_| RuntimeTaskError::TaskFailed)?
    }
}
