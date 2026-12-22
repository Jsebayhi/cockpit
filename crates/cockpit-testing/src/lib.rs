//! Autonomous testing utilities and in-memory mocks for Cockpit.
//!
//! Zero host shell processes are ever spawned by `MockSessionRuntime`.

pub mod client;

use std::collections::HashMap;
use std::path::PathBuf;

pub use client::{TempDir, TestClient};

use cockpit_core::{SessionId, ViewportGeometry};
use cockpit_session::{LiveSessionInfo, SessionLaunchConfig, SessionRuntime, SessionRuntimeError};

/// In-memory session record tracked by `MockSessionRuntime`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockSession {
    pub workspace_dir: PathBuf,
    pub command: Vec<String>,
    pub geometry: ViewportGeometry,
    pub resize_history: Vec<ViewportGeometry>,
    pub input_log: Vec<String>,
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
    fn launch_session(&mut self, config: SessionLaunchConfig) -> Result<(), SessionRuntimeError> {
        self.sessions.insert(
            config.session_id,
            MockSession {
                workspace_dir: config.workspace_dir,
                command: config.command,
                geometry: config.geometry,
                resize_history: vec![config.geometry],
                input_log: Vec::new(),
            },
        );
        Ok(())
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

    fn send_literal(
        &mut self,
        session_id: SessionId,
        text: &str,
    ) -> Result<(), SessionRuntimeError> {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return Err(SessionRuntimeError::NotFound(session_id));
        };
        session.input_log.push(text.to_owned());
        Ok(())
    }

    fn send_key(&mut self, session_id: SessionId, key: &str) -> Result<(), SessionRuntimeError> {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return Err(SessionRuntimeError::NotFound(session_id));
        };
        session.input_log.push(format!("<{key}>"));
        Ok(())
    }

    fn capture_pane(
        &self,
        session_id: SessionId,
        _scrollback_lines: u32,
    ) -> Result<String, SessionRuntimeError> {
        let Some(session) = self.sessions.get(&session_id) else {
            return Err(SessionRuntimeError::NotFound(session_id));
        };
        Ok(session.input_log.join(""))
    }

    fn list_live_sessions(&self) -> Result<Vec<LiveSessionInfo>, SessionRuntimeError> {
        Ok(self
            .sessions
            .keys()
            .map(|id| LiveSessionInfo {
                tmux_name: id.tmux_name(),
                pane_pid: None,
                attached_clients: 0,
            })
            .collect())
    }

    fn terminate_session(&mut self, session_id: SessionId) -> Result<(), SessionRuntimeError> {
        if self.sessions.remove(&session_id).is_none() {
            return Err(SessionRuntimeError::NotFound(session_id));
        }
        Ok(())
    }
}
