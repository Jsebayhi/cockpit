//! Autonomous testing utilities and in-memory mocks for Cockpit vNext.
//!
//! Zero host shell processes are ever spawned by this crate.

use std::collections::HashMap;

use cockpit_core::{SessionId, ViewportGeometry, WorkspaceId};
use cockpit_session::{SessionRuntime, SessionRuntimeError};

/// In-memory session record tracked by `MockSessionRuntime`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockSession {
    pub workspace_id: WorkspaceId,
    pub geometry: ViewportGeometry,
    pub resize_history: Vec<ViewportGeometry>,
}

/// Pure in-memory `SessionRuntime` for sub-second unit tests (zero host shells).
#[derive(Debug, Default)]
pub struct MockSessionRuntime {
    sessions: HashMap<SessionId, MockSession>,
}

impl MockSessionRuntime {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn get(&self, session_id: SessionId) -> Option<&MockSession> {
        self.sessions.get(&session_id)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }
}

impl SessionRuntime for MockSessionRuntime {
    fn create_session(
        &mut self,
        workspace_id: WorkspaceId,
        geometry: ViewportGeometry,
    ) -> Result<SessionId, SessionRuntimeError> {
        let id = SessionId::new();
        self.sessions.insert(
            id,
            MockSession {
                workspace_id,
                geometry,
                resize_history: vec![geometry],
            },
        );
        Ok(id)
    }

    fn resize_session(
        &mut self,
        session_id: SessionId,
        geometry: ViewportGeometry,
    ) -> Result<(), SessionRuntimeError> {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return Err(SessionRuntimeError::NotFound(session_id));
        };
        session.geometry = geometry;
        session.resize_history.push(geometry);
        Ok(())
    }

    fn terminate_session(&mut self, session_id: SessionId) -> Result<(), SessionRuntimeError> {
        if self.sessions.remove(&session_id).is_none() {
            return Err(SessionRuntimeError::NotFound(session_id));
        }
        Ok(())
    }
}
