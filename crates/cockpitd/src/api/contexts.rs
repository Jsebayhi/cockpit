//! BrowsingContext and NavigationContext CRUD, tab management, and Web Tab WS handlers.

use std::sync::Arc;

use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use cockpit_core::{
    BrowsingContext, BrowsingContextId, DomainError, NavigationContext, NavigationContextId,
    SessionId, Tab, TabId, TabKind, WorkspaceId,
};
use serde::Deserialize;
use uuid::Uuid;

use super::ApiError;
use crate::state::{AppState, IngressChannel};

pub async fn list_browsing_contexts(
    State(app): State<Arc<AppState>>,
) -> Result<Json<Vec<BrowsingContext>>, ApiError> {
    let contexts = app
        .read_state_async(|guard| guard.browsing_contexts().to_vec())
        .await?;
    Ok(Json(contexts))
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
    let id = BrowsingContextId::new(req.id)?;
    let ctx = BrowsingContext::new(id, req.name, req.color)?;
    let saved = ctx.clone();
    app.mutate_and_save_async(move |guard| guard.add_browsing_context(saved))
        .await?;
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
    let id = BrowsingContextId::new(raw_id)?;
    let updated = app
        .mutate_and_save_async(move |guard| {
            Ok::<_, DomainError>(
                guard
                    .update_browsing_context(&id, req.name, req.color)?
                    .clone(),
            )
        })
        .await?;
    Ok(Json(updated))
}

pub async fn delete_browsing_context(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    let id = BrowsingContextId::new(raw_id)?;
    let id_for_save = id.clone();
    app.mutate_and_save_async(move |guard| guard.remove_browsing_context(&id_for_save))
        .await?;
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
    let id = BrowsingContextId::new(raw_id)?;
    let id_for_read = id.clone();
    let exists = app
        .read_state_async(move |guard| guard.browsing_context(&id_for_read).is_some())
        .await?;
    if !exists {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!("browsing context '{}' not found", id.as_str()),
        ));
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
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("COCKPIT_") {
            cmd.env_remove(&k);
        }
    }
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
    state
        .navigation_contexts()
        .iter()
        .any(|ctx| ctx.tabs().iter().any(matches_tab))
}

/// Live CDP WebSocket stream for a `TabKind::Web` tab (`Page.startScreencast` + `Input.dispatch*`).
pub async fn web_tab_ws(
    channel: Option<axum::Extension<crate::state::IngressChannel>>,
    lan_revoke: Option<axum::Extension<crate::state::LanRevokeRx>>,
    State(app): State<Arc<AppState>>,
    AxumPath((raw_id, raw_tab_id)): AxumPath<(String, Uuid)>,
    Query(query): Query<WebTabWsQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let bctx_id = BrowsingContextId::new(raw_id)?;
    let tab_id = TabId(raw_tab_id);
    let bctx_for_read = bctx_id.clone();
    let (has_bctx, has_tab) = app
        .read_state_async(move |guard| {
            (
                guard.browsing_context(&bctx_for_read).is_some(),
                tab_exists_for_browsing_context(guard, tab_id, &bctx_for_read),
            )
        })
        .await?;
    if !has_bctx {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!("browsing context '{}' not found", bctx_id.as_str()),
        ));
    }
    if !has_tab {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!(
                "web tab '{}' not found for browsing context '{}'",
                tab_id.0,
                bctx_id.as_str()
            ),
        ));
    }
    let mut blocked_ports = vec![app.loopback_port, app.loopback_port.saturating_add(1)];
    blocked_ports.extend(app.browser.active_debug_ports());
    let initial_url = crate::browser::validate_web_tab_target_url(&query.url, &blocked_ports)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))?;
    let manager = Arc::clone(&app.browser);
    let base_blocked = vec![app.loopback_port, app.loopback_port.saturating_add(1)];
    let lan_revoke_rx = if matches!(
        channel,
        Some(axum::Extension(crate::state::IngressChannel::HomeLan))
    ) {
        let rx = lan_revoke
            .map(|axum::Extension(r)| r.0)
            .unwrap_or_else(|| app.lan_session_epoch.subscribe());
        if rx.has_changed().unwrap_or(true) || app.auth_snapshot().lan_auth.is_none() {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "LAN session revoked",
            ));
        }
        Some(rx)
    } else {
        None
    };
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
                lan_revoke_rx,
            )
            .await;
        }))
}

#[derive(Deserialize)]
pub struct OpenTabRequest {
    pub title: String,
    pub payload: TabKind,
}

#[derive(Deserialize)]
pub struct CreateNavigationContextRequest {
    pub name: String,
    pub workspace_id: Uuid,
}

