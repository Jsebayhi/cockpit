//! Canonical path-contained workspace file tree and read-only file viewer.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use thiserror::Error;
use uuid::Uuid;

const MAX_VIEW_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB safety cap for text/code viewing
const MAX_MEDIA_BYTES: u64 = 25 * 1024 * 1024; // 25 MiB safety cap for images & PDFs
const MAX_MEDIA_WRITE_BYTES: usize = 10 * 1024 * 1024; // 10 MiB cap for saved PNG sketches/annotations
const MAX_UPLOAD_BYTES: usize = 25 * 1024 * 1024; // 25 MiB cap for OS drag-and-drop uploads
const MAX_INDEX_FILES: usize = 5000;
const MAX_INDEX_DIRS: usize = 5000;
const INDEX_SKIP_DIRS: &[&str] = &[
    ".git",
    ".docker-cache",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    "node_modules",
    "target",
    ".cargo-cache",
    ".venv",
    "__pycache__",
    "dist",
];
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const HIDDEN_DIRS: &[&str] = &[".git"];

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

#[derive(Debug, Error)]
pub enum FileApiError {
    #[error("path '{0}' escapes workspace root")]
    PathTraversal(String),

    #[error("file or directory not found: '{0}'")]
    NotFound(String),

    #[error("file '{0}' exceeds maximum viewable size")]
    FileTooLarge(String),

    #[error("unsupported media type for raw viewing: '{0}'")]
    UnsupportedMediaType(String),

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

#[derive(Debug, Clone, Default, Serialize)]
pub struct TreeEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_git_repo: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_git_ignored: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub git_ahead: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub git_dirty: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileViewResponse {
    pub path: String,
    pub etag: String,
    pub size_bytes: u64,
    pub is_binary: bool,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct RawMediaMeta {
    pub mime: &'static str,
    pub etag: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct RawMediaResponse {
    pub mime: &'static str,
    pub etag: String,
    pub size_bytes: u64,
    pub bytes: Vec<u8>,
}

fn stat_etag(meta: &fs::Metadata) -> String {
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0_u128, |d| d.as_nanos());
    format!("{:x}-{:x}", meta.len(), mtime_nanos)
}

/// Strict allowlist of safe image and PDF MIME types for `/file/raw`.
pub fn media_mime_from_path(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "ico" => Some("image/x-icon"),
        "avif" => Some("image/avif"),
        "svg" => Some("image/svg+xml"),
        "pdf" => Some("application/pdf"),
        _ => None,
    }
}

/// Zero-allocation metadata probe for `HEAD /api/v1/workspaces/{id}/file/raw`.
pub fn head_raw_media(workspace_root: &Path, rel_path: &str) -> Result<RawMediaMeta, FileApiError> {
    let target = resolve_contained_path(workspace_root, rel_path)?;
    reject_protected_cockpit_read(&target, rel_path)?;
    let mime = media_mime_from_path(&target)
        .ok_or_else(|| FileApiError::UnsupportedMediaType(rel_path.to_owned()))?;
    let file = File::open(&target)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(FileApiError::NotFound(rel_path.to_owned()));
    }
    if meta.len() > MAX_MEDIA_BYTES {
        return Err(FileApiError::FileTooLarge(rel_path.to_owned()));
    }
    Ok(RawMediaMeta {
        mime,
        etag: stat_etag(&meta),
        size_bytes: meta.len(),
    })
}

/// Reads an allowlisted image or PDF file strictly inside `workspace_root` using a single open fd
/// and a hard `25 MiB` read cap (immune to TOCTOU growing-file OOM).
pub fn read_raw_media(
    workspace_root: &Path,
    rel_path: &str,
) -> Result<RawMediaResponse, FileApiError> {
    let target = resolve_contained_path(workspace_root, rel_path)?;
    reject_protected_cockpit_read(&target, rel_path)?;
    let mime = media_mime_from_path(&target)
        .ok_or_else(|| FileApiError::UnsupportedMediaType(rel_path.to_owned()))?;
    let file = File::open(&target)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(FileApiError::NotFound(rel_path.to_owned()));
    }
    if meta.len() > MAX_MEDIA_BYTES {
        return Err(FileApiError::FileTooLarge(rel_path.to_owned()));
    }
    let etag = stat_etag(&meta);
    let mut bytes = Vec::new();
    let max_plus_one = MAX_MEDIA_BYTES.saturating_add(1);
    file.take(max_plus_one).read_to_end(&mut bytes)?;
    let read_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if read_len > MAX_MEDIA_BYTES {
        return Err(FileApiError::FileTooLarge(rel_path.to_owned()));
    }
    Ok(RawMediaResponse {
        mime,
        etag,
        size_bytes: read_len,
        bytes,
    })
}

