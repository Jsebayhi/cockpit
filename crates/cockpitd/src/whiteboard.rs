//! Per-session versioned Whiteboard cache (`$XDG_CACHE_HOME/cockpit/whiteboards/`).
//!
//! Stores immutable `(vNNNN.png, vNNNN.sketch.json)` snapshots indexed by an atomically
//! swapped `manifest.json`, with strict `IHDR` anti-decompression-bomb checks, JSON caps,
//! `0o700`/`0o600` permissions, and bounded per-board + global LRU eviction.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use cockpit_core::{ImagePasteMode, SessionId, WorkspaceId};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const MAX_PNG_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_PNG_DIM: u32 = 4096;
pub const MAX_PNG_PIXELS: u64 = 16_777_216;
pub const MAX_JSON_BYTES: usize = 1024 * 1024;
pub const MAX_JSON_ELEMENTS: usize = 5_000;
pub const MAX_JSON_DEPTH: usize = 16;
pub const MAX_VERSIONS_PER_BOARD: usize = 25;
pub const MAX_GLOBAL_CACHE_BYTES: u64 = 250 * 1024 * 1024;

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

#[derive(Debug, Error)]
pub enum WhiteboardError {
    #[error("{0}")]
    InvalidInput(String),
    #[error("version conflict: expected {expected}, current {current}")]
    VersionConflict { expected: u64, current: u64 },
    #[error("whiteboard version {0} not found")]
    NotFound(u64),
    #[error("whiteboard I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("whiteboard JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BoardVersionEntry {
    pub version: u64,
    pub created_at_secs: u64,
    pub png_bytes: usize,
    #[serde(default)]
    pub doc_bytes: usize,
    pub width: u32,
    pub height: u32,
    pub etag: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardManifest {
    pub workspace_id: WorkspaceId,
    pub session_id: SessionId,
    pub latest_version: u64,
    pub versions: Vec<BoardVersionEntry>,
}

#[derive(Debug, Clone)]
pub struct CommittedVersion {
    pub entry: BoardVersionEntry,
    pub png_path: PathBuf,
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn set_dir_perms_0700(path: &Path) -> Result<(), std::io::Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn write_file_atomic_0600(target: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let parent = target.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "target has no parent")
    })?;
    fs::create_dir_all(parent)?;
    set_dir_perms_0700(parent)?;

    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp_path = parent.join(format!(
        ".{file_name}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> Result<(), std::io::Error> {
        let mut f = opts.open(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

/// Decodes a standard RFC4648 base64 string (rejecting non-base64 bytes and oversized inputs).
pub fn decode_base64(input: &str) -> Result<Vec<u8>, WhiteboardError> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() || !clean.len().is_multiple_of(4) {
        return Err(WhiteboardError::InvalidInput(
            "invalid base64 length".to_owned(),
        ));
    }
    // Reject inputs that would decode above MAX_PNG_BYTES.
    let max_encoded = ((MAX_PNG_BYTES / 3).saturating_add(1)).saturating_mul(4);
    if clean.len() > max_encoded {
        return Err(WhiteboardError::InvalidInput(
            "PNG payload exceeds 4 MiB limit".to_owned(),
        ));
    }
    let decode_char = |b: u8| -> Result<u8, WhiteboardError> {
        match b {
            b'A'..=b'Z' => Ok(b.saturating_sub(b'A')),
            b'a'..=b'z' => Ok(b.saturating_sub(b'a').saturating_add(26)),
            b'0'..=b'9' => Ok(b.saturating_sub(b'0').saturating_add(52)),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(WhiteboardError::InvalidInput(
                "invalid base64 character".to_owned(),
            )),
        }
    };
    let mut out = Vec::with_capacity((clean.len() / 4).saturating_mul(3));
    for (idx, chunk) in clean.chunks_exact(4).enumerate() {
        let is_last = idx.saturating_add(1) == clean.len() / 4;
        let b0 = *chunk
            .first()
            .ok_or_else(|| WhiteboardError::InvalidInput("bad chunk".to_owned()))?;
        let b1 = *chunk
            .get(1)
            .ok_or_else(|| WhiteboardError::InvalidInput("bad chunk".to_owned()))?;
        let b2 = *chunk
            .get(2)
            .ok_or_else(|| WhiteboardError::InvalidInput("bad chunk".to_owned()))?;
        let b3 = *chunk
            .get(3)
            .ok_or_else(|| WhiteboardError::InvalidInput("bad chunk".to_owned()))?;

        let v0 = decode_char(b0)?;
        let v1 = decode_char(b1)?;
        match (b2, b3) {
            (b'=', b'=') if is_last => {
                out.push((v0 << 2) | (v1 >> 4));
            }
            (c2, b'=') if is_last => {
                let v2 = decode_char(c2)?;
                out.push((v0 << 2) | (v1 >> 4));
                out.push((v1 << 4) | (v2 >> 2));
            }
            (b'=', _) | (_, b'=') => {
                return Err(WhiteboardError::InvalidInput(
                    "invalid base64 padding".to_owned(),
                ));
            }
            (c2, c3) => {
                let v2 = decode_char(c2)?;
                let v3 = decode_char(c3)?;
                out.push((v0 << 2) | (v1 >> 4));
                out.push((v1 << 4) | (v2 >> 2));
                out.push((v2 << 6) | v3);
            }
        }
    }
    Ok(out)
}

/// Validates PNG magic, byte limit, and `IHDR` dimensions (anti-decompression-bomb).
pub fn validate_png(bytes: &[u8]) -> Result<(u32, u32), WhiteboardError> {
    if bytes.len() > MAX_PNG_BYTES {
        return Err(WhiteboardError::InvalidInput(
            "PNG payload exceeds 4 MiB limit".to_owned(),
        ));
    }
    let Some(header_slice) = bytes.get(..24) else {
        return Err(WhiteboardError::InvalidInput(
            "PNG payload too short".to_owned(),
        ));
    };
    if header_slice.get(..8) != Some(&PNG_MAGIC[..]) {
        return Err(WhiteboardError::InvalidInput(
            "Invalid PNG magic header".to_owned(),
        ));
    }
    if header_slice.get(12..16) != Some(b"IHDR") {
        return Err(WhiteboardError::InvalidInput(
            "Missing PNG IHDR chunk".to_owned(),
        ));
    }
    let w_bytes: [u8; 4] = header_slice
        .get(16..20)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| WhiteboardError::InvalidInput("Missing PNG width".to_owned()))?;
    let h_bytes: [u8; 4] = header_slice
        .get(20..24)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| WhiteboardError::InvalidInput("Missing PNG height".to_owned()))?;
    let width = u32::from_be_bytes(w_bytes);
    let height = u32::from_be_bytes(h_bytes);
    if width == 0 || height == 0 || width > MAX_PNG_DIM || height > MAX_PNG_DIM {
        return Err(WhiteboardError::InvalidInput(format!(
            "PNG dimensions {width}x{height} out of bounds (max {MAX_PNG_DIM}x{MAX_PNG_DIM})"
        )));
    }
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels > MAX_PNG_PIXELS {
        return Err(WhiteboardError::InvalidInput(
            "PNG pixel count exceeds 16M limit".to_owned(),
        ));
    }
    Ok((width, height))
}

