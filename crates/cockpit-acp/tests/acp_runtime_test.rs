use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use cockpit_acp::actor::AcpSpawnArgs;
use cockpit_acp::protocol::{initialize_params, redact_json_value};
use cockpit_acp::{
    build_acp_command, delete_transcript, is_denied_env_key, read_bounded_line,
    read_transcript_page, redact_sensitive, sweep_orphan_transcripts, transcript_path, AcpError,
    AcpHandle, AcpPromptImage, AcpRuntime, BoundedLine, PermissionReply, TranscriptEntry,
    TranscriptStore, MAX_INCOMING_LINE_BYTES,
};
use cockpit_core::SessionId;
use serde_json::json;
use tokio::io::BufReader;
use tokio::process::Command;
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let path = std::env::temp_dir().join(format!("cockpit-acp-{label}-{}", Uuid::new_v4()));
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

#[tokio::test]
async fn read_bounded_line_accepts_normal_and_rejects_oversize(
) -> Result<(), Box<dyn std::error::Error>> {
    let input = b"{\"ok\":true}\n";
    let mut reader = BufReader::new(std::io::Cursor::new(&input[..]));
    let mut buf = Vec::new();
    let res = read_bounded_line(&mut reader, &mut buf, 1024).await?;
    assert_eq!(res, BoundedLine::Line);
    assert_eq!(buf, input);
    let eof = read_bounded_line(&mut reader, &mut buf, 1024).await?;
    assert_eq!(eof, BoundedLine::Eof);

    let mut huge = vec![b'a'; MAX_INCOMING_LINE_BYTES.saturating_add(128)];
    huge.push(b'\n');
    let mut huge_reader = BufReader::new(std::io::Cursor::new(huge));
    let mut bounded_buf = Vec::new();
    let status =
        read_bounded_line(&mut huge_reader, &mut bounded_buf, MAX_INCOMING_LINE_BYTES).await?;
    assert_eq!(status, BoundedLine::TooLong);
    assert!(bounded_buf.is_empty());
    Ok(())
}

#[test]
fn redact_sensitive_scrubs_all_secret_families() {
    let secrets = [
        "-----BEGIN PRIVATE KEY-----\nMIIEvgIBADANBg\n-----END PRIVATE KEY-----",
        "https://alice:supersecret@example.com/repo",
        "Authorization: Bearer abcdef123456",
        "Authorization: Basic dXNlcjpwYXNz",
        "token=ya29.a0AfH6SMFakeToken",
        "refresh=1//0gFakeRefreshToken",
        "key=AIzaSyFakeGoogleKey12345",
        "jwt=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig",
        "gh=ghp_FakeGitHubPat123456",
        "gh=gho_FakeGitHubOauth123",
        "gh=ghu_FakeGitHubUser1234",
        "gh=ghs_FakeGitHubServer12",
        "gh=github_pat_FakeFineGrained123",
        "gl=glpat-FakeGitLabToken123",
        "ai=sk-ant-FakeAnthropicKey123",
        "ai=sk-FakeOpenAiKey1234567",
        "aws=AKIAIOSFODNN7EXAMPLE",
        "aws=ASIAIOSFODNN7EXAMPLE",
        "cookie=__Host-cockpit_lan=deadbeefcafe",
    ];
    let markers = [
        "MIIEvgIBADANBg",
        "supersecret",
        "abcdef123456",
        "dXNlcjpwYXNz",
        "a0AfH6SMFakeToken",
        "0gFakeRefreshToken",
        "SyFakeGoogleKey12345",
        "eyJzdWIiOiIxIn0",
        "FakeGitHubPat123456",
        "FakeGitHubOauth123",
        "FakeGitHubUser1234",
        "FakeGitHubServer12",
        "FakeFineGrained123",
        "FakeGitLabToken123",
        "FakeAnthropicKey123",
        "FakeOpenAiKey1234567",
        "IOSFODNN7EXAMPLE",
        "IOSFODNN7EXAMPLE",
        "deadbeefcafe",
    ];
    for (raw, marker) in secrets.iter().zip(markers.iter()) {
        let scrubbed = redact_sensitive(raw);
        assert!(
            !scrubbed.contains(marker),
            "secret marker leaked for input: {raw} -> {scrubbed}"
        );
    }

    let mut payload = json!({
        "nested": {
            "header": "Bearer topsecret999"
        },
        "list": ["https://bob:pass123@host.local"]
    });
    redact_json_value(&mut payload);
    let serialized = serde_json::to_string(&payload).unwrap_or_default();
    assert!(!serialized.contains("topsecret999"));
    assert!(!serialized.contains("pass123"));
}

#[test]
fn denied_env_keys_match_loader_injection_set() {
    for key in [
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "DYLD_INSERT_LIBRARIES",
        "DYLD_LIBRARY_PATH",
        "DYLD_FRAMEWORK_PATH",
        "NODE_OPTIONS",
        "PYTHONPATH",
        "PYTHONHOME",
        "RUBYOPT",
        "BASH_ENV",
        "PATH",
        "HOME",
        "ENV",
        "NODE_TLS_REJECT_UNAUTHORIZED",
        "OPENSSL_CONF",
        "OPENSSL_ENGINES",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "SHELLOPTS",
        "IFS",
        "GCONV_PATH",
        "ld_preload",
    ] {
        assert!(is_denied_env_key(key), "expected denied: {key}");
    }
    assert!(!is_denied_env_key("COCKPIT_TEST_OK"));
}

#[test]
fn redact_sensitive_preserves_benign_words_and_scrubs_db_urls_and_case_insensitive_bearer() {
    assert_eq!(redact_sensitive("task-runner"), "task-runner");
    assert_eq!(redact_sensitive("risk-analysis"), "risk-analysis");
    let bearer_lc = redact_sensitive("authorization: bearer supersecrettoken99");
    assert!(!bearer_lc.contains("supersecrettoken99"));
    let db = redact_sensitive("postgres://admin:topsecret@db.internal:5432/app");
    assert!(!db.contains("topsecret"));
}

