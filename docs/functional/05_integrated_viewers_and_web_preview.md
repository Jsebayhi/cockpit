# Integrated Viewers and Web Preview Specification

*   **Document Identifier:** `COCKPIT-VNEXT-FUNC-005`
*   **System Component:** `integrated-viewers-and-web-preview`
*   **Document Status:** Approved Functional Specification
*   **Specification Standard:** ASD-STE100 Compliant (Sentences $\le 20$ words)
*   **Target Architecture:** Cockpit vNext (`cockpitd`, `apps/desktop`, `packages/web`)

---

## 1. Purpose and Scope

This specification defines integrated viewers and embedded web preview capabilities for Cockpit vNext.
It formalizes real-time Markdown preview rendering and proportional scroll synchronization.
It specifies native image viewing with canvas zoom and pan controls.
It defines embedded HTML presentation slide rendering and reverse-proxied local web previews.
These viewers render inside the Center Editor Stage, side-by-side with the Right Live Terminal Stage (`index.html` line 144: `Monaco Editor (Middle) + Live Terminal (Right)`).

This document grounds its requirements in three foundational feature specifications:
*   `FR-COCKPIT-008`: Integrated Markdown Preview & Rendered Document Viewer.
*   `FR-COCKPIT-013`: Integrated Image Viewer & Media Preview Canvas.
*   `FR-COCKPIT-014`: Embedded Web Page & HTML Slide Viewer (Webview Canvas).

---

## 2. Normative Terminology

The key words MUST, MUST NOT, REQUIRED, SHALL, SHALL NOT, SHOULD, SHOULD NOT, RECOMMENDED, MAY, and OPTIONAL follow RFC 2119.

*   **Live Markdown Preview:** A client view rendering GitHub-Flavored Markdown into sanitized HTML in real time.
*   **Proportional Scroll Lock:** A synchronization algorithm matching editor scroll offsets to rendered document height proportions.
*   **Integrated Image Viewer:** A specialized pane rendering raster and vector image assets without Monaco text buffer corruption.
*   **Transparency Checkerboard:** A high-contrast grid pattern displaying behind transparent image alpha layers.
*   **Webview Canvas:** An isolated iframe container hosting local HTML documents and development web servers.
*   **Aspect Ratio Toggle:** A control switching presentation viewport containers between standard aspect dimensions.
*   **Preview Proxy:** A daemon-level reverse proxy forwarding HTTP and WebSocket streams to local dev servers.

---

## 3. Live Markdown Preview Engine

Cockpit vNext provides immediate visual rendering of documentation files (`FR-COCKPIT-008`).

### 3.1 Document Classification and Mode Toggles
*   The client SHALL detect files with extensions `.md`, `.markdown`, and `.mdown`.
*   Opening a detected file MUST reveal the view-mode control in the pane toolbar.
*   The view-mode control SHALL present segmented buttons: `[ 👁️ Preview | 📝 Code ]`.
*   When split stage mode is active, the control SHALL offer `[ 👁️ Preview | 📝 Code | ◫ Split ]`.
*   The client MUST persist user view-mode preferences in local storage by default.
*   Non-Markdown files MUST NOT display Markdown view-mode toggles.

### 3.2 GitHub-Flavored Markdown (GFM) Rendering
*   The client MUST parse Markdown text using a compliant GFM parser.
*   The renderer MUST generate syntax-highlighted code blocks with language indicators.
*   The renderer MUST display interactive task list checkboxes (`- [x]` and `- [ ]`).
*   The renderer MUST format blockquotes, callout notes, and badge pills crisply.
*   The document container MUST apply GitHub-Dark document typography.
*   All generated HTML MUST pass through client-side DOM sanitization before insertion.
*   The sanitizer MUST strip script tags and unsafe attributes to prevent XSS attacks.

### 3.3 Debounced Synchronization and Scroll Lock
*   Monaco buffer changes MUST trigger a debounced preview update timer.
*   The debounce interval SHALL NOT exceed 150 milliseconds.
*   The preview container MUST preserve scroll position during incremental document updates.
*   In split view mode, the client SHALL enforce proportional scroll lock.
*   Scrolling the Monaco editor MUST advance the preview container proportionally:
    *   `previewScrollTop = (editorScrollTop / editorScrollMax) * previewScrollMax`.
