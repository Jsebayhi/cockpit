//! Router NavigationContext, tab, plugin error-branch, and BrowsingContext CRUD tests.

use std::fs;
use std::sync::Arc;
use uuid::Uuid;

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
async fn router_error_branches_context_tabs_ambient_and_plugin_routes(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("cockpit-ctx")?;
    let ws_root = dir.0.join("ws-edge");
    fs::create_dir_all(&ws_root)?;
    fs::write(ws_root.join("doc.txt"), "initial\n")?;
    fs::write(ws_root.join("bin.dat"), b"\x00\x01\x02\x03")?;

    let lan_creds = cockpitd::lan::save_lan_password(&dir.0, "ctx-test-secret")?;
    let app = make_app(
        &dir,
        AuthConfig {
            lan_auth: Some(lan_creds),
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

    // Pair LAN on Loopback -> 403 (restricted to HomeLan listener); disable LAN when inactive -> 200
    let (st, _) = json_req(
        &router,
        Method::POST,
        "/api/v1/auth/pair",
        Some(json!({ "token": "wrong" })),
    )
    .await?;
    assert_eq!(st, StatusCode::FORBIDDEN);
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

#[tokio::test]
async fn browsing_contexts_crud_and_open_local_guard_work() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = TempDir::new("cockpit-ctx")?;
    let app = make_app(
        &dir,
        AuthConfig {
            remote_allowed_user: Some("owner@example.com".to_owned()),
            lan_auth: None,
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