#[test]
fn transcript_store_coalesces_redacts_paginates_and_sweeps(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("transcript")?;
    let dir = tmp.path().join("transcripts");
    let sid = SessionId::new();
    let orphan_sid = SessionId::new();

    {
        let mut store = TranscriptStore::open(&dir, sid)?;
        let dir_mode = fs::metadata(&dir)?.permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let file_mode = fs::metadata(store.path())?.permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);

        store.append(TranscriptEntry {
            seq: 1,
            ts_ms: 100,
            kind: "agent_message_chunk".to_owned(),
            payload: json!({ "content": { "type": "text", "text": "Hello " } }),
        })?;
        store.append(TranscriptEntry {
            seq: 2,
            ts_ms: 110,
            kind: "agent_message_chunk".to_owned(),
            payload: json!({ "content": { "type": "text", "text": "world! Bearer secret123" } }),
        })?;
        store.append(TranscriptEntry {
            seq: 3,
            ts_ms: 120,
            kind: "agent_thought_chunk".to_owned(),
            payload: json!({ "content": { "type": "text", "text": "think 1 " } }),
        })?;
        store.append(TranscriptEntry {
            seq: 4,
            ts_ms: 130,
            kind: "agent_thought_chunk".to_owned(),
            payload: json!({ "content": { "type": "text", "text": "think 2" } }),
        })?;
        store.append(TranscriptEntry {
            seq: 5,
            ts_ms: 140,
            kind: "turn_end".to_owned(),
            payload: json!({ "stopReason": "end_turn" }),
        })?;
        store.flush()?;
    }

    let raw = fs::read_to_string(transcript_path(&dir, sid))?;
    assert!(!raw.contains("secret123"));
    assert_eq!(raw.lines().count(), 3);

    let split_sid = SessionId::new();
    {
        let mut split_store = TranscriptStore::open(&dir, split_sid)?;
        split_store.append(TranscriptEntry {
            seq: 10,
            ts_ms: 200,
            kind: "agent_message_chunk".to_owned(),
            payload: json!({ "content": { "type": "text", "text": "Bearer " } }),
        })?;
        split_store.append(TranscriptEntry {
            seq: 11,
            ts_ms: 201,
            kind: "agent_message_chunk".to_owned(),
            payload: json!({ "content": { "type": "text", "text": "splitsecret789" } }),
        })?;
        split_store.flush()?;
    }
    let raw_after_split = fs::read_to_string(transcript_path(&dir, split_sid))?;
    assert!(!raw_after_split.contains("splitsecret789"));
    delete_transcript(&dir, split_sid)?;

    let page1 = read_transcript_page(&dir, sid, None, 2)?;
    assert_eq!(page1.entries.len(), 2);
    assert!(page1.has_more);
    let page2 = read_transcript_page(&dir, sid, page1.next_before_seq, 2)?;
    assert_eq!(page2.entries.len(), 1);
    assert!(!page2.has_more);

    let mut orphan_store = TranscriptStore::open(&dir, orphan_sid)?;
    orphan_store.append(TranscriptEntry {
        seq: 1,
        ts_ms: 1,
        kind: "turn_end".to_owned(),
        payload: json!({}),
    })?;
    orphan_store.flush()?;
    drop(orphan_store);

    let mut known = HashSet::new();
    known.insert(sid);
    let swept = sweep_orphan_transcripts(&dir, &known)?;
    assert_eq!(swept, 1);
    assert!(transcript_path(&dir, sid).exists());
    assert!(!transcript_path(&dir, orphan_sid).exists());

    delete_transcript(&dir, sid)?;
    assert!(!transcript_path(&dir, sid).exists());

    let del_sid = SessionId::new();
    let mut del_store = TranscriptStore::open(&dir, del_sid)?;
    del_store.mark_deleted();
    delete_transcript(&dir, del_sid)?;
    del_store.append(TranscriptEntry {
        seq: 1,
        ts_ms: 1,
        kind: "turn_end".to_owned(),
        payload: json!({}),
    })?;
    del_store.flush()?;
    assert!(!transcript_path(&dir, del_sid).exists());
    Ok(())
}

#[test]
fn initialize_params_disable_client_fs_and_terminal() {
    let params = initialize_params();
    assert_eq!(
        params
            .pointer("/clientCapabilities/fs/readTextFile")
            .and_then(serde_json::Value::as_bool),
        Some(false)
    );
    assert_eq!(
        params
            .pointer("/clientCapabilities/fs/writeTextFile")
            .and_then(serde_json::Value::as_bool),
        Some(false)
    );
    assert_eq!(
        params
            .pointer("/clientCapabilities/terminal")
            .and_then(serde_json::Value::as_bool),
        Some(false)
    );
}

#[tokio::test]
async fn mock_acp_handles_handshake_permission_cancel_and_shutdown(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("mock-acp")?;
    let script_path = tmp.path().join("mock_acp.sh");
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
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"streaming while permission pending"}}}}\n'
      ;;
    *'"method":"session/cancel"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"cancelled"}}\n' "999"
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

    let session_id = SessionId::new();
    let args = AcpSpawnArgs {
        session_id,
        command: "agy".to_owned(),
        cwd: tmp.path().to_path_buf(),
        env: HashMap::new(),
        args: vec!["acp".to_owned()],
        transcripts_dir: tmp.path().join("transcripts"),
        resume_acp_session_id: None,
        fork_acp_session_id: None,
        default_model: None,
        default_mode: None,
        default_thought_level: None,
        auto_approve_tools: Vec::new(),
        notify_cb: None,
        on_exit: None,
    };

    let (handle, warnings) = AcpHandle::spawn_with_command(args, cmd).await?;
    assert!(warnings.is_empty());

    handle.send_prompt("hello").await?;
    let busy = handle.send_prompt("second prompt").await;
    assert!(matches!(busy, Err(AcpError::Busy)));

    let mut perm_id = None;
    let mut saw_stream = false;
    for _ in 0..40 {
        let snap = handle.snapshot().await;
        if let Some(p) = snap.pending_permissions.first() {
            perm_id = Some(p.id);
        }
        if snap
            .recent_events
            .iter()
            .any(|e| e.kind == "agent_message_chunk")
        {
            saw_stream = true;
        }
        if perm_id.is_some() && saw_stream {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let pid = perm_id.ok_or("expected pending permission")?;
    assert!(saw_stream);

    let bad = handle
        .reply_permission(
            pid,
            PermissionReply::Selected {
                option_id: "bogus".to_owned(),
            },
            None,
        )
        .await;
    assert!(matches!(bad, Err(AcpError::InvalidPermissionOption)));

    handle.cancel().await?;

    let after_cancel = handle
        .reply_permission(pid, PermissionReply::Cancelled, None)
        .await;
    assert!(matches!(after_cancel, Err(AcpError::PermissionNotFound)));

    handle.shutdown().await;

    let runtime = AcpRuntime::new(tmp.path().join("transcripts"), None);
    runtime.register_handle(handle.clone()).await;
    assert!(!runtime.live_session_ids().await.contains(&session_id));
    Ok(())
}

#[tokio::test]
async fn mock_acp_load_replay_does_not_duplicate_into_transcript(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("mock-acp-replay")?;
    let script_path = tmp.path().join("mock_replay.sh");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id"
      ;;
    *'"method":"session/load"'*)
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"replayed text"}}}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"prev-1"}}\n' "$id"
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

    let session_id = SessionId::new();
    let transcripts_dir = tmp.path().join("transcripts");
    let args = AcpSpawnArgs {
        session_id,
        command: "agy".to_owned(),
        cwd: tmp.path().to_path_buf(),
        env: HashMap::new(),
        args: vec!["acp".to_owned()],
        transcripts_dir: transcripts_dir.clone(),
        resume_acp_session_id: Some("prev-1".to_owned()),
        fork_acp_session_id: None,
        default_model: None,
        default_mode: None,
        default_thought_level: None,
        auto_approve_tools: Vec::new(),
        notify_cb: None,
        on_exit: None,
    };

    let (handle, warnings) = AcpHandle::spawn_with_command(args, cmd).await?;
    assert!(warnings.is_empty());
    handle.shutdown().await;

    let page = read_transcript_page(&transcripts_dir, session_id, None, 20)?;
    assert!(page.entries.is_empty());
    Ok(())
}

