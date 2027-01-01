use std::collections::VecDeque;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, Mutex};

use crate::protocol::{read_bounded_line, redact_sensitive, BoundedLine, MAX_INCOMING_LINE_BYTES};

pub const SHIM_PROTOCOL_VERSION: u32 = 1;
pub const MAX_SHIM_RING_FRAMES: usize = 2048;
pub const MAX_SHIM_RING_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_SHIM_STDERR_LINES: usize = 128;
pub const MAX_SHIM_META_BYTES: usize = 512 * 1024;
pub const MAX_SHIM_SERVER_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_SHIM_CLIENT_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_SHIM_STDERR_LINE_BYTES: usize = 16 * 1024;
const SHIM_POST_EXIT_GRACE: Duration = Duration::from_secs(10);
const SHIM_CLIENT_CHANNEL_CAPACITY: usize = MAX_SHIM_RING_FRAMES;
const SHIM_STDIN_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const SHIM_STDOUT_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
const SHIM_SHUTDOWN_LOCK_TIMEOUT: Duration = Duration::from_millis(500);
const SHIM_EXITED_SEND_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, Clone)]
pub struct AcpShimConfig {
    pub socket_path: PathBuf,
    pub cwd: PathBuf,
    pub command: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ShimClientMsg {
    Attach {
        #[serde(default)]
        after_seq: Option<u64>,
    },
    Stdin {
        line: String,
    },
    SetMeta {
        meta: Value,
    },
    Terminate,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ShimServerMsg {
    Attached {
        protocol_version: u32,
        pid: u32,
        meta: Option<Value>,
        stderr_tail: Vec<String>,
        exited: bool,
        exit_code: Option<i32>,
        last_seq: u64,
        gap: bool,
    },
    Stdout {
        seq: u64,
        line: String,
    },
    Stderr {
        line: String,
    },
    Exited {
        exit_code: Option<i32>,
    },
}

struct ShimState {
    pid: u32,
    meta: Option<Value>,
    stdout_ring: VecDeque<(u64, String, usize)>,
    stdout_ring_bytes: usize,
    next_seq: u64,
    stderr_ring: VecDeque<String>,
    exited: bool,
    exit_code: Option<i32>,
    active_client_id: u64,
    active_client_tx: Option<mpsc::Sender<ShimServerMsg>>,
}

impl ShimState {
    fn new(pid: u32) -> Self {
        Self {
            pid,
            meta: None,
            stdout_ring: VecDeque::new(),
            stdout_ring_bytes: 0,
            next_seq: 1,
            stderr_ring: VecDeque::with_capacity(MAX_SHIM_STDERR_LINES),
            exited: false,
            exit_code: None,
            active_client_id: 0,
            active_client_tx: None,
        }
    }

    fn push_stdout(&mut self, line: String) -> (u64, Option<(u64, mpsc::Sender<ShimServerMsg>)>) {
        let seq = self.next_seq;
        self.next_seq = seq.saturating_add(1);
        let len = line.len();
        while self.stdout_ring.len() >= MAX_SHIM_RING_FRAMES
            || self.stdout_ring_bytes.saturating_add(len) > MAX_SHIM_RING_BYTES
        {
            if let Some((_, _, old_len)) = self.stdout_ring.pop_front() {
                self.stdout_ring_bytes = self.stdout_ring_bytes.saturating_sub(old_len);
            } else {
                break;
            }
        }
        self.stdout_ring_bytes = self.stdout_ring_bytes.saturating_add(len);
        self.stdout_ring.push_back((seq, line, len));
        let client = self
            .active_client_tx
            .clone()
            .map(|tx| (self.active_client_id, tx));
        (seq, client)
    }

    fn push_stderr(&mut self, line: String) -> Option<mpsc::Sender<ShimServerMsg>> {
        if self.stderr_ring.len() >= MAX_SHIM_STDERR_LINES {
            self.stderr_ring.pop_front();
        }
        self.stderr_ring.push_back(line);
        self.active_client_tx.clone()
    }

    fn meta_last_shim_seq(&self) -> u64 {
        self.meta
            .as_ref()
            .and_then(|m| m.get("last_shim_seq"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    }

    fn build_attach_snapshot(&self, after_seq: Option<u64>) -> (ShimServerMsg, Vec<(u64, String)>) {
        let start_seq = after_seq.unwrap_or_else(|| self.meta_last_shim_seq());
        let last_seq = self.next_seq.saturating_sub(1);
        let gap = match self.stdout_ring.front() {
            Some((first_seq, _, _)) => *first_seq > start_seq.saturating_add(1),
            None => self.next_seq > start_seq.saturating_add(1),
        };
        let replay: Vec<(u64, String)> = self
            .stdout_ring
            .iter()
            .filter(|(seq, _, _)| *seq > start_seq)
            .map(|(seq, line, _)| (*seq, line.clone()))
            .collect();
        let attached = ShimServerMsg::Attached {
            protocol_version: SHIM_PROTOCOL_VERSION,
            pid: self.pid,
            meta: self.meta.clone(),
            stderr_tail: self.stderr_ring.iter().cloned().collect(),
            exited: self.exited,
            exit_code: self.exit_code,
            last_seq,
            gap,
        };
        (attached, replay)
    }
}

pub async fn run_acp_shim(config: AcpShimConfig) -> Result<(), String> {
    if config.command.trim().is_empty()
        || config.command.chars().any(char::is_control)
        || config.args.iter().any(|a| a.contains('\0'))
    {
        return Err("invalid acp-shim command or args".to_owned());
    }

    let parent = config
        .socket_path
        .parent()
        .ok_or_else(|| "socket path has no parent directory".to_owned())?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create shim socket dir: {e}"))?;
    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("failed to set shim dir permissions: {e}"))?;

    prepare_socket_path(&config.socket_path).await?;
    let listener = UnixListener::bind(&config.socket_path)
        .map_err(|e| format!("failed to bind shim socket: {e}"))?;
    std::fs::set_permissions(&config.socket_path, std::fs::Permissions::from_mode(0o600)).map_err(
        |e| {
            let _ = std::fs::remove_file(&config.socket_path);
            format!("failed to set shim socket permissions: {e}")
        },
    )?;

    let my_uid = std::fs::metadata("/proc/self")
        .map_err(|e| format!("failed to read /proc/self uid: {e}"))?
        .uid();

    let mut cmd = Command::new(config.command.trim());
    cmd.args(&config.args)
        .current_dir(&config.cwd)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            let _ = std::fs::remove_file(&config.socket_path);
            return Err(format!("failed to spawn acp child: {err}"));
        }
    };

    let child_pid = child.id().unwrap_or(0);
    let Some(stdin) = child.stdin.take() else {
        let _ = child.kill().await;
        let _ = std::fs::remove_file(&config.socket_path);
        return Err("missing child stdin".to_owned());
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        let _ = std::fs::remove_file(&config.socket_path);
        return Err("missing child stdout".to_owned());
    };
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill().await;
        let _ = std::fs::remove_file(&config.socket_path);
        return Err("missing child stderr".to_owned());
    };

