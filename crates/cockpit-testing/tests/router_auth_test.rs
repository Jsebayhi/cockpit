//! Router auth, ingress boundaries, UI asset headers, and remote-ingress Unix socket tests.

use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::Extension;
use cockpit_testing::{TempDir, TestClient};
use cockpitd::build_router;
use cockpitd::state::{AppState, AuthConfig, IngressChannel};
use serde_json::{json, Value};

fn make_app(dir: &TempDir, auth: AuthConfig) -> Arc<AppState> {
    TestClient::new(dir, auth).app
}

async fn send_req(
    router: &axum::Router,
    req: Request<Body>,
) -> Result<(StatusCode, axum::http::HeaderMap, String), Box<dyn std::error::Error>> {
    let resp = tower::ServiceExt::oneshot(router.clone(), req).await?;
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024).await?;
    Ok((
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    ))
}

async fn json_req(
    router: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
    let mut builder = Request::builder().method(method).uri(uri);
    let req = if let Some(val) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        builder.body(Body::from(val.to_string()))?
    } else {
        builder.body(Body::empty())?
    };
    let (status, _hdrs, text) = send_req(router, req).await?;
    let parsed = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or(Value::String(text))
    };
    Ok((status, parsed))
}

#[tokio::test]
async fn router_ui_assets_and_channel_auth_boundaries_work(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("cockpit-auth")?;
    let creds = cockpitd::lan::save_lan_password(&dir.0, "router-auth-secret")?;
    let app = make_app(
        &dir,
        AuthConfig {
            remote_allowed_user: Some("owner@example.com".to_owned()),
            lan_auth: Some(creds),
            lan_url: Some("https://192.168.1.42:7443".to_owned()),
            gateway_mac: Some("aa:bb:cc:dd:ee:01".to_owned()),
        },
    );

    // 1. Public UI + PWA manifest + icon + healthz with security headers
    let loopback = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::Loopback));
    let (st, hdrs, html) = send_req(&loopback, Request::get("/").body(Body::empty())?).await?;
    assert_eq!(st, StatusCode::OK);
    assert!(html.contains("Cockpit"));
    assert!(hdrs.contains_key(header::CONTENT_SECURITY_POLICY));
    assert_eq!(
        hdrs.get(header::X_FRAME_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );

    // Modular static CSS & ES module routes (public + strict MIME + 404 for unknown)
    let (st, hdrs, css_body) = send_req(
        &loopback,
        Request::get("/static/css/tokens.css").body(Body::empty())?,
    )
    .await?;
    assert_eq!(st, StatusCode::OK);
    assert!(css_body.contains(":root"));
    assert_eq!(
        hdrs.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("text/css; charset=utf-8")
    );
    let (st, hdrs, js_body) = send_req(
        &loopback,
        Request::get("/static/js/app.js").body(Body::empty())?,
    )
    .await?;
    assert_eq!(st, StatusCode::OK);
    assert!(js_body.contains("initOverlayDismissal"));
    assert_eq!(
        hdrs.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("text/javascript; charset=utf-8")
    );
    let (st, _, _) = send_req(
        &loopback,
        Request::get("/static/js/does-not-exist.js").body(Body::empty())?,
    )
    .await?;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, hdrs, manifest) = send_req(
        &loopback,
        Request::get("/manifest.webmanifest").body(Body::empty())?,
    )
    .await?;
    assert_eq!(st, StatusCode::OK);
    assert!(manifest.contains("\"standalone\""));
    assert_eq!(
        hdrs.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("application/manifest+json")
    );

    let (st, _hdrs, svg) =
        send_req(&loopback, Request::get("/icon.svg").body(Body::empty())?).await?;
    assert_eq!(st, StatusCode::OK);
    assert!(svg.contains("<svg"));

    let (st, health) = json_req(&loopback, Method::GET, "/healthz", None).await?;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health.get("status").and_then(Value::as_str), Some("ok"));

    // 2. Router without IngressChannel extension MUST fail closed (403)
    let untagged = build_router(Arc::clone(&app));
    let (st, _) = json_req(&untagged, Method::GET, "/api/v1/state", None).await?;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 3. HomeLan channel requires pairing cookie; /api/v1/auth/pair mints __Host-cockpit_lan
    let lan = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::HomeLan));
    let (st, _) = json_req(&lan, Method::GET, "/api/v1/state", None).await?;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let pair_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/pair")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "token": "router-auth-secret" }).to_string(),
        ))?;
    let (st, hdrs, _) = send_req(&lan, pair_req).await?;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let set_cookie = hdrs
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .ok_or("expected Set-Cookie header from /api/v1/auth/pair")?;
    assert!(set_cookie.contains("__Host-cockpit_lan="));

    // Paired HomeLan client can read state & ingress (can_manage=false), but gets 403 on host-only admin routes
    let cookie_val = set_cookie.split(';').next().unwrap_or("").to_owned();
    let req_ing = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/ingress")
        .header(header::COOKIE, &cookie_val)
        .body(Body::empty())?;
    let (st, _, ing_txt) = send_req(&lan, req_ing).await?;
    assert_eq!(st, StatusCode::OK);
    let ing_json: Value = serde_json::from_str(&ing_txt)?;
    assert_eq!(
        ing_json.get("can_manage").and_then(Value::as_bool),
        Some(false)
    );

    let req_admin = Request::builder()
        .method(Method::PUT)
        .uri("/api/v1/ingress/remote-user")
        .header(header::COOKIE, &cookie_val)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "allowed_user": "evil@x.com" }).to_string(),
        ))?;
    let (st, _, _) = send_req(&lan, req_admin).await?;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let req_plugin_start = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/plugins/tailscale/start")
        .header(header::COOKIE, &cookie_val)
        .body(Body::empty())?;
    let (st, _, _) = send_req(&lan, req_plugin_start).await?;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let req_lan_toggle = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/ingress/lan")
        .header(header::COOKIE, &cookie_val)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "enabled": false }).to_string()))?;
    let (st, _, _) = send_req(&lan, req_lan_toggle).await?;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let req_plugin_logs = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/plugins/tailscale/logs")
        .header(header::COOKIE, &cookie_val)
        .body(Body::empty())?;
    let (st, _, _) = send_req(&lan, req_plugin_logs).await?;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 4. RemoteProxy channel enforces Tailscale-User-Login strictly and permits LAN ingress management
    let remote = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::RemoteProxy));
    let (st, _) = json_req(&remote, Method::GET, "/api/v1/state", None).await?;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let req_ts = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/state")
        .header("Tailscale-User-Login", "owner@example.com")
        .body(Body::empty())?;
    let (st, _, _) = send_req(&remote, req_ts).await?;
    assert_eq!(st, StatusCode::OK);

    let req_ts_ing = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/ingress")
        .header("Tailscale-User-Login", "owner@example.com")
        .body(Body::empty())?;
    let (st, _, ts_ing_txt) = send_req(&remote, req_ts_ing).await?;
    assert_eq!(st, StatusCode::OK);
    let ts_ing_json: Value = serde_json::from_str(&ts_ing_txt)?;
    assert_eq!(
        ts_ing_json.get("can_manage").and_then(Value::as_bool),
        Some(true)
    );

    let req_ts_lan = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/ingress/lan")
        .header("Tailscale-User-Login", "owner@example.com")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "enabled": false }).to_string()))?;
    let (st, _, _) = send_req(&remote, req_ts_lan).await?;
    assert_eq!(st, StatusCode::OK);

    Ok(())
}

