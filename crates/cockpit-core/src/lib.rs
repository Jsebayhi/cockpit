//! Pure algebraic domain model for Cockpit.
//!
//! Architectural Invariant: This crate MUST remain 100% zero-I/O.
//! Never import network, filesystem, or OS process/PTY crates here.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

/// Unique identifier for a registered workspace folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WorkspaceId(pub Uuid);

/// Unique identifier for an Execution Session (compute plane).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(pub Uuid);

/// Unique identifier for a Navigation Context (UI layout plane).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NavigationContextId(pub Uuid);

/// Validated identifier for an isolated Browsing Context (`^[a-z0-9][a-z0-9-]{0,31}$`).
/// Rejects `.`, `/`, `..`, `@`, and uppercase characters to prevent path traversal
/// when mapping to `$XDG_STATE_HOME/cockpit/browsing-contexts/<id>/`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BrowsingContextId(String);

impl BrowsingContextId {
    pub fn new(raw: impl Into<String>) -> Result<Self, DomainError> {
        let s = raw.into();
        let bytes = s.as_bytes();
        let valid_len = bytes.len() <= 32;
        let valid_first = bytes
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        let valid_chars = bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
        if valid_len && valid_first && valid_chars {
            Ok(Self(s))
        } else {
            Err(DomainError::InvalidBrowsingContextId(s))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for BrowsingContextId {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<BrowsingContextId> for String {
    fn from(id: BrowsingContextId) -> Self {
        id.0
    }
}

/// Validated `http://` or `https://` URL for a `TabKind::Web` tab.
/// Rejects `file://`, `chrome://`, `devtools://`, `javascript:`, `data:`,
/// control chars, whitespace, and embedded credentials (`user:pass@host`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WebTabUrl(String);

impl WebTabUrl {
    pub fn new(raw: impl Into<String>) -> Result<Self, DomainError> {
        let trimmed = raw.into().trim().to_owned();
        if trimmed.len() > 2048 || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(DomainError::InvalidWebTabUrl(trimmed));
        }
        let rest = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"))
            .ok_or_else(|| DomainError::InvalidWebTabUrl(trimmed.clone()))?;
        let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or("");
        if authority.is_empty() || authority.contains('@') {
            return Err(DomainError::InvalidWebTabUrl(trimmed));
        }
        Ok(Self(trimmed))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for WebTabUrl {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<WebTabUrl> for String {
    fn from(url: WebTabUrl) -> Self {
        url.0
    }
}

#[derive(Deserialize)]
struct RawBrowsingContext {
    id: BrowsingContextId,
    name: String,
    #[serde(default)]
    color: Option<String>,
}

/// Persisted metadata for an isolated host Browsing Context (cookie/login profile).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawBrowsingContext")]
pub struct BrowsingContext {
    pub id: BrowsingContextId,
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
}

impl TryFrom<RawBrowsingContext> for BrowsingContext {
    type Error = DomainError;

    fn try_from(raw: RawBrowsingContext) -> Result<Self, Self::Error> {
        Self::new(raw.id, raw.name, raw.color)
    }
}

impl BrowsingContext {
    pub fn new(
        id: BrowsingContextId,
        name: impl Into<String>,
        color: Option<String>,
    ) -> Result<Self, DomainError> {
        let trimmed: String = name.into().trim().chars().take(64).collect();
        if trimmed.is_empty() {
            return Err(DomainError::EmptyBrowsingContextName);
        }
        let clean_color = color.map(|c| c.trim().to_owned()).filter(|c| {
            c.len() == 7 && c.starts_with('#') && c.bytes().skip(1).all(|b| b.is_ascii_hexdigit())
        });
        Ok(Self {
            id,
            name: trimmed,
            color: clean_color,
        })
    }
}

/// Unique identifier for a connected client (desktop, tablet, or mobile).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ClientId(pub Uuid);

/// Unique identifier for an open tab inside a Navigation Context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TabId(pub Uuid);

/// Unique identifier for a reusable Session Profile preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProfileId(pub Uuid);

impl ProfileId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for ProfileId {
    fn default() -> Self {
        Self::new()
    }
}

fn default_profile_icon() -> String {
    "⚡".to_owned()
}

const fn default_true() -> bool {
    true
}

/// Reusable session launch preset (command, args, optional default dir, env vars, mouse mode).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionProfile {
    pub id: ProfileId,
    pub name: String,
    #[serde(default = "default_profile_icon")]
    pub icon: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub default_dir: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default = "default_true")]
    pub mouse_mode: bool,
}

impl WorkspaceId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for WorkspaceId {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// Deterministic tmux session name safe for private-socket targeting.
    #[must_use]
    pub fn tmux_name(self) -> String {
        format!("cockpit-{}", self.0.simple())
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl NavigationContextId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for NavigationContextId {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for ClientId {
    fn default() -> Self {
        Self::new()
    }
}

impl TabId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for TabId {
    fn default() -> Self {
        Self::new()
    }
}

/// Domain errors returned by pure state transitions and validated deserialization.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DomainError {
    #[error("viewport geometry must have non-zero columns and rows (got {cols}x{rows})")]
    InvalidGeometry { cols: u16, rows: u16 },

    #[error("client {client:?} does not hold the active viewport lease")]
    ViewportLeaseDenied { client: ClientId },

    #[error("tab {tab:?} was not found in navigation context")]
    TabNotFound { tab: TabId },

    #[error("tab {tab:?} already exists in navigation context")]
    DuplicateTabId { tab: TabId },

    #[error("active tab {tab:?} does not match any open tab in navigation context")]
    DanglingActiveTab { tab: TabId },

    #[error("session {session:?} was not found in registry")]
    SessionNotFound { session: SessionId },

    #[error("session {session:?} already exists in registry")]
    DuplicateSessionId { session: SessionId },

    #[error("active session {session:?} does not exist in registry")]
    DanglingActiveSession { session: SessionId },

    #[error("workspace name must not be empty")]
    EmptyWorkspaceName,

    #[error("workspace root path '{0}' must be non-empty and absolute")]
    InvalidWorkspacePath(String),

    #[error("workspace {workspace:?} was not found")]
    WorkspaceNotFound { workspace: WorkspaceId },

    #[error("workspace {workspace:?} already exists")]
    DuplicateWorkspaceId { workspace: WorkspaceId },

    #[error("session name must not be empty")]
    EmptySessionName,

    #[error("navigation context name must not be empty")]
    EmptyNavigationContextName,

    #[error("navigation context {context:?} was not found")]
    NavigationContextNotFound { context: NavigationContextId },

    #[error("navigation context {context:?} already exists")]
    DuplicateNavigationContextId { context: NavigationContextId },

    #[error("cannot delete the last navigation context in workspace {workspace:?}")]
    CannotDeleteLastNavigationContext { workspace: WorkspaceId },

    #[error("navigation context {context:?} is attached to {sessions} active session(s)")]
    NavigationContextInUse {
        context: NavigationContextId,
        sessions: usize,
    },

    #[error("navigation context {context:?} does not belong to session {session:?}'s workspace")]
    CrossWorkspaceContextLink {
        session: SessionId,
        context: NavigationContextId,
    },

    #[error("cannot delete the last remaining browsing context")]
    CannotDeleteLastBrowsingContext,

    #[error("invalid plugin id '{0}' (must match ^[a-z0-9][a-z0-9-]{{0,31}}$)")]
    InvalidPluginId(String),

    #[error("invalid browsing context id '{0}' (must match ^[a-z0-9][a-z0-9-]{{0,31}}$)")]
    InvalidBrowsingContextId(String),

    #[error(
        "invalid web tab url '{0}' (must be a valid http:// or https:// URL without credentials)"
    )]
    InvalidWebTabUrl(String),

    #[error("browsing context name must not be empty")]
    EmptyBrowsingContextName,

    #[error("browsing context '{context:?}' already exists")]
    DuplicateBrowsingContextId { context: BrowsingContextId },

    #[error("browsing context '{context:?}' was not found")]
    BrowsingContextNotFound { context: BrowsingContextId },

    #[error("unsupported state schema version {0}")]
    UnsupportedSchemaVersion(u32),
}

#[derive(Deserialize)]
struct RawWorkspace {
    id: WorkspaceId,
    name: String,
    root_path: String,
    #[serde(default)]
    extra_roots: Vec<String>,
    #[serde(default)]
    default_browsing_context_id: Option<BrowsingContextId>,
}

/// Registered workspace containing one or more root folders and agent sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawWorkspace")]
pub struct Workspace {
    id: WorkspaceId,
    name: String,
    root_path: String,
    #[serde(default)]
    extra_roots: Vec<String>,
    #[serde(default)]
    default_browsing_context_id: Option<BrowsingContextId>,
}

impl TryFrom<RawWorkspace> for Workspace {
    type Error = DomainError;

    fn try_from(raw: RawWorkspace) -> Result<Self, Self::Error> {
        let mut ws = Self::with_id(raw.id, raw.name, raw.root_path)?;
        for extra in raw.extra_roots {
            ws.add_root(extra)?;
        }
        ws.default_browsing_context_id = raw.default_browsing_context_id;
        Ok(ws)
    }
}

fn normalize_workspace_path(raw: &str) -> Result<String, DomainError> {
    let trimmed = raw.trim().trim_end_matches('/');
    let normalized = if trimmed.is_empty() && raw.trim().starts_with('/') {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    };
    if normalized.is_empty() || !normalized.starts_with('/') {
        return Err(DomainError::InvalidWorkspacePath(raw.to_owned()));
    }
    Ok(normalized)
}

impl Workspace {
    pub fn new(name: impl Into<String>, root_path: impl Into<String>) -> Result<Self, DomainError> {
        Self::with_id(WorkspaceId::new(), name, root_path)
    }

    pub fn with_id(
        id: WorkspaceId,
        name: impl Into<String>,
        root_path: impl Into<String>,
    ) -> Result<Self, DomainError> {
        let name = name.into();
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            return Err(DomainError::EmptyWorkspaceName);
        }
        let root_path = normalize_workspace_path(&root_path.into())?;
        Ok(Self {
            id,
            name: trimmed_name.to_owned(),
            root_path,
            extra_roots: Vec::new(),
            default_browsing_context_id: None,
        })
    }

    #[must_use]
    pub const fn default_browsing_context_id(&self) -> Option<&BrowsingContextId> {
        self.default_browsing_context_id.as_ref()
    }

    pub fn set_default_browsing_context_id(&mut self, id: Option<BrowsingContextId>) {
        self.default_browsing_context_id = id;
    }

    #[must_use]
    pub const fn id(&self) -> WorkspaceId {
        self.id
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn root_path(&self) -> &str {
        &self.root_path
    }

    #[must_use]
    pub fn extra_roots(&self) -> &[String] {
        &self.extra_roots
    }

    /// Returns all root folder paths in order (primary root first).
    #[must_use]
    pub fn roots(&self) -> Vec<&str> {
        let mut out = Vec::with_capacity(self.extra_roots.len().saturating_add(1));
        out.push(self.root_path.as_str());
        for extra in &self.extra_roots {
            out.push(extra.as_str());
        }
        out
    }

    /// Adds an additional absolute root folder path (deduplicated).
    pub fn add_root(&mut self, path: impl Into<String>) -> Result<(), DomainError> {
        let normalized = normalize_workspace_path(&path.into())?;
        if self.root_path == normalized || self.extra_roots.iter().any(|r| r == &normalized) {
            return Ok(());
        }
        self.extra_roots.push(normalized);
        Ok(())
    }

    /// Removes a root folder path. Fails if it is not present or is the last remaining root.
    pub fn remove_root(&mut self, path: &str) -> Result<(), DomainError> {
        if let Some(pos) = self.extra_roots.iter().position(|r| r == path) {
            self.extra_roots.remove(pos);
            return Ok(());
        }
        if self.root_path == path && !self.extra_roots.is_empty() {
            self.root_path = self.extra_roots.remove(0);
            return Ok(());
        }
        Err(DomainError::InvalidWorkspacePath(path.to_owned()))
    }
}

/// Head-Chef supervision state for an Execution Session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionState {
    Working,
    NeedsInput,
    ReadyForReview,
    Idle,
    Errored,
}

/// Persisted metadata for an Execution Session (decoupled from daemon PID).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMetadata {
    pub id: SessionId,
    pub workspace_id: WorkspaceId,
    pub navigation_context_id: NavigationContextId,
    pub name: String,
    #[serde(default)]
    pub label: Option<String>,
    pub command: String,
    pub tmux_target: String,
    pub attention: AttentionState,
    #[serde(default = "default_true")]
    pub mouse_mode: bool,
}

/// Unified tab kinds hosted inside a session-bound Navigation Context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TabKind {
    File {
        path: String,
    },
    Diff {
        path: String,
    },
    Markdown {
        path: String,
    },
    Web {
        url: WebTabUrl,
        browsing_context_id: BrowsingContextId,
    },
    Canvas {
        sketch_path: String,
    },
}

