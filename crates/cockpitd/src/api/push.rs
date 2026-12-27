//! Web Push VAPID key and subscription management handlers.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};

use super::ApiError;
use crate::push::{PushDispatchSummary, PushSubscription};
use crate::state::AppState;

#[derive(Serialize)]
pub struct VapidKeyResponse {
    pub public_key: String,
    pub subscribed_count: usize,
}

pub async fn get_vapid_key(
    State(app): State<Arc<AppState>>,
) -> Result<Json<VapidKeyResponse>, ApiError> {
    let guard = app
        .push
        .lock()
        .map_err(|_| ApiError::internal("push lock poisoned"))?;
    Ok(Json(VapidKeyResponse {
        public_key: guard.public_key_b64url().to_owned(),
        subscribed_count: guard.subscribed_count(),
    }))
}

pub async fn subscribe_push(
    State(app): State<Arc<AppState>>,
    Json(sub): Json<PushSubscription>,
) -> Result<StatusCode, ApiError> {
    let push = Arc::clone(&app.push);
    tokio::task::spawn_blocking(move || {
        let mut guard = push
            .lock()
            .map_err(|_| ApiError::internal("push lock poisoned"))?;
        guard
            .subscribe(sub)
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))
    })
    .await
    .map_err(|_| ApiError::internal("push task failed"))??;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct UnsubscribePushRequest {
    pub endpoint: String,
}

pub async fn unsubscribe_push(
    State(app): State<Arc<AppState>>,
    Json(req): Json<UnsubscribePushRequest>,
) -> Result<StatusCode, ApiError> {
    let push = Arc::clone(&app.push);
    tokio::task::spawn_blocking(move || {
        let mut guard = push
            .lock()
            .map_err(|_| ApiError::internal("push lock poisoned"))?;
        let _ = guard.unsubscribe(&req.endpoint);
        Ok::<_, ApiError>(())
    })
    .await
    .map_err(|_| ApiError::internal("push task failed"))??;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn test_push(
    State(app): State<Arc<AppState>>,
) -> Result<Json<PushDispatchSummary>, ApiError> {
    let summary = crate::push::send_json_to_all(
        &app.push,
        serde_json::json!({
            "title": "🎛️ Cockpit Test Push",
            "body": "Background mobile push notifications are working!",
            "tag": "cockpit-push-test",
        }),
    )
    .await;
    Ok(Json(summary))
}
