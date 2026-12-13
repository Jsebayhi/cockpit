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

## Tab Types
Leaf nodes represent viewable content. The system SHALL support the following tab types:
*   **EDITOR**: A text editing interface for files.
*   **TERMINAL**: A view attached to an Execution Session.
*   **PREVIEW**: A rendered view of web content or markdown.
*   **DRAWING**: A canvas for freehand drawing or diagramming. The exact implementation details and features of this tab type MUST be brainstormed in a future phase.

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
*   **orientation** (string): "HORIZONTAL" or "VERTICAL".
*   **children** (array of SplitNode | LeafNode): The nested layout elements.
*   **sizes** (array of integers): The percentage width or height of each child.

### LeafNode Object
*   **type** (string): MUST be "leaf".
*   **id** (string): A unique UUID for the node.
*   **tab_type** (string): "EDITOR", "TERMINAL", "PREVIEW", or "DRAWING".
*   **resource_uri** (string): The path to the file or the ID of the Execution Session.

### JSON Example
```json
{
  "id": "nav-12345",
  "workspace_path": "/home/user/project",
  "active_node_id": "leaf-2",
  "root_node": {
    "type": "split",
    "id": "split-1",
    "orientation": "HORIZONTAL",
    "children": [
      {
        "type": "leaf",
        "id": "leaf-1",
        "tab_type": "EDITOR",
        "resource_uri": "file:///home/user/project/src/main.ts"
      },
      {
        "type": "leaf",
        "id": "leaf-2",
        "tab_type": "TERMINAL",
        "resource_uri": "session://sess-a1b2c3d4"
      }
    ],
    "sizes": [70, 30]
  }
}
```
