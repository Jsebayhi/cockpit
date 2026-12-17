//! REST and WebSocket API handlers for `cockpitd`.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Path as AxumPath, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use cockpit_core::{
    BrowsingContext, BrowsingContextId, ClientId, NavigationContext, NavigationContextId, PluginId,
    PluginSnapshot, ProfileId, SessionId, SessionMetadata, SessionProfile, Tab, TabId, TabKind,
    ViewportGeometry, ViewportLease, Workspace, WorkspaceId,
};
use cockpit_session::SessionLaunchConfig;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::files::{
    create_directory_multi, create_file_multi, delete_path_multi, duplicate_file_multi,
    head_raw_media_multi, list_directory_multi, list_workspace_file_index, read_file_view_multi,
    read_raw_media_multi, rename_path_multi, upload_file_multi, write_file_atomic_multi,
    write_raw_png_multi, FileApiError,
};
use crate::state::{AppState, IngressChannel};

/// Structured JSON API error response.
#[derive(Debug, Serialize)]
pub struct ApiErrorBody {
    pub error: String,
}

pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ApiErrorBody {
                error: self.message,
            }),
        )
            .into_response()
    }
}

impl From<FileApiError> for ApiError {
    fn from(err: FileApiError) -> Self {
        let status = match err {
            FileApiError::PathTraversal(_) => StatusCode::FORBIDDEN,
            FileApiError::NotFound(_) => StatusCode::NOT_FOUND,
            FileApiError::InvalidPath(_) => StatusCode::BAD_REQUEST,
            FileApiError::AlreadyExists(_) => StatusCode::CONFLICT,
            FileApiError::FileTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            FileApiError::UnsupportedMediaType(_) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            FileApiError::Conflict { .. } => StatusCode::CONFLICT,
            FileApiError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(status, err.to_string())
    }
}

/// Extracts `host[:port]` authority from an `Origin` header (`http://...` or `https://...`).
fn extract_origin_authority(origin: &str) -> Option<&str> {
    let rest = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))?;
    let authority = rest.split('/').next()?;
    if authority.is_empty() {
        None
    } else {
        Some(authority)
    }
}

/// Rejects cross-origin browser requests and WebSocket upgrades (CSWSH / CSRF protection).
pub fn check_same_origin(headers: &HeaderMap) -> Result<(), ApiError> {
    check_same_origin_for_channel(headers, IngressChannel::Loopback)
}

fn is_loopback_host(host: &str) -> bool {
    let bare = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().map(|v| format!("[{v}]"))
    } else {
        host.split(':').next().map(str::to_owned)
    };
    matches!(
        bare.as_deref().map(str::to_ascii_lowercase).as_deref(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    )
}

fn check_same_origin_for_channel(
    headers: &HeaderMap,
    channel: IngressChannel,
) -> Result<(), ApiError> {
    let Some(origin_val) = headers.get(axum::http::header::ORIGIN) else {
        return Ok(());
    };
    let origin = origin_val.to_str().unwrap_or_default();
    let Some(origin_authority) = extract_origin_authority(origin) else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Invalid Origin header",
        ));
    };
    let raw_host = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    // Tailscale Serve over a Unix socket sets `Host: localhost` and forwards the tailnet
    // authority in `X-Forwarded-Host`. Only trust `X-Forwarded-Host` on `RemoteProxy`.
    let effective_host = if channel == IngressChannel::RemoteProxy && is_loopback_host(raw_host) {
        headers
            .get("X-Forwarded-Host")
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
            .unwrap_or(raw_host)
    } else {
        raw_host
    };
    if effective_host.is_empty() || !origin_authority.eq_ignore_ascii_case(effective_host) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Cross-origin request rejected",
        ));
    }
    Ok(())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn extract_lan_token(headers: &HeaderMap) -> Option<&str> {
    if let Some(val) = headers
        .get("X-Cockpit-Lan-Token")
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    let cookie_hdr = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    for part in cookie_hdr.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim() == "__Host-cockpit_lan" || k.trim() == "cockpit_lan" {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed);
                }
            }
        }
    }
    None
}

/// Unspoofable listener-aware authentication check (never infers LAN vs Loopback from `Host`).
pub fn check_channel_auth(
    headers: &HeaderMap,
    channel: IngressChannel,
    state: &AppState,
) -> Result<(), ApiError> {
    check_same_origin_for_channel(headers, channel)?;
    let auth = state.auth_snapshot();

    match channel {
        IngressChannel::HomeLan => {
            let Some(expected_token) = &auth.lan_token else {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "LAN access is not enabled on this Cockpit instance",
                ));
            };
            let Some(provided) = extract_lan_token(headers) else {
                return Err(ApiError::new(
                    StatusCode::UNAUTHORIZED,
                    "LAN pairing required",
                ));
            };
            if !constant_time_eq(provided.as_bytes(), expected_token.as_bytes()) {
                return Err(ApiError::new(
                    StatusCode::UNAUTHORIZED,
                    "Invalid LAN pairing token",
                ));
            }
            Ok(())
        }
        IngressChannel::RemoteProxy => {
            let Some(expected_user) = auth
                .remote_allowed_user
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "Remote proxy access requires an allowed remote user to be configured",
                ));
            };
            // Trust ONLY `Tailscale-User-Login` (no `Remote-User` fallback) so tagged tailnet
            // nodes cannot spoof an unstripped secondary header.
            let Some(header_val) = headers.get("Tailscale-User-Login") else {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "Missing required Tailscale-User-Login header",
                ));
            };
            let actual = header_val.to_str().unwrap_or_default().trim();
            if !constant_time_eq(actual.as_bytes(), expected_user.as_bytes()) {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "Remote proxy identity is not authorized for this Cockpit instance",
                ));
            }
            Ok(())
        }
        IngressChannel::Loopback => {
            // Defend against DNS rebinding: if Host header is present on loopback,
            // it MUST target localhost / 127.0.0.1 / [::1].
            if let Some(host) = headers
                .get(axum::http::header::HOST)
                .and_then(|v| v.to_str().ok())
            {
                if !is_loopback_host(host) {
                    return Err(ApiError::new(
                        StatusCode::FORBIDDEN,
                        "Host header not allowed on loopback channel",
                    ));
                }
            }
            Ok(())
        }
    }
}

/// Remote proxy identity auth helper (for unit tests).
pub fn check_tailscale_auth(headers: &HeaderMap, state: &AppState) -> Result<(), ApiError> {
    check_channel_auth(headers, IngressChannel::RemoteProxy, state)
}

/// Router-level middleware enforcing unspoofable listener-tagged `IngressChannel` auth on all
/// protected routes (`/api/v1/*` except `/api/v1/auth/pair`).
pub async fn enforce_channel_auth(
    State(app): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let is_public = path == "/"
        || path == "/manifest.webmanifest"
        || path == "/icon.svg"
        || path == "/healthz"
        || path == "/api/v1/auth/pair";
    if !is_public {
        let Some(channel) = req.extensions().get::<IngressChannel>().copied() else {
            return ApiError::new(
                StatusCode::FORBIDDEN,
                "Missing ingress channel classification",
            )
            .into_response();
        };
        if let Err(err) = check_channel_auth(req.headers(), channel, &app) {
            return err.into_response();
        }
    }
    next.run(req).await
}

#[derive(Deserialize)]
pub struct PairLanRequest {
    pub token: String,
}

/// Exchanges a Home LAN pairing token for an `__Host-cockpit_lan` `HttpOnly; Secure; SameSite=Strict` cookie.
pub async fn pair_lan_client(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    Json(req): Json<PairLanRequest>,
) -> Result<Response, ApiError> {
    check_same_origin(&headers)?;
    let auth = app.auth_snapshot();
    let Some(expected) = &auth.lan_token else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "LAN access is not enabled on this Cockpit instance",
        ));
    };
    if !constant_time_eq(req.token.trim().as_bytes(), expected.as_bytes()) {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "Invalid LAN pairing token",
        ));
    }
    let cookie = format!(
        "__Host-cockpit_lan={}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=2592000",
        expected
    );
    let mut resp_headers = HeaderMap::new();
    let cookie_val = axum::http::HeaderValue::from_str(&cookie)
        .map_err(|_| ApiError::internal("invalid cookie value"))?;
    resp_headers.insert(axum::http::header::SET_COOKIE, cookie_val);
    resp_headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok((StatusCode::NO_CONTENT, resp_headers).into_response())
}

