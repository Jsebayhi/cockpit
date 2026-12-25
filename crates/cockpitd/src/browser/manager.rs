//! Per-BrowsingContext headless Chrome lifecycle management.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use cockpit_core::{BrowsingContextId, TabId};
use tokio::sync::Mutex as AsyncMutex;

use super::cdp_http::{cdp_create_target, cdp_http_json, cdp_http_raw, cdp_target_exists};

const MAX_TARGETS_PER_CONTEXT: usize = 24;

/// Locates a supported Chromium-based browser binary on the host.
#[must_use]
pub fn find_host_chromium_binary() -> Option<&'static str> {
    [
        "/usr/bin/google-chrome-stable",
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/brave-browser",
    ]
    .into_iter()
    .find(|&candidate| Path::new(candidate).is_file())
}

/// Creates `$XDG_STATE_HOME/cockpit/browsing-contexts/<id>` with strict `0700` permissions
/// and verifies it is not a symlink.
pub async fn ensure_profile_dir(bctx_id: &BrowsingContextId) -> Result<PathBuf, String> {
    let state_dir =
        crate::paths::ensure_cockpit_state_dir().map_err(|e| format!("state dir error: {e}"))?;
    let base_dir = state_dir.join("browsing-contexts");
    let profile_dir = base_dir.join(bctx_id.as_str());
    let base_for_fs = base_dir.clone();
    let prof_for_fs = profile_dir.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&base_for_fs)
            .map_err(|e| format!("failed to create browsing-contexts dir: {e}"))?;
        builder
            .create(&prof_for_fs)
            .map_err(|e| format!("failed to create profile dir: {e}"))?;
        let meta = std::fs::symlink_metadata(&prof_for_fs)
            .map_err(|e| format!("failed to stat profile dir: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err("refusing to use symlink or non-directory as browser profile".to_owned());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&base_for_fs, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("failed to chmod browsing-contexts dir: {e}"))?;
            std::fs::set_permissions(&prof_for_fs, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("failed to chmod profile dir: {e}"))?;
        }
        Ok(())
    })
    .await
    .map_err(|_| "profile dir task failed".to_owned())??;
    Ok(profile_dir)
}

pub(super) struct TargetEntry {
    pub(super) target_id: String,
    pub(super) ws_url: String,
    pub(super) viewers: usize,
}

pub(super) struct ManagedBrowser {
    pub(super) debug_port: u16,
    pub(super) child: tokio::process::Child,
    pub(super) targets: HashMap<TabId, TargetEntry>,
}

#[derive(Default)]
pub(super) struct ContextBrowserSlot {
    pub(super) browser: Option<ManagedBrowser>,
}

/// Manages lazy-spawned per-`BrowsingContext` Chrome processes with per-context async locks
/// so one slow launch never stalls other BrowsingContexts.
#[derive(Default)]
pub struct BrowserManager {
    slots: StdMutex<HashMap<BrowsingContextId, Arc<AsyncMutex<ContextBrowserSlot>>>>,
    active_debug_ports: StdMutex<HashMap<BrowsingContextId, u16>>,
}

