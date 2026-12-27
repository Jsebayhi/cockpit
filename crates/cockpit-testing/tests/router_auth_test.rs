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

    let health_unauth = unix_http(
        &sock_path,
        "GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await?;
    assert!(health_unauth.starts_with("HTTP/1.1 403 Forbidden"));

    let health_auth = unix_http(
        &sock_path,
        "GET /healthz HTTP/1.1\r\nHost: localhost\r\nTailscale-User-Login: owner@example.com\r\nConnection: close\r\n\r\n",
    )
    .await?;
    assert!(health_auth.starts_with("HTTP/1.1 200 OK"));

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

#[tokio::test]
async fn batch1_channel_auth_host_check_and_per_ip_throttle_hold(
) -> Result<(), Box<dyn std::error::Error>> {
    use std::net::{IpAddr, Ipv4Addr};

    let dir = TempDir::new("cockpit-batch1")?;
    let state_dir = dir.0.join("state");
    let creds = cockpitd::lan::save_lan_password(&state_dir, "correct-horse-battery")?;
    let cookie_val = cockpitd::lan::sign_lan_session_cookie(&creds.session_secret, u64::MAX);
    let app = make_app(
        &dir,
        AuthConfig {
            remote_allowed_user: Some("owner@example.com".to_owned()),
            lan_auth: Some(creds),
            ..AuthConfig::default()
        },
    );

    // 1. RemoteProxy rejects unauthenticated /, /healthz, and /api/v1/auth/pair.
    let remote = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::RemoteProxy));
    for path in ["/", "/healthz"] {
        let (st, _) = json_req(&remote, Method::GET, path, None).await?;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "RemoteProxy should reject {path}"
        );
    }
    let (st, _) = json_req(
        &remote,
        Method::POST,
        "/api/v1/auth/pair",
        Some(json!({ "token": "correct-horse-battery" })),
    )
    .await?;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 2. Loopback rejects bad Host on / and /healthz, and rejects /api/v1/auth/pair.
    let loopback = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::Loopback));
    for path in ["/", "/healthz"] {
        let req = Request::builder()
            .method(Method::GET)
            .uri(path)
            .header(header::HOST, "evil.com:7000")
            .body(Body::empty())?;
        let (st, _, _) = send_req(&loopback, req).await?;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "Loopback should reject bad Host on {path}"
        );
    }
    let (st, _) = json_req(
        &loopback,
        Method::POST,
        "/api/v1/auth/pair",
        Some(json!({ "token": "correct-horse-battery" })),
    )
    .await?;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 3. Unprefixed `cockpit_lan` cookie is rejected on HomeLan; `__Host-cockpit_lan` succeeds.
    let lan = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::HomeLan));
    let req_unprefixed = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/state")
        .header(header::COOKIE, format!("cockpit_lan={cookie_val}"))
        .body(Body::empty())?;
    let (st, _, _) = send_req(&lan, req_unprefixed).await?;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let req_prefixed = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/state")
        .header(header::COOKIE, format!("__Host-cockpit_lan={cookie_val}"))
        .body(Body::empty())?;
    let (st, _, _) = send_req(&lan, req_prefixed).await?;
    assert_eq!(st, StatusCode::OK);

    // 4. Per-IP throttle locks out peer A after 5 failures without blocking peer B.
    let lan_peer_a = build_router(Arc::clone(&app))
        .layer(Extension(cockpitd::lan::LanPeerIp(IpAddr::V4(
            Ipv4Addr::new(192, 168, 1, 10),
        ))))
        .layer(Extension(IngressChannel::HomeLan));
    let lan_peer_b = build_router(Arc::clone(&app))
        .layer(Extension(cockpitd::lan::LanPeerIp(IpAddr::V4(
            Ipv4Addr::new(192, 168, 1, 20),
        ))))
        .layer(Extension(IngressChannel::HomeLan));

    for _ in 0..5 {
        let (st, _) = json_req(
            &lan_peer_a,
            Method::POST,
            "/api/v1/auth/pair",
            Some(json!({ "token": "wrong-password" })),
        )
        .await?;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
    let (st_locked, _) = json_req(
        &lan_peer_a,
        Method::POST,
        "/api/v1/auth/pair",
        Some(json!({ "token": "correct-horse-battery" })),
    )
    .await?;
    assert_eq!(st_locked, StatusCode::TOO_MANY_REQUESTS);

    let (st_peer_b, _) = json_req(
        &lan_peer_b,
        Method::POST,
        "/api/v1/auth/pair",
        Some(json!({ "token": "correct-horse-battery" })),
    )
    .await?;
    assert_eq!(st_peer_b, StatusCode::NO_CONTENT);

    // 5. `lan_session_epoch` increments on revocation.
    let mut epoch_rx = app.lan_session_epoch.subscribe();
    assert_eq!(*epoch_rx.borrow_and_update(), 0);
    app.revoke_lan_sessions();
    assert!(epoch_rx.has_changed()?);
    assert_eq!(*epoch_rx.borrow_and_update(), 1);

    Ok(())
}