/// Atomically writes a validated PNG image strictly inside `workspace_root` (10 MiB cap).
pub fn write_raw_png_atomic(
    workspace_root: &Path,
    rel_path: &str,
    bytes: &[u8],
) -> Result<RawMediaMeta, FileApiError> {
    if bytes.len() > MAX_MEDIA_WRITE_BYTES {
        return Err(FileApiError::FileTooLarge(rel_path.to_owned()));
    }
    if bytes.len() < PNG_MAGIC.len() || bytes.get(..PNG_MAGIC.len()) != Some(PNG_MAGIC.as_slice()) {
        return Err(FileApiError::InvalidPath(
            "raw media upload must be a valid PNG image".to_owned(),
        ));
    }
    let (_canonical_root, target, normalized) =
        resolve_new_contained_path(workspace_root, rel_path)?;
    if media_mime_from_path(&target) != Some("image/png") {
        return Err(FileApiError::UnsupportedMediaType(normalized));
    }
    reject_protected_config_write(&target, &normalized)?;

    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }

    let existing_perms = fs::metadata(&target).ok().map(|m| m.permissions());
    let parent = target
        .parent()
        .ok_or_else(|| FileApiError::InvalidPath(normalized.clone()))?;
    let tmp_path = parent.join(format!(".cockpit-png-{}.tmp", Uuid::new_v4()));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        if let Some(perms) = existing_perms {
            let _ = fs::set_permissions(&tmp_path, perms);
        }
        fs::rename(&tmp_path, &target)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(FileApiError::Io(err));
    }

    let meta = fs::metadata(&target)?;
    Ok(RawMediaMeta {
        mime: "image/png",
        etag: stat_etag(&meta),
        size_bytes: meta.len(),
    })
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
    reject_protected_cockpit_read(&target_dir, rel_path)?;
    if !target_dir.is_dir() {
        return Err(FileApiError::NotFound(rel_path.to_owned()));
    }

    let mut entries = Vec::new();
    let mut inspected_repos: usize = 0;
    for entry_res in fs::read_dir(&target_dir)? {
        let entry = entry_res?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if HIDDEN_DIRS.contains(&name.as_str()) {
            continue;
        }
        let entry_path = entry.path();
        if reject_protected_cockpit_read(&entry_path, &name).is_err() {
            continue;
        }
        if entry.file_type().is_ok_and(|ft| ft.is_symlink()) {
            let Ok(resolved) = fs::canonicalize(&entry_path) else {
                continue;
            };
            if !resolved.starts_with(&canonical_root)
                || reject_protected_cockpit_read(&resolved, &name).is_err()
            {
                continue;
            }
        }
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let is_dir = meta.is_dir();
        let rel_display = entry_path
            .strip_prefix(&canonical_root)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| name.clone());

        let is_git_repo =
            is_dir && crate::git::has_contained_git_marker(&entry_path, &canonical_root);
        let summary = if is_git_repo && inspected_repos < crate::git::MAX_REPO_SUMMARIES_PER_DIR {
            inspected_repos = inspected_repos.saturating_add(1);
            crate::git::inspect_repo_summary(&entry_path)
        } else {
            None
        };

        entries.push(TreeEntry {
            name,
            path: rel_display,
            is_dir,
            size_bytes: meta.len(),
            is_git_repo,
            is_git_ignored: false,
            git_branch: summary.as_ref().and_then(|s| s.branch.clone()),
            git_ahead: summary.as_ref().map_or(0, |s| s.ahead),
            git_dirty: summary.as_ref().is_some_and(|s| s.dirty),
        });
    }

    if let Some(enclosing_repo) = crate::git::find_enclosing_git_repo(&target_dir, &canonical_root)
    {
        let names: Vec<String> = entries
            .iter()
            .filter(|e| !e.is_git_repo)
            .map(|e| e.name.clone())
            .collect();
        let ignored = crate::git::batch_check_ignored(&enclosing_repo, &target_dir, &names);
        for entry in &mut entries {
            if !entry.is_git_repo && ignored.contains(&entry.name) {
                entry.is_git_ignored = true;
            }
        }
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
    reject_protected_cockpit_read(&target, rel_path)?;
    let file = File::open(&target)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(FileApiError::NotFound(rel_path.to_owned()));
    }
    if meta.len() > MAX_VIEW_BYTES {
        return Err(FileApiError::FileTooLarge(rel_path.to_owned()));
    }

    let mut bytes = Vec::new();
    let max_plus_one = MAX_VIEW_BYTES.saturating_add(1);
    file.take(max_plus_one).read_to_end(&mut bytes)?;
    let read_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if read_len > MAX_VIEW_BYTES {
        return Err(FileApiError::FileTooLarge(rel_path.to_owned()));
    }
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
        size_bytes: read_len,
        is_binary,
        content,
    })
}

