//! Execution session metadata, profiles, and active session registry.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{NavigationContextId, ProfileId, RoleId, SessionId, WorkspaceId};

fn default_profile_icon() -> String {
    "⚡".to_owned()
}

const fn default_true() -> bool {
    true
}

/// Strategy for pasting a cached Whiteboard PNG into a terminal session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImagePasteMode {
    #[default]
    Auto,
    BracketedPath,
    AtPath,
    Disabled,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitCodeAction {
    Close,
    Suspend,
    #[default]
    Archive,
}

const fn default_zero_exit_action() -> ExitCodeAction {
    ExitCodeAction::Archive
}

const fn default_nonzero_exit_action() -> ExitCodeAction {
    ExitCodeAction::Suspend
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitCodePolicy {
    #[serde(default = "default_zero_exit_action")]
    pub on_zero: ExitCodeAction,
    #[serde(default = "default_nonzero_exit_action")]
    pub on_nonzero: ExitCodeAction,
    #[serde(default)]
    pub overrides: HashMap<i32, ExitCodeAction>,
}

impl Default for ExitCodePolicy {
    fn default() -> Self {
        Self {
            on_zero: default_zero_exit_action(),
            on_nonzero: default_nonzero_exit_action(),
            overrides: HashMap::new(),
        }
    }
}

impl ExitCodePolicy {
    #[must_use]
    pub fn resolve(&self, exit_code: Option<i32>, signal: Option<i32>) -> ExitCodeAction {
        let code = exit_code.or_else(|| signal.map(|s| 128_i32.saturating_add(s)));
        if let Some(c) = code {
            if let Some(action) = self.overrides.get(&c) {
                return *action;
            }
            if c == 0 {
                return self.on_zero;
            }
        }
        self.on_nonzero
    }
}

pub const fn default_bell_action() -> Option<AttentionState> {
    Some(AttentionState::NeedsInput)
}

fn deserialize_opt_opt<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

#[derive(Deserialize)]
struct RawAgentBehavior {
    #[serde(default)]
    start_extra_argv: Vec<String>,
    #[serde(default)]
    resume_argv: Vec<String>,
    #[serde(default)]
    detect_fd_globs: Vec<String>,
    #[serde(default)]
    needs_input_title_cues: Vec<String>,
    #[serde(default)]
    working_title_cues: Vec<String>,
    #[serde(default)]
    ready_title_cues: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_opt_opt")]
    bell_action: Option<Option<AttentionState>>,
    #[serde(default)]
    detect_bell: Option<bool>,
    #[serde(default = "default_true")]
    detect_pane_activity: bool,
    #[serde(default = "default_true")]
    detect_idle_silence: bool,
    #[serde(default)]
    exit_policy: ExitCodePolicy,
}

impl From<RawAgentBehavior> for AgentBehavior {
    fn from(raw: RawAgentBehavior) -> Self {
        let bell_action = match raw.bell_action {
            Some(explicit) => explicit,
            None => match raw.detect_bell {
                Some(false) => None,
                Some(true) | None => default_bell_action(),
            },
        };
        Self {
            start_extra_argv: raw.start_extra_argv,
            resume_argv: raw.resume_argv,
            detect_fd_globs: raw.detect_fd_globs,
            needs_input_title_cues: raw.needs_input_title_cues,
            working_title_cues: raw.working_title_cues,
            ready_title_cues: raw.ready_title_cues,
            bell_action,
            detect_pane_activity: raw.detect_pane_activity,
            detect_idle_silence: raw.detect_idle_silence,
            exit_policy: raw.exit_policy,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RawAgentBehavior")]
pub struct AgentBehavior {
    #[serde(default)]
    pub start_extra_argv: Vec<String>,
    #[serde(default)]
    pub resume_argv: Vec<String>,
    #[serde(default)]
    pub detect_fd_globs: Vec<String>,
    #[serde(default)]
    pub needs_input_title_cues: Vec<String>,
    #[serde(default)]
    pub working_title_cues: Vec<String>,
    #[serde(default)]
    pub ready_title_cues: Vec<String>,
    #[serde(default = "default_bell_action")]
    pub bell_action: Option<AttentionState>,
    #[serde(default = "default_true")]
    pub detect_pane_activity: bool,
    #[serde(default = "default_true")]
    pub detect_idle_silence: bool,
    #[serde(default)]
    pub exit_policy: ExitCodePolicy,
}

impl Default for AgentBehavior {
    fn default() -> Self {
        Self {
            start_extra_argv: Vec::new(),
            resume_argv: Vec::new(),
            detect_fd_globs: Vec::new(),
            needs_input_title_cues: Vec::new(),
            working_title_cues: Vec::new(),
            ready_title_cues: Vec::new(),
            bell_action: default_bell_action(),
            detect_pane_activity: true,
            detect_idle_silence: true,
            exit_policy: ExitCodePolicy::default(),
        }
    }
}

impl AgentBehavior {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.start_extra_argv.is_empty()
            && self.resume_argv.is_empty()
            && self.detect_fd_globs.is_empty()
            && self.needs_input_title_cues.is_empty()
            && self.working_title_cues.is_empty()
            && self.ready_title_cues.is_empty()
            && self.bell_action == default_bell_action()
            && self.detect_pane_activity
            && self.detect_idle_silence
            && self.exit_policy == ExitCodePolicy::default()
    }

    #[must_use]
    pub fn agy() -> Self {
        Self {
            start_extra_argv: Vec::new(),
            resume_argv: vec![
                "agy".to_owned(),
                "--resume".to_owned(),
                "{session_id}".to_owned(),
            ],
            detect_fd_globs: vec![
                "*/presence/{session_id}.lock".to_owned(),
                "*/conversations/{session_id}.db".to_owned(),
            ],
            needs_input_title_cues: vec!["⚑".to_owned(), "needs you".to_owned()],
            working_title_cues: Vec::new(),
            ready_title_cues: Vec::new(),
            bell_action: default_bell_action(),
            detect_pane_activity: true,
            detect_idle_silence: true,
            exit_policy: ExitCodePolicy::default(),
        }
    }

    #[must_use]
    pub fn gemini() -> Self {
        Self {
            start_extra_argv: vec![
                "--session-id".to_owned(),
                "{session_id}".to_owned(),
                "--include-directories".to_owned(),
                "{whiteboard_cache_dir}".to_owned(),
            ],
            resume_argv: vec![
                "gemini".to_owned(),
                "--resume".to_owned(),
                "{session_id}".to_owned(),
            ],
            detect_fd_globs: Vec::new(),
            needs_input_title_cues: vec!["Action Required".to_owned(), "✋".to_owned()],
            working_title_cues: vec!["✦".to_owned(), "Working".to_owned()],
            ready_title_cues: vec!["◇".to_owned(), "Ready (".to_owned()],
            bell_action: default_bell_action(),
            detect_pane_activity: false,
            detect_idle_silence: true,
            exit_policy: ExitCodePolicy::default(),
        }
    }
}

/// Default notification triggers for newly created profiles and sessions.
#[must_use]
pub fn default_notify_on() -> Vec<AttentionState> {
    vec![AttentionState::NeedsInput, AttentionState::Idle]
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    #[default]
    Tmux,
    Acp,
}

#[derive(Deserialize)]
struct AcpProfileConfigWire {
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    args: Option<Vec<String>>,
    #[serde(default)]
    default_model: Option<String>,
    #[serde(default)]
    default_mode: Option<String>,
    #[serde(default)]
    default_thought_level: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "AcpProfileConfigWire")]
pub struct AcpProfileConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub default_mode: Option<String>,
    #[serde(default)]
    pub default_thought_level: Option<String>,
}

impl From<AcpProfileConfigWire> for AcpProfileConfig {
    fn from(wire: AcpProfileConfigWire) -> Self {
        let (command, args) = match wire.command {
            Some(cmd) if !cmd.trim().is_empty() => {
                (cmd.trim().to_owned(), wire.args.unwrap_or_default())
            }
            Some(_)
                if wire
                    .provider
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|p| !p.is_empty()) =>
            {
                match wire.provider.as_deref().map(str::trim) {
                    Some("gemini") => {
                        let args = match wire.args {
                            Some(a) if !a.is_empty() => a,
                            _ => vec!["--acp".to_owned()],
                        };
                        ("gemini".to_owned(), args)
                    }
                    Some("agy") => {
                        let args = match wire.args {
                            Some(a) if !a.is_empty() => a,
                            _ => vec!["acp".to_owned()],
                        };
                        ("agy".to_owned(), args)
                    }
                    Some(other) => (other.to_owned(), wire.args.unwrap_or_default()),
                    None => (String::new(), wire.args.unwrap_or_default()),
                }
            }
            Some(_) => (String::new(), wire.args.unwrap_or_default()),
            None => match wire.provider.as_deref().map(str::trim) {
                Some("gemini") => {
                    let args = match wire.args {
                        Some(a) if !a.is_empty() => a,
                        _ => vec!["--acp".to_owned()],
                    };
                    ("gemini".to_owned(), args)
                }
                Some("agy") | None | Some("") => {
                    let args = match wire.args {
                        Some(a) if !a.is_empty() => a,
                        _ => vec!["acp".to_owned()],
                    };
                    ("agy".to_owned(), args)
                }
                Some(other) => (other.to_owned(), wire.args.unwrap_or_default()),
            },
        };
        Self {
            command,
            args,
            default_model: wire.default_model,
            default_mode: wire.default_mode,
            default_thought_level: wire.default_thought_level,
        }
    }
}