#[tokio::test]
async fn batch3_security_headers_and_hardened_csp_apply_across_routes(
) -> Result<(), Box<dyn std::error::Error>> {
    use tower::ServiceExt;

    let dir = TempDir::new("cockpit-batch3")?;
    let app = make_app(&dir, AuthConfig::default());
    let loopback = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::Loopback));

    let req_index = Request::builder()
        .method(Method::GET)
        .uri("/")
        .header(header::HOST, "127.0.0.1:7000")
        .body(Body::empty())?;
    let resp_index = loopback.clone().oneshot(req_index).await?;
    assert_eq!(resp_index.status(), StatusCode::OK);
    let idx_headers = resp_index.headers();
    let csp = idx_headers
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(csp.contains("form-action 'none'"));
    assert!(csp.contains("frame-src 'self'"));
    assert!(!csp.contains(" ws: "));
    assert_eq!(
        idx_headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-cache")
    );
    assert_eq!(
        idx_headers
            .get("cross-origin-opener-policy")
            .and_then(|v| v.to_str().ok()),
        Some("same-origin")
    );

    let req_state = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/state")
        .header(header::HOST, "127.0.0.1:7000")
        .body(Body::empty())?;
    let resp_state = loopback.oneshot(req_state).await?;
    assert_eq!(resp_state.status(), StatusCode::OK);
    let api_headers = resp_state.headers();
    assert_eq!(
        api_headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        api_headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        api_headers
            .get(header::X_FRAME_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );

    Ok(())
}

#[tokio::test]
async fn loop2_batch_a_strict_host_scheme_sec_fetch_site_and_early_error_headers(
) -> Result<(), Box<dyn std::error::Error>> {
    use tower::ServiceExt;

    let dir = TempDir::new("cockpit-loop2-a")?;
    let state_dir = dir.0.join("state");
    let creds = cockpitd::lan::save_lan_password(&state_dir, "correct-horse-battery")?;
    let app = make_app(
        &dir,
        AuthConfig {
            remote_allowed_user: Some("owner@example.com".to_owned()),
            lan_auth: Some(creds),
            ..AuthConfig::default()
        },
    );

    let loopback = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::Loopback));
    for bad_host in ["[::1]evil.com", "localhost:evil", "[::1]:8080:9090"] {
        let req = Request::builder()
            .method(Method::GET)
            .uri("/api/v1/state")
            .header(header::HOST, bad_host)
            .body(Body::empty())?;
        let resp = loopback.clone().oneshot(req).await?;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "rejected {bad_host}");
        assert_eq!(
            resp.headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            resp.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
    }

    let req_cross_site = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/workspaces")
        .header(header::HOST, "127.0.0.1:7000")
        .header("Sec-Fetch-Site", "cross-site")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))?;
    let resp_cross = loopback.oneshot(req_cross_site).await?;
    assert_eq!(resp_cross.status(), StatusCode::FORBIDDEN);

    let lan = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::HomeLan));
    let req_http_origin = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/pair")
        .header(header::HOST, "192.168.1.10:7443")
        .header(header::ORIGIN, "http://192.168.1.10:7443")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "token": "correct-horse-battery" }).to_string(),
        ))?;
    let resp_http_origin = lan.oneshot(req_http_origin).await?;
    assert_eq!(resp_http_origin.status(), StatusCode::FORBIDDEN);

    Ok(())
}

