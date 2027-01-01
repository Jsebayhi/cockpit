//! Execution session lifecycle, input, scrollback, and PTY WebSocket handlers.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::{Extension, Json};
use cockpit_core::{
    default_notify_on, AcpProfileConfig, AgentBehavior, ArchivedFrom, ArchivedSession,
    AttentionState, ClientId, DomainError, ImagePasteMode, NavigationContext, NavigationContextId,
    ProfileId, RecoverableSession, ResumeReadiness, SessionId, SessionKind, ViewportGeometry,
    ViewportLease, WorkspaceId,
};
use cockpit_session::SessionLaunchConfig;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::ApiError;
use crate::state::AppState;

pub(crate) fn validate_bell_action(bell_action: Option<AttentionState>) -> Result<(), ApiError> {
    if matches!(
        bell_action,
        Some(AttentionState::ReadyForReview | AttentionState::Errored)
    ) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "bell_action must be needs_input, idle, working, or null",
        ));
    }
    Ok(())
}

pub(crate) fn normalize_notify_on(
    list: Vec<AttentionState>,
) -> Result<Vec<AttentionState>, ApiError> {
    if list.len() > 8 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "notify_on exceeds maximum of 8 entries",
        ));
    }
    let mut out = Vec::with_capacity(list.len());
    for st in list {
        if !out.contains(&st) {
            out.push(st);
        }
    }
    Ok(out)
}

pub(crate) fn validate_acp_config(cfg: &cockpit_core::AcpProfileConfig) -> Result<(), ApiError> {
    let cmd = cfg.command.trim();
    if cmd.is_empty()
        || cmd.len() > 512
        || cfg.command.chars().any(char::is_control)
        || (cmd.contains('/') && !std::path::Path::new(cmd).is_absolute())
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "acp command must be a non-empty executable name or absolute path without control characters",
        ));
    }
    if cfg.args.len() > 64
        || cfg
            .args
            .iter()
            .any(|arg| arg.len() > 1024 || arg.contains('\0'))
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "acp args exceed bounds or contain NUL bytes",
        ));
    }
    for opt in [
        &cfg.default_model,
        &cfg.default_mode,
        &cfg.default_thought_level,
    ]
    .into_iter()
    .flatten()
    {
        if opt.len() > 256 || opt.chars().any(char::is_control) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "acp default option exceeds 256 bytes or contains control characters",
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_agent_behavior(agent: &AgentBehavior) -> Result<(), ApiError> {
    validate_bell_action(agent.bell_action)?;
    if agent.exit_policy.overrides.len() > 32 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "exit_policy.overrides exceeds maximum of 32 entries",
        ));
    }
    if agent.detect_fd_globs.len() > 16 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "detect_fd_globs exceeds maximum of 16 entries",
        ));
    }
    for (label, list) in [
        ("start_extra_argv", &agent.start_extra_argv),
        ("resume_argv", &agent.resume_argv),
        ("needs_input_title_cues", &agent.needs_input_title_cues),
        ("working_title_cues", &agent.working_title_cues),
        ("ready_title_cues", &agent.ready_title_cues),
    ] {
        if list.len() > 32 {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                format!("{label} exceeds maximum of 32 entries"),
            ));
        }
    }
    for item in agent
        .detect_fd_globs
        .iter()
        .chain(agent.start_extra_argv.iter())
        .chain(agent.resume_argv.iter())
        .chain(agent.needs_input_title_cues.iter())
        .chain(agent.working_title_cues.iter())
        .chain(agent.ready_title_cues.iter())
    {
        if item.len() > 256 {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "agent behavior entry exceeds 256 bytes",
            ));
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct CreateSessionRequest {
    pub workspace_id: Uuid,
    pub name: String,
    #[serde(default)]
    pub kind: SessionKind,
    pub acp: Option<AcpProfileConfig>,
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    pub label: Option<String>,
    pub working_dir: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub allowed_spawn_profiles: Vec<cockpit_core::ProfileId>,
    #[serde(default)]
    pub auto_approve_tools: Vec<String>,
    #[serde(default)]
    pub permission_role_ids: Vec<cockpit_core::RoleId>,
    #[serde(default)]
    pub profile_id: Option<cockpit_core::ProfileId>,
    pub mouse_mode: Option<bool>,
    pub supports_image_paste: Option<bool>,
    pub image_paste_mode: Option<ImagePasteMode>,
    #[serde(default)]
    pub agent: AgentBehavior,
    pub notify_on: Option<Vec<AttentionState>>,
    pub navigation_context_id: Option<Uuid>,
    pub navigation_context_name: Option<String>,
    pub clone_from_context_id: Option<Uuid>,
}

#[derive(Serialize)]
pub struct CreateSessionResponse {
    pub session_id: SessionId,
    pub tmux_target: String,
}

pub async fn create_session(
    State(app): State<Arc<AppState>>,
    Json(mut req): Json<CreateSessionRequest>,
) -> Result<(StatusCode, Json<CreateSessionResponse>), ApiError> {
    if req.name.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "session name must not be empty",
        ));
    }
    validate_agent_behavior(&req.agent)?;
    validate_env(&req.env)?;
    if req.kind == SessionKind::Acp {
        validate_acp_env(&req.env)?;
    }
    crate::cap::strip_cockpit_env_keys(&mut req.env);
    let mut allowed_spawn_profiles = Vec::with_capacity(req.allowed_spawn_profiles.len());
    for pid in req.allowed_spawn_profiles {
        if !allowed_spawn_profiles.contains(&pid) {
            allowed_spawn_profiles.push(pid);
        }
    }
    let auto_approve_tools = cockpit_core::normalize_auto_approve_tools(req.auto_approve_tools);
    let permission_role_ids = cockpit_core::dedup_role_ids(req.permission_role_ids);
    let role_ids_for_check = permission_role_ids.clone();
    let direct_rules_for_check = auto_approve_tools.clone();
    let profile_id_for_save = req.profile_id;

    let workspace_id = WorkspaceId(req.workspace_id);
    let requested_ctx_id = req.navigation_context_id.map(NavigationContextId);
    let clone_from_ctx_id = req.clone_from_context_id.map(NavigationContextId);
    let (workspace_root, effective_auto_approve) = app
        .read_state_async(
            move |guard| -> Result<(std::path::PathBuf, Vec<String>), ApiError> {
                let ws = guard
                    .find_workspace(workspace_id)
                    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
                for check_ctx_id in [requested_ctx_id, clone_from_ctx_id].into_iter().flatten() {
                    let Some(ctx) = guard.navigation_context(check_ctx_id) else {
                        return Err(ApiError::new(
                            StatusCode::NOT_FOUND,
                            "navigation context not found",
                        ));
                    };
                    if ctx.workspace_id() != workspace_id {
                        return Err(ApiError::new(
                            StatusCode::BAD_REQUEST,
                            "navigation context belongs to a different workspace",
                        ));
                    }
                }
                for rid in &role_ids_for_check {
                    if guard.permission_role(*rid).is_none() {
                        return Err(ApiError::new(
                            StatusCode::BAD_REQUEST,
                            format!("unknown permission role: {}", rid.0),
                        ));
                    }
                }
                let effective = guard
                    .effective_rules_for_role_ids(&role_ids_for_check, &direct_rules_for_check);
                Ok((std::path::PathBuf::from(ws.root_path()), effective))
            },
        )
        .await??;

    let workspace_dir = match req.working_dir.as_deref().map(str::trim) {
        Some(custom) if !custom.is_empty() => {
            let raw_path = std::path::PathBuf::from(custom);
            let p = if raw_path.is_absolute() {
                raw_path
            } else {
                workspace_root.join(raw_path)
            };
            if !p.is_dir() {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    format!("working directory '{}' does not exist", p.display()),
                ));
            }
            p
        }
        _ => workspace_root,
    };

    if req.kind == SessionKind::Acp {
        if !req.args.is_empty() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "top-level args are not supported for ACP sessions",
            ));
        }
        let acp_cfg = req.acp.ok_or_else(|| {
            ApiError::new(StatusCode::BAD_REQUEST, "acp configuration is required")
        })?;
        validate_acp_config(&acp_cfg)?;
        let session_id = SessionId::new();
        let working_dir_str = workspace_dir.to_string_lossy().into_owned();
        let notify_on_for_save =
            normalize_notify_on(req.notify_on.unwrap_or_else(default_notify_on))?;
        let env_for_save = req.env.clone();
        let mut env_for_launch = req.env;
        if let Some(sock_path) = app.cap.socket_path(session_id) {
            env_for_launch.insert(
                "COCKPIT_CAP_SOCKET".to_owned(),
                sock_path.to_string_lossy().into_owned(),
            );
        }
        let bound_cap_sock = if crate::cap::should_bind_cap_socket(0, &allowed_spawn_profiles) {
            match app.cap.bind_session(&app, session_id) {
                Ok(sock_path) => Some(sock_path),
                Err(err) => {
                    tracing::warn!(session_id = ?session_id, error = %err, "failed to bind cap socket");
                    None
                }
            }
        } else {
            None
        };
        let start = match app
            .acp
            .create_session(cockpit_acp::AcpSessionLaunch {
                session_id,
                config: acp_cfg.clone(),
                cwd: workspace_dir,
                env: env_for_launch,
                resume_acp_session_id: None,
                fork_acp_session_id: None,
                auto_approve_tools: effective_auto_approve,
            })
            .await
        {
            Ok(start) => start,
            Err(e) => {
                if bound_cap_sock.is_some() {
                    app.cap.unbind_sessions(&[session_id]);
                }
                return Err(ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()));
            }
        };
        let acp_session_id = start.handle.snapshot().await.acp_session_id;
        let session_name_for_save = req.name;
        let nav_name_for_save = req.navigation_context_name;
        let label_for_save = req.label;
        let mouse_mode = req.mouse_mode.unwrap_or(true);
        let allowed_for_save = allowed_spawn_profiles;
        let rev_counter = app.auto_approve_rev.clone();
        let register_result = app
            .mutate_and_save_async(
                move |staged| -> Result<Option<(Vec<String>, u64)>, ApiError> {
                    let ctx_id = match requested_ctx_id {
                        Some(existing_id) => existing_id,
                        None => {
                            let ctx_name = nav_name_for_save
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| session_name_for_save.trim());
                            if let Some(src_id) = clone_from_ctx_id {
                                staged.clone_navigation_context(src_id, ctx_name, workspace_id)?
                            } else {
                                staged.create_navigation_context(ctx_name, workspace_id)?
                            }
                        }
                    };
                    staged.register_acp_session_in_context(
                        session_id,
                        workspace_id,
                        ctx_id,
                        session_name_for_save,
                        acp_cfg,
                    )?;
                    staged.set_session_options(session_id, label_for_save, mouse_mode)?;
                    staged.set_session_notify_on(session_id, notify_on_for_save)?;
                    staged.set_session_launch_metadata(
                        session_id,
                        Vec::new(),
                        Some(working_dir_str),
                        env_for_save,
                        Some(acp_session_id),
                    )?;
                    staged.set_session_allowed_spawn_profiles(session_id, allowed_for_save)?;
                    staged.set_session_auto_approve_tools(session_id, auto_approve_tools)?;
                    staged.set_session_permission_role_ids(session_id, permission_role_ids)?;
                    staged.set_session_profile_id(session_id, profile_id_for_save)?;
                    let synced =
                        staged
                            .effective_session_auto_approve_tools(session_id)
                            .map(|effective| {
                                let rev = rev_counter
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                                    .saturating_add(1);
                                (effective, rev)
                            });
                    Ok(synced)
                },
            )
            .await;
        match register_result {
            Ok(Some((effective, rev))) => {
                let _ = start
                    .handle
                    .set_auto_approve_tools_rev(effective, rev)
                    .await;
            }
            Ok(None) => {}
            Err(err) => {
                if bound_cap_sock.is_some() {
                    app.cap.unbind_sessions(&[session_id]);
                }
                let _ = app.acp.terminate_session(session_id).await;
                let _ = cockpit_acp::delete_transcript(&app.transcripts_dir, session_id);
                return Err(err.into());
            }
        }
        return Ok((
            StatusCode::CREATED,
            Json(CreateSessionResponse {
                session_id,
                tmux_target: String::new(),
            }),
        ));
    }

    let command_str = req.command.unwrap_or_default().trim().to_owned();
    let mut command_parts: Vec<String> =
        command_str.split_whitespace().map(str::to_owned).collect();
    for arg in &req.args {
        let trimmed = arg.trim();
        if !trimmed.is_empty() {
            command_parts.push(trimmed.to_owned());
        }
    }
    let display_cmd = if command_parts.is_empty() {
        "shell".to_owned()
    } else {
        command_parts.join(" ")
    };

    let mouse_mode = req.mouse_mode.unwrap_or(true);
    let session_id = SessionId::new();
    let geometry = AppState::default_geometry().map_err(|e| ApiError::internal(e.to_string()))?;

    let supports_image_paste = req.supports_image_paste.unwrap_or(false);
    let image_paste_mode = req.image_paste_mode.unwrap_or(if supports_image_paste {
        ImagePasteMode::BracketedPath
    } else {
        ImagePasteMode::Disabled
    });
    let session_board_dir =
        crate::whiteboard::board_dir(&app.whiteboard_cache_dir, workspace_id, session_id);
    if req
        .agent
        .start_extra_argv
        .iter()
        .any(|arg| arg.contains("{whiteboard_cache_dir}"))
    {
        let _ = std::fs::create_dir_all(&session_board_dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                &session_board_dir,
                std::fs::Permissions::from_mode(0o700),
            );
        }
    }
    let (launch_parts, initial_resume_id) = crate::adapters::prepare_launch_argv_with_cache(
        &command_parts,
        &req.agent,
        Some(&session_board_dir),
    );
    let agent_for_save = req.agent;
    let notify_on_for_save = normalize_notify_on(req.notify_on.unwrap_or_else(default_notify_on))?;
    let working_dir_str = workspace_dir.to_string_lossy().into_owned();
    let env_for_save = req.env.clone();
    let env_for_launch = req.env;
    let bound_cap_sock = if crate::cap::should_bind_cap_socket(0, &allowed_spawn_profiles) {
        match app.cap.bind_session(&app, session_id) {
            Ok(sock_path) => Some(sock_path),
            Err(err) => {
                tracing::warn!(session_id = ?session_id, error = %err, "failed to bind cap socket");
                None
            }
        }
    } else {
        None
    };
    let cap_socket_for_launch = bound_cap_sock
        .clone()
        .or_else(|| app.cap.socket_path(session_id));
    if let Err(err) = app
        .with_runtime_async(move |rt| {
            rt.launch_session(SessionLaunchConfig {
                session_id,
                workspace_dir,
                command: launch_parts,
                geometry,
                env: env_for_launch,
                mouse_mode,
                cap_socket: cap_socket_for_launch,
            })
            .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))
        })
        .await
    {
        if bound_cap_sock.is_some() {
            app.cap.unbind_sessions(&[session_id]);
        }
        return Err(err.into());
    }

    let session_name_for_save = req.name;
    let nav_name_for_save = req.navigation_context_name;
    let label_for_save = req.label;
    let argv_for_save = command_parts;
    let allowed_for_save = allowed_spawn_profiles;
    let register_result = app
        .mutate_and_save_async(move |staged| -> Result<(), ApiError> {
            let ctx_id = match requested_ctx_id {
                Some(existing_id) => existing_id,
                None => {
                    let ctx_name = nav_name_for_save
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| session_name_for_save.trim());
                    if let Some(src_id) = clone_from_ctx_id {
                        staged.clone_navigation_context(src_id, ctx_name, workspace_id)?
                    } else {
                        staged.create_navigation_context(ctx_name, workspace_id)?
                    }
                }
            };
            staged.register_session_in_context(
                session_id,
                workspace_id,
                ctx_id,
                session_name_for_save,
                display_cmd,
            )?;
            staged.set_session_options(session_id, label_for_save, mouse_mode)?;
            staged.set_session_image_paste(session_id, supports_image_paste, image_paste_mode)?;
            staged.set_session_agent_behavior(session_id, agent_for_save)?;
            staged.set_session_notify_on(session_id, notify_on_for_save)?;
            staged.set_session_launch_metadata(
                session_id,
                argv_for_save,
                Some(working_dir_str),
                env_for_save,
                initial_resume_id,
            )?;
            staged.set_session_allowed_spawn_profiles(session_id, allowed_for_save)?;
            Ok(())
        })
        .await;

    if let Err(err) = register_result {
        if bound_cap_sock.is_some() {
            app.cap.unbind_sessions(&[session_id]);
        }
        let _ = app
            .with_runtime_async(move |rt| {
                let _ = rt.terminate_session(session_id);
                Ok::<_, std::convert::Infallible>(())
            })
            .await;
        return Err(err.into());
    }

    {
        let mut leases = app
            .leases
            .lock()
            .map_err(|_| ApiError::internal("lease lock poisoned"))?;
        leases.insert(session_id, ViewportLease::new(geometry));
    }

    Ok((
        StatusCode::CREATED,
        Json(CreateSessionResponse {
            session_id,
            tmux_target: session_id.tmux_name(),
        }),
    ))
}