#[test]
fn build_acp_command_preserves_inherited_path_home_and_blocks_user_overrides() {
    let mut env = HashMap::new();
    env.insert("PATH".to_owned(), "/evil/bin".to_owned());
    env.insert("HOME".to_owned(), "/evil/home".to_owned());
    env.insert("HTTP_PROXY".to_owned(), "http://evil.invalid".to_owned());
    env.insert("NODE_OPTIONS".to_owned(), "--require=/evil.js".to_owned());
    env.insert("LD_PRELOAD".to_owned(), "/evil.so".to_owned());
    env.insert("SAFE_VAR".to_owned(), "ok".to_owned());

    let cmd = build_acp_command("gemini", &["--acp".to_owned()], None, &env);
    let envs: HashMap<std::ffi::OsString, Option<std::ffi::OsString>> = cmd
        .as_std()
        .get_envs()
        .map(|(k, v)| (k.to_os_string(), v.map(std::ffi::OsStr::to_os_string)))
        .collect();

    for inherited in [
        "PATH",
        "HOME",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
    ] {
        assert!(
            !envs.contains_key(std::ffi::OsStr::new(inherited)),
            "{inherited} should neither be stripped from inherited env nor overridden"
        );
    }

    assert_eq!(envs.get(std::ffi::OsStr::new("NODE_OPTIONS")), Some(&None));
    assert_eq!(envs.get(std::ffi::OsStr::new("BASH_ENV")), Some(&None));
    assert_eq!(envs.get(std::ffi::OsStr::new("LD_PRELOAD")), None);
    assert_eq!(
        envs.get(std::ffi::OsStr::new("SAFE_VAR")),
        Some(&Some(std::ffi::OsString::from("ok")))
    );

    if cmd.as_std().get_program() == std::ffi::OsStr::new("systemd-run") {
        let args: Vec<std::ffi::OsString> =
            cmd.as_std().get_args().map(ToOwned::to_owned).collect();
        let kill_idx = args
            .iter()
            .position(|a| a == "--property=KillMode=control-group");
        let sep_idx = args.iter().position(|a| a == "--");
        assert!(
            matches!((kill_idx, sep_idx), (Some(k), Some(s)) if k < s),
            "expected --property=KillMode=control-group before -- in {args:?}"
        );
    }
}

#[test]
fn delete_transcript_removes_dangling_symlink() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("dangling-link")?;
    let dir = tmp.path().join("transcripts");
    fs::create_dir_all(&dir)?;
    let sid = SessionId::new();
    let link_path = transcript_path(&dir, sid);
    let missing_target = tmp.path().join("does-not-exist.jsonl");
    std::os::unix::fs::symlink(&missing_target, &link_path)?;
    assert!(fs::symlink_metadata(&link_path)?.file_type().is_symlink());
    delete_transcript(&dir, sid)?;
    assert!(fs::symlink_metadata(&link_path).is_err());
    Ok(())
}

#[test]
fn redact_sensitive_strips_ldap_and_smtp_userinfo() {
    let raw = "ldap://alice:s3cr3t@dir.internal:389 smtp://bob:mailpw@mail.example.com:587 sqlite://u:p@local.db";
    let clean = redact_sensitive(raw);
    assert!(!clean.contains("s3cr3t"));
    assert!(!clean.contains("mailpw"));
    assert!(clean.contains("ldap://[REDACTED]@dir.internal:389"));
    assert!(clean.contains("smtp://[REDACTED]@mail.example.com:587"));
    assert!(clean.contains("sqlite://[REDACTED]@local.db"));
}

#[tokio::test]
async fn gemini_wire_format_prompt_usage_and_load_replay() -> Result<(), Box<dyn std::error::Error>>
{
    let tmp = TempDir::new("gemini-wire")?;
    let script_path = tmp.path().join("mock-gemini.sh");
    let script = r#"#!/usr/bin/env bash
set -euo pipefail
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true,"promptCapabilities":{"image":true}}}}\n' "$id"
      ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"gem-1","modes":{"currentModeId":"default","availableModes":[{"id":"default","name":"Default"}]},"models":{"currentModelId":"gemini-2.5-pro","availableModels":[{"modelId":"gemini-2.5-pro","name":"Gemini 2.5 Pro"}]}}}\n' "$id"
      ;;
    *'"method":"session/prompt"'*)
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"thinking"}}}}\n'
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hello "}}}}\n'
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"world"}}}}\n'
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"t1","title":"edit","status":"in_progress","content":[{"type":"diff","path":"a.txt","oldText":"old","newText":"new"}]}}}\n'
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"completed"}}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn","usage":{"inputTokens":1200,"outputTokens":350,"totalTokens":1550}}}\n' "$id"
      ;;
    *'"method":"session/load"'*)
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"replayed user"}}}}\n'
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"replayed agent"}}}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"gem-1"}}\n' "$id"
      ;;
  esac
