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
use serde::{Deserialize, Serialize};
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

fn cockpit_config_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })?;
    Some(base.join("cockpit"))
}

#[derive(Debug, Serialize, Deserialize)]
struct RemoteIdentityFile {
    allowed_user: String,
}

/// Validates and normalizes an allowed remote user identity string.
pub fn normalize_remote_allowed_user(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if s.len() > 254 {
        return Err("allowed remote user exceeds 254 characters".to_owned());
    }
    if s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("allowed remote user must not contain whitespace or control chars".to_owned());
    }
    Ok(Some(s.to_owned()))
}

/// Loads persisted `remote.json` from `config_dir` (`$XDG_CONFIG_HOME/cockpit`).
#[must_use]
pub fn load_remote_allowed_user_from_dir(config_dir: &Path) -> Option<String> {
    let path = config_dir.join("remote.json");
    let meta = fs::metadata(&path).ok()?;
    if meta.len() > MAX_STATUS_FILE_BYTES {
        return None;
    }
    let raw = fs::read_to_string(&path).ok()?;
    let parsed: RemoteIdentityFile = serde_json::from_str(&raw).ok()?;
    normalize_remote_allowed_user(Some(&parsed.allowed_user))
        .ok()
        .flatten()
}

/// Loads persisted `remote.json` from `$XDG_CONFIG_HOME/cockpit`.
#[must_use]
pub fn load_remote_allowed_user() -> Option<String> {
    let dir = cockpit_config_dir()?;
    load_remote_allowed_user_from_dir(&dir)
}

/// Atomically persists (or removes) `remote.json` (`0600`) inside `config_dir` (`0700`).
pub fn save_remote_allowed_user_to_dir(
    config_dir: &Path,
    user: Option<&str>,
) -> Result<Option<String>, String> {
    let normalized = normalize_remote_allowed_user(user)?;
    let path = config_dir.join("remote.json");
    let Some(val) = normalized else {
        if let Err(err) = fs::remove_file(&path) {
            if err.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("failed to remove remote.json: {err}"));
            }
        }
        return Ok(None);
    };

    fs::create_dir_all(config_dir)
        .map_err(|e| format!("failed to create cockpit config dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(config_dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("failed to set 0700 on cockpit config dir: {e}"))?;
    }

    let payload = serde_json::to_string_pretty(&RemoteIdentityFile {
        allowed_user: val.clone(),
    })
    .map_err(|e| format!("failed to serialize remote.json: {e}"))?;
    let tmp = config_dir.join(format!("remote.json.tmp.{}", uuid::Uuid::new_v4().simple()));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("failed to create temp remote.json: {e}"))?;
        f.write_all(payload.as_bytes())
            .and_then(|()| f.sync_all())
            .map_err(|e| format!("failed to write temp remote.json: {e}"))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, payload.as_bytes())
            .map_err(|e| format!("failed to write temp remote.json: {e}"))?;
    }
    fs::rename(&tmp, &path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("failed to replace remote.json: {e}")
    })?;
    Ok(Some(val))
}

/// Atomically persists (or removes) `$XDG_CONFIG_HOME/cockpit/remote.json` (`0600`).
pub fn save_remote_allowed_user(user: Option<&str>) -> Result<Option<String>, String> {
    let dir =
        cockpit_config_dir().ok_or_else(|| "cannot resolve XDG_CONFIG_HOME or HOME".to_owned())?;
    save_remote_allowed_user_to_dir(&dir, user)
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

const MAX_PLUGIN_LOG_BYTES: usize = 32 * 1024;

/// Reads the last 80 journal lines for a discovered `cockpit-plugin-<id>.service` unit.
pub async fn read_plugin_logs(id: &PluginId) -> Result<String, String> {
    let plugins = discover_plugins();
    if !plugins.iter().any(|p| &p.id == id) {
        return Err(format!("plugin '{}' is not installed", id.as_str()));
    }
    let unit = id.systemd_unit_name();
    let mut cmd = Command::new("journalctl");
    cmd.args([
        "--user",
        "-u",
        &unit,
        "-n",
        "80",
        "--no-pager",
        "-o",
        "short-iso",
    ]);
    let out = tokio::time::timeout(STATUS_QUERY_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("timed out reading logs for plugin '{}'", id.as_str()))?
        .map_err(|_| format!("failed to invoke journalctl for plugin '{}'", id.as_str()))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    if text.trim().is_empty() && !out.stderr.is_empty() {
        text = String::from_utf8_lossy(&out.stderr).into_owned();
    }
    if text.len() > MAX_PLUGIN_LOG_BYTES {
        let mut start = text.len().saturating_sub(MAX_PLUGIN_LOG_BYTES);
        while start < text.len() && !text.is_char_boundary(start) {
            start = start.saturating_add(1);
        }
        text = text.split_off(start);
    }
    Ok(text)
}

/// Serves HTTP/1.1 + WebSocket traffic on `$XDG_RUNTIME_DIR/cockpit/ingress/remote-ingress.sock` (`0600`)
/// for external reverse proxies and containerized tunnels (physically separate from loopback trust).
#[cfg(unix)]
pub async fn serve_remote_ingress_unix_socket(router: Router, shutdown_rx: watch::Receiver<bool>) {
    let Some(dir) = runtime_cockpit_dir() else {
        tracing::warn!("XDG_RUNTIME_DIR not set; skipping remote-ingress.sock listener");
        return;
    };
    serve_remote_ingress_unix_socket_at(&dir, router, shutdown_rx).await;
}

/// Path-injectable implementation of `serve_remote_ingress_unix_socket` for hermetic testing.
#[cfg(unix)]
pub async fn serve_remote_ingress_unix_socket_at(
    dir: &Path,
    router: Router,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    use std::os::unix::fs::PermissionsExt;

    if let Err(err) = fs::create_dir_all(dir) {
        tracing::error!("Failed to create runtime dir {}: {err}", dir.display());
        return;
    }
    if let Err(err) = fs::set_permissions(dir, fs::Permissions::from_mode(0o700)) {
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
