# Security Policy

Cockpit exposes local workspaces and interactive `tmux` sessions through `cockpitd`.

## Known Trade-Offs

- **CDN-Loaded Frontend Libraries:** Top-level CDN scripts and stylesheets use SHA-384 Subresource Integrity, but Monaco's AMD loader dynamically fetches editor sub-chunks from `https://cdn.jsdelivr.net` without SRI. Because the UI attaches to local `tmux` sessions, a compromise of `cdn.jsdelivr.net` or those npm packages would have full interactive terminal access. Offline vendoring is tracked for a future release.
- **Tailscale Plugin Image Tag:** `plugins/tailscale/run.sh` defaults to `tailscale/tailscale:stable`; security-conscious operators can pin an immutable image digest via the `COCKPIT_TAILSCALE_IMAGE` environment variable.
- **Web Tabs (Headless Chromium):** Embedded Web Tabs run a host-local headless Chromium process with persistent per-context profiles stored under `$XDG_STATE_HOME/cockpit/browsing-contexts/`.

## Supported Versions

Only the latest tagged release on `main` receives security fixes.

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities. Instead, use GitHub's **Private Vulnerability Reporting** (Security tab -> *Report a vulnerability*) or contact the maintainer directly via GitHub profile. Include reproduction steps and impact; expect an initial response within 72 hours.