    let state = Arc::new(Mutex::new(ShimState::new(child_pid)));
    let stdin_arc = Arc::new(Mutex::new(Some(stdin)));
    let (terminate_tx, mut terminate_rx) = mpsc::channel::<()>(1);
    let (exit_tx, mut exit_rx) = tokio::sync::oneshot::channel::<Option<i32>>();

    let (kill_child_tx, kill_child_rx) = tokio::sync::oneshot::channel::<()>();
    let (stdout_eof_tx, stdout_eof_rx) = tokio::sync::oneshot::channel::<()>();
    let mut stdout_eof_rx = Some(stdout_eof_rx);
    spawn_child_stdout_task(stdout, Arc::clone(&state), stdout_eof_tx);
    spawn_child_stderr_task(stderr, Arc::clone(&state));
    let wait_handle = spawn_child_wait_task(child, Arc::clone(&state), exit_tx, kill_child_rx);

    let mut next_client_id = 1_u64;
    let mut exit_grace: Option<std::pin::Pin<Box<tokio::time::Sleep>>> = None;
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();

    let mut terminate_requested = false;
    loop {
        tokio::select! {
            accept_res = listener.accept() => {
                let Ok((stream, _)) = accept_res else {
                    continue;
                };
                let peer_ok = stream
                    .peer_cred()
                    .map(|cred| cred.uid() == my_uid)
                    .unwrap_or(false);
                if !peer_ok {
                    drop(stream);
                    continue;
                }
                let client_id = next_client_id;
                next_client_id = next_client_id.saturating_add(1);
                spawn_client_handler(
                    stream,
                    client_id,
                    Arc::clone(&state),
                    Arc::clone(&stdin_arc),
                    terminate_tx.clone(),
                );
            }
            code_res = &mut exit_rx, if exit_grace.is_none() => {
                let exit_code = code_res.ok().flatten();
                if let Some(eof_rx) = stdout_eof_rx.take() {
                    let _ = tokio::time::timeout(SHIM_STDOUT_DRAIN_TIMEOUT, eof_rx).await;
                }
                let client_tx = {
                    let mut guard = state.lock().await;
                    guard.exited = true;
                    guard.exit_code = exit_code;
                    guard.active_client_tx.clone()
                };
                if let Some(tx) = client_tx {
                    let _ = tokio::time::timeout(
                        SHIM_EXITED_SEND_TIMEOUT,
                        tx.send(ShimServerMsg::Exited { exit_code }),
                    )
                    .await;
                }
                exit_grace = Some(Box::pin(tokio::time::sleep(SHIM_POST_EXIT_GRACE)));
            }
            () = async {
                if let Some(sleep) = exit_grace.as_mut() {
                    sleep.await;
                } else {
                    std::future::pending::<()>().await;
                }
            }, if exit_grace.is_some() => {
                break;
            }
            _ = terminate_rx.recv() => {
                terminate_requested = true;
                break;
            }
            _ = async {
                if let Some(sig) = sigterm.as_mut() {
                    sig.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                terminate_requested = true;
                break;
            }
            _ = async {
                if let Some(sig) = sigint.as_mut() {
                    sig.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                terminate_requested = true;
                break;
            }
        }
    }

    if terminate_requested {
        if let Ok(mut guard) =
            tokio::time::timeout(SHIM_SHUTDOWN_LOCK_TIMEOUT, stdin_arc.lock()).await
        {
            drop(guard.take());
        }
        let _ = kill_child_tx.send(());
        let _ = tokio::time::timeout(Duration::from_secs(1), wait_handle).await;
    }
    let _ = std::fs::remove_file(&config.socket_path);
    Ok(())
}

async fn prepare_socket_path(socket_path: &Path) -> Result<(), String> {
    let meta = match std::fs::symlink_metadata(socket_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("failed to stat existing shim socket: {err}")),
    };
    if !meta.file_type().is_socket() {
        return Err("existing path at shim socket location is not a unix socket".to_owned());
    }
    match UnixStream::connect(socket_path).await {
        Ok(_) => Err("shim socket is already owned by a live process".to_owned()),
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
            ) =>
        {
            std::fs::remove_file(socket_path)
                .map_err(|e| format!("failed to remove stale shim socket: {e}"))
        }
        Err(err) => Err(format!("failed to probe existing shim socket: {err}")),
    }
}

