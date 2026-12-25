//! Workspace file tree, SSE events, file CRUD, raw media serving, and upload handlers.

use std::sync::Arc;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use cockpit_core::WorkspaceId;
use serde::Deserialize;
use uuid::Uuid;

use super::{ApiError, PathQuery};
use crate::files::{
    create_directory_multi, create_file_multi, delete_path_multi, duplicate_file_multi,
    head_raw_media_multi, list_directory_multi, list_workspace_file_index, read_file_view_multi,
    read_raw_media_multi, rename_path_multi, upload_file_multi, write_file_atomic_multi,
    write_raw_png_multi,
};
use crate::state::AppState;

async fn workspace_roots(
    app: &AppState,
    raw_ws_id: Uuid,
) -> Result<Vec<std::path::PathBuf>, ApiError> {
    app.read_state_async(move |guard| {
        let ws = guard
            .find_workspace(WorkspaceId(raw_ws_id))
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
        Ok::<_, ApiError>(
            ws.roots()
                .into_iter()
                .map(std::path::PathBuf::from)
                .collect(),
        )
    })
    .await?
}

pub async fn get_workspace_tree(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<Vec<crate::files::TreeEntry>>, ApiError> {
    let roots = workspace_roots(&app, raw_ws_id).await?;
    let rel = query.path.unwrap_or_default();
    let entries = tokio::task::spawn_blocking(move || list_directory_multi(&roots, &rel))
        .await
        .map_err(|_| ApiError::internal("directory listing task failed"))??;
    Ok(Json(entries))
}

fn emit_file_changed(app: &AppState, ws_id: Uuid, kind: &str, path: &str, etag: Option<&str>) {
    let payload = serde_json::json!({
        "type": "file_changed",
        "kind": kind,
        "workspace_id": ws_id,
        "path": path,
        "etag": etag,
    })
    .to_string();
    app.emit_event(payload);
}

/// Real-time Server-Sent Events stream for cross-device file sync and workspace tree updates.
pub async fn get_events_sse(
    channel: Option<axum::Extension<crate::state::IngressChannel>>,
    lan_revoke: Option<axum::Extension<crate::state::LanRevokeRx>>,
    State(app): State<Arc<AppState>>,
) -> Result<Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>>, ApiError>
{
    let rx = app.events_tx.subscribe();
    let lan_revoke_rx = if matches!(
        channel,
        Some(axum::Extension(crate::state::IngressChannel::HomeLan))
    ) {
        let revoke = lan_revoke
            .map(|axum::Extension(r)| r.0)
            .unwrap_or_else(|| app.lan_session_epoch.subscribe());
        if revoke.has_changed().unwrap_or(true) || app.auth_snapshot().lan_auth.is_none() {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "LAN session revoked",
            ));
        }
        Some(revoke)
    } else {
        None
    };
    let stream =
        futures_util::stream::unfold((rx, lan_revoke_rx), |(mut rx, mut revoke)| async move {
            loop {
                tokio::select! {
                    biased;
                    _ = async {
                        match &mut revoke {
                            Some(r) => {
                                let _ = r.changed().await;
                            }
                            None => std::future::pending::<()>().await,
                        }
                    } => return None,
                    msg = rx.recv() => match msg {
                        Ok(payload) => {
                            return Some((Ok(Event::default().data(payload)), (rx, revoke)));
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                    }
                }
            }
        });
    Ok(Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(std::time::Duration::from_secs(20))
            .text("keepalive"),
    ))
}

