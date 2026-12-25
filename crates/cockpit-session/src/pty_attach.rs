//! Full-duplex POSIX PTY bridge attaching a thin `tmux attach-session` client.
//!
//! Dropping `AttachedPty` terminates ONLY the thin `tmux attach-session` client;
//! the backing `tmux` server and user shell / AI CLI processes remain alive untouched.

use std::io::{Read, Write};
use std::path::Path;

use cockpit_core::{SessionId, ViewportGeometry};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

use crate::SessionRuntimeError;

/// Active PTY attachment to a private-socket `tmux` session.
pub struct AttachedPty {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    reader: Option<Box<dyn Read + Send>>,
    child: Box<dyn Child + Send + Sync>,
}

impl AttachedPty {
    /// Spawns `tmux -S <socket> attach-session -t <target>` inside a fresh POSIX PTY.
    pub fn spawn_tmux_attach(
        socket_path: &Path,
        session_id: SessionId,
        geometry: ViewportGeometry,
    ) -> Result<Self, SessionRuntimeError> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: geometry.rows(),
                cols: geometry.cols(),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| SessionRuntimeError::Backend(format!("openpty failed: {err}")))?;

        let mut cmd = CommandBuilder::new("tmux");
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy().starts_with("COCKPIT_") {
                cmd.env_remove(&k);
            }
        }
        cmd.arg("-S");
        cmd.arg(socket_path);
        cmd.arg("-f");
        cmd.arg("/dev/null");
        cmd.arg("attach-session");
        cmd.arg("-t");
        cmd.arg(session_id.tmux_name());
        cmd.env("TERM", "xterm-256color");

        let child = pair.slave.spawn_command(cmd).map_err(|err| {
            SessionRuntimeError::Backend(format!("spawn tmux attach failed: {err}"))
        })?;

        drop(pair.slave);

        let reader = pair.master.try_clone_reader().map_err(|err| {
            SessionRuntimeError::Backend(format!("clone pty reader failed: {err}"))
        })?;
        let writer = pair.master.take_writer().map_err(|err| {
            SessionRuntimeError::Backend(format!("take pty writer failed: {err}"))
        })?;

        Ok(Self {
            master: pair.master,
            writer,
            reader: Some(reader),
            child,
        })
    }

    /// Takes the blocking PTY reader once so it can be pumped on a dedicated thread.
    pub fn take_reader(&mut self) -> Option<Box<dyn Read + Send>> {
        self.reader.take()
    }

    /// Writes raw user input bytes to the PTY master.
    pub fn write_all(&mut self, data: &[u8]) -> Result<(), SessionRuntimeError> {
        self.writer
            .write_all(data)
            .and_then(|()| self.writer.flush())
            .map_err(|err| SessionRuntimeError::Backend(format!("pty write failed: {err}")))
    }

    /// Applies a `TIOCSWINSZ` resize to the PTY master.
    pub fn resize(&self, geometry: ViewportGeometry) -> Result<(), SessionRuntimeError> {
        self.master
            .resize(PtySize {
                rows: geometry.rows(),
                cols: geometry.cols(),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| SessionRuntimeError::Backend(format!("pty resize failed: {err}")))
    }
}

impl Drop for AttachedPty {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