#[derive(Serialize)]
pub struct IngressStatusResponse {
    pub can_manage: bool,
    pub lan_enabled: bool,
    pub lan_url: Option<String>,
    pub lan_pairing_url: Option<String>,
    pub gateway_mac: Option<String>,
}

fn build_ingress_status(app: &AppState, channel: IngressChannel) -> IngressStatusResponse {
    let auth = app.auth_snapshot();
    let can_manage = matches!(
        channel,
        IngressChannel::Loopback | IngressChannel::RemoteProxy
    );
    let lan_enabled = app.lan_active.load(Ordering::SeqCst);
    let lan_url = if lan_enabled { auth.lan_url } else { None };
    let lan_pairing_url = if can_manage && lan_enabled {
        match (&lan_url, &auth.lan_token) {
            (Some(u), Some(tok)) => Some(format!("{u}/#pair={tok}")),
            _ => None,
        }
    } else {
        None
    };
    IngressStatusResponse {
        can_manage,
        lan_enabled,
        lan_url,
        lan_pairing_url,
        gateway_mac: if lan_enabled { auth.gateway_mac } else { None },
    }
}

pub async fn get_ingress_status(
    channel: Option<Extension<IngressChannel>>,
    State(app): State<Arc<AppState>>,
) -> Json<IngressStatusResponse> {
    let ch = channel
        .map(|Extension(c)| c)
        .unwrap_or(IngressChannel::HomeLan);
    Json(build_ingress_status(&app, ch))
}

#[derive(Deserialize)]
pub struct ToggleLanRequest {
    pub enabled: bool,
    pub port: Option<u16>,
}

pub async fn toggle_lan_ingress(
    channel: Option<Extension<IngressChannel>>,
    State(app): State<Arc<AppState>>,
    Json(req): Json<ToggleLanRequest>,
) -> Result<Json<IngressStatusResponse>, ApiError> {
    let Some(Extension(ch)) = channel else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Network ingress settings can only be changed from the host or authenticated VPN UI",
        ));
    };
    if !matches!(ch, IngressChannel::Loopback | IngressChannel::RemoteProxy) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Network ingress settings can only be changed from the host or authenticated VPN UI",
        ));
    }

    // Always stop any existing LAN listener first.
    if let Ok(mut tx_guard) = app.lan_shutdown_tx.lock() {
        if let Some(prev_tx) = tx_guard.take() {
            let _ = prev_tx.send(true);
        }
    }

    if !req.enabled {
        crate::lan::remove_lan_env();
        app.lan_active.store(false, Ordering::SeqCst);
        if let Ok(mut auth) = app.auth.write() {
            auth.lan_token = None;
            auth.lan_url = None;
            auth.gateway_mac = None;
        }
        return Ok(Json(build_ingress_status(&app, ch)));
    }

    let lan_port = req.port.unwrap_or(7443);
    if !(1024..=65534).contains(&lan_port) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "LAN port must be between 1024 and 65534",
        ));
    }
    let lan_ip = crate::lan::detect_primary_lan_ip().ok_or_else(|| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "Could not detect a private LAN IPv4 address on this host",
        )
    })?;
    let gateway_mac = crate::lan::detect_default_gateway_mac().ok_or_else(|| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "Could not detect default home router gateway MAC address",
        )
    })?;
    let cfg = crate::lan::LanConfig {
        lan_ip,
        lan_port,
        gateway_mac,
    };

    let state_dir = crate::lan::cockpit_state_dir()
        .map_err(|e| ApiError::internal(format!("state dir error: {e}")))?;
    let token = crate::lan::ensure_lan_pairing_token(&state_dir)
        .map_err(|e| ApiError::internal(format!("token error: {e}")))?;
    let hostname = std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "cockpit".to_owned());
    let acceptor = crate::lan::ensure_lan_tls_acceptor(&state_dir.join("tls"), lan_ip, &hostname)
        .map_err(|e| ApiError::internal(format!("TLS error: {e}")))?;
    crate::lan::write_lan_env(&cfg)
        .map_err(|e| ApiError::internal(format!("failed to persist lan.env: {e}")))?;

    let url = cfg.url();
    if let Ok(mut auth) = app.auth.write() {
        auth.lan_token = Some(token);
        auth.lan_url = Some(url);
        auth.gateway_mac = Some(gateway_mac.to_string());
    }

    let (tx, rx) = tokio::sync::watch::channel(false);
    if let Ok(mut tx_guard) = app.lan_shutdown_tx.lock() {
        *tx_guard = Some(tx);
    }

    let lan_router =
        crate::build_router(Arc::clone(&app)).layer(Extension(IngressChannel::HomeLan));
    let lan_active = Arc::clone(&app.lan_active);
    tokio::spawn(async move {
        crate::lan::serve_lan_https(cfg, acceptor, lan_router, lan_active, rx).await;
    });

    // Wait briefly for TcpListener::bind to mark `lan_active = true`.
    for _ in 0..10 {
        if app.lan_active.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }

    Ok(Json(build_ingress_status(&app, ch)))
}

#[derive(Deserialize)]
pub struct SetRemoteUserRequest {
    pub allowed_user: Option<String>,
}

#[derive(Serialize)]
pub struct SetRemoteUserResponse {
    pub remote_allowed_user: Option<String>,
}

/// Live zero-restart update of the allowed remote proxy identity (`~/.config/cockpit/remote.json`).
/// Strictly loopback-only (`403` on LAN or RemoteProxy).
pub async fn set_remote_user(
    channel: Option<Extension<IngressChannel>>,
    State(app): State<Arc<AppState>>,
    Json(req): Json<SetRemoteUserRequest>,
) -> Result<Json<SetRemoteUserResponse>, ApiError> {
    let Some(Extension(IngressChannel::Loopback)) = channel else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Allowed remote user can only be changed from the host/loopback UI",
        ));
    };
    let saved = crate::plugins::save_remote_allowed_user(req.allowed_user.as_deref())
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))?;
    if let Ok(mut auth) = app.auth.write() {
        auth.remote_allowed_user = saved.clone();
    }
    Ok(Json(SetRemoteUserResponse {
        remote_allowed_user: saved,
    }))
}

pub async fn list_plugins(channel: Option<Extension<IngressChannel>>) -> Json<Vec<PluginSnapshot>> {
    let can_manage = matches!(channel, Some(Extension(IngressChannel::Loopback)));
    Json(crate::plugins::list_plugin_snapshots(can_manage).await)
}

pub async fn start_plugin(
    channel: Option<Extension<IngressChannel>>,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<PluginSnapshot>, ApiError> {
    let Some(Extension(IngressChannel::Loopback)) = channel else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Plugins can only be started from the host/loopback UI",
        ));
    };
    let id =
        PluginId::new(raw_id).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let snap = crate::plugins::run_plugin_action(&app.plugin_locks, &id, "start", true)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(snap))
}

pub async fn stop_plugin(
    channel: Option<Extension<IngressChannel>>,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<PluginSnapshot>, ApiError> {
    let Some(Extension(IngressChannel::Loopback)) = channel else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Plugins can only be stopped from the host/loopback UI",
        ));
    };
    let id =
        PluginId::new(raw_id).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let snap = crate::plugins::run_plugin_action(&app.plugin_locks, &id, "stop", true)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(snap))
}

#[derive(Serialize)]
pub struct PluginLogsResponse {
    pub logs: String,
}

/// Reads recent `journalctl --user` logs for an installed plugin. Strictly loopback-only (`403` on LAN/RemoteProxy).
pub async fn get_plugin_logs(
    channel: Option<Extension<IngressChannel>>,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<Json<PluginLogsResponse>, ApiError> {
    let Some(Extension(IngressChannel::Loopback)) = channel else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Plugin logs can only be viewed from the host/loopback UI",
        ));
    };
    let id =
        PluginId::new(raw_id).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let logs = crate::plugins::read_plugin_logs(&id)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(PluginLogsResponse { logs }))
}

#[derive(Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub version: &'static str,
    pub git_sha: &'static str,
}

pub async fn healthz() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        git_sha: env!("COCKPIT_GIT_SHA"),
    })
}

#[derive(Serialize)]
pub struct SessionStatusView {
    #[serde(flatten)]
    pub metadata: SessionMetadata,
    pub alive: bool,
    pub navigation_context_id: Option<NavigationContextId>,
    pub navigation: Option<NavigationContext>,
}