#[tokio::test]
async fn remote_proxy_allows_safe_cross_site_top_level_pwa_navigation_only(
) -> Result<(), Box<dyn std::error::Error>> {
    use tower::ServiceExt;

    let dir = TempDir::new("cockpit-remote-pwa-nav")?;
    let app = make_app(
        &dir,
        AuthConfig {
            remote_allowed_user: Some("alice@example.com".to_owned()),
            ..AuthConfig::default()
        },
    );
    let remote = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::RemoteProxy));

    // 1. Safe top-level PWA document navigation on `/` with valid Tailscale-User-Login succeeds.
    let req_pwa_nav = Request::builder()
        .method(Method::GET)
        .uri("/")
        .header(header::HOST, "cockpit.tailnet.ts.net")
        .header("Tailscale-User-Login", "alice@example.com")
        .header("Sec-Fetch-Site", "cross-site")
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-Dest", "document")
        .body(Body::empty())?;
    let resp_pwa_nav = remote.clone().oneshot(req_pwa_nav).await?;
    assert_eq!(resp_pwa_nav.status(), StatusCode::OK);

    // 2. Cross-site API navigation is still rejected.
    let req_api_nav = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/workspaces")
        .header(header::HOST, "cockpit.tailnet.ts.net")
        .header("Tailscale-User-Login", "alice@example.com")
        .header("Sec-Fetch-Site", "cross-site")
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-Dest", "document")
        .body(Body::empty())?;
    let resp_api_nav = remote.clone().oneshot(req_api_nav).await?;
    assert_eq!(resp_api_nav.status(), StatusCode::FORBIDDEN);

    // 3. Cross-site cors fetch to `/` is rejected.
    let req_cors = Request::builder()
        .method(Method::GET)
        .uri("/")
        .header(header::HOST, "cockpit.tailnet.ts.net")
        .header("Tailscale-User-Login", "alice@example.com")
        .header("Sec-Fetch-Site", "cross-site")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .body(Body::empty())?;
    let resp_cors = remote.clone().oneshot(req_cors).await?;
    assert_eq!(resp_cors.status(), StatusCode::FORBIDDEN);

    // 4. Cross-site iframe navigation to `/` is rejected.
    let req_iframe = Request::builder()
        .method(Method::GET)
        .uri("/")
        .header(header::HOST, "cockpit.tailnet.ts.net")
        .header("Tailscale-User-Login", "alice@example.com")
        .header("Sec-Fetch-Site", "cross-site")
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-Dest", "iframe")
        .body(Body::empty())?;
    let resp_iframe = remote.clone().oneshot(req_iframe).await?;
    assert_eq!(resp_iframe.status(), StatusCode::FORBIDDEN);

    // 5. Missing Tailscale-User-Login on cross-site PWA navigation is still rejected.
    let req_unauth = Request::builder()
        .method(Method::GET)
        .uri("/")
        .header(header::HOST, "cockpit.tailnet.ts.net")
        .header("Sec-Fetch-Site", "cross-site")
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-Dest", "document")
        .body(Body::empty())?;
    let resp_unauth = remote.oneshot(req_unauth).await?;
    assert_eq!(resp_unauth.status(), StatusCode::FORBIDDEN);

    Ok(())
}

