# Organizing & Versioning First-Party Plugins in the Cockpit Repo

First-party plugins (starting with `tailscale`) live inside the `cockpit` repository so they are **versioned, tested, and released in lockstep** with `cockpitd` — while remaining **100% decoupled** from the Rust workspace (`crates/`) to preserve **ADR 001 (Zero VPN Code In-App)**.

---

## 1. Repository Layout

First-party plugins live under a dedicated top-level `plugins/` directory (sibling to `crates/`, `docs/`, and `scripts/`):

```text
cockpit/
├── Cargo.toml                  # Rust workspace (ONLY crates/* — zero plugin deps)
├── crates/                     # Pure Cockpit daemon & domain crates
├── docs/spec/07-plugins/       # Plugin specification & authoring guide
├── plugins/                    # First-party opt-in plugins (versioned with repo)
│   └── tailscale/
│       ├── README.md           # Prerequisites, setup, and troubleshooting
│       ├── cockpit-plugin-tailscale.service  # systemd --user unit
│       ├── run.sh              # Userspace tailscale container runner + status.json writer
│       ├── serve.json          # Proxies HTTPS :443 -> http+unix:///run/cockpit/remote-ingress.sock
│       ├── install.sh          # Installs unit + scripts to XDG user dirs (opt-in)
│       └── uninstall.sh        # Cleanly stops & removes unit, container, and runtime files
└── scripts/
```

---

## 2. Why This Layout Works

* **Lockstep Versioning:** Every `just ship` release (`v0.6.0`, `v0.7.0`, ...) tags both `cockpitd` and `plugins/tailscale/` together, so socket paths, status schemas, and headers never drift.
* **Strict ADR 001 Isolation:** `crates/` has zero compile-time or runtime dependency on `plugins/`. The architecture boundary test guarantees zero VPN vendor crates or logic ever enter `cockpit-core` or `cockpitd`.
* **Zero Footprint Unless Installed:** Users who don't use Tailscale never run `install.sh` and see zero VPN UI chrome.
* **Drop-In Pattern for Future Plugins:** Adding `plugins/cloudflared/`, `plugins/wireguard/`, or `plugins/ngrok/` follows the exact same self-contained folder convention (`README.md`, `cockpit-plugin-<id>.service`, `run.sh`, `install.sh`, `uninstall.sh`).

---

## 3. Installation & Upgrade Ergonomics (`Justfile`)

Expose two generic recipes in `Justfile` (never hardcoding a specific plugin name):

* `just plugin-install <name>` — executes `./plugins/<name>/install.sh` (copies scripts into `~/.local/libexec/cockpit/plugins/<name>/`, installs `cockpit-plugin-<name>.service` into `~/.config/systemd/user/`, and runs `systemctl --user daemon-reload`).
* `just plugin-uninstall <name>` — executes `./plugins/<name>/uninstall.sh` (stops & disables the unit, removes unit + installed scripts, reloads systemd).

On `just ship`, installed first-party plugins can optionally be refreshed cleanly without stopping active tunnels unless the unit changed.