#[derive(Serialize)]
pub struct StateSnapshotResponse {
    pub version: &'static str,
    pub git_sha: &'static str,
    pub lan_enabled: bool,
    pub lan_url: Option<String>,
    pub remote_allowed_user: Option<String>,
    pub workspaces: Vec<Workspace>,
    pub sessions: Vec<SessionStatusView>,
    pub active_session: Option<SessionId>,
    pub profiles: Vec<SessionProfile>,
    pub navigation_contexts: Vec<NavigationContext>,
    pub ambient_context: Option<NavigationContext>,
    pub ambient_contexts: HashMap<WorkspaceId, NavigationContext>,
    pub browsing_contexts: Vec<BrowsingContext>,
}

fn reap_exited_sessions(app: &AppState, live_names: &HashSet<String>) {
    let dead_ids: Vec<SessionId> = {
        let Ok(guard) = app.state.lock() else {
            return;
        };
        guard
            .sessions()
            .iter()
            .filter(|meta| !live_names.contains(&meta.tmux_target))
            .map(|meta| meta.id)
            .collect()
    };
    if dead_ids.is_empty() {
        return;
    }
    if let Ok(mut guard) = app.state.lock() {
        for sid in &dead_ids {
            let _ = guard.remove_session(*sid);
        }
        let _ = app.store.save(&guard);
    }
    if let Ok(mut leases) = app.leases.lock() {
        for sid in &dead_ids {
            leases.remove(sid);
        }
    }
}

pub async fn get_state(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
) -> Result<Json<StateSnapshotResponse>, ApiError> {
    let _ = &headers;

    let live_names_result: Option<HashSet<String>> = {
        let rt = app
            .runtime
            .lock()
            .map_err(|_| ApiError::internal("runtime lock poisoned"))?;
        rt.list_live_sessions()
            .ok()
            .map(|list| list.into_iter().map(|s| s.tmux_name).collect())
    };

    if let Some(live_names) = &live_names_result {
        reap_exited_sessions(&app, live_names);
    }
    let live_names = live_names_result.unwrap_or_default();

    let guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;

    let workspaces = guard.workspaces().to_vec();
    let profiles = guard.profiles().to_vec();
    let navigation_contexts = guard.saved_contexts().to_vec();
    let ambient_context = guard.ambient_context().cloned();
    let ambient_contexts = guard.ambient_contexts().clone();
    let browsing_contexts = guard.browsing_contexts().to_vec();
    let active_session = guard.registry().active_session();
    let sessions = guard
        .sessions()
        .iter()
        .map(|meta| SessionStatusView {
            metadata: meta.clone(),
            alive: live_names.contains(&meta.tmux_target),
            navigation_context_id: guard.session_context_id(meta.id),
            navigation: guard.effective_session_context(meta.id).cloned(),
        })
        .collect();

    let auth = app.auth_snapshot();
    let lan_enabled = app.lan_active.load(Ordering::SeqCst);
    Ok(Json(StateSnapshotResponse {
        version: env!("CARGO_PKG_VERSION"),
        git_sha: env!("COCKPIT_GIT_SHA"),
        lan_enabled,
        lan_url: if lan_enabled { auth.lan_url } else { None },
        remote_allowed_user: auth.remote_allowed_user,
        workspaces,
        sessions,
        active_session,
        profiles,
        navigation_contexts,
        ambient_context,
        ambient_contexts,
        browsing_contexts,
    }))
}

#[derive(Serialize)]
pub struct HostDirEntry {
    pub name: String,
    pub path: String,
    pub is_git_repo: bool,
}

#[derive(Serialize)]
pub struct BrowseDirsResponse {
    pub current: String,
    pub parent: Option<String>,
    pub directories: Vec<HostDirEntry>,
    pub shortcuts: Vec<HostDirEntry>,
}

pub async fn browse_host_dirs(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    Query(query): Query<PathQuery>,
) -> Result<Json<BrowseDirsResponse>, ApiError> {
    let _ = &headers;

    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/"));

    let requested = query
        .path
        .filter(|p| !p.trim().is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.clone());

    let canonical = std::fs::canonicalize(&requested)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid directory: {e}")))?;

    if !canonical.is_dir() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "path is not a directory",
        ));
    }

    let parent = canonical.parent().map(|p| p.display().to_string());
    let mut directories = Vec::new();
    let read_dir = std::fs::read_dir(&canonical)
        .map_err(|e| ApiError::new(StatusCode::FORBIDDEN, format!("cannot read directory: {e}")))?;

    for entry in read_dir.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let is_git_repo = path.join(".git").exists();
        directories.push(HostDirEntry {
            name,
            path: path.display().to_string(),
            is_git_repo,
        });
    }
    directories.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

    let mut shortcuts = Vec::new();
    if home.is_dir() {
        shortcuts.push(HostDirEntry {
            name: "Home".to_owned(),
            path: home.display().to_string(),
            is_git_repo: false,
        });
    }
    if let Ok(guard) = app.state.lock() {
        for ws in guard.workspaces() {
            shortcuts.push(HostDirEntry {
                name: ws.name().to_owned(),
                path: ws.root_path().to_owned(),
                is_git_repo: Path::new(ws.root_path()).join(".git").exists(),
            });
        }
    }

    Ok(Json(BrowseDirsResponse {
        current: canonical.display().to_string(),
        parent,
        directories,
        shortcuts,
    }))
}

#[derive(Deserialize)]
pub struct CreateWorkspaceRequest {
    pub name: String,
    pub root_path: String,
    #[serde(default)]
    pub extra_roots: Vec<String>,
}

pub async fn create_workspace(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    Json(req): Json<CreateWorkspaceRequest>,
) -> Result<(StatusCode, Json<Workspace>), ApiError> {
    let _ = &headers;

    let mut ws = Workspace::new(req.name, req.root_path)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;

    if !Path::new(ws.root_path()).is_dir() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("workspace directory '{}' does not exist", ws.root_path()),
        ));
    }

    for extra in req.extra_roots {
        let trimmed = extra.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !Path::new(trimmed).is_dir() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                format!("workspace directory '{trimmed}' does not exist"),
            ));
        }
        ws.add_root(trimmed)
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    }

    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    guard
        .add_workspace(ws.clone())
        .map_err(|e| ApiError::new(StatusCode::CONFLICT, e.to_string()))?;
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;

    Ok((StatusCode::CREATED, Json(ws)))
}

#[derive(Deserialize)]
pub struct WorkspaceRootRequest {
    pub path: String,
}

pub async fn add_workspace_root(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<WorkspaceRootRequest>,
) -> Result<Json<Workspace>, ApiError> {
    let _ = &headers;

    let trimmed = req.path.trim();
    if !Path::new(trimmed).is_dir() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("workspace directory '{trimmed}' does not exist"),
        ));
    }

    let ws_id = WorkspaceId(raw_id);
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    let ws = guard
        .find_workspace_mut(ws_id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
    ws.add_root(trimmed)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let updated = ws.clone();
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;

    Ok(Json(updated))
}