const JPEG_MAGIC: [u8; 3] = [0xFF, 0xD8, 0xFF];
const RIFF_MAGIC: [u8; 4] = [b'R', b'I', b'F', b'F'];
const WEBP_MAGIC: [u8; 4] = [b'W', b'E', b'B', b'P'];

pub fn validate_image_bytes(
    mime_type: &str,
    bytes: &[u8],
) -> Result<&'static str, WhiteboardError> {
    if bytes.len() > MAX_PNG_BYTES {
        return Err(WhiteboardError::InvalidInput(
            "Image payload exceeds 4 MiB limit".to_owned(),
        ));
    }
    match mime_type {
        "image/png" => {
            validate_png(bytes)?;
            Ok("png")
        }
        "image/jpeg" => {
            if bytes.len() < 3 || bytes.get(..3) != Some(&JPEG_MAGIC[..]) {
                return Err(WhiteboardError::InvalidInput(
                    "Invalid JPEG magic header".to_owned(),
                ));
            }
            Ok("jpg")
        }
        "image/webp" => {
            if bytes.len() < 12
                || bytes.get(..4) != Some(&RIFF_MAGIC[..])
                || bytes.get(8..12) != Some(&WEBP_MAGIC[..])
            {
                return Err(WhiteboardError::InvalidInput(
                    "Invalid WebP magic header".to_owned(),
                ));
            }
            Ok("webp")
        }
        _ => Err(WhiteboardError::InvalidInput(format!(
            "Unsupported image mime type: {mime_type}"
        ))),
    }
}

