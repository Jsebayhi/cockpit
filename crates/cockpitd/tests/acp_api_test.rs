use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use cockpit_acp::actor::AcpSpawnArgs;
use cockpit_acp::{transcript_path, AcpHandle, TranscriptEntry, TranscriptStore};
use cockpit_core::{
    AcpProfileConfig, AgentBehavior, ArchivedFrom, ArchivedSession, CockpitState, ImagePasteMode,
    NavigationContextId, RecoverableSession, SessionId, SessionKind, ViewportGeometry, Workspace,
};
use cockpit_session::{
    AtomicStateStore, LiveSessionInfo, SessionLaunchConfig, SessionRuntime, SessionRuntimeError,
};
use cockpitd::build_router;
use cockpitd::lan::{sign_lan_session_cookie, LanAuthCredentials};
use cockpitd::state::{AppState, AuthConfig, IngressChannel};
use futures_util::StreamExt;
use serde_json::json;
use tokio::process::Command;
use tower::ServiceExt;
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let path = std::env::temp_dir().join(format!("cockpitd-acp-{label}-{}", Uuid::new_v4()));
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

struct TestHarness {
    _tmp: TempDir,
    app: Arc<AppState>,
    router: Router,
    session_id: SessionId,
    workspace_root: PathBuf,
}

fn build_harness(label: &str, auth: AuthConfig) -> Result<TestHarness, Box<dyn std::error::Error>> {
    let tmp = TempDir::new(label)?;
    let ws_root = tmp.path().join("ws");
    fs::create_dir_all(&ws_root)?;
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&state_dir)?;
    let state_path = state_dir.join("state.json");
    let store = AtomicStateStore::new(state_path);
    let mut state = CockpitState::new();
    let ws = Workspace::new("acp-test", ws_root.to_string_lossy().as_ref())?;
    let ws_id = ws.id();
    state.add_workspace(ws)?;
    let session_id = SessionId::new();
    state.register_acp_session(session_id, ws_id, "acp-agent", AcpProfileConfig::default())?;
    store.save(&state)?;
    let app = Arc::new(
        AppState::new(state, Box::new(NoopRuntime), store, auth)
            .with_transcripts_dir(tmp.path().join("acp-transcripts")),
    );
    let router = build_router(Arc::clone(&app));
    Ok(TestHarness {
        _tmp: tmp,
        app,
        router,
        session_id,
        workspace_root: ws_root,
    })
}

async fn spawn_mock_handle(
    app: &Arc<AppState>,
    session_id: SessionId,
    dir: &Path,
) -> Result<AcpHandle, Box<dyn std::error::Error>> {
    let script_path = dir.join("mock_acp.sh");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id"
      ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"remote-1","models":{"currentModelId":"m1","availableModels":[{"modelId":"m1","name":"Model One"}]},"modes":{"currentModeId":"ask","availableModes":[{"id":"ask","name":"Ask"}]}}}\n' "$id"
      ;;
    *'"method":"session/prompt"'*)
      printf '{"jsonrpc":"2.0","id":900,"method":"session/request_permission","params":{"toolCall":{"title":"Run ls"},"options":[{"optionId":"allow_once","name":"Allow"},{"optionId":"deny","name":"Deny"}]}}\n'
      ;;
    *'"id":900'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "999"
      ;;
  esac
done
"#;
    fs::write(&script_path, script)?;
    let mut perms = fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    fs::set_permissions(&script_path, perms)?;

    let mut cmd = Command::new(&script_path);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let args = AcpSpawnArgs {
        session_id,
        command: "agy".to_owned(),
        cwd: dir.to_path_buf(),
        env: HashMap::new(),
        args: vec!["acp".to_owned()],
        transcripts_dir: app.transcripts_dir.clone(),
        resume_acp_session_id: None,
        fork_acp_session_id: None,
        default_model: None,
        default_mode: None,
        default_thought_level: None,
        auto_approve_tools: Vec::new(),
        notify_cb: None,
        on_exit: None,
    };

    let (handle, _warnings) = AcpHandle::spawn_with_command(args, cmd).await?;
    app.acp.register_handle(handle.clone()).await;
    Ok(handle)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[tokio::test]
