//! Host-side Chrome/Chromium CDP manager for `BrowsingContext` Web Tabs.
//!
//! Launches one lazy-spawned `--headless=new` Chrome process per active `BrowsingContextId`
//! with an isolated `0700` `--user-data-dir`, enforces loopback SSRF protection both in Rust
//! and inside Chrome via CDP `Fetch.enable`, and bridges `Page.startScreencast` +
//! `Input.dispatch*` over WebSocket.

use std::collections::HashMap;
use std::ffi::OsString;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::str::FromStr;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use cockpit_core::{BrowsingContextId, TabId, WebTabUrl};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Mutex as AsyncMutex;
use tokio_tungstenite::tungstenite::Message as TungMsg;

/// Maximum viewport dimension accepted from clients (prevents OOM screencast abuse).
pub const MAX_VIEWPORT_DIM: u32 = 2560;
pub const MIN_VIEWPORT_DIM: u32 = 240;
const MAX_CDP_HTTP_BYTES: u64 = 1024 * 1024;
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

/// Validates a Web Tab URL and rejects alternate/canonical loopback representations targeting
/// blocked ports (`cockpitd` loopback ports or active Chrome CDP debug ports).
pub fn validate_web_tab_target_url(raw: &str, blocked_ports: &[u16]) -> Result<WebTabUrl, String> {
    let url = WebTabUrl::new(raw).map_err(|e| e.to_string())?;
    let s = url.as_str();
    let (default_port, rest) = if let Some(r) = s.strip_prefix("https://") {
        (443_u16, r)
    } else if let Some(r) = s.strip_prefix("http://") {
        (80_u16, r)
    } else {
        return Err("unsupported scheme".to_owned());
    };
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or("");
    let (host, port_opt) = parse_authority_host_port(authority);
    let effective_port = port_opt.unwrap_or(default_port);

    if is_loopback_or_ambiguous_host(host) && blocked_ports.contains(&effective_port) {
        return Err(format!(
            "web tabs cannot navigate to blocked loopback port ({effective_port})"
        ));
    }
    Ok(url)
}

fn is_loopback_or_ambiguous_host(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() || h == "localhost" || h.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = IpAddr::from_str(&h) {
        return match ip {
            IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified(),
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6
                        .to_ipv4_mapped()
                        .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
            }
        };
    }
    // Reject non-canonical IPv4 encodings that Chromium normalizes (decimal `2130706433`,
    // hex `0x7f000001`, octal `0177.0.0.1`, shorthand `0`, `127.1`).
    if h.chars().all(|c| c.is_ascii_digit())
        || h.starts_with("0x")
        || h.split('.').all(|part| {
            !part.is_empty()
                && (part.chars().all(|c| c.is_ascii_digit())
                    || part.strip_prefix("0x").is_some_and(|hex| {
                        !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit())
                    }))
        })
    {
        return true;
    }
    false
}

fn parse_authority_host_port(authority: &str) -> (&str, Option<u16>) {
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some((ipv6, after)) = rest.split_once(']') {
            let port = after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
            return (ipv6, port);
        }
        return (authority, None);
    }
    if let Some((host, port_str)) = authority.rsplit_once(':') {
        if let Ok(port) = port_str.parse::<u16>() {
            return (host, Some(port));
        }
    }
    (authority, None)
}