done
"#;
    fs::write(&script_path, script)?;
    let mut perms = fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    fs::set_permissions(&script_path, perms)?;

    let session_id = SessionId::new();
    let transcripts_dir = tmp.path().join("transcripts");

    let mut cmd1 = Command::new(&script_path);
    cmd1.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let args1 = AcpSpawnArgs {
        session_id,
        command: "gemini".to_owned(),
        cwd: tmp.path().to_path_buf(),
        env: HashMap::new(),
        args: vec!["--acp".to_owned()],
        transcripts_dir: transcripts_dir.clone(),
        resume_acp_session_id: None,
        fork_acp_session_id: None,
        default_model: None,
        default_mode: None,
        default_thought_level: None,
        auto_approve_tools: Vec::new(),
        notify_cb: None,
        on_exit: None,
    };
    let (handle1, warnings1) = AcpHandle::spawn_with_command(args1, cmd1).await?;
    assert!(warnings1.is_empty());
    let mut rx = handle1.subscribe();
    handle1.send_prompt("hi").await?;

    let mut saw_usage = false;
    let mut saw_turn_end = false;
    for _ in 0..20 {
        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await??;
        if ev.kind == "usage_update" {
            saw_usage = true;
        }
        if ev.kind == "turn_end" {
            saw_turn_end = true;
            break;
        }
    }
    assert!(saw_usage, "expected usage_update from PromptResponse.usage");
    assert!(saw_turn_end, "expected turn_end");
    let snap = handle1.snapshot().await;
    assert_eq!(snap.token_usage.input_tokens, Some(1200));
    assert_eq!(snap.token_usage.output_tokens, Some(350));
    assert_eq!(snap.token_usage.total_tokens, Some(1550));
    handle1.shutdown().await;

    let before_count = read_transcript_page(&transcripts_dir, session_id, None, 100)?
        .entries
        .len();
    assert!(before_count > 0);

    let mut cmd2 = Command::new(&script_path);
    cmd2.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let args2 = AcpSpawnArgs {
        session_id,
        command: "gemini".to_owned(),
        cwd: tmp.path().to_path_buf(),
        env: HashMap::new(),
        args: vec!["--acp".to_owned()],
        transcripts_dir: transcripts_dir.clone(),
        resume_acp_session_id: Some("gem-1".to_owned()),
        fork_acp_session_id: None,
        default_model: None,
        default_mode: None,
        default_thought_level: None,
        auto_approve_tools: Vec::new(),
        notify_cb: None,
        on_exit: None,
    };
    let (handle2, warnings2) = AcpHandle::spawn_with_command(args2, cmd2).await?;
    assert!(warnings2.is_empty());
    handle2.shutdown().await;

    let after_count = read_transcript_page(&transcripts_dir, session_id, None, 100)?
        .entries
        .len();
    assert_eq!(
        before_count, after_count,
        "session/load replay must not duplicate transcript entries"
    );
    Ok(())
}

#[tokio::test]
async fn agy_wire_format_config_options_and_usage_update() -> Result<(), Box<dyn std::error::Error>>
{
    let tmp = TempDir::new("agy-wire")?;
    let script_path = tmp.path().join("mock-agy.sh");
    let script = r#"#!/usr/bin/env bash
set -euo pipefail
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}\n' "$id"
      ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"agy-1","configOptions":[{"id":"thought_level","name":"Thought","currentValue":"low","options":[{"value":"low"},{"value":"high"}]}]}}\n' "$id"
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"plan","description":"Plan work"}]}}}\n'
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"usage_update","used":4096,"size":200000}}}\n'
      ;;
    *'"method":"session/set_config_option"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"configOptions":[{"id":"thought_level","name":"Thought","currentValue":"high","options":[{"value":"low"},{"value":"high"}]}]}}\n' "$id"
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
        session_id: SessionId::new(),
        command: "agy".to_owned(),
        cwd: tmp.path().to_path_buf(),
        env: HashMap::new(),
        args: vec!["acp".to_owned()],
        transcripts_dir: tmp.path().join("transcripts"),
        resume_acp_session_id: None,
        fork_acp_session_id: None,
        default_model: None,
        default_mode: None,
        default_thought_level: None,
        auto_approve_tools: Vec::new(),
        notify_cb: None,
        on_exit: None,
    };
    let (handle, warnings) = AcpHandle::spawn_with_command(args, cmd).await?;
    assert!(warnings.is_empty());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let snap = handle.snapshot().await;
        if snap.token_usage.total_tokens == Some(4096) && snap.available_commands.len() == 1 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for initial agy usage_update and available_commands_update"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    handle
        .apply_config(cockpit_acp::AcpConfigUpdate {
            config_id: Some("thought_level".to_owned()),
            value: Some("high".to_owned()),
            ..cockpit_acp::AcpConfigUpdate::default()
        })
        .await?;

    let snap = handle.snapshot().await;
    assert_eq!(snap.current_thought_level.as_deref(), Some("high"));
    assert_eq!(snap.token_usage.context_limit, Some(200_000));
    assert_eq!(snap.token_usage.total_tokens, Some(4096));
    assert_eq!(snap.token_usage.input_tokens, None);
    assert_eq!(snap.available_commands.len(), 1);
    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn acp_handle_spawn_rejects_empty_control_or_nul_command_and_args(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("spawn-validation")?;
    for (command, extra_args) in [
        ("   ", vec![]),
        ("agy\n--bad", vec![]),
        ("agy", vec!["--bad\0arg".to_owned()]),
    ] {
        let res = AcpHandle::spawn(AcpSpawnArgs {
            session_id: SessionId::new(),
            command: command.to_owned(),
            cwd: tmp.path().to_path_buf(),
            env: HashMap::new(),
            args: extra_args,
            transcripts_dir: tmp.path().join("transcripts"),
            resume_acp_session_id: None,
            fork_acp_session_id: None,
            default_model: None,
            default_mode: None,
            default_thought_level: None,
            auto_approve_tools: Vec::new(),
            notify_cb: None,
            on_exit: None,
        })
        .await;
        assert!(matches!(res, Err(AcpError::Protocol(_))));
    }
    Ok(())
}

#[test]
fn build_acp_command_preserves_custom_path_and_args() {
    let env = HashMap::new();
    let custom_args = vec!["--stdio".to_owned(), "--mode=fast".to_owned()];
    let cmd = build_acp_command("/opt/custom/my-acp", &custom_args, None, &env);
    let std_cmd = cmd.as_std();
    let program = std_cmd.get_program().to_string_lossy().into_owned();
    let argv: Vec<String> = std_cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if program == "systemd-run" {
        let sep = argv.iter().position(|a| a == "--");
        assert!(sep.is_some());
        let tail = sep.and_then(|idx| argv.get(idx + 1..));
        assert_eq!(
            tail,
            Some(
                ["/opt/custom/my-acp", "--stdio", "--mode=fast"]
                    .map(String::from)
                    .as_slice()
            )
        );
    } else {
        assert_eq!(program, "/opt/custom/my-acp");
        assert_eq!(argv, vec!["--stdio", "--mode=fast"]);
    }
}

async fn spawn_image_mock(
    tmp: &TempDir,
    image_cap: bool,
    capture_file: &Path,
) -> Result<AcpHandle, Box<dyn std::error::Error>> {
    let script_path = tmp.path().join(format!(
        "mock_img_{}.sh",
        if image_cap { "native" } else { "fallback" }
    ));
    let cap_str = if image_cap { "true" } else { "false" };
    let script = format!(
        r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":1,"agentCapabilities":{{"promptCapabilities":{{"image":{cap_str}}}}}}}}}\n' "$id"
      ;;
    *'"method":"session/new"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"sessionId":"img-sess-1"}}}}\n' "$id"
      ;;
    *'"method":"session/prompt"'*)
      printf '%s\n' "$line" >> "{}"
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"stopReason":"end_turn"}}}}\n' "$id"
      ;;
  esac
