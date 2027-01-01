//! Cockpit host compute daemon library (exposed for in-memory integration testing).

pub mod adapters;
pub mod api;
pub mod archive;
pub mod browser;
pub mod cap;
pub mod cli;
pub mod files;
pub mod git;
pub mod lan;
pub mod monitor;
pub mod paths;
pub mod plugins;
pub mod push;
pub mod state;
pub mod ui;
pub mod whiteboard;

use std::sync::Arc;

use axum::extract::Request;
use axum::http::{header, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::{delete, get, patch, post, put};
use axum::Router;

use crate::state::AppState;

async fn apply_security_headers(req: Request, next: Next) -> Response {
    let is_api = req.uri().path().starts_with("/api/v1/");
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    if !headers.contains_key(header::X_CONTENT_TYPE_OPTIONS) {
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
    }
    if !headers.contains_key(header::REFERRER_POLICY) {
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
    }
    if !headers.contains_key(header::X_FRAME_OPTIONS) {
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    }
    if is_api && !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    resp
}

/// Constructs the full `cockpitd` HTTP and WebSocket router.
pub fn build_router(app_state: Arc<AppState>) -> Router {
    app_state.attach_acp_bridge();
    Router::new()
        .route("/", get(ui::index))
        .route("/manifest.webmanifest", get(ui::manifest))
        .route("/icon.svg", get(ui::icon_svg))
        .route("/sw.js", get(ui::service_worker))
        .route("/static/{*path}", get(ui::static_asset))
        .route("/healthz", get(api::healthz))
        .route("/api/v1/auth/pair", post(api::pair_lan_client))
        .route("/api/v1/ingress", get(api::get_ingress_status))
        .route("/api/v1/ingress/lan", post(api::toggle_lan_ingress))
        .route(
            "/api/v1/ingress/lan/password",
            post(api::update_lan_password),
        )
        .route("/api/v1/ingress/remote-user", put(api::set_remote_user))
        .route("/api/v1/plugins", get(api::list_plugins))
        .route("/api/v1/plugins/{id}/start", post(api::start_plugin))
        .route("/api/v1/plugins/{id}/stop", post(api::stop_plugin))
        .route("/api/v1/plugins/{id}/logs", get(api::get_plugin_logs))
        .route("/api/v1/state", get(api::get_state))
        .route("/api/v1/events", get(api::get_events_sse))
        .route("/api/v1/fs/browse", get(api::browse_host_dirs))
        .route("/api/v1/workspaces", post(api::create_workspace))
        .route(
            "/api/v1/workspaces/{id}",
            axum::routing::patch(api::update_workspace).delete(api::delete_workspace),
        )
        .route(
            "/api/v1/workspaces/{id}/roots",
            post(api::add_workspace_root).delete(api::remove_workspace_root),
        )
        .route("/api/v1/workspaces/{id}/tree", get(api::get_workspace_tree))
        .route(
            "/api/v1/workspaces/{id}/files/index",
            get(api::get_workspace_file_index),
        )
        .route(
            "/api/v1/workspaces/{id}/fs/duplicate",
            post(api::duplicate_workspace_file),
        )
        .route(
            "/api/v1/workspaces/{id}/fs/upload",
            post(api::upload_workspace_file)
                .layer(axum::extract::DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route(
            "/api/v1/workspaces/{id}/file",
            get(api::get_workspace_file).put(api::save_workspace_file),
        )
        .route(
            "/api/v1/workspaces/{id}/file/raw",
            get(api::get_workspace_file_raw)
                .head(api::head_workspace_file_raw)
                .put(api::put_workspace_file_raw)
                .layer(axum::extract::DefaultBodyLimit::max(10 * 1024 * 1024)),
        )
        .route(
            "/api/v1/workspaces/{id}/fs/file",
            post(api::create_workspace_file),
        )
        .route(
            "/api/v1/workspaces/{id}/fs/dir",
            post(api::create_workspace_dir),
        )
        .route(
            "/api/v1/workspaces/{id}/fs/rename",
            post(api::rename_workspace_path),
        )
        .route(
            "/api/v1/workspaces/{id}/fs",
            delete(api::delete_workspace_path),
        )
        .route("/api/v1/push/vapid-key", get(api::get_vapid_key))
        .route("/api/v1/push/subscribe", post(api::subscribe_push))
        .route("/api/v1/push/unsubscribe", post(api::unsubscribe_push))
        .route("/api/v1/push/test", post(api::test_push))
        .route("/api/v1/profiles", post(api::create_profile))
        .route(
            "/api/v1/profiles/{id}",
            put(api::update_profile).delete(api::delete_profile),
        )
        .route(
            "/api/v1/permission-roles",
            get(api::list_permission_roles).post(api::create_permission_role),
        )
        .route(
            "/api/v1/permission-roles/{id}",
            patch(api::update_permission_role).delete(api::delete_permission_role),
        )
        .route("/api/v1/sessions", post(api::create_session))
        .route("/api/v1/sessions/{id}/switch", post(api::switch_session))
        .route(
            "/api/v1/sessions/{id}/dismiss-warning",
            post(api::dismiss_session_warning),
        )
        .route(
            "/api/v1/recovery/restore",
            post(api::restore_recoverable_sessions),
        )
        .route(
            "/api/v1/recovery/discard",
            post(api::discard_recoverable_sessions),
        )
        .route(
            "/api/v1/sessions/{id}/navigation-context",
            post(api::link_session_navigation_context),
        )
        .route(
            "/api/v1/sessions/{id}/image-paste",
            patch(api::update_session_image_paste),
        )
        .route(
            "/api/v1/sessions/{id}/settings",
            patch(api::update_session_settings),
        )
        .route("/api/v1/sessions/{id}/suspend", post(api::suspend_session))
        .route("/api/v1/sessions/{id}/resume", post(api::resume_session))
        .route("/api/v1/sessions/{id}/restart", post(api::restart_session))
        .route("/api/v1/sessions/{id}/fork", post(api::fork_session))
        .route(
            "/api/v1/sessions/{id}/env",
            get(api::get_session_env).put(api::put_session_env),
        )
        .route("/api/v1/sessions/{id}/archive", post(api::archive_session))
        .route("/api/v1/archives", get(api::list_archives))
        .route(
            "/api/v1/archives/{id}/resume",
            post(api::resume_archived_session),
        )
        .route(
            "/api/v1/archives/{id}",
            delete(api::delete_archived_session),
        )
        .route(
            "/api/v1/sessions/{id}/whiteboard",
            get(api::get_session_whiteboard),
        )
        .route(
            "/api/v1/sessions/{id}/whiteboard/versions",
            post(api::commit_whiteboard_version)
                .layer(axum::extract::DefaultBodyLimit::max(7 * 1024 * 1024)),
        )
        .route(
            "/api/v1/sessions/{id}/whiteboard/versions/{version}/paste",
            post(api::paste_whiteboard_version),
        )
        .route(
            "/api/v1/sessions/{id}/whiteboard/versions/{version}/image",
            get(api::get_whiteboard_version_image),
        )
        .route(
            "/api/v1/sessions/{id}/whiteboard/versions/{version}/doc",
            get(api::get_whiteboard_version_doc),
        )
        .route(
            "/api/v1/sessions/{id}",
            patch(api::rename_session).delete(api::delete_session),
        )
        .route(
            "/api/v1/navigation-contexts",
            post(api::create_navigation_context),
        )
        .route(
            "/api/v1/browsing-contexts",
            get(api::list_browsing_contexts).post(api::create_browsing_context),
        )
        .route(
            "/api/v1/browsing-contexts/{id}",
            patch(api::update_browsing_context).delete(api::delete_browsing_context),
        )
        .route(
            "/api/v1/browsing-contexts/{id}/open-local",
            post(api::open_browsing_context_local),
        )
        .route(
            "/api/v1/browsing-contexts/{id}/tabs/{tab_id}/ws",
            get(api::web_tab_ws),
        )
        .route(
            "/api/v1/navigation-contexts/{id}",
            patch(api::update_navigation_context).delete(api::delete_navigation_context),
        )
        .route(
            "/api/v1/navigation-contexts/{id}/tabs",
            post(api::open_context_tab),
        )
        .route(
            "/api/v1/navigation-contexts/{id}/tabs/{tab_id}",
            delete(api::close_context_tab),
        )
        .route(
            "/api/v1/navigation-contexts/{id}/tabs/{tab_id}/focus",
            post(api::focus_context_tab),
        )
        .route("/api/v1/sessions/{id}/input", post(api::send_session_input))
        .route(
            "/api/v1/sessions/{id}/scrollback",
            get(api::get_session_scrollback),
        )
        .route("/api/v1/sessions/{id}/ws", get(api::session_ws))
        .route("/api/v1/acp/permissions", get(api::get_acp_permissions))
        .route(
            "/api/v1/acp/policy/evaluate",
            post(api::post_acp_policy_evaluate),
        )
        .route(
            "/api/v1/sessions/{id}/acp/snapshot",
            get(api::get_acp_snapshot),
        )
        .route(
            "/api/v1/sessions/{id}/acp/events",
            get(api::get_acp_events_sse),
        )
        .route(
            "/api/v1/sessions/{id}/acp/transcript",
            get(api::get_acp_transcript),
        )
        .route(
            "/api/v1/sessions/{id}/acp/prompt",
            post(api::post_acp_prompt)
                .layer(axum::extract::DefaultBodyLimit::max(12 * 1024 * 1024)),
        )
        .route(
            "/api/v1/sessions/{id}/acp/cancel",
            post(api::post_acp_cancel),
        )
        .route(
            "/api/v1/sessions/{id}/acp/permissions/{permission_id}",
            post(api::post_acp_permission),
        )
        .route(
            "/api/v1/sessions/{id}/acp/config",
            post(api::post_acp_config),
        )
        .route("/api/v1/sessions/{id}/acp/load", post(api::post_acp_load))
        .route(
            "/api/v1/sessions/{id}/acp/sessions",
            get(api::get_acp_sessions),
        )
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&app_state),
            api::enforce_channel_auth,
        ))
        .layer(axum::middleware::from_fn(apply_security_headers))
        .with_state(app_state)
}