/// Creates `$XDG_STATE_HOME/cockpit/browsing-contexts/<id>` with strict `0700` permissions
/// and verifies it is not a symlink.
pub async fn ensure_profile_dir(bctx_id: &BrowsingContextId) -> Result<PathBuf, String> {
    let state_dir = crate::lan::cockpit_state_dir().map_err(|e| format!("state dir error: {e}"))?;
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

struct TargetEntry {
    target_id: String,
    ws_url: String,
    viewers: usize,
}

struct ManagedBrowser {
    debug_port: u16,
    child: tokio::process::Child,
    targets: HashMap<TabId, TargetEntry>,
}

#[derive(Default)]
struct ContextBrowserSlot {
    browser: Option<ManagedBrowser>,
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

    fn slot_for(&self, bctx_id: &BrowsingContextId) -> Arc<AsyncMutex<ContextBrowserSlot>> {
        if let Ok(mut map) = self.slots.lock() {
            Arc::clone(
                map.entry(bctx_id.clone())
                    .or_insert_with(|| Arc::new(AsyncMutex::new(ContextBrowserSlot::default()))),
            )
        } else {
            Arc::new(AsyncMutex::new(ContextBrowserSlot::default()))
        }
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

async fn pick_ephemeral_loopback_port() -> Result<u16, String> {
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

async fn spawn_headless_browser(bctx_id: &BrowsingContextId) -> Result<ManagedBrowser, String> {
    let Some(browser_bin) = find_host_chromium_binary() else {
        return Err(
            "No Chrome/Chromium binary found on host (/usr/bin/google-chrome-stable or /usr/bin/chromium)"
                .to_owned(),
        );
    };
    let profile_dir = ensure_profile_dir(bctx_id).await?;
    let debug_port = pick_ephemeral_loopback_port().await?;

    let mut user_data_arg = OsString::from("--user-data-dir=");
    user_data_arg.push(&profile_dir);

    let mut cmd = tokio::process::Command::new(browser_bin);
    cmd.arg("--headless=new")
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

    for _ in 0..40 {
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

async fn cdp_http_raw(port: u16, method: &str, path: &str) -> Result<Vec<u8>, String> {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(2),
        TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    .map_err(|_| "CDP HTTP connect timeout".to_owned())?
    .map_err(|e| format!("CDP HTTP connect failed: {e}"))?;

    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| format!("CDP HTTP write failed: {e}"))?;

    let mut buf = Vec::with_capacity(4096);
    let sep = b"\r\n\r\n";
    let header_end = tokio::time::timeout(Duration::from_secs(3), async {
        let mut tmp = [0_u8; 2048];
        loop {
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| format!("CDP HTTP read failed: {e}"))?;
            if n == 0 {
                return Err("CDP HTTP EOF before headers".to_owned());
            }
            if let Some(slice) = tmp.get(..n) {
                buf.extend_from_slice(slice);
            }
            if buf.len() as u64 > MAX_CDP_HTTP_BYTES {
                return Err("CDP HTTP response exceeded 1 MiB limit".to_owned());
            }
            if let Some(pos) = buf.windows(sep.len()).position(|w| w == sep) {
                return Ok(pos);
            }
        }
    })
    .await
    .map_err(|_| "CDP HTTP header read timeout".to_owned())??;

    let head = String::from_utf8_lossy(buf.get(..header_end).unwrap_or_default()).into_owned();
    let first_line = head.lines().next().unwrap_or("");
    if !first_line.contains(" 200 ") {
        return Err(format!("CDP HTTP non-200 response: {first_line}"));
    }

    let content_length = head.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        if k.trim().eq_ignore_ascii_case("content-length") {
            v.trim().parse::<usize>().ok()
        } else {
            None
        }
    });
    let is_chunked = head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked");

    let body_start = header_end.saturating_add(4);
    let mut body = buf.get(body_start..).unwrap_or_default().to_vec();

    if let Some(expected_len) = content_length {
        if expected_len as u64 > MAX_CDP_HTTP_BYTES {
            return Err("CDP HTTP Content-Length exceeded 1 MiB limit".to_owned());
        }
        if body.len() < expected_len {
            let remaining = expected_len.saturating_sub(body.len());
            let mut extra = vec![0_u8; remaining];
            tokio::time::timeout(Duration::from_secs(3), stream.read_exact(&mut extra))
                .await
                .map_err(|_| "CDP HTTP body read timeout".to_owned())?
                .map_err(|e| format!("CDP HTTP body read failed: {e}"))?;
            body.extend_from_slice(&extra);
        }
        body.truncate(expected_len);
        return Ok(body);
    }

    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        stream
            .take(MAX_CDP_HTTP_BYTES.saturating_sub(body.len() as u64))
            .read_to_end(&mut body),
    )
    .await;

    if is_chunked {
        Ok(decode_chunked_bytes(&body))
    } else {
        Ok(body)
    }
}

async fn cdp_http_json(port: u16, method: &str, path: &str) -> Result<Value, String> {
    let body = cdp_http_raw(port, method, path).await?;
    serde_json::from_slice(&body).map_err(|e| format!("invalid CDP JSON: {e}"))
}

fn decode_chunked_bytes(mut rest: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = rest.windows(2).position(|w| w == b"\r\n") {
        let size_str = String::from_utf8_lossy(rest.get(..pos).unwrap_or_default());
        let hex_part = size_str.split(';').next().unwrap_or("").trim();
        let Ok(len) = usize::from_str_radix(hex_part, 16) else {
            break;
        };
        if len == 0 {
            break;
        }
        let after_size = rest.get(pos.saturating_add(2)..).unwrap_or_default();
        let Some(chunk) = after_size.get(..len) else {
            break;
        };
        out.extend_from_slice(chunk);
        rest = after_size
            .get(len..)
            .and_then(|b| b.strip_prefix(b"\r\n"))
            .unwrap_or_default();
    }
    out
}

async fn cdp_target_exists(port: u16, ws_url: &str) -> bool {
    let Ok(Value::Array(list)) = cdp_http_json(port, "GET", "/json/list").await else {
        return false;
    };
    list.iter().any(|item| {
        item.get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .is_some_and(|u| u == ws_url)
    })
}

async fn cdp_create_target(port: u16) -> Result<(String, String), String> {
    let val = cdp_http_json(port, "PUT", "/json/new?about:blank").await?;
    let target_id = val
        .get("id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| "CDP /json/new did not return id".to_owned())?;
    let ws_url = val
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| "CDP /json/new did not return webSocketDebuggerUrl".to_owned())?;
    Ok((target_id, ws_url))
}

/// Client-to-server control messages over `/api/v1/browsing-contexts/{id}/tabs/{tab_id}/ws`.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WebTabClientMsg {
    Resize {
        width: u32,
        height: u32,
        #[serde(default = "default_dpr")]
        dpr: f64,
        #[serde(default)]
        mobile: bool,
    },
    Mouse {
        action: String,
        x: f64,
        y: f64,
        #[serde(default = "default_button")]
        button: String,
        #[serde(default = "default_click_count")]
        click_count: u32,
    },
    Wheel {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    },
    Key {
        action: String,
        key: String,
        #[serde(default)]
        code: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        modifiers: u32,
        #[serde(default)]
        key_code: u32,
    },
    InsertText {
        text: String,
    },
    Navigate {
        url: String,
    },
    History {
        action: String,
    },
}

