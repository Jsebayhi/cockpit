//! Execution session metadata, profiles, and active session registry.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{NavigationContextId, ProfileId, SessionId, WorkspaceId};

fn default_profile_icon() -> String {
    "⚡".to_owned()
}

const fn default_true() -> bool {
    true
}

/// Reusable session launch preset (command, args, optional default dir, env vars, mouse mode).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionProfile {
    pub id: ProfileId,
    pub name: String,
    #[serde(default = "default_profile_icon")]
    pub icon: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub default_dir: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default = "default_true")]
    pub mouse_mode: bool,
}

/// Head-Chef supervision state for an Execution Session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionState {
    Working,
    NeedsInput,
    ReadyForReview,
    Idle,
    Errored,
}

/// Supported CLI agent types for conversation-ID capture and reboot restoration.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    #[default]
    Generic,
    Agy,
    Gemini,
}

impl AgentKind {
    /// Detects the agent kind from a persisted command string (e.g. `"agy"`, `"/usr/bin/gemini --yolo"`).
    #[must_use]
    pub fn detect_from_command(command: &str) -> Self {
        let Some(first) = command.split_whitespace().next() else {
            return Self::Generic;
        };
        let bin = first.rsplit('/').next().unwrap_or(first);
        match bin {
            "agy" => Self::Agy,
            "gemini" => Self::Gemini,
            _ => Self::Generic,
        }
    }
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
    pub command: String,
    pub tmux_target: String,
    pub attention: AttentionState,
    #[serde(default = "default_true")]
    pub mouse_mode: bool,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub agent_kind: AgentKind,
    #[serde(default)]
    pub agent_session_id: Option<String>,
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
