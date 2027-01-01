use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use cockpit_core::{
    AcpProfileConfig, AgentBehavior, CockpitState, ImagePasteMode, ProfileId, SessionId,
    SessionKind, SessionProfile, SpawnState, ViewportGeometry, Workspace,
};
use cockpit_session::{
    AtomicStateStore, LiveSessionInfo, SessionLaunchConfig, SessionRuntime, SessionRuntimeError,
};
use cockpitd::build_router;
use cockpitd::cap::{
    handle_cap_request, send_cap_request_blocking, should_bind_cap_socket, CapErrorCode,
    CapRequest, CapResponse, MAX_CHILDREN_PER_PARENT, MAX_EXITED_CHILDREN_PER_PARENT,
};
use cockpitd::state::{AppState, AuthConfig, IngressChannel};
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let short_id: String = Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(8)
            .collect();
        let short_label: String = label.chars().take(8).collect();
        let path = std::env::temp_dir().join(format!("cc-{short_label}-{short_id}"));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct NoopRuntime;

impl SessionRuntime for NoopRuntime {
    fn launch_session(&mut self, _config: SessionLaunchConfig) -> Result<(), SessionRuntimeError> {
        Ok(())
    }

    fn resize_session(
        &mut self,
        _session_id: SessionId,
        _geometry: ViewportGeometry,
    ) -> Result<bool, SessionRuntimeError> {
        Ok(false)
    }

    fn send_literal(
        &mut self,
        _session_id: SessionId,
        _text: &str,
    ) -> Result<(), SessionRuntimeError> {
        Ok(())
    }

    fn send_bracketed_paste(
        &mut self,
        _session_id: SessionId,
        _text: &str,
    ) -> Result<(), SessionRuntimeError> {
        Ok(())
    }

    fn send_key(&mut self, _session_id: SessionId, _key: &str) -> Result<(), SessionRuntimeError> {
        Ok(())
    }

    fn scroll_history(
        &mut self,
        _session_id: SessionId,
        _lines: i32,
    ) -> Result<(), SessionRuntimeError> {
        Ok(())
    }

    fn exit_copy_mode(&mut self, _session_id: SessionId) -> Result<(), SessionRuntimeError> {
        Ok(())
    }

    fn capture_pane(
        &self,
        _session_id: SessionId,
        _scrollback_lines: u32,
    ) -> Result<String, SessionRuntimeError> {
        Ok(String::new())
    }

    fn list_live_sessions(&self) -> Result<Vec<LiveSessionInfo>, SessionRuntimeError> {
        Ok(Vec::new())
    }

    fn terminate_session(&mut self, _session_id: SessionId) -> Result<(), SessionRuntimeError> {
        Ok(())
    }
}

fn write_mock_acp_script(dir: &Path) -> Result<PathBuf, std::io::Error> {
    let script_path = dir.join("mock_acp_cap.sh");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"fork":{}}}}}\n' "$id"
      ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"remote-cap-1","models":{"currentModelId":"m1","availableModels":[{"modelId":"m1","name":"Model One"}]},"modes":{"currentModeId":"ask","availableModes":[{"id":"ask","name":"Ask"}]}}}\n' "$id"
      ;;
    *'"method":"session/fork"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"remote-cap-fork-1","models":{"currentModelId":"m1","availableModels":[{"modelId":"m1","name":"Model One"}]},"modes":{"currentModeId":"ask","availableModes":[{"id":"ask","name":"Ask"}]}}}\n' "$id"
      ;;
    *'"method":"session/prompt"'*)
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"remote-cap-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"mock reply"}}}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id"
      ;;
  esac
done
"#;
    fs::write(&script_path, script)?;
    let mut perms = fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    fs::set_permissions(&script_path, perms)?;
    Ok(script_path)
}