pub async fn remove_workspace_root(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<Workspace>, ApiError> {
    let _ = &headers;

    let target_path = query
        .path
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing 'path' query parameter"))?;
    let ws_id = WorkspaceId(raw_id);
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    let ws = guard
        .find_workspace_mut(ws_id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
    ws.remove_root(&target_path)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let updated = ws.clone();
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;

    Ok(Json(updated))
}

pub async fn delete_workspace(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let _ = &headers;
    let ws_id = WorkspaceId(raw_id);

    let session_ids: Vec<SessionId> = {
        let guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        guard
            .sessions()
            .iter()
            .filter(|s| s.workspace_id == ws_id)
            .map(|s| s.id)
            .collect()
    };

    if !session_ids.is_empty() {
        let mut rt = app
            .runtime
            .lock()
            .map_err(|_| ApiError::internal("runtime lock poisoned"))?;
        for sid in &session_ids {
            let _ = rt.terminate_session(*sid);
        }
    }

    let web_tabs_to_close: Vec<(BrowsingContextId, TabId)> = {
        let mut guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        let mut web_tabs = Vec::new();
        let collect_tabs = |nav: &cockpit_core::NavigationContext,
                            out: &mut Vec<(BrowsingContextId, TabId)>| {
            for t in nav.tabs() {
                if let TabKind::Web {
                    browsing_context_id,
                    ..
                } = &t.payload
                {
                    out.push((browsing_context_id.clone(), t.id));
                }
            }
        };
        if let Some(amb) = guard.ambient_context_for(ws_id) {
            collect_tabs(amb, &mut web_tabs);
        }
        for ctx in guard.saved_contexts() {
            if ctx.workspace_id() == ws_id {
                collect_tabs(ctx, &mut web_tabs);
            }
        }
        for sid in &session_ids {
            if let Some(nav) = guard.effective_session_context(*sid) {
                collect_tabs(nav, &mut web_tabs);
            }
        }
        guard
            .remove_workspace(ws_id)
            .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
        app.store
            .save(&guard)
            .map_err(|e| ApiError::internal(e.to_string()))?;
        web_tabs
    };

    for (bctx_id, tab_id) in web_tabs_to_close {
        app.browser.close_tab(&bctx_id, tab_id).await;
    }

    if let Ok(mut leases) = app.leases.lock() {
        for sid in &session_ids {
            leases.remove(sid);
        }
    }

    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct CreateSessionRequest {
    pub workspace_id: Uuid,
    pub name: String,
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    pub label: Option<String>,
    pub working_dir: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    pub mouse_mode: Option<bool>,
    pub navigation_context_id: Option<Uuid>,
    pub navigation_context_name: Option<String>,
}

#[derive(Serialize)]
pub struct CreateSessionResponse {
    pub session_id: SessionId,
    pub tmux_target: String,
}

pub async fn create_session(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    Json(req): Json<CreateSessionRequest>,
) -> Result<(StatusCode, Json<CreateSessionResponse>), ApiError> {
    let _ = &headers;

    if req.name.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "session name must not be empty",
        ));
    }

    let workspace_id = WorkspaceId(req.workspace_id);
    let requested_ctx_id = req.navigation_context_id.map(NavigationContextId);
    let workspace_root = {
        let guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        let ws = guard
            .find_workspace(workspace_id)
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
        if let Some(ctx_id) = requested_ctx_id {
            let Some(ctx) = guard.navigation_context(ctx_id) else {
                return Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    "navigation context not found",
                ));
            };
            if ctx.workspace_id() != workspace_id {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "navigation context belongs to a different workspace",
                ));
            }
        }
        std::path::PathBuf::from(ws.root_path())
    };

    let workspace_dir = match req.working_dir.as_deref().map(str::trim) {
        Some(custom) if !custom.is_empty() => {
            let p = std::path::PathBuf::from(custom);
            if !p.is_dir() {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    format!("working directory '{}' does not exist", p.display()),
                ));
            }
            p
        }
        _ => workspace_root,
    };

    let command_str = req.command.unwrap_or_default().trim().to_owned();
    let mut command_parts: Vec<String> =
        command_str.split_whitespace().map(str::to_owned).collect();
    for arg in &req.args {
        let trimmed = arg.trim();
        if !trimmed.is_empty() {
            command_parts.push(trimmed.to_owned());
        }
    }
    let display_cmd = if command_parts.is_empty() {
        "shell".to_owned()
    } else {
        command_parts.join(" ")
    };

    let mouse_mode = req.mouse_mode.unwrap_or(true);
    let session_id = SessionId::new();
    let geometry = AppState::default_geometry().map_err(|e| ApiError::internal(e.to_string()))?;

    {
        let mut rt = app
            .runtime
            .lock()
            .map_err(|_| ApiError::internal("runtime lock poisoned"))?;
        rt.launch_session(SessionLaunchConfig {
            session_id,
            workspace_dir,
            command: command_parts,
            geometry,
            env: req.env,
            mouse_mode,
        })
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    }

    let register_result: Result<(), ApiError> = (|| {
        let mut guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        let mut staged = guard.clone();
        let session_name = req.name.clone();
        staged
            .register_session(session_id, workspace_id, req.name, display_cmd)
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
        staged
            .set_session_options(session_id, req.label, mouse_mode)
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let ctx_id = match requested_ctx_id {
            Some(existing_id) => existing_id,
            None => {
                let ctx_name = req
                    .navigation_context_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| session_name.trim());
                staged
                    .create_navigation_context(ctx_name, workspace_id)
                    .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?
            }
        };
        staged
            .link_session_to_context(session_id, ctx_id)
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
        app.store
            .save(&staged)
            .map_err(|e| ApiError::internal(e.to_string()))?;
        *guard = staged;
        Ok(())
    })();

    if let Err(err) = register_result {
        if let Ok(mut rt) = app.runtime.lock() {
            let _ = rt.terminate_session(session_id);
        }
        return Err(err);
    }

    {
        let mut leases = app
            .leases
            .lock()
            .map_err(|_| ApiError::internal("lease lock poisoned"))?;
        leases.insert(session_id, ViewportLease::new(geometry));
    }

    Ok((
        StatusCode::CREATED,
        Json(CreateSessionResponse {
            session_id,
            tmux_target: session_id.tmux_name(),
        }),
    ))
}

pub async fn switch_session(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<Json<NavigationContext>, ApiError> {
    let _ = &headers;

    let session_id = SessionId(raw_id);
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    let _ = guard
        .registry_mut()
        .switch_session(session_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
    let ctx = guard
        .effective_session_context(session_id)
        .cloned()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "session context not found"))?;
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;

    Ok(Json(ctx))
}

#[derive(Deserialize)]
pub struct RenameSessionRequest {
    pub name: String,
}

pub async fn rename_session(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<RenameSessionRequest>,
) -> Result<StatusCode, ApiError> {
    let _ = &headers;

    let session_id = SessionId(raw_id);
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    guard
        .rename_session(session_id, req.name)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete_session(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let _ = &headers;

    let session_id = SessionId(raw_id);
    {
        let mut rt = app
            .runtime
            .lock()
            .map_err(|_| ApiError::internal("runtime lock poisoned"))?;
        let _ = rt.terminate_session(session_id);
    }
    {
        let mut guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        guard
            .remove_session(session_id)
            .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
        app.store
            .save(&guard)
            .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    {
        let mut leases = app
            .leases
            .lock()
            .map_err(|_| ApiError::internal("lease lock poisoned"))?;
        leases.remove(&session_id);
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_browsing_contexts(
    State(app): State<Arc<AppState>>,
) -> Result<Json<Vec<BrowsingContext>>, ApiError> {
    let guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    Ok(Json(guard.browsing_contexts().to_vec()))
}

#[derive(Deserialize)]
pub struct CreateBrowsingContextRequest {
    pub id: String,
    pub name: String,
    pub color: Option<String>,
}

pub async fn create_browsing_context(
    State(app): State<Arc<AppState>>,
    Json(req): Json<CreateBrowsingContextRequest>,
) -> Result<(StatusCode, Json<BrowsingContext>), ApiError> {
    let id = BrowsingContextId::new(req.id)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let ctx = BrowsingContext::new(id, req.name, req.color)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;

    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    guard
        .add_browsing_context(ctx.clone())
        .map_err(|e| ApiError::new(StatusCode::CONFLICT, e.to_string()))?;
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok((StatusCode::CREATED, Json(ctx)))
}

#[derive(Deserialize)]
pub struct UpdateBrowsingContextRequest {
    pub name: String,
    pub color: Option<String>,
}

pub async fn update_browsing_context(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<String>,
    Json(req): Json<UpdateBrowsingContextRequest>,
) -> Result<Json<BrowsingContext>, ApiError> {
    let id = BrowsingContextId::new(raw_id)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    let updated = guard
        .update_browsing_context(&id, req.name, req.color)
        .map_err(|e| match e {
            cockpit_core::DomainError::BrowsingContextNotFound { .. } => {
                ApiError::new(StatusCode::NOT_FOUND, e.to_string())
            }
            _ => ApiError::new(StatusCode::BAD_REQUEST, e.to_string()),
        })?
        .clone();
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(Json(updated))
}

pub async fn delete_browsing_context(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    let id = BrowsingContextId::new(raw_id)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    {
        let mut guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        guard
            .remove_browsing_context(&id)
            .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
        app.store
            .save(&guard)
            .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    app.browser.stop_context(&id).await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct OpenBrowsingContextLocalRequest {
    pub url: Option<String>,
}

/// Loopback-only desktop helper: stops any headless Chrome for `id` (releasing `SingletonLock`)
/// and opens the BrowsingContext's persistent `--user-data-dir` in a visible local Chrome window.
pub async fn open_browsing_context_local(
    channel: Option<Extension<IngressChannel>>,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<String>,
    Json(req): Json<OpenBrowsingContextLocalRequest>,
) -> Result<StatusCode, ApiError> {
    let Some(Extension(IngressChannel::Loopback)) = channel else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Opening a local desktop browser window is only allowed from the host UI",
        ));
    };
    let id = BrowsingContextId::new(raw_id)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    {
        let guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        if guard.browsing_context(&id).is_none() {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                format!("browsing context '{}' not found", id.as_str()),
            ));
        }
    }
    let blocked_ports = vec![app.loopback_port, app.loopback_port.saturating_add(1)];
    let validated_url = match req.url {
        Some(u) if !u.trim().is_empty() => Some(
            crate::browser::validate_web_tab_target_url(&u, &blocked_ports)
                .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))?,
        ),
        _ => None,
    };
    let Some(browser_bin) = crate::browser::find_host_chromium_binary() else {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "No Chrome/Chromium binary found on host",
        ));
    };

    // Release any headless Chrome holding SingletonLock on this profile directory first.
    app.browser.stop_context(&id).await;

    let profile_dir = crate::browser::ensure_profile_dir(&id)
        .await
        .map_err(ApiError::internal)?;

    let mut user_data_arg = std::ffi::OsString::from("--user-data-dir=");
    user_data_arg.push(&profile_dir);

    let mut cmd = tokio::process::Command::new(browser_bin);
    cmd.arg(user_data_arg)
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(url) = validated_url {
        cmd.arg("--").arg(url.as_str());
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| ApiError::internal(format!("failed to launch browser: {e}")))?;
    // Reap asynchronously so short-lived Chrome handoff processes never become zombies.
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
pub struct WebTabWsQuery {
    pub url: String,
}