impl BrowserManager {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn slot_for(
        &self,
        bctx_id: &BrowsingContextId,
    ) -> Arc<AsyncMutex<ContextBrowserSlot>> {
        let mut map = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            map.entry(bctx_id.clone())
                .or_insert_with(|| Arc::new(AsyncMutex::new(ContextBrowserSlot::default()))),
        )
    }

    /// Returns all currently active Chrome CDP debug ports (blocked from in-tab navigation).
    #[must_use]
    pub fn active_debug_ports(&self) -> Vec<u16> {
        self.active_debug_ports
            .lock()
            .map(|m| m.values().copied().collect())
            .unwrap_or_default()
    }

    /// Gracefully stops (`SIGTERM` + 1.5s grace -> `SIGKILL`) the headless Chrome for `bctx_id`.
    pub async fn stop_context(&self, bctx_id: &BrowsingContextId) {
        let slot = self.slot_for(bctx_id);
        let mut guard = slot.lock().await;
        if let Some(mut mb) = guard.browser.take() {
            graceful_stop_child(&mut mb.child).await;
        }
        if let Ok(mut ports) = self.active_debug_ports.lock() {
            ports.remove(bctx_id);
        }
    }

    /// Gracefully stops all managed headless Chrome instances (called on daemon shutdown).
    pub async fn stop_all(&self) {
        let ids: Vec<BrowsingContextId> = self
            .slots
            .lock()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        for id in ids {
            self.stop_context(&id).await;
        }
    }

    /// Closes a specific CDP target when its `TabKind::Web` tab is closed.
    pub async fn close_tab(&self, bctx_id: &BrowsingContextId, tab_id: TabId) {
        let slot = self.slot_for(bctx_id);
        let mut guard = slot.lock().await;
        if let Some(mb) = guard.browser.as_mut() {
            if let Some(entry) = mb.targets.remove(&tab_id) {
                let path = format!("/json/close/{}", entry.target_id);
                let _ = cdp_http_raw(mb.debug_port, "GET", &path).await;
            }
        }
    }

    /// Increments active viewer count for `(bctx_id, tab_id)` and returns `(ws_url, is_fresh)`.
    pub async fn acquire_tab_cdp_ws(
        &self,
        bctx_id: &BrowsingContextId,
        tab_id: TabId,
    ) -> Result<(String, bool), String> {
        let slot = self.slot_for(bctx_id);
        let mut guard = slot.lock().await;

        let needs_spawn = match guard.browser.as_mut() {
            Some(mb) => match mb.child.try_wait() {
                Ok(Some(_)) | Err(_) => {
                    guard.browser = None;
                    true
                }
                Ok(None) => false,
            },
            None => true,
        };

        if needs_spawn {
            let mb = spawn_headless_browser(bctx_id).await?;
            let port = mb.debug_port;
            guard.browser = Some(mb);
            if let Ok(mut ports) = self.active_debug_ports.lock() {
                ports.insert(bctx_id.clone(), port);
            }
        }

        let Some(mb) = guard.browser.as_mut() else {
            return Err("browser instance unavailable".to_owned());
        };

        if let Some(existing) = mb.targets.get_mut(&tab_id) {
            if cdp_target_exists(mb.debug_port, &existing.ws_url).await {
                existing.viewers = existing.viewers.saturating_add(1);
                return Ok((existing.ws_url.clone(), false));
            }
            mb.targets.remove(&tab_id);
        }

        if mb.targets.len() >= MAX_TARGETS_PER_CONTEXT {
            return Err(format!(
                "maximum open web tabs ({MAX_TARGETS_PER_CONTEXT}) reached for this Browsing Context"
            ));
        }

        let (target_id, ws_url) = cdp_create_target(mb.debug_port).await?;
        mb.targets.insert(
            tab_id,
            TargetEntry {
                target_id,
                ws_url: ws_url.clone(),
                viewers: 1,
            },
        );
        Ok((ws_url, true))
    }

    /// Decrements viewer refcount; returns `true` when the last viewer disconnected.
    pub async fn release_tab_viewer(&self, bctx_id: &BrowsingContextId, tab_id: TabId) -> bool {
        let slot = self.slot_for(bctx_id);
        let mut guard = slot.lock().await;
        if let Some(mb) = guard.browser.as_mut() {
            if let Some(entry) = mb.targets.get_mut(&tab_id) {
                entry.viewers = entry.viewers.saturating_sub(1);
                return entry.viewers == 0;
            }
        }
        true
    }
}

