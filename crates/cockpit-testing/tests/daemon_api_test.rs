//! Security and behavioral tests for `cockpitd` file containment and Tailscale auth.

use std::fs;
use std::path::PathBuf;

use axum::http::{HeaderMap, HeaderValue, StatusCode};
use cockpit_core::CockpitState;
use cockpit_session::AtomicStateStore;
use cockpit_testing::MockSessionRuntime;
use cockpitd::api::check_tailscale_auth;
use cockpitd::files::{list_directory, read_file_view, FileApiError};
use cockpitd::state::{AppState, AuthConfig};
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!("cockpit-api-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn file_api_blocks_path_traversal_and_reads_with_blake3_etag(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    fs::create_dir_all(dir.0.join(".git"))?;
    fs::write(dir.0.join(".git").join("HEAD"), b"ref: refs/heads/main")?;
    fs::write(dir.0.join("hello.md"), b"# Hello Cockpit\n")?;

    // Directory listing ignores `.git` and returns `hello.md`.
    let entries = list_directory(&dir.0, "")?;
    assert_eq!(entries.len(), 1);
    let first = entries.first().ok_or("expected hello.md entry")?;
    assert_eq!(first.name, "hello.md");
    assert!(!first.is_dir);

    // Path traversal must be rejected with PathTraversal.
    let escape = read_file_view(&dir.0, "../../etc/passwd");
    assert!(matches!(escape, Err(FileApiError::PathTraversal(_))));

    // Reading a valid file returns content and a 64-hex blake3 ETag.
    let view = read_file_view(&dir.0, "hello.md")?;
    assert_eq!(view.content, "# Hello Cockpit\n");
    assert!(!view.is_binary);
    assert_eq!(view.etag.len(), 64);
    Ok(())
}

#[test]
fn tailscale_auth_rejects_unauthorized_user_header() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    let app = AppState::new(
        CockpitState::new(),
        Box::new(MockSessionRuntime::new()),
        AtomicStateStore::new(dir.0.join("state.json")),
        AuthConfig {
            allowed_tailscale_user: Some("owner@example.com".to_owned()),
        },
    );

    // Matching user allowed.
    let mut ok_headers = HeaderMap::new();
    ok_headers.insert(
        "Tailscale-User-Login",
        HeaderValue::from_static("owner@example.com"),
    );
    assert!(check_tailscale_auth(&ok_headers, &app).is_ok());

    // Different Tailscale user rejected with 403.
    let mut bad_headers = HeaderMap::new();
    bad_headers.insert(
        "Tailscale-User-Login",
        HeaderValue::from_static("intruder@example.com"),
    );
    let err = check_tailscale_auth(&bad_headers, &app)
        .err()
        .ok_or("expected 403 for unauthorized tailscale user")?;
    assert_eq!(err.status, StatusCode::FORBIDDEN);
    Ok(())
}