#[tokio::test]
async fn whiteboard_api_auth_headers_etag_paste_and_disable_toggle(
) -> Result<(), Box<dyn std::error::Error>> {
    use base64_helper::encode_b64;
    mod base64_helper {
        pub fn encode_b64(bytes: &[u8]) -> String {
            const TBL: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::new();
            for chunk in bytes.chunks(3) {
                let b0 = *chunk.first().unwrap_or(&0);
                let b1 = *chunk.get(1).unwrap_or(&0);
                let b2 = *chunk.get(2).unwrap_or(&0);
                out.push(char::from(*TBL.get((b0 >> 2) as usize).unwrap_or(&b'A')));
                out.push(char::from(
                    *TBL.get((((b0 & 0x03) << 4) | (b1 >> 4)) as usize)
                        .unwrap_or(&b'A'),
                ));
                if chunk.len() > 1 {
                    out.push(char::from(
                        *TBL.get((((b1 & 0x0f) << 2) | (b2 >> 6)) as usize)
                            .unwrap_or(&b'A'),
                    ));
                } else {
                    out.push('=');
                }
                if chunk.len() > 2 {
                    out.push(char::from(*TBL.get((b2 & 0x3f) as usize).unwrap_or(&b'A')));
                } else {
                    out.push('=');
                }
            }
            out
        }
    }

    let dir = TempDir::new("cockpit-wb-api")?;
    let ws_dir = dir.0.join("ws");
    std::fs::create_dir_all(&ws_dir)?;
    let client = TestClient::loopback(&dir);

    let (st_ws, ws_val) = client
        .json_req(
            Method::POST,
            "/api/v1/workspaces",
            Some(json!({ "name": "wb-ws", "root_path": ws_dir })),
        )
        .await?;
    assert_eq!(st_ws, StatusCode::CREATED);
    let ws_id = ws_val.get("id").and_then(|v| v.as_str()).ok_or("ws id")?;

    let (st_sess, sess_val) = client
        .json_req(
            Method::POST,
            "/api/v1/sessions",
            Some(json!({
                "workspace_id": ws_id,
                "name": "agy-wb",
                "command": "agy",
                "supports_image_paste": true
            })),
        )
        .await?;
    assert_eq!(st_sess, StatusCode::CREATED);
    let sess_id = sess_val
        .get("session_id")
        .and_then(|v| v.as_str())
        .ok_or("session_id")?;

    // Minimal valid 2x2 PNG header (magic + IHDR)
    let mut png = Vec::new();
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    png.extend_from_slice(&13_u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&2_u32.to_be_bytes());
    png.extend_from_slice(&2_u32.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    let png_b64 = encode_b64(&png);

    // 1. Commit v1 with paste=true
    let (st_commit, commit_val) = client
        .json_req(
            Method::POST,
            &format!("/api/v1/sessions/{sess_id}/whiteboard/versions"),
            Some(json!({
                "doc": { "version": 1, "paper": "dark", "elements": [] },
                "png_base64": png_b64,
                "expected_version": 0,
                "paste": true
            })),
        )
        .await?;
    assert_eq!(st_commit, StatusCode::CREATED);
    assert_eq!(
        commit_val
            .get("version")
            .and_then(|v| v.get("version"))
            .and_then(|v| v.as_u64()),
        Some(1)
    );
    assert_eq!(
        commit_val.get("pasted").and_then(|v| v.as_bool()),
        Some(true)
    );

    // 2. Fetch image and verify 6 security headers + ETag + 304 Not Modified
    let img_req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "/api/v1/sessions/{sess_id}/whiteboard/versions/1/image"
        ))
        .body(Body::empty())?;
    let (st_img, img_hdrs, _) = client.send(img_req).await?;
    assert_eq!(st_img, StatusCode::OK);
    assert_eq!(
        img_hdrs
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("image/png")
    );
    assert_eq!(
        img_hdrs
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        img_hdrs
            .get("cross-origin-resource-policy")
            .and_then(|v| v.to_str().ok()),
        Some("same-origin")
    );
    assert_eq!(
        img_hdrs
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("default-src 'none'; frame-ancestors 'none'")
    );
    assert_eq!(
        img_hdrs
            .get(header::X_FRAME_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    let etag = img_hdrs
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .ok_or("etag")?
        .to_owned();

    let img_304_req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "/api/v1/sessions/{sess_id}/whiteboard/versions/1/image"
        ))
        .header(header::IF_NONE_MATCH, etag)
        .body(Body::empty())?;
    let (st_304, _, _) = client.send(img_304_req).await?;
    assert_eq!(st_304, StatusCode::NOT_MODIFIED);

    // 3. Unauthenticated HomeLan request to cached whiteboard image is rejected (401/403)
    let lan = build_router(Arc::clone(&client.app)).layer(Extension(IngressChannel::HomeLan));
    let lan_req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "/api/v1/sessions/{sess_id}/whiteboard/versions/1/image"
        ))
        .body(Body::empty())?;
    let lan_resp = tower::ServiceExt::oneshot(lan, lan_req).await?;
    assert!(
        lan_resp.status() == StatusCode::UNAUTHORIZED || lan_resp.status() == StatusCode::FORBIDDEN
    );

    // 4. Re-paste v1 does not mint v2, doc fetch succeeds, missing version returns 404, stale rev returns 409
    let (st_doc, doc_val) = client
        .json_req(
            Method::GET,
            &format!("/api/v1/sessions/{sess_id}/whiteboard/versions/1/doc"),
            None,
        )
        .await?;
    assert_eq!(st_doc, StatusCode::OK);
    assert_eq!(doc_val.get("paper").and_then(|v| v.as_str()), Some("dark"));

    let missing_img_req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "/api/v1/sessions/{sess_id}/whiteboard/versions/999/image"
        ))
        .body(Body::empty())?;
    let (st_missing_img, _, _) = client.send(missing_img_req).await?;
    assert_eq!(st_missing_img, StatusCode::NOT_FOUND);

    let (st_conflict, _) = client
        .json_req(
            Method::POST,
            &format!("/api/v1/sessions/{sess_id}/whiteboard/versions"),
            Some(json!({
                "doc": { "version": 1, "paper": "dark", "elements": [] },
                "png_base64": png_b64,
                "expected_version": 0,
                "paste": false
            })),
        )
        .await?;
    assert_eq!(st_conflict, StatusCode::CONFLICT);

    let (st_repaste, _) = client
        .json_req(
            Method::POST,
            &format!("/api/v1/sessions/{sess_id}/whiteboard/versions/1/paste"),
            None,
        )
        .await?;
    assert_eq!(st_repaste, StatusCode::OK);
    let (st_wb, wb_val) = client
        .json_req(
            Method::GET,
            &format!("/api/v1/sessions/{sess_id}/whiteboard"),
            None,
        )
        .await?;
    assert_eq!(st_wb, StatusCode::OK);
    assert_eq!(
        wb_val.get("latest_version").and_then(|v| v.as_u64()),
        Some(1)
    );

    // 5. Disable image paste on live session -> paste=true returns 400
    let (st_patch, _) = client
        .json_req(
            Method::PATCH,
            &format!("/api/v1/sessions/{sess_id}/image-paste"),
            Some(json!({ "supports_image_paste": false })),
        )
        .await?;
    assert_eq!(st_patch, StatusCode::NO_CONTENT);

    let (st_dis, _) = client
        .json_req(
            Method::POST,
            &format!("/api/v1/sessions/{sess_id}/whiteboard/versions"),
            Some(json!({
                "doc": { "version": 1, "paper": "dark", "elements": [] },
                "png_base64": png_b64,
                "expected_version": 1,
                "paste": true
            })),
        )
        .await?;
    assert_eq!(st_dis, StatusCode::BAD_REQUEST);

    Ok(())
}