/// A single tab inside a Navigation Context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tab {
    pub id: TabId,
    pub title: String,
    pub payload: TabKind,
}

fn default_context_name() -> String {
    "Default".to_owned()
}

#[derive(Deserialize)]
struct RawNavigationContext {
    id: NavigationContextId,
    #[serde(default = "default_context_name")]
    name: String,
    workspace_id: WorkspaceId,
    tabs: Vec<Tab>,
    active_tab: Option<TabId>,
    #[serde(default)]
    expanded_dirs: Vec<String>,
}

/// Persisted named UI layout state (open tabs, active tab, expanded tree) that can be
/// linked to zero, one, or many sessions and restored after sessions exit.
///
/// Invariants enforced on mutation and deserialization:
/// - All open `TabId`s are unique.
/// - `active_tab`, when `Some(id)`, always references an existing entry in `tabs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawNavigationContext")]
pub struct NavigationContext {
    id: NavigationContextId,
    #[serde(default = "default_context_name")]
    name: String,
    workspace_id: WorkspaceId,
    tabs: Vec<Tab>,
    active_tab: Option<TabId>,
    #[serde(default)]
    expanded_dirs: Vec<String>,
}

impl TryFrom<RawNavigationContext> for NavigationContext {
    type Error = DomainError;

    fn try_from(raw: RawNavigationContext) -> Result<Self, Self::Error> {
        let trimmed_name = raw.name.trim();
        let name = if trimmed_name.is_empty() {
            default_context_name()
        } else {
            trimmed_name.to_owned()
        };
        let mut seen = HashSet::with_capacity(raw.tabs.len());
        for tab in &raw.tabs {
            if !seen.insert(tab.id) {
                return Err(DomainError::DuplicateTabId { tab: tab.id });
            }
        }
        if let Some(active) = raw.active_tab {
            if !seen.contains(&active) {
                return Err(DomainError::DanglingActiveTab { tab: active });
            }
        }
        Ok(Self {
            id: raw.id,
            name,
            workspace_id: raw.workspace_id,
            tabs: raw.tabs,
            active_tab: raw.active_tab,
            expanded_dirs: raw.expanded_dirs,
        })
    }
}