impl AcpProfileConfig {
    #[must_use]
    pub fn agy() -> Self {
        Self {
            command: "agy".to_owned(),
            args: vec!["acp".to_owned()],
            default_model: None,
            default_mode: None,
            default_thought_level: None,
        }
    }

    #[must_use]
    pub fn gemini() -> Self {
        Self {
            command: "gemini".to_owned(),
            args: vec!["--acp".to_owned()],
            default_model: None,
            default_mode: None,
            default_thought_level: None,
        }
    }

    #[must_use]
    pub fn display_command(&self) -> String {
        if self.args.is_empty() {
            self.command.clone()
        } else {
            format!("{} {}", self.command, self.args.join(" "))
        }
    }
}

impl Default for AcpProfileConfig {
    fn default() -> Self {
        Self::agy()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpLifecycleSignal {
    PromptStarted,
    TurnCompleted,
    TurnCancelled,
    PermissionRequested,
    PermissionResolved { still_pending: bool },
    ProcessExited { clean: bool },
    ProtocolError,
}

#[must_use]
pub const fn acp_next_attention(
    current: AttentionState,
    signal: AcpLifecycleSignal,
) -> AttentionState {
    match signal {
        AcpLifecycleSignal::PromptStarted => AttentionState::Working,
        AcpLifecycleSignal::TurnCompleted | AcpLifecycleSignal::TurnCancelled => match current {
            AttentionState::Errored => AttentionState::Errored,
            _ => AttentionState::Idle,
        },
        AcpLifecycleSignal::PermissionRequested => AttentionState::NeedsInput,
        AcpLifecycleSignal::PermissionResolved { still_pending } => {
            if still_pending {
                AttentionState::NeedsInput
            } else {
                AttentionState::Working
            }
        }
        AcpLifecycleSignal::ProcessExited { clean } => {
            if clean {
                AttentionState::Idle
            } else {
                AttentionState::Errored
            }
        }
        AcpLifecycleSignal::ProtocolError => AttentionState::Errored,
    }
}

/// Runtime lifecycle state of a sub-agent session spawned via a capability socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpawnState {
    Starting,
    Ready,
    Exited,
}

/// Named reusable bundle of permission rules attached to profiles and sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRole {
    pub id: RoleId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub rules: Vec<String>,
}

