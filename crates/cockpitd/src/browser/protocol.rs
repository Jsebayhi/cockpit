//! Web Tab WebSocket protocol messages and CDP command builders.

use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message as TungMsg;

use super::{BrowserManager, MAX_VIEWPORT_DIM, MIN_VIEWPORT_DIM};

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
        #[serde(default)]
        ack_frames: bool,
    },
    Mouse {
        action: String,
        x: f64,
        y: f64,
        #[serde(default = "default_button")]
        button: String,
        #[serde(default = "default_click_count")]
        click_count: u32,
        #[serde(default)]
        buttons: u32,
        #[serde(default)]
        modifiers: u32,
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
        #[serde(default)]
        repeat: bool,
    },
    InsertText {
        text: String,
    },
    Copy {
        #[serde(default)]
        cut: bool,
    },
    Focus,
    FrameAck {
        session_id: i64,
    },
    ClosePopup,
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
pub(super) enum WebTabServerMsg<'a> {
    Status {
        state: &'a str,
        message: &'a str,
    },
    Frame {
        data: &'a str,
        width: u32,
        height: u32,
        session_id: i64,
    },
    Navigated {
        url: &'a str,
    },
    Title {
        title: &'a str,
    },
    Loading {
        loading: bool,
    },
    HistoryState {
        can_go_back: bool,
        can_go_forward: bool,
    },
    Cursor {
        cursor: &'a str,
    },
    Clipboard {
        text: &'a str,
    },
    Popup {
        active: bool,
        url: &'a str,
    },
}

pub(super) async fn send_ws_json(ws: &mut WebSocket, msg: &WebTabServerMsg<'_>) -> bool {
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

pub(super) async fn send_ws_status(ws: &mut WebSocket, state: &str, message: &str) -> bool {
    send_ws_json(ws, &WebTabServerMsg::Status { state, message }).await
}

pub(super) fn all_blocked_ports(base_blocked: &[u16], manager: &BrowserManager) -> Vec<u16> {
    let mut ports = base_blocked.to_vec();
    ports.extend(manager.active_debug_ports());
    ports
}

pub(super) fn default_virtual_key_code(key: &str) -> u32 {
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

/// Maps editing keys and Ctrl/Meta chords to explicit CDP `Input.dispatchKeyEvent` commands
/// so Blink's EditorClient executes them reliably in `--headless=new`.
pub(super) fn cdp_editing_commands(key: &str, modifiers: u32) -> &'static [&'static str] {
    let alt = (modifiers & 0x01) != 0;
    let ctrl_or_meta = !alt && ((modifiers & 0x02) != 0 || (modifiers & 0x04) != 0);
    let shift = (modifiers & 0x08) != 0;
    if ctrl_or_meta {
        return match key {
            "a" | "A" => &["selectAll"],
            "z" | "Z" if shift => &["redo"],
            "z" | "Z" => &["undo"],
            "y" | "Y" => &["redo"],
            "x" | "X" => &["cut"],
            "c" | "C" => &["copy"],
            _ => &[],
        };
    }
    match key {
        "Delete" => &["deleteForward"],
        "Backspace" => &["deleteBackward"],
        _ => &[],
    }
}

/// Strictly allowlists CSS cursor keyword names so untrusted pages cannot inject
/// `url(https://...)` values that would trigger outbound requests from the host browser.
pub(super) fn sanitize_css_cursor(raw: &str) -> &'static str {
    match raw.trim() {
        "pointer" => "pointer",
        "text" => "text",
        "move" => "move",
        "grab" => "grab",
        "grabbing" => "grabbing",
        "not-allowed" => "not-allowed",
        "wait" => "wait",
        "progress" => "progress",
        "crosshair" => "crosshair",
        "help" => "help",
        "zoom-in" => "zoom-in",
        "zoom-out" => "zoom-out",
        "col-resize" => "col-resize",
        "row-resize" => "row-resize",
        "ew-resize" => "ew-resize",
        "ns-resize" => "ns-resize",
        "nesw-resize" => "nesw-resize",
        "nwse-resize" => "nwse-resize",
        "all-scroll" => "all-scroll",
        "cell" => "cell",
        "copy" => "copy",
        "alias" => "alias",
        "context-menu" => "context-menu",
        "no-drop" => "no-drop",
        "vertical-text" => "vertical-text",
        "none" => "none",
        _ => "default",
    }
}

/// Targeted `Fetch.enable` patterns: intercept loopback, IPv6-literal, numeric IP,
/// credentialed (`user@host`), and blocked-port URLs so normal HTTPS/WSS traffic never pauses.
pub(super) fn loopback_fetch_patterns(blocked_ports: &[u16]) -> Value {
    let static_patterns = [
        "*://*@*",
        "*://localhost*",
        "*://*.localhost*",
        "*://metadata.google.internal/*",
        "*://*.metadata.google.internal/*",
        "*://metadata.goog/*",
        "*://metadata/*",
        "*://instance-data/*",
        "*://127.*",
        "*://169.254.*",
        "*://0.*",
        "*://0x*",
        "*://[*]*",
        "*://0*",
        "*://1*",
        "*://2*",
        "*://3*",
        "*://4*",
        "*://5*",
        "*://6*",
        "*://7*",
        "*://8*",
        "*://9*",
    ];
    let mut entries: Vec<Value> = static_patterns
        .into_iter()
        .map(|p| json!({ "urlPattern": p, "requestStage": "Request" }))
        .collect();
    for port in blocked_ports {
        entries.push(json!({
            "urlPattern": format!("*://*:{port}/*"),
            "requestStage": "Request"
        }));
    }
    Value::Array(entries)
}

