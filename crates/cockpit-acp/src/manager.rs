use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cockpit_core::{AcpProfileConfig, SessionId};
use tokio::sync::RwLock;
use tokio::task::JoinSet;

use crate::actor::{
    AcpError, AcpExitCallback, AcpHandle, AcpNotifyCallback, AcpReattachArgs, AcpSpawnArgs,
};

pub const MAX_LIVE_ACP_SESSIONS: usize = 16;

#[derive(Debug, Clone)]
pub struct AcpSessionLaunch {
    pub session_id: SessionId,
    pub config: AcpProfileConfig,
    pub cwd: PathBuf,
    pub env: HashMap<String, String>,
    pub resume_acp_session_id: Option<String>,
    pub fork_acp_session_id: Option<String>,
    pub auto_approve_tools: Vec<String>,
}

#[derive(Clone)]
pub struct AcpStartResult {
    pub handle: AcpHandle,
    pub warnings: Vec<String>,
}

pub struct AcpRuntime {
    sessions: Arc<RwLock<HashMap<SessionId, AcpHandle>>>,
    in_flight_spawns: AtomicUsize,
    transcripts_dir: PathBuf,
    notify_cb: Mutex<Option<AcpNotifyCallback>>,
    shim: Mutex<Option<(PathBuf, PathBuf)>>,
}

struct SpawnSlotGuard<'a> {
    counter: &'a AtomicUsize,
}

impl Drop for SpawnSlotGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

impl AcpRuntime {
    #[must_use]
    pub fn new(transcripts_dir: PathBuf, notify_cb: Option<AcpNotifyCallback>) -> Self {
        Self {
            sessions: Arc::new(RwLock::new(HashMap::new())),
            in_flight_spawns: AtomicUsize::new(0),
            transcripts_dir,
            notify_cb: Mutex::new(notify_cb),
            shim: Mutex::new(None),
        }
    }

    pub fn set_shim(&self, shim_dir: PathBuf, shim_exe: PathBuf) {
        if let Ok(mut guard) = self.shim.lock() {
            *guard = Some((shim_dir, shim_exe));
        }
    }

    #[must_use]
    pub fn is_shim_enabled(&self) -> bool {
        self.shim.lock().ok().is_some_and(|g| g.is_some())
    }

    #[must_use]
    pub fn shim_socket_path(&self, session_id: SessionId) -> Option<PathBuf> {
        let guard = self.shim.lock().ok()?;
        let (dir, _) = guard.as_ref()?;
        Some(dir.join(format!("{}.sock", session_id.0)))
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
        let entries: Vec<(SessionId, AcpHandle)> = self
            .sessions
            .read()
            .await
            .iter()
            .map(|(id, h)| (*id, h.clone()))
            .collect();
        let mut live = HashSet::new();
        for (id, handle) in entries {
            if !handle.is_closed().await {
                live.insert(id);
            }
        }
        live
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
        launch.fork_acp_session_id = None;
        self.start_internal(launch).await
    }

    pub async fn resume_session(
        &self,
        mut launch: AcpSessionLaunch,
    ) -> Result<AcpStartResult, AcpError> {
        launch.fork_acp_session_id = None;
        self.start_internal(launch).await
    }

    pub async fn can_spawn_live(&self) -> bool {
        let live_count = self.sessions.read().await.len();
        let in_flight = self.in_flight_spawns.load(Ordering::Acquire);
        live_count.saturating_add(in_flight) < MAX_LIVE_ACP_SESSIONS
    }

    pub async fn fork_session(
        &self,
        mut launch: AcpSessionLaunch,
    ) -> Result<AcpStartResult, AcpError> {
        launch.resume_acp_session_id = None;
        let trimmed_fork_id = launch
            .fork_acp_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
            .map(str::to_owned)
            .ok_or_else(|| AcpError::InvalidConfig("invalid fork_acp_session_id".to_owned()))?;
        launch.fork_acp_session_id = Some(trimmed_fork_id);
        self.start_internal(launch).await
    }

