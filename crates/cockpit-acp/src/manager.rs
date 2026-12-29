use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cockpit_core::{AcpProfileConfig, SessionId};
use tokio::sync::RwLock;

use crate::actor::{AcpError, AcpHandle, AcpNotifyCallback, AcpSpawnArgs};

pub const MAX_LIVE_ACP_SESSIONS: usize = 8;

#[derive(Debug, Clone)]
pub struct AcpSessionLaunch {
    pub session_id: SessionId,
    pub config: AcpProfileConfig,
    pub cwd: PathBuf,
    pub env: HashMap<String, String>,
    pub resume_acp_session_id: Option<String>,
}

#[derive(Clone)]
pub struct AcpStartResult {
    pub handle: AcpHandle,
    pub warnings: Vec<String>,
}

pub struct AcpRuntime {
    sessions: RwLock<HashMap<SessionId, AcpHandle>>,
    transcripts_dir: PathBuf,
    notify_cb: Mutex<Option<AcpNotifyCallback>>,
}

impl AcpRuntime {
    #[must_use]
    pub fn new(transcripts_dir: PathBuf, notify_cb: Option<AcpNotifyCallback>) -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            transcripts_dir,
            notify_cb: Mutex::new(notify_cb),
        }
    }

    pub fn set_notify_callback(&self, cb: Option<AcpNotifyCallback>) {
        if let Ok(mut guard) = self.notify_cb.lock() {
            *guard = cb;
        }
    }

    #[must_use]
    pub fn transcripts_dir(&self) -> &PathBuf {
        &self.transcripts_dir
    }

    pub async fn live_session_ids(&self) -> HashSet<SessionId> {
        self.sessions.read().await.keys().copied().collect()
    }

    #[doc(hidden)]
    pub async fn register_handle(&self, handle: AcpHandle) {
        self.sessions
            .write()
            .await
            .insert(handle.session_id(), handle);
    }

    pub async fn create_session(
        &self,
        mut launch: AcpSessionLaunch,
    ) -> Result<AcpStartResult, AcpError> {
        launch.resume_acp_session_id = None;
        self.start_internal(launch).await
    }

    pub async fn resume_session(
        &self,
        launch: AcpSessionLaunch,
    ) -> Result<AcpStartResult, AcpError> {
        self.start_internal(launch).await
    }

    async fn start_internal(&self, launch: AcpSessionLaunch) -> Result<AcpStartResult, AcpError> {
        {
            let guard = self.sessions.read().await;
            if guard.len() >= MAX_LIVE_ACP_SESSIONS && !guard.contains_key(&launch.session_id) {
                return Err(AcpError::LimitReached(MAX_LIVE_ACP_SESSIONS));
            }
        }
        if let Some(existing) = self.sessions.write().await.remove(&launch.session_id) {
            existing.shutdown().await;
        }
        let notify_cb = self
            .notify_cb
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(Arc::clone));
        let session_id = launch.session_id;
        let (handle, warnings) = AcpHandle::spawn(AcpSpawnArgs {
            session_id,
            provider: launch.config.provider,
            extra_args: launch.config.args,
            cwd: launch.cwd,
            env: launch.env,
            resume_acp_session_id: launch.resume_acp_session_id,
            transcripts_dir: self.transcripts_dir.clone(),
            notify_cb,
            default_model: launch.config.default_model,
            default_mode: launch.config.default_mode,
            default_thought_level: launch.config.default_thought_level,
        })
        .await?;
        self.sessions
            .write()
            .await
            .insert(session_id, handle.clone());
        Ok(AcpStartResult { handle, warnings })
    }

    pub async fn get(&self, session_id: SessionId) -> Option<AcpHandle> {
        self.sessions.read().await.get(&session_id).cloned()
    }

    pub async fn terminate_session(&self, session_id: SessionId) -> bool {
        let Some(handle) = self.sessions.write().await.remove(&session_id) else {
            return false;
        };
        handle.shutdown().await;
        true
    }

    pub async fn shutdown_all(&self) {
        let handles: Vec<AcpHandle> = {
            let mut guard = self.sessions.write().await;
            guard.drain().map(|(_, h)| h).collect()
        };
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            for handle in handles {
                handle.shutdown().await;
            }
        })
        .await;
    }
}
