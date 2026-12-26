//! Origin, LAN pairing, and RemoteProxy channel authentication.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;

use super::ApiError;
use crate::state::{AppState, IngressChannel};

fn extract_origin_authority(origin: &str, channel: IngressChannel) -> Option<&str> {
    let rest = match channel {
        IngressChannel::Loopback => origin.strip_prefix("http://")?,
        IngressChannel::HomeLan | IngressChannel::RemoteProxy => origin.strip_prefix("https://")?,
    };
    let authority = rest.split('/').next()?;
    if authority.is_empty() {
        None
    } else {
        Some(authority)
    }
}

/// Rejects cross-origin browser requests and WebSocket upgrades (CSWSH / CSRF protection).
pub fn check_same_origin(headers: &HeaderMap) -> Result<(), ApiError> {
    check_same_origin_for_channel(headers, IngressChannel::Loopback, false)
}

fn is_safe_top_level_navigation(
    method: &axum::http::Method,
    path: &str,
    headers: &HeaderMap,
) -> bool {
    if !matches!(*method, axum::http::Method::GET | axum::http::Method::HEAD) || path != "/" {
        return false;
    }
    let mode_ok = headers
        .get("Sec-Fetch-Mode")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .is_some_and(|v| v.eq_ignore_ascii_case("navigate"));
    let dest_ok = headers
        .get("Sec-Fetch-Dest")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .is_some_and(|v| v.eq_ignore_ascii_case("document"));
    mode_ok && dest_ok
}

fn is_valid_optional_port(suffix: &str) -> bool {
    suffix.is_empty()
        || suffix
            .strip_prefix(':')
            .is_some_and(|p| !p.is_empty() && p.parse::<u16>().is_ok())
}

fn is_loopback_host(host: &str) -> bool {
    if let Some(rest) = host.strip_prefix('[') {
        let Some((addr, after)) = rest.split_once(']') else {
            return false;
        };
        return addr == "::1" && is_valid_optional_port(after);
    }
    let (bare, valid_port) = match host.split_once(':') {
        Some((b, p)) => (b, !p.is_empty() && p.parse::<u16>().is_ok()),
        None => (host, true),
    };
    valid_port
        && matches!(
            bare.to_ascii_lowercase().as_str(),
            "127.0.0.1" | "localhost"
        )
}