done
"#,
        capture_file.display()
    );
    fs::write(&script_path, script)?;
    let mut perms = fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    fs::set_permissions(&script_path, perms)?;

    let mut cmd = Command::new(&script_path);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let (handle, _warnings) = AcpHandle::spawn_with_command(
        AcpSpawnArgs {
            session_id: SessionId::new(),
            command: "mock-acp".to_owned(),
            cwd: tmp.path().to_path_buf(),
            env: HashMap::new(),
            args: Vec::new(),
            transcripts_dir: tmp.path().join("transcripts"),
            resume_acp_session_id: None,
            fork_acp_session_id: None,
            default_model: None,
            default_mode: None,
            default_thought_level: None,
            auto_approve_tools: Vec::new(),
            notify_cb: None,
            on_exit: None,
        },
        cmd,
    )
    .await?;
    Ok(handle)
}

#[tokio::test]
async fn send_prompt_with_images_native_mode_omits_base64_from_transcript_and_ring(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("img-native")?;
    let capture = tmp.path().join("prompt.jsonl");
    let handle = spawn_image_mock(&tmp, true, &capture).await?;
    let snap = handle.snapshot().await;
    assert!(snap.supports_image_prompt);

    let marker = "aVZCT1J3MEtHZ29BQUFBTlNVaEVVZ0FB";
    let img = AcpPromptImage {
        mime_type: "image/png".to_owned(),
        data_base64: marker.to_owned(),
        label: Some("board v1".to_owned()),
        path_fallback: Some("/tmp/board-v1.png".to_owned()),
    };
    handle.send_prompt_with_images("look", &[img]).await?;
    tokio::time::sleep(Duration::from_millis(120)).await;

    let sent = fs::read_to_string(&capture)?;
    assert!(sent.contains("\"type\":\"image\""), "sent={sent}");
    assert!(sent.contains(marker), "sent={sent}");

    let after = handle.snapshot().await;
    let user_ev = after
        .recent_events
        .iter()
        .find(|e| e.kind == "user_message")
        .ok_or("missing user_message event")?;
    let serialized = serde_json::to_string(&user_ev)?;
    assert!(!serialized.contains(marker), "base64 leaked into ring");
    assert!(serialized.contains("board v1"), "missing label in ring");

    let page = read_transcript_page(&tmp.path().join("transcripts"), after.session_id, None, 20)?;
    let tx_json = serde_json::to_string(&page)?;
    assert!(!tx_json.contains(marker), "base64 leaked into transcript");
    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn send_prompt_with_images_fallback_mode_and_missing_fallback_error(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("img-fallback")?;
    let capture = tmp.path().join("prompt.jsonl");
    let handle = spawn_image_mock(&tmp, false, &capture).await?;
    assert!(!handle.snapshot().await.supports_image_prompt);

    let no_fallback = AcpPromptImage {
        mime_type: "image/png".to_owned(),
        data_base64: "AAAA".to_owned(),
        label: Some("shot.png".to_owned()),
        path_fallback: None,
    };
    let err = handle.send_prompt_with_images("look", &[no_fallback]).await;
    assert!(matches!(err, Err(AcpError::InvalidConfig(_))));

    let with_fallback = AcpPromptImage {
        mime_type: "image/png".to_owned(),
        data_base64: "AAAA".to_owned(),
        label: Some("diagram.png".to_owned()),
        path_fallback: Some("/tmp/diagram.png".to_owned()),
    };
    handle
        .send_prompt_with_images("check", &[with_fallback])
        .await?;
    tokio::time::sleep(Duration::from_millis(120)).await;

    let sent = fs::read_to_string(&capture)?;
    assert!(
        sent.contains("[Attached diagram.png: /tmp/diagram.png]"),
        "sent={sent}"
    );
    assert!(!sent.contains("\"type\":\"image\""), "sent={sent}");
    handle.shutdown().await;
    Ok(())
}

async fn spawn_caps_mock(
    tmp: &TempDir,
    caps_json: &str,
) -> Result<AcpHandle, Box<dyn std::error::Error>> {
    let script_path = tmp.path().join("mock_caps.sh");
    let script = format!(
        r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":1,"agentCapabilities":{caps_json}}}}}\n' "$id"
      ;;
    *'"method":"session/new"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"sessionId":"cap-sess-1"}}}}\n' "$id"
      ;;
    *'"method":"session/list"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"sessions":[{{"sessionId":"s-1","title":"Demo Bearer secret123"}},{{"sessionId":"s-2","title":"Other"}}]}}}}\n' "$id"
      ;;
    *'"method":"session/load"'*)
      target=$(printf '%s' "$line" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"sessionId":"%s"}}}}\n' "$id" "$target"
      ;;
    *'"method":"session/prompt"'*)
      case "$line" in
        *'"text":"plan-and-flood"'*)
          printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"update":{{"sessionUpdate":"plan","entries":[{{"content":"step 1","status":"in_progress"}}]}}}}}}\n'
          i=1
          while [ "$i" -le 520 ]; do
            printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"chunk %d"}}}}}}}}\n' "$i"
            i=$((i + 1))
          done
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"stopReason":"end_turn"}}}}\n' "$id"
          ;;
        *'"text":"clear-plan"'*)
          printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"update":{{"sessionUpdate":"plan","entries":[]}}}}}}\n'
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"stopReason":"end_turn"}}}}\n' "$id"
          ;;
        *'"text":"slow"'*)
          sleep 0.4
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"stopReason":"end_turn"}}}}\n' "$id"
          ;;
        *)
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"stopReason":"end_turn"}}}}\n' "$id"
          ;;
      esac
      ;;
  esac
done
"#
    );
    fs::write(&script_path, script)?;
    let mut perms = fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    fs::set_permissions(&script_path, perms)?;

    let mut cmd = Command::new(&script_path);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let (handle, _warnings) = AcpHandle::spawn_with_command(
        AcpSpawnArgs {
            session_id: SessionId::new(),
            command: "mock-caps".to_owned(),
            cwd: tmp.path().to_path_buf(),
            env: HashMap::new(),
            args: Vec::new(),
            transcripts_dir: tmp.path().join("transcripts"),
            resume_acp_session_id: None,
            fork_acp_session_id: None,
            default_model: None,
            default_mode: None,
            default_thought_level: None,
            auto_approve_tools: Vec::new(),
            notify_cb: None,
            on_exit: None,
        },
        cmd,
    )
    .await?;
    Ok(handle)
}

