use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cockpit_core::{normalize_effective_rules, AcpLifecycleSignal, SessionId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex};
use uuid::Uuid;

use crate::process::{build_acp_command, build_acp_shim_command, AcpChildProcess};
use crate::protocol::{
    initialize_params, parse_incoming_line, permission_cancelled_result,
    permission_selected_result, read_bounded_line, redact_json_value, redact_sensitive,
    session_cancel_params, session_fork_params, session_list_params, session_load_params,
    session_new_params, session_prompt_params, session_set_config_option_params,
    session_set_mode_params, session_set_model_params, AcpPromptImage, BoundedLine,
    IncomingMessage, JsonRpcError, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse,
    MAX_INCOMING_LINE_BYTES, MAX_PROMPT_IMAGES,
};
use crate::shim::{
    write_shim_msg, ShimClientMsg, ShimServerMsg, MAX_SHIM_SERVER_LINE_BYTES,
    MAX_SHIM_STDERR_LINES, SHIM_PROTOCOL_VERSION,
};
use crate::transcript::{read_transcript_tail, TranscriptEntry, TranscriptStore};

const CONTROL_RPC_TIMEOUT: Duration = Duration::from_secs(90);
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
const MAX_AUTO_CONTINUES_ON_MAX_TOKENS: u8 = 10;
const AUTO_CONTINUE_PROMPT: &str =
    "Continue from where you left off without repeating earlier content.";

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
    #[serde(default)]
    pub tool_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<Value>,
    pub options: Vec<PermissionOptionView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_cwd_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shell_tokens: Vec<String>,
    #[serde(default)]
    pub default_prefix_len: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggested_rules: Vec<String>,
}

#[must_use]
pub fn classify_tool_kind(tool_call: Option<&Value>) -> &'static str {
    let Some(tc) = tool_call else {
        return "other";
    };
    let kind = tc
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    match kind.as_str() {
        "execute" | "shell" => return "shell",
        "edit" | "write" | "delete" | "move" => return "edit",
        "subagent" => return "subagent",
        "search" => return "search",
        "read" => return "read",
        "fetch" => return "other",
        _ => {}
    }
    let title = tc
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let tool_name = tc
        .get("rawInput")
        .and_then(|r| r.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let combined = format!("{kind} {title} {tool_name}");
    if title.contains("run_command")
        || title.contains("bash")
        || title.contains("shell")
        || title.contains("execute")
        || tool_name.contains("run_command")
        || tool_name.contains("bash")
        || tool_name.contains("shell")
    {
        return "shell";
    }
    if title.contains("edit")
        || title.contains("write_file")
        || title.contains("replace")
        || title.contains("patch")
        || tool_name.contains("edit")
        || tool_name.contains("write_file")
        || tool_name.contains("replace")
        || tool_name.contains("patch")
    {
        return "edit";
    }
    if kind.contains("subagent")
        || title.contains("invoke_subagent")
        || title.contains("define_subagent")
        || title.contains("send_message")
        || title.contains("manage_subagents")
        || combined.contains("subagent")
    {
        return "subagent";
    }
    if title.contains("search")
        || title.contains("grep")
        || title.contains("glob")
        || title.contains("find")
        || tool_name.contains("search")
        || tool_name.contains("grep")
        || tool_name.contains("glob")
        || tool_name.contains("find")
    {
        return "search";
    }
    if title.contains("read_file")
        || title.contains("view_file")
        || title.contains("read ")
        || tool_name.contains("read_file")
        || tool_name.contains("view_file")
    {
        return "read";
    }
    "other"
}

fn pick_auto_approve_option(options: &[PermissionOptionView]) -> Option<String> {
    if let Some(opt) = options
        .iter()
        .find(|o| o.kind.as_deref() == Some("allow_once"))
    {
        return Some(opt.option_id.clone());
    }
    if let Some(opt) = options
        .iter()
        .find(|o| o.kind.as_deref() == Some("allow_always"))
    {
        return Some(opt.option_id.clone());
    }
    options
        .iter()
        .find(|o| {
            o.kind.is_none()
                && (o.option_id.eq_ignore_ascii_case("allow")
                    || o.option_id.eq_ignore_ascii_case("allow_once")
                    || o.name.eq_ignore_ascii_case("allow")
                    || o.name.eq_ignore_ascii_case("allow once"))
        })
        .map(|o| o.option_id.clone())
}

fn pick_auto_reject_option(options: &[PermissionOptionView]) -> Option<String> {
    if let Some(opt) = options
        .iter()
        .find(|o| o.kind.as_deref() == Some("reject_once"))
    {
        return Some(opt.option_id.clone());
    }
    if let Some(opt) = options
        .iter()
        .find(|o| o.kind.as_deref() == Some("reject_always"))
    {
        return Some(opt.option_id.clone());
    }
    options
        .iter()
        .find(|o| {
            o.kind.is_none()
                && (o.option_id.eq_ignore_ascii_case("reject")
                    || o.option_id.eq_ignore_ascii_case("reject_once")
                    || o.option_id.eq_ignore_ascii_case("deny")
                    || o.name.eq_ignore_ascii_case("reject")
                    || o.name.eq_ignore_ascii_case("reject once")
                    || o.name.eq_ignore_ascii_case("deny"))
        })
        .map(|o| o.option_id.clone())
}

