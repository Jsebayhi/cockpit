//! Pure domain errors.

use thiserror::Error;

use crate::{
    BrowsingContextId, ClientId, NavigationContextId, RoleId, SessionId, TabId, WorkspaceId,
};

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

    #[error("permission role {role:?} was not found")]
    PermissionRoleNotFound { role: RoleId },

    #[error("permission role {role:?} already exists")]
    DuplicatePermissionRoleId { role: RoleId },

    #[error("permission role name must not be empty")]
    EmptyPermissionRoleName,
}
