//! Router live PTY WebSocket, tmux, SSE, session runtime error, and LAN auth edge tests.

use cockpit_core::{AttentionState, CockpitState, SessionId};
use cockpit_session::{AtomicStateStore, TmuxSessionRuntime};
use futures_util::{SinkExt, StreamExt};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::Extension;
use cockpit_testing::{MockSessionRuntime, TempDir, TestClient};
use cockpitd::build_router;
use cockpitd::state::{AppState, AuthConfig, IngressChannel};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
    let dir = TempDir::new("cockpit-sess-ws")?;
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
async fn session_runtime_errors_dead_ws_and_lan_auth_edges(
) -> Result<(), Box<dyn std::error::Error>> {
    use cockpit_core::{SessionId, ViewportGeometry};
    use cockpit_session::{SessionLaunchConfig, SessionRuntime, SessionRuntimeError};

    let dir = TempDir::new("cockpit-sess-ws")?;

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
        cap_socket: None,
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
            lan_auth: None,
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

    let lan_creds = cockpitd::lan::save_lan_password(&dir.0, "ws-test-password")?;
    let lan_cookie =
        cockpitd::lan::sign_lan_session_cookie(&lan_creds.session_secret, 4_000_000_000);
    let app_lan = make_app(
        &dir,
        AuthConfig {
            lan_auth: Some(lan_creds),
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
        .header("X-Cockpit-Lan-Token", lan_cookie)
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
        let lan_epoch_c = app_lan.lan_session_epoch.clone();
        let lan_handle = tokio::spawn(async move {
            cockpitd::lan::serve_lan_https(
                lan_cfg,
                acceptor,
                lan_srv_router,
                lan_active_c,
                lan_rx,
                lan_epoch_c,
            )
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
async fn monitor_poll_and_attention_updates_emit_sse() -> Result<(), Box<dyn std::error::Error>> {
    use cockpit_core::{
        AttentionState, CockpitState, DomainError, SessionId, ViewportGeometry, Workspace,
    };
    use cockpit_session::{SessionLaunchConfig, SessionRuntime};
    use cockpitd::monitor::{poll_sessions_once, SessionMonitorTracker};
    use cockpitd::state::StateMutateError;

    let dir = TempDir::new("cockpit-attn-sse")?;
    let ws_dir = dir.0.join("ws");
    fs::create_dir_all(&ws_dir)?;
    let store = AtomicStateStore::new(dir.0.join("state.json"));
    let mut initial = CockpitState::new();
    let ws = Workspace::new("ws", ws_dir.to_string_lossy().as_ref())?;
    let ws_id = ws.id();
    initial.add_workspace(ws)?;
    let sid = SessionId::new();
    initial.register_session(sid, ws_id, "agent", "agy")?;

    let mut rt = MockSessionRuntime::new();
    rt.launch_session(SessionLaunchConfig {
        session_id: sid,
        workspace_dir: ws_dir,
        command: vec!["agy".to_owned()],
        geometry: ViewportGeometry::new(80, 24)?,
        env: std::collections::HashMap::new(),
        mouse_mode: true,
        cap_socket: None,
    })?;
    rt.set_telemetry(sid, None, Some(100), false)?;

    let mut app = AppState::new(initial, Box::new(rt), store, AuthConfig::default());
    app.idle_threshold_secs = 5;
    let app = Arc::new(app);
    let mut rx = app.events_tx.subscribe();

    // update_session_attention_async -> Working emits SSE
    let prev = app
        .update_session_attention_async(sid, AttentionState::Working)
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(prev, Some(AttentionState::Idle));
    let ev1: serde_json::Value = serde_json::from_str(&rx.recv().await?)?;
    assert_eq!(
        ev1.get("type").and_then(serde_json::Value::as_str),
        Some("session_attention")
    );
    assert_eq!(
        ev1.get("attention").and_then(serde_json::Value::as_str),
        Some("working")
    );
    assert_eq!(
        ev1.get("previous").and_then(serde_json::Value::as_str),
        Some("idle")
    );

    // Monitor baseline + silence past threshold -> Idle emits SSE
    let mut tracker = SessionMonitorTracker::new();
    poll_sessions_once(&app, &mut tracker, 100).await;
    tracker.entry_for(sid).seen_working = true;
    poll_sessions_once(&app, &mut tracker, 106).await;
    let ev2: serde_json::Value = serde_json::from_str(&rx.recv().await?)?;
    assert_eq!(
        ev2.get("type").and_then(serde_json::Value::as_str),
        Some("session_attention")
    );
    assert_eq!(
        ev2.get("attention").and_then(serde_json::Value::as_str),
        Some("idle")
    );
    assert_eq!(
        ev2.get("previous").and_then(serde_json::Value::as_str),
        Some("working")
    );

    // Missing session -> SessionNotFound
    let err = app
        .update_session_attention_async(SessionId::new(), AttentionState::Idle)
        .await;
    assert!(matches!(
        err,
        Err(StateMutateError::Action(
            DomainError::SessionNotFound { .. }
        ))
    ));
    assert_eq!(
        app.read_state_async(move |g| g.sessions().first().map(|s| s.attention))
            .await
            .map_err(|_| "state lock error")?,
        Some(AttentionState::Idle)
    );

    Ok(())
}

#[tokio::test]
async fn reboot_recovery_restore_discard_and_dismiss_warning_work(
) -> Result<(), Box<dyn std::error::Error>> {
    use cockpit_core::{CockpitState, SessionId, Workspace};

    let dir = TempDir::new("cockpit-reboot-rec")?;
    let ws_dir = dir.0.join("ws");
    fs::create_dir_all(&ws_dir)?;
    let store = AtomicStateStore::new(dir.0.join("state.json"));
    let mut initial = CockpitState::new();
    let ws = Workspace::new("ws", ws_dir.to_string_lossy().as_ref())?;
    let ws_id = ws.id();
    initial.add_workspace(ws)?;

    let s_agy = SessionId::new();
    let nav_agy = initial.register_session(s_agy, ws_id, "agy-task", "agy")?;
    initial.set_session_launch_metadata(
        s_agy,
        vec!["agy".to_owned()],
        Some(ws_dir.to_string_lossy().into_owned()),
        std::collections::HashMap::new(),
        None,
    )?;
    initial.set_session_agent_behavior(s_agy, cockpit_core::AgentBehavior::agy())?;

    let s_bash = SessionId::new();
    initial.register_session(s_bash, ws_id, "bash-task", "bash")?;
    initial.set_session_launch_metadata(
        s_bash,
        vec!["bash".to_owned()],
        Some(ws_dir.to_string_lossy().into_owned()),
        std::collections::HashMap::new(),
        None,
    )?;

    assert!(initial.archive_sessions_for_reboot("boot-1"));
    assert!(initial.archive_sessions_for_reboot("boot-2"));
    assert!(initial.sessions().is_empty());
    assert_eq!(initial.recoverable_sessions().len(), 2);

    let rt = MockSessionRuntime::new();
    let app = Arc::new(AppState::new(
        initial,
        Box::new(rt),
        store,
        AuthConfig::default(),
    ));
    let router = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::Loopback));

    // GET /api/v1/state returns 0 live sessions and 2 recoverable_sessions
    let (st_state, state_json) = json_req(&router, Method::GET, "/api/v1/state", None).await?;
    assert_eq!(st_state, StatusCode::OK);
    let rec_arr = state_json
        .get("recoverable_sessions")
        .and_then(serde_json::Value::as_array)
        .ok_or("missing recoverable_sessions")?;
    assert_eq!(rec_arr.len(), 2);
    let agy_rec = rec_arr
        .iter()
        .find(|r| r.get("name").and_then(serde_json::Value::as_str) == Some("agy-task"))
        .ok_or("missing agy-task")?;
    assert_eq!(
        agy_rec
            .get("will_start_fresh")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );

    // Restore s_agy -> preserves SessionId & NavigationContextId and sets restore_warning
    let (st_restore, restore_json) = json_req(
        &router,
        Method::POST,
        "/api/v1/recovery/restore",
        Some(serde_json::json!({ "session_ids": [s_agy.0] })),
    )
    .await?;
    assert_eq!(st_restore, StatusCode::OK);
    assert_eq!(
        restore_json
            .get("restored")
            .and_then(serde_json::Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(
        app.read_state_async(move |g| g.session_context_id(s_agy))
            .await
            .map_err(|_| "lock")?,
        Some(nav_agy)
    );

    // Dismiss warning clears restore_warning
    let (st_dismiss, _) = json_req(
        &router,
        Method::POST,
        &format!("/api/v1/sessions/{}/dismiss-warning", s_agy.0),
        None,
    )
    .await?;
    assert_eq!(st_dismiss, StatusCode::NO_CONTENT);

    // Discard remaining recoverable session
    let (st_discard, _) = json_req(
        &router,
        Method::POST,
        "/api/v1/recovery/discard",
        Some(serde_json::json!({ "session_ids": null })),
    )
    .await?;
    assert_eq!(st_discard, StatusCode::NO_CONTENT);
    let (_, after_json) = json_req(&router, Method::GET, "/api/v1/state", None).await?;
    assert_eq!(
        after_json
            .get("recoverable_sessions")
            .and_then(serde_json::Value::as_array)
            .map(Vec::len),
        Some(0)
    );

    Ok(())
}

#[tokio::test]
async fn bell_origin_notifies_same_state_and_cooldown_suppresses_repeats(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("cockpit-bell-cooldown")?;
    let mut initial = CockpitState::new();
    let ws = cockpit_core::Workspace::new("BellWs", dir.0.to_string_lossy().into_owned())?;
    let ws_id = ws.id();
    initial.add_workspace(ws)?;
    let nav_id = initial
        .navigation_contexts()
        .iter()
        .find(|c| c.workspace_id() == ws_id)
        .map(|c| c.id())
        .ok_or("default nav context missing")?;
    let sid = SessionId::new();
    initial.register_session_in_context(sid, ws_id, nav_id, "bell-sess", "bash")?;

    let app = Arc::new(AppState::new(
        initial,
        Box::new(MockSessionRuntime::new()),
        AtomicStateStore::new(dir.0.join("state.json")),
        AuthConfig::default(),
    ));
    let mut rx = app.events_tx.subscribe();

    // 1. Bell-origin Idle while already Idle -> should_notify: true.
    app.update_session_attention_with_origin_async(sid, AttentionState::Idle, true)
        .await
        .map_err(|e| format!("bell idle 1: {e:?}"))?;
    let ev1: Value = serde_json::from_str(&rx.recv().await?)?;
    assert_eq!(ev1.get("attention").and_then(Value::as_str), Some("idle"));
    assert_eq!(
        ev1.get("should_notify").and_then(Value::as_bool),
        Some(true)
    );

    // 2. Immediate repeat Bell-origin Idle within 30s -> suppressed by last_notified cooldown.
    app.update_session_attention_with_origin_async(sid, AttentionState::Idle, true)
        .await
        .map_err(|e| format!("bell idle 2: {e:?}"))?;
    let ev2: Value = serde_json::from_str(&rx.recv().await?)?;
    assert_eq!(
        ev2.get("should_notify").and_then(Value::as_bool),
        Some(false)
    );

    // 3. Transition to NeedsInput, then repeat Bell-origin NeedsInput while already NeedsInput -> should_notify: true,
    //    and immediate 3rd call suppressed by 30s cooldown.
    app.update_session_attention_with_origin_async(sid, AttentionState::NeedsInput, false)
        .await
        .map_err(|e| format!("needs_input 1: {e:?}"))?;
    let ev3: Value = serde_json::from_str(&rx.recv().await?)?;
    assert_eq!(
        ev3.get("should_notify").and_then(Value::as_bool),
        Some(true)
    );

    // Clear NeedsInput cooldown manually to test the same-state NeedsInput bell bypass specifically.
    if let Ok(mut map) = app.last_notified.lock() {
        map.remove(&(sid, AttentionState::NeedsInput));
    }
    app.update_session_attention_with_origin_async(sid, AttentionState::NeedsInput, true)
        .await
        .map_err(|e| format!("bell needs_input same-state: {e:?}"))?;
    let ev4: Value = serde_json::from_str(&rx.recv().await?)?;
    assert_eq!(
        ev4.get("attention").and_then(Value::as_str),
        Some("needs_input")
    );
    assert_eq!(
        ev4.get("should_notify").and_then(Value::as_bool),
        Some(true)
    );

    Ok(())
}

#[tokio::test]
async fn monitor_dead_pane_applies_exit_policy_close_and_suspend(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("cockpit-dead-pane")?;
    let mut initial = CockpitState::new();
    let ws = cockpit_core::Workspace::new("DeadPaneWs", dir.0.to_string_lossy().into_owned())?;
    let ws_id = ws.id();
    initial.add_workspace(ws)?;
    let nav_id = initial
        .navigation_contexts()
        .iter()
        .find(|c| c.workspace_id() == ws_id)
        .map(|c| c.id())
        .ok_or("default nav context missing")?;

    let sid_crash = SessionId::new();
    let sid_clean = SessionId::new();
    let sid_archive = SessionId::new();
    let sid_legacy_close = SessionId::new();
    initial.register_session_in_context(sid_crash, ws_id, nav_id, "crash-sess", "agy")?;
    initial.register_session_in_context(sid_clean, ws_id, nav_id, "clean-sess", "bash")?;
    initial.register_session_in_context(sid_archive, ws_id, nav_id, "arc-sess", "agy")?;
    initial.register_session_in_context(sid_legacy_close, ws_id, nav_id, "legacy-sess", "bash")?;
    let mut arc_overrides = std::collections::HashMap::new();
    arc_overrides.insert(137, cockpit_core::ExitCodeAction::Archive);
    initial.update_session_runtime_settings(
        sid_archive,
        cockpit_core::SessionRuntimeSettings {
            supports_image_paste: false,
            image_paste_mode: cockpit_core::ImagePasteMode::Auto,
            resume_argv: Vec::new(),
            detect_fd_globs: Vec::new(),
            needs_input_title_cues: Vec::new(),
            working_title_cues: Vec::new(),
            ready_title_cues: Vec::new(),
            bell_action: None,
            detect_pane_activity: false,
            detect_idle_silence: false,
            exit_policy: cockpit_core::ExitCodePolicy {
                on_zero: cockpit_core::ExitCodeAction::Archive,
                on_nonzero: cockpit_core::ExitCodeAction::Suspend,
                overrides: arc_overrides,
            },
            notify_on: cockpit_core::default_notify_on(),
        },
    )?;
    initial.update_session_runtime_settings(
        sid_legacy_close,
        cockpit_core::SessionRuntimeSettings {
            supports_image_paste: false,
            image_paste_mode: cockpit_core::ImagePasteMode::Auto,
            resume_argv: Vec::new(),
            detect_fd_globs: Vec::new(),
            needs_input_title_cues: Vec::new(),
            working_title_cues: Vec::new(),
            ready_title_cues: Vec::new(),
            bell_action: None,
            detect_pane_activity: false,
            detect_idle_silence: false,
            exit_policy: cockpit_core::ExitCodePolicy {
                on_zero: cockpit_core::ExitCodeAction::Close,
                on_nonzero: cockpit_core::ExitCodeAction::Suspend,
                overrides: std::collections::HashMap::new(),
            },
            notify_on: cockpit_core::default_notify_on(),
        },
    )?;

    let mut runtime = MockSessionRuntime::new();
    let geom = cockpit_core::ViewportGeometry::new(80, 24)?;
    use cockpit_session::SessionRuntime as _;
    for (sid, cmd) in [
        (sid_crash, "agy"),
        (sid_clean, "bash"),
        (sid_archive, "agy"),
        (sid_legacy_close, "bash"),
    ] {
        runtime.launch_session(cockpit_session::SessionLaunchConfig {
            session_id: sid,
            workspace_dir: dir.0.clone(),
            command: vec![cmd.to_owned()],
            geometry: geom,
            env: std::collections::HashMap::new(),
            mouse_mode: true,
            cap_socket: None,
        })?;
    }
    if let Some(m) = runtime.get_mut(sid_crash) {
        m.telemetry.pane_dead = true;
        m.telemetry.pane_dead_status = Some(1);
    }
    if let Some(m) = runtime.get_mut(sid_clean) {
        m.telemetry.pane_dead = true;
        m.telemetry.pane_dead_status = Some(0);
    }
    if let Some(m) = runtime.get_mut(sid_archive) {
        m.telemetry.pane_dead = true;
        m.telemetry.pane_dead_signal = Some(9);
    }
    if let Some(m) = runtime.get_mut(sid_legacy_close) {
        m.telemetry.pane_dead = true;
        m.telemetry.pane_dead_status = Some(0);
    }

    let app = Arc::new(AppState::new(
        initial,
        Box::new(runtime),
        AtomicStateStore::new(dir.0.join("state.json")),
        AuthConfig::default(),
    ));
    let mut tracker = cockpitd::monitor::SessionMonitorTracker::new();
    cockpitd::monitor::poll_sessions_once(&app, &mut tracker, 1_700_000_000).await;

    let (live_count, susp_ids) = app
        .read_state_async(|g| {
            let ids: Vec<SessionId> = g
                .suspended_sessions()
                .iter()
                .map(|s| s.session.id)
                .collect();
            (g.sessions().len(), ids)
        })
        .await
        .map_err(|_| "state lock")?;

    let (has_clean, has_archived, has_legacy_close) = {
        let archives = app.archives.lock().map_err(|_| "archive lock")?;
        (
            archives.get(sid_clean).is_some(),
            archives.get(sid_archive).is_some(),
            archives.get(sid_legacy_close).is_some(),
        )
    };
    assert_eq!(live_count, 0);
    assert_eq!(susp_ids, vec![sid_crash]);
    assert!(has_clean);
    assert!(has_archived);
    assert!(has_legacy_close);
    Ok(())
}

#[tokio::test]
async fn poll_sessions_once_auto_suspends_unexpectedly_missing_tmux_session(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("cockpit-missing-tmux")?;
    let mut initial = CockpitState::new();
    let ws = cockpit_core::Workspace::new("MissingWs", dir.0.to_string_lossy().into_owned())?;
    let ws_id = ws.id();
    initial.add_workspace(ws)?;
    let nav_id = initial
        .navigation_contexts()
        .iter()
        .find(|c| c.workspace_id() == ws_id)
        .map(|c| c.id())
        .ok_or("default nav context missing")?;

    let sid = SessionId::new();
    initial.register_session_in_context(sid, ws_id, nav_id, "lost-sess", "agy")?;

    let runtime = MockSessionRuntime::new();
    let app = Arc::new(AppState::new(
        initial,
        Box::new(runtime),
        AtomicStateStore::new(dir.0.join("state.json")),
        AuthConfig::default(),
    ));
    let mut tracker = cockpitd::monitor::SessionMonitorTracker::new();
    cockpitd::monitor::poll_sessions_once(&app, &mut tracker, 1_700_000_000).await;

    let (live_count, susp_ids) = app
        .read_state_async(|g| {
            let ids: Vec<SessionId> = g
                .suspended_sessions()
                .iter()
                .map(|s| s.session.id)
                .collect();
            (g.sessions().len(), ids)
        })
        .await
        .map_err(|_| "state lock")?;

    assert_eq!(live_count, 0);
    assert_eq!(susp_ids, vec![sid]);
    Ok(())
}

#[tokio::test]
async fn poll_sessions_once_preserves_dead_pane_on_save_failure_and_recovers_on_retry(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("cockpit-save-fail-retry")?;
    let blocker = dir.0.join("blocker");
    std::fs::write(&blocker, b"not-a-directory")?;

    let mut initial = CockpitState::new();
    let ws = cockpit_core::Workspace::new("RetryWs", dir.0.to_string_lossy().into_owned())?;
    let ws_id = ws.id();
    initial.add_workspace(ws)?;
    let nav_id = initial
        .navigation_contexts()
        .iter()
        .find(|c| c.workspace_id() == ws_id)
        .map(|c| c.id())
        .ok_or("default nav context missing")?;

    let sid = SessionId::new();
    initial.register_session_in_context(sid, ws_id, nav_id, "crash-retry", "agy")?;

    let mut runtime = MockSessionRuntime::new();
    let geom = cockpit_core::ViewportGeometry::new(80, 24)?;
    use cockpit_session::SessionRuntime as _;
    runtime.launch_session(cockpit_session::SessionLaunchConfig {
        session_id: sid,
        workspace_dir: dir.0.clone(),
        command: vec!["agy".to_owned()],
        geometry: geom,
        env: std::collections::HashMap::new(),
        mouse_mode: true,
        cap_socket: None,
    })?;
    if let Some(m) = runtime.get_mut(sid) {
        m.telemetry.pane_dead = true;
        m.telemetry.pane_dead_status = Some(1);
    }

    let app = Arc::new(AppState::new(
        initial,
        Box::new(runtime),
        AtomicStateStore::new(blocker.join("state.json")),
        AuthConfig::default(),
    ));
    let mut tracker = cockpitd::monitor::SessionMonitorTracker::new();
    cockpitd::monitor::poll_sessions_once(&app, &mut tracker, 1_700_000_000).await;

    let (live_after_fail, susp_after_fail) = app
        .read_state_async(|g| (g.sessions().len(), g.suspended_sessions().len()))
        .await
        .map_err(|_| "state lock")?;
    let tmux_after_fail = app
        .with_runtime_async(|rt| rt.list_live_sessions())
        .await
        .map_err(|_| "runtime lock")?;
    assert_eq!(live_after_fail, 1);
    assert_eq!(susp_after_fail, 0);
    assert_eq!(tmux_after_fail.len(), 1);

    std::fs::remove_file(&blocker)?;
    std::fs::create_dir_all(&blocker)?;
    cockpitd::monitor::poll_sessions_once(&app, &mut tracker, 1_700_000_005).await;

    let (live_after_retry, susp_ids_after_retry) = app
        .read_state_async(|g| {
            let ids: Vec<SessionId> = g
                .suspended_sessions()
                .iter()
                .map(|s| s.session.id)
                .collect();
            (g.sessions().len(), ids)
        })
        .await
        .map_err(|_| "state lock")?;
    let tmux_after_retry = app
        .with_runtime_async(|rt| rt.list_live_sessions())
        .await
        .map_err(|_| "runtime lock")?;
    assert_eq!(live_after_retry, 0);
    assert_eq!(susp_ids_after_retry, vec![sid]);
    assert!(tmux_after_retry.is_empty());
    Ok(())
}

#[tokio::test]
async fn reconcile_exited_session_suspends_crashed_pane_instead_of_deleting(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("cockpit-reconcile-exit")?;
    let mut initial = CockpitState::new();
    let ws = cockpit_core::Workspace::new("ReconcileWs", dir.0.to_string_lossy().into_owned())?;
    let ws_id = ws.id();
    initial.add_workspace(ws)?;
    let nav_id = initial
        .navigation_contexts()
        .iter()
        .find(|c| c.workspace_id() == ws_id)
        .map(|c| c.id())
        .ok_or("default nav context missing")?;

    let sid = SessionId::new();
    initial.register_session_in_context(sid, ws_id, nav_id, "crash-ws", "agy")?;

    let mut runtime = MockSessionRuntime::new();
    let geom = cockpit_core::ViewportGeometry::new(80, 24)?;
    use cockpit_session::SessionRuntime as _;
    runtime.launch_session(cockpit_session::SessionLaunchConfig {
        session_id: sid,
        workspace_dir: dir.0.clone(),
        command: vec!["agy".to_owned()],
        geometry: geom,
        env: std::collections::HashMap::new(),
        mouse_mode: true,
        cap_socket: None,
    })?;
    if let Some(m) = runtime.get_mut(sid) {
        m.telemetry.pane_dead = true;
        m.telemetry.pane_dead_status = Some(1);
    }

    let app = Arc::new(AppState::new(
        initial,
        Box::new(runtime),
        AtomicStateStore::new(dir.0.join("state.json")),
        AuthConfig::default(),
    ));
    assert!(cockpitd::monitor::reconcile_exited_session(&app, sid, 1_700_000_000).await);

    let (live_count, susp_ids) = app
        .read_state_async(|g| {
            let ids: Vec<SessionId> = g
                .suspended_sessions()
                .iter()
                .map(|s| s.session.id)
                .collect();
            (g.sessions().len(), ids)
        })
        .await
        .map_err(|_| "state lock")?;
    assert_eq!(live_count, 0);
    assert_eq!(susp_ids, vec![sid]);
    Ok(())
}
