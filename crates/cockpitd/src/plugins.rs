//! Generic `systemd --user` plugin slot discovery, single-flight lifecycle control,
//! atomic status file parsing, and the dedicated `remote-ingress.sock` Unix socket listener.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use cockpit_core::{PluginId, PluginSlot, PluginSnapshot, PluginState, PluginStatusFile};
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use tokio::process::Command;
use tokio::sync::watch;

const MAX_STATUS_FILE_BYTES: u64 = 4096;
const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(10);
const STATUS_QUERY_TIMEOUT: Duration = Duration::from_secs(5);

/// Metadata parsed from a `cockpit-plugin-<id>.service` unit file.
#[derive(Debug, Clone)]
pub struct DiscoveredPlugin {
    pub id: PluginId,
    pub label: String,
    pub slot: PluginSlot,
    pub description: Option<String>,
}

/// Per-plugin single-flight lock registry preventing start/stop race storms.
#[derive(Default)]
pub struct PluginLocks {
    inner: Mutex<HashMap<PluginId, Arc<tokio::sync::Mutex<()>>>>,
}

impl PluginLocks {
    pub fn lock_for(&self, id: &PluginId) -> Arc<tokio::sync::Mutex<()>> {
        if let Ok(mut map) = self.inner.lock() {
            return map
                .entry(id.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone();
        }
        Arc::new(tokio::sync::Mutex::new(()))
    }
}

fn systemd_user_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })?;
    Some(base.join("systemd").join("user"))
}

fn runtime_cockpit_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)?;
    Some(base.join("cockpit"))
}

fn title_case_id(id: &str) -> String {
    let mut chars = id.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
    }
}

/// Parses optional `X-Cockpit-Label`, `X-Cockpit-Slot`, and `Description` from a systemd unit file.
#[must_use]
pub fn parse_unit_metadata(id: PluginId, contents: &str) -> DiscoveredPlugin {
    let mut label: Option<String> = None;
    let mut slot = PluginSlot::Ingress;
    let mut description: Option<String> = None;
    let mut in_unit_section = false;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_unit_section = line == "[Unit]";
            continue;
        }
        if !in_unit_section {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if key == "X-Cockpit-Label" && !val.is_empty() {
                label = Some(val.chars().take(24).collect());
            } else if key == "X-Cockpit-Slot" {
                slot = if val.eq_ignore_ascii_case("tool") {
                    PluginSlot::Tool
                } else {
                    PluginSlot::Ingress
                };
            } else if key == "Description" && !val.is_empty() {
                description = Some(val.chars().take(160).collect());
            }
        }
    }

    DiscoveredPlugin {
        label: label.unwrap_or_else(|| title_case_id(id.as_str())),
        id,
        slot,
        description,
    }
}

/// Discovers all valid `cockpit-plugin-<id>.service` units in `$XDG_CONFIG_HOME/systemd/user/`.
#[must_use]
pub fn discover_plugins() -> Vec<DiscoveredPlugin> {
    let Some(dir) = systemd_user_dir() else {
        return Vec::new();
    };
    discover_plugins_in_dir(&dir)
}

/// Pure directory-scoped discovery helper (directly unit-testable with temp dirs).
#[must_use]
pub fn discover_plugins_in_dir(dir: &Path) -> Vec<DiscoveredPlugin> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix("cockpit-plugin-") else {
            continue;
        };
        let Some(raw_id) = rest.strip_suffix(".service") else {
            continue;
        };
        let Ok(id) = PluginId::new(raw_id) else {
            continue;
        };
        let contents = fs::read_to_string(entry.path()).unwrap_or_default();
        out.push(parse_unit_metadata(id, &contents));
    }
    out.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
    out
}

/// Reads and sanitizes an optional `$XDG_RUNTIME_DIR/cockpit/plugins/<id>.status.json` file (<= 4 KiB).
#[must_use]
pub fn read_status_file(path: &Path) -> Option<PluginStatusFile> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_STATUS_FILE_BYTES {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    let parsed: PluginStatusFile = serde_json::from_str(&raw).ok()?;
    Some(parsed.sanitized())
}