#[tokio::test]
async fn capabilities_load_list_and_plan_cache_survives_eviction(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("caps-full")?;
    let handle = spawn_caps_mock(
        &tmp,
        r#"{"loadSession":true,"sessionCapabilities":{"list":{},"load":{}}}"#,
    )
    .await?;
    let snap = handle.snapshot().await;
    assert!(snap.supports_load_session);
    assert!(snap.supports_list_sessions);
    assert!(snap.latest_plan.is_none());

    let sessions_val = handle.list_agent_sessions().await?;
    let sessions_json = serde_json::to_string(&sessions_val)?;
    assert!(!sessions_json.contains("secret123"));
    assert!(sessions_json.contains("s-1"));

    handle.send_prompt("plan-and-flood").await?;
    for _ in 0..40 {
        let s = handle.snapshot().await;
        if s.status == "idle" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let after_flood = handle.snapshot().await;
    assert!(after_flood.latest_plan.is_some());
    assert!(after_flood.recent_events.iter().all(|e| e.kind != "plan"));

    handle.send_prompt("clear-plan").await?;
    for _ in 0..20 {
        let s = handle.snapshot().await;
        if s.status == "idle" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(handle.snapshot().await.latest_plan.is_none());

    let bad = handle.load_session("bad\nid".to_owned()).await;
    assert!(matches!(bad, Err(AcpError::InvalidConfig(_))));
    let empty = handle.load_session(String::new()).await;
    assert!(matches!(empty, Err(AcpError::InvalidConfig(_))));

    handle.send_prompt("slow").await?;
    let busy = handle.load_session("target-2".to_owned()).await;
    assert!(matches!(busy, Err(AcpError::Busy)));
    for _ in 0..30 {
        if handle.snapshot().await.status == "idle" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let loaded = handle.load_session("target-2".to_owned()).await?;
    assert_eq!(loaded, "target-2");
    let after_load = handle.snapshot().await;
    assert_eq!(after_load.acp_session_id, "target-2");
    assert!(after_load
        .recent_events
        .iter()
        .any(|e| e.kind == "session_loaded"));

    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn unsupported_capabilities_return_error() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("caps-none")?;
    let handle = spawn_caps_mock(&tmp, r#"{}"#).await?;
    let snap = handle.snapshot().await;
    assert!(!snap.supports_load_session);
    assert!(!snap.supports_list_sessions);

    assert!(matches!(
        handle.list_agent_sessions().await,
        Err(AcpError::UnsupportedCapability(_))
    ));
    assert!(matches!(
        handle.load_session("other-id".to_owned()).await,
        Err(AcpError::UnsupportedCapability(_))
    ));
    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn fork_capability_detection_and_rpc_and_transcript_copy(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("fork-supported")?;
    let script_path = tmp.path().join("mock-fork-agent.sh");
    let script = r#"#!/usr/bin/env bash
set -euo pipefail
while IFS= read -r line; do
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  if [ "$method" = "initialize" ]; then
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"fork":{}}}}}\n' "$id"
  elif [ "$method" = "session/new" ]; then
    printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"orig-1"}}\n' "$id"
  elif [ "$method" = "session/fork" ]; then
    sid=$(printf '%s' "$line" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
    printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"forked-from-%s"}}\n' "$id" "$sid"
  fi
done
"#;
    std::fs::write(&script_path, script)?;
    let mut perms = std::fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    std::fs::set_permissions(&script_path, perms)?;

    let transcripts_dir = tmp.path().join("transcripts");
    let orig_id = SessionId::new();
    let fork_id = SessionId::new();

    let mut cmd1 = Command::new(&script_path);
    cmd1.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (orig_handle, _) = AcpHandle::spawn_with_command(
        AcpSpawnArgs {
            session_id: orig_id,
            command: "mock-fork".to_owned(),
            cwd: tmp.path().to_path_buf(),
            env: HashMap::new(),
            args: Vec::new(),
            transcripts_dir: transcripts_dir.clone(),
            resume_acp_session_id: None,
            fork_acp_session_id: None,
            default_model: None,
            default_mode: None,
            default_thought_level: None,
            auto_approve_tools: Vec::new(),
            notify_cb: None,
            on_exit: None,
        },
        cmd1,
    )
    .await?;
    let orig_snap = orig_handle.snapshot().await;
    assert!(orig_snap.supports_fork_session);
    assert_eq!(orig_snap.acp_session_id, "orig-1");

    let mut store = cockpit_acp::TranscriptStore::open(&transcripts_dir, orig_id)?;
    store.append(cockpit_acp::TranscriptEntry {
        seq: 1,
        ts_ms: 1,
        kind: "user_message".to_owned(),
        payload: serde_json::json!({ "text": "hello before fork" }),
    })?;
    store.flush()?;
    let marker_seq = cockpit_acp::copy_transcript_with_fork_marker(
        &transcripts_dir,
        orig_id,
        fork_id,
        "Origin",
    )?;
    assert_eq!(marker_seq, 2);
    let page = cockpit_acp::read_transcript_page(&transcripts_dir, fork_id, None, 20)?;
    assert_eq!(page.entries.len(), 2);
    assert_eq!(
        page.entries.first().map(|e| e.kind.as_str()),
        Some("user_message")
    );
    let marker = page.entries.get(1).ok_or("missing marker entry")?;
    assert_eq!(marker.kind, "system_note");
    assert_eq!(
        marker.payload.get("text").and_then(|v| v.as_str()),
        Some("Forked from Origin")
    );

    let mut cmd2 = Command::new(&script_path);
    cmd2.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (fork_handle, _) = AcpHandle::spawn_with_command(
        AcpSpawnArgs {
            session_id: fork_id,
            command: "mock-fork".to_owned(),
            cwd: tmp.path().to_path_buf(),
            env: HashMap::new(),
            args: Vec::new(),
            transcripts_dir,
            resume_acp_session_id: None,
            fork_acp_session_id: Some("orig-1".to_owned()),
            default_model: None,
            default_mode: None,
            default_thought_level: None,
            auto_approve_tools: Vec::new(),
            notify_cb: None,
            on_exit: None,
        },
        cmd2,
    )
    .await?;
    let fork_snap = fork_handle.snapshot().await;
    assert!(fork_snap.supports_fork_session);
    assert_eq!(fork_snap.acp_session_id, "forked-from-orig-1");

    orig_handle.shutdown().await;
    fork_handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn fork_returns_unsupported_when_agent_omits_fork_capability(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("fork-unsupported")?;
    let script_path = tmp.path().join("mock-no-fork.sh");
    let script = r#"#!/usr/bin/env bash
set -euo pipefail
while IFS= read -r line; do
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  if [ "$method" = "initialize" ]; then
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{}}}\n' "$id"
  fi
done
"#;
    std::fs::write(&script_path, script)?;
    let mut perms = std::fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    std::fs::set_permissions(&script_path, perms)?;

    let mut cmd = Command::new(&script_path);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let res = AcpHandle::spawn_with_command(
        AcpSpawnArgs {
            session_id: SessionId::new(),
            command: "mock-no-fork".to_owned(),
            cwd: tmp.path().to_path_buf(),
            env: HashMap::new(),
            args: Vec::new(),
            transcripts_dir: tmp.path().join("transcripts"),
            resume_acp_session_id: None,
            fork_acp_session_id: Some("orig-1".to_owned()),
            default_model: None,
            default_mode: None,
            default_thought_level: None,
            auto_approve_tools: Vec::new(),
            notify_cb: None,
            on_exit: None,
        },
        cmd,
    )
    .await;
    assert!(matches!(res, Err(AcpError::UnsupportedCapability(_))));
    Ok(())
}

