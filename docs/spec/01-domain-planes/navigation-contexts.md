# Navigation Contexts

## Purpose
This document specifies the state management for the workspace user interface, including layout, open files, and tab types.

## Core Concepts
A Navigation Context defines what the user sees on their screen. It encapsulates the layout state, active panels, and split orientations. The system MUST bind a Navigation Context to a specific project or workspace automatically.

## Layout State
The UI consists of a hierarchical tree of split containers and leaf nodes. The system MUST serialize this tree into a structured format.

### Split Orientations
A split container MUST define a direction.
*   **HORIZONTAL**: Child nodes arrange from left to right.
*   **VERTICAL**: Child nodes arrange from top to bottom.

## Tab Kinds
Leaf nodes represent viewable content. The system SHALL support the following canonical lowercase tab kinds:
*   **`editor`:** A text editing interface for files.
*   **`terminal`:** A view attached to an Execution Session.
*   **`preview`:** A rendered view of web content or markdown.
*   **`drawing`:** A canvas for freehand drawing or diagramming (`resource_uri: "drawing://workspace/<id>"`). The exact implementation details and features of this tab type MUST be brainstormed in a dedicated future architecture milestone.
*   **`files`:** An explorer drawer viewing the workspace file tree.

## Auto-binding and Snapshots
The system MUST save the Navigation Context automatically on every state change. The system SHALL allow users to save named snapshots of a Navigation Context for later restoration.

## Data Schema

### NavigationContext Object
*   **id** (string): A unique UUID for the context.
*   **workspace_path** (string): The absolute path to the bound project directory.
*   **root_node** (SplitNode | LeafNode): The root of the layout tree.
*   **active_node_id** (string): The UUID of the currently focused tab.

### SplitNode Object
*   **type** (string): MUST be "split".
*   **id** (string): A unique UUID for the node.
*   **orientation** (string): "horizontal" or "vertical".
*   **children** (array of SplitNode | LeafNode): The nested layout elements.
*   **sizes** (array of integers): The percentage width or height of each child.

### LeafNode Object
*   **type** (string): MUST be "leaf".
*   **id** (string): A unique UUID for the node.
*   **tab_type** (string): "editor", "terminal", "preview", "drawing", or "files".
*   **resource_uri** (string): The path to the file (`file://...`), session URI (`session://...`), or drawing URI (`drawing://...`).

### JSON Example
```json
{
  "id": "nav-12345",
  "workspace_path": "/home/user/project",
  "active_node_id": "leaf-2",
  "root_node": {
    "type": "split",
    "id": "split-1",
    "orientation": "horizontal",
    "children": [
      {
        "type": "leaf",
        "id": "leaf-1",
        "tab_type": "editor",
        "resource_uri": "file:///home/user/project/src/main.ts"
      },
      {
        "type": "leaf",
        "id": "leaf-2",
        "tab_type": "terminal",
        "resource_uri": "session://sess-a1b2c3d4"
      }
    ],
    "sizes": [70, 30]
  }
}
```

## 6. Atomic State Disk Persistence
To prevent file corruption and zero-byte truncation during crashes or power loss:
*   The daemon MUST NOT write JSON payloads directly to destination state files (`$XDG_CONFIG_HOME/cockpit/contexts/<id>.json`).
*   The daemon MUST write the serialized JSON to a sibling temporary file: `<destination>.tmp.<pid>`.
*   The daemon MUST call `fsync()` (or `sync_data()`) on the file descriptor to ensure the data is flushed from OS page caches to physical disk.
*   The daemon MUST execute an atomic POSIX `rename()` over the destination path.
*   If the write or sync fails, the temporary file MUST be unlinked, leaving the previous valid snapshot intact.
