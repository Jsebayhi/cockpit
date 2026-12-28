//! Pure algebraic domain model for Cockpit.
//!
//! Architectural Invariant: This crate MUST remain 100% zero-I/O.
//! Never import network, filesystem, or OS process/PTY crates here.

pub mod browsing;
pub mod error;
pub mod ids;
pub mod navigation;
pub mod plugin;
pub mod session;
pub mod state;
pub mod viewport;
pub mod workspace;

pub use browsing::BrowsingContext;
pub use error::DomainError;
pub use ids::{
    BrowsingContextId, ClientId, NavigationContextId, ProfileId, SessionId, TabId, WebTabUrl,
    WorkspaceId,
};
pub use navigation::{NavigationContext, Tab, TabKind};
pub use plugin::{PluginId, PluginSlot, PluginSnapshot, PluginState, PluginStatusFile};
pub use session::{
    default_notify_on, AgentBehavior, ArchivedFrom, ArchivedSession, AttentionState,
    ExitCodeAction, ExitCodePolicy, ImagePasteMode, RecoverableSession, ResumeReadiness,
    SessionMetadata, SessionProfile, SessionRegistry, SessionRuntimeSettings, SuspendedSession,
};
pub use state::{dedup_attention_states, CockpitState, STATE_SCHEMA_VERSION};
pub use viewport::{ViewportGeometry, ViewportLease};
pub use workspace::Workspace;