/// Reusable session launch preset (command, args, optional default dir, env vars, mouse mode).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionProfile {
    pub id: ProfileId,
    pub name: String,
    #[serde(default = "default_profile_icon")]
    pub icon: String,
    #[serde(default)]
    pub kind: SessionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp: Option<AcpProfileConfig>,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub default_dir: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default = "default_true")]
    pub mouse_mode: bool,
    #[serde(default)]
    pub supports_image_paste: bool,
    #[serde(default)]
    pub image_paste_mode: ImagePasteMode,
    #[serde(default)]
    pub agent: AgentBehavior,
    #[serde(default = "default_notify_on")]
    pub notify_on: Vec<AttentionState>,
    #[serde(default)]
    pub allowed_spawn_profiles: Vec<ProfileId>,
    #[serde(default)]
    pub auto_approve_tools: Vec<String>,
    #[serde(default)]
    pub permission_role_ids: Vec<RoleId>,
}

pub const AUTO_APPROVE_TOOL_KINDS: &[&str] =
    &["read", "edit", "search", "shell", "subagent", "other"];

#[must_use]
pub fn dedup_role_ids(ids: Vec<RoleId>) -> Vec<RoleId> {
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

#[must_use]
pub fn merge_effective_rules(rule_lists: &[&[String]]) -> Vec<String> {
    let mut out = Vec::new();
    for list in rule_lists {
        for rule in *list {
            let trimmed = rule.trim();
            if !trimmed.is_empty() && !out.iter().any(|existing: &String| existing == trimmed) {
                out.push(trimmed.to_owned());
            }
        }
    }
    out
}

#[must_use]
pub fn normalize_effective_rules(raw: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let trimmed = item.trim();
        let lower = trimmed.to_ascii_lowercase();
        if AUTO_APPROVE_TOOL_KINDS.contains(&lower.as_str()) {
            if !out.contains(&lower) {
                out.push(lower);
            }
            continue;
        }
        if let Some(canonical) = crate::shell_policy::normalize_shell_rule(trimmed) {
            if !out.contains(&canonical) {
                out.push(canonical);
            }
        }
    }
    out
}