fn resolve_xdg_base(env_var: &str, home_sub: &[&str]) -> Option<PathBuf> {
    std::env::var_os(env_var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").filter(|v| !v.is_empty()).map(|h| {
                let mut p = PathBuf::from(h);
                for seg in home_sub {
                    p.push(seg);
                }
                p
            })
        })
}

fn check_protected_dirs(
    target: &Path,
    display_path: &str,
    action: &str,
    protected_roots: &[PathBuf],
) -> Result<(), FileApiError> {
    for raw_dir in protected_roots {
        if target.starts_with(raw_dir) || raw_dir.starts_with(target) {
            return Err(FileApiError::PathTraversal(format!(
                "{action} of protected path '{display_path}' is forbidden"
            )));
        }
        if let Ok(canonical_dir) = fs::canonicalize(raw_dir) {
            if target.starts_with(&canonical_dir) || canonical_dir.starts_with(target) {
                return Err(FileApiError::PathTraversal(format!(
                    "{action} of protected path '{display_path}' is forbidden"
                )));
            }
        }
    }
    Ok(())
}

/// Blocks reads of Cockpit's own config/state/cache directories (`$XDG_CONFIG_HOME/cockpit`, `$XDG_STATE_HOME/cockpit`, `$XDG_CACHE_HOME/cockpit`).
fn reject_protected_cockpit_read(target: &Path, display_path: &str) -> Result<(), FileApiError> {
    let mut roots = Vec::new();
    if let Some(cfg) = resolve_xdg_base("XDG_CONFIG_HOME", &[".config"]) {
        let base = fs::canonicalize(&cfg).unwrap_or(cfg);
        roots.push(base.join("cockpit"));
    }
    if let Some(state) = resolve_xdg_base("XDG_STATE_HOME", &[".local", "state"]) {
        let base = fs::canonicalize(&state).unwrap_or(state);
        roots.push(base.join("cockpit"));
    }
    if let Some(cache) = resolve_xdg_base("XDG_CACHE_HOME", &[".cache"]) {
        let base = fs::canonicalize(&cache).unwrap_or(cache);
        roots.push(base.join("cockpit"));
    }
    check_protected_dirs(target, display_path, "read", &roots)
}

/// Checks whether `target` falls inside (or is an ancestor of) protected host config/state/app directories.
fn reject_protected_config_write(target: &Path, display_path: &str) -> Result<(), FileApiError> {
    let mut roots = Vec::new();
    if let Some(cfg) = resolve_xdg_base("XDG_CONFIG_HOME", &[".config"]) {
        let base = fs::canonicalize(&cfg).unwrap_or(cfg);
        for sub in ["systemd", "containers", "cockpit"] {
            roots.push(base.join(sub));
        }
    }
    if let Some(state) = resolve_xdg_base("XDG_STATE_HOME", &[".local", "state"]) {
        let base = fs::canonicalize(&state).unwrap_or(state);
        roots.push(base.join("cockpit"));
    }
    if let Some(data) = resolve_xdg_base("XDG_DATA_HOME", &[".local", "share"]) {
        let base = fs::canonicalize(&data).unwrap_or(data);
        roots.push(base.join("applications"));
    }
    if let Some(cache) = resolve_xdg_base("XDG_CACHE_HOME", &[".cache"]) {
        let base = fs::canonicalize(&cache).unwrap_or(cache);
        roots.push(base.join("cockpit"));
    }
    check_protected_dirs(target, display_path, "write", &roots)
}

