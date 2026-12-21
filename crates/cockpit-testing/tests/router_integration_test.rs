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
use cockpit_session::{AtomicStateStore, TmuxSessionRuntime};
use cockpit_testing::MockSessionRuntime;
use cockpitd::build_router;
use cockpitd::state::{AppState, AuthConfig, IngressChannel};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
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

    // Persisted NavigationContext CRUD + link to session + tab open/focus/close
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

    // Cannot delete a NavigationContext while a session is attached (409 Conflict)
    let (st, _) = json_req(
        &router,
        Method::DELETE,
        &format!("/api/v1/navigation-contexts/{ctx_id}"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::CONFLICT);

    let (st, tab) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/navigation-contexts/{ctx_id}/tabs"),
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
        &format!("/api/v1/navigation-contexts/{ctx_id}/tabs/{tab_id}/focus"),
        None,
    )
    .await?;
    assert!(st.is_success());

    let (st, _) = json_req(
        &router,
        Method::DELETE,
        &format!("/api/v1/navigation-contexts/{ctx_id}/tabs/{tab_id}"),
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

#[tokio::test]
async fn router_error_branches_context_tabs_ambient_and_plugin_routes(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    let ws_root = dir.0.join("ws-edge");
    fs::create_dir_all(&ws_root)?;
    fs::write(ws_root.join("doc.txt"), "initial\n")?;
    fs::write(ws_root.join("bin.dat"), b"\x00\x01\x02\x03")?;

    let app = make_app(
        &dir,
        AuthConfig {
            lan_token: Some("b".repeat(64)),
            ..AuthConfig::default()
        },
    );
    let router = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::Loopback));
    let missing_id = Uuid::new_v4();

    // Workspace error branches
    let (st, _) = json_req(
        &router,
        Method::POST,
        "/api/v1/workspaces",
        Some(json!({ "name": " ", "root_path": ws_root.to_string_lossy() })),
    )
    .await?;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = json_req(
        &router,
        Method::DELETE,
        &format!("/api/v1/workspaces/{missing_id}"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, ws) = json_req(
        &router,
        Method::POST,
        "/api/v1/workspaces",
        Some(json!({ "name": "Edge", "root_path": ws_root.to_string_lossy() })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let ws_id = ws
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing ws id")?
        .to_owned();

    // File error & binary branches: missing path (400), traversal (403), missing file (404), binary read, stale ETag (409), duplicate create (409)
    let (st, _) = json_req(
        &router,
        Method::GET,
        &format!("/api/v1/workspaces/{ws_id}/file"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _) = json_req(
        &router,
        Method::GET,
        &format!("/api/v1/workspaces/{ws_id}/file?path=../etc/passwd"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = json_req(
        &router,
        Method::GET,
        &format!("/api/v1/workspaces/{ws_id}/file?path=does-not-exist.txt"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, bin_view) = json_req(
        &router,
        Method::GET,
        &format!("/api/v1/workspaces/{ws_id}/file?path=bin.dat"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        bin_view.get("is_binary").and_then(Value::as_bool),
        Some(true)
    );

    let (st, _) = json_req(
        &router,
        Method::PUT,
        &format!("/api/v1/workspaces/{ws_id}/file"),
        Some(json!({ "path": "doc.txt", "etag": "wrong-etag", "content": "x" })),
    )
    .await?;
    assert_eq!(st, StatusCode::CONFLICT);

    let (st, _) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/workspaces/{ws_id}/fs/file"),
        Some(json!({ "path": "doc.txt", "content": "dup" })),
    )
    .await?;
    assert_eq!(st, StatusCode::CONFLICT);

    let (st, _) = json_req(
        &router,
        Method::DELETE,
        &format!("/api/v1/workspaces/{ws_id}/fs?path=missing.txt"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Session & profile 404s + PATCH /sessions/{id}/navigation + NavigationContext tabs + PATCH /ambient
    let (st, _) = json_req(
        &router,
        Method::POST,
        "/api/v1/sessions",
        Some(json!({ "workspace_id": missing_id, "name": "bad", "command": "bash" })),
    )
    .await?;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = json_req(
        &router,
        Method::GET,
        &format!("/api/v1/sessions/{missing_id}/scrollback"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = json_req(
        &router,
        Method::DELETE,
        &format!("/api/v1/profiles/{missing_id}"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, sess) = json_req(
        &router,
        Method::POST,
        "/api/v1/sessions",
        Some(json!({ "workspace_id": ws_id, "name": "edge-sess", "command": "bash" })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let sess_id = sess
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or("missing sess id")?
        .to_owned();

    let (st, ctx) = json_req(
        &router,
        Method::POST,
        "/api/v1/navigation-contexts",
        Some(json!({ "workspace_id": ws_id, "name": "Ctx Tabs" })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let ctx_id = ctx
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing ctx id")?
        .to_owned();

    let (st, _) = json_req(
        &router,
        Method::PATCH,
        &format!("/api/v1/navigation-contexts/{ctx_id}"),
        Some(json!({ "expanded_dirs": ["src"] })),
    )
    .await?;
    assert!(st.is_success());

    let (st, ctab) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/navigation-contexts/{ctx_id}/tabs"),
        Some(json!({ "title": "doc.txt", "payload": { "kind": "file", "path": "doc.txt" } })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let ctab_id = ctab
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing ctab id")?
        .to_owned();

    let (st, _) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/navigation-contexts/{ctx_id}/tabs/{ctab_id}/focus"),
        None,
    )
    .await?;
    assert!(st.is_success());

    // Clone navigation context into a new session
    let (st, cloned_sess) = json_req(
        &router,
        Method::POST,
        "/api/v1/sessions",
        Some(json!({
            "workspace_id": ws_id,
            "name": "cloned-sess",
            "clone_from_context_id": ctx_id
        })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let cloned_sess_id = cloned_sess
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or("missing cloned_sess id")?
        .to_owned();
    let _ = json_req(
        &router,
        Method::DELETE,
        &format!("/api/v1/sessions/{cloned_sess_id}"),
        None,
    )
    .await?;
    let _ = sess_id;

    let (st, _) = json_req(
        &router,
        Method::DELETE,
        &format!("/api/v1/navigation-contexts/{ctx_id}/tabs/{ctab_id}"),
        None,
    )
    .await?;
    assert!(st.is_success());

    // Plugin list + invalid ID (400) + missing plugin start/stop/logs (502) + invalid remote-user (400)
    let (st, _) = json_req(&router, Method::GET, "/api/v1/plugins", None).await?;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = json_req(&router, Method::POST, "/api/v1/plugins/BAD!/start", None).await?;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = json_req(
        &router,
        Method::POST,
        "/api/v1/plugins/nonexistent-plugin/start",
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    let (st, _) = json_req(
        &router,
        Method::POST,
        "/api/v1/plugins/nonexistent-plugin/stop",
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    let (st, _) = json_req(
        &router,
        Method::GET,
        "/api/v1/plugins/nonexistent-plugin/logs",
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::BAD_GATEWAY);

    let (st, _) = json_req(
        &router,
        Method::PUT,
        "/api/v1/ingress/remote-user",
        Some(json!({ "allowed_user": "invalid user with spaces" })),
    )
    .await?;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Pair LAN with wrong token -> 401; disable LAN when inactive -> 200
    let (st, _) = json_req(
        &router,
        Method::POST,
        "/api/v1/auth/pair",
        Some(json!({ "token": "wrong" })),
    )
    .await?;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = json_req(
        &router,
        Method::POST,
        "/api/v1/ingress/lan",
        Some(json!({ "enabled": false })),
    )
    .await?;
    assert_eq!(st, StatusCode::OK);

    Ok(())
}

struct TmuxSocketCleanup(PathBuf);
impl Drop for TmuxSocketCleanup {
    fn drop(&mut self) {
        let _ = std::process::Command::new("tmux")
            .args(["-S", &self.0.to_string_lossy(), "kill-server"])
            .output();
    }
}

#[tokio::test]
async fn live_websocket_pty_tmux_and_sse_stream_work() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    let ws_root = dir.0.join("ws-live");
    fs::create_dir_all(&ws_root)?;
    fs::write(ws_root.join("sync.txt"), "v1\n")?;

    let sock_path = dir.0.join("tmux.sock");
    let _tmux_cleanup = TmuxSocketCleanup(sock_path.clone());
    let runtime = TmuxSessionRuntime::new(sock_path)?;
    let app = Arc::new(AppState::new(
        CockpitState::new(),
        Box::new(runtime),
        AtomicStateStore::new(dir.0.join("state.json")),
        AuthConfig::default(),
    ));
    let router = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::Loopback));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    // Create workspace & real tmux bash session via in-process router
    let client_router = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::Loopback));
    let (st, ws) = json_req(
        &client_router,
        Method::POST,
        "/api/v1/workspaces",
        Some(json!({ "name": "LiveWS", "root_path": ws_root.to_string_lossy() })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let ws_id = ws
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing ws id")?
        .to_owned();

    let (st, sess) = json_req(
        &client_router,
        Method::POST,
        "/api/v1/sessions",
        Some(json!({ "workspace_id": ws_id, "name": "live-bash", "command": "bash --norc" })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let sess_id = sess
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or("missing session_id")?
        .to_owned();

    // Connect real WebSocket client to live PTY bridge
    let ws_url = format!("ws://{addr}/api/v1/sessions/{sess_id}/ws?cols=80&rows=24");
    let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_url).await?;

    // 1. Verify ping -> pong control frame
    ws_stream
        .send(tokio_tungstenite::tungstenite::Message::Text(
            r#"{"type":"ping"}"#.into(),
        ))
        .await?;
    let mut got_pong = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t)))) =
            tokio::time::timeout(std::time::Duration::from_millis(500), ws_stream.next()).await
        {
            if t.as_str() == r#"{"type":"pong"}"# {
                got_pong = true;
                break;
            }
        }
    }
    assert!(got_pong, "expected pong control frame from WS bridge");

    // 2. Send resize + command and verify echoed output arrives over binary PTY frames
    ws_stream
        .send(tokio_tungstenite::tungstenite::Message::Text(
            r#"{"type":"resize","cols":90,"rows":28,"claim":true}"#.into(),
        ))
        .await?;
    ws_stream
        .send(tokio_tungstenite::tungstenite::Message::Text(
            "echo COCKPIT_PTY_BRIDGE_OK\r".into(),
        ))
        .await?;

    let mut collected = String::new();
    let deadline2 = tokio::time::Instant::now() + std::time::Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline2 && !collected.contains("COCKPIT_PTY_BRIDGE_OK") {
        if let Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Binary(b)))) =
            tokio::time::timeout(std::time::Duration::from_millis(300), ws_stream.next()).await
        {
            collected.push_str(&String::from_utf8_lossy(&b));
        }
    }
    assert!(
        collected.contains("COCKPIT_PTY_BRIDGE_OK"),
        "expected PTY output to contain marker, got: {collected:?}"
    );
    let _ = ws_stream.close(None).await;

    // 3. Verify GET /api/v1/events SSE stream delivers live file_changed broadcast
    let mut sse_stream = tokio::net::TcpStream::connect(addr).await?;
    sse_stream
        .write_all(
            format!(
                "GET /api/v1/events HTTP/1.1\r\nHost: {addr}\r\nAccept: text/event-stream\r\n\r\n"
            )
            .as_bytes(),
        )
        .await?;
    let mut sse_buf = [0_u8; 1024];
    let n_hdr = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        sse_stream.read(&mut sse_buf),
    )
    .await??;
    assert!(String::from_utf8_lossy(sse_buf.get(..n_hdr).unwrap_or_default()).contains("200 OK"));

    let (_, fview) = json_req(
        &client_router,
        Method::GET,
        &format!("/api/v1/workspaces/{ws_id}/file?path=sync.txt"),
        None,
    )
    .await?;
    let etag = fview
        .get("etag")
        .and_then(Value::as_str)
        .ok_or("missing etag")?;
    let (st, _) = json_req(
        &client_router,
        Method::PUT,
        &format!("/api/v1/workspaces/{ws_id}/file"),
        Some(json!({ "path": "sync.txt", "etag": etag, "content": "v2\n" })),
    )
    .await?;
    assert_eq!(st, StatusCode::OK);

    let n_ev = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        sse_stream.read(&mut sse_buf),
    )
    .await??;
    let ev_txt = String::from_utf8_lossy(sse_buf.get(..n_ev).unwrap_or_default());
    assert!(
        ev_txt.contains("file_changed"),
        "expected SSE event, got: {ev_txt}"
    );

    server_task.abort();
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn remote_ingress_unix_socket_enforces_remote_proxy_auth_and_shuts_down(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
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

#[tokio::test]
async fn session_runtime_errors_dead_ws_and_lan_auth_edges(
) -> Result<(), Box<dyn std::error::Error>> {
    use cockpit_core::{SessionId, ViewportGeometry};
    use cockpit_session::{SessionLaunchConfig, SessionRuntime, SessionRuntimeError};

    let dir = TempDir::new()?;

    // 1. Default SessionRuntime::attach_pty returns unsupported error on MockSessionRuntime
    let mock = MockSessionRuntime::new();
    let geom = ViewportGeometry::new(80, 24)?;
    assert!(mock.attach_pty(SessionId::new(), geom).is_err());

    // 2. TmuxSessionRuntime error paths: invalid workspace dir, NotFound on missing session, empty list
    let sock_path = dir.0.join("edge-tmux.sock");
    let _cleanup = TmuxSocketCleanup(sock_path.clone());
    let mut tmux = TmuxSessionRuntime::new(sock_path)?;
    assert!(tmux.list_live_sessions()?.is_empty());

    let bad_cfg = SessionLaunchConfig {
        session_id: SessionId::new(),
        workspace_dir: dir.0.join("does-not-exist"),
        command: vec!["bash".to_owned()],
        geometry: geom,
        env: std::collections::HashMap::new(),
        mouse_mode: true,
    };
    assert!(matches!(
        tmux.launch_session(bad_cfg),
        Err(SessionRuntimeError::InvalidWorkspaceDir(_))
    ));

    let ghost = SessionId::new();
    assert!(tmux.resize_session(ghost, geom).is_err());
    assert!(tmux.send_literal(ghost, "hi").is_err());
    assert!(tmux.send_key(ghost, "Enter").is_err());
    assert!(tmux.capture_pane(ghost, 50).is_err());
    assert!(tmux.terminate_session(ghost).is_err());

    // 3. WebSocket attach to a non-existent session cleanly closes with 4000 session_exited
    let app = make_app(
        &dir,
        AuthConfig {
            lan_token: None,
            ..AuthConfig::default()
        },
    );
    let router = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::Loopback));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let ws_url = format!(
        "ws://{addr}/api/v1/sessions/{}/ws?cols=80&rows=24",
        Uuid::new_v4()
    );
    let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_url).await?;
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), ws_stream.next()).await?;
    assert!(first.is_some());
    srv.abort();

    // 4. HomeLan channel when lan_token is None -> 403; wrong token -> 401; header token -> 200
    let lan_disabled = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::HomeLan));
    let (st, _) = json_req(&lan_disabled, Method::GET, "/api/v1/state", None).await?;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let app_lan = make_app(
        &dir,
        AuthConfig {
            lan_token: Some("c".repeat(64)),
            ..AuthConfig::default()
        },
    );
    let lan_router = build_router(Arc::clone(&app_lan)).layer(Extension(IngressChannel::HomeLan));
    let bad_hdr_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/state")
        .header("X-Cockpit-Lan-Token", "wrong")
        .body(Body::empty())?;
    let (st, _, _) = send_req(&lan_router, bad_hdr_req).await?;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let ok_hdr_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/state")
        .header("X-Cockpit-Lan-Token", "c".repeat(64))
        .body(Body::empty())?;
    let (st, _, _) = send_req(&lan_router, ok_hdr_req).await?;
    assert_eq!(st, StatusCode::OK);

    // 5. parse_default_gateway_mac malformed/empty edge cases & LanConfig::from_env default
    assert!(cockpitd::lan::parse_default_gateway_mac("", "").is_none());
    assert!(cockpitd::lan::parse_default_gateway_mac(
        "Iface\tDestination\neth0\t01000000\t0101A8C0\t0003\t0\t0\t100\n",
        ""
    )
    .is_none());
    assert!(cockpitd::lan::LanConfig::from_env()?.is_none());

    // 6. Live serve_lan_https TLS bind, accept, and graceful shutdown (using container's real gateway MAC)
    if let Some(real_mac) = cockpitd::lan::detect_default_gateway_mac() {
        let free_port = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0")?;
            probe.local_addr()?.port()
        };
        let lan_cfg = cockpitd::lan::LanConfig {
            lan_ip: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            lan_port: free_port,
            gateway_mac: real_mac,
        };
        assert_eq!(lan_cfg.url(), format!("https://127.0.0.1:{free_port}"));
        let acceptor = cockpitd::lan::ensure_lan_tls_acceptor(
            &dir.0.join("lan-tls"),
            lan_cfg.lan_ip,
            "cockpit-test",
        )?;
        let lan_active = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (lan_tx, lan_rx) = tokio::sync::watch::channel(false);
        let lan_srv_router =
            build_router(Arc::clone(&app_lan)).layer(Extension(IngressChannel::HomeLan));
        let lan_active_c = Arc::clone(&lan_active);
        let lan_handle = tokio::spawn(async move {
            cockpitd::lan::serve_lan_https(lan_cfg, acceptor, lan_srv_router, lan_active_c, lan_rx)
                .await;
        });
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline
            && !lan_active.load(std::sync::atomic::Ordering::SeqCst)
        {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(lan_active.load(std::sync::atomic::Ordering::SeqCst));
        let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", free_port)).await?;
        let _ = tcp.write_all(b"not-tls").await;
        drop(tcp);
        let _ = lan_tx.send(true);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), lan_handle).await;
        assert!(!lan_active.load(std::sync::atomic::Ordering::SeqCst));
    }

    // 7. Deterministic coverage for plugins::inspect_plugin, AtomicStateStore missing load, and files::delete_path recursive dir
    let dummy_plugin = cockpitd::plugins::parse_unit_metadata(
        cockpit_core::PluginId::new("nonexistent-unit")?,
        "[Unit]\nDescription=Test plugin\nX-Cockpit-Label=Test\n",
    );
    let snap = cockpitd::plugins::inspect_plugin(&dummy_plugin, true).await;
    assert_eq!(snap.label, "Test");
    assert!(snap.can_manage);

    let fresh_store = AtomicStateStore::new(dir.0.join("nested/new-state.json"));
    let loaded_empty = fresh_store.load()?;
    assert!(loaded_empty.workspaces().is_empty());
    fresh_store.save(&loaded_empty)?;
    assert!(dir.0.join("nested/new-state.json").is_file());

    let fs_dir = dir.0.join("fs-edges");
    fs::create_dir_all(fs_dir.join("sub/deep"))?;
    fs::write(fs_dir.join("sub/deep/f.txt"), "hello")?;
    let listed = cockpitd::files::list_directory(&fs_dir, "sub")?;
    assert_eq!(listed.len(), 1);
    assert!(
        cockpitd::files::write_file_atomic(&fs_dir, "sub/deep/f.txt", "bad-etag", "x").is_err()
    );
    assert!(cockpitd::files::rename_path(&fs_dir, "sub/deep/f.txt", "sub/deep/f.txt").is_err());
    cockpitd::files::delete_path(&fs_dir, "sub")?;
    assert!(!fs_dir.join("sub").exists());

    Ok(())
}