const fn default_dpr() -> f64 {
    1.0
}

fn default_button() -> String {
    "left".to_owned()
}

const fn default_click_count() -> u32 {
    1
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WebTabServerMsg<'a> {
    Status {
        state: &'a str,
        message: &'a str,
    },
    Frame {
        data: &'a str,
        width: u32,
        height: u32,
    },
    Navigated {
        url: &'a str,
    },
}

async fn send_ws_json(ws: &mut WebSocket, msg: &WebTabServerMsg<'_>) -> bool {
    let Ok(payload) = serde_json::to_string(msg) else {
        return false;
    };
    tokio::time::timeout(
        Duration::from_secs(5),
        ws.send(Message::Text(payload.into())),
    )
    .await
    .is_ok_and(|res| res.is_ok())
}

async fn send_ws_status(ws: &mut WebSocket, state: &str, message: &str) -> bool {
    send_ws_json(ws, &WebTabServerMsg::Status { state, message }).await
}

fn all_blocked_ports(base_blocked: &[u16], manager: &BrowserManager) -> Vec<u16> {
    let mut ports = base_blocked.to_vec();
    ports.extend(manager.active_debug_ports());
    ports
}

fn default_virtual_key_code(key: &str) -> u32 {
    match key {
        "Backspace" => 8,
        "Tab" => 9,
        "Enter" => 13,
        "Shift" => 16,
        "Control" => 17,
        "Alt" => 18,
        "Escape" => 27,
        " " => 32,
        "PageUp" => 33,
        "PageDown" => 34,
        "End" => 35,
        "Home" => 36,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        "Insert" => 45,
        "Delete" => 46,
        _ => 0,
    }
}