/// Atomically writes `content` to `workspace_root/rel_path` strictly if `expected_etag` matches.
pub fn write_file_atomic(
    workspace_root: &Path,
    rel_path: &str,
    expected_etag: &str,
    content: &str,
) -> Result<FileViewResponse, FileApiError> {
    let target = resolve_contained_path(workspace_root, rel_path)?;
    reject_protected_config_write(&target, rel_path)?;
    let existing_meta = fs::metadata(&target)?;
    if !existing_meta.is_file() {
        return Err(FileApiError::NotFound(rel_path.to_owned()));
    }
    if existing_meta.len() > MAX_VIEW_BYTES {
        return Err(FileApiError::FileTooLarge(rel_path.to_owned()));
    }
    let existing_perms = existing_meta.permissions();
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
        fs::set_permissions(&tmp_path, existing_perms)?;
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
    // Verify deepest existing ancestor (including dangling symlinks) cannot escape workspace_root,
    // and rebuild `resolved_candidate` through the canonical ancestor so in-workspace symlinks
    // cannot bypass `reject_protected_config_write`.
    let mut resolved_candidate = candidate.clone();
    let mut ancestor = candidate.parent();
    while let Some(dir) = ancestor {
        if let Ok(meta) = fs::symlink_metadata(dir) {
            let canonical_ancestor = if meta.file_type().is_symlink() {
                let Ok(c) = fs::canonicalize(dir) else {
                    return Err(FileApiError::PathTraversal(rel_path.to_owned()));
                };
                c
            } else {
                fs::canonicalize(dir)?
            };
            if !canonical_ancestor.starts_with(&canonical_root) {
                return Err(FileApiError::PathTraversal(rel_path.to_owned()));
            }
            if let Ok(suffix) = candidate.strip_prefix(dir) {
                resolved_candidate = canonical_ancestor.join(suffix);
            }
            break;
        }
        ancestor = dir.parent();
    }

    Ok((canonical_root, resolved_candidate, trimmed.to_owned()))
}

/// Creates a new file strictly inside `workspace_root`, rejecting overwrites and escapes.
pub fn create_file(
    workspace_root: &Path,
    rel_path: &str,
    content: &str,
) -> Result<FileViewResponse, FileApiError> {
    let (_root, target, normalized) = resolve_new_contained_path(workspace_root, rel_path)?;
    reject_protected_config_write(&target, &normalized)?;
    if fs::symlink_metadata(&target).is_ok() {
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
    reject_protected_config_write(&target, &normalized)?;
    if fs::symlink_metadata(&target).is_ok() {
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
        ..TreeEntry::default()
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
    reject_protected_config_write(&src, from_rel)?;
    reject_protected_config_write(&dst, &normalized_dst)?;
    if fs::symlink_metadata(&dst).is_ok() {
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
        ..TreeEntry::default()
    })
}

/// Deletes a file, symlink (unlinked without following), or directory strictly inside `workspace_root`.
pub fn delete_path(workspace_root: &Path, rel_path: &str) -> Result<(), FileApiError> {
    let canonical_root = fs::canonicalize(workspace_root)?;
    let trimmed = rel_path
        .trim()
        .trim_start_matches('/')
        .trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(FileApiError::InvalidPath(rel_path.to_owned()));
    }
    let rel = Path::new(trimmed);
    for component in rel.components() {
        if matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(FileApiError::PathTraversal(rel_path.to_owned()));
        }
    }
    let candidate = canonical_root.join(rel);
    let parent = candidate
        .parent()
        .ok_or_else(|| FileApiError::InvalidPath(rel_path.to_owned()))?;
    let canonical_parent = fs::canonicalize(parent).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            FileApiError::NotFound(rel_path.to_owned())
        } else {
            FileApiError::Io(err)
        }
    })?;
    if !canonical_parent.starts_with(&canonical_root) {
        return Err(FileApiError::PathTraversal(rel_path.to_owned()));
    }
    let Some(file_name) = candidate.file_name() else {
        return Err(FileApiError::InvalidPath(rel_path.to_owned()));
    };
    let safe_target = canonical_parent.join(file_name);
    reject_protected_config_write(&safe_target, rel_path)?;
    if safe_target == canonical_root {
        return Err(FileApiError::InvalidPath(rel_path.to_owned()));
    }
    let meta = fs::symlink_metadata(&safe_target).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            FileApiError::NotFound(rel_path.to_owned())
        } else {
            FileApiError::Io(err)
        }
    })?;
    if meta.file_type().is_symlink() {
        fs::remove_file(&safe_target)?;
    } else if meta.is_dir() {
        fs::remove_dir_all(&safe_target)?;
    } else {
        fs::remove_file(&safe_target)?;
    }
    Ok(())
}

/// Assigns deterministic, unique display slugs for each root folder in a multi-root workspace.
fn named_roots(roots: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut assigned = std::collections::HashSet::<String>::with_capacity(roots.len());
    let mut out = Vec::with_capacity(roots.len());
    for root in roots {
        let base = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "root".to_owned());
        let mut slug = base.clone();
        let mut suffix: usize = 2;
        while !assigned.insert(slug.clone()) {
            slug = format!("{base}-{suffix}");
            suffix = suffix.saturating_add(1);
        }
        out.push((slug, root.clone()));
    }
    out
}

