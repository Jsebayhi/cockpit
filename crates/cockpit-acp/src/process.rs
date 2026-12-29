use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use cockpit_core::AcpProvider;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use crate::protocol::redact_sensitive;

pub const MAX_STDERR_LINES: usize = 200;

const DENIED_ENV_KEYS: [&str; 9] = [
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "NODE_OPTIONS",
    "PYTHONPATH",
    "RUBYOPT",
    "BASH_ENV",
];

#[must_use]
pub fn is_denied_env_key(key: &str) -> bool {
    DENIED_ENV_KEYS
        .iter()
        .any(|denied| denied.eq_ignore_ascii_case(key))
}

fn has_systemd_user_scope() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        std::process::Command::new("systemd-run")
            .args(["--user", "--scope", "--quiet", "true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

#[must_use]
pub fn build_acp_command(
    provider: AcpProvider,
    extra_args: &[String],
    cwd: Option<&Path>,
    env: &HashMap<String, String>,
) -> Command {
    let (program, base_arg) = match provider {
        AcpProvider::Agy => ("agy", "acp"),
        AcpProvider::Gemini => ("gemini", "--acp"),
    };
    let mut cmd = if has_systemd_user_scope() {
        let mut c = Command::new("systemd-run");
        c.args(["--user", "--scope", "--quiet", "--", program, base_arg]);
        c
    } else {
        let mut c = Command::new(program);
        c.arg(base_arg);
        c
    };
    cmd.args(extra_args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for key in DENIED_ENV_KEYS {
        cmd.env_remove(key);
    }
    for (k, v) in env {
        let trimmed = k.trim();
        if !trimmed.is_empty() && !is_denied_env_key(trimmed) {
            cmd.env(trimmed, v);
        }
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

pub struct AcpChildProcess {
    pub child: Child,
    pub stderr_ring: Arc<Mutex<VecDeque<String>>>,
}

impl AcpChildProcess {
    pub fn spawn(mut cmd: Command) -> Result<(Self, ChildStdin, ChildStdout), String> {
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn acp: {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "missing child stdin".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "missing child stdout".to_owned())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "missing child stderr".to_owned())?;

        let stderr_ring = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_LINES)));
        let ring_clone = Arc::clone(&stderr_ring);
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                let clean = redact_sensitive(&line);
                let mut ring = ring_clone.lock().await;
                if ring.len() >= MAX_STDERR_LINES {
                    ring.pop_front();
                }
                ring.push_back(clean);
            }
        });

        Ok((Self { child, stderr_ring }, stdin, stdout))
    }

    pub async fn terminate_gracefully(&mut self) {
        if tokio::time::timeout(Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
            let _ = tokio::time::timeout(Duration::from_secs(1), self.child.wait()).await;
        }
    }
}
