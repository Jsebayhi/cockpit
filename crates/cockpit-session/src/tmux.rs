//! Private-socket `tmux` session runtime (`$XDG_RUNTIME_DIR/cockpit/tmux.sock`).
//!
//! Decouples user shell and AI CLI agent (`agy`, `gemini`) lifecycles from `cockpitd`
//! so daemon restarts and hot-redeploys never send `SIGHUP` to running sessions.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use cockpit_core::{SessionId, ViewportGeometry};

use crate::{
    AttachedPty, LiveSessionInfo, SessionLaunchConfig, SessionRuntime, SessionRuntimeError,
};

const MIN_TMUX_MAJOR: u32 = 3;
const MIN_TMUX_MINOR: u32 = 2;

/// Production `SessionRuntime` backed by Cockpit's isolated private `tmux` server.
#[derive(Debug, Clone)]
pub struct TmuxSessionRuntime {
    socket_path: PathBuf,
    options_applied: Arc<AtomicBool>,
}

impl TmuxSessionRuntime {
    /// Creates a runtime bound strictly to `socket_path` after asserting `tmux >= 3.2`.
    pub fn new(socket_path: PathBuf) -> Result<Self, SessionRuntimeError> {
        verify_tmux_version()?;
        if let Some(parent) = socket_path.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                SessionRuntimeError::Backend(format!(
                    "failed to create tmux socket directory '{}': {err}",
                    parent.display()
                ))
            })?;
        }
        Ok(Self {
            socket_path,
            options_applied: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Resolves `$XDG_RUNTIME_DIR/cockpit/tmux.sock` per pure XDG compliance.
    pub fn from_xdg_runtime_dir() -> Result<Self, SessionRuntimeError> {
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .ok_or(SessionRuntimeError::MissingXdgEnv("XDG_RUNTIME_DIR"))?;
        let socket_path = PathBuf::from(runtime_dir).join("cockpit").join("tmux.sock");
        Self::new(socket_path)
    }

    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Terminates the isolated private `tmux` server (intended for hermetic test cleanup).
    pub fn kill_server(&self) -> Result<(), SessionRuntimeError> {
        self.options_applied.store(false, Ordering::Relaxed);
        let output = self.base_cmd().arg("kill-server").output().map_err(|err| {
            SessionRuntimeError::Backend(format!("failed to execute tmux kill-server: {err}"))
        })?;
        if output.status.success() || is_no_server_running(&output.stderr) {
            return Ok(());
        }
        Err(SessionRuntimeError::Backend(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ))
    }

    fn base_cmd(&self) -> Command {
        let mut cmd = Command::new("tmux");
        cmd.arg("-S")
            .arg(&self.socket_path)
            .arg("-f")
            .arg("/dev/null");
        // Scrub any COCKPIT_* secrets from daemon environment before invoking tmux.
        for (key, _) in std::env::vars_os() {
            if let Some(k) = key.to_str() {
                if k.starts_with("COCKPIT_") {
                    cmd.env_remove(&key);
                }
            }
        }
        cmd
    }

    fn apply_server_options(&self) -> Result<(), SessionRuntimeError> {
        if self.options_applied.load(Ordering::Relaxed) {
            return Ok(());
        }
        let options: &[(&str, &str)] = &[
            ("prefix", "None"),
            ("status", "off"),
            ("detach-on-destroy", "on"),
            ("mouse", "on"),
            ("extended-keys", "on"),
            ("allow-passthrough", "on"),
            ("default-terminal", "tmux-256color"),
            ("history-limit", "50000"),
        ];
        for &(opt, val) in options {
            let output = self
                .base_cmd()
                .args(["set-option", "-g", opt, val])
                .output()
                .map_err(|err| {
                    SessionRuntimeError::Backend(format!("tmux set-option {opt} failed: {err}"))
                })?;
            if !output.status.success() {
                return Err(SessionRuntimeError::Backend(format!(
                    "tmux set-option {opt} {val} failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )));
            }
        }
        // Standard 3-line scroll granularity (fast on desktop mouse wheel, calibrated on mobile).
        let wheel_bindings: &[(&str, &str, &str)] = &[
            ("copy-mode", "WheelUpPane", "scroll-up"),
            ("copy-mode", "WheelDownPane", "scroll-down"),
            ("copy-mode-vi", "WheelUpPane", "scroll-up"),
            ("copy-mode-vi", "WheelDownPane", "scroll-down"),
        ];
        for &(table, key, cmd) in wheel_bindings {
            let _ = self
                .base_cmd()
                .args([
                    "bind-key",
                    "-T",
                    table,
                    key,
                    "send-keys",
                    "-X",
                    "-N",
                    "3",
                    cmd,
                ])
                .output();
        }
        self.options_applied.store(true, Ordering::Relaxed);
        Ok(())
    }
}

impl SessionRuntime for TmuxSessionRuntime {
    fn launch_session(&mut self, config: SessionLaunchConfig) -> Result<(), SessionRuntimeError> {
        if !config.workspace_dir.is_dir() {
            return Err(SessionRuntimeError::InvalidWorkspaceDir(
                config.workspace_dir.display().to_string(),
            ));
        }

        let target = config.session_id.tmux_name();
        let cols = config.geometry.cols().to_string();
        let rows = config.geometry.rows().to_string();

        let mut cmd = self.base_cmd();
        cmd.args(["new-session", "-d", "-s", &target, "-x", &cols, "-y", &rows])
            .arg("-c")
            .arg(&config.workspace_dir)
            .arg("-e")
            .arg(format!("COCKPIT_SESSION_ID={}", config.session_id.0))
            .arg("-e")
            .arg("TERM=xterm-256color");

        if let Some(ref cap_sock) = config.cap_socket {
            cmd.arg("-e")
                .arg(format!("COCKPIT_CAP_SOCKET={}", cap_sock.display()));
        }

        for (k, v) in &config.env {
            let trimmed_k = k.trim();
            if is_valid_env_key(trimmed_k) && !trimmed_k.starts_with("COCKPIT_") {
                cmd.arg("-e").arg(format!("{trimmed_k}={v}"));
            }
        }

        if !config.command.is_empty() {
            cmd.arg("--");
            for arg in &config.command {
                cmd.arg(arg);
            }
        }

        let output = cmd.output().map_err(|err| {
            SessionRuntimeError::Backend(format!("failed to execute tmux new-session: {err}"))
        })?;
        if !output.status.success() {
            return Err(SessionRuntimeError::Backend(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            ));
        }

        self.apply_server_options()?;
        let _ = self
            .base_cmd()
            .args(["set-option", "-w", "-t", &target, "window-size", "manual"])
            .output();
        let _ = self
            .base_cmd()
            .args(["set-option", "-t", &target, "remain-on-exit", "on"])
            .output();
        let mouse_val = if config.mouse_mode { "on" } else { "off" };
        let mouse_out = self
            .base_cmd()
            .args(["set-option", "-t", &target, "mouse", mouse_val])
            .output()
            .map_err(|err| {
                SessionRuntimeError::Backend(format!("tmux set-option mouse failed: {err}"))
            })?;
        if !mouse_out.status.success() {
            return Err(SessionRuntimeError::Backend(format!(
                "tmux set-option -t {target} mouse {mouse_val} failed: {}",
                String::from_utf8_lossy(&mouse_out.stderr).trim()
            )));
        }
        Ok(())
    }

    fn resize_session(
        &mut self,
        session_id: SessionId,
        geometry: ViewportGeometry,
    ) -> Result<bool, SessionRuntimeError> {
        let target = session_id.tmux_name();
        let cols = geometry.cols().to_string();
        let rows = geometry.rows().to_string();

        // Lock window sizing to manual so tmux attach/detach never ping-pongs behind ViewportLease.
        let _ = self
            .base_cmd()
            .args(["set-option", "-w", "-t", &target, "window-size", "manual"])
            .output();
        let _ = self
            .base_cmd()
            .args(["set-option", "-t", &target, "remain-on-exit", "on"])
            .output();

        // Skip resize-window if tmux is already at the requested geometry so reconnecting
        // never triggers a redundant SIGWINCH + full-history terminal redraw.
        if let Ok(current) = self
            .base_cmd()
            .args([
                "display-message",
                "-p",
                "-t",
                &target,
                "#{window_width} #{window_height}",
            ])
            .output()
        {
            if current.status.success()
                && String::from_utf8_lossy(&current.stdout).trim() == format!("{cols} {rows}")
            {
                return Ok(false);
            }
        }

        let output = self
            .base_cmd()
            .args(["resize-window", "-t", &target, "-x", &cols, "-y", &rows])
            .output()
            .map_err(|err| {
                SessionRuntimeError::Backend(format!("failed to execute tmux resize-window: {err}"))
            })?;

        if output.status.success() {
            return Ok(true);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if is_session_missing(&stderr) {
            return Err(SessionRuntimeError::NotFound(session_id));
        }
        Err(SessionRuntimeError::Backend(stderr.trim().to_owned()))
    }

    fn send_literal(
        &mut self,
        session_id: SessionId,
        text: &str,
    ) -> Result<(), SessionRuntimeError> {
        let target = session_id.tmux_name();
        let output = self
            .base_cmd()
            .args(["send-keys", "-t", &target, "-l", "--", text])
            .output()
            .map_err(|err| {
                SessionRuntimeError::Backend(format!("failed to execute tmux send-keys: {err}"))
            })?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if is_session_missing(&stderr) {
            return Err(SessionRuntimeError::NotFound(session_id));
        }
        Err(SessionRuntimeError::Backend(stderr.trim().to_owned()))
    }

    fn send_bracketed_paste(
        &mut self,
        session_id: SessionId,
        text: &str,
    ) -> Result<(), SessionRuntimeError> {
        use std::io::Write;
        use std::process::Stdio;

        let target = session_id.tmux_name();
        let buf_name = format!("cockpit-wb-{}", session_id.0.simple());
        let mut child = self
            .base_cmd()
            .args(["load-buffer", "-b", &buf_name, "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| {
                SessionRuntimeError::Backend(format!("failed to execute tmux load-buffer: {err}"))
            })?;

        if let Some(mut stdin) = child.stdin.take() {
            if let Err(err) = stdin.write_all(text.as_bytes()) {
                drop(stdin);
                let _ = child.wait();
                return Err(SessionRuntimeError::Backend(format!(
                    "failed to write tmux buffer stdin: {err}"
                )));
            }
        }
        let load_out = child.wait_with_output().map_err(|err| {
            SessionRuntimeError::Backend(format!("failed to wait on tmux load-buffer: {err}"))
        })?;
        if !load_out.status.success() {
            let stderr = String::from_utf8_lossy(&load_out.stderr);
            return Err(SessionRuntimeError::Backend(stderr.trim().to_owned()));
        }

        let paste_out = self
            .base_cmd()
            .args(["paste-buffer", "-p", "-d", "-b", &buf_name, "-t", &target])
            .output()
            .map_err(|err| {
                let _ = self
                    .base_cmd()
                    .args(["delete-buffer", "-b", &buf_name])
                    .output();
                SessionRuntimeError::Backend(format!("failed to execute tmux paste-buffer: {err}"))
            })?;

        if paste_out.status.success() {
            return Ok(());
        }
        let _ = self
            .base_cmd()
            .args(["delete-buffer", "-b", &buf_name])
            .output();
        let stderr = String::from_utf8_lossy(&paste_out.stderr);
        if is_session_missing(&stderr) {
            return Err(SessionRuntimeError::NotFound(session_id));
        }
        Err(SessionRuntimeError::Backend(stderr.trim().to_owned()))
    }

    fn send_key(&mut self, session_id: SessionId, key: &str) -> Result<(), SessionRuntimeError> {
        let target = session_id.tmux_name();
        let output = self
            .base_cmd()
            .args(["send-keys", "-t", &target, "--", key])
            .output()
            .map_err(|err| {
                SessionRuntimeError::Backend(format!("failed to execute tmux send-keys: {err}"))
            })?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if is_session_missing(&stderr) {
            return Err(SessionRuntimeError::NotFound(session_id));
        }
        Err(SessionRuntimeError::Backend(stderr.trim().to_owned()))
    }

    fn scroll_history(
        &mut self,
        session_id: SessionId,
        lines: i32,
    ) -> Result<(), SessionRuntimeError> {
        if lines == 0 {
            return Ok(());
        }
        let target = session_id.tmux_name();
        if lines < 0 {
            let _ = self
                .base_cmd()
                .args(["copy-mode", "-e", "-t", &target])
                .output();
            let count = lines.unsigned_abs().clamp(1, 50).to_string();
            let _ = self
                .base_cmd()
                .args(["send-keys", "-t", &target, "-X", "-N", &count, "scroll-up"])
                .output();
        } else {
            let count = lines.clamp(1, 50).to_string();
            let _ = self
                .base_cmd()
                .args([
                    "send-keys",
                    "-t",
                    &target,
                    "-X",
                    "-N",
                    &count,
                    "scroll-down",
                ])
                .output();
        }
        Ok(())
    }

    fn exit_copy_mode(&mut self, session_id: SessionId) -> Result<(), SessionRuntimeError> {
        let target = session_id.tmux_name();
        let _ = self
            .base_cmd()
            .args(["send-keys", "-t", &target, "-X", "cancel"])
            .output();
        Ok(())
    }

    fn capture_pane(
        &self,
        session_id: SessionId,
        scrollback_lines: u32,
    ) -> Result<String, SessionRuntimeError> {
        let target = session_id.tmux_name();
        let start = if scrollback_lines == 0 {
            "0".to_owned()
        } else {
            format!("-{scrollback_lines}")
        };
        let output = self
            .base_cmd()
            .args(["capture-pane", "-t", &target, "-p", "-e", "-S", &start])
            .output()
            .map_err(|err| {
                SessionRuntimeError::Backend(format!("failed to execute tmux capture-pane: {err}"))
            })?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if is_session_missing(&stderr) {
            return Err(SessionRuntimeError::NotFound(session_id));
        }
        Err(SessionRuntimeError::Backend(stderr.trim().to_owned()))
    }

    fn list_live_sessions(&self) -> Result<Vec<LiveSessionInfo>, SessionRuntimeError> {
        let output = self
            .base_cmd()
            .args([
                "list-panes",
                "-a",
                "-F",
                "#{session_name}|#{pane_pid}|#{session_attached}|#{session_activity}|#{window_bell_flag}|#{&&:#{window_active},#{pane_active}}|#{window_activity}|#{pane_current_command}|#{pane_current_path}|#{pane_dead}|#{pane_dead_status}|#{pane_dead_signal}|#{pane_title}",
            ])
            .output()
            .map_err(|err| {
                SessionRuntimeError::Backend(format!("failed to execute tmux list-panes: {err}"))
            })?;

        if !output.status.success() {
            if is_no_server_running(&output.stderr) {
                return Ok(Vec::new());
            }
            return Err(SessionRuntimeError::Backend(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            ));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut by_session: std::collections::HashMap<String, (bool, LiveSessionInfo)> =
            std::collections::HashMap::new();
        for line in stdout.lines() {
            let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
            if trimmed.trim().is_empty() {
                continue;
            }
            let mut parts = trimmed.splitn(13, '|');
            let Some(name) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let pane_pid = parts.next().and_then(|raw| raw.trim().parse::<u32>().ok());
            let attached_clients = parts
                .next()
                .and_then(|raw| raw.trim().parse::<u32>().ok())
                .unwrap_or(0);
            let session_activity = parts.next().and_then(|raw| raw.trim().parse::<u64>().ok());
            let window_bell_flag = parts.next().is_some_and(|raw| raw.trim() == "1");
            let is_active = parts.next().is_some_and(|raw| raw.trim() == "1");
            let window_activity = parts.next().and_then(|raw| raw.trim().parse::<u64>().ok());
            let pane_current_command = parts
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let pane_current_path = parts
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let pane_dead = parts.next().is_some_and(|raw| raw.trim() == "1");
            let pane_dead_status = parts.next().and_then(|raw| raw.trim().parse::<i32>().ok());
            let pane_dead_signal = parts.next().and_then(|raw| raw.trim().parse::<i32>().ok());
            let pane_title = parts
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);

            match by_session.get_mut(name) {
                Some((had_active, existing)) => {
                    existing.window_bell_flag |= window_bell_flag;
                    existing.session_activity = match (existing.session_activity, session_activity)
                    {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                    existing.window_activity = match (existing.window_activity, window_activity) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                    if is_active && !*had_active {
                        *had_active = true;
                        existing.pane_pid = pane_pid;
                        existing.attached_clients = attached_clients;
                        existing.pane_current_command = pane_current_command;
                        existing.pane_current_path = pane_current_path;
                        existing.pane_dead = pane_dead;
                        existing.pane_dead_status = pane_dead_status;
                        existing.pane_dead_signal = pane_dead_signal;
                        existing.pane_title = pane_title;
                    }
                }
                None => {
                    by_session.insert(
                        name.to_owned(),
                        (
                            is_active,
                            LiveSessionInfo {
                                tmux_name: name.to_owned(),
                                pane_pid,
                                attached_clients,
                                pane_current_path,
                                pane_current_command,
                                pane_title,
                                session_activity,
                                window_activity,
                                window_bell_flag,
                                pane_dead,
                                pane_dead_status,
                                pane_dead_signal,
                            },
                        ),
                    );
                }
            }
        }
        Ok(by_session.into_values().map(|(_, info)| info).collect())
    }

    fn attach_pty(
        &self,
        session_id: SessionId,
        geometry: ViewportGeometry,
    ) -> Result<AttachedPty, SessionRuntimeError> {
        let _ = self.apply_server_options();
        AttachedPty::spawn_tmux_attach(&self.socket_path, session_id, geometry)
    }

    fn terminate_session(&mut self, session_id: SessionId) -> Result<(), SessionRuntimeError> {
        let target = session_id.tmux_name();
        let output = self
            .base_cmd()
            .args(["kill-session", "-t", &target])
            .output()
            .map_err(|err| {
                SessionRuntimeError::Backend(format!("failed to execute tmux kill-session: {err}"))
            })?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if is_session_missing(&stderr) || is_no_server_running(&output.stderr) {
            return Err(SessionRuntimeError::NotFound(session_id));
        }
        Err(SessionRuntimeError::Backend(stderr.trim().to_owned()))
    }
}

fn verify_tmux_version() -> Result<(), SessionRuntimeError> {
    let output = Command::new("tmux").arg("-V").output().map_err(|err| {
        SessionRuntimeError::Backend(format!("tmux binary not found or not executable: {err}"))
    })?;
    if !output.status.success() {
        return Err(SessionRuntimeError::Backend(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let Some((major, minor)) = parse_tmux_version(&raw) else {
        return Err(SessionRuntimeError::UnsupportedTmuxVersion { found: raw });
    };
    if major < MIN_TMUX_MAJOR || (major == MIN_TMUX_MAJOR && minor < MIN_TMUX_MINOR) {
        return Err(SessionRuntimeError::UnsupportedTmuxVersion { found: raw });
    }
    Ok(())
}

fn parse_tmux_version(raw: &str) -> Option<(u32, u32)> {
    let version_part = raw.strip_prefix("tmux ")?.trim();
    let mut segments = version_part.split('.');
    let major_str = segments.next()?;
    let minor_raw = segments.next()?;
    let minor_digits: String = minor_raw.chars().take_while(char::is_ascii_digit).collect();
    let major = major_str.parse::<u32>().ok()?;
    let minor = minor_digits.parse::<u32>().ok()?;
    Some((major, minor))
}

fn is_no_server_running(stderr: &[u8]) -> bool {
    let msg = String::from_utf8_lossy(stderr);
    msg.contains("no server running") || msg.contains("No such file or directory")
}

fn is_session_missing(stderr: &str) -> bool {
    stderr.contains("can't find session")
        || stderr.contains("can't find window")
        || stderr.contains("can't find pane")
        || stderr.contains("session not found")
        || stderr.contains("no server running")
}

fn is_valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;

    use cockpit_core::{SessionId, ViewportGeometry};
    use uuid::Uuid;

    use super::{
        is_no_server_running, is_session_missing, is_valid_env_key, parse_tmux_version,
        TmuxSessionRuntime,
    };
    use crate::{SessionLaunchConfig, SessionRuntime, SessionRuntimeError};

    #[test]
    fn validates_posix_env_key_names() {
        assert!(is_valid_env_key("PATH"));
        assert!(is_valid_env_key("_PRIVATE_1"));
        assert!(!is_valid_env_key(""));
        assert!(!is_valid_env_key("1ABC"));
        assert!(!is_valid_env_key("FOO=BAR"));
        assert!(!is_valid_env_key("-e"));
        assert!(!is_valid_env_key("FOO\nBAR"));
    }

    #[test]
    fn parses_tmux_version_and_error_helpers() {
        assert_eq!(parse_tmux_version("tmux 3.3a"), Some((3, 3)));
        assert_eq!(parse_tmux_version("tmux 3.2"), Some((3, 2)));
        assert_eq!(parse_tmux_version("tmux 4.0"), Some((4, 0)));
        assert_eq!(parse_tmux_version("screen 4.0"), None);
        assert_eq!(parse_tmux_version("tmux x.y"), None);
        assert!(is_no_server_running(b"no server running on /tmp/s"));
        assert!(is_no_server_running(b"No such file or directory"));
        assert!(!is_no_server_running(b"other error"));
        assert!(is_session_missing("can't find session: foo"));
        assert!(is_session_missing("can't find window: foo"));
        assert!(is_session_missing("can't find pane: foo"));
        assert!(is_session_missing("session not found"));
        assert!(is_session_missing("no server running"));
        assert!(!is_session_missing("permission denied"));
    }

    struct PrivateTmuxGuard {
        runtime: TmuxSessionRuntime,
        dir: PathBuf,
    }

    impl Drop for PrivateTmuxGuard {
        fn drop(&mut self) {
            let _ = self.runtime.kill_server();
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn isolated_tmux_runtime_lifecycle() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("cockpit-tmux-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir)?;
        let sock = dir.join("tmux.sock");
        let runtime = TmuxSessionRuntime::new(sock.clone())?;
        assert_eq!(runtime.socket_path(), sock.as_path());
        let mut guard = PrivateTmuxGuard { runtime, dir };

        assert!(guard.runtime.list_live_sessions()?.is_empty());
        let sid = SessionId::new();
        let missing = SessionId::new();
        let geom = ViewportGeometry::new(80, 24)?;

        let bad_dir = guard.dir.join("does-not-exist");
        assert!(matches!(
            guard.runtime.launch_session(SessionLaunchConfig {
                session_id: sid,
                workspace_dir: bad_dir,
                command: vec!["sh".to_owned()],
                env: HashMap::new(),
                geometry: geom,
                mouse_mode: true,
                cap_socket: None,
            }),
            Err(SessionRuntimeError::InvalidWorkspaceDir(_))
        ));

        let mut env = HashMap::new();
        env.insert("GOOD_KEY".to_owned(), "1".to_owned());
        env.insert("COCKPIT_IGNORED".to_owned(), "2".to_owned());
        env.insert("BAD-KEY".to_owned(), "3".to_owned());
        guard.runtime.launch_session(SessionLaunchConfig {
            session_id: sid,
            workspace_dir: guard.dir.clone(),
            command: vec!["sleep".to_owned(), "30".to_owned()],
            env,
            geometry: geom,
            mouse_mode: true,
            cap_socket: Some(guard.dir.join("cap.sock")),
        })?;

        let live = guard.runtime.list_live_sessions()?;
        assert!(live.iter().any(|s| s.tmux_name == sid.tmux_name()));

        assert!(!guard.runtime.resize_session(sid, geom)?);
        let wider = ViewportGeometry::new(100, 30)?;
        assert!(guard.runtime.resize_session(sid, wider)?);
        let resize_missing = guard.runtime.resize_session(missing, wider);
        assert!(
            matches!(resize_missing, Err(SessionRuntimeError::NotFound(_))),
            "unexpected resize result: {resize_missing:?}"
        );

        guard.runtime.send_literal(sid, "hello")?;
        guard.runtime.send_key(sid, "Enter")?;
        guard.runtime.send_bracketed_paste(sid, "pasted")?;
        guard.runtime.scroll_history(sid, 0)?;
        guard.runtime.scroll_history(sid, -5)?;
        guard.runtime.scroll_history(sid, 5)?;
        guard.runtime.exit_copy_mode(sid)?;
        let _captured = guard.runtime.capture_pane(sid, 20)?;
        let _visible = guard.runtime.capture_pane(sid, 0)?;

        assert!(matches!(
            guard.runtime.send_literal(missing, "x"),
            Err(SessionRuntimeError::NotFound(_))
        ));
        assert!(matches!(
            guard.runtime.send_key(missing, "Enter"),
            Err(SessionRuntimeError::NotFound(_))
        ));
        assert!(matches!(
            guard.runtime.send_bracketed_paste(missing, "x"),
            Err(SessionRuntimeError::NotFound(_))
        ));
        assert!(matches!(
            guard.runtime.capture_pane(missing, 0),
            Err(SessionRuntimeError::NotFound(_))
        ));
        assert!(matches!(
            guard.runtime.terminate_session(missing),
            Err(SessionRuntimeError::NotFound(_))
        ));

        guard.runtime.terminate_session(sid)?;
        guard.runtime.kill_server()?;
        Ok(())
    }
}
