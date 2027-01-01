use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use cockpit_acp::actor::AcpReattachArgs;
use cockpit_acp::shim::{write_shim_msg, AcpShimConfig, ShimClientMsg, ShimServerMsg};
use cockpit_acp::{
    read_transcript_page, run_acp_shim, AcpError, AcpHandle, PermissionReply, SHIM_PROTOCOL_VERSION,
};
use cockpit_core::SessionId;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixStream;
use tokio::task::JoinHandle;
use uuid::Uuid;

struct ShortTempDir {
    path: PathBuf,
}

impl ShortTempDir {
    fn new(tag: &str) -> Result<Self, std::io::Error> {
        let short = &Uuid::new_v4().simple().to_string()[..8];
        let path = std::env::temp_dir().join(format!("cs-{tag}-{short}"));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ShortTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_fake_acp_script(dir: &Path, state_dir: &Path) -> Result<PathBuf, std::io::Error> {
    fs::create_dir_all(state_dir)?;
    let script_path = dir.join("fake-acp.sh");
    let state = state_dir.to_string_lossy();
    let script = format!(
        "#!/bin/sh\n\
         STATE=\"{state}\"\n\
         while IFS= read -r line; do\n\
           id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9][0-9]*\\).*/\\1/p')\n\
           case \"$line\" in\n\
             *'\"method\":\"initialize\"'*)\n\
               printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"protocolVersion\":1,\"agentCapabilities\":{{\"loadSession\":false,\"promptCapabilities\":{{\"image\":false}}}}}}}}\\n' \"$id\"\n\
               ;;\n\
             *'\"method\":\"session/new\"'*)\n\
               printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"sessionId\":\"shim-test-1\"}}}}\\n' \"$id\"\n\
               ;;\n\
             *'HOLD_PROMPT'*)\n\
               printf '%s' \"$id\" > \"$STATE/prompt_id\"\n\
               i=0\n\
               while [ ! -f \"$STATE/release_prompt\" ] && [ $i -lt 200 ]; do\n\
                 sleep 0.05\n\
                 i=$((i+1))\n\
               done\n\
               printf '{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"shim-test-1\",\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"prompt_released\"}}}}}}}}\\n'\n\
               printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"stopReason\":\"end_turn\"}}}}\\n' \"$id\"\n\
               ;;\n\
             *'REQUEST_PERM'*)\n\
               printf '{{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"session/request_permission\",\"params\":{{\"sessionId\":\"shim-test-1\",\"toolCall\":{{\"title\":\"Run check\"}},\"options\":[{{\"optionId\":\"allow_once\",\"name\":\"Allow once\",\"kind\":\"allow_once\"}}]}}}}\\n'\n\
               printf '%s' \"$id\" > \"$STATE/perm_prompt_id\"\n\
               ;;\n\
             *'\"id\":99'*)\n\
               printf '%s\\n' \"$line\" > \"$STATE/perm_reply.json\"\n\
               pid=$(cat \"$STATE/perm_prompt_id\")\n\
               printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"stopReason\":\"end_turn\"}}}}\\n' \"$pid\"\n\
               ;;\n\
             *'TRIGGER_DETACHED_EMIT'*)\n\
               printf '%s' \"$id\" > \"$STATE/emit_prompt_id\"\n\
               i=0\n\
               while [ ! -f \"$STATE/emit_now\" ] && [ $i -lt 200 ]; do\n\
                 sleep 0.05\n\
                 i=$((i+1))\n\
               done\n\
               printf '{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"shim-test-1\",\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"buffered_while_detached\"}}}}}}}}\\n'\n\
               printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"stopReason\":\"end_turn\"}}}}\\n' \"$id\"\n\
               ;;\n\
           esac\n\
         done\n"
    );
    fs::write(&script_path, script)?;
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700))?;
    Ok(script_path)
}

async fn start_shim(
    socket_path: PathBuf,
    cwd: PathBuf,
    script: PathBuf,
) -> Result<JoinHandle<Result<(), String>>, Box<dyn std::error::Error>> {
    let config = AcpShimConfig {
        socket_path: socket_path.clone(),
        cwd,
        command: script.to_string_lossy().into_owned(),
        args: Vec::new(),
    };
    let task = tokio::spawn(run_acp_shim(config));
    wait_for_file(&socket_path, Duration::from_secs(5)).await?;
    Ok(task)
}

