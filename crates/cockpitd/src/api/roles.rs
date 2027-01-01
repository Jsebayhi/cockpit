use std::sync::Arc;

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::Json;
use cockpit_core::{PermissionRole, RoleId, RoleUsageCounts, SessionId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::ApiError;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct PermissionRolePayloadRequest {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub rules: Vec<String>,
}

#[derive(Serialize)]
pub struct PermissionRoleView {
    #[serde(flatten)]
    pub role: PermissionRole,
    pub usage: RoleUsageCounts,
}

fn validate_role_payload(
    id: RoleId,
    req: PermissionRolePayloadRequest,
) -> Result<PermissionRole, ApiError> {
    let name = req.name.trim();
    if name.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "permission role name must not be empty",
        ));
    }
    if name.chars().count() > 80 || name.chars().any(char::is_control) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "permission role name must be at most 80 characters without control characters",
        ));
    }
    let description = req
        .description
        .map(|d| d.trim().to_owned())
        .filter(|d| !d.is_empty());
    if let Some(ref desc) = description {
        if desc.chars().count() > 280 || desc.chars().any(char::is_control) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "permission role description must be at most 280 characters without control characters",
            ));
        }
    }
    if req.rules.len() > 256 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "permission role rules exceed maximum of 256 entries",
        ));
    }
    Ok(PermissionRole {
        id,
        name: name.to_owned(),
        description,
        rules: req.rules,
    })
}

pub(crate) type RuleUpdate = (SessionId, Vec<String>, u64);

pub(crate) async fn propagate_effective_rules(app: &Arc<AppState>, updates: Vec<RuleUpdate>) {
    for (sid, effective, rev) in updates {
        if let Some(handle) = app.acp.get(sid).await {
            let _ = handle.set_auto_approve_tools_rev(effective, rev).await;
        }
    }
}

pub async fn list_permission_roles(
    State(app): State<Arc<AppState>>,
) -> Result<Json<Vec<PermissionRoleView>>, ApiError> {
    let roles = app
        .read_state_async(|guard| {
            guard
                .permission_roles()
                .iter()
                .map(|role| PermissionRoleView {
                    role: role.clone(),
                    usage: guard.role_usage_counts(role.id),
                })
                .collect()
        })
        .await?;
    Ok(Json(roles))
}

pub async fn create_permission_role(
    State(app): State<Arc<AppState>>,
    Json(req): Json<PermissionRolePayloadRequest>,
) -> Result<(StatusCode, Json<PermissionRole>), ApiError> {
    let role = validate_role_payload(RoleId::new(), req)?;
    let role_for_save = role.clone();
    let saved = app
        .mutate_and_save_async(move |guard| -> Result<PermissionRole, ApiError> {
            let id = guard.create_permission_role(role_for_save)?;
            guard
                .permission_role(id)
                .cloned()
                .ok_or_else(|| ApiError::internal("created permission role missing"))
        })
        .await?;
    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
    Ok((StatusCode::CREATED, Json(saved)))
}

pub async fn update_permission_role(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<PermissionRolePayloadRequest>,
) -> Result<Json<PermissionRole>, ApiError> {
    let role_id = RoleId(raw_id);
    let role = validate_role_payload(role_id, req)?;
    let rev_counter = app.auto_approve_rev.clone();
    let (saved, updates) = app
        .mutate_and_save_async(
            move |guard| -> Result<(PermissionRole, Vec<RuleUpdate>), ApiError> {
                let affected = guard.update_permission_role(role)?;
                let saved = guard
                    .permission_role(role_id)
                    .cloned()
                    .ok_or_else(|| ApiError::internal("updated permission role missing"))?;
                let mut updates = Vec::with_capacity(affected.len());
                for sid in affected {
                    if let Some(effective) = guard.effective_session_auto_approve_tools(sid) {
                        let rev = rev_counter
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                            .saturating_add(1);
                        updates.push((sid, effective, rev));
                    }
                }
                Ok((saved, updates))
            },
        )
        .await?;
    propagate_effective_rules(&app, updates).await;
    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
    Ok(Json(saved))
}

pub async fn delete_permission_role(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    let role_id = RoleId(raw_id);
    let rev_counter = app.auto_approve_rev.clone();
    let updates = app
        .mutate_and_save_async(move |guard| -> Result<Vec<RuleUpdate>, ApiError> {
            let affected = guard.delete_permission_role(role_id)?;
            let mut updates = Vec::with_capacity(affected.len());
            for sid in affected {
                if let Some(effective) = guard.effective_session_auto_approve_tools(sid) {
                    let rev = rev_counter
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                        .saturating_add(1);
                    updates.push((sid, effective, rev));
                }
            }
            Ok(updates)
        })
        .await?;
    propagate_effective_rules(&app, updates).await;
    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
    Ok(StatusCode::NO_CONTENT)
}
