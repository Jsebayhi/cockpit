//! Canonical path-contained workspace file tree and read-only file viewer.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use thiserror::Error;
use uuid::Uuid;

const MAX_VIEW_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB safety cap for mobile/web viewing
const IGNORED_DIRS: &[&str] = &[".git", "node_modules", "target", ".cargo-cache"];

#[derive(Debug, Error)]
pub enum FileApiError {
    #[error("path '{0}' escapes workspace root")]
    PathTraversal(String),

    #[error("file or directory not found: '{0}'")]
    NotFound(String),

    #[error("file '{0}' exceeds maximum viewable size (2 MiB)")]
    FileTooLarge(String),

    #[error("invalid path: '{0}'")]
    InvalidPath(String),

    #[error("path already exists: '{0}'")]
    AlreadyExists(String),

    #[error("ETag conflict on '{path}' (file changed on disk)")]
    Conflict {
        path: String,
        current_etag: String,
        current_content: String,
    },

    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Serialize)]
pub struct TreeEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileViewResponse {
    pub path: String,
    pub etag: String,
    pub size_bytes: u64,
    pub is_binary: bool,
    pub content: String,
}

/// Resolves `rel_path` strictly inside `workspace_root`, rejecting `..` escapes and symlinks out.
pub fn resolve_contained_path(
    workspace_root: &Path,
    rel_path: &str,
) -> Result<PathBuf, FileApiError> {
    let canonical_root = fs::canonicalize(workspace_root)?;
    let trimmed = rel_path.trim_start_matches('/');
    let rel = Path::new(trimmed);

    for component in rel.components() {
        if matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(FileApiError::PathTraversal(rel_path.to_owned()));
        }
    }

    let candidate = if trimmed.is_empty() {
        canonical_root.clone()
    } else {
        canonical_root.join(rel)
    };

    let canonical_target = fs::canonicalize(&candidate).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            FileApiError::NotFound(rel_path.to_owned())
        } else {
            FileApiError::Io(err)
        }
    })?;

    if !canonical_target.starts_with(&canonical_root) {
        return Err(FileApiError::PathTraversal(rel_path.to_owned()));
    }

    Ok(canonical_target)
}

/// Lists immediate directory entries inside `workspace_root/rel_path` (dirs first, sorted).
pub fn list_directory(
    workspace_root: &Path,
    rel_path: &str,
) -> Result<Vec<TreeEntry>, FileApiError> {
    let canonical_root = fs::canonicalize(workspace_root)?;
    let target_dir = resolve_contained_path(&canonical_root, rel_path)?;
    if !target_dir.is_dir() {
        return Err(FileApiError::NotFound(rel_path.to_owned()));
    }

    let mut entries = Vec::new();
    for entry_res in fs::read_dir(&target_dir)? {
        let entry = entry_res?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if IGNORED_DIRS.contains(&name.as_str()) {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let rel_display = entry
            .path()
            .strip_prefix(&canonical_root)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| name.clone());

        entries.push(TreeEntry {
            name,
            path: rel_display,
            is_dir: meta.is_dir(),
            size_bytes: meta.len(),
        });
    }

    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
    Ok(entries)
}

/// Reads a file strictly inside `workspace_root` with a strong `blake3` ETag.
pub fn read_file_view(
    workspace_root: &Path,
    rel_path: &str,
) -> Result<FileViewResponse, FileApiError> {
    let target = resolve_contained_path(workspace_root, rel_path)?;
    let meta = fs::metadata(&target)?;
    if !meta.is_file() {
        return Err(FileApiError::NotFound(rel_path.to_owned()));
    }
    if meta.len() > MAX_VIEW_BYTES {
        return Err(FileApiError::FileTooLarge(rel_path.to_owned()));
    }

    let bytes = fs::read(&target)?;
    let etag = blake3::hash(&bytes).to_hex().to_string();
    let is_binary = bytes.iter().take(8192).any(|&b| b == 0);
    let content = if is_binary {
        String::new()
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };

    Ok(FileViewResponse {
        path: rel_path.trim_start_matches('/').to_owned(),
        etag,
        size_bytes: meta.len(),
        is_binary,
        content,
    })
}

/// Atomically writes `content` to `workspace_root/rel_path` strictly if `expected_etag` matches.
pub fn write_file_atomic(
    workspace_root: &Path,
    rel_path: &str,
    expected_etag: &str,
    content: &str,
) -> Result<FileViewResponse, FileApiError> {
    let target = resolve_contained_path(workspace_root, rel_path)?;
    let existing_bytes = fs::read(&target)?;
    let current_etag = blake3::hash(&existing_bytes).to_hex().to_string();
    if current_etag != expected_etag {
        return Err(FileApiError::Conflict {
            path: rel_path.trim_start_matches('/').to_owned(),
            current_etag,
            current_content: String::from_utf8_lossy(&existing_bytes).into_owned(),
        });
    }

    let parent = target
        .parent()
        .ok_or_else(|| FileApiError::PathTraversal(rel_path.to_owned()))?;
    let tmp_path = parent.join(format!(".cockpit-tmp-{}", Uuid::new_v4().simple()));
    let new_bytes = content.as_bytes();

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(new_bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(FileApiError::Io(err));
    }
    if let Err(err) = fs::rename(&tmp_path, &target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(FileApiError::Io(err));
    }

    let new_etag = blake3::hash(new_bytes).to_hex().to_string();
    Ok(FileViewResponse {
        path: rel_path.trim_start_matches('/').to_owned(),
        etag: new_etag,
        size_bytes: new_bytes.len() as u64,
        is_binary: false,
        content: content.to_owned(),
    })
}

