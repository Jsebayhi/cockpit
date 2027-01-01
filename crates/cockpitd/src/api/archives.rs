//! Archive search, resume, and permanent deletion handlers.

use std::sync::Arc;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use cockpit_core::{
    ArchivedFrom, ArchivedSession, ImagePasteMode, NavigationContextId, ProfileId, SessionId,
    WorkspaceId,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::sessions::{launch_and_register_recoverable, RestoreNavTarget, RestoreOutcome};
use super::ApiError;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct ArchiveSearchQuery {
    pub q: Option<String>,
    pub workspace_id: Option<Uuid>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

/// Wire DTO for `GET /api/v1/archives` — intentionally omits `env` secrets while keeping them
/// persisted in `archives.json` for `POST /api/v1/archives/{id}/resume`.
#[derive(Serialize)]
pub struct ArchivedSessionView {
    pub id: SessionId,
    pub workspace_id: WorkspaceId,
    pub workspace_name: String,
    pub navigation_context_id: NavigationContextId,
    pub navigation_context_name: Option<String>,
    pub name: String,
    pub label: Option<String>,
    pub kind: cockpit_core::SessionKind,
    pub acp: Option<cockpit_core::AcpProfileConfig>,
    pub command: String,
    pub working_dir: Option<String>,
    pub resume_id: Option<String>,
    pub supports_image_paste: bool,
    pub image_paste_mode: ImagePasteMode,
    pub agent: cockpit_core::AgentBehavior,
    pub notify_on: Vec<cockpit_core::AttentionState>,
    pub allowed_spawn_profiles: Vec<ProfileId>,
    pub auto_approve_tools: Vec<String>,
    pub profile_id: Option<ProfileId>,
    pub parent_session_id: Option<SessionId>,
    pub env_count: usize,
    pub archived_at: u64,
    pub archived_from: ArchivedFrom,
}

impl From<&ArchivedSession> for ArchivedSessionView {
    fn from(entry: &ArchivedSession) -> Self {
        Self {
            id: entry.session.id,
            workspace_id: entry.session.workspace_id,
            workspace_name: entry.workspace_name.clone(),
            navigation_context_id: entry.session.navigation_context_id,
            navigation_context_name: entry.navigation_context_name.clone(),
            name: entry.session.name.clone(),
            label: entry.session.label.clone(),
            kind: entry.session.kind,
            acp: entry.session.acp.clone(),
            command: entry.session.command.clone(),
            working_dir: entry.session.working_dir.clone(),
            resume_id: entry.session.resume_id.clone(),
            supports_image_paste: entry.session.supports_image_paste,
            image_paste_mode: entry.session.image_paste_mode,
            agent: entry.session.agent.clone(),
            notify_on: entry.session.notify_on.clone(),
            allowed_spawn_profiles: entry.session.allowed_spawn_profiles.clone(),
            auto_approve_tools: entry.session.auto_approve_tools.clone(),
            profile_id: entry.session.profile_id,
            parent_session_id: entry.session.parent_session_id,
            env_count: entry.session.env.len(),
            archived_at: entry.archived_at,
            archived_from: entry.archived_from,
        }
    }
}

#[derive(Serialize)]
pub struct ArchiveSearchResponse {
    pub total: usize,
    pub archives: Vec<ArchivedSessionView>,
}

pub async fn list_archives(
    State(app): State<Arc<AppState>>,
    Query(query): Query<ArchiveSearchQuery>,
) -> Result<Json<ArchiveSearchResponse>, ApiError> {
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let offset = query.offset.unwrap_or(0);
    let ws_id = query.workspace_id.map(WorkspaceId);
    let (entries, total) = {
        let guard = app
            .archives
            .lock()
            .map_err(|_| ApiError::internal("archive lock poisoned"))?;
        guard.search(query.q.as_deref(), ws_id, limit, offset)
    };
    let archives = entries.iter().map(ArchivedSessionView::from).collect();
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
    let lock = app.session_lifecycle_lock(session_id);
    let _guard = lock.lock().await;

    let archived = {
        let guard = app
            .archives
            .lock()
            .map_err(|_| ApiError::internal("archive lock poisoned"))?;
        guard
            .get(session_id)
            .cloned()
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "archived session not found"))?
    };

    let (target_ws_id, ws_root) = app
        .read_state_async(move |guard| -> Result<_, ApiError> {
            let ws = guard
                .find_workspace(archived.session.workspace_id)
                .or_else(|| guard.workspaces().first())
                .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "no workspace available"))?;
            Ok((ws.id(), ws.root_path().to_owned()))
        })
        .await??;

    let mut rec = archived.session.clone();
    let preferred_nav_id = rec.navigation_context_id;
    let fallback_name = archived
        .navigation_context_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| rec.name.clone());
    rec.workspace_id = target_ws_id;

    let outcome: RestoreOutcome = launch_and_register_recoverable(
        &app,
        rec,
        &ws_root,
        RestoreNavTarget::ResolveOrCreate {
            preferred_nav_id,
            fallback_name,
        },
        None,
        true,
    )
    .await?;

    let archives_arc = Arc::clone(&app.archives);
    if let Err(err) = tokio::task::spawn_blocking(move || {
        let mut guard = archives_arc
            .lock()
            .map_err(|_| std::io::Error::other("archive lock poisoned"))?;
        let _ = guard.remove(session_id)?;
        Ok::<_, std::io::Error>(())
    })
    .await
    .map_err(|e| std::io::Error::other(e.to_string()))
    .and_then(|r| r)
    {
        tracing::error!(session_id = %session_id.0, error = %err, "failed to remove resumed session from archives.json");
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
    let lock = app.session_lifecycle_lock(session_id);
    let _guard = lock.lock().await;
    let archives_arc = Arc::clone(&app.archives);
    let removed = tokio::task::spawn_blocking(move || {
        let mut guard = archives_arc
            .lock()
            .map_err(|_| ApiError::internal("archive lock poisoned"))?;
        guard
            .remove(session_id)
            .map_err(|e| ApiError::internal(format!("failed to update archives: {e}")))
    })
    .await
    .map_err(|_| ApiError::internal("archive delete task failed"))??;

    if removed.is_none() {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "archived session not found",
        ));
    }
    let _ = cockpit_acp::delete_transcript(&app.transcripts_dir, session_id);
    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
    Ok(StatusCode::NO_CONTENT)
}