fn spawn_child_stdout_task(
    stdout: tokio::process::ChildStdout,
    state: Arc<Mutex<ShimState>>,
    eof_tx: tokio::sync::oneshot::Sender<()>,
) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::with_capacity(4096);
        loop {
            let Ok(status) =
                read_bounded_line(&mut reader, &mut buf, MAX_INCOMING_LINE_BYTES).await
            else {
                break;
            };
            match status {
                BoundedLine::Eof => break,
                BoundedLine::TooLong => continue,
                BoundedLine::Line => {}
            }
            let line = String::from_utf8_lossy(&buf)
                .trim_end_matches(['\r', '\n'])
                .to_owned();
            if line.is_empty() {
                continue;
            }
            let (seq, client) = {
                let mut guard = state.lock().await;
                guard.push_stdout(line.clone())
            };
            if let Some((cid, tx)) = client {
                if matches!(
                    tx.try_send(ShimServerMsg::Stdout { seq, line }),
                    Err(mpsc::error::TrySendError::Full(_))
                ) {
                    let mut guard = state.lock().await;
                    if guard.active_client_id == cid {
                        guard.active_client_tx = None;
                    }
                }
            }
        }
        let _ = eof_tx.send(());
    });
}

fn spawn_child_stderr_task(stderr: tokio::process::ChildStderr, state: Arc<Mutex<ShimState>>) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut buf = Vec::with_capacity(1024);
        loop {
            let Ok(status) =
                read_bounded_line(&mut reader, &mut buf, MAX_SHIM_STDERR_LINE_BYTES).await
            else {
                break;
            };
            let clean = match status {
                BoundedLine::Eof => break,
                BoundedLine::TooLong => "[stderr line truncated]".to_owned(),
                BoundedLine::Line => {
                    let raw = String::from_utf8_lossy(&buf);
                    redact_sensitive(raw.trim_end_matches(['\r', '\n']))
                }
            };
            let client_tx = {
                let mut guard = state.lock().await;
                guard.push_stderr(clean.clone())
            };
            if let Some(tx) = client_tx {
                let _ = tx.try_send(ShimServerMsg::Stderr { line: clean });
            }
        }
    });
}