#[tokio::test]
async fn patch_session_settings_updates_runtime_behavior_and_rejects_unknown(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("session-settings")?;
    let ws_dir = dir.0.join("ws");
    std::fs::create_dir_all(&ws_dir)?;
    let client = TestClient::loopback(&dir);

    let (st_ws, ws_val) = client
        .json_req(
            Method::POST,
            "/api/v1/workspaces",
            Some(json!({ "name": "demo", "root_path": ws_dir })),
        )
        .await?;
    assert_eq!(st_ws, StatusCode::CREATED);
    let ws_id = ws_val.get("id").and_then(|v| v.as_str()).ok_or("ws_id")?;

    let (st_sess, sess_val) = client
        .json_req(
            Method::POST,
            "/api/v1/sessions",
            Some(json!({
                "workspace_id": ws_id,
                "name": "custom-agent",
                "command": "bash",
                "args": [],
                "mouse_mode": true
            })),
        )
        .await?;
    assert_eq!(st_sess, StatusCode::CREATED);
    let sess_id = sess_val
        .get("session_id")
        .and_then(|v| v.as_str())
        .ok_or("session_id")?;

    let (st_patch, _) = client
        .json_req(
            Method::PATCH,
            &format!("/api/v1/sessions/{sess_id}/settings"),
            Some(json!({
                "supports_image_paste": true,
                "image_paste_mode": "at_path",
                "resume_argv": ["my-agent", "--resume", "{session_id}"],
                "detect_fd_globs": ["*/.my-agent/{session_id}*"],
                "needs_input_title_cues": ["INPUT"],
                "working_title_cues": ["WORK"],
                "ready_title_cues": ["DONE"],
                "bell_action": null,
                "detect_pane_activity": false,
                "detect_idle_silence": false,
                "notify_on": ["needs_input", "working"]
            })),
        )
        .await?;
    assert_eq!(st_patch, StatusCode::NO_CONTENT);

    let (st_state, state_val) = client.json_req(Method::GET, "/api/v1/state", None).await?;
    assert_eq!(st_state, StatusCode::OK);
    let sess = state_val
        .get("sessions")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|s| s.get("id").and_then(|i| i.as_str()) == Some(sess_id))
        })
        .ok_or("session missing in state")?;
    assert_eq!(
        sess.get("supports_image_paste").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        sess.get("image_paste_mode").and_then(|v| v.as_str()),
        Some("at_path")
    );
    assert_eq!(
        sess.pointer("/agent/resume_argv/0")
            .and_then(|v| v.as_str()),
        Some("my-agent")
    );
    assert_eq!(
        sess.pointer("/agent/ready_title_cues/0")
            .and_then(|v| v.as_str()),
        Some("DONE")
    );
    assert!(
        sess.pointer("/agent/bell_action")
            .is_some_and(serde_json::Value::is_null),
        "expected explicit null bell_action to persist"
    );
    assert_eq!(
        sess.pointer("/agent/detect_pane_activity")
            .and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        sess.pointer("/agent/detect_idle_silence")
            .and_then(|v| v.as_bool()),
        Some(false)
    );

    let (st_bell_idle, _) = client
        .json_req(
            Method::PATCH,
            &format!("/api/v1/sessions/{sess_id}/settings"),
            Some(json!({
                "bell_action": "idle",
                "exit_policy": {
                    "on_zero": "archive",
                    "on_nonzero": "close",
                    "overrides": { "130": "suspend" }
                }
            })),
        )
        .await?;
    assert_eq!(st_bell_idle, StatusCode::NO_CONTENT);
    let (_, state_val2) = client.json_req(Method::GET, "/api/v1/state", None).await?;
    let sess2 = state_val2
        .get("sessions")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|s| s.get("id").and_then(|i| i.as_str()) == Some(sess_id))
        })
        .ok_or("session missing in state2")?;
    assert_eq!(
        sess2.pointer("/agent/bell_action").and_then(|v| v.as_str()),
        Some("idle")
    );
    assert_eq!(
        sess2
            .pointer("/agent/exit_policy/on_zero")
            .and_then(|v| v.as_str()),
        Some("archive")
    );
    assert_eq!(
        sess2
            .pointer("/agent/exit_policy/on_nonzero")
            .and_then(|v| v.as_str()),
        Some("close")
    );
    assert_eq!(
        sess2
            .pointer("/agent/exit_policy/overrides/130")
            .and_then(|v| v.as_str()),
        Some("suspend")
    );

    let (st_bad_bell, _) = client
        .json_req(
            Method::PATCH,
            &format!("/api/v1/sessions/{sess_id}/settings"),
            Some(json!({ "bell_action": "errored" })),
        )
        .await?;
    assert_eq!(st_bad_bell, StatusCode::BAD_REQUEST);

    let mut too_many_overrides = serde_json::Map::new();
    for code in 1..=33 {
        too_many_overrides.insert(code.to_string(), json!("close"));
    }
    let (st_bad_exit, _) = client
        .json_req(
            Method::PATCH,
            &format!("/api/v1/sessions/{sess_id}/settings"),
            Some(json!({
                "exit_policy": {
                    "on_zero": "close",
                    "on_nonzero": "suspend",
                    "overrides": too_many_overrides
                }
            })),
        )
        .await?;
    assert_eq!(st_bad_exit, StatusCode::BAD_REQUEST);

    let (st_push_test, _) = client
        .json_req(Method::POST, "/api/v1/push/test", Some(json!({})))
        .await?;
    assert_eq!(st_push_test, StatusCode::OK);
    let (st_unsub, _) = client
        .json_req(
            Method::POST,
            "/api/v1/push/unsubscribe",
            Some(json!({ "endpoint": "https://fcm.googleapis.com/fcm/send/missing" })),
        )
        .await?;
    assert_eq!(st_unsub, StatusCode::NO_CONTENT);
    assert_eq!(
        sess.pointer("/notify_on/1").and_then(|v| v.as_str()),
        Some("working")
    );

    // Partial PATCH with only notify_on preserves resume_argv and image_paste_mode
    let (st_partial, _) = client
        .json_req(
            Method::PATCH,
            &format!("/api/v1/sessions/{sess_id}/settings"),
            Some(json!({ "notify_on": [] })),
        )
        .await?;
    assert_eq!(st_partial, StatusCode::NO_CONTENT);
    let (_, st_after_partial) = client.json_req(Method::GET, "/api/v1/state", None).await?;
    let sess_after = st_after_partial
        .get("sessions")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|s| s.get("id").and_then(|i| i.as_str()) == Some(sess_id))
        })
        .ok_or("session missing after partial patch")?;
    assert_eq!(
        sess_after.get("image_paste_mode").and_then(|v| v.as_str()),
        Some("at_path")
    );
    assert_eq!(
        sess_after
            .pointer("/agent/resume_argv/0")
            .and_then(|v| v.as_str()),
        Some("my-agent")
    );
    assert_eq!(
        sess_after
            .get("notify_on")
            .and_then(|v| v.as_array())
            .map(Vec::len),
        Some(0)
    );

    let missing_id = uuid::Uuid::new_v4();
    let (st_missing, _) = client
        .json_req(
            Method::PATCH,
            &format!("/api/v1/sessions/{missing_id}/settings"),
            Some(json!({
                "supports_image_paste": false,
                "image_paste_mode": "disabled"
            })),
        )
        .await?;
    assert_eq!(st_missing, StatusCode::NOT_FOUND);

    Ok(())
}

