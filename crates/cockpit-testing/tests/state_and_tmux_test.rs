//! Slice 1.1 verification: AtomicStateStore persistence and real private-socket
//! tmux restart survivability (proving sessions and open files survive daemon restarts).

use std::fs;
use std::path::PathBuf;

use cockpit_core::{
    CockpitState, DomainError, SessionId, Tab, TabId, TabKind, ViewportGeometry, Workspace,
};
use cockpit_session::{AtomicStateStore, SessionLaunchConfig, SessionRuntime, TmuxSessionRuntime};
use uuid::Uuid;

struct TempTestDir {
    path: PathBuf,
    tmux_socket: Option<PathBuf>,
}

impl TempTestDir {
    fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&path)?;
        Ok(Self {
            path,
            tmux_socket: None,
        })
    }

    fn with_tmux_socket(mut self, socket: PathBuf) -> Self {
        self.tmux_socket = Some(socket);
        self
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        if let Some(socket) = &self.tmux_socket {
            if let Ok(rt) = TmuxSessionRuntime::new(socket.clone()) {
                let _ = rt.kill_server();
            }
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn atomic_state_store_roundtrips_and_rejects_corrupt_json() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = TempTestDir::new("cockpit-state")?;
    let state_path = dir.path.join("state.json");
    let store = AtomicStateStore::new(state_path.clone());

    // Missing file returns clean empty state.
    let initial = store.load()?;
    assert!(initial.workspaces().is_empty());
    assert!(initial.sessions().is_empty());

    // Reject invalid workspace inputs.
    assert_eq!(
        Workspace::new("   ", "/tmp"),
        Err(DomainError::EmptyWorkspaceName)
    );
    assert!(Workspace::new("cockpit", "relative/path").is_err());

    // Build and persist state with workspace, session, and open file tab.
    let mut state = CockpitState::new();
    let ws = Workspace::new("cockpit", "/workspace")?;
    let ws_id = ws.id();
    state.add_workspace(ws)?;

    let session_id = SessionId::new();
    let nav_id = state.register_session(session_id, ws_id, "agy-main", "agy")?;
    let file_tab = TabId::new();
    state
        .registry_mut()
        .context_mut(session_id)?
        .open_tab(Tab {
            id: file_tab,
            title: "README.md".to_owned(),
            payload: TabKind::Markdown {
                path: "README.md".to_owned(),
            },
        })?;

    store.save(&state)?;

    // Reload from fresh store instance and assert exact equality.
    let reloaded = AtomicStateStore::new(state_path.clone()).load()?;
    assert_eq!(reloaded, state);
    let ctx = reloaded
        .registry()
        .context(session_id)
        .ok_or("reloaded session context missing")?;
    assert_eq!(ctx.id(), nav_id);
    assert_eq!(ctx.active_tab(), Some(file_tab));

    // Corrupt JSON must error loudly (never silently overwrite with empty state).
    fs::write(&state_path, b"{corrupt json")?;
    assert!(store.load().is_err());

    // Unsupported schema version must be rejected on deserialize.
    let bad_version = r#"{"version":99,"workspaces":[],"sessions":[],"registry":{"contexts":{},"active_session":null}}"#;
    fs::write(&state_path, bad_version)?;
    assert!(store.load().is_err());
    Ok(())
}

#[test]
fn private_tmux_session_and_open_files_survive_daemon_restart(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempTestDir::new("cockpit-restart")?;
    let socket_path = dir.path.join("tmux.sock");
    let state_path = dir.path.join("state.json");
    let workspace_dir = dir.path.join("project");
    fs::create_dir_all(&workspace_dir)?;
    let _guard = dir.with_tmux_socket(socket_path.clone());

    let session_id = SessionId::new();
    let file_tab = TabId::new();
    let initial_pid: u32;

    // --- Daemon Instance 1 ---
    {
        let mut runtime = TmuxSessionRuntime::new(socket_path.clone())?;
        let store = AtomicStateStore::new(state_path.clone());

        let ws = Workspace::new("cockpit", workspace_dir.display().to_string())?;
        let ws_id = ws.id();
        let mut state = CockpitState::new();
        state.add_workspace(ws)?;
        state.register_session(session_id, ws_id, "agy-bootstrap", "sleep 30")?;
        state
            .registry_mut()
            .context_mut(session_id)?
            .open_tab(Tab {
                id: file_tab,
                title: "Cargo.toml".to_owned(),
                payload: TabKind::File {
                    path: "Cargo.toml".to_owned(),
                },
            })?;

        runtime.launch_session(SessionLaunchConfig {
            session_id,
            workspace_dir: workspace_dir.clone(),
            command: vec!["sleep".to_owned(), "30".to_owned()],
            geometry: ViewportGeometry::new(120, 40)?,
            env: std::collections::HashMap::new(),
            mouse_mode: true,
        })?;
        store.save(&state)?;

        let live = runtime.list_live_sessions()?;
        let found = live
            .iter()
            .find(|s| s.tmux_name == session_id.tmux_name())
            .ok_or("launched tmux session not found in live list")?;
        initial_pid = found.pane_pid.ok_or("tmux session missing pane_pid")?;
        // Daemon Instance 1 drops here (simulating SIGKILL / hot-redeploy).
    }

    // --- Daemon Instance 2 (Fresh Process State) ---
    {
        let mut runtime = TmuxSessionRuntime::new(socket_path)?;
        let store = AtomicStateStore::new(state_path);

        let reloaded = store.load()?;
        let ctx = reloaded
            .registry()
            .context(session_id)
            .ok_or("session navigation context lost across restart")?;
        assert_eq!(ctx.active_tab(), Some(file_tab));

        let live = runtime.list_live_sessions()?;
        let found = live
            .iter()
            .find(|s| s.tmux_name == session_id.tmux_name())
            .ok_or("tmux session died across daemon restart")?;
        assert_eq!(found.pane_pid, Some(initial_pid));

        // Verify resize and capture_pane still work on the surviving session.
        runtime.resize_session(session_id, ViewportGeometry::new(80, 24)?)?;
        let _snapshot = runtime.capture_pane(session_id, 50)?;

        runtime.terminate_session(session_id)?;
        let after_kill = runtime.list_live_sessions()?;
        assert!(!after_kill
            .iter()
            .any(|s| s.tmux_name == session_id.tmux_name()));
    }

    Ok(())
}
