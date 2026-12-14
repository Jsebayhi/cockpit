//! REST and WebSocket API handlers for `cockpitd`.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use cockpit_core::{
    ClientId, NavigationContext, ProfileId, SessionId, SessionMetadata, SessionProfile, Tab, TabId,
    TabKind, ViewportGeometry, ViewportLease, Workspace, WorkspaceId,
};
use cockpit_session::SessionLaunchConfig;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::files::{list_directory, read_file_view, write_file_atomic, FileApiError};
use crate::state::AppState;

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
            FileApiError::FileTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            FileApiError::Conflict { .. } => StatusCode::CONFLICT,
            FileApiError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(status, err.to_string())
    }
}

/// Verifies optional Tailscale identity header allowlist when configured.
pub fn check_tailscale_auth(headers: &HeaderMap, state: &AppState) -> Result<(), ApiError> {
    let Some(expected_user) = &state.auth.allowed_tailscale_user else {
        return Ok(());
    };
    if let Some(header_val) = headers.get("Tailscale-User-Login") {
        let actual = header_val.to_str().unwrap_or_default();
        if actual != expected_user {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "Tailscale identity is not authorized for this Cockpit instance",
            ));
        }
    }
    Ok(())
}

#[derive(Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub version: &'static str,
}

pub async fn healthz() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
    })
}

#[derive(Serialize)]
pub struct SessionStatusView {
    #[serde(flatten)]
    pub metadata: SessionMetadata,
    pub alive: bool,
    pub navigation: Option<NavigationContext>,
}

#[derive(Serialize)]
pub struct StateSnapshotResponse {
    pub workspaces: Vec<Workspace>,
    pub sessions: Vec<SessionStatusView>,
    pub active_session: Option<SessionId>,
    pub profiles: Vec<SessionProfile>,
}

pub async fn get_state(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
) -> Result<Json<StateSnapshotResponse>, ApiError> {
    check_tailscale_auth(&headers, &app)?;

    let live_names: HashSet<String> = {
        let rt = app
            .runtime
            .lock()
            .map_err(|_| ApiError::internal("runtime lock poisoned"))?;
        rt.list_live_sessions()
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.tmux_name)
            .collect()
    };

    let guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;

    let workspaces = guard.workspaces().to_vec();
    let profiles = guard.profiles().to_vec();
    let active_session = guard.registry().active_session();
    let sessions = guard
        .sessions()
        .iter()
        .map(|meta| SessionStatusView {
            metadata: meta.clone(),
            alive: live_names.contains(&meta.tmux_target),
            navigation: guard.registry().context(meta.id).cloned(),
        })
        .collect();

    Ok(Json(StateSnapshotResponse {
        workspaces,
        sessions,
        active_session,
        profiles,
    }))
}

#[derive(Deserialize)]
pub struct CreateWorkspaceRequest {
    pub name: String,
    pub root_path: String,
}

pub async fn create_workspace(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    Json(req): Json<CreateWorkspaceRequest>,
) -> Result<(StatusCode, Json<Workspace>), ApiError> {
    check_tailscale_auth(&headers, &app)?;

    let ws = Workspace::new(req.name, req.root_path)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;

    if !Path::new(ws.root_path()).is_dir() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("workspace directory '{}' does not exist", ws.root_path()),
        ));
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
pub struct CreateSessionRequest {
    pub workspace_id: Uuid,
    pub name: String,
    pub command: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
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
    check_tailscale_auth(&headers, &app)?;

    let workspace_id = WorkspaceId(req.workspace_id);
    let workspace_dir = {
        let guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        let ws = guard
            .find_workspace(workspace_id)
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
        std::path::PathBuf::from(ws.root_path())
    };

