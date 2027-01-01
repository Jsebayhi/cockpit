//! REST and WebSocket API handlers for `cockpitd`.

pub mod acp;
pub mod archives;
pub mod auth;
pub mod contexts;
pub mod files;
pub mod ingress;
pub mod profiles;
pub mod push;
pub mod roles;
pub mod sessions;
pub mod vt_coalescer;
pub mod whiteboard;
pub mod workspaces;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use cockpit_core::DomainError;
use cockpit_session::{SessionRuntimeError, StateStoreError};
use serde::{Deserialize, Serialize};

use crate::files::FileApiError;
use crate::state::{RuntimeTaskError, StateLockError, StateMutateError};

pub use acp::{
    get_acp_events_sse, get_acp_permissions, get_acp_sessions, get_acp_snapshot,
    get_acp_transcript, post_acp_cancel, post_acp_config, post_acp_load, post_acp_permission,
    post_acp_policy_evaluate, post_acp_prompt, AcpEventsQuery, AcpLoadSessionRequest,
    AcpPromptRequest, AcpTranscriptQuery, GlobalPendingPermissionView,
    GlobalPendingPermissionsResponse, PolicyEvaluateRequest,
};
pub use archives::{
    delete_archived_session, list_archives, resume_archived_session, ArchiveSearchQuery,
    ArchiveSearchResponse, ResumeSessionResponse,
};
pub use auth::{
    check_channel_auth, check_same_origin, check_tailscale_auth, enforce_channel_auth,
    pair_lan_client, PairLanRequest,
};
pub use contexts::{
    close_context_tab, create_browsing_context, create_navigation_context, delete_browsing_context,
    delete_navigation_context, focus_context_tab, link_session_navigation_context,
    list_browsing_contexts, open_browsing_context_local, open_context_tab, update_browsing_context,
    update_navigation_context, web_tab_ws, CreateBrowsingContextRequest,
    CreateNavigationContextRequest, LinkSessionContextRequest, OpenBrowsingContextLocalRequest,
    OpenTabRequest, UpdateBrowsingContextRequest, UpdateNavigationContextRequest, WebTabWsQuery,
};
pub use files::{
    create_workspace_dir, create_workspace_file, delete_workspace_path, duplicate_workspace_file,
    get_events_sse, get_workspace_file, get_workspace_file_index, get_workspace_file_raw,
    get_workspace_tree, head_workspace_file_raw, put_workspace_file_raw, rename_workspace_path,
    save_workspace_file, upload_workspace_file, CreateDirRequest, CreateFileRequest,
    DuplicatePathRequest, RenamePathRequest, SaveFileRequest,
};
pub use ingress::{
    get_ingress_status, get_plugin_logs, healthz, list_plugins, set_remote_user, start_plugin,
    stop_plugin, toggle_lan_ingress, update_lan_password, HealthResponse, IngressStatusResponse,
    PluginLogsResponse, SetRemoteUserRequest, SetRemoteUserResponse, ToggleLanRequest,
    UpdateLanPasswordRequest,
};
pub use profiles::{create_profile, delete_profile, update_profile, ProfilePayloadRequest};
pub use push::{
    get_vapid_key, subscribe_push, test_push, unsubscribe_push, UnsubscribePushRequest,
    VapidKeyResponse,
};
pub use roles::{
    create_permission_role, delete_permission_role, list_permission_roles, update_permission_role,
    PermissionRolePayloadRequest, PermissionRoleView,
};
pub use sessions::{
    archive_session, create_session, delete_session, discard_recoverable_sessions,
    dismiss_session_warning, fork_session, get_session_env, get_session_scrollback,
    put_session_env, rename_session, restart_session, restore_recoverable_sessions, resume_session,
    send_session_input, session_ws, suspend_session, switch_session, update_session_image_paste,
    update_session_settings, CreateSessionRequest, CreateSessionResponse, DiscardRecoveryRequest,
    ForkMode, ForkSessionRequest, ForkSessionResponse, RenameSessionRequest,
    RestoreRecoveryRequest, RestoreRecoveryResponse, ScrollbackQuery, ScrollbackResponse,
    SessionImagePasteRequest, SessionInputRequest, SessionRuntimeSettingsRequest, WsQuery,
};
pub use whiteboard::{
    commit_whiteboard_version, get_session_whiteboard, get_whiteboard_version_doc,
    get_whiteboard_version_image, paste_whiteboard_version,
};
pub use workspaces::{
    add_workspace_root, browse_host_dirs, create_workspace, delete_workspace, get_state,
    remove_workspace_root, update_workspace, BrowseDirsResponse, CreateWorkspaceRequest,
    HostDirEntry, RecoverableSessionView, SessionStatusView, StateSnapshotResponse,
    UpdateWorkspaceRequest, WorkspaceRootRequest,
};

