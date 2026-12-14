//! Private-socket tmux session runtime abstraction for Cockpit vNext.

use cockpit_core::{SessionId, ViewportGeometry, WorkspaceId};
use thiserror::Error;

/// Errors returned by a session runtime implementation.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SessionRuntimeError {
    #[error("session {0:?} not found")]
    NotFound(SessionId),

    #[error("session runtime backend error: {0}")]
    Backend(String),
}

/// Runtime-agnostic interface for managing restart-proof execution sessions.
///
/// Production implementations bridge Cockpit's private tmux server
/// (`$XDG_RUNTIME_DIR/cockpit/tmux.sock`). Unit tests inject `MockSessionRuntime`
/// so zero host shells are ever spawned during local test runs.
pub trait SessionRuntime {
    fn create_session(
        &mut self,
        workspace_id: WorkspaceId,
        geometry: ViewportGeometry,
    ) -> Result<SessionId, SessionRuntimeError>;

    fn resize_session(
        &mut self,
        session_id: SessionId,
        geometry: ViewportGeometry,
    ) -> Result<(), SessionRuntimeError>;

    fn terminate_session(&mut self, session_id: SessionId) -> Result<(), SessionRuntimeError>;
}
