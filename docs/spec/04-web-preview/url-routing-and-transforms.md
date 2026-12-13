# URL Routing and Transformations Specification

*   **System Component:** `web-preview / url-routing-and-transforms`
*   **Document Status:** Approved Specification
*   **Specification Standard:** ASD-STE100 Compliant

---

## 1. Purpose and Scope

This document defines URL routing and transformations for the Web Preview subsystem of Cockpit vNext. It details target differentiation, automatic URL rewriting, and local development server proxying.

---

## 2. Normative Terminology

The key words MUST, MUST NOT, REQUIRED, SHALL, SHALL NOT, SHOULD, SHOULD NOT, RECOMMENDED, MAY, and OPTIONAL in this document follow RFC 2119.

*   **Filesystem Target:** A file or folder path located on the host disk.
*   **Web Target:** A network resource identified by an HTTP or HTTPS scheme.
*   **Loopback Address:** An IP address or hostname that routes to the local machine (`127.0.0.1`, `::1`, `localhost`).
*   **Preview Proxy:** The host daemon service that proxies local HTTP servers and rewrites headers.
*   **Hot Module Replacement (HMR):** A protocol that delivers live updates to web applications over WebSockets.

---

## 3. Target Classification Engine

The preview routing engine SHALL classify incoming preview targets into one of two categories: `FilesystemTarget` or `WebTarget`.

### 3.1 Classification Rules
*   If the target string begins with `http://` or `https://`, the engine SHALL classify the target as a `WebTarget`.
*   If the target string begins with `file://`, the engine SHALL strip the scheme. The engine SHALL classify the remainder as a `FilesystemTarget`.
*   If the target string begins with `/`, the engine SHALL classify the target as an absolute `FilesystemTarget`.
*   If the target string begins with `./` or `../`, the engine SHALL resolve the path against the active workspace root. The engine SHALL classify the result as a `FilesystemTarget`.
*   If the target string contains no scheme and exists on the filesystem, the engine SHALL classify it as a `FilesystemTarget`.

### 3.2 Path Canonicalization & Hierarchical Routing
*   For a `FilesystemTarget`, the engine SHALL resolve symbolic links using `std::fs::canonicalize`.
*   The engine SHALL verify that the canonical path resides within the authorized workspace boundaries.
*   If the path escapes the workspace root, the engine MUST return HTTP status `403 Forbidden`.
*   The daemon SHALL expose verified filesystem targets under the hierarchical path structure:
    ```
    /_cockpit/preview/workspace/<workspace_id>/<relative_path>
    ```
    *   Example: Target `workspace/src/index.html` serves from `/_cockpit/preview/workspace/ws-1/src/index.html`.
    *   This hierarchical structure preserves native browser relative URI resolution for child scripts and stylesheets.

---

## 4. Automatic Web URL Transformations

When loading external productivity documents, the preview manager SHALL transform interactive edit URLs into embeddable preview URLs.

### 4.1 Google Workspace Transformations
*   **Google Slides Presentation:**
    *   **Source Pattern:** `^https://docs\.google\.com/presentation/d/([^/]+)/(?:edit|view)(.*)$`
    *   **Target Pattern:** `https://docs.google.com/presentation/d/$1/embed$2`
    *   **Behavior:** The engine SHALL rewrite `/edit` and `/view` paths to `/embed`.
*   **Google Docs Document:**
    *   **Source Pattern:** `^https://docs\.google\.com/document/d/([^/]+)/(?:edit|view)(.*)$`
    *   **Target Pattern:** `https://docs.google.com/document/d/$1/preview$2`
    *   **Behavior:** The engine SHALL rewrite `/edit` and `/view` paths to `/preview`.
*   **Google Sheets Spreadsheet:**
    *   **Source Pattern:** `^https://docs\.google\.com/spreadsheets/d/([^/]+)/(?:edit|view)(.*)$`
    *   **Target Pattern:** `https://docs.google.com/spreadsheets/d/$1/preview$2`
    *   **Behavior:** The engine SHALL rewrite `/edit` and `/view` paths to `/preview`.

### 4.2 Generic Embed Rewriting Rules
*   The transformation engine SHALL preserve all query parameters during rewriting.
*   The transformation engine SHALL preserve URL hash fragments.
*   The client MAY offer a toggle button in the preview navigation bar to bypass automatic transformation.

---

## 5. Development Server Port Routing

The host daemon SHALL route traffic to local development servers through an authenticated reverse proxy.

### 5.1 Loopback Detection & Port Blacklist
The engine SHALL inspect the destination host and port of every `WebTarget`.
*   A target matches loopback routing if the host equals `localhost`, `127.0.0.1`, or `[::1]`.
*   The target port MUST fall within the range `1024` through `65535`.
*   **Port Blacklist (SSRF Defense):** The engine MUST reject any target whose port matches active Cockpit daemon listeners (for example: port 4040, 8765, 8766, or any port configured in `cockpit.toml`).
*   If a request targets a blacklisted port, the engine MUST return HTTP status `403 Forbidden` with error code `ERR_LOOPBACK_TARGET_BLOCKED`.