impl NavigationContext {
    #[must_use]
    pub fn new(workspace_id: WorkspaceId) -> Self {
        Self {
            id: NavigationContextId::new(),
            name: default_context_name(),
            workspace_id,
            tabs: Vec::new(),
            active_tab: None,
            expanded_dirs: Vec::new(),
        }
    }

    pub fn named(name: impl Into<String>, workspace_id: WorkspaceId) -> Result<Self, DomainError> {
        let name = name.into();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(DomainError::EmptyNavigationContextName);
        }
        Ok(Self {
            id: NavigationContextId::new(),
            name: trimmed.to_owned(),
            workspace_id,
            tabs: Vec::new(),
            active_tab: None,
            expanded_dirs: Vec::new(),
        })
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn rename(&mut self, new_name: impl Into<String>) -> Result<(), DomainError> {
        let new_name = new_name.into();
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(DomainError::EmptyNavigationContextName);
        }
        self.name = trimmed.to_owned();
        Ok(())
    }

    #[must_use]
    pub fn expanded_dirs(&self) -> &[String] {
        &self.expanded_dirs
    }

    pub fn set_expanded_dirs(&mut self, dirs: Vec<String>) {
        self.expanded_dirs = dirs;
    }

    #[must_use]
    pub const fn id(&self) -> NavigationContextId {
        self.id
    }

    #[must_use]
    pub const fn workspace_id(&self) -> WorkspaceId {
        self.workspace_id
    }

    #[must_use]
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    #[must_use]
    pub const fn active_tab(&self) -> Option<TabId> {
        self.active_tab
    }

    /// Opens a tab and focuses it immediately. Rejects duplicate `TabId`s.
    pub fn open_tab(&mut self, tab: Tab) -> Result<(), DomainError> {
        if self.tabs.iter().any(|existing| existing.id == tab.id) {
            return Err(DomainError::DuplicateTabId { tab: tab.id });
        }
        let id = tab.id;
        self.tabs.push(tab);
        self.active_tab = Some(id);
        Ok(())
    }

    /// Focuses an existing tab by ID.
    pub fn focus_tab(&mut self, tab_id: TabId) -> Result<(), DomainError> {
        if self.tabs.iter().any(|t| t.id == tab_id) {
            self.active_tab = Some(tab_id);
            Ok(())
        } else {
            Err(DomainError::TabNotFound { tab: tab_id })
        }
    }

    /// Closes a tab and safely updates the active tab focus.
    pub fn close_tab(&mut self, tab_id: TabId) -> Result<(), DomainError> {
        let Some(pos) = self.tabs.iter().position(|t| t.id == tab_id) else {
            return Err(DomainError::TabNotFound { tab: tab_id });
        };
        self.tabs.remove(pos);
        if self.active_tab == Some(tab_id) {
            self.active_tab = self.tabs.last().map(|t| t.id);
        }
        Ok(())
    }
}