pub async fn switch_session(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<Json<NavigationContext>, ApiError> {
    let session_id = SessionId(raw_id);
    let ctx = app
        .mutate_and_save_async(move |guard| {
            Ok::<_, DomainError>(guard.switch_session(session_id)?.clone())
        })
        .await?;
    Ok(Json(ctx))
}

#[derive(Deserialize)]
pub struct RenameSessionRequest {
    pub name: String,
}

pub async fn rename_session(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<RenameSessionRequest>,
) -> Result<StatusCode, ApiError> {
    let session_id = SessionId(raw_id);
    app.mutate_and_save_async(move |guard| guard.rename_session(session_id, req.name))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

fn deserialize_double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

#[derive(Clone, Deserialize)]
pub struct SessionRuntimeSettingsRequest {
    pub supports_image_paste: Option<bool>,
    pub image_paste_mode: Option<ImagePasteMode>,
    pub resume_argv: Option<Vec<String>>,
    pub detect_fd_globs: Option<Vec<String>>,
    pub needs_input_title_cues: Option<Vec<String>>,
    pub working_title_cues: Option<Vec<String>>,
    pub ready_title_cues: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub bell_action: Option<Option<AttentionState>>,
    pub detect_pane_activity: Option<bool>,
    pub detect_idle_silence: Option<bool>,
    pub exit_policy: Option<cockpit_core::ExitCodePolicy>,
    pub notify_on: Option<Vec<AttentionState>>,
    #[serde(default)]
    pub allowed_spawn_profiles: Option<Vec<ProfileId>>,
    #[serde(default)]
    pub auto_approve_tools: Option<Vec<String>>,
    #[serde(default)]
    pub permission_role_ids: Option<Vec<cockpit_core::RoleId>>,
    #[serde(default)]
    pub resume_id: Option<String>,
}

fn dedup_profile_ids(raw: Vec<ProfileId>) -> Vec<ProfileId> {
    let mut deduped = Vec::with_capacity(raw.len());
    for pid in raw {
        if !deduped.contains(&pid) {
            deduped.push(pid);
        }
    }
    deduped
}

pub async fn update_session_settings(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<SessionRuntimeSettingsRequest>,
) -> Result<StatusCode, ApiError> {
    let session_id = SessionId(raw_id);
    if let Some(bell_action) = req.bell_action {
        validate_bell_action(bell_action)?;
    }
    if let Some(ref policy) = req.exit_policy {
        if policy.overrides.len() > 32 {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "exit_policy.overrides exceeds maximum of 32 entries",
            ));
        }
    }
    let notify_on_req = req.notify_on.clone().map(normalize_notify_on).transpose()?;
    let allowed_spawn_req = req.allowed_spawn_profiles.clone().map(dedup_profile_ids);
    let auto_approve_req = req
        .auto_approve_tools
        .clone()
        .map(cockpit_core::normalize_auto_approve_tools);
    let permission_roles_req = req
        .permission_role_ids
        .clone()
        .map(cockpit_core::dedup_role_ids);
    let resume_id_req = if let Some(ref raw) = req.resume_id {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            Some(None)
        } else if trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "resume_id must be at most 256 bytes with no control characters",
            ));
        } else {
            Some(Some(trimmed.to_owned()))
        }
    } else {
        None
    };
    if let Some(ref globs) = req.detect_fd_globs {
        if globs.len() > 16 || globs.iter().any(|s| s.len() > 256) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid detect_fd_globs bounds",
            ));
        }
    }
    for list in [
        &req.resume_argv,
        &req.needs_input_title_cues,
        &req.working_title_cues,
        &req.ready_title_cues,
    ]
    .into_iter()
    .flatten()
    {
        if list.len() > 32 || list.iter().any(|s| s.len() > 256) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "agent behavior list exceeds bounds",
            ));
        }
    }

    let req_state = req.clone();
    let notify_state = notify_on_req.clone();
    let allowed_state = allowed_spawn_req.clone();
    let auto_approve_state = auto_approve_req.clone();
    let permission_roles_state = permission_roles_req.clone();
    let resume_id_state = resume_id_req.clone();
    let rev_counter = app.auto_approve_rev.clone();
    struct LiveRuntimeUpdate {
        spawn_depth: u8,
        allowed_spawn_profiles: Vec<ProfileId>,
        applied_auto_approve: Option<(Vec<String>, u64)>,
    }

    match app
        .mutate_and_save_async(
            move |guard| -> Result<Option<LiveRuntimeUpdate>, ApiError> {
                let live_meta = guard.sessions().iter().find(|s| s.id == session_id);
                let suspended_meta = guard
                    .suspended_sessions()
                    .iter()
                    .find(|s| s.session.id == session_id);
                let (current, is_live, spawn_depth, has_parent, current_allowed) =
                    if let Some(s) = live_meta {
                        (
                            (
                                s.supports_image_paste,
                                s.image_paste_mode,
                                s.agent.clone(),
                                s.notify_on.clone(),
                            ),
                            true,
                            s.spawn_depth,
                            s.parent_session_id.is_some(),
                            s.allowed_spawn_profiles.clone(),
                        )
                    } else if let Some(s) = suspended_meta {
                        (
                            (
                                s.session.supports_image_paste,
                                s.session.image_paste_mode,
                                s.session.agent.clone(),
                                s.session.notify_on.clone(),
                            ),
                            false,
                            u8::from(s.session.parent_session_id.is_some()),
                            s.session.parent_session_id.is_some(),
                            s.session.allowed_spawn_profiles.clone(),
                        )
                    } else {
                        return Err(DomainError::SessionNotFound {
                            session: session_id,
                        }
                        .into());
                    };
                if let Some(ref next_allowed) = allowed_state {
                    if (spawn_depth > 0 || has_parent) && !next_allowed.is_empty() {
                        return Err(ApiError::new(
                            StatusCode::BAD_REQUEST,
                            "sub-agent sessions cannot spawn nested sub-agents",
                        ));
                    }
                }
                guard.update_session_runtime_settings(
                    session_id,
                    merge_runtime_settings(req_state, notify_state, current),
                )?;
                let final_allowed = if let Some(next_allowed) = allowed_state {
                    guard.set_session_allowed_spawn_profiles(session_id, next_allowed.clone())?;
                    next_allowed
                } else {
                    current_allowed
                };
                let mut rules_changed = false;
                if let Some(next_tools) = auto_approve_state {
                    guard.set_session_auto_approve_tools(session_id, next_tools)?;
                    rules_changed = true;
                }
                if let Some(next_roles) = permission_roles_state {
                    for rid in &next_roles {
                        if guard.permission_role(*rid).is_none() {
                            return Err(ApiError::new(
                                StatusCode::BAD_REQUEST,
                                format!("unknown permission role: {}", rid.0),
                            ));
                        }
                    }
                    guard.set_session_permission_role_ids(session_id, next_roles)?;
                    rules_changed = true;
                }
                let applied_auto_approve = if rules_changed {
                    guard
                        .effective_session_auto_approve_tools(session_id)
                        .map(|effective| {
                            let rev = rev_counter
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                                .saturating_add(1);
                            (effective, rev)
                        })
                } else {
                    None
                };
                if let Some(next_resume_id) = resume_id_state {
                    guard.set_session_resume_id(session_id, next_resume_id)?;
                }
                Ok(is_live.then_some(LiveRuntimeUpdate {
                    spawn_depth,
                    allowed_spawn_profiles: final_allowed,
                    applied_auto_approve,
                }))
            },
        )
        .await
    {
        Ok(live_cap_state) => {
            if let Some(update) = live_cap_state {
                if crate::cap::should_bind_cap_socket(
                    update.spawn_depth,
                    &update.allowed_spawn_profiles,
                ) {
                    if !app.cap.is_bound(session_id) {
                        if let Err(err) = app.cap.bind_session(&app, session_id) {
                            tracing::warn!(
                                session_id = ?session_id,
                                error = %err,
                                "failed to bind cap socket on runtime settings update"
                            );
                        }
                    }
                } else {
                    app.cap.unbind_sessions(&[session_id]);
                }
                if let Some((next_tools, rev)) = update.applied_auto_approve {
                    if let Some(handle) = app.acp.get(session_id).await {
                        let _ = handle.set_auto_approve_tools_rev(next_tools, rev).await;
                    }
                }
            }
            app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
            return Ok(StatusCode::NO_CONTENT);
        }
        Err(err) => {
            let err: ApiError = err.into();
            if err.status != StatusCode::NOT_FOUND {
                return Err(err);
            }
        }
    }

    if let Some(ref next_roles) = permission_roles_req {
        let to_check = next_roles.clone();
        app.read_state_async(move |guard| -> Result<(), ApiError> {
            for rid in &to_check {
                if guard.permission_role(*rid).is_none() {
                    return Err(ApiError::new(
                        StatusCode::BAD_REQUEST,
                        format!("unknown permission role: {}", rid.0),
                    ));
                }
            }
            Ok(())
        })
        .await??;
    }

    let archives = Arc::clone(&app.archives);
    let found = tokio::task::spawn_blocking(move || -> Result<bool, ApiError> {
        let mut guard = archives
            .lock()
            .map_err(|_| ApiError::internal("archive lock poisoned"))?;
        let Some(entry) = guard.get(session_id) else {
            return Ok(false);
        };
        if let Some(ref next_allowed) = allowed_spawn_req {
            if entry.session.parent_session_id.is_some() && !next_allowed.is_empty() {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "sub-agent sessions cannot spawn nested sub-agents",
                ));
            }
        }
        let current = (
            entry.session.supports_image_paste,
            entry.session.image_paste_mode,
            entry.session.agent.clone(),
            entry.session.notify_on.clone(),
        );
        guard
            .update_runtime_settings(
                session_id,
                merge_runtime_settings(req, notify_on_req, current),
            )
            .map_err(|e| ApiError::internal(e.to_string()))?;
        if let Some(next_allowed) = allowed_spawn_req {
            guard
                .update_allowed_spawn_profiles(session_id, next_allowed)
                .map_err(|e| ApiError::internal(e.to_string()))?;
        }
        if let Some(next_tools) = auto_approve_req {
            guard
                .update_auto_approve_tools(session_id, next_tools)
                .map_err(|e| ApiError::internal(e.to_string()))?;
        }
        if let Some(next_roles) = permission_roles_req {
            guard
                .update_permission_role_ids(session_id, next_roles)
                .map_err(|e| ApiError::internal(e.to_string()))?;
        }
        if let Some(next_resume_id) = resume_id_req {
            guard
                .update_resume_id(session_id, next_resume_id)
                .map_err(|e| ApiError::internal(e.to_string()))?;
        }
        Ok(true)
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))??;
    if !found {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "session not found"));
    }
    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
    Ok(StatusCode::NO_CONTENT)
}

