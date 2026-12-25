//! Live CDP-to-WebSocket bridge for a single `TabKind::Web` tab.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use cockpit_core::{BrowsingContextId, TabId, WebTabUrl};
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as TungMsg;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::protocol::{
    all_blocked_ports, build_cdp_cmd, build_init_cdp_msgs, cdp_editing_commands,
    default_virtual_key_code, loopback_fetch_patterns, parse_cdp_dim, sanitize_css_cursor,
    scaled_screencast_dim, send_ws_json, send_ws_status, WebTabServerMsg, COPY_SELECTION_JS,
};
use super::{
    validate_web_tab_target_url, BrowserManager, WebTabClientMsg, MAX_VIEWPORT_DIM,
    MIN_VIEWPORT_DIM,
};

type CdpSink = SplitSink<WebSocketStream<MaybeTlsStream<TcpStream>>, TungMsg>;

struct WebTabSession {
    client_ws: WebSocket,
    cdp_tx: CdpSink,
    manager: Arc<BrowserManager>,
    bctx_id: BrowsingContextId,
    tab_id: TabId,
    base_blocked_ports: Vec<u16>,
    next_id: u64,
    cur_width: u32,
    cur_height: u32,
    cur_dpr: f64,
    cur_mobile: bool,
    client_ack_mode: bool,
    popup_stack: Vec<(String, String)>,
    last_cursor: &'static str,
    pending_history_dir: Option<(u64, i64)>,
    pending_history_probe: Option<u64>,
    pending_title_req: Option<u64>,
    pending_copy_req: Option<(u64, bool)>,
    received_screencast_frame: bool,
    pending_screenshot_req: Option<u64>,
}

impl WebTabSession {
    fn active_sid(&self) -> Option<&str> {
        self.popup_stack.last().map(|(s, _)| s.as_str())
    }

    fn clear_pending_requests(&mut self) {
        self.pending_history_dir = None;
        self.pending_history_probe = None;
        self.pending_title_req = None;
        self.pending_copy_req = None;
        self.pending_screenshot_req = None;
    }

    async fn send_cdp(&mut self, session_id: Option<&str>, method: &str, params: Value) -> bool {
        let (_, msg) = build_cdp_cmd(&mut self.next_id, session_id, method, params);
        self.cdp_tx.send(msg).await.is_ok()
    }

    async fn send_cdp_tracked(
        &mut self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
    ) -> Option<u64> {
        let (id, msg) = build_cdp_cmd(&mut self.next_id, session_id, method, params);
        self.cdp_tx.send(msg).await.ok().map(|()| id)
    }

    async fn send_screencast_start(&mut self, session_id: Option<&str>) -> bool {
        let max_w = scaled_screencast_dim(self.cur_width, self.cur_dpr);
        let max_h = scaled_screencast_dim(self.cur_height, self.cur_dpr);
        self.send_cdp(
            session_id,
            "Page.startScreencast",
            json!({
                "format": "jpeg",
                "quality": 78,
                "maxWidth": max_w,
                "maxHeight": max_h,
                "everyNthFrame": 1,
            }),
        )
        .await
    }

    async fn probe_history(&mut self) {
        let active_sid = self.active_sid().map(str::to_owned);
        if let Some(hid) = self
            .send_cdp_tracked(
                active_sid.as_deref(),
                "Page.getNavigationHistory",
                json!({}),
            )
            .await
        {
            self.pending_history_probe = Some(hid);
        }
    }