#[must_use]
pub fn normalize_auto_approve_tools(raw: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let trimmed = item.trim();
        let lower = trimmed.to_ascii_lowercase();
        if AUTO_APPROVE_TOOL_KINDS.contains(&lower.as_str()) {
            if !out.contains(&lower) {
                out.push(lower);
            }
            continue;
        }
        if let Some(canonical) = crate::shell_policy::normalize_shell_rule(trimmed) {
            if let Some(key) = crate::shell_policy::shell_rule_prefix_key(&canonical) {
                out.retain(|existing| {
                    crate::shell_policy::shell_rule_prefix_key(existing).as_deref()
                        != Some(key.as_str())
                });
            }
            out.push(canonical);
        }
    }
    out
}

/// Live-editable runtime settings for a running session (excluding startup-only `start_extra_argv`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRuntimeSettings {
    pub supports_image_paste: bool,
    pub image_paste_mode: ImagePasteMode,
    pub resume_argv: Vec<String>,
    pub detect_fd_globs: Vec<String>,
    pub needs_input_title_cues: Vec<String>,
    pub working_title_cues: Vec<String>,
    pub ready_title_cues: Vec<String>,
    pub bell_action: Option<AttentionState>,
    pub detect_pane_activity: bool,
    pub detect_idle_silence: bool,
    pub exit_policy: ExitCodePolicy,
    pub notify_on: Vec<AttentionState>,
}

/// Head-Chef supervision state for an Execution Session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionState {
    Working,
    NeedsInput,
    ReadyForReview,
    Idle,
    Errored,
}

/// Persisted metadata for an Execution Session (decoupled from daemon PID).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMetadata {
    pub id: SessionId,
    pub workspace_id: WorkspaceId,
    pub navigation_context_id: NavigationContextId,
    pub name: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub kind: SessionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp: Option<AcpProfileConfig>,
    pub command: String,
    #[serde(default)]
    pub tmux_target: String,
    pub attention: AttentionState,
    #[serde(default = "default_true")]
    pub mouse_mode: bool,
    #[serde(default)]
    pub supports_image_paste: bool,
    #[serde(default)]
    pub image_paste_mode: ImagePasteMode,
    #[serde(default)]
    pub agent: AgentBehavior,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default, alias = "agent_session_id")]
    pub resume_id: Option<String>,
    #[serde(default = "default_notify_on")]
    pub notify_on: Vec<AttentionState>,
    #[serde(default)]
    pub allowed_spawn_profiles: Vec<ProfileId>,
    #[serde(default)]
    pub auto_approve_tools: Vec<String>,
    #[serde(default)]
    pub permission_role_ids: Vec<RoleId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<ProfileId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<SessionId>,
    #[serde(default)]
    pub spawn_depth: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn_state: Option<SpawnState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn_ttl_secs: Option<u64>,
}

