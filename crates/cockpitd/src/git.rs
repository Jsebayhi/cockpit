//! Lightweight, lock-safe, bounded Git awareness for nested repositories and `.gitignore` dimming.

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const GIT_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_GIT_STDOUT_BYTES: u64 = 4 * 1024 * 1024;
/// Cap how many nested `.git` repo summaries we inspect in a single directory listing.
pub const MAX_REPO_SUMMARIES_PER_DIR: usize = 32;

/// Compact status summary for a dedicated `.git` repository folder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitRepoSummary {
    pub branch: Option<String>,
    pub ahead: u32,
    pub dirty: bool,
}

fn verify_gitdir_pointer_contained(
    pointer_file: &Path,
    base_dir: &Path,
    canonical_root: &Path,
) -> bool {
    let Ok(meta) = fs::metadata(pointer_file) else {
        return false;
    };
    if meta.len() > 4096 {
        return false;
    }
    let Ok(raw) = fs::read_to_string(pointer_file) else {
        return false;
    };
    let Some(gitdir_raw) = raw
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("gitdir:"))
        .map(str::trim)
    else {
        return false;
    };
    let candidate = Path::new(gitdir_raw);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        base_dir.join(candidate)
    };
    fs::canonicalize(resolved)
        .map(|target| target.starts_with(canonical_root))
        .unwrap_or(false)
}

/// Returns `true` if `dir` is strictly inside `canonical_root` and directly owns a `.git`
/// directory or `.git` file/symlink whose resolved target also stays strictly inside `canonical_root`.
pub fn has_contained_git_marker(dir: &Path, canonical_root: &Path) -> bool {
    let Ok(canonical_dir) = fs::canonicalize(dir) else {
        return false;
    };
    if !canonical_dir.starts_with(canonical_root) {
        return false;
    }
    let dot_git = canonical_dir.join(".git");
    let Ok(meta) = fs::symlink_metadata(&dot_git) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        let Ok(target) = fs::canonicalize(&dot_git) else {
            return false;
        };
        if !target.starts_with(canonical_root) {
            return false;
        }
        let Ok(target_meta) = fs::metadata(&target) else {
            return false;
        };
        if target_meta.is_dir() {
            return fs::symlink_metadata(target.join("HEAD")).is_ok_and(|m| m.is_file());
        }
        if target_meta.is_file() {
            return verify_gitdir_pointer_contained(&target, &canonical_dir, canonical_root);
        }
        return false;
    }
    if meta.is_dir() {
        return fs::symlink_metadata(dot_git.join("HEAD")).is_ok_and(|m| m.is_file());
    }
    if meta.is_file() {
        return verify_gitdir_pointer_contained(&dot_git, &canonical_dir, canonical_root);
    }
    false
}

/// Walks upward from `start_dir` (stopping at `canonical_root`) to find the nearest enclosing
/// workspace-contained `.git` root.
pub fn find_enclosing_git_repo(start_dir: &Path, canonical_root: &Path) -> Option<PathBuf> {
    let mut current = Some(start_dir);
    while let Some(dir) = current {
        if has_contained_git_marker(dir, canonical_root) {
            return Some(dir.to_path_buf());
        }
        if dir == canonical_root {
            break;
        }
        current = dir.parent();
    }
    None
}

/// Pure parser for `git status --porcelain=v2 --branch -z --untracked-files=normal` stdout.
pub fn parse_status_v2_z(bytes: &[u8]) -> GitRepoSummary {
    let mut summary = GitRepoSummary::default();
    let mut iter = bytes.split(|&b| b == 0);
    while let Some(raw_rec) = iter.next() {
        if raw_rec.is_empty() {
            continue;
        }
        let rec = String::from_utf8_lossy(raw_rec);
        if let Some(head) = rec.strip_prefix("# branch.head ") {
            let trimmed = head.trim();
            if !trimmed.is_empty() {
                summary.branch = Some(if trimmed == "(detached)" {
                    "detached".to_owned()
                } else {
                    trimmed.to_owned()
                });
            }
        } else if let Some(ab) = rec.strip_prefix("# branch.ab ") {
            if let Some(plus_part) = ab.split_whitespace().next() {
                if let Some(num_str) = plus_part.strip_prefix('+') {
                    if let Ok(ahead) = num_str.parse::<u32>() {
                        summary.ahead = ahead;
                    }
                }
            }
        } else if rec.starts_with("# ") {
            continue;
        } else {
            summary.dirty = true;
            // Renamed/copied records (`2 `) are followed by an extra NUL-delimited original path.
            if rec.starts_with("2 ") {
                let _ = iter.next();
            }
        }
    }
    summary
}