async fn home_lan_rejects_unauthenticated_acp_snapshot_and_events(
) -> Result<(), Box<dyn std::error::Error>> {
    let auth = AuthConfig {
        lan_auth: Some(LanAuthCredentials {
            password_hash: "unused".to_owned(),
            session_secret: "test-secret-0123456789".to_owned(),
        }),
        ..AuthConfig::default()
    };
    let h = build_harness("lan-unauth", auth)?;

    let snap_req = Request::builder()
        .uri(format!("/api/v1/sessions/{}/acp/snapshot", h.session_id.0))
        .extension(IngressChannel::HomeLan)
        .body(Body::empty())?;
    let snap_resp = h.router.clone().oneshot(snap_req).await?;
    assert_eq!(snap_resp.status(), StatusCode::UNAUTHORIZED);

    let sse_req = Request::builder()
        .uri(format!("/api/v1/sessions/{}/acp/events", h.session_id.0))
        .extension(IngressChannel::HomeLan)
        .body(Body::empty())?;
    let sse_resp = h.router.clone().oneshot(sse_req).await?;
    assert_eq!(sse_resp.status(), StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
async fn remote_proxy_enforces_tailscale_user_on_acp_snapshot(
) -> Result<(), Box<dyn std::error::Error>> {
    let auth = AuthConfig {
        remote_allowed_user: Some("alice@example.com".to_owned()),
        ..AuthConfig::default()
    };
    let h = build_harness("remote-proxy", auth)?;
    let handle = spawn_mock_handle(&h.app, h.session_id, &h.workspace_root).await?;

    let missing_req = Request::builder()
        .uri(format!("/api/v1/sessions/{}/acp/snapshot", h.session_id.0))
        .extension(IngressChannel::RemoteProxy)
        .body(Body::empty())?;
    let missing_resp = h.router.clone().oneshot(missing_req).await?;
    assert_eq!(missing_resp.status(), StatusCode::FORBIDDEN);

    let wrong_req = Request::builder()
        .uri(format!("/api/v1/sessions/{}/acp/snapshot", h.session_id.0))
        .header("Tailscale-User-Login", "bob@example.com")
        .extension(IngressChannel::RemoteProxy)
        .body(Body::empty())?;
    let wrong_resp = h.router.clone().oneshot(wrong_req).await?;
    assert_eq!(wrong_resp.status(), StatusCode::FORBIDDEN);

    let ok_req = Request::builder()
        .uri(format!("/api/v1/sessions/{}/acp/snapshot", h.session_id.0))
        .header("Tailscale-User-Login", "alice@example.com")
        .extension(IngressChannel::RemoteProxy)
        .body(Body::empty())?;
    let ok_resp = h.router.clone().oneshot(ok_req).await?;
    assert_eq!(ok_resp.status(), StatusCode::OK);

    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn lan_epoch_bump_closes_active_acp_sse_stream() -> Result<(), Box<dyn std::error::Error>> {
    let secret = "revoke-test-secret-0123456789";
    let auth = AuthConfig {
        lan_auth: Some(LanAuthCredentials {
            password_hash: "unused".to_owned(),
            session_secret: secret.to_owned(),
        }),
        ..AuthConfig::default()
    };
    let h = build_harness("lan-revoke", auth)?;
    let handle = spawn_mock_handle(&h.app, h.session_id, &h.workspace_root).await?;
    let cookie = sign_lan_session_cookie(secret, now_unix().saturating_add(3600));

    let req = Request::builder()
        .uri(format!("/api/v1/sessions/{}/acp/events", h.session_id.0))
        .header(header::COOKIE, format!("__Host-cockpit_lan={cookie}"))
        .extension(IngressChannel::HomeLan)
        .body(Body::empty())?;
    let resp = h.router.clone().oneshot(req).await?;
    assert_eq!(resp.status(), StatusCode::OK);

    let mut body_stream = resp.into_body().into_data_stream();
    h.app.revoke_lan_sessions();

    let next_chunk = tokio::time::timeout(Duration::from_secs(2), body_stream.next()).await;
    assert!(
        matches!(next_chunk, Ok(None)),
        "expected SSE stream to close after revoke_lan_sessions, got {next_chunk:?}"
    );

    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn permission_endpoint_validates_option_and_conflict(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("perm-api", AuthConfig::default())?;
    let handle = spawn_mock_handle(&h.app, h.session_id, &h.workspace_root).await?;

    let prompt_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/acp/prompt", h.session_id.0))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(json!({ "text": "hello" }).to_string()))?;
    let prompt_resp = h.router.clone().oneshot(prompt_req).await?;
    assert_eq!(prompt_resp.status(), StatusCode::ACCEPTED);

    let mut perm_id = None;
    for _ in 0..40 {
        let snap = handle.snapshot().await;
        if let Some(p) = snap.pending_permissions.first() {
            perm_id = Some(p.id);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let pid = perm_id.ok_or("expected pending permission")?;

    let bad_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/acp/permissions/{}",
            h.session_id.0, pid
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({ "outcome": "selected", "option_id": "invalid_opt" }).to_string(),
        ))?;
    let bad_resp = h.router.clone().oneshot(bad_req).await?;
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

    let ok_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/acp/permissions/{}",
            h.session_id.0, pid
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({ "outcome": "selected", "option_id": "allow_once" }).to_string(),
        ))?;
    let ok_resp = h.router.clone().oneshot(ok_req).await?;
    assert_eq!(ok_resp.status(), StatusCode::NO_CONTENT);

    let dup_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/acp/permissions/{}",
            h.session_id.0, pid
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(json!({ "outcome": "cancelled" }).to_string()))?;
    let dup_resp = h.router.clone().oneshot(dup_req).await?;
    assert_eq!(dup_resp.status(), StatusCode::CONFLICT);

    let unknown_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/acp/permissions/{}",
            h.session_id.0,
            Uuid::new_v4()
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(json!({ "outcome": "cancelled" }).to_string()))?;
    let unknown_resp = h.router.clone().oneshot(unknown_req).await?;
    assert_eq!(unknown_resp.status(), StatusCode::CONFLICT);

    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn archived_acp_transcript_reads_and_deletes_with_archive(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("archive-transcript", AuthConfig::default())?;
    let archived_id = SessionId::new();
    let ws_id = h
        .app
        .read_state_async(|g| g.workspaces().first().map(|w| w.id()))
        .await
        .map_err(|_| "state lock poisoned")?
        .ok_or("expected workspace")?;

    let mut store = TranscriptStore::open(&h.app.transcripts_dir, archived_id)?;
    store.append(TranscriptEntry {
        seq: 1,
        ts_ms: 100,
        kind: "user_prompt".to_owned(),
        payload: json!({ "text": "hello archive" }),
    })?;
    store.flush()?;
    drop(store);

    let file_path = transcript_path(&h.app.transcripts_dir, archived_id);
    assert!(file_path.exists());

    let entry = ArchivedSession {
        session: RecoverableSession {
            id: archived_id,
            workspace_id: ws_id,
            navigation_context_id: NavigationContextId::new(),
            name: "old-acp".to_owned(),
            label: None,
            kind: SessionKind::Acp,
            acp: Some(AcpProfileConfig::default()),
            command: "agy".to_owned(),
            argv: Vec::new(),
            mouse_mode: true,
            supports_image_paste: false,
            image_paste_mode: ImagePasteMode::Auto,
            agent: AgentBehavior::default(),
            working_dir: None,
            env: HashMap::new(),
            resume_id: Some("remote-arch-1".to_owned()),
            notify_on: Vec::new(),
            allowed_spawn_profiles: Vec::new(),
            auto_approve_tools: Vec::new(),
            permission_role_ids: Vec::new(),
            profile_id: None,
            parent_session_id: None,
            spawn_depth: 0,
            spawn_state: None,
            cap_handle: None,
            spawn_ttl_secs: None,
        },
        workspace_name: "acp-test".to_owned(),
        navigation_context_name: None,
        archived_at: now_unix(),
        archived_from: ArchivedFrom::Suspended,
    };
    h.app
        .archives
        .lock()
        .map_err(|_| "archive lock poisoned")?
        .add(entry)?;

    let read_req = Request::builder()
        .uri(format!("/api/v1/sessions/{}/acp/transcript", archived_id.0))
        .extension(IngressChannel::Loopback)
        .body(Body::empty())?;
    let read_resp = h.router.clone().oneshot(read_req).await?;
    assert_eq!(read_resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(read_resp.into_body(), 1024 * 64).await?;
    let page: serde_json::Value = serde_json::from_slice(&bytes)?;
    let entries = page
        .get("entries")
        .and_then(serde_json::Value::as_array)
        .ok_or("expected entries array")?;
    assert_eq!(entries.len(), 1);

    let del_req = Request::builder()
        .method("DELETE")
        .uri(format!("/api/v1/archives/{}", archived_id.0))
        .extension(IngressChannel::Loopback)
        .body(Body::empty())?;
    let del_resp = h.router.clone().oneshot(del_req).await?;
    assert!(
        del_resp.status() == StatusCode::NO_CONTENT || del_resp.status() == StatusCode::OK,
        "unexpected delete status: {}",
        del_resp.status()
    );
    assert!(!file_path.exists());
    Ok(())
}

#[tokio::test]
async fn create_session_rejects_denied_env_and_nul_acp_args(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("session-validation", AuthConfig::default())?;
    let ws_id = h
        .app
        .read_state_async(|g| g.workspaces().first().map(|w| w.id()))
        .await
        .map_err(|_| "state lock poisoned")?
        .ok_or("expected workspace")?;

    let bad_env_body = json!({
        "workspace_id": ws_id.0,
        "name": "bad-env",
        "kind": "acp",
        "acp": { "provider": "agy" },
        "env": { "LD_PRELOAD": "/tmp/evil.so" }
    });
    let bad_env_req = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(bad_env_body.to_string()))?;
    let bad_env_resp = h.router.clone().oneshot(bad_env_req).await?;
    assert_eq!(bad_env_resp.status(), StatusCode::BAD_REQUEST);

    let bad_args_body = json!({
        "workspace_id": ws_id.0,
        "name": "bad-args",
        "kind": "acp",
        "acp": { "provider": "agy", "args": ["--bad\u{0000}arg"] }
    });
    let bad_args_req = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(bad_args_body.to_string()))?;
    let bad_args_resp = h.router.clone().oneshot(bad_args_req).await?;
    assert_eq!(bad_args_resp.status(), StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn create_profile_rejects_invalid_env_and_nul_acp_args(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("profile-validation", AuthConfig::default())?;

    let bad_env_body = json!({
        "name": "bad-env-profile",
        "kind": "acp",
        "acp": { "provider": "agy" },
        "env": { "PATH": "/tmp/evil" }
    });
    let bad_env_req = Request::builder()
        .method("POST")
        .uri("/api/v1/profiles")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(bad_env_body.to_string()))?;
    let bad_env_resp = h.router.clone().oneshot(bad_env_req).await?;
    assert_eq!(bad_env_resp.status(), StatusCode::BAD_REQUEST);

    let bad_args_body = json!({
        "name": "bad-args-profile",
        "kind": "acp",
        "acp": { "provider": "agy", "args": ["--bad\u{0000}arg"] }
    });
    let bad_args_req = Request::builder()
        .method("POST")
        .uri("/api/v1/profiles")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(bad_args_body.to_string()))?;
    let bad_args_resp = h.router.clone().oneshot(bad_args_req).await?;
    assert_eq!(bad_args_resp.status(), StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn delete_unknown_session_returns_404_and_preserves_transcript(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("delete-404-keeps-transcript", AuthConfig::default())?;
    let unknown_id = SessionId::new();
    let mut store = TranscriptStore::open(&h.app.transcripts_dir, unknown_id)?;
    store.append(TranscriptEntry {
        seq: 1,
        ts_ms: 100,
        kind: "user_prompt".to_owned(),
        payload: json!({ "text": "do not delete" }),
    })?;
    store.flush()?;
    drop(store);

    let file_path = transcript_path(&h.app.transcripts_dir, unknown_id);
    assert!(file_path.exists());

    let req = Request::builder()
        .method("DELETE")
        .uri(format!("/api/v1/sessions/{}", unknown_id.0))
        .extension(IngressChannel::Loopback)
        .body(Body::empty())?;
    let resp = h.router.clone().oneshot(req).await?;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert!(file_path.exists());
    Ok(())
}

#[tokio::test]
async fn concurrent_prompt_returns_conflict() -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("prompt-busy", AuthConfig::default())?;
    let handle = spawn_mock_handle(&h.app, h.session_id, &h.workspace_root).await?;

    let first_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/acp/prompt", h.session_id.0))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(json!({ "text": "first prompt" }).to_string()))?;
    let first_resp = h.router.clone().oneshot(first_req).await?;
    assert_eq!(first_resp.status(), StatusCode::ACCEPTED);

    let second_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/acp/prompt", h.session_id.0))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(json!({ "text": "second prompt" }).to_string()))?;
    let second_resp = h.router.clone().oneshot(second_req).await?;
    assert_eq!(second_resp.status(), StatusCode::CONFLICT);

    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn sse_emits_resync_required_when_after_seq_is_behind_ring(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("sse-resync", AuthConfig::default())?;
    let script_path = h.workspace_root.join("mock_burst_acp.sh");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id"
      ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"remote-burst"}}\n' "$id"
      ;;
    *'"method":"session/prompt"'*)
      i=0
      while [ "$i" -lt 550 ]; do
        printf '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"x"}}}}\n'
        i=$((i + 1))
      done
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id"
      ;;
  esac