#[tokio::test]
async fn suspend_resume_and_archive_search_lifecycle_enforces_invariants(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("lifecycle-archive")?;
    let ws_dir = dir.0.join("ws");
    std::fs::create_dir_all(&ws_dir)?;
    let client = TestClient::loopback(&dir);

    let (st_ws, ws_val) = client
        .json_req(
            Method::POST,
            "/api/v1/workspaces",
            Some(json!({ "name": "alpha", "root_path": ws_dir })),
        )
        .await?;
    assert_eq!(st_ws, StatusCode::CREATED);
    let ws_id = ws_val.get("id").and_then(|v| v.as_str()).ok_or("ws_id")?;

    // 1. Session without resume_argv -> 400 on suspend
    let (_, no_res_val) = client
        .json_req(
            Method::POST,
            "/api/v1/sessions",
            Some(json!({ "workspace_id": ws_id, "name": "plain-bash", "command": "bash" })),
        )
        .await?;
    let no_res_id = no_res_val
        .get("session_id")
        .and_then(|v| v.as_str())
        .ok_or("id")?;
    let (st_400, _) = client
        .json_req(
            Method::POST,
            &format!("/api/v1/sessions/{no_res_id}/suspend"),
            None,
        )
        .await?;
    assert_eq!(st_400, StatusCode::BAD_REQUEST);

    // 2. Session needing {session_id} without captured resume_id -> 409 on suspend
    let (_, need_id_val) = client
        .json_req(
            Method::POST,
            "/api/v1/sessions",
            Some(json!({
                "workspace_id": ws_id,
                "name": "agy-pending",
                "command": "bash",
                "agent": { "resume_argv": ["agy", "--resume", "{session_id}"] }
            })),
        )
        .await?;
    let need_id = need_id_val
        .get("session_id")
        .and_then(|v| v.as_str())
        .ok_or("id")?;
    let (st_409, _) = client
        .json_req(
            Method::POST,
            &format!("/api/v1/sessions/{need_id}/suspend"),
            None,
        )
        .await?;
    assert_eq!(st_409, StatusCode::CONFLICT);

    // 3. Resumable session -> Suspend -> Resume -> Archive -> Search -> Resume -> Delete
    let (_, res_val) = client
        .json_req(
            Method::POST,
            "/api/v1/sessions",
            Some(json!({
                "workspace_id": ws_id,
                "name": "resumable-task",
                "command": "bash",
                "env": { "SECRET_API_KEY": "super-secret" },
                "agent": { "resume_argv": ["bash"] },
                "notify_on": ["needs_input"]
            })),
        )
        .await?;
    let res_id = res_val
        .get("session_id")
        .and_then(|v| v.as_str())
        .ok_or("id")?;

    let (st_susp, _) = client
        .json_req(
            Method::POST,
            &format!("/api/v1/sessions/{res_id}/suspend"),
            None,
        )
        .await?;
    assert_eq!(st_susp, StatusCode::NO_CONTENT);

    let (_, st_after_susp) = client.json_req(Method::GET, "/api/v1/state", None).await?;
    assert_eq!(
        st_after_susp
            .get("suspended_sessions")
            .and_then(|v| v.as_array())
            .map(Vec::len),
        Some(1)
    );

    let (st_res, _) = client
        .json_req(
            Method::POST,
            &format!("/api/v1/sessions/{res_id}/resume"),
            None,
        )
        .await?;
    assert_eq!(st_res, StatusCode::OK);

    let (st_arc, _) = client
        .json_req(
            Method::POST,
            &format!("/api/v1/sessions/{res_id}/archive"),
            None,
        )
        .await?;
    assert_eq!(st_arc, StatusCode::NO_CONTENT);

    let (st_search, search_val) = client
        .json_req(Method::GET, "/api/v1/archives?q=resumable", None)
        .await?;
    assert_eq!(st_search, StatusCode::OK);
    assert_eq!(search_val.get("total").and_then(|v| v.as_u64()), Some(1));
    assert!(search_val.pointer("/archives/0/env").is_none());
    assert_eq!(
        search_val
            .pointer("/archives/0/env_count")
            .and_then(|v| v.as_u64()),
        Some(1)
    );

    let (st_arc_res, _) = client
        .json_req(
            Method::POST,
            &format!("/api/v1/archives/{res_id}/resume"),
            None,
        )
        .await?;
    assert_eq!(st_arc_res, StatusCode::OK);

    // Archive again and delete permanently
    let (st_arc2, _) = client
        .json_req(
            Method::POST,
            &format!("/api/v1/sessions/{res_id}/archive"),
            None,
        )
        .await?;
    assert_eq!(st_arc2, StatusCode::NO_CONTENT);

    let (st_del, _) = client
        .json_req(Method::DELETE, &format!("/api/v1/archives/{res_id}"), None)
        .await?;
    assert_eq!(st_del, StatusCode::NO_CONTENT);

    let (_, search_after_del) = client
        .json_req(Method::GET, "/api/v1/archives?q=resumable", None)
        .await?;
    assert_eq!(
        search_after_del.get("total").and_then(|v| v.as_u64()),
        Some(0)
    );

    Ok(())
}

