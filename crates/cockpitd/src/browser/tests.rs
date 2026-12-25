use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::routing::get;
use axum::Router;
use cockpit_core::{BrowsingContextId, TabId, WebTabUrl};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as TungMsg;

use super::cdp_http::{
    cdp_create_target, cdp_http_json, cdp_http_raw, cdp_target_exists, decode_chunked_bytes,
};
use super::manager::{pick_ephemeral_loopback_port, ManagedBrowser, TargetEntry};
use super::protocol::*;
use super::ssrf::parse_authority_host_port;
use super::*;

#[test]
fn chunked_decoding_and_url_validation_cover_edge_cases() {
    let chunked = b"5\r\nhello\r\n6;ext=1\r\n world\r\n0\r\n\r\n";
    assert_eq!(decode_chunked_bytes(chunked), b"hello world");
    assert_eq!(decode_chunked_bytes(b"zzz\r\n"), b"");
    assert_eq!(decode_chunked_bytes(b"10\r\nshort"), b"");

    assert!(validate_web_tab_target_url("http://[::1]:7000/", &[7000]).is_err());
    assert!(validate_web_tab_target_url("http://[::ffff:127.0.0.1]:7000/", &[7000]).is_err());
    assert!(validate_web_tab_target_url("http://0.0.0.0:7000/", &[7000]).is_err());
    assert!(validate_web_tab_target_url("http://127.1:7000/", &[7000]).is_err());
    assert!(validate_web_tab_target_url("http://2130706433:7000/", &[7000]).is_err());
    assert!(validate_web_tab_target_url("http://0x7f000001:7000/", &[7000]).is_err());
    assert!(validate_web_tab_target_url("http://localhost/", &[80]).is_err());
    assert!(validate_web_tab_target_url("https://localhost/", &[443]).is_err());
    assert!(validate_web_tab_target_url("https://example.com/ok", &[7000]).is_ok());
    assert_eq!(parse_authority_host_port("[::1]:8080"), ("::1", Some(8080)));
    assert_eq!(parse_authority_host_port("[::1"), ("[::1", None));
    assert_eq!(
        parse_authority_host_port("example.com"),
        ("example.com", None)
    );
}

