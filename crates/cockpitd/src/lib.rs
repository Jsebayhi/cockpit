//! Cockpit host compute daemon library (exposed for in-memory integration testing).

pub mod api;
pub mod browser;
pub mod files;
pub mod git;
pub mod lan;
pub mod plugins;
pub mod state;
pub mod ui;

use std::sync::Arc;

use axum::routing::{delete, get, patch, post, put};
use axum::Router;

use crate::state::AppState;

/// Constructs the full `cockpitd` HTTP and WebSocket router.
pub fn build_router(app_state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(ui::index))
        .route("/manifest.webmanifest", get(ui::manifest))
        .route("/icon.svg", get(ui::icon_svg))
        .route("/healthz", get(api::healthz))
        .route("/api/v1/auth/pair", post(api::pair_lan_client))
        .route("/api/v1/ingress", get(api::get_ingress_status))
        .route("/api/v1/ingress/lan", post(api::toggle_lan_ingress))
        .route("/api/v1/ingress/remote-user", put(api::set_remote_user))
        .route("/api/v1/plugins", get(api::list_plugins))
        .route("/api/v1/plugins/{id}/start", post(api::start_plugin))
        .route("/api/v1/plugins/{id}/stop", post(api::stop_plugin))
        .route("/api/v1/plugins/{id}/logs", get(api::get_plugin_logs))
        .route("/api/v1/state", get(api::get_state))
        .route("/api/v1/events", get(api::get_events_sse))
        .route("/api/v1/fs/browse", get(api::browse_host_dirs))
        .route("/api/v1/workspaces", post(api::create_workspace))
        .route("/api/v1/workspaces/{id}", delete(api::delete_workspace))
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
        .route("/api/v1/profiles", post(api::create_profile))
        .route(
            "/api/v1/profiles/{id}",
            put(api::update_profile).delete(api::delete_profile),
        )
        .route("/api/v1/sessions", post(api::create_session))
        .route("/api/v1/sessions/{id}/switch", post(api::switch_session))
        .route(
            "/api/v1/sessions/{id}/navigation-context",
            post(api::link_session_navigation_context),
        )
        .route(
            "/api/v1/sessions/{id}",
            patch(api::rename_session).delete(api::delete_session),
        )
        .route(
            "/api/v1/sessions/{id}/navigation",
            patch(api::update_navigation),
        )
        .route("/api/v1/sessions/{id}/tabs", post(api::open_tab))
        .route(
            "/api/v1/sessions/{id}/tabs/{tab_id}",
            delete(api::close_tab),
        )
        .route(
            "/api/v1/sessions/{id}/tabs/{tab_id}/focus",
            post(api::focus_tab),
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
        .route("/api/v1/ambient", patch(api::update_ambient_navigation))
        .route("/api/v1/ambient/tabs", post(api::open_ambient_tab))
        .route(
            "/api/v1/ambient/tabs/{tab_id}",
            delete(api::close_ambient_tab),
        )
        .route(
            "/api/v1/ambient/tabs/{tab_id}/focus",
            post(api::focus_ambient_tab),
        )
        .route("/api/v1/sessions/{id}/input", post(api::send_session_input))
        .route(
            "/api/v1/sessions/{id}/scrollback",
            get(api::get_session_scrollback),
        )
        .route("/api/v1/sessions/{id}/ws", get(api::session_ws))
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&app_state),
            api::enforce_channel_auth,
        ))
        .with_state(app_state)
}
