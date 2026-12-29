//! HTTP API handlers for per-session versioned Whiteboards.

use std::sync::Arc;

use axum::extract::{Path as AxumPath, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use cockpit_core::{DomainError, ImagePasteMode, SessionId, SessionKind, WorkspaceId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::ApiError;
use crate::state::AppState;
use crate::whiteboard::{self, BoardVersionEntry, WhiteboardError};

impl From<WhiteboardError> for ApiError {
    fn from(err: WhiteboardError) -> Self {
        match err {
            WhiteboardError::InvalidInput(msg) => ApiError::new(StatusCode::BAD_REQUEST, msg),
            WhiteboardError::VersionConflict { expected, current } => ApiError::new(
                StatusCode::CONFLICT,
                format!("Whiteboard version conflict (expected {expected}, current {current})"),
            ),
            WhiteboardError::NotFound(v) => ApiError::new(
                StatusCode::NOT_FOUND,
                format!("Whiteboard version v{v} not found"),
            ),
            WhiteboardError::Io(e) => ApiError::internal(e.to_string()),
            WhiteboardError::Json(e) => ApiError::new(StatusCode::BAD_REQUEST, e.to_string()),
        }
    }
}

#[derive(Serialize)]
pub struct WhiteboardStateResponse {
    pub session_id: SessionId,
    pub workspace_id: WorkspaceId,
    pub supports_image_paste: bool,
    pub image_paste_mode: ImagePasteMode,
    pub effective_paste_mode: ImagePasteMode,
    pub latest_version: u64,
    pub versions: Vec<BoardVersionEntry>,
}

#[derive(Deserialize)]
pub struct CommitWhiteboardVersionRequest {
    pub doc: serde_json::Value,
    pub png_base64: String,
    pub expected_version: Option<u64>,
    #[serde(default)]
    pub paste: bool,
}

#[derive(Serialize)]
pub struct CommitWhiteboardVersionResponse {
    pub version: BoardVersionEntry,
    pub abs_path: String,
    pub pasted: bool,
    pub paste_mode_used: Option<ImagePasteMode>,
}

#[derive(Serialize)]
pub struct PasteWhiteboardResponse {
    pub version: u64,
    pub abs_path: String,
    pub pasted: bool,
    pub paste_mode_used: ImagePasteMode,
}

struct SessionWhiteboardInfo {
    workspace_id: WorkspaceId,
    kind: SessionKind,
    supports_image_paste: bool,
    image_paste_mode: ImagePasteMode,
}

fn resolve_effective_mode(info: &SessionWhiteboardInfo) -> ImagePasteMode {
    if !info.supports_image_paste || info.image_paste_mode == ImagePasteMode::Disabled {
        return ImagePasteMode::Disabled;
    }
    match info.image_paste_mode {
        ImagePasteMode::AtPath => ImagePasteMode::AtPath,
        ImagePasteMode::Auto | ImagePasteMode::BracketedPath => ImagePasteMode::BracketedPath,
        ImagePasteMode::Disabled => ImagePasteMode::Disabled,
    }
}

async fn lookup_session_info(
    app: &AppState,
    session_id: SessionId,
) -> Result<SessionWhiteboardInfo, ApiError> {
    app.read_state_async(move |guard| {
        if let Some(meta) = guard.sessions().iter().find(|s| s.id == session_id) {
            return Ok(SessionWhiteboardInfo {
                workspace_id: meta.workspace_id,
                kind: meta.kind,
                supports_image_paste: meta.supports_image_paste,
                image_paste_mode: meta.image_paste_mode,
            });
        }
        Err(ApiError::from(DomainError::SessionNotFound {
            session: session_id,
        }))
    })
    .await?
}

pub async fn get_session_whiteboard(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
) -> Result<Json<WhiteboardStateResponse>, ApiError> {
    let session_id = SessionId(raw_id);
    let info = lookup_session_info(&app, session_id).await?;
    let effective_paste_mode = resolve_effective_mode(&info);
    let cache_root = app.whiteboard_cache_dir.clone();
    let ws_id = info.workspace_id;
    let manifest = tokio::task::spawn_blocking(move || {
        whiteboard::load_manifest(&cache_root, ws_id, session_id)
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?;

    Ok(Json(WhiteboardStateResponse {
        session_id,
        workspace_id: info.workspace_id,
        supports_image_paste: info.kind == SessionKind::Acp || info.supports_image_paste,
        image_paste_mode: info.image_paste_mode,
        effective_paste_mode,
        latest_version: manifest.latest_version,
        versions: manifest.versions,
    }))
}

pub async fn commit_whiteboard_version(
    State(app): State<Arc<AppState>>,
    AxumPath(raw_id): AxumPath<Uuid>,
    Json(req): Json<CommitWhiteboardVersionRequest>,
) -> Result<(StatusCode, Json<CommitWhiteboardVersionResponse>), ApiError> {
    let session_id = SessionId(raw_id);
    let info = lookup_session_info(&app, session_id).await?;
    let effective_mode = resolve_effective_mode(&info);
    if req.paste && info.kind == SessionKind::Acp {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Use the ACP prompt composer to attach Whiteboard versions to ACP sessions",
        ));
    }
    if req.paste && effective_mode == ImagePasteMode::Disabled {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Image pasting is disabled for this session",
        ));
    }

    let png_bytes = whiteboard::decode_base64(&req.png_base64)?;
    let app_for_save = Arc::clone(&app);
    let ws_id = info.workspace_id;
    let doc = req.doc;
    let expected_version = req.expected_version;

    let committed = tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
        let _guard = app_for_save
            .whiteboard_lock
            .lock()
            .map_err(|_| ApiError::internal("whiteboard lock poisoned"))?;
        Ok(whiteboard::commit_version(
            &app_for_save.whiteboard_cache_dir,
            ws_id,
            session_id,
            &doc,
            &png_bytes,
            expected_version,
        )?)
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))??;

    let abs_path = committed.png_path.to_string_lossy().into_owned();
    let mut pasted = false;
    let mut paste_mode_used = None;
    if req.paste {
        let payload = whiteboard::format_paste_payload(&committed.png_path, effective_mode)?;
        app.with_runtime_async(move |rt| {
            rt.send_bracketed_paste(session_id, &payload)
                .map_err(ApiError::from)
        })
        .await?;
        pasted = true;
        paste_mode_used = Some(effective_mode);
    }

    Ok((
        StatusCode::CREATED,
        Json(CommitWhiteboardVersionResponse {
            version: committed.entry,
            abs_path,
            pasted,
            paste_mode_used,
        }),
    ))
}

