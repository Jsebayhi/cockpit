use std::collections::{HashSet, VecDeque};
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use cockpit_core::SessionId;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::protocol::redact_json_value;

pub const MAX_TRANSCRIPT_BYTES: u64 = 10 * 1024 * 1024;
const MAX_COALESCED_TEXT_BYTES: usize = 32 * 1024;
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
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "transcript directory must not be a symlink",
            ));
        }
    } else {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    fs::set_permissions(dir, Permissions::from_mode(0o700))?;
    Ok(())
}

pub struct TranscriptStore {
    path: PathBuf,
    bytes_written: u64,
    last_seq: u64,
    pending: Option<TranscriptEntry>,
    capped: bool,
    deleted: bool,
}

impl TranscriptStore {
    pub fn open(dir: &Path, session_id: SessionId) -> io::Result<Self> {
        ensure_transcript_dir(dir)?;
        let path = transcript_path(dir, session_id);
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "transcript file must not be a symlink",
                ));
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        file.set_permissions(Permissions::from_mode(0o600))?;
        let bytes_written = file.metadata().map(|m| m.len()).unwrap_or(0);
        let last_seq = read_last_seq(&path);
        Ok(Self {
            path,
            bytes_written,
            last_seq,
            pending: None,
            capped: bytes_written >= MAX_TRANSCRIPT_BYTES,
            deleted: false,
        })
    }

    pub fn mark_deleted(&mut self) {
        self.deleted = true;
        self.pending = None;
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
        if self.capped || self.deleted {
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
        if self.deleted {
            self.pending = None;
            return Ok(());
        }
        if let Some(mut entry) = self.pending.take() {
            redact_json_value(&mut entry.payload);
            self.write_raw(&entry)?;
        }
        Ok(())
    }

    fn write_raw(&mut self, entry: &TranscriptEntry) -> io::Result<()> {
        if self.capped || self.deleted {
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
        if let Ok(meta) = fs::symlink_metadata(&self.path) {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "refusing to write symlinked transcript",
                ));
            }
        }
        let mut file = OpenOptions::new()
            .create(false)
            .append(true)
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
    let Some(delta) = extract_chunk_text(&next.payload) else {
        return false;
    };
    if let Some(Value::String(ref mut existing)) = prev
        .payload
        .get_mut("content")
        .and_then(|c| c.get_mut("text"))
    {
        if existing.len().saturating_add(delta.len()) > MAX_COALESCED_TEXT_BYTES {
            return false;
        }
        existing.push_str(delta);
        return true;
    }
    if let Some(Value::String(ref mut existing)) = prev.payload.get_mut("text") {
        if existing.len().saturating_add(delta.len()) > MAX_COALESCED_TEXT_BYTES {
            return false;
        }
        existing.push_str(delta);
        return true;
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
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    let Ok(file) = File::open(path) else {
        return 0;
    };
    let mut content = String::new();
    if file
        .take(MAX_TRANSCRIPT_BYTES.saturating_add(1))
        .read_to_string(&mut content)
        .is_err()
    {
        return 0;
    }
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
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(TranscriptPage {
                entries: Vec::new(),
                has_more: false,
                next_before_seq: None,
            });
        }
        Err(err) => return Err(err),
    };
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "transcript file must not be a symlink",
        ));
    }
    let capped_limit = limit.clamp(1, 200);
    let file = File::open(&path)?;
    let mut content = String::new();
    file.take(MAX_TRANSCRIPT_BYTES.saturating_add(1))
        .read_to_string(&mut content)?;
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

pub fn read_transcript_tail(
    dir: &Path,
    session_id: SessionId,
    max_events: usize,
) -> io::Result<Vec<TranscriptEntry>> {
    if max_events == 0 {
        return Ok(Vec::new());
    }
    let path = transcript_path(dir, session_id);
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(err) => return Err(err),
    };
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "transcript file must not be a symlink",
        ));
    }
    let file = File::open(&path)?;
    let mut reader = BufReader::new(file.take(MAX_TRANSCRIPT_BYTES.saturating_add(1)));
    let mut buf = VecDeque::with_capacity(max_events.min(512));
    let mut raw_line = Vec::new();
    loop {
        raw_line.clear();
        let bytes_read = reader.read_until(b'\n', &mut raw_line)?;
        if bytes_read == 0 {
            break;
        }
        if let Ok(entry) = serde_json::from_slice::<TranscriptEntry>(&raw_line) {
            if buf.len() == max_events {
                buf.pop_front();
            }
            buf.push_back(entry);
        }
    }
    Ok(buf.into_iter().collect())
}

