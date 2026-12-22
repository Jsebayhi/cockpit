//! Minimal HTTP/1.1 loopback CDP target control client.

use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const MAX_CDP_HTTP_BYTES: u64 = 1024 * 1024;

pub(super) async fn cdp_http_raw(port: u16, method: &str, path: &str) -> Result<Vec<u8>, String> {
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

pub(super) async fn cdp_http_json(port: u16, method: &str, path: &str) -> Result<Value, String> {
    let body = cdp_http_raw(port, method, path).await?;
    serde_json::from_slice(&body).map_err(|e| format!("invalid CDP JSON: {e}"))
}

pub(super) fn decode_chunked_bytes(mut rest: &[u8]) -> Vec<u8> {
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

pub(super) async fn cdp_target_exists(port: u16, ws_url: &str) -> bool {
    let Ok(Value::Array(list)) = cdp_http_json(port, "GET", "/json/list").await else {
        return false;
    };
    list.iter().any(|item| {
        item.get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .is_some_and(|u| u == ws_url)
    })
}

pub(super) async fn cdp_create_target(port: u16) -> Result<(String, String), String> {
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