fn split_multi_root<'a>(
    named: &'a [(String, PathBuf)],
    rel_path: &str,
) -> Result<(&'a str, &'a Path, String), FileApiError> {
    let trimmed = rel_path
        .trim()
        .trim_start_matches('/')
        .trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(FileApiError::InvalidPath(rel_path.to_owned()));
    }
    let (slug, inner) = match trimmed.split_once('/') {
        Some((s, rest)) => (s, rest.to_owned()),
        None => (trimmed, String::new()),
    };
    let Some((matched_slug, root_path)) = named.iter().find(|(s, _)| s == slug) else {
        return Err(FileApiError::NotFound(rel_path.to_owned()));
    };
    Ok((matched_slug.as_str(), root_path.as_path(), inner))
}

/// Lists directory entries across a single-root or multi-root workspace.
pub fn list_directory_multi(
    roots: &[PathBuf],
    rel_path: &str,
) -> Result<Vec<TreeEntry>, FileApiError> {
    if let [single] = roots {
        return list_directory(single, rel_path);
    }
    let named = named_roots(roots);
    let trimmed = rel_path
        .trim()
        .trim_start_matches('/')
        .trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(named
            .into_iter()
            .enumerate()
            .map(|(idx, (slug, root_path))| {
                let canonical_root = fs::canonicalize(&root_path).ok();
                let is_git_repo = canonical_root
                    .as_deref()
                    .is_some_and(|cr| crate::git::has_contained_git_marker(cr, cr));
                let summary = if is_git_repo && idx < crate::git::MAX_REPO_SUMMARIES_PER_DIR {
                    crate::git::inspect_repo_summary(&root_path)
                } else {
                    None
                };
                TreeEntry {
                    name: slug.clone(),
                    path: slug,
                    is_dir: true,
                    size_bytes: 0,
                    is_git_repo,
                    is_git_ignored: false,
                    git_branch: summary.as_ref().and_then(|s| s.branch.clone()),
                    git_ahead: summary.as_ref().map_or(0, |s| s.ahead),
                    git_dirty: summary.as_ref().is_some_and(|s| s.dirty),
                }
            })
            .collect());
    }
    let (slug, root_dir, inner) = split_multi_root(&named, trimmed)?;
    let mut entries = list_directory(root_dir, &inner)?;
    for entry in &mut entries {
        entry.path = format!("{slug}/{}", entry.path);
    }
    Ok(entries)
}

pub fn read_file_view_multi(
    roots: &[PathBuf],
    rel_path: &str,
) -> Result<FileViewResponse, FileApiError> {
    if let [single] = roots {
        return read_file_view(single, rel_path);
    }
    let named = named_roots(roots);
    let (slug, root_dir, inner) = split_multi_root(&named, rel_path)?;
    let mut view = read_file_view(root_dir, &inner)?;
    view.path = format!("{slug}/{}", view.path);
    Ok(view)
}

pub fn head_raw_media_multi(
    roots: &[PathBuf],
    rel_path: &str,
) -> Result<RawMediaMeta, FileApiError> {
    if let [single] = roots {
        return head_raw_media(single, rel_path);
    }
    let named = named_roots(roots);
    let (_slug, root_dir, inner) = split_multi_root(&named, rel_path)?;
    head_raw_media(root_dir, &inner)
}

pub fn read_raw_media_multi(
    roots: &[PathBuf],
    rel_path: &str,
) -> Result<RawMediaResponse, FileApiError> {
    if let [single] = roots {
        return read_raw_media(single, rel_path);
    }
    let named = named_roots(roots);
    let (_slug, root_dir, inner) = split_multi_root(&named, rel_path)?;
    read_raw_media(root_dir, &inner)
}

pub fn write_raw_png_multi(
    roots: &[PathBuf],
    rel_path: &str,
    bytes: &[u8],
) -> Result<RawMediaMeta, FileApiError> {
    if let [single] = roots {
        return write_raw_png_atomic(single, rel_path, bytes);
    }
    let named = named_roots(roots);
    let (_slug, root_dir, inner) = split_multi_root(&named, rel_path)?;
    write_raw_png_atomic(root_dir, &inner, bytes)
}

