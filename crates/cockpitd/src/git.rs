//! Lightweight, lock-safe Git awareness for nested repositories and `.gitignore` dimming.

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Compact status summary for a dedicated `.git` repository folder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitRepoSummary {
    pub branch: Option<String>,
    pub ahead: u32,
    pub dirty: bool,
}

/// Returns `true` if `dir` directly owns a `.git` directory or `.git` file (worktree/submodule).
pub fn has_git_marker(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join(".git")).is_ok()
}

/// Walks upward from `start_dir` (stopping at `boundary_root`) to find the nearest enclosing `.git` root.
pub fn find_enclosing_git_repo(start_dir: &Path, boundary_root: &Path) -> Option<PathBuf> {
    let mut current = Some(start_dir);
    while let Some(dir) = current {
        if has_git_marker(dir) {
            return Some(dir.to_path_buf());
        }
        if dir == boundary_root {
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

fn base_git_command(repo_dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("LC_ALL", "C")
        .arg("-C")
        .arg(repo_dir)
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("core.untrackedCache=false");
    cmd
}

/// Inspects a dedicated `.git` repo's branch, ahead count, and dirty flag without acquiring index locks.
pub fn inspect_repo_summary(repo_dir: &Path) -> Option<GitRepoSummary> {
    let output = base_git_command(repo_dir)
        .args([
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=normal",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(parse_status_v2_z(&output.stdout))
}

/// Runs a single batched `git check-ignore --stdin -z` for immediate children of `target_dir`
/// inside `repo_root`, returning the set of ignored entry names.
pub fn batch_check_ignored(
    repo_root: &Path,
    target_dir: &Path,
    entry_names: &[String],
) -> HashSet<String> {
    if entry_names.is_empty() {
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

    let Ok(mut child) = base_git_command(repo_root)
        .args(["check-ignore", "--stdin", "-z"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return HashSet::new();
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&payload);
    }
    let Ok(output) = child.wait_with_output() else {
        return HashSet::new();
    };
    // `git check-ignore` exits 0 when matches found, 1 when none matched, 128 on fatal error.
    if !matches!(output.status.code(), Some(0 | 1)) {
        return HashSet::new();
    }

    let ignored_paths = parse_check_ignore_z(&output.stdout);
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