/// Handles a live Web Tab streaming WebSocket connection.
pub async fn handle_web_tab_ws(
    mut client_ws: WebSocket,
    manager: Arc<BrowserManager>,
    bctx_id: BrowsingContextId,
    tab_id: TabId,
    initial_url: WebTabUrl,
    base_blocked_ports: Vec<u16>,
) {
    let _ = send_ws_status(
        &mut client_ws,
        "connecting",
        "Starting isolated Chrome context...",
    )
    .await;

    let (cdp_ws_url, is_fresh_target) = match manager.acquire_tab_cdp_ws(&bctx_id, tab_id).await {
        Ok(res) => res,
        Err(err) => {
            let _ = send_ws_status(&mut client_ws, "error", &err).await;
            return;
        }
    };

    let Ok(Ok((cdp_stream, _))) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(&cdp_ws_url),
    )
    .await
    else {
        let _ = manager.release_tab_viewer(&bctx_id, tab_id).await;
        let _ = send_ws_status(
            &mut client_ws,
            "error",
            "Failed to connect to Chrome DevTools socket",
        )
        .await;
        return;
    };

    let (mut cdp_tx, mut cdp_rx) = cdp_stream.split();
    let mut next_id: u64 = 1;
    let mut make_cdp = |method: &str, params: Value| -> (u64, TungMsg) {
        let id = next_id;
        next_id = next_id.saturating_add(1);
        let msg = json!({ "id": id, "method": method, "params": params }).to_string();
        (id, TungMsg::Text(msg.into()))
    };

    let (_, m1) = make_cdp("Page.enable", json!({}));
    let (_, m2) = make_cdp(
        "Fetch.enable",
        json!({ "patterns": [{ "urlPattern": "*", "requestStage": "Request" }] }),
    );
    let (_, m3) = make_cdp(
        "Emulation.setDeviceMetricsOverride",
        json!({
            "width": 1280,
            "height": 800,
            "deviceScaleFactor": 1.0,
            "mobile": false
        }),
    );
    let (_, m4) = make_cdp(
        "Page.startScreencast",
        json!({
            "format": "jpeg",
            "quality": 78,
            "maxWidth": 1280,
            "maxHeight": 800,
            "everyNthFrame": 1
        }),
    );
    for msg in [m1, m2, m3, m4] {
        if cdp_tx.send(msg).await.is_err() {
            let _ = manager.release_tab_viewer(&bctx_id, tab_id).await;
            return;
        }
    }
    if is_fresh_target {
        let (_, nav_msg) = make_cdp("Page.navigate", json!({ "url": initial_url.as_str() }));
        let _ = cdp_tx.send(nav_msg).await;
    }

    let _ = send_ws_status(&mut client_ws, "ready", "Connected").await;
    let mut pending_history_dir: Option<(u64, i64)> = None;

    loop {
        tokio::select! {
            cdp_item = cdp_rx.next() => {
                let Some(Ok(msg)) = cdp_item else { break; };
                let TungMsg::Text(txt) = msg else { continue; };
                let Ok(val) = serde_json::from_str::<Value>(&txt) else { continue; };

                // Handle Page.getNavigationHistory responses for safe Back/Forward
                if let (Some((req_id, delta)), Some(resp_id)) = (
                    pending_history_dir,
                    val.get("id").and_then(Value::as_u64),
                ) {
                    if resp_id == req_id {
                        pending_history_dir = None;
                        if let (Some(cur), Some(entries)) = (
                            val.pointer("/result/currentIndex").and_then(Value::as_i64),
                            val.pointer("/result/entries").and_then(Value::as_array),
                        ) {
                            let target_idx = cur.saturating_add(delta);
                            if let Ok(idx_usize) = usize::try_from(target_idx) {
                                if let Some(entry) = entries.get(idx_usize) {
                                    let entry_url = entry.get("url").and_then(Value::as_str).unwrap_or("");
                                    let blocked = all_blocked_ports(&base_blocked_ports, &manager);
                                    if validate_web_tab_target_url(entry_url, &blocked).is_ok() {
                                        if let Some(eid) = entry.get("id").and_then(Value::as_i64) {
                                            let (_, nav_hist) = make_cdp(
                                                "Page.navigateToHistoryEntry",
                                                json!({ "entryId": eid }),
                                            );
                                            if cdp_tx.send(nav_hist).await.is_err() {
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        continue;
                    }
                }

                let Some(method) = val.get("method").and_then(Value::as_str) else { continue; };
                if method == "Fetch.requestPaused" {
                    let Some(request_id) = val.pointer("/params/requestId").and_then(Value::as_str) else { continue; };
                    let req_url = val.pointer("/params/request/url").and_then(Value::as_str).unwrap_or("");
                    let blocked = all_blocked_ports(&base_blocked_ports, &manager);
                    let allowed = req_url == "about:blank"
                        || req_url.starts_with("data:")
                        || req_url.starts_with("blob:")
                        || validate_web_tab_target_url(req_url, &blocked).is_ok();
                    let (_, reply) = if allowed {
                        make_cdp("Fetch.continueRequest", json!({ "requestId": request_id }))
                    } else {
                        make_cdp(
                            "Fetch.failRequest",
                            json!({ "requestId": request_id, "errorReason": "BlockedByClient" }),
                        )
                    };
                    if cdp_tx.send(reply).await.is_err() {
                        break;
                    }
                } else if method == "Page.screencastFrame" {
                    let Some(params) = val.get("params") else { continue; };
                    if let Some(sid) = params.get("sessionId").and_then(Value::as_i64) {
                        let (_, ack) = make_cdp("Page.screencastFrameAck", json!({ "sessionId": sid }));
                        if cdp_tx.send(ack).await.is_err() {
                            break;
                        }
                    }
                    if let Some(data) = params.get("data").and_then(Value::as_str) {
                        let meta = params.get("metadata");
                        let width = meta
                            .and_then(|m| m.get("deviceWidth"))
                            .and_then(Value::as_u64)
                            .and_then(|n| u32::try_from(n).ok())
                            .unwrap_or(1280);
                        let height = meta
                            .and_then(|m| m.get("deviceHeight"))
                            .and_then(Value::as_u64)
                            .and_then(|n| u32::try_from(n).ok())
                            .unwrap_or(800);
                        if !send_ws_json(&mut client_ws, &WebTabServerMsg::Frame { data, width, height }).await {
                            break;
                        }
                    }
                } else if method == "Page.frameNavigated"
                    && val.pointer("/params/frame/parentId").is_none() {
                        if let Some(url) = val.pointer("/params/frame/url").and_then(Value::as_str) {
                            if !send_ws_json(&mut client_ws, &WebTabServerMsg::Navigated { url }).await {
                                break;
                            }
                        }
                    }
            }
            client_item = client_ws.recv() => {
                let Some(Ok(msg)) = client_item else { break; };
                match msg {
                    Message::Close(_) => break,
                    Message::Text(txt) => {
                        let Ok(cmd) = serde_json::from_str::<WebTabClientMsg>(&txt) else { continue; };
                        match cmd {
                            WebTabClientMsg::Resize { width, height, dpr, mobile } => {
                                let w = width.clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_DIM);
                                let h = height.clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_DIM);
                                let clamped_dpr = if dpr.is_finite() { dpr.clamp(1.0, 2.0) } else { 1.0 };
                                let max_w = if clamped_dpr >= 1.5 {
                                    w.saturating_mul(2).min(MAX_VIEWPORT_DIM)
                                } else {
                                    w
                                };
                                let max_h = if clamped_dpr >= 1.5 {
                                    h.saturating_mul(2).min(MAX_VIEWPORT_DIM)
                                } else {
                                    h
                                };
                                let (_, m_emul) = make_cdp("Emulation.setDeviceMetricsOverride", json!({
                                    "width": w,
                                    "height": h,
                                    "deviceScaleFactor": clamped_dpr,
                                    "mobile": mobile,
                                }));
                                let (_, m_sc) = make_cdp("Page.startScreencast", json!({
                                    "format": "jpeg",
                                    "quality": 78,
                                    "maxWidth": max_w,
                                    "maxHeight": max_h,
                                    "everyNthFrame": 1,
                                }));
                                if cdp_tx.send(m_emul).await.is_err() || cdp_tx.send(m_sc).await.is_err() {
                                    break;
                                }
                            }
                            WebTabClientMsg::Mouse { action, x, y, button, click_count } => {
                                if !x.is_finite() || !y.is_finite() { continue; }
                                let cx = x.clamp(0.0, f64::from(MAX_VIEWPORT_DIM));
                                let cy = y.clamp(0.0, f64::from(MAX_VIEWPORT_DIM));
                                let ev_type = match action.as_str() {
                                    "down" => "mousePressed",
                                    "up" => "mouseReleased",
                                    _ => "mouseMoved",
                                };
                                let btn = match button.as_str() {
                                    "right" => "right",
                                    "middle" => "middle",
                                    _ => "left",
                                };
                                let (_, m) = make_cdp("Input.dispatchMouseEvent", json!({
                                    "type": ev_type,
                                    "x": cx,
                                    "y": cy,
                                    "button": btn,
                                    "clickCount": click_count.clamp(1, 3),
                                }));
                                if cdp_tx.send(m).await.is_err() { break; }
                            }
                            WebTabClientMsg::Wheel { x, y, delta_x, delta_y } => {
                                if !x.is_finite() || !y.is_finite() || !delta_x.is_finite() || !delta_y.is_finite() {
                                    continue;
                                }
                                let (_, m) = make_cdp("Input.dispatchMouseEvent", json!({
                                    "type": "mouseWheel",
                                    "x": x.clamp(0.0, f64::from(MAX_VIEWPORT_DIM)),
                                    "y": y.clamp(0.0, f64::from(MAX_VIEWPORT_DIM)),
                                    "deltaX": delta_x.clamp(-2000.0, 2000.0),
                                    "deltaY": delta_y.clamp(-2000.0, 2000.0),
                                }));
                                if cdp_tx.send(m).await.is_err() { break; }
                            }
                            WebTabClientMsg::Key { action, key, code, text, modifiers, key_code } => {
                                let safe_key: String = key.chars().take(64).collect();
                                let safe_code: String = code.chars().take(64).collect();
                                let vk = if key_code > 0 {
                                    key_code.min(255)
                                } else {
                                    default_virtual_key_code(&safe_key)
                                };
                                let safe_text = if action == "up" {
                                    None
                                } else if safe_key == "Enter" {
                                    Some("\r".to_owned())
                                } else {
                                    text.map(|t| t.chars().take(256).collect::<String>())
                                        .filter(|t| !t.is_empty())
                                };
                                let ev_type = if action == "up" {
                                    "keyUp"
                                } else if safe_text.is_some() {
                                    "keyDown"
                                } else {
                                    "rawKeyDown"
                                };
                                let mut params = json!({
                                    "type": ev_type,
                                    "key": safe_key,
                                    "code": safe_code,
                                    "modifiers": modifiers & 0x0F,
                                    "windowsVirtualKeyCode": vk,
                                    "nativeVirtualKeyCode": vk,
                                });
                                if let Some(t) = safe_text {
                                    if let Some(obj) = params.as_object_mut() {
                                        obj.insert("text".to_owned(), Value::String(t.clone()));
                                        obj.insert("unmodifiedText".to_owned(), Value::String(t));
                                    }
                                }
                                let (_, m) = make_cdp("Input.dispatchKeyEvent", params);
                                if cdp_tx.send(m).await.is_err() { break; }
                            }
                            WebTabClientMsg::InsertText { text } => {
                                let capped: String = text.chars().take(4096).collect();
                                let (_, m) = make_cdp("Input.insertText", json!({ "text": capped }));
                                if cdp_tx.send(m).await.is_err() { break; }
                            }
                            WebTabClientMsg::Navigate { url } => {
                                let blocked = all_blocked_ports(&base_blocked_ports, &manager);
                                match validate_web_tab_target_url(&url, &blocked) {
                                    Ok(safe_url) => {
                                        let (_, m) = make_cdp("Page.navigate", json!({ "url": safe_url.as_str() }));
                                        if cdp_tx.send(m).await.is_err() { break; }
                                    }
                                    Err(err) => {
                                        let _ = send_ws_status(&mut client_ws, "nav_error", &err).await;
                                    }
                                }
                            }
                            WebTabClientMsg::History { action } => {
                                if action == "reload" {
                                    let (_, m) = make_cdp("Page.reload", json!({}));
                                    if cdp_tx.send(m).await.is_err() { break; }
                                } else if action == "back" || action == "forward" {
                                    let (req_id, m) = make_cdp("Page.getNavigationHistory", json!({}));
                                    pending_history_dir = Some((req_id, if action == "back" { -1 } else { 1 }));
                                    if cdp_tx.send(m).await.is_err() { break; }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    if manager.release_tab_viewer(&bctx_id, tab_id).await {
        let (_, stop_sc) = make_cdp("Page.stopScreencast", json!({}));
        let _ = cdp_tx.send(stop_sc).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::Router;
    use tokio::net::TcpListener;

    #[test]
    fn chunked_decoding_and_url_validation_cover_edge_cases() {
        let chunked = b"5\r\nhello\r\n6;ext=1\r\n world\r\n0\r\n\r\n";
        assert_eq!(decode_chunked_bytes(chunked), b"hello world");
        assert_eq!(decode_chunked_bytes(b"zzz\r\n"), b"");
        assert_eq!(decode_chunked_bytes(b"10\r\nshort"), b"");

        assert!(validate_web_tab_target_url("http://[::1]:7000/", &[7000]).is_err());
        assert!(validate_web_tab_target_url("http://[::ffff:127.0.0.1]:7000/", &[7000]).is_err());
        assert!(validate_web_tab_target_url("http://0.0.0.0:7000/", &[7000]).is_err());
        assert!(validate_web_tab_target_url("http://127.1:7000/", &[7000]).is_err());
        assert!(validate_web_tab_target_url("http://2130706433:7000/", &[7000]).is_err());
        assert!(validate_web_tab_target_url("http://0x7f000001:7000/", &[7000]).is_err());
        assert!(validate_web_tab_target_url("http://localhost/", &[80]).is_err());
        assert!(validate_web_tab_target_url("https://localhost/", &[443]).is_err());
        assert!(validate_web_tab_target_url("https://example.com/ok", &[7000]).is_ok());
        assert_eq!(parse_authority_host_port("[::1]:8080"), ("::1", Some(8080)));
        assert_eq!(parse_authority_host_port("[::1"), ("[::1", None));
        assert_eq!(
            parse_authority_host_port("example.com"),
            ("example.com", None)
        );
    }

    #[tokio::test]
    async fn cdp_http_and_mock_websocket_bridge_exercise_all_commands() {
        // 1. Start a mock CDP HTTP server supporting Content-Length and chunked responses
        let http_listener = TcpListener::bind("127.0.0.1:0").await.ok();
        let Some(http_listener) = http_listener else {
            return;
        };
        let http_port = http_listener.local_addr().map(|a| a.port()).unwrap_or(0);

        // 2. Start a mock CDP WebSocket server
        let ws_listener = TcpListener::bind("127.0.0.1:0").await.ok();
        let Some(ws_listener) = ws_listener else {
            return;
        };
        let ws_port = ws_listener.local_addr().map(|a| a.port()).unwrap_or(0);
        let cdp_ws_url = format!("ws://127.0.0.1:{ws_port}/devtools/page/mock1");
        let cdp_ws_url_for_http = cdp_ws_url.clone();

        tokio::spawn(async move {
            for _ in 0..8 {
                let Ok((mut sock, _)) = http_listener.accept().await else {
                    break;
                };
                let url_clone = cdp_ws_url_for_http.clone();
                tokio::spawn(async move {
                    let mut req_buf = [0_u8; 1024];
                    let n = sock.read(&mut req_buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(req_buf.get(..n).unwrap_or_default());
                    if req.contains("/json/version") {
                        let body = r#"{"Browser":"MockChrome"}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else if req.contains("/json/list") {
                        let body =
                            format!(r#"[{{"id":"mock1","webSocketDebuggerUrl":"{url_clone}"}}]"#);
                        let chunk = format!("{:x}\r\n{body}\r\n0\r\n\r\n", body.len());
                        let resp =
                            format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{chunk}");
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else if req.contains("/json/new") {
                        let body =
                            format!(r#"{{"id":"mock1","webSocketDebuggerUrl":"{url_clone}"}}"#);
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else if req.contains("/json/close/") {
                        let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else {
                        let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n";
                        let _ = sock.write_all(resp.as_bytes()).await;
                    }
                });
            }
        });

        // Exercise cdp_http_json, cdp_target_exists, cdp_create_target, and non-200 error path
        assert!(cdp_http_json(http_port, "GET", "/json/version")
            .await
            .is_ok());
        assert!(cdp_target_exists(http_port, &cdp_ws_url).await);
        let created = cdp_create_target(http_port).await;
        assert!(created.is_ok());
        assert!(cdp_http_raw(http_port, "GET", "/json/nope").await.is_err());

        // Spawn mock CDP WebSocket endpoint
        tokio::spawn(async move {
            let Ok((stream, _)) = ws_listener.accept().await else {
                return;
            };
            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                return;
            };
            // Push Fetch.requestPaused (allowed + blocked), screencastFrame, and frameNavigated
            let events = [
                json!({"method":"Fetch.requestPaused","params":{"requestId":"r1","request":{"url":"https://example.com/"}}}),
                json!({"method":"Fetch.requestPaused","params":{"requestId":"r2","request":{"url":"http://127.0.0.1:7000/api/v1/state"}}}),
                json!({"method":"Page.screencastFrame","params":{"sessionId":42,"data":"AAAA","metadata":{"deviceWidth":800,"deviceHeight":600}}}),
                json!({"method":"Page.frameNavigated","params":{"frame":{"url":"https://example.com/loaded"}}}),
            ];
            for ev in events {
                let _ = ws.send(TungMsg::Text(ev.to_string().into())).await;
            }
            while let Some(Ok(msg)) = ws.next().await {
                if let TungMsg::Text(txt) = msg {
                    if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                        if val.get("method").and_then(Value::as_str)
                            == Some("Page.getNavigationHistory")
                        {
                            if let Some(id) = val.get("id").and_then(Value::as_u64) {
                                let resp = json!({
                                    "id": id,
                                    "result": {
                                        "currentIndex": 1,
                                        "entries": [
                                            {"id": 10, "url": "https://example.com/prev"},
                                            {"id": 11, "url": "https://example.com/loaded"},
                                            {"id": 12, "url": "https://example.com/next"}
                                        ]
                                    }
                                });
                                let _ = ws.send(TungMsg::Text(resp.to_string().into())).await;
                            }
                        }
                    }
                }
            }
        });

        // Seed BrowserManager with a dummy sleep child pointing at our mock HTTP/WS server
        let manager = Arc::new(BrowserManager::new());
        let Ok(bctx_id) = BrowsingContextId::new("mockctx") else {
            return;
        };
        let tab_id = TabId::new();
        let Ok(child) = tokio::process::Command::new("sleep").arg("30").spawn() else {
            return;
        };
        {
            let slot = manager.slot_for(&bctx_id);
            let mut guard = slot.lock().await;
            let mut targets = HashMap::new();
            targets.insert(
                tab_id,
                TargetEntry {
                    target_id: "mock1".to_owned(),
                    ws_url: cdp_ws_url.clone(),
                    viewers: 0,
                },
            );
            guard.browser = Some(ManagedBrowser {
                debug_port: http_port,
                child,
                targets,
            });
        }
        assert!(manager.active_debug_ports().is_empty());

        // Stand up an Axum WS route calling handle_web_tab_ws
        let mgr_clone = Arc::clone(&manager);
        let bctx_clone = bctx_id.clone();
        let Ok(init_url) = WebTabUrl::new("https://example.com/") else {
            return;
        };
        let router = Router::new().route(
            "/ws",
            get(move |ws: axum::extract::ws::WebSocketUpgrade| {
                let mgr = Arc::clone(&mgr_clone);
                let bctx = bctx_clone.clone();
                let u = init_url.clone();
                async move {
                    ws.on_upgrade(move |socket| async move {
                        handle_web_tab_ws(socket, mgr, bctx, tab_id, u, vec![7000, 7001]).await;
                    })
                }
            }),
        );
        let Ok(srv_listener) = TcpListener::bind("127.0.0.1:0").await else {
            return;
        };
        let srv_addr = srv_listener.local_addr().ok();
        let Some(srv_addr) = srv_addr else {
            return;
        };
        let srv_task = tokio::spawn(async move {
            let _ = axum::serve(srv_listener, router).await;
        });

        // Connect as a client and exercise every WebTabClientMsg variant
        let Ok((mut client, _)) =
            tokio_tungstenite::connect_async(format!("ws://{srv_addr}/ws")).await
        else {
            srv_task.abort();
            return;
        };

        let cmds = [
            json!({"type":"resize","width":1024,"height":768,"dpr":2.0,"mobile":false}),
            json!({"type":"resize","width":400,"height":700,"dpr":1.0,"mobile":true}),
            json!({"type":"mouse","action":"down","x":10.0,"y":20.0,"button":"left","click_count":1}),
            json!({"type":"mouse","action":"up","x":10.0,"y":20.0,"button":"right","click_count":1}),
            json!({"type":"mouse","action":"move","x":15.0,"y":25.0,"button":"middle","click_count":1}),
            json!({"type":"wheel","x":10.0,"y":20.0,"delta_x":0.0,"delta_y":120.0}),
            json!({"type":"key","action":"down","key":"a","code":"KeyA","text":"a","modifiers":0}),
            json!({"type":"key","action":"up","key":"a","code":"KeyA","modifiers":0}),
            json!({"type":"insert_text","text":"hello"}),
            json!({"type":"navigate","url":"https://example.com/other"}),
            json!({"type":"navigate","url":"http://127.0.0.1:7000/blocked"}),
            json!({"type":"history","action":"reload"}),
            json!({"type":"history","action":"back"}),
            json!({"type":"history","action":"forward"}),
        ];
        for c in cmds {
            let _ = client.send(TungMsg::Text(c.to_string().into())).await;
        }

        // Read a few server messages (status, frame, navigated, nav_error)
        let mut saw_frame = false;
        for _ in 0..8 {
            match tokio::time::timeout(Duration::from_millis(500), client.next()).await {
                Ok(Some(Ok(TungMsg::Text(t)))) => {
                    if t.contains("\"type\":\"frame\"") {
                        saw_frame = true;
                    }
                }
                _ => break,
            }
        }
        assert!(saw_frame);
        let _ = client.close(None).await;

        // Exercise fresh target creation (new TabId), ensure_profile_dir, and port picker
        let fresh_tab = TabId::new();
        let fresh_res = manager.acquire_tab_cdp_ws(&bctx_id, fresh_tab).await;
        assert!(fresh_res.is_ok());
        assert!(manager.release_tab_viewer(&bctx_id, fresh_tab).await);
        assert!(pick_ephemeral_loopback_port().await.is_ok());
        let _ = find_host_chromium_binary();
        let _ = ensure_profile_dir(&bctx_id).await;

        manager.close_tab(&bctx_id, tab_id).await;
        manager.stop_all().await;
        srv_task.abort();
    }
}