/// Tracks the currently focused Execution Session.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRegistry {
    active_session: Option<SessionId>,
}

impl SessionRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn active_session(&self) -> Option<SessionId> {
        self.active_session
    }

    pub fn set_active_session(&mut self, session_id: Option<SessionId>) {
        self.active_session = session_id;
    }
}

/// Current schema version for persisted `CockpitState`.
pub const STATE_SCHEMA_VERSION: u32 = 2;

#[derive(Deserialize)]
struct RawCockpitState {
    version: u32,
    workspaces: Vec<Workspace>,
    sessions: Vec<SessionMetadata>,
    registry: SessionRegistry,
    #[serde(default)]
    profiles: Vec<SessionProfile>,
    #[serde(default)]
    profiles_seeded: bool,
    #[serde(default)]
    navigation_contexts: Vec<NavigationContext>,
    #[serde(default)]
    browsing_contexts: Vec<BrowsingContext>,
}

/// Root persisted state surviving `cockpitd` hot-redeploys and restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawCockpitState")]
pub struct CockpitState {
    version: u32,
    workspaces: Vec<Workspace>,
    sessions: Vec<SessionMetadata>,
    registry: SessionRegistry,
    #[serde(default)]
    profiles: Vec<SessionProfile>,
    #[serde(default)]
    profiles_seeded: bool,
    #[serde(default)]
    navigation_contexts: Vec<NavigationContext>,
    #[serde(default)]
    browsing_contexts: Vec<BrowsingContext>,
}

impl Default for CockpitState {
    fn default() -> Self {
        Self::new()
    }
}

impl TryFrom<RawCockpitState> for CockpitState {
    type Error = DomainError;

    fn try_from(raw: RawCockpitState) -> Result<Self, Self::Error> {
        if raw.version != STATE_SCHEMA_VERSION {
            return Err(DomainError::UnsupportedSchemaVersion(raw.version));
        }
        let mut seen_bc = HashSet::with_capacity(raw.browsing_contexts.len());
        for bc in &raw.browsing_contexts {
            if !seen_bc.insert(bc.id.clone()) {
                return Err(DomainError::DuplicateBrowsingContextId {
                    context: bc.id.clone(),
                });
            }
        }
        let mut seen_ws = HashSet::with_capacity(raw.workspaces.len());
        for ws in &raw.workspaces {
            if !seen_ws.insert(ws.id()) {
                return Err(DomainError::DuplicateWorkspaceId { workspace: ws.id() });
            }
            if let Some(bc_id) = ws.default_browsing_context_id() {
                if !seen_bc.contains(bc_id) {
                    return Err(DomainError::BrowsingContextNotFound {
                        context: bc_id.clone(),
                    });
                }
            }
        }
        let mut ctx_ws: HashMap<NavigationContextId, WorkspaceId> =
            HashMap::with_capacity(raw.navigation_contexts.len());
        let mut ws_with_ctx: HashSet<WorkspaceId> = HashSet::with_capacity(raw.workspaces.len());
        for ctx in &raw.navigation_contexts {
            if !seen_ws.contains(&ctx.workspace_id()) {
                return Err(DomainError::WorkspaceNotFound {
                    workspace: ctx.workspace_id(),
                });
            }
            if ctx_ws.insert(ctx.id(), ctx.workspace_id()).is_some() {
                return Err(DomainError::DuplicateNavigationContextId { context: ctx.id() });
            }
            ws_with_ctx.insert(ctx.workspace_id());
        }
        let mut seen_sessions = HashSet::with_capacity(raw.sessions.len());
        for session in &raw.sessions {
            if !seen_sessions.insert(session.id) {
                return Err(DomainError::DuplicateSessionId {
                    session: session.id,
                });
            }
            if !seen_ws.contains(&session.workspace_id) {
                return Err(DomainError::WorkspaceNotFound {
                    workspace: session.workspace_id,
                });
            }
            let Some(&nav_ws) = ctx_ws.get(&session.navigation_context_id) else {
                return Err(DomainError::NavigationContextNotFound {
                    context: session.navigation_context_id,
                });
            };
            if nav_ws != session.workspace_id {
                return Err(DomainError::CrossWorkspaceContextLink {
                    session: session.id,
                    context: session.navigation_context_id,
                });
            }
        }
        if let Some(active) = raw.registry.active_session() {
            if !seen_sessions.contains(&active) {
                return Err(DomainError::DanglingActiveSession { session: active });
            }
        }
        let mut navigation_contexts = raw.navigation_contexts;
        for ws in &raw.workspaces {
            if !ws_with_ctx.contains(&ws.id()) {
                navigation_contexts.push(NavigationContext::new(ws.id()));
            }
        }
        Ok(Self {
            version: raw.version,
            workspaces: raw.workspaces,
            sessions: raw.sessions,
            registry: raw.registry,
            profiles: raw.profiles,
            profiles_seeded: raw.profiles_seeded,
            navigation_contexts,
            browsing_contexts: raw.browsing_contexts,
        })
    }
}

