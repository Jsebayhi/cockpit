# Server-Authoritative Buffer Specification

> **SUPERSEDING ARCHITECTURAL CONTRACT (NORTH_STAR.md):**
> The custom Rust Piece-Tree OCC and inline `<<<<<<<` merge engine below is **SUPERSEDED** (due to UTF-8/UTF-16 offset mismatch with Monaco and silent clobbering of direct disk edits by AI CLI agents). `cockpitd` SHALL hold **zero mutable file buffers in RAM** and operate strictly **filesystem-authoritative**:
> * `GET` returns file bytes + strong `blake3` `ETag`.
> * `PUT` REQUIRES `If-Match: "<blake3>"` (`428 Precondition Required` if missing; `409 Conflict` with fresh disk content + new `ETag` on mismatch) and persists atomically via same-directory `.cockpit-tmp-<uuid>` -> preserve permissions -> `fsync` -> `rename(2)`.
> * `notify` watches workspace roots (ignoring `.git/objects`, `node_modules`, `target`, `.cockpit-tmp-*`) and broadcasts lightweight `{path, kind, etag}` WebSocket invalidations so clean Monaco buffers hot-reload live agent edits.

*   **System Component:** `editor-and-buffers / server-authoritative-buffer`
*   **Document Status:** Approved Specification
*   **Specification Standard:** ASD-STE100 Compliant

---

## 1. Purpose and Scope

This document defines the server-authoritative text buffer for Cockpit vNext. It details the piece-table data structure, monotonic revisions, optimistic concurrency control, client in-flight edit coalescing, and non-destructive merge logic.

---

## 2. Normative Terminology

The key words MUST, MUST NOT, REQUIRED, SHALL, SHALL NOT, SHOULD, SHOULD NOT, RECOMMENDED, MAY, and OPTIONAL in this document follow RFC 2119.

*   **Authoritative State:** The definitive document state that resides on the host server daemon.
*   **Original Buffer:** An immutable contiguous byte array containing initial file contents.
*   **Add Buffer:** An append-only contiguous byte array containing all inserted text.
*   **Piece Descriptor:** A node pointing to a slice of either the original or add buffer.
*   **Revision Number:** A strictly increasing 64-bit unsigned integer tracking document changes.
*   **In-Flight Queue:** A client buffer containing optimistic edits sent to the server awaiting acknowledgement.

---

## 3. Piece-Table Buffer Architecture

The host daemon SHALL maintain every active file buffer as a piece table.

### 3.1 Data Buffer Separation
*   The server SHALL load the initial file contents into the **Original Buffer**.
*   The Original Buffer MUST remain immutable for the entire lifetime of the session.
*   The server SHALL write all newly inserted text to the **Add Buffer**.
*   The Add Buffer MUST remain append-only.
*   The server MUST NOT overwrite or delete existing bytes in either data buffer.

### 3.2 Piece Descriptors and Piece Tree
*   A **Piece Descriptor** defines a logical span of text.
*   Each piece record contains:
    *   **Buffer Target:** Enumeration indicating `Original` or `Add`.
    *   **Start Offset:** Byte index within the target buffer.
    *   **Length:** Byte length of the piece span.
    *   **Line Break Count:** Number of newline characters inside the span.
*   The server SHALL store piece descriptors in a self-balancing binary search tree (Piece Tree).
*   The tree nodes SHALL track subtree character length and subtree line count.
*   The tree SHALL provide O(log N) operations for text insertion, deletion, and line lookup.

### 3.3 Memory Reclamation and Compaction
*   When piece fragmentation exceeds 10,000 piece nodes, the server MAY schedule a compaction job.
*   Compaction SHALL create a new Original Buffer from the materialized text.
*   Compaction SHALL reset the Add Buffer.
*   Compaction MUST execute as an atomic transaction without blocking read operations.

---

## 4. Monotonic Revisions and OCC Protocol

The server enforces document consistency through Optimistic Concurrency Control (OCC).

