//! Pure algebraic domain model for Cockpit vNext.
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

/// Unique identifier for an isolated Browsing Context (web login/cookie plane).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BrowsingContextId(pub String);

/// Unique identifier for a connected client (desktop, tablet, or mobile).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ClientId(pub Uuid);

/// Unique identifier for an open tab inside a Navigation Context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TabId(pub Uuid);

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
        url: String,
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

#[derive(Deserialize)]
struct RawNavigationContext {
    id: NavigationContextId,
    workspace_id: WorkspaceId,
    tabs: Vec<Tab>,
    active_tab: Option<TabId>,
}

/// Session-bound UI layout state preserved across session switches.
///
/// Invariants enforced on mutation and deserialization:
/// - All open `TabId`s are unique.
/// - `active_tab`, when `Some(id)`, always references an existing entry in `tabs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawNavigationContext")]
pub struct NavigationContext {
    id: NavigationContextId,
    workspace_id: WorkspaceId,
    tabs: Vec<Tab>,
    active_tab: Option<TabId>,
}

impl TryFrom<RawNavigationContext> for NavigationContext {
    type Error = DomainError;

    fn try_from(raw: RawNavigationContext) -> Result<Self, Self::Error> {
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
            workspace_id: raw.workspace_id,
            tabs: raw.tabs,
            active_tab: raw.active_tab,
        })
    }
}

impl NavigationContext {
    #[must_use]
    pub fn new(workspace_id: WorkspaceId) -> Self {
        Self {
            id: NavigationContextId::new(),
            workspace_id,
            tabs: Vec::new(),
            active_tab: None,
        }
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

/// Pure binding of Execution Sessions to their dedicated Navigation Contexts.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SessionRegistry {
    contexts: HashMap<SessionId, NavigationContext>,
    active_session: Option<SessionId>,
}

impl SessionRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a new session with its own fresh Navigation Context and focuses it.
    pub fn bind_session(
        &mut self,
        session_id: SessionId,
        workspace_id: WorkspaceId,
    ) -> Result<NavigationContextId, DomainError> {
        if self.contexts.contains_key(&session_id) {
            return Err(DomainError::DuplicateSessionId {
                session: session_id,
            });
        }
        let context = NavigationContext::new(workspace_id);
        let context_id = context.id();
        self.contexts.insert(session_id, context);
        self.active_session = Some(session_id);
        Ok(context_id)
    }

    /// Switches focus to `session_id`, returning its preserved Navigation Context.
    pub fn switch_session(
        &mut self,
        session_id: SessionId,
    ) -> Result<&NavigationContext, DomainError> {
        if !self.contexts.contains_key(&session_id) {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        }
        self.active_session = Some(session_id);
        self.contexts
            .get(&session_id)
            .ok_or(DomainError::SessionNotFound {
                session: session_id,
            })
    }

    #[must_use]
    pub const fn active_session(&self) -> Option<SessionId> {
        self.active_session
    }

    #[must_use]
    pub fn active_context(&self) -> Option<&NavigationContext> {
        self.active_session.and_then(|id| self.contexts.get(&id))
    }

    pub fn context_mut(
        &mut self,
        session_id: SessionId,
    ) -> Result<&mut NavigationContext, DomainError> {
        self.contexts
            .get_mut(&session_id)
            .ok_or(DomainError::SessionNotFound {
                session: session_id,
            })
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