done
"#;
    fs::write(&script_path, script)?;
    let mut perms = fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    fs::set_permissions(&script_path, perms)?;

    let mut cmd = Command::new(&script_path);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let args = AcpSpawnArgs {
        session_id: h.session_id,
        command: "agy".to_owned(),
        cwd: h.workspace_root.clone(),
        env: HashMap::new(),
        args: vec!["acp".to_owned()],
        transcripts_dir: h.app.transcripts_dir.clone(),
        resume_acp_session_id: None,
        fork_acp_session_id: None,
        default_model: None,
        default_mode: None,
        default_thought_level: None,
        auto_approve_tools: Vec::new(),
        notify_cb: None,
        on_exit: None,
    };
    let (handle, _warnings) = AcpHandle::spawn_with_command(args, cmd).await?;
    h.app.acp.register_handle(handle.clone()).await;

    handle.send_prompt("burst").await?;
    let mut last_seq = 0;
    for _ in 0..50 {
        last_seq = handle.snapshot().await.last_seq;
        if last_seq > 520 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(last_seq > 520, "expected >520 events, got {last_seq}");

    let req = Request::builder()
        .uri(format!(
            "/api/v1/sessions/{}/acp/events?after_seq=1",
            h.session_id.0
        ))
        .extension(IngressChannel::Loopback)
        .body(Body::empty())?;
    let resp = h.router.clone().oneshot(req).await?;
    assert_eq!(resp.status(), StatusCode::OK);

    let mut body = resp.into_body().into_data_stream();
    let chunk = tokio::time::timeout(Duration::from_secs(2), body.next())
        .await?
        .ok_or("expected SSE frame")??;
    let text = String::from_utf8_lossy(&chunk);
    assert!(
        text.contains("resync_required"),
        "expected resync_required in SSE frame, got: {text}"
    );

    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn put_session_env_rejects_denied_keys_for_acp_session(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("put-env-denied", AuthConfig::default())?;
    let req = Request::builder()
        .method("PUT")
        .uri(format!("/api/v1/sessions/{}/env", h.session_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(
            &json!({ "env": { "PATH": "/evil/bin" } }),
        )?))?;
    let resp = h.router.oneshot(req).await?;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn create_acp_session_rejects_top_level_args() -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("create-top-args", AuthConfig::default())?;
    let ws_id = h
        .app
        .read_state_async(|g| g.workspaces().first().map(|w| w.id()))
        .await
        .map_err(|e| format!("{e:?}"))?
        .ok_or("expected workspace")?;
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "workspace_id": ws_id.0,
            "name": "bad-acp",
            "kind": "acp",
            "args": ["--dangerous"],
            "acp": { "provider": "gemini" }
        }))?))?;
    let resp = h.router.oneshot(req).await?;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn put_session_env_rejects_denied_keys_for_suspended_acp_session(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("put-env-suspended-denied", AuthConfig::default())?;
    let sid = h.session_id;
    let suspend_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/suspend", sid.0))
        .extension(IngressChannel::Loopback)
        .body(Body::empty())?;
    let suspend_resp = h.router.clone().oneshot(suspend_req).await?;
    assert_eq!(suspend_resp.status(), StatusCode::NO_CONTENT);

    let put_req = Request::builder()
        .method("PUT")
        .uri(format!("/api/v1/sessions/{}/env", sid.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(
            &json!({ "env": { "HOME": "/evil/home" } }),
        )?))?;
    let put_resp = h.router.oneshot(put_req).await?;
    assert_eq!(put_resp.status(), StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn profiles_api_accepts_custom_acp_command_and_rejects_empty(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("profiles-custom-acp", AuthConfig::default())?;

    let ok_req = Request::builder()
        .method("POST")
        .uri("/api/v1/profiles")
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "name": "Custom ACP",
            "kind": "acp",
            "command": "",
            "args": [],
            "acp": {
                "command": "my-acp-agent",
                "args": ["--stdio"]
            }
        }))?))?;
    let ok_resp = h.router.clone().oneshot(ok_req).await?;
    assert_eq!(ok_resp.status(), StatusCode::CREATED);

    let bad_req = Request::builder()
        .method("POST")
        .uri("/api/v1/profiles")
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "name": "Empty ACP",
            "kind": "acp",
            "command": "",
            "args": [],
            "acp": {
                "command": "   ",
                "args": []
            }
        }))?))?;
    let bad_resp = h.router.clone().oneshot(bad_req).await?;
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

    for bad_body in [
        json!({ "name": "Missing ACP", "kind": "acp" }),
        json!({
            "name": "Relative ACP",
            "kind": "acp",
            "acp": { "command": "./evil-acp", "args": [] }
        }),
        json!({
            "name": "Ctrl ACP",
            "kind": "acp",
            "acp": { "command": "agy\n--x", "args": [] }
        }),
        json!({
            "name": "Long Cmd ACP",
            "kind": "acp",
            "acp": { "command": "a".repeat(513), "args": [] }
        }),
        json!({
            "name": "Many Args ACP",
            "kind": "acp",
            "acp": { "command": "my-acp", "args": vec!["x"; 65] }
        }),
        json!({
            "name": "Long Model ACP",
            "kind": "acp",
            "acp": { "command": "my-acp", "args": [], "default_model": "m".repeat(257) }
        }),
        json!({
            "name": "Nul Env ACP",
            "kind": "acp",
            "acp": { "command": "my-acp", "args": [] },
            "env": { "FOO": "bar\u{0000}baz" }
        }),
    ] {
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/profiles")
            .header("content-type", "application/json")
            .extension(IngressChannel::Loopback)
            .body(Body::from(serde_json::to_vec(&bad_body)?))?;
        let resp = h.router.clone().oneshot(req).await?;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "body: {bad_body}");
    }
    Ok(())
}

