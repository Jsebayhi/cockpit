//! Security and behavioral tests for `cockpitd` file containment and Tailscale auth.

use std::fs;
use std::path::PathBuf;

use axum::http::{HeaderMap, HeaderValue, StatusCode};
use cockpit_core::CockpitState;
use cockpit_session::AtomicStateStore;
use cockpit_testing::MockSessionRuntime;
use cockpitd::api::check_tailscale_auth;
use cockpitd::files::{
    create_directory, create_directory_multi, create_file, create_file_multi, delete_path,
    delete_path_multi, list_directory, list_directory_multi, read_file_view, read_file_view_multi,
    rename_path, rename_path_multi, FileApiError,
};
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

#[test]
fn file_and_folder_crud_enforces_workspace_containment() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;

    // Path traversal & root-deletion must be rejected.
    assert!(matches!(
        create_directory(&dir.0, "../escape"),
        Err(FileApiError::PathTraversal(_))
    ));
    assert!(matches!(
        create_file(&dir.0, "../escape.txt", "nope"),
        Err(FileApiError::PathTraversal(_))
    ));
    assert!(matches!(
        delete_path(&dir.0, ""),
        Err(FileApiError::InvalidPath(_))
    ));

    // Create directory & file inside it.
    let created_dir = create_directory(&dir.0, "docs")?;
    assert!(created_dir.is_dir);
    assert_eq!(created_dir.path, "docs");
    assert!(matches!(
        create_directory(&dir.0, "docs"),
        Err(FileApiError::AlreadyExists(_))
    ));

    let created_file = create_file(&dir.0, "docs/plan.md", "# Plan\n")?;
    assert_eq!(created_file.path, "docs/plan.md");
    assert_eq!(created_file.content, "# Plan\n");
    assert!(matches!(
        create_file(&dir.0, "docs/plan.md", "dup"),
        Err(FileApiError::AlreadyExists(_))
    ));

    // Rename file, then rename folder.
    let renamed_file = rename_path(&dir.0, "docs/plan.md", "docs/roadmap.md")?;
    assert_eq!(renamed_file.path, "docs/roadmap.md");
    assert!(!renamed_file.is_dir);

    let renamed_dir = rename_path(&dir.0, "docs", "specs")?;
    assert_eq!(renamed_dir.path, "specs");
    assert!(renamed_dir.is_dir);

    let view = read_file_view(&dir.0, "specs/roadmap.md")?;
    assert_eq!(view.content, "# Plan\n");

    // Delete file, then delete folder.
    delete_path(&dir.0, "specs/roadmap.md")?;
    assert!(matches!(
        read_file_view(&dir.0, "specs/roadmap.md"),
        Err(FileApiError::NotFound(_))
    ));
    delete_path(&dir.0, "specs")?;
    assert!(list_directory(&dir.0, "")?.is_empty());

    Ok(())
}

#[test]
fn multi_root_workspace_lists_reads_creates_renames_and_blocks_root_delete(
) -> Result<(), Box<dyn std::error::Error>> {
    let base = TempDir::new()?;
    let root_a = base.0.join("alpha");
    let root_b = base.0.join("beta");
    fs::create_dir_all(&root_a)?;
    fs::create_dir_all(&root_b)?;
    fs::write(root_a.join("a.txt"), b"from-alpha")?;
    fs::write(root_b.join("b.txt"), b"from-beta")?;

    let roots = vec![root_a, root_b];
    let top = list_directory_multi(&roots, "")?;
    assert_eq!(top.len(), 2);
    assert_eq!(top.first().map(|e| e.path.as_str()), Some("alpha"));
    assert_eq!(top.get(1).map(|e| e.path.as_str()), Some("beta"));

    // Read inside each root
    assert_eq!(
        read_file_view_multi(&roots, "alpha/a.txt")?.content,
        "from-alpha"
    );
    assert_eq!(
        read_file_view_multi(&roots, "beta/b.txt")?.content,
        "from-beta"
    );

    // Create dir & file inside beta, rename across roots, and reject deleting a root slug
    create_directory_multi(&roots, "beta/sub")?;
    let created = create_file_multi(&roots, "beta/sub/c.txt", "hello")?;
    assert_eq!(created.path, "beta/sub/c.txt");
    let moved = rename_path_multi(&roots, "beta/sub/c.txt", "alpha/moved.txt")?;
    assert_eq!(moved.path, "alpha/moved.txt");
    assert_eq!(
        read_file_view_multi(&roots, "alpha/moved.txt")?.content,
        "hello"
    );
    assert!(matches!(
        delete_path_multi(&roots, "alpha"),
        Err(FileApiError::InvalidPath(_))
    ));
    delete_path_multi(&roots, "alpha/moved.txt")?;

    Ok(())
}
