//! Execution session lifecycle, input, scrollback, and PTY WebSocket handlers.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use cockpit_core::{
    AttentionState, ClientId, DomainError, NavigationContext, NavigationContextId, SessionId,
    ViewportGeometry, ViewportLease, WorkspaceId,
};
use cockpit_session::SessionLaunchConfig;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::ApiError;
use crate::state::AppState;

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
    pub clone_from_context_id: Option<Uuid>,
}

#[derive(Serialize)]
pub struct CreateSessionResponse {
    pub session_id: SessionId,
    pub tmux_target: String,
}

pub async fn create_session(
    State(app): State<Arc<AppState>>,
    Json(req): Json<CreateSessionRequest>,
) -> Result<(StatusCode, Json<CreateSessionResponse>), ApiError> {
    if req.name.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "session name must not be empty",
        ));
    }

    let workspace_id = WorkspaceId(req.workspace_id);
    let requested_ctx_id = req.navigation_context_id.map(NavigationContextId);
    let clone_from_ctx_id = req.clone_from_context_id.map(NavigationContextId);
    let workspace_root = app
        .read_state_async(move |guard| -> Result<std::path::PathBuf, ApiError> {
            let ws = guard
                .find_workspace(workspace_id)
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
            for check_ctx_id in [requested_ctx_id, clone_from_ctx_id].into_iter().flatten() {
                let Some(ctx) = guard.navigation_context(check_ctx_id) else {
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
            Ok(std::path::PathBuf::from(ws.root_path()))
        })
        .await??;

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

    let env_for_launch = req.env;
    app.with_runtime_async(move |rt| {
        rt.launch_session(SessionLaunchConfig {
            session_id,
            workspace_dir,
            command: command_parts,
            geometry,
            env: env_for_launch,
            mouse_mode,
        })
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))
    })
    .await?;

    let session_name_for_save = req.name;
    let nav_name_for_save = req.navigation_context_name;
    let label_for_save = req.label;
    let register_result = app
        .mutate_and_save_async(move |staged| -> Result<(), ApiError> {
            let ctx_id = match requested_ctx_id {
                Some(existing_id) => existing_id,
                None => {
                    let ctx_name = nav_name_for_save
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| session_name_for_save.trim());
                    if let Some(src_id) = clone_from_ctx_id {
                        staged.clone_navigation_context(src_id, ctx_name, workspace_id)?
                    } else {
                        staged.create_navigation_context(ctx_name, workspace_id)?
                    }
                }
            };
            staged.register_session_in_context(
                session_id,
                workspace_id,
                ctx_id,
                session_name_for_save,
                display_cmd,
            )?;
            staged.set_session_options(session_id, label_for_save, mouse_mode)?;
            Ok(())
        })
        .await;

    if let Err(err) = register_result {
        let _ = app
            .with_runtime_async(move |rt| {
                let _ = rt.terminate_session(session_id);
                Ok::<_, std::convert::Infallible>(())
            })
            .await;
        return Err(err.into());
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
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<Json<NavigationContext>, ApiError> {
    let session_id = SessionId(raw_id);
    let ctx = app
        .mutate_and_save_async(move |guard| {
            Ok::<_, DomainError>(guard.switch_session(session_id)?.clone())
        })
        .await?;
    Ok(Json(ctx))
}

#[derive(Deserialize)]
pub struct RenameSessionRequest {
    pub name: String,
}

pub async fn rename_session(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<RenameSessionRequest>,
) -> Result<StatusCode, ApiError> {
    let session_id = SessionId(raw_id);
    app.mutate_and_save_async(move |guard| guard.rename_session(session_id, req.name))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete_session(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let session_id = SessionId(raw_id);
    let _ = app
        .with_runtime_async(move |rt| {
            let _ = rt.terminate_session(session_id);
            Ok::<_, std::convert::Infallible>(())
        })
        .await;
    app.mutate_and_save_async(move |guard| guard.remove_session(session_id))
        .await?;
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
pub struct SessionInputRequest {
    pub text: Option<String>,
    pub key: Option<String>,
    pub press_enter: Option<bool>,
}

pub async fn send_session_input(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<SessionInputRequest>,
) -> Result<StatusCode, ApiError> {
    let session_id = SessionId(raw_id);
    app.with_runtime_async(move |rt| -> Result<(), ApiError> {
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
        Ok(())
    })
    .await?;

    let _ = app
        .update_session_attention_async(session_id, AttentionState::Working)
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct SessionAttentionRequest {
    pub attention: AttentionState,
}

pub async fn set_session_attention(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<SessionAttentionRequest>,
) -> Result<StatusCode, ApiError> {
    let session_id = SessionId(raw_id);
    app.update_session_attention_async(session_id, req.attention)
        .await?;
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
    let content = app
        .with_runtime_async(move |rt| {
            rt.capture_pane(session_id, lines)
                .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))
        })
        .await?;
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
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Query(query): Query<WsQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let session_id = SessionId(raw_id);
    let cols = query.cols.unwrap_or(120).clamp(20, 400);
    let rows = query.rows.unwrap_or(40).clamp(8, 200);
    let geometry = ViewportGeometry::new(cols, rows)?;
    Ok(ws.on_upgrade(move |socket| handle_session_ws(socket, app, session_id, geometry)))
}

fn maybe_mark_ws_working(
    app: &Arc<AppState>,
    session_id: SessionId,
    last_input_mark: &mut Option<tokio::time::Instant>,
) {
    let now = tokio::time::Instant::now();
    if let Some(prev) = *last_input_mark {
        if now.duration_since(prev) < std::time::Duration::from_secs(2) {
            return;
        }
    }
    *last_input_mark = Some(now);
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let is_idle = app
            .read_state_async(move |guard| {
                guard
                    .sessions()
                    .iter()
                    .find(|s| s.id == session_id)
                    .is_some_and(|s| s.attention == AttentionState::Idle)
            })
            .await
            .unwrap_or(false);
        if is_idle {
            let _ = app
                .update_session_attention_async(session_id, AttentionState::Working)
                .await;
        }
    });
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

    let attached = match app
        .with_runtime_async(move |rt| rt.attach_pty(session_id, attach_geometry))
        .await
    {
        Ok(pty) => Ok(pty),
        Err(crate::state::RuntimeTaskError::Action(err)) => Err(err),
        Err(_) => return,
    };

    let (mut sender, mut receiver) = socket.split();

    let mut pty = match attached {
        Ok(pty) => pty,
        Err(err) => {
            let still_alive = is_session_alive_in_tmux(&app, session_id).await;
            if !still_alive {
                reap_single_session(&app, session_id).await;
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

    let mut pty = pty;

    let mut pty_eof = false;
    let mut last_input_mark: Option<tokio::time::Instant> = None;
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
                                            let _ = pty.resize(geom);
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
                        if pty.write_all(s.as_bytes()).is_err() {
                            break;
                        }
                        maybe_mark_ws_working(&app, session_id, &mut last_input_mark);
                    }
                    Message::Binary(bytes) => {
                        if pty.write_all(&bytes).is_err() {
                            break;
                        }
                        maybe_mark_ws_working(&app, session_id, &mut last_input_mark);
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
        if !is_session_alive_in_tmux(&app, session_id).await {
            reap_single_session(&app, session_id).await;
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

async fn is_session_alive_in_tmux(app: &AppState, session_id: SessionId) -> bool {
    let target = session_id.tmux_name();
    app.with_runtime_async(move |rt| {
        Ok::<_, std::convert::Infallible>(match rt.list_live_sessions() {
            Ok(list) => list.iter().any(|s| s.tmux_name == target),
            Err(_) => true,
        })
    })
    .await
    .unwrap_or(true)
}

async fn reap_single_session(app: &AppState, session_id: SessionId) {
    let _ = app
        .mutate_and_save_async(move |guard| -> Result<(), std::convert::Infallible> {
            let _ = guard.remove_session(session_id);
            Ok(())
        })
        .await;
    if let Ok(mut leases) = app.leases.lock() {
        leases.remove(&session_id);
    }
}