#[tokio::test]
async fn acp_prompt_supports_whiteboard_and_inline_images_and_rejects_invalid_inputs(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("acp-images", AuthConfig::default())?;
    let handle = spawn_mock_handle(&h.app, h.session_id, &h.workspace_root).await?;

    let valid_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

    let wb_get_req = Request::builder()
        .uri(format!("/api/v1/sessions/{}/whiteboard", h.session_id.0))
        .extension(IngressChannel::Loopback)
        .body(Body::empty())?;
    let wb_get_resp = h.router.clone().oneshot(wb_get_req).await?;
    assert_eq!(wb_get_resp.status(), StatusCode::OK);
    let wb_body = axum::body::to_bytes(wb_get_resp.into_body(), 1024 * 1024).await?;
    let wb_json: serde_json::Value = serde_json::from_slice(&wb_body)?;
    assert_eq!(wb_json.get("supports_image_paste"), Some(&json!(true)));

    let commit_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/whiteboard/versions",
            h.session_id.0
        ))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "doc": { "elements": [] },
            "png_base64": valid_png_b64,
            "paste": false
        }))?))?;
    let commit_resp = h.router.clone().oneshot(commit_req).await?;
    assert_eq!(commit_resp.status(), StatusCode::CREATED);

    let paste_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/whiteboard/versions/1/paste",
            h.session_id.0
        ))
        .extension(IngressChannel::Loopback)
        .body(Body::empty())?;
    let paste_resp = h.router.clone().oneshot(paste_req).await?;
    assert_eq!(paste_resp.status(), StatusCode::BAD_REQUEST);

    let commit_paste_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/whiteboard/versions",
            h.session_id.0
        ))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "doc": { "elements": [] },
            "png_base64": valid_png_b64,
            "paste": true
        }))?))?;
    let commit_paste_resp = h.router.clone().oneshot(commit_paste_req).await?;
    assert_eq!(commit_paste_resp.status(), StatusCode::BAD_REQUEST);

    for bad_payload in [
        json!({ "text": "   " }),
        json!({
            "text": "svg",
            "images": [{ "mime_type": "image/svg+xml", "data_base64": valid_png_b64 }]
        }),
        json!({
            "text": "corrupt",
            "images": [{ "mime_type": "image/png", "data_base64": "AAAA" }]
        }),
        json!({
            "text": "too many",
            "whiteboard_versions": [1, 1, 1, 1, 1]
        }),
    ] {
        let req = Request::builder()
            .method("POST")
            .uri(format!("/api/v1/sessions/{}/acp/prompt", h.session_id.0))
            .header("content-type", "application/json")
            .extension(IngressChannel::Loopback)
            .body(Body::from(serde_json::to_vec(&bad_payload)?))?;
        let resp = h.router.clone().oneshot(req).await?;
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "payload: {bad_payload}"
        );
    }

    let ok_wb_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/acp/prompt", h.session_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "text": "",
            "whiteboard_versions": [1]
        }))?))?;
    let ok_wb_resp = h.router.clone().oneshot(ok_wb_req).await?;
    assert_eq!(ok_wb_resp.status(), StatusCode::ACCEPTED);
    handle.cancel().await?;
    tokio::time::sleep(Duration::from_millis(80)).await;
    handle.shutdown().await;

    let h2 = build_harness("acp-inline-png", AuthConfig::default())?;
    let handle2 = spawn_mock_handle(&h2.app, h2.session_id, &h2.workspace_root).await?;
    let ok_img_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/acp/prompt", h2.session_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "text": "describe this",
            "images": [{
                "mime_type": "image/png",
                "data_base64": valid_png_b64,
                "label": "tiny.png"
            }]
        }))?))?;
    let ok_img_resp = h2.router.clone().oneshot(ok_img_req).await?;
    assert_eq!(ok_img_resp.status(), StatusCode::ACCEPTED);
    handle2.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn fork_session_parallel_checkpoint_and_rejects_tmux(
) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    let h = build_harness("fork-api", AuthConfig::default())?;
    let script_path = h.workspace_root.join("mock-fork-acp.sh");
    let script = r#"#!/usr/bin/env bash
set -euo pipefail
while IFS= read -r line; do
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  if [ "$method" = "initialize" ]; then
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"fork":{}}}}}\n' "$id"
  elif [ "$method" = "session/new" ]; then
    printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"src-acp-1"}}\n' "$id"
  elif [ "$method" = "session/fork" ]; then
    sid=$(printf '%s' "$line" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
    printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"fork-%s"}}\n' "$id" "$sid"
  fi
done
"#;
    std::fs::write(&script_path, script)?;
    let mut perms = std::fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    std::fs::set_permissions(&script_path, perms)?;

    let ws_id = h
        .app
        .read_state_async(|g| g.workspaces().first().map(|w| w.id()))
        .await
        .map_err(|e| format!("{e:?}"))?
        .ok_or("expected workspace")?;

    let create_req = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "workspace_id": ws_id.0,
            "name": "Parent ACP",
            "kind": "acp",
            "acp": {
                "preset": "custom",
                "command": script_path.to_string_lossy(),
                "args": []
            }
        }))?))?;
    let create_resp = h.router.clone().oneshot(create_req).await?;
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(create_resp.into_body(), 16384).await?)?;
    let parent_id = SessionId(uuid::Uuid::parse_str(
        created
            .get("session_id")
            .and_then(|v| v.as_str())
            .ok_or("session_id")?,
    )?);

    let mut store = cockpit_acp::TranscriptStore::open(&h.app.transcripts_dir, parent_id)?;
    store.append(cockpit_acp::TranscriptEntry {
        seq: 1,
        ts_ms: 1,
        kind: "user_message".to_owned(),
        payload: json!({ "text": "parent message" }),
    })?;
    store.flush()?;

    let parallel_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/fork", parent_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "name": "Sibling Fork",
            "mode": "parallel"
        }))?))?;
    let parallel_resp = h.router.clone().oneshot(parallel_req).await?;
    assert_eq!(parallel_resp.status(), StatusCode::CREATED);
    let parallel_body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(parallel_resp.into_body(), 16384).await?)?;
    assert_eq!(
        parallel_body.get("mode").and_then(|v| v.as_str()),
        Some("parallel")
    );
    assert_eq!(
        parallel_body
            .get("parent_suspended")
            .and_then(serde_json::Value::as_bool),
        Some(false)
    );
    assert_eq!(
        parallel_body.get("acp_session_id").and_then(|v| v.as_str()),
        Some("fork-src-acp-1")
    );
    let sibling_id = SessionId(uuid::Uuid::parse_str(
        parallel_body
            .get("session_id")
            .and_then(|v| v.as_str())
            .ok_or("session_id")?,
    )?);

    let sibling_page =
        cockpit_acp::read_transcript_page(&h.app.transcripts_dir, sibling_id, None, 20)?;
    assert_eq!(sibling_page.entries.len(), 2);
    assert_eq!(
        sibling_page.entries.get(1).map(|e| e.kind.as_str()),
        Some("system_note")
    );

    let live_count = h
        .app
        .read_state_async(|g| g.sessions().len())
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert!(live_count >= 2);

    let checkpoint_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/fork", parent_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "mode": "checkpoint"
        }))?))?;
    let checkpoint_resp = h.router.clone().oneshot(checkpoint_req).await?;
    assert_eq!(checkpoint_resp.status(), StatusCode::CREATED);
    let checkpoint_body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(checkpoint_resp.into_body(), 16384).await?)?;
    assert_eq!(
        checkpoint_body.get("mode").and_then(|v| v.as_str()),
        Some("checkpoint")
    );
    assert_eq!(
        checkpoint_body
            .get("parent_suspended")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    let branch_id = SessionId(uuid::Uuid::parse_str(
        checkpoint_body
            .get("session_id")
            .and_then(|v| v.as_str())
            .ok_or("session_id")?,
    )?);

    let (parent_live, parent_susp) = h
        .app
        .read_state_async(move |g| {
            (
                g.sessions().iter().any(|s| s.id == parent_id),
                g.suspended_sessions()
                    .iter()
                    .any(|s| s.session.id == parent_id),
            )
        })
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert!(!parent_live);
    assert!(parent_susp);

    let tmux_id = SessionId::new();
    h.app
        .mutate_and_save_async(move |g| {
            g.register_session(tmux_id, ws_id, "Tmux Sess", "shell")?;
            Ok::<_, cockpit_core::DomainError>(())
        })
        .await
        .map_err(|e| format!("{e:?}"))?;
    let bad_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/fork", tmux_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({}))?))?;
    let bad_resp = h.router.clone().oneshot(bad_req).await?;
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

    let _ = h.app.acp.terminate_session(sibling_id).await;
    let _ = h.app.acp.terminate_session(branch_id).await;
    Ok(())
}