#[tokio::test]
async fn web_push_vapid_subscribe_and_ssrf_guards_work() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("web-push-api")?;
    let client = TestClient::loopback(&dir);

    let (st_key, key_val) = client
        .json_req(Method::GET, "/api/v1/push/vapid-key", None)
        .await?;
    assert_eq!(st_key, StatusCode::OK);
    let pub_key = key_val
        .get("public_key")
        .and_then(|v| v.as_str())
        .ok_or("missing public_key")?;
    assert!(!pub_key.is_empty());

    // Valid 65-byte uncompressed P-256 point (starts with 0x04 -> 'B' in base64url) + 16-byte auth
    let p256dh =
        "BAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let auth = "AAAAAAAAAAAAAAAAAAAAAA";

    for bad_ep in [
        "https://127.0.0.1/push",
        "https://100.64.0.1/push",
        "https://[::ffff:127.0.0.1]/push",
        "https://fcm.googleapis.com:8443/push",
        "https://fcm.googleapis.com/push\r\nEvil: 1",
    ] {
        let (st_bad, _) = client
            .json_req(
                Method::POST,
                "/api/v1/push/subscribe",
                Some(json!({
                    "endpoint": bad_ep,
                    "keys": { "p256dh": p256dh, "auth": auth }
                })),
            )
            .await?;
        assert_eq!(st_bad, StatusCode::BAD_REQUEST, "expected {bad_ep} to fail");
    }

    let (st_sub, _) = client
        .json_req(
            Method::POST,
            "/api/v1/push/subscribe",
            Some(json!({
                "endpoint": "https://fcm.googleapis.com/fcm/send/sample-sub",
                "keys": { "p256dh": p256dh, "auth": auth }
            })),
        )
        .await?;
    assert_eq!(st_sub, StatusCode::NO_CONTENT);

    let (_, key_val2) = client
        .json_req(Method::GET, "/api/v1/push/vapid-key", None)
        .await?;
    assert_eq!(
        key_val2.get("subscribed_count").and_then(|v| v.as_u64()),
        Some(1)
    );

    let (st_unsub, _) = client
        .json_req(
            Method::POST,
            "/api/v1/push/unsubscribe",
            Some(json!({ "endpoint": "https://fcm.googleapis.com/fcm/send/sample-sub" })),
        )
        .await?;
    assert_eq!(st_unsub, StatusCode::NO_CONTENT);

    Ok(())
}