async fn wait_for_file(path: &Path, timeout: Duration) -> Result<(), String> {
    let deadline = tokio::time::Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| "deadline overflow".to_owned())?;
    loop {
        if path.exists() {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("timed out waiting for {}", path.display()));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn initialize_shim_session(socket_path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let stream = UnixStream::connect(socket_path).await?;
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();

    write_shim_msg(
        &mut write_half,
        &ShimClientMsg::Attach { after_seq: Some(0) },
    )
    .await?;
    let attached_line = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
        .await??
        .ok_or("missing attached line")?;
    let attached: ShimServerMsg = serde_json::from_str(&attached_line)?;
    let ShimServerMsg::Attached {
        protocol_version,
        exited,
        ..
    } = attached
    else {
        return Err("expected attached".into());
    };
    assert_eq!(protocol_version, SHIM_PROTOCOL_VERSION);
    assert!(!exited);

    write_shim_msg(
        &mut write_half,
        &ShimClientMsg::Stdin {
            line: json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": 1 }
            })
            .to_string(),
        },
    )
    .await?;
    let _ = tokio::time::timeout(Duration::from_secs(2), lines.next_line()).await??;

    write_shim_msg(
        &mut write_half,
        &ShimClientMsg::Stdin {
            line: json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/new",
                "params": { "cwd": ".", "mcpServers": [] }
            })
            .to_string(),
        },
    )
    .await?;
    let _ = tokio::time::timeout(Duration::from_secs(2), lines.next_line()).await??;

    let meta = json!({
        "acp_session_id": "shim-test-1",
        "supports_image_prompt": false,
        "supports_load_session": false,
        "supports_list_sessions": false,
        "supports_fork_session": false,
        "current_model": null,
        "available_models": [],
        "current_mode": null,
        "available_modes": [],
        "current_thought_level": null,
        "config_options": [],
        "available_commands": [],
        "token_usage": {},
        "latest_plan": null,
        "status": "idle",
        "prompt_in_flight": false,
        "in_flight_prompt_rpc_id": null,
        "pending_permissions": [],
        "next_rpc_id": 10,
        "last_shim_seq": 2,
        "warnings": []
    });
    write_shim_msg(&mut write_half, &ShimClientMsg::SetMeta { meta }).await?;
    drop(write_half);
    tokio::time::sleep(Duration::from_millis(50)).await;
    Ok("shim-test-1".to_owned())
}

async fn reattach_handle(
    session_id: SessionId,
    socket_path: &Path,
    cwd: &Path,
    transcripts_dir: &Path,
    exit_count: Arc<AtomicUsize>,
) -> Result<AcpHandle, Box<dyn std::error::Error>> {
    let on_exit = Arc::new(move |_sid: SessionId, _instance: u64| {
        exit_count.fetch_add(1, Ordering::SeqCst);
    });
    let handle = AcpHandle::reattach_via_shim(AcpReattachArgs {
        session_id,
        command: "fake-acp".to_owned(),
        cwd: cwd.to_path_buf(),
        socket_path: socket_path.to_path_buf(),
        transcripts_dir: transcripts_dir.to_path_buf(),
        notify_cb: None,
        on_exit: Some(on_exit),
    })
    .await?;
    Ok(handle)
}

#[tokio::test]
async fn shim_socket_and_dir_permissions_are_restricted() -> Result<(), Box<dyn std::error::Error>>
{
    let tmp = ShortTempDir::new("perm")?;
    let sock_dir = tmp.path().join("sock");
    let sock_path = sock_dir.join("s.sock");
    let script = write_fake_acp_script(tmp.path(), &tmp.path().join("st"))?;

    let shim_task = start_shim(sock_path.clone(), tmp.path().to_path_buf(), script).await?;

    let dir_mode = fs::metadata(&sock_dir)?.permissions().mode() & 0o777;
    let sock_mode = fs::metadata(&sock_path)?.permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert_eq!(sock_mode, 0o600);

    let stream = UnixStream::connect(&sock_path).await?;
    let (_, mut write_half) = stream.into_split();
    write_shim_msg(&mut write_half, &ShimClientMsg::Terminate).await?;
    let res = tokio::time::timeout(Duration::from_secs(5), shim_task).await??;
    assert!(res.is_ok());
    assert!(!sock_path.exists());
    Ok(())
}