impl CockpitState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            version: STATE_SCHEMA_VERSION,
            workspaces: Vec::new(),
            sessions: Vec::new(),
            registry: SessionRegistry::new(),
            profiles: Vec::new(),
            profiles_seeded: false,
            navigation_contexts: Vec::new(),
            browsing_contexts: Vec::new(),
        }
    }

    #[must_use]
    pub fn browsing_contexts(&self) -> &[BrowsingContext] {
        &self.browsing_contexts
    }

    #[must_use]
    pub fn browsing_context(&self, id: &BrowsingContextId) -> Option<&BrowsingContext> {
        self.browsing_contexts.iter().find(|c| &c.id == id)
    }

    pub fn add_browsing_context(&mut self, ctx: BrowsingContext) -> Result<(), DomainError> {
        if self.browsing_contexts.iter().any(|c| c.id == ctx.id) {
            return Err(DomainError::DuplicateBrowsingContextId { context: ctx.id });
        }
        self.browsing_contexts.push(ctx);
        Ok(())
    }

    pub fn update_browsing_context(
        &mut self,
        id: &BrowsingContextId,
        name: impl Into<String>,
        color: Option<String>,
    ) -> Result<&BrowsingContext, DomainError> {
        let updated = BrowsingContext::new(id.clone(), name, color)?;
        let Some(existing) = self.browsing_contexts.iter_mut().find(|c| &c.id == id) else {
            return Err(DomainError::BrowsingContextNotFound {
                context: id.clone(),
            });
        };
        existing.name = updated.name;
        existing.color = updated.color;
        Ok(existing)
    }

    pub fn remove_browsing_context(&mut self, id: &BrowsingContextId) -> Result<(), DomainError> {
        let Some(pos) = self.browsing_contexts.iter().position(|c| &c.id == id) else {
            return Err(DomainError::BrowsingContextNotFound {
                context: id.clone(),
            });
        };
        if self.browsing_contexts.len() <= 1 {
            return Err(DomainError::CannotDeleteLastBrowsingContext);
        }
        self.browsing_contexts.remove(pos);
        for ws in &mut self.workspaces {
            if ws.default_browsing_context_id() == Some(id) {
                ws.set_default_browsing_context_id(None);
            }
        }
        Ok(())
    }

    /// Ensures a default `"personal"` Browsing Context exists when none are configured yet.
    pub fn seed_default_browsing_contexts_if_needed(&mut self) -> bool {
        if !self.browsing_contexts.is_empty() {
            return false;
        }
        if let Ok(id) = BrowsingContextId::new("personal") {
            if let Ok(ctx) = BrowsingContext::new(id, "Personal", Some("#388bfd".to_owned())) {
                self.browsing_contexts.push(ctx);
                return true;
            }
        }
        false
    }

    #[must_use]
    pub fn navigation_contexts(&self) -> &[NavigationContext] {
        &self.navigation_contexts
    }

    /// Creates a new named persistent `NavigationContext` in `workspace_id`.
    pub fn create_navigation_context(
        &mut self,
        name: impl Into<String>,
        workspace_id: WorkspaceId,
    ) -> Result<NavigationContextId, DomainError> {
        if self.find_workspace(workspace_id).is_none() {
            return Err(DomainError::WorkspaceNotFound {
                workspace: workspace_id,
            });
        }
        let ctx = NavigationContext::named(name, workspace_id)?;
        let id = ctx.id();
        self.navigation_contexts.push(ctx);
        Ok(id)
    }

    /// Clones an existing `NavigationContext`'s open tabs (with fresh `TabId`s) and expanded
    /// folders into a new named `NavigationContext` in `workspace_id`.
    pub fn clone_navigation_context(
        &mut self,
        source_id: NavigationContextId,
        new_name: impl Into<String>,
        workspace_id: WorkspaceId,
    ) -> Result<NavigationContextId, DomainError> {
        if self.find_workspace(workspace_id).is_none() {
            return Err(DomainError::WorkspaceNotFound {
                workspace: workspace_id,
            });
        }
        let Some(src) = self.navigation_context(source_id).cloned() else {
            return Err(DomainError::NavigationContextNotFound { context: source_id });
        };
        if src.workspace_id() != workspace_id {
            return Err(DomainError::WorkspaceNotFound {
                workspace: src.workspace_id(),
            });
        }
        let mut cloned = NavigationContext::named(new_name, workspace_id)?;
        cloned.set_expanded_dirs(src.expanded_dirs().to_vec());
        let mut active_cloned_tab = None;
        for t in src.tabs() {
            let new_tab_id = TabId::new();
            if src.active_tab() == Some(t.id) {
                active_cloned_tab = Some(new_tab_id);
            }
            let _ = cloned.open_tab(Tab {
                id: new_tab_id,
                title: t.title.clone(),
                payload: t.payload.clone(),
            });
        }
        if let Some(active_id) = active_cloned_tab {
            let _ = cloned.focus_tab(active_id);
        }
        let id = cloned.id();
        self.navigation_contexts.push(cloned);
        Ok(id)
    }

    #[must_use]
    pub fn navigation_context(&self, id: NavigationContextId) -> Option<&NavigationContext> {
        self.navigation_contexts.iter().find(|c| c.id() == id)
    }

    pub fn navigation_context_mut(
        &mut self,
        id: NavigationContextId,
    ) -> Result<&mut NavigationContext, DomainError> {
        self.navigation_contexts
            .iter_mut()
            .find(|c| c.id() == id)
            .ok_or(DomainError::NavigationContextNotFound { context: id })
    }

    pub fn rename_navigation_context(
        &mut self,
        id: NavigationContextId,
        new_name: impl Into<String>,
    ) -> Result<(), DomainError> {
        self.navigation_context_mut(id)?.rename(new_name)
    }

    /// Deletes a `NavigationContext` unless it has attached sessions or is the last context
    /// in its workspace.
    pub fn delete_navigation_context(
        &mut self,
        id: NavigationContextId,
    ) -> Result<(), DomainError> {
        let Some(pos) = self.navigation_contexts.iter().position(|c| c.id() == id) else {
            return Err(DomainError::NavigationContextNotFound { context: id });
        };
        let attached = self
            .sessions
            .iter()
            .filter(|s| s.navigation_context_id == id)
            .count();
        if attached > 0 {
            return Err(DomainError::NavigationContextInUse {
                context: id,
                sessions: attached,
            });
        }
        let ws_id = self
            .navigation_contexts
            .get(pos)
            .ok_or(DomainError::NavigationContextNotFound { context: id })?
            .workspace_id();
        let ws_ctx_count = self
            .navigation_contexts
            .iter()
            .filter(|c| c.workspace_id() == ws_id)
            .count();
        if ws_ctx_count <= 1 {
            return Err(DomainError::CannotDeleteLastNavigationContext { workspace: ws_id });
        }
        self.navigation_contexts.remove(pos);
        Ok(())
    }

    /// Links (or re-links) an existing session to a `NavigationContext` in the same workspace.
    pub fn link_session_to_context(
        &mut self,
        session_id: SessionId,
        context_id: NavigationContextId,
    ) -> Result<(), DomainError> {
        let Some(session_ws) = self
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .map(|s| s.workspace_id)
        else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        let Some(ctx) = self.navigation_context(context_id) else {
            return Err(DomainError::NavigationContextNotFound {
                context: context_id,
            });
        };
        if ctx.workspace_id() != session_ws {
            return Err(DomainError::CrossWorkspaceContextLink {
                session: session_id,
                context: context_id,
            });
        }
        if let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) {
            meta.navigation_context_id = context_id;
        }
        Ok(())
    }

    #[must_use]
    pub fn session_context_id(&self, session_id: SessionId) -> Option<NavigationContextId> {
        self.sessions
            .iter()
            .find(|s| s.id == session_id)
            .map(|s| s.navigation_context_id)
    }

    #[must_use]
    pub fn session_context(&self, session_id: SessionId) -> Option<&NavigationContext> {
        self.session_context_id(session_id)
            .and_then(|cid| self.navigation_context(cid))
    }

    /// Seeds the editable predefined profiles (`Bash Shell`, `Antigravity (agy)`, `Gemini CLI`)
    /// exactly once on first boot. Returns `true` if state was modified.
    pub fn seed_default_profiles_if_needed(&mut self) -> bool {
        if self.profiles_seeded {
            return false;
        }
        self.profiles_seeded = true;
        if self.profiles.is_empty() {
            self.profiles.extend([
                SessionProfile {
                    id: ProfileId::new(),
                    name: "Bash Shell".to_owned(),
                    icon: "🐚".to_owned(),
                    command: String::new(),
                    args: Vec::new(),
                    default_dir: None,
                    env: HashMap::new(),
                    mouse_mode: true,
                },
                SessionProfile {
                    id: ProfileId::new(),
                    name: "Antigravity (agy)".to_owned(),
                    icon: "🚀".to_owned(),
                    command: "agy".to_owned(),
                    args: Vec::new(),
                    default_dir: None,
                    env: HashMap::new(),
                    mouse_mode: true,
                },
                SessionProfile {
                    id: ProfileId::new(),
                    name: "Gemini CLI".to_owned(),
                    icon: "✨".to_owned(),
                    command: "gemini".to_owned(),
                    args: Vec::new(),
                    default_dir: None,
                    env: HashMap::new(),
                    mouse_mode: true,
                },
            ]);
        }
        true
    }

    #[must_use]
    pub fn profiles(&self) -> &[SessionProfile] {
        &self.profiles
    }

    pub fn add_profile(&mut self, profile: SessionProfile) {
        self.profiles.push(profile);
    }

    pub fn update_profile(&mut self, profile: SessionProfile) -> bool {
        let Some(existing) = self.profiles.iter_mut().find(|p| p.id == profile.id) else {
            return false;
        };
        *existing = profile;
        true
    }

    pub fn remove_profile(&mut self, id: ProfileId) -> bool {
        let Some(pos) = self.profiles.iter().position(|p| p.id == id) else {
            return false;
        };
        self.profiles.remove(pos);
        true
    }

    pub fn remove_workspace(&mut self, workspace_id: WorkspaceId) -> Result<(), DomainError> {
        let Some(pos) = self.workspaces.iter().position(|w| w.id() == workspace_id) else {
            return Err(DomainError::WorkspaceNotFound {
                workspace: workspace_id,
            });
        };
        self.sessions.retain(|s| s.workspace_id != workspace_id);
        if let Some(active) = self.registry.active_session() {
            if !self.sessions.iter().any(|s| s.id == active) {
                self.registry
                    .set_active_session(self.sessions.first().map(|s| s.id));
            }
        }
        self.navigation_contexts
            .retain(|c| c.workspace_id() != workspace_id);
        self.workspaces.remove(pos);
        Ok(())
    }

    #[must_use]
    pub fn workspaces(&self) -> &[Workspace] {
        &self.workspaces
    }

    #[must_use]
    pub fn sessions(&self) -> &[SessionMetadata] {
        &self.sessions
    }

    #[must_use]
    pub const fn registry(&self) -> &SessionRegistry {
        &self.registry
    }

    pub fn registry_mut(&mut self) -> &mut SessionRegistry {
        &mut self.registry
    }

    pub fn add_workspace(&mut self, workspace: Workspace) -> Result<(), DomainError> {
        if self.workspaces.iter().any(|w| w.id() == workspace.id()) {
            return Err(DomainError::DuplicateWorkspaceId {
                workspace: workspace.id(),
            });
        }
        if let Some(bc_id) = workspace.default_browsing_context_id() {
            if self.browsing_context(bc_id).is_none() {
                return Err(DomainError::BrowsingContextNotFound {
                    context: bc_id.clone(),
                });
            }
        }
        let ws_id = workspace.id();
        self.workspaces.push(workspace);
        if !self
            .navigation_contexts
            .iter()
            .any(|c| c.workspace_id() == ws_id)
        {
            self.navigation_contexts.push(NavigationContext::new(ws_id));
        }
        Ok(())
    }

    pub fn set_workspace_default_browsing_context(
        &mut self,
        workspace_id: WorkspaceId,
        bctx_id: Option<BrowsingContextId>,
    ) -> Result<(), DomainError> {
        if let Some(ref id) = bctx_id {
            if self.browsing_context(id).is_none() {
                return Err(DomainError::BrowsingContextNotFound {
                    context: id.clone(),
                });
            }
        }
        let Some(ws) = self.find_workspace_mut(workspace_id) else {
            return Err(DomainError::WorkspaceNotFound {
                workspace: workspace_id,
            });
        };
        ws.set_default_browsing_context_id(bctx_id);
        Ok(())
    }

    #[must_use]
    pub fn find_workspace(&self, workspace_id: WorkspaceId) -> Option<&Workspace> {
        self.workspaces.iter().find(|w| w.id() == workspace_id)
    }

    pub fn find_workspace_mut(&mut self, workspace_id: WorkspaceId) -> Option<&mut Workspace> {
        self.workspaces.iter_mut().find(|w| w.id() == workspace_id)
    }

    /// Registers a new session with a fresh named `NavigationContext` (named after the session).
    pub fn register_session(
        &mut self,
        session_id: SessionId,
        workspace_id: WorkspaceId,
        name: impl Into<String>,
        command: impl Into<String>,
    ) -> Result<NavigationContextId, DomainError> {
        let name = name.into();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(DomainError::EmptySessionName);
        }
        let nav_id = self.create_navigation_context(trimmed, workspace_id)?;
        if let Err(err) =
            self.register_session_in_context(session_id, workspace_id, nav_id, trimmed, command)
        {
            let _ = self.delete_navigation_context(nav_id);
            return Err(err);
        }
        Ok(nav_id)
    }

    /// Registers a new session attached to an existing `NavigationContextId` in `workspace_id`.
    pub fn register_session_in_context(
        &mut self,
        session_id: SessionId,
        workspace_id: WorkspaceId,
        navigation_context_id: NavigationContextId,
        name: impl Into<String>,
        command: impl Into<String>,
    ) -> Result<(), DomainError> {
        if self.find_workspace(workspace_id).is_none() {
            return Err(DomainError::WorkspaceNotFound {
                workspace: workspace_id,
            });
        }
        let name = name.into();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(DomainError::EmptySessionName);
        }
        if self.sessions.iter().any(|s| s.id == session_id) {
            return Err(DomainError::DuplicateSessionId {
                session: session_id,
            });
        }
        let Some(ctx) = self.navigation_context(navigation_context_id) else {
            return Err(DomainError::NavigationContextNotFound {
                context: navigation_context_id,
            });
        };
        if ctx.workspace_id() != workspace_id {
            return Err(DomainError::CrossWorkspaceContextLink {
                session: session_id,
                context: navigation_context_id,
            });
        }
        self.sessions.push(SessionMetadata {
            id: session_id,
            workspace_id,
            navigation_context_id,
            name: trimmed.to_owned(),
            label: None,
            command: command.into(),
            tmux_target: session_id.tmux_name(),
            attention: AttentionState::Idle,
            mouse_mode: true,
        });
        self.registry.set_active_session(Some(session_id));
        Ok(())
    }

    /// Switches active focus to `session_id` and returns its attached `NavigationContext`.
    pub fn switch_session(
        &mut self,
        session_id: SessionId,
    ) -> Result<&NavigationContext, DomainError> {
        let Some(nav_id) = self
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .map(|s| s.navigation_context_id)
        else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        self.registry.set_active_session(Some(session_id));
        self.navigation_context(nav_id)
            .ok_or(DomainError::NavigationContextNotFound { context: nav_id })
    }

    pub fn set_session_options(
        &mut self,
        session_id: SessionId,
        label: Option<String>,
        mouse_mode: bool,
    ) -> Result<(), DomainError> {
        let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        meta.label = label.and_then(|s| {
            let t = s.trim().to_owned();
            if t.is_empty() {
                None
            } else {
                Some(t)
            }
        });
        meta.mouse_mode = mouse_mode;
        Ok(())
    }

    pub fn rename_session(
        &mut self,
        session_id: SessionId,
        new_name: impl Into<String>,
    ) -> Result<(), DomainError> {
        let new_name = new_name.into();
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(DomainError::EmptySessionName);
        }
        let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        meta.name = trimmed.to_owned();
        Ok(())
    }

    pub fn remove_session(&mut self, session_id: SessionId) -> Result<(), DomainError> {
        let Some(pos) = self.sessions.iter().position(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        self.sessions.remove(pos);
        if self.registry.active_session() == Some(session_id) {
            self.registry
                .set_active_session(self.sessions.first().map(|s| s.id));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct RawViewportGeometry {
    cols: u16,
    rows: u16,
}

/// Validated non-zero terminal dimensions (enforced on construction and deserialization).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawViewportGeometry")]
pub struct ViewportGeometry {
    cols: u16,
    rows: u16,
}

impl TryFrom<RawViewportGeometry> for ViewportGeometry {
    type Error = DomainError;

    fn try_from(raw: RawViewportGeometry) -> Result<Self, Self::Error> {
        Self::new(raw.cols, raw.rows)
    }
}

impl ViewportGeometry {
    pub fn new(cols: u16, rows: u16) -> Result<Self, DomainError> {
        if cols == 0 || rows == 0 {
            return Err(DomainError::InvalidGeometry { cols, rows });
        }
        Ok(Self { cols, rows })
    }

    #[must_use]
    pub const fn cols(self) -> u16 {
        self.cols
    }

    #[must_use]
    pub const fn rows(self) -> u16 {
        self.rows
    }
}

/// Single-writer viewport resize lease preventing desktop/mobile SIGWINCH wars.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewportLease {
    holder: Option<ClientId>,
    geometry: ViewportGeometry,
}

impl ViewportLease {
    #[must_use]
    pub const fn new(initial: ViewportGeometry) -> Self {
        Self {
            holder: None,
            geometry: initial,
        }
    }

    #[must_use]
    pub const fn holder(&self) -> Option<ClientId> {
        self.holder
    }

    #[must_use]
    pub const fn geometry(&self) -> ViewportGeometry {
        self.geometry
    }

    /// Explicitly transfers the single-writer resize lease to `client`.
    pub fn claim(&mut self, client: ClientId) {
        self.holder = Some(client);
    }

    /// Releases the lease if held by `client`.
    pub fn release(&mut self, client: ClientId) {
        if self.holder == Some(client) {
            self.holder = None;
        }
    }

    /// Applies a resize strictly if `client` holds the active lease.
    pub fn authorize_resize(
        &mut self,
        client: ClientId,
        geometry: ViewportGeometry,
    ) -> Result<ViewportGeometry, DomainError> {
        if self.holder != Some(client) {
            return Err(DomainError::ViewportLeaseDenied { client });
        }
        self.geometry = geometry;
        Ok(geometry)
    }
}

/// Validated `systemd --user` plugin identifier (`^[a-z0-9][a-z0-9-]{0,31}$`).
/// Rejects `.`, `/`, `..`, `@`, and uppercase characters to prevent path/template injection.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PluginId(String);

impl PluginId {
    pub fn new(raw: impl Into<String>) -> Result<Self, DomainError> {
        let s = raw.into();
        let bytes = s.as_bytes();
        let valid_len = bytes.len() <= 32;
        let valid_first = bytes
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        let valid_chars = bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
        if valid_len && valid_first && valid_chars {
            Ok(Self(s))
        } else {
            Err(DomainError::InvalidPluginId(s))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Mechanically constructs the allowlisted systemd user unit name.
    #[must_use]
    pub fn systemd_unit_name(&self) -> String {
        format!("cockpit-plugin-{}.service", self.0)
    }
}

impl TryFrom<String> for PluginId {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<PluginId> for String {
    fn from(id: PluginId) -> Self {
        id.0
    }
}

/// UI placement slot for an external plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PluginSlot {
    #[default]
    Ingress,
    Tool,
}

/// Algebraic lifecycle state of an external plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PluginState {
    #[default]
    Stopped,
    Starting,
    NeedsAction,
    Active,
    Error,
}

/// Schema for optional `$XDG_RUNTIME_DIR/cockpit/plugins/<id>.status.json` files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginStatusFile {
    pub state: PluginState,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub url_label: Option<String>,
}

impl PluginStatusFile {
    /// Sanitizes untrusted plugin status fields: caps lengths and rejects non-HTTP(S) URLs.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.summary = self
            .summary
            .map(|s| s.trim().chars().take(160).collect::<String>())
            .filter(|s| !s.is_empty());
        self.url = self.url.map(|u| u.trim().to_owned()).filter(|u| {
            u.len() <= 512
                && !u.chars().any(|c| c.is_control() || c.is_whitespace())
                && u.strip_prefix("https://")
                    .or_else(|| u.strip_prefix("http://"))
                    .and_then(|rest| rest.split('/').next())
                    .is_some_and(|host| !host.is_empty())
        });
        self.url_label = self
            .url_label
            .map(|l| l.trim().chars().take(32).collect::<String>())
            .filter(|l| !l.is_empty());
        self
    }
}

/// Snapshot of a discovered plugin returned by `GET /api/v1/plugins`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSnapshot {
    pub id: PluginId,
    pub label: String,
    pub slot: PluginSlot,
    pub state: PluginState,
    pub summary: Option<String>,
    pub url: Option<String>,
    pub url_label: Option<String>,
    pub can_manage: bool,
}