fn merge_runtime_settings(
    req: SessionRuntimeSettingsRequest,
    notify_on_req: Option<Vec<AttentionState>>,
    current: (
        bool,
        ImagePasteMode,
        cockpit_core::AgentBehavior,
        Vec<AttentionState>,
    ),
) -> cockpit_core::SessionRuntimeSettings {
    let (supports_image_paste, image_paste_mode, agent, notify_on) = current;
    cockpit_core::SessionRuntimeSettings {
        supports_image_paste: req.supports_image_paste.unwrap_or(supports_image_paste),
        image_paste_mode: req.image_paste_mode.unwrap_or(image_paste_mode),
        resume_argv: req.resume_argv.unwrap_or(agent.resume_argv),
        detect_fd_globs: req.detect_fd_globs.unwrap_or(agent.detect_fd_globs),
        needs_input_title_cues: req
            .needs_input_title_cues
            .unwrap_or(agent.needs_input_title_cues),
        working_title_cues: req.working_title_cues.unwrap_or(agent.working_title_cues),
        ready_title_cues: req.ready_title_cues.unwrap_or(agent.ready_title_cues),
        bell_action: req.bell_action.unwrap_or(agent.bell_action),
        detect_pane_activity: req
            .detect_pane_activity
            .unwrap_or(agent.detect_pane_activity),
        detect_idle_silence: req.detect_idle_silence.unwrap_or(agent.detect_idle_silence),
        exit_policy: req.exit_policy.unwrap_or(agent.exit_policy),
        notify_on: notify_on_req.unwrap_or(notify_on),
    }
}

pub async fn delete_session(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let session_id = SessionId(raw_id);
    let lock = app.session_lifecycle_lock(session_id);
    let _guard = lock.lock().await;
    app.cap.unbind_sessions(&[session_id]);
    crate::cap::cascade_stop_children(&app, session_id, true).await;
    let removed = app
        .mutate_and_save_async(move |guard| -> Result<(WorkspaceId, bool), DomainError> {
            let meta = guard
                .sessions()
                .iter()
                .find(|s| s.id == session_id)
                .map(|s| (s.workspace_id, s.kind == SessionKind::Acp));
            guard.remove_session(session_id)?;
            meta.ok_or(DomainError::SessionNotFound {
                session: session_id,
            })
        })
        .await?;
    let (ws_id, is_acp) = removed;
    if is_acp {
        if let Some(handle) = app.acp.get(session_id).await {
            handle.mark_transcript_deleted().await;
        }
        let _ = app.acp.terminate_session(session_id).await;
        let _ = cockpit_acp::delete_transcript(&app.transcripts_dir, session_id);
    }
    let _ = app
        .with_runtime_async(move |rt| {
            let _ = rt.terminate_session(session_id);
            Ok::<_, std::convert::Infallible>(())
        })
        .await;
    let cache_root = app.whiteboard_cache_dir.clone();
    let app_lock = Arc::clone(&app);
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(_guard) = app_lock.whiteboard_lock.lock() {
            crate::whiteboard::delete_session_board(&cache_root, ws_id, session_id);
        }
    })
    .await;
    {
        let mut leases = app
            .leases
            .lock()
            .map_err(|_| ApiError::internal("lease lock poisoned"))?;
        leases.remove(&session_id);
    }
    app.cleanup_ephemeral_session_maps(&[session_id]);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct RestoreRecoveryRequest {
    pub session_ids: Vec<Uuid>,
    #[serde(default)]
    pub command_overrides: std::collections::HashMap<Uuid, String>,
}

#[derive(Serialize)]
pub struct RestoreFailure {
    pub id: Uuid,
    pub error: String,
}

#[derive(Serialize)]
pub struct RestoreRecoveryResponse {
    pub restored: Vec<SessionId>,
    pub failed: Vec<RestoreFailure>,
}

pub async fn restore_recoverable_sessions(
    State(app): State<Arc<AppState>>,
    Json(req): Json<RestoreRecoveryRequest>,
) -> Result<Json<RestoreRecoveryResponse>, ApiError> {
    let mut restored = Vec::new();
    let mut failed = Vec::new();

    for raw_id in req.session_ids {
        let sid = SessionId(raw_id);
        let lock = app.session_lifecycle_lock(sid);
        let _guard = lock.lock().await;
        let lookup = app
            .read_state_async(move |guard| {
                let rec = guard
                    .recoverable_sessions()
                    .iter()
                    .find(|r| r.id == sid)
                    .cloned();
                let ws_info = rec.as_ref().and_then(|r| {
                    guard.find_workspace(r.workspace_id).map(|w| {
                        let fallback_nav = guard
                            .navigation_contexts()
                            .iter()
                            .find(|c| c.workspace_id() == r.workspace_id)
                            .map(cockpit_core::NavigationContext::id);
                        let nav_ok = guard
                            .navigation_context(r.navigation_context_id)
                            .is_some_and(|c| c.workspace_id() == r.workspace_id);
                        (w.root_path().to_owned(), nav_ok, fallback_nav)
                    })
                });
                (rec, ws_info)
            })
            .await?;

        let (Some(rec), Some((ws_root, nav_ok, fallback_nav))) = lookup else {
            failed.push(RestoreFailure {
                id: raw_id,
                error: "recoverable session or workspace not found".to_owned(),
            });
            continue;
        };
        let Some(target_nav_id) = (if nav_ok {
            Some(rec.navigation_context_id)
        } else {
            fallback_nav
        }) else {
            failed.push(RestoreFailure {
                id: raw_id,
                error: "no navigation context available in workspace".to_owned(),
            });
            continue;
        };

        let outcome = match launch_and_register_recoverable(
            &app,
            rec,
            &ws_root,
            RestoreNavTarget::Existing(target_nav_id),
            req.command_overrides.get(&raw_id).map(String::as_str),
            false,
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(err) => {
                failed.push(RestoreFailure {
                    id: raw_id,
                    error: err.message,
                });
                continue;
            }
        };
        restored.push(outcome.session_id);
    }

    Ok(Json(RestoreRecoveryResponse { restored, failed }))
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) struct RestoreOutcome {
    pub session_id: SessionId,
    pub warning: Option<String>,
}

