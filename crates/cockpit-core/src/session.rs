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
    #[serde(default)]
    pub supports_image_paste: bool,
    #[serde(default)]
    pub image_paste_mode: ImagePasteMode,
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
    pub supports_image_paste: bool,
    #[serde(default)]
    pub image_paste_mode: ImagePasteMode,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default, alias = "agent_session_id")]
    pub resume_id: Option<String>,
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
    pub working_dir: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub resume_id: Option<String>,
}

impl From<&SessionMetadata> for RecoverableSession {
    fn from(meta: &SessionMetadata) -> Self {
        Self {
            id: meta.id,
            workspace_id: meta.workspace_id,
            navigation_context_id: meta.navigation_context_id,
            name: meta.name.clone(),
            label: meta.label.clone(),
            command: meta.command.clone(),
            argv: meta.argv.clone(),
            mouse_mode: meta.mouse_mode,
            supports_image_paste: meta.supports_image_paste,
            image_paste_mode: meta.image_paste_mode,
            working_dir: meta.working_dir.clone(),
            env: meta.env.clone(),
            resume_id: meta.resume_id.clone(),
        }
    }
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
