use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cockpit_core::{AcpLifecycleSignal, SessionId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex};
use uuid::Uuid;

use crate::process::{build_acp_command, AcpChildProcess};
use crate::protocol::{
    initialize_params, parse_incoming_line, permission_cancelled_result,
    permission_selected_result, read_bounded_line, redact_json_value, redact_sensitive,
    session_cancel_params, session_list_params, session_load_params, session_new_params,
    session_prompt_params, session_set_config_option_params, session_set_mode_params,
    session_set_model_params, AcpPromptImage, BoundedLine, IncomingMessage, JsonRpcError,
    JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, MAX_INCOMING_LINE_BYTES,
    MAX_PROMPT_IMAGES,
};
use crate::transcript::{TranscriptEntry, TranscriptStore};

const CONTROL_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const PERMISSION_TIMEOUT: Duration = Duration::from_secs(600);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const STDIN_LOCK_TIMEOUT: Duration = Duration::from_millis(500);
const SHUTDOWN_WAIT_TIMEOUT: Duration = Duration::from_secs(4);
const READER_CHANNEL_CAPACITY: usize = 256;
const BROADCAST_CAPACITY: usize = 256;
const MAX_PENDING_PERMISSIONS: usize = 16;
const MAX_METADATA_ITEMS: usize = 128;
const MAX_RING_EVENTS: usize = 512;
const MAX_RING_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHUNK_BYTES: usize = 64 * 1024;