### 5.2 Proxy Route Path Structure
The daemon SHALL expose local development servers under the following deterministic path:
```
/_cockpit/proxy/<port>/<path>
```
*   Example: Target `http://localhost:5173/app/index.html` routes to `/_cockpit/proxy/5173/app/index.html`.

### 5.3 Request Header Rewriting
The proxy gateway SHALL rewrite request headers before forwarding packets to the development server:
*   **`Host`:** The proxy SHALL set `Host` to `localhost:<port>`.
*   **`X-Forwarded-Host`:** The proxy SHALL preserve the original Cockpit host header.
*   **`X-Forwarded-Proto`:** The proxy SHALL set the incoming client protocol (`http` or `https`).
*   **`X-Forwarded-For`:** The proxy SHALL append the client IP address.
*   **`Origin`:** The proxy SHALL rewrite `Origin` to `http://localhost:<port>`.

### 5.4 Response Header Rewriting & Frame-Busting Defense
The proxy gateway SHALL rewrite response headers before returning packets to the client:
*   **`Location`:** If the server returns a redirect matching `http://localhost:<port>/<dest>`, the proxy SHALL rewrite the header to `/_cockpit/proxy/<port>/<dest>`.
*   **`Set-Cookie`:** The proxy SHALL rewrite cookie paths:
    *   Original: `Path=/`
    *   Rewritten: `Path=/_cockpit/proxy/<port>/`
*   **`Access-Control-Allow-Origin`:** The proxy SHALL replace the header with the Cockpit client origin.
*   **`X-Frame-Options` Stripping:** The proxy gateway MUST strip incoming `X-Frame-Options` headers (for example: `DENY` or `SAMEORIGIN` emitted by Django, Rails, or Spring Boot) to permit rendering inside the preview iframe.
*   **`Content-Security-Policy: frame-ancestors` Sanitization:** The proxy gateway MUST strip or sanitize any incoming `frame-ancestors` directive from the development server's CSP headers to prevent browser frame-busting.

### 5.5 WebSocket and HMR Forwarding
*   When a client sends an `Upgrade: websocket` header, the proxy SHALL establish a tunnel.
*   The proxy SHALL forward WebSocket frames between the client and `ws://localhost:<port>`.
*   The proxy SHALL maintain connection keep-alives to prevent premature timeout of dev server HMR streams.

---

## 6. Data Schemas and Type Definitions

### 6.1 Target Classification Schema (JSON Schema)
```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "PreviewTargetDescriptor",
  "type": "object",
  "required": ["rawInput", "kind", "resolvedUrl"],
  "properties": {
    "rawInput": { "type": "string" },
    "kind": { "type": "string", "enum": ["filesystem", "external_web", "local_proxy"] },
    "resolvedUrl": { "type": "string" },
    "transformed": { "type": "boolean" },
    "port": { "type": "integer", "minimum": 1, "maximum": 65535 },
    "workspacePath": { "type": "string" }
  }
}
```

### 6.2 TypeScript Definitions
```typescript
export type TargetKind = "filesystem" | "external_web" | "local_proxy";

export interface PreviewTargetDescriptor {
  readonly rawInput: string;
  readonly kind: TargetKind;
  readonly resolvedUrl: string;
  readonly transformed: boolean;
  readonly port?: number;
  readonly workspacePath?: string;
}

export interface UrlTransformRule {
  readonly name: string;
  readonly regex: RegExp;
  readonly replacement: string;
}
```

### 6.3 Rust Routing Types
```rust
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Filesystem,
    ExternalWeb,
    LocalProxy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetResolution {
    pub raw_input: String,
    pub kind: TargetKind,
    pub resolved_url: String,
    pub transformed: bool,
    pub port: Option<u16>,
    pub workspace_path: Option<String>,
}
```

---

## 7. HTTP Headers and Gateway Contract

### 7.1 Forwarded Proxy Request
```http
GET /app/main.js HTTP/1.1
Host: localhost:5173
X-Forwarded-Host: cockpit.tailnet.ts.net
X-Forwarded-Proto: https
X-Forwarded-For: 100.64.0.42
X-Forwarded-Prefix: /_cockpit/proxy/5173
Origin: http://localhost:5173
Upgrade: websocket
Connection: Upgrade
Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==
Sec-WebSocket-Version: 13
```

### 7.2 Transformed Proxy Response
```http
HTTP/1.1 200 OK
Content-Type: application/javascript; charset=utf-8
Set-Cookie: session=xyz123; Path=/_cockpit/proxy/5173/; SameSite=Lax; HttpOnly
Access-Control-Allow-Origin: https://cockpit.tailnet.ts.net
Access-Control-Allow-Credentials: true
Cache-Control: no-cache
```