fn extract_shell_command(tool_call: Option<&Value>) -> Option<String> {
    let tc = tool_call?;
    let candidates = [
        tc.get("rawInput").and_then(|r| r.get("CommandLine")),
        tc.get("rawInput").and_then(|r| r.get("command")),
        tc.get("rawInput").and_then(|r| r.get("cmd")),
        tc.get("args").and_then(|r| r.get("CommandLine")),
        tc.get("args").and_then(|r| r.get("command")),
        tc.get("args").and_then(|r| r.get("cmd")),
    ];
    for candidate in candidates.into_iter().flatten() {
        if let Some(s) = candidate.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn populate_shell_fields(view: &mut PendingPermissionView, raw_cmd: Option<&str>, cwd: &str) {
    if view.tool_kind != "shell" {
        return;
    }
    let Some(cmd) = raw_cmd else {
        return;
    };
    let suggestion = cockpit_core::shell_policy::suggest_shell_rules(cmd, Some(cwd));
    let redacted = redact_sensitive(&suggestion.display_command);
    view.shell_command = Some(redacted);
    view.shell_cwd_hint = suggestion.unwrapped_dir;
    view.shell_tokens = suggestion
        .tokens
        .into_iter()
        .map(|t| redact_sensitive(&t))
        .collect();
    view.default_prefix_len = suggestion.default_prefix_len;
    view.suggested_rules = suggestion
        .suggested_rules
        .into_iter()
        .map(|r| redact_sensitive(&r))
        .collect();
}

enum PermissionRuleDecision {
    AutoApprove,
    AutoReject { matched_rule: String },
    Prompt,
}

fn evaluate_permission_rules(
    tool_kind: &str,
    shell_cmd: Option<&str>,
    rules: &[String],
    cwd: &str,
) -> PermissionRuleDecision {
    if tool_kind == "shell" {
        if let Some(cmd) = shell_cmd {
            return match cockpit_core::shell_policy::evaluate_shell_command(cmd, rules, Some(cwd)) {
                cockpit_core::shell_policy::ShellEvalResult::AutoApprove => {
                    PermissionRuleDecision::AutoApprove
                }
                cockpit_core::shell_policy::ShellEvalResult::AutoReject { matched_rule } => {
                    PermissionRuleDecision::AutoReject { matched_rule }
                }
                cockpit_core::shell_policy::ShellEvalResult::Prompt => {
                    PermissionRuleDecision::Prompt
                }
            };
        }
        let has_deny_or_ask = rules.iter().any(|r| {
            matches!(
                cockpit_core::shell_policy::parse_shell_rule(r).map(|p| p.decision),
                Some(
                    cockpit_core::shell_policy::ShellRuleDecision::Deny
                        | cockpit_core::shell_policy::ShellRuleDecision::Ask
                )
            )
        });
        if has_deny_or_ask {
            return PermissionRuleDecision::Prompt;
        }
        return if rules.iter().any(|r| r == "shell") {
            PermissionRuleDecision::AutoApprove
        } else {
            PermissionRuleDecision::Prompt
        };
    }
    if rules.iter().any(|r| r == tool_kind) {
        PermissionRuleDecision::AutoApprove
    } else {
        PermissionRuleDecision::Prompt
    }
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
    #[serde(default)]
    pub supports_fork_session: bool,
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
    #[serde(default)]
    pub supports_fork_session: bool,
    pub latest_plan: Option<Value>,
    pub pending_permissions: Vec<PendingPermissionView>,
    #[serde(default)]
    pub auto_approve_tools: Vec<String>,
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
    Incoming {
        msg: IncomingMessage,
        seq: Option<u64>,
    },
    EndLoadReplay {
        epoch: u64,
        discard_ring: bool,
        ack: oneshot::Sender<()>,
    },
    ShimExited {
        exit_code: Option<i32>,
    },
    StdoutEof,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DispatcherStopMode {
    Terminate,
    Detach,
}

enum AutoContinueOutcome {
    Dispatched,
    AbortedCancelled,
    AbortedBlocked,
    Failed(AcpError),
}

enum AcpTransportWriter {
    Direct(ChildStdin),
    Shim(OwnedWriteHalf),
}

enum DispatcherProcess {
    Direct(AcpChildProcess),
    Shim,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedPendingPermission {
    rpc_id: Value,
    view: PendingPermissionView,
    allowed_option_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ShimSessionMeta {
    acp_session_id: String,
    supports_image_prompt: bool,
    supports_load_session: bool,
    supports_list_sessions: bool,
    #[serde(default)]
    supports_fork_session: bool,
    current_model: Option<String>,
    available_models: Vec<Value>,
    current_mode: Option<String>,
    available_modes: Vec<Value>,
    current_thought_level: Option<String>,
    config_options: Vec<Value>,
    available_commands: Vec<Value>,
    token_usage: TokenUsage,
    latest_plan: Option<Value>,
    status: String,
    prompt_in_flight: bool,
    in_flight_prompt_rpc_id: Option<u64>,
    pending_permissions: Vec<PersistedPendingPermission>,
    #[serde(default)]
    auto_approve_tools: Vec<String>,
    next_rpc_id: u64,
    last_shim_seq: u64,
    warnings: Vec<String>,
}

struct PendingPermission {
    rpc_id: Value,
    view: PendingPermissionView,
    allowed_option_ids: Vec<String>,
    raw_shell_command: Option<String>,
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
    supports_fork_session: bool,
    latest_plan: Option<Value>,
    pending_permissions: HashMap<Uuid, PendingPermission>,
    auto_approve_tools: Vec<String>,
    auto_approve_rev: u64,
    ring: VecDeque<(AcpEvent, usize)>,
    ring_bytes: usize,
    next_seq: u64,
    warnings: Vec<String>,
    replaying_load: bool,
    load_epoch: u64,
    load_in_flight: bool,
    prompt_in_flight: bool,
    in_flight_prompt_rpc_id: Option<u64>,
    auto_continue_count: u8,
    cancel_requested: bool,
    last_shim_seq: u64,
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
            supports_fork_session: false,
            latest_plan: None,
            pending_permissions: HashMap::new(),
            auto_approve_tools: Vec::new(),
            auto_approve_rev: 0,
            ring: VecDeque::new(),
            ring_bytes: 0,
            next_seq: start_seq.saturating_add(1),
            warnings,
            replaying_load: false,
            load_epoch: 0,
            load_in_flight: false,
            prompt_in_flight: false,
            in_flight_prompt_rpc_id: None,
            auto_continue_count: 0,
            cancel_requested: false,
            last_shim_seq: 0,
            closed: false,
        }
    }

    fn to_shim_meta(&self, next_rpc_id: u64) -> ShimSessionMeta {
        let pending_permissions = self
            .pending_permissions
            .values()
            .map(|p| PersistedPendingPermission {
                rpc_id: p.rpc_id.clone(),
                view: p.view.clone(),
                allowed_option_ids: p.allowed_option_ids.clone(),
            })
            .collect();
        ShimSessionMeta {
            acp_session_id: self.acp_session_id.clone(),
            supports_image_prompt: self.supports_image_prompt,
            supports_load_session: self.supports_load_session,
            supports_list_sessions: self.supports_list_sessions,
            supports_fork_session: self.supports_fork_session,
            current_model: self.current_model.clone(),
            available_models: self.available_models.clone(),
            current_mode: self.current_mode.clone(),
            available_modes: self.available_modes.clone(),
            current_thought_level: self.current_thought_level.clone(),
            config_options: self.config_options.clone(),
            available_commands: self.available_commands.clone(),
            token_usage: self.token_usage.clone(),
            latest_plan: self.latest_plan.clone(),
            status: self.status.clone(),
            prompt_in_flight: self.prompt_in_flight,
            in_flight_prompt_rpc_id: self.in_flight_prompt_rpc_id,
            pending_permissions,
            auto_approve_tools: self.auto_approve_tools.clone(),
            next_rpc_id,
            last_shim_seq: self.last_shim_seq,
            warnings: self.warnings.clone(),
        }
    }

    fn apply_shim_meta(&mut self, meta: ShimSessionMeta) {
        self.acp_session_id = meta.acp_session_id;
        self.supports_image_prompt = meta.supports_image_prompt;
        self.supports_load_session = meta.supports_load_session;
        self.supports_list_sessions = meta.supports_list_sessions;
        self.supports_fork_session = meta.supports_fork_session;
        self.current_model = meta.current_model;
        self.available_models = meta.available_models;
        self.current_mode = meta.current_mode;
        self.available_modes = meta.available_modes;
        self.current_thought_level = meta.current_thought_level;
        self.config_options = meta.config_options;
        self.available_commands = meta.available_commands;
        self.token_usage = meta.token_usage;
        self.latest_plan = meta.latest_plan;
        self.status = meta.status;
        self.prompt_in_flight = meta.prompt_in_flight;
        self.in_flight_prompt_rpc_id = meta.in_flight_prompt_rpc_id;
        self.last_shim_seq = meta.last_shim_seq;
        self.warnings = meta.warnings;
        self.auto_approve_tools = normalize_effective_rules(meta.auto_approve_tools);
        self.pending_permissions.clear();
        let cwd = self.cwd.clone();
        for mut item in meta.pending_permissions {
            if item.view.tool_kind.is_empty() {
                item.view.tool_kind = classify_tool_kind(item.view.tool_call.as_ref()).to_owned();
            }
            let raw_cmd = item
                .view
                .shell_command
                .clone()
                .or_else(|| extract_shell_command(item.view.tool_call.as_ref()));
            if item.view.tool_kind == "shell" && item.view.shell_tokens.is_empty() {
                populate_shell_fields(&mut item.view, raw_cmd.as_deref(), &cwd);
            }
            self.pending_permissions.insert(
                item.view.id,
                PendingPermission {
                    rpc_id: item.rpc_id,
                    view: item.view,
                    allowed_option_ids: item.allowed_option_ids,
                    raw_shell_command: raw_cmd,
                },
            );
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

    fn hydrate_ring(&mut self, entries: Vec<TranscriptEntry>) {
        for entry in entries {
            let event = AcpEvent {
                seq: entry.seq,
                ts_ms: entry.ts_ms,
                kind: entry.kind,
                payload: entry.payload,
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
            self.next_seq = self.next_seq.max(event.seq.saturating_add(1));
            self.ring.push_back((event, approx_bytes));
        }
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
            supports_fork_session: self.supports_fork_session,
            latest_plan: self.latest_plan.clone(),
            pending_permissions: self
                .pending_permissions
                .values()
                .map(|p| p.view.clone())
                .collect(),
            auto_approve_tools: self.auto_approve_tools.clone(),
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
    pub fork_acp_session_id: Option<String>,
    pub transcripts_dir: PathBuf,
    pub notify_cb: Option<AcpNotifyCallback>,
    pub on_exit: Option<AcpExitCallback>,
    pub default_model: Option<String>,
    pub default_mode: Option<String>,
    pub default_thought_level: Option<String>,
    pub auto_approve_tools: Vec<String>,
}

pub struct AcpReattachArgs {
    pub session_id: SessionId,
    pub command: String,
    pub cwd: PathBuf,
    pub socket_path: PathBuf,
    pub transcripts_dir: PathBuf,
    pub notify_cb: Option<AcpNotifyCallback>,
    pub on_exit: Option<AcpExitCallback>,
}

type PendingRpcMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, JsonRpcError>>>>>;

pub struct CheckpointForkGuard {
    flag: Arc<AtomicBool>,
}

impl Drop for CheckpointForkGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

#[derive(Clone)]
pub struct AcpHandle {
    session_id: SessionId,
    instance_id: u64,
    writer: Arc<Mutex<Option<AcpTransportWriter>>>,
    is_shim: bool,
    detached: Arc<AtomicBool>,
    fork_in_flight: Arc<AtomicBool>,
    next_id: Arc<Mutex<u64>>,
    pending_rpcs: PendingRpcMap,
    shared: Arc<Mutex<SharedState>>,
    transcript: Arc<Mutex<Option<TranscriptStore>>>,
    broadcast_tx: broadcast::Sender<AcpEvent>,
    reader_tx: mpsc::Sender<DispatcherMsg>,
    stderr_ring: Arc<Mutex<VecDeque<String>>>,
    notify_cb: Option<AcpNotifyCallback>,
    on_exit: Option<AcpExitCallback>,
    shutdown_tx: Arc<Mutex<Option<oneshot::Sender<DispatcherStopMode>>>>,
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
        let mut init_state = SharedState::new(
            args.session_id,
            args.command.clone(),
            cwd_str.clone(),
            start_seq,
            Vec::new(),
        );
        init_state.auto_approve_tools = normalize_effective_rules(args.auto_approve_tools.clone());
        let shared = Arc::new(Mutex::new(init_state));
        let transcript = Arc::new(Mutex::new(Some(store)));
        let writer_arc = Arc::new(Mutex::new(Some(AcpTransportWriter::Direct(stdin))));
        let next_id = Arc::new(Mutex::new(1_u64));
        let pending_rpcs: PendingRpcMap = Arc::new(Mutex::new(HashMap::new()));
        let (reader_tx, reader_rx) = mpsc::channel::<DispatcherMsg>(READER_CHANNEL_CAPACITY);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let (done_tx, done_rx) = watch::channel(false);
        let instance_id = NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);

        let handle = Self {
            session_id: args.session_id,
            instance_id,
            writer: writer_arc,
            is_shim: false,
            detached: Arc::new(AtomicBool::new(false)),
            fork_in_flight: Arc::new(AtomicBool::new(false)),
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
        spawn_dispatcher(
            dispatch_handle,
            reader_rx,
            shutdown_rx,
            done_tx,
            DispatcherProcess::Direct(proc),
        );

        let mut init_guard = InitShutdownGuard::new(handle.clone());
        let warnings = match init_acp_session(&handle, &args, &cwd_str, &reader_tx).await {
            Ok(warnings) => {
                init_guard.disarm();
                warnings
            }
            Err(err) => {
                init_guard.disarm();
                handle.shutdown().await;
                return Err(err);
            }
        };
        Ok((handle, warnings))
    }

    pub async fn spawn_via_shim(
        args: AcpSpawnArgs,
        shim_exe: PathBuf,
        socket_path: PathBuf,
    ) -> Result<(Self, Vec<String>), AcpError> {
        if args.command.trim().is_empty()
            || args.command.chars().any(char::is_control)
            || args.args.iter().any(|a| a.contains('\0'))
        {
            return Err(AcpError::Protocol("invalid ACP command or args".to_owned()));
        }
        let store = TranscriptStore::open(&args.transcripts_dir, args.session_id)
            .map_err(|e| AcpError::Io(e.to_string()))?;
        let start_seq = store.last_seq();
        let mut cmd = build_acp_shim_command(
            &shim_exe,
            &socket_path,
            &args.cwd,
            &args.command,
            &args.args,
            &args.env,
        );
        cmd.spawn()
            .map_err(|e| AcpError::Io(format!("failed to spawn acp-shim: {e}")))?;

        let stream = connect_shim_with_retry(&socket_path, Duration::from_secs(5)).await?;
        let (read_half, mut write_half) = stream.into_split();
        write_shim_msg(
            &mut write_half,
            &ShimClientMsg::Attach { after_seq: Some(0) },
        )
        .await
        .map_err(AcpError::Io)?;
        let mut reader = BufReader::new(read_half);
        let mut buf = Vec::with_capacity(4096);
        let attached = read_next_shim_msg(&mut reader, &mut buf, Duration::from_secs(3)).await?;
        let ShimServerMsg::Attached {
            protocol_version,
            stderr_tail,
            exited,
            ..
        } = attached
        else {
            return Err(AcpError::Protocol(
                "expected attached response from acp-shim".to_owned(),
            ));
        };
        if protocol_version != SHIM_PROTOCOL_VERSION {
            let _ = write_shim_msg(&mut write_half, &ShimClientMsg::Terminate).await;
            return Err(AcpError::Protocol(format!(
                "acp-shim protocol mismatch: got {protocol_version}, expected {SHIM_PROTOCOL_VERSION}"
            )));
        }
        if exited {
            return Err(AcpError::AlreadyClosed);
        }

        let cwd_str = args.cwd.to_string_lossy().into_owned();
        let (broadcast_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let mut init_state = SharedState::new(
            args.session_id,
            args.command.clone(),
            cwd_str.clone(),
            start_seq,
            Vec::new(),
        );
        init_state.auto_approve_tools = normalize_effective_rules(args.auto_approve_tools.clone());
        let shared = Arc::new(Mutex::new(init_state));
        let transcript = Arc::new(Mutex::new(Some(store)));
        let stderr_ring = Arc::new(Mutex::new(VecDeque::from(stderr_tail)));
        let writer_arc = Arc::new(Mutex::new(Some(AcpTransportWriter::Shim(write_half))));
        let next_id = Arc::new(Mutex::new(1_u64));
        let pending_rpcs: PendingRpcMap = Arc::new(Mutex::new(HashMap::new()));
        let (reader_tx, reader_rx) = mpsc::channel::<DispatcherMsg>(READER_CHANNEL_CAPACITY);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let (done_tx, done_rx) = watch::channel(false);
        let instance_id = NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);

        let detached = Arc::new(AtomicBool::new(false));
        let handle = Self {
            session_id: args.session_id,
            instance_id,
            writer: writer_arc,
            is_shim: true,
            detached: Arc::clone(&detached),
            fork_in_flight: Arc::new(AtomicBool::new(false)),
            next_id,
            pending_rpcs: Arc::clone(&pending_rpcs),
            shared: Arc::clone(&shared),
            transcript: Arc::clone(&transcript),
            broadcast_tx: broadcast_tx.clone(),
            reader_tx: reader_tx.clone(),
            stderr_ring: Arc::clone(&stderr_ring),
            notify_cb: args.notify_cb.clone(),
            on_exit: args.on_exit.clone(),
            shutdown_tx: Arc::new(Mutex::new(Some(shutdown_tx))),
            done_rx,
        };

        let mut dispatch_handle = handle.clone();
        dispatch_handle.shutdown_tx = Arc::new(Mutex::new(None));

        spawn_shim_reader(
            reader,
            pending_rpcs,
            reader_tx.clone(),
            Arc::clone(&shared),
            stderr_ring,
            detached,
        );
        spawn_dispatcher(
            dispatch_handle,
            reader_rx,
            shutdown_rx,
            done_tx,
            DispatcherProcess::Shim,
        );

        let mut init_guard = InitShutdownGuard::new(handle.clone());
        let warnings = match init_acp_session(&handle, &args, &cwd_str, &reader_tx).await {
            Ok(warnings) => {
                init_guard.disarm();
                warnings
            }
            Err(err) => {
                init_guard.disarm();
                handle.shutdown().await;
                return Err(err);
            }
        };
        handle.sync_shim_meta().await;
        Ok((handle, warnings))
    }

    pub async fn reattach_via_shim(args: AcpReattachArgs) -> Result<Self, AcpError> {
        let stream = tokio::time::timeout(
            Duration::from_secs(2),
            UnixStream::connect(&args.socket_path),
        )
        .await
        .map_err(|_| AcpError::Timeout("acp-shim connect".to_owned()))?
        .map_err(|e| AcpError::Io(e.to_string()))?;

        let (read_half, mut write_half) = stream.into_split();
        write_shim_msg(&mut write_half, &ShimClientMsg::Attach { after_seq: None })
            .await
            .map_err(AcpError::Io)?;

        let mut reader = BufReader::new(read_half);
        let mut buf = Vec::with_capacity(4096);
        let attached = read_next_shim_msg(&mut reader, &mut buf, Duration::from_secs(2)).await?;
        let ShimServerMsg::Attached {
            protocol_version,
            meta,
            stderr_tail,
            exited,
            gap,
            ..
        } = attached
        else {
            return Err(AcpError::Protocol(
                "expected attached response from acp-shim".to_owned(),
            ));
        };
        if protocol_version != SHIM_PROTOCOL_VERSION {
            let _ = write_shim_msg(&mut write_half, &ShimClientMsg::Terminate).await;
            return Err(AcpError::Protocol(format!(
                "acp-shim protocol mismatch: got {protocol_version}, expected {SHIM_PROTOCOL_VERSION}"
            )));
        }
        if exited {
            return Err(AcpError::AlreadyClosed);
        }

        let Some(meta_val) = meta else {
            let _ = write_shim_msg(&mut write_half, &ShimClientMsg::Terminate).await;
            return Err(AcpError::Protocol(
                "acp-shim session is uninitialized (missing metadata)".to_owned(),
            ));
        };
        let parsed_meta = serde_json::from_value::<ShimSessionMeta>(meta_val)
            .map_err(|err| AcpError::Protocol(format!("invalid acp-shim metadata: {err}")))?;
        if parsed_meta.acp_session_id.trim().is_empty() {
            let _ = write_shim_msg(&mut write_half, &ShimClientMsg::Terminate).await;
            return Err(AcpError::Protocol(
                "acp-shim session is uninitialized (empty acp_session_id)".to_owned(),
            ));
        }

        let store = TranscriptStore::open(&args.transcripts_dir, args.session_id)
            .map_err(|e| AcpError::Io(e.to_string()))?;
        let start_seq = store.last_seq();
        let cwd_str = args.cwd.to_string_lossy().into_owned();
        let mut state = SharedState::new(
            args.session_id,
            args.command,
            cwd_str,
            start_seq,
            Vec::new(),
        );
        let initial_next_id = parsed_meta.next_rpc_id.max(1);
        state.apply_shim_meta(parsed_meta);
        if start_seq > 0 {
            let transcripts_dir = args.transcripts_dir.clone();
            let session_id = args.session_id;
            match tokio::task::spawn_blocking(move || {
                read_transcript_tail(&transcripts_dir, session_id, MAX_RING_EVENTS)
            })
            .await
            {
                Ok(Ok(entries)) => {
                    state.hydrate_ring(entries);
                }
                Ok(Err(err)) => {
                    state.warnings.push(format!(
                        "failed to hydrate transcript history: {}",
                        redact_sensitive(&err.to_string())
                    ));
                }
                Err(join_err) => {
                    state.warnings.push(format!(
                        "failed to hydrate transcript history: {}",
                        redact_sensitive(&join_err.to_string())
                    ));
                }
            }
        }
        if gap {
            state.warnings.push(
                "acp-shim replay buffer overflowed while detached; some events may be missing"
                    .to_owned(),
            );
            if state.prompt_in_flight {
                state.prompt_in_flight = false;
                state.in_flight_prompt_rpc_id = None;
                if state.status == "working" {
                    state.status = "idle".to_owned();
                }
            }
        }
        let in_flight_rpc_id = state.in_flight_prompt_rpc_id;

        let (broadcast_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let shared = Arc::new(Mutex::new(state));
        let transcript = Arc::new(Mutex::new(Some(store)));
        let stderr_ring = Arc::new(Mutex::new(VecDeque::from(stderr_tail)));
        let writer_arc = Arc::new(Mutex::new(Some(AcpTransportWriter::Shim(write_half))));
        let next_id = Arc::new(Mutex::new(initial_next_id));
        let pending_rpcs: PendingRpcMap = Arc::new(Mutex::new(HashMap::new()));
        let (reader_tx, reader_rx) = mpsc::channel::<DispatcherMsg>(READER_CHANNEL_CAPACITY);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let (done_tx, done_rx) = watch::channel(false);
        let instance_id = NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);

        let prompt_rx = if let Some(rpc_id) = in_flight_rpc_id {
            let (tx, rx) = oneshot::channel();
            pending_rpcs.lock().await.insert(rpc_id, tx);
            Some(rx)
        } else {
            None
        };

        let detached = Arc::new(AtomicBool::new(false));
        let handle = Self {
            session_id: args.session_id,
            instance_id,
            writer: writer_arc,
            is_shim: true,
            detached: Arc::clone(&detached),
            fork_in_flight: Arc::new(AtomicBool::new(false)),
            next_id,
            pending_rpcs: Arc::clone(&pending_rpcs),
            shared: Arc::clone(&shared),
            transcript: Arc::clone(&transcript),
            broadcast_tx,
            reader_tx: reader_tx.clone(),
            stderr_ring: Arc::clone(&stderr_ring),
            notify_cb: args.notify_cb,
            on_exit: args.on_exit,
            shutdown_tx: Arc::new(Mutex::new(Some(shutdown_tx))),
            done_rx,
        };

        let mut dispatch_handle = handle.clone();
        dispatch_handle.shutdown_tx = Arc::new(Mutex::new(None));

        spawn_shim_reader(
            reader,
            pending_rpcs,
            reader_tx,
            shared,
            stderr_ring,
            detached,
        );
        spawn_dispatcher(
            dispatch_handle,
            reader_rx,
            shutdown_rx,
            done_tx,
            DispatcherProcess::Shim,
        );

        if let Some(rx) = prompt_rx {
            spawn_prompt_waiter(handle.clone(), rx);
        }

        Ok(handle)
    }

    pub async fn detach(&self) {
        self.detached.store(true, Ordering::SeqCst);
        {
            let mut t_guard = self.transcript.lock().await;
            if let Some(store) = t_guard.as_mut() {
                let _ = store.flush();
            }
        }
        if let Some(tx) = self.shutdown_tx.lock().await.take() {
            let _ = tx.send(DispatcherStopMode::Detach);
        }
        let mut done_rx = self.done_rx.clone();
        let _ = tokio::time::timeout(SHUTDOWN_WAIT_TIMEOUT, done_rx.wait_for(|&d| d)).await;
    }

    async fn sync_shim_meta(&self) {
        if !self.is_shim {
            return;
        }
        let next_rpc_id = *self.next_id.lock().await;
        let meta = {
            let guard = self.shared.lock().await;
            if guard.closed {
                return;
            }
            guard.to_shim_meta(next_rpc_id)
        };
        if let Ok(meta_val) = serde_json::to_value(&meta) {
            let _ = self
                .write_shim_control(&ShimClientMsg::SetMeta { meta: meta_val })
                .await;
        }
    }

    async fn write_shim_control(&self, msg: &ShimClientMsg) -> Result<(), AcpError> {
        tokio::time::timeout(WRITE_TIMEOUT, async {
            let mut guard = self.writer.lock().await;
            let Some(AcpTransportWriter::Shim(writer)) = guard.as_mut() else {
                return Err(AcpError::AlreadyClosed);
            };
            write_shim_msg(writer, msg).await.map_err(AcpError::Io)
        })
        .await
        .map_err(|_| AcpError::Timeout("shim control write".to_owned()))?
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

    pub async fn flush_transcript(&self) {
        let mut t_guard = self.transcript.lock().await;
        if let Some(store) = t_guard.as_mut() {
            let _ = store.flush();
        }
    }

    pub async fn try_begin_checkpoint_fork(&self) -> Result<CheckpointForkGuard, AcpError> {
        let guard = self.shared.lock().await;
        if guard.closed {
            return Err(AcpError::AlreadyClosed);
        }
        if guard.prompt_in_flight || guard.load_in_flight {
            return Err(AcpError::Busy);
        }
        if self
            .fork_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(AcpError::Busy);
        }
        Ok(CheckpointForkGuard {
            flag: Arc::clone(&self.fork_in_flight),
        })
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

        let (rpc_id, params) = {
            let mut guard = self.shared.lock().await;
            if guard.closed {
                return Err(AcpError::AlreadyClosed);
            }
            if guard.prompt_in_flight
                || guard.load_in_flight
                || self.fork_in_flight.load(Ordering::Acquire)
            {
                return Err(AcpError::Busy);
            }
            let params = session_prompt_params(
                &guard.acp_session_id,
                text,
                images,
                guard.supports_image_prompt,
            )
            .map_err(AcpError::InvalidConfig)?;

            let rpc_id = {
                let mut id_guard = self.next_id.lock().await;
                let current = *id_guard;
                *id_guard = current.saturating_add(1);
                current
            };
            guard.prompt_in_flight = true;
            guard.in_flight_prompt_rpc_id = Some(rpc_id);
            guard.auto_continue_count = 0;
            guard.cancel_requested = false;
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
            (rpc_id, params)
        };
        let (tx, rx) = oneshot::channel();
        self.pending_rpcs.lock().await.insert(rpc_id, tx);
        self.sync_shim_meta().await;
        let req = JsonRpcRequest::new(rpc_id, "session/prompt", Some(params));
        if let Err(err) = self.write_json(&req).await {
            self.pending_rpcs.lock().await.remove(&rpc_id);
            let mut guard = self.shared.lock().await;
            guard.prompt_in_flight = false;
            guard.in_flight_prompt_rpc_id = None;
            if !guard.closed {
                guard.status = "idle".to_owned();
            }
            drop(guard);
            self.sync_shim_meta().await;
            return Err(err);
        }
        spawn_prompt_waiter(self.clone(), rx);
        Ok(())
    }

    async fn dispatch_auto_continue(&self, attempt: u8) -> AutoContinueOutcome {
        let (rpc_id, params) = {
            let mut guard = self.shared.lock().await;
            if guard.closed || guard.cancel_requested {
                return AutoContinueOutcome::AbortedCancelled;
            }
            if self.detached.load(Ordering::SeqCst)
                || !guard.pending_permissions.is_empty()
                || guard.load_in_flight
                || self.fork_in_flight.load(Ordering::Acquire)
                || guard.auto_continue_count == 0
            {
                return AutoContinueOutcome::AbortedBlocked;
            }
            let params = match session_prompt_params(
                &guard.acp_session_id,
                AUTO_CONTINUE_PROMPT,
                &[],
                guard.supports_image_prompt,
            )
            .map_err(AcpError::InvalidConfig)
            {
                Ok(params) => params,
                Err(err) => return AutoContinueOutcome::Failed(err),
            };

            let rpc_id = {
                let mut id_guard = self.next_id.lock().await;
                let current = *id_guard;
                *id_guard = current.saturating_add(1);
                current
            };
            guard.prompt_in_flight = true;
            guard.in_flight_prompt_rpc_id = Some(rpc_id);
            guard.status = "working".to_owned();
            {
                let mut t_guard = self.transcript.lock().await;
                guard.push_event(
                    "system_note",
                    json!({
                        "text": format!(
                            "Auto-continuing after max_tokens ({attempt}/{MAX_AUTO_CONTINUES_ON_MAX_TOKENS})..."
                        )
                    }),
                    &self.broadcast_tx,
                    &mut t_guard,
                );
            }
            (rpc_id, params)
        };
        let (tx, rx) = oneshot::channel();
        self.pending_rpcs.lock().await.insert(rpc_id, tx);
        self.sync_shim_meta().await;
        {
            let guard = self.shared.lock().await;
            if guard.closed || guard.cancel_requested {
                drop(guard);
                self.pending_rpcs.lock().await.remove(&rpc_id);
                return AutoContinueOutcome::AbortedCancelled;
            }
            if self.detached.load(Ordering::SeqCst)
                || !guard.pending_permissions.is_empty()
                || guard.load_in_flight
                || self.fork_in_flight.load(Ordering::Acquire)
            {
                drop(guard);
                self.pending_rpcs.lock().await.remove(&rpc_id);
                return AutoContinueOutcome::AbortedBlocked;
            }
        }
        let req = JsonRpcRequest::new(rpc_id, "session/prompt", Some(params));
        if let Err(err) = self.write_json(&req).await {
            self.pending_rpcs.lock().await.remove(&rpc_id);
            return AutoContinueOutcome::Failed(err);
        }
        spawn_prompt_waiter(self.clone(), rx);
        AutoContinueOutcome::Dispatched
    }

    pub async fn cancel(&self) -> Result<(), AcpError> {
        let acp_session_id = {
            let mut guard = self.shared.lock().await;
            if guard.closed {
                return Err(AcpError::AlreadyClosed);
            }
            guard.cancel_requested = true;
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

    pub async fn set_auto_approve_tools(&self, tools: Vec<String>) -> Vec<Uuid> {
        self.set_auto_approve_tools_rev(tools, 0).await
    }

    pub async fn set_auto_approve_tools_rev(&self, tools: Vec<String>, rev: u64) -> Vec<Uuid> {
        let normalized = normalize_effective_rules(tools);
        let drained: Vec<(Uuid, Value, Value)> = {
            let mut guard = self.shared.lock().await;
            if rev > 0 {
                if rev <= guard.auto_approve_rev {
                    return Vec::new();
                }
                guard.auto_approve_rev = rev;
            } else if guard.auto_approve_rev > 0 {
                return Vec::new();
            }
            guard.auto_approve_tools = normalized.clone();
            let cwd = guard.cwd.clone();
            let matching_ids: Vec<(Uuid, Value, bool, Option<String>)> = guard
                .pending_permissions
                .iter()
                .filter_map(|(id, p)| {
                    let shell_cmd = p
                        .raw_shell_command
                        .as_deref()
                        .or(p.view.shell_command.as_deref());
                    match evaluate_permission_rules(&p.view.tool_kind, shell_cmd, &normalized, &cwd)
                    {
                        PermissionRuleDecision::AutoApprove => {
                            let opt = pick_auto_approve_option(&p.view.options)?;
                            Some((*id, permission_selected_result(&opt), true, Some(opt)))
                        }
                        PermissionRuleDecision::AutoReject { matched_rule } => {
                            let payload = pick_auto_reject_option(&p.view.options)
                                .map_or_else(permission_cancelled_result, |opt| {
                                    permission_selected_result(&opt)
                                });
                            Some((*id, payload, false, Some(matched_rule)))
                        }
                        PermissionRuleDecision::Prompt => None,
                    }
                })
                .collect();
            let mut out = Vec::with_capacity(matching_ids.len());
            for (id, payload, is_approve, detail) in matching_ids {
                if let Some(removed) = guard.pending_permissions.remove(&id) {
                    {
                        let mut t_guard = self.transcript.lock().await;
                        let event_payload = if is_approve {
                            json!({
                                "id": id,
                                "outcome": { "auto_approved": detail }
                            })
                        } else {
                            json!({
                                "id": id,
                                "outcome": { "auto_rejected": detail }
                            })
                        };
                        guard.push_event(
                            "permission_resolved",
                            event_payload,
                            &self.broadcast_tx,
                            &mut t_guard,
                        );
                    }
                    out.push((id, removed.rpc_id, payload));
                }
            }
            if !out.is_empty() && !guard.closed {
                let still_pending = !guard.pending_permissions.is_empty();
                let was_needs_input = guard.status == "needs_input";
                if was_needs_input {
                    guard.status = if still_pending {
                        "needs_input".to_owned()
                    } else if guard.prompt_in_flight {
                        "working".to_owned()
                    } else {
                        "idle".to_owned()
                    };
                }
                if was_needs_input {
                    if let Some(cb) = &self.notify_cb {
                        let signal = if still_pending || guard.prompt_in_flight {
                            AcpLifecycleSignal::PermissionResolved { still_pending }
                        } else {
                            AcpLifecycleSignal::TurnCompleted
                        };
                        cb(AcpNotifyEvent::Lifecycle {
                            session_id: self.session_id,
                            signal,
                        });
                    }
                }
            }
            out
        };

        self.sync_shim_meta().await;
        let mut drained_ids = Vec::with_capacity(drained.len());
        for (id, rpc_id, response_payload) in drained {
            drained_ids.push(id);
            if let Err(err) = self
                .write_json(&JsonRpcResponse::ok(rpc_id, response_payload))
                .await
            {
                tracing::warn!(
                    session_id = ?self.session_id,
                    permission_id = %id,
                    error = %err,
                    "failed to write auto-policy permission response"
                );
            }
        }
        drained_ids
    }

    pub async fn reply_permission(
        &self,
        permission_id: Uuid,
        reply: PermissionReply,
        grant_rule: Option<&str>,
    ) -> Result<(String, bool, Option<String>), AcpError> {
        let (rpc_id, response_payload, tool_kind, is_allow_option, normalized_rule) = {
            let mut guard = self.shared.lock().await;
            let Some(pending) = guard.pending_permissions.get(&permission_id) else {
                return Err(AcpError::PermissionNotFound);
            };
            let (result_val, is_allow) = match &reply {
                PermissionReply::Cancelled => (permission_cancelled_result(), false),
                PermissionReply::Selected { option_id } => {
                    if !pending
                        .allowed_option_ids
                        .iter()
                        .any(|allowed| allowed == option_id)
                    {
                        return Err(AcpError::InvalidPermissionOption);
                    }
                    let allow = pending
                        .view
                        .options
                        .iter()
                        .find(|o| o.option_id == *option_id)
                        .is_some_and(|o| {
                            matches!(o.kind.as_deref(), Some("allow_once" | "allow_always"))
                        });
                    (permission_selected_result(option_id), allow)
                }
            };
            let normalized_grant = if let Some(raw_rule) = grant_rule {
                if pending.view.tool_kind != "shell" {
                    return Err(AcpError::InvalidPermissionOption);
                }
                let parsed = cockpit_core::shell_policy::parse_shell_rule(raw_rule)
                    .ok_or(AcpError::InvalidPermissionOption)?;
                match parsed.decision {
                    cockpit_core::shell_policy::ShellRuleDecision::Allow if !is_allow => {
                        return Err(AcpError::InvalidPermissionOption);
                    }
                    cockpit_core::shell_policy::ShellRuleDecision::Deny if is_allow => {
                        return Err(AcpError::InvalidPermissionOption);
                    }
                    _ => {}
                }
                Some(parsed.canonical)
            } else {
                None
            };
            let Some(removed) = guard.pending_permissions.remove(&permission_id) else {
                return Err(AcpError::PermissionNotFound);
            };
            let still_pending = !guard.pending_permissions.is_empty();
            guard.status = if still_pending {
                "needs_input".to_owned()
            } else if guard.prompt_in_flight {
                "working".to_owned()
            } else {
                "idle".to_owned()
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
            (
                removed.rpc_id,
                result_val,
                removed.view.tool_kind,
                is_allow,
                normalized_grant,
            )
        };

        self.sync_shim_meta().await;
        self.write_json(&JsonRpcResponse::ok(rpc_id, response_payload))
            .await?;
        Ok((tool_kind, is_allow_option, normalized_rule))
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
        self.sync_shim_meta().await;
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
            if guard.prompt_in_flight
                || guard.load_in_flight
                || self.fork_in_flight.load(Ordering::Acquire)
            {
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
        self.sync_shim_meta().await;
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
            guard.in_flight_prompt_rpc_id = None;
            guard.pending_permissions.clear();
        }
        {
            let mut t_guard = self.transcript.lock().await;
            if let Some(store) = t_guard.as_mut() {
                let _ = store.flush();
            }
        }
        if self.is_shim {
            let _ = self.write_shim_control(&ShimClientMsg::Terminate).await;
        }
        if let Ok(mut guard) = tokio::time::timeout(STDIN_LOCK_TIMEOUT, self.writer.lock()).await {
            drop(guard.take());
        }
        if let Some(tx) = self.shutdown_tx.lock().await.take() {
            let _ = tx.send(DispatcherStopMode::Terminate);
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
                let was_needs_input = guard.status == "needs_input";
                if was_needs_input {
                    guard.status = if guard.prompt_in_flight {
                        "working".to_owned()
                    } else {
                        "idle".to_owned()
                    };
                }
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
                if was_needs_input {
                    if let Some(cb) = &self.notify_cb {
                        let signal = if guard.prompt_in_flight {
                            AcpLifecycleSignal::PermissionResolved {
                                still_pending: false,
                            }
                        } else {
                            AcpLifecycleSignal::TurnCompleted
                        };
                        cb(AcpNotifyEvent::Lifecycle {
                            session_id: self.session_id,
                            signal,
                        });
                    }
                }
            }
            drained
        };
        let had_pending = !pending.is_empty();
        for item in pending {
            let _ = self
                .write_json(&JsonRpcResponse::ok(
                    item.rpc_id,
                    permission_cancelled_result(),
                ))
                .await;
        }
        if had_pending {
            self.sync_shim_meta().await;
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
        let line = serde_json::to_string(msg).map_err(|e| AcpError::Protocol(e.to_string()))?;
        tokio::time::timeout(WRITE_TIMEOUT, async {
            let mut guard = self.writer.lock().await;
            let writer = guard.as_mut().ok_or(AcpError::AlreadyClosed)?;
            match writer {
                AcpTransportWriter::Direct(stdin) => {
                    let mut bytes = line.into_bytes();
                    bytes.push(b'\n');
                    stdin
                        .write_all(&bytes)
                        .await
                        .map_err(|e| AcpError::Io(e.to_string()))?;
                    stdin.flush().await.map_err(|e| AcpError::Io(e.to_string()))
                }
                AcpTransportWriter::Shim(sock) => {
                    write_shim_msg(sock, &ShimClientMsg::Stdin { line })
                        .await
                        .map_err(AcpError::Io)
                }
            }
        })
        .await
        .map_err(|_| AcpError::Timeout("transport write".to_owned()))?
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

        let mut meta_changed = false;
        {
            let mut guard = self.shared.lock().await;
            match kind.as_str() {
                "available_commands_update" => {
                    if let Some(cmds) = update.get("availableCommands").and_then(Value::as_array) {
                        guard.available_commands = cap_and_redact_array(cmds);
                        meta_changed = true;
                    }
                }
                "current_mode_update" => {
                    if let Some(mode_id) = update.get("currentModeId").and_then(Value::as_str) {
                        guard.current_mode = Some(cap_metadata_string(mode_id));
                        meta_changed = true;
                    }
                }
                "config_option_update" => {
                    if let Some(opts) = update.get("configOptions").and_then(Value::as_array) {
                        apply_config_options(&mut guard, opts);
                        meta_changed = true;
                    }
                }
                "usage_update" => {
                    apply_usage_fields(&mut guard.token_usage, &update);
                    meta_changed = true;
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
                    meta_changed = true;
                }
                _ => {}
            }

            let mut t_guard = self.transcript.lock().await;
            guard.push_event(kind, update, &self.broadcast_tx, &mut t_guard);
        }
        if meta_changed {
            self.sync_shim_meta().await;
        }
    }

    async fn handle_server_request(&self, id: Value, method: &str, params: Value) {
        if method != "session/request_permission" {
            let _ = self
                .write_json(&JsonRpcResponse::err(id, -32601, "Method not found"))
                .await;
            return;
        }
        let raw_tool_call = params.get("toolCall");
        let tool_kind = classify_tool_kind(raw_tool_call).to_owned();
        let raw_shell_command = if tool_kind == "shell" {
            extract_shell_command(raw_tool_call)
        } else {
            None
        };
        let mut tool_call = raw_tool_call.cloned();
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
        let mut view = PendingPermissionView {
            id: permission_id,
            tool_kind: tool_kind.clone(),
            title: title.clone(),
            tool_call,
            options,
            shell_command: None,
            shell_cwd_hint: None,
            shell_tokens: Vec::new(),
            default_prefix_len: 0,
            suggested_rules: Vec::new(),
        };

        enum PermissionRequestOutcome {
            AutoApproved(String),
            AutoRejected(Value),
            Pending,
            Rejected,
        }

        let outcome = {
            let mut guard = self.shared.lock().await;
            let cwd = guard.cwd.clone();
            populate_shell_fields(&mut view, raw_shell_command.as_deref(), &cwd);
            if guard.closed {
                PermissionRequestOutcome::Rejected
            } else {
                match evaluate_permission_rules(
                    &tool_kind,
                    raw_shell_command.as_deref(),
                    &guard.auto_approve_tools,
                    &cwd,
                ) {
                    PermissionRuleDecision::AutoApprove => {
                        if let Some(opt_id) = pick_auto_approve_option(&view.options) {
                            let mut t_guard = self.transcript.lock().await;
                            guard.push_event(
                                "permission_auto_approved",
                                json!({
                                    "id": permission_id,
                                    "tool_kind": tool_kind,
                                    "title": title,
                                    "option_id": opt_id,
                                }),
                                &self.broadcast_tx,
                                &mut t_guard,
                            );
                            PermissionRequestOutcome::AutoApproved(opt_id)
                        } else if guard.pending_permissions.len() >= MAX_PENDING_PERMISSIONS {
                            PermissionRequestOutcome::Rejected
                        } else {
                            guard.status = "needs_input".to_owned();
                            guard.pending_permissions.insert(
                                permission_id,
                                PendingPermission {
                                    rpc_id: id.clone(),
                                    view: view.clone(),
                                    allowed_option_ids,
                                    raw_shell_command,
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
                                    title: title
                                        .unwrap_or_else(|| "Permission requested".to_owned()),
                                });
                                cb(AcpNotifyEvent::Lifecycle {
                                    session_id: self.session_id,
                                    signal: AcpLifecycleSignal::PermissionRequested,
                                });
                            }
                            PermissionRequestOutcome::Pending
                        }
                    }
                    PermissionRuleDecision::AutoReject { matched_rule } => {
                        let reject_opt = pick_auto_reject_option(&view.options);
                        let payload = reject_opt
                            .as_deref()
                            .map_or_else(permission_cancelled_result, permission_selected_result);
                        let mut t_guard = self.transcript.lock().await;
                        guard.push_event(
                            "permission_auto_rejected",
                            json!({
                                "id": permission_id,
                                "tool_kind": tool_kind,
                                "title": title,
                                "matched_rule": matched_rule,
                                "option_id": reject_opt,
                            }),
                            &self.broadcast_tx,
                            &mut t_guard,
                        );
                        PermissionRequestOutcome::AutoRejected(payload)
                    }
                    PermissionRuleDecision::Prompt => {
                        if guard.pending_permissions.len() >= MAX_PENDING_PERMISSIONS {
                            PermissionRequestOutcome::Rejected
                        } else {
                            guard.status = "needs_input".to_owned();
                            guard.pending_permissions.insert(
                                permission_id,
                                PendingPermission {
                                    rpc_id: id.clone(),
                                    view: view.clone(),
                                    allowed_option_ids,
                                    raw_shell_command,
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
                                    title: title
                                        .unwrap_or_else(|| "Permission requested".to_owned()),
                                });
                                cb(AcpNotifyEvent::Lifecycle {
                                    session_id: self.session_id,
                                    signal: AcpLifecycleSignal::PermissionRequested,
                                });
                            }
                            PermissionRequestOutcome::Pending
                        }
                    }
                }
            }
        };

        match outcome {
            PermissionRequestOutcome::AutoApproved(opt_id) => {
                if let Err(err) = self
                    .write_json(&JsonRpcResponse::ok(
                        id,
                        permission_selected_result(&opt_id),
                    ))
                    .await
                {
                    tracing::warn!(
                        session_id = ?self.session_id,
                        permission_id = %permission_id,
                        error = %err,
                        "failed to write auto-approved permission response"
                    );
                }
            }
            PermissionRequestOutcome::AutoRejected(payload) => {
                if let Err(err) = self.write_json(&JsonRpcResponse::ok(id, payload)).await {
                    tracing::warn!(
                        session_id = ?self.session_id,
                        permission_id = %permission_id,
                        error = %err,
                        "failed to write auto-rejected permission response"
                    );
                }
            }
            PermissionRequestOutcome::Rejected => {
                if let Err(err) = self
                    .write_json(&JsonRpcResponse::ok(id, permission_cancelled_result()))
                    .await
                {
                    tracing::warn!(
                        session_id = ?self.session_id,
                        permission_id = %permission_id,
                        error = %err,
                        "failed to write cancelled permission response"
                    );
                }
            }
            PermissionRequestOutcome::Pending => {
                self.sync_shim_meta().await;
            }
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
                        .send(DispatcherMsg::Incoming {
                            msg: other,
                            seq: None,
                        })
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

fn validate_acp_session_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_owned())
}

struct InitShutdownGuard {
    handle: Option<AcpHandle>,
}

impl InitShutdownGuard {
    fn new(handle: AcpHandle) -> Self {
        Self {
            handle: Some(handle),
        }
    }

    fn disarm(&mut self) {
        self.handle = None;
    }
}

impl Drop for InitShutdownGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            tokio::spawn(async move {
                handle.shutdown().await;
            });
        }
    }
}

async fn init_acp_session(
    handle: &AcpHandle,
    args: &AcpSpawnArgs,
    cwd_str: &str,
    reader_tx: &mpsc::Sender<DispatcherMsg>,
) -> Result<Vec<String>, AcpError> {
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
    let supports_fork_session = session_caps
        .and_then(|sc| sc.get("fork"))
        .is_some_and(|v| !matches!(v, Value::Null | Value::Bool(false)));
    {
        let mut guard = handle.shared.lock().await;
        guard.supports_image_prompt = supports_image_prompt;
        guard.supports_load_session = supports_load_session;
        guard.supports_list_sessions = supports_list_sessions;
        guard.supports_fork_session = supports_fork_session;
    }

    let mut warnings = Vec::new();
    let acp_session_id = if let Some(raw_fork_src_id) = args.fork_acp_session_id.as_deref() {
        let Some(fork_src_id) = validate_acp_session_id(raw_fork_src_id) else {
            handle.shutdown().await;
            return Err(AcpError::InvalidConfig(
                "invalid fork_acp_session_id".to_owned(),
            ));
        };
        if !supports_fork_session {
            handle.shutdown().await;
            return Err(AcpError::UnsupportedCapability("session/fork".to_owned()));
        }
        let fork_val = match handle
            .control_rpc(
                "session/fork",
                Some(session_fork_params(&fork_src_id, cwd_str)),
            )
            .await
        {
            Ok(val) => val,
            Err(err) => {
                handle.shutdown().await;
                return Err(err);
            }
        };
        handle.ingest_session_metadata(&fork_val).await;
        match fork_val
            .get("sessionId")
            .and_then(Value::as_str)
            .and_then(validate_acp_session_id)
        {
            Some(sid) => sid,
            None => {
                handle.shutdown().await;
                return Err(AcpError::Protocol(
                    "invalid or missing sessionId".to_owned(),
                ));
            }
        }
    } else if let Some(prev_id) = args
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
            .control_rpc("session/load", Some(session_load_params(prev_id, cwd_str)))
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
                    .control_rpc("session/new", Some(session_new_params(cwd_str)))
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
            .control_rpc("session/new", Some(session_new_params(cwd_str)))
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

    if let Some(model_id) = args
        .default_model
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let _ = handle
            .apply_config(AcpConfigUpdate {
                model_id: Some(model_id.to_owned()),
                ..AcpConfigUpdate::default()
            })
            .await;
    }
    if let Some(mode_id) = args
        .default_mode
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let _ = handle
            .apply_config(AcpConfigUpdate {
                mode_id: Some(mode_id.to_owned()),
                ..AcpConfigUpdate::default()
            })
            .await;
    }
    if let Some(level) = args
        .default_thought_level
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let _ = handle
            .apply_config(AcpConfigUpdate {
                config_id: Some("thought_level".to_owned()),
                value: Some(level.to_owned()),
                ..AcpConfigUpdate::default()
            })
            .await;
    }

    Ok(warnings)
}

fn spawn_prompt_waiter(handle: AcpHandle, rx: oneshot::Receiver<Result<Value, JsonRpcError>>) {
    tokio::spawn(async move {
        let result = match rx.await {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(err)) => Err(AcpError::Protocol(format!(
                "session/prompt ({}): {}",
                err.code,
                redact_sensitive(&err.message)
            ))),
            Err(_) => Err(AcpError::AlreadyClosed),
        };
        if handle.detached.load(Ordering::SeqCst) {
            return;
        }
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
                let (next_auto_continue, effective_signal) = {
                    let mut guard = handle.shared.lock().await;
                    let cancelled_max_tokens =
                        guard.cancel_requested && stop_reason == "max_tokens";
                    let effective_stop_reason = if cancelled_max_tokens {
                        "cancelled"
                    } else {
                        &stop_reason
                    };
                    let effective_signal = if cancelled_max_tokens {
                        AcpLifecycleSignal::TurnCancelled
                    } else {
                        signal
                    };
                    let can_auto_continue = !guard.closed
                        && !guard.cancel_requested
                        && stop_reason == "max_tokens"
                        && guard.pending_permissions.is_empty()
                        && !guard.load_in_flight
                        && !handle.fork_in_flight.load(Ordering::Acquire)
                        && guard.auto_continue_count < MAX_AUTO_CONTINUES_ON_MAX_TOKENS;
                    let closed = guard.closed;
                    let hit_cap = !closed
                        && !guard.cancel_requested
                        && stop_reason == "max_tokens"
                        && guard.auto_continue_count >= MAX_AUTO_CONTINUES_ON_MAX_TOKENS;
                    let attempt = if can_auto_continue {
                        let next_attempt = guard.auto_continue_count.saturating_add(1);
                        guard.auto_continue_count = next_attempt;
                        guard.prompt_in_flight = true;
                        guard.in_flight_prompt_rpc_id = None;
                        guard.status = "working".to_owned();
                        Some(next_attempt)
                    } else {
                        guard.auto_continue_count = 0;
                        guard.cancel_requested = false;
                        guard.prompt_in_flight = false;
                        guard.in_flight_prompt_rpc_id = None;
                        if !closed {
                            guard.status = "idle".to_owned();
                        }
                        None
                    };
                    {
                        let mut t_guard = handle.transcript.lock().await;
                        if let Some(store) = t_guard.as_mut() {
                            let _ = store.flush();
                        }
                        if !closed {
                            if let Some(usage_val) = val.get("usage").filter(|v| v.is_object()) {
                                apply_usage_fields(&mut guard.token_usage, usage_val);
                                guard.push_event(
                                    "usage_update",
                                    usage_val.clone(),
                                    &handle.broadcast_tx,
                                    &mut t_guard,
                                );
                            }
                            let turn_end_payload = if attempt.is_some() {
                                json!({ "stopReason": effective_stop_reason, "autoContinuing": true })
                            } else {
                                json!({ "stopReason": effective_stop_reason })
                            };
                            guard.push_event(
                                "turn_end",
                                turn_end_payload,
                                &handle.broadcast_tx,
                                &mut t_guard,
                            );
                            if hit_cap {
                                guard.push_event(
                                    "system_note",
                                    json!({
                                        "text": format!(
                                            "Auto-continue limit reached ({MAX_AUTO_CONTINUES_ON_MAX_TOKENS}/{MAX_AUTO_CONTINUES_ON_MAX_TOKENS}). Send a message to continue."
                                        )
                                    }),
                                    &handle.broadcast_tx,
                                    &mut t_guard,
                                );
                            }
                        }
                    }
                    if attempt.is_none() && !closed {
                        if let Some(cb) = &handle.notify_cb {
                            cb(AcpNotifyEvent::Lifecycle {
                                session_id: handle.session_id,
                                signal: effective_signal,
                            });
                        }
                    }
                    (attempt, effective_signal)
                };
                let _ = effective_signal;
                if let Some(attempt) = next_auto_continue {
                    match handle.dispatch_auto_continue(attempt).await {
                        AutoContinueOutcome::Dispatched => {}
                        AutoContinueOutcome::AbortedCancelled => {
                            let mut guard = handle.shared.lock().await;
                            let closed = guard.closed;
                            guard.prompt_in_flight = false;
                            guard.in_flight_prompt_rpc_id = None;
                            guard.auto_continue_count = 0;
                            guard.cancel_requested = false;
                            if !closed {
                                guard.status = "idle".to_owned();
                                let mut t_guard = handle.transcript.lock().await;
                                if let Some(store) = t_guard.as_mut() {
                                    let _ = store.flush();
                                }
                                guard.push_event(
                                    "turn_end",
                                    json!({ "stopReason": "cancelled" }),
                                    &handle.broadcast_tx,
                                    &mut t_guard,
                                );
                                drop(t_guard);
                                if let Some(cb) = &handle.notify_cb {
                                    cb(AcpNotifyEvent::Lifecycle {
                                        session_id: handle.session_id,
                                        signal: AcpLifecycleSignal::TurnCancelled,
                                    });
                                }
                            }
                            drop(guard);
                            handle.cancel_all_pending_permissions().await;
                            handle.sync_shim_meta().await;
                        }
                        AutoContinueOutcome::AbortedBlocked => {
                            let mut guard = handle.shared.lock().await;
                            let closed = guard.closed;
                            guard.prompt_in_flight = false;
                            guard.in_flight_prompt_rpc_id = None;
                            guard.auto_continue_count = 0;
                            guard.cancel_requested = false;
                            if !closed {
                                guard.status = if guard.pending_permissions.is_empty() {
                                    "idle".to_owned()
                                } else {
                                    "needs_input".to_owned()
                                };
                                let mut t_guard = handle.transcript.lock().await;
                                if let Some(store) = t_guard.as_mut() {
                                    let _ = store.flush();
                                }
                                guard.push_event(
                                    "turn_end",
                                    json!({ "stopReason": "max_tokens" }),
                                    &handle.broadcast_tx,
                                    &mut t_guard,
                                );
                                drop(t_guard);
                                if let Some(cb) = &handle.notify_cb {
                                    cb(AcpNotifyEvent::Lifecycle {
                                        session_id: handle.session_id,
                                        signal: AcpLifecycleSignal::TurnCompleted,
                                    });
                                }
                            }
                            drop(guard);
                            handle.sync_shim_meta().await;
                        }
                        AutoContinueOutcome::Failed(err) => {
                            let msg = redact_sensitive(&err.to_string());
                            let mut guard = handle.shared.lock().await;
                            let closed = guard.closed;
                            guard.prompt_in_flight = false;
                            guard.in_flight_prompt_rpc_id = None;
                            guard.auto_continue_count = 0;
                            guard.cancel_requested = false;
                            if !closed {
                                guard.status = "errored".to_owned();
                                let mut t_guard = handle.transcript.lock().await;
                                if let Some(store) = t_guard.as_mut() {
                                    let _ = store.flush();
                                }
                                guard.push_event(
                                    "error",
                                    json!({ "message": msg }),
                                    &handle.broadcast_tx,
                                    &mut t_guard,
                                );
                                drop(t_guard);
                                if let Some(cb) = &handle.notify_cb {
                                    cb(AcpNotifyEvent::Lifecycle {
                                        session_id: handle.session_id,
                                        signal: AcpLifecycleSignal::ProtocolError,
                                    });
                                }
                            }
                            drop(guard);
                            handle.cancel_all_pending_permissions().await;
                            handle.sync_shim_meta().await;
                        }
                    }
                } else {
                    handle.cancel_all_pending_permissions().await;
                    handle.sync_shim_meta().await;
                }
            }
            Err(err) => {
                handle.cancel_all_pending_permissions().await;
                let msg = redact_sensitive(&err.to_string());
                {
                    let mut guard = handle.shared.lock().await;
                    guard.prompt_in_flight = false;
                    guard.in_flight_prompt_rpc_id = None;
                    guard.auto_continue_count = 0;
                    guard.cancel_requested = false;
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
                handle.sync_shim_meta().await;
            }
        }
    });
}

