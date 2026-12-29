use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use cockpit_core::SessionId;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::protocol::redact_json_value;

pub const MAX_TRANSCRIPT_BYTES: u64 = 10 * 1024 * 1024;
const COALESCABLE_KINDS: [&str; 2] = ["agent_message_chunk", "agent_thought_chunk"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptEntry {
    pub seq: u64,
    pub ts_ms: u64,
    pub kind: String,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptPage {
    pub entries: Vec<TranscriptEntry>,
    pub has_more: bool,
    pub next_before_seq: Option<u64>,
}

#[must_use]
pub fn transcript_path(dir: &Path, session_id: SessionId) -> PathBuf {
    dir.join(format!("{}.jsonl", session_id.0))
}

pub fn ensure_transcript_dir(dir: &Path) -> io::Result<()> {
    if !dir.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    Ok(())
}

pub struct TranscriptStore {
    path: PathBuf,
    bytes_written: u64,
    last_seq: u64,
    pending: Option<TranscriptEntry>,
    capped: bool,
}

impl TranscriptStore {
    pub fn open(dir: &Path, session_id: SessionId) -> io::Result<Self> {
        ensure_transcript_dir(dir)?;
        let path = transcript_path(dir, session_id);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        let bytes_written = file.metadata().map(|m| m.len()).unwrap_or(0);
        let last_seq = read_last_seq(&path);
        Ok(Self {
            path,
            bytes_written,
            last_seq,
            pending: None,
            capped: bytes_written >= MAX_TRANSCRIPT_BYTES,
        })
    }

    #[must_use]
    pub const fn last_seq(&self) -> u64 {
        self.last_seq
    }

    #[must_use]
    pub const fn path(&self) -> &PathBuf {
        &self.path
    }

    pub fn append(&mut self, mut entry: TranscriptEntry) -> io::Result<()> {
        if self.capped {
            return Ok(());
        }
        redact_json_value(&mut entry.payload);
        if entry.seq > self.last_seq {
            self.last_seq = entry.seq;
        }
        if is_coalescable(&entry.kind) {
            if let Some(ref mut prev) = self.pending {
                if prev.kind == entry.kind && try_merge_text_delta(prev, &entry) {
                    prev.seq = entry.seq;
                    prev.ts_ms = entry.ts_ms;
                    return Ok(());
                }
            }
            self.flush()?;
            self.pending = Some(entry);
            return Ok(());
        }
        self.flush()?;
        self.write_raw(&entry)
    }

    pub fn flush(&mut self) -> io::Result<()> {
        if let Some(entry) = self.pending.take() {
            self.write_raw(&entry)?;
        }
        Ok(())
    }

    fn write_raw(&mut self, entry: &TranscriptEntry) -> io::Result<()> {
        if self.capped {
            return Ok(());
        }
        let mut line = serde_json::to_string(entry)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        line.push('\n');
        let line_len = line.len() as u64;
        if self.bytes_written.saturating_add(line_len) > MAX_TRANSCRIPT_BYTES {
            self.capped = true;
            return Ok(());
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)?;
        file.write_all(line.as_bytes())?;
        self.bytes_written = self.bytes_written.saturating_add(line_len);
        Ok(())
    }
}

impl Drop for TranscriptStore {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

fn is_coalescable(kind: &str) -> bool {
    COALESCABLE_KINDS.contains(&kind)
}

fn try_merge_text_delta(prev: &mut TranscriptEntry, next: &TranscriptEntry) -> bool {
    let next_text = extract_chunk_text(&next.payload);
    let Some(delta) = next_text else {
        return false;
    };
    if let Some(content) = prev.payload.get_mut("content") {
        if let Some(text_field) = content.get_mut("text").as_deref().and_then(Value::as_str) {
            let mut merged = text_field.to_owned();
            merged.push_str(delta);
            if let Some(obj) = content.as_object_mut() {
                obj.insert("text".to_owned(), Value::String(merged));
                return true;
            }
        }
    }
    if let Some(text_field) = prev.payload.get("text").and_then(Value::as_str) {
        let mut merged = text_field.to_owned();
        merged.push_str(delta);
        if let Some(obj) = prev.payload.as_object_mut() {
            obj.insert("text".to_owned(), Value::String(merged));
            return true;
        }
    }
    false
}

fn extract_chunk_text(payload: &Value) -> Option<&str> {
    payload
        .get("content")
        .and_then(|c| c.get("text"))
        .and_then(Value::as_str)
        .or_else(|| payload.get("text").and_then(Value::as_str))
}

fn read_last_seq(path: &Path) -> u64 {
    let Ok(content) = fs::read_to_string(path) else {
        return 0;
    };
    content
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<TranscriptEntry>(line).ok())
        .map(|entry| entry.seq)
        .unwrap_or(0)
}

pub fn read_transcript_page(
    dir: &Path,
    session_id: SessionId,
    before_seq: Option<u64>,
    limit: usize,
) -> io::Result<TranscriptPage> {
    let path = transcript_path(dir, session_id);
    if !path.exists() {
        return Ok(TranscriptPage {
            entries: Vec::new(),
            has_more: false,
            next_before_seq: None,
        });
    }
    let capped_limit = limit.clamp(1, 200);
    let content = fs::read_to_string(&path)?;
    let mut matching: Vec<TranscriptEntry> = content
        .lines()
        .filter_map(|line| serde_json::from_str::<TranscriptEntry>(line).ok())
        .filter(|entry| match before_seq {
            Some(bound) => entry.seq < bound,
            None => true,
        })
        .collect();
    let total = matching.len();
    let has_more = total > capped_limit;
    let start = total.saturating_sub(capped_limit);
    let entries = matching.split_off(start);
    let next_before_seq = if has_more {
        entries.first().map(|e| e.seq)
    } else {
        None
    };
    Ok(TranscriptPage {
        entries,
        has_more,
        next_before_seq,
    })
}

pub fn delete_transcript(dir: &Path, session_id: SessionId) -> io::Result<()> {
    let path = transcript_path(dir, session_id);
    if path.exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub fn sweep_orphan_transcripts(dir: &Path, keep_ids: &HashSet<SessionId>) -> io::Result<usize> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut removed = 0_usize;
    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let keep = uuid::Uuid::parse_str(stem)
            .map(|id| keep_ids.contains(&SessionId(id)))
            .unwrap_or(false);
        if !keep && fs::remove_file(&path).is_ok() {
            removed = removed.saturating_add(1);
        }
    }
    Ok(removed)
}