#[tokio::test]
async fn detach_keeps_child_alive_replays_stdout_and_skips_on_exit(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = ShortTempDir::new("det")?;
    let state_dir = tmp.path().join("st");
    let sock_path = tmp.path().join("sock").join("s.sock");
    let transcripts_dir = tmp.path().join("tr");
    let script = write_fake_acp_script(tmp.path(), &state_dir)?;
    let shim_task = start_shim(sock_path.clone(), tmp.path().to_path_buf(), script).await?;
    initialize_shim_session(&sock_path).await?;

    let session_id = SessionId::new();
    let exit_count = Arc::new(AtomicUsize::new(0));
    let handle = reattach_handle(
        session_id,
        &sock_path,
        tmp.path(),
        &transcripts_dir,
        Arc::clone(&exit_count),
    )
    .await?;

    handle.send_prompt("TRIGGER_DETACHED_EMIT").await?;
    wait_for_file(&state_dir.join("emit_prompt_id"), Duration::from_secs(5)).await?;

    handle.detach().await;
    assert_eq!(exit_count.load(Ordering::SeqCst), 0);

    fs::write(state_dir.join("emit_now"), b"go")?;
    tokio::time::sleep(Duration::from_millis(250)).await;

    let reattached = reattach_handle(
        session_id,
        &sock_path,
        tmp.path(),
        &transcripts_dir,
        Arc::clone(&exit_count),
    )
    .await?;

    let deadline = tokio::time::Instant::now()
        .checked_add(Duration::from_secs(5))
        .ok_or("deadline overflow")?;
    let mut found_buffered = false;
    while tokio::time::Instant::now() < deadline {
        let (events, _) = reattached.events_after_with_gap(0).await;
        if events
            .iter()
            .any(|e| e.payload.to_string().contains("buffered_while_detached"))
        {
            found_buffered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(found_buffered);

    reattached.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), shim_task).await??;
    assert!(!sock_path.exists());
    Ok(())
}

#[tokio::test]
async fn in_flight_prompt_survives_detach_and_reattach() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = ShortTempDir::new("infl")?;
    let state_dir = tmp.path().join("st");
    let sock_path = tmp.path().join("sock").join("s.sock");
    let transcripts_dir = tmp.path().join("tr");
    let script = write_fake_acp_script(tmp.path(), &state_dir)?;
    let shim_task = start_shim(sock_path.clone(), tmp.path().to_path_buf(), script).await?;
    initialize_shim_session(&sock_path).await?;

    let session_id = SessionId::new();
    let exit_count = Arc::new(AtomicUsize::new(0));
    let handle = reattach_handle(
        session_id,
        &sock_path,
        tmp.path(),
        &transcripts_dir,
        Arc::clone(&exit_count),
    )
    .await?;

    handle.send_prompt("HOLD_PROMPT").await?;
    wait_for_file(&state_dir.join("prompt_id"), Duration::from_secs(5)).await?;
    assert_eq!(handle.snapshot().await.status, "working");

    handle.detach().await;
    assert_eq!(exit_count.load(Ordering::SeqCst), 0);

    let page = read_transcript_page(&transcripts_dir, session_id, None, 200)?;
    assert!(!page.entries.iter().any(|entry| entry.kind == "error"));
    assert!(!page.entries.iter().any(|entry| {
        entry.kind == "permission_resolved"
            && entry.payload.get("outcome").and_then(Value::as_str) == Some("cancelled")
    }));

    let reattached = reattach_handle(
        session_id,
        &sock_path,
        tmp.path(),
        &transcripts_dir,
        Arc::clone(&exit_count),
    )
    .await?;
    assert_eq!(reattached.snapshot().await.status, "working");

    fs::write(state_dir.join("release_prompt"), b"go")?;

    let deadline = tokio::time::Instant::now()
        .checked_add(Duration::from_secs(5))
        .ok_or("deadline overflow")?;
    loop {
        if reattached.snapshot().await.status == "idle" {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("timed out waiting for in-flight prompt to settle idle".into());
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    reattached.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), shim_task).await??;
    Ok(())
}