#[tokio::test]
async fn fork_session_suspended_and_validation_errors() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    let h = build_harness("fork-api-edge", AuthConfig::default())?;
    let script_path = h.workspace_root.join("mock-fork-edge.sh");
    let script = r#"#!/usr/bin/env bash
set -euo pipefail
while IFS= read -r line; do
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  if [ "$method" = "initialize" ]; then
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"fork":{}}}}}\n' "$id"
  elif [ "$method" = "session/new" ]; then
    printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"edge-acp-1"}}\n' "$id"
  elif [ "$method" = "session/fork" ]; then
    sid=$(printf '%s' "$line" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
    printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"fork-%s"}}\n' "$id" "$sid"
  fi
done
"#;
    std::fs::write(&script_path, script)?;
    let mut perms = std::fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    std::fs::set_permissions(&script_path, perms)?;

    let missing_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/fork", SessionId::new().0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({}))?))?;
    assert_eq!(
        h.router.clone().oneshot(missing_req).await?.status(),
        StatusCode::NOT_FOUND
    );

    let ws_id = h
        .app
        .read_state_async(|g| g.workspaces().first().map(|w| w.id()))
        .await
        .map_err(|e| format!("{e:?}"))?
        .ok_or("expected workspace")?;

    let create_req = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "workspace_id": ws_id.0,
            "name": "Suspendable ACP",
            "kind": "acp",
            "acp": {
                "preset": "custom",
                "command": script_path.to_string_lossy(),
                "args": []
            }
        }))?))?;
    let create_resp = h.router.clone().oneshot(create_req).await?;
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(create_resp.into_body(), 16384).await?)?;
    let parent_id = SessionId(uuid::Uuid::parse_str(
        created
            .get("session_id")
            .and_then(|v| v.as_str())
            .ok_or("session_id")?,
    )?);

    let bad_name_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/fork", parent_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "name": "a".repeat(257)
        }))?))?;
    assert_eq!(
        h.router.clone().oneshot(bad_name_req).await?.status(),
        StatusCode::BAD_REQUEST
    );

    let bad_cwd_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/fork", parent_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "working_dir": "does-not-exist-subdir"
        }))?))?;
    assert_eq!(
        h.router.clone().oneshot(bad_cwd_req).await?.status(),
        StatusCode::BAD_REQUEST
    );

    let suspend_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/suspend", parent_id.0))
        .extension(IngressChannel::Loopback)
        .body(Body::empty())?;
    assert_eq!(
        h.router.clone().oneshot(suspend_req).await?.status(),
        StatusCode::NO_CONTENT
    );

    let susp_fork_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/fork", parent_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "mode": "checkpoint"
        }))?))?;
    let susp_fork_resp = h.router.clone().oneshot(susp_fork_req).await?;
    assert_eq!(susp_fork_resp.status(), StatusCode::CREATED);
    let susp_fork_body: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(susp_fork_resp.into_body(), 16384).await?)?;
    assert_eq!(
        susp_fork_body
            .get("parent_suspended")
            .and_then(serde_json::Value::as_bool),
        Some(false)
    );
    let forked_id = SessionId(uuid::Uuid::parse_str(
        susp_fork_body
            .get("session_id")
            .and_then(|v| v.as_str())
            .ok_or("session_id")?,
    )?);
    let _ = h.app.acp.terminate_session(forked_id).await;
    Ok(())
}

#[tokio::test]
async fn fork_session_unsupported_returns_501_without_orphan_transcript(
) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    let h = build_harness("fork-api-501", AuthConfig::default())?;
    let script_path = h.workspace_root.join("mock-no-fork-api.sh");
    let script = r#"#!/usr/bin/env bash
set -euo pipefail
while IFS= read -r line; do
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  if [ "$method" = "initialize" ]; then
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{}}}\n' "$id"
  elif [ "$method" = "session/new" ]; then
    printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"nofork-1"}}\n' "$id"
  fi
done
"#;
    std::fs::write(&script_path, script)?;
    let mut perms = std::fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    std::fs::set_permissions(&script_path, perms)?;

    let ws_id = h
        .app
        .read_state_async(|g| g.workspaces().first().map(|w| w.id()))
        .await
        .map_err(|e| format!("{e:?}"))?
        .ok_or("expected workspace")?;

    let create_req = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "workspace_id": ws_id.0,
            "name": "No Fork ACP",
            "kind": "acp",
            "acp": {
                "preset": "custom",
                "command": script_path.to_string_lossy(),
                "args": []
            }
        }))?))?;
    let create_resp = h.router.clone().oneshot(create_req).await?;
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(create_resp.into_body(), 16384).await?)?;
    let parent_id = SessionId(uuid::Uuid::parse_str(
        created
            .get("session_id")
            .and_then(|v| v.as_str())
            .ok_or("session_id")?,
    )?);

    let before_count = if h.app.transcripts_dir.exists() {
        std::fs::read_dir(&h.app.transcripts_dir)?.count()
    } else {
        0
    };

    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/fork", parent_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({}))?))?;
    let resp = h.router.clone().oneshot(req).await?;
    assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED);

    let after_count = if h.app.transcripts_dir.exists() {
        std::fs::read_dir(&h.app.transcripts_dir)?.count()
    } else {
        0
    };
    assert_eq!(after_count, before_count);
    let _ = h.app.acp.terminate_session(parent_id).await;
    Ok(())
}

#[tokio::test]
async fn patch_session_settings_normalizes_and_persists_auto_approve_tools(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("auto-approve-settings", AuthConfig::default())?;
    let patch_req = Request::builder()
        .method("PATCH")
        .uri(format!("/api/v1/sessions/{}/settings", h.session_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "auto_approve_tools": ["EDIT", "read", "bogus", "edit"]
        }))?))?;
    let patch_resp = h.router.clone().oneshot(patch_req).await?;
    assert_eq!(patch_resp.status(), StatusCode::NO_CONTENT);

    let saved = h
        .app
        .read_state_async(move |g| {
            g.sessions()
                .iter()
                .find(|s| s.id == h.session_id)
                .map(|s| s.auto_approve_tools.clone())
        })
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(saved, Some(vec!["edit".to_owned(), "read".to_owned()]));
    Ok(())
}

