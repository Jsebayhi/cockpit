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
pub mod shell_policy;
pub mod state;
pub mod viewport;
pub mod workspace;

pub use browsing::BrowsingContext;
pub use error::DomainError;
pub use ids::{
    BrowsingContextId, ClientId, NavigationContextId, ProfileId, RoleId, SessionId, TabId,
    WebTabUrl, WorkspaceId,
};
pub use navigation::{NavigationContext, Tab, TabKind};
pub use plugin::{PluginId, PluginSlot, PluginSnapshot, PluginState, PluginStatusFile};
pub use session::{
    acp_next_attention, dedup_role_ids, default_notify_on, merge_effective_rules,
    normalize_auto_approve_tools, normalize_effective_rules, AcpLifecycleSignal, AcpProfileConfig,
    AgentBehavior, ArchivedFrom, ArchivedSession, AttentionState, ExitCodeAction, ExitCodePolicy,
    ImagePasteMode, PermissionRole, RecoverableSession, ResumeReadiness, SessionKind,
    SessionMetadata, SessionProfile, SessionRegistry, SessionRuntimeSettings, SpawnState,
    SuspendedSession, AUTO_APPROVE_TOOL_KINDS,
};
pub use state::{dedup_attention_states, CockpitState, RoleUsageCounts, STATE_SCHEMA_VERSION};
pub use viewport::{ViewportGeometry, ViewportLease};
pub use workspace::Workspace;
