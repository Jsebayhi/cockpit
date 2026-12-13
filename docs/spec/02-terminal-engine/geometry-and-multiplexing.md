# Geometry and Multiplexing

## 1. Purpose
This document specifies how terminal geometries are managed across different client form factors and how a single Execution Session supports concurrent multi-device viewing without terminal distortion.

## 2. Core Concepts
A single Execution Session MUST support concurrent viewing from multiple clients (for example: a primary desktop workstation and a nomadic mobile phone). The system SHALL decouple the physical PTY geometry from logical client viewport geometries.

## 3. Multiplexed Viewing Model
When multiple clients attach to the same Execution Session:
*   The daemon MUST broadcast all PTY output frames to all connected and subscribed clients.
*   Input keystrokes from any attached client MUST be forwarded to the PTY master device.
*   The daemon maintains an active client registry tracking client types and requested viewports.

---

## 4. Geometry Decoupling & Authoritative Viewport Policy

The system SHALL NOT apply a naive smallest-fit policy that crushes large displays.

### 4.1 Authoritative Desktop Viewport
*   The primary connected desktop client SHALL act as the Authoritative Geometry Controller.
*   The daemon applies the desktop client's row and column dimensions directly to the physical PTY device using the `TIOCSWINSZ` ioctl.
*   The operating system kernel dispatches `SIGWINCH` to the child process only when the authoritative viewport changes.

### 4.2 Mobile Virtual Windowing & 2D Touch Panning
*   Secondary satellite clients (for example: mobile phones with 42x28 displays) SHALL NOT resize the physical PTY.
*   The mobile client emulates a virtual viewing window into the larger authoritative terminal grid (for example: 160x48).
*   The mobile client provides smooth 2D touch panning, allowing the developer to scroll around the active terminal grid without disrupting the running command.
*   Opening or closing the mobile soft keyboard SHALL NOT transmit physical resize events to the PTY. This completely eliminates `SIGWINCH` storm corruption.

### 4.3 Client Authority Handoff
*   If no desktop client is connected, the newest active mobile client becomes the authoritative controller.
*   When a desktop client connects, it automatically reclaims authoritative geometry control.

---

## 5. Data Schema

### 5.1 GeometryState Schema
*   **session_id** (string): UUID of the Execution Session.
*   **active_pty_columns** (integer): Active column count applied to the kernel PTY.
*   **active_pty_rows** (integer): Active row count applied to the kernel PTY.
*   **authoritative_client_id** (integer): Identifier of the active authoritative client.
*   **connected_clients** (array of ClientGeometry Objects): All attached viewports.

### 5.2 ClientGeometry Schema
*   **client_id** (integer, unsigned 32-bit): Unique numeric identifier for the client connection.
*   **client_type** (string, enum: `"desktop"`, `"mobile"`, `"tablet"`, `"web"`).
*   **requested_columns** (integer): Column capacity of this client.
*   **requested_rows** (integer): Row capacity of this client.
*   **is_authoritative** (boolean): True if this client dictates the physical PTY geometry.

### 5.3 JSON Example
```json
{
  "session_id": "sess-01HN8XZQ4M9R2K8T7V1B5P0D3E",
  "active_pty_columns": 160,
  "active_pty_rows": 48,
  "authoritative_client_id": 1,
  "connected_clients": [
    {
      "client_id": 1,
      "client_type": "desktop",
      "requested_columns": 160,
      "requested_rows": 48,
      "is_authoritative": true
    },
    {
      "client_id": 2,
      "client_type": "mobile",
      "requested_columns": 42,
      "requested_rows": 28,
      "is_authoritative": false
    }
  ]
}
```
