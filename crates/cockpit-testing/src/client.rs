//! Reusable in-memory Axum `Router` test client for `cockpitd` integration tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::{Extension, Router};
use cockpit_core::CockpitState;
use cockpit_session::AtomicStateStore;
use cockpitd::build_router;
use cockpitd::state::{AppState, AuthConfig, IngressChannel};
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

use crate::MockSessionRuntime;

/// RAII temporary directory removed on drop.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// In-memory `cockpitd` router test client with `MockSessionRuntime`.
pub struct TestClient {
    pub app: Arc<AppState>,
    pub router: Router,
}

impl TestClient {
    #[must_use]
    pub fn new(dir: &TempDir, auth: AuthConfig) -> Self {
        let mut initial = CockpitState::new();
        let _ = initial.seed_default_profiles_if_needed();
        let app = Arc::new(
            AppState::new(
                initial,
                Box::new(MockSessionRuntime::new()),
                AtomicStateStore::new(dir.0.join("state.json")),
                auth,
            )
            .with_whiteboard_cache_dir(dir.0.join("whiteboards-cache")),
        );
        let router = build_router(Arc::clone(&app)).layer(Extension(IngressChannel::Loopback));
        Self { app, router }
    }

    #[must_use]
    pub fn loopback(dir: &TempDir) -> Self {
        Self::new(dir, AuthConfig::default())
    }

    pub async fn send(
        &self,
        req: Request<Body>,
    ) -> Result<(StatusCode, HeaderMap, String), Box<dyn std::error::Error>> {
        let resp = self.router.clone().oneshot(req).await?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024).await?;
        Ok((
            status,
            headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        ))
    }

    pub async fn json_req(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
        let mut builder = Request::builder().method(method).uri(uri);
        let req = if let Some(val) = body {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            builder.body(Body::from(val.to_string()))?
        } else {
            builder.body(Body::empty())?
        };
        let (status, _hdrs, text) = self.send(req).await?;
        let parsed = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        };
        Ok((status, parsed))
    }

    pub async fn get(&self, uri: &str) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
        self.json_req(Method::GET, uri, None).await
    }

    pub async fn post_json(
        &self,
        uri: &str,
        body: Value,
    ) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
        self.json_req(Method::POST, uri, Some(body)).await
    }

    pub async fn patch_json(
        &self,
        uri: &str,
        body: Value,
    ) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
        self.json_req(Method::PATCH, uri, Some(body)).await
    }

    pub async fn put_json(
        &self,
        uri: &str,
        body: Value,
    ) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
        self.json_req(Method::PUT, uri, Some(body)).await
    }

    pub async fn delete(
        &self,
        uri: &str,
    ) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
        self.json_req(Method::DELETE, uri, None).await
    }

    pub async fn create_workspace(
        &self,
        name: &str,
        root: &Path,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let (st, val) = self
            .post_json(
                "/api/v1/workspaces",
                json!({
                    "name": name,
                    "root_path": root.display().to_string(),
                }),
            )
            .await?;
        if st != StatusCode::CREATED {
            return Err(format!("expected 201 creating workspace, got {st}: {val}").into());
        }
        val.get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| "missing workspace id in response".into())
    }
}
