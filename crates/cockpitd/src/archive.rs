//! Decoupled persisted store for archived sessions (`archives.json`).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cockpit_core::{ArchivedSession, SessionId, WorkspaceId};

/// Persisted archive repository stored separately from `state.json`.
#[derive(Debug)]
pub struct ArchiveStore {
    path: PathBuf,
    entries: Vec<ArchivedSession>,
}

impl ArchiveStore {
    /// Loads `archives.json` from `path` (or initializes an empty store if missing/corrupt).
    #[must_use]
    pub fn load(path: PathBuf) -> Self {
        let entries = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<ArchivedSession>>(&raw).ok())
            .unwrap_or_default();
        Self { path, entries }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn count(&self) -> usize {
        self.entries.len()
    }

    /// Inserts or replaces an archived session (ordered newest-first) and persists atomically.
    pub fn add(&mut self, entry: ArchivedSession) -> io::Result<()> {
        self.entries.retain(|e| e.session.id != entry.session.id);
        self.entries.insert(0, entry);
        self.entries
            .sort_by(|a, b| b.archived_at.cmp(&a.archived_at));
        self.save()
    }

    /// Removes an archived session by ID and persists atomically if found.
    pub fn remove(&mut self, id: SessionId) -> io::Result<Option<ArchivedSession>> {
        let Some(pos) = self.entries.iter().position(|e| e.session.id == id) else {
            return Ok(None);
        };
        let removed = self.entries.remove(pos);
        self.save()?;
        Ok(Some(removed))
    }

    /// Searches archived sessions using case-insensitive multi-token matching and pagination.
    #[must_use]
    pub fn search(
        &self,
        query: Option<&str>,
        workspace_id: Option<WorkspaceId>,
        limit: usize,
        offset: usize,
    ) -> (Vec<ArchivedSession>, usize) {
        let tokens: Vec<String> = query
            .unwrap_or("")
            .split_whitespace()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();

        let filtered: Vec<&ArchivedSession> = self
            .entries
            .iter()
            .filter(|entry| workspace_id.is_none_or(|ws| entry.session.workspace_id == ws))
            .filter(|entry| matches_tokens(entry, &tokens))
            .collect();

        let total = filtered.len();
        let page = filtered
            .into_iter()
            .skip(offset)
            .take(limit)
            .cloned()
            .collect();
        (page, total)
    }

    fn save(&self) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(&self.entries)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = self.path.with_extension("json.tmp");
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            file.write_all(&json)?;
            file.sync_all()?;
        }
        #[cfg(not(unix))]
        {
            fs::write(&tmp, &json)?;
        }
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

fn matches_tokens(entry: &ArchivedSession, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let haystack = format!(
        "{} {} {} {} {} {} {}",
        entry.session.name,
        entry.session.label.as_deref().unwrap_or(""),
        entry.session.command,
        entry.session.working_dir.as_deref().unwrap_or(""),
        entry.workspace_name,
        entry.navigation_context_name.as_deref().unwrap_or(""),
        entry.session.resume_id.as_deref().unwrap_or(""),
    )
    .to_ascii_lowercase();
    tokens.iter().all(|tok| haystack.contains(tok))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use cockpit_core::{
        default_notify_on, AgentBehavior, ArchivedFrom, ImagePasteMode, NavigationContextId,
        RecoverableSession,
    };
    use uuid::Uuid;

    use super::*;

    fn sample_archive(
        name: &str,
        ws_id: WorkspaceId,
        ws_name: &str,
        archived_at: u64,
    ) -> ArchivedSession {
        ArchivedSession {
            session: RecoverableSession {
                id: SessionId::new(),
                workspace_id: ws_id,
                navigation_context_id: NavigationContextId::new(),
                name: name.to_owned(),
                label: Some("auth".to_owned()),
                command: "agy".to_owned(),
                argv: vec!["agy".to_owned()],
                mouse_mode: true,
                supports_image_paste: true,
                image_paste_mode: ImagePasteMode::BracketedPath,
                agent: AgentBehavior::agy(),
                working_dir: Some("/tmp/repo".to_owned()),
                env: HashMap::new(),
                resume_id: Some("sess-123".to_owned()),
                notify_on: default_notify_on(),
            },
            workspace_name: ws_name.to_owned(),
            navigation_context_name: Some("Ctx".to_owned()),
            archived_at,
            archived_from: ArchivedFrom::Live,
        }
    }

    #[test]
    fn archive_store_persists_searches_filters_and_removes() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("cockpit-arc-{}", Uuid::new_v4()));
        let path = dir.join("archives.json");
        let ws1 = WorkspaceId::new();
        let ws2 = WorkspaceId::new();

        let mut store = ArchiveStore::load(path.clone());
        let a1 = sample_archive("alpha-agent", ws1, "cockpit", 100);
        let a2 = sample_archive("beta-agent", ws2, "infra", 200);
        let a2_id = a2.session.id;
        store.add(a1)?;
        store.add(a2)?;
        assert_eq!(store.count(), 2);

        let reloaded = ArchiveStore::load(path);
        assert_eq!(reloaded.count(), 2);
        let (all, total) = reloaded.search(None, None, 10, 0);
        assert_eq!(total, 2);
        assert_eq!(all.first().map(|e| e.archived_at), Some(200));

        let (q_res, q_total) = reloaded.search(Some("infra beta"), None, 10, 0);
        assert_eq!(q_total, 1);
        assert_eq!(q_res.first().map(|e| e.session.id), Some(a2_id));

        let (ws_res, ws_total) = reloaded.search(None, Some(ws1), 10, 0);
        assert_eq!(ws_total, 1);
        assert_eq!(
            ws_res.first().map(|e| e.session.name.as_str()),
            Some("alpha-agent")
        );

        let removed = store.remove(a2_id)?;
        assert!(removed.is_some());
        assert_eq!(store.count(), 1);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
