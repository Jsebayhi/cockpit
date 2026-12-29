//! State snapshot, host directory browser, and workspace CRUD handlers.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use cockpit_core::{
    BrowsingContext, BrowsingContextId, DomainError, NavigationContext, RecoverableSession,
    ResumeReadiness, SessionId, SessionMetadata, SessionProfile, TabId, TabKind, Workspace,
    WorkspaceId,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{ApiError, PathQuery};
use crate::state::AppState;

#[derive(Serialize)]
pub struct SessionStatusView {
    #[serde(flatten)]
    pub metadata: SessionMetadata,
    pub alive: bool,
    pub navigation: Option<NavigationContext>,
    pub restore_warning: Option<String>,
    pub resume_readiness: ResumeReadiness,
    pub can_suspend: bool,
}

#[derive(Serialize)]
pub struct RecoverableSessionView {
    #[serde(flatten)]
    pub session: RecoverableSession,
    pub can_resume: bool,
    pub will_start_fresh: bool,
    pub restore_command: String,
}

#[derive(Serialize)]
pub struct SuspendedSessionView {
    #[serde(flatten)]
    pub session: RecoverableSession,
    pub suspended_at: u64,
    pub can_resume: bool,
    pub will_start_fresh: bool,
    pub restore_command: String,
}

#[derive(Serialize)]
pub struct StateSnapshotResponse {
    pub version: &'static str,
    pub git_sha: &'static str,
    pub lan_enabled: bool,
    pub lan_url: Option<String>,
    pub remote_allowed_user: Option<String>,
    pub workspaces: Vec<Workspace>,
    pub sessions: Vec<SessionStatusView>,
    pub active_session: Option<SessionId>,
    pub profiles: Vec<SessionProfile>,
    pub navigation_contexts: Vec<NavigationContext>,
    pub browsing_contexts: Vec<BrowsingContext>,
    pub recoverable_sessions: Vec<RecoverableSessionView>,
    pub suspended_sessions: Vec<SuspendedSessionView>,
    pub archive_count: usize,
}