    let command_str = req.command.unwrap_or_default().trim().to_owned();
    let command_parts: Vec<String> = command_str.split_whitespace().map(str::to_owned).collect();
    let display_cmd = if command_str.is_empty() {
        "shell".to_owned()
    } else {
        command_str
    };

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
        })
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    }

    {
        let mut guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        guard
            .register_session(session_id, workspace_id, req.name, display_cmd)
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
        app.store
            .save(&guard)
            .map_err(|e| ApiError::internal(e.to_string()))?;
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
    check_tailscale_auth(&headers, &app)?;

    let session_id = SessionId(raw_id);
    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    let ctx = guard
        .registry_mut()
        .switch_session(session_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?
        .clone();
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
    check_tailscale_auth(&headers, &app)?;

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
    check_tailscale_auth(&headers, &app)?;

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
    check_tailscale_auth(&headers, &app)?;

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
        .registry_mut()
        .context_mut(session_id)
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
    check_tailscale_auth(&headers, &app)?;

    let session_id = SessionId(raw_session_id);
    let tab_id = TabId(raw_tab_id);

    let mut guard = app
        .state
        .lock()
        .map_err(|_| ApiError::internal("state lock poisoned"))?;
    guard
        .registry_mut()
        .context_mut(session_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?
        .close_tab(tab_id)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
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
    check_tailscale_auth(&headers, &app)?;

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

pub async fn get_workspace_tree(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<Vec<crate::files::TreeEntry>>, ApiError> {
    check_tailscale_auth(&headers, &app)?;

    let root = {
        let guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        let ws = guard
            .find_workspace(WorkspaceId(raw_ws_id))
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
        std::path::PathBuf::from(ws.root_path())
    };

    let rel = query.path.unwrap_or_default();
    let entries = list_directory(&root, &rel)?;
    Ok(Json(entries))
}

pub async fn get_workspace_file(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<crate::files::FileViewResponse>, ApiError> {
    check_tailscale_auth(&headers, &app)?;

    let root = {
        let guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        let ws = guard
            .find_workspace(WorkspaceId(raw_ws_id))
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
        std::path::PathBuf::from(ws.root_path())
    };

    let rel = query
        .path
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing 'path' query parameter"))?;
    let view = read_file_view(&root, &rel)?;
    Ok(Json(view))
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
    check_tailscale_auth(&headers, &app)?;

    let root = {
        let guard = app
            .state
            .lock()
            .map_err(|_| ApiError::internal("state lock poisoned"))?;
        let ws = guard
            .find_workspace(WorkspaceId(raw_ws_id))
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
        std::path::PathBuf::from(ws.root_path())
    };

    let updated = write_file_atomic(&root, &req.path, &req.etag, &req.content)?;
    Ok(Json(updated))
}

#[derive(Deserialize)]
pub struct CreateProfileRequest {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

pub async fn create_profile(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    Json(req): Json<CreateProfileRequest>,
) -> Result<(StatusCode, Json<SessionProfile>), ApiError> {
    check_tailscale_auth(&headers, &app)?;
    let trimmed = req.name.trim();
    if trimmed.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "profile name must not be empty",
        ));
    }
    let profile = SessionProfile {
        id: ProfileId::new(),
        name: trimmed.to_owned(),
        command: req.command.trim().to_owned(),
        env: req.env,
    };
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

pub async fn delete_profile(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    check_tailscale_auth(&headers, &app)?;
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
pub struct WsQuery {
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsControlFrame {
    Resize { cols: u16, rows: u16 },
}

pub async fn session_ws(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Query(query): Query<WsQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    check_tailscale_auth(&headers, &app)?;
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
    let attached = {
        match app.runtime.lock() {
            Ok(rt) => rt.attach_pty(session_id, initial_geometry),
            Err(_) => return,
        }
    };

    let (mut sender, mut receiver) = socket.split();

    let mut pty = match attached {
        Ok(pty) => pty,
        Err(err) => {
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
    let client_id = ClientId::new();
    if let Ok(mut leases) = app.leases.lock() {
        let lease = leases
            .entry(session_id)
            .or_insert_with(|| ViewportLease::new(initial_geometry));
        lease.claim(client_id);
    }

    loop {
        tokio::select! {
            chunk = rx.recv() => {
                let Some(bytes) = chunk else {
                    break;
                };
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
                            if let Ok(WsControlFrame::Resize { cols, rows }) = serde_json::from_str::<WsControlFrame>(s) {
                                if let Ok(geom) = ViewportGeometry::new(cols, rows) {
                                    if let Ok(guard) = pty.lock() {
                                        let _ = guard.resize(geom);
                                    }
                                }
                                continue;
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
}