/// Validates a relative path for a not-yet-existing target strictly inside `workspace_root`.
fn resolve_new_contained_path(
    workspace_root: &Path,
    rel_path: &str,
) -> Result<(PathBuf, PathBuf, String), FileApiError> {
    let canonical_root = fs::canonicalize(workspace_root)?;
    let trimmed = rel_path
        .trim()
        .trim_start_matches('/')
        .trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(FileApiError::InvalidPath(rel_path.to_owned()));
    }
    let rel = Path::new(trimmed);
    let mut has_normal = false;
    for component in rel.components() {
        match component {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(FileApiError::PathTraversal(rel_path.to_owned()));
            }
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
        }
    }
    if !has_normal {
        return Err(FileApiError::InvalidPath(rel_path.to_owned()));
    }

    let candidate = canonical_root.join(rel);
    // Verify deepest existing ancestor cannot escape workspace_root via symlink.
    let mut ancestor = candidate.parent();
    while let Some(dir) = ancestor {
        if dir.exists() {
            let canonical_ancestor = fs::canonicalize(dir)?;
            if !canonical_ancestor.starts_with(&canonical_root) {
                return Err(FileApiError::PathTraversal(rel_path.to_owned()));
            }
            break;
        }
        ancestor = dir.parent();
    }

    Ok((canonical_root, candidate, trimmed.to_owned()))
}

/// Creates a new file strictly inside `workspace_root`, rejecting overwrites and escapes.
pub fn create_file(
    workspace_root: &Path,
    rel_path: &str,
    content: &str,
) -> Result<FileViewResponse, FileApiError> {
    let (_root, target, normalized) = resolve_new_contained_path(workspace_root, rel_path)?;
    if target.exists() {
        return Err(FileApiError::AlreadyExists(normalized));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = content.as_bytes();
    let mut f = File::create_new(&target).map_err(|err| {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            FileApiError::AlreadyExists(normalized.clone())
        } else {
            FileApiError::Io(err)
        }
    })?;
    f.write_all(bytes)?;
    f.sync_all()?;

    let etag = blake3::hash(bytes).to_hex().to_string();
    Ok(FileViewResponse {
        path: normalized,
        etag,
        size_bytes: bytes.len() as u64,
        is_binary: false,
        content: content.to_owned(),
    })
}

/// Creates a new directory strictly inside `workspace_root`, rejecting existing paths and escapes.
pub fn create_directory(workspace_root: &Path, rel_path: &str) -> Result<TreeEntry, FileApiError> {
    let (_root, target, normalized) = resolve_new_contained_path(workspace_root, rel_path)?;
    if target.exists() {
        return Err(FileApiError::AlreadyExists(normalized));
    }
    fs::create_dir_all(&target)?;
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| normalized.clone());
    Ok(TreeEntry {
        name,
        path: normalized,
        is_dir: true,
        size_bytes: 0,
    })
}

/// Renames or moves a file/directory strictly inside `workspace_root`.
pub fn rename_path(
    workspace_root: &Path,
    from_rel: &str,
    to_rel: &str,
) -> Result<TreeEntry, FileApiError> {
    let canonical_root = fs::canonicalize(workspace_root)?;
    let src = resolve_contained_path(&canonical_root, from_rel)?;
    if src == canonical_root {
        return Err(FileApiError::InvalidPath(from_rel.to_owned()));
    }
    let (_root, dst, normalized_dst) = resolve_new_contained_path(&canonical_root, to_rel)?;
    if dst.exists() {
        return Err(FileApiError::AlreadyExists(normalized_dst));
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(&src, &dst)?;
    let meta = fs::metadata(&dst)?;
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| normalized_dst.clone());
    Ok(TreeEntry {
        name,
        path: normalized_dst,
        is_dir: meta.is_dir(),
        size_bytes: meta.len(),
    })
}

/// Deletes a file or directory strictly inside `workspace_root` (never the workspace root itself).
pub fn delete_path(workspace_root: &Path, rel_path: &str) -> Result<(), FileApiError> {
    let canonical_root = fs::canonicalize(workspace_root)?;
    let trimmed = rel_path
        .trim()
        .trim_start_matches('/')
        .trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(FileApiError::InvalidPath(rel_path.to_owned()));
    }
    let target = resolve_contained_path(&canonical_root, trimmed)?;
    if target == canonical_root {
        return Err(FileApiError::InvalidPath(rel_path.to_owned()));
    }
    if target.is_dir() {
        fs::remove_dir_all(&target)?;
    } else {
        fs::remove_file(&target)?;
    }
    Ok(())
}