#[derive(Deserialize)]
pub struct PathQuery {
    pub path: Option<String>,
}

/// Structured JSON API error response.
#[derive(Debug, Serialize)]
pub struct ApiErrorBody {
    pub error: String,
}

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub(crate) fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ApiErrorBody {
                error: self.message,
            }),
        )
            .into_response()
    }
}

impl From<FileApiError> for ApiError {
    fn from(err: FileApiError) -> Self {
        let status = match err {
            FileApiError::PathTraversal(_) => StatusCode::FORBIDDEN,
            FileApiError::NotFound(_) => StatusCode::NOT_FOUND,
            FileApiError::InvalidPath(_) => StatusCode::BAD_REQUEST,
            FileApiError::AlreadyExists(_) => StatusCode::CONFLICT,
            FileApiError::FileTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            FileApiError::UnsupportedMediaType(_) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            FileApiError::Conflict { .. } => StatusCode::CONFLICT,
            FileApiError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(status, err.to_string())
    }
}

impl From<DomainError> for ApiError {
    fn from(err: DomainError) -> Self {
        let status = match err {
            DomainError::TabNotFound { .. }
            | DomainError::SessionNotFound { .. }
            | DomainError::WorkspaceNotFound { .. }
            | DomainError::NavigationContextNotFound { .. }
            | DomainError::BrowsingContextNotFound { .. }
            | DomainError::PermissionRoleNotFound { .. } => StatusCode::NOT_FOUND,
            DomainError::DuplicateTabId { .. }
            | DomainError::DuplicateSessionId { .. }
            | DomainError::DuplicateWorkspaceId { .. }
            | DomainError::DuplicateNavigationContextId { .. }
            | DomainError::DuplicateBrowsingContextId { .. }
            | DomainError::DuplicatePermissionRoleId { .. }
            | DomainError::CannotDeleteLastNavigationContext { .. }
            | DomainError::NavigationContextInUse { .. }
            | DomainError::CannotDeleteLastBrowsingContext => StatusCode::CONFLICT,
            DomainError::ViewportLeaseDenied { .. } => StatusCode::FORBIDDEN,
            DomainError::InvalidGeometry { .. }
            | DomainError::DanglingActiveTab { .. }
            | DomainError::DanglingActiveSession { .. }
            | DomainError::EmptyWorkspaceName
            | DomainError::InvalidWorkspacePath(_)
            | DomainError::EmptySessionName
            | DomainError::EmptyNavigationContextName
            | DomainError::CrossWorkspaceContextLink { .. }
            | DomainError::InvalidPluginId(_)
            | DomainError::InvalidBrowsingContextId(_)
            | DomainError::InvalidWebTabUrl(_)
            | DomainError::EmptyBrowsingContextName
            | DomainError::EmptyPermissionRoleName
            | DomainError::UnsupportedSchemaVersion(_) => StatusCode::BAD_REQUEST,
        };
        Self::new(status, err.to_string())
    }
}

impl From<StateStoreError> for ApiError {
    fn from(err: StateStoreError) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<SessionRuntimeError> for ApiError {
    fn from(err: SessionRuntimeError) -> Self {
        let status = match err {
            SessionRuntimeError::NotFound(_) => StatusCode::NOT_FOUND,
            SessionRuntimeError::InvalidWorkspaceDir(_) => StatusCode::BAD_REQUEST,
            SessionRuntimeError::UnsupportedTmuxVersion { .. }
            | SessionRuntimeError::MissingXdgEnv(_)
            | SessionRuntimeError::Backend(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(status, err.to_string())
    }
}

impl From<StateLockError> for ApiError {
    fn from(_: StateLockError) -> Self {
        Self::internal("state lock poisoned")
    }
}

impl<E: Into<ApiError>> From<StateMutateError<E>> for ApiError {
    fn from(err: StateMutateError<E>) -> Self {
        match err {
            StateMutateError::LockPoisoned => Self::internal("state lock poisoned"),
            StateMutateError::Action(e) => e.into(),
            StateMutateError::Store(e) => e.into(),
        }
    }
}

impl<E: Into<ApiError>> From<RuntimeTaskError<E>> for ApiError {
    fn from(err: RuntimeTaskError<E>) -> Self {
        match err {
            RuntimeTaskError::LockPoisoned => Self::internal("runtime lock poisoned"),
            RuntimeTaskError::TaskFailed => Self::internal("runtime task failed"),
            RuntimeTaskError::Action(e) => e.into(),
        }
    }
}

impl From<std::convert::Infallible> for ApiError {
    fn from(err: std::convert::Infallible) -> Self {
        match err {}
    }
}
