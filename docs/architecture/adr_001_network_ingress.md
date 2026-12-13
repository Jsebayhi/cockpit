# ADR 001: Network Ingress & VPN Agnosticism

## Status: ACCEPTED

## Context & Problem Statement
Cockpit must be accessible remotely from nomadic devices (kitchen laptop, smartphone, tablet) across diverse network topologies:
1. **Home Local Area Network (LAN):** Direct Wi-Fi access (e.g. `http://192.168.1.50:8765`) with zero external VPN dependencies.
2. **Virtual Private Networks (VPN):** Tailscale, Headscale, WireGuard, ZeroTier, or corporate mesh networks.
3. **Zero-Trust Ingress:** Cloudflare Tunnels, Caddy/Nginx reverse proxies with Let's Encrypt TLS, or containerized Docker setups.

A key architectural question arises: **Should network fabric (such as Tailscale) be embedded directly inside Cockpit as an in-app integration (e.g., using `tsnet` in the application binary), or should network ingress remain strictly an external deployment concern?**

---

## Decision

Cockpit will treat networking, VPNs, and remote ingress as **Strictly Orthogonal Deployment Concerns**. Cockpit will **NOT** embed Tailscale or any specific VPN client into its application runtime or backend binaries.

### The Ingress Architecture Contract
1. **Protocol & Fabric Neutrality:**
   * The Cockpit Host Daemon is a pure, standards-compliant HTTP/WebSocket server.
   * By default, it binds to loopback (`127.0.0.1:8765`) or all interfaces (`0.0.0.0:8765` via `--host 0.0.0.0`).
   * It makes zero assumptions about whether the incoming TCP packet arrived via Ethernet, Wi-Fi, WireGuard, Tailscale, or an SSH tunnel.

2. **Pluggable Ingress Topologies:**
   * **Home LAN (No VPN):** Connecting from your kitchen laptop on home Wi-Fi requires zero setup. You navigate to `http://192.168.1.X:8765`.
   * **Tailscale (Host-Level):** If the host runs the standard Tailscale client (`tailscale up`), Cockpit is reachable at `http://my-host.tailnet.ts.net:8765` automatically.
   * **Containerized Sidecar (Docker):** Users who prefer containerized isolation can deploy a Docker Compose stack where Cockpit shares network namespace with a Tailscale, WireGuard, or Cloudflare Tunnel sidecar container (`network_mode: service:tailscale`).
   * **Future-Proofing:** If you migrate tomorrow from Tailscale to WireGuard, Netbird, Nebula, or a private reverse proxy, Cockpit requires **zero code changes or re-compilations**.

---

## Required In-App Accommodations

While ingress transport is external, exposing Cockpit to non-loopback networks (`0.0.0.0`) imposes three mandatory in-app security and networking responsibilities:

### 1. Minimal Zero-Trust Authentication Gate
* When bound to `0.0.0.0` (LAN/VPN), Cockpit must never serve unauthenticated terminals to the local network.
* Cockpit enforces a simple, robust authentication mechanism:
  * **Bearer Token / Setup Passkey:** Configured via `COCKPIT_AUTH_TOKEN` or auto-generated on first launch into `~/.config/cockpit/auth.token`.
  * **Session Cookie:** Logging in once sets an `HttpOnly`, `SameSite=Lax` session cookie.

### 2. Reverse Proxy Port Routing
* **Deterministic Reverse Proxy (`/_cockpit/proxy/<port>/<path>`):** Cockpit routes traffic to local development servers through an authenticated reverse proxy gateway with bidirectional header rewriting (Host, Origin, Location, Set-Cookie).
* **Frame-Busting & Asset Resolution:** The reverse proxy strips `X-Frame-Options` and `frame-ancestors` from proxied development servers, allowing seamless rendering inside the sandboxed preview iframe without custom DNS or service workers.

### 3. Network Interface Isolation & Office Stealth Mode
To prevent coworkers on a corporate office Wi-Fi / Ethernet subnet from scanning or reaching Cockpit, Cockpit must support strict **Interface & IP Binding Modes**:
* **`--network local` (Loopback Only):** Binds strictly to `127.0.0.1`. No external traffic accepted.
* **`--network tailscale` (Office Stealth Mode):** Binds strictly to `127.0.0.1` and the host's Tailscale interface IP (`100.x.y.z`). It does **not** listen on `eth0` or `wlan0`. Corporate office network packets are rejected at the kernel socket level (`Connection Refused`). Only your authenticated Tailscale devices (e.g. phone) can connect.
* **`--network lan` (Home Mode):** Binds to `0.0.0.0`, allowing direct connection over home Wi-Fi without VPN.
* **Defense-in-Depth CIDR Firewall Middleware:** Fast-path reject any request whose client IP does not fall within loopback or the Tailscale CGNAT block (`100.64.0.0/10`).

---

## Consequences

### Positive
* **Zero Vendor Lock-in:** Completely decoupled from Tailscale, Cloudflare, or any commercial vendor.
* **Offline LAN Resilience:** If the internet connection drops or Tailscale's control plane experiences an outage, Cockpit remains 100% accessible across your local home Wi-Fi.
* **Minimal Code Footprint:** No complex Go CGo/FFI bindings or userspace network stack overhead embedded into Python or Rust.

### Negative / Trade-offs
* Users wanting WAN remote access outside their home LAN must ensure an ingress mechanism (Tailscale daemon, WireGuard, or port-forwarding) is running on the host OS or in Docker.
