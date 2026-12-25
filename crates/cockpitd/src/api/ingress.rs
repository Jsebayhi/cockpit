//! Ingress status, Home LAN HTTPS toggle, plugins, and healthz handlers.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::extract::{Extension, Path as AxumPath, State};
use axum::http::StatusCode;
use axum::Json;
use cockpit_core::{PluginId, PluginSnapshot};
use serde::{Deserialize, Serialize};

use super::ApiError;
use crate::state::{AppState, IngressChannel};

#[derive(Serialize)]
pub struct IngressStatusResponse {
    pub can_manage: bool,
    pub lan_enabled: bool,
    pub lan_url: Option<String>,
    pub lan_password_set: bool,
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
    let lan_password_set = if can_manage {
        auth.lan_auth.is_some()
            || crate::paths::cockpit_state_dir()
                .is_some_and(|d| crate::lan::load_lan_auth(&d).is_some())
    } else {
        false
    };
    IngressStatusResponse {
        can_manage,
        lan_enabled,
        lan_url,
        lan_password_set,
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
pub struct UpdateLanPasswordRequest {
    pub password: String,
}

pub async fn update_lan_password(
    channel: Option<Extension<IngressChannel>>,
    State(app): State<Arc<AppState>>,
    Json(req): Json<UpdateLanPasswordRequest>,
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
    let state_dir = crate::paths::ensure_cockpit_state_dir()
        .map_err(|e| ApiError::internal(format!("state dir error: {e}")))?;
    let pw = req.password;
    let creds = tokio::task::spawn_blocking(move || crate::lan::save_lan_password(&state_dir, &pw))
        .await
        .map_err(|e| ApiError::internal(format!("password task failed: {e}")))?
        .map_err(|msg| ApiError::new(StatusCode::BAD_REQUEST, msg))?;
    if app.lan_active.load(Ordering::SeqCst) {
        if let Ok(mut auth) = app.auth.write() {
            auth.lan_auth = Some(creds);
        }
        app.revoke_lan_sessions();
    }
    Ok(Json(build_ingress_status(&app, ch)))
}

#[derive(Deserialize)]
pub struct ToggleLanRequest {
    pub enabled: bool,
    pub port: Option<u16>,
    #[serde(default)]
    pub password: Option<String>,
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
            auth.lan_auth = None;
            auth.lan_url = None;
            auth.gateway_mac = None;
        }
        app.revoke_lan_sessions();
        return Ok(Json(build_ingress_status(&app, ch)));
    }
    app.revoke_lan_sessions();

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

    let state_dir = crate::paths::ensure_cockpit_state_dir()
        .map_err(|e| ApiError::internal(format!("state dir error: {e}")))?;
    let maybe_pw = req.password.filter(|p| !p.trim().is_empty());
    let state_dir_for_auth = state_dir.clone();
    let creds = tokio::task::spawn_blocking(move || match maybe_pw {
        Some(pw) => crate::lan::save_lan_password(&state_dir_for_auth, &pw),
        None => crate::lan::load_lan_auth(&state_dir_for_auth).ok_or_else(|| {
            "Set a LAN password (at least 8 characters) before enabling Home LAN".to_owned()
        }),
    })
    .await
    .map_err(|e| ApiError::internal(format!("auth task failed: {e}")))?
    .map_err(|msg| ApiError::new(StatusCode::BAD_REQUEST, msg))?;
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
        auth.lan_auth = Some(creds);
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
    let lan_epoch = app.lan_session_epoch.clone();
    tokio::spawn(async move {
        crate::lan::serve_lan_https(cfg, acceptor, lan_router, lan_active, rx, lan_epoch).await;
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
        version: env!("COCKPIT_EFFECTIVE_VERSION"),
        git_sha: env!("COCKPIT_GIT_SHA"),
    })
}