pub async fn get_workspace_file(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Response, ApiError> {
    let roots = workspace_roots(&app, raw_ws_id).await?;
    let rel = query
        .path
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing 'path' query parameter"))?;
    let view = read_file_view_multi(&roots, &rel)?;
    if let Some(inm) = headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    {
        let cleaned = inm.trim().trim_matches('"');
        if cleaned == view.etag {
            return Ok(StatusCode::NOT_MODIFIED.into_response());
        }
    }
    let mut resp = Json(view.clone()).into_response();
    if let Ok(etag_val) = axum::http::HeaderValue::from_str(&view.etag) {
        resp.headers_mut()
            .insert(axum::http::header::ETAG, etag_val);
    }
    Ok(resp)
}

fn apply_raw_media_headers(hdrs: &mut HeaderMap, mime: &'static str, etag: &str, size_bytes: u64) {
    let (csp, xfo) = match mime {
        "image/svg+xml" => (
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; sandbox",
            "DENY",
        ),
        "application/pdf" => (
            "default-src 'none'; object-src 'self'; frame-ancestors 'self'",
            "SAMEORIGIN",
        ),
        _ => ("default-src 'none'; frame-ancestors 'none'", "DENY"),
    };
    hdrs.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static(mime),
    );
    hdrs.insert(
        axum::http::header::X_CONTENT_TYPE_OPTIONS,
        axum::http::HeaderValue::from_static("nosniff"),
    );
    hdrs.insert(
        axum::http::header::X_FRAME_OPTIONS,
        axum::http::HeaderValue::from_static(xfo),
    );
    hdrs.insert(
        axum::http::header::CONTENT_DISPOSITION,
        axum::http::HeaderValue::from_static("inline"),
    );
    hdrs.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-cache"),
    );
    hdrs.insert(
        axum::http::header::HeaderName::from_static("cross-origin-resource-policy"),
        axum::http::HeaderValue::from_static("same-origin"),
    );
    hdrs.insert(
        axum::http::header::CONTENT_SECURITY_POLICY,
        axum::http::HeaderValue::from_static(csp),
    );
    if let Ok(len_val) = axum::http::HeaderValue::from_str(&size_bytes.to_string()) {
        hdrs.insert(axum::http::header::CONTENT_LENGTH, len_val);
    }
    if let Ok(etag_val) = axum::http::HeaderValue::from_str(&format!("\"{etag}\"")) {
        hdrs.insert(axum::http::header::ETAG, etag_val);
    }
}

fn raw_not_modified_response(etag: &str) -> Response {
    let mut resp = StatusCode::NOT_MODIFIED.into_response();
    let hdrs = resp.headers_mut();
    hdrs.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-cache"),
    );
    if let Ok(etag_val) = axum::http::HeaderValue::from_str(&format!("\"{etag}\"")) {
        hdrs.insert(axum::http::header::ETAG, etag_val);
    }
    resp
}