    async fn handle_cdp_response(&mut self, resp_id: u64, val: &Value) -> Result<bool, ()> {
        if let Some((req_id, delta)) = self.pending_history_dir {
            if resp_id == req_id {
                self.pending_history_dir = None;
                self.navigate_history_delta(val, delta).await?;
                return Ok(true);
            }
        }
        if self.pending_history_probe == Some(resp_id) {
            self.pending_history_probe = None;
            self.emit_history_state(val).await?;
            return Ok(true);
        }
        if self.pending_title_req == Some(resp_id) {
            self.pending_title_req = None;
            if let Some(title) = val
                .pointer("/result/result/value")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
            {
                let capped: String = title.chars().take(120).collect();
                if !send_ws_json(
                    &mut self.client_ws,
                    &WebTabServerMsg::Title { title: &capped },
                )
                .await
                {
                    return Err(());
                }
            }
            return Ok(true);
        }
        if let Some((req_id, do_cut)) = self.pending_copy_req {
            if resp_id == req_id {
                self.pending_copy_req = None;
                self.complete_copy_request(val, do_cut).await?;
                return Ok(true);
            }
        }
        if self.pending_screenshot_req == Some(resp_id) {
            self.pending_screenshot_req = None;
            if let Some(data) = val
                .pointer("/result/data")
                .and_then(Value::as_str)
                .filter(|d| !d.is_empty())
            {
                self.received_screencast_frame = true;
                if !send_ws_json(
                    &mut self.client_ws,
                    &WebTabServerMsg::Frame {
                        data,
                        width: self.cur_width,
                        height: self.cur_height,
                        session_id: 0,
                    },
                )
                .await
                {
                    return Err(());
                }
            }
            return Ok(true);
        }
        Ok(false)
    }

    async fn navigate_history_delta(&mut self, val: &Value, delta: i64) -> Result<(), ()> {
        let (Some(cur), Some(entries)) = (
            val.pointer("/result/currentIndex").and_then(Value::as_i64),
            val.pointer("/result/entries").and_then(Value::as_array),
        ) else {
            return Ok(());
        };
        let Ok(idx_usize) = usize::try_from(cur.saturating_add(delta)) else {
            return Ok(());
        };
        let Some(entry) = entries.get(idx_usize) else {
            return Ok(());
        };
        let entry_url = entry.get("url").and_then(Value::as_str).unwrap_or("");
        let blocked = all_blocked_ports(&self.base_blocked_ports, &self.manager);
        if validate_web_tab_target_url(entry_url, &blocked).is_ok() {
            if let Some(eid) = entry.get("id").and_then(Value::as_i64) {
                let active_sid = self.active_sid().map(str::to_owned);
                if !self
                    .send_cdp(
                        active_sid.as_deref(),
                        "Page.navigateToHistoryEntry",
                        json!({ "entryId": eid }),
                    )
                    .await
                {
                    return Err(());
                }
            }
        }
        Ok(())
    }

    async fn emit_history_state(&mut self, val: &Value) -> Result<(), ()> {
        if let (Some(cur), Some(entries)) = (
            val.pointer("/result/currentIndex").and_then(Value::as_i64),
            val.pointer("/result/entries").and_then(Value::as_array),
        ) {
            let can_go_back = cur > 0;
            let can_go_forward =
                usize::try_from(cur.saturating_add(1)).is_ok_and(|next| next < entries.len());
            if !send_ws_json(
                &mut self.client_ws,
                &WebTabServerMsg::HistoryState {
                    can_go_back,
                    can_go_forward,
                },
            )
            .await
            {
                return Err(());
            }
        }
        Ok(())
    }

    async fn complete_copy_request(&mut self, val: &Value, do_cut: bool) -> Result<(), ()> {
        if let Some(text) = val.pointer("/result/result/value").and_then(Value::as_str) {
            let capped: String = text.chars().take(32_768).collect();
            if !send_ws_json(
                &mut self.client_ws,
                &WebTabServerMsg::Clipboard { text: &capped },
            )
            .await
            {
                return Err(());
            }
        }
        if do_cut {
            let active_sid = self.active_sid().map(str::to_owned);
            if !self
                .send_cdp(
                    active_sid.as_deref(),
                    "Input.dispatchKeyEvent",
                    json!({
                        "type": "rawKeyDown",
                        "key": "x",
                        "code": "KeyX",
                        "modifiers": 2,
                        "windowsVirtualKeyCode": 88,
                        "nativeVirtualKeyCode": 88,
                        "commands": ["cut"],
                    }),
                )
                .await
            {
                return Err(());
            }
        }
        Ok(())
    }