pub fn save_acp_attachment(
    cache_root: &Path,
    ws_id: WorkspaceId,
    session_id: SessionId,
    ext: &str,
    bytes: &[u8],
) -> Result<PathBuf, WhiteboardError> {
    let dir = board_dir(cache_root, ws_id, session_id).join("attachments");
    fs::create_dir_all(&dir)?;
    set_dir_perms_0700(&dir)?;
    let safe_ext = match ext {
        "png" | "jpg" | "webp" => ext,
        _ => {
            return Err(WhiteboardError::InvalidInput(
                "Unsupported attachment extension".to_owned(),
            ));
        }
    };
    let path = dir.join(format!("{}.{safe_ext}", uuid::Uuid::new_v4().simple()));
    write_file_atomic_0600(&path, bytes)?;
    Ok(path)
}

/// Validates vector scene JSON size, root type, element count, and nesting depth.
pub fn validate_doc(doc: &serde_json::Value) -> Result<Vec<u8>, WhiteboardError> {
    let Some(obj) = doc.as_object() else {
        return Err(WhiteboardError::InvalidInput(
            "Whiteboard document must be a JSON object".to_owned(),
        ));
    };
    if let Some(elements) = obj.get("elements") {
        let Some(arr) = elements.as_array() else {
            return Err(WhiteboardError::InvalidInput(
                "elements must be a JSON array".to_owned(),
            ));
        };
        if arr.len() > MAX_JSON_ELEMENTS {
            return Err(WhiteboardError::InvalidInput(format!(
                "elements exceeds max count ({MAX_JSON_ELEMENTS})"
            )));
        }
    }
    let mut stack: Vec<(&serde_json::Value, usize)> = vec![(doc, 1)];
    while let Some((val, depth)) = stack.pop() {
        if depth > MAX_JSON_DEPTH {
            return Err(WhiteboardError::InvalidInput(format!(
                "JSON nesting depth exceeds {MAX_JSON_DEPTH}"
            )));
        }
        match val {
            serde_json::Value::Array(items) => {
                for item in items {
                    stack.push((item, depth.saturating_add(1)));
                }
            }
            serde_json::Value::Object(map) => {
                for v in map.values() {
                    stack.push((v, depth.saturating_add(1)));
                }
            }
            _ => {}
        }
    }
    let serialized = serde_json::to_vec(doc)?;
    if serialized.len() > MAX_JSON_BYTES {
        return Err(WhiteboardError::InvalidInput(
            "Whiteboard JSON exceeds 1 MiB limit".to_owned(),
        ));
    }
    Ok(serialized)
}

#[must_use]
pub fn board_dir(cache_root: &Path, ws_id: WorkspaceId, session_id: SessionId) -> PathBuf {
    cache_root
        .join(ws_id.0.to_string())
        .join(session_id.0.to_string())
}

fn png_filename(version: u64) -> String {
    format!("v{version:04}.png")
}

fn doc_filename(version: u64) -> String {
    format!("v{version:04}.sketch.json")
}

#[must_use]
pub fn load_manifest(
    cache_root: &Path,
    ws_id: WorkspaceId,
    session_id: SessionId,
) -> BoardManifest {
    let dir = board_dir(cache_root, ws_id, session_id);
    let manifest_path = dir.join("manifest.json");
    if let Ok(raw) = fs::read(&manifest_path) {
        if let Ok(manifest) = serde_json::from_slice::<BoardManifest>(&raw) {
            return manifest;
        }
    }
    BoardManifest {
        workspace_id: ws_id,
        session_id,
        latest_version: 0,
        versions: Vec::new(),
    }
}