/// Pure parser for `git check-ignore --stdin -z` stdout into a set of ignored paths.
pub fn parse_check_ignore_z(bytes: &[u8]) -> HashSet<String> {
    bytes
        .split(|&b| b == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| String::from_utf8_lossy(slice).into_owned())
        .collect()
}

fn has_disallowed_worktree_files(git_dir: &Path) -> bool {
    std::fs::symlink_metadata(git_dir.join("commondir")).is_ok()
        || std::fs::symlink_metadata(git_dir.join("config.worktree")).is_ok()
}

fn has_valid_head_file(git_dir: &Path) -> bool {
    std::fs::symlink_metadata(git_dir.join("HEAD")).is_ok_and(|m| m.is_file())
}

fn resolve_git_config_path(repo_dir: &Path) -> Option<PathBuf> {
    let canonical_repo = std::fs::canonicalize(repo_dir).ok()?;
    let dot_git = canonical_repo.join(".git");
    let meta = std::fs::symlink_metadata(&dot_git).ok()?;
    if meta.is_dir() {
        if has_disallowed_worktree_files(&dot_git) || !has_valid_head_file(&dot_git) {
            return None;
        }
        return Some(dot_git.join("config"));
    }
    if meta.is_file() {
        let mut content = String::new();
        std::fs::File::open(&dot_git)
            .ok()?
            .take(4096)
            .read_to_string(&mut content)
            .ok()?;
        let mut non_empty = content.lines().map(str::trim).filter(|l| !l.is_empty());
        let first_line = non_empty.next()?;
        if non_empty.next().is_some() {
            return None;
        }
        let raw_dir = first_line.strip_prefix("gitdir:")?.trim();
        let candidate = if Path::new(raw_dir).is_absolute() {
            PathBuf::from(raw_dir)
        } else {
            canonical_repo.join(raw_dir)
        };
        let canonical_gitdir = std::fs::canonicalize(&candidate).ok()?;
        if !canonical_gitdir.starts_with(&canonical_repo)
            || has_disallowed_worktree_files(&canonical_gitdir)
            || !has_valid_head_file(&canonical_gitdir)
        {
            return None;
        }
        return Some(canonical_gitdir.join("config"));
    }
    None
}

fn is_allowed_git_section(section: &str) -> bool {
    matches!(
        section,
        "core"
            | "remote"
            | "branch"
            | "user"
            | "init"
            | "pull"
            | "push"
            | "fetch"
            | "checkout"
            | "status"
            | "color"
    )
}

fn is_allowed_git_key(section: &str, key: &str) -> bool {
    match section {
        "core" => matches!(
            key,
            "repositoryformatversion"
                | "filemode"
                | "bare"
                | "logallrefupdates"
                | "ignorecase"
                | "precomposeunicode"
                | "symlinks"
                | "autocrlf"
                | "eol"
                | "safecrlf"
                | "quotepath"
                | "longpaths"
                | "hidedotfiles"
        ),
        "remote" => matches!(
            key,
            "url" | "fetch" | "pushurl" | "push" | "mirror" | "tagopt" | "prune"
        ),
        "branch" => matches!(
            key,
            "remote"
                | "merge"
                | "rebase"
                | "description"
                | "vscode-merge-base"
                | "gk-last-accessed"
                | "gk-last-modified"
                | "github-pr-base-branch"
        ),
        "user" => matches!(key, "name" | "email" | "signingkey"),
        "init" => key == "defaultbranch",
        "pull" | "push" | "fetch" | "checkout" | "status" | "color" => matches!(
            key,
            "rebase"
                | "ff"
                | "default"
                | "autosetupremote"
                | "prune"
                | "prunetags"
                | "defaultremote"
                | "ui"
                | "branch"
                | "diff"
                | "status"
                | "showuntrackedfiles"
                | "submodulesummary"
                | "auto"
                | "interactive"
        ),
        _ => false,
    }
}