pub async fn get_state(
    State(app): State<Arc<AppState>>,
) -> Result<Json<StateSnapshotResponse>, ApiError> {
    let live_names: HashSet<String> = app
        .with_runtime_async(|rt| {
            Ok::<_, std::convert::Infallible>(
                rt.list_live_sessions()
                    .ok()
                    .map(|list| list.into_iter().map(|s| s.tmux_name).collect())
                    .unwrap_or_default(),
            )
        })
        .await?;
    let live_acp_ids = app.acp.live_session_ids().await;

    let warnings_snapshot: std::collections::HashMap<SessionId, String> = app
        .restore_warnings
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    let (
        workspaces,
        profiles,
        navigation_contexts,
        browsing_contexts,
        active_session,
        sessions,
        recoverable_sessions,
        suspended_sessions,
    ) = app
        .read_state_async(move |guard| {
            let sessions = guard
                .sessions()
                .iter()
                .map(|meta| {
                    let is_acp = meta.kind == cockpit_core::SessionKind::Acp;
                    let readiness = if is_acp {
                        if meta.resume_id.is_some() {
                            ResumeReadiness::Ready
                        } else {
                            ResumeReadiness::MissingResumeId
                        }
                    } else {
                        crate::adapters::resume_readiness(&meta.agent, meta.resume_id.as_deref())
                    };
                    let alive = if is_acp {
                        live_acp_ids.contains(&meta.id)
                    } else {
                        live_names.contains(&meta.tmux_target)
                    };
                    SessionStatusView {
                        metadata: meta.clone(),
                        alive,
                        navigation: guard
                            .navigation_context(meta.navigation_context_id)
                            .cloned(),
                        restore_warning: warnings_snapshot.get(&meta.id).cloned(),
                        resume_readiness: readiness,
                        can_suspend: if is_acp {
                            true
                        } else {
                            readiness == ResumeReadiness::Ready
                        },
                    }
                })
                .collect();
            let recoverable_sessions = guard
                .recoverable_sessions()
                .iter()
                .map(|rec| {
                    let (can_resume, will_start_fresh, restore_command) =
                        if rec.kind == cockpit_core::SessionKind::Acp {
                            let label = rec
                                .acp
                                .as_ref()
                                .map(|c| match c.provider {
                                    cockpit_core::AcpProvider::Agy => "agy acp",
                                    cockpit_core::AcpProvider::Gemini => "gemini --acp",
                                })
                                .unwrap_or("acp");
                            let has_id = rec.resume_id.is_some();
                            (true, !has_id, label.to_owned())
                        } else {
                            let (can_r, fresh) = crate::adapters::classify_recoverable(rec);
                            (can_r, fresh, crate::adapters::preview_restore_command(rec))
                        };
                    RecoverableSessionView {
                        session: rec.clone(),
                        can_resume,
                        will_start_fresh,
                        restore_command,
                    }
                })
                .collect();
            let suspended_sessions = guard
                .suspended_sessions()
                .iter()
                .map(|susp| {
                    let (can_resume, will_start_fresh, restore_command) = if susp.session.kind
                        == cockpit_core::SessionKind::Acp
                    {
                        let label = susp
                            .session
                            .acp
                            .as_ref()
                            .map(|c| match c.provider {
                                cockpit_core::AcpProvider::Agy => "agy acp",
                                cockpit_core::AcpProvider::Gemini => "gemini --acp",
                            })
                            .unwrap_or("acp");
                        let has_id = susp.session.resume_id.is_some();
                        (true, !has_id, label.to_owned())
                    } else {
                        let (can_r, fresh) = crate::adapters::classify_recoverable(&susp.session);
                        (
                            can_r,
                            fresh,
                            crate::adapters::preview_restore_command(&susp.session),
                        )
                    };
                    SuspendedSessionView {
                        session: susp.session.clone(),
                        suspended_at: susp.suspended_at,
                        can_resume,
                        will_start_fresh,
                        restore_command,
                    }
                })
                .collect();
            (
                guard.workspaces().to_vec(),
                guard.profiles().to_vec(),
                guard.navigation_contexts().to_vec(),
                guard.browsing_contexts().to_vec(),
                guard.registry().active_session(),
                sessions,
                recoverable_sessions,
                suspended_sessions,
            )
        })
        .await?;

    let archive_count = app.archives.lock().map(|g| g.count()).unwrap_or(0);
    let auth = app.auth_snapshot();
    let lan_enabled = app.lan_active.load(Ordering::SeqCst);
    Ok(Json(StateSnapshotResponse {
        version: env!("COCKPIT_EFFECTIVE_VERSION"),
        git_sha: env!("COCKPIT_GIT_SHA"),
        lan_enabled,
        lan_url: if lan_enabled { auth.lan_url } else { None },
        remote_allowed_user: auth.remote_allowed_user,
        workspaces,
        sessions,
        active_session,
        profiles,
        navigation_contexts,
        browsing_contexts,
        recoverable_sessions,
        suspended_sessions,
        archive_count,
    }))
}

#[derive(Serialize)]
pub struct HostDirEntry {
    pub name: String,
    pub path: String,
    pub is_git_repo: bool,
}

#[derive(Serialize)]
pub struct BrowseDirsResponse {
    pub current: String,
    pub parent: Option<String>,
    pub directories: Vec<HostDirEntry>,
    pub shortcuts: Vec<HostDirEntry>,
}