#[tokio::test]
async fn remote_ingress_unix_socket_enforces_remote_proxy_auth_and_shuts_down(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("cockpit-auth")?;
    let app = make_app(
        &dir,
        AuthConfig {
            remote_allowed_user: Some("owner@example.com".to_owned()),
            ..AuthConfig::default()
        },
    );
    let remote_router =
        build_router(Arc::clone(&app)).layer(Extension(IngressChannel::RemoteProxy));
    let (tx, rx) = tokio::sync::watch::channel(false);

    let dir_path = dir.0.clone();
    let handle = tokio::spawn(async move {
        cockpitd::plugins::serve_remote_ingress_unix_socket_at(&dir_path, remote_router, rx).await;
    });

    let sock_path = dir.0.join("ingress").join("remote-ingress.sock");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !sock_path.exists() {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(sock_path.exists(), "expected remote-ingress.sock to bind");

    // Helper for raw HTTP/1.1 request over the Unix socket
    async fn unix_http(
        sock: &PathBuf,
        raw_req: &str,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let mut s = tokio::net::UnixStream::connect(sock).await?;
        s.write_all(raw_req.as_bytes()).await?;
        let mut out = Vec::new();
        let mut buf = [0_u8; 2048];
        let n = tokio::time::timeout(std::time::Duration::from_secs(2), s.read(&mut buf)).await??;
        if let Some(sl) = buf.get(..n) {
            out.extend_from_slice(sl);
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    let health = unix_http(
        &sock_path,
        "GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await?;
    assert!(health.starts_with("HTTP/1.1 200 OK"));

    let unauth = unix_http(
        &sock_path,
        "GET /api/v1/state HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await?;
    assert!(unauth.starts_with("HTTP/1.1 403 Forbidden"));

    let authed = unix_http(
        &sock_path,
        "GET /api/v1/state HTTP/1.1\r\nHost: localhost\r\nTailscale-User-Login: owner@example.com\r\nConnection: close\r\n\r\n",
    )
    .await?;
    assert!(authed.starts_with("HTTP/1.1 200 OK"));

    let _ = tx.send(true);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), handle).await;
    Ok(())
}