fn check_same_origin_for_channel(
    headers: &HeaderMap,
    channel: IngressChannel,
    allow_cross_site_navigation: bool,
) -> Result<(), ApiError> {
    if let Some(sfs) = headers
        .get("Sec-Fetch-Site")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
    {
        if sfs.eq_ignore_ascii_case("cross-site") && !allow_cross_site_navigation {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "Cross-site request rejected",
            ));
        }
    }
    let Some(origin_val) = headers.get(axum::http::header::ORIGIN) else {
        return Ok(());
    };
    let origin = origin_val.to_str().unwrap_or_default();
    let Some(origin_authority) = extract_origin_authority(origin, channel) else {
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
            if k.trim() == "__Host-cockpit_lan" {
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
    check_channel_auth_inner(headers, channel, state, false)
}

fn check_channel_auth_inner(
    headers: &HeaderMap,
    channel: IngressChannel,
    state: &AppState,
    allow_cross_site_navigation: bool,
) -> Result<(), ApiError> {
    check_same_origin_for_channel(headers, channel, allow_cross_site_navigation)?;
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
            // it MUST be valid UTF-8 targeting localhost / 127.0.0.1 / [::1].
            if let Some(host_val) = headers.get(axum::http::header::HOST) {
                let Ok(host) = host_val.to_str() else {
                    return Err(ApiError::new(
                        StatusCode::FORBIDDEN,
                        "Invalid Host header on loopback channel",
                    ));
                };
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

/// Router-level middleware enforcing unspoofable listener-tagged `IngressChannel` auth.
pub async fn enforce_channel_auth(
    State(app): State<Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(channel) = req.extensions().get::<IngressChannel>().copied() else {
        return ApiError::new(
            StatusCode::FORBIDDEN,
            "Missing ingress channel classification",
        )
        .into_response();
    };
    let path = req.uri().path();
    let is_static_shell = path == "/"
        || path == "/manifest.webmanifest"
        || path == "/icon.svg"
        || path == "/sw.js"
        || path.starts_with("/static/");
    match channel {
        IngressChannel::RemoteProxy => {
            let allow_nav = is_safe_top_level_navigation(req.method(), path, req.headers());
            if let Err(err) = check_channel_auth_inner(req.headers(), channel, &app, allow_nav) {
                return err.into_response();
            }
        }
        IngressChannel::Loopback => {
            let is_public = is_static_shell || path == "/healthz" || path == "/api/v1/auth/pair";
            if is_public {
                if let Some(host_val) = req.headers().get(axum::http::header::HOST) {
                    let Ok(host) = host_val.to_str() else {
                        return ApiError::new(
                            StatusCode::FORBIDDEN,
                            "Invalid Host header on loopback channel",
                        )
                        .into_response();
                    };
                    if !is_loopback_host(host) {
                        return ApiError::new(
                            StatusCode::FORBIDDEN,
                            "Host header not allowed on loopback channel",
                        )
                        .into_response();
                    }
                }
            } else if let Err(err) = check_channel_auth(req.headers(), channel, &app) {
                return err.into_response();
            }
        }
        IngressChannel::HomeLan => {
            let is_lan_public = is_static_shell || path == "/api/v1/auth/pair";
            if !is_lan_public {
                let revoke_rx = app.lan_session_epoch.subscribe();
                if let Err(err) = check_channel_auth(req.headers(), channel, &app) {
                    return err.into_response();
                }
                req.extensions_mut()
                    .insert(crate::state::LanRevokeRx(revoke_rx));
            }
        }
    }
    next.run(req).await
}

#[derive(Deserialize)]
pub struct PairLanRequest {
    pub token: String,
}

const MAX_THROTTLE_PEERS: usize = 1024;

/// Exchanges a Home LAN pairing token for an `__Host-cockpit_lan` `HttpOnly; Secure; SameSite=Strict` cookie.
pub async fn pair_lan_client(
    channel: Option<Extension<IngressChannel>>,
    peer_ip: Option<Extension<crate::lan::LanPeerIp>>,
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    Json(req): Json<PairLanRequest>,
) -> Result<Response, ApiError> {
    if !matches!(channel, Some(Extension(IngressChannel::HomeLan))) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "LAN pairing is only available on the Home LAN listener",
        ));
    }
    check_same_origin_for_channel(&headers, IngressChannel::HomeLan, false)?;
    let ip = peer_ip
        .map(|Extension(p)| p.0)
        .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
    let now = tokio::time::Instant::now();
    if let Ok(mut throttle) = app.lan_pair_throttle.lock() {
        if let Some(entry) = throttle.peers.get_mut(&ip) {
            if let Some(until) = entry.locked_until {
                if now < until {
                    return Err(ApiError::new(
                        StatusCode::TOO_MANY_REQUESTS,
                        "Too many failed LAN password attempts; try again later",
                    ));
                }
                entry.locked_until = None;
                entry.failed_attempts = 0;
            }
        }
    }
    let auth = app.auth_snapshot();
    let Some(creds) = auth.lan_auth else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "LAN access is not enabled on this Cockpit instance",
        ));
    };
    let candidate = req.token.trim().to_owned();
    let verified = if crate::lan::is_valid_lan_password(&candidate) {
        let Ok(permit) = app.lan_pair_semaphore.try_acquire() else {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many concurrent LAN login attempts; try again shortly",
            ));
        };
        let hash_for_verify = creds.password_hash.clone();
        let ok = tokio::task::spawn_blocking(move || {
            crate::lan::verify_lan_password(&candidate, &hash_for_verify)
        })
        .await
        .unwrap_or(false);
        drop(permit);
        ok
    } else {
        false
    };
    if !verified {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if let Ok(mut throttle) = app.lan_pair_throttle.lock() {
            if throttle.peers.len() >= MAX_THROTTLE_PEERS && !throttle.peers.contains_key(&ip) {
                let now_prune = tokio::time::Instant::now();
                throttle
                    .peers
                    .retain(|_, v| v.locked_until.is_some_and(|u| now_prune < u));
                if throttle.peers.len() >= MAX_THROTTLE_PEERS {
                    if let Some(evict_ip) = throttle
                        .peers
                        .iter()
                        .min_by_key(|(_, v)| {
                            (v.locked_until.is_some(), v.lockout_level, v.failed_attempts)
                        })
                        .map(|(k, _)| *k)
                    {
                        throttle.peers.remove(&evict_ip);
                    }
                }
            }
            let entry = throttle.peers.entry(ip).or_default();
            entry.failed_attempts = entry.failed_attempts.saturating_add(1);
            if entry.failed_attempts >= 5 {
                let shift = entry.lockout_level.min(6);
                let secs = 15_u64.saturating_mul(1_u64 << shift).min(900);
                entry.locked_until =
                    tokio::time::Instant::now().checked_add(std::time::Duration::from_secs(secs));
                entry.failed_attempts = 0;
                entry.lockout_level = entry.lockout_level.saturating_add(1);
            }
        }
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "Invalid LAN password",
        ));
    }
    if let Ok(mut throttle) = app.lan_pair_throttle.lock() {
        throttle.peers.remove(&ip);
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
