# Geometry and Multiplexing

## Purpose
This document specifies how terminal geometries are managed across different client form factors and how a single Execution Session supports multiple viewing windows.

## Core Concepts
A single Execution Session MUST support concurrent viewing from multiple clients (e.g., a desktop window and a mobile device). The system SHALL decouple the physical PTY geometry from the logical client view geometry.

## Multiplexed Windows
When multiple clients connect to the same Execution Session, they form a multiplexed view. The daemon MUST broadcast all PTY output to all connected and subscribed clients. Input from any client MUST be forwarded to the PTY master device.

## Geometry Decoupling
The PTY device requires a single active geometry (rows and columns). If clients have different screen sizes, the system MUST enforce a geometry policy.

### Smallest-Fit Policy
The daemon SHOULD implement a smallest-fit policy. The active PTY geometry MUST be set to the minimum rows and minimum columns across all currently connected clients. This ensures that no client receives output that exceeds its viewable area.

## SIGWINCH Isolation
The daemon MUST intercept and manage all resize events. The daemon SHALL update the underlying PTY geometry via the `TIOCSWINSZ` ioctl. This action causes the OS to send a `SIGWINCH` signal to the child process.

The system MUST isolate mobile client rotations or resizes from disrupting the desktop experience unnecessarily. The daemon MAY throttle resize events if clients change geometry rapidly.

## Data Schema

### GeometryState Object
*   **session_id** (string): The UUID of the Execution Session.
*   **active_pty_columns** (integer): The current column count applied to the PTY.
*   **active_pty_rows** (integer): The current row count applied to the PTY.
*   **connected_clients** (array of ClientGeometry Objects): The list of connected views.

### ClientGeometry Object
*   **client_id** (string): A unique UUID for the connected client view.
*   **requested_columns** (integer): The column capacity of this specific client.
*   **requested_rows** (integer): The row capacity of this specific client.

### JSON Example
```json
{
  "session_id": "sess-a1b2c3d4",
  "active_pty_columns": 80,
  "active_pty_rows": 24,
  "connected_clients": [
    {
      "client_id": "client-desktop",
      "requested_columns": 120,
      "requested_rows": 40
    },
    {
      "client_id": "client-mobile",
      "requested_columns": 80,
      "requested_rows": 24
    }
  ]
}
```
