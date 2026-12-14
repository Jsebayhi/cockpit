//! Cockpit host compute daemon library (exposed for in-memory integration testing).

pub mod api;
pub mod files;
pub mod state;
pub mod ui;

use std::sync::Arc;

use axum::routing::{delete, get, patch, post};
use axum::Router;

use crate::state::AppState;

/// Constructs the full `cockpitd` HTTP and WebSocket router.
pub fn build_router(app_state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(ui::index))
        .route("/healthz", get(api::healthz))
        .route("/api/v1/state", get(api::get_state))
        .route("/api/v1/workspaces", post(api::create_workspace))
        .route("/api/v1/workspaces/{id}/tree", get(api::get_workspace_tree))
        .route(
            "/api/v1/workspaces/{id}/file",
            get(api::get_workspace_file).put(api::save_workspace_file),
        )
        .route("/api/v1/profiles", post(api::create_profile))
        .route("/api/v1/profiles/{id}", delete(api::delete_profile))
        .route("/api/v1/sessions", post(api::create_session))
        .route("/api/v1/sessions/{id}/switch", post(api::switch_session))
        .route("/api/v1/sessions/{id}", patch(api::rename_session))
        .route("/api/v1/sessions/{id}", delete(api::delete_session))
        .route("/api/v1/sessions/{id}/tabs", post(api::open_tab))
        .route(
            "/api/v1/sessions/{id}/tabs/{tab_id}",
            delete(api::close_tab),
        )
        .route("/api/v1/sessions/{id}/input", post(api::send_session_input))
        .route("/api/v1/sessions/{id}/ws", get(api::session_ws))
        .with_state(app_state)
}