### 4.1 Monotonic Revision Rules
*   Every document buffer SHALL maintain a monotonic revision counter `rev` of type `u64`.
*   The initial revision on file open SHALL be `1`.
*   Every applied edit transaction SHALL increment `rev` by exactly `1`.
*   The revision counter MUST NEVER decrease.
*   The revision counter MUST NOT skip values.

### 4.2 OCC Transaction Flow
*   The client SHALL include `base_rev` in every edit request.
*   The server checks `base_rev` against current document revision `current_rev`.
*   **Case 1: `base_rev == current_rev`**
    *   The server applies the edit to the piece table.
    *   The server increments `current_rev`.
    *   The server transmits an `ack` message to the originating client.
    *   The server broadcasts a `sync` message to all other connected clients.
*   **Case 2: `base_rev < current_rev`**
    *   The server detects a concurrent edit collision.
    *   The server executes the Non-Destructive Merge Engine.
    *   If the merge succeeds, the server applies the transformed delta and increments `rev`.
    *   If an unresolvable collision occurs, the server rejects the edit with error code `REVISION_CONFLICT`.

---

## 5. Client In-Flight Edit Coalescing Queue

The web client maintains local responsiveness using optimistic client-side updates.

### 5.1 Client Queue Model
The client editor maintains three distinct states:
*   **Confirmed State:** The state acknowledged by server revision `base_rev`.
*   **In-Flight Batch:** Edits sent to the server awaiting an acknowledgement.
*   **Local Pending Queue:** Edits typed by the user while an in-flight batch is unresolved.

### 5.2 Coalescing Logic
*   The client SHALL buffer rapid user keystrokes in the Local Pending Queue.
*   The client SHALL debounce network transmission using an 8-millisecond timer.
*   Contiguous text insertions at adjacent offsets SHALL coalesce into a single composite insert operation.
*   Contiguous backspace deletions SHALL coalesce into a single composite delete operation.
*   Coalescing reduces network packets and maintains fine-grained local undo history.

### 5.3 Acknowledgement and Rebase Handling
*   When the server acknowledges the In-Flight Batch:
    *   The client promotes the acknowledged edits to Confirmed State.
    *   The client promotes Local Pending edits into the next In-Flight Batch.
    *   The client dispatches the new batch immediately.
*   When the server rejects an edit with `REVISION_CONFLICT`:
    *   The client pauses outgoing transmissions.
    *   The client applies the server's incoming patch to the Confirmed State.
    *   The client rebases all Local Pending edits against the updated Confirmed State.
    *   The client reapplies rebased edits to the Monaco model.
    *   The client resumes queue transmission.

---

## 6. Non-Destructive Merge Engine

Cockpit vNext strictly prohibits silent data overwrite.

### 6.1 Disjoint Region Merging
*   When two concurrent edits touch non-overlapping character ranges:
    *   The server calculates offset displacement caused by the prior transaction.
    *   The server shifts the edit range of the subsequent transaction.
    *   The server applies both edits in monotonic order without data loss.

### 6.2 Overlapping Conflict Resolution
*   When concurrent edits modify identical character ranges:
    *   The server MUST NOT discard either change.
    *   The server creates a structured conflict block in the piece table.
    *   The server formats the conflict block using standard demarcation tokens:
        *   `<<<<<<< SERVER (rev: N)`
        *   `=======`
        *   `>>>>>>> CLIENT (session: ID)`
    *   The server assigns a new monotonic revision to the resulting document.
    *   The client displays inline conflict resolution widgets in Monaco.

---

## 7. Protocol Message Schemas

Communication occurs over a bidirectional WebSocket channel (`/api/v1/buffers/ws`).