pub async fn browse_host_dirs(
    State(app): State<Arc<AppState>>,
    Query(query): Query<PathQuery>,
) -> Result<Json<BrowseDirsResponse>, ApiError> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/"));

    let requested = query
        .path
        .filter(|p| !p.trim().is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.clone());

    let canonical = std::fs::canonicalize(&requested)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid directory: {e}")))?;

    if !canonical.is_dir() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "path is not a directory",
        ));
    }

    let parent = canonical.parent().map(|p| p.display().to_string());
    let mut directories = Vec::new();
    let read_dir = std::fs::read_dir(&canonical)
        .map_err(|e| ApiError::new(StatusCode::FORBIDDEN, format!("cannot read directory: {e}")))?;

    for entry in read_dir.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let is_git_repo = path.join(".git").exists();
        directories.push(HostDirEntry {
            name,
            path: path.display().to_string(),
            is_git_repo,
        });
    }
    directories.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

    let mut shortcuts = Vec::new();
    if home.is_dir() {
        shortcuts.push(HostDirEntry {
            name: "Home".to_owned(),
            path: home.display().to_string(),
            is_git_repo: false,
        });
    }
    if let Ok(ws_shortcuts) = app
        .read_state_async(|guard| {
            guard
                .workspaces()
                .iter()
                .map(|ws| HostDirEntry {
                    name: ws.name().to_owned(),
                    path: ws.root_path().to_owned(),
                    is_git_repo: Path::new(ws.root_path()).join(".git").exists(),
                })
                .collect::<Vec<_>>()
        })
        .await
    {
        shortcuts.extend(ws_shortcuts);
    }

    Ok(Json(BrowseDirsResponse {
        current: canonical.display().to_string(),
        parent,
        directories,
        shortcuts,
    }))
}

#[derive(Deserialize)]
pub struct CreateWorkspaceRequest {
    pub name: String,
    pub root_path: String,
    #[serde(default)]
    pub extra_roots: Vec<String>,
    #[serde(default)]
    pub default_browsing_context_id: Option<String>,
}

pub async fn create_workspace(
    State(app): State<Arc<AppState>>,
    Json(req): Json<CreateWorkspaceRequest>,
) -> Result<(StatusCode, Json<Workspace>), ApiError> {
    let mut ws = Workspace::new(req.name, req.root_path)?;

    if !Path::new(ws.root_path()).is_dir() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("workspace directory '{}' does not exist", ws.root_path()),
        ));
    }

    for extra in req.extra_roots {
        let trimmed = extra.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !Path::new(trimmed).is_dir() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                format!("workspace directory '{trimmed}' does not exist"),
            ));
        }
        ws.add_root(trimmed)?;
    }

    if let Some(raw_bc) = req
        .default_browsing_context_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let bc_id = BrowsingContextId::new(raw_bc)?;
        ws.set_default_browsing_context_id(Some(bc_id));
    }

    let ws_to_add = ws.clone();
    app.mutate_and_save_async(move |guard| {
        guard.add_workspace(ws_to_add).map_err(|e| match e {
            DomainError::BrowsingContextNotFound { .. } => {
                ApiError::new(StatusCode::BAD_REQUEST, e.to_string())
            }
            other => ApiError::from(other),
        })
    })
    .await?;

    Ok((StatusCode::CREATED, Json(ws)))
}

#[derive(Deserialize)]
pub struct UpdateWorkspaceRequest {
    pub default_browsing_context_id: Option<String>,
}

pub async fn update_workspace(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<UpdateWorkspaceRequest>,
) -> Result<Json<Workspace>, ApiError> {
    let ws_id = WorkspaceId(raw_id);
    let bctx_id = match req
        .default_browsing_context_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(BrowsingContextId::new(raw)?),
        None => None,
    };

    let updated = app
        .mutate_and_save_async(move |guard| {
            guard
                .set_workspace_default_browsing_context(ws_id, bctx_id)
                .map_err(|e| match e {
                    DomainError::WorkspaceNotFound { .. } => ApiError::from(e),
                    other => ApiError::new(StatusCode::BAD_REQUEST, other.to_string()),
                })?;
            guard
                .find_workspace(ws_id)
                .cloned()
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))
        })
        .await?;

    Ok(Json(updated))
}

#[derive(Deserialize)]
pub struct WorkspaceRootRequest {
    pub path: String,
}

pub async fn add_workspace_root(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<WorkspaceRootRequest>,
) -> Result<Json<Workspace>, ApiError> {
    let trimmed = req.path.trim().to_owned();
    if !Path::new(&trimmed).is_dir() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("workspace directory '{trimmed}' does not exist"),
        ));
    }

    let ws_id = WorkspaceId(raw_id);
    let updated = app
        .mutate_and_save_async(move |guard| {
            let ws = guard
                .find_workspace_mut(ws_id)
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
            ws.add_root(trimmed)?;
            Ok::<_, ApiError>(ws.clone())
        })
        .await?;

    Ok(Json(updated))
}

