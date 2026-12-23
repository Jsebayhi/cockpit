//! Origin, LAN pairing, and RemoteProxy channel authentication.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;

use super::ApiError;
use crate::state::{AppState, IngressChannel};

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

fn current_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = usize::from(a.len() != b.len());
    for i in 0..max_len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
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
            let Some(creds) = &auth.lan_auth else {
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
            if !crate::lan::verify_lan_session_cookie(
                &creds.session_secret,
                provided,
                current_unix_secs(),
            ) {
                return Err(ApiError::new(
                    StatusCode::UNAUTHORIZED,
                    "Invalid or expired LAN session",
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
        || path == "/sw.js"
        || path == "/healthz"
        || path == "/api/v1/auth/pair"
        || path.starts_with("/static/");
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
    let now = tokio::time::Instant::now();
    if let Ok(mut throttle) = app.lan_pair_throttle.lock() {
        if let Some(until) = throttle.locked_until {
            if now < until {
                return Err(ApiError::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many failed LAN password attempts; try again in 15 seconds",
                ));
            }
            throttle.locked_until = None;
            throttle.failed_attempts = 0;
        }
    }
    let Ok(_permit) = app.lan_pair_semaphore.try_acquire() else {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many concurrent LAN login attempts; try again shortly",
        ));
    };
    let auth = app.auth_snapshot();
    let Some(creds) = auth.lan_auth else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "LAN access is not enabled on this Cockpit instance",
        ));
    };
    let candidate = req.token.trim().to_owned();
    let verified = if crate::lan::is_valid_lan_password(&candidate) {
        let hash_for_verify = creds.password_hash.clone();
        tokio::task::spawn_blocking(move || {
            crate::lan::verify_lan_password(&candidate, &hash_for_verify)
        })
        .await
        .unwrap_or(false)
    } else {
        false
    };
    if !verified {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if let Ok(mut throttle) = app.lan_pair_throttle.lock() {
            throttle.failed_attempts = throttle.failed_attempts.saturating_add(1);
            if throttle.failed_attempts >= 5 {
                throttle.locked_until =
                    tokio::time::Instant::now().checked_add(std::time::Duration::from_secs(15));
            }
        }
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "Invalid LAN password",
        ));
    }
    if let Ok(mut throttle) = app.lan_pair_throttle.lock() {
        throttle.failed_attempts = 0;
        throttle.locked_until = None;
    }
    let expires_unix = current_unix_secs().saturating_add(2_592_000);
    let signed_cookie = crate::lan::sign_lan_session_cookie(&creds.session_secret, expires_unix);
    let cookie = format!(
        "__Host-cockpit_lan={signed_cookie}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=2592000"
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