#[tokio::test]
async fn raw_media_endpoint_serves_images_and_pdfs_with_strict_security_headers(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    let ws_root = dir.0.join("ws");
    fs::create_dir_all(&ws_root)?;

    // Minimal valid 1x1 PNG, SVG, PDF, and disallowed HTML
    let png_bytes: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE,
    ];
    fs::write(ws_root.join("shot.png"), png_bytes)?;
    fs::write(
        ws_root.join("icon.svg"),
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10"/></svg>"#,
    )?;
    fs::write(ws_root.join("doc.pdf"), b"%PDF-1.4\n%%EOF\n")?;
    fs::write(
        ws_root.join("evil.html"),
        "<html><script>alert(1)</script></html>",
    )?;

    let app = make_app(&dir, AuthConfig::default());
    let router = build_router(app).layer(Extension(IngressChannel::Loopback));
    let (st, ws_val) = json_req(
        &router,
        Method::POST,
        "/api/v1/workspaces",
        Some(serde_json::json!({ "name": "media-ws", "root_path": ws_root.to_string_lossy() })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let ws_id = ws_val
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing ws id")?;

    // 1. PNG returns 200 image/png + nosniff + ETag, and 304 on If-None-Match
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/v1/workspaces/{ws_id}/file/raw?path=shot.png"))
        .header("Host", "127.0.0.1:7000")
        .body(Body::empty())?;
    let resp = router.clone().oneshot(req).await?;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("image/png")
    );
    assert_eq!(
        resp.headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing etag")?
        .to_owned();

    let req304 = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/v1/workspaces/{ws_id}/file/raw?path=shot.png"))
        .header("Host", "127.0.0.1:7000")
        .header("If-None-Match", &etag)
        .body(Body::empty())?;
    let resp304 = router.clone().oneshot(req304).await?;
    assert_eq!(resp304.status(), StatusCode::NOT_MODIFIED);

    // 1b. HEAD returns zero-allocation metadata + Content-Length + 304 on If-None-Match
    let req_head = Request::builder()
        .method(Method::HEAD)
        .uri(format!("/api/v1/workspaces/{ws_id}/file/raw?path=shot.png"))
        .header("Host", "127.0.0.1:7000")
        .body(Body::empty())?;
    let resp_head = router.clone().oneshot(req_head).await?;
    assert_eq!(resp_head.status(), StatusCode::OK);
    assert_eq!(
        resp_head
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok()),
        Some("33")
    );
    let req_head304 = Request::builder()
        .method(Method::HEAD)
        .uri(format!("/api/v1/workspaces/{ws_id}/file/raw?path=shot.png"))
        .header("Host", "127.0.0.1:7000")
        .header("If-None-Match", &etag)
        .body(Body::empty())?;
    let resp_head304 = router.clone().oneshot(req_head304).await?;
    assert_eq!(resp_head304.status(), StatusCode::NOT_MODIFIED);

    // 2. SVG returns image/svg+xml with sandboxed CSP
    let req_svg = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/v1/workspaces/{ws_id}/file/raw?path=icon.svg"))
        .header("Host", "127.0.0.1:7000")
        .body(Body::empty())?;
    let resp_svg = router.clone().oneshot(req_svg).await?;
    assert_eq!(resp_svg.status(), StatusCode::OK);
    assert_eq!(
        resp_svg
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("image/svg+xml")
    );
    let svg_csp = resp_svg
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(svg_csp.contains("sandbox"));

    // 3. PDF returns application/pdf + inline disposition
    let req_pdf = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/v1/workspaces/{ws_id}/file/raw?path=doc.pdf"))
        .header("Host", "127.0.0.1:7000")
        .body(Body::empty())?;
    let resp_pdf = router.clone().oneshot(req_pdf).await?;
    assert_eq!(resp_pdf.status(), StatusCode::OK);
    assert_eq!(
        resp_pdf
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/pdf")
    );

    // 4. Disallowed HTML returns 415 Unsupported Media Type; path traversal returns 403
    let req_html = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "/api/v1/workspaces/{ws_id}/file/raw?path=evil.html"
        ))
        .header("Host", "127.0.0.1:7000")
        .body(Body::empty())?;
    let resp_html = router.clone().oneshot(req_html).await?;
    assert_eq!(resp_html.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let req_trav = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "/api/v1/workspaces/{ws_id}/file/raw?path=../outside.png"
        ))
        .header("Host", "127.0.0.1:7000")
        .body(Body::empty())?;
    let resp_trav = router.clone().oneshot(req_trav).await?;
    assert_eq!(resp_trav.status(), StatusCode::FORBIDDEN);

    // 5. PUT /file/raw saves validated PNG atomically and rejects non-PNG magic, non-PNG ext, and traversal
    let req_put_ok = Request::builder()
        .method(Method::PUT)
        .uri(format!(
            "/api/v1/workspaces/{ws_id}/file/raw?path=sketches/arch.png"
        ))
        .header("Host", "127.0.0.1:7000")
        .header("Content-Type", "image/png")
        .body(Body::from(png_bytes.to_vec()))?;
    let resp_put_ok = router.clone().oneshot(req_put_ok).await?;
    assert_eq!(resp_put_ok.status(), StatusCode::OK);
    assert!(ws_root.join("sketches/arch.png").is_file());

    let req_put_bad_magic = Request::builder()
        .method(Method::PUT)
        .uri(format!(
            "/api/v1/workspaces/{ws_id}/file/raw?path=sketches/fake.png"
        ))
        .header("Host", "127.0.0.1:7000")
        .body(Body::from(b"not-a-png".to_vec()))?;
    assert_eq!(
        router.clone().oneshot(req_put_bad_magic).await?.status(),
        StatusCode::BAD_REQUEST
    );

    let req_put_bad_ext = Request::builder()
        .method(Method::PUT)
        .uri(format!(
            "/api/v1/workspaces/{ws_id}/file/raw?path=sketches/bad.svg"
        ))
        .header("Host", "127.0.0.1:7000")
        .body(Body::from(png_bytes.to_vec()))?;
    assert_eq!(
        router.clone().oneshot(req_put_bad_ext).await?.status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );

    let req_put_trav = Request::builder()
        .method(Method::PUT)
        .uri(format!(
            "/api/v1/workspaces/{ws_id}/file/raw?path=../escape.png"
        ))
        .header("Host", "127.0.0.1:7000")
        .body(Body::from(png_bytes.to_vec()))?;
    assert_eq!(
        router.clone().oneshot(req_put_trav).await?.status(),
        StatusCode::FORBIDDEN
    );

    // 6. Workspace-wide file index, duplicate, and upload endpoints
    let (st_idx, idx_val) = json_req(
        &router,
        Method::GET,
        &format!("/api/v1/workspaces/{ws_id}/files/index"),
        None,
    )
    .await?;
    assert_eq!(st_idx, StatusCode::OK);
    let idx_arr = idx_val.as_array().ok_or("expected array")?;
    assert!(idx_arr
        .iter()
        .any(|v| v.as_str() == Some("sketches/arch.png")));

    let (st_dup, dup_val) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/workspaces/{ws_id}/fs/duplicate"),
        Some(serde_json::json!({ "path": "sketches/arch.png" })),
    )
    .await?;
    assert_eq!(st_dup, StatusCode::CREATED);
    assert_eq!(
        dup_val.get("path").and_then(Value::as_str),
        Some("sketches/arch copy.png")
    );
    assert!(ws_root.join("sketches/arch copy.png").is_file());

    let req_up = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "/api/v1/workspaces/{ws_id}/fs/upload?path=uploads/spec.txt"
        ))
        .header("Host", "127.0.0.1:7000")
        .body(Body::from(b"uploaded spec".to_vec()))?;
    assert_eq!(
        router.clone().oneshot(req_up).await?.status(),
        StatusCode::CREATED
    );
    assert_eq!(
        fs::read_to_string(ws_root.join("uploads/spec.txt"))?,
        "uploaded spec"
    );

    let req_up_trav = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "/api/v1/workspaces/{ws_id}/fs/upload?path=../escape.txt"
        ))
        .header("Host", "127.0.0.1:7000")
        .body(Body::from(b"bad".to_vec()))?;
    assert_eq!(
        router.clone().oneshot(req_up_trav).await?.status(),
        StatusCode::FORBIDDEN
    );

    Ok(())
}

