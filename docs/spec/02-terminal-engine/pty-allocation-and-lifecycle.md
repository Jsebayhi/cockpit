# PTY Allocation and Lifecycle

> **SUPERSEDING ARCHITECTURAL CONTRACT (NORTH_STAR.md):**
> `cockpitd` SHALL NOT own long-lived user shell/agent processes directly via raw `forkpty()` or `waitpid(-pid)`. All `ExecutionSession` instances SHALL be hosted inside Cockpit's private `tmux` server (`tmux -S $XDG_RUNTIME_DIR/cockpit/tmux.sock -f /dev/null`, asserting `tmux >= 3.2`, configured with `prefix None`, `status off`, `mouse on`, `extended-keys on`, `allow-passthrough on`). Control operations use deterministic `tmux` CLI commands; data streaming attaches a thin PTY client. Daemon restarts MUST NOT terminate running sessions. Resize events MUST be gated by the single-writer `ViewportLease` in `cockpit-core`.

## 1. Purpose
This document specifies the creation, management, and supervision of POSIX pseudo-terminals (PTY) and their associated child processes.

## 2. Core Concepts
The system MUST allocate a master and slave PTY pair for interactive processes. The master end connects to the Cockpit daemon. The slave end connects to the child process standard input, output, and error streams.

## 3. Allocation
When creating a new Execution Session, the system SHALL request a new PTY from the operating system:
*   The system MUST set both `O_NOCTTY` and `O_CLOEXEC` flags when opening the master device (`posix_openpt(O_RDWR | O_NOCTTY | O_CLOEXEC)`).
*   `O_NOCTTY` prevents the terminal from becoming the controlling terminal of the daemon.
*   `O_CLOEXEC` guarantees that the master descriptor closes automatically during child `execvp()` execution, preventing descriptor leakage.
*   The system MUST call `grantpt()` and `unlockpt()` before opening the slave device.

## 4. Child Process Supervision
The daemon MUST fork a new child process:
*   **Subreaper Registration:** At daemon startup, the daemon process MUST register as a subreaper via `prctl(PR_SET_CHILD_SUBREAPER, 1)`. This ensures any orphaned background processes spawned by terminal sessions reparent to the Cockpit daemon instead of PID 1 (init), enabling deterministic process-tree tracking and complete reaping.
*   **Process Session & Controlling Terminal:** After the fork, the child process MUST call `setsid()` to establish a new session and process group.
*   The child process MUST open the slave PTY device and acquire it as its controlling terminal using `ioctl(slave_fd, TIOCSCTTY, 0)`.
*   The child process MUST duplicate the slave file descriptor to `stdin` (0), `stdout` (1), and `stderr` (2).
*   The child process MUST close all other open file descriptors inherited from the parent process before calling `execvp`.
*   **Environment Sanitization & Secret Scrubbing:** The child process MUST NOT inherit raw parent daemon environment variables. The daemon MUST sanitize the environment table before `execvp`:
    *   Strip all `COCKPIT_*` variables (including `COCKPIT_SESSION_SECRET`, auth tokens, internal ports).
    *   Strip cloud/mesh credentials (including Tailscale auth keys, internal API keys).
    *   Retain only standard user variables: `PATH`, `USER`, `HOME`, `SHELL`, `TERM`, `LANG`, `XDG_*`.
    *   Inject session identifier: `COCKPIT_SESSION_ID=<id>`.
*   The child process SHALL then execute the configured command.

## 5. Signal Handling and Process Tree Reaping
The supervising daemon MUST monitor the child process:
*   **SIGCHLD:** The daemon MUST register a signal handler for `SIGCHLD`. When the child process exits, the daemon MUST harvest the exit status using `waitpid(-pid, &status, WNOHANG)`. The daemon records both the exit code and any terminating signal name.
*   **SIGTERM / SIGKILL Process Tree Reaping:** When a user requests session termination, the daemon SHALL send `SIGTERM` to the child's negative process group (`-pid`). The daemon MUST also traverse all reparented descendants associated with the session and signal them. If any processes remain alive after 5 seconds, the daemon SHALL send `SIGKILL`.
*   **SIGHUP:** If the daemon shuts down, it SHOULD send `SIGHUP` to the controlling terminals of all child processes.

## 6. Data Schema

### 6.1 PtyConfig Schema
*   **rows** (integer): Initial number of rows in the terminal.
*   **columns** (integer): Initial number of columns in the terminal.
*   **term_env** (string): Value for the `TERM` environment variable (for example: `"xterm-256color"`).

### 6.2 JSON Example
```json
{
  "rows": 24,
  "columns": 80,
  "term_env": "xterm-256color"
}
```