#[tokio::test]
async fn pending_permission_survives_detach_and_reattach() -> Result<(), Box<dyn std::error::Error>>
{
    let tmp = ShortTempDir::new("permr")?;
    let state_dir = tmp.path().join("st");
    let sock_path = tmp.path().join("sock").join("s.sock");
    let transcripts_dir = tmp.path().join("tr");
    let script = write_fake_acp_script(tmp.path(), &state_dir)?;
    let shim_task = start_shim(sock_path.clone(), tmp.path().to_path_buf(), script).await?;
    initialize_shim_session(&sock_path).await?;

    let session_id = SessionId::new();
    let exit_count = Arc::new(AtomicUsize::new(0));
    let handle = reattach_handle(
        session_id,
        &sock_path,
        tmp.path(),
        &transcripts_dir,
        Arc::clone(&exit_count),
    )
    .await?;

    handle.send_prompt("REQUEST_PERM").await?;

    let deadline = tokio::time::Instant::now()
        .checked_add(Duration::from_secs(5))
        .ok_or("deadline overflow")?;
    let perm_id = loop {
        let snap = handle.snapshot().await;
        if let Some(perm) = snap.pending_permissions.first() {
            break perm.id;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("timed out waiting for pending permission".into());
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    };

    handle.detach().await;
    assert_eq!(exit_count.load(Ordering::SeqCst), 0);

    let page = read_transcript_page(&transcripts_dir, session_id, None, 200)?;
    assert!(!page.entries.iter().any(|entry| entry.kind == "error"));
    assert!(!page.entries.iter().any(|entry| {
        entry.kind == "permission_resolved"
            && entry.payload.get("outcome").and_then(Value::as_str) == Some("cancelled")
    }));

    let reattached = reattach_handle(
        session_id,
        &sock_path,
        tmp.path(),
        &transcripts_dir,
        Arc::clone(&exit_count),
    )
    .await?;

    let snap_after = reattached.snapshot().await;
    assert_eq!(snap_after.pending_permissions.len(), 1);
    assert_eq!(
        snap_after.pending_permissions.first().map(|p| p.id),
        Some(perm_id)
    );

    reattached
        .reply_permission(
            perm_id,
            PermissionReply::Selected {
                option_id: "allow_once".to_owned(),
            },
            None,
        )
        .await?;

    wait_for_file(&state_dir.join("perm_reply.json"), Duration::from_secs(5)).await?;
    let reply_raw = fs::read_to_string(state_dir.join("perm_reply.json"))?;
    let reply_json: Value = serde_json::from_str(reply_raw.trim())?;
    assert_eq!(
        reply_json
            .pointer("/result/outcome/optionId")
            .and_then(Value::as_str),
        Some("allow_once")
    );

    let idle_deadline = tokio::time::Instant::now()
        .checked_add(Duration::from_secs(5))
        .ok_or("deadline overflow")?;
    loop {
        if reattached.snapshot().await.status == "idle" {
            break;
        }
        if tokio::time::Instant::now() >= idle_deadline {
            return Err("timed out waiting for idle after permission reply".into());
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    reattached.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), shim_task).await??;
    assert!(!sock_path.exists());
    Ok(())
}

#[tokio::test]
async fn reattach_rejects_uninitialized_shim_and_terminates_it(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = ShortTempDir::new("uninit")?;
    let state_dir = tmp.path().join("st");
    let sock_path = tmp.path().join("sock").join("s.sock");
    let transcripts_dir = tmp.path().join("tr");
    let script = write_fake_acp_script(tmp.path(), &state_dir)?;
    let shim_task = start_shim(sock_path.clone(), tmp.path().to_path_buf(), script).await?;

    let err = AcpHandle::reattach_via_shim(AcpReattachArgs {
        session_id: SessionId::new(),
        command: "fake-acp".to_owned(),
        cwd: tmp.path().to_path_buf(),
        socket_path: sock_path.clone(),
        transcripts_dir,
        notify_cb: None,
        on_exit: None,
    })
    .await
    .err()
    .ok_or("expected reattach to fail on uninitialized shim")?;
    assert!(matches!(err, AcpError::Protocol(_)));

    let res = tokio::time::timeout(Duration::from_secs(5), shim_task).await??;
    assert!(res.is_ok());
    assert!(!sock_path.exists());
    Ok(())
}