fn collect_index_recursive(
    canonical_root: &Path,
    dir: &Path,
    prefix: Option<&str>,
    depth: usize,
    visited_dirs: &mut usize,
    out: &mut Vec<String>,
) {
    if depth > 10 || out.len() >= MAX_INDEX_FILES || *visited_dirs >= MAX_INDEX_DIRS {
        return;
    }
    *visited_dirs = visited_dirs.saturating_add(1);
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    for entry_res in read_dir {
        if out.len() >= MAX_INDEX_FILES {
            return;
        }
        let Ok(entry) = entry_res else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if INDEX_SKIP_DIRS.contains(&name.as_str()) {
            continue;
        }
        let Ok(meta) = entry.file_type() else {
            continue;
        };
        if meta.is_symlink() {
            continue;
        }
        let path = entry.path();
        if reject_protected_cockpit_read(&path, &name).is_err() {
            continue;
        }
        if meta.is_dir() {
            if subdirs.len() < MAX_INDEX_DIRS {
                subdirs.push(path);
            }
        } else if meta.is_file() {
            if let Ok(rel) = path.strip_prefix(canonical_root) {
                let rel_str = rel.to_string_lossy().into_owned();
                let display = match prefix {
                    Some(slug) => format!("{slug}/{rel_str}"),
                    None => rel_str,
                };
                out.push(display);
            }
        }
    }
    for sub in subdirs {
        if out.len() >= MAX_INDEX_FILES || *visited_dirs >= MAX_INDEX_DIRS {
            break;
        }
        collect_index_recursive(
            canonical_root,
            &sub,
            prefix,
            depth.saturating_add(1),
            visited_dirs,
            out,
        );
    }
}

/// Returns a bounded, sorted list of relative file paths across all workspace roots for Quick Open (`Ctrl+P`).
pub fn list_workspace_file_index(roots: &[PathBuf]) -> Result<Vec<String>, FileApiError> {
    let mut out = Vec::new();
    let mut visited_dirs = 0_usize;
    if let [single] = roots {
        let canonical = fs::canonicalize(single)?;
        collect_index_recursive(&canonical, &canonical, None, 0, &mut visited_dirs, &mut out);
    } else {
        for (slug, root) in named_roots(roots) {
            if let Ok(canonical) = fs::canonicalize(&root) {
                collect_index_recursive(
                    &canonical,
                    &canonical,
                    Some(&slug),
                    0,
                    &mut visited_dirs,
                    &mut out,
                );
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Atomically duplicates an existing file inside `workspace_root` to `<stem> copy[ N][.<ext>]`
/// without overwriting existing files (hard-link commit + bounded single-fd copy + `sync_all`).
pub fn duplicate_file(workspace_root: &Path, rel_path: &str) -> Result<TreeEntry, FileApiError> {
    let canonical_root = fs::canonicalize(workspace_root)?;
    let src = resolve_contained_path(&canonical_root, rel_path)?;
    reject_protected_cockpit_read(&src, rel_path)?;
    reject_protected_config_write(&src, rel_path)?;
    let src_file = File::open(&src)?;
    let src_meta = src_file.metadata()?;
    if !src_meta.is_file() {
        return Err(FileApiError::InvalidPath(
            "only regular files can be duplicated".to_owned(),
        ));
    }
    if src_meta.len() > MAX_MEDIA_BYTES {
        return Err(FileApiError::FileTooLarge(rel_path.to_owned()));
    }
    let parent = src
        .parent()
        .ok_or_else(|| FileApiError::InvalidPath(rel_path.to_owned()))?;
    let stem = src
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| FileApiError::InvalidPath(rel_path.to_owned()))?;
    let ext = src.extension().and_then(|e| e.to_str());

    let tmp_path = parent.join(format!(".cockpit-dup-{}.tmp", Uuid::new_v4()));
    let max_plus_one = MAX_MEDIA_BYTES.saturating_add(1);
    let copied_bytes = (|| -> Result<u64, std::io::Error> {
        let mut tmp_file = File::create(&tmp_path)?;
        let n = std::io::copy(&mut src_file.take(max_plus_one), &mut tmp_file)?;
        tmp_file.sync_all()?;
        Ok(n)
    })();
    let copied_len = match copied_bytes {
        Ok(n) if n > MAX_MEDIA_BYTES => {
            let _ = fs::remove_file(&tmp_path);
            return Err(FileApiError::FileTooLarge(rel_path.to_owned()));
        }
        Ok(n) => n,
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(FileApiError::Io(err));
        }
    };

    for idx in 1_u32..=99 {
        let candidate_name = match (idx, ext) {
            (1, Some(e)) => format!("{stem} copy.{e}"),
            (1, None) => format!("{stem} copy"),
            (n, Some(e)) => format!("{stem} copy {n}.{e}"),
            (n, None) => format!("{stem} copy {n}"),
        };
        let dest_rel = parent
            .strip_prefix(&canonical_root)
            .ok()
            .and_then(|p| {
                let s = p.to_string_lossy();
                if s.is_empty() {
                    None
                } else {
                    Some(format!("{s}/{candidate_name}"))
                }
            })
            .unwrap_or_else(|| candidate_name.clone());

        let (_root, dest_path, normalized) =
            match resolve_new_contained_path(&canonical_root, &dest_rel) {
                Ok(res) => res,
                Err(err) => {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(err);
                }
            };
        if let Err(err) = reject_protected_config_write(&dest_path, &normalized) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        match fs::hard_link(&tmp_path, &dest_path) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp_path);
                let final_name = dest_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or(candidate_name);
                return Ok(TreeEntry {
                    name: final_name,
                    path: normalized,
                    is_dir: false,
                    size_bytes: copied_len,
                    ..TreeEntry::default()
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(FileApiError::Io(err));
            }
        }
    }

    let _ = fs::remove_file(&tmp_path);
    Err(FileApiError::AlreadyExists(rel_path.to_owned()))
}

pub fn duplicate_file_multi(roots: &[PathBuf], rel_path: &str) -> Result<TreeEntry, FileApiError> {
    if let [single] = roots {
        return duplicate_file(single, rel_path);
    }
    let named = named_roots(roots);
    let (slug, root_dir, inner) = split_multi_root(&named, rel_path)?;
    let mut entry = duplicate_file(root_dir, &inner)?;
    entry.path = format!("{slug}/{}", entry.path);
    Ok(entry)
}

/// Atomically writes an uploaded file (<= 25 MiB) strictly inside `workspace_root`.
/// Auto-suffixes (`name (1).ext`) on collision so OS drag-and-drop never silently overwrites existing files.
pub fn upload_file_atomic(
    workspace_root: &Path,
    rel_path: &str,
    bytes: &[u8],
) -> Result<TreeEntry, FileApiError> {
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err(FileApiError::FileTooLarge(rel_path.to_owned()));
    }
    let (canonical_root, initial_target, initial_norm) =
        resolve_new_contained_path(workspace_root, rel_path)?;
    reject_protected_config_write(&initial_target, &initial_norm)?;
    let parent = initial_target
        .parent()
        .ok_or_else(|| FileApiError::InvalidPath(initial_norm.clone()))?;
    fs::create_dir_all(parent)?;

    let tmp_path = parent.join(format!(".cockpit-upload-{}.tmp", Uuid::new_v4()));
    let write_res = (|| -> Result<(), std::io::Error> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(FileApiError::Io(err));
    }

    let stem = initial_target
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("upload");
    let ext = initial_target.extension().and_then(|e| e.to_str());
    let parent_rel = parent
        .strip_prefix(&canonical_root)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    for idx in 0_u32..=99 {
        let candidate_rel = if idx == 0 {
            initial_norm.clone()
        } else {
            let suffixed = match ext {
                Some(e) => format!("{stem} ({idx}).{e}"),
                None => format!("{stem} ({idx})"),
            };
            if parent_rel.is_empty() {
                suffixed
            } else {
                format!("{parent_rel}/{suffixed}")
            }
        };
        let (_root, target, normalized) =
            resolve_new_contained_path(&canonical_root, &candidate_rel)?;
        reject_protected_config_write(&target, &normalized)?;
        match fs::hard_link(&tmp_path, &target) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp_path);
                let name = target
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| normalized.clone());
                return Ok(TreeEntry {
                    name,
                    path: normalized,
                    is_dir: false,
                    size_bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
                    ..TreeEntry::default()
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(FileApiError::Io(err));
            }
        }
    }

    let _ = fs::remove_file(&tmp_path);
    Err(FileApiError::AlreadyExists(initial_norm))
}