#[test]
fn copy_transcript_missing_source_and_symlink_rejection_and_redaction(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("fork-copy-edge")?;
    let transcripts_dir = tmp.path().join("transcripts");
    let missing_src = SessionId::new();
    let dst1 = SessionId::new();
    let marker_seq = cockpit_acp::copy_transcript_with_fork_marker(
        &transcripts_dir,
        missing_src,
        dst1,
        "Fresh\nLabel",
    )?;
    assert_eq!(marker_seq, 1);
    let page1 = cockpit_acp::read_transcript_page(&transcripts_dir, dst1, None, 10)?;
    assert_eq!(page1.entries.len(), 1);
    let marker = page1.entries.first().ok_or("missing marker")?;
    assert_eq!(
        marker
            .payload
            .get("forked_from_name")
            .and_then(serde_json::Value::as_str),
        Some("FreshLabel")
    );

    let sym_src = SessionId::new();
    let real_file = tmp.path().join("real.jsonl");
    fs::write(&real_file, "")?;
    std::os::unix::fs::symlink(
        &real_file,
        cockpit_acp::transcript_path(&transcripts_dir, sym_src),
    )?;
    let sym_res = cockpit_acp::copy_transcript_with_fork_marker(
        &transcripts_dir,
        sym_src,
        SessionId::new(),
        "Sym",
    );
    assert!(sym_res.is_err());

    let secret_src = SessionId::new();
    let secret_path = cockpit_acp::transcript_path(&transcripts_dir, secret_src);
    let raw_entry = serde_json::to_string(&cockpit_acp::TranscriptEntry {
        seq: 1,
        ts_ms: 1,
        kind: "user_message".to_owned(),
        payload: serde_json::json!({ "text": "Bearer topsecretvalue123" }),
    })?;
    fs::write(&secret_path, format!("{raw_entry}\n"))?;
    let secret_dst = SessionId::new();
    let _ = cockpit_acp::copy_transcript_with_fork_marker(
        &transcripts_dir,
        secret_src,
        secret_dst,
        "SecretSrc",
    )?;
    let copied = fs::read_to_string(cockpit_acp::transcript_path(&transcripts_dir, secret_dst))?;
    assert!(!copied.contains("topsecretvalue123"));
    Ok(())
}

#[tokio::test]
async fn fork_rejects_empty_session_id_from_agent() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("fork-empty-sid")?;
    let script_path = tmp.path().join("mock-empty-fork.sh");
    let script = r#"#!/usr/bin/env bash
set -euo pipefail
while IFS= read -r line; do
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  if [ "$method" = "initialize" ]; then
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"fork":{}}}}}\n' "$id"
  elif [ "$method" = "session/fork" ]; then
    printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"   "}}\n' "$id"
  fi
done
"#;
    std::fs::write(&script_path, script)?;
    let mut perms = std::fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    std::fs::set_permissions(&script_path, perms)?;

    let mut cmd = Command::new(&script_path);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let res = AcpHandle::spawn_with_command(
        AcpSpawnArgs {
            session_id: SessionId::new(),
            command: "mock-empty-fork".to_owned(),
            cwd: tmp.path().to_path_buf(),
            env: HashMap::new(),
            args: Vec::new(),
            transcripts_dir: tmp.path().join("transcripts"),
            resume_acp_session_id: None,
            fork_acp_session_id: Some("orig-1".to_owned()),
            default_model: None,
            default_mode: None,
            default_thought_level: None,
            auto_approve_tools: Vec::new(),
            notify_cb: None,
            on_exit: None,
        },
        cmd,
    )
    .await;
    assert!(matches!(res, Err(AcpError::Protocol(_))));
    Ok(())
}

#[tokio::test]
async fn checkpoint_fork_guard_blocks_prompts_and_prompt_blocks_fork(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("checkpoint-guard")?;
    let script_path = tmp.path().join("mock-guard.sh");
    let script = r#"#!/usr/bin/env bash
set -euo pipefail
while IFS= read -r line; do
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  if [ "$method" = "initialize" ]; then
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{}}}\n' "$id"
  elif [ "$method" = "session/new" ]; then
    printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"guard-1"}}\n' "$id"
  elif [ "$method" = "session/prompt" ]; then
    sleep 0.25
    printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id"
  fi
done
"#;
    std::fs::write(&script_path, script)?;
    let mut perms = std::fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    std::fs::set_permissions(&script_path, perms)?;

    let mut cmd = Command::new(&script_path);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (handle, _) = AcpHandle::spawn_with_command(
        AcpSpawnArgs {
            session_id: SessionId::new(),
            command: "mock-guard".to_owned(),
            cwd: tmp.path().to_path_buf(),
            env: HashMap::new(),
            args: Vec::new(),
            transcripts_dir: tmp.path().join("transcripts"),
            resume_acp_session_id: None,
            fork_acp_session_id: None,
            default_model: None,
            default_mode: None,
            default_thought_level: None,
            auto_approve_tools: Vec::new(),
            notify_cb: None,
            on_exit: None,
        },
        cmd,
    )
    .await?;

    let guard = handle.try_begin_checkpoint_fork().await?;
    assert!(matches!(
        handle.send_prompt("blocked").await,
        Err(AcpError::Busy)
    ));
    assert!(matches!(
        handle.try_begin_checkpoint_fork().await,
        Err(AcpError::Busy)
    ));
    drop(guard);

    handle.send_prompt("allowed").await?;
    assert!(matches!(
        handle.try_begin_checkpoint_fork().await,
        Err(AcpError::Busy)
    ));
    handle.shutdown().await;
    Ok(())
}

