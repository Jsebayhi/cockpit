use std::io;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

pub const MAX_INCOMING_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundedLine {
    Eof,
    Line,
    TooLong,
}

pub async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<BoundedLine> {
    buf.clear();
    let mut discarding = false;
    let mut read_any = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(if !read_any {
                BoundedLine::Eof
            } else if discarding {
                BoundedLine::TooLong
            } else {
                BoundedLine::Line
            });
        }
        read_any = true;
        let newline_pos = available.iter().position(|&b| b == b'\n');
        let slice_len = newline_pos.map_or(available.len(), |pos| pos.saturating_add(1));
        if !discarding {
            let chunk = available.get(..slice_len).unwrap_or(&[]);
            let next_len = buf.len().saturating_add(chunk.len());
            if next_len > max_bytes {
                discarding = true;
                buf.clear();
            } else {
                buf.extend_from_slice(chunk);
            }
        }
        reader.consume(slice_len);
        if newline_pos.is_some() {
            return Ok(if discarding {
                BoundedLine::TooLong
            } else {
                BoundedLine::Line
            });
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: &'static str,
    pub id: u64,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl JsonRpcRequest {
    #[must_use]
    pub fn new(id: u64, method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            method: method.into(),
            params,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcNotification {
    pub jsonrpc: &'static str,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl JsonRpcNotification {
    #[must_use]
    pub fn new(method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            jsonrpc: "2.0",
            method: method.into(),
            params,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    #[must_use]
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    #[must_use]
    pub fn err(id: Value, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Clone)]
pub enum IncomingMessage {
    Response {
        id: u64,
        result: Option<Value>,
        error: Option<JsonRpcError>,
    },
    ServerRequest {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
}

pub fn parse_incoming_line(line: &str) -> Result<IncomingMessage, String> {
    let val: Value = serde_json::from_str(line).map_err(|e| format!("invalid JSON-RPC: {e}"))?;
    let method = val.get("method").and_then(Value::as_str).map(str::to_owned);
    let id = val.get("id").cloned();

    match (method, id) {
        (Some(m), Some(req_id)) => Ok(IncomingMessage::ServerRequest {
            id: req_id,
            method: m,
            params: val.get("params").cloned().unwrap_or(Value::Null),
        }),
        (Some(m), None) => Ok(IncomingMessage::Notification {
            method: m,
            params: val.get("params").cloned().unwrap_or(Value::Null),
        }),
        (None, Some(resp_id)) => {
            let numeric_id = resp_id
                .as_u64()
                .ok_or_else(|| "response id is not u64".to_owned())?;
            let error = val
                .get("error")
                .filter(|v| !v.is_null())
                .map(|v| serde_json::from_value::<JsonRpcError>(v.clone()))
                .transpose()
                .map_err(|e| format!("invalid jsonrpc error: {e}"))?;
            let result = val.get("result").cloned();
            Ok(IncomingMessage::Response {
                id: numeric_id,
                result,
                error,
            })
        }
        (None, None) => Err("JSON-RPC frame missing both method and id".to_owned()),
    }
}

#[must_use]
pub fn initialize_params() -> Value {
    json!({
        "protocolVersion": 1,
        "clientInfo": {
            "name": "cockpit",
            "version": env!("CARGO_PKG_VERSION")
        },
        "clientCapabilities": {
            "fs": {
                "readTextFile": false,
                "writeTextFile": false
            },
            "terminal": false
        }
    })
}

#[must_use]
pub fn session_new_params(cwd: &str) -> Value {
    json!({
        "cwd": cwd,
        "mcpServers": []
    })
}

#[must_use]
pub fn session_load_params(session_id: &str, cwd: &str) -> Value {
    json!({
        "sessionId": session_id,
        "cwd": cwd,
        "mcpServers": []
    })
}

#[must_use]
pub fn session_prompt_text_params(session_id: &str, text: &str) -> Value {
    json!({
        "sessionId": session_id,
        "prompt": [
            {
                "type": "text",
                "text": text
            }
        ]
    })
}

#[must_use]
pub fn session_cancel_params(session_id: &str) -> Value {
    json!({ "sessionId": session_id })
}

#[must_use]
pub fn session_set_model_params(session_id: &str, model_id: &str) -> Value {
    json!({
        "sessionId": session_id,
        "modelId": model_id
    })
}

#[must_use]
pub fn session_set_mode_params(session_id: &str, mode_id: &str) -> Value {
    json!({
        "sessionId": session_id,
        "modeId": mode_id
    })
}

#[must_use]
pub fn session_set_config_option_params(session_id: &str, config_id: &str, value: &str) -> Value {
    json!({
        "sessionId": session_id,
        "configId": config_id,
        "value": value
    })
}

#[must_use]
pub fn permission_cancelled_result() -> Value {
    json!({ "outcome": { "outcome": "cancelled" } })
}

#[must_use]
pub fn permission_selected_result(option_id: &str) -> Value {
    json!({
        "outcome": {
            "outcome": "selected",
            "optionId": option_id
        }
    })
}

#[must_use]
pub fn redact_sensitive(raw: &str) -> String {
    let mut out = redact_pem_blocks(raw);
    out = redact_url_userinfo(&out);
    for prefix in [
        "Bearer ",
        "bearer ",
        "Basic ",
        "basic ",
        "ya29.",
        "1//",
        "AIza",
        "eyJ",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "github_pat_",
        "glpat-",
        "sk-ant-",
        "sk-",
        "AKIA",
        "ASIA",
        "__Host-cockpit_lan=",
    ] {
        out = redact_token_prefix(&out, prefix);
    }
    out
}

pub fn redact_json_value(value: &mut Value) {
    match value {
        Value::String(s) => {
            let clean = redact_sensitive(s);
            if clean != *s {
                *s = clean;
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_json_value(item);
            }
        }
        Value::Object(map) => {
            for val in map.values_mut() {
                redact_json_value(val);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn redact_pem_blocks(input: &str) -> String {
    const BEGIN_PREFIX: &str = "-----BEGIN ";
    const END_PREFIX: &str = "-----END ";
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(BEGIN_PREFIX) {
        if let Some(before) = rest.get(..start) {
            result.push_str(before);
        }
        let after_begin = rest.get(start..).unwrap_or("");
        if let Some(header_end) = after_begin.find("PRIVATE KEY-----") {
            let search_from = header_end.saturating_add("PRIVATE KEY-----".len());
            let tail = after_begin.get(search_from..).unwrap_or("");
            if let Some(end_idx) = tail.find(END_PREFIX) {
                let end_tail = tail.get(end_idx..).unwrap_or("");
                let close_offset = end_tail
                    .find("-----")
                    .and_then(|_| {
                        end_tail
                            .get(END_PREFIX.len()..)
                            .and_then(|s| s.find("-----"))
                    })
                    .map(|idx| END_PREFIX.len().saturating_add(idx).saturating_add(5))
                    .unwrap_or(end_tail.len());
                result.push_str("[REDACTED_PRIVATE_KEY]");
                rest = end_tail.get(close_offset..).unwrap_or("");
            } else {
                result.push_str("[REDACTED_PRIVATE_KEY]");
                return result;
            }
        } else {
            if let Some(chunk) = after_begin.get(..BEGIN_PREFIX.len()) {
                result.push_str(chunk);
            }
            rest = after_begin.get(BEGIN_PREFIX.len()..).unwrap_or("");
        }
    }
    result.push_str(rest);
    result
}

fn find_earliest_scheme(input: &str) -> Option<(usize, usize)> {
    const SCHEMES: [&str; 7] = [
        "https://",
        "http://",
        "socks5h://",
        "socks5://",
        "ftp://",
        "wss://",
        "ws://",
    ];
    let lower = input.to_ascii_lowercase();
    SCHEMES
        .iter()
        .filter_map(|scheme| lower.find(scheme).map(|idx| (idx, scheme.len())))
        .min_by_key(|(idx, _)| *idx)
}

fn redact_url_userinfo(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some((scheme_idx, scheme_len)) = find_earliest_scheme(rest) {
        let head_end = scheme_idx.saturating_add(scheme_len);
        if let Some(head) = rest.get(..head_end) {
            result.push_str(head);
        }
        let after_scheme = rest.get(head_end..).unwrap_or("");
        let auth_end = after_scheme
            .find(|c: char| c == '/' || c.is_whitespace() || c == '"' || c == '\'')
            .unwrap_or(after_scheme.len());
        let authority = after_scheme.get(..auth_end).unwrap_or("");
        if let Some(at_pos) = authority.rfind('@') {
            result.push_str("[REDACTED]@");
            if let Some(host_part) = authority.get(at_pos.saturating_add(1)..) {
                result.push_str(host_part);
            }
        } else {
            result.push_str(authority);
        }
        rest = after_scheme.get(auth_end..).unwrap_or("");
    }
    result.push_str(rest);
    result
}

fn redact_token_prefix(input: &str, prefix: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(prefix) {
        let before = rest.get(..idx).unwrap_or("");
        result.push_str(before);
        result.push_str(prefix);
        result.push_str("[REDACTED]");
        let after = rest.get(idx.saturating_add(prefix.len())..).unwrap_or("");
        let tok_end = after
            .find(|c: char| {
                c.is_whitespace()
                    || c == '"'
                    || c == '\''
                    || c == ','
                    || c == '}'
                    || c == ';'
                    || c == ')'
            })
            .unwrap_or(after.len());
        rest = after.get(tok_end..).unwrap_or("");
    }
    result.push_str(rest);
    result
}