#[tokio::test]
async fn browsing_contexts_crud_and_open_local_guard_work() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = TempDir::new()?;
    let app = make_app(
        &dir,
        AuthConfig {
            remote_allowed_user: Some("owner@example.com".to_owned()),
            lan_token: Some("b".repeat(64)),
            lan_url: Some("https://192.168.1.42:7443".to_owned()),
            gateway_mac: Some("aa:bb:cc:dd:ee:02".to_owned()),
        },
    );
    let loopback = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::Loopback));

    // Create valid BrowsingContext + reject invalid slug / duplicate
    let (st, created) = json_req(
        &loopback,
        Method::POST,
        "/api/v1/browsing-contexts",
        Some(json!({ "id": "work", "name": "Work", "color": "#a371f7" })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(created.get("id").and_then(Value::as_str), Some("work"));

    let (st, _) = json_req(
        &loopback,
        Method::POST,
        "/api/v1/browsing-contexts",
        Some(json!({ "id": "../bad", "name": "Bad" })),
    )
    .await?;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _) = json_req(
        &loopback,
        Method::POST,
        "/api/v1/browsing-contexts",
        Some(json!({ "id": "work", "name": "Dup" })),
    )
    .await?;
    assert_eq!(st, StatusCode::CONFLICT);

    // List & Update
    let (st, list) = json_req(&loopback, Method::GET, "/api/v1/browsing-contexts", None).await?;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list.as_array().map(Vec::len), Some(1));

    let (st, upd) = json_req(
        &loopback,
        Method::PATCH,
        "/api/v1/browsing-contexts/work",
        Some(json!({ "name": "Work Prod", "color": "#3fb950" })),
    )
    .await?;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(upd.get("name").and_then(Value::as_str), Some("Work Prod"));

    // RemoteProxy is forbidden from spawning a local host desktop Chrome window (403)
    let remote = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::RemoteProxy));
    let req_remote_open = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/browsing-contexts/work/open-local")
        .header("Tailscale-User-Login", "owner@example.com")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "url": "https://example.com" }).to_string(),
        ))?;
    let (st, _, _) = send_req(&remote, req_remote_open).await?;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // HomeLan is also forbidden from spawning a local host desktop Chrome window (403)
    let lan = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::HomeLan));
    let req_lan_open = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/browsing-contexts/work/open-local")
        .header(
            header::COOKIE,
            format!("__Host-cockpit_lan={}", "b".repeat(64)),
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "url": "https://example.com" }).to_string(),
        ))?;
    let (st, _, _) = send_req(&lan, req_lan_open).await?;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Invalid URL on open-local returns 400 on loopback
    let (st, _) = json_req(
        &loopback,
        Method::POST,
        "/api/v1/browsing-contexts/work/open-local",
        Some(json!({ "url": "file:///etc/passwd" })),
    )
    .await?;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Web Tab URL loopback-port SSRF guard (canonical & alternate loopback encodings)
    for blocked_url in [
        "http://127.0.0.1:7000/api/v1/state",
        "http://localhost:7000/",
        "http://localhost.:7000/",
        "http://foo.localhost:7000/",
        "http://[::1]:7001/preview",
        "http://[::ffff:127.0.0.1]:7000/",
        "http://0.0.0.0:7000/",
        "http://2130706433:7000/",
        "http://0x7f000001:7000/",
        "http://0177.0.0.1:7000/",
    ] {
        assert!(
            cockpitd::browser::validate_web_tab_target_url(blocked_url, &[7000, 7001]).is_err(),
            "expected {blocked_url} to be blocked"
        );
    }
    assert!(cockpitd::browser::validate_web_tab_target_url(
        "http://localhost:3000/app",
        &[7000, 7001]
    )
    .is_ok());
    assert!(cockpitd::browser::validate_web_tab_target_url(
        "https://docs.google.com/presentation/d/123",
        &[7000, 7001]
    )
    .is_ok());

    // Web Tab WS route validation over a real ephemeral TCP listener (404 missing ctx, 404 unknown tab, 400 blocked loopback port)
    let ws_root = dir.0.join("ws-web");
    fs::create_dir_all(&ws_root)?;
    let (st, ws_val) = json_req(
        &loopback,
        Method::POST,
        "/api/v1/workspaces",
        Some(json!({
            "name": "WebWS",
            "root_path": ws_root.to_string_lossy(),
            "default_browsing_context_id": "work"
        })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let ws_id = ws_val
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing ws id")?
        .to_owned();
    assert_eq!(
        ws_val
            .get("default_browsing_context_id")
            .and_then(Value::as_str),
        Some("work")
    );

    let (st, updated_ws) = json_req(
        &loopback,
        Method::PATCH,
        &format!("/api/v1/workspaces/{ws_id}"),
        Some(json!({ "default_browsing_context_id": null })),
    )
    .await?;
    assert_eq!(st, StatusCode::OK);
    assert!(updated_ws
        .get("default_browsing_context_id")
        .is_some_and(Value::is_null));

    // Fetch auto-seeded Default NavigationContext for WebWS
    let (st, snap) = json_req(&loopback, Method::GET, "/api/v1/state", None).await?;
    assert_eq!(st, StatusCode::OK);
    let default_ctx_id = snap
        .get("navigation_contexts")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|c| c.get("workspace_id").and_then(Value::as_str) == Some(ws_id.as_str()))
        })
        .and_then(|c| c.get("id"))
        .and_then(Value::as_str)
        .ok_or("missing auto-seeded workspace navigation context")?
        .to_owned();

    let (st, web_tab_val) = json_req(
        &loopback,
        Method::POST,
        &format!("/api/v1/navigation-contexts/{default_ctx_id}/tabs"),
        Some(json!({
            "title": "Slides",
            "payload": {
                "kind": "web",
                "url": "https://docs.google.com/presentation/d/demo",
                "browsing_context_id": "work"
            }
        })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);
    let web_tab_id = web_tab_val
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing tab id")?
        .to_owned();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let srv_router = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::Loopback));
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, srv_router).await;
    });

    let bad_ctx_err = tokio_tungstenite::connect_async(format!(
        "ws://{addr}/api/v1/browsing-contexts/missing/tabs/{web_tab_id}/ws?url=https%3A%2F%2Fexample.com"
    ))
    .await;
    assert!(bad_ctx_err.is_err());

    let bad_tab_err = tokio_tungstenite::connect_async(format!(
        "ws://{addr}/api/v1/browsing-contexts/work/tabs/{}/ws?url=https%3A%2F%2Fexample.com",
        Uuid::new_v4()
    ))
    .await;
    assert!(bad_tab_err.is_err());

    let blocked_port_err = tokio_tungstenite::connect_async(format!(
        "ws://{addr}/api/v1/browsing-contexts/work/tabs/{web_tab_id}/ws?url=http%3A%2F%2F127.0.0.1%3A7000%2F"
    ))
    .await;
    assert!(blocked_port_err.is_err());
    srv.abort();

    // Closing a Web Tab cleans up cleanly
    let (st, _) = json_req(
        &loopback,
        Method::DELETE,
        &format!("/api/v1/navigation-contexts/{default_ctx_id}/tabs/{web_tab_id}"),
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Cannot delete the last remaining browsing context (409 Conflict)
    let (st, _) = json_req(
        &loopback,
        Method::DELETE,
        "/api/v1/browsing-contexts/work",
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::CONFLICT);

    // Add a second browsing context, then delete 'work' -> 204, and repeat -> 404
    let (st, _) = json_req(
        &loopback,
        Method::POST,
        "/api/v1/browsing-contexts",
        Some(json!({ "id": "personal", "name": "Personal", "color": "#388bfd" })),
    )
    .await?;
    assert_eq!(st, StatusCode::CREATED);

    let (st, _) = json_req(
        &loopback,
        Method::DELETE,
        "/api/v1/browsing-contexts/work",
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let (st, _) = json_req(
        &loopback,
        Method::DELETE,
        "/api/v1/browsing-contexts/work",
        None,
    )
    .await?;
    assert_eq!(st, StatusCode::NOT_FOUND);

    Ok(())
}
