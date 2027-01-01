//! Session profile preset CRUD handlers.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::Json;
use cockpit_core::{
    dedup_role_ids, default_notify_on, AcpProfileConfig, AgentBehavior, AttentionState,
    DomainError, ImagePasteMode, ProfileId, RoleId, SessionKind, SessionProfile,
};
use serde::Deserialize;
use uuid::Uuid;

use super::ApiError;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct ProfilePayloadRequest {
    pub name: String,
    pub icon: Option<String>,
    #[serde(default)]
    pub kind: SessionKind,
    #[serde(default)]
    pub acp: Option<AcpProfileConfig>,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub default_dir: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    pub mouse_mode: Option<bool>,
    pub supports_image_paste: Option<bool>,
    pub image_paste_mode: Option<ImagePasteMode>,
    pub agent: Option<AgentBehavior>,
    pub notify_on: Option<Vec<AttentionState>>,
    #[serde(default)]
    pub allowed_spawn_profiles: Vec<ProfileId>,
    #[serde(default)]
    pub auto_approve_tools: Vec<String>,
    #[serde(default)]
    pub permission_role_ids: Vec<RoleId>,
}

fn build_profile(id: ProfileId, req: ProfilePayloadRequest) -> Result<SessionProfile, ApiError> {
    let trimmed = req.name.trim();
    if trimmed.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "profile name must not be empty",
        ));
    }
    let icon = req
        .icon
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "⚡".to_owned());
    let default_dir = req
        .default_dir
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if req.kind == SessionKind::Acp && !req.args.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "top-level args are not supported for ACP sessions",
        ));
    }
    let args = req
        .args
        .into_iter()
        .map(|a| a.trim().to_owned())
        .filter(|a| !a.is_empty())
        .collect();
    let agent = req.agent.unwrap_or_default();
    crate::api::sessions::validate_agent_behavior(&agent)?;
    crate::api::sessions::validate_env(&req.env)?;
    let acp = if req.kind == SessionKind::Acp {
        crate::api::sessions::validate_acp_env(&req.env)?;
        let cfg = req.acp.ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "acp configuration is required for ACP profiles",
            )
        })?;
        crate::api::sessions::validate_acp_config(&cfg)?;
        Some(cfg)
    } else {
        None
    };
    let command = if req.kind == SessionKind::Acp {
        String::new()
    } else {
        req.command.trim().to_owned()
    };
    let notify_on =
        crate::api::sessions::normalize_notify_on(req.notify_on.unwrap_or_else(default_notify_on))?;
    let mut allowed_spawn_profiles = Vec::new();
    for pid in req.allowed_spawn_profiles {
        if !allowed_spawn_profiles.contains(&pid) {
            allowed_spawn_profiles.push(pid);
        }
    }
    let auto_approve_tools = cockpit_core::normalize_auto_approve_tools(req.auto_approve_tools);
    let permission_role_ids = dedup_role_ids(req.permission_role_ids);
    Ok(SessionProfile {
        id,
        name: trimmed.to_owned(),
        icon,
        kind: req.kind,
        acp,
        command,
        args,
        default_dir,
        env: req.env,
        mouse_mode: req.mouse_mode.unwrap_or(true),
        supports_image_paste: req.supports_image_paste.unwrap_or(false),
        image_paste_mode: req.image_paste_mode.unwrap_or(ImagePasteMode::Auto),
        agent,
        notify_on,
        allowed_spawn_profiles,
        auto_approve_tools,
        permission_role_ids,
    })
}

pub async fn create_profile(
    State(app): State<Arc<AppState>>,
    Json(req): Json<ProfilePayloadRequest>,
) -> Result<(StatusCode, Json<SessionProfile>), ApiError> {
    let profile = build_profile(ProfileId::new(), req)?;
    let saved = profile.clone();
    app.mutate_and_save_async(move |guard| -> Result<(), ApiError> {
        for rid in &saved.permission_role_ids {
            if guard.permission_role(*rid).is_none() {
                return Err(DomainError::PermissionRoleNotFound { role: *rid }.into());
            }
        }
        guard.add_profile(saved);
        Ok(())
    })
    .await?;
    Ok((StatusCode::CREATED, Json(profile)))
}

pub async fn update_profile(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<ProfilePayloadRequest>,
) -> Result<Json<SessionProfile>, ApiError> {
    let profile = build_profile(ProfileId(raw_id), req)?;
    let saved = profile.clone();
    app.mutate_and_save_async(move |guard| -> Result<(), ApiError> {
        for rid in &saved.permission_role_ids {
            if guard.permission_role(*rid).is_none() {
                return Err(DomainError::PermissionRoleNotFound { role: *rid }.into());
            }
        }
        if !guard.update_profile(saved) {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "profile not found"));
        }
        Ok(())
    })
    .await?;
    Ok(Json(profile))
}

pub async fn delete_profile(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    app.mutate_and_save_async(move |guard| {
        if !guard.remove_profile(ProfileId(raw_id)) {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "profile not found"));
        }
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
