use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::io::BufReader;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use crate::protocol::{read_bounded_line, redact_sensitive, BoundedLine};

pub const MAX_STDERR_LINES: usize = 200;
const MAX_STDERR_LINE_BYTES: usize = 16 * 1024;

const STRIPPED_INHERITED_ENV_KEYS: [&str; 9] = [
    "ENV",
    "BASH_ENV",
    "NODE_OPTIONS",
    "NODE_EXTRA_CA_CERTS",
    "NODE_PATH",
    "RUBYOPT",
    "RUBYLIB",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
];

const DENIED_ENV_KEYS: [&str; 23] = [
    "PATH",
    "ENV",
    "BASH_ENV",
    "HOME",
    "NODE_OPTIONS",
    "NODE_EXTRA_CA_CERTS",
    "NODE_PATH",
    "NODE_TLS_REJECT_UNAUTHORIZED",
    "OPENSSL_CONF",
    "OPENSSL_ENGINES",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "SHELLOPTS",
    "IFS",
    "GCONV_PATH",
    "RUBYOPT",
    "RUBYLIB",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
];

const DENIED_ENV_PREFIXES: [&str; 7] = [
    "LD_",
    "DYLD_",
    "BASH_FUNC_",
    "PYTHON",
    "PERL",
    "GIT_",
    "XDG_",
];

#[must_use]
pub fn is_denied_env_key(key: &str) -> bool {
    let trimmed = key.trim();
    if DENIED_ENV_KEYS
        .iter()
        .any(|denied| denied.eq_ignore_ascii_case(trimmed))
    {
        return true;
    }
    let upper = trimmed.to_ascii_uppercase();
    DENIED_ENV_PREFIXES
        .iter()
        .any(|prefix| upper.starts_with(prefix))
}