#[tokio::test]
async fn patch_session_settings_updates_clears_and_validates_resume_id(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("resume-id-settings", AuthConfig::default())?;

    let set_req = Request::builder()
        .method("PATCH")
        .uri(format!("/api/v1/sessions/{}/settings", h.session_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "resume_id": "  abc-123-def  "
        }))?))?;
    assert_eq!(
        h.router.clone().oneshot(set_req).await?.status(),
        StatusCode::NO_CONTENT
    );

    let read_resume_id = |app: Arc<AppState>, sid: SessionId| async move {
        app.read_state_async(move |g| {
            g.sessions()
                .iter()
                .find(|s| s.id == sid)
                .and_then(|s| s.resume_id.clone())
        })
        .await
        .map_err(|e| format!("{e:?}"))
    };
    assert_eq!(
        read_resume_id(h.app.clone(), h.session_id).await?,
        Some("abc-123-def".to_owned())
    );

    let omit_req = Request::builder()
        .method("PATCH")
        .uri(format!("/api/v1/sessions/{}/settings", h.session_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "supports_image_paste": true
        }))?))?;
    assert_eq!(
        h.router.clone().oneshot(omit_req).await?.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        read_resume_id(h.app.clone(), h.session_id).await?,
        Some("abc-123-def".to_owned())
    );

    let too_long_req = Request::builder()
        .method("PATCH")
        .uri(format!("/api/v1/sessions/{}/settings", h.session_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "resume_id": "a".repeat(257)
        }))?))?;
    assert_eq!(
        h.router.clone().oneshot(too_long_req).await?.status(),
        StatusCode::BAD_REQUEST
    );

    let ctrl_req = Request::builder()
        .method("PATCH")
        .uri(format!("/api/v1/sessions/{}/settings", h.session_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "resume_id": "abc\n123"
        }))?))?;
    assert_eq!(
        h.router.clone().oneshot(ctrl_req).await?.status(),
        StatusCode::BAD_REQUEST
    );

    let boundary = "b".repeat(256);
    let boundary_req = Request::builder()
        .method("PATCH")
        .uri(format!("/api/v1/sessions/{}/settings", h.session_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "resume_id": boundary
        }))?))?;
    assert_eq!(
        h.router.clone().oneshot(boundary_req).await?.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        read_resume_id(h.app.clone(), h.session_id).await?,
        Some(boundary)
    );

    let clear_req = Request::builder()
        .method("PATCH")
        .uri(format!("/api/v1/sessions/{}/settings", h.session_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "resume_id": ""
        }))?))?;
    assert_eq!(
        h.router.clone().oneshot(clear_req).await?.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(read_resume_id(h.app.clone(), h.session_id).await?, None);

    let archived_meta = h
        .app
        .read_state_async(move |g| g.sessions().iter().find(|s| s.id == h.session_id).cloned())
        .await
        .map_err(|e| format!("{e:?}"))?
        .ok_or("missing session")?;
    let archived_id = SessionId(Uuid::new_v4());
    let mut archived_session = archived_meta.clone();
    archived_session.id = archived_id;
    {
        let mut guard = h.app.archives.lock().map_err(|_| "archive lock poisoned")?;
        guard.add(cockpit_core::ArchivedSession {
            session: cockpit_core::RecoverableSession::from(&archived_session),
            workspace_name: "ws".to_owned(),
            navigation_context_name: None,
            archived_at: 1_700_000_000,
            archived_from: cockpit_core::ArchivedFrom::Live,
        })?;
    }
    let arch_set_req = Request::builder()
        .method("PATCH")
        .uri(format!("/api/v1/sessions/{}/settings", archived_id.0))
        .header("content-type", "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(serde_json::to_vec(&json!({
            "resume_id": "arch-resume-42"
        }))?))?;
    assert_eq!(
        h.router.clone().oneshot(arch_set_req).await?.status(),
        StatusCode::NO_CONTENT
    );
    let saved_arch = h
        .app
        .archives
        .lock()
        .map_err(|_| "archive lock poisoned")?
        .get(archived_id)
        .and_then(|e| e.session.resume_id.clone());
    assert_eq!(saved_arch, Some("arch-resume-42".to_owned()));
    Ok(())
}

#[tokio::test]
async fn permission_grant_scope_ignored_for_non_allow_and_stale_rev_rejected(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("perm-deny-grant", AuthConfig::default())?;
    let handle = spawn_mock_handle(&h.app, h.session_id, &h.workspace_root).await?;

    let _ = handle
        .set_auto_approve_tools_rev(vec!["read".to_owned()], 5)
        .await;
    let _ = handle
        .set_auto_approve_tools_rev(vec!["shell".to_owned()], 3)
        .await;
    assert_eq!(
        handle.snapshot().await.auto_approve_tools,
        vec!["read".to_owned()]
    );
    let _ = handle.set_auto_approve_tools_rev(Vec::new(), 6).await;

    let prompt_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/acp/prompt", h.session_id.0))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(json!({ "text": "hello" }).to_string()))?;
    let prompt_resp = h.router.clone().oneshot(prompt_req).await?;
    assert_eq!(prompt_resp.status(), StatusCode::ACCEPTED);

    let mut perm_id = None;
    for _ in 0..40 {
        let snap = handle.snapshot().await;
        if let Some(p) = snap.pending_permissions.first() {
            perm_id = Some(p.id);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let pid = perm_id.ok_or("expected pending permission")?;

    let deny_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/acp/permissions/{}",
            h.session_id.0, pid
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "outcome": "selected",
                "option_id": "deny",
                "grant_scope": "session"
            })
            .to_string(),
        ))?;
    let deny_resp = h.router.clone().oneshot(deny_req).await?;
    assert_eq!(deny_resp.status(), StatusCode::NO_CONTENT);

    let saved = h
        .app
        .read_state_async(move |g| {
            g.sessions()
                .iter()
                .find(|s| s.id == h.session_id)
                .map(|s| s.auto_approve_tools.clone())
        })
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(saved, Some(Vec::new()));

    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn get_acp_permissions_lists_and_clears_pending_requests(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("global-perms", AuthConfig::default())?;
    let empty_req = Request::builder()
        .method("GET")
        .uri("/api/v1/acp/permissions")
        .extension(IngressChannel::Loopback)
        .body(Body::empty())?;
    let empty_resp = h.router.clone().oneshot(empty_req).await?;
    assert_eq!(empty_resp.status(), StatusCode::OK);
    let empty_body = axum::body::to_bytes(empty_resp.into_body(), usize::MAX).await?;
    let empty_json: serde_json::Value = serde_json::from_slice(&empty_body)?;
    assert_eq!(empty_json.get("permissions"), Some(&json!([])));

    let handle = spawn_mock_handle(&h.app, h.session_id, &h.workspace_root).await?;
    let prompt_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/acp/prompt", h.session_id.0))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(json!({ "text": "hello" }).to_string()))?;
    assert_eq!(
        h.router.clone().oneshot(prompt_req).await?.status(),
        StatusCode::ACCEPTED
    );

    let mut listed_id = None;
    for _ in 0..40 {
        let req = Request::builder()
            .method("GET")
            .uri("/api/v1/acp/permissions")
            .extension(IngressChannel::Loopback)
            .body(Body::empty())?;
        let resp = h.router.clone().oneshot(req).await?;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await?;
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        if let Some(first) = json
            .get("permissions")
            .and_then(serde_json::Value::as_array)
            .and_then(|a| a.first())
        {
            assert_eq!(
                first.get("session_id"),
                Some(&json!(h.session_id.0.to_string()))
            );
            assert!(first
                .get("session_name")
                .is_some_and(serde_json::Value::is_string));
            listed_id = first
                .get("permission")
                .and_then(|p| p.get("id"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let pid = listed_id.ok_or("expected permission in global list")?;

    let deny_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/acp/permissions/{}",
            h.session_id.0, pid
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "outcome": "selected",
                "option_id": "deny"
            })
            .to_string(),
        ))?;
    assert_eq!(
        h.router.clone().oneshot(deny_req).await?.status(),
        StatusCode::NO_CONTENT
    );

    let after_req = Request::builder()
        .method("GET")
        .uri("/api/v1/acp/permissions")
        .extension(IngressChannel::Loopback)
        .body(Body::empty())?;
    let after_resp = h.router.clone().oneshot(after_req).await?;
    assert_eq!(after_resp.status(), StatusCode::OK);
    let after_body = axum::body::to_bytes(after_resp.into_body(), usize::MAX).await?;
    let after_json: serde_json::Value = serde_json::from_slice(&after_body)?;
    assert_eq!(after_json.get("permissions"), Some(&json!([])));

    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn post_acp_policy_evaluate_handles_rules_and_precedence(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("policy-eval", AuthConfig::default())?;

    let eval = |payload: serde_json::Value| {
        let router = h.router.clone();
        async move {
            let req = Request::builder()
                .method("POST")
                .uri("/api/v1/acp/policy/evaluate")
                .header(header::CONTENT_TYPE, "application/json")
                .extension(IngressChannel::Loopback)
                .body(Body::from(payload.to_string()))?;
            let resp = router.oneshot(req).await?;
            assert_eq!(resp.status(), StatusCode::OK);
            let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await?;
            let parsed: serde_json::Value = serde_json::from_slice(&body)?;
            Ok::<serde_json::Value, Box<dyn std::error::Error>>(parsed)
        }
    };

    let allow = eval(json!({
        "command": "git status",
        "rules": ["shell:git status"]
    }))
    .await?;
    assert_eq!(
        allow.get("decision").and_then(|d| d.get("kind")),
        Some(&json!("auto_approve"))
    );

    let ask = eval(json!({
        "command": "git push --force",
        "rules": ["shell:git", "?shell:git push"]
    }))
    .await?;
    assert_eq!(
        ask.get("decision").and_then(|d| d.get("kind")),
        Some(&json!("prompt"))
    );

    let deny = eval(json!({
        "command": "rm -rf /tmp/foo",
        "rules": ["shell:rm", "!shell:rm"]
    }))
    .await?;
    assert_eq!(
        deny.get("decision").and_then(|d| d.get("kind")),
        Some(&json!("auto_reject"))
    );

    let explicit_python = eval(json!({
        "command": "python3 script.py",
        "rules": ["shell:python3"]
    }))
    .await?;
    assert_eq!(
        explicit_python.get("decision").and_then(|d| d.get("kind")),
        Some(&json!("auto_approve"))
    );

    let coarse_python = eval(json!({
        "command": "python3.12 script.py",
        "rules": ["shell"]
    }))
    .await?;
    assert_eq!(
        coarse_python.get("decision").and_then(|d| d.get("kind")),
        Some(&json!("auto_approve"))
    );

    let ask_overrides_coarse = eval(json!({
        "command": "python3 script.py",
        "rules": ["shell", "?shell:python3"]
    }))
    .await?;
    assert_eq!(
        ask_overrides_coarse
            .get("decision")
            .and_then(|d| d.get("kind")),
        Some(&json!("prompt"))
    );

    Ok(())
}

#[tokio::test]
async fn post_acp_permission_validates_grant_scope_and_persists_profile_rule(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("perm-grant-profile", AuthConfig::default())?;
    let profile_id = cockpit_core::ProfileId(Uuid::new_v4());
    let profile: cockpit_core::SessionProfile = serde_json::from_value(json!({
        "id": profile_id.0,
        "name": "Dev Profile",
        "kind": "acp",
        "command": "agy",
        "args": ["acp"]
    }))?;
    h.app
        .mutate_and_save_async(move |g| {
            g.add_profile(profile);
            Ok::<_, std::convert::Infallible>(())
        })
        .await
        .map_err(|e| format!("{e:?}"))?;

    let script_path = h.workspace_root.join("mock_acp_shell.sh");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id"
      ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"remote-1","models":{"currentModelId":"m1","availableModels":[{"modelId":"m1","name":"Model One"}]},"modes":{"currentModeId":"ask","availableModes":[{"id":"ask","name":"Ask"}]}}}\n' "$id"
      ;;
    *'"method":"session/prompt"'*)
      printf '{"jsonrpc":"2.0","id":901,"method":"session/request_permission","params":{"toolCall":{"title":"Run git status","kind":"execute","rawInput":{"command":"git status"}},"options":[{"optionId":"allow_once","name":"Allow","kind":"allow_once"},{"optionId":"deny","name":"Deny","kind":"reject_once"}]}}\n'
      ;;
    *'"id":901'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "999"
      ;;
  esac
