//! Pure algebraic domain model for Cockpit vNext.
//!
//! Architectural Invariant: This crate MUST remain 100% zero-I/O.
//! Never import network, filesystem, or OS process/PTY crates here.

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

/// Domain errors returned by pure state transitions.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DomainError {
    #[error("viewport geometry must have non-zero columns and rows (got {cols}x{rows})")]
    InvalidGeometry { cols: u16, rows: u16 },

    #[error("client {client:?} does not hold the active viewport lease")]
    ViewportLeaseDenied { client: ClientId },

    #[error("tab {tab:?} was not found in navigation context")]
    TabNotFound { tab: TabId },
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

/// Session-bound UI layout state preserved across session switches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NavigationContext {
    pub id: NavigationContextId,
    pub workspace_id: WorkspaceId,
    pub tabs: Vec<Tab>,
    pub active_tab: Option<TabId>,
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

    /// Opens a tab and focuses it immediately.
    pub fn open_tab(&mut self, tab: Tab) {
        let id = tab.id;
        self.tabs.push(tab);
        self.active_tab = Some(id);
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

/// Validated non-zero terminal dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewportGeometry {
    cols: u16,
    rows: u16,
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