pub(crate) enum RestoreNavTarget {
    Existing(NavigationContextId),
    ResolveOrCreate {
        preferred_nav_id: NavigationContextId,
        fallback_name: String,
    },
}

pub(crate) async fn launch_and_register_recoverable(
    app: &Arc<AppState>,
    mut rec: RecoverableSession,
    ws_root: &str,
    nav_target: RestoreNavTarget,
    command_override: Option<&str>,
    set_active: bool,
) -> Result<RestoreOutcome, ApiError> {
    let sid = rec.id;
    crate::cap::strip_cockpit_env_keys(&mut rec.env);
    let should_bind_cap = rec.parent_session_id.is_none()
        && crate::cap::should_bind_cap_socket(0, &rec.allowed_spawn_profiles);
    let geometry = AppState::default_geometry().map_err(|e| ApiError::internal(e.to_string()))?;
    let resolved_dir = rec
        .working_dir
        .as_deref()
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .unwrap_or_else(|| std::path::PathBuf::from(ws_root));
    if !resolved_dir.is_dir() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!(
                "workspace directory '{}' does not exist",
                resolved_dir.display()
            ),
        ));
    }

    if rec.kind == SessionKind::Acp {
        let acp_cfg = rec
            .acp
            .clone()
            .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing acp config"))?;
        validate_acp_config(&acp_cfg)?;
        validate_acp_env(&rec.env)?;
        let mut restore_warning: Option<String> = None;
        if let Some(ref orig_dir) = rec.working_dir {
            if !std::path::Path::new(orig_dir).is_dir() {
                restore_warning = Some(format!(
                    "Previous directory '{orig_dir}' no longer exists; opened in workspace root."
                ));
            }
        }
        let dir_for_save = resolved_dir.to_string_lossy().into_owned();
        let mut env_for_launch = rec.env.clone();
        if rec.parent_session_id.is_none() {
            if let Some(sock_path) = app.cap.socket_path(sid) {
                env_for_launch.insert(
                    "COCKPIT_CAP_SOCKET".to_owned(),
                    sock_path.to_string_lossy().into_owned(),
                );
            }
        }
        let bound_cap_sock = if should_bind_cap {
            match app.cap.bind_session(app, sid) {
                Ok(sock_path) => Some(sock_path),
                Err(err) => {
                    tracing::warn!(session_id = ?sid, error = %err, "failed to bind cap socket on resume");
                    None
                }
            }
        } else {
            None
        };
        let roles_for_eval = rec.permission_role_ids.clone();
        let direct_for_eval = rec.auto_approve_tools.clone();
        let effective_auto_approve = app
            .read_state_async(move |guard| {
                guard.effective_rules_for_role_ids(&roles_for_eval, &direct_for_eval)
            })
            .await?;
        let start = match app
            .acp
            .resume_session(cockpit_acp::AcpSessionLaunch {
                session_id: sid,
                config: acp_cfg.clone(),
                cwd: resolved_dir,
                env: env_for_launch,
                resume_acp_session_id: rec.resume_id.clone(),
                fork_acp_session_id: None,
                auto_approve_tools: effective_auto_approve,
            })
            .await
        {
            Ok(start) => start,
            Err(e) => {
                if bound_cap_sock.is_some() {
                    app.cap.unbind_sessions(&[sid]);
                }
                return Err(ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()));
            }
        };
        if restore_warning.is_none() {
            restore_warning = start.warnings.into_iter().next();
        }
        let acp_session_id = start.handle.snapshot().await.acp_session_id;
        let allowed_for_save = rec.allowed_spawn_profiles;
        let rev_counter = Arc::clone(&app.auto_approve_rev);
        let save_res = app
            .mutate_and_save_async(
                move |staged| -> Result<Option<(Vec<String>, u64)>, ApiError> {
                    let resolved_nav_id = match nav_target {
                        RestoreNavTarget::Existing(id) => id,
                        RestoreNavTarget::ResolveOrCreate {
                            preferred_nav_id,
                            fallback_name,
                        } => {
                            if staged
                                .navigation_context(preferred_nav_id)
                                .is_some_and(|c| c.workspace_id() == rec.workspace_id)
                            {
                                preferred_nav_id
                            } else {
                                staged.create_navigation_context(fallback_name, rec.workspace_id)?
                            }
                        }
                    };
                    let _ = staged.take_recoverable_session(sid);
                    let _ = staged.take_suspended_session(sid);
                    staged.register_acp_session_in_context(
                        sid,
                        rec.workspace_id,
                        resolved_nav_id,
                        rec.name,
                        acp_cfg,
                    )?;
                    staged.set_session_options(sid, rec.label, rec.mouse_mode)?;
                    staged.set_session_notify_on(sid, rec.notify_on)?;
                    staged.set_session_launch_metadata(
                        sid,
                        Vec::new(),
                        Some(dir_for_save),
                        rec.env,
                        Some(acp_session_id),
                    )?;
                    staged.set_session_allowed_spawn_profiles(sid, allowed_for_save)?;
                    staged.set_session_auto_approve_tools(sid, rec.auto_approve_tools)?;
                    let mut valid_roles = Vec::with_capacity(rec.permission_role_ids.len());
                    for rid in rec.permission_role_ids {
                        if staged.permission_role(rid).is_some() {
                            valid_roles.push(rid);
                        } else {
                            tracing::warn!(
                                session_id = ?sid,
                                role_id = %rid.0,
                                "dropping deleted permission role on session restore"
                            );
                        }
                    }
                    staged.set_session_permission_role_ids(sid, valid_roles)?;
                    staged.set_session_profile_id(sid, rec.profile_id)?;
                    if set_active {
                        let _ = staged.switch_session(sid);
                    }
                    let synced =
                        staged
                            .effective_session_auto_approve_tools(sid)
                            .map(|effective| {
                                let rev = rev_counter
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                                    .saturating_add(1);
                                (effective, rev)
                            });
                    Ok(synced)
                },
            )
            .await;
        let synced = match save_res {
            Ok(synced) => synced,
            Err(err) => {
                if bound_cap_sock.is_some() {
                    app.cap.unbind_sessions(&[sid]);
                }
                let _ = app.acp.terminate_session(sid).await;
                return Err(err.into());
            }
        };
        if let Some((effective, rev)) = synced {
            let _ = start
                .handle
                .set_auto_approve_tools_rev(effective, rev)
                .await;
        }
        if let Ok(mut warnings) = app.restore_warnings.lock() {
            if let Some(ref w) = restore_warning {
                warnings.insert(sid, w.clone());
            } else {
                warnings.remove(&sid);
            }
        }
        return Ok(RestoreOutcome {
            session_id: sid,
            warning: restore_warning,
        });
    }

    let start_argv = if !rec.argv.is_empty() {
        rec.argv.clone()
    } else if rec.command.trim().is_empty() || rec.command.trim() == "shell" {
        Vec::new()
    } else {
        rec.command.split_whitespace().map(str::to_owned).collect()
    };
    let (launch_argv, new_resume_id, mut restore_warning, saved_command, saved_argv) =
        if let Some(raw_override) = command_override {
            let trimmed = raw_override.trim();
            if trimmed.is_empty() || trimmed == "shell" {
                (Vec::new(), None, None, "shell".to_owned(), Vec::new())
            } else {
                let parsed = crate::adapters::parse_command_line(trimmed);
                (parsed.clone(), None, None, trimmed.to_owned(), parsed)
            }
        } else {
            let session_board_dir =
                crate::whiteboard::board_dir(&app.whiteboard_cache_dir, rec.workspace_id, rec.id);
            let (argv, new_id, warn) =
                crate::adapters::build_restore_argv(&rec, Some(&session_board_dir));
            (argv, new_id, warn, rec.command.clone(), start_argv)
        };

    if let Some(ref orig_dir) = rec.working_dir {
        let orig_path = std::path::Path::new(orig_dir);
        if !orig_path.is_dir() && restore_warning.is_none() {
            restore_warning = Some(format!(
                "Previous directory '{orig_dir}' no longer exists; opened in workspace root."
            ));
        }
    }

    let env_for_launch = rec.env.clone();
    let mouse_mode = rec.mouse_mode;
    let dir_for_save = resolved_dir.to_string_lossy().into_owned();
    let bound_cap_sock = if should_bind_cap {
        match app.cap.bind_session(app, sid) {
            Ok(sock_path) => Some(sock_path),
            Err(err) => {
                tracing::warn!(session_id = ?sid, error = %err, "failed to bind cap socket on resume");
                None
            }
        }
    } else {
        None
    };
    let cap_socket_for_launch = bound_cap_sock.clone().or_else(|| {
        if rec.parent_session_id.is_none() {
            app.cap.socket_path(sid)
        } else {
            None
        }
    });
    if let Err(err) = app
        .with_runtime_async(move |rt| {
            rt.launch_session(SessionLaunchConfig {
                session_id: sid,
                workspace_dir: resolved_dir,
                command: launch_argv,
                geometry,
                env: env_for_launch,
                mouse_mode,
                cap_socket: cap_socket_for_launch,
            })
            .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, format!("{e:?}")))
        })
        .await
    {
        if bound_cap_sock.is_some() {
            app.cap.unbind_sessions(&[sid]);
        }
        return Err(err.into());
    }

    let final_resume_id = new_resume_id.or_else(|| rec.resume_id.clone());
    let allowed_for_save = rec.allowed_spawn_profiles;
    let save_res = app
        .mutate_and_save_async(move |staged| -> Result<(), ApiError> {
            let resolved_nav_id = match nav_target {
                RestoreNavTarget::Existing(id) => id,
                RestoreNavTarget::ResolveOrCreate {
                    preferred_nav_id,
                    fallback_name,
                } => {
                    if staged
                        .navigation_context(preferred_nav_id)
                        .is_some_and(|c| c.workspace_id() == rec.workspace_id)
                    {
                        preferred_nav_id
                    } else {
                        staged.create_navigation_context(fallback_name, rec.workspace_id)?
                    }
                }
            };
            let _ = staged.take_recoverable_session(sid);
            let _ = staged.take_suspended_session(sid);
            staged.register_session_in_context(
                sid,
                rec.workspace_id,
                resolved_nav_id,
                rec.name,
                saved_command,
            )?;
            staged.set_session_options(sid, rec.label, rec.mouse_mode)?;
            staged.set_session_image_paste(sid, rec.supports_image_paste, rec.image_paste_mode)?;
            staged.set_session_agent_behavior(sid, rec.agent)?;
            staged.set_session_notify_on(sid, rec.notify_on)?;
            staged.set_session_launch_metadata(
                sid,
                saved_argv,
                Some(dir_for_save),
                rec.env,
                final_resume_id,
            )?;
            staged.set_session_allowed_spawn_profiles(sid, allowed_for_save)?;
            if set_active {
                let _ = staged.switch_session(sid);
            }
            Ok(())
        })
        .await;

    if let Err(err) = save_res {
        if bound_cap_sock.is_some() {
            app.cap.unbind_sessions(&[sid]);
        }
        let _ = app
            .with_runtime_async(move |rt| {
                let _ = rt.terminate_session(sid);
                Ok::<_, std::convert::Infallible>(())
            })
            .await;
        return Err(err.into());
    }

    if let Ok(mut leases) = app.leases.lock() {
        leases.insert(sid, ViewportLease::new(geometry));
    }
    if let Ok(mut warnings) = app.restore_warnings.lock() {
        if let Some(ref w) = restore_warning {
            warnings.insert(sid, w.clone());
        } else {
            warnings.remove(&sid);
        }
    }
    Ok(RestoreOutcome {
        session_id: sid,
        warning: restore_warning,
    })
}