done
"#;
    fs::write(&script_path, script)?;
    let mut perms = fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    fs::set_permissions(&script_path, perms)?;

    let mut cmd = Command::new(&script_path);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let args = AcpSpawnArgs {
        session_id: h.session_id,
        command: "agy".to_owned(),
        cwd: h.workspace_root.clone(),
        env: HashMap::new(),
        args: vec!["acp".to_owned()],
        transcripts_dir: h.app.transcripts_dir.clone(),
        resume_acp_session_id: None,
        fork_acp_session_id: None,
        default_model: None,
        default_mode: None,
        default_thought_level: None,
        auto_approve_tools: Vec::new(),
        notify_cb: None,
        on_exit: None,
    };
    let (handle, _warnings) = AcpHandle::spawn_with_command(args, cmd).await?;
    h.app.acp.register_handle(handle.clone()).await;

    let prompt_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/acp/prompt", h.session_id.0))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(json!({ "text": "check status" }).to_string()))?;
    assert_eq!(
        h.router.clone().oneshot(prompt_req).await?.status(),
        StatusCode::ACCEPTED
    );

    let mut pid = None;
    for _ in 0..40 {
        let snap = handle.snapshot().await;
        if let Some(p) = snap.pending_permissions.first() {
            pid = Some(p.id);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let pid = pid.ok_or("expected pending shell permission")?;

    let bad_scope_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/acp/permissions/{}",
            h.session_id.0, pid
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "outcome": "selected",
                "option_id": "allow_once",
                "grant_scope": "workspace"
            })
            .to_string(),
        ))?;
    assert_eq!(
        h.router.clone().oneshot(bad_scope_req).await?.status(),
        StatusCode::BAD_REQUEST
    );

    let no_profile_id_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/acp/permissions/{}",
            h.session_id.0, pid
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "outcome": "selected",
                "option_id": "allow_once",
                "grant_scope": "profile"
            })
            .to_string(),
        ))?;
    assert_eq!(
        h.router.clone().oneshot(no_profile_id_req).await?.status(),
        StatusCode::BAD_REQUEST
    );

    let missing_profile_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/acp/permissions/{}",
            h.session_id.0, pid
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "outcome": "selected",
                "option_id": "allow_once",
                "grant_scope": "profile",
                "grant_profile_id": Uuid::new_v4()
            })
            .to_string(),
        ))?;
    assert_eq!(
        h.router
            .clone()
            .oneshot(missing_profile_req)
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );

    let grant_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/acp/permissions/{}",
            h.session_id.0, pid
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "outcome": "selected",
                "option_id": "allow_once",
                "grant_scope": "profile",
                "grant_profile_id": profile_id.0,
                "grant_rule": "shell:git status"
            })
            .to_string(),
        ))?;
    assert_eq!(
        h.router.clone().oneshot(grant_req).await?.status(),
        StatusCode::NO_CONTENT
    );

    let profile_rules = h
        .app
        .read_state_async(move |g| {
            g.profiles()
                .iter()
                .find(|p| p.id == profile_id)
                .map(|p| p.auto_approve_tools.clone())
        })
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(profile_rules, Some(vec!["shell:git status".to_owned()]));

    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn permission_roles_crud_propagation_and_policy_evaluate(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("roles-crud-prop", AuthConfig::default())?;
    let handle = spawn_mock_handle(&h.app, h.session_id, &h.workspace_root).await?;

    let create_req = Request::builder()
        .method("POST")
        .uri("/api/v1/permission-roles")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "name": "CI Helper",
                "description": "Allow cargo test",
                "rules": ["shell:cargo test"]
            })
            .to_string(),
        ))?;
    let create_resp = h.router.clone().oneshot(create_req).await?;
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created_json: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(create_resp.into_body(), 1024 * 1024).await?)?;
    let role_id = Uuid::parse_str(
        created_json
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or("missing role id")?,
    )?;

    let attach_req = Request::builder()
        .method("PATCH")
        .uri(format!("/api/v1/sessions/{}/settings", h.session_id.0))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "permission_role_ids": [role_id]
            })
            .to_string(),
        ))?;
    assert_eq!(
        h.router.clone().oneshot(attach_req).await?.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        handle.snapshot().await.auto_approve_tools,
        vec!["shell:cargo test".to_owned()]
    );

    let list_req = Request::builder()
        .method("GET")
        .uri("/api/v1/permission-roles")
        .extension(IngressChannel::Loopback)
        .body(Body::empty())?;
    let list_resp = h.router.clone().oneshot(list_req).await?;
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_json: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(list_resp.into_body(), 1024 * 1024).await?)?;
    assert_eq!(
        list_json
            .get(0)
            .and_then(|v| v.get("usage"))
            .and_then(|v| v.get("live_sessions"))
            .and_then(serde_json::Value::as_u64),
        Some(1)
    );

    let patch_req = Request::builder()
        .method("PATCH")
        .uri(format!("/api/v1/permission-roles/{role_id}"))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "name": "CI Helper",
                "rules": ["shell:cargo test", "!shell:cargo publish"]
            })
            .to_string(),
        ))?;
    assert_eq!(
        h.router.clone().oneshot(patch_req).await?.status(),
        StatusCode::OK
    );
    assert_eq!(
        handle.snapshot().await.auto_approve_tools,
        vec![
            "shell:cargo test".to_owned(),
            "!shell:cargo publish".to_owned()
        ]
    );

    let eval_req = Request::builder()
        .method("POST")
        .uri("/api/v1/acp/policy/evaluate")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "command": "cargo publish",
                "role_ids": [role_id],
                "rules": ["shell:cargo"]
            })
            .to_string(),
        ))?;
    let eval_resp = h.router.clone().oneshot(eval_req).await?;
    assert_eq!(eval_resp.status(), StatusCode::OK);
    let eval_json: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(eval_resp.into_body(), 1024 * 1024).await?)?;
    assert_eq!(
        eval_json
            .get("decision")
            .and_then(|v| v.get("kind"))
            .and_then(serde_json::Value::as_str),
        Some("auto_reject")
    );
    assert_eq!(
        eval_json
            .get("matched_source")
            .and_then(serde_json::Value::as_str),
        Some("Role: CI Helper")
    );

    let del_req = Request::builder()
        .method("DELETE")
        .uri(format!("/api/v1/permission-roles/{role_id}"))
        .extension(IngressChannel::Loopback)
        .body(Body::empty())?;
    assert_eq!(
        h.router.clone().oneshot(del_req).await?.status(),
        StatusCode::NO_CONTENT
    );
    assert!(handle.snapshot().await.auto_approve_tools.is_empty());

    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn permission_grant_scope_role_validates_and_propagates(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("perm-role-grant", AuthConfig::default())?;
    let script_path = h.workspace_root.join("mock_acp_role_shell.sh");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id"
      ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"remote-1","models":{"currentModelId":"m1","availableModels":[{"modelId":"m1","name":"Model One"}]},"modes":{"currentModeId":"ask","availableModes":[{"id":"ask","name":"Ask"}]}}}\n' "$id"
      ;;
    *'"method":"session/prompt"'*)
      printf '{"jsonrpc":"2.0","id":902,"method":"session/request_permission","params":{"toolCall":{"title":"Run git diff","kind":"execute","rawInput":{"command":"git diff"}},"options":[{"optionId":"allow_once","name":"Allow","kind":"allow_once"},{"optionId":"deny","name":"Deny","kind":"reject_once"}]}}\n'
      ;;
    *'"id":902'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "999"
      ;;
  esac