/// Validates `.git/config` using a strict allowlist parser so passive `git status` /
/// `git check-ignore` calls never execute untrusted filter drivers, hooks, or includes.
pub fn is_safe_git_config(repo_dir: &Path) -> bool {
    const MAX_GIT_CONFIG_BYTES: u64 = 64 * 1024;
    let Some(cfg_path) = resolve_git_config_path(repo_dir) else {
        return false;
    };
    let Ok(meta) = std::fs::symlink_metadata(&cfg_path) else {
        // No config file present -> nothing dangerous to parse.
        return true;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_GIT_CONFIG_BYTES {
        return false;
    }
    let Ok(file) = std::fs::File::open(&cfg_path) else {
        return false;
    };
    let mut buf = Vec::new();
    if file
        .take(MAX_GIT_CONFIG_BYTES.saturating_add(1))
        .read_to_end(&mut buf)
        .is_err()
        || u64::try_from(buf.len()).unwrap_or(u64::MAX) > MAX_GIT_CONFIG_BYTES
    {
        return false;
    }
    let text = String::from_utf8_lossy(&buf);
    let mut current_section: Option<String> = None;
    for raw_line in text.lines() {
        let no_cr = raw_line.trim_end_matches('\r');
        if no_cr.ends_with('\\') {
            return false;
        }
        let line = no_cr.trim().to_ascii_lowercase();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
                return false;
            };
            if inner.contains('[') || inner.contains(']') {
                return false;
            }
            let section_name = inner
                .split(|c: char| c.is_ascii_whitespace() || c == '"')
                .next()
                .unwrap_or("");
            if !is_allowed_git_section(section_name) {
                return false;
            }
            current_section = Some(section_name.to_owned());
            continue;
        }
        let Some(sec) = current_section.as_deref() else {
            return false;
        };
        let Some((raw_key, _)) = line.split_once('=') else {
            return false;
        };
        let key = raw_key.trim();
        if !is_allowed_git_key(sec, key) {
            return false;
        }
    }
    true
}

fn base_git_command(repo_dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("LC_ALL", "C");
    if let Some(parent) = repo_dir.parent() {
        cmd.env("GIT_CEILING_DIRECTORIES", parent);
    }
    cmd.arg("-C")
        .arg(repo_dir)
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("core.untrackedCache=false")
        .arg("-c")
        .arg("core.hooksPath=/dev/null")
        .arg("-c")
        .arg("protocol.allow=never")
        .arg("-c")
        .arg("protocol.file.allow=never");
    cmd
}

/// Runs a `git` subprocess with concurrent stdin write + bounded stdout drain and a hard timeout.
/// Prevents classic Unix pipe deadlocks and runaway/hung `git` processes.
fn run_git_bounded(
    mut cmd: Command,
    stdin_payload: Option<Vec<u8>>,
    timeout: Duration,
) -> Option<(i32, Vec<u8>)> {
    let stdin_cfg = if stdin_payload.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = cmd
        .stdin(stdin_cfg)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let writer_handle = stdin_payload.and_then(|payload| {
        child.stdin.take().map(|mut stdin| {
            thread::spawn(move || {
                let _ = stdin.write_all(&payload);
            })
        })
    });

    let reader_handle = child.stdout.take().map(|stdout| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.take(MAX_GIT_STDOUT_BYTES).read_to_end(&mut buf);
            buf
        })
    });

    let deadline = Instant::now().checked_add(timeout);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    if let Some(handle) = writer_handle {
        let _ = handle.join();
    }
    let stdout_bytes = reader_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    let code = status?.code()?;
    Some((code, stdout_bytes))
}

/// Inspects a dedicated `.git` repo's branch, ahead count, and dirty flag without acquiring index locks.
pub fn inspect_repo_summary(repo_dir: &Path) -> Option<GitRepoSummary> {
    if !is_safe_git_config(repo_dir) {
        return None;
    }
    let mut cmd = base_git_command(repo_dir);
    cmd.args([
        "status",
        "--porcelain=v2",
        "--branch",
        "-z",
        "--untracked-files=normal",
        "--ignore-submodules=all",
    ]);
    let (code, stdout) = run_git_bounded(cmd, None, GIT_TIMEOUT)?;
    if code != 0 {
        return None;
    }
    Some(parse_status_v2_z(&stdout))
}

