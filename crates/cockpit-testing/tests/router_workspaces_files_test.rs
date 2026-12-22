//! Router workspace, file CRUD, profile CRUD, and raw media security header tests.

use std::fs;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::Extension;
use cockpit_testing::{TempDir, TestClient};
use cockpitd::build_router;
use cockpitd::state::{AppState, AuthConfig, IngressChannel};
use serde_json::{json, Value};
use tower::ServiceExt;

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
async fn router_full_workspace_file_profile_session_and_sync_lifecycle(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("cockpit-ws-files")?;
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
async fn raw_media_endpoint_serves_images_and_pdfs_with_strict_security_headers(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("cockpit-ws-files")?;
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
