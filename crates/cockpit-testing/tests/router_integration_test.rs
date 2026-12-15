//! Hermetic in-process Axum router integration tests for `cockpitd`.
//!
//! Exercises `build_router`, `ui.rs`, `api.rs`, `enforce_channel_auth`, SSE broadcasts,
//! `If-None-Match` 304, scrollback, and full Workspace/File/Profile/Session/NavigationContext CRUD
//! without binding TCP sockets or spawning host shells.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Extension;
use cockpit_core::CockpitState;
use cockpit_session::AtomicStateStore;
use cockpit_testing::MockSessionRuntime;
use cockpitd::build_router;
use cockpitd::state::{AppState, AuthConfig, IngressChannel};
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!("cockpit-router-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_app(dir: &TempDir, auth: AuthConfig) -> Arc<AppState> {
    let mut initial = CockpitState::new();
    let _ = initial.seed_default_profiles_if_needed();
    Arc::new(AppState::new(
        initial,
        Box::new(MockSessionRuntime::new()),
        AtomicStateStore::new(dir.0.join("state.json")),
        auth,
    ))
}

async fn send_req(
    router: &axum::Router,
    req: Request<Body>,
) -> Result<(StatusCode, axum::http::HeaderMap, String), Box<dyn std::error::Error>> {
    let resp = router.clone().oneshot(req).await?;
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024).await?;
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
    let dir = TempDir::new()?;
    let app = make_app(
        &dir,
        AuthConfig {
            remote_allowed_user: Some("owner@example.com".to_owned()),
            lan_token: Some("a".repeat(64)),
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
        .body(Body::from(json!({ "token": "a".repeat(64) }).to_string()))?;
    let (st, hdrs, _) = send_req(&lan, pair_req).await?;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let set_cookie = hdrs
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .ok_or("expected Set-Cookie header from /api/v1/auth/pair")?;
    assert!(set_cookie.contains("__Host-cockpit_lan="));

    // Paired HomeLan client can read state & ingress (can_manage=false), but gets 403 on host-only admin routes
    let cookie_val = format!("__Host-cockpit_lan={}", "a".repeat(64));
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

    let req_plugin_logs = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/plugins/tailscale/logs")
        .header(header::COOKIE, &cookie_val)
        .body(Body::empty())?;
    let (st, _, _) = send_req(&lan, req_plugin_logs).await?;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 4. RemoteProxy channel enforces Tailscale-User-Login strictly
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

    Ok(())
}

#[tokio::test]
async fn router_full_workspace_file_profile_session_and_sync_lifecycle(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    let ws1_root = dir.0.join("ws-one");
    let ws2_root = dir.0.join("ws-two");
    fs::create_dir_all(&ws1_root)?;
    fs::create_dir_all(&ws2_root)?;
    fs::write(ws1_root.join("hello.md"), "# Hello\n")?;

    let app = make_app(&dir, AuthConfig::default());
    let mut events_rx = app.events_tx.subscribe();
    let router = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::Loopback));

    // Browse host dirs
    let (st, browse) = json_req(
        &router,
        Method::GET,
        &format!("/api/v1/fs/browse?path={}", dir.0.display()),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::OK);
    assert!(browse
        .get("directories")
        .and_then(Value::as_array)
        .is_some());

    // Create workspace + add/remove extra root
    let (st, ws) = json_req(
        &router,
        Method::POST,
        "/api/v1/workspaces",
        Some(json!({ "name": "Demo", "root_path": ws1_root.to_string_lossy() })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let ws_id = ws
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing workspace id")?
        .to_owned();

    let (st, _) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/workspaces/{ws_id}/roots"),
        Some(json!({ "path": ws2_root.to_string_lossy() })),
    )
    .await?;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = json_req(
        &router,
        Method::DELETE,
        &format!(
            "/api/v1/workspaces/{ws_id}/roots?path={}",
            ws2_root.display()
        ),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::OK);

    // File tree + read + If-None-Match 304 + save + SSE broadcast + dir/file/rename/delete
    let (st, tree) = json_req(
        &router,
        Method::GET,
        &format!("/api/v1/workspaces/{ws_id}/tree"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tree.as_array().map(Vec::len), Some(1));

    let (st, file_view) = json_req(
        &router,
        Method::GET,
        &format!("/api/v1/workspaces/{ws_id}/file?path=hello.md"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::OK);
    let etag = file_view
        .get("etag")
        .and_then(Value::as_str)
        .ok_or("missing etag")?
        .to_owned();

    // Conditional If-None-Match returns 304 Not Modified
    let inm_req = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/v1/workspaces/{ws_id}/file?path=hello.md"))
        .header(header::IF_NONE_MATCH, &etag)
        .body(Body::empty())?;
    let (st, _, _) = send_req(&router, inm_req).await?;
    assert_eq!(st, StatusCode::NOT_MODIFIED);

    // Save updates file and emits SSE file_changed event
    let (st, saved) = json_req(
        &router,
        Method::PUT,
        &format!("/api/v1/workspaces/{ws_id}/file"),
        Some(json!({ "path": "hello.md", "etag": etag, "content": "# Updated\n" })),
    )
    .await?;
    assert_eq!(st, StatusCode::OK);
    assert_ne!(
        saved.get("etag").and_then(Value::as_str),
        Some(etag.as_str())
    );
    let ev_str = events_rx.try_recv()?;
    assert!(ev_str.contains("\"type\":\"file_changed\""));
    assert!(ev_str.contains("\"kind\":\"saved\""));

    // Create dir, create file, rename, delete
    let (st, _) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/workspaces/{ws_id}/fs/dir"),
        Some(json!({ "path": "sub" })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);

    let (st, _) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/workspaces/{ws_id}/fs/file"),
        Some(json!({ "path": "sub/a.txt", "content": "hi" })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);

    let (st, _) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/workspaces/{ws_id}/fs/rename"),
        Some(json!({ "from": "sub/a.txt", "to": "sub/b.txt" })),
    )
    .await?;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = json_req(
        &router,
        Method::DELETE,
        &format!("/api/v1/workspaces/{ws_id}/fs?path=sub/b.txt"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Profile CRUD
    let (st, prof) = json_req(
        &router,
        Method::POST,
        "/api/v1/profiles",
        Some(json!({ "name": "Test Prof", "icon": "🧪", "command": "bash", "args": [] })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let prof_id = prof
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing profile id")?
        .to_owned();

    let (st, _) = json_req(
        &router,
        Method::PUT,
        &format!("/api/v1/profiles/{prof_id}"),
        Some(json!({ "name": "Test Prof 2", "icon": "🧪", "command": "bash", "args": ["--norc"] })),
    )
    .await?;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = json_req(
        &router,
        Method::DELETE,
        &format!("/api/v1/profiles/{prof_id}"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Session + Input + Scrollback + Tabs + NavigationContext + Ambient Tabs
    let (st, sess) = json_req(
        &router,
        Method::POST,
        "/api/v1/sessions",
        Some(json!({ "workspace_id": ws_id, "name": "dev-1", "command": "bash" })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let sess_id = sess
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or("missing session_id")?
        .to_owned();

    let (st, _) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/sessions/{sess_id}/switch"),
        None,
    )
    .await?;
    assert!(st.is_success());

    let (st, _) = json_req(
        &router,
        Method::PATCH,
        &format!("/api/v1/sessions/{sess_id}"),
        Some(json!({ "name": "dev-renamed" })),
    )
    .await?;
    assert!(st.is_success());

    let (st, _) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/sessions/{sess_id}/input"),
        Some(json!({ "text": "echo hi", "press_enter": true })),
    )
    .await?;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let (st, sb) = json_req(
        &router,
        Method::GET,
        &format!("/api/v1/sessions/{sess_id}/scrollback?lines=500"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::OK);
    assert!(sb
        .get("content")
        .and_then(Value::as_str)
        .is_some_and(|c| c.contains("echo hi")));

    // Open, focus, close session tab
    let (st, tab) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/sessions/{sess_id}/tabs"),
        Some(json!({ "title": "hello.md", "payload": { "kind": "markdown", "path": "hello.md" } })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let tab_id = tab
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing tab id")?
        .to_owned();

    let (st, _) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/sessions/{sess_id}/tabs/{tab_id}/focus"),
        None,
    )
    .await?;
    assert!(st.is_success());

    let (st, _) = json_req(
        &router,
        Method::DELETE,
        &format!("/api/v1/sessions/{sess_id}/tabs/{tab_id}"),
        None,
    )
    .await?;
    assert!(st.is_success());

    // Persisted NavigationContext CRUD + link to session
    let (st, ctx) = json_req(
        &router,
        Method::POST,
        "/api/v1/navigation-contexts",
        Some(json!({ "workspace_id": ws_id, "name": "Review" })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let ctx_id = ctx
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing context id")?
        .to_owned();

    let (st, _) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/sessions/{sess_id}/navigation-context"),
        Some(json!({ "navigation_context_id": ctx_id })),
    )
    .await?;
    assert!(st.is_success());

    let (st, _) = json_req(
        &router,
        Method::PATCH,
        &format!("/api/v1/navigation-contexts/{ctx_id}"),
        Some(json!({ "name": "Review v2", "expanded_dirs": ["sub"] })),
    )
    .await?;
    assert!(st.is_success());

    // Ambient tab open/focus/close
    let (st, atab) = json_req(
        &router,
        Method::POST,
        "/api/v1/ambient/tabs",
        Some(json!({ "workspace_id": ws_id, "title": "hello.md", "payload": { "kind": "markdown", "path": "hello.md" } })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let atab_id = atab
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing ambient tab id")?
        .to_owned();

    let (st, _) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/ambient/tabs/{atab_id}/focus"),
        None,
    )
    .await?;
    assert!(st.is_success());

    let (st, _) = json_req(
        &router,
        Method::DELETE,
        &format!("/api/v1/ambient/tabs/{atab_id}"),
        None,
    )
    .await?;
    assert!(st.is_success());

    // Cleanup session, context, workspace
    let (st, _) = json_req(
        &router,
        Method::DELETE,
        &format!("/api/v1/sessions/{sess_id}"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let (st, _) = json_req(
        &router,
        Method::DELETE,
        &format!("/api/v1/navigation-contexts/{ctx_id}"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let (st, _) = json_req(
        &router,
        Method::DELETE,
        &format!("/api/v1/workspaces/{ws_id}"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::NO_CONTENT);

    Ok(())
}