fn tab_exists_for_browsing_context(
    state: &cockpit_core::CockpitState,
    tab_id: TabId,
    bctx_id: &BrowsingContextId,
) -> bool {
    let matches_tab = |tab: &Tab| {
        tab.id == tab_id
            && matches!(
                &tab.payload,
                TabKind::Web { browsing_context_id, .. } if browsing_context_id == bctx_id
            )
    };
    if state
        .ambient_contexts()
        .values()
        .any(|amb| amb.tabs().iter().any(matches_tab))
    {
        return true;
    }
    if state
        .saved_contexts()
        .iter()
        .any(|ctx| ctx.tabs().iter().any(matches_tab))
    {
        return true;
    }
    state.sessions().iter().any(|sess| {
        state
            .effective_session_context(sess.id)
            .is_some_and(|ctx| ctx.tabs().iter().any(matches_tab))
    })
}

/// Live CDP WebSocket stream for a `TabKind::Web` tab (`Page.startScreencast` + `Input.dispatch*`).
pub async fn web_tab_ws(
    State(app): State<Arc<AppState>>,
    AxumPath((raw_id, raw_tab_id)): AxumPath<(String, Uuid)>,
    Query(query): Query<WebTabWsQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let bctx_id = BrowsingContextId::new(raw_id)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let tab_id = TabId(raw_tab_id);
    {
        let guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        if guard.browsing_context(&bctx_id).is_none() {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                format!("browsing context '{}' not found", bctx_id.as_str()),
            ));
        }
        if !tab_exists_for_browsing_context(&guard, tab_id, &bctx_id) {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                format!(
                    "web tab '{}' not found for browsing context '{}'",
                    tab_id.0,
                    bctx_id.as_str()
                ),
            ));
        }
    }
    let mut blocked_ports = vec![app.loopback_port, app.loopback_port.saturating_add(1)];
    blocked_ports.extend(app.browser.active_debug_ports());
    let initial_url = crate::browser::validate_web_tab_target_url(&query.url, &blocked_ports)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))?;
    let manager = Arc::clone(&app.browser);
    let base_blocked = vec![app.loopback_port, app.loopback_port.saturating_add(1)];
    Ok(ws
        .max_message_size(64 * 1024)
        .on_upgrade(move |socket| async move {
            crate::browser::handle_web_tab_ws(
                socket,
                manager,
                bctx_id,
                tab_id,
                initial_url,
                base_blocked,
            )
            .await;
        }))
}

#[derive(Deserialize)]
pub struct OpenTabRequest {
    pub title: String,
    pub payload: TabKind,
}

