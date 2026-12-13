# Streaming Protocol

## Purpose
This document specifies the binary protocol used to transmit PTY input and output over WebSockets, and the local scrollback buffering mechanism.

## Core Concepts
The system MUST transport terminal streams efficiently. The system SHALL use a binary WebSocket protocol to minimize parsing overhead and latency.

## Binary Framing
All messages over the WebSocket MUST use a binary frame format. The frame header defines the routing and ordering of the payload.

### Frame Structure
A frame consists of a fixed-size binary header followed by a variable-length payload.

*   **Channel ID** (Unsigned 32-bit Integer, Big Endian): Identifies the specific Execution Session.
*   **Sequence Number** (Unsigned 32-bit Integer, Big Endian): A monotonically increasing counter for message ordering and packet loss detection.
*   **Message Type** (Unsigned 8-bit Integer): Indicates the purpose of the payload.
    *   `0x01`: Output Data (Daemon to Client)
    *   `0x02`: Input Data (Client to Daemon)
    *   `0x03`: Resize Event (Client to Daemon)
*   **Payload** (Byte Array): The raw data or event parameters.

## Scrollback Buffer
The daemon MUST maintain a scrollback buffer for each active Execution Session. The buffer SHALL store the most recent output from the PTY.

### Sliding Ring Buffer
The scrollback buffer MUST use a sliding ring buffer architecture. The maximum size of the buffer SHALL be exactly 1 Megabyte (1,048,576 bytes). When the buffer is full, new output MUST overwrite the oldest output.

### Restoration
When a client connects and subscribes to a channel, the daemon MUST transmit the entire contents of the current scrollback buffer before streaming live data. This ensures the client displays the recent terminal history.

## Data Schema

### ResizePayload Object (JSON representation of binary data)
When the Message Type is `0x03`, the payload contains resize dimensions.
*   **columns** (integer, 16-bit): The new column count.
*   **rows** (integer, 16-bit): The new row count.
