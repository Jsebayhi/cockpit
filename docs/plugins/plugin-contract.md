# Cockpit Plugin Specification (`systemd --user` Service Slots)

Cockpit enforces **ADR 001 (Zero VPN Code In-App)**: `cockpitd` stays a pure host compute and workspace daemon with zero VPN vendor code, zero Docker socket access, and zero arbitrary command execution from configuration files.

External capabilities (such as a Tailscale userspace sidecar, Cloudflare Tunnel, or WireGuard tunnel) integrate with Cockpit through a minimal, XDG-pure **`systemd --user` Service Slot** contract.

---

## 1. Discovery & Naming Contract

* **Unit Pattern:** `cockpitd` discovers pre-installed `systemd --user` units whose names strictly match:
  * `^cockpit-plugin-[a-z0-9][a-z0-9-]{0,31}\.service$`
* **Domain Type (`cockpit-core`):**
  * `PluginId` newtype derived from the `<id>` segment (e.g., `cockpit-plugin-tailscale.service` -> `PluginId("tailscale")`).
  * Characters `.`, `/`, `..`, `@`, and uppercase letters are rejected at construction and deserialization (prevents path traversal and systemd template injection).
* **Optional Unit Metadata (`[Unit]` section):**
  * `Description=` — fallback subtitle if no status file exists.
  * `X-Cockpit-Label=<Label>` — short header pill label (defaults to title-cased `<id>`, e.g. `Tailscale` or `VPN`).
  * `X-Cockpit-Slot=ingress|tool` — UI placement slot (defaults to `ingress`).

---

## 2. Lifecycle Control (`systemd --user`)

`cockpitd` delegates all process supervision to `systemd --user` (never spawning long-lived child processes directly):

* **Hot-Redeploy Survivability:** Plugins run in their own systemd cgroup and survive `just ship` / `just deploy` restarts of `cockpitd.service` untouched.
* **Privilege Isolation:** `cockpitd.service` holds zero Docker, Podman, or `NET_ADMIN` privileges. Only the individual plugin unit invokes whatever runtime it needs (e.g., rootless Podman or Docker).
* **Allowed Operations:** `cockpitd` invokes only `is-active`, `start`, and `stop` against validated `cockpit-plugin-<id>.service` unit names (always passing `--` before the unit name, never invoking a shell).
* **Concurrency & Timeouts:** Per-plugin single-flight async lock + hard `10s` timeout per start/stop call.

---

## 3. Runtime Status File Contract

Because `systemd` only knows `active | activating | inactive | deactivating | failed`, plugins that need to surface dynamic runtime state (such as a first-run OAuth login link or a live HTTPS URL) write an optional JSON status file:

* **Path:** `$XDG_RUNTIME_DIR/cockpit/plugins/<id>.status.json`
* **Permissions:** Directory `0700`, file `0600` (written atomically via same-directory temp file + `rename(2)`).
* **Size Cap:** `<= 4096` bytes (files exceeding 4 KiB or containing invalid JSON are ignored safely, falling back to systemd state).
* **Schema:**
```json
{
  "state": "stopped | starting | needs_action | active | error",
  "summary": "Sign in to connect this device",
  "url": "https://login.tailscale.com/a/example",
  "url_label": "Sign in"
}
```
* **Field Rules:**
  * `state` (required): algebraic enum `PluginState::{Stopped, Starting, NeedsAction, Active, Error}`.
  * `summary` (optional, max 160 chars): plain-text 1-line status shown in the popover (escaped as text in UI; never raw HTML, never raw stderr/secrets).
  * `url` (optional): must start with `https://` or `http://` (other schemes like `javascript:` are rejected by `cockpitd` and UI).
  * `url_label` (optional, max 32 chars): CTA button label for `url` (e.g., `"Sign in"`, `"Open"`).
