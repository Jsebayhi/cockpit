# Streaming Protocol

## 1. Purpose
This document specifies the binary protocol used to transmit PTY input, output, resize events, and process lifecycles over WebSockets, along with local scrollback buffering mechanisms.

## 2. Core Concepts
The system MUST transport terminal streams with low latency. The system SHALL use a binary WebSocket protocol to eliminate JSON serialization overhead in terminal hot paths.

## 3. Channel Allocation Handshake
Channel ID `0x00000000` is reserved as the Control Channel.

### 3.1 Session Attachment
1.  The client connects to `/api/v1/terminal/ws`.
2.  The client transmits a JSON control frame on Channel `0`:
    ```json
    {
      "action": "attach",
      "session_id": "sess-01HN8XZQ4M9R2K8T7V1B5P0D3E"
    }
    ```
3.  The daemon allocates a unique 32-bit Channel ID (`channel_id >= 1`) mapped to the session's PTY.
4.  The daemon responds with a JSON control frame on Channel `0`:
    ```json
    {
      "status": "attached",
      "channel_id": 1,
      "session_id": "sess-01HN8XZQ4M9R2K8T7V1B5P0D3E"
    }
    ```
5.  All subsequent streaming frames for this session use the allocated `channel_id`.

---

## 4. Binary Framing Specification
All streaming messages MUST use a fixed 9-byte binary header followed by a variable-length payload.

### 4.1 Header Format
*   **Channel ID** (Unsigned 32-bit Integer, Big Endian, 4 bytes): Identifies the active Execution Session stream (Channel `0` is reserved for control frames).
*   **Sequence Number** (Unsigned 32-bit Integer, Big Endian, 4 bytes): Monotonically increasing counter for packet ordering and loss detection.
*   **Message Type** (Unsigned 8-bit Integer, 1 byte):
    *   `0x00`: Control JSON (Bidirectional handshake and lifecycle commands on Channel 0).
    *   `0x01`: Output Data (Daemon to Client, raw terminal bytes).
    *   `0x02`: Input Data (Client to Daemon, raw keystroke bytes).
    *   `0x03`: Resize Event (Client to Daemon).
    *   `0x04`: Session Exit (Daemon to Client).
    *   `0x05`: Channel Error (Daemon to Client).
    *   `0x06`: Channel Detach (Bidirectional).

### 4.2 Payload Structures
*   **Type `0x00` (Control JSON):** UTF-8 encoded JSON string for control handshakes (`attach`, `attached`).
*   **Type `0x01` (Output Data):** Raw byte array containing PTY stdout bytes.
*   **Type `0x02` (Input Data):** Raw byte array containing client stdin keystrokes.
*   **Type `0x03` (Resize Event, 8 bytes binary payload):**
    *   `columns` (Unsigned 16-bit Integer, Big Endian, 2 bytes): Target column count.
    *   `rows` (Unsigned 16-bit Integer, Big Endian, 2 bytes): Target row count.
    *   `client_id` (Unsigned 32-bit Integer, Big Endian, 4 bytes): Identifier of requesting client.
*   **Type `0x04` (Session Exit, 8 bytes binary payload):**
    *   `exit_code` (Signed 32-bit Integer, Big Endian, 4 bytes): Process exit code.
    *   `signal_number` (Unsigned 32-bit Integer, Big Endian, 4 bytes): Termination signal number (0 if normal exit).
*   **Type `0x05` (Channel Error, variable payload):**
    *   `error_code` (Unsigned 16-bit Integer, 2 bytes).
    *   `message_len` (Unsigned 16-bit Integer, 2 bytes).
    *   `message` (UTF-8 encoded string).
*   **Type `0x06` (Channel Detach, 2 bytes payload):**
    *   `reason_code` (Unsigned 16-bit Integer, 2 bytes).

---

## 5. Scrollback Buffer Engine

The daemon MUST maintain a scrollback buffer for each active Execution Session.

### 5.1 Sliding Ring Buffer
*   The scrollback buffer MUST use a circular ring buffer architecture.
*   The capacity SHALL be exactly 1 Megabyte (1,048,576 bytes).
*   When the buffer reaches capacity, incoming writes overwrite the oldest bytes.

### 5.2 UTF-8 Boundary Safe Truncation
*   The ring buffer truncation pointer SHALL NOT slice through multi-byte UTF-8 sequences.
*   When discarding historical bytes, the eviction pointer SHALL scan forward until reaching a valid UTF-8 leading byte (`byte & 0xC0 != 0x80`).
*   This prevents replacement character corruption (`\uFFFD`) in client terminal emulators.

### 5.3 Fast-Forward Restoration
*   When a client attaches to an active channel, the daemon MUST flush the valid scrollback buffer before streaming live PTY output.
*   The client terminal emulator renders the scrollback buffer to rehydrate prompt history.
