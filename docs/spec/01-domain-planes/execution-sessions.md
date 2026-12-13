# Execution Sessions

## Purpose
This document specifies the lifecycle, states, and persistence of Headless PTY compute sessions.

## Core Concepts
An Execution Session represents a running compute instance. The system SHALL decouple the compute lifecycle from the user interface. A user MUST be able to close the client without terminating the underlying execution.

## State Machine
An Execution Session MUST be in one of the following states:

*   **INIT**: The system is allocating resources and the PTY master/slave pair.
*   **RUNNING**: The primary child process is executing. The PTY is accepting input and producing output.
*   **PAUSED**: The system has suspended the process group (SIGSTOP).
*   **TERMINATING**: The system sent a termination signal (SIGTERM) and is waiting for the process to exit.
*   **TERMINATED**: The child process exited normally or due to a signal.
*   **CRASHED**: The supervising daemon lost contact with the child process unexpectedly.

## Crash Isolation
The system MUST isolate execution failures. The crash of one Execution Session SHALL NOT affect other running sessions. The supervising daemon MUST catch unexpected termination and transition the session to the **CRASHED** state. The system MUST retain the final PTY output buffer for user inspection.

## Persistence
Execution Sessions MUST persist across client disconnects. The system SHALL use a daemon architecture to supervise child processes.

## Data Schema

### ExecutionSession Object
*   **id** (string): A unique UUID for the session.
*   **state** (string): The current state (INIT, RUNNING, PAUSED, TERMINATING, TERMINATED, CRASHED).
*   **pid** (integer): The process ID of the primary child process.
*   **working_directory** (string): The absolute path where the process started.
*   **command** (array of strings): The executable and its arguments.
*   **environment** (object): Key-value pairs of environment variables.
*   **created_at** (string): ISO 8601 timestamp of creation.
*   **exited_at** (string, optional): ISO 8601 timestamp of termination.
*   **exit_code** (integer, optional): Process exit code (0 for success, non-zero for error).
*   **exit_signal** (string, optional): Terminating signal name (for example: `"SIGKILL"`, `"SIGTERM"`).

### JSON Example
```json
{
  "id": "sess-a1b2c3d4",
  "state": "TERMINATED",
  "pid": 10452,
  "working_directory": "/home/user/project",
  "command": ["npm", "run", "dev"],
  "environment": {
    "NODE_ENV": "development",
    "PORT": "3000"
  },
  "created_at": "2026-12-01T10:00:00Z",
  "exited_at": "2026-12-01T10:30:00Z",
  "exit_code": 0,
  "exit_signal": null
}
```