pub async fn paste_whiteboard_version(
    State(app): State<Arc<AppState>>,
    AxumPath((raw_id, version)): AxumPath<(Uuid, u64)>,
) -> Result<Json<PasteWhiteboardResponse>, ApiError> {
    let session_id = SessionId(raw_id);
    let info = lookup_session_info(&app, session_id).await?;
    let effective_mode = resolve_effective_mode(&info);
    if info.kind == SessionKind::Acp {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Use the ACP prompt composer to attach Whiteboard versions to ACP sessions",
        ));
    }
    if effective_mode == ImagePasteMode::Disabled {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Image pasting is disabled for this session",
        ));
    }

    let app_for_read = Arc::clone(&app);
    let ws_id = info.workspace_id;
    let (png_path, _) = tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
        let _guard = app_for_read
            .whiteboard_lock
            .lock()
            .map_err(|_| ApiError::internal("whiteboard lock poisoned"))?;
        Ok(whiteboard::version_png_path(
            &app_for_read.whiteboard_cache_dir,
            ws_id,
            session_id,
            version,
        )?)
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))??;

    let payload = whiteboard::format_paste_payload(&png_path, effective_mode)?;
    app.with_runtime_async(move |rt| {
        rt.send_bracketed_paste(session_id, &payload)
            .map_err(ApiError::from)
    })
    .await?;

    Ok(Json(PasteWhiteboardResponse {
        version,
        abs_path: png_path.to_string_lossy().into_owned(),
        pasted: true,
        paste_mode_used: effective_mode,
    }))
}

pub async fn get_whiteboard_version_image(
    State(app): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((raw_id, version)): AxumPath<(Uuid, u64)>,
) -> Result<Response, ApiError> {
    let session_id = SessionId(raw_id);
    let info = lookup_session_info(&app, session_id).await?;
    let app_for_read = Arc::clone(&app);
    let ws_id = info.workspace_id;
    let (bytes, etag) = tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
        let _guard = app_for_read
            .whiteboard_lock
            .lock()
            .map_err(|_| ApiError::internal("whiteboard lock poisoned"))?;
        Ok(whiteboard::read_version_png(
            &app_for_read.whiteboard_cache_dir,
            ws_id,
            session_id,
            version,
        )?)
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))??;

    let quoted_etag = format!("\"{etag}\"");
    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::trim);
    let mut resp =
        if if_none_match == Some(quoted_etag.as_str()) || if_none_match == Some(etag.as_str()) {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            ([(header::CONTENT_TYPE, "image/png")], bytes).into_response()
        };
    let hdrs = resp.headers_mut();
    if let Ok(val) = HeaderValue::from_str(&quoted_etag) {
        hdrs.insert(header::ETAG, val);
    }
    hdrs.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    hdrs.insert(
        header::HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    hdrs.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'"),
    );
    hdrs.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    hdrs.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(resp)
}

pub async fn get_whiteboard_version_doc(
    State(app): State<Arc<AppState>>,
    AxumPath((raw_id, version)): AxumPath<(Uuid, u64)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session_id = SessionId(raw_id);
    let info = lookup_session_info(&app, session_id).await?;
    let app_for_read = Arc::clone(&app);
    let ws_id = info.workspace_id;
    let doc = tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
        let _guard = app_for_read
            .whiteboard_lock
            .lock()
            .map_err(|_| ApiError::internal("whiteboard lock poisoned"))?;
        Ok(whiteboard::read_version_doc(
            &app_for_read.whiteboard_cache_dir,
            ws_id,
            session_id,
            version,
        )?)
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))??;
    Ok(Json(doc))
}