static NEXT_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Error)]
pub enum AcpError {
    #[error("acp session not found")]
    NotFound,
    #[error("a prompt is already in flight")]
    Busy,
    #[error("permission request not found or already resolved")]
    PermissionNotFound,
    #[error("invalid permission option id")]
    InvalidPermissionOption,
    #[error("invalid acp configuration: {0}")]
    InvalidConfig(String),
    #[error("maximum live acp sessions reached ({0})")]
    LimitReached(usize),
    #[error("acp capability not supported: {0}")]
    UnsupportedCapability(String),
    #[error("acp session already closed")]
    AlreadyClosed,
    #[error("acp protocol error: {0}")]
    Protocol(String),
    #[error("acp io error: {0}")]
    Io(String),
    #[error("acp rpc timed out: {0}")]
    Timeout(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpEvent {
    pub seq: u64,
    pub ts_ms: u64,
    pub kind: String,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionOptionView {
    pub option_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPermissionView {
    pub id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<Value>,
    pub options: Vec<PermissionOptionView>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub context_limit: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpCapabilities {
    pub supports_image_prompt: bool,
    pub supports_load_session: bool,
    pub supports_list_sessions: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpSnapshot {
    pub session_id: SessionId,
    pub acp_session_id: String,
    pub command: String,
    pub status: String,
    pub current_model: Option<String>,
    pub available_models: Vec<Value>,
    pub current_mode: Option<String>,
    pub available_modes: Vec<Value>,
    pub current_thought_level: Option<String>,
    pub config_options: Vec<Value>,
    pub available_commands: Vec<Value>,
    pub token_usage: TokenUsage,
    pub supports_image_prompt: bool,
    pub supports_load_session: bool,
    pub supports_list_sessions: bool,
    pub latest_plan: Option<Value>,
    pub pending_permissions: Vec<PendingPermissionView>,
    pub recent_events: Vec<AcpEvent>,
    pub last_seq: u64,
    pub stderr_tail: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum PermissionReply {
    Selected { option_id: String },
    Cancelled,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct AcpConfigUpdate {
    pub model_id: Option<String>,
    pub mode_id: Option<String>,
    pub config_id: Option<String>,
    pub value: Option<String>,
}

#[derive(Debug, Clone)]
pub enum AcpNotifyEvent {
    Lifecycle {
        session_id: SessionId,
        signal: AcpLifecycleSignal,
    },
    PermissionRequested {
        session_id: SessionId,
        permission_id: Uuid,
        title: String,
    },
    ResumeIdUpdated {
        session_id: SessionId,
        acp_session_id: String,
    },
}

pub type AcpNotifyCallback = Arc<dyn Fn(AcpNotifyEvent) + Send + Sync>;
pub type AcpExitCallback = Arc<dyn Fn(SessionId, u64) + Send + Sync>;

enum DispatcherMsg {
    Incoming(IncomingMessage),
    EndLoadReplay {
        epoch: u64,
        discard_ring: bool,
        ack: oneshot::Sender<()>,
    },
    StdoutEof,
}

struct PendingPermission {
    rpc_id: Value,
    view: PendingPermissionView,
    allowed_option_ids: Vec<String>,
    created_at: tokio::time::Instant,
}

struct SharedState {
    session_id: SessionId,
    acp_session_id: String,
    command: String,
    cwd: String,
    status: String,
    current_model: Option<String>,
    available_models: Vec<Value>,
    current_mode: Option<String>,
    available_modes: Vec<Value>,
    current_thought_level: Option<String>,
    config_options: Vec<Value>,
    available_commands: Vec<Value>,
    token_usage: TokenUsage,
    supports_image_prompt: bool,
    supports_load_session: bool,
    supports_list_sessions: bool,
    latest_plan: Option<Value>,
    pending_permissions: HashMap<Uuid, PendingPermission>,
    ring: VecDeque<(AcpEvent, usize)>,
    ring_bytes: usize,
    next_seq: u64,
    warnings: Vec<String>,
    replaying_load: bool,
    load_epoch: u64,
    load_in_flight: bool,
    prompt_in_flight: bool,
    closed: bool,
}

impl SharedState {
    fn new(
        session_id: SessionId,
        command: String,
        cwd: String,
        start_seq: u64,
        warnings: Vec<String>,
    ) -> Self {
        Self {
            session_id,
            acp_session_id: String::new(),
            command,
            cwd,
            status: "idle".to_owned(),
            current_model: None,
            available_models: Vec::new(),
            current_mode: None,
            available_modes: Vec::new(),
            current_thought_level: None,
            config_options: Vec::new(),
            available_commands: Vec::new(),
            token_usage: TokenUsage::default(),
            supports_image_prompt: false,
            supports_load_session: false,
            supports_list_sessions: false,
            latest_plan: None,
            pending_permissions: HashMap::new(),
            ring: VecDeque::new(),
            ring_bytes: 0,
            next_seq: start_seq.saturating_add(1),
            warnings,
            replaying_load: false,
            load_epoch: 0,
            load_in_flight: false,
            prompt_in_flight: false,
            closed: false,
        }
    }

    fn push_event(
        &mut self,
        kind: impl Into<String>,
        mut payload: Value,
        broadcast_tx: &broadcast::Sender<AcpEvent>,
        transcript: &mut Option<TranscriptStore>,
    ) -> AcpEvent {
        redact_json_value(&mut payload);
        let serialized_len = serde_json::to_string(&payload)
            .map(|s| s.len())
            .unwrap_or(0);
        if serialized_len > MAX_CHUNK_BYTES {
            let truncated = payload
                .get("content")
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str)
                .map(|s| s.chars().take(MAX_CHUNK_BYTES / 2).collect::<String>());
            payload = match truncated {
                Some(short) => {
                    json!({ "content": { "type": "text", "text": short }, "truncated": true })
                }
                None => json!({ "truncated": true, "original_bytes": serialized_len }),
            };
        }
        let seq = self.next_seq;
        self.next_seq = seq.saturating_add(1);
        let event = AcpEvent {
            seq,
            ts_ms: now_ms(),
            kind: kind.into(),
            payload,
        };
        let approx_bytes = serde_json::to_string(&event).map(|s| s.len()).unwrap_or(64);
        while self.ring.len() >= MAX_RING_EVENTS
            || self.ring_bytes.saturating_add(approx_bytes) > MAX_RING_BYTES
        {
            if let Some((_, old_len)) = self.ring.pop_front() {
                self.ring_bytes = self.ring_bytes.saturating_sub(old_len);
            } else {
                break;
            }
        }
        self.ring_bytes = self.ring_bytes.saturating_add(approx_bytes);
        self.ring.push_back((event.clone(), approx_bytes));
        let _ = broadcast_tx.send(event.clone());
        if !self.replaying_load {
            if let Some(store) = transcript.as_mut() {
                let _ = store.append(TranscriptEntry {
                    seq: event.seq,
                    ts_ms: event.ts_ms,
                    kind: event.kind.clone(),
                    payload: event.payload.clone(),
                });
            }
        }
        event
    }

    fn snapshot(&self, stderr_tail: Vec<String>) -> AcpSnapshot {
        AcpSnapshot {
            session_id: self.session_id,
            acp_session_id: self.acp_session_id.clone(),
            command: self.command.clone(),
            status: self.status.clone(),
            current_model: self.current_model.clone(),
            available_models: self.available_models.clone(),
            current_mode: self.current_mode.clone(),
            available_modes: self.available_modes.clone(),
            current_thought_level: self.current_thought_level.clone(),
            config_options: self.config_options.clone(),
            available_commands: self.available_commands.clone(),
            token_usage: self.token_usage.clone(),
            supports_image_prompt: self.supports_image_prompt,
            supports_load_session: self.supports_load_session,
            supports_list_sessions: self.supports_list_sessions,
            latest_plan: self.latest_plan.clone(),
            pending_permissions: self
                .pending_permissions
                .values()
                .map(|p| p.view.clone())
                .collect(),
            recent_events: self.ring.iter().map(|(e, _)| e.clone()).collect(),
            last_seq: self.next_seq.saturating_sub(1),
            stderr_tail,
            warnings: self.warnings.clone(),
        }
    }

    fn events_after_with_gap(&self, after_seq: u64) -> (Vec<AcpEvent>, bool) {
        let gap = match self.ring.front() {
            Some((first, _)) => first.seq > after_seq.saturating_add(1),
            None => self.next_seq > after_seq.saturating_add(1),
        };
        let events = self
            .ring
            .iter()
            .filter(|(e, _)| e.seq > after_seq)
            .map(|(e, _)| e.clone())
            .collect();
        (events, gap)
    }
}

pub struct AcpSpawnArgs {
    pub session_id: SessionId,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: HashMap<String, String>,
    pub resume_acp_session_id: Option<String>,
    pub transcripts_dir: PathBuf,
    pub notify_cb: Option<AcpNotifyCallback>,
    pub on_exit: Option<AcpExitCallback>,
    pub default_model: Option<String>,
    pub default_mode: Option<String>,
    pub default_thought_level: Option<String>,
}

type PendingRpcMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, JsonRpcError>>>>>;

#[derive(Clone)]
pub struct AcpHandle {
    session_id: SessionId,
    instance_id: u64,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    next_id: Arc<Mutex<u64>>,
    pending_rpcs: PendingRpcMap,
    shared: Arc<Mutex<SharedState>>,
    transcript: Arc<Mutex<Option<TranscriptStore>>>,
    broadcast_tx: broadcast::Sender<AcpEvent>,
    reader_tx: mpsc::Sender<DispatcherMsg>,
    stderr_ring: Arc<Mutex<VecDeque<String>>>,
    notify_cb: Option<AcpNotifyCallback>,
    on_exit: Option<AcpExitCallback>,
    shutdown_tx: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    done_rx: watch::Receiver<bool>,
}

impl AcpHandle {
    pub async fn spawn(args: AcpSpawnArgs) -> Result<(Self, Vec<String>), AcpError> {
        if args.command.trim().is_empty()
            || args.command.chars().any(char::is_control)
            || args.args.iter().any(|a| a.contains('\0'))
        {
            return Err(AcpError::Protocol("invalid ACP command or args".to_owned()));
        }
        let cmd = build_acp_command(
            &args.command,
            &args.args,
            Some(args.cwd.as_path()),
            &args.env,
        );
        Self::spawn_with_command(args, cmd).await
    }

    pub async fn spawn_with_command(
        args: AcpSpawnArgs,
        cmd: tokio::process::Command,
    ) -> Result<(Self, Vec<String>), AcpError> {
        let (proc, stdin, stdout) = AcpChildProcess::spawn(cmd).map_err(AcpError::Io)?;
        let stderr_ring = Arc::clone(&proc.stderr_ring);
        let store = TranscriptStore::open(&args.transcripts_dir, args.session_id)
            .map_err(|e| AcpError::Io(e.to_string()))?;
        let start_seq = store.last_seq();

        let cwd_str = args.cwd.to_string_lossy().into_owned();
        let (broadcast_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let shared = Arc::new(Mutex::new(SharedState::new(
            args.session_id,
            args.command,
            cwd_str.clone(),
            start_seq,
            Vec::new(),
        )));
        let transcript = Arc::new(Mutex::new(Some(store)));
        let stdin_arc = Arc::new(Mutex::new(Some(stdin)));
        let next_id = Arc::new(Mutex::new(1_u64));
        let pending_rpcs: PendingRpcMap = Arc::new(Mutex::new(HashMap::new()));
        let (reader_tx, reader_rx) = mpsc::channel::<DispatcherMsg>(READER_CHANNEL_CAPACITY);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let (done_tx, done_rx) = watch::channel(false);
        let instance_id = NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);

        let handle = Self {
            session_id: args.session_id,
            instance_id,
            stdin: stdin_arc,
            next_id,
            pending_rpcs: Arc::clone(&pending_rpcs),
            shared: Arc::clone(&shared),
            transcript: Arc::clone(&transcript),
            broadcast_tx: broadcast_tx.clone(),
            reader_tx: reader_tx.clone(),
            stderr_ring,
            notify_cb: args.notify_cb.clone(),
            on_exit: args.on_exit.clone(),
            shutdown_tx: Arc::new(Mutex::new(Some(shutdown_tx))),
            done_rx,
        };

        let mut dispatch_handle = handle.clone();
        dispatch_handle.shutdown_tx = Arc::new(Mutex::new(None));

        spawn_stdout_reader(stdout, pending_rpcs, reader_tx.clone());
        spawn_dispatcher(dispatch_handle, reader_rx, shutdown_rx, done_tx, proc);

        let init_val = match handle
            .control_rpc("initialize", Some(initialize_params()))
            .await
        {
            Ok(val) => val,
            Err(err) => {
                handle.shutdown().await;
                return Err(err);
            }
        };
        let caps = init_val.get("agentCapabilities");
        let supports_image_prompt = caps
            .and_then(|c| c.get("promptCapabilities"))
            .and_then(|p| p.get("image"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let session_caps = caps.and_then(|c| {
            c.get("sessionCapabilities")
                .or_else(|| c.get("session_capabilities"))
        });
        let supports_load_session = caps
            .and_then(|c| c.get("loadSession").or_else(|| c.get("load_session")))
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || session_caps
                .and_then(|sc| sc.get("load"))
                .is_some_and(|v| !matches!(v, Value::Null | Value::Bool(false)));
        let supports_list_sessions = session_caps
            .and_then(|sc| sc.get("list"))
            .is_some_and(|v| !matches!(v, Value::Null | Value::Bool(false)));
        {
            let mut guard = handle.shared.lock().await;
            guard.supports_image_prompt = supports_image_prompt;
            guard.supports_load_session = supports_load_session;
            guard.supports_list_sessions = supports_list_sessions;
        }

        let mut warnings = Vec::new();
        let acp_session_id = if let Some(prev_id) = args
            .resume_acp_session_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            let epoch = {
                let mut guard = handle.shared.lock().await;
                guard.load_epoch = guard.load_epoch.saturating_add(1);
                guard.replaying_load = true;
                guard.load_epoch
            };
            let load_res = handle
                .control_rpc("session/load", Some(session_load_params(prev_id, &cwd_str)))
                .await;
            let (ack_tx, ack_rx) = oneshot::channel();
            let discard_ring = load_res.is_err();
            let sent = reader_tx
                .send(DispatcherMsg::EndLoadReplay {
                    epoch,
                    discard_ring,
                    ack: ack_tx,
                })
                .await
                .is_ok();
            let acked = if sent {
                tokio::time::timeout(Duration::from_secs(2), ack_rx)
                    .await
                    .is_ok()
            } else {
                false
            };
            if !acked {
                let mut guard = handle.shared.lock().await;
                if guard.load_epoch == epoch {
                    guard.load_epoch = guard.load_epoch.saturating_add(1);
                    guard.replaying_load = false;
                    if discard_ring {
                        guard.ring.clear();
                        guard.ring_bytes = 0;
                    }
                }
            }
            match load_res {
                Ok(val) => {
                    handle.ingest_session_metadata(&val).await;
                    prev_id.to_owned()
                }
                Err(load_err) => {
                    warnings.push(format!(
                        "session/load failed ({}), started a new ACP session",
                        redact_sensitive(&load_err.to_string())
                    ));
                    let new_val = match handle
                        .control_rpc("session/new", Some(session_new_params(&cwd_str)))
                        .await
                    {
                        Ok(val) => val,
                        Err(err) => {
                            handle.shutdown().await;
                            return Err(err);
                        }
                    };
                    handle.ingest_session_metadata(&new_val).await;
                    match new_val.get("sessionId").and_then(Value::as_str) {
                        Some(sid) => sid.to_owned(),
                        None => {
                            handle.shutdown().await;
                            return Err(AcpError::Protocol("missing sessionId".to_owned()));
                        }
                    }
                }
            }
        } else {
            let new_val = match handle
                .control_rpc("session/new", Some(session_new_params(&cwd_str)))
                .await
            {
                Ok(val) => val,
                Err(err) => {
                    handle.shutdown().await;
                    return Err(err);
                }
            };
            handle.ingest_session_metadata(&new_val).await;
            match new_val.get("sessionId").and_then(Value::as_str) {
                Some(sid) => sid.to_owned(),
                None => {
                    handle.shutdown().await;
                    return Err(AcpError::Protocol("missing sessionId".to_owned()));
                }
            }
        };

        {
            let mut guard = handle.shared.lock().await;
            guard.acp_session_id = acp_session_id.clone();
            guard.warnings = warnings.clone();
            if let Some(cb) = &handle.notify_cb {
                cb(AcpNotifyEvent::ResumeIdUpdated {
                    session_id: handle.session_id,
                    acp_session_id,
                });
            }
        }

        if let Some(model_id) = args.default_model.filter(|s| !s.trim().is_empty()) {
            let _ = handle
                .apply_config(AcpConfigUpdate {
                    model_id: Some(model_id),
                    ..AcpConfigUpdate::default()
                })
                .await;
        }
        if let Some(mode_id) = args.default_mode.filter(|s| !s.trim().is_empty()) {
            let _ = handle
                .apply_config(AcpConfigUpdate {
                    mode_id: Some(mode_id),
                    ..AcpConfigUpdate::default()
                })
                .await;
        }
        if let Some(level) = args.default_thought_level.filter(|s| !s.trim().is_empty()) {
            let _ = handle
                .apply_config(AcpConfigUpdate {
                    config_id: Some("thought_level".to_owned()),
                    value: Some(level),
                    ..AcpConfigUpdate::default()
                })
                .await;
        }

        Ok((handle, warnings))
    }

    #[must_use]
    pub const fn session_id(&self) -> SessionId {
        self.session_id
    }

    #[must_use]
    pub const fn instance_id(&self) -> u64 {
        self.instance_id
    }

    pub async fn is_closed(&self) -> bool {
        self.shared.lock().await.closed
    }

    pub async fn mark_transcript_deleted(&self) {
        let mut t_guard = self.transcript.lock().await;
        if let Some(store) = t_guard.as_mut() {
            store.mark_deleted();
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AcpEvent> {
        self.broadcast_tx.subscribe()
    }

    pub async fn snapshot(&self) -> AcpSnapshot {
        let stderr_tail = {
            let ring = self.stderr_ring.lock().await;
            ring.iter().cloned().collect()
        };
        let guard = self.shared.lock().await;
        guard.snapshot(stderr_tail)
    }

    pub async fn events_after(&self, after_seq: u64) -> Vec<AcpEvent> {
        let guard = self.shared.lock().await;
        guard.events_after_with_gap(after_seq).0
    }

    pub async fn events_after_with_gap(&self, after_seq: u64) -> (Vec<AcpEvent>, bool) {
        let guard = self.shared.lock().await;
        guard.events_after_with_gap(after_seq)
    }

    pub async fn send_prompt(&self, text: &str) -> Result<(), AcpError> {
        self.send_prompt_with_images(text, &[]).await
    }

    pub async fn send_prompt_with_images(
        &self,
        text: &str,
        images: &[AcpPromptImage],
    ) -> Result<(), AcpError> {
        if images.len() > MAX_PROMPT_IMAGES {
            return Err(AcpError::InvalidConfig(format!(
                "at most {MAX_PROMPT_IMAGES} images allowed per prompt"
            )));
        }
        if text.trim().is_empty() && images.is_empty() {
            return Err(AcpError::InvalidConfig(
                "prompt must contain text or at least one image".to_owned(),
            ));
        }

        let params = {
            let mut guard = self.shared.lock().await;
            if guard.closed {
                return Err(AcpError::AlreadyClosed);
            }
            if guard.prompt_in_flight || guard.load_in_flight {
                return Err(AcpError::Busy);
            }
            let params = session_prompt_params(
                &guard.acp_session_id,
                text,
                images,
                guard.supports_image_prompt,
            )
            .map_err(AcpError::InvalidConfig)?;

            guard.prompt_in_flight = true;
            guard.status = "working".to_owned();
            let mut user_payload = json!({
                "content": { "type": "text", "text": text }
            });
            if !images.is_empty() {
                let meta: Vec<Value> = images
                    .iter()
                    .map(|img| {
                        let mut obj = json!({ "mimeType": img.mime_type });
                        if let Some(label) = img.label.as_deref().filter(|l| !l.is_empty()) {
                            if let Some(map) = obj.as_object_mut() {
                                map.insert("label".to_owned(), Value::String(label.to_owned()));
                            }
                        }
                        obj
                    })
                    .collect();
                if let Some(map) = user_payload.as_object_mut() {
                    map.insert("images".to_owned(), Value::Array(meta));
                }
            }
            {
                let mut t_guard = self.transcript.lock().await;
                guard.push_event(
                    "user_message",
                    user_payload,
                    &self.broadcast_tx,
                    &mut t_guard,
                );
            }
            if let Some(cb) = &self.notify_cb {
                cb(AcpNotifyEvent::Lifecycle {
                    session_id: self.session_id,
                    signal: AcpLifecycleSignal::PromptStarted,
                });
            }
            params
        };
        let handle = self.clone();
        tokio::spawn(async move {
            let result = handle
                .send_rpc_no_timeout("session/prompt", Some(params))
                .await;
            match result {
                Ok(val) => {
                    let stop_reason = val
                        .get("stopReason")
                        .and_then(Value::as_str)
                        .unwrap_or("end_turn")
                        .to_owned();
                    let signal = if stop_reason == "cancelled" {
                        AcpLifecycleSignal::TurnCancelled
                    } else {
                        AcpLifecycleSignal::TurnCompleted
                    };
                    {
                        let mut guard = handle.shared.lock().await;
                        guard.prompt_in_flight = false;
                        if !guard.closed {
                            guard.status = "idle".to_owned();
                        }
                        let closed = guard.closed;
                        {
                            let mut t_guard = handle.transcript.lock().await;
                            if let Some(store) = t_guard.as_mut() {
                                let _ = store.flush();
                            }
                            if !closed {
                                if let Some(usage_val) = val.get("usage").filter(|v| v.is_object())
                                {
                                    apply_usage_fields(&mut guard.token_usage, usage_val);
                                    guard.push_event(
                                        "usage_update",
                                        usage_val.clone(),
                                        &handle.broadcast_tx,
                                        &mut t_guard,
                                    );
                                }
                                guard.push_event(
                                    "turn_end",
                                    json!({ "stopReason": stop_reason }),
                                    &handle.broadcast_tx,
                                    &mut t_guard,
                                );
                            }
                        }
                        if !closed {
                            if let Some(cb) = &handle.notify_cb {
                                cb(AcpNotifyEvent::Lifecycle {
                                    session_id: handle.session_id,
                                    signal,
                                });
                            }
                        }
                    }
                }
                Err(err) => {
                    handle.cancel_all_pending_permissions().await;
                    let msg = redact_sensitive(&err.to_string());
                    {
                        let mut guard = handle.shared.lock().await;
                        guard.prompt_in_flight = false;
                        let closed = guard.closed;
                        if !closed {
                            guard.status = "errored".to_owned();
                        }
                        {
                            let mut t_guard = handle.transcript.lock().await;
                            if let Some(store) = t_guard.as_mut() {
                                let _ = store.flush();
                            }
                            if !closed {
                                guard.push_event(
                                    "error",
                                    json!({ "message": msg }),
                                    &handle.broadcast_tx,
                                    &mut t_guard,
                                );
                            }
                        }
                        if !closed {
                            if let Some(cb) = &handle.notify_cb {
                                cb(AcpNotifyEvent::Lifecycle {
                                    session_id: handle.session_id,
                                    signal: AcpLifecycleSignal::ProtocolError,
                                });
                            }
                        }
                    }
                }
            }
        });
        Ok(())
    }

    pub async fn cancel(&self) -> Result<(), AcpError> {
        let acp_session_id = {
            let guard = self.shared.lock().await;
            if guard.closed {
                return Err(AcpError::AlreadyClosed);
            }
            guard.acp_session_id.clone()
        };
        self.cancel_all_pending_permissions().await;
        self.notify(
            "session/cancel",
            Some(session_cancel_params(&acp_session_id)),
        )
        .await?;
        Ok(())
    }

    pub async fn reply_permission(
        &self,
        permission_id: Uuid,
        reply: PermissionReply,
    ) -> Result<(), AcpError> {
        let (rpc_id, response_payload) = {
            let mut guard = self.shared.lock().await;
            let Some(pending) = guard.pending_permissions.get(&permission_id) else {
                return Err(AcpError::PermissionNotFound);
            };
            let result_val = match &reply {
                PermissionReply::Cancelled => permission_cancelled_result(),
                PermissionReply::Selected { option_id } => {
                    if !pending
                        .allowed_option_ids
                        .iter()
                        .any(|allowed| allowed == option_id)
                    {
                        return Err(AcpError::InvalidPermissionOption);
                    }
                    permission_selected_result(option_id)
                }
            };
            let Some(removed) = guard.pending_permissions.remove(&permission_id) else {
                return Err(AcpError::PermissionNotFound);
            };
            let still_pending = !guard.pending_permissions.is_empty();
            guard.status = if still_pending {
                "needs_input".to_owned()
            } else {
                "working".to_owned()
            };
            {
                let mut t_guard = self.transcript.lock().await;
                guard.push_event(
                    "permission_resolved",
                    json!({
                        "id": permission_id,
                        "outcome": match &reply {
                            PermissionReply::Cancelled => json!("cancelled"),
                            PermissionReply::Selected { option_id } => json!({ "selected": option_id }),
                        }
                    }),
                    &self.broadcast_tx,
                    &mut t_guard,
                );
            }
            if let Some(cb) = &self.notify_cb {
                cb(AcpNotifyEvent::Lifecycle {
                    session_id: self.session_id,
                    signal: AcpLifecycleSignal::PermissionResolved { still_pending },
                });
            }
            (removed.rpc_id, result_val)
        };

        self.write_json(&JsonRpcResponse::ok(rpc_id, response_payload))
            .await?;
        Ok(())
    }

    pub async fn apply_config(&self, update: AcpConfigUpdate) -> Result<(), AcpError> {
        let acp_session_id = {
            let guard = self.shared.lock().await;
            if guard.closed {
                return Err(AcpError::AlreadyClosed);
            }
            guard.acp_session_id.clone()
        };
        if let Some(model_id) = update.model_id {
            let res = self
                .control_rpc(
                    "session/set_model",
                    Some(session_set_model_params(&acp_session_id, &model_id)),
                )
                .await;
            if res.is_ok() {
                let mut guard = self.shared.lock().await;
                guard.current_model = Some(model_id.clone());
                let mut t_guard = self.transcript.lock().await;
                guard.push_event(
                    "config_updated",
                    json!({ "field": "model", "value": model_id }),
                    &self.broadcast_tx,
                    &mut t_guard,
                );
            } else {
                res?;
            }
        }
        if let Some(mode_id) = update.mode_id {
            let res = self
                .control_rpc(
                    "session/set_mode",
                    Some(session_set_mode_params(&acp_session_id, &mode_id)),
                )
                .await;
            if res.is_ok() {
                let mut guard = self.shared.lock().await;
                guard.current_mode = Some(mode_id.clone());
                let mut t_guard = self.transcript.lock().await;
                guard.push_event(
                    "config_updated",
                    json!({ "field": "mode", "value": mode_id }),
                    &self.broadcast_tx,
                    &mut t_guard,
                );
            } else {
                res?;
            }
        }
        if let (Some(config_id), Some(value)) = (update.config_id, update.value) {
            let res = self
                .control_rpc(
                    "session/set_config_option",
                    Some(session_set_config_option_params(
                        &acp_session_id,
                        &config_id,
                        &value,
                    )),
                )
                .await;
            match res {
                Ok(val) => {
                    let mut guard = self.shared.lock().await;
                    if config_id == "thought_level" {
                        guard.current_thought_level = Some(value.clone());
                    }
                    let mut t_guard = self.transcript.lock().await;
                    if let Some(opts) = val.get("configOptions").and_then(Value::as_array) {
                        let capped = apply_config_options(&mut guard, opts);
                        guard.push_event(
                            "config_option_update",
                            json!({ "configOptions": capped }),
                            &self.broadcast_tx,
                            &mut t_guard,
                        );
                    }
                    guard.push_event(
                        "config_updated",
                        json!({ "field": config_id, "value": value }),
                        &self.broadcast_tx,
                        &mut t_guard,
                    );
                }
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    pub async fn load_session(&self, target_acp_session_id: String) -> Result<String, AcpError> {
        if target_acp_session_id.is_empty()
            || target_acp_session_id.len() > 256
            || target_acp_session_id.chars().any(char::is_control)
        {
            return Err(AcpError::InvalidConfig("invalid acp session id".to_owned()));
        }
        let cwd = {
            let mut guard = self.shared.lock().await;
            if guard.closed {
                return Err(AcpError::AlreadyClosed);
            }
            if guard.prompt_in_flight || guard.load_in_flight {
                return Err(AcpError::Busy);
            }
            if !guard.supports_load_session {
                return Err(AcpError::UnsupportedCapability("loadSession".to_owned()));
            }
            guard.load_in_flight = true;
            guard.cwd.clone()
        };
        let handle = self.clone();
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            let res = handle.load_session_inner(target_acp_session_id, cwd).await;
            let _ = tx.send(res);
        });
        rx.await
            .map_err(|_| AcpError::Protocol("session load task terminated".to_owned()))?
    }

    async fn load_session_inner(
        &self,
        target_acp_session_id: String,
        cwd: String,
    ) -> Result<String, AcpError> {
        self.cancel_all_pending_permissions().await;
        let epoch = {
            let mut guard = self.shared.lock().await;
            guard.load_epoch = guard.load_epoch.saturating_add(1);
            guard.replaying_load = true;
            guard.ring.clear();
            guard.ring_bytes = 0;
            guard.latest_plan = None;
            guard.load_epoch
        };
        let load_res = self
            .control_rpc(
                "session/load",
                Some(session_load_params(&target_acp_session_id, &cwd)),
            )
            .await;
        let (ack_tx, ack_rx) = oneshot::channel();
        let discard_ring = load_res.is_err();
        let sent = self
            .reader_tx
            .send(DispatcherMsg::EndLoadReplay {
                epoch,
                discard_ring,
                ack: ack_tx,
            })
            .await
            .is_ok();
        let acked = if sent {
            tokio::time::timeout(Duration::from_secs(2), ack_rx)
                .await
                .is_ok()
        } else {
            false
        };
        if !acked {
            let mut guard = self.shared.lock().await;
            if guard.load_epoch == epoch {
                guard.load_epoch = guard.load_epoch.saturating_add(1);
                guard.replaying_load = false;
                if discard_ring {
                    guard.ring.clear();
                    guard.ring_bytes = 0;
                }
            }
        }
        let val = match load_res {
            Ok(val) => val,
            Err(err) => {
                let mut guard = self.shared.lock().await;
                guard.load_in_flight = false;
                if guard.load_epoch == epoch {
                    guard.load_epoch = guard.load_epoch.saturating_add(1);
                    guard.replaying_load = false;
                }
                return Err(err);
            }
        };
        self.ingest_session_metadata(&val).await;
        {
            let mut guard = self.shared.lock().await;
            guard.load_in_flight = false;
            guard.acp_session_id = target_acp_session_id.clone();
            guard.status = "idle".to_owned();
            let mut t_guard = self.transcript.lock().await;
            guard.push_event(
                "session_loaded",
                json!({ "acp_session_id": target_acp_session_id }),
                &self.broadcast_tx,
                &mut t_guard,
            );
            if let Some(cb) = &self.notify_cb {
                cb(AcpNotifyEvent::ResumeIdUpdated {
                    session_id: self.session_id,
                    acp_session_id: target_acp_session_id.clone(),
                });
            }
        }
        Ok(target_acp_session_id)
    }

    pub async fn list_agent_sessions(&self) -> Result<Value, AcpError> {
        let cwd = {
            let guard = self.shared.lock().await;
            if guard.closed {
                return Err(AcpError::AlreadyClosed);
            }
            if !guard.supports_list_sessions {
                return Err(AcpError::UnsupportedCapability("session/list".to_owned()));
            }
            guard.cwd.clone()
        };
        let mut val = self
            .control_rpc("session/list", Some(session_list_params(&cwd)))
            .await?;
        redact_json_value(&mut val);
        if let Some(arr) = val.get_mut("sessions").and_then(Value::as_array_mut) {
            arr.truncate(100);
        } else if let Some(arr) = val.as_array_mut() {
            arr.truncate(100);
        }
        Ok(val)
    }

    pub async fn shutdown(&self) {
        {
            let mut guard = self.shared.lock().await;
            guard.closed = true;
            guard.status = "closed".to_owned();
            guard.prompt_in_flight = false;
            guard.pending_permissions.clear();
        }
        {
            let mut t_guard = self.transcript.lock().await;
            if let Some(store) = t_guard.as_mut() {
                let _ = store.flush();
            }
        }
        if let Ok(mut guard) = tokio::time::timeout(STDIN_LOCK_TIMEOUT, self.stdin.lock()).await {
            drop(guard.take());
        }
        if let Some(tx) = self.shutdown_tx.lock().await.take() {
            let _ = tx.send(());
        }
        let mut done_rx = self.done_rx.clone();
        let _ = tokio::time::timeout(SHUTDOWN_WAIT_TIMEOUT, done_rx.wait_for(|&d| d)).await;
    }

    async fn cancel_all_pending_permissions(&self) {
        let pending: Vec<PendingPermission> = {
            let mut guard = self.shared.lock().await;
            let drained: Vec<PendingPermission> =
                guard.pending_permissions.drain().map(|(_, v)| v).collect();
            let had_pending = !drained.is_empty();
            if had_pending && !guard.closed {
                guard.status = if guard.prompt_in_flight {
                    "working".to_owned()
                } else {
                    "idle".to_owned()
                };
                {
                    let mut t_guard = self.transcript.lock().await;
                    for item in &drained {
                        guard.push_event(
                            "permission_resolved",
                            json!({ "id": item.view.id, "outcome": "cancelled" }),
                            &self.broadcast_tx,
                            &mut t_guard,
                        );
                    }
                }
                if let Some(cb) = &self.notify_cb {
                    cb(AcpNotifyEvent::Lifecycle {
                        session_id: self.session_id,
                        signal: AcpLifecycleSignal::PermissionResolved {
                            still_pending: false,
                        },
                    });
                }
            }
            drained
        };
        for item in pending {
            let _ = self
                .write_json(&JsonRpcResponse::ok(
                    item.rpc_id,
                    permission_cancelled_result(),
                ))
                .await;
        }
    }

    async fn control_rpc(&self, method: &str, params: Option<Value>) -> Result<Value, AcpError> {
        tokio::time::timeout(
            CONTROL_RPC_TIMEOUT,
            self.send_rpc_no_timeout(method, params),
        )
        .await
        .map_err(|_| AcpError::Timeout(method.to_owned()))?
    }

    async fn send_rpc_no_timeout(
        &self,
        method: &str,
        params: Option<Value>,
    ) -> Result<Value, AcpError> {
        let id = {
            let mut guard = self.next_id.lock().await;
            let current = *guard;
            *guard = current.saturating_add(1);
            current
        };
        let (tx, rx) = oneshot::channel();
        self.pending_rpcs.lock().await.insert(id, tx);
        let req = JsonRpcRequest::new(id, method, params);
        if let Err(err) = self.write_json(&req).await {
            self.pending_rpcs.lock().await.remove(&id);
            return Err(err);
        }
        match rx.await {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(err)) => Err(AcpError::Protocol(format!(
                "{} ({}): {}",
                method,
                err.code,
                redact_sensitive(&err.message)
            ))),
            Err(_) => Err(AcpError::AlreadyClosed),
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), AcpError> {
        let notif = JsonRpcNotification::new(method, params);
        self.write_json(&notif).await
    }

    async fn write_json<T: Serialize>(&self, msg: &T) -> Result<(), AcpError> {
        let mut line = serde_json::to_string(msg).map_err(|e| AcpError::Protocol(e.to_string()))?;
        line.push('\n');
        tokio::time::timeout(WRITE_TIMEOUT, async {
            let mut guard = self.stdin.lock().await;
            let writer = guard.as_mut().ok_or(AcpError::AlreadyClosed)?;
            writer
                .write_all(line.as_bytes())
                .await
                .map_err(|e| AcpError::Io(e.to_string()))?;
            writer
                .flush()
                .await
                .map_err(|e| AcpError::Io(e.to_string()))
        })
        .await
        .map_err(|_| AcpError::Timeout("stdin write".to_owned()))?
    }

    async fn ingest_session_metadata(&self, val: &Value) {
        let mut guard = self.shared.lock().await;
        if let Some(models) = val.get("models") {
            if let Some(current) = models.get("currentModelId").and_then(Value::as_str) {
                guard.current_model = Some(cap_metadata_string(current));
            }
            if let Some(avail) = models.get("availableModels").and_then(Value::as_array) {
                guard.available_models = cap_and_redact_array(avail);
            }
        }
        if let Some(modes) = val.get("modes") {
            if let Some(current) = modes.get("currentModeId").and_then(Value::as_str) {
                guard.current_mode = Some(cap_metadata_string(current));
            }
            if let Some(avail) = modes.get("availableModes").and_then(Value::as_array) {
                guard.available_modes = cap_and_redact_array(avail);
            }
        }
        if let Some(config_opts) = val.get("configOptions").and_then(Value::as_array) {
            apply_config_options(&mut guard, config_opts);
        }
    }

    async fn handle_notification(&self, method: &str, params: Value) {
        if method != "session/update" {
            return;
        }
        let update = params.get("update").cloned().unwrap_or(Value::Null);
        let kind = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or("update")
            .to_owned();

        let mut guard = self.shared.lock().await;
        match kind.as_str() {
            "available_commands_update" => {
                if let Some(cmds) = update.get("availableCommands").and_then(Value::as_array) {
                    guard.available_commands = cap_and_redact_array(cmds);
                }
            }
            "current_mode_update" => {
                if let Some(mode_id) = update.get("currentModeId").and_then(Value::as_str) {
                    guard.current_mode = Some(cap_metadata_string(mode_id));
                }
            }
            "config_option_update" => {
                if let Some(opts) = update.get("configOptions").and_then(Value::as_array) {
                    apply_config_options(&mut guard, opts);
                }
            }
            "usage_update" => {
                apply_usage_fields(&mut guard.token_usage, &update);
            }
            "plan" => {
                let entries = update
                    .get("entries")
                    .and_then(Value::as_array)
                    .map(|arr| cap_and_redact_array(arr));
                match entries {
                    Some(list) if !list.is_empty() => {
                        let mut plan_obj = update.clone();
                        redact_json_value(&mut plan_obj);
                        if let Some(map) = plan_obj.as_object_mut() {
                            map.insert("entries".to_owned(), Value::Array(list));
                        }
                        guard.latest_plan = Some(plan_obj);
                    }
                    _ => {
                        guard.latest_plan = None;
                    }
                }
            }
            _ => {}
        }

        let mut t_guard = self.transcript.lock().await;
        guard.push_event(kind, update, &self.broadcast_tx, &mut t_guard);
    }

    async fn handle_server_request(&self, id: Value, method: &str, params: Value) {
        if method != "session/request_permission" {
            let _ = self
                .write_json(&JsonRpcResponse::err(id, -32601, "Method not found"))
                .await;
            return;
        }
        let mut tool_call = params.get("toolCall").cloned();
        if let Some(tc) = tool_call.as_mut() {
            redact_json_value(tc);
        }
        let title = tool_call
            .as_ref()
            .and_then(|tc| tc.get("title"))
            .and_then(Value::as_str)
            .map(|s| cap_metadata_string(&redact_sensitive(s)));
        if let Some(tc) = tool_call.as_ref() {
            if serde_json::to_string(tc).map_or(0, |s| s.len()) > MAX_CHUNK_BYTES {
                tool_call = Some(json!({ "truncated": true }));
            }
        }
        let options: Vec<PermissionOptionView> = params
            .get("options")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .take(32)
                    .filter_map(|item| {
                        let option_id = cap_metadata_string(item.get("optionId")?.as_str()?);
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .map_or_else(|| option_id.clone(), cap_metadata_string);
                        let kind = item
                            .get("kind")
                            .and_then(Value::as_str)
                            .map(cap_metadata_string);
                        Some(PermissionOptionView {
                            option_id,
                            name,
                            kind,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let allowed_option_ids: Vec<String> = options.iter().map(|o| o.option_id.clone()).collect();
        let permission_id = Uuid::new_v4();
        let view = PendingPermissionView {
            id: permission_id,
            title: title.clone(),
            tool_call,
            options,
        };

        let accepted = {
            let mut guard = self.shared.lock().await;
            if guard.pending_permissions.len() >= MAX_PENDING_PERMISSIONS || guard.closed {
                false
            } else {
                guard.status = "needs_input".to_owned();
                guard.pending_permissions.insert(
                    permission_id,
                    PendingPermission {
                        rpc_id: id.clone(),
                        view: view.clone(),
                        allowed_option_ids,
                        created_at: tokio::time::Instant::now(),
                    },
                );
                {
                    let mut t_guard = self.transcript.lock().await;
                    guard.push_event(
                        "permission_requested",
                        serde_json::to_value(&view).unwrap_or(Value::Null),
                        &self.broadcast_tx,
                        &mut t_guard,
                    );
                }
                if let Some(cb) = &self.notify_cb {
                    cb(AcpNotifyEvent::PermissionRequested {
                        session_id: self.session_id,
                        permission_id,
                        title: title.unwrap_or_else(|| "Permission requested".to_owned()),
                    });
                    cb(AcpNotifyEvent::Lifecycle {
                        session_id: self.session_id,
                        signal: AcpLifecycleSignal::PermissionRequested,
                    });
                }
                true
            }
        };

        if !accepted {
            let _ = self
                .write_json(&JsonRpcResponse::ok(id, permission_cancelled_result()))
                .await;
        }
    }

    async fn expire_stale_permissions(&self) {
        let now = tokio::time::Instant::now();
        let expired: Vec<(Uuid, Value)> = {
            let mut guard = self.shared.lock().await;
            let ids: Vec<Uuid> = guard
                .pending_permissions
                .iter()
                .filter(|(_, p)| now.duration_since(p.created_at) >= PERMISSION_TIMEOUT)
                .map(|(id, _)| *id)
                .collect();
            let removed: Vec<(Uuid, Value)> = ids
                .into_iter()
                .filter_map(|id| {
                    guard
                        .pending_permissions
                        .remove(&id)
                        .map(|p| (id, p.rpc_id))
                })
                .collect();
            let drained_all = !removed.is_empty() && guard.pending_permissions.is_empty();
            if drained_all && !guard.closed {
                guard.status = if guard.prompt_in_flight {
                    "working".to_owned()
                } else {
                    "idle".to_owned()
                };
                if let Some(cb) = &self.notify_cb {
                    cb(AcpNotifyEvent::Lifecycle {
                        session_id: self.session_id,
                        signal: AcpLifecycleSignal::PermissionResolved {
                            still_pending: false,
                        },
                    });
                }
            }
            removed
        };
        for (perm_id, rpc_id) in expired {
            let _ = self
                .write_json(&JsonRpcResponse::ok(rpc_id, permission_cancelled_result()))
                .await;
            let mut guard = self.shared.lock().await;
            let mut t_guard = self.transcript.lock().await;
            guard.push_event(
                "permission_resolved",
                json!({ "id": perm_id, "outcome": "timeout" }),
                &self.broadcast_tx,
                &mut t_guard,
            );
        }
    }
}

fn apply_usage_fields(usage: &mut TokenUsage, obj: &Value) {
    usage.input_tokens = obj
        .get("inputTokens")
        .and_then(Value::as_u64)
        .or(usage.input_tokens);
    usage.output_tokens = obj
        .get("outputTokens")
        .and_then(Value::as_u64)
        .or(usage.output_tokens);
    usage.total_tokens = obj
        .get("totalTokens")
        .or_else(|| obj.get("used"))
        .and_then(Value::as_u64)
        .or(usage.total_tokens);
    usage.context_limit = obj
        .get("size")
        .or_else(|| obj.get("contextLimit"))
        .and_then(Value::as_u64)
        .or(usage.context_limit);
}

fn cap_metadata_string(s: &str) -> String {
    if s.len() <= 256 {
        return s.to_owned();
    }
    let mut end = 256;
    while end > 0 && !s.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    s.get(..end).unwrap_or_default().to_owned()
}

fn apply_config_options(guard: &mut SharedState, opts: &[Value]) -> Vec<Value> {
    let capped = cap_and_redact_array(opts);
    for opt in &capped {
        let id = opt.get("id").and_then(Value::as_str);
        let category = opt.get("category").and_then(Value::as_str);
        let cur = opt.get("currentValue").and_then(Value::as_str);
        if let Some(value) = cur {
            if id == Some("thought_level") {
                guard.current_thought_level = Some(cap_metadata_string(value));
            } else if category == Some("model") || id == Some("model") {
                guard.current_model = Some(cap_metadata_string(value));
            } else if category == Some("mode") || id == Some("mode") {
                guard.current_mode = Some(cap_metadata_string(value));
            }
        }
    }
    guard.config_options = capped.clone();
    capped
}

fn cap_and_redact_array(items: &[Value]) -> Vec<Value> {
    let mut out = Vec::with_capacity(items.len().min(MAX_METADATA_ITEMS));
    let mut total_bytes = 0_usize;
    for raw in items.iter().take(MAX_METADATA_ITEMS) {
        let mut item = raw.clone();
        redact_json_value(&mut item);
        let item_bytes = serde_json::to_string(&item).map_or(0, |s| s.len());
        if total_bytes.saturating_add(item_bytes) > MAX_CHUNK_BYTES {
            break;
        }
        total_bytes = total_bytes.saturating_add(item_bytes);
        out.push(item);
    }
    out
}

fn spawn_stdout_reader(
    stdout: ChildStdout,
    pending_rpcs: PendingRpcMap,
    reader_tx: mpsc::Sender<DispatcherMsg>,
) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::with_capacity(4096);
        loop {
            let Ok(status) =
                read_bounded_line(&mut reader, &mut buf, MAX_INCOMING_LINE_BYTES).await
            else {
                break;
            };
            match status {
                BoundedLine::Eof => break,
                BoundedLine::TooLong => continue,
                BoundedLine::Line => {}
            }
            let line = String::from_utf8_lossy(&buf);
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(msg) = parse_incoming_line(trimmed) else {
                continue;
            };
            match msg {
                IncomingMessage::Response { id, result, error } => {
                    if let Some(tx) = pending_rpcs.lock().await.remove(&id) {
                        let res = match error {
                            Some(err) => Err(err),
                            None => Ok(result.unwrap_or(Value::Null)),
                        };
                        let _ = tx.send(res);
                    }
                }
                other => {
                    if reader_tx
                        .send(DispatcherMsg::Incoming(other))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
        pending_rpcs.lock().await.clear();
        let _ = reader_tx.send(DispatcherMsg::StdoutEof).await;
    });
}

fn spawn_dispatcher(
    handle: AcpHandle,
    mut reader_rx: mpsc::Receiver<DispatcherMsg>,
    mut shutdown_rx: oneshot::Receiver<()>,
    done_tx: watch::Sender<bool>,
    mut proc: AcpChildProcess,
) {
    tokio::spawn(async move {
        let mut expiry_tick = tokio::time::interval(Duration::from_secs(15));
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    break;
                }
                _ = expiry_tick.tick() => {
                    handle.expire_stale_permissions().await;
                }
                maybe_msg = reader_rx.recv() => {
                    let Some(msg) = maybe_msg else {
                        break;
                    };
                    match msg {
                        DispatcherMsg::Incoming(IncomingMessage::Notification { method, params }) => {
                            handle.handle_notification(&method, params).await;
                        }
                        DispatcherMsg::Incoming(IncomingMessage::ServerRequest { id, method, params }) => {
                            handle.handle_server_request(id, &method, params).await;
                        }
                        DispatcherMsg::Incoming(IncomingMessage::Response { .. }) => {}
                        DispatcherMsg::EndLoadReplay {
                            epoch,
                            discard_ring,
                            ack,
                        } => {
                            let mut guard = handle.shared.lock().await;
                            if guard.load_epoch == epoch {
                                guard.replaying_load = false;
                                if discard_ring {
                                    guard.ring.clear();
                                    guard.ring_bytes = 0;
                                }
                            }
                            let _ = ack.send(());
                        }
                        DispatcherMsg::StdoutEof => {
                            break;
                        }
                    }
                }
            }
        }
        let was_closed_before = handle.shared.lock().await.closed;
        if !was_closed_before {
            handle.cancel_all_pending_permissions().await;
        }
        proc.terminate_gracefully().await;
        let clean = proc
            .child
            .try_wait()
            .ok()
            .flatten()
            .map(|s| s.success())
            .unwrap_or(false);
        {
            let mut guard = handle.shared.lock().await;
            let was_closed = guard.closed;
            guard.closed = true;
            guard.prompt_in_flight = false;
            guard.pending_permissions.clear();
            if !was_closed {
                guard.status = if clean {
                    "exited".to_owned()
                } else {
                    "errored".to_owned()
                };
                {
                    let mut t_guard = handle.transcript.lock().await;
                    guard.push_event(
                        "session_exited",
                        json!({ "clean": clean }),
                        &handle.broadcast_tx,
                        &mut t_guard,
                    );
                }
                if let Some(cb) = &handle.notify_cb {
                    cb(AcpNotifyEvent::Lifecycle {
                        session_id: handle.session_id,
                        signal: AcpLifecycleSignal::ProcessExited { clean },
                    });
                }
            }
        }
        {
            let mut t_guard = handle.transcript.lock().await;
            if let Some(store) = t_guard.as_mut() {
                let _ = store.flush();
            }
        }
        let _ = done_tx.send(true);
        if let Some(cb) = &handle.on_exit {
            cb(handle.session_id, handle.instance_id);
        }
    });
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