fn spawn_child_wait_task(
    mut child: Child,
    state: Arc<Mutex<ShimState>>,
    exit_tx: tokio::sync::oneshot::Sender<Option<i32>>,
    kill_rx: tokio::sync::oneshot::Receiver<()>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let exit_code = tokio::select! {
            res = child.wait() => res.ok().and_then(|s| s.code()),
            _ = kill_rx => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                None
            }
        };
        {
            let mut guard = state.lock().await;
            guard.exited = true;
            guard.exit_code = exit_code;
        }
        let _ = exit_tx.send(exit_code);
    })
}

fn spawn_client_handler(
    stream: UnixStream,
    client_id: u64,
    state: Arc<Mutex<ShimState>>,
    stdin_arc: Arc<Mutex<Option<ChildStdin>>>,
    terminate_tx: mpsc::Sender<()>,
) {
    let (read_half, write_half) = stream.into_split();
    tokio::spawn(async move {
        run_client_loop(
            read_half,
            write_half,
            client_id,
            state,
            stdin_arc,
            terminate_tx,
        )
        .await;
    });
}

async fn run_client_loop(
    read_half: OwnedReadHalf,
    mut write_half: OwnedWriteHalf,
    client_id: u64,
    state: Arc<Mutex<ShimState>>,
    stdin_arc: Arc<Mutex<Option<ChildStdin>>>,
    terminate_tx: mpsc::Sender<()>,
) {
    let mut reader = BufReader::new(read_half);
    let mut buf = Vec::with_capacity(4096);
    let mut writer_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut attached = false;

    loop {
        let Ok(status) = read_bounded_line(&mut reader, &mut buf, MAX_SHIM_CLIENT_LINE_BYTES).await
        else {
            break;
        };
        match status {
            BoundedLine::Eof => break,
            BoundedLine::TooLong => continue,
            BoundedLine::Line => {}
        }
        let line = String::from_utf8_lossy(&buf);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<ShimClientMsg>(trimmed) else {
            continue;
        };
        match msg {
            ShimClientMsg::Attach { after_seq } => {
                if attached {
                    continue;
                }
                let (tx, mut rx) = mpsc::channel::<ShimServerMsg>(SHIM_CLIENT_CHANNEL_CAPACITY);
                let (attached_msg, replay, exited, exit_code) = {
                    let mut guard = state.lock().await;
                    let (snapshot, replay) = guard.build_attach_snapshot(after_seq);
                    guard.active_client_id = client_id;
                    guard.active_client_tx = Some(tx);
                    (snapshot, replay, guard.exited, guard.exit_code)
                };
                attached = true;
                writer_task = Some(tokio::spawn(async move {
                    if write_shim_msg(&mut write_half, &attached_msg)
                        .await
                        .is_err()
                    {
                        return;
                    }
                    for (seq, stdout_line) in replay {
                        if write_shim_msg(
                            &mut write_half,
                            &ShimServerMsg::Stdout {
                                seq,
                                line: stdout_line,
                            },
                        )
                        .await
                        .is_err()
                        {
                            return;
                        }
                    }
                    if exited
                        && write_shim_msg(&mut write_half, &ShimServerMsg::Exited { exit_code })
                            .await
                            .is_err()
                    {
                        return;
                    }
                    while let Some(out_msg) = rx.recv().await {
                        if write_shim_msg(&mut write_half, &out_msg).await.is_err() {
                            break;
                        }
                    }
                }));
                break;
            }
            ShimClientMsg::Stdin { .. } | ShimClientMsg::SetMeta { .. } => {}
            ShimClientMsg::Terminate => {
                let _ = terminate_tx.try_send(());
                return;
            }
        }
    }

    if !attached {
        return;
    }

    loop {
        let Ok(status) = read_bounded_line(&mut reader, &mut buf, MAX_SHIM_CLIENT_LINE_BYTES).await
        else {
            break;
        };
        match status {
            BoundedLine::Eof => break,
            BoundedLine::TooLong => continue,
            BoundedLine::Line => {}
        }
        let line = String::from_utf8_lossy(&buf);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<ShimClientMsg>(trimmed) else {
            continue;
        };
        let is_active = {
            let guard = state.lock().await;
            guard.active_client_id == client_id
        };
        if !is_active {
            break;
        }
        match msg {
            ShimClientMsg::Stdin { line } => {
                let Ok(mut guard) =
                    tokio::time::timeout(SHIM_STDIN_WRITE_TIMEOUT, stdin_arc.lock()).await
                else {
                    break;
                };
                if let Some(child_stdin) = guard.as_mut() {
                    let mut bytes = line.into_bytes();
                    bytes.push(b'\n');
                    let write_res = tokio::time::timeout(SHIM_STDIN_WRITE_TIMEOUT, async {
                        child_stdin.write_all(&bytes).await?;
                        child_stdin.flush().await
                    })
                    .await;
                    if !matches!(write_res, Ok(Ok(()))) {
                        break;
                    }
                }
            }
            ShimClientMsg::SetMeta { meta } => {
                let size = serde_json::to_string(&meta)
                    .map(|s| s.len())
                    .unwrap_or(usize::MAX);
                if size <= MAX_SHIM_META_BYTES {
                    let mut guard = state.lock().await;
                    if guard.active_client_id == client_id {
                        guard.meta = Some(meta);
                    }
                } else {
                    eprintln!("acp-shim: ignoring oversized SetMeta ({size} bytes)");
                }
            }
            ShimClientMsg::Terminate => {
                let _ = terminate_tx.try_send(());
                break;
            }
            ShimClientMsg::Attach { .. } => {}
        }
    }

    {
        let mut guard = state.lock().await;
        if guard.active_client_id == client_id {
            guard.active_client_tx = None;
        }
    }
    if let Some(task) = writer_task {
        task.abort();
    }
}