done
"#;
    fs::write(&script_path, script)?;
    let mut perms = fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    fs::set_permissions(&script_path, perms)?;

    let mut cmd = Command::new(&script_path);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let args = AcpSpawnArgs {
        session_id: h.session_id,
        command: "agy".to_owned(),
        cwd: h.workspace_root.clone(),
        env: HashMap::new(),
        args: vec!["acp".to_owned()],
        transcripts_dir: h.app.transcripts_dir.clone(),
        resume_acp_session_id: None,
        fork_acp_session_id: None,
        default_model: None,
        default_mode: None,
        default_thought_level: None,
        auto_approve_tools: Vec::new(),
        notify_cb: None,
        on_exit: None,
    };
    let (handle, _warnings) = AcpHandle::spawn_with_command(args, cmd).await?;
    h.app.acp.register_handle(handle.clone()).await;

    let create_req = Request::builder()
        .method("POST")
        .uri("/api/v1/permission-roles")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "name": "Shell Role",
                "rules": []
            })
            .to_string(),
        ))?;
    let create_resp = h.router.clone().oneshot(create_req).await?;
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created_json: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(create_resp.into_body(), 1024 * 1024).await?)?;
    let role_id = Uuid::parse_str(
        created_json
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or("missing role id")?,
    )?;

    let prompt_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/sessions/{}/acp/prompt", h.session_id.0))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(json!({ "text": "check status" }).to_string()))?;
    assert_eq!(
        h.router.clone().oneshot(prompt_req).await?.status(),
        StatusCode::ACCEPTED
    );

    let mut pid = None;
    for _ in 0..40 {
        let snap = handle.snapshot().await;
        if let Some(p) = snap.pending_permissions.first() {
            pid = Some(p.id);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let pid = pid.ok_or("expected pending shell permission")?;

    let missing_role_id_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/acp/permissions/{}",
            h.session_id.0, pid
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "outcome": "selected",
                "option_id": "allow_once",
                "grant_scope": "role"
            })
            .to_string(),
        ))?;
    assert_eq!(
        h.router
            .clone()
            .oneshot(missing_role_id_req)
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );

    let unknown_role_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/acp/permissions/{}",
            h.session_id.0, pid
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "outcome": "selected",
                "option_id": "allow_once",
                "grant_scope": "role",
                "grant_role_id": Uuid::new_v4()
            })
            .to_string(),
        ))?;
    assert_eq!(
        h.router.clone().oneshot(unknown_role_req).await?.status(),
        StatusCode::NOT_FOUND
    );

    let grant_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/acp/permissions/{}",
            h.session_id.0, pid
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "outcome": "selected",
                "option_id": "allow_once",
                "grant_scope": "role",
                "grant_role_id": role_id,
                "grant_rule": "shell:git diff"
            })
            .to_string(),
        ))?;
    assert_eq!(
        h.router.clone().oneshot(grant_req).await?.status(),
        StatusCode::NO_CONTENT
    );

    let saved_role_rules = h
        .app
        .read_state_async(move |g| {
            g.permission_role(cockpit_core::RoleId(role_id))
                .map(|r| r.rules.clone())
        })
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(saved_role_rules, Some(vec!["shell:git diff".to_owned()]));
    assert_eq!(
        handle.snapshot().await.auto_approve_tools,
        vec!["shell:git diff".to_owned()]
    );

    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn permission_grant_scope_role_rejected_for_subagent(
) -> Result<(), Box<dyn std::error::Error>> {
    let h = build_harness("perm-role-subagent", AuthConfig::default())?;
    let parent_id = cockpit_core::SessionId::new();
    let child_id = h.session_id;
    h.app
        .mutate_and_save_async(move |g| {
            g.set_session_spawn_lineage(
                child_id,
                Some(parent_id),
                1,
                Some(cockpit_core::SpawnState::Ready),
                Some("child-1".to_owned()),
                None,
            )
        })
        .await
        .map_err(|e| format!("{e:?}"))?;

    let handle = spawn_mock_handle(&h.app, h.session_id, &h.workspace_root).await?;
    h.app.acp.register_handle(handle.clone()).await;

    let create_req = Request::builder()
        .method("POST")
        .uri("/api/v1/permission-roles")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "name": "Protected Role",
                "rules": ["shell:ls"]
            })
            .to_string(),
        ))?;
    let create_resp = h.router.clone().oneshot(create_req).await?;
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created_json: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(create_resp.into_body(), 1024 * 1024).await?)?;
    let role_id = Uuid::parse_str(
        created_json
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or("missing role id")?,
    )?;

    let req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/sessions/{}/acp/permissions/{}",
            h.session_id.0,
            Uuid::new_v4()
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(IngressChannel::Loopback)
        .body(Body::from(
            json!({
                "outcome": "selected",
                "option_id": "allow_once",
                "grant_scope": "role",
                "grant_role_id": role_id,
                "grant_rule": "shell:git diff"
            })
            .to_string(),
        ))?;
    assert_eq!(
        h.router.clone().oneshot(req).await?.status(),
        StatusCode::FORBIDDEN
    );

    let rules_after = h
        .app
        .read_state_async(move |g| {
            g.permission_role(cockpit_core::RoleId(role_id))
                .map(|r| r.rules.clone())
        })
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(rules_after, Some(vec!["shell:ls".to_owned()]));

    handle.shutdown().await;
    Ok(())
}
