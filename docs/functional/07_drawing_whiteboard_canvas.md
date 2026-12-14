# Drawing and Whiteboard Canvas Specification

*   **Document Identifier:** `COCKPIT-VNEXT-FUNC-007`
*   **System Component:** `drawing-whiteboard-canvas`
*   **Document Status:** Approved Functional Specification
*   **Specification Standard:** ASD-STE100 Compliant (Sentences $\le 20$ words)
*   **Target Architecture:** Cockpit vNext (`cockpitd`, `apps/desktop`, `packages/web`)

---

## 1. Purpose and Scope

This specification defines the integrated drawing and whiteboard canvas for Cockpit vNext.
It establishes freehand sketching, architecture diagramming, and visual scratchpads inside the workspace.
It integrates the drawing canvas into the desktop split stage and mobile satellite navigation.
It enforces the Architecture Brainstorming Gate governing stroke formats, persistence, and stylus latency.

This document grounds its requirements in foundational mobile and desktop specifications:
*   `repos/cockpit-vnext/docs/spec/06-client-experience/mobile-satellite-ui.md`.
*   `repos/cockpit-vnext/docs/functional/04_editor_working_sets_and_splits.md`.

---

## 2. Normative Terminology

The key words MUST, MUST NOT, REQUIRED, SHALL, SHALL NOT, SHOULD, SHOULD NOT, RECOMMENDED, MAY, and OPTIONAL follow RFC 2119.

*   **Drawing Tab:** A visual workspace tab presenting an interactive vector whiteboard canvas.
*   **Architecture Brainstorming Gate:** A strict design gate prohibiting canvas implementation prior to architectural ratification.
*   **Vector Stroke:** A mathematical representation of drawn paths retaining coordinates, pressure, and velocity.
*   **Canvas Persistence:** The durable serialization of drawing boards to disk within the workspace repository.
*   **Stylus Prediction:** An algorithmic technique predicting future pen coordinates to reduce perceived input latency.
*   **Coalesced Pointer Events:** Browser touch events grouped into single frames to capture high-density stroke coordinates.

---

## 3. Architecture Brainstorming Gate

Cockpit vNext requires formal consensus on drawing canvas architecture before landing implementation code.

### 3.1 Scope Gate Invariant
*   Zero drawing canvas production code SHALL merge before completing the Architecture Brainstorming Gate.
*   The engineering team MUST review and approve vector stroke data structures.
*   The team MUST approve workspace file storage formats and conflict resolution strategies.
*   The team MUST validate touch and stylus latency benchmarks across mobile devices.

### 3.2 Evaluation Questions
*   **Storage Representation:** Shall the system persist sketches as open `.excalidraw` JSON, SVG, or proprietary binary formats?
*   **Rendering Subsystem:** Shall the frontend render strokes using HTML5 Canvas 2D, SVG DOM, or WebGL2?
*   **Multi-Device Synchronization:** Shall whiteboard sessions synchronize across nomadic devices using CRDTs or JSON diffs?
*   **Agent Integration:** How shall autonomous developer agents inspect drawings and generate architecture diagrams into the canvas?

---

## 4. Stage Integration and Layout Presence

The drawing canvas functions as a first-class citizen alongside code editors and terminals.

### 4.1 Desktop Split Stage Integration
*   The drawing canvas MUST mount as a standard tab or split pane within the center editor stage.
*   Developers MUST be able to open drawing boards alongside Monaco editor panes, with the live terminal on the right.
*   The drawing canvas tab MUST support drag-and-drop tab reordering and cross-pane transfer.
*   Each drawing pane tab MUST display a distinct stylus or whiteboard icon.

### 4.2 Mobile Satellite Bottom Navigation
*   The mobile satellite UI MUST include the `Drawing` tab as item five (5) in the bottom bar.
*   Tapping `Drawing` MUST display the full-screen touch sketching scratchpad immediately.
*   Switching away from `Drawing` MUST suspend canvas rendering loops without losing stroke state.
*   Returning to `Drawing` MUST restore active sketches without redrawing artifacts.

---

## 5. Vector Stroke Formats and Tooling

The drawing engine captures expressive, resolution-independent technical diagrams.

### 5.1 Stroke Capture and Mathematical Representation
*   The canvas MUST record strokes as vector point arrays containing `(x, y, pressure, time)`.
*   The engine MUST interpolate captured coordinates using Catmull-Rom splines for smooth curve rendering.
*   The engine MUST support pressure sensitivity when Apple Pencil or active styluses are detected.
*   The engine MUST provide stroke smoothing to filter out handheld finger jitter.

### 5.2 Core Tool Palette
*   The canvas toolbar MUST provide essential visual brainstorming tools:
    *   Pen tool with adjustable stroke widths and standard architecture colors.
    *   Highlighter tool with semi-transparent alpha blending.
    *   Eraser tool with both whole-stroke and slice-intersection deletion modes.
    *   Box, circle, and arrow shape tools for architecture component diagrams.
    *   Text label tool with monospace and clean sans-serif typography.
    *   Selection and lasso tool for moving, grouping, and resizing diagram elements.

---

## 6. Canvas Persistence and Workspace Storage

Drawings represent durable engineering artifacts that belong in source control.

### 6.1 Workspace File Binding
*   Every drawing board MUST serialize directly to a file within the workspace repository.
*   The default file extension SHALL be `.cockpit-draw.json` or `.svg`.
*   Saving a drawing board MUST write atomically through the daemon filesystem API.
*   External modifications to a drawing file MUST trigger automatic canvas reload or conflict notifications.

### 6.2 Export Capabilities
*   The drawing toolbar MUST provide quick export actions:
    *   Export as transparent `.png` for documentation embedding.
    *   Export as clean `.svg` for scalable presentations and web views.
    *   Copy raster snapshot directly to clipboard for sharing in team chats.
*   Autonomous agents MUST be capable of generating valid drawing files into `03-wiki/architecture/` (`03-wiki/`).

---

## 7. Touch and Stylus Latency Optimizations

Mobile sketching requires near-zero glass-to-ink latency.

### 7.1 Pointer Event Capture Pipeline
*   The canvas MUST capture input via the modern Pointer Events API.
*   The canvas MUST set CSS touch action to `touch-action: none` to disable browser pan gestures.
*   The event listener MUST read `event.getCoalescedEvents()` to capture high-frequency stylus points.
*   High-density coalesced events prevent faceted curves on high-refresh 120Hz displays.

### 7.2 Low-Latency Rendering Techniques
*   The canvas engine MUST utilize `HTMLCanvasElement.getContext('2d', { desynchronized: true })`.
*   Desynchronized contexts bypass compositor queuing to minimize glass-to-ink display lag.
*   The engine MAY implement linear stylus coordinate extrapolation to predict pen arrival points.
*   Predicted stroke segments MUST be replaced by verified coordinates on the subsequent animation frame.
*   This optimization reduces perceived stylus latency below 16 milliseconds on modern mobile devices.
