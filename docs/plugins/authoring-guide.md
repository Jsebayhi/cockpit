# Cockpit Plugin Authoring Guide

This guide walks through creating, testing, installing, and troubleshooting a Cockpit `systemd --user` plugin.

---

## 1. Prerequisites

* Linux host with `systemd --user` active (`systemctl --user status`).
* `cockpitd` running (listening on loopback `127.0.0.1:7000` and `$XDG_RUNTIME_DIR/cockpit/ingress/remote-ingress.sock`).

---

## 2. Minimal Example: Building a Plugin in 3 Files

Suppose you want to build a plugin named `demo` (`PluginId = "demo"`).

### Step A: Write the Runner Script

Save an executable script (e.g., `~/.local/libexec/cockpit/plugins/demo/run.sh`, `chmod 0755`) that atomically updates `$XDG_RUNTIME_DIR/cockpit/plugins/demo.status.json`:

```bash
#!/usr/bin/env bash
set -euo pipefail

STATUS_DIR="${XDG_RUNTIME_DIR}/cockpit/plugins"
STATUS_FILE="${STATUS_DIR}/demo.status.json"
mkdir -p -m 0700 "${STATUS_DIR}"

write_status() {
  local tmp="${STATUS_FILE}.tmp.$$"
  umask 077
  printf '%s\n' "$1" > "${tmp}"
  mv -f "${tmp}" "${STATUS_FILE}"
}

cleanup() {
  write_status '{"state":"stopped","summary":"Stopped"}'
}
trap cleanup EXIT INT TERM

write_status '{"state":"starting","summary":"Booting demo service..."}'
sleep 1
write_status '{"state":"active","summary":"Demo service running","url":"https://example.com","url_label":"Open"}'

# Keep foreground process alive while systemd supervises the unit
while true; do sleep 30; done
```

### Step B: Write the `systemd --user` Unit

Create `~/.config/systemd/user/cockpit-plugin-demo.service`:

```ini
[Unit]
Description=Cockpit Demo Plugin
X-Cockpit-Label=Demo
X-Cockpit-Slot=ingress

[Service]
Type=simple
ExecStart=%h/.local/libexec/cockpit/plugins/demo/run.sh
Restart=on-failure
RestartSec=2

[Install]
WantedBy=default.target
```

### Step C: Reload `systemd --user` and Verify

```bash
systemctl --user daemon-reload
systemctl --user start cockpit-plugin-demo.service
cat "${XDG_RUNTIME_DIR}/cockpit/plugins/demo.status.json"
systemctl --user stop cockpit-plugin-demo.service
```

Refresh Cockpit Studio at `http://127.0.0.1:7000`: **`[○ Demo]`** appears automatically in the top-right header.

---

## 3. Authoring a Remote-Ingress Tunnel Plugin (e.g., Tailscale, Cloudflared, WireGuard)

Remote-ingress plugins expose Cockpit over an external encrypted tunnel **without** exposing any other port on your host:

1. **Connect ONLY to the dedicated remote-ingress socket:**
   * Mount or forward to `$XDG_RUNTIME_DIR/cockpit/ingress/remote-ingress.sock` (never mount `$HOME`, never use `--network=host`).
2. **Pass verified user identity headers:**
   * Configure your tunnel/proxy to inject the verified user header (`Tailscale-User-Login` or your configured proxy identity header) and strip any client-supplied copy of that header.
3. **Handle first-run authentication with `needs_action`:**
   * When your tunnel requires interactive browser login (e.g. Tailscale `BackendState == "NeedsLogin"`), write:
     ```json
     {
       "state": "needs_action",
       "summary": "Sign in to connect this device",
       "url": "https://login.tailscale.com/a/...",
       "url_label": "Sign in"
     }
     ```
   * Cockpit automatically displays the CTA link and polls every 2 seconds until your plugin transitions to `"state": "active"` with the live HTTPS URL.
4. **Persist plugin state under XDG:**
   * Store node keys or credentials in `$XDG_STATE_HOME/cockpit/plugins/<id>/` (`0700`) so restarts don't require re-authentication.
   * For containerized plugins, always use `--rm` and label containers (`--label cockpit.role=plugin-<id>`) so zero stopped containers leak disk space.

---

## 4. Debugging & Uninstall

* **Inspect plugin logs:** `journalctl --user -u cockpit-plugin-<id>.service -f`
* **Inspect live status JSON:** `cat "$XDG_RUNTIME_DIR/cockpit/plugins/<id>.status.json"`
* **Uninstall cleanly:**
  ```bash
  systemctl --user disable --now cockpit-plugin-<id>.service
  rm -f ~/.config/systemd/user/cockpit-plugin-<id>.service
  rm -f "${XDG_RUNTIME_DIR}/cockpit/plugins/<id>.status.json"
  systemctl --user daemon-reload
  ```

---

## 5. Plugin Security Checklist

* Write `.status.json` atomically (`tmp` + `mv`) with `umask 077` (`0600`).
* Never write auth tokens, `TS_AUTHKEY`, or private keys into `.status.json`.
* Keep `.status.json` strictly under `4096` bytes and only emit `https://` or `http://` URLs.
* Clean up containers and write `{"state":"stopped"}` in your `EXIT`/`TERM` trap.
* Prefer rootless Podman or unprivileged `--rm` userspace containers with `--cap-drop=ALL` and no host network access.
