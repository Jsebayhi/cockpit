//! Restart-proof session runtime (`tmux` private socket) and atomic XDG state persistence.

pub mod pty_attach;
pub mod state_store;
pub mod tmux;

use std::collections::HashMap;
use std::path::PathBuf;

use cockpit_core::{SessionId, ViewportGeometry};
use thiserror::Error;

pub use pty_attach::AttachedPty;
pub use state_store::{AtomicStateStore, StateStoreError};
pub use tmux::TmuxSessionRuntime;

/// Parameters for launching a detached execution session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLaunchConfig {
    pub session_id: SessionId,
    pub workspace_dir: PathBuf,
    pub command: Vec<String>,
    pub geometry: ViewportGeometry,
    pub env: HashMap<String, String>,
    pub mouse_mode: bool,
    pub cap_socket: Option<PathBuf>,
}

/// Live session telemetry reported by the backing runtime.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveSessionInfo {
    pub tmux_name: String,
    pub pane_pid: Option<u32>,
    pub attached_clients: u32,
    pub pane_current_path: Option<String>,
    pub pane_current_command: Option<String>,
    pub pane_title: Option<String>,
    pub session_activity: Option<u64>,
    pub window_activity: Option<u64>,
    pub window_bell_flag: bool,
    pub pane_dead: bool,
    pub pane_dead_status: Option<i32>,
    pub pane_dead_signal: Option<i32>,
}

/// Errors returned by a session runtime implementation.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SessionRuntimeError {
    #[error("session {0:?} not found")]
    NotFound(SessionId),

    #[error("unsupported tmux version '{found}' (requires tmux >= 3.2)")]
    UnsupportedTmuxVersion { found: String },

    #[error("missing required XDG environment variable: {0}")]
    MissingXdgEnv(&'static str),

    #[error("invalid workspace directory '{0}'")]
    InvalidWorkspaceDir(String),

    #[error("session runtime backend error: {0}")]
    Backend(String),
}

/// Runtime-agnostic interface for managing restart-proof execution sessions.
///
/// Production implementations bridge Cockpit's private tmux server
/// (`$XDG_RUNTIME_DIR/cockpit/tmux.sock`). Unit tests inject `MockSessionRuntime`
/// so zero host shells are ever spawned during fast local test runs.
pub trait SessionRuntime {
    fn launch_session(&mut self, config: SessionLaunchConfig) -> Result<(), SessionRuntimeError>;

    fn resize_session(
        &mut self,
        session_id: SessionId,
        geometry: ViewportGeometry,
    ) -> Result<bool, SessionRuntimeError>;

    fn send_literal(
        &mut self,
        session_id: SessionId,
        text: &str,
    ) -> Result<(), SessionRuntimeError>;

    fn send_bracketed_paste(
        &mut self,
        session_id: SessionId,
        text: &str,
    ) -> Result<(), SessionRuntimeError>;

    fn send_key(&mut self, session_id: SessionId, key: &str) -> Result<(), SessionRuntimeError>;

    fn scroll_history(
        &mut self,
        session_id: SessionId,
        lines: i32,
    ) -> Result<(), SessionRuntimeError>;

    fn exit_copy_mode(&mut self, session_id: SessionId) -> Result<(), SessionRuntimeError>;

    fn capture_pane(
        &self,
        session_id: SessionId,
        scrollback_lines: u32,
    ) -> Result<String, SessionRuntimeError>;

    fn list_live_sessions(&self) -> Result<Vec<LiveSessionInfo>, SessionRuntimeError>;

    fn attach_pty(
        &self,
        _session_id: SessionId,
        _geometry: ViewportGeometry,
    ) -> Result<AttachedPty, SessionRuntimeError> {
        Err(SessionRuntimeError::Backend(
            "attach_pty is not supported by this session runtime".to_owned(),
        ))
    }

    fn terminate_session(&mut self, session_id: SessionId) -> Result<(), SessionRuntimeError>;
}
