//! Decoupled persisted store for archived sessions (`archives.json`).

use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use cockpit_core::{ArchivedSession, ProfileId, SessionId, WorkspaceId};

const MAX_ARCHIVES: usize = 500;

/// Persisted archive repository stored separately from `state.json`.
#[derive(Debug)]
pub struct ArchiveStore {
    path: PathBuf,
    entries: Vec<ArchivedSession>,
}

impl ArchiveStore {
    /// Loads `archives.json` from `path` (backing up corrupt files rather than silently wiping).
    #[must_use]
    pub fn load(path: PathBuf) -> Self {
        let entries = match fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<Vec<ArchivedSession>>(&raw) {
                Ok(parsed) => parsed,
                Err(err) => {
                    tracing::error!(path = %path.display(), error = %err, "corrupt archives.json; backing up");
                    let ts = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    let backup = path.with_extension(format!("json.corrupt.{ts}"));
                    let _ = fs::rename(&path, backup);
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        };
        Self { path, entries }
    }

    #[must_use]
    pub fn count(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn all_ids(&self) -> Vec<SessionId> {
        self.entries.iter().map(|e| e.session.id).collect()
    }

    #[must_use]
    pub fn get(&self, id: SessionId) -> Option<&ArchivedSession> {
        self.entries.iter().find(|e| e.session.id == id)
    }

    pub fn add(&mut self, entry: ArchivedSession) -> io::Result<Vec<ArchivedSession>> {
        let mut staged = self.entries.clone();
        staged.retain(|e| e.session.id != entry.session.id);
        staged.insert(0, entry);
        staged.sort_by(|a, b| b.archived_at.cmp(&a.archived_at));
        let evicted = if staged.len() > MAX_ARCHIVES {
            staged.split_off(MAX_ARCHIVES)
        } else {
            Vec::new()
        };
        crate::push::save_json_private(&self.path, &staged)?;
        self.entries = staged;
        Ok(evicted)
    }

    /// Removes an archived session by ID and persists atomically before committing in-memory state.
    pub fn remove(&mut self, id: SessionId) -> io::Result<Option<ArchivedSession>> {
        let Some(pos) = self.entries.iter().position(|e| e.session.id == id) else {
            return Ok(None);
        };
        let mut staged = self.entries.clone();
        let removed = staged.remove(pos);
        crate::push::save_json_private(&self.path, &staged)?;
        self.entries = staged;
        Ok(Some(removed))
    }

    pub fn set_env(
        &mut self,
        id: SessionId,
        env: std::collections::HashMap<String, String>,
    ) -> io::Result<bool> {
        let mut staged = self.entries.clone();
        let Some(entry) = staged.iter_mut().find(|e| e.session.id == id) else {
            return Ok(false);
        };
        entry.session.env = env;
        crate::push::save_json_private(&self.path, &staged)?;
        self.entries = staged;
        Ok(true)
    }

    pub fn update_runtime_settings(
        &mut self,
        id: SessionId,
        settings: cockpit_core::SessionRuntimeSettings,
    ) -> io::Result<bool> {
        let mut staged = self.entries.clone();
        let Some(entry) = staged.iter_mut().find(|e| e.session.id == id) else {
            return Ok(false);
        };
        entry.session.supports_image_paste = settings.supports_image_paste;
        entry.session.image_paste_mode = settings.image_paste_mode;
        entry.session.agent.resume_argv = settings.resume_argv;
        entry.session.agent.detect_fd_globs = settings.detect_fd_globs;
        entry.session.agent.needs_input_title_cues = settings.needs_input_title_cues;
        entry.session.agent.working_title_cues = settings.working_title_cues;
        entry.session.agent.ready_title_cues = settings.ready_title_cues;
        entry.session.agent.bell_action = settings.bell_action;
        entry.session.agent.detect_pane_activity = settings.detect_pane_activity;
        entry.session.agent.detect_idle_silence = settings.detect_idle_silence;
        entry.session.agent.exit_policy = settings.exit_policy;
        entry.session.notify_on = cockpit_core::dedup_attention_states(settings.notify_on);
        crate::push::save_json_private(&self.path, &staged)?;
        self.entries = staged;
        Ok(true)
    }

    pub fn update_allowed_spawn_profiles(
        &mut self,
        id: SessionId,
        allowed: Vec<ProfileId>,
    ) -> io::Result<bool> {
        let mut staged = self.entries.clone();
        let Some(entry) = staged.iter_mut().find(|e| e.session.id == id) else {
            return Ok(false);
        };
        let mut deduped = Vec::with_capacity(allowed.len());
        for pid in allowed {
            if !deduped.contains(&pid) {
                deduped.push(pid);
            }
        }
        entry.session.allowed_spawn_profiles = deduped;
        crate::push::save_json_private(&self.path, &staged)?;
        self.entries = staged;
        Ok(true)
    }

    pub fn update_auto_approve_tools(
        &mut self,
        id: SessionId,
        tools: Vec<String>,
    ) -> io::Result<bool> {
        let mut staged = self.entries.clone();
        let Some(entry) = staged.iter_mut().find(|e| e.session.id == id) else {
            return Ok(false);
        };
        entry.session.auto_approve_tools = cockpit_core::normalize_auto_approve_tools(tools);
        crate::push::save_json_private(&self.path, &staged)?;
        self.entries = staged;
        Ok(true)
    }

    pub fn update_permission_role_ids(
        &mut self,
        id: SessionId,
        role_ids: Vec<cockpit_core::RoleId>,
    ) -> io::Result<bool> {
        let mut staged = self.entries.clone();
        let Some(entry) = staged.iter_mut().find(|e| e.session.id == id) else {
            return Ok(false);
        };
        entry.session.permission_role_ids = cockpit_core::dedup_role_ids(role_ids);
        crate::push::save_json_private(&self.path, &staged)?;
        self.entries = staged;
        Ok(true)
    }

    pub fn update_resume_id(
        &mut self,
        id: SessionId,
        resume_id: Option<String>,
    ) -> io::Result<bool> {
        let mut staged = self.entries.clone();
        let Some(entry) = staged.iter_mut().find(|e| e.session.id == id) else {
            return Ok(false);
        };
        entry.session.resume_id = resume_id.and_then(|s| {
            let t = s.trim().to_owned();
            if t.is_empty() {
                None
            } else {
                Some(t)
            }
        });
        crate::push::save_json_private(&self.path, &staged)?;
        self.entries = staged;
        Ok(true)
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
                kind: cockpit_core::SessionKind::Tmux,
                acp: None,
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
                allowed_spawn_profiles: Vec::new(),
                auto_approve_tools: Vec::new(),
                permission_role_ids: Vec::new(),
                profile_id: None,
                parent_session_id: None,
                spawn_depth: 0,
                spawn_state: None,
                cap_handle: None,
                spawn_ttl_secs: None,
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
        assert!(store.get(a2_id).is_some());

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

    #[test]
    fn archive_store_set_env_updates_persists_and_handles_missing() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("cockpit-arc-env-{}", Uuid::new_v4()));
        let path = dir.join("archives.json");
        let ws = WorkspaceId::new();

        let mut store = ArchiveStore::load(path.clone());
        let entry = sample_archive("env-agent", ws, "cockpit", 300);
        let entry_id = entry.session.id;
        store.add(entry)?;

        let mut env = HashMap::new();
        env.insert("FOO".to_owned(), "bar".to_owned());
        assert!(store.set_env(entry_id, env.clone())?);
        assert!(!store.set_env(SessionId::new(), HashMap::new())?);

        let reloaded = ArchiveStore::load(path);
        assert_eq!(reloaded.get(entry_id).map(|e| &e.session.env), Some(&env));
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn archive_store_update_runtime_settings_persists_and_handles_missing() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("cockpit-arc-cfg-{}", Uuid::new_v4()));
        let path = dir.join("archives.json");
        let ws = WorkspaceId::new();

        let mut store = ArchiveStore::load(path.clone());
        let entry = sample_archive("cfg-agent", ws, "cockpit", 400);
        let entry_id = entry.session.id;
        store.add(entry)?;

        let settings = cockpit_core::SessionRuntimeSettings {
            supports_image_paste: false,
            image_paste_mode: ImagePasteMode::BracketedPath,
            resume_argv: vec!["agy".to_owned(), "--resume".to_owned()],
            detect_fd_globs: vec!["*.log".to_owned()],
            needs_input_title_cues: vec!["input".to_owned()],
            working_title_cues: vec!["work".to_owned()],
            ready_title_cues: vec!["done".to_owned()],
            bell_action: Some(cockpit_core::AttentionState::NeedsInput),
            detect_pane_activity: false,
            detect_idle_silence: true,
            exit_policy: cockpit_core::ExitCodePolicy::default(),
            notify_on: vec![
                cockpit_core::AttentionState::NeedsInput,
                cockpit_core::AttentionState::NeedsInput,
            ],
        };
        assert!(store.update_runtime_settings(entry_id, settings.clone())?);
        assert!(!store.update_runtime_settings(SessionId::new(), settings)?);

        let reloaded = ArchiveStore::load(path);
        let saved = reloaded
            .get(entry_id)
            .ok_or_else(|| io::Error::other("archived entry exists"))?;
        assert!(!saved.session.supports_image_paste);
        assert_eq!(
            saved.session.image_paste_mode,
            ImagePasteMode::BracketedPath
        );
        assert_eq!(
            saved.session.agent.resume_argv,
            vec!["agy".to_owned(), "--resume".to_owned()]
        );
        assert_eq!(
            saved.session.agent.bell_action,
            Some(cockpit_core::AttentionState::NeedsInput)
        );
        assert_eq!(
            saved.session.notify_on,
            vec![cockpit_core::AttentionState::NeedsInput]
        );
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
