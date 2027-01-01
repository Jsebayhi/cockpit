use std::io;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

pub const MAX_INCOMING_LINE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_PROMPT_IMAGES: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpPromptImage {
    pub mime_type: String,
    pub data_base64: String,
    pub label: Option<String>,
    pub path_fallback: Option<String>,
}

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
        (Some(m), Some(req_id)) => {
            if !req_id.is_string() && !req_id.is_number() {
                return Err("server request id must be string or number".to_owned());
            }
            Ok(IncomingMessage::ServerRequest {
                id: req_id,
                method: m,
                params: val.get("params").cloned().unwrap_or(Value::Null),
            })
        }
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
pub fn session_list_params(cwd: &str) -> Value {
    json!({
        "cwd": cwd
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

pub fn session_prompt_params(
    session_id: &str,
    text: &str,
    images: &[AcpPromptImage],
    native_image: bool,
) -> Result<Value, String> {
    let mut blocks = Vec::with_capacity(images.len().saturating_add(1));
    if !text.is_empty() {
        blocks.push(json!({
            "type": "text",
            "text": text
        }));
    }
    for img in images {
        if native_image {
            blocks.push(json!({
                "type": "image",
                "data": img.data_base64,
                "mimeType": img.mime_type
            }));
        } else if let Some(path) = img.path_fallback.as_deref().filter(|p| !p.is_empty()) {
            let label = img
                .label
                .as_deref()
                .filter(|l| !l.is_empty())
                .unwrap_or("image");
            blocks.push(json!({
                "type": "text",
                "text": format!("[Attached {label}: {path}]")
            }));
        } else {
            return Err("agent does not support native image prompts and no file path fallback is available".to_owned());
        }
    }
    if blocks.is_empty() {
        return Err("prompt must contain text or at least one image".to_owned());
    }
    Ok(json!({
        "sessionId": session_id,
        "prompt": blocks
    }))
}

#[must_use]
pub fn session_cancel_params(session_id: &str) -> Value {
    json!({ "sessionId": session_id })
}

#[must_use]
pub fn session_fork_params(session_id: &str, cwd: &str) -> Value {
    json!({
        "sessionId": session_id,
        "cwd": cwd,
        "mcpServers": []
    })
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
    for (prefix, case_insensitive, require_boundary) in [
        ("Bearer ", true, false),
        ("Basic ", true, false),
        ("ya29.", false, true),
        ("1//", false, true),
        ("AIza", false, true),
        ("eyJ", false, true),
        ("ghp_", false, true),
        ("gho_", false, true),
        ("ghu_", false, true),
        ("ghs_", false, true),
        ("github_pat_", false, true),
        ("glpat-", false, true),
        ("sk-ant-", false, true),
        ("sk-", false, true),
        ("AKIA", false, true),
        ("ASIA", false, true),
        ("__Host-cockpit_lan=", false, false),
    ] {
        out = redact_token_prefix(&out, prefix, case_insensitive, require_boundary);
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
    const PRIVATE_KEY_MARKER: &str = "PRIVATE KEY-----";
    const END_PREFIX: &str = "-----END ";
    let mut result = String::with_capacity(input.len());
    let mut pos = 0_usize;
    let bytes_len = input.len();
    while pos < bytes_len {
        let Some(tail) = input.get(pos..) else {
            break;
        };
        let Some(rel_start) = tail.find(BEGIN_PREFIX) else {
            result.push_str(tail);
            break;
        };
        let start = pos.saturating_add(rel_start);
        if let Some(before) = input.get(pos..start) {
            result.push_str(before);
        }
        let header_search_start = start.saturating_add(BEGIN_PREFIX.len());
        let header_tail = input.get(header_search_start..).unwrap_or("");
        let next_line_end = header_tail.find('\n').unwrap_or(header_tail.len());
        let header_slice = header_tail.get(..next_line_end).unwrap_or("");
        if let Some(rel_marker) = header_slice.find(PRIVATE_KEY_MARKER) {
            let body_start = header_search_start
                .saturating_add(rel_marker)
                .saturating_add(PRIVATE_KEY_MARKER.len());
            let body_tail = input.get(body_start..).unwrap_or("");
            if let Some(rel_end) = body_tail.find(END_PREFIX) {
                let end_start = body_start.saturating_add(rel_end);
                let end_name_start = end_start.saturating_add(END_PREFIX.len());
                let end_tail = input.get(end_name_start..).unwrap_or("");
                let close_end = end_tail
                    .find("-----")
                    .map(|idx| end_name_start.saturating_add(idx).saturating_add(5))
                    .unwrap_or(bytes_len);
                result.push_str("[REDACTED_PRIVATE_KEY]");
                pos = close_end;
            } else {
                result.push_str("[REDACTED_PRIVATE_KEY]");
                break;
            }
        } else {
            result.push_str(BEGIN_PREFIX);
            pos = header_search_start;
        }
    }
    result
}

const URL_SCHEMES: [&str; 22] = [
    "https://",
    "http://",
    "socks5h://",
    "socks5://",
    "ftp://",
    "wss://",
    "ws://",
    "postgresql://",
    "postgres://",
    "mysql://",
    "mariadb://",
    "sqlite://",
    "redis://",
    "rediss://",
    "mongodb+srv://",
    "mongodb://",
    "amqps://",
    "amqp://",
    "ldap://",
    "ldaps://",
    "smtp://",
    "ssh://",
];

fn find_next_scheme(lower: &str, from: usize) -> Option<(usize, usize)> {
    let tail = lower.get(from..)?;
    URL_SCHEMES
        .iter()
        .filter_map(|scheme| {
            tail.find(scheme)
                .map(|rel| (from.saturating_add(rel), scheme.len()))
        })
        .min_by_key(|(idx, _)| *idx)
}

fn redact_url_userinfo(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut result = String::with_capacity(input.len());
    let mut pos = 0_usize;
    while let Some((scheme_idx, scheme_len)) = find_next_scheme(&lower, pos) {
        let head_end = scheme_idx.saturating_add(scheme_len);
        if let Some(head) = input.get(pos..head_end) {
            result.push_str(head);
        }
        let after_scheme = input.get(head_end..).unwrap_or("");
        let auth_end_rel = after_scheme
            .find(|c: char| c == '/' || c.is_whitespace() || c == '"' || c == '\'')
            .unwrap_or(after_scheme.len());
        let authority = after_scheme.get(..auth_end_rel).unwrap_or("");
        if let Some(at_pos) = authority.rfind('@') {
            result.push_str("[REDACTED]@");
            if let Some(host_part) = authority.get(at_pos.saturating_add(1)..) {
                result.push_str(host_part);
            }
        } else {
            result.push_str(authority);
        }
        pos = head_end.saturating_add(auth_end_rel);
    }
    if let Some(rest) = input.get(pos..) {
        result.push_str(rest);
    }
    result
}

fn is_token_boundary(prev: Option<char>) -> bool {
    match prev {
        None => true,
        Some(c) => !c.is_ascii_alphanumeric() && c != '_',
    }
}

fn redact_token_prefix(
    input: &str,
    prefix: &str,
    case_insensitive: bool,
    require_boundary: bool,
) -> String {
    let haystack_owned = if case_insensitive {
        Some(input.to_ascii_lowercase())
    } else {
        None
    };
    let haystack = haystack_owned.as_deref().unwrap_or(input);
    let needle_owned = if case_insensitive {
        Some(prefix.to_ascii_lowercase())
    } else {
        None
    };
    let needle = needle_owned.as_deref().unwrap_or(prefix);
    let mut result = String::with_capacity(input.len());
    let mut pos = 0_usize;
    while let Some(tail) = haystack.get(pos..) {
        let Some(rel_idx) = tail.find(needle) else {
            if let Some(rest) = input.get(pos..) {
                result.push_str(rest);
            }
            break;
        };
        let abs_idx = pos.saturating_add(rel_idx);
        let prev_char = input.get(..abs_idx).and_then(|s| s.chars().next_back());
        if require_boundary && !is_token_boundary(prev_char) {
            let next_pos = abs_idx.saturating_add(needle.len());
            if let Some(chunk) = input.get(pos..next_pos) {
                result.push_str(chunk);
            }
            pos = next_pos;
            continue;
        }
        if let Some(before) = input.get(pos..abs_idx) {
            result.push_str(before);
        }
        let matched_end = abs_idx.saturating_add(needle.len());
        if let Some(matched) = input.get(abs_idx..matched_end) {
            result.push_str(matched);
        }
        result.push_str("[REDACTED]");
        let after = input.get(matched_end..).unwrap_or("");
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
        pos = matched_end.saturating_add(tok_end);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use serde_json::json;
    use tokio::io::BufReader;

    use super::{
        initialize_params, parse_incoming_line, permission_cancelled_result,
        permission_selected_result, read_bounded_line, redact_json_value, redact_sensitive,
        session_cancel_params, session_fork_params, session_list_params, session_load_params,
        session_new_params, session_prompt_params, session_prompt_text_params,
        session_set_config_option_params, session_set_mode_params, session_set_model_params,
        AcpPromptImage, BoundedLine, IncomingMessage, JsonRpcNotification, JsonRpcRequest,
        JsonRpcResponse,
    };

    #[tokio::test]
    async fn read_bounded_line_handles_eof_line_and_too_long() -> std::io::Result<()> {
        let mut buf = Vec::new();
        let mut eof_reader = BufReader::new(Cursor::new(b""));
        assert_eq!(
            read_bounded_line(&mut eof_reader, &mut buf, 16).await?,
            BoundedLine::Eof
        );

        let mut reader = BufReader::new(Cursor::new(b"short\n0123456789abcdef\ntail"));
        assert_eq!(
            read_bounded_line(&mut reader, &mut buf, 16).await?,
            BoundedLine::Line
        );
        assert_eq!(buf, b"short\n");
        assert_eq!(
            read_bounded_line(&mut reader, &mut buf, 8).await?,
            BoundedLine::TooLong
        );
        assert_eq!(
            read_bounded_line(&mut reader, &mut buf, 8).await?,
            BoundedLine::Line
        );
        assert_eq!(buf, b"tail");
        Ok(())
    }

    #[test]
    fn parses_jsonrpc_frames_and_builds_params() {
        let req = JsonRpcRequest::new(1, "initialize", Some(initialize_params()));
        assert_eq!(req.jsonrpc, "2.0");
        let notif = JsonRpcNotification::new("notify", None);
        assert_eq!(notif.method, "notify");
        let ok = JsonRpcResponse::ok(json!(1), json!({ "ok": true }));
        assert!(ok.error.is_none());
        let err = JsonRpcResponse::err(json!(1), -32000, "boom");
        assert!(err.error.is_some());

        assert!(matches!(
            parse_incoming_line(r#"{"id":1,"result":{"ok":true}}"#),
            Ok(IncomingMessage::Response { id: 1, .. })
        ));
        assert!(matches!(
            parse_incoming_line(r#"{"id":"abc","method":"perm","params":{}}"#),
            Ok(IncomingMessage::ServerRequest { .. })
        ));
        assert!(matches!(
            parse_incoming_line(r#"{"method":"update","params":{}}"#),
            Ok(IncomingMessage::Notification { .. })
        ));
        assert!(parse_incoming_line(r#"{"id":true,"method":"bad"}"#).is_err());
        assert!(parse_incoming_line(r#"{"id":"not-num","result":{}}"#).is_err());
        assert!(parse_incoming_line(r#"{}"#).is_err());
        assert!(parse_incoming_line("not json").is_err());

        assert_eq!(
            session_new_params("/w").get("cwd").and_then(|v| v.as_str()),
            Some("/w")
        );
        assert_eq!(
            session_load_params("s", "/w")
                .get("sessionId")
                .and_then(|v| v.as_str()),
            Some("s")
        );
        assert_eq!(
            session_list_params("/w")
                .get("cwd")
                .and_then(|v| v.as_str()),
            Some("/w")
        );
        assert_eq!(
            session_prompt_text_params("s", "hi")
                .get("sessionId")
                .and_then(|v| v.as_str()),
            Some("s")
        );
        assert_eq!(
            session_cancel_params("s")
                .get("sessionId")
                .and_then(|v| v.as_str()),
            Some("s")
        );
        assert_eq!(
            session_fork_params("s", "/w")
                .get("sessionId")
                .and_then(|v| v.as_str()),
            Some("s")
        );
        assert_eq!(
            session_set_model_params("s", "m")
                .get("modelId")
                .and_then(|v| v.as_str()),
            Some("m")
        );
        assert_eq!(
            session_set_mode_params("s", "code")
                .get("modeId")
                .and_then(|v| v.as_str()),
            Some("code")
        );
        assert_eq!(
            session_set_config_option_params("s", "k", "v")
                .get("configId")
                .and_then(|v| v.as_str()),
            Some("k")
        );
        assert_eq!(
            permission_cancelled_result()
                .get("outcome")
                .and_then(|o| o.get("outcome"))
                .and_then(|v| v.as_str()),
            Some("cancelled")
        );
        assert_eq!(
            permission_selected_result("opt1")
                .get("outcome")
                .and_then(|o| o.get("optionId"))
                .and_then(|v| v.as_str()),
            Some("opt1")
        );
    }

    #[test]
    fn prompt_params_and_redaction_cover_edge_cases() {
        assert!(session_prompt_params("s", "", &[], false).is_err());
        let img = AcpPromptImage {
            mime_type: "image/png".to_owned(),
            data_base64: "AAAA".to_owned(),
            label: Some("shot".to_owned()),
            path_fallback: Some("/tmp/shot.png".to_owned()),
        };
        assert!(session_prompt_params("s", "look", std::slice::from_ref(&img), true).is_ok());
        assert!(session_prompt_params("s", "look", &[img], false).is_ok());
        let no_fallback = AcpPromptImage {
            mime_type: "image/png".to_owned(),
            data_base64: "AAAA".to_owned(),
            label: None,
            path_fallback: None,
        };
        assert!(session_prompt_params("s", "look", &[no_fallback], false).is_err());

        let pem =
            "before -----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY----- after";
        assert_eq!(redact_sensitive(pem), "before [REDACTED_PRIVATE_KEY] after");
        let open_pem = "-----BEGIN PRIVATE KEY-----\nabc";
        assert_eq!(redact_sensitive(open_pem), "[REDACTED_PRIVATE_KEY]");
        let non_key = "-----BEGIN CERTIFICATE-----\nabc";
        assert_eq!(redact_sensitive(non_key), non_key);
        assert_eq!(
            redact_sensitive("https://user:pass@example.com/path"),
            "https://[REDACTED]@example.com/path"
        );
        assert_eq!(
            redact_sensitive("Bearer abcdefghijklmnop"),
            "Bearer [REDACTED]"
        );
        assert_eq!(
            redact_sensitive("token=ghp_1234567890"),
            "token=ghp_[REDACTED]"
        );
        assert_eq!(redact_sensitive("myghp_1234567890"), "myghp_1234567890");

        let mut val = json!({
            "msg": "glpat-secret123",
            "arr": ["sk-abc123", 42, true, null]
        });
        redact_json_value(&mut val);
        assert_eq!(
            val.get("msg").and_then(|v| v.as_str()),
            Some("glpat-[REDACTED]")
        );
        assert_eq!(
            val.get("arr")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|v| v.as_str()),
            Some("sk-[REDACTED]")
        );
    }
}