fn make_acp_profile(id: ProfileId, name: &str, script_path: &Path) -> SessionProfile {
    let cmd_str = script_path.to_string_lossy().into_owned();
    SessionProfile {
        id,
        name: name.to_owned(),
        icon: "bot".to_owned(),
        kind: SessionKind::Acp,
        acp: Some(AcpProfileConfig {
            command: cmd_str.clone(),
            args: Vec::new(),
            default_model: None,
            default_mode: None,
            default_thought_level: None,
        }),
        command: cmd_str,
        args: Vec::new(),
        default_dir: None,
        env: HashMap::new(),
        mouse_mode: false,
        supports_image_paste: false,
        image_paste_mode: ImagePasteMode::default(),
        agent: AgentBehavior::default(),
        notify_on: Vec::new(),
        allowed_spawn_profiles: Vec::new(),
        auto_approve_tools: Vec::new(),
        permission_role_ids: Vec::new(),
    }
}

fn make_tmux_profile(id: ProfileId, name: &str) -> SessionProfile {
    SessionProfile {
        id,
        name: name.to_owned(),
        icon: "terminal".to_owned(),
        kind: SessionKind::Tmux,
        acp: None,
        command: "sh".to_owned(),
        args: Vec::new(),
        default_dir: None,
        env: HashMap::new(),
        mouse_mode: true,
        supports_image_paste: false,
        image_paste_mode: ImagePasteMode::default(),
        agent: AgentBehavior::default(),
        notify_on: Vec::new(),
        allowed_spawn_profiles: Vec::new(),
        auto_approve_tools: Vec::new(),
        permission_role_ids: Vec::new(),
    }
}

struct CapHarness {
    tmp: TempDir,
    app: Arc<AppState>,
    router: Router,
    parent_id: SessionId,
    workspace_root: PathBuf,
    gcli_profile_id: ProfileId,
    tmux_profile_id: ProfileId,
}

fn build_harness(
    label: &str,
    allowed_for_parent: Vec<ProfileId>,
) -> Result<CapHarness, Box<dyn std::error::Error>> {
    let tmp = TempDir::new(label)?;
    let ws_root = tmp.path().join("ws");
    fs::create_dir_all(&ws_root)?;
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside)?;
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&state_dir)?;
    let script_path = write_mock_acp_script(tmp.path())?;

    let gcli_profile_id = ProfileId(Uuid::new_v4());
    let agy_profile_id = ProfileId(Uuid::new_v4());
    let tmux_profile_id = ProfileId(Uuid::new_v4());

    let store = AtomicStateStore::new(state_dir.join("state.json"));
    let mut state = CockpitState::new();
    let ws = Workspace::new("cap-test", ws_root.to_string_lossy().as_ref())?;
    let ws_id = ws.id();
    state.add_workspace(ws)?;
    state.add_profile(make_acp_profile(gcli_profile_id, "gcli-acp", &script_path));
    state.add_profile(make_acp_profile(agy_profile_id, "agy-acp", &script_path));
    state.add_profile(make_tmux_profile(tmux_profile_id, "tmux-sh"));

    let parent_id = SessionId::new();
    state.register_acp_session(
        parent_id,
        ws_id,
        "parent-agent",
        AcpProfileConfig {
            command: script_path.to_string_lossy().into_owned(),
            args: Vec::new(),
            default_model: None,
            default_mode: None,
            default_thought_level: None,
        },
    )?;
    state.set_session_allowed_spawn_profiles(parent_id, allowed_for_parent)?;
    store.save(&state)?;

    let app = Arc::new(
        AppState::new(state, Box::new(NoopRuntime), store, AuthConfig::default())
            .with_transcripts_dir(tmp.path().join("acp-transcripts"))
            .with_cap_dir(Some(tmp.path().join("c"))),
    );
    let router = build_router(Arc::clone(&app));

    Ok(CapHarness {
        tmp,
        app,
        router,
        parent_id,
        workspace_root: ws_root,
        gcli_profile_id,
        tmux_profile_id,
    })
}

fn response_data(resp: &CapResponse) -> Result<&Value, Box<dyn std::error::Error>> {
    match resp {
        CapResponse::Ok { ok: true, data } => Ok(data),
        other => Err(format!("expected ok response, got {other:?}").into()),
    }
}