pub async fn remove_workspace_root(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<Workspace>, ApiError> {
    let target_path = query
        .path
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing 'path' query parameter"))?;
    let ws_id = WorkspaceId(raw_id);
    let updated = app
        .mutate_and_save_async(move |guard| {
            let ws = guard
                .find_workspace_mut(ws_id)
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
            ws.remove_root(&target_path)?;
            Ok::<_, ApiError>(ws.clone())
        })
        .await?;

    Ok(Json(updated))
}

pub async fn delete_workspace(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let ws_id = WorkspaceId(raw_id);

    let (mut session_ids, acp_transcript_ids): (Vec<SessionId>, Vec<SessionId>) = app
        .read_state_async(move |guard| {
            let live: Vec<SessionId> = guard
                .sessions()
                .iter()
                .filter(|s| s.workspace_id == ws_id)
                .map(|s| s.id)
                .collect();
            let mut acp_ids: Vec<SessionId> = guard
                .sessions()
                .iter()
                .filter(|s| s.workspace_id == ws_id && s.kind == cockpit_core::SessionKind::Acp)
                .map(|s| s.id)
                .collect();
            acp_ids.extend(
                guard
                    .suspended_sessions()
                    .iter()
                    .filter(|s| {
                        s.session.workspace_id == ws_id
                            && s.session.kind == cockpit_core::SessionKind::Acp
                    })
                    .map(|s| s.session.id),
            );
            acp_ids.extend(
                guard
                    .recoverable_sessions()
                    .iter()
                    .filter(|s| s.workspace_id == ws_id && s.kind == cockpit_core::SessionKind::Acp)
                    .map(|s| s.id),
            );
            (live, acp_ids)
        })
        .await?;
    session_ids.sort_by_key(|id| id.0);
    session_ids.dedup();

    let mut _lifecycle_guards = Vec::with_capacity(session_ids.len());
    for sid in &session_ids {
        let lock = app.session_lifecycle_lock(*sid);
        let guard = lock.lock_owned().await;
        _lifecycle_guards.push(guard);
    }

    if !session_ids.is_empty() {
        for sid in &session_ids {
            if let Some(handle) = app.acp.get(*sid).await {
                handle.mark_transcript_deleted().await;
            }
            let _ = app.acp.terminate_session(*sid).await;
        }
        let sids_for_rt = session_ids.clone();
        app.with_runtime_async(move |rt| {
            for sid in &sids_for_rt {
                let _ = rt.terminate_session(*sid);
            }
            Ok::<_, std::convert::Infallible>(())
        })
        .await?;
    }
    for sid in &acp_transcript_ids {
        let _ = cockpit_acp::delete_transcript(&app.transcripts_dir, *sid);
    }

    let web_tabs_to_close: Vec<(BrowsingContextId, TabId)> = app
        .mutate_and_save_async(move |guard| {
            let mut web_tabs = Vec::new();
            for ctx in guard.navigation_contexts() {
                if ctx.workspace_id() == ws_id {
                    for t in ctx.tabs() {
                        if let TabKind::Web {
                            browsing_context_id,
                            ..
                        } = &t.payload
                        {
                            web_tabs.push((browsing_context_id.clone(), t.id));
                        }
                    }
                }
            }
            guard.remove_workspace(ws_id)?;
            Ok::<_, ApiError>(web_tabs)
        })
        .await?;

    for (bctx_id, tab_id) in web_tabs_to_close {
        app.browser.close_tab(&bctx_id, tab_id).await;
    }

    app.cleanup_ephemeral_session_maps(&session_ids);

    let cache_root = app.whiteboard_cache_dir.clone();
    let app_lock = Arc::clone(&app);
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(_guard) = app_lock.whiteboard_lock.lock() {
            crate::whiteboard::delete_workspace_boards(&cache_root, ws_id);
        }
    })
    .await;

    Ok(StatusCode::NO_CONTENT)
}
