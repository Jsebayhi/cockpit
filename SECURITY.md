# Security Policy

Cockpit exposes local workspaces and interactive `tmux` sessions through a single Rust daemon (`cockpitd`). Security is enforced by default-deny network boundaries, compile-time Rust safety, and strict filesystem containment.

## Security Architecture Summary

- **Default-Deny Networking:** `cockpitd` binds strictly to `127.0.0.1:7000` (loopback only) by default. Loopback requests enforce a `Host` allowlist (DNS-rebinding defense) and same-origin `Origin` checks.
- **Opt-In Home LAN HTTPS:** Disabled by default. When enabled, binds a separate self-signed TLS listener pinned to the host's default-gateway MAC address (automatically shuts down if you leave your home network) and requires a user-defined LAN password (stored as an Argon2id hash, verified via `__Host-cockpit_lan` `SameSite=Strict` cookie).
- **Opt-In Remote Access via Isolated Plugin:** Remote VPN access is decoupled into an optional `systemd --user` plugin (`plugins/tailscale/`) running `tailscaled` in userspace mode inside a dropped-capabilities container proxying over a `0600` Unix socket (`$XDG_RUNTIME_DIR/cockpit/ingress/remote-ingress.sock`), authenticated strictly via `Tailscale-User-Login` against an explicit user allowlist.
- **Zero Unsafe Rust:** The entire workspace enforces `#![forbid(unsafe_code)]` and denies `unwrap_used`, `expect_used`, `panic`, and `indexing_slicing` in Clippy.
- **Filesystem Containment:** Every file read, write, rename, duplicate, upload, and Git check canonicalizes paths strictly inside configured workspace roots, rejects `..` and escaping symlinks, and protects Cockpit's own config/state paths.
- **Sandboxed Previews & Media:** Markdown previews run in `<iframe sandbox="allow-same-origin">` (no `allow-scripts`, no `allow-forms`, no `allow-top-navigation`) with a strict `default-src 'none'` CSP. Raw media endpoints allowlist only safe image/PDF MIME types with `X-Content-Type-Options: nosniff` and sandboxed CSP on SVGs.

## Known Threat-Model Trade-Offs

- **CDN-Loaded Frontend Libraries:** The embedded web UI loads `monaco-editor`, `@xterm/xterm` (and addons), and `marked` from `https://cdn.jsdelivr.net` (pinned to explicit versions with SHA-384 Subresource Integrity on all top-level `<script>` and `<link>` tags; note that Monaco's AMD loader dynamically fetches editor sub-chunks without SRI). Because this browser tab attaches to local `tmux` sessions, a compromise of `cdn.jsdelivr.net` or those upstream npm packages would have full interactive terminal access. Full offline vendoring is a tracked hardening priority for future releases.
- **Tailscale Plugin Container Tag:** `plugins/tailscale/run.sh` defaults to `tailscale/tailscale:stable` unless overridden; security-conscious operators can pin an immutable image digest via the `COCKPIT_TAILSCALE_IMAGE` environment variable.

## Supported Versions

Only the latest tagged release on `main` receives security fixes.

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities. Instead, use GitHub's **Private Vulnerability Reporting** (Security tab -> *Report a vulnerability*) or contact the maintainer directly via GitHub profile. Include reproduction steps and impact; expect an initial response within 72 hours.