pub async fn write_shim_msg<W, T>(writer: &mut W, msg: &T) -> Result<(), String>
where
    W: AsyncWriteExt + Unpin,
    T: Serialize,
{
    let mut line = serde_json::to_string(msg).map_err(|e| e.to_string())?;
    line.push('\n');
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    writer.flush().await.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    use uuid::Uuid;

    #[test]
    fn shim_state_ring_overflow_and_snapshot_gap() {
        let mut state = ShimState::new(42);
        let (empty_msg, empty_replay) = state.build_attach_snapshot(None);
        assert!(empty_replay.is_empty());
        assert!(matches!(
            empty_msg,
            ShimServerMsg::Attached {
                pid: 42,
                gap: false,
                last_seq: 0,
                ..
            }
        ));

        for i in 0..=MAX_SHIM_RING_FRAMES {
            let _ = state.push_stdout(format!("line-{i}"));
        }
        let (snap_gap, replay_gap) = state.build_attach_snapshot(Some(0));
        assert!(matches!(
            snap_gap,
            ShimServerMsg::Attached { gap: true, .. }
        ));
        assert_eq!(replay_gap.len(), MAX_SHIM_RING_FRAMES);

        state.meta = Some(serde_json::json!({ "last_shim_seq": MAX_SHIM_RING_FRAMES as u64 }));
        assert_eq!(state.meta_last_shim_seq(), MAX_SHIM_RING_FRAMES as u64);
        let (snap_tail, replay_tail) = state.build_attach_snapshot(None);
        assert!(matches!(
            snap_tail,
            ShimServerMsg::Attached { gap: false, .. }
        ));
        assert_eq!(replay_tail.len(), 1);

        for i in 0..=MAX_SHIM_STDERR_LINES {
            let _ = state.push_stderr(format!("err-{i}"));
        }
        assert_eq!(state.stderr_ring.len(), MAX_SHIM_STDERR_LINES);
    }

    #[tokio::test]
    async fn run_acp_shim_validates_config_and_roundtrips_socket(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut buf = Vec::new();
        write_shim_msg(&mut buf, &ShimClientMsg::Terminate).await?;
        let written = String::from_utf8(buf)?;
        assert!(written.contains("terminate") && written.ends_with('\n'));

        let dir = std::env::temp_dir().join(format!("cockpit-shim-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        let sock = dir.join("shim.sock");

        let bad_empty = AcpShimConfig {
            socket_path: sock.clone(),
            cwd: dir.clone(),
            command: "   ".to_owned(),
            args: vec![],
        };
        assert!(run_acp_shim(bad_empty).await.is_err());

        let bad_nul = AcpShimConfig {
            socket_path: sock.clone(),
            cwd: dir.clone(),
            command: "sh".to_owned(),
            args: vec!["a\0b".to_owned()],
        };
        assert!(run_acp_shim(bad_nul).await.is_err());

        let cfg = AcpShimConfig {
            socket_path: sock.clone(),
            cwd: dir.clone(),
            command: "sh".to_owned(),
            args: vec!["-c".to_owned(), "echo stderr-line >&2; cat".to_owned()],
        };
        let shim_task = tokio::spawn(run_acp_shim(cfg));

        let mut connected = None;
        for _ in 0..50 {
            if let Ok(stream) = UnixStream::connect(&sock).await {
                connected = Some(stream);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let stream = connected.ok_or("failed to connect to acp shim socket")?;
        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        let mut line_buf = Vec::new();

        write_shim_msg(&mut write_half, &ShimClientMsg::Attach { after_seq: None }).await?;
        let status =
            read_bounded_line(&mut reader, &mut line_buf, MAX_SHIM_SERVER_LINE_BYTES).await?;
        assert!(matches!(status, BoundedLine::Line));
        let attached: ShimServerMsg = serde_json::from_slice(&line_buf)?;
        assert!(matches!(attached, ShimServerMsg::Attached { .. }));
        let mut saw_stderr = matches!(
            &attached,
            ShimServerMsg::Attached { stderr_tail, .. }
                if stderr_tail.iter().any(|l| l == "stderr-line")
        );

        write_shim_msg(
            &mut write_half,
            &ShimClientMsg::SetMeta {
                meta: serde_json::json!({ "last_shim_seq": 0 }),
            },
        )
        .await?;
        write_shim_msg(
            &mut write_half,
            &ShimClientMsg::Stdin {
                line: "hello-shim".to_owned(),
            },
        )
        .await?;
        write_half.flush().await?;

        let mut saw_stdout = false;
        for _ in 0..10 {
            let st = tokio::time::timeout(
                Duration::from_secs(2),
                read_bounded_line(&mut reader, &mut line_buf, MAX_SHIM_SERVER_LINE_BYTES),
            )
            .await??;
            if !matches!(st, BoundedLine::Line) {
                break;
            }
            let msg: ShimServerMsg = serde_json::from_slice(&line_buf)?;
            match msg {
                ShimServerMsg::Stdout { line, .. } if line == "hello-shim" => saw_stdout = true,
                ShimServerMsg::Stderr { line } if line == "stderr-line" => saw_stderr = true,
                _ => {}
            }
            if saw_stdout && saw_stderr {
                break;
            }
        }
        assert!(saw_stdout);
        assert!(saw_stderr);

        write_shim_msg(&mut write_half, &ShimClientMsg::Terminate).await?;
        let shim_res = tokio::time::timeout(Duration::from_secs(5), shim_task).await??;
        assert!(shim_res.is_ok(), "unexpected shim error: {shim_res:?}");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
