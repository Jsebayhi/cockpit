# Cockpit Tailscale Userspace Sidecar Plugin

Exposes **only** Cockpit over your private Tailscale tailnet (`https://cockpit.<your-tailnet>.ts.net`) **without installing or activating Tailscale on your host machine**.

## How It Works
* Runs `tailscale/tailscale:stable` inside an isolated `--rm` Docker container in userspace networking mode (`TS_USERSPACE=true`, zero host routing/DNS changes, zero `NET_ADMIN`, zero `--network=host`).
* Bind-mounts **only** `$XDG_RUNTIME_DIR/cockpit/remote-ingress.sock` into the container — the container cannot reach SSH or any other port on your host.
* Persists node identity in `$XDG_STATE_HOME/cockpit/plugins/tailscale/` so you only authenticate once.

## Setup
1. Set your allowed Tailscale email in `~/.config/cockpit/vpn.env` (so `remote-ingress.sock` enforces fail-closed identity verification):
   ```bash
   umask 077 && mkdir -p ~/.config/cockpit
   printf 'COCKPIT_REMOTE_ALLOWED_USER=you@example.com\n' > ~/.config/cockpit/vpn.env
   systemctl --user restart cockpitd.service
   ```
2. Install the plugin:
   ```bash
   just plugin-install tailscale
   ```
3. Refresh Cockpit Studio (`http://127.0.0.1:7000`): click **`[○ VPN]`** -> **Start**. On first run, click **Sign in** to authorize the container in your browser.

## Uninstall
```bash
just plugin-uninstall tailscale
```