/// Atomically commits a new `(vNNNN.png, vNNNN.sketch.json)` snapshot and enforces caps.
pub fn commit_version(
    cache_root: &Path,
    ws_id: WorkspaceId,
    session_id: SessionId,
    doc: &serde_json::Value,
    png_bytes: &[u8],
    expected_version: Option<u64>,
) -> Result<CommittedVersion, WhiteboardError> {
    let (width, height) = validate_png(png_bytes)?;
    let doc_bytes = validate_doc(doc)?;

    fs::create_dir_all(cache_root)?;
    set_dir_perms_0700(cache_root)?;
    let ws_dir = cache_root.join(ws_id.0.to_string());
    fs::create_dir_all(&ws_dir)?;
    set_dir_perms_0700(&ws_dir)?;
    let dir = ws_dir.join(session_id.0.to_string());
    fs::create_dir_all(&dir)?;
    set_dir_perms_0700(&dir)?;

    let mut manifest = load_manifest(cache_root, ws_id, session_id);
    if let Some(exp) = expected_version {
        if exp != manifest.latest_version {
            return Err(WhiteboardError::VersionConflict {
                expected: exp,
                current: manifest.latest_version,
            });
        }
    }

    let next_version = manifest.latest_version.saturating_add(1);
    let png_path = dir.join(png_filename(next_version));
    let doc_path = dir.join(doc_filename(next_version));

    write_file_atomic_0600(&png_path, png_bytes)?;
    if let Err(err) = write_file_atomic_0600(&doc_path, &doc_bytes) {
        let _ = fs::remove_file(&png_path);
        return Err(err.into());
    }

    let etag = blake3::hash(png_bytes).to_hex().to_string();
    let entry = BoardVersionEntry {
        version: next_version,
        created_at_secs: current_unix_secs(),
        png_bytes: png_bytes.len(),
        doc_bytes: doc_bytes.len(),
        width,
        height,
        etag,
    };

    manifest.latest_version = next_version;
    manifest.versions.push(entry.clone());

    let mut evicted_versions = Vec::new();
    while manifest.versions.len() > MAX_VERSIONS_PER_BOARD {
        evicted_versions.push(manifest.versions.remove(0).version);
    }

    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    if let Err(err) = write_file_atomic_0600(&dir.join("manifest.json"), &manifest_bytes) {
        let _ = fs::remove_file(&png_path);
        let _ = fs::remove_file(&doc_path);
        return Err(err.into());
    }

    for v in evicted_versions {
        let _ = fs::remove_file(dir.join(png_filename(v)));
        let _ = fs::remove_file(dir.join(doc_filename(v)));
    }

    enforce_global_byte_cap(cache_root, (ws_id, session_id, next_version));

    Ok(CommittedVersion { entry, png_path })
}

fn enforce_global_byte_cap(cache_root: &Path, protected: (WorkspaceId, SessionId, u64)) {
    #[derive(Clone)]
    struct DiskVersion {
        ws_id: WorkspaceId,
        session_id: SessionId,
        version: u64,
        created_at_secs: u64,
        bytes: u64,
    }

    let Ok(ws_entries) = fs::read_dir(cache_root) else {
        return;
    };
    let mut all_versions = Vec::new();
    let mut total_bytes: u64 = 0;

    for ws_entry in ws_entries.filter_map(Result::ok) {
        let ws_path = ws_entry.path();
        let Some(ws_uuid) = ws_entry
            .file_name()
            .to_str()
            .and_then(|s| uuid::Uuid::parse_str(s).ok())
        else {
            continue;
        };
        let ws_id = WorkspaceId(ws_uuid);
        let Ok(sess_entries) = fs::read_dir(&ws_path) else {
            continue;
        };
        for sess_entry in sess_entries.filter_map(Result::ok) {
            let Some(sess_uuid) = sess_entry
                .file_name()
                .to_str()
                .and_then(|s| uuid::Uuid::parse_str(s).ok())
            else {
                continue;
            };
            let session_id = SessionId(sess_uuid);
            let manifest = load_manifest(cache_root, ws_id, session_id);
            for v in manifest.versions {
                let bytes = u64::try_from(v.png_bytes.saturating_add(v.doc_bytes)).unwrap_or(0);
                total_bytes = total_bytes.saturating_add(bytes);
                all_versions.push(DiskVersion {
                    ws_id,
                    session_id,
                    version: v.version,
                    created_at_secs: v.created_at_secs,
                    bytes,
                });
            }
        }
    }

    if total_bytes <= MAX_GLOBAL_CACHE_BYTES {
        return;
    }

    all_versions.sort_by_key(|v| (v.created_at_secs, v.version));
    for candidate in all_versions {
        if total_bytes <= MAX_GLOBAL_CACHE_BYTES {
            break;
        }
        if (candidate.ws_id, candidate.session_id, candidate.version) == protected {
            continue;
        }
        let dir = board_dir(cache_root, candidate.ws_id, candidate.session_id);
        let mut manifest = load_manifest(cache_root, candidate.ws_id, candidate.session_id);
        let before = manifest.versions.len();
        manifest.versions.retain(|v| v.version != candidate.version);
        if manifest.versions.len() < before {
            let _ = fs::remove_file(dir.join(png_filename(candidate.version)));
            let _ = fs::remove_file(dir.join(doc_filename(candidate.version)));
            if let Ok(bytes) = serde_json::to_vec_pretty(&manifest) {
                let _ = write_file_atomic_0600(&dir.join("manifest.json"), &bytes);
            }
            total_bytes = total_bytes.saturating_sub(candidate.bytes);
        }
    }
}