#[tokio::test]
async fn cdp_http_and_mock_websocket_bridge_exercise_all_commands() {
    // 1. Start a mock CDP HTTP server supporting Content-Length and chunked responses
    let http_listener = TcpListener::bind("127.0.0.1:0").await.ok();
    let Some(http_listener) = http_listener else {
        return;
    };
    let http_port = http_listener.local_addr().map(|a| a.port()).unwrap_or(0);

    // 2. Start a mock CDP WebSocket server
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.ok();
    let Some(ws_listener) = ws_listener else {
        return;
    };
    let ws_port = ws_listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let cdp_ws_url = format!("ws://127.0.0.1:{ws_port}/devtools/page/mock1");
    let cdp_ws_url_for_http = cdp_ws_url.clone();

    tokio::spawn(async move {
        for _ in 0..8 {
            let Ok((mut sock, _)) = http_listener.accept().await else {
                break;
            };
            let url_clone = cdp_ws_url_for_http.clone();
            tokio::spawn(async move {
                let mut req_buf = [0_u8; 1024];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(req_buf.get(..n).unwrap_or_default());
                if req.contains("/json/version") {
                    let body = r#"{"Browser":"MockChrome"}"#;
                    let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if req.contains("/json/list") {
                    let body =
                        format!(r#"[{{"id":"mock1","webSocketDebuggerUrl":"{url_clone}"}}]"#);
                    let chunk = format!("{:x}\r\n{body}\r\n0\r\n\r\n", body.len());
                    let resp =
                        format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{chunk}");
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if req.contains("/json/new") {
                    let body = format!(r#"{{"id":"mock1","webSocketDebuggerUrl":"{url_clone}"}}"#);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if req.contains("/json/close/") {
                    let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else {
                    let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });
        }
    });

    assert!(
        validate_web_tab_target_url("http://169.254.169.254/latest/meta-data/", &[7000]).is_err()
    );
    assert!(validate_web_tab_target_url("http://[::ffff:169.254.169.254]/", &[7000]).is_err());
    assert!(validate_web_tab_target_url("http://2852039166/", &[7000]).is_err());
    assert!(validate_web_tab_target_url("http://0xa9fea9fe/", &[7000]).is_err());
    assert!(validate_web_tab_target_url("http://0251.0376.0251.0376/", &[7000]).is_err());
    assert!(validate_web_tab_target_url("http://metadata.google.internal/", &[7000]).is_err());
    assert!(validate_web_tab_target_url("http://169.254.169.254:/", &[7000]).is_err());
    assert!(validate_web_tab_target_url("http://metadata.google.internal:/", &[7000]).is_err());
    assert!(validate_web_tab_target_url("http://metadata%2egoogle%2einternal/", &[7000]).is_err());
    assert!(validate_web_tab_target_url("http://[fd00:ec2::254]/", &[7000]).is_err());
    assert!(validate_web_tab_target_url("http://100.100.100.200/", &[7000]).is_err());
    let patterns_str = super::protocol::loopback_fetch_patterns(&[7000]).to_string();
    assert!(patterns_str.contains("*://*:7000/*"));
    assert!(patterns_str.contains("*://169.254.*"));
    assert!(patterns_str.contains("*://metadata.google.internal/*"));

    // Stale SingletonLock (dead PID) is cleaned up, while a live non-headless PID lock is preserved.
    let lock_dir = std::env::temp_dir().join(format!("cockpit-lock-test-{}", uuid::Uuid::new_v4()));
    assert!(std::fs::create_dir_all(&lock_dir).is_ok());
    #[cfg(unix)]
    {
        let _ = std::os::unix::fs::symlink("test-99999999", lock_dir.join("SingletonLock"));
        let _ = std::fs::write(lock_dir.join("SingletonSocket"), b"");
        let _ = std::fs::write(lock_dir.join("SingletonCookie"), b"");
        super::manager::cleanup_stale_or_orphaned_chrome_lock(&lock_dir).await;
        assert!(std::fs::symlink_metadata(lock_dir.join("SingletonLock")).is_err());
        assert!(!lock_dir.join("SingletonSocket").exists());

        let live_pid = std::process::id();
        let _ =
            std::os::unix::fs::symlink(format!("test-{live_pid}"), lock_dir.join("SingletonLock"));
        super::manager::cleanup_stale_or_orphaned_chrome_lock(&lock_dir).await;
        assert!(std::fs::symlink_metadata(lock_dir.join("SingletonLock")).is_ok());
    }
    let _ = std::fs::remove_dir_all(&lock_dir);

    // Exercise cdp_http_json, cdp_target_exists, cdp_create_target, and non-200 error path
    assert!(cdp_http_json(http_port, "GET", "/json/version")
        .await
        .is_ok());
    assert!(cdp_target_exists(http_port, &cdp_ws_url).await);
    let created = cdp_create_target(http_port).await;
    assert!(created.is_ok());
    assert!(cdp_http_raw(http_port, "GET", "/json/nope").await.is_err());

    // Spawn mock CDP WebSocket endpoint
    tokio::spawn(async move {
        let Ok((stream, _)) = ws_listener.accept().await else {
            return;
        };
        let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
            return;
        };
        // Push Fetch.requestPaused (allowed + blocked), screencastFrame (with float dims),
        // cursor binding, loading, SPA navigation, and popup attach/detach events
        let events = [
            json!({"method":"Fetch.requestPaused","params":{"requestId":"r1","request":{"url":"https://example.com/"}}}),
            json!({"method":"Fetch.requestPaused","params":{"requestId":"r2","request":{"url":"http://127.0.0.1:7000/api/v1/state"}}}),
            json!({"method":"Page.screencastFrame","params":{"sessionId":42,"data":"AAAA","metadata":{"deviceWidth":800.0,"deviceHeight":600.0}}}),
            json!({"method":"Runtime.bindingCalled","params":{"name":"__cockpitCursor","payload":"pointer"}}),
            json!({"method":"Page.frameStartedLoading","params":{"frameId":"f1"}}),
            json!({"method":"Page.frameStoppedLoading","params":{"frameId":"f1"}}),
            json!({"method":"Page.frameNavigated","params":{"frame":{"url":"https://example.com/loaded"}}}),
            json!({"method":"Page.navigatedWithinDocument","params":{"url":"https://example.com/loaded#sec"}}),
            json!({"method":"Target.attachedToTarget","params":{"sessionId":"pop-1","targetInfo":{"targetId":"pt-1","type":"page","url":"https://accounts.example.com/oauth"}}}),
            json!({"method":"Page.frameNavigated","sessionId":"pop-1","params":{"frame":{"url":"https://accounts.example.com/done"}}}),
            json!({"method":"Target.detachedFromTarget","params":{"sessionId":"pop-1"}}),
        ];
        for ev in events {
            let _ = ws.send(TungMsg::Text(ev.to_string().into())).await;
        }
        while let Some(Ok(msg)) = ws.next().await {
            if let TungMsg::Text(txt) = msg {
                if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                    let method = val.get("method").and_then(Value::as_str);
                    if method == Some("Page.getNavigationHistory") {
                        if let Some(id) = val.get("id").and_then(Value::as_u64) {
                            let resp = json!({
                                "id": id,
                                "result": {
                                    "currentIndex": 1,
                                    "entries": [
                                        {"id": 10, "url": "https://example.com/prev"},
                                        {"id": 11, "url": "https://example.com/loaded"},
                                        {"id": 12, "url": "https://example.com/next"}
                                    ]
                                }
                            });
                            let _ = ws.send(TungMsg::Text(resp.to_string().into())).await;
                        }
                    } else if method == Some("Runtime.evaluate") {
                        if let Some(id) = val.get("id").and_then(Value::as_u64) {
                            let resp = json!({
                                "id": id,
                                "result": { "result": { "type": "string", "value": "Mock Title / Selection" } }
                            });
                            let _ = ws.send(TungMsg::Text(resp.to_string().into())).await;
                        }
                    }
                }
            }
        }
    });

    // Seed BrowserManager with a dummy sleep child pointing at our mock HTTP/WS server
    let manager = Arc::new(BrowserManager::new());
    let Ok(bctx_id) = BrowsingContextId::new("mockctx") else {
        return;
    };
    let tab_id = TabId::new();
    let Ok(child) = tokio::process::Command::new("sleep").arg("30").spawn() else {
        return;
    };
    {
        let slot = manager.slot_for(&bctx_id);
        let mut guard = slot.lock().await;
        let mut targets = HashMap::new();
        targets.insert(
            tab_id,
            TargetEntry {
                target_id: "mock1".to_owned(),
                ws_url: cdp_ws_url.clone(),
                viewers: 0,
            },
        );
        guard.browser = Some(ManagedBrowser {
            debug_port: http_port,
            child,
            targets,
        });
    }
    assert!(manager.active_debug_ports().is_empty());

    // Stand up an Axum WS route calling handle_web_tab_ws
    let mgr_clone = Arc::clone(&manager);
    let bctx_clone = bctx_id.clone();
    let Ok(init_url) = WebTabUrl::new("https://example.com/") else {
        return;
    };
    let router = Router::new().route(
        "/ws",
        get(move |ws: axum::extract::ws::WebSocketUpgrade| {
            let mgr = Arc::clone(&mgr_clone);
            let bctx = bctx_clone.clone();
            let u = init_url.clone();
            async move {
                ws.on_upgrade(move |socket| async move {
                    handle_web_tab_ws(socket, mgr, bctx, tab_id, u, vec![7000, 7001], None).await;
                })
            }
        }),
    );
    let Ok(srv_listener) = TcpListener::bind("127.0.0.1:0").await else {
        return;
    };
    let srv_addr = srv_listener.local_addr().ok();
    let Some(srv_addr) = srv_addr else {
        return;
    };
    let srv_task = tokio::spawn(async move {
        let _ = axum::serve(srv_listener, router).await;
    });

    // Connect as a client and exercise every WebTabClientMsg variant
    let Ok((mut client, _)) = tokio_tungstenite::connect_async(format!("ws://{srv_addr}/ws")).await
    else {
        srv_task.abort();
        return;
    };

    // Pure helper assertions for editing commands, float dims, and fractional DPR
    assert_eq!(cdp_editing_commands("Delete", 0), &["deleteForward"]);
    assert_eq!(cdp_editing_commands("Backspace", 0), &["deleteBackward"]);
    assert_eq!(cdp_editing_commands("a", 2), &["selectAll"]);
    assert_eq!(cdp_editing_commands("z", 2), &["undo"]);
    assert_eq!(cdp_editing_commands("z", 10), &["redo"]);
    assert_eq!(cdp_editing_commands("y", 2), &["redo"]);
    assert_eq!(cdp_editing_commands("x", 2), &["cut"]);
    assert_eq!(cdp_editing_commands("c", 2), &["copy"]);
    assert!(cdp_editing_commands("a", 3).is_empty()); // AltGr (Ctrl+Alt) must not fire selectAll
    assert!(cdp_editing_commands("k", 0).is_empty());
    assert_eq!(sanitize_css_cursor("pointer"), "pointer");
    assert_eq!(
        sanitize_css_cursor("url(https://evil.test/x),auto"),
        "default"
    );
    assert_eq!(parse_cdp_dim(Some(&json!(1024.4)), 1280), 1024);
    assert_eq!(parse_cdp_dim(Some(&json!(-5.0)), 1280), 1280);
    assert_eq!(scaled_screencast_dim(1000, 1.25), 1250);
    assert_eq!(default_virtual_key_code("Delete"), 46);
    assert_eq!(default_virtual_key_code("Enter"), 13);

    let cmds = [
        json!({"type":"resize","width":1024,"height":768,"dpr":1.25,"mobile":false,"ack_frames":true}),
        json!({"type":"resize","width":400,"height":700,"dpr":1.0,"mobile":true,"ack_frames":false}),
        json!({"type":"focus"}),
        json!({"type":"frame_ack","session_id":42}),
        json!({"type":"mouse","action":"down","x":10.0,"y":20.0,"button":"left","click_count":1,"modifiers":2}),
        json!({"type":"mouse","action":"up","x":10.0,"y":20.0,"button":"right","click_count":1}),
        json!({"type":"mouse","action":"move","x":15.0,"y":25.0,"button":"none","buttons":0}),
        json!({"type":"wheel","x":10.0,"y":20.0,"delta_x":0.0,"delta_y":120.0}),
        json!({"type":"key","action":"down","key":"Delete","code":"Delete","modifiers":0,"repeat":true}),
        json!({"type":"key","action":"down","key":"Enter","code":"Enter","modifiers":0}),
        json!({"type":"key","action":"down","key":"a","code":"KeyA","text":"a","modifiers":0}),
        json!({"type":"key","action":"up","key":"a","code":"KeyA","modifiers":0}),
        json!({"type":"insert_text","text":"hello@é"}),
        json!({"type":"copy","cut":true}),
        json!({"type":"close_popup"}),
        json!({"type":"navigate","url":"https://example.com/other"}),
        json!({"type":"navigate","url":"http://127.0.0.1:7000/blocked"}),
        json!({"type":"history","action":"reload"}),
        json!({"type":"history","action":"back"}),
        json!({"type":"history","action":"forward"}),
    ];
    for c in cmds {
        let _ = client.send(TungMsg::Text(c.to_string().into())).await;
    }

    // Read server messages (status, frame, cursor, loading, navigated, popup, title, history_state, clipboard)
    let mut saw_frame = false;
    let mut saw_cursor = false;
    let mut saw_popup = false;
    for _ in 0..24 {
        match tokio::time::timeout(Duration::from_millis(500), client.next()).await {
            Ok(Some(Ok(TungMsg::Text(t)))) => {
                if t.contains("\"type\":\"frame\"") {
                    saw_frame = true;
                }
                if t.contains("\"type\":\"cursor\"") {
                    saw_cursor = true;
                }
                if t.contains("\"type\":\"popup\"") {
                    saw_popup = true;
                }
            }
            _ => break,
        }
    }
    assert!(saw_frame);
    assert!(saw_cursor);
    assert!(saw_popup);
    let _ = client.close(None).await;

    // Exercise fresh target creation (new TabId), ensure_profile_dir, and port picker
    let fresh_tab = TabId::new();
    let fresh_res = manager.acquire_tab_cdp_ws(&bctx_id, fresh_tab).await;
    assert!(fresh_res.is_ok());
    assert!(manager.release_tab_viewer(&bctx_id, fresh_tab).await);
    assert!(pick_ephemeral_loopback_port().await.is_ok());
    let _ = find_host_chromium_binary();
    let _ = ensure_profile_dir(&bctx_id).await;

    manager.close_tab(&bctx_id, tab_id).await;
    manager.stop_all().await;
    srv_task.abort();
}