    async fn start_internal(&self, launch: AcpSessionLaunch) -> Result<AcpStartResult, AcpError> {
        let prev_in_flight = self.in_flight_spawns.fetch_add(1, Ordering::AcqRel);
        let _slot = SpawnSlotGuard {
            counter: &self.in_flight_spawns,
        };
        {
            let guard = self.sessions.read().await;
            let live_count = guard.len();
            let replacing = guard.contains_key(&launch.session_id);
            if !replacing && live_count.saturating_add(prev_in_flight) >= MAX_LIVE_ACP_SESSIONS {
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
        let sessions_ref = Arc::downgrade(&self.sessions);
        let on_exit: AcpExitCallback = Arc::new(move |sid, exited_instance_id| {
            let Some(sessions) = sessions_ref.upgrade() else {
                return;
            };
            tokio::spawn(async move {
                let mut guard = sessions.write().await;
                if guard
                    .get(&sid)
                    .is_some_and(|h| h.instance_id() == exited_instance_id)
                {
                    guard.remove(&sid);
                }
            });
        });
        let session_id = launch.session_id;
        let spawn_args = AcpSpawnArgs {
            session_id,
            command: launch.config.command,
            args: launch.config.args,
            cwd: launch.cwd,
            env: launch.env,
            resume_acp_session_id: launch.resume_acp_session_id,
            fork_acp_session_id: launch.fork_acp_session_id,
            transcripts_dir: self.transcripts_dir.clone(),
            notify_cb,
            on_exit: Some(on_exit),
            default_model: launch.config.default_model,
            default_mode: launch.config.default_mode,
            default_thought_level: launch.config.default_thought_level,
            auto_approve_tools: launch.auto_approve_tools,
        };
        let shim_cfg = self.shim.lock().ok().and_then(|g| g.clone());
        let (handle, warnings) = if let Some((shim_dir, shim_exe)) = shim_cfg {
            let socket_path = shim_dir.join(format!("{}.sock", session_id.0));
            AcpHandle::spawn_via_shim(spawn_args, shim_exe, socket_path).await?
        } else {
            AcpHandle::spawn(spawn_args).await?
        };
        let mut guard = self.sessions.write().await;
        if handle.is_closed().await {
            return Err(AcpError::AlreadyClosed);
        }
        guard.insert(session_id, handle.clone());
        drop(guard);
        Ok(AcpStartResult { handle, warnings })
    }

    pub async fn reattach_session(
        &self,
        session_id: SessionId,
        command: String,
        cwd: PathBuf,
    ) -> Result<AcpHandle, AcpError> {
        let Some((shim_dir, _)) = self.shim.lock().ok().and_then(|g| g.clone()) else {
            return Err(AcpError::UnsupportedCapability("acp-shim".to_owned()));
        };
        let socket_path = shim_dir.join(format!("{}.sock", session_id.0));
        if !socket_path.exists() {
            return Err(AcpError::NotFound);
        }
        let notify_cb = self
            .notify_cb
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(Arc::clone));
        let sessions_ref = Arc::downgrade(&self.sessions);
        let on_exit: AcpExitCallback = Arc::new(move |sid, exited_instance_id| {
            let Some(sessions) = sessions_ref.upgrade() else {
                return;
            };
            tokio::spawn(async move {
                let mut guard = sessions.write().await;
                if guard
                    .get(&sid)
                    .is_some_and(|h| h.instance_id() == exited_instance_id)
                {
                    guard.remove(&sid);
                }
            });
        });
        let handle = AcpHandle::reattach_via_shim(AcpReattachArgs {
            session_id,
            command,
            cwd,
            socket_path,
            transcripts_dir: self.transcripts_dir.clone(),
            notify_cb,
            on_exit: Some(on_exit),
        })
        .await?;
        let mut guard = self.sessions.write().await;
        if handle.is_closed().await {
            return Err(AcpError::AlreadyClosed);
        }
        guard.insert(session_id, handle.clone());
        Ok(handle)
    }

    pub async fn detach_all(&self) {
        let handles: Vec<AcpHandle> = {
            let mut guard = self.sessions.write().await;
            guard.drain().map(|(_, h)| h).collect()
        };
        let mut set = JoinSet::new();
        for handle in handles {
            set.spawn(async move {
                handle.detach().await;
            });
        }
        let _ = tokio::time::timeout(Duration::from_secs(4), async {
            while set.join_next().await.is_some() {}
        })
        .await;
    }

    pub async fn sweep_stale_shim_sockets(&self, live_ids: &HashSet<SessionId>) {
        use std::os::unix::fs::FileTypeExt;
        let Some((shim_dir, _)) = self.shim.lock().ok().and_then(|g| g.clone()) else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(&shim_dir) else {
            return;
        };
        let live_names: HashSet<String> =
            live_ids.iter().map(|id| format!("{}.sock", id.0)).collect();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if !name_str.ends_with(".sock") || live_names.contains(name_str.as_ref()) {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.file_type().is_socket() {
                continue;
            }
            match tokio::net::UnixStream::connect(&path).await {
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                    ) =>
                {
                    let _ = std::fs::remove_file(path);
                }
                _ => {}
            }
        }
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
        let mut set = JoinSet::new();
        for handle in handles {
            set.spawn(async move {
                handle.shutdown().await;
            });
        }
        let _ = tokio::time::timeout(Duration::from_secs(4), async {
            while set.join_next().await.is_some() {}
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;

    use cockpit_core::{AcpProfileConfig, SessionId};

    use super::{AcpRuntime, AcpSessionLaunch};
    use crate::actor::AcpError;

    fn dummy_launch(session_id: SessionId, fork_id: Option<String>) -> AcpSessionLaunch {
        AcpSessionLaunch {
            session_id,
            config: AcpProfileConfig {
                command: "nonexistent-acp-bin".to_owned(),
                args: Vec::new(),
                default_model: None,
                default_mode: None,
                default_thought_level: None,
            },
            cwd: std::env::temp_dir(),
            env: HashMap::new(),
            resume_acp_session_id: None,
            fork_acp_session_id: fork_id,
            auto_approve_tools: Vec::new(),
        }
    }

    #[tokio::test]
    async fn runtime_basic_methods_and_error_paths() {
        let dir = std::env::temp_dir().join(format!("cockpit-acp-mgr-{}", uuid::Uuid::new_v4()));
        let rt = AcpRuntime::new(dir.clone(), None);
        let sid = SessionId::new();

        assert_eq!(rt.transcripts_dir(), &dir);
        assert!(!rt.is_shim_enabled());
        assert!(rt.shim_socket_path(sid).is_none());
        assert!(rt.can_spawn_live().await);
        assert!(rt.live_session_ids().await.is_empty());
        assert!(rt.get(sid).await.is_none());
        assert!(!rt.terminate_session(sid).await);
        rt.set_notify_callback(None);
        rt.detach_all().await;
        rt.shutdown_all().await;
        rt.sweep_stale_shim_sockets(&HashSet::new()).await;

        assert!(matches!(
            rt.reattach_session(sid, "cmd".to_owned(), dir.clone())
                .await,
            Err(AcpError::UnsupportedCapability(_))
        ));
        assert!(matches!(
            rt.fork_session(dummy_launch(sid, Some("   ".to_owned())))
                .await,
            Err(AcpError::InvalidConfig(_))
        ));
        assert!(matches!(
            rt.fork_session(dummy_launch(sid, Some("bad\nid".to_owned())))
                .await,
            Err(AcpError::InvalidConfig(_))
        ));
        assert!(matches!(
            rt.fork_session(dummy_launch(sid, None)).await,
            Err(AcpError::InvalidConfig(_))
        ));

        let shim_dir = dir.join("shims");
        let _ = std::fs::create_dir_all(&shim_dir);
        let stale_sock = shim_dir.join(format!("{}.sock", SessionId::new().0));
        let listener = tokio::net::UnixListener::bind(&stale_sock);
        drop(listener);
        rt.set_shim(shim_dir.clone(), PathBuf::from("/nonexistent-shim"));
        assert!(rt.is_shim_enabled());
        assert_eq!(
            rt.shim_socket_path(sid),
            Some(shim_dir.join(format!("{}.sock", sid.0)))
        );
        assert!(matches!(
            rt.reattach_session(sid, "cmd".to_owned(), dir.clone())
                .await,
            Err(AcpError::NotFound)
        ));
        rt.sweep_stale_shim_sockets(&HashSet::new()).await;
        assert!(!stale_sock.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