pub fn version_png_path(
    cache_root: &Path,
    ws_id: WorkspaceId,
    session_id: SessionId,
    version: u64,
) -> Result<(PathBuf, BoardVersionEntry), WhiteboardError> {
    let manifest = load_manifest(cache_root, ws_id, session_id);
    let Some(entry) = manifest.versions.into_iter().find(|v| v.version == version) else {
        return Err(WhiteboardError::NotFound(version));
    };
    let path = board_dir(cache_root, ws_id, session_id).join(png_filename(version));
    if !path.is_file() {
        return Err(WhiteboardError::NotFound(version));
    }
    Ok((path, entry))
}

pub fn read_version_png(
    cache_root: &Path,
    ws_id: WorkspaceId,
    session_id: SessionId,
    version: u64,
) -> Result<(Vec<u8>, String), WhiteboardError> {
    let (path, entry) = version_png_path(cache_root, ws_id, session_id, version)?;
    let bytes = fs::read(&path)?;
    Ok((bytes, entry.etag))
}

pub fn read_version_doc(
    cache_root: &Path,
    ws_id: WorkspaceId,
    session_id: SessionId,
    version: u64,
) -> Result<serde_json::Value, WhiteboardError> {
    let manifest = load_manifest(cache_root, ws_id, session_id);
    if !manifest.versions.iter().any(|v| v.version == version) {
        return Err(WhiteboardError::NotFound(version));
    }
    let path = board_dir(cache_root, ws_id, session_id).join(doc_filename(version));
    let raw = fs::read(&path)?;
    let doc = serde_json::from_slice(&raw)?;
    Ok(doc)
}

/// Formats an immutable cached PNG path for safe PTY bracketed-paste injection.
/// Rejects control characters and appends a trailing space (never `\r` or `\n`).
pub fn format_paste_payload(
    abs_path: &Path,
    mode: ImagePasteMode,
) -> Result<String, WhiteboardError> {
    if mode == ImagePasteMode::Disabled {
        return Err(WhiteboardError::InvalidInput(
            "Image paste is disabled for this session".to_owned(),
        ));
    }
    let raw = abs_path
        .to_str()
        .ok_or_else(|| WhiteboardError::InvalidInput("Non-UTF8 cache path".to_owned()))?;
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return Err(WhiteboardError::InvalidInput(
            "Cache path contains forbidden control characters".to_owned(),
        ));
    }
    let is_plain_safe = raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-'));
    let quoted = if is_plain_safe {
        raw.to_owned()
    } else {
        format!("'{}'", raw.replace('\'', "'\"'\"'"))
    };
    let payload = match mode {
        ImagePasteMode::AtPath => format!("@{quoted} "),
        ImagePasteMode::Auto | ImagePasteMode::BracketedPath => format!("{quoted} "),
        ImagePasteMode::Disabled => unreachable!(),
    };
    Ok(payload)
}