pub fn delete_transcript(dir: &Path, session_id: SessionId) -> io::Result<()> {
    let path = transcript_path(dir, session_id);
    match fs::symlink_metadata(&path) {
        Ok(_) => fs::remove_file(path)?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    Ok(())
}

pub fn copy_transcript_with_fork_marker(
    dir: &Path,
    source_session_id: SessionId,
    target_session_id: SessionId,
    source_label: &str,
) -> io::Result<u64> {
    ensure_transcript_dir(dir)?;
    let source_path = transcript_path(dir, source_session_id);
    let target_path = transcript_path(dir, target_session_id);
    if let Ok(meta) = fs::symlink_metadata(&target_path) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "target transcript file must not be a symlink",
            ));
        }
    }

    let clean_label: String = source_label
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect();
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    let mut marker_payload = json!({
        "text": format!("Forked from {clean_label}"),
        "forked_from_session_id": source_session_id.0.to_string(),
        "forked_from_name": clean_label,
    });
    redact_json_value(&mut marker_payload);
    let max_marker_line = serde_json::to_string(&TranscriptEntry {
        seq: u64::MAX,
        ts_ms,
        kind: "system_note".to_owned(),
        payload: marker_payload.clone(),
    })?;
    let marker_max_bytes =
        u64::try_from(max_marker_line.len().saturating_add(1)).unwrap_or(u64::MAX);
    let copy_budget = MAX_TRANSCRIPT_BYTES.saturating_sub(marker_max_bytes);

    let tmp_path = dir.join(format!(
        ".fork-{}-{}.tmp",
        target_session_id.0,
        uuid::Uuid::new_v4()
    ));
    let mut tmp_file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp_path)?;

    let write_res = (|| -> io::Result<u64> {
        tmp_file.set_permissions(Permissions::from_mode(0o600))?;
        let mut last_seq = 0_u64;
        let mut written_bytes = 0_u64;
        match fs::symlink_metadata(&source_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "source transcript file must not be a symlink",
                    ));
                }
                let src_file = File::open(&source_path)?;
                let mut reader =
                    BufReader::new(src_file.take(MAX_TRANSCRIPT_BYTES.saturating_add(1)));
                let mut raw_line = Vec::new();
                loop {
                    raw_line.clear();
                    let bytes_read = reader.read_until(b'\n', &mut raw_line)?;
                    if bytes_read == 0 {
                        break;
                    }
                    let line_str = String::from_utf8_lossy(&raw_line);
                    let trimmed = line_str.trim_end_matches(['\r', '\n']);
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(mut entry) = serde_json::from_str::<TranscriptEntry>(trimmed) {
                        if entry.seq > last_seq {
                            last_seq = entry.seq;
                        }
                        redact_json_value(&mut entry.payload);
                        if let Ok(encoded) = serde_json::to_string(&entry) {
                            let entry_bytes =
                                u64::try_from(encoded.len().saturating_add(1)).unwrap_or(u64::MAX);
                            if written_bytes.saturating_add(entry_bytes) > copy_budget {
                                break;
                            }
                            writeln!(tmp_file, "{encoded}")?;
                            written_bytes = written_bytes.saturating_add(entry_bytes);
                        }
                    }
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }

        let marker_seq = last_seq.saturating_add(1);
        let marker = TranscriptEntry {
            seq: marker_seq,
            ts_ms,
            kind: "system_note".to_owned(),
            payload: marker_payload,
        };
        let marker_line = serde_json::to_string(&marker)?;
        writeln!(tmp_file, "{marker_line}")?;
        tmp_file.flush()?;
        Ok(marker_seq)
    })();

    drop(tmp_file);
    match write_res {
        Ok(marker_seq) => {
            if let Err(err) = fs::rename(&tmp_path, &target_path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
            Ok(marker_seq)
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            Err(err)
        }
    }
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
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        if ft.is_symlink() {
            if fs::remove_file(&path).is_ok() {
                removed = removed.saturating_add(1);
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> io::Result<Self> {
            let dir = std::env::temp_dir().join(format!(
                "cockpit_transcript_tail_{}_{}",
                label,
                uuid::Uuid::new_v4()
            ));
            fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_entry(seq: u64, text: &str) -> TranscriptEntry {
        TranscriptEntry {
            seq,
            ts_ms: seq.saturating_mul(10),
            kind: "user_message".to_owned(),
            payload: json!({ "content": { "type": "text", "text": text } }),
        }
    }

    #[test]
    fn read_transcript_tail_handles_missing_and_zero_limit() -> io::Result<()> {
        let dir = TestDir::new("missing")?;
        let sid = SessionId(uuid::Uuid::new_v4());
        assert!(read_transcript_tail(&dir.0, sid, 10)?.is_empty());
        assert!(read_transcript_tail(&dir.0, sid, 0)?.is_empty());
        Ok(())
    }

    #[test]
    fn read_transcript_tail_returns_trailing_entries_and_skips_malformed_lines(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("trailing")?;
        let sid = SessionId(uuid::Uuid::new_v4());
        let path = transcript_path(&dir.0, sid);
        let mut bytes = Vec::new();
        for seq in 1..=5 {
            bytes.extend_from_slice(
                serde_json::to_string(&make_entry(seq, &format!("msg-{seq}")))?.as_bytes(),
            );
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(b"{not valid json\n");
        bytes.extend_from_slice(&[0xff, 0xfe, b'\n']);
        bytes.extend_from_slice(serde_json::to_string(&make_entry(6, "msg-6"))?.as_bytes());
        bytes.push(b'\n');
        fs::write(&path, bytes)?;

        let all = read_transcript_tail(&dir.0, sid, 10)?;
        assert_eq!(
            all.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5, 6]
        );

        let tail = read_transcript_tail(&dir.0, sid, 3)?;
        assert_eq!(
            tail.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![4, 5, 6]
        );

        assert!(read_transcript_tail(&dir.0, sid, 0)?.is_empty());
        Ok(())
    }

    #[test]
    fn store_coalesces_chunks_paginates_forks_and_sweeps() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = TestDir::new("full")?;
        let sid = SessionId(uuid::Uuid::new_v4());
        let fork_sid = SessionId(uuid::Uuid::new_v4());
        let orphan_sid = SessionId(uuid::Uuid::new_v4());

        let mut store = TranscriptStore::open(&dir.0, sid)?;
        assert_eq!(store.last_seq(), 0);
        assert!(store.path().ends_with(format!("{}.jsonl", sid.0)));

        store.append(TranscriptEntry {
            seq: 1,
            ts_ms: 10,
            kind: "agent_message_chunk".to_owned(),
            payload: json!({ "content": { "text": "hello " } }),
        })?;
        store.append(TranscriptEntry {
            seq: 2,
            ts_ms: 20,
            kind: "agent_message_chunk".to_owned(),
            payload: json!({ "content": { "text": "world" } }),
        })?;
        store.append(TranscriptEntry {
            seq: 3,
            ts_ms: 30,
            kind: "agent_thought_chunk".to_owned(),
            payload: json!({ "text": "think " }),
        })?;
        store.append(TranscriptEntry {
            seq: 4,
            ts_ms: 40,
            kind: "agent_thought_chunk".to_owned(),
            payload: json!({ "text": "deep" }),
        })?;
        store.append(make_entry(5, "Bearer secret-token-123"))?;
        store.flush()?;
        assert_eq!(store.last_seq(), 5);

        let page1 = read_transcript_page(&dir.0, sid, None, 2)?;
        assert!(page1.has_more);
        assert_eq!(page1.entries.len(), 2);
        let page2 = read_transcript_page(&dir.0, sid, page1.next_before_seq, 10)?;
        assert!(!page2.has_more);
        assert_eq!(page2.entries.len(), 1);
        assert_eq!(
            page2
                .entries
                .first()
                .and_then(|e| e.payload.get("content"))
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str),
            Some("hello world")
        );

        let missing_page = read_transcript_page(&dir.0, orphan_sid, None, 10)?;
        assert!(missing_page.entries.is_empty());
        assert!(!missing_page.has_more);

        let marker_seq = copy_transcript_with_fork_marker(&dir.0, sid, fork_sid, "src\nname")?;
        assert_eq!(marker_seq, 6);
        let fork_tail = read_transcript_tail(&dir.0, fork_sid, 2)?;
        assert_eq!(
            fork_tail.last().map(|e| e.kind.as_str()),
            Some("system_note")
        );

        let mut orphan_store = TranscriptStore::open(&dir.0, orphan_sid)?;
        orphan_store.append(make_entry(1, "orphan"))?;
        orphan_store.mark_deleted();
        orphan_store.append(make_entry(2, "ignored"))?;
        orphan_store.flush()?;

        let mut keep = HashSet::new();
        keep.insert(sid);
        keep.insert(fork_sid);
        let removed = sweep_orphan_transcripts(&dir.0, &keep)?;
        assert_eq!(removed, 1);

        delete_transcript(&dir.0, fork_sid)?;
        delete_transcript(&dir.0, fork_sid)?;
        assert!(!transcript_path(&dir.0, fork_sid).exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_transcript_paths() -> io::Result<()> {
        let dir = TestDir::new("symlink")?;
        let sid = SessionId(uuid::Uuid::new_v4());
        let target = dir.0.join("real.jsonl");
        fs::write(&target, b"")?;
        let link_dir = dir.0.join("link_dir");
        std::os::unix::fs::symlink(&dir.0, &link_dir)?;
        assert!(ensure_transcript_dir(&link_dir).is_err());

        let path = transcript_path(&dir.0, sid);
        std::os::unix::fs::symlink(&target, &path)?;
        assert!(TranscriptStore::open(&dir.0, sid).is_err());
        assert!(read_transcript_page(&dir.0, sid, None, 10).is_err());
        assert!(read_transcript_tail(&dir.0, sid, 10).is_err());
        Ok(())
    }
}