pub async fn open_tab(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<OpenTabRequest>,
) -> Result<(StatusCode, Json<Tab>), ApiError> {
    let _ = &headers;

    let session_id = SessionId(raw_id);
    let tab = Tab {
        id: TabId::new(),
        title: req.title,
        payload: req.payload,
    };

    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    guard
        .effective_session_context_mut(session_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?
        .open_tab(tab.clone())
        .map_err(|e| ApiError::new(StatusCode::CONFLICT, e.to_string()))?;
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;

    Ok((StatusCode::CREATED, Json(tab)))
}

pub async fn close_tab(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath((raw_session_id, raw_tab_id)): AxumPath<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let _ = &headers;

    let session_id = SessionId(raw_session_id);
    let tab_id = TabId(raw_tab_id);

    let closed_web_bctx = {
        let mut guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        let nav = guard
            .effective_session_context_mut(session_id)
            .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
        let web_bctx = nav.tabs().iter().find_map(|t| match &t.payload {
            TabKind::Web {
                browsing_context_id,
                ..
            } if t.id == tab_id => Some(browsing_context_id.clone()),
            _ => None,
        });
        nav.close_tab(tab_id)
            .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
        app.store
            .save(&guard)
            .map_err(|e| ApiError::internal(e.to_string()))?;
        web_bctx
    };
    if let Some(bctx_id) = closed_web_bctx {
        app.browser.close_tab(&bctx_id, tab_id).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn focus_tab(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath((raw_session_id, raw_tab_id)): AxumPath<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let _ = &headers;

    let session_id = SessionId(raw_session_id);
    let tab_id = TabId(raw_tab_id);

    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    guard
        .effective_session_context_mut(session_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?
        .focus_tab(tab_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct UpdateNavigationRequest {
    pub expanded_dirs: Vec<String>,
}

pub async fn update_navigation(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_session_id): AxumPath<Uuid>,
    Json(req): Json<UpdateNavigationRequest>,
) -> Result<StatusCode, ApiError> {
    let _ = &headers;

    let session_id = SessionId(raw_session_id);
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    guard
        .effective_session_context_mut(session_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?
        .set_expanded_dirs(req.expanded_dirs);
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct CreateNavigationContextRequest {
    pub name: String,
    pub workspace_id: Uuid,
}

pub async fn create_navigation_context(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    Json(req): Json<CreateNavigationContextRequest>,
) -> Result<(StatusCode, Json<NavigationContext>), ApiError> {
    let _ = &headers;

    let workspace_id = WorkspaceId(req.workspace_id);
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    let ctx_id = guard
        .create_navigation_context(req.name, workspace_id)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let ctx = guard
        .navigation_context(ctx_id)
        .cloned()
        .ok_or_else(|| ApiError::internal("created navigation context missing"))?;
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;

    Ok((StatusCode::CREATED, Json(ctx)))
}

#[derive(Deserialize)]
pub struct UpdateNavigationContextRequest {
    pub name: Option<String>,
    pub expanded_dirs: Option<Vec<String>>,
}

pub async fn update_navigation_context(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<UpdateNavigationContextRequest>,
) -> Result<Json<NavigationContext>, ApiError> {
    let _ = &headers;

    let ctx_id = NavigationContextId(raw_id);
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    {
        let ctx = guard
            .navigation_context_mut(ctx_id)
            .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
        if let Some(name) = req.name {
            ctx.rename(name)
                .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
        }
        if let Some(dirs) = req.expanded_dirs {
            ctx.set_expanded_dirs(dirs);
        }
    }
    let updated = guard
        .navigation_context(ctx_id)
        .cloned()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "navigation context not found"))?;
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(Json(updated))
}

pub async fn delete_navigation_context(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let _ = &headers;

    let ctx_id = NavigationContextId(raw_id);
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    guard
        .delete_navigation_context(ctx_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn open_context_tab(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ctx_id): AxumPath<Uuid>,
    Json(req): Json<OpenTabRequest>,
) -> Result<(StatusCode, Json<Tab>), ApiError> {
    let _ = &headers;

    let ctx_id = NavigationContextId(raw_ctx_id);
    let tab = Tab {
        id: TabId::new(),
        title: req.title,
        payload: req.payload,
    };

    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    guard
        .navigation_context_mut(ctx_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?
        .open_tab(tab.clone())
        .map_err(|e| ApiError::new(StatusCode::CONFLICT, e.to_string()))?;
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok((StatusCode::CREATED, Json(tab)))
}

pub async fn close_context_tab(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath((raw_ctx_id, raw_tab_id)): AxumPath<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let _ = &headers;

    let ctx_id = NavigationContextId(raw_ctx_id);
    let tab_id = TabId(raw_tab_id);
    let closed_web_bctx = {
        let mut guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        let nav = guard
            .navigation_context_mut(ctx_id)
            .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
        let web_bctx = nav.tabs().iter().find_map(|t| match &t.payload {
            TabKind::Web {
                browsing_context_id,
                ..
            } if t.id == tab_id => Some(browsing_context_id.clone()),
            _ => None,
        });
        nav.close_tab(tab_id)
            .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
        app.store
            .save(&guard)
            .map_err(|e| ApiError::internal(e.to_string()))?;
        web_bctx
    };
    if let Some(bctx_id) = closed_web_bctx {
        app.browser.close_tab(&bctx_id, tab_id).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn focus_context_tab(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath((raw_ctx_id, raw_tab_id)): AxumPath<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let _ = &headers;

    let ctx_id = NavigationContextId(raw_ctx_id);
    let tab_id = TabId(raw_tab_id);
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    guard
        .navigation_context_mut(ctx_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?
        .focus_tab(tab_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct LinkSessionContextRequest {
    pub navigation_context_id: Uuid,
}

pub async fn link_session_navigation_context(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_session_id): AxumPath<Uuid>,
    Json(req): Json<LinkSessionContextRequest>,
) -> Result<Json<NavigationContext>, ApiError> {
    let _ = &headers;

    let session_id = SessionId(raw_session_id);
    let ctx_id = NavigationContextId(req.navigation_context_id);
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    guard
        .link_session_to_context(session_id, ctx_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
    let ctx = guard
        .navigation_context(ctx_id)
        .cloned()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "navigation context not found"))?;
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(Json(ctx))
}

#[derive(Deserialize)]
pub struct OpenAmbientTabRequest {
    pub workspace_id: Option<Uuid>,
    pub title: String,
    pub payload: TabKind,
}

pub async fn open_ambient_tab(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    Json(req): Json<OpenAmbientTabRequest>,
) -> Result<(StatusCode, Json<Tab>), ApiError> {
    let _ = &headers;

    let tab = Tab {
        id: TabId::new(),
        title: req.title,
        payload: req.payload,
    };

    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    let ws_id = req
        .workspace_id
        .map(WorkspaceId)
        .or_else(|| guard.workspaces().first().map(Workspace::id))
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "no workspace registered"))?;
    guard
        .ensure_ambient_context(ws_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?
        .open_tab(tab.clone())
        .map_err(|e| ApiError::new(StatusCode::CONFLICT, e.to_string()))?;
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok((StatusCode::CREATED, Json(tab)))
}

pub async fn close_ambient_tab(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_tab_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let _ = &headers;

    let tab_id = TabId(raw_tab_id);
    let closed_web_bctx = {
        let mut guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        let nav = guard
            .find_ambient_context_for_tab_mut(tab_id)
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "ambient tab not found"))?;
        let web_bctx = nav.tabs().iter().find_map(|t| match &t.payload {
            TabKind::Web {
                browsing_context_id,
                ..
            } if t.id == tab_id => Some(browsing_context_id.clone()),
            _ => None,
        });
        nav.close_tab(tab_id)
            .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
        app.store
            .save(&guard)
            .map_err(|e| ApiError::internal(e.to_string()))?;
        web_bctx
    };
    if let Some(bctx_id) = closed_web_bctx {
        app.browser.close_tab(&bctx_id, tab_id).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn focus_ambient_tab(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_tab_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let _ = &headers;

    let tab_id = TabId(raw_tab_id);
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    let nav = guard
        .find_ambient_context_for_tab_mut(tab_id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "ambient tab not found"))?;
    nav.focus_tab(tab_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct UpdateAmbientRequest {
    pub workspace_id: Option<Uuid>,
    pub expanded_dirs: Vec<String>,
}

pub async fn update_ambient_navigation(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    Json(req): Json<UpdateAmbientRequest>,
) -> Result<StatusCode, ApiError> {
    let _ = &headers;

    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    let ws_id = req
        .workspace_id
        .map(WorkspaceId)
        .or_else(|| guard.workspaces().first().map(Workspace::id))
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "no workspace registered"))?;
    guard
        .ensure_ambient_context(ws_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?
        .set_expanded_dirs(req.expanded_dirs);
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct SessionInputRequest {
    pub text: Option<String>,
    pub key: Option<String>,
    pub press_enter: Option<bool>,
}

pub async fn send_session_input(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<SessionInputRequest>,
) -> Result<StatusCode, ApiError> {
    let _ = &headers;

    let session_id = SessionId(raw_id);
    let mut rt = app
        .runtime
        .lock()
        .map_err(|_| ApiError::internal("runtime lock poisoned"))?;

    if let Some(text) = &req.text {
        if !text.is_empty() {
            rt.send_literal(session_id, text)
                .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
        }
    }
    if req.press_enter.unwrap_or(false) {
        rt.send_key(session_id, "Enter")
            .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
    }
    if let Some(key) = &req.key {
        rt.send_key(session_id, key)
            .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
    }

    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct PathQuery {
    pub path: Option<String>,
}

fn workspace_roots(app: &AppState, raw_ws_id: Uuid) -> Result<Vec<std::path::PathBuf>, ApiError> {
    let guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    let ws = guard
        .find_workspace(WorkspaceId(raw_ws_id))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
    Ok(ws
        .roots()
        .into_iter()
        .map(std::path::PathBuf::from)
        .collect())
}

pub async fn get_workspace_tree(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<Vec<crate::files::TreeEntry>>, ApiError> {
    let _ = &headers;

    let roots = workspace_roots(&app, raw_ws_id)?;
    let rel = query.path.unwrap_or_default();
    let entries = tokio::task::spawn_blocking(move || list_directory_multi(&roots, &rel))
        .await
        .map_err(|_| ApiError::internal("directory listing task failed"))??;
    Ok(Json(entries))
}

fn emit_file_changed(app: &AppState, ws_id: Uuid, kind: &str, path: &str, etag: Option<&str>) {
    let payload = serde_json::json!({
        "type": "file_changed",
        "kind": kind,
        "workspace_id": ws_id,
        "path": path,
        "etag": etag,
    })
    .to_string();
    app.emit_event(payload);
}

/// Real-time Server-Sent Events stream for cross-device file sync and workspace tree updates.
pub async fn get_events_sse(
    State(app): State<Arc<AppState>>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let rx = app.events_tx.subscribe();
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(payload) => {
                    return Some((Ok(Event::default().data(payload)), rx));
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(std::time::Duration::from_secs(20))
            .text("keepalive"),
    )
}

pub async fn get_workspace_file(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Response, ApiError> {
    let roots = workspace_roots(&app, raw_ws_id)?;
    let rel = query
        .path
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing 'path' query parameter"))?;
    let view = read_file_view_multi(&roots, &rel)?;
    if let Some(inm) = headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    {
        let cleaned = inm.trim().trim_matches('"');
        if cleaned == view.etag {
            return Ok(StatusCode::NOT_MODIFIED.into_response());
        }
    }
    let mut resp = Json(view.clone()).into_response();
    if let Ok(etag_val) = axum::http::HeaderValue::from_str(&view.etag) {
        resp.headers_mut()
            .insert(axum::http::header::ETAG, etag_val);
    }
    Ok(resp)
}

fn apply_raw_media_headers(hdrs: &mut HeaderMap, mime: &'static str, etag: &str, size_bytes: u64) {
    let (csp, xfo) = match mime {
        "image/svg+xml" => (
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; sandbox",
            "DENY",
        ),
        "application/pdf" => (
            "default-src 'none'; object-src 'self'; frame-ancestors 'self'",
            "SAMEORIGIN",
        ),
        _ => ("default-src 'none'; frame-ancestors 'none'", "DENY"),
    };
    hdrs.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static(mime),
    );
    hdrs.insert(
        axum::http::header::X_CONTENT_TYPE_OPTIONS,
        axum::http::HeaderValue::from_static("nosniff"),
    );
    hdrs.insert(
        axum::http::header::X_FRAME_OPTIONS,
        axum::http::HeaderValue::from_static(xfo),
    );
    hdrs.insert(
        axum::http::header::CONTENT_DISPOSITION,
        axum::http::HeaderValue::from_static("inline"),
    );
    hdrs.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-cache"),
    );
    hdrs.insert(
        axum::http::header::HeaderName::from_static("cross-origin-resource-policy"),
        axum::http::HeaderValue::from_static("same-origin"),
    );
    hdrs.insert(
        axum::http::header::CONTENT_SECURITY_POLICY,
        axum::http::HeaderValue::from_static(csp),
    );
    if let Ok(len_val) = axum::http::HeaderValue::from_str(&size_bytes.to_string()) {
        hdrs.insert(axum::http::header::CONTENT_LENGTH, len_val);
    }
    if let Ok(etag_val) = axum::http::HeaderValue::from_str(&format!("\"{etag}\"")) {
        hdrs.insert(axum::http::header::ETAG, etag_val);
    }
}

fn raw_not_modified_response(etag: &str) -> Response {
    let mut resp = StatusCode::NOT_MODIFIED.into_response();
    let hdrs = resp.headers_mut();
    hdrs.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-cache"),
    );
    if let Ok(etag_val) = axum::http::HeaderValue::from_str(&format!("\"{etag}\"")) {
        hdrs.insert(axum::http::header::ETAG, etag_val);
    }
    resp
}

pub async fn head_workspace_file_raw(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Response, ApiError> {
    let roots = workspace_roots(&app, raw_ws_id)?;
    let rel = query
        .path
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing 'path' query parameter"))?;
    let meta = tokio::task::spawn_blocking(move || head_raw_media_multi(&roots, &rel))
        .await
        .map_err(|_| ApiError::internal("media stat task failed"))??;

    if let Some(inm) = headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    {
        if inm.trim().trim_matches('"') == meta.etag {
            return Ok(raw_not_modified_response(&meta.etag));
        }
    }

    let mut resp = StatusCode::OK.into_response();
    apply_raw_media_headers(resp.headers_mut(), meta.mime, &meta.etag, meta.size_bytes);
    Ok(resp)
}

pub async fn get_workspace_file_raw(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Response, ApiError> {
    let roots = workspace_roots(&app, raw_ws_id)?;
    let rel = query
        .path
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing 'path' query parameter"))?;
    let media = tokio::task::spawn_blocking(move || read_raw_media_multi(&roots, &rel))
        .await
        .map_err(|_| ApiError::internal("media read task failed"))??;

    if let Some(inm) = headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    {
        if inm.trim().trim_matches('"') == media.etag {
            return Ok(raw_not_modified_response(&media.etag));
        }
    }

    let mut resp = media.bytes.into_response();
    apply_raw_media_headers(
        resp.headers_mut(),
        media.mime,
        &media.etag,
        media.size_bytes,
    );
    Ok(resp)
}

pub async fn put_workspace_file_raw(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
    body: axum::body::Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let roots = workspace_roots(&app, raw_ws_id)?;
    let rel = query
        .path
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing 'path' query parameter"))?;
    let rel_for_write = rel.clone();
    let meta =
        tokio::task::spawn_blocking(move || write_raw_png_multi(&roots, &rel_for_write, &body))
            .await
            .map_err(|_| ApiError::internal("media write task failed"))??;

    emit_file_changed(&app, raw_ws_id, "created", &rel, Some(&meta.etag));
    Ok(Json(serde_json::json!({
        "path": rel,
        "etag": meta.etag,
        "size_bytes": meta.size_bytes,
        "mime": meta.mime,
    })))
}

pub async fn get_workspace_file_index(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
) -> Result<Json<Vec<String>>, ApiError> {
    let roots = workspace_roots(&app, raw_ws_id)?;
    let files = tokio::task::spawn_blocking(move || list_workspace_file_index(&roots))
        .await
        .map_err(|_| ApiError::internal("file index task failed"))??;
    Ok(Json(files))
}

#[derive(Deserialize)]
pub struct DuplicatePathRequest {
    pub path: String,
}

pub async fn duplicate_workspace_file(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Json(req): Json<DuplicatePathRequest>,
) -> Result<(StatusCode, Json<crate::files::TreeEntry>), ApiError> {
    let roots = workspace_roots(&app, raw_ws_id)?;
    let path = req.path;
    let entry = tokio::task::spawn_blocking(move || duplicate_file_multi(&roots, &path))
        .await
        .map_err(|_| ApiError::internal("duplicate task failed"))??;
    emit_file_changed(&app, raw_ws_id, "created", &entry.path, None);
    Ok((StatusCode::CREATED, Json(entry)))
}

pub async fn upload_workspace_file(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
    body: axum::body::Bytes,
) -> Result<(StatusCode, Json<crate::files::TreeEntry>), ApiError> {
    let roots = workspace_roots(&app, raw_ws_id)?;
    let rel = query
        .path
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing 'path' query parameter"))?;
    let entry = tokio::task::spawn_blocking(move || upload_file_multi(&roots, &rel, &body))
        .await
        .map_err(|_| ApiError::internal("upload task failed"))??;
    emit_file_changed(&app, raw_ws_id, "created", &entry.path, None);
    Ok((StatusCode::CREATED, Json(entry)))
}

#[derive(Deserialize)]
pub struct CreateFileRequest {
    pub path: String,
    #[serde(default)]
    pub content: String,
}

pub async fn create_workspace_file(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Json(req): Json<CreateFileRequest>,
) -> Result<(StatusCode, Json<crate::files::FileViewResponse>), ApiError> {
    let _ = &headers;

    let roots = workspace_roots(&app, raw_ws_id)?;
    let view = create_file_multi(&roots, &req.path, &req.content)?;
    emit_file_changed(&app, raw_ws_id, "created", &view.path, Some(&view.etag));
    Ok((StatusCode::CREATED, Json(view)))
}

#[derive(Deserialize)]
pub struct CreateDirRequest {
    pub path: String,
}

pub async fn create_workspace_dir(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Json(req): Json<CreateDirRequest>,
) -> Result<(StatusCode, Json<crate::files::TreeEntry>), ApiError> {
    let _ = &headers;

    let roots = workspace_roots(&app, raw_ws_id)?;
    let entry = create_directory_multi(&roots, &req.path)?;
    emit_file_changed(&app, raw_ws_id, "created", &entry.path, None);
    Ok((StatusCode::CREATED, Json(entry)))
}

#[derive(Deserialize)]
pub struct RenamePathRequest {
    pub from: String,
    pub to: String,
}

pub async fn rename_workspace_path(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Json(req): Json<RenamePathRequest>,
) -> Result<Json<crate::files::TreeEntry>, ApiError> {
    let _ = &headers;

    let roots = workspace_roots(&app, raw_ws_id)?;
    let entry = rename_path_multi(&roots, &req.from, &req.to)?;
    emit_file_changed(&app, raw_ws_id, "renamed", &entry.path, None);
    Ok(Json(entry))
}

pub async fn delete_workspace_path(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<StatusCode, ApiError> {
    let _ = &headers;

    let roots = workspace_roots(&app, raw_ws_id)?;
    let rel = query
        .path
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing 'path' query parameter"))?;
    delete_path_multi(&roots, &rel)?;
    emit_file_changed(&app, raw_ws_id, "deleted", &rel, None);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct SaveFileRequest {
    pub path: String,
    pub etag: String,
    pub content: String,
}

pub async fn save_workspace_file(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Json(req): Json<SaveFileRequest>,
) -> Result<Json<crate::files::FileViewResponse>, ApiError> {
    let _ = &headers;

    let roots = workspace_roots(&app, raw_ws_id)?;
    let updated = write_file_atomic_multi(&roots, &req.path, &req.etag, &req.content)?;
    emit_file_changed(&app, raw_ws_id, "saved", &updated.path, Some(&updated.etag));
    Ok(Json(updated))
}

#[derive(Deserialize)]
pub struct ProfilePayloadRequest {
    pub name: String,
    pub icon: Option<String>,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub default_dir: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    pub mouse_mode: Option<bool>,
}

fn build_profile(id: ProfileId, req: ProfilePayloadRequest) -> Result<SessionProfile, ApiError> {
    let trimmed = req.name.trim();
    if trimmed.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "profile name must not be empty",
        ));
    }
    let icon = req
        .icon
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "⚡".to_owned());
    let default_dir = req
        .default_dir
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let args = req
        .args
        .into_iter()
        .map(|a| a.trim().to_owned())
        .filter(|a| !a.is_empty())
        .collect();
    Ok(SessionProfile {
        id,
        name: trimmed.to_owned(),
        icon,
        command: req.command.trim().to_owned(),
        args,
        default_dir,
        env: req.env,
        mouse_mode: req.mouse_mode.unwrap_or(true),
    })
}

pub async fn create_profile(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    Json(req): Json<ProfilePayloadRequest>,
) -> Result<(StatusCode, Json<SessionProfile>), ApiError> {
    let _ = &headers;
    let profile = build_profile(ProfileId::new(), req)?;
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    guard.add_profile(profile.clone());
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok((StatusCode::CREATED, Json(profile)))
}

pub async fn update_profile(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<ProfilePayloadRequest>,
) -> Result<Json<SessionProfile>, ApiError> {
    let _ = &headers;
    let profile = build_profile(ProfileId(raw_id), req)?;
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    if !guard.update_profile(profile.clone()) {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "profile not found"));
    }
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(Json(profile))
}

pub async fn delete_profile(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let _ = &headers;
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    if !guard.remove_profile(ProfileId(raw_id)) {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "profile not found"));
    }
    app.store
        .save(&guard)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct ScrollbackQuery {
    pub lines: Option<u32>,
}

#[derive(Serialize)]
pub struct ScrollbackResponse {
    pub content: String,
}

/// Captures up to 2,000 lines of plain-text tmux scrollback for 60fps native mobile reading & copy.
pub async fn get_session_scrollback(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Query(query): Query<ScrollbackQuery>,
) -> Result<Json<ScrollbackResponse>, ApiError> {
    let session_id = SessionId(raw_id);
    let lines = query.lines.unwrap_or(1000).clamp(1, 2000);
    let rt = app
        .runtime
        .lock()
        .map_err(|_| ApiError::internal("runtime lock poisoned"))?;
    let content = rt
        .capture_pane(session_id, lines)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
    Ok(Json(ScrollbackResponse { content }))
}

#[derive(Deserialize)]
pub struct WsQuery {
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsControlFrame {
    Resize {
        cols: u16,
        rows: u16,
        #[serde(default)]
        claim: bool,
    },
    Ping,
}

pub async fn session_ws(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Query(query): Query<WsQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let _ = &headers;
    let session_id = SessionId(raw_id);
    let cols = query.cols.unwrap_or(120).clamp(20, 400);
    let rows = query.rows.unwrap_or(40).clamp(8, 200);
    let geometry = ViewportGeometry::new(cols, rows)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(ws.on_upgrade(move |socket| handle_session_ws(socket, app, session_id, geometry)))
}

async fn handle_session_ws(
    socket: WebSocket,
    app: Arc<AppState>,
    session_id: SessionId,
    initial_geometry: ViewportGeometry,
) {
    let client_id = ClientId::new();
    // Respect an existing ViewportLease holder BEFORE attaching so passive viewers don't shrink tmux.
    let attach_geometry = if let Ok(mut leases) = app.leases.lock() {
        let lease = leases
            .entry(session_id)
            .or_insert_with(|| ViewportLease::new(initial_geometry));
        if lease.holder().is_none() {
            lease.claim(client_id);
            let _ = lease.authorize_resize(client_id, initial_geometry);
            initial_geometry
        } else {
            lease.geometry()
        }
    } else {
        initial_geometry
    };

    let attached = {
        match app.runtime.lock() {
            Ok(rt) => rt.attach_pty(session_id, attach_geometry),
            Err(_) => return,
        }
    };

    let (mut sender, mut receiver) = socket.split();

    let mut pty = match attached {
        Ok(pty) => pty,
        Err(err) => {
            let still_alive = is_session_alive_in_tmux(&app, session_id);
            if !still_alive {
                reap_single_session(&app, session_id);
                let _ = sender
                    .send(Message::Close(Some(CloseFrame {
                        code: 4000,
                        reason: "session_exited".into(),
                    })))
                    .await;
                return;
            }
            let _ = sender
                .send(Message::Text(
                    format!("\r\n[cockpit: failed to attach tmux session: {err}]\r\n").into(),
                ))
                .await;
            let _ = sender.close().await;
            return;
        }
    };

    let Some(mut reader) = pty.take_reader() else {
        return;
    };

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(128);
    let reader_task = tokio::task::spawn_blocking(move || {
        let mut buf = [0_u8; 4096];
        loop {
            match std::io::Read::read(&mut reader, &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Some(slice) = buf.get(..n) {
                        if tx.blocking_send(slice.to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });

    let pty = Arc::new(std::sync::Mutex::new(pty));

    let mut pty_eof = false;
    let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(20));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat.tick().await; // consume immediate first tick

    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if sender.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            chunk = rx.recv() => {
                let Some(mut bytes) = chunk else {
                    pty_eof = true;
                    break;
                };
                // Coalesce immediately-ready PTY chunks (up to 32 KiB) so full tmux scroll redraws
                // arrive in a single WebSocket frame with minimal paint/network jitter.
                while bytes.len() < 32 * 1024 {
                    match rx.try_recv() {
                        Ok(more) => bytes.extend_from_slice(&more),
                        Err(_) => break,
                    }
                }
                if sender.send(Message::Binary(bytes.into())).await.is_err() {
                    break;
                }
            }
            incoming = receiver.next() => {
                let Some(Ok(msg)) = incoming else {
                    break;
                };
                match msg {
                    Message::Text(text) => {
                        let s: &str = &text;
                        if s.starts_with('{') {
                            match serde_json::from_str::<WsControlFrame>(s) {
                                Ok(WsControlFrame::Ping) => {
                                    if sender
                                        .send(Message::Text(r#"{"type":"pong"}"#.into()))
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                    continue;
                                }
                                Ok(WsControlFrame::Resize { cols, rows, claim }) => {
                                    if let Ok(geom) = ViewportGeometry::new(cols, rows) {
                                        let allowed = if let Ok(mut leases) = app.leases.lock() {
                                            let lease = leases
                                                .entry(session_id)
                                                .or_insert_with(|| ViewportLease::new(geom));
                                            if claim || lease.holder().is_none() {
                                                lease.claim(client_id);
                                            }
                                            lease.authorize_resize(client_id, geom).is_ok()
                                        } else {
                                            false
                                        };
                                        if allowed {
                                            if let Ok(guard) = pty.lock() {
                                                let _ = guard.resize(geom);
                                            }
                                        }
                                    }
                                    continue;
                                }
                                Err(_) => {}
                            }
                        }
                        if let Ok(mut leases) = app.leases.lock() {
                            if let Some(lease) = leases.get_mut(&session_id) {
                                lease.claim(client_id);
                            }
                        }
                        if let Ok(mut guard) = pty.lock() {
                            if guard.write_all(s.as_bytes()).is_err() {
                                break;
                            }
                        }
                    }
                    Message::Binary(bytes) => {
                        if let Ok(mut guard) = pty.lock() {
                            if guard.write_all(&bytes).is_err() {
                                break;
                            }
                        }
                    }
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) => {}
                }
            }
        }
    }

    if let Ok(mut leases) = app.leases.lock() {
        if let Some(lease) = leases.get_mut(&session_id) {
            lease.release(client_id);
        }
    }
    drop(pty);
    reader_task.abort();

    if pty_eof {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if !is_session_alive_in_tmux(&app, session_id) {
            reap_single_session(&app, session_id);
            let _ = sender
                .send(Message::Close(Some(CloseFrame {
                    code: 4000,
                    reason: "session_exited".into(),
                })))
                .await;
            let _ = sender.close().await;
        }
    }
}

fn is_session_alive_in_tmux(app: &AppState, session_id: SessionId) -> bool {
    let target = session_id.tmux_name();
    let Ok(rt) = app.runtime.lock() else {
        return true;
    };
    match rt.list_live_sessions() {
        Ok(list) => list.iter().any(|s| s.tmux_name == target),
        Err(_) => true,
    }
}

fn reap_single_session(app: &AppState, session_id: SessionId) {
    if let Ok(mut guard) = app.state.lock() {
        let _ = guard.remove_session(session_id);
        let _ = app.store.save(&guard);
    }
    if let Ok(mut leases) = app.leases.lock() {
        leases.remove(&session_id);
    }
}
