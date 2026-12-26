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
    pub telemetry: LiveSessionInfo,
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

    pub fn get_mut(&mut self, session_id: SessionId) -> Option<&mut MockSession> {
        self.sessions.get_mut(&session_id)
    }

    pub fn set_telemetry(
        &mut self,
        session_id: SessionId,
        pane_title: Option<String>,
        session_activity: Option<u64>,
        window_bell_flag: bool,
    ) -> Result<(), SessionRuntimeError> {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return Err(SessionRuntimeError::NotFound(session_id));
        };
        session.telemetry.pane_title = pane_title;
        session.telemetry.session_activity = session_activity;
        session.telemetry.window_bell_flag = window_bell_flag;
        Ok(())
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
                workspace_dir: config.workspace_dir.clone(),
                command: config.command.clone(),
                geometry: config.geometry,
                resize_history: vec![config.geometry],
                input_log: Vec::new(),
                telemetry: LiveSessionInfo {
                    tmux_name: config.session_id.tmux_name(),
                    pane_current_path: Some(config.workspace_dir.display().to_string()),
                    pane_current_command: config.command.first().cloned(),
                    ..LiveSessionInfo::default()
                },
            },
        );
        Ok(())
    }

    fn resize_session(
        &mut self,
        session_id: SessionId,
        geometry: ViewportGeometry,
    ) -> Result<bool, SessionRuntimeError> {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return Err(SessionRuntimeError::NotFound(session_id));
        };
        let changed = session.geometry != geometry;
        session.geometry = geometry;
        session.resize_history.push(geometry);
        Ok(changed)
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

    fn send_bracketed_paste(
        &mut self,
        session_id: SessionId,
        text: &str,
    ) -> Result<(), SessionRuntimeError> {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return Err(SessionRuntimeError::NotFound(session_id));
        };
        session.input_log.push(format!("\x1b[200~{text}\x1b[201~"));
        Ok(())
    }

    fn send_key(&mut self, session_id: SessionId, key: &str) -> Result<(), SessionRuntimeError> {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return Err(SessionRuntimeError::NotFound(session_id));
        };
        session.input_log.push(format!("<{key}>"));
        Ok(())
    }

    fn scroll_history(
        &mut self,
        session_id: SessionId,
        _lines: i32,
    ) -> Result<(), SessionRuntimeError> {
        if !self.sessions.contains_key(&session_id) {
            return Err(SessionRuntimeError::NotFound(session_id));
        }
        Ok(())
    }

    fn exit_copy_mode(&mut self, session_id: SessionId) -> Result<(), SessionRuntimeError> {
        if !self.sessions.contains_key(&session_id) {
            return Err(SessionRuntimeError::NotFound(session_id));
        }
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
            .values()
            .map(|s| s.telemetry.clone())
            .collect())
    }

    fn terminate_session(&mut self, session_id: SessionId) -> Result<(), SessionRuntimeError> {
        if self.sessions.remove(&session_id).is_none() {
            return Err(SessionRuntimeError::NotFound(session_id));
        }
        Ok(())
    }
}