pub fn delete_session_board(cache_root: &Path, ws_id: WorkspaceId, session_id: SessionId) {
    let dir = board_dir(cache_root, ws_id, session_id);
    if dir.exists() {
        let _ = fs::remove_dir_all(&dir);
    }
}

pub fn delete_workspace_boards(cache_root: &Path, ws_id: WorkspaceId) {
    let ws_dir = cache_root.join(ws_id.0.to_string());
    if ws_dir.exists() {
        let _ = fs::remove_dir_all(&ws_dir);
    }
}

/// Sweeps `.tmp` files and orphaned workspace/session whiteboard directories on startup.
pub fn sweep_orphans(
    cache_root: &Path,
    active_ws_ids: &HashSet<WorkspaceId>,
    active_session_ids: &HashSet<SessionId>,
) {
    let Ok(ws_entries) = fs::read_dir(cache_root) else {
        return;
    };
    for ws_entry in ws_entries.filter_map(Result::ok) {
        let ws_path = ws_entry.path();
        let Some(ws_uuid) = ws_entry
            .file_name()
            .to_str()
            .and_then(|s| uuid::Uuid::parse_str(s).ok())
        else {
            continue;
        };
        let ws_id = WorkspaceId(ws_uuid);
        if !active_ws_ids.contains(&ws_id) {
            let _ = fs::remove_dir_all(&ws_path);
            continue;
        }
        let Ok(sess_entries) = fs::read_dir(&ws_path) else {
            continue;
        };
        for sess_entry in sess_entries.filter_map(Result::ok) {
            let sess_path = sess_entry.path();
            let Some(sess_uuid) = sess_entry
                .file_name()
                .to_str()
                .and_then(|s| uuid::Uuid::parse_str(s).ok())
            else {
                continue;
            };
            let sess_id = SessionId(sess_uuid);
            if !active_session_ids.contains(&sess_id) {
                let _ = fs::remove_dir_all(&sess_path);
                continue;
            }
            if let Ok(files) = fs::read_dir(&sess_path) {
                for f in files.filter_map(Result::ok) {
                    if f.file_name().to_str().is_some_and(|n| n.ends_with(".tmp")) {
                        let _ = fs::remove_file(f.path());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_png(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(32);
        out.extend_from_slice(&PNG_MAGIC);
        out.extend_from_slice(&13_u32.to_be_bytes());
        out.extend_from_slice(b"IHDR");
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        out
    }

    #[test]
    fn rejects_ihdr_decompression_bomb_and_excessive_json() {
        let bomb = sample_png(65535, 65535);
        assert!(validate_png(&bomb).is_err());
        let ok_png = sample_png(800, 600);
        assert_eq!(validate_png(&ok_png).ok(), Some((800, 600)));

        let mut deep = serde_json::json!({"elements": []});
        for _ in 0..20 {
            deep = serde_json::json!({"nested": deep});
        }
        assert!(validate_doc(&deep).is_err());

        let too_many = serde_json::json!({
            "elements": vec![1_u32; MAX_JSON_ELEMENTS + 1]
        });
        assert!(validate_doc(&too_many).is_err());
    }

    #[test]
    fn commit_enforces_conflicts_version_cap_permissions_and_gc(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root =
            std::env::temp_dir().join(format!("cockpit-wb-test-{}", uuid::Uuid::new_v4().simple()));
        let ws = WorkspaceId::new();
        let sess = SessionId::new();
        let png = sample_png(120, 80);
        let doc = serde_json::json!({"version": 1, "paper": "dark", "elements": []});

        let c1 = commit_version(&root, ws, sess, &doc, &png, Some(0))?;
        assert_eq!(c1.entry.version, 1);

        let conflict = commit_version(&root, ws, sess, &doc, &png, Some(0));
        assert!(matches!(
            conflict,
            Err(WhiteboardError::VersionConflict {
                expected: 0,
                current: 1
            })
        ));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(board_dir(&root, ws, sess))?
                .permissions()
                .mode()
                & 0o777;
            let file_mode = fs::metadata(&c1.png_path)?.permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        for expected in 1..=(MAX_VERSIONS_PER_BOARD as u64 + 4) {
            let _ = commit_version(&root, ws, sess, &doc, &png, Some(expected))?;
        }
        let manifest = load_manifest(&root, ws, sess);
        assert_eq!(manifest.versions.len(), MAX_VERSIONS_PER_BOARD);
        assert_eq!(manifest.latest_version, MAX_VERSIONS_PER_BOARD as u64 + 5);
        assert!(read_version_png(&root, ws, sess, 1).is_err());

        let mut active_ws = HashSet::new();
        active_ws.insert(ws);
        let active_sess = HashSet::new();
        sweep_orphans(&root, &active_ws, &active_sess);
        assert!(!board_dir(&root, ws, sess).exists());

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn format_paste_payload_sanitizes_and_quotes() -> Result<(), Box<dyn std::error::Error>> {
        let clean = Path::new("/home/u/.cache/cockpit/whiteboards/a/b/v0001.png");
        assert_eq!(
            format_paste_payload(clean, ImagePasteMode::BracketedPath)?,
            "/home/u/.cache/cockpit/whiteboards/a/b/v0001.png "
        );
        assert_eq!(
            format_paste_payload(clean, ImagePasteMode::AtPath)?,
            "@/home/u/.cache/cockpit/whiteboards/a/b/v0001.png "
        );

        let tricky = Path::new("/home/my user/it's;rm -rf/v0001.png");
        assert_eq!(
            format_paste_payload(tricky, ImagePasteMode::BracketedPath)?,
            "'/home/my user/it'\"'\"'s;rm -rf/v0001.png' "
        );

        let injected = Path::new("/tmp/bad\nrm.png");
        assert!(format_paste_payload(injected, ImagePasteMode::BracketedPath).is_err());
        assert!(format_paste_payload(clean, ImagePasteMode::Disabled).is_err());
        let c1_injected = Path::new("/tmp/bad\u{0085}rm.png");
        assert!(format_paste_payload(c1_injected, ImagePasteMode::BracketedPath).is_err());
        Ok(())
    }

    #[test]
    fn base64_png_doc_and_delete_helpers_cover_error_and_happy_paths(
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(decode_base64("YQ==")?, b"a");
        assert_eq!(decode_base64("YWI=")?, b"ab");
        assert_eq!(decode_base64("YWJj")?, b"abc");
        assert!(decode_base64("").is_err());
        assert!(decode_base64("abc").is_err());
        assert!(decode_base64("ab=d").is_err());
        assert!(decode_base64("ab!d").is_err());

        assert!(validate_png(b"short").is_err());
        assert!(validate_png(&[0_u8; 32]).is_err());
        let mut bad_ihdr = sample_png(10, 10);
        if let Some(slice) = bad_ihdr.get_mut(12..16) {
            slice.copy_from_slice(b"NOPE");
        }
        assert!(validate_png(&bad_ihdr).is_err());
        assert!(validate_png(&sample_png(0, 10)).is_err());

        assert!(validate_doc(&serde_json::json!([1, 2, 3])).is_err());
        assert!(validate_doc(&serde_json::json!({"elements": "nope"})).is_err());

        let root = std::env::temp_dir().join(format!(
            "cockpit-wb-extra-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let ws = WorkspaceId::new();
        let sess = SessionId::new();
        let png = sample_png(64, 64);
        let doc =
            serde_json::json!({"version": 1, "paper": "light", "elements": [{"type": "box"}]});
        let c1 = commit_version(&root, ws, sess, &doc, &png, None)?;
        assert_eq!(read_version_doc(&root, ws, sess, c1.entry.version)?, doc);
        assert_eq!(read_version_png(&root, ws, sess, c1.entry.version)?.0, png);
        assert!(read_version_doc(&root, ws, sess, 99).is_err());
        assert!(read_version_png(&root, ws, sess, 99).is_err());

        delete_session_board(&root, ws, sess);
        assert!(!board_dir(&root, ws, sess).exists());

        let _ = commit_version(&root, ws, sess, &doc, &png, None)?;
        delete_workspace_boards(&root, ws);
        assert!(!root.join(ws.0.to_string()).exists());

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }
}