async fn sync_probe_live_session(app: &Arc<AppState>, session_id: SessionId) {
    let probe_meta = app
        .read_state_async(move |guard| {
            guard
                .sessions()
                .iter()
                .find(|s| s.id == session_id)
                .map(|s| {
                    (
                        s.tmux_target.clone(),
                        s.agent.detect_fd_globs.clone(),
                        s.working_dir.clone(),
                        s.resume_id.clone(),
                    )
                })
        })
        .await
        .ok()
        .flatten();
    let Some((tmux_target, fd_globs, cur_dir, cur_resume_id)) = probe_meta else {
        return;
    };

    let live_info = app
        .with_runtime_async(move |rt| {
            Ok::<_, std::convert::Infallible>(rt.list_live_sessions().ok())
        })
        .await
        .ok()
        .flatten()
        .and_then(|list| list.into_iter().find(|i| i.tmux_name == tmux_target));
    let Some(info) = live_info else {
        return;
    };

    let probed_dir = info
        .pane_current_path
        .filter(|p| p != cur_dir.as_deref().unwrap_or(""));
    let probed_id = if !fd_globs.is_empty() {
        if let Some(pid) = info.pane_pid {
            let globs_owned = fd_globs.clone();
            tokio::task::spawn_blocking(move || crate::adapters::detect_fd_globs(pid, &globs_owned))
                .await
                .ok()
                .flatten()
                .filter(|id| Some(id.as_str()) != cur_resume_id.as_deref())
        } else {
            None
        }
    } else {
        None
    };

    if probed_dir.is_some() || probed_id.is_some() {
        let _ = app
            .mutate_and_save_async(move |guard| {
                let _ = guard.update_session_runtime_tracking(session_id, probed_dir, probed_id);
                Ok::<_, DomainError>(())
            })
            .await;
    }
}

pub async fn suspend_session(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let session_id = SessionId(raw_id);
    let lock = app.session_lifecycle_lock(session_id);
    let _guard = lock.lock().await;
    let session_kind = app
        .read_state_async(move |guard| {
            guard
                .sessions()
                .iter()
                .find(|s| s.id == session_id)
                .map(|s| s.kind)
        })
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "session not found"))?;

    if session_kind == SessionKind::Tmux {
        sync_probe_live_session(&app, session_id).await;
        let readiness = app
            .read_state_async(move |guard| {
                guard
                    .sessions()
                    .iter()
                    .find(|s| s.id == session_id)
                    .map(|s| crate::adapters::resume_readiness(&s.agent, s.resume_id.as_deref()))
            })
            .await?
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "session not found"))?;

        match readiness {
            ResumeReadiness::NoResumeCommand => {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "configure a resume command before suspending this session",
                ));
            }
            ResumeReadiness::MissingResumeId => {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "resume_id_not_captured",
                ));
            }
            ResumeReadiness::Ready => {}
        }
    }

    let now = now_unix_secs();
    app.cap.unbind_sessions(&[session_id]);
    crate::cap::cascade_stop_children(&app, session_id, false).await;
    app.mutate_and_save_async(move |guard| guard.suspend_session(session_id, now).map(|_| ()))
        .await?;

    if session_kind == SessionKind::Acp {
        let _ = app.acp.terminate_session(session_id).await;
    } else {
        let _ = app
            .with_runtime_async(move |rt| {
                let _ = rt.terminate_session(session_id);
                Ok::<_, std::convert::Infallible>(())
            })
            .await;
    }
    app.cleanup_ephemeral_session_maps(&[session_id]);
    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
    Ok(StatusCode::NO_CONTENT)
}

