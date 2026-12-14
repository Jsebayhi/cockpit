# Multi-Socket Listeners Specification

*   **System Component:** `network-ingress / multi-socket-listeners`
*   **Document Status:** Approved Specification
*   **Specification Standard:** ASD-STE100 Compliant

---

## 1. Purpose and Scope

This document specifies the multi-socket network listener architecture for Cockpit vNext.
The network subsystem delivers direct ingress without VPN dependencies.
The daemon binds independent sockets across loopback, overlay, and local physical interfaces.
The host daemon toggles individual listeners at runtime without restarting the process.

---

## 2. Normative Terminology

The key words MUST, MUST NOT, REQUIRED, SHALL, SHALL NOT, SHOULD, SHOULD NOT, RECOMMENDED, MAY, and OPTIONAL in this document follow RFC 2119.

*   **Loopback Listener:** A socket bound strictly to `127.0.0.1` or `::1`.
*   **Tailscale CGNAT Listener:** A socket bound to an interface address within `100.64.0.0/10`.
*   **Home LAN Listener:** A socket bound to private IPv4 subnets or `0.0.0.0`.
*   **Listener Manager:** The daemon subsystem that creates, monitors, and closes network sockets.
*   **Drain Period:** The time window allowed for active HTTP connections to complete before socket termination.

---

## 3. Network Interface Binding Model

The daemon SHALL maintain independent socket listeners for distinct network zones.
Each listener operates with its own lifecycle, access policies, and authentication profiles.

### 3.1 Supported Interface Profiles
*   **Loopback Profile:**
    *   **Binding Address:** `127.0.0.1` (IPv4) and `::1` (IPv6).
    *   **Default State:** Enabled at daemon boot.
    *   **Lifecycle:** Immutable. The daemon SHALL NOT allow disabling the loopback listener.
    *   **Security Context:** Secure Context (Chromium localhost exception).
*   **Tailscale CGNAT Profile:**
    *   **Binding Address:** Discovered IP address within `100.64.0.0/10`.
    *   **Interface Match:** Virtual network adapter matching `tailscale*` or `utun*`.
    *   **Default State:** Enabled when a Tailscale interface exists.
    *   **Security Context:** Authenticated point-to-point mesh traffic.
*   **Home LAN Profile:**
    *   **Binding Address:** Discovered private IP (`192.168.0.0/16`, `10.0.0.0/8`, `172.16.0.0/12`) or wildcard `0.0.0.0`.
    *   **Default State:** Disabled at daemon boot.
    *   **Lifecycle:** Requires explicit user activation via desktop UI or loopback API call.
    *   **Security Context:** Local domestic network. Requires ephemeral pairing protocol.
*   **UNIX Domain Socket Profile (Desktop IPC):**
    *   **Socket Path:** `$XDG_RUNTIME_DIR/cockpit/pty.sock`.
    *   **Default State:** Enabled when running desktop Electron shell or CLI IPC.
    *   **Permissions:** File mode `0600` (readable/writable strictly by the current user UID).
    *   **Stale Socket Unlinking (`EADDRINUSE` Deadlock Defense):**
        *   Before calling `bind()`, the daemon MUST test whether an existing socket file is active by attempting a non-blocking `connect()` with a 50ms timeout.
        *   If `connect()` succeeds, another daemon instance is running; the daemon MUST fail fast with `ERR_DAEMON_ALREADY_RUNNING`.
        *   If `connect()` fails with `ECONNREFUSED` or timeout, the socket is dead; the daemon MUST safely `unlink()` the stale socket file before binding.

### 3.2 Port Allocation Strategy
*   The daemon SHALL accept a preferred base port (`DEFAULT_PORT = 4040`).
*   All enabled listeners SHOULD bind to the same port number across interfaces.
*   If a specific interface experiences port collision, the listener manager SHALL return a descriptive error.
*   The listener manager SHALL NOT crash the daemon when a socket bind operation fails.

---

## 4. Live Runtime Socket Toggling

The daemon SHALL add and remove socket listeners without restarting the core process.
Active terminal sessions, editor buffers, and web previews MUST continue operating during socket reconfiguration.

### 4.1 Listener Activation Sequence
1.  The client transmits a socket activation request over the authenticated loopback or admin channel.
2.  The listener manager inspects host network interfaces to verify target IP availability.
3.  If the listener is currently in the `draining` state, the manager SHALL reject the activation request until draining finishes.
4.  The listener manager instantiates a non-blocking TCP socket (`SO_REUSEADDR` enabled, `SO_REUSEPORT` strictly prohibited to prevent port hijacking).
5.  The listener manager binds the socket to the requested IP and port.
6.  The listener manager attaches the new socket to the async Tokio HTTP runtime.
7.  The listener manager broadcasts the updated listener state to all connected clients.

### 4.2 Listener Deactivation and Drain Sequence
1.  The client transmits a socket deactivation request for a target listener ID.
2.  The listener manager ceases accepting new TCP connections on that specific socket.
3.  The listener manager broadcasts a shutdown warning frame over active WebSockets on that listener.
4.  The listener manager enters a graceful drain period (`DEFAULT_DRAIN_TIMEOUT = 5000ms`).
5.  Active HTTP requests finish transmission within the drain period.
6.  The listener manager closes the socket file descriptor after the drain period expires.
7.  Sockets on other interfaces continue processing traffic without interruption.