const COCKPIT_ISOLATED_WORLD: &str = "__cockpit_isolated";

const CURSOR_WATCHER_JS: &str = r#"(function(){
  if (window.__cockpitCursorInstalled) return;
  window.__cockpitCursorInstalled = true;
  var last = "";
  function report(ev) {
    try {
      var el = ev.target && ev.target.nodeType === 1 ? ev.target : document.elementFromPoint(ev.clientX, ev.clientY);
      if (!el) return;
      var c = getComputedStyle(el).cursor || "default";
      if (c !== last) { last = c; if (window.__cockpitCursor) window.__cockpitCursor(c); }
    } catch (_) {}
  }
  document.addEventListener("pointermove", report, { passive: true, capture: true });
})();"#;

pub(super) const COPY_SELECTION_JS: &str = r#"(function(){
  var a = document.activeElement;
  if (a && (a.tagName === "TEXTAREA" || (a.tagName === "INPUT" && a.type !== "password")) && typeof a.selectionStart === "number" && a.selectionEnd > a.selectionStart) {
    return a.value.slice(a.selectionStart, a.selectionEnd);
  }
  return (window.getSelection && window.getSelection().toString()) || "";
})()"#;

pub(super) fn parse_cdp_dim(val: Option<&Value>, fallback: u32) -> u32 {
    val.and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .and_then(|v| {
            let rounded = v.round();
            if rounded >= 1.0 && rounded <= f64::from(MAX_VIEWPORT_DIM) {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                Some(rounded as u32)
            } else {
                None
            }
        })
        .unwrap_or(fallback)
}

pub(super) fn scaled_screencast_dim(dim: u32, dpr: f64) -> u32 {
    let scaled = (f64::from(dim) * dpr).round();
    if scaled.is_finite() && scaled >= f64::from(MIN_VIEWPORT_DIM) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let px = scaled.min(f64::from(MAX_VIEWPORT_DIM)) as u32;
        px
    } else {
        dim.clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_DIM)
    }
}

pub(super) fn build_cdp_cmd(
    next_id: &mut u64,
    session_id: Option<&str>,
    method: &str,
    params: Value,
) -> (u64, TungMsg) {
    let id = *next_id;
    *next_id = next_id.saturating_add(1);
    let mut payload = json!({ "id": id, "method": method, "params": params });
    if let Some(sid) = session_id {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("sessionId".to_owned(), Value::String(sid.to_owned()));
        }
    }
    (id, TungMsg::Text(payload.to_string().into()))
}

#[derive(Debug, Clone, Copy)]
pub(super) struct CdpViewportConfig {
    pub width: u32,
    pub height: u32,
    pub dpr: f64,
    pub mobile: bool,
}

pub(super) fn build_init_cdp_msgs(
    next_id: &mut u64,
    session_id: Option<&str>,
    viewport: CdpViewportConfig,
    auto_attach: bool,
    blocked_ports: &[u16],
) -> Vec<TungMsg> {
    let max_w = scaled_screencast_dim(viewport.width, viewport.dpr);
    let max_h = scaled_screencast_dim(viewport.height, viewport.dpr);
    let (width, height, dpr, mobile) = (
        viewport.width,
        viewport.height,
        viewport.dpr,
        viewport.mobile,
    );
    let mut msgs = vec![
        build_cdp_cmd(next_id, session_id, "Page.enable", json!({})).1,
        build_cdp_cmd(next_id, session_id, "Runtime.enable", json!({})).1,
        build_cdp_cmd(next_id, session_id, "Page.bringToFront", json!({})).1,
        build_cdp_cmd(
            next_id,
            session_id,
            "Emulation.setFocusEmulationEnabled",
            json!({ "enabled": true }),
        )
        .1,
        build_cdp_cmd(
            next_id,
            session_id,
            "Fetch.enable",
            json!({ "patterns": loopback_fetch_patterns(blocked_ports) }),
        )
        .1,
        build_cdp_cmd(
            next_id,
            session_id,
            "Runtime.addBinding",
            json!({ "name": "__cockpitCursor", "executionContextName": COCKPIT_ISOLATED_WORLD }),
        )
        .1,
        build_cdp_cmd(
            next_id,
            session_id,
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": CURSOR_WATCHER_JS, "worldName": COCKPIT_ISOLATED_WORLD }),
        )
        .1,
        build_cdp_cmd(
            next_id,
            session_id,
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": width,
                "height": height,
                "deviceScaleFactor": dpr,
                "mobile": mobile
            }),
        )
        .1,
        build_cdp_cmd(
            next_id,
            session_id,
            "Page.startScreencast",
            json!({
                "format": "jpeg",
                "quality": 78,
                "maxWidth": max_w,
                "maxHeight": max_h,
                "everyNthFrame": 1
            }),
        )
        .1,
    ];
    if auto_attach {
        msgs.push(
            build_cdp_cmd(
                next_id,
                session_id,
                "Target.setAutoAttach",
                json!({
                    "autoAttach": true,
                    "waitForDebuggerOnStart": true,
                    "flatten": true
                }),
            )
            .1,
        );
    }
    msgs
}
