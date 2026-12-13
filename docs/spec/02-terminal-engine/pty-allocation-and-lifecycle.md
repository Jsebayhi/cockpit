# PTY Allocation and Lifecycle

## Purpose
This document specifies the creation, management, and supervision of POSIX pseudo-terminals (PTY) and their associated child processes.

## Core Concepts
The system MUST allocate a master/slave PTY pair for interactive processes. The master end connects to the Cockpit daemon. The slave end connects to the child process standard input, output, and error streams.

## Allocation
When creating a new Execution Session, the system SHALL request a new PTY from the operating system. The system MUST set the `O_NOCTTY` flag when opening the master device to prevent it from becoming the controlling terminal of the daemon.

## Child Process Supervision
The daemon MUST fork a new child process. After the fork, the child process MUST call `setsid()` to create a new session and process group. The child process MUST open the slave PTY device and acquire it as its controlling terminal. The child process MUST duplicate the slave file descriptor to `stdin` (0), `stdout` (1), and `stderr` (2). The child process SHALL then execute the requested command.

## Signal Handling
The supervising daemon MUST monitor the child process.
*   **SIGCHLD**: The daemon MUST register a signal handler for `SIGCHLD`. When the child process exits, the daemon MUST harvest the exit code using `waitpid()` and transition the Execution Session state.
*   **SIGTERM / SIGKILL**: When a user requests termination, the daemon SHALL send `SIGTERM` to the child's process group. If the process does not exit within a defined timeout (e.g., 5 seconds), the daemon SHALL send `SIGKILL`.
*   **SIGHUP**: If the daemon shuts down, it SHOULD send `SIGHUP` to the controlling terminals of all child processes.

## Data Schema

### PtyConfig Object
*   **rows** (integer): The initial number of rows in the terminal.
*   **columns** (integer): The initial number of columns in the terminal.
*   **term_env** (string): The value for the `TERM` environment variable (e.g., "xterm-256color").

### JSON Example
```json
{
  "rows": 24,
  "columns": 80,
  "term_env": "xterm-256color"
}
```
