//! Archive search, resume, and permanent deletion handlers.

use std::sync::Arc;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use cockpit_core::{ArchivedSession, SessionId, WorkspaceId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::sessions::{launch_and_register_recoverable, RestoreOutcome};
use super::ApiError;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct ArchiveSearchQuery {
    pub q: Option<String>,
    pub workspace_id: Option<Uuid>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Serialize)]
pub struct ArchiveSearchResponse {
    pub total: usize,
    pub archives: Vec<ArchivedSession>,
}

pub async fn list_archives(
    State(app): State<Arc<AppState>>,
    Query(query): Query<ArchiveSearchQuery>,
) -> Result<Json<ArchiveSearchResponse>, ApiError> {
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let offset = query.offset.unwrap_or(0);
    let ws_id = query.workspace_id.map(WorkspaceId);
    let (archives, total) = {
        let guard = app
            .archives
            .lock()
            .map_err(|_| ApiError::internal("archive lock poisoned"))?;
        guard.search(query.q.as_deref(), ws_id, limit, offset)
    };
    Ok(Json(ArchiveSearchResponse { total, archives }))
}

#[derive(Serialize)]
pub struct ResumeSessionResponse {
    pub session_id: SessionId,
    pub warning: Option<String>,
}

pub async fn resume_archived_session(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<Json<ResumeSessionResponse>, ApiError> {
    let session_id = SessionId(raw_id);
    let archived = {
        let guard = app
            .archives
            .lock()
            .map_err(|_| ApiError::internal("archive lock poisoned"))?;
        guard
            .search(None, None, usize::MAX, 0)
            .0
            .into_iter()
            .find(|a| a.session.id == session_id)
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "archived session not found"))?
    };

    let mut rec = archived.session.clone();
    let archived_ws_id = archived.session.workspace_id;
    let archived_nav_id = archived.session.navigation_context_id;
    let archived_nav_name = archived.navigation_context_name;
    let archived_name = archived.session.name;
    let (target_ws_id, ws_root, target_nav_id): (
        WorkspaceId,
        String,
        cockpit_core::NavigationContextId,
    ) = app
        .mutate_and_save_async(move |guard| -> Result<_, ApiError> {
            let ws = guard
                .find_workspace(archived_ws_id)
                .or_else(|| guard.workspaces().first())
                .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "no workspace available"))?;
            let ws_id = ws.id();
            let ws_root = ws.root_path().to_owned();
            let nav_id =
                if ws_id == archived_ws_id && guard.navigation_context(archived_nav_id).is_some() {
                    archived_nav_id
                } else {
                    let ctx_name = archived_nav_name
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(&archived_name);
                    guard.create_navigation_context(ctx_name, ws_id)?
                };
            Ok((ws_id, ws_root, nav_id))
        })
        .await?;

    rec.workspace_id = target_ws_id;
    rec.navigation_context_id = target_nav_id;

    let outcome: RestoreOutcome =
        launch_and_register_recoverable(&app, rec, &ws_root, target_nav_id, None, true).await?;

    {
        let mut guard = app
            .archives
            .lock()
            .map_err(|_| ApiError::internal("archive lock poisoned"))?;
        let _ = guard.remove(session_id);
    }
    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
    Ok(Json(ResumeSessionResponse {
        session_id: outcome.session_id,
        warning: outcome.warning,
    }))
}

pub async fn delete_archived_session(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let session_id = SessionId(raw_id);
    let removed = {
        let mut guard = app
            .archives
            .lock()
            .map_err(|_| ApiError::internal("archive lock poisoned"))?;
        guard
            .remove(session_id)
            .map_err(|e| ApiError::internal(format!("failed to update archives: {e}")))?
    };
    if removed.is_none() {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "archived session not found",
        ));
    }
    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
    Ok(StatusCode::NO_CONTENT)
}