    async fn handle_popup_attached(&mut self, val: &Value) -> Result<(), ()> {
        let target_type = val
            .pointer("/params/targetInfo/type")
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(psid) = val.pointer("/params/sessionId").and_then(Value::as_str) else {
            return Ok(());
        };
        let ptid = val
            .pointer("/params/targetInfo/targetId")
            .and_then(Value::as_str)
            .unwrap_or("");
        if target_type == "page" && !ptid.is_empty() {
            let popup_url = val
                .pointer("/params/targetInfo/url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let blocked = all_blocked_ports(&self.base_blocked_ports, &self.manager);
            let url_allowed = popup_url.is_empty()
                || popup_url == "about:blank"
                || validate_web_tab_target_url(popup_url, &blocked).is_ok();
            if !url_allowed {
                if !self
                    .send_cdp(None, "Target.closeTarget", json!({ "targetId": ptid }))
                    .await
                    || !self
                        .send_cdp(Some(psid), "Runtime.runIfWaitingForDebugger", json!({}))
                        .await
                {
                    return Err(());
                }
                return Ok(());
            }
            let prev_sid = self.active_sid().map(str::to_owned);
            if !self
                .send_cdp(prev_sid.as_deref(), "Page.stopScreencast", json!({}))
                .await
            {
                return Err(());
            }
            self.popup_stack.push((psid.to_owned(), ptid.to_owned()));
            self.clear_pending_requests();
            let blocked = all_blocked_ports(&self.base_blocked_ports, &self.manager);
            for m in build_init_cdp_msgs(
                &mut self.next_id,
                Some(psid),
                super::protocol::CdpViewportConfig {
                    width: self.cur_width,
                    height: self.cur_height,
                    dpr: self.cur_dpr,
                    mobile: self.cur_mobile,
                },
                true,
                &blocked,
            ) {
                if self.cdp_tx.send(m).await.is_err() {
                    return Err(());
                }
            }
            if !self
                .send_cdp(Some(psid), "Runtime.runIfWaitingForDebugger", json!({}))
                .await
            {
                return Err(());
            }
            if !send_ws_json(
                &mut self.client_ws,
                &WebTabServerMsg::Popup {
                    active: true,
                    url: popup_url,
                },
            )
            .await
            {
                return Err(());
            }
        } else {
            let blocked = all_blocked_ports(&self.base_blocked_ports, &self.manager);
            for m in [
                build_cdp_cmd(
                    &mut self.next_id,
                    Some(psid),
                    "Fetch.enable",
                    json!({ "patterns": loopback_fetch_patterns(&blocked) }),
                )
                .1,
                build_cdp_cmd(
                    &mut self.next_id,
                    Some(psid),
                    "Target.setAutoAttach",
                    json!({
                        "autoAttach": true,
                        "waitForDebuggerOnStart": true,
                        "flatten": true
                    }),
                )
                .1,
                build_cdp_cmd(
                    &mut self.next_id,
                    Some(psid),
                    "Runtime.runIfWaitingForDebugger",
                    json!({}),
                )
                .1,
            ] {
                if self.cdp_tx.send(m).await.is_err() {
                    return Err(());
                }
            }
        }
        Ok(())
    }

    async fn handle_popup_detached(&mut self, val: &Value) -> Result<(), ()> {
        let Some(dsid) = val.pointer("/params/sessionId").and_then(Value::as_str) else {
            return Ok(());
        };
        let was_top = self.popup_stack.last().is_some_and(|(s, _)| s == dsid);
        self.popup_stack.retain(|(s, _)| s != dsid);
        if !was_top {
            return Ok(());
        }
        self.clear_pending_requests();
        let next_sid = self.popup_stack.last().map(|(s, _)| s.clone());
        let next_sid_ref = next_sid.as_deref();
        if !self
            .send_cdp(next_sid_ref, "Page.bringToFront", json!({}))
            .await
            || !self
                .send_cdp(
                    next_sid_ref,
                    "Emulation.setFocusEmulationEnabled",
                    json!({ "enabled": true }),
                )
                .await
            || !self
                .send_cdp(
                    next_sid_ref,
                    "Emulation.setDeviceMetricsOverride",
                    json!({
                        "width": self.cur_width,
                        "height": self.cur_height,
                        "deviceScaleFactor": self.cur_dpr,
                        "mobile": self.cur_mobile
                    }),
                )
                .await
            || !self.send_screencast_start(next_sid_ref).await
        {
            return Err(());
        }
        if self.popup_stack.is_empty()
            && !send_ws_json(
                &mut self.client_ws,
                &WebTabServerMsg::Popup {
                    active: false,
                    url: "",
                },
            )
            .await
        {
            return Err(());
        }
        Ok(())
    }

    async fn handle_cdp_event(&mut self, val: &Value) -> Result<(), ()> {
        let Some(method) = val.get("method").and_then(Value::as_str) else {
            return Ok(());
        };
        let ev_sid = val.get("sessionId").and_then(Value::as_str);

        if method == "Target.attachedToTarget" {
            return self.handle_popup_attached(val).await;
        }
        if method == "Target.detachedFromTarget" {
            return self.handle_popup_detached(val).await;
        }
        if method == "Fetch.requestPaused" {
            let Some(request_id) = val.pointer("/params/requestId").and_then(Value::as_str) else {
                return Ok(());
            };
            let req_url = val
                .pointer("/params/request/url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let blocked = all_blocked_ports(&self.base_blocked_ports, &self.manager);
            let allowed = req_url == "about:blank"
                || req_url == "about:srcdoc"
                || req_url.starts_with("data:")
                || req_url.starts_with("blob:")
                || validate_web_tab_target_url(req_url, &blocked).is_ok();
            let ok = if allowed {
                self.send_cdp(
                    ev_sid,
                    "Fetch.continueRequest",
                    json!({ "requestId": request_id }),
                )
                .await
            } else {
                self.send_cdp(
                    ev_sid,
                    "Fetch.failRequest",
                    json!({ "requestId": request_id, "errorReason": "BlockedByClient" }),
                )
                .await
            };
            return if ok { Ok(()) } else { Err(()) };
        }

        let is_active = ev_sid == self.active_sid();
        if !is_active {
            return Ok(());
        }

        match method {
            "Page.screencastFrame" => {
                let Some(params) = val.get("params") else {
                    return Ok(());
                };
                self.received_screencast_frame = true;
                let sid = params.get("sessionId").and_then(Value::as_i64).unwrap_or(0);
                if !self.client_ack_mode
                    && sid > 0
                    && !self
                        .send_cdp(
                            ev_sid,
                            "Page.screencastFrameAck",
                            json!({ "sessionId": sid }),
                        )
                        .await
                {
                    return Err(());
                }
                if let Some(data) = params.get("data").and_then(Value::as_str) {
                    let meta = params.get("metadata");
                    let width =
                        parse_cdp_dim(meta.and_then(|m| m.get("deviceWidth")), self.cur_width);
                    let height =
                        parse_cdp_dim(meta.and_then(|m| m.get("deviceHeight")), self.cur_height);
                    if !send_ws_json(
                        &mut self.client_ws,
                        &WebTabServerMsg::Frame {
                            data,
                            width,
                            height,
                            session_id: sid,
                        },
                    )
                    .await
                    {
                        return Err(());
                    }
                }
            }
            "Runtime.bindingCalled" => {
                if val.pointer("/params/name").and_then(Value::as_str) == Some("__cockpitCursor") {
                    if let Some(raw_cursor) = val.pointer("/params/payload").and_then(Value::as_str)
                    {
                        let safe_cursor = sanitize_css_cursor(raw_cursor);
                        if safe_cursor != self.last_cursor {
                            self.last_cursor = safe_cursor;
                            if !send_ws_json(
                                &mut self.client_ws,
                                &WebTabServerMsg::Cursor {
                                    cursor: safe_cursor,
                                },
                            )
                            .await
                            {
                                return Err(());
                            }
                        }
                    }
                }
            }
            "Page.frameStartedLoading" => {
                if !send_ws_json(
                    &mut self.client_ws,
                    &WebTabServerMsg::Loading { loading: true },
                )
                .await
                {
                    return Err(());
                }
            }
            "Page.frameStoppedLoading" => {
                if !send_ws_json(
                    &mut self.client_ws,
                    &WebTabServerMsg::Loading { loading: false },
                )
                .await
                {
                    return Err(());
                }
                let active_sid = self.active_sid().map(str::to_owned);
                self.pending_title_req = self
                    .send_cdp_tracked(
                        active_sid.as_deref(),
                        "Runtime.evaluate",
                        json!({ "expression": "document.title", "returnByValue": true }),
                    )
                    .await;
                if !self.received_screencast_frame && self.pending_screenshot_req.is_none() {
                    self.pending_screenshot_req = self
                        .send_cdp_tracked(
                            active_sid.as_deref(),
                            "Page.captureScreenshot",
                            json!({ "format": "jpeg", "quality": 78 }),
                        )
                        .await;
                }
                self.probe_history().await;
            }
            "Page.frameNavigated" if val.pointer("/params/frame/parentId").is_none() => {
                self.emit_navigation_url(val).await?;
            }
            "Page.navigatedWithinDocument" => {
                self.emit_navigation_url(val).await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn emit_navigation_url(&mut self, val: &Value) -> Result<(), ()> {
        let url_opt = val
            .pointer("/params/frame/url")
            .or_else(|| val.pointer("/params/url"))
            .and_then(Value::as_str);
        if let Some(url) = url_opt {
            let msg = if self.popup_stack.is_empty() {
                WebTabServerMsg::Navigated { url }
            } else {
                WebTabServerMsg::Popup { active: true, url }
            };
            if !send_ws_json(&mut self.client_ws, &msg).await {
                return Err(());
            }
            self.probe_history().await;
        }
        Ok(())
    }

    async fn handle_client_msg(&mut self, cmd: WebTabClientMsg) -> Result<(), ()> {
        let active_sid = self.active_sid().map(str::to_owned);
        let sid_ref = active_sid.as_deref();
        match cmd {
            WebTabClientMsg::Resize {
                width,
                height,
                dpr,
                mobile,
                ack_frames,
            } => {
                let w = width.clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_DIM);
                let h = height.clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_DIM);
                let clamped_dpr = if dpr.is_finite() {
                    dpr.clamp(1.0, 2.0)
                } else {
                    1.0
                };
                self.cur_width = w;
                self.cur_height = h;
                self.cur_dpr = clamped_dpr;
                self.cur_mobile = mobile;
                if ack_frames {
                    self.client_ack_mode = true;
                }
                if !self
                    .send_cdp(sid_ref, "Page.stopScreencast", json!({}))
                    .await
                    || !self
                        .send_cdp(
                            sid_ref,
                            "Emulation.setDeviceMetricsOverride",
                            json!({
                                "width": w,
                                "height": h,
                                "deviceScaleFactor": clamped_dpr,
                                "mobile": mobile,
                            }),
                        )
                        .await
                    || !self.send_screencast_start(sid_ref).await
                {
                    return Err(());
                }
            }
            WebTabClientMsg::Mouse {
                action,
                x,
                y,
                button,
                click_count,
                buttons,
                modifiers,
            } => {
                if !x.is_finite() || !y.is_finite() {
                    return Ok(());
                }
                let ev_type = match action.as_str() {
                    "down" => "mousePressed",
                    "up" => "mouseReleased",
                    _ => "mouseMoved",
                };
                let btn = match button.as_str() {
                    "none" => "none",
                    "right" => "right",
                    "middle" => "middle",
                    _ => "left",
                };
                let effective_buttons = if ev_type == "mousePressed" && buttons == 0 {
                    match btn {
                        "right" => 2,
                        "middle" => 4,
                        "left" => 1,
                        _ => 0,
                    }
                } else {
                    buttons & 0x07
                };
                let mut params = json!({
                    "type": ev_type,
                    "x": x.clamp(0.0, f64::from(MAX_VIEWPORT_DIM)),
                    "y": y.clamp(0.0, f64::from(MAX_VIEWPORT_DIM)),
                    "button": btn,
                    "buttons": effective_buttons,
                    "modifiers": modifiers & 0x0F,
                });
                if ev_type != "mouseMoved" {
                    if let Some(obj) = params.as_object_mut() {
                        obj.insert(
                            "clickCount".to_owned(),
                            Value::from(click_count.clamp(1, 3)),
                        );
                    }
                }
                if !self
                    .send_cdp(sid_ref, "Input.dispatchMouseEvent", params)
                    .await
                {
                    return Err(());
                }
            }
            WebTabClientMsg::Wheel {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                if !x.is_finite() || !y.is_finite() || !delta_x.is_finite() || !delta_y.is_finite()
                {
                    return Ok(());
                }
                if !self
                    .send_cdp(
                        sid_ref,
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseWheel",
                            "x": x.clamp(0.0, f64::from(MAX_VIEWPORT_DIM)),
                            "y": y.clamp(0.0, f64::from(MAX_VIEWPORT_DIM)),
                            "deltaX": delta_x.clamp(-2000.0, 2000.0),
                            "deltaY": delta_y.clamp(-2000.0, 2000.0),
                        }),
                    )
                    .await
                {
                    return Err(());
                }
            }
            WebTabClientMsg::Key {
                action,
                key,
                code,
                text,
                modifiers,
                key_code,
                repeat,
            } => {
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
                let masked_mods = modifiers & 0x0F;
                let mut params = json!({
                    "type": ev_type,
                    "key": safe_key,
                    "code": safe_code,
                    "modifiers": masked_mods,
                    "windowsVirtualKeyCode": vk,
                    "nativeVirtualKeyCode": vk,
                    "autoRepeat": repeat,
                });
                if let Some(t) = safe_text {
                    if let Some(obj) = params.as_object_mut() {
                        obj.insert("text".to_owned(), Value::String(t.clone()));
                        obj.insert("unmodifiedText".to_owned(), Value::String(t));
                    }
                }
                if action != "up" {
                    let cmds = cdp_editing_commands(&safe_key, masked_mods);
                    if !cmds.is_empty() {
                        if let Some(obj) = params.as_object_mut() {
                            obj.insert("commands".to_owned(), json!(cmds));
                        }
                    }
                }
                if !self
                    .send_cdp(sid_ref, "Input.dispatchKeyEvent", params)
                    .await
                {
                    return Err(());
                }
            }
            WebTabClientMsg::InsertText { text } => {
                let capped: String = text.chars().take(4096).collect();
                if !self
                    .send_cdp(sid_ref, "Input.insertText", json!({ "text": capped }))
                    .await
                {
                    return Err(());
                }
            }
            WebTabClientMsg::Copy { cut } => {
                let Some(req_id) = self
                    .send_cdp_tracked(
                        sid_ref,
                        "Runtime.evaluate",
                        json!({ "expression": COPY_SELECTION_JS, "returnByValue": true }),
                    )
                    .await
                else {
                    return Err(());
                };
                self.pending_copy_req = Some((req_id, cut));
            }
            WebTabClientMsg::Focus => {
                if !self.send_cdp(sid_ref, "Page.bringToFront", json!({})).await
                    || !self
                        .send_cdp(
                            sid_ref,
                            "Emulation.setFocusEmulationEnabled",
                            json!({ "enabled": true }),
                        )
                        .await
                {
                    return Err(());
                }
            }
            WebTabClientMsg::FrameAck { session_id } => {
                if session_id > 0
                    && !self
                        .send_cdp(
                            sid_ref,
                            "Page.screencastFrameAck",
                            json!({ "sessionId": session_id }),
                        )
                        .await
                {
                    return Err(());
                }
            }
            WebTabClientMsg::ClosePopup => {
                if let Some((_, ptid)) = self.popup_stack.last().cloned() {
                    if !self
                        .send_cdp(None, "Target.closeTarget", json!({ "targetId": ptid }))
                        .await
                    {
                        return Err(());
                    }
                }
            }
            WebTabClientMsg::Navigate { url } => {
                let blocked = all_blocked_ports(&self.base_blocked_ports, &self.manager);
                match validate_web_tab_target_url(&url, &blocked) {
                    Ok(safe_url) => {
                        if !self
                            .send_cdp(
                                sid_ref,
                                "Page.navigate",
                                json!({ "url": safe_url.as_str() }),
                            )
                            .await
                        {
                            return Err(());
                        }
                    }
                    Err(err) => {
                        let _ = send_ws_status(&mut self.client_ws, "nav_error", &err).await;
                    }
                }
            }
            WebTabClientMsg::History { action } => {
                if action == "reload" {
                    if !self.send_cdp(sid_ref, "Page.reload", json!({})).await {
                        return Err(());
                    }
                } else if action == "back" || action == "forward" {
                    let Some(req_id) = self
                        .send_cdp_tracked(sid_ref, "Page.getNavigationHistory", json!({}))
                        .await
                    else {
                        return Err(());
                    };
                    self.pending_history_dir =
                        Some((req_id, if action == "back" { -1 } else { 1 }));
                }
            }
        }
        Ok(())
    }

    async fn shutdown(mut self) {
        if self
            .manager
            .release_tab_viewer(&self.bctx_id, self.tab_id)
            .await
        {
            let active_sid = self.active_sid().map(str::to_owned);
            let _ = self
                .send_cdp(active_sid.as_deref(), "Page.stopScreencast", json!({}))
                .await;
            let popups = std::mem::take(&mut self.popup_stack);
            for (_, ptid) in popups {
                let _ = self
                    .send_cdp(None, "Target.closeTarget", json!({ "targetId": ptid }))
                    .await;
            }
        }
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
    mut lan_revoke_rx: Option<tokio::sync::watch::Receiver<u64>>,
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
    if lan_revoke_rx
        .as_ref()
        .is_some_and(|r| r.has_changed().unwrap_or(true))
    {
        let _ = manager.release_tab_viewer(&bctx_id, tab_id).await;
        return;
    }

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
    let cur_width: u32 = 1280;
    let cur_height: u32 = 800;
    let cur_dpr: f64 = 1.0;
    let cur_mobile = false;

    let init_blocked = all_blocked_ports(&base_blocked_ports, &manager);
    for msg in build_init_cdp_msgs(
        &mut next_id,
        None,
        super::protocol::CdpViewportConfig {
            width: cur_width,
            height: cur_height,
            dpr: cur_dpr,
            mobile: cur_mobile,
        },
        true,
        &init_blocked,
    ) {
        if cdp_tx.send(msg).await.is_err() {
            let _ = manager.release_tab_viewer(&bctx_id, tab_id).await;
            return;
        }
    }
    if is_fresh_target {
        let (_, nav_msg) = build_cdp_cmd(
            &mut next_id,
            None,
            "Page.navigate",
            json!({ "url": initial_url.as_str() }),
        );
        let _ = cdp_tx.send(nav_msg).await;
    }

    let _ = send_ws_status(&mut client_ws, "ready", "Connected").await;

    let mut session = WebTabSession {
        client_ws,
        cdp_tx,
        manager,
        bctx_id,
        tab_id,
        base_blocked_ports,
        next_id,
        cur_width,
        cur_height,
        cur_dpr,
        cur_mobile,
        client_ack_mode: false,
        popup_stack: Vec::new(),
        last_cursor: "default",
        pending_history_dir: None,
        pending_history_probe: None,
        pending_title_req: None,
        pending_copy_req: None,
        received_screencast_frame: false,
        pending_screenshot_req: None,
    };

    if lan_revoke_rx
        .as_ref()
        .is_some_and(|r| r.has_changed().unwrap_or(true))
    {
        let _ = session
            .manager
            .release_tab_viewer(&session.bctx_id, session.tab_id)
            .await;
        return;
    }

    loop {
        tokio::select! {
            _ = async {
                match &mut lan_revoke_rx {
                    Some(rx) => {
                        let _ = rx.changed().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            } => {
                break;
            }
            cdp_item = cdp_rx.next() => {
                let Some(Ok(msg)) = cdp_item else { break; };
                let TungMsg::Text(txt) = msg else { continue; };
                let Ok(val) = serde_json::from_str::<Value>(&txt) else { continue; };
                if let Some(resp_id) = val.get("id").and_then(Value::as_u64) {
                    match session.handle_cdp_response(resp_id, &val).await {
                        Ok(true) => continue,
                        Ok(false) => {}
                        Err(()) => break,
                    }
                }
                if session.handle_cdp_event(&val).await.is_err() {
                    break;
                }
            }
            client_item = session.client_ws.recv() => {
                let Some(Ok(msg)) = client_item else { break; };
                match msg {
                    Message::Close(_) => break,
                    Message::Text(txt) => {
                        let Ok(cmd) = serde_json::from_str::<WebTabClientMsg>(&txt) else { continue; };
                        if session.handle_client_msg(cmd).await.is_err() {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    session.shutdown().await;
}