fn resolve_program_path(program: &str) -> String {
    if program.contains('/') {
        return program.to_owned();
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(program);
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    program.to_owned()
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

fn apply_sanitized_env_with_inherited(
    cmd: &mut Command,
    env: &HashMap<String, String>,
    inherited: impl IntoIterator<Item = OsString>,
) {
    for key in STRIPPED_INHERITED_ENV_KEYS {
        cmd.env_remove(key);
    }
    for key in inherited {
        if key.to_string_lossy().starts_with("COCKPIT_") {
            cmd.env_remove(key);
        }
    }
    for (k, v) in env {
        let trimmed = k.trim();
        if !trimmed.is_empty() && !is_denied_env_key(trimmed) {
            cmd.env(trimmed, v);
        }
    }
}

fn apply_sanitized_env(cmd: &mut Command, env: &HashMap<String, String>) {
    apply_sanitized_env_with_inherited(cmd, env, std::env::vars_os().map(|(k, _)| k));
}

#[must_use]
pub fn build_acp_command(
    command: &str,
    args: &[String],
    cwd: Option<&Path>,
    env: &HashMap<String, String>,
) -> Command {
    let program = resolve_program_path(command.trim());
    let mut cmd = if has_systemd_user_scope() {
        let mut c = Command::new("systemd-run");
        c.args([
            "--user",
            "--scope",
            "--quiet",
            "--property=KillMode=control-group",
            "--",
            &program,
        ]);
        c.args(args);
        c
    } else {
        let mut c = Command::new(&program);
        c.args(args);
        c
    };
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    apply_sanitized_env(&mut cmd, env);
    cmd.kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

#[must_use]
pub fn build_acp_shim_command(
    shim_exe: &Path,
    socket_path: &Path,
    cwd: &Path,
    command: &str,
    args: &[String],
    env: &HashMap<String, String>,
) -> Command {
    let program = resolve_program_path(command.trim());
    let mut cmd = if has_systemd_user_scope() {
        let mut c = Command::new("systemd-run");
        c.args([
            "--user",
            "--scope",
            "--quiet",
            "--property=KillMode=control-group",
            "--",
        ]);
        c.arg(shim_exe);
        c
    } else {
        Command::new(shim_exe)
    };
    cmd.arg("acp-shim")
        .arg("--socket")
        .arg(socket_path)
        .arg("--cwd")
        .arg(cwd)
        .arg("--")
        .arg(&program)
        .args(args);
    cmd.current_dir(cwd);
    apply_sanitized_env(&mut cmd, env);
    cmd.kill_on_drop(false)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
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
            let mut reader = BufReader::new(stderr);
            let mut buf = Vec::with_capacity(1024);
            loop {
                let Ok(status) =
                    read_bounded_line(&mut reader, &mut buf, MAX_STDERR_LINE_BYTES).await
                else {
                    break;
                };
                match status {
                    BoundedLine::Eof => break,
                    BoundedLine::TooLong => {
                        let mut ring = ring_clone.lock().await;
                        if ring.len() >= MAX_STDERR_LINES {
                            ring.pop_front();
                        }
                        ring.push_back("[stderr line truncated]".to_owned());
                    }
                    BoundedLine::Line => {
                        let line = String::from_utf8_lossy(&buf);
                        let clean = redact_sensitive(line.trim_end_matches(['\r', '\n']));
                        let mut ring = ring_clone.lock().await;
                        if ring.len() >= MAX_STDERR_LINES {
                            ring.pop_front();
                        }
                        ring.push_back(clean);
                    }
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn apply_sanitized_env_strips_inherited_cockpit_vars_and_keeps_explicit() {
        let mut cmd = Command::new("true");
        let inherited = [
            OsString::from("COCKPIT_CAP_SOCKET"),
            OsString::from("COCKPIT_OTHER"),
            OsString::from("NORMAL_VAR"),
        ];
        let mut env = HashMap::new();
        env.insert(
            "COCKPIT_CAP_SOCKET".to_owned(),
            "/run/cockpit/cap/parent.sock".to_owned(),
        );
        env.insert("PATH".to_owned(), "/evil".to_owned());

        apply_sanitized_env_with_inherited(&mut cmd, &env, inherited);

        let envs: HashMap<&OsStr, Option<&OsStr>> = cmd.as_std().get_envs().collect();
        assert_eq!(
            envs.get(OsStr::new("COCKPIT_CAP_SOCKET"))
                .copied()
                .flatten(),
            Some(OsStr::new("/run/cockpit/cap/parent.sock"))
        );
        assert_eq!(envs.get(OsStr::new("COCKPIT_OTHER")), Some(&None));
        assert!(!envs.contains_key(OsStr::new("NORMAL_VAR")));
        assert!(!envs.contains_key(OsStr::new("PATH")));
    }

    #[test]
    fn env_key_denylist_and_program_resolution() {
        assert!(is_denied_env_key("PATH"));
        assert!(is_denied_env_key("path"));
        assert!(is_denied_env_key("LD_PRELOAD"));
        assert!(is_denied_env_key("pythonpath"));
        assert!(is_denied_env_key("GIT_DIR"));
        assert!(is_denied_env_key("XDG_RUNTIME_DIR"));
        assert!(!is_denied_env_key("MY_CUSTOM_VAR"));

        assert_eq!(resolve_program_path("/bin/sh"), "/bin/sh");
        let resolved_sh = resolve_program_path("sh");
        assert!(resolved_sh.ends_with("/sh") || resolved_sh == "sh");
        assert_eq!(
            resolve_program_path("definitely-nonexistent-cockpit-bin-xyz"),
            "definitely-nonexistent-cockpit-bin-xyz"
        );
    }

    #[test]
    fn builds_acp_and_shim_commands_with_cwd_and_env() {
        let mut env = HashMap::new();
        env.insert("SAFE_VAR".to_owned(), "ok".to_owned());
        env.insert("LD_PRELOAD".to_owned(), "/bad.so".to_owned());
        let args = vec!["--flag".to_owned()];
        let cwd = Path::new("/tmp");

        let cmd = build_acp_command("/bin/true", &args, Some(cwd), &env);
        let envs: HashMap<&OsStr, Option<&OsStr>> = cmd.as_std().get_envs().collect();
        assert_eq!(
            envs.get(OsStr::new("SAFE_VAR")).copied().flatten(),
            Some(OsStr::new("ok"))
        );
        assert!(!envs.contains_key(OsStr::new("LD_PRELOAD")));
        assert_eq!(cmd.as_std().get_current_dir(), Some(cwd));

        let shim_cmd = build_acp_shim_command(
            Path::new("/bin/true"),
            Path::new("/tmp/shim.sock"),
            cwd,
            "/bin/true",
            &args,
            &env,
        );
        assert_eq!(shim_cmd.as_std().get_current_dir(), Some(cwd));
    }

    #[tokio::test]
    async fn child_process_captures_stderr_and_terminates() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            "printf 'Bearer secret-token-1234567890\\n' >&2; head -c 20000 /dev/zero | tr '\\0' 'a' >&2; printf '\\n' >&2",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        let (mut proc, _stdin, _stdout) = AcpChildProcess::spawn(cmd)?;
        proc.terminate_gracefully().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let ring = proc.stderr_ring.lock().await;
        assert!(ring
            .iter()
            .any(|line| line.contains("[REDACTED]") || line.contains("Bearer")));
        assert!(ring.iter().any(|line| line == "[stderr line truncated]"));

        let mut slow_cmd = Command::new("sleep");
        slow_cmd
            .arg("30")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut slow_proc, _s_in, _s_out) = AcpChildProcess::spawn(slow_cmd)?;
        slow_proc.terminate_gracefully().await;
        Ok(())
    }
}