### 7.1 Client Edit Message (`client.buffer.edit`)
```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "ClientBufferEditMessage",
  "type": "object",
  "required": ["type", "bufferId", "clientId", "baseRev", "editId", "operations"],
  "properties": {
    "type": { "type": "string", "const": "client.buffer.edit" },
    "bufferId": { "type": "string" },
    "clientId": { "type": "string" },
    "baseRev": { "type": "integer", "minimum": 1 },
    "editId": { "type": "string" },
    "operations": {
      "type": "array",
      "items": { "$ref": "#/$defs/bufferOperation" }
    }
  },
  "$defs": {
    "bufferOperation": {
      "type": "object",
      "required": ["op", "offset"],
      "properties": {
        "op": { "type": "string", "enum": ["insert", "delete"] },
        "offset": { "type": "integer", "minimum": 0 },
        "text": { "type": "string" },
        "length": { "type": "integer", "minimum": 1 }
      }
    }
  }
}
```

### 7.2 Server Acknowledgement Message (`server.buffer.ack`)
```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "ServerBufferAckMessage",
  "type": "object",
  "required": ["type", "bufferId", "editId", "newRev"],
  "properties": {
    "type": { "type": "string", "const": "server.buffer.ack" },
    "bufferId": { "type": "string" },
    "editId": { "type": "string" },
    "newRev": { "type": "integer", "minimum": 2 }
  }
}
```

### 7.3 Server Broadcast Sync Message (`server.buffer.sync`)
```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "ServerBufferSyncMessage",
  "type": "object",
  "required": ["type", "bufferId", "originClientId", "rev", "operations"],
  "properties": {
    "type": { "type": "string", "const": "server.buffer.sync" },
    "bufferId": { "type": "string" },
    "originClientId": { "type": "string" },
    "rev": { "type": "integer", "minimum": 2 },
    "operations": {
      "type": "array",
      "items": {
        "type": "object",
        "required": ["op", "offset"],
        "properties": {
          "op": { "type": "string", "enum": ["insert", "delete"] },
          "offset": { "type": "integer", "minimum": 0 },
          "text": { "type": "string" },
          "length": { "type": "integer", "minimum": 1 }
        }
      }
    }
  }
}
```

### 7.4 Server Conflict Error Message (`server.buffer.conflict`)
```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "ServerBufferConflictMessage",
  "type": "object",
  "required": ["type", "bufferId", "editId", "currentRev", "reason"],
  "properties": {
    "type": { "type": "string", "const": "server.buffer.conflict" },
    "bufferId": { "type": "string" },
    "editId": { "type": "string" },
    "currentRev": { "type": "integer", "minimum": 1 },
    "reason": { "type": "string", "enum": ["REVISION_CONFLICT", "RANGE_OUT_OF_BOUNDS"] }
  }
}
```

---

## 8. Concrete Type Definitions

### 8.1 Rust Host Types
```rust
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BufferTarget {
    Original,
    Add,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PieceDescriptor {
    pub target: BufferTarget,
    pub start_offset: usize,
    pub length: usize,
    pub line_breaks: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BufferOp {
    Insert { offset: usize, text: String },
    Delete { offset: usize, length: usize },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BufferTransaction {
    pub buffer_id: String,
    pub client_id: String,
    pub base_rev: u64,
    pub edit_id: String,
    pub operations: Vec<BufferOp>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitResult {
    pub new_rev: u64,
    pub affected_lines: usize,
}
```

### 8.2 TypeScript Client Types
```typescript
export type OperationKind = "insert" | "delete";

export interface InsertOperation {
  readonly op: "insert";
  readonly offset: number;
  readonly text: string;
}

export interface DeleteOperation {
  readonly op: "delete";
  readonly offset: number;
  readonly length: number;
}

export type BufferOperation = InsertOperation | DeleteOperation;

export interface ClientBufferEdit {
  readonly type: "client.buffer.edit";
  readonly bufferId: string;
  readonly clientId: string;
  readonly baseRev: number;
  readonly editId: string;
  readonly operations: BufferOperation[];
}

export interface PendingEditBatch {
  readonly editId: string;
  readonly baseRev: number;
  readonly operations: BufferOperation[];
  readonly dispatchedAt: number;
}
```
