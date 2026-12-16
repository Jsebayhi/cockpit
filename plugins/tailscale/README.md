# Cockpit Tailscale Userspace Sidecar Plugin

Exposes **only** Cockpit over your private Tailscale tailnet (`https://cockpit.<your-tailnet>.ts.net`) **without installing or activating Tailscale on your host machine**.

## How It Works
* Runs `tailscale/tailscale:stable` inside an isolated `--rm` Docker container in userspace networking mode (`TS_USERSPACE=true`, zero host routing/DNS changes, zero `NET_ADMIN`, zero `--network=host`).
* Bind-mounts **only** `$XDG_RUNTIME_DIR/cockpit/ingress/remote-ingress.sock` into the container — the container cannot reach SSH or any other port on your host.
* Persists node identity in `$XDG_STATE_HOME/cockpit/plugins/tailscale/` so you only authenticate once.

## Setup
1. Install the plugin:
   ```bash
   just plugin-install tailscale
   ```
2. Refresh Cockpit Studio (`http://127.0.0.1:7000`) and click **`[○ VPN]`**:
   - Enter your Tailscale account email under **Allowed remote user** and click **Save** (takes effect immediately, zero daemon restart; persisted to `~/.config/cockpit/remote.json` with `0600` permissions).
   - Click **Start VPN**. On first run, click **Sign in** in the popover to authorize the container in your browser.

## Optional: Headless Tailscale Auth Key
If you prefer non-interactive authentication via a Tailscale Auth Key (`tskey-auth-...`), place it in a `0600` env file (passed to Docker via `--env-file`, never via CLI arguments):
```bash
umask 077 && mkdir -p ~/.config/cockpit/plugins
printf 'TS_AUTHKEY=tskey-auth-...\n' > ~/.config/cockpit/plugins/tailscale.env
```

## Uninstall
```bash
just plugin-uninstall tailscale
```