pub async fn create_navigation_context(
    State(app): State<Arc<AppState>>,
    Json(req): Json<CreateNavigationContextRequest>,
) -> Result<(StatusCode, Json<NavigationContext>), ApiError> {
    let workspace_id = WorkspaceId(req.workspace_id);
    let ctx = app
        .mutate_and_save_async(move |guard| {
            let ctx_id = guard
                .create_navigation_context(req.name, workspace_id)
                .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
            guard
                .navigation_context(ctx_id)
                .cloned()
                .ok_or_else(|| ApiError::internal("created navigation context missing"))
        })
        .await?;

    Ok((StatusCode::CREATED, Json(ctx)))
}

#[derive(Deserialize)]
pub struct UpdateNavigationContextRequest {
    pub name: Option<String>,
    pub expanded_dirs: Option<Vec<String>>,
}

pub async fn update_navigation_context(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<UpdateNavigationContextRequest>,
) -> Result<Json<NavigationContext>, ApiError> {
    let ctx_id = NavigationContextId(raw_id);
    let updated = app
        .mutate_and_save_async(move |guard| {
            {
                let ctx = guard.navigation_context_mut(ctx_id)?;
                if let Some(name) = req.name {
                    ctx.rename(name)?;
                }
                if let Some(dirs) = req.expanded_dirs {
                    ctx.set_expanded_dirs(dirs);
                }
            }
            guard
                .navigation_context(ctx_id)
                .cloned()
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "navigation context not found"))
        })
        .await?;
    Ok(Json(updated))
}

pub async fn delete_navigation_context(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let ctx_id = NavigationContextId(raw_id);
    let web_tabs_to_close: Vec<(BrowsingContextId, TabId)> = app
        .mutate_and_save_async(move |guard| {
            let web_tabs = guard
                .navigation_context(ctx_id)
                .map(|ctx| {
                    ctx.tabs()
                        .iter()
                        .filter_map(|t| match &t.payload {
                            TabKind::Web {
                                browsing_context_id,
                                ..
                            } => Some((browsing_context_id.clone(), t.id)),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            guard.delete_navigation_context(ctx_id)?;
            Ok::<_, ApiError>(web_tabs)
        })
        .await?;
    for (bctx_id, tab_id) in web_tabs_to_close {
        app.browser.close_tab(&bctx_id, tab_id).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn open_context_tab(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ctx_id): AxumPath<Uuid>,
    Json(req): Json<OpenTabRequest>,
) -> Result<(StatusCode, Json<Tab>), ApiError> {
    let ctx_id = NavigationContextId(raw_ctx_id);
    let tab = Tab {
        id: TabId::new(),
        title: req.title,
        payload: req.payload,
    };

    let tab_to_open = tab.clone();
    app.mutate_and_save_async(move |guard| {
        guard.navigation_context_mut(ctx_id)?.open_tab(tab_to_open)
    })
    .await?;
    Ok((StatusCode::CREATED, Json(tab)))
}

pub async fn close_context_tab(
    State(app): State<Arc<AppState>>,
    AxumPath((raw_ctx_id, raw_tab_id)): AxumPath<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let ctx_id = NavigationContextId(raw_ctx_id);
    let tab_id = TabId(raw_tab_id);
    let closed_web_bctx = app
        .mutate_and_save_async(move |guard| {
            let nav = guard.navigation_context_mut(ctx_id)?;
            let web_bctx = nav.tabs().iter().find_map(|t| match &t.payload {
                TabKind::Web {
                    browsing_context_id,
                    ..
                } if t.id == tab_id => Some(browsing_context_id.clone()),
                _ => None,
            });
            nav.close_tab(tab_id)?;
            Ok::<_, DomainError>(web_bctx)
        })
        .await?;
    if let Some(bctx_id) = closed_web_bctx {
        app.browser.close_tab(&bctx_id, tab_id).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn focus_context_tab(
    State(app): State<Arc<AppState>>,
    AxumPath((raw_ctx_id, raw_tab_id)): AxumPath<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let ctx_id = NavigationContextId(raw_ctx_id);
    let tab_id = TabId(raw_tab_id);
    app.mutate_and_save_async(move |guard| guard.navigation_context_mut(ctx_id)?.focus_tab(tab_id))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct LinkSessionContextRequest {
    pub navigation_context_id: Uuid,
}

pub async fn link_session_navigation_context(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_session_id): AxumPath<Uuid>,
    Json(req): Json<LinkSessionContextRequest>,
) -> Result<Json<NavigationContext>, ApiError> {
    let session_id = SessionId(raw_session_id);
    let ctx_id = NavigationContextId(req.navigation_context_id);
    let ctx = app
        .mutate_and_save_async(move |guard| {
            guard.link_session_to_context(session_id, ctx_id)?;
            guard
                .navigation_context(ctx_id)
                .cloned()
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "navigation context not found"))
        })
        .await?;
    Ok(Json(ctx))
}