pub async fn head_workspace_file_raw(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Response, ApiError> {
    let roots = workspace_roots(&app, raw_ws_id).await?;
    let rel = query
        .path
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing 'path' query parameter"))?;
    let meta = tokio::task::spawn_blocking(move || head_raw_media_multi(&roots, &rel))
        .await
        .map_err(|_| ApiError::internal("media stat task failed"))??;

    if let Some(inm) = headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    {
        if inm.trim().trim_matches('"') == meta.etag {
            return Ok(raw_not_modified_response(&meta.etag));
        }
    }

    let mut resp = StatusCode::OK.into_response();
    apply_raw_media_headers(resp.headers_mut(), meta.mime, &meta.etag, meta.size_bytes);
    Ok(resp)
}

pub async fn get_workspace_file_raw(
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Response, ApiError> {
    let roots = workspace_roots(&app, raw_ws_id).await?;
    let rel = query
        .path
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing 'path' query parameter"))?;
    let media = tokio::task::spawn_blocking(move || read_raw_media_multi(&roots, &rel))
        .await
        .map_err(|_| ApiError::internal("media read task failed"))??;

    if let Some(inm) = headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    {
        if inm.trim().trim_matches('"') == media.etag {
            return Ok(raw_not_modified_response(&media.etag));
        }
    }

    let mut resp = media.bytes.into_response();
    apply_raw_media_headers(
        resp.headers_mut(),
        media.mime,
        &media.etag,
        media.size_bytes,
    );
    Ok(resp)
}

pub async fn put_workspace_file_raw(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
    body: axum::body::Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let roots = workspace_roots(&app, raw_ws_id).await?;
    let rel = query
        .path
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing 'path' query parameter"))?;
    let rel_for_write = rel.clone();
    let meta =
        tokio::task::spawn_blocking(move || write_raw_png_multi(&roots, &rel_for_write, &body))
            .await
            .map_err(|_| ApiError::internal("media write task failed"))??;

    emit_file_changed(&app, raw_ws_id, "created", &rel, Some(&meta.etag));
    Ok(Json(serde_json::json!({
        "path": rel,
        "etag": meta.etag,
        "size_bytes": meta.size_bytes,
        "mime": meta.mime,
    })))
}

pub async fn get_workspace_file_index(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
) -> Result<Json<Vec<String>>, ApiError> {
    let roots = workspace_roots(&app, raw_ws_id).await?;
    let files = tokio::task::spawn_blocking(move || list_workspace_file_index(&roots))
        .await
        .map_err(|_| ApiError::internal("file index task failed"))??;
    Ok(Json(files))
}

#[derive(Deserialize)]
pub struct DuplicatePathRequest {
    pub path: String,
}

pub async fn duplicate_workspace_file(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Json(req): Json<DuplicatePathRequest>,
) -> Result<(StatusCode, Json<crate::files::TreeEntry>), ApiError> {
    let roots = workspace_roots(&app, raw_ws_id).await?;
    let path = req.path;
    let entry = tokio::task::spawn_blocking(move || duplicate_file_multi(&roots, &path))
        .await
        .map_err(|_| ApiError::internal("duplicate task failed"))??;
    emit_file_changed(&app, raw_ws_id, "created", &entry.path, None);
    Ok((StatusCode::CREATED, Json(entry)))
}

pub async fn upload_workspace_file(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
    body: axum::body::Bytes,
) -> Result<(StatusCode, Json<crate::files::TreeEntry>), ApiError> {
    let roots = workspace_roots(&app, raw_ws_id).await?;
    let rel = query
        .path
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing 'path' query parameter"))?;
    let entry = tokio::task::spawn_blocking(move || upload_file_multi(&roots, &rel, &body))
        .await
        .map_err(|_| ApiError::internal("upload task failed"))??;
    emit_file_changed(&app, raw_ws_id, "created", &entry.path, None);
    Ok((StatusCode::CREATED, Json(entry)))
}

#[derive(Deserialize)]
pub struct CreateFileRequest {
    pub path: String,
    #[serde(default)]
    pub content: String,
}

pub async fn create_workspace_file(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Json(req): Json<CreateFileRequest>,
) -> Result<(StatusCode, Json<crate::files::FileViewResponse>), ApiError> {
    let roots = workspace_roots(&app, raw_ws_id).await?;
    let view = create_file_multi(&roots, &req.path, &req.content)?;
    emit_file_changed(&app, raw_ws_id, "created", &view.path, Some(&view.etag));
    Ok((StatusCode::CREATED, Json(view)))
}

#[derive(Deserialize)]
pub struct CreateDirRequest {
    pub path: String,
}

pub async fn create_workspace_dir(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Json(req): Json<CreateDirRequest>,
) -> Result<(StatusCode, Json<crate::files::TreeEntry>), ApiError> {
    let roots = workspace_roots(&app, raw_ws_id).await?;
    let entry = create_directory_multi(&roots, &req.path)?;
    emit_file_changed(&app, raw_ws_id, "created", &entry.path, None);
    Ok((StatusCode::CREATED, Json(entry)))
}

#[derive(Deserialize)]
pub struct RenamePathRequest {
    pub from: String,
    pub to: String,
}

pub async fn rename_workspace_path(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Json(req): Json<RenamePathRequest>,
) -> Result<Json<crate::files::TreeEntry>, ApiError> {
    let roots = workspace_roots(&app, raw_ws_id).await?;
    let entry = rename_path_multi(&roots, &req.from, &req.to)?;
    emit_file_changed(&app, raw_ws_id, "renamed", &entry.path, None);
    Ok(Json(entry))
}

pub async fn delete_workspace_path(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<StatusCode, ApiError> {
    let roots = workspace_roots(&app, raw_ws_id).await?;
    let rel = query
        .path
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "missing 'path' query parameter"))?;
    delete_path_multi(&roots, &rel)?;
    emit_file_changed(&app, raw_ws_id, "deleted", &rel, None);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct SaveFileRequest {
    pub path: String,
    pub etag: String,
    pub content: String,
}

pub async fn save_workspace_file(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_ws_id): AxumPath<Uuid>,
    Json(req): Json<SaveFileRequest>,
) -> Result<Json<crate::files::FileViewResponse>, ApiError> {
    let roots = workspace_roots(&app, raw_ws_id).await?;
    let updated = write_file_atomic_multi(&roots, &req.path, &req.etag, &req.content)?;
    emit_file_changed(&app, raw_ws_id, "saved", &updated.path, Some(&updated.etag));
    Ok(Json(updated))
}