pub fn upload_file_multi(
    roots: &[PathBuf],
    rel_path: &str,
    bytes: &[u8],
) -> Result<TreeEntry, FileApiError> {
    if let [single] = roots {
        return upload_file_atomic(single, rel_path, bytes);
    }
    let named = named_roots(roots);
    let (slug, root_dir, inner) = split_multi_root(&named, rel_path)?;
    let mut entry = upload_file_atomic(root_dir, &inner, bytes)?;
    entry.path = format!("{slug}/{}", entry.path);
    Ok(entry)
}

pub fn write_file_atomic_multi(
    roots: &[PathBuf],
    rel_path: &str,
    expected_etag: &str,
    content: &str,
) -> Result<FileViewResponse, FileApiError> {
    if let [single] = roots {
        return write_file_atomic(single, rel_path, expected_etag, content);
    }
    let named = named_roots(roots);
    let (slug, root_dir, inner) = split_multi_root(&named, rel_path)?;
    let mut view = write_file_atomic(root_dir, &inner, expected_etag, content)?;
    view.path = format!("{slug}/{}", view.path);
    Ok(view)
}

pub fn create_file_multi(
    roots: &[PathBuf],
    rel_path: &str,
    content: &str,
) -> Result<FileViewResponse, FileApiError> {
    if let [single] = roots {
        return create_file(single, rel_path, content);
    }
    let named = named_roots(roots);
    let (slug, root_dir, inner) = split_multi_root(&named, rel_path)?;
    if inner.is_empty() {
        return Err(FileApiError::InvalidPath(rel_path.to_owned()));
    }
    let mut view = create_file(root_dir, &inner, content)?;
    view.path = format!("{slug}/{}", view.path);
    Ok(view)
}