pub async fn resume_session(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<Json<super::archives::ResumeSessionResponse>, ApiError> {
    let session_id = SessionId(raw_id);
    let lock = app.session_lifecycle_lock(session_id);
    let _guard = lock.lock().await;
    let (susp, ws_root, target_nav_id) = app
        .read_state_async(move |guard| -> Result<_, ApiError> {
            let susp = guard
                .suspended_sessions()
                .iter()
                .find(|s| s.session.id == session_id)
                .cloned()
                .ok_or_else(|| {
                    ApiError::new(StatusCode::NOT_FOUND, "suspended session not found")
                })?;
            let ws = guard
                .find_workspace(susp.session.workspace_id)
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
            let target_nav_id = if guard
                .navigation_context(susp.session.navigation_context_id)
                .is_some()
            {
                susp.session.navigation_context_id
            } else {
                guard
                    .navigation_contexts()
                    .iter()
                    .find(|c| c.workspace_id() == ws.id())
                    .map(NavigationContext::id)
                    .ok_or_else(|| ApiError::internal("workspace has no navigation context"))?
            };
            Ok((susp, ws.root_path().to_owned(), target_nav_id))
        })
        .await??;

    let outcome = launch_and_register_recoverable(
        &app,
        susp.session,
        &ws_root,
        RestoreNavTarget::Existing(target_nav_id),
        None,
        true,
    )
    .await?;
    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
    Ok(Json(super::archives::ResumeSessionResponse {
        session_id: outcome.session_id,
        warning: outcome.warning,
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForkMode {
    Parallel,
    #[default]
    Checkpoint,
}

impl ForkMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Parallel => "parallel",
            Self::Checkpoint => "checkpoint",
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct ForkSessionRequest {
    pub name: Option<String>,
    pub mode: Option<ForkMode>,
    pub working_dir: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ForkSessionResponse {
    pub session_id: SessionId,
    pub acp_session_id: String,
    pub mode: &'static str,
    pub parent_suspended: bool,
}

struct ForkSourceSnapshot {
    is_live: bool,
    workspace_id: WorkspaceId,
    workspace_root: String,
    navigation_context_id: NavigationContextId,
    name: String,
    acp_cfg: AcpProfileConfig,
    working_dir: Option<String>,
    env: std::collections::HashMap<String, String>,
    label: Option<String>,
    mouse_mode: bool,
    notify_on: Vec<AttentionState>,
    resume_id: Option<String>,
    allowed_spawn_profiles: Vec<cockpit_core::ProfileId>,
    auto_approve_tools: Vec<String>,
    permission_role_ids: Vec<cockpit_core::RoleId>,
    effective_auto_approve_tools: Vec<String>,
    profile_id: Option<cockpit_core::ProfileId>,
}

pub async fn fork_session(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<ForkSessionRequest>,
) -> Result<(StatusCode, Json<ForkSessionResponse>), ApiError> {
    let source_id = SessionId(raw_id);
    let mode = req.mode.unwrap_or_default();
    let lock = app.session_lifecycle_lock(source_id);
    let _guard = lock.lock().await;

    let src = app
        .read_state_async(move |guard| -> Result<ForkSourceSnapshot, ApiError> {
            let (
                is_live,
                workspace_id,
                navigation_context_id,
                name,
                kind,
                acp,
                working_dir,
                env,
                label,
                mouse_mode,
                notify_on,
                resume_id,
                allowed_spawn_profiles,
                auto_approve_tools,
                permission_role_ids,
                profile_id,
            ) = if let Some(live) = guard.sessions().iter().find(|s| s.id == source_id) {
                (
                    true,
                    live.workspace_id,
                    live.navigation_context_id,
                    live.name.clone(),
                    live.kind,
                    live.acp.clone(),
                    live.working_dir.clone(),
                    live.env.clone(),
                    live.label.clone(),
                    live.mouse_mode,
                    live.notify_on.clone(),
                    live.resume_id.clone(),
                    live.allowed_spawn_profiles.clone(),
                    live.auto_approve_tools.clone(),
                    live.permission_role_ids.clone(),
                    live.profile_id,
                )
            } else if let Some(susp) = guard
                .suspended_sessions()
                .iter()
                .find(|s| s.session.id == source_id)
            {
                let s = &susp.session;
                (
                    false,
                    s.workspace_id,
                    s.navigation_context_id,
                    s.name.clone(),
                    s.kind,
                    s.acp.clone(),
                    s.working_dir.clone(),
                    s.env.clone(),
                    s.label.clone(),
                    s.mouse_mode,
                    s.notify_on.clone(),
                    s.resume_id.clone(),
                    s.allowed_spawn_profiles.clone(),
                    s.auto_approve_tools.clone(),
                    s.permission_role_ids.clone(),
                    s.profile_id,
                )
            } else {
                return Err(ApiError::new(StatusCode::NOT_FOUND, "session not found"));
            };
            if kind != SessionKind::Acp {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "only ACP sessions support forking",
                ));
            }
            let acp_cfg = acp.ok_or_else(|| {
                ApiError::new(StatusCode::BAD_REQUEST, "acp configuration is missing")
            })?;
            let ws = guard
                .find_workspace(workspace_id)
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
            let nav_id = if guard.navigation_context(navigation_context_id).is_some() {
                navigation_context_id
            } else {
                guard
                    .navigation_contexts()
                    .iter()
                    .find(|c| c.workspace_id() == ws.id())
                    .map(NavigationContext::id)
                    .ok_or_else(|| ApiError::internal("workspace has no navigation context"))?
            };
            let effective_auto_approve_tools =
                guard.effective_rules_for_role_ids(&permission_role_ids, &auto_approve_tools);
            Ok(ForkSourceSnapshot {
                is_live,
                workspace_id,
                workspace_root: ws.root_path().to_owned(),
                navigation_context_id: nav_id,
                name,
                acp_cfg,
                working_dir,
                env,
                label,
                mouse_mode,
                notify_on,
                resume_id,
                allowed_spawn_profiles,
                auto_approve_tools,
                permission_role_ids,
                effective_auto_approve_tools,
                profile_id,
            })
        })
        .await??;

    validate_acp_config(&src.acp_cfg)?;
    validate_env(&src.env)?;
    validate_acp_env(&src.env)?;

    if !app.acp.can_spawn_live().await {
        return Err(super::acp::map_acp_error(
            cockpit_acp::AcpError::LimitReached(cockpit_acp::MAX_LIVE_ACP_SESSIONS),
        ));
    }

    let mut _checkpoint_fork_guard = None;
    let live_acp_id = if src.is_live {
        if let Some(handle) = app.acp.get(source_id).await {
            let snap = handle.snapshot().await;
            if !snap.supports_fork_session {
                return Err(super::acp::map_acp_error(
                    cockpit_acp::AcpError::UnsupportedCapability("session/fork".to_owned()),
                ));
            }
            if mode == ForkMode::Checkpoint {
                let freeze_guard =
                    handle
                        .try_begin_checkpoint_fork()
                        .await
                        .map_err(|err| match err {
                            cockpit_acp::AcpError::Busy => ApiError::new(
                                StatusCode::CONFLICT,
                                "cannot checkpoint-fork while a prompt is in flight",
                            ),
                            other => super::acp::map_acp_error(other),
                        })?;
                _checkpoint_fork_guard = Some(freeze_guard);
            }
            handle.flush_transcript().await;
            let id = snap.acp_session_id;
            if id.trim().is_empty() {
                None
            } else {
                Some(id)
            }
        } else {
            None
        }
    } else {
        None
    };

    let source_acp_session_id = live_acp_id
        .or_else(|| src.resume_id.clone().filter(|s| !s.trim().is_empty()))
        .ok_or_else(|| ApiError::new(StatusCode::CONFLICT, "acp_session_id_not_available"))?;

    let target_name = match req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => {
            if custom.len() > 256 || custom.chars().any(char::is_control) {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "fork name must be at most 256 characters and contain no control characters",
                ));
            }
            custom.to_owned()
        }
        None => {
            let base: String = src
                .name
                .chars()
                .filter(|c| !c.is_control())
                .take(240)
                .collect();
            format!("{base} (fork)")
        }
    };

    let workspace_root_path = std::path::PathBuf::from(&src.workspace_root);
    let target_cwd = match req
        .working_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(src
            .working_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()))
    {
        Some(custom) => {
            if custom.len() > 4096 || custom.chars().any(char::is_control) {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "working directory path is invalid",
                ));
            }
            let raw_path = std::path::PathBuf::from(custom);
            let p = if raw_path.is_absolute() {
                raw_path
            } else {
                workspace_root_path.join(raw_path)
            };
            let canon = std::fs::canonicalize(&p).map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    format!("working directory '{}' does not exist", p.display()),
                )
            })?;
            if !canon.is_dir() {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    format!("working directory '{}' is not a directory", p.display()),
                ));
            }
            if let Ok(tdir) = std::fs::canonicalize(&app.transcripts_dir) {
                if canon.starts_with(&tdir) {
                    return Err(ApiError::new(
                        StatusCode::BAD_REQUEST,
                        "working directory cannot target cockpit internal state",
                    ));
                }
            }
            if let Some(state_dir) = app.store.path().parent() {
                if let Ok(sdir) = std::fs::canonicalize(state_dir) {
                    if canon.starts_with(&sdir) {
                        return Err(ApiError::new(
                            StatusCode::BAD_REQUEST,
                            "working directory cannot target cockpit internal state",
                        ));
                    }
                }
            }
            canon
        }
        None => workspace_root_path,
    };
    let target_cwd_str = target_cwd.to_string_lossy().into_owned();

    let new_session_id = SessionId::new();
    let transcripts_dir = app.transcripts_dir.clone();
    let src_name_for_marker = src.name.clone();
    let copy_res = tokio::task::spawn_blocking(move || {
        cockpit_acp::copy_transcript_with_fork_marker(
            &transcripts_dir,
            source_id,
            new_session_id,
            &src_name_for_marker,
        )
    })
    .await
    .map_err(|e| ApiError::internal(format!("transcript copy task failed: {e}")))?;
    let _ = copy_res.map_err(|e| ApiError::internal(format!("failed to copy transcript: {e}")))?;

    let mut env_for_launch = src.env.clone();
    crate::cap::strip_cockpit_env_keys(&mut env_for_launch);
    if let Some(sock_path) = app.cap.socket_path(new_session_id) {
        env_for_launch.insert(
            "COCKPIT_CAP_SOCKET".to_owned(),
            sock_path.to_string_lossy().into_owned(),
        );
    }
    let bound_cap_sock = if crate::cap::should_bind_cap_socket(0, &src.allowed_spawn_profiles) {
        match app.cap.bind_session(&app, new_session_id) {
            Ok(sock_path) => Some(sock_path),
            Err(err) => {
                tracing::warn!(session_id = ?new_session_id, error = %err, "failed to bind cap socket on fork");
                None
            }
        }
    } else {
        None
    };

    let start = match app
        .acp
        .fork_session(cockpit_acp::AcpSessionLaunch {
            session_id: new_session_id,
            config: src.acp_cfg.clone(),
            cwd: target_cwd,
            env: env_for_launch,
            resume_acp_session_id: None,
            fork_acp_session_id: Some(source_acp_session_id),
            auto_approve_tools: src.effective_auto_approve_tools,
        })
        .await
    {
        Ok(start) => start,
        Err(err) => {
            if bound_cap_sock.is_some() {
                app.cap.unbind_sessions(&[new_session_id]);
            }
            let _ = cockpit_acp::delete_transcript(&app.transcripts_dir, new_session_id);
            return Err(super::acp::map_acp_error(err));
        }
    };

    let new_acp_session_id = start.handle.snapshot().await.acp_session_id;
    let acp_id_for_save = new_acp_session_id.clone();
    let acp_cfg_for_save = src.acp_cfg;
    let label_for_save = src.label;
    let mouse_mode = src.mouse_mode;
    let notify_on_for_save = src.notify_on;
    let mut env_for_save = src.env;
    crate::cap::strip_cockpit_env_keys(&mut env_for_save);
    let allowed_for_save = src.allowed_spawn_profiles;
    let auto_approve_for_save = src.auto_approve_tools;
    let permission_role_ids_for_save = src.permission_role_ids;
    let profile_id_for_save = src.profile_id;
    let workspace_id = src.workspace_id;
    let nav_id = src.navigation_context_id;
    let rev_counter = app.auto_approve_rev.clone();
    let register_result = app
        .mutate_and_save_async(
            move |staged| -> Result<Option<(Vec<String>, u64)>, ApiError> {
                staged.register_acp_session_in_context(
                    new_session_id,
                    workspace_id,
                    nav_id,
                    target_name,
                    acp_cfg_for_save,
                )?;
                staged.set_session_options(new_session_id, label_for_save, mouse_mode)?;
                staged.set_session_notify_on(new_session_id, notify_on_for_save)?;
                staged.set_session_launch_metadata(
                    new_session_id,
                    Vec::new(),
                    Some(target_cwd_str),
                    env_for_save,
                    Some(acp_id_for_save),
                )?;
                staged.set_session_allowed_spawn_profiles(new_session_id, allowed_for_save)?;
                staged.set_session_auto_approve_tools(new_session_id, auto_approve_for_save)?;
                staged.set_session_permission_role_ids(
                    new_session_id,
                    permission_role_ids_for_save,
                )?;
                staged.set_session_profile_id(new_session_id, profile_id_for_save)?;
                staged.set_session_spawn_lineage(new_session_id, None, 0, None, None, None)?;
                let synced = staged
                    .effective_session_auto_approve_tools(new_session_id)
                    .map(|effective| {
                        let rev = rev_counter
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                            .saturating_add(1);
                        (effective, rev)
                    });
                Ok(synced)
            },
        )
        .await;
    match register_result {
        Ok(Some((effective, rev))) => {
            let _ = start
                .handle
                .set_auto_approve_tools_rev(effective, rev)
                .await;
        }
        Ok(None) => {}
        Err(err) => {
            if bound_cap_sock.is_some() {
                app.cap.unbind_sessions(&[new_session_id]);
            }
            start.handle.mark_transcript_deleted().await;
            let _ = app.acp.terminate_session(new_session_id).await;
            let _ = cockpit_acp::delete_transcript(&app.transcripts_dir, new_session_id);
            return Err(err.into());
        }
    }

    let mut parent_suspended = false;
    if mode == ForkMode::Checkpoint && src.is_live {
        app.cap.unbind_sessions(&[source_id]);
        crate::cap::cascade_stop_children(&app, source_id, false).await;
        let now = now_unix_secs();
        match app
            .mutate_and_save_async(move |guard| guard.suspend_session(source_id, now).map(|_| ()))
            .await
        {
            Ok(()) => {
                let _ = app.acp.terminate_session(source_id).await;
                app.cleanup_ephemeral_session_maps(&[source_id]);
                parent_suspended = true;
            }
            Err(err) => {
                tracing::warn!(
                    source_id = %source_id.0,
                    new_session_id = %new_session_id.0,
                    error = ?err,
                    "checkpoint fork created child but failed to suspend parent"
                );
            }
        }
    }

    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
    Ok((
        StatusCode::CREATED,
        Json(ForkSessionResponse {
            session_id: new_session_id,
            acp_session_id: new_acp_session_id,
            mode: mode.as_str(),
            parent_suspended,
        }),
    ))
}

#[derive(Serialize, Deserialize)]
pub struct SessionEnvBody {
    pub env: std::collections::HashMap<String, String>,
}

pub(crate) fn validate_env(
    env: &std::collections::HashMap<String, String>,
) -> Result<(), ApiError> {
    if env.len() > 64
        || env.iter().any(|(k, v)| {
            k.is_empty()
                || k.len() > 128
                || v.len() > 4096
                || k.contains('=')
                || k.contains('\0')
                || v.contains('\0')
        })
    {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid env bounds"));
    }
    Ok(())
}

pub(crate) fn validate_acp_env(
    env: &std::collections::HashMap<String, String>,
) -> Result<(), ApiError> {
    if env.keys().any(|k| cockpit_acp::is_denied_env_key(k.trim())) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "env contains denied key for acp session",
        ));
    }
    Ok(())
}