async fn graceful_stop_child(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        let _ = tokio::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        if tokio::time::timeout(Duration::from_millis(1500), child.wait())
            .await
            .is_ok()
        {
            return;
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

pub(super) async fn pick_ephemeral_loopback_port() -> Result<u16, String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("failed to allocate debug port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("failed to read debug port: {e}"))?
        .port();
    drop(listener);
    Ok(port)
}

fn remove_chrome_singleton_files(profile_dir: &Path) {
    for name in ["SingletonLock", "SingletonSocket", "SingletonCookie"] {
        let _ = std::fs::remove_file(profile_dir.join(name));
    }
}

/// Cleans up stale `SingletonLock` files from crashed Chrome/reboots or orphaned `--headless=new`
/// Chrome processes left behind by a previous `cockpitd` instance, while NEVER touching a live
/// user-opened desktop Chrome window.
pub(super) async fn cleanup_stale_or_orphaned_chrome_lock(profile_dir: &Path) {
    let lock_path = profile_dir.join("SingletonLock");
    let Ok(target) = std::fs::read_link(&lock_path) else {
        return;
    };
    let target_str = target.to_string_lossy();
    let Some((_, pid_str)) = target_str.rsplit_once('-') else {
        return;
    };
    let Ok(pid) = pid_str.parse::<u32>() else {
        return;
    };
    if pid == 0 {
        return;
    }

    let proc_dir = PathBuf::from(format!("/proc/{pid}"));
    if !proc_dir.exists() {
        remove_chrome_singleton_files(profile_dir);
        return;
    }

    let Ok(cmdline_bytes) = std::fs::read(proc_dir.join("cmdline")) else {
        return;
    };
    let expected_data_dir = format!("--user-data-dir={}", profile_dir.display());
    let args: Vec<String> = cmdline_bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    let is_orphaned_headless =
        args.iter().any(|a| a == "--headless=new") && args.iter().any(|a| a == &expected_data_dir);
    if !is_orphaned_headless {
        return;
    }

    let _ = tokio::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    for _ in 0..30 {
        if !proc_dir.exists() {
            remove_chrome_singleton_files(profile_dir);
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = tokio::process::Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    if !proc_dir.exists() {
        remove_chrome_singleton_files(profile_dir);
    }
}

async fn spawn_headless_browser(bctx_id: &BrowsingContextId) -> Result<ManagedBrowser, String> {
    let Some(browser_bin) = find_host_chromium_binary() else {
        return Err(
            "No Chrome/Chromium binary found on host (/usr/bin/google-chrome-stable or /usr/bin/chromium)"
                .to_owned(),
        );
    };
    let profile_dir = ensure_profile_dir(bctx_id).await?;
    cleanup_stale_or_orphaned_chrome_lock(&profile_dir).await;
    let debug_port = pick_ephemeral_loopback_port().await?;

    let mut user_data_arg = OsString::from("--user-data-dir=");
    user_data_arg.push(&profile_dir);

    let mut cmd = tokio::process::Command::new(browser_bin);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("COCKPIT_") {
            cmd.env_remove(&k);
        }
    }
    cmd.arg("--headless=new")
        .arg("--disable-gpu")
        .arg("--disable-dev-shm-usage")
        .arg(user_data_arg)
        .arg(format!("--remote-debugging-port={debug_port}"))
        .arg("--remote-debugging-address=127.0.0.1")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-extensions")
        .arg("--disable-backgrounding-occluded-windows")
        .arg("--disable-renderer-backgrounding")
        .arg("--disable-background-timer-throttling")
        .arg("--disable-features=CalculateNativeWinOcclusion")
        .arg("--window-size=1280,800")
        .arg("about:blank")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn headless Chrome: {e}"))?;

    for _ in 0..100 {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "Chrome exited early ({status}); close any open local window using this Browsing Context profile first"
            ));
        }
        if cdp_http_json(debug_port, "GET", "/json/version")
            .await
            .is_ok()
        {
            return Ok(ManagedBrowser {
                debug_port,
                child,
                targets: HashMap::new(),
            });
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    graceful_stop_child(&mut child).await;
    Err("timed out waiting for Chrome DevTools Protocol to start".to_owned())
}
