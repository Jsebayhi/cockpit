//! Mosh-style server-side VT100 burst coalescer for PTY WebSocket streams.
//!
//! Normal interactive keystrokes pass through at 0 ms latency. When a `SIGWINCH`
//! reflow or large history dump spikes throughput above 24 KiB within 30 ms,
//! intermediate frames are absorbed in memory and emitted as clean ~3 KiB
//! viewport snapshots at 30 Hz until the burst subsides.

use std::time::{Duration, Instant};

const BURST_WINDOW: Duration = Duration::from_millis(30);
const BURST_THRESHOLD_BYTES: usize = 24 * 1024;
const QUIET_EXIT: Duration = Duration::from_millis(120);
const HIGH_CHUNK_BYTES: usize = 4096;

/// Adaptive VT100 burst coalescer sitting between `AttachedPty` and WebSocket.
pub struct VtBurstCoalescer {
    parser: vt100::Parser,
    coalescing: bool,
    dirty: bool,
    window_start: Instant,
    window_bytes: usize,
    last_burst_at: Instant,
}

impl VtBurstCoalescer {
    /// Creates a new coalescer tracking `(cols, rows)` with zero local scrollback.
    #[must_use]
    pub fn new(cols: u16, rows: u16) -> Self {
        let now = Instant::now();
        Self {
            parser: vt100::Parser::new(rows, cols, 0),
            coalescing: false,
            dirty: false,
            window_start: now,
            window_bytes: 0,
            last_burst_at: now,
        }
    }

    /// Updates tracked viewport dimensions and arms burst coalescing for `SIGWINCH` reflows.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.parser.set_size(rows, cols);
        self.arm_post_resize();
    }

    /// Arms burst coalescing immediately after a tmux resize.
    pub fn arm_post_resize(&mut self) {
        let now = Instant::now();
        self.coalescing = true;
        self.dirty = false;
        self.window_start = now;
        self.window_bytes = 0;
        self.last_burst_at = now;
    }

    #[must_use]
    pub const fn is_coalescing(&self) -> bool {
        self.coalescing
    }

    /// Feeds raw PTY bytes into the VT100 model; returns bytes to forward immediately
    /// in passthrough mode, or `None` while coalescing a burst.
    pub fn ingest(&mut self, bytes: &[u8], now: Instant) -> Option<Vec<u8>> {
        self.parser.process(bytes);

        if now.saturating_duration_since(self.window_start) > BURST_WINDOW {
            self.window_start = now;
            self.window_bytes = 0;
        }
        self.window_bytes = self.window_bytes.saturating_add(bytes.len());

        if !self.coalescing {
            if self.window_bytes >= BURST_THRESHOLD_BYTES {
                self.coalescing = true;
                self.dirty = true;
                self.last_burst_at = now;
                return None;
            }
            return Some(bytes.to_vec());
        }

        self.dirty = true;
        if bytes.len() >= HIGH_CHUNK_BYTES || self.window_bytes >= BURST_THRESHOLD_BYTES {
            self.last_burst_at = now;
        }
        None
    }

    /// Emits a compact viewport snapshot during a burst and exits coalescing once quiet.
    pub fn tick(&mut self, now: Instant) -> Option<Vec<u8>> {
        if !self.coalescing {
            return None;
        }
        let quiet = now.saturating_duration_since(self.last_burst_at) >= QUIET_EXIT;
        if self.dirty {
            self.dirty = false;
            let state = self.parser.screen().state_formatted();
            let mut frame = Vec::with_capacity(state.len().saturating_add(4));
            frame.extend_from_slice(b"\x1b[3J");
            frame.extend_from_slice(&state);
            if quiet {
                self.coalescing = false;
            }
            return Some(frame);
        }
        if quiet {
            self.coalescing = false;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_writes_pass_through_immediately() {
        let mut c = VtBurstCoalescer::new(80, 24);
        let now = Instant::now();
        let out = c.ingest(b"hello world\r\n", now);
        assert_eq!(out.as_deref(), Some(b"hello world\r\n".as_slice()));
        assert!(!c.is_coalescing());
        assert!(c.tick(now).is_none());
    }

    #[test]
    fn large_burst_coalesces_into_single_snapshot_and_recovers() {
        let mut c = VtBurstCoalescer::new(40, 12);
        let t0 = Instant::now();
        let burst = vec![b'A'; 32 * 1024];
        assert!(c.ingest(&burst, t0).is_none());
        assert!(c.is_coalescing());

        let snap = c.tick(t0 + Duration::from_millis(33));
        assert!(snap.is_some());
        if let Some(frame) = snap {
            assert!(frame.len() < 4096);
            assert!(frame.starts_with(b"\x1b[3J"));
        }

        // Still coalescing until QUIET_EXIT elapses, then returns to passthrough.
        let _ = c.tick(t0 + QUIET_EXIT + Duration::from_millis(10));
        assert!(!c.is_coalescing());
        let after = c.ingest(b"ok", t0 + QUIET_EXIT + Duration::from_millis(20));
        assert_eq!(after.as_deref(), Some(b"ok".as_slice()));
    }
}