pub async fn get_session_env(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<Json<SessionEnvBody>, ApiError> {
    let session_id = SessionId(raw_id);
    let live = app
        .read_state_async(move |guard| {
            guard
                .sessions()
                .iter()
                .find(|s| s.id == session_id)
                .map(|s| s.env.clone())
                .or_else(|| {
                    guard
                        .suspended_sessions()
                        .iter()
                        .find(|s| s.session.id == session_id)
                        .map(|s| s.session.env.clone())
                })
        })
        .await?;
    if let Some(env) = live {
        return Ok(Json(SessionEnvBody { env }));
    }

    let archives = Arc::clone(&app.archives);
    let archived = tokio::task::spawn_blocking(move || {
        archives
            .lock()
            .ok()
            .and_then(|a| a.get(session_id).map(|e| e.session.env.clone()))
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?;
    archived
        .map(|env| Json(SessionEnvBody { env }))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "session not found"))
}

pub async fn put_session_env(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(mut body): Json<SessionEnvBody>,
) -> Result<StatusCode, ApiError> {
    validate_env(&body.env)?;
    crate::cap::strip_cockpit_env_keys(&mut body.env);
    let session_id = SessionId(raw_id);
    let lock = app.session_lifecycle_lock(session_id);
    let _lifecycle = lock.lock().await;
    let state_kind = app
        .read_state_async(move |guard| {
            guard
                .sessions()
                .iter()
                .find(|s| s.id == session_id)
                .map(|s| s.kind)
                .or_else(|| {
                    guard
                        .suspended_sessions()
                        .iter()
                        .find(|s| s.session.id == session_id)
                        .map(|s| s.session.kind)
                })
                .or_else(|| {
                    guard
                        .recoverable_sessions()
                        .iter()
                        .find(|s| s.id == session_id)
                        .map(|s| s.kind)
                })
        })
        .await?;
    if state_kind == Some(SessionKind::Acp) {
        validate_acp_env(&body.env)?;
    }
    let env = body.env.clone();
    match app
        .mutate_and_save_async(move |guard| guard.set_session_env(session_id, env))
        .await
    {
        Ok(()) => {
            app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
            return Ok(StatusCode::NO_CONTENT);
        }
        Err(e) => {
            let err: ApiError = e.into();
            if err.status != StatusCode::NOT_FOUND {
                return Err(err);
            }
        }
    }

    let archives = Arc::clone(&app.archives);
    let env = body.env;
    let found = tokio::task::spawn_blocking(move || {
        archives
            .lock()
            .map_err(|_| std::io::Error::other("archive lock poisoned"))
            .and_then(|mut a| {
                let is_acp = a
                    .get(session_id)
                    .is_some_and(|e| e.session.kind == SessionKind::Acp);
                if is_acp && env.keys().any(|k| cockpit_acp::is_denied_env_key(k.trim())) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "env contains denied key for acp session",
                    ));
                }
                a.set_env(session_id, env)
            })
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?
    .map_err(|e| {
        if e.kind() == std::io::ErrorKind::InvalidInput {
            ApiError::new(StatusCode::BAD_REQUEST, e.to_string())
        } else {
            ApiError::internal(e.to_string())
        }
    })?;
    if !found {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "session not found"));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn restart_session(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<Json<super::archives::ResumeSessionResponse>, ApiError> {
    suspend_session(State(Arc::clone(&app)), AxumPath(raw_id)).await?;
    resume_session(State(app), AxumPath(raw_id)).await
}

pub async fn archive_session(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let session_id = SessionId(raw_id);
    let lock = app.session_lifecycle_lock(session_id);
    let _guard = lock.lock().await;
    let live_kind = app
        .read_state_async(move |guard| {
            guard
                .sessions()
                .iter()
                .find(|s| s.id == session_id)
                .map(|s| s.kind)
        })
        .await?;
    if live_kind == Some(SessionKind::Tmux) {
        sync_probe_live_session(&app, session_id).await;
    }

    let (archived, was_live) = app
        .read_state_async(move |guard| -> Result<_, ApiError> {
            let now = now_unix_secs();
            if let Some(meta) = guard.sessions().iter().find(|s| s.id == session_id) {
                let ws_name = guard
                    .find_workspace(meta.workspace_id)
                    .map_or_else(|| "Workspace".to_owned(), |w| w.name().to_owned());
                let nav_name = guard
                    .navigation_context(meta.navigation_context_id)
                    .map(|c| c.name().to_owned());
                return Ok((
                    ArchivedSession {
                        session: RecoverableSession::from(meta),
                        workspace_name: ws_name,
                        navigation_context_name: nav_name,
                        archived_at: now,
                        archived_from: ArchivedFrom::Live,
                    },
                    true,
                ));
            }
            if let Some(susp) = guard
                .suspended_sessions()
                .iter()
                .find(|s| s.session.id == session_id)
            {
                let ws_name = guard
                    .find_workspace(susp.session.workspace_id)
                    .map_or_else(|| "Workspace".to_owned(), |w| w.name().to_owned());
                let nav_name = guard
                    .navigation_context(susp.session.navigation_context_id)
                    .map(|c| c.name().to_owned());
                return Ok((
                    ArchivedSession {
                        session: susp.session.clone(),
                        workspace_name: ws_name,
                        navigation_context_name: nav_name,
                        archived_at: now,
                        archived_from: ArchivedFrom::Suspended,
                    },
                    false,
                ));
            }
            Err(ApiError::new(StatusCode::NOT_FOUND, "session not found"))
        })
        .await??;

    let ws_id = archived.session.workspace_id;
    let nav_id = archived.session.navigation_context_id;
    let archives_add = Arc::clone(&app.archives);
    let evicted = tokio::task::spawn_blocking(move || {
        let mut guard = archives_add
            .lock()
            .map_err(|_| ApiError::internal("archive lock poisoned"))?;
        guard
            .add(archived)
            .map_err(|e| ApiError::internal(format!("failed to persist archive: {e}")))
    })
    .await
    .map_err(|_| ApiError::internal("archive persist task failed"))??;
    for entry in evicted {
        if entry.session.kind == SessionKind::Acp {
            let _ = cockpit_acp::delete_transcript(&app.transcripts_dir, entry.session.id);
        }
    }

    let state_res = app
        .mutate_and_save_async(move |guard| -> Result<(), DomainError> {
            if was_live {
                guard.remove_session(session_id)?;
            } else {
                let _ = guard.remove_suspended_session(session_id);
            }
            guard.gc_empty_context_if_unused(nav_id);
            Ok(())
        })
        .await;
    if let Err(err) = state_res {
        let archives_rb = Arc::clone(&app.archives);
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(mut guard) = archives_rb.lock() {
                let _ = guard.remove(session_id);
            }
        })
        .await;
        return Err(err.into());
    }

    if was_live {
        app.cap.unbind_sessions(&[session_id]);
        crate::cap::cascade_stop_children(&app, session_id, true).await;
        if live_kind == Some(SessionKind::Acp) {
            let _ = app.acp.terminate_session(session_id).await;
        } else {
            let _ = app
                .with_runtime_async(move |rt| {
                    let _ = rt.terminate_session(session_id);
                    Ok::<_, std::convert::Infallible>(())
                })
                .await;
        }
        app.cleanup_ephemeral_session_maps(&[session_id]);
    }

    let cache_root = app.whiteboard_cache_dir.clone();
    let app_lock = Arc::clone(&app);
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(_guard) = app_lock.whiteboard_lock.lock() {
            crate::whiteboard::delete_session_board(&cache_root, ws_id, session_id);
        }
    })
    .await;

    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct DiscardRecoveryRequest {
    pub session_ids: Option<Vec<Uuid>>,
}

pub async fn discard_recoverable_sessions(
    State(app): State<Arc<AppState>>,
    Json(req): Json<DiscardRecoveryRequest>,
) -> Result<StatusCode, ApiError> {
    let ids: Option<Vec<SessionId>> = req
        .session_ids
        .map(|list| list.into_iter().map(SessionId).collect());
    let discarded: Vec<(WorkspaceId, SessionId)> = app
        .mutate_and_save_async(
            move |guard| -> Result<Vec<(WorkspaceId, SessionId)>, ApiError> {
                let targets: Vec<(WorkspaceId, SessionId)> = guard
                    .recoverable_sessions()
                    .iter()
                    .filter(|r| ids.as_ref().is_none_or(|list| list.contains(&r.id)))
                    .map(|r| (r.workspace_id, r.id))
                    .collect();
                guard.discard_recoverable_sessions(ids.as_deref());
                Ok(targets)
            },
        )
        .await?;
    if !discarded.is_empty() {
        for (_, sid) in &discarded {
            let _ = cockpit_acp::delete_transcript(&app.transcripts_dir, *sid);
        }
        let cache_root = app.whiteboard_cache_dir.clone();
        let app_lock = Arc::clone(&app);
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(_guard) = app_lock.whiteboard_lock.lock() {
                for (ws_id, sid) in discarded {
                    crate::whiteboard::delete_session_board(&cache_root, ws_id, sid);
                }
            }
        })
        .await;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct SessionImagePasteRequest {
    pub supports_image_paste: bool,
    pub image_paste_mode: Option<ImagePasteMode>,
}

pub async fn update_session_image_paste(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<SessionImagePasteRequest>,
) -> Result<StatusCode, ApiError> {
    let session_id = SessionId(raw_id);
    app.mutate_and_save_async(move |guard| {
        let current_mode = guard
            .sessions()
            .iter()
            .find(|s| s.id == session_id)
            .map(|s| s.image_paste_mode)
            .unwrap_or(ImagePasteMode::Auto);
        guard.set_session_image_paste(
            session_id,
            req.supports_image_paste,
            req.image_paste_mode.unwrap_or(current_mode),
        )
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn dismiss_session_warning(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let session_id = SessionId(raw_id);
    if let Ok(mut warnings) = app.restore_warnings.lock() {
        warnings.remove(&session_id);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct SessionInputRequest {
    pub text: Option<String>,
    pub key: Option<String>,
    pub press_enter: Option<bool>,
}

async fn ensure_tmux_session(app: &Arc<AppState>, session_id: SessionId) -> Result<(), ApiError> {
    let kind = app
        .read_state_async(move |guard| {
            guard
                .sessions()
                .iter()
                .find(|s| s.id == session_id)
                .map(|s| s.kind)
        })
        .await?;
    if kind == Some(SessionKind::Acp) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "endpoint only applies to tmux sessions",
        ));
    }
    Ok(())
}

pub async fn send_session_input(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<SessionInputRequest>,
) -> Result<StatusCode, ApiError> {
    let session_id = SessionId(raw_id);
    ensure_tmux_session(&app, session_id).await?;
    app.with_runtime_async(move |rt| -> Result<(), ApiError> {
        if let Some(text) = &req.text {
            if !text.is_empty() {
                rt.send_literal(session_id, text)
                    .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
            }
        }
        if req.press_enter.unwrap_or(false) {
            rt.send_key(session_id, "Enter")
                .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
        }
        if let Some(key) = &req.key {
            rt.send_key(session_id, key)
                .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
        }
        Ok(())
    })
    .await?;

    let _ = app
        .update_session_attention_async(session_id, AttentionState::Working)
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct ScrollbackQuery {
    pub lines: Option<u32>,
}

#[derive(Serialize)]
pub struct ScrollbackResponse {
    pub content: String,
}

/// Captures up to 2,000 lines of plain-text tmux scrollback for 60fps native mobile reading & copy.
pub async fn get_session_scrollback(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Query(query): Query<ScrollbackQuery>,
) -> Result<Json<ScrollbackResponse>, ApiError> {
    let session_id = SessionId(raw_id);
    ensure_tmux_session(&app, session_id).await?;
    let lines = query.lines.unwrap_or(1000).clamp(1, 2000);
    let content = app
        .with_runtime_async(move |rt| {
            rt.capture_pane(session_id, lines)
                .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))
        })
        .await?;
    Ok(Json(ScrollbackResponse { content }))
}

#[derive(Deserialize)]
pub struct WsQuery {
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    #[serde(default)]
    pub claim: bool,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsControlFrame {
    Resize {
        cols: u16,
        rows: u16,
        #[serde(default)]
        claim: bool,
    },
    Scroll {
        lines: i32,
    },
    ExitScroll,
    Ping,
}

pub async fn session_ws(
    channel: Option<Extension<crate::state::IngressChannel>>,
    lan_revoke: Option<Extension<crate::state::LanRevokeRx>>,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Query(query): Query<WsQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let session_id = SessionId(raw_id);
    ensure_tmux_session(&app, session_id).await?;
    let cols = query.cols.unwrap_or(120).clamp(20, 400);
    let rows = query.rows.unwrap_or(40).clamp(8, 200);
    let geometry = ViewportGeometry::new(cols, rows)?;
    let claim = query.claim;
    let lan_revoke_rx = if matches!(
        channel,
        Some(Extension(crate::state::IngressChannel::HomeLan))
    ) {
        let rx = lan_revoke
            .map(|Extension(r)| r.0)
            .unwrap_or_else(|| app.lan_session_epoch.subscribe());
        if rx.has_changed().unwrap_or(true) || app.auth_snapshot().lan_auth.is_none() {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "LAN session revoked",
            ));
        }
        Some(rx)
    } else {
        None
    };
    Ok(ws.max_message_size(256 * 1024).on_upgrade(move |socket| {
        handle_session_ws(socket, app, session_id, geometry, claim, lan_revoke_rx)
    }))
}