#[test]
fn copy_transcript_oversized_source_keeps_contiguous_prefix_and_marker(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("fork-oversized-prefix")?;
    let transcripts_dir = tmp.path().join("transcripts");
    let src_id = SessionId::new();
    let dst_id = SessionId::new();
    let src_path = cockpit_acp::transcript_path(&transcripts_dir, src_id);
    std::fs::create_dir_all(&transcripts_dir)?;

    let big_text = "x".repeat(600 * 1024);
    let mut written = 0_usize;
    let mut seq = 0_u64;
    let mut raw = String::new();
    while written <= cockpit_acp::MAX_TRANSCRIPT_BYTES as usize {
        seq = seq.saturating_add(1);
        let text = if seq == 18 { "tiny" } else { big_text.as_str() };
        let line = serde_json::to_string(&cockpit_acp::TranscriptEntry {
            seq,
            ts_ms: seq,
            kind: "assistant_message".to_owned(),
            payload: serde_json::json!({ "text": text }),
        })?;
        raw.push_str(&line);
        raw.push('\n');
        written = written.saturating_add(line.len().saturating_add(1));
    }
    std::fs::write(&src_path, raw)?;

    let marker_seq =
        cockpit_acp::copy_transcript_with_fork_marker(&transcripts_dir, src_id, dst_id, "Big")?;
    let dst_path = cockpit_acp::transcript_path(&transcripts_dir, dst_id);
    let dst_meta = std::fs::metadata(&dst_path)?;
    assert!(dst_meta.len() <= cockpit_acp::MAX_TRANSCRIPT_BYTES);

    let dst_text = std::fs::read_to_string(&dst_path)?;
    let mut entries = Vec::new();
    for line in dst_text.lines() {
        entries.push(serde_json::from_str::<cockpit_acp::TranscriptEntry>(line)?);
    }
    assert!(entries.len() >= 2);
    let last = entries.pop().ok_or("missing marker")?;
    assert_eq!(last.kind, "system_note");
    assert_eq!(last.seq, marker_seq);
    for (idx, entry) in entries.iter().enumerate() {
        assert_eq!(entry.seq, u64::try_from(idx.saturating_add(1))?);
    }
    Ok(())
}

#[tokio::test]
async fn spawn_shuts_down_child_when_init_session_fails() -> Result<(), Box<dyn std::error::Error>>
{
    let tmp = TempDir::new("init-fail-shutdown")?;
    let pid_file = tmp.path().join("child.pid");
    let script_path = tmp.path().join("mock-init-fail.sh");
    let script = format!(
        r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$$" > "{}"
while IFS= read -r line; do
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  if [ "$method" = "initialize" ]; then
    printf '{{"jsonrpc":"2.0","id":%s,"error":{{"code":-32000,"message":"init failed"}}}}\n' "$id"
  fi
done
"#,
        pid_file.display()
    );
    std::fs::write(&script_path, script)?;
    let mut perms = std::fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    std::fs::set_permissions(&script_path, perms)?;

    let mut cmd = Command::new(&script_path);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let result = AcpHandle::spawn_with_command(
        AcpSpawnArgs {
            session_id: SessionId::new(),
            command: "mock-init-fail".to_owned(),
            cwd: tmp.path().to_path_buf(),
            env: HashMap::new(),
            args: Vec::new(),
            transcripts_dir: tmp.path().join("transcripts"),
            resume_acp_session_id: None,
            fork_acp_session_id: None,
            default_model: None,
            default_mode: None,
            default_thought_level: None,
            auto_approve_tools: Vec::new(),
            notify_cb: None,
            on_exit: None,
        },
        cmd,
    )
    .await;
    assert!(result.is_err());

    let pid_raw = std::fs::read_to_string(&pid_file)?;
    let pid = pid_raw.trim();
    assert!(!pid.is_empty());
    let mut alive = true;
    for _ in 0..20 {
        if !Path::new(&format!("/proc/{pid}")).exists() {
            alive = false;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !alive,
        "mock child process {pid} was leaked after init failure"
    );
    Ok(())
}

#[tokio::test]
async fn spawn_shuts_down_child_when_future_is_cancelled_during_init(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("init-cancel-shutdown")?;
    let pid_file = tmp.path().join("child.pid");
    let script_path = tmp.path().join("mock-init-hang.sh");
    let script = format!(
        r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$$" > "{}"
while IFS= read -r _line; do
  sleep 10
done
"#,
        pid_file.display()
    );
    std::fs::write(&script_path, script)?;
    let mut perms = std::fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o700);
    std::fs::set_permissions(&script_path, perms)?;

    let mut cmd = Command::new(&script_path);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let res = tokio::time::timeout(
        Duration::from_millis(150),
        AcpHandle::spawn_with_command(
            AcpSpawnArgs {
                session_id: SessionId::new(),
                command: "mock-init-hang".to_owned(),
                cwd: tmp.path().to_path_buf(),
                env: HashMap::new(),
                args: Vec::new(),
                transcripts_dir: tmp.path().join("transcripts"),
                resume_acp_session_id: None,
                fork_acp_session_id: None,
                default_model: None,
                default_mode: None,
                default_thought_level: None,
                auto_approve_tools: Vec::new(),
                notify_cb: None,
                on_exit: None,
            },
            cmd,
        ),
    )
    .await;
    assert!(res.is_err());

    let pid_raw = std::fs::read_to_string(&pid_file)?;
    let pid = pid_raw.trim();
    assert!(!pid.is_empty());
    let mut alive = true;
    for _ in 0..120 {
        if !Path::new(&format!("/proc/{pid}")).exists() {
            alive = false;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !alive,
        "mock child process {pid} was leaked after init future cancellation"
    );
    Ok(())
}

#[tokio::test]
async fn orphaned_pending_permission_is_cancelled_on_turn_end(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("orphan-perm-turn-end")?;
    let script_path = tmp.path().join("mock_orphan_perm.sh");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id"
      ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"remote-orphan-1"}}\n' "$id"
      ;;
    *'"method":"session/prompt"'*)
      printf '{"jsonrpc":"2.0","id":901,"method":"session/request_permission","params":{"toolCall":{"title":"Run ls"},"options":[{"optionId":"allow_once","name":"Allow"},{"optionId":"deny","name":"Deny"}]}}\n'
      sleep 0.1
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
        session_id: SessionId::new(),
        command: "agy".to_owned(),
        cwd: tmp.path().to_path_buf(),
        env: HashMap::new(),
        args: vec!["acp".to_owned()],
        transcripts_dir: tmp.path().join("transcripts"),
        resume_acp_session_id: None,
        fork_acp_session_id: None,
        default_model: None,
        default_mode: None,
        default_thought_level: None,
        auto_approve_tools: Vec::new(),
        notify_cb: None,
        on_exit: None,
    };

    let (handle, _) = AcpHandle::spawn_with_command(args, cmd).await?;
    handle.send_prompt("trigger orphan permission").await?;

    let mut cleared_after_turn_end = false;
    for _ in 0..80 {
        let snap = handle.snapshot().await;
        let saw_turn_end = snap.recent_events.iter().any(|e| e.kind == "turn_end");
        let saw_cancelled = snap.recent_events.iter().any(|e| {
            e.kind == "permission_resolved"
                && e.payload.get("outcome").and_then(|v| v.as_str()) == Some("cancelled")
        });
        if saw_turn_end && saw_cancelled && snap.pending_permissions.is_empty() {
            cleared_after_turn_end = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert!(
        cleared_after_turn_end,
        "expected orphaned pending permission to be cancelled when turn ended"
    );
    handle.shutdown().await;
    Ok(())
}