---

## 5. Interface Discovery Engine

The daemon SHALL dynamically discover available network interfaces on the host system.

### 5.1 Discovery Rules
*   The engine SHALL scan active network interfaces every 10 seconds.
*   The engine SHALL listen to kernel route netlink events on Linux systems.
*   The engine SHALL detect when Tailscale joins or leaves the host machine.
*   The engine SHALL categorize interfaces into `loopback`, `tailscale`, `lan`, or `public`.
*   The engine MUST ignore public non-RFC1918 interfaces unless explicitly configured.

---

## 6. HTTP API Specification

### 6.1 List Active Listeners
*   **Method:** `GET`
*   **Path:** `/_cockpit/api/network/listeners`
*   **Headers:**
    *   `Authorization: Bearer <token>` or valid session cookie.
*   **Response Status:** `200 OK`

```json
{
  "listeners": [
    {
      "id": "listener-loopback",
      "profile": "loopback",
      "ip": "127.0.0.1",
      "port": 4040,
      "state": "active",
      "active_connections": 3,
      "bytes_received": 1048576,
      "bytes_sent": 4194304
    },
    {
      "id": "listener-tailscale",
      "profile": "tailscale",
      "ip": "100.85.12.44",
      "port": 4040,
      "state": "active",
      "active_connections": 1,
      "bytes_received": 524288,
      "bytes_sent": 1048576
    },
    {
      "id": "listener-lan",
      "profile": "lan",
      "ip": "192.168.1.50",
      "port": 4040,
      "state": "inactive",
      "active_connections": 0,
      "bytes_received": 0,
      "bytes_sent": 0
    }
  ]
}
```

### 6.2 Toggle Listener State
*   **Method:** `POST`
*   **Path:** `/_cockpit/api/network/listeners/toggle`
*   **Headers:**
    *   `Content-Type: application/json`
    *   `Authorization: Bearer <token>`
    *   `X-Cockpit-CSRF: <csrf_token>`
*   **Request Schema:**

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "ToggleListenerRequest",
  "type": "object",
  "required": ["profile", "enabled"],
  "properties": {
    "profile": {
      "type": "string",
      "enum": ["tailscale", "lan"]
    },
    "enabled": {
      "type": "boolean"
    },
    "bind_ip": {
      "type": "string",
      "format": "ipv4"
    },
    "port": {
      "type": "integer",
      "minimum": 1024,
      "maximum": 65535
    }
  },
  "additionalProperties": false
}
```

*   **Success Response:** `200 OK`

```json
{
  "status": "success",
  "listener": {
    "id": "listener-lan",
    "profile": "lan",
    "ip": "192.168.1.50",
    "port": 4040,
    "state": "active",
    "active_connections": 0,
    "bytes_received": 0,
    "bytes_sent": 0
  }
}
```

*   **Failure Response:** `409 Conflict` (Port already bound)

```json
{
  "error": "PORT_BIND_FAILED",
  "message": "Port 4040 is already in use by process 'other-daemon' on 192.168.1.50"
}
```

---

## 7. Type Definitions

```typescript
export type ListenerProfile = 'loopback' | 'tailscale' | 'lan';

export type ListenerState = 'active' | 'draining' | 'inactive' | 'error';

export interface NetworkListener {
  readonly id: string;
  readonly profile: ListenerProfile;
  readonly ip: string;
  readonly port: number;
  readonly state: ListenerState;
  readonly active_connections: number;
  readonly bytes_received: number;
  readonly bytes_sent: number;
}

export interface NetworkInterfaceInfo {
  readonly name: string;
  readonly addresses: string[];
  readonly profile: ListenerProfile;
  readonly is_up: boolean;
  readonly is_point_to_point: boolean;
}

export interface ToggleListenerPayload {
  readonly profile: 'tailscale' | 'lan';
  readonly enabled: boolean;
  readonly bind_ip?: string;
  readonly port?: number;
}
```

```rust
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ListenerProfile {
    Loopback,
    Tailscale,
    Lan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SocketState {
    Active,
    Draining,
    Inactive,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkListener {
    pub id: String,
    pub profile: ListenerProfile,
    pub ip: IpAddr,
    pub port: u16,
    pub state: SocketState,
    pub active_connections: usize,
    pub bytes_received: u64,
    pub bytes_sent: u64,
}
```

---

## 8. Failure Modes and Resilience

*   **Tailscale Interface Drop:** If the Tailscale network goes down, the daemon detects the socket fault. It marks the listener `error`. When the interface recovers, the daemon automatically rebinds the socket.
*   **Physical Cable Disconnect:** The LAN listener remains bound to the IP. Active connections time out. Reconnecting the cable restores packet flow immediately.
*   **Port Collision on Secondary Interface:** If another application occupies port 4040 on LAN, the loopback and Tailscale listeners remain functional. The daemon notifies the desktop UI of the LAN bind failure.
*   **Permission Denial:** Binding to ports below 1024 without root privileges fails safely. The daemon enforces minimum port 1024.