fn maybe_mark_ws_working(
    app: &Arc<AppState>,
    session_id: SessionId,
    last_input_mark: &mut Option<tokio::time::Instant>,
) {
    let now = tokio::time::Instant::now();
    if let Some(prev) = *last_input_mark {
        if now.duration_since(prev) < std::time::Duration::from_secs(2) {
            return;
        }
    }
    *last_input_mark = Some(now);
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let is_idle = app
            .read_state_async(move |guard| {
                guard
                    .sessions()
                    .iter()
                    .find(|s| s.id == session_id)
                    .is_some_and(|s| s.attention == AttentionState::Idle)
            })
            .await
            .unwrap_or(false);
        if is_idle {
            let _ = app
                .update_session_attention_async(session_id, AttentionState::Working)
                .await;
        }
    });
}

fn spawn_pty_reader(
    pty: &mut cockpit_session::AttachedPty,
) -> Option<(
    tokio::sync::mpsc::Receiver<Vec<u8>>,
    tokio::task::JoinHandle<()>,
)> {
    let mut reader = pty.take_reader()?;
    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(128);
    let reader_task = tokio::task::spawn_blocking(move || {
        let mut buf = [0_u8; 4096];
        loop {
            match std::io::Read::read(&mut reader, &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Some(slice) = buf.get(..n) {
                        if tx.blocking_send(slice.to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });
    Some((rx, reader_task))
}

async fn handle_session_ws(
    socket: WebSocket,
    app: Arc<AppState>,
    session_id: SessionId,
    initial_geometry: ViewportGeometry,
    claim: bool,
    mut lan_revoke_rx: Option<tokio::sync::watch::Receiver<u64>>,
) {
    if lan_revoke_rx
        .as_ref()
        .is_some_and(|r| r.has_changed().unwrap_or(true))
    {
        return;
    }
    let client_id = ClientId::new();
    // Respect an existing ViewportLease holder BEFORE attaching unless ?claim=1 is requested.
    let (attach_geometry, should_resize_tmux) = if let Ok(mut leases) = app.leases.lock() {
        let lease = leases
            .entry(session_id)
            .or_insert_with(|| ViewportLease::new(initial_geometry));
        if claim || lease.holder().is_none() {
            lease.claim(client_id);
            let _ = lease.authorize_resize(client_id, initial_geometry);
            (initial_geometry, true)
        } else {
            (lease.geometry(), false)
        }
    } else {
        (initial_geometry, false)
    };
    let resized_tmux = if should_resize_tmux {
        matches!(
            app.with_runtime_async(move |rt| rt.resize_session(session_id, attach_geometry))
                .await,
            Ok(true)
        )
    } else {
        false
    };

    let release_lease = |app_ref: &AppState| {
        if let Ok(mut leases) = app_ref.leases.lock() {
            if let Some(lease) = leases.get_mut(&session_id) {
                lease.release(client_id);
            }
        }
    };

    let attached = match app
        .with_runtime_async(move |rt| rt.attach_pty(session_id, attach_geometry))
        .await
    {
        Ok(pty) => Ok(pty),
        Err(crate::state::RuntimeTaskError::Action(err)) => Err(err),
        Err(_) => {
            release_lease(&app);
            return;
        }
    };

    let (mut sender, mut receiver) = socket.split();

    let mut pty = match attached {
        Ok(pty) => pty,
        Err(err) => {
            release_lease(&app);
            let still_alive = is_session_alive_in_tmux(&app, session_id).await;
            if !still_alive {
                let now_secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let _ = crate::monitor::reconcile_exited_session(&app, session_id, now_secs).await;
                let _ = sender
                    .send(Message::Close(Some(CloseFrame {
                        code: 4000,
                        reason: "session_exited".into(),
                    })))
                    .await;
                return;
            }
            let _ = sender
                .send(Message::Text(
                    format!("\r\n[cockpit: failed to attach tmux session: {err}]\r\n").into(),
                ))
                .await;
            let _ = sender.close().await;
            return;
        }
    };

    let Some((mut rx, reader_task)) = spawn_pty_reader(&mut pty) else {
        release_lease(&app);
        return;
    };

    let mut coalescer = crate::api::vt_coalescer::VtBurstCoalescer::new(
        attach_geometry.cols(),
        attach_geometry.rows(),
    );
    if resized_tmux {
        coalescer.arm_post_resize();
    }
    let mut last_pty_geom = attach_geometry;

    let mut pty_eof = false;
    let mut last_input_mark: Option<tokio::time::Instant> = None;
    let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(20));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat.tick().await; // consume immediate first tick
    let mut coalesce_tick = tokio::time::interval(std::time::Duration::from_millis(33));
    coalesce_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let revoked_during_setup = lan_revoke_rx
        .as_ref()
        .is_some_and(|r| r.has_changed().unwrap_or(true));

    if !revoked_during_setup {
        loop {
            tokio::select! {
                    _ = async {
                        match &mut lan_revoke_rx {
                            Some(rx) => {
                                let _ = rx.changed().await;
                            }
                            None => std::future::pending::<()>().await,
                        }
                    } => {
                        break;
                    }
                    _ = heartbeat.tick() => {
                    if sender.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
                _ = coalesce_tick.tick(), if coalescer.is_coalescing() => {
                    if let Some(frame) = coalescer.tick(std::time::Instant::now()) {
                        if sender.send(Message::Binary(frame.into())).await.is_err() {
                            break;
                        }
                    }
                }
                chunk = rx.recv() => {
                    let Some(mut bytes) = chunk else {
                        pty_eof = true;
                        break;
                    };
                    // Coalesce immediately-ready PTY chunks (up to 128 KiB) before feeding VtBurstCoalescer.
                    while bytes.len() < 128 * 1024 {
                        match rx.try_recv() {
                            Ok(more) => bytes.extend_from_slice(&more),
                            Err(_) => break,
                        }
                    }
                    if let Some(out) = coalescer.ingest(&bytes, std::time::Instant::now()) {
                        if sender.send(Message::Binary(out.into())).await.is_err() {
                            break;
                        }
                    }
                }
                incoming = receiver.next() => {
                    let Some(Ok(msg)) = incoming else {
                        break;
                    };
                    match msg {
                        Message::Text(text) => {
                            let s: &str = &text;
                            if s.starts_with('{') {
                                match serde_json::from_str::<WsControlFrame>(s) {
                                    Ok(WsControlFrame::Ping) => {
                                        if sender
                                            .send(Message::Text(r#"{"type":"pong"}"#.into()))
                                            .await
                                            .is_err()
                                        {
                                            break;
                                        }
                                        continue;
                                    }
                                    Ok(WsControlFrame::Resize { cols, rows, claim }) => {
                                        if let Ok(geom) = ViewportGeometry::new(cols, rows) {
                                            let (allowed, window_changed) =
                                                if let Ok(mut leases) = app.leases.lock() {
                                                    let lease = leases
                                                        .entry(session_id)
                                                        .or_insert_with(|| ViewportLease::new(geom));
                                                    let prev_geom = lease.geometry();
                                                    if claim || lease.holder().is_none() {
                                                        lease.claim(client_id);
                                                    }
                                                    let ok = lease.authorize_resize(client_id, geom).is_ok();
                                                    (ok, ok && prev_geom != geom)
                                                } else {
                                                    (false, false)
                                                };
                                            if allowed && geom != last_pty_geom {
                                                let _ = pty.resize(geom);
                                                last_pty_geom = geom;
                                                coalescer.resize(geom.cols(), geom.rows());
                                            }
                                            if window_changed {
                                                let _ = app
                                                    .with_runtime_async(move |rt| {
                                                        rt.resize_session(session_id, geom)
                                                    })
                                                    .await;
                                            }
                                        }
                                        continue;
                                    }
                                    Ok(WsControlFrame::Scroll { lines }) => {
                                        let _ = app
                                            .with_runtime_async(move |rt| {
                                                rt.scroll_history(session_id, lines)
                                            })
                                            .await;
                                        continue;
                                    }
                                    Ok(WsControlFrame::ExitScroll) => {
                                        let _ = app
                                            .with_runtime_async(move |rt| {
                                                rt.exit_copy_mode(session_id)
                                            })
                                            .await;
                                        continue;
                                    }
                                    Err(_) => {}
                                }
                            }
                            if let Ok(mut leases) = app.leases.lock() {
                                if let Some(lease) = leases.get_mut(&session_id) {
                                    lease.claim(client_id);
                                }
                            }
                            if pty.write_all(s.as_bytes()).is_err() {
                                break;
                            }
                            maybe_mark_ws_working(&app, session_id, &mut last_input_mark);
                        }
                        Message::Binary(bytes) => {
                            if pty.write_all(&bytes).is_err() {
                                break;
                            }
                            maybe_mark_ws_working(&app, session_id, &mut last_input_mark);
                        }
                        Message::Close(_) => break,
                        Message::Ping(_) | Message::Pong(_) => {}
                    }
                }
            }
        }
    }

    if let Ok(mut leases) = app.leases.lock() {
        if let Some(lease) = leases.get_mut(&session_id) {
            lease.release(client_id);
        }
    }
    drop(pty);
    reader_task.abort();

    if pty_eof {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if !is_session_alive_in_tmux(&app, session_id).await {
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let _ = crate::monitor::reconcile_exited_session(&app, session_id, now_secs).await;
            let _ = sender
                .send(Message::Close(Some(CloseFrame {
                    code: 4000,
                    reason: "session_exited".into(),
                })))
                .await;
            let _ = sender.close().await;
        }
    }
}

async fn is_session_alive_in_tmux(app: &AppState, session_id: SessionId) -> bool {
    let target = session_id.tmux_name();
    app.with_runtime_async(move |rt| {
        Ok::<_, std::convert::Infallible>(match rt.list_live_sessions() {
            Ok(list) => list.iter().any(|s| s.tmux_name == target && !s.pane_dead),
            Err(_) => true,
        })
    })
    .await
    .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::validate_env;
    use std::collections::HashMap;

    #[test]
    fn validate_env_enforces_bounds_and_key_rules() {
        let mut valid = HashMap::new();
        valid.insert("AGY_CLI_AUTO_COMPACT_OVERRIDE".to_owned(), "80k".to_owned());
        assert!(validate_env(&valid).is_ok());

        let mut too_many = HashMap::new();
        for i in 0..65 {
            too_many.insert(format!("K{i}"), "v".to_owned());
        }
        assert!(validate_env(&too_many).is_err());

        let mut empty_key = HashMap::new();
        empty_key.insert(String::new(), "v".to_owned());
        assert!(validate_env(&empty_key).is_err());

        let mut eq_key = HashMap::new();
        eq_key.insert("A=B".to_owned(), "v".to_owned());
        assert!(validate_env(&eq_key).is_err());

        let mut nul_key = HashMap::new();
        nul_key.insert("A\0B".to_owned(), "v".to_owned());
        assert!(validate_env(&nul_key).is_err());

        let mut long_key = HashMap::new();
        long_key.insert("K".repeat(129), "v".to_owned());
        assert!(validate_env(&long_key).is_err());

        let mut long_val = HashMap::new();
        long_val.insert("K".to_owned(), "V".repeat(4097));
        assert!(validate_env(&long_val).is_err());
    }
}