/// Persisted snapshot of a session interrupted by a host reboot, awaiting user restore or discard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverableSession {
    pub id: SessionId,
    pub workspace_id: WorkspaceId,
    pub navigation_context_id: NavigationContextId,
    pub name: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub kind: SessionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp: Option<AcpProfileConfig>,
    pub command: String,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default = "default_true")]
    pub mouse_mode: bool,
    #[serde(default)]
    pub supports_image_paste: bool,
    #[serde(default)]
    pub image_paste_mode: ImagePasteMode,
    #[serde(default)]
    pub agent: AgentBehavior,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default, alias = "agent_session_id")]
    pub resume_id: Option<String>,
    #[serde(default = "default_notify_on")]
    pub notify_on: Vec<AttentionState>,
    #[serde(default)]
    pub allowed_spawn_profiles: Vec<ProfileId>,
    #[serde(default)]
    pub auto_approve_tools: Vec<String>,
    #[serde(default)]
    pub permission_role_ids: Vec<RoleId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<ProfileId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<SessionId>,
    #[serde(default)]
    pub spawn_depth: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn_state: Option<SpawnState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn_ttl_secs: Option<u64>,
}

impl From<&SessionMetadata> for RecoverableSession {
    fn from(meta: &SessionMetadata) -> Self {
        Self {
            id: meta.id,
            workspace_id: meta.workspace_id,
            navigation_context_id: meta.navigation_context_id,
            name: meta.name.clone(),
            label: meta.label.clone(),
            kind: meta.kind,
            acp: meta.acp.clone(),
            command: meta.command.clone(),
            argv: meta.argv.clone(),
            mouse_mode: meta.mouse_mode,
            supports_image_paste: meta.supports_image_paste,
            image_paste_mode: meta.image_paste_mode,
            agent: meta.agent.clone(),
            working_dir: meta.working_dir.clone(),
            env: meta.env.clone(),
            resume_id: meta.resume_id.clone(),
            notify_on: meta.notify_on.clone(),
            allowed_spawn_profiles: meta.allowed_spawn_profiles.clone(),
            auto_approve_tools: meta.auto_approve_tools.clone(),
            permission_role_ids: meta.permission_role_ids.clone(),
            profile_id: meta.profile_id,
            parent_session_id: meta.parent_session_id,
            spawn_depth: meta.spawn_depth,
            spawn_state: meta.spawn_state,
            cap_handle: meta.cap_handle.clone(),
            spawn_ttl_secs: meta.spawn_ttl_secs,
        }
    }
}

/// Readiness of a live session to be safely suspended and resumed later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeReadiness {
    Ready,
    MissingResumeId,
    NoResumeCommand,
}

/// User-suspended session with preserved `NavigationContext` and whiteboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuspendedSession {
    #[serde(flatten)]
    pub session: RecoverableSession,
    #[serde(default)]
    pub suspended_at: u64,
}

/// Lifecycle state from which a session was archived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchivedFrom {
    Live,
    Suspended,
}

/// Archived session stored outside `CockpitState` in `archives.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivedSession {
    #[serde(flatten)]
    pub session: RecoverableSession,
    pub workspace_name: String,
    #[serde(default)]
    pub navigation_context_name: Option<String>,
    pub archived_at: u64,
    pub archived_from: ArchivedFrom,
}

/// Tracks the currently focused Execution Session.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRegistry {
    active_session: Option<SessionId>,
}

impl SessionRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn active_session(&self) -> Option<SessionId> {
        self.active_session
    }

    pub fn set_active_session(&mut self, session_id: Option<SessionId>) {
        self.active_session = session_id;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_merge_and_normalization_deduplicate_and_preserve_unrelated() {
        let first = vec!["   ".to_owned(), "read".to_owned(), "read".to_owned()];
        let second = vec!["  edit  ".to_owned(), "read".to_owned()];
        assert_eq!(
            merge_effective_rules(&[&first, &second]),
            vec!["read".to_owned(), "edit".to_owned()]
        );

        assert_eq!(
            normalize_effective_rules(vec![
                "read".to_owned(),
                "READ".to_owned(),
                "edit".to_owned()
            ]),
            vec!["read".to_owned(), "edit".to_owned()]
        );

        assert_eq!(
            normalize_auto_approve_tools(vec![
                "read".to_owned(),
                "READ".to_owned(),
                "edit".to_owned()
            ]),
            vec!["read".to_owned(), "edit".to_owned()]
        );

        assert_eq!(
            normalize_auto_approve_tools(vec![
                "shell:ls".to_owned(),
                "shell:git status".to_owned(),
                "!shell:git status".to_owned()
            ]),
            vec!["shell:ls".to_owned(), "!shell:git status".to_owned()]
        );
    }
}