async fn query_systemd_state(unit: &str) -> PluginState {
    let mut cmd = Command::new("systemctl");
    cmd.args(["--user", "is-active", "--", unit]);
    let Ok(Ok(output)) = tokio::time::timeout(STATUS_QUERY_TIMEOUT, cmd.output()).await else {
        return PluginState::Stopped;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    match text.trim() {
        "active" => PluginState::Active,
        "activating" | "reloading" => PluginState::Starting,
        "failed" => PluginState::Error,
        _ => PluginState::Stopped,
    }
}

/// Builds a live `PluginSnapshot` combining `systemd --user` state and optional `.status.json`.
pub async fn inspect_plugin(plugin: &DiscoveredPlugin, can_manage: bool) -> PluginSnapshot {
    let unit = plugin.id.systemd_unit_name();
    let systemd_state = query_systemd_state(&unit).await;

    let status_file = if systemd_state != PluginState::Stopped {
        runtime_cockpit_dir()
            .map(|d| {
                d.join("plugins")
                    .join(format!("{}.status.json", plugin.id.as_str()))
            })
            .and_then(|p| read_status_file(&p))
    } else {
        None
    };

    match status_file {
        Some(sf) => {
            // Authoritative systemd overrides prevent stale `.status.json` from masking crashes
            // (`Error`) or stalling UI polling immediately after `systemctl --user start`.
            let (effective_state, effective_summary) = if systemd_state == PluginState::Error {
                let err_summary = if sf.state == PluginState::Error {
                    sf.summary
                } else {
                    None
                };
                (
                    PluginState::Error,
                    err_summary.or_else(|| plugin.description.clone()),
                )
            } else if sf.state == PluginState::Stopped {
                (PluginState::Starting, Some("Starting plugin...".to_owned()))
            } else {
                (sf.state, sf.summary.or_else(|| plugin.description.clone()))
            };
            let show_url = matches!(
                effective_state,
                PluginState::Active | PluginState::NeedsAction
            );
            PluginSnapshot {
                id: plugin.id.clone(),
                label: plugin.label.clone(),
                slot: plugin.slot,
                state: effective_state,
                summary: effective_summary,
                url: if show_url { sf.url } else { None },
                url_label: if show_url { sf.url_label } else { None },
                can_manage,
            }
        }
        None => PluginSnapshot {
            id: plugin.id.clone(),
            label: plugin.label.clone(),
            slot: plugin.slot,
            state: systemd_state,
            summary: plugin.description.clone(),
            url: None,
            url_label: None,
            can_manage,
        },
    }
}

/// Lists all discovered plugins with their live status.
pub async fn list_plugin_snapshots(can_manage: bool) -> Vec<PluginSnapshot> {
    let plugins = discover_plugins();
    let mut out = Vec::with_capacity(plugins.len());
    for plugin in &plugins {
        out.push(inspect_plugin(plugin, can_manage).await);
    }
    out
}

/// Starts or stops a validated `cockpit-plugin-<id>.service` unit under single-flight lock.
pub async fn run_plugin_action(
    locks: &PluginLocks,
    id: &PluginId,
    action: &str,
    can_manage: bool,
) -> Result<PluginSnapshot, String> {
    let plugins = discover_plugins();
    let Some(plugin) = plugins.into_iter().find(|p| &p.id == id) else {
        return Err(format!("plugin '{}' is not installed", id.as_str()));
    };

    let guard_mutex = locks.lock_for(id);
    let _guard = guard_mutex.lock().await;

    let unit = id.systemd_unit_name();
    let mut cmd = Command::new("systemctl");
    cmd.args(["--user", action, "--", &unit]);
    let res = tokio::time::timeout(SYSTEMCTL_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("timed out running '{action}' on plugin '{}'", id.as_str()))?
        .map_err(|_| format!("failed to invoke systemctl for plugin '{}'", id.as_str()))?;

    if !res.status.success() {
        return Err(format!(
            "plugin '{}' failed to {} (check journalctl --user -u {})",
            id.as_str(),
            action,
            unit
        ));
    }

    Ok(inspect_plugin(&plugin, can_manage).await)
}

/// Serves HTTP/1.1 + WebSocket traffic on `$XDG_RUNTIME_DIR/cockpit/remote-ingress.sock` (`0600`)
/// for external reverse proxies and containerized tunnels (physically separate from loopback trust).
#[cfg(unix)]
pub async fn serve_remote_ingress_unix_socket(
    router: Router,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    use std::os::unix::fs::PermissionsExt;

    let Some(dir) = runtime_cockpit_dir() else {
        tracing::warn!("XDG_RUNTIME_DIR not set; skipping remote-ingress.sock listener");
        return;
    };
    if let Err(err) = fs::create_dir_all(&dir) {
        tracing::error!("Failed to create runtime dir {}: {err}", dir.display());
        return;
    }
    if let Err(err) = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)) {
        tracing::error!("Failed to chmod 0700 {}: {err}", dir.display());
        return;
    }
    let plugins_dir = dir.join("plugins");
    if let Err(err) = fs::create_dir_all(&plugins_dir)
        .and_then(|()| fs::set_permissions(&plugins_dir, fs::Permissions::from_mode(0o700)))
    {
        tracing::error!(
            "Failed to prepare plugins status dir {}: {err}",
            plugins_dir.display()
        );
        return;
    }
    // Dedicated socket-only directory so container plugins can bind-mount the directory
    // and survive `cockpitd` restarts without stale socket inodes (zero exposure to tmux.sock).
    let ingress_dir = dir.join("ingress");
    if let Err(err) = fs::create_dir_all(&ingress_dir)
        .and_then(|()| fs::set_permissions(&ingress_dir, fs::Permissions::from_mode(0o700)))
    {
        tracing::error!(
            "Failed to prepare ingress dir {}: {err}",
            ingress_dir.display()
        );
        return;
    }

    let sock_path = ingress_dir.join("remote-ingress.sock");
    let _ = fs::remove_file(&sock_path);

    let listener = match tokio::net::UnixListener::bind(&sock_path) {
        Ok(l) => l,
        Err(err) => {
            tracing::error!("Failed to bind {}: {err}", sock_path.display());
            return;
        }
    };
    if let Err(err) = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600)) {
        tracing::error!("Failed to chmod 0600 {}: {err}", sock_path.display());
        let _ = fs::remove_file(&sock_path);
        return;
    }
    tracing::info!(
        "cockpitd remote-ingress Unix socket listening on {}",
        sock_path.display()
    );

    let (conn_cancel_tx, conn_cancel_rx) = watch::channel(false);
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                tracing::info!("remote-ingress.sock listener shutting down");
                break;
            }
            accepted = listener.accept() => {
                let Ok((stream, _addr)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                let svc = router.clone();
                let mut cancel = conn_cancel_rx.clone();
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let hyper_svc = TowerToHyperService::new(svc);
                    let conn = hyper::server::conn::http1::Builder::new()
                        .serve_connection(io, hyper_svc)
                        .with_upgrades();
                    tokio::pin!(conn);
                    tokio::select! {
                        _ = conn.as_mut() => {}
                        _ = cancel.changed() => {
                            conn.as_mut().graceful_shutdown();
                            let _ = tokio::time::timeout(Duration::from_secs(2), conn).await;
                        }
                    }
                });
            }
        }
    }

    let _ = conn_cancel_tx.send(true);
    let _ = fs::remove_file(&sock_path);
}