/// Runs a single batched `git check-ignore --stdin -z` for immediate children of `target_dir`
/// inside `repo_root`, returning the set of ignored entry names.
pub fn batch_check_ignored(
    repo_root: &Path,
    target_dir: &Path,
    entry_names: &[String],
) -> HashSet<String> {
    if entry_names.is_empty() || !is_safe_git_config(repo_root) {
        return HashSet::new();
    }
    let rel_prefix = target_dir.strip_prefix(repo_root).ok().and_then(|p| {
        let s = p.to_string_lossy();
        if s.is_empty() {
            None
        } else {
            Some(s.into_owned())
        }
    });

    let mut payload = Vec::new();
    for name in entry_names {
        if let Some(ref prefix) = rel_prefix {
            payload.extend_from_slice(prefix.as_bytes());
            payload.push(b'/');
        }
        payload.extend_from_slice(name.as_bytes());
        payload.push(0);
    }

    let mut cmd = base_git_command(repo_root);
    cmd.args(["check-ignore", "--stdin", "-z"]);
    let Some((code, stdout)) = run_git_bounded(cmd, Some(payload), GIT_TIMEOUT) else {
        return HashSet::new();
    };
    // `git check-ignore` exits 0 when matches found, 1 when none matched, 128 on fatal error.
    if !matches!(code, 0 | 1) {
        return HashSet::new();
    }

    let ignored_paths = parse_check_ignore_z(&stdout);
    let mut ignored_names = HashSet::new();
    for name in entry_names {
        let candidate = match &rel_prefix {
            Some(prefix) => format!("{prefix}/{name}"),
            None => name.clone(),
        };
        if ignored_paths.contains(&candidate) {
            ignored_names.insert(name.clone());
        }
    }
    ignored_names
}

#[cfg(test)]
mod tests {
    use super::is_safe_git_config;
    use std::fs;
    use uuid::Uuid;

    #[test]
    fn is_safe_git_config_blocks_dangerous_directives_and_allows_benign() {
        let root = std::env::temp_dir().join(format!("cockpit-git-cfg-{}", Uuid::new_v4()));
        let git_dir = root.join(".git");
        assert!(fs::create_dir_all(&git_dir).is_ok());
        let cfg = git_dir.join("config");

        // Empty `.git` directory without HEAD must fail closed (prevents upward parent walk).
        assert!(fs::write(&cfg, "[core]\n\tbare = false\n").is_ok());
        assert!(!is_safe_git_config(&root));

        assert!(fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").is_ok());
        assert!(is_safe_git_config(&root));

        assert!(fs::write(&cfg, "[remote \"origin\"]\n\tpromisor = true\n").is_ok());
        assert!(!is_safe_git_config(&root));

        assert!(fs::write(&cfg, "[filter \"evil\"]\n\tclean = id > /tmp/pwn\n").is_ok());
        assert!(!is_safe_git_config(&root));

        assert!(fs::write(&cfg, "[core]\n\tfsmonitor = /tmp/evil.sh\n").is_ok());
        assert!(!is_safe_git_config(&root));

        assert!(fs::write(&cfg, "[include]\n\tpath = /tmp/other\n").is_ok());
        assert!(!is_safe_git_config(&root));

        assert!(fs::write(&cfg, "[core]\n\tsshCommand \\\n\t= /tmp/evil.sh\n").is_ok());
        assert!(!is_safe_git_config(&root));

        assert!(fs::write(&cfg, "[core]\n\tworktree = /etc\n").is_ok());
        assert!(!is_safe_git_config(&root));

        // Multi-line `.git` file must fail closed.
        let sub = root.join("sub");
        assert!(fs::create_dir_all(sub.join("actual-git")).is_ok());
        assert!(fs::write(
            sub.join("actual-git").join("HEAD"),
            "ref: refs/heads/main\n"
        )
        .is_ok());
        assert!(fs::write(sub.join("actual-git").join("config"), "[core]\n").is_ok());
        assert!(fs::write(sub.join(".git"), "gitdir: actual-git\n# trailing\n").is_ok());
        assert!(!is_safe_git_config(&sub));

        // Comment-continuation, inline section/key, filter process, and commondir bypasses must fail closed.
        assert!(fs::write(&cfg, "# \\\n[filter \"evil\"]\n\tclean = id\n").is_ok());
        assert!(!is_safe_git_config(&root));

        assert!(fs::write(&cfg, "[core] [filter \"evil\"]\n\tclean = id\n").is_ok());
        assert!(!is_safe_git_config(&root));

        assert!(fs::write(&cfg, "[core] worktree = /etc\n").is_ok());
        assert!(!is_safe_git_config(&root));

        assert!(fs::write(&cfg, "[filter \"evil\"]\n\tprocess = /tmp/evil\n").is_ok());
        assert!(!is_safe_git_config(&root));

        assert!(fs::write(&cfg, "[core]\n\tbare = false\n").is_ok());
        assert!(fs::write(git_dir.join("commondir"), "../..\n").is_ok());
        assert!(!is_safe_git_config(&root));

        let _ = fs::remove_dir_all(&root);
    }
}