async fn wait_for_child_state(
    app: &Arc<AppState>,
    parent_id: SessionId,
    handle: &str,
    expected: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(10))
        .ok_or("deadline overflow")?;
    loop {
        let resp = handle_cap_request(
            app,
            parent_id,
            CapRequest::Status {
                handle: handle.to_owned(),
            },
        )
        .await;
        let data = response_data(&resp)?.clone();
        if data.get("state").and_then(Value::as_str) == Some(expected) {
            return Ok(data);
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for state '{expected}', last={data}").into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn default_deny_skips_cap_socket_when_allowlist_empty(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("default-deny", Vec::new())?;
    assert!(!should_bind_cap_socket(0, &[]));
    h.app.cap.rebind_surviving_sessions(&h.app).await;
    let sock = h
        .app
        .cap
        .socket_path(h.parent_id)
        .ok_or("cap socket path missing")?;
    assert!(!sock.exists());
    Ok(())
}

#[tokio::test]
async fn account_isolation_denies_disallowed_acp_and_tmux_profiles(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("isolation", Vec::new())?;
    let gcli_id = h.gcli_profile_id;
    let tmux_id = h.tmux_profile_id;
    let parent_id = h.parent_id;
    h.app
        .mutate_and_save_async(move |staged| {
            staged.set_session_allowed_spawn_profiles(parent_id, vec![gcli_id, tmux_id])
        })
        .await
        .map_err(|e| format!("{e:?}"))?;

    let deny_agy = handle_cap_request(
        &h.app,
        h.parent_id,
        CapRequest::Spawn {
            profile: "agy-acp".to_owned(),
            name: None,
            cwd: None,
            prompt: None,
            wait: Some(false),
        },
    )
    .await;
    assert_eq!(deny_agy.error_code(), Some(CapErrorCode::Denied));

    let deny_tmux = handle_cap_request(
        &h.app,
        h.parent_id,
        CapRequest::Spawn {
            profile: tmux_id.0.to_string(),
            name: None,
            cwd: None,
            prompt: None,
            wait: Some(false),
        },
    )
    .await;
    assert_eq!(deny_tmux.error_code(), Some(CapErrorCode::Denied));
    Ok(())
}

#[tokio::test]
async fn workspace_containment_denies_parent_escape_and_outside_cwd(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp_probe = build_harness("ws-probe", Vec::new())?;
    let gcli_name = "gcli-acp".to_owned();
    drop(tmp_probe);

    let h = build_harness("ws-contain", Vec::new())?;
    let gcli_id = h.gcli_profile_id;
    let parent_id = h.parent_id;
    h.app
        .mutate_and_save_async(move |staged| {
            staged.set_session_allowed_spawn_profiles(parent_id, vec![gcli_id])
        })
        .await
        .map_err(|e| format!("{e:?}"))?;

    let escape_resp = handle_cap_request(
        &h.app,
        h.parent_id,
        CapRequest::Spawn {
            profile: gcli_name.clone(),
            name: None,
            cwd: Some("../outside".to_owned()),
            prompt: None,
            wait: Some(false),
        },
    )
    .await;
    assert_eq!(escape_resp.error_code(), Some(CapErrorCode::Denied));

    let outside_abs = h.tmp.path().join("outside").to_string_lossy().into_owned();
    let outside_resp = handle_cap_request(
        &h.app,
        h.parent_id,
        CapRequest::Spawn {
            profile: gcli_name,
            name: None,
            cwd: Some(outside_abs),
            prompt: None,
            wait: Some(false),
        },
    )
    .await;
    assert_eq!(outside_resp.error_code(), Some(CapErrorCode::Denied));
    Ok(())
}

#[tokio::test]
async fn async_spawn_status_send_read_stop_lifecycle() -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("lifecycle", Vec::new())?;
    let gcli_id = h.gcli_profile_id;
    let parent_id = h.parent_id;
    h.app
        .mutate_and_save_async(move |staged| {
            staged.set_session_allowed_spawn_profiles(parent_id, vec![gcli_id])
        })
        .await
        .map_err(|e| format!("{e:?}"))?;

    let spawn_resp = handle_cap_request(
        &h.app,
        h.parent_id,
        CapRequest::Spawn {
            profile: gcli_id.0.to_string(),
            name: Some("worker-1".to_owned()),
            cwd: None,
            prompt: None,
            wait: Some(false),
        },
    )
    .await;
    let spawn_data = response_data(&spawn_resp)?;
    assert_eq!(
        spawn_data.get("state").and_then(Value::as_str),
        Some("starting")
    );
    let handle = spawn_data
        .get("handle")
        .and_then(Value::as_str)
        .ok_or("missing handle")?
        .to_owned();
    let child_id_str = spawn_data
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or("missing session_id")?
        .to_owned();
    let child_id = SessionId(Uuid::parse_str(&child_id_str)?);

    let ready_data = wait_for_child_state(&h.app, h.parent_id, &handle, "ready").await?;
    assert_eq!(
        ready_data.get("name").and_then(Value::as_str),
        Some("worker-1")
    );

    let send_resp = handle_cap_request(
        &h.app,
        h.parent_id,
        CapRequest::Send {
            handle: handle.clone(),
            prompt: "hello child".to_owned(),
        },
    )
    .await;
    let send_data = response_data(&send_resp)?;
    assert_eq!(
        send_data.get("accepted").and_then(Value::as_bool),
        Some(true)
    );

    let read_deadline = Instant::now()
        .checked_add(Duration::from_secs(5))
        .ok_or("deadline overflow")?;
    let events = loop {
        let read_resp = handle_cap_request(
            &h.app,
            h.parent_id,
            CapRequest::Read {
                handle: handle.clone(),
                tail: Some(10),
                after_seq: Some(0),
            },
        )
        .await;
        let read_data = response_data(&read_resp)?;
        let evs = read_data
            .get("events")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if !evs.is_empty() || Instant::now() >= read_deadline {
            break evs;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(!events.is_empty());

    let first_seq = events
        .first()
        .and_then(|e| e.get("seq"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let after_resp = handle_cap_request(
        &h.app,
        h.parent_id,
        CapRequest::Read {
            handle: handle.clone(),
            tail: Some(5),
            after_seq: Some(first_seq),
        },
    )
    .await;
    let after_events = response_data(&after_resp)?
        .get("events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(after_events
        .iter()
        .all(|e| e.get("seq").and_then(Value::as_u64).unwrap_or(0) > first_seq));

    let stop_resp = handle_cap_request(
        &h.app,
        h.parent_id,
        CapRequest::Stop {
            handle: handle.clone(),
        },
    )
    .await;
    assert_eq!(
        response_data(&stop_resp)?
            .get("state")
            .and_then(Value::as_str),
        Some("exited")
    );
    let final_state = h
        .app
        .read_state_async(move |guard| {
            guard
                .sessions()
                .iter()
                .find(|s| s.id == child_id)
                .and_then(|s| s.spawn_state)
        })
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(final_state, Some(SpawnState::Exited));
    Ok(())
}

#[tokio::test]
async fn depth_cap_and_per_parent_count_cap_enforced() -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("caps", Vec::new())?;
    let gcli_id = h.gcli_profile_id;
    let parent_id = h.parent_id;
    h.app
        .mutate_and_save_async(move |staged| {
            staged.set_session_allowed_spawn_profiles(parent_id, vec![gcli_id])
        })
        .await
        .map_err(|e| format!("{e:?}"))?;

    let mut handles = Vec::new();
    let mut first_child_id = None;
    for idx in 0..MAX_CHILDREN_PER_PARENT {
        let resp = handle_cap_request(
            &h.app,
            h.parent_id,
            CapRequest::Spawn {
                profile: gcli_id.0.to_string(),
                name: Some(format!("cap-{idx}")),
                cwd: None,
                prompt: None,
                wait: Some(true),
            },
        )
        .await;
        let data = response_data(&resp)?;
        let h_str = data
            .get("handle")
            .and_then(Value::as_str)
            .ok_or("missing handle")?
            .to_owned();
        if first_child_id.is_none() {
            let cid = data
                .get("session_id")
                .and_then(Value::as_str)
                .ok_or("missing session_id")?;
            first_child_id = Some(SessionId(Uuid::parse_str(cid)?));
        }
        handles.push(h_str);
    }

    let child_id = first_child_id.ok_or("first child missing")?;
    let child_sock = h
        .app
        .cap
        .socket_path(child_id)
        .ok_or("child socket path missing")?;
    assert!(!child_sock.exists());

    let nested_resp = handle_cap_request(
        &h.app,
        child_id,
        CapRequest::Spawn {
            profile: gcli_id.0.to_string(),
            name: Some("grandchild".to_owned()),
            cwd: None,
            prompt: None,
            wait: Some(false),
        },
    )
    .await;
    assert_eq!(nested_resp.error_code(), Some(CapErrorCode::Denied));

    let overflow_resp = handle_cap_request(
        &h.app,
        h.parent_id,
        CapRequest::Spawn {
            profile: gcli_id.0.to_string(),
            name: Some("overflow".to_owned()),
            cwd: None,
            prompt: None,
            wait: Some(false),
        },
    )
    .await;
    assert_eq!(overflow_resp.error_code(), Some(CapErrorCode::Busy));

    for handle in handles {
        let _ = handle_cap_request(&h.app, h.parent_id, CapRequest::Stop { handle }).await;
    }
    Ok(())
}

#[tokio::test]
async fn parent_suspend_delete_cascade_and_fork_clears_lineage(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("parent-lifecycle", Vec::new())?;
    let gcli_id = h.gcli_profile_id;
    let parent_id = h.parent_id;
    let script_path = h.tmp.path().join("mock_acp_cap.sh");
    let ws_root = h.workspace_root.clone();
    h.app
        .mutate_and_save_async(move |staged| {
            staged.set_session_allowed_spawn_profiles(parent_id, vec![gcli_id])
        })
        .await
        .map_err(|e| format!("{e:?}"))?;

    let spawn_resp = handle_cap_request(
        &h.app,
        h.parent_id,
        CapRequest::Spawn {
            profile: gcli_id.0.to_string(),
            name: Some("child-for-fork".to_owned()),
            cwd: None,
            prompt: None,
            wait: Some(true),
        },
    )
    .await;
    let child_id = SessionId(Uuid::parse_str(
        response_data(&spawn_resp)?
            .get("session_id")
            .and_then(Value::as_str)
            .ok_or("missing child session_id")?,
    )?);

    let fork_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/fork", child_id.0))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(json!({ "mode": "parallel" }).to_string()))?;
    let fork_resp = h.router.clone().oneshot(fork_req).await?;
    assert_eq!(fork_resp.status(), StatusCode::CREATED);
    let fork_bytes = axum::body::to_bytes(fork_resp.into_body(), 1024 * 64).await?;
    let fork_json: Value = serde_json::from_slice(&fork_bytes)?;
    let forked_id = SessionId(Uuid::parse_str(
        fork_json
            .get("session_id")
            .and_then(Value::as_str)
            .ok_or("missing forked session_id")?,
    )?);

    let forked_lineage = h
        .app
        .read_state_async(move |guard| {
            guard
                .sessions()
                .iter()
                .find(|s| s.id == forked_id)
                .map(|s| {
                    (
                        s.parent_session_id,
                        s.spawn_depth,
                        s.cap_handle.clone(),
                        s.spawn_state,
                    )
                })
        })
        .await
        .map_err(|e| format!("{e:?}"))?
        .ok_or("forked session not found")?;
    assert_eq!(forked_lineage, (None, 0, None, None));

    let suspend_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/suspend", h.parent_id.0))
        .extension(IngressChannel::Loopback)
        .body(Body::empty())?;
    let suspend_resp = h.router.clone().oneshot(suspend_req).await?;
    assert_eq!(suspend_resp.status(), StatusCode::NO_CONTENT);

    let child_after_suspend = h
        .app
        .read_state_async(move |guard| {
            guard
                .sessions()
                .iter()
                .find(|s| s.id == child_id)
                .and_then(|s| s.spawn_state)
        })
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(child_after_suspend, Some(SpawnState::Exited));

    let second_parent_id = SessionId::new();
    let ws_id = h
        .app
        .read_state_async(|guard| guard.workspaces().first().map(|w| w.id()))
        .await
        .map_err(|e| format!("{e:?}"))?
        .ok_or("workspace missing")?;
    let script_cmd = script_path.to_string_lossy().into_owned();
    let ws_dir = ws_root.to_string_lossy().into_owned();
    h.app
        .mutate_and_save_async(move |staged| -> Result<(), cockpit_core::DomainError> {
            staged.register_acp_session(
                second_parent_id,
                ws_id,
                "parent-for-delete",
                AcpProfileConfig {
                    command: script_cmd,
                    args: Vec::new(),
                    default_model: None,
                    default_mode: None,
                    default_thought_level: None,
                },
            )?;
            staged.set_session_launch_metadata(
                second_parent_id,
                Vec::new(),
                Some(ws_dir),
                HashMap::new(),
                None,
            )?;
            staged.set_session_allowed_spawn_profiles(second_parent_id, vec![gcli_id])?;
            Ok(())
        })
        .await
        .map_err(|e| format!("{e:?}"))?;

    let second_spawn = handle_cap_request(
        &h.app,
        second_parent_id,
        CapRequest::Spawn {
            profile: gcli_id.0.to_string(),
            name: Some("child-for-delete".to_owned()),
            cwd: None,
            prompt: None,
            wait: Some(true),
        },
    )
    .await;
    let second_child_id = SessionId(Uuid::parse_str(
        response_data(&second_spawn)?
            .get("session_id")
            .and_then(Value::as_str)
            .ok_or("missing second child session_id")?,
    )?);

    let delete_req = Request::builder()
        .method("DELETE")
        .uri(format!("/api/v1/sessions/{}", second_parent_id.0))
        .extension(IngressChannel::Loopback)
        .body(Body::empty())?;
    let delete_resp = h.router.clone().oneshot(delete_req).await?;
    assert!(delete_resp.status().is_success());

    let child_exists = h
        .app
        .read_state_async(move |guard| guard.sessions().iter().any(|s| s.id == second_child_id))
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert!(!child_exists);

    let _ = h.app.acp.terminate_session(forked_id).await;
    Ok(())
}

#[tokio::test]
async fn redeploy_survival_rebinds_and_client_retries_brief_absence(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("redeploy", Vec::new())?;
    let gcli_id = h.gcli_profile_id;
    let parent_id = h.parent_id;
    h.app
        .mutate_and_save_async(move |staged| {
            staged.set_session_allowed_spawn_profiles(parent_id, vec![gcli_id])
        })
        .await
        .map_err(|e| format!("{e:?}"))?;

    let sock_path = h
        .app
        .cap
        .socket_path(h.parent_id)
        .ok_or("cap socket path missing")?;
    assert!(!sock_path.exists());

    let app_for_rebind = Arc::clone(&h.app);
    let sock_for_client = sock_path.clone();
    let rebind_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        app_for_rebind
            .cap
            .rebind_surviving_sessions(&app_for_rebind)
            .await;
    });

    let client_resp = tokio::task::spawn_blocking(move || {
        send_cap_request_blocking(
            &sock_for_client,
            &CapRequest::Status {
                handle: "missing-handle".to_owned(),
            },
        )
    })
    .await??;
    rebind_task.await?;

    assert!(sock_path.exists());
    assert_eq!(client_resp.error_code(), Some(CapErrorCode::NotFound));
    h.app.cap.unbind_sessions(&[h.parent_id]);
    Ok(())
}

async fn send_cap_over_socket(
    sock_path: PathBuf,
    req: CapRequest,
) -> Result<CapResponse, Box<dyn std::error::Error>> {
    let resp =
        tokio::task::spawn_blocking(move || send_cap_request_blocking(&sock_path, &req)).await??;
    Ok(resp)
}

#[tokio::test]
async fn unix_socket_end_to_end_spawn_send_status_read_stop(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("sock-e2e", Vec::new())?;
    let gcli_id = h.gcli_profile_id;
    let parent_id = h.parent_id;
    h.app
        .mutate_and_save_async(move |staged| {
            staged.set_session_allowed_spawn_profiles(parent_id, vec![gcli_id])
        })
        .await
        .map_err(|e| format!("{e:?}"))?;

    h.app.cap.rebind_surviving_sessions(&h.app).await;
    let sock_path = h
        .app
        .cap
        .socket_path(h.parent_id)
        .ok_or("cap socket path missing")?;
    assert!(sock_path.exists());

    let spawn_resp = send_cap_over_socket(
        sock_path.clone(),
        CapRequest::Spawn {
            profile: gcli_id.0.to_string(),
            name: Some("sock-worker".to_owned()),
            cwd: None,
            prompt: None,
            wait: Some(true),
        },
    )
    .await?;
    let handle = response_data(&spawn_resp)?
        .get("handle")
        .and_then(Value::as_str)
        .ok_or("missing handle")?
        .to_owned();

    let status_resp = send_cap_over_socket(
        sock_path.clone(),
        CapRequest::Status {
            handle: handle.clone(),
        },
    )
    .await?;
    assert_eq!(
        response_data(&status_resp)?
            .get("state")
            .and_then(Value::as_str),
        Some("ready")
    );

    let send_resp = send_cap_over_socket(
        sock_path.clone(),
        CapRequest::Send {
            handle: handle.clone(),
            prompt: "ping over socket".to_owned(),
        },
    )
    .await?;
    assert_eq!(
        response_data(&send_resp)?
            .get("accepted")
            .and_then(Value::as_bool),
        Some(true)
    );

    let read_deadline = Instant::now()
        .checked_add(Duration::from_secs(5))
        .ok_or("deadline overflow")?;
    let events = loop {
        let read_resp = send_cap_over_socket(
            sock_path.clone(),
            CapRequest::Read {
                handle: handle.clone(),
                tail: Some(10),
                after_seq: Some(0),
            },
        )
        .await?;
        let evs = response_data(&read_resp)?
            .get("events")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if !evs.is_empty() || Instant::now() >= read_deadline {
            break evs;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(!events.is_empty());

    let stop_resp = send_cap_over_socket(
        sock_path,
        CapRequest::Stop {
            handle: handle.clone(),
        },
    )
    .await?;
    assert_eq!(
        response_data(&stop_resp)?
            .get("state")
            .and_then(Value::as_str),
        Some("exited")
    );
    h.app.cap.unbind_sessions(&[h.parent_id]);
    Ok(())
}

#[tokio::test]
async fn exited_children_are_pruned_beyond_limit() -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("prune-exited", Vec::new())?;
    let gcli_id = h.gcli_profile_id;
    let parent_id = h.parent_id;
    h.app
        .mutate_and_save_async(move |staged| {
            staged.set_session_allowed_spawn_profiles(parent_id, vec![gcli_id])
        })
        .await
        .map_err(|e| format!("{e:?}"))?;

    let total = MAX_EXITED_CHILDREN_PER_PARENT.saturating_add(3);
    for idx in 0..total {
        let spawn_resp = handle_cap_request(
            &h.app,
            h.parent_id,
            CapRequest::Spawn {
                profile: gcli_id.0.to_string(),
                name: Some(format!("exited-{idx}")),
                cwd: None,
                prompt: None,
                wait: Some(true),
            },
        )
        .await;
        let handle = response_data(&spawn_resp)?
            .get("handle")
            .and_then(Value::as_str)
            .ok_or("missing handle")?
            .to_owned();
        let stop_resp = handle_cap_request(&h.app, h.parent_id, CapRequest::Stop { handle }).await;
        assert_eq!(
            response_data(&stop_resp)?
                .get("state")
                .and_then(Value::as_str),
            Some("exited")
        );
    }

    let exited_count = h
        .app
        .read_state_async(move |guard| {
            guard
                .sessions()
                .iter()
                .filter(|s| {
                    s.parent_session_id == Some(parent_id)
                        && s.spawn_state == Some(SpawnState::Exited)
                })
                .count()
        })
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert!(
        exited_count <= MAX_EXITED_CHILDREN_PER_PARENT,
        "expected <= {MAX_EXITED_CHILDREN_PER_PARENT} exited children, got {exited_count}"
    );
    Ok(())
}

#[tokio::test]
async fn dynamic_runtime_settings_toggles_cap_socket_and_enforces_depth_limit(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("dyn-settings", Vec::new())?;
    let ws_id = h
        .app
        .read_state_async(|g| g.workspaces().first().map(Workspace::id))
        .await
        .map_err(|e| format!("{e:?}"))?
        .ok_or("missing workspace")?;
    let script_path = h.tmp.path().join("mock_acp_cap.sh");
    let create_req = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "workspace_id": ws_id.0,
                "kind": "acp",
                "name": "dyn-parent",
                "acp": {
                    "command": script_path.to_string_lossy(),
                    "args": []
                },
                "allowed_spawn_profiles": []
            })
            .to_string(),
        ))?;
    let create_resp = h.router.clone().oneshot(create_req).await?;
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let create_body = axum::body::to_bytes(create_resp.into_body(), 1024 * 1024).await?;
    let create_json: Value = serde_json::from_slice(&create_body)?;
    let parent_id = SessionId(Uuid::parse_str(
        create_json
            .get("session_id")
            .and_then(Value::as_str)
            .ok_or("missing session_id")?,
    )?);

    let sock_path = h.app.cap.socket_path(parent_id).ok_or("missing cap sock")?;
    assert!(!h.app.cap.is_bound(parent_id));
    assert!(!sock_path.exists());

    let enable_req = Request::builder()
        .method("PATCH")
        .uri(format!("/api/v1/sessions/{}/settings", parent_id.0))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "allowed_spawn_profiles": [h.gcli_profile_id.0, h.gcli_profile_id.0]
            })
            .to_string(),
        ))?;
    let enable_resp = h.router.clone().oneshot(enable_req).await?;
    assert_eq!(enable_resp.status(), StatusCode::NO_CONTENT);
    assert!(h.app.cap.is_bound(parent_id));
    assert!(sock_path.exists());

    let sock_for_spawn = sock_path.clone();
    let gcli_str = h.gcli_profile_id.0.to_string();
    let spawn_resp = tokio::task::spawn_blocking(move || {
        send_cap_request_blocking(
            &sock_for_spawn,
            &CapRequest::Spawn {
                profile: gcli_str,
                name: Some("dyn-child".to_owned()),
                cwd: None,
                prompt: None,
                wait: Some(true),
            },
        )
    })
    .await??;
    let child_session_id = response_data(&spawn_resp)?
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or("missing child session_id")?
        .to_owned();

    let child_deny_req = Request::builder()
        .method("PATCH")
        .uri(format!("/api/v1/sessions/{child_session_id}/settings"))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "allowed_spawn_profiles": [h.gcli_profile_id.0]
            })
            .to_string(),
        ))?;
    let child_deny_resp = h.router.clone().oneshot(child_deny_req).await?;
    assert_eq!(child_deny_resp.status(), StatusCode::BAD_REQUEST);

    let disable_req = Request::builder()
        .method("PATCH")
        .uri(format!("/api/v1/sessions/{}/settings", parent_id.0))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "allowed_spawn_profiles": []
            })
            .to_string(),
        ))?;
    let disable_resp = h.router.clone().oneshot(disable_req).await?;
    assert_eq!(disable_resp.status(), StatusCode::NO_CONTENT);
    assert!(!h.app.cap.is_bound(parent_id));
    assert!(!sock_path.exists());
    Ok(())
}