* **Fallback Behavior:** If `<id>.status.json` does not exist or the systemd unit is `inactive`, `cockpitd` derives `PluginState` directly from systemd (`inactive` -> `Stopped`, `activating` -> `Starting`, `active` -> `Active`, `failed` -> `Error`). When stopping a plugin, the plugin should remove or update its `.status.json` to `{"state":"stopped"}`.

---

## 4. Dedicated Remote-Ingress Unix Socket

To let containerized or external tunnels expose Cockpit **without** host networking and **without** inheriting local desktop trust:

* **Socket Path:** `$XDG_RUNTIME_DIR/cockpit/ingress/remote-ingress.sock` (`0600` inside `0700` dir).
* **Strict Trust Boundary:** `cockpitd` tags every connection arriving on `remote-ingress.sock` with a dedicated `IngressChannel::RemoteProxy` extension — physically separate from `IngressChannel::Loopback` and `IngressChannel::HomeLan`.
* **Authentication on `remote-ingress.sock`:**
  * Always requires configured identity-header verification (`Tailscale-User-Login` matching the allowed user in `~/.config/cockpit/remote.json` or `COCKPIT_REMOTE_ALLOWED_USER`, fail-closed `403` if missing or mismatched).
  * Plugin lifecycle (`start`/`stop`/`logs`) and `PUT /api/v1/ingress/remote-user` remain strictly loopback-only (`403` over `remote-ingress.sock`). Toggling Home LAN (`POST /api/v1/ingress/lan`) is permitted for the authenticated remote owner.

---

## 5. HTTP API & UI Rendering Contract

* **Endpoints:**
  * `GET /api/v1/plugins` — lists all discovered plugins with `{ id, label, slot, state, summary, url, url_label, can_manage }`.
  * `POST /api/v1/plugins/{id}/start` — starts `cockpit-plugin-<id>.service` (loopback only).
  * `POST /api/v1/plugins/{id}/stop` — stops `cockpit-plugin-<id>.service` (loopback only).
  * `GET /api/v1/plugins/{id}/logs` — returns bounded `journalctl --user -n 80` output capped to 32 KiB for diagnostics (loopback only).
* **Header UI Rendering:**
  * `0` plugins installed -> zero extra UI chrome.
  * Each `slot == "ingress"` plugin renders as `[● <label>]` next to `[● LAN]`:
    * `active` -> solid green dot
    * `starting` / `needs_action` -> pulsing amber dot (UI polls every `2s` while popover is open)
    * `stopped` -> muted gray dot
    * `error` -> red dot
  * Clicking a pill always opens its popover (never toggles on accidental tap). On mobile (`<= 768px`) when more than 2 ingress pills exist, they collapse into a single status cluster button opening a thumb-friendly sheet.

---

## 6. Hard Security Invariants (Non-Negotiable)

* **Loopback-Only Control & Logs:** `POST /api/v1/plugins/{id}/start|stop` and `GET /api/v1/plugins/{id}/logs` return `403 Forbidden` on `HomeLan` and `RemoteProxy` channels; logs are capped to the last 80 lines / 32 KiB.
* **No HTTP Mutation of Plugin Definitions:** `cockpitd` never exposes `daemon-reload`, unit editing, arbitrary CLI args, or env var overrides over HTTP.
* **File-Editor Path Denylist:** Cockpit's workspace file-write APIs (`save`, `create`, `rename`, `delete`) hard-reject any canonicalized path inside `$XDG_CONFIG_HOME/systemd/`, `$XDG_CONFIG_HOME/containers/`, or `$XDG_CONFIG_HOME/cockpit/`.
* **Bounded Diagnostics:** Raw `journalctl` output is never exposed on `HomeLan` or `RemoteProxy` channels; only loopback requests may read bounded logs (`-n 80`, max 32 KiB).

---

## 7. Explicit v1 Non-Goals

To keep Cockpit fast and maintainable, v1 explicitly excludes:
* Custom plugin UI widgets, iframes, or webviews.
* In-process dynamic libraries, WASM runtimes, or long-lived RPC plugin daemons.
* Plugin marketplaces, auto-updaters, or generated settings forms.