async fn connect_shim_with_retry(
    socket_path: &std::path::Path,
    timeout: Duration,
) -> Result<UnixStream, AcpError> {
    let deadline = tokio::time::Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(tokio::time::Instant::now);
    loop {
        match UnixStream::connect(socket_path).await {
            Ok(stream) => return Ok(stream),
            Err(err) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(AcpError::Timeout(format!(
                        "acp-shim socket did not appear at {}: {err}",
                        socket_path.display()
                    )));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

async fn read_next_shim_msg(
    reader: &mut BufReader<OwnedReadHalf>,
    buf: &mut Vec<u8>,
    timeout: Duration,
) -> Result<ShimServerMsg, AcpError> {
    tokio::time::timeout(timeout, async {
        loop {
            let status = read_bounded_line(reader, buf, MAX_SHIM_SERVER_LINE_BYTES)
                .await
                .map_err(|e| AcpError::Io(e.to_string()))?;
            match status {
                BoundedLine::Eof => return Err(AcpError::AlreadyClosed),
                BoundedLine::TooLong => continue,
                BoundedLine::Line => {}
            }
            let line = String::from_utf8_lossy(buf);
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            return serde_json::from_str::<ShimServerMsg>(trimmed)
                .map_err(|e| AcpError::Protocol(format!("invalid acp-shim frame: {e}")));
        }
    })
    .await
    .map_err(|_| AcpError::Timeout("acp-shim attach response".to_owned()))?
}

fn spawn_shim_reader(
    mut reader: BufReader<OwnedReadHalf>,
    pending_rpcs: PendingRpcMap,
    reader_tx: mpsc::Sender<DispatcherMsg>,
    shared: Arc<Mutex<SharedState>>,
    stderr_ring: Arc<Mutex<VecDeque<String>>>,
    detached: Arc<AtomicBool>,
) {
    tokio::spawn(async move {
        let mut buf = Vec::with_capacity(4096);
        loop {
            let Ok(status) =
                read_bounded_line(&mut reader, &mut buf, MAX_SHIM_SERVER_LINE_BYTES).await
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
            let Ok(frame) = serde_json::from_str::<ShimServerMsg>(trimmed) else {
                continue;
            };
            match frame {
                ShimServerMsg::Stdout { seq, line } => {
                    let trimmed_line = line.trim();
                    if trimmed_line.is_empty() {
                        let mut guard = shared.lock().await;
                        if seq > guard.last_shim_seq {
                            guard.last_shim_seq = seq;
                        }
                        continue;
                    }
                    let Ok(msg) = parse_incoming_line(trimmed_line) else {
                        let mut guard = shared.lock().await;
                        if seq > guard.last_shim_seq {
                            guard.last_shim_seq = seq;
                        }
                        continue;
                    };
                    match msg {
                        IncomingMessage::Response { id, result, error } => {
                            {
                                let mut guard = shared.lock().await;
                                if seq > guard.last_shim_seq {
                                    guard.last_shim_seq = seq;
                                }
                            }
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
                                .send(DispatcherMsg::Incoming {
                                    msg: other,
                                    seq: Some(seq),
                                })
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
                ShimServerMsg::Stderr { line } => {
                    let mut ring = stderr_ring.lock().await;
                    if ring.len() >= MAX_SHIM_STDERR_LINES {
                        ring.pop_front();
                    }
                    ring.push_back(line);
                }
                ShimServerMsg::Exited { exit_code } => {
                    if !detached.load(Ordering::SeqCst) {
                        pending_rpcs.lock().await.clear();
                        let _ = reader_tx
                            .send(DispatcherMsg::ShimExited { exit_code })
                            .await;
                    }
                    return;
                }
                ShimServerMsg::Attached { .. } => {}
            }
        }
        if !detached.load(Ordering::SeqCst) {
            pending_rpcs.lock().await.clear();
            let _ = reader_tx.send(DispatcherMsg::StdoutEof).await;
        }
    });
}

fn spawn_dispatcher(
    handle: AcpHandle,
    mut reader_rx: mpsc::Receiver<DispatcherMsg>,
    mut shutdown_rx: oneshot::Receiver<DispatcherStopMode>,
    done_tx: watch::Sender<bool>,
    proc: DispatcherProcess,
) {
    tokio::spawn(async move {
        let mut shim_exit_code: Option<Option<i32>> = None;
        let stop_mode = loop {
            tokio::select! {
                mode = &mut shutdown_rx => {
                    break mode.unwrap_or(DispatcherStopMode::Terminate);
                }
                maybe_msg = reader_rx.recv() => {
                    let Some(msg) = maybe_msg else {
                        break DispatcherStopMode::Terminate;
                    };
                    match msg {
                        DispatcherMsg::Incoming { msg, seq } => {
                            match msg {
                                IncomingMessage::Notification { method, params } => {
                                    handle.handle_notification(&method, params).await;
                                }
                                IncomingMessage::ServerRequest { id, method, params } => {
                                    handle.handle_server_request(id, &method, params).await;
                                }
                                IncomingMessage::Response { .. } => {}
                            }
                            if let Some(s) = seq {
                                let mut guard = handle.shared.lock().await;
                                if s > guard.last_shim_seq {
                                    guard.last_shim_seq = s;
                                }
                            }
                        }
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
                        DispatcherMsg::ShimExited { exit_code } => {
                            shim_exit_code = Some(exit_code);
                            break DispatcherStopMode::Terminate;
                        }
                        DispatcherMsg::StdoutEof => {
                            break DispatcherStopMode::Terminate;
                        }
                    }
                }
            }
        };
        if stop_mode == DispatcherStopMode::Detach {
            while let Ok(msg) = reader_rx.try_recv() {
                if let DispatcherMsg::Incoming { msg: incoming, seq } = msg {
                    match incoming {
                        IncomingMessage::Notification { method, params } => {
                            handle.handle_notification(&method, params).await;
                        }
                        IncomingMessage::ServerRequest { id, method, params } => {
                            handle.handle_server_request(id, &method, params).await;
                        }
                        IncomingMessage::Response { .. } => {}
                    }
                    if let Some(s) = seq {
                        let mut guard = handle.shared.lock().await;
                        if s > guard.last_shim_seq {
                            guard.last_shim_seq = s;
                        }
                    }
                }
            }
            handle.sync_shim_meta().await;
            {
                let mut guard = handle.writer.lock().await;
                drop(guard.take());
            }
            {
                let mut t_guard = handle.transcript.lock().await;
                if let Some(store) = t_guard.as_mut() {
                    let _ = store.flush();
                }
            }
            let _ = done_tx.send(true);
            return;
        }
        let was_closed_before = handle.shared.lock().await.closed;
        if !was_closed_before {
            handle.cancel_all_pending_permissions().await;
        }
        let clean = match proc {
            DispatcherProcess::Direct(mut child_proc) => {
                child_proc.terminate_gracefully().await;
                child_proc
                    .child
                    .try_wait()
                    .ok()
                    .flatten()
                    .map(|s| s.success())
                    .unwrap_or(false)
            }
            DispatcherProcess::Shim => shim_exit_code.flatten().map(|c| c == 0).unwrap_or(false),
        };
        {
            let mut guard = handle.shared.lock().await;
            let was_closed = guard.closed;
            guard.closed = true;
            guard.prompt_in_flight = false;
            guard.in_flight_prompt_rpc_id = None;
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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use cockpit_core::SessionId;
    use serde_json::{json, Value};
    use tokio::process::Command;
    use uuid::Uuid;

    use super::{
        classify_tool_kind, pick_auto_approve_option, AcpHandle, AcpSpawnArgs,
        PendingPermissionView, PermissionOptionView, PersistedPendingPermission, SharedState,
        ShimSessionMeta, TokenUsage, TranscriptEntry, MAX_AUTO_CONTINUES_ON_MAX_TOKENS,
        MAX_RING_BYTES, MAX_RING_EVENTS,
    };

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Result<Self, std::io::Error> {
            let short: String = Uuid::new_v4()
                .simple()
                .to_string()
                .chars()
                .take(8)
                .collect();
            let path = std::env::temp_dir().join(format!("acp-ac-{label}-{short}"));
            fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    async fn spawn_max_tokens_mock(
        dir: &TestDir,
        max_tokens_count: usize,
    ) -> Result<(AcpHandle, PathBuf), Box<dyn std::error::Error>> {
        let count_path = dir.0.join("prompt_count");
        let script_path = dir.0.join("mock_max_tokens.sh");
        let script = format!(
            "#!/bin/sh\nCOUNT_FILE='{count_file}'\nLIMIT={limit}\nwhile IFS= read -r line; do\n  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9][0-9]*\\).*/\\1/p')\n  case \"$line\" in\n    *'\"method\":\"initialize\"'*)\n      printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"protocolVersion\":1}}}}\\n' \"$id\"\n      ;;\n    *'\"method\":\"session/new\"'*)\n      printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"sessionId\":\"remote-ac\",\"models\":{{\"currentModelId\":\"m1\",\"availableModels\":[]}},\"modes\":{{\"currentModeId\":\"ask\",\"availableModes\":[]}}}}}}\\n' \"$id\"\n      ;;\n    *'\"method\":\"session/prompt\"'*)\n      c=0\n      if [ -f \"$COUNT_FILE\" ]; then c=$(cat \"$COUNT_FILE\"); fi\n      c=$((c + 1))\n      printf '%s' \"$c\" > \"$COUNT_FILE\"\n      if [ \"$c\" -le \"$LIMIT\" ]; then\n        printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"stopReason\":\"max_tokens\"}}}}\\n' \"$id\"\n      else\n        printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"stopReason\":\"end_turn\"}}}}\\n' \"$id\"\n      fi\n      ;;\n  esac\ndone\n",
            count_file = count_path.display(),
            limit = max_tokens_count
        );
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
            command: "mock".to_owned(),
            cwd: dir.0.clone(),
            env: HashMap::new(),
            args: Vec::new(),
            transcripts_dir: dir.0.join("transcripts"),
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
        Ok((handle, count_path))
    }

    async fn wait_until_idle(handle: &AcpHandle) -> Result<(), Box<dyn std::error::Error>> {
        let deadline = Instant::now()
            .checked_add(Duration::from_secs(5))
            .ok_or("deadline overflow")?;
        loop {
            let snap = handle.snapshot().await;
            if snap.status == "idle" {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!("timed out waiting for idle, status={}", snap.status).into());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    #[tokio::test]
    async fn auto_continues_on_max_tokens_until_end_turn() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = TestDir::new("until-end")?;
        let (handle, count_path) = spawn_max_tokens_mock(&dir, 2).await?;
        handle.send_prompt("start").await?;
        wait_until_idle(&handle).await?;

        let count_str = fs::read_to_string(&count_path)?;
        assert_eq!(count_str.trim(), "3");

        let events = handle.events_after(0).await;
        let turn_ends: Vec<&Value> = events
            .iter()
            .filter(|e| e.kind == "turn_end")
            .map(|e| &e.payload)
            .collect();
        assert_eq!(turn_ends.len(), 3);
        assert_eq!(
            turn_ends
                .first()
                .and_then(|v| v.get("autoContinuing"))
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            turn_ends
                .get(1)
                .and_then(|v| v.get("autoContinuing"))
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            turn_ends
                .get(2)
                .and_then(|v| v.get("stopReason"))
                .and_then(Value::as_str),
            Some("end_turn")
        );
        assert!(turn_ends
            .get(2)
            .and_then(|v| v.get("autoContinuing"))
            .is_none());

        handle.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn auto_continue_stops_at_max_cap() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("max-cap")?;
        let (handle, count_path) = spawn_max_tokens_mock(&dir, 99).await?;
        handle.send_prompt("start").await?;
        wait_until_idle(&handle).await?;

        let expected_prompts = usize::from(MAX_AUTO_CONTINUES_ON_MAX_TOKENS).saturating_add(1);
        let count_str = fs::read_to_string(&count_path)?;
        assert_eq!(count_str.trim(), expected_prompts.to_string());

        let events = handle.events_after(0).await;
        let expected_note = format!(
            "Auto-continue limit reached ({MAX_AUTO_CONTINUES_ON_MAX_TOKENS}/{MAX_AUTO_CONTINUES_ON_MAX_TOKENS})"
        );
        let hit_limit_note = events.iter().any(|e| {
            e.kind == "system_note"
                && e.payload
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.contains(&expected_note))
        });
        assert!(hit_limit_note);

        handle.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn auto_continue_respects_cancel_and_emits_cancelled_turn_end(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("cancel-ac")?;
        let count_path = dir.0.join("prompt_count");
        let script_path = dir.0.join("mock_cancel_max_tokens.sh");
        let script = format!(
            "#!/bin/sh\nCOUNT_FILE='{count_file}'\nwhile IFS= read -r line; do\n  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9][0-9]*\\).*/\\1/p')\n  case \"$line\" in\n    *'\"method\":\"initialize\"'*)\n      printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"protocolVersion\":1}}}}\\n' \"$id\"\n      ;;\n    *'\"method\":\"session/new\"'*)\n      printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"sessionId\":\"remote-ac\",\"models\":{{\"currentModelId\":\"m1\",\"availableModels\":[]}},\"modes\":{{\"currentModeId\":\"ask\",\"availableModes\":[]}}}}}}\\n' \"$id\"\n      ;;\n    *'\"method\":\"session/prompt\"'*)\n      c=0\n      if [ -f \"$COUNT_FILE\" ]; then c=$(cat \"$COUNT_FILE\"); fi\n      c=$((c + 1))\n      printf '%s' \"$c\" > \"$COUNT_FILE\"\n      sleep 0.15\n      printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"stopReason\":\"max_tokens\"}}}}\\n' \"$id\"\n      ;;\n  esac\ndone\n",
            count_file = count_path.display(),
        );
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
            command: "mock".to_owned(),
            cwd: dir.0.clone(),
            env: HashMap::new(),
            args: Vec::new(),
            transcripts_dir: dir.0.join("transcripts"),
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
        handle.send_prompt("start").await?;
        tokio::time::sleep(Duration::from_millis(40)).await;
        handle.cancel().await?;
        wait_until_idle(&handle).await?;

        let count_str = fs::read_to_string(&count_path)?;
        assert_eq!(count_str.trim(), "1");

        let events = handle.events_after(0).await;
        let turn_ends: Vec<&Value> = events
            .iter()
            .filter(|e| e.kind == "turn_end")
            .map(|e| &e.payload)
            .collect();
        assert_eq!(turn_ends.len(), 1);
        assert_eq!(
            turn_ends
                .first()
                .and_then(|v| v.get("stopReason"))
                .and_then(Value::as_str),
            Some("cancelled")
        );
        assert!(turn_ends
            .first()
            .and_then(|v| v.get("autoContinuing"))
            .is_none());

        handle.shutdown().await;
        Ok(())
    }

    #[test]
    fn shim_session_meta_defaults_supports_fork_session_to_false(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let legacy_json = r#"{
            "acp_session_id": "legacy-1",
            "supports_image_prompt": false,
            "supports_load_session": true,
            "supports_list_sessions": false,
            "current_model": null,
            "available_models": [],
            "current_mode": null,
            "available_modes": [],
            "current_thought_level": null,
            "config_options": [],
            "available_commands": [],
            "token_usage": {
                "input_tokens": null,
                "output_tokens": null,
                "total_tokens": null,
                "context_limit": null
            },
            "latest_plan": null,
            "status": "idle",
            "prompt_in_flight": false,
            "in_flight_prompt_rpc_id": null,
            "pending_permissions": [],
            "next_rpc_id": 1,
            "last_shim_seq": 0,
            "warnings": []
        }"#;
        let parsed: ShimSessionMeta = serde_json::from_str(legacy_json)?;
        assert!(!parsed.supports_fork_session);
        assert!(parsed.supports_load_session);
        Ok(())
    }

    #[test]
    fn classify_tool_kind_handles_all_categories() {
        assert_eq!(classify_tool_kind(None), "other");
        assert_eq!(
            classify_tool_kind(Some(
                &json!({ "title": "invoke_subagent", "kind": "subagent" })
            )),
            "subagent"
        );
        assert_eq!(
            classify_tool_kind(Some(&json!({ "title": "write_file", "kind": "write" }))),
            "edit"
        );
        assert_eq!(
            classify_tool_kind(Some(&json!({ "title": "read_file", "kind": "read" }))),
            "read"
        );
        assert_eq!(
            classify_tool_kind(Some(&json!({ "title": "grep_search", "kind": "search" }))),
            "search"
        );
        assert_eq!(
            classify_tool_kind(Some(&json!({ "title": "run_command", "kind": "execute" }))),
            "shell"
        );
        assert_eq!(
            classify_tool_kind(Some(&json!({ "title": "fetch_url", "kind": "fetch" }))),
            "other"
        );
        assert_eq!(
            classify_tool_kind(Some(
                &json!({ "title": "bash: cat read_file.py", "kind": "execute" })
            )),
            "shell"
        );
        assert_eq!(
            classify_tool_kind(Some(&json!({ "title": "read_file then run_command" }))),
            "shell"
        );
        assert_eq!(
            classify_tool_kind(Some(&json!({ "title": "custom_tool", "kind": "misc" }))),
            "other"
        );
        assert_eq!(
            classify_tool_kind(Some(&json!({ "title": "invoke_subagent", "kind": "edit" }))),
            "edit"
        );
    }

    #[test]
    fn pick_auto_approve_option_prefers_allow_once_and_rejects_disallow() {
        let deny = PermissionOptionView {
            option_id: "deny".to_owned(),
            name: "Deny".to_owned(),
            kind: Some("reject_once".to_owned()),
        };
        let disallow = PermissionOptionView {
            option_id: "disallow".to_owned(),
            name: "Do not allow".to_owned(),
            kind: None,
        };
        let once = PermissionOptionView {
            option_id: "once".to_owned(),
            name: "Allow once".to_owned(),
            kind: Some("allow_once".to_owned()),
        };
        let always = PermissionOptionView {
            option_id: "always".to_owned(),
            name: "Allow always".to_owned(),
            kind: Some("allow_always".to_owned()),
        };
        let untyped_allow = PermissionOptionView {
            option_id: "allow".to_owned(),
            name: "Allow".to_owned(),
            kind: None,
        };
        let opts = vec![deny.clone(), always.clone(), once];
        assert_eq!(pick_auto_approve_option(&opts).as_deref(), Some("once"));

        let always_only = vec![deny.clone(), always];
        assert_eq!(
            pick_auto_approve_option(&always_only).as_deref(),
            Some("always")
        );

        let disallow_only = vec![deny, disallow];
        assert_eq!(pick_auto_approve_option(&disallow_only), None);

        let untyped = vec![untyped_allow];
        assert_eq!(pick_auto_approve_option(&untyped).as_deref(), Some("allow"));
    }

    #[test]
    fn apply_shim_meta_backfills_empty_tool_kind() {
        let session_id = SessionId(Uuid::new_v4());
        let mut state = SharedState::new(
            session_id,
            "cmd".to_owned(),
            "/tmp".to_owned(),
            0,
            Vec::new(),
        );
        let perm_id = Uuid::new_v4();
        let meta = ShimSessionMeta {
            acp_session_id: "acp-1".to_owned(),
            supports_image_prompt: false,
            supports_load_session: false,
            supports_list_sessions: false,
            supports_fork_session: false,
            current_model: None,
            available_models: Vec::new(),
            current_mode: None,
            available_modes: Vec::new(),
            current_thought_level: None,
            config_options: Vec::new(),
            available_commands: Vec::new(),
            token_usage: TokenUsage::default(),
            latest_plan: None,
            status: "needs_input".to_owned(),
            prompt_in_flight: true,
            in_flight_prompt_rpc_id: None,
            pending_permissions: vec![PersistedPendingPermission {
                rpc_id: json!(1),
                view: PendingPermissionView {
                    id: perm_id,
                    tool_kind: String::new(),
                    title: Some("run_command".to_owned()),
                    tool_call: Some(json!({ "kind": "execute", "title": "bash: ls" })),
                    options: Vec::new(),
                    shell_command: None,
                    shell_cwd_hint: None,
                    shell_tokens: Vec::new(),
                    default_prefix_len: 0,
                    suggested_rules: Vec::new(),
                },
                allowed_option_ids: Vec::new(),
            }],
            auto_approve_tools: Vec::new(),
            next_rpc_id: 2,
            last_shim_seq: 1,
            warnings: Vec::new(),
        };
        state.apply_shim_meta(meta);
        assert_eq!(
            state
                .pending_permissions
                .get(&perm_id)
                .map(|p| p.view.tool_kind.as_str()),
            Some("shell")
        );
    }

    #[test]
    fn normalize_auto_approve_tools_filters_and_deduplicates() {
        let out = cockpit_core::normalize_auto_approve_tools(vec![
            "EDIT".to_owned(),
            "read".to_owned(),
            "bogus".to_owned(),
            "edit".to_owned(),
            " subagent ".to_owned(),
        ]);
        assert_eq!(out, vec!["edit", "read", "subagent"]);
    }

    #[test]
    fn hydrate_ring_populates_snapshot_and_enforces_bounds() {
        let session_id = SessionId(Uuid::new_v4());
        let mut state = SharedState::new(
            session_id,
            "cmd".to_owned(),
            "/tmp".to_owned(),
            10,
            Vec::new(),
        );
        let mut entries = Vec::new();
        for seq in 1..=(MAX_RING_EVENTS as u64 + 5) {
            entries.push(TranscriptEntry {
                seq,
                ts_ms: seq * 100,
                kind: "user_message".to_owned(),
                payload: json!({ "content": { "type": "text", "text": format!("e-{seq}") } }),
            });
        }
        state.hydrate_ring(entries);
        let snap = state.snapshot(Vec::new());
        assert_eq!(snap.recent_events.len(), MAX_RING_EVENTS);
        assert_eq!(snap.recent_events.first().map(|e| e.seq), Some(6));
        assert_eq!(
            snap.recent_events.last().map(|e| e.seq),
            Some(MAX_RING_EVENTS as u64 + 5)
        );
        assert_eq!(snap.last_seq, MAX_RING_EVENTS as u64 + 5);
        assert_eq!(state.next_seq, MAX_RING_EVENTS as u64 + 6);
        assert!(state.ring_bytes <= MAX_RING_BYTES);

        let mut byte_state = SharedState::new(
            session_id,
            "cmd".to_owned(),
            "/tmp".to_owned(),
            0,
            Vec::new(),
        );
        let big_text = "x".repeat(MAX_RING_BYTES / 2);
        byte_state.hydrate_ring(vec![
            TranscriptEntry {
                seq: 1,
                ts_ms: 1,
                kind: "user_message".to_owned(),
                payload: json!({ "content": { "type": "text", "text": big_text } }),
            },
            TranscriptEntry {
                seq: 2,
                ts_ms: 2,
                kind: "user_message".to_owned(),
                payload: json!({ "content": { "type": "text", "text": big_text } }),
            },
            TranscriptEntry {
                seq: 3,
                ts_ms: 3,
                kind: "user_message".to_owned(),
                payload: json!({ "content": { "type": "text", "text": big_text } }),
            },
        ]);
        assert!(byte_state.ring_bytes <= MAX_RING_BYTES);
        assert_eq!(byte_state.ring.len(), 1);
        assert_eq!(
            byte_state
                .snapshot(Vec::new())
                .recent_events
                .first()
                .map(|e| e.seq),
            Some(3)
        );
    }

    #[test]
    fn helper_functions_cover_permission_metadata_and_validation() {
        let reject_once = PermissionOptionView {
            option_id: "ro".to_owned(),
            name: "Reject once".to_owned(),
            kind: Some("reject_once".to_owned()),
        };
        let reject_always = PermissionOptionView {
            option_id: "ra".to_owned(),
            name: "Reject always".to_owned(),
            kind: Some("reject_always".to_owned()),
        };
        let untyped_deny = PermissionOptionView {
            option_id: "deny".to_owned(),
            name: "Deny".to_owned(),
            kind: None,
        };
        let allow_only = PermissionOptionView {
            option_id: "allow".to_owned(),
            name: "Allow".to_owned(),
            kind: Some("allow_once".to_owned()),
        };
        assert_eq!(
            super::pick_auto_reject_option(&[reject_always.clone(), reject_once]).as_deref(),
            Some("ro")
        );
        assert_eq!(
            super::pick_auto_reject_option(&[reject_always]).as_deref(),
            Some("ra")
        );
        assert_eq!(
            super::pick_auto_reject_option(&[untyped_deny]).as_deref(),
            Some("deny")
        );
        assert_eq!(super::pick_auto_reject_option(&[allow_only]), None);

        assert_eq!(super::extract_shell_command(None), None);
        assert_eq!(
            super::extract_shell_command(Some(
                &json!({ "rawInput": { "CommandLine": " ls -la " } })
            ))
            .as_deref(),
            Some("ls -la")
        );
        assert_eq!(
            super::extract_shell_command(Some(&json!({ "args": { "cmd": "cargo test" } })))
                .as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            super::extract_shell_command(Some(&json!({ "rawInput": { "command": "   " } }))),
            None
        );

        let mut view = PendingPermissionView {
            id: Uuid::new_v4(),
            tool_kind: "read".to_owned(),
            title: None,
            tool_call: None,
            options: Vec::new(),
            shell_command: None,
            shell_cwd_hint: None,
            shell_tokens: Vec::new(),
            default_prefix_len: 0,
            suggested_rules: Vec::new(),
        };
        super::populate_shell_fields(&mut view, Some("git status"), "/tmp");
        assert!(view.shell_command.is_none());
        view.tool_kind = "shell".to_owned();
        super::populate_shell_fields(&mut view, None, "/tmp");
        assert!(view.shell_command.is_none());
        super::populate_shell_fields(&mut view, Some("git status"), "/tmp");
        assert_eq!(view.shell_command.as_deref(), Some("git status"));
        assert!(!view.suggested_rules.is_empty());

        let mut usage = TokenUsage::default();
        super::apply_usage_fields(
            &mut usage,
            &json!({ "inputTokens": 10, "outputTokens": 20, "used": 30, "size": 100 }),
        );
        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(20));
        assert_eq!(usage.total_tokens, Some(30));
        assert_eq!(usage.context_limit, Some(100));

        assert_eq!(super::cap_metadata_string("short"), "short");
        let long_utf8 = "é".repeat(200);
        let capped = super::cap_metadata_string(&long_utf8);
        assert!(capped.len() <= 256);
        assert!(long_utf8.starts_with(&capped));

        let mut state = SharedState::new(
            SessionId(Uuid::new_v4()),
            "cmd".to_owned(),
            "/tmp".to_owned(),
            0,
            Vec::new(),
        );
        let opts = vec![
            json!({ "id": "thought_level", "currentValue": "high" }),
            json!({ "id": "model", "category": "model", "currentValue": "m-next" }),
            json!({ "id": "mode", "category": "mode", "currentValue": "code" }),
        ];
        let applied = super::apply_config_options(&mut state, &opts);
        assert_eq!(applied.len(), 3);
        assert_eq!(state.current_thought_level.as_deref(), Some("high"));
        assert_eq!(state.current_model.as_deref(), Some("m-next"));
        assert_eq!(state.current_mode.as_deref(), Some("code"));

        assert_eq!(
            super::validate_acp_session_id("  abc-123  ").as_deref(),
            Some("abc-123")
        );
        assert_eq!(super::validate_acp_session_id("   "), None);
        assert_eq!(super::validate_acp_session_id("bad\nid"), None);
        assert_eq!(super::validate_acp_session_id(&"a".repeat(257)), None);

        assert!(matches!(
            super::evaluate_permission_rules(
                "shell",
                Some("git status"),
                &["shell:git status".to_owned()],
                "/tmp"
            ),
            super::PermissionRuleDecision::AutoApprove
        ));
        assert!(matches!(
            super::evaluate_permission_rules(
                "shell",
                Some("git push"),
                &["!shell:git push".to_owned()],
                "/tmp"
            ),
            super::PermissionRuleDecision::AutoReject { .. }
        ));
        assert!(matches!(
            super::evaluate_permission_rules("shell", Some("ls"), &[], "/tmp"),
            super::PermissionRuleDecision::Prompt
        ));
    }
}