*   Scrolling the preview container MUST adjust the Monaco editor scroll offset conversely.

---

## 4. Integrated Image Viewer

Cockpit vNext treats raster and vector graphic files as first-class visual assets (`FR-COCKPIT-013`).

### 4.1 Asset Recognition and Streaming
*   The client SHALL detect image assets by extension: `.png`, `.jpg`, `.jpeg`, `.svg`, `.webp`, `.gif`, `.bmp`, and `.ico`.
*   Clicking an image asset MUST route directly to the integrated image viewer.
*   The client MUST NOT open image binary streams inside Monaco editor buffers.
*   The daemon MUST stream raw image bytes via `GET /api/fs/raw?path=<path>`.
*   The raw endpoint MUST set accurate `Content-Type` headers based on MIME classification.
*   The raw endpoint MUST set `Cache-Control: no-cache, must-revalidate` for fresh asset inspection.

### 4.2 Canvas Controls, Zoom, and Pan
*   The image viewer MUST provide a pinned floating toolbar with zoom and sizing controls:
    *   Zoom Out button (`🔍 -`).
    *   Actual Size button (`100%`).
    *   Zoom In button (`+`).
    *   Fit to Canvas button (`⊡ Fit`).
*   The canvas MUST support mouse wheel zooming centered on the current cursor coordinate.
*   The zoom level SHALL clamp between 10 percent and 1000 percent.
*   Double-clicking the canvas MUST toggle between `100%` and `Fit to Canvas`.
*   Clicking and dragging when an image exceeds canvas boundaries MUST pan the image smoothly.

### 4.3 Transparency Grid and Dimension Metadata
*   The image canvas viewport MUST render a subtle dark checkerboard pattern.
*   The checkerboard pattern MUST show through transparent alpha channels of PNG and SVG assets.
*   The toolbar MUST display natural pixel dimensions (`width × height px`).
*   The toolbar MUST display human-readable file size (`KB` or `MB`).
*   The image viewer MUST operate seamlessly inside any split stage pane.

---

## 5. Embedded HTML Slide and Webpage Viewer

Cockpit vNext renders interactive HTML presentations and local web development servers natively (`FR-COCKPIT-014`).

### 5.1 Presentation Aspect Ratio Sizing
*   The webview container MUST provide presentation aspect ratio controls:
    *   `16:9` Widescreen presentation mode.
    *   `4:3` Standard projector presentation mode.
    *   `Fluid` Responsive full-pane mode.
*   In `16:9` mode, the iframe container MUST center and constrain dimensions to 16:9 proportions.
*   In `4:3` mode, the iframe container MUST center and constrain dimensions to 4:3 proportions.
*   In `Fluid` mode, the iframe container SHALL fill 100 percent of available pane width and height.

### 5.2 Navigation Controls and Address Bar
*   The webview toolbar MUST provide an address bar displaying the active target file or URL.
*   The toolbar MUST include standard navigation controls:
    *   Back button (`◀`).
    *   Forward button (`▶`).
    *   Reload button (`↻`).
    *   Open in External Tab button (`↗`).
    *   Copy Target URL button.
*   Saving the HTML source in Monaco MUST trigger an automatic webview reload.

### 5.3 Dev Server Reverse Proxy and Port Auto-Detection
*   The daemon MUST proxy local loopback servers via path `/_cockpit/proxy/<port>/<path>`.
*   The daemon SHALL intercept PTY output streams to auto-detect listening HTTP ports.
*   When a process logs a URL matching `http://localhost:<port>`, the UI MUST offer preview activation.
*   The proxy MUST forward WebSocket connections for dev server Hot Module Replacement (HMR).
*   The proxy MUST strip incoming `X-Frame-Options` headers to allow iframe rendering.
*   The proxy MUST sanitize `Content-Security-Policy: frame-ancestors` directives.
*   The proxy MUST reject ports matching Cockpit daemon management listeners to prevent SSRF.

### 5.4 Sandbox Isolation and Security
*   All webviews MUST execute inside an isolated `<iframe>` element.
*   The iframe MUST enforce `sandbox=\"allow-scripts allow-popups allow-forms allow-modals\"` (omitting `allow-same-origin`).
*   The iframe MUST NOT grant `allow-top-navigation` permissions.
*   This isolation prevents embedded code from hijacking top-level Cockpit navigation.