pub fn create_directory_multi(
    roots: &[PathBuf],
    rel_path: &str,
) -> Result<TreeEntry, FileApiError> {
    if let [single] = roots {
        return create_directory(single, rel_path);
    }
    let named = named_roots(roots);
    let (slug, root_dir, inner) = split_multi_root(&named, rel_path)?;
    if inner.is_empty() {
        return Err(FileApiError::InvalidPath(rel_path.to_owned()));
    }
    let mut entry = create_directory(root_dir, &inner)?;
    entry.path = format!("{slug}/{}", entry.path);
    Ok(entry)
}

pub fn rename_path_multi(
    roots: &[PathBuf],
    from_rel: &str,
    to_rel: &str,
) -> Result<TreeEntry, FileApiError> {
    if let [single] = roots {
        return rename_path(single, from_rel, to_rel);
    }
    let named = named_roots(roots);
    let (from_slug, from_root, from_inner) = split_multi_root(&named, from_rel)?;
    let (to_slug, to_root, to_inner) = split_multi_root(&named, to_rel)?;
    if from_inner.is_empty() || to_inner.is_empty() {
        return Err(FileApiError::InvalidPath(from_rel.to_owned()));
    }
    if from_slug == to_slug {
        let mut entry = rename_path(from_root, &from_inner, &to_inner)?;
        entry.path = format!("{to_slug}/{}", entry.path);
        return Ok(entry);
    }
    // Cross-root move inside the same multi-root workspace.
    let canonical_from_root = fs::canonicalize(from_root)?;
    let src = resolve_contained_path(&canonical_from_root, &from_inner)?;
    if src == canonical_from_root {
        return Err(FileApiError::InvalidPath(from_rel.to_owned()));
    }
    let (_dst_root, dst, normalized_dst) = resolve_new_contained_path(to_root, &to_inner)?;
    reject_protected_config_write(&src, from_rel)?;
    reject_protected_config_write(&dst, &normalized_dst)?;
    if fs::symlink_metadata(&dst).is_ok() {
        return Err(FileApiError::AlreadyExists(format!(
            "{to_slug}/{normalized_dst}"
        )));
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Err(err) = fs::rename(&src, &dst) {
        if err.kind() == std::io::ErrorKind::CrossesDevices && src.is_file() {
            fs::copy(&src, &dst)?;
            fs::remove_file(&src)?;
        } else {
            return Err(FileApiError::Io(err));
        }
    }
    let meta = fs::metadata(&dst)?;
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| normalized_dst.clone());
    Ok(TreeEntry {
        name,
        path: format!("{to_slug}/{normalized_dst}"),
        is_dir: meta.is_dir(),
        size_bytes: meta.len(),
        ..TreeEntry::default()
    })
}

pub fn delete_path_multi(roots: &[PathBuf], rel_path: &str) -> Result<(), FileApiError> {
    if let [single] = roots {
        return delete_path(single, rel_path);
    }
    let named = named_roots(roots);
    let (_slug, root_dir, inner) = split_multi_root(&named, rel_path)?;
    if inner.is_empty() {
        return Err(FileApiError::InvalidPath(rel_path.to_owned()));
    }
    delete_path(root_dir, &inner)
}

#[cfg(test)]
mod tests {
    use super::{reject_protected_cockpit_read, reject_protected_config_write, FileApiError};
    use std::path::PathBuf;

    #[test]
    fn blocks_cockpit_state_reads_and_state_and_app_writes() {
        let state_home = std::env::var_os("XDG_STATE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".local/state"))
            });
        if let Some(state_base) = state_home {
            let secret = state_base.join("cockpit").join("lan-auth.json");
            assert!(matches!(
                reject_protected_cockpit_read(&secret, "lan-auth.json"),
                Err(FileApiError::PathTraversal(_))
            ));
            assert!(matches!(
                reject_protected_config_write(&secret, "lan-auth.json"),
                Err(FileApiError::PathTraversal(_))
            ));
        }
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".local/share"))
            });
        if let Some(data_base) = data_home {
            let desktop = data_base.join("applications").join("cockpit.desktop");
            assert!(matches!(
                reject_protected_config_write(&desktop, "cockpit.desktop"),
                Err(FileApiError::PathTraversal(_))
            ));
        }
    }
}
