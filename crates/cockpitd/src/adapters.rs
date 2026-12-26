//! Declarative Tool Adapters (`~/.config/cockpit/agents/*.json` + built-in defaults)
//! and zero-fork native `/proc/<pid>/fd` session-ID detection.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cockpit_core::{ImagePasteMode, RecoverableSession};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::paths::cockpit_config_dir;

/// Declarative per-CLI adapter describing launch ID injection, resume argv, FD detection, and title cues.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentAdapter {
    pub name: String,
    pub match_bin: Vec<String>,
    #[serde(default)]
    pub start_extra_argv: Vec<String>,
    #[serde(default)]
    pub resume_argv: Vec<String>,
    #[serde(default)]
    pub detect_fd_glob: Option<String>,
    #[serde(default)]
    pub detect_fd_globs: Vec<String>,
    #[serde(default)]
    pub needs_input_title_cues: Vec<String>,
    #[serde(default)]
    pub working_title_cues: Vec<String>,
    #[serde(default)]
    pub ready_title_cues: Vec<String>,
    #[serde(default)]
    pub image_paste_mode: Option<ImagePasteMode>,
}

impl AgentAdapter {
    /// Returns deduplicated FD glob patterns ordered by priority (`detect_fd_glob` first).
    #[must_use]
    pub fn fd_patterns(&self) -> Vec<String> {
        let mut patterns = Vec::new();
        if let Some(primary) = self.detect_fd_glob.as_deref().filter(|s| !s.is_empty()) {
            patterns.push(primary.to_owned());
        }
        for pat in &self.detect_fd_globs {
            if !pat.is_empty() && !patterns.iter().any(|existing| existing == pat) {
                patterns.push(pat.clone());
            }
        }
        patterns
    }
}

/// Built-in adapters for common CLI agents (overridable by `~/.config/cockpit/agents/*.json`).
#[must_use]
pub fn builtin_adapters() -> Vec<AgentAdapter> {
    vec![
        AgentAdapter {
            name: "agy".to_owned(),
            match_bin: vec!["agy".to_owned()],
            start_extra_argv: Vec::new(),
            resume_argv: vec![
                "agy".to_owned(),
                "--resume".to_owned(),
                "{session_id}".to_owned(),
            ],
            detect_fd_glob: Some("*/presence/{session_id}.lock".to_owned()),
            detect_fd_globs: vec!["*/conversations/{session_id}.db".to_owned()],
            needs_input_title_cues: vec!["⚑".to_owned(), "needs you".to_owned()],
            working_title_cues: Vec::new(),
            ready_title_cues: Vec::new(),
            image_paste_mode: Some(ImagePasteMode::BracketedPath),
        },
        AgentAdapter {
            name: "gemini".to_owned(),
            match_bin: vec!["gemini".to_owned()],
            start_extra_argv: vec![
                "--session-id".to_owned(),
                "{session_id}".to_owned(),
                "--include-directories".to_owned(),
                "{whiteboard_cache_dir}".to_owned(),
            ],
            resume_argv: vec![
                "gemini".to_owned(),
                "--resume".to_owned(),
                "{session_id}".to_owned(),
            ],
            detect_fd_glob: None,
            detect_fd_globs: Vec::new(),
            needs_input_title_cues: vec!["Action Required".to_owned(), "✋".to_owned()],
            working_title_cues: vec!["✦".to_owned(), "Working".to_owned()],
            ready_title_cues: vec!["◇".to_owned(), "Ready (".to_owned()],
            image_paste_mode: Some(ImagePasteMode::AtPath),
        },
    ]
}

/// Loads built-in adapters merged with any valid `*.json` overrides in `dir`.
#[must_use]
pub fn load_adapters_from_dir(dir: &Path) -> Vec<AgentAdapter> {
    let mut adapters = builtin_adapters();
    let Ok(entries) = fs::read_dir(dir) else {
        return adapters;
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();

    for path in files {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        match serde_json::from_str::<AgentAdapter>(&raw) {
            Ok(custom) => {
                if let Some(slot) = adapters.iter_mut().find(|a| a.name == custom.name) {
                    *slot = custom;
                } else {
                    adapters.push(custom);
                }
            }
            Err(err) => {
                tracing::warn!("Ignoring invalid agent adapter '{}': {err}", path.display());
            }
        }
    }
    adapters
}

/// Loads adapters from `$XDG_CONFIG_HOME/cockpit/agents/*.json` merged over built-ins.
#[must_use]
pub fn load_adapters() -> Vec<AgentAdapter> {
    match cockpit_config_dir() {
        Some(dir) => load_adapters_from_dir(&dir.join("agents")),
        None => builtin_adapters(),
    }
}

/// Resolves the matching adapter for a command's `argv` by inspecting `argv[0]`'s binary basename.
#[must_use]
pub fn resolve_adapter<'a>(
    argv: &[String],
    adapters: &'a [AgentAdapter],
) -> Option<&'a AgentAdapter> {
    let first = argv.first()?.trim();
    if first.is_empty() {
        return None;
    }
    let bin = first.rsplit('/').next().unwrap_or(first);
    adapters
        .iter()
        .find(|a| a.match_bin.iter().any(|m| m == bin))
}

/// Returns `true` when `title` matches any configured `NeedsInput` cue for `adapter`
/// (falling back to generic cues when no adapter is matched).
#[must_use]
pub fn matches_needs_input_title(title: &str, adapter: Option<&AgentAdapter>) -> bool {
    match adapter {
        Some(ad) => ad
            .needs_input_title_cues
            .iter()
            .any(|cue| !cue.is_empty() && title.contains(cue)),
        None => title.contains("Action Required") || title.contains('✋'),
    }
}

/// Returns `true` when `title` matches any configured `Idle`/ready cue for `adapter`
/// (falling back to generic cues when no adapter is matched).
#[must_use]
pub fn matches_ready_title(title: &str, adapter: Option<&AgentAdapter>) -> bool {
    match adapter {
        Some(ad) => ad
            .ready_title_cues
            .iter()
            .any(|cue| !cue.is_empty() && title.contains(cue)),
        None => title.contains('◇') || title.starts_with("Ready ("),
    }
}

/// Returns `true` when `title` matches any configured `Working` cue for `adapter`
/// (falling back to generic cues when no adapter is matched).
#[must_use]
pub fn matches_working_title(title: &str, adapter: Option<&AgentAdapter>) -> bool {
    match adapter {
        Some(ad) => ad
            .working_title_cues
            .iter()
            .any(|cue| !cue.is_empty() && title.contains(cue)),
        None => title.contains('✦') || title.contains("Working…"),
    }
}

/// Validates that a captured or injected resume ID is safe for argv interpolation (no leading `-`, no shell metachars).
#[must_use]
pub fn is_safe_resume_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Expands `adapter.start_extra_argv` (if any) when launching a fresh session.
#[must_use]
pub fn prepare_launch_argv(
    raw_argv: &[String],
    adapter: Option<&AgentAdapter>,
) -> (Vec<String>, Option<String>) {
    prepare_launch_argv_with_cache(
        raw_argv,
        adapter,
        crate::paths::whiteboard_cache_dir().as_deref(),
    )
}

/// Expands `adapter.start_extra_argv` with optional `{whiteboard_cache_dir}` substitution.
#[must_use]
pub fn prepare_launch_argv_with_cache(
    raw_argv: &[String],
    adapter: Option<&AgentAdapter>,
    whiteboard_cache_dir: Option<&Path>,
) -> (Vec<String>, Option<String>) {
    let mut out = raw_argv.to_vec();
    let Some(ad) = adapter else {
        return (out, None);
    };
    if ad.start_extra_argv.is_empty() {
        return (out, None);
    }
    let already_has_id_flag = out
        .iter()
        .any(|a| a == "--session-id" || a == "--resume" || a == "-r");
    let uses_placeholder = !already_has_id_flag
        && ad
            .start_extra_argv
            .iter()
            .any(|a| a.contains("{session_id}"));
    let generated_id = if uses_placeholder {
        Some(Uuid::new_v4().to_string())
    } else {
        None
    };
    let cache_dir_str = whiteboard_cache_dir.and_then(|p| p.to_str());
    let mut idx = 0_usize;
    while idx < ad.start_extra_argv.len() {
        let Some(extra) = ad.start_extra_argv.get(idx) else {
            break;
        };
        let next_opt = ad.start_extra_argv.get(idx.saturating_add(1));
        if already_has_id_flag && next_opt.is_some_and(|n| n.contains("{session_id}")) {
            idx = idx.saturating_add(2);
            continue;
        }
        if extra == "--include-directories"
            && next_opt.is_some_and(|n| n == "{whiteboard_cache_dir}")
        {
            if let Some(dir_str) = cache_dir_str.filter(|s| !s.is_empty()) {
                if !out.iter().any(|a| a == dir_str) {
                    out.push(extra.clone());
                    out.push(dir_str.to_owned());
                }
            }
            idx = idx.saturating_add(2);
            continue;
        }
        if extra.contains("{session_id}") {
            if let Some(ref sid) = generated_id {
                out.push(extra.replace("{session_id}", sid));
            }
        } else if extra.contains("{whiteboard_cache_dir}") {
            if let Some(dir_str) = cache_dir_str.filter(|s| !s.is_empty()) {
                out.push(extra.replace("{whiteboard_cache_dir}", dir_str));
            }
        } else {
            out.push(extra.clone());
        }
        idx = idx.saturating_add(1);
    }
    (out, generated_id)
}

fn base_start_argv(rec: &RecoverableSession) -> Vec<String> {
    if !rec.argv.is_empty() {
        return rec.argv.clone();
    }
    let trimmed = rec.command.trim();
    if trimmed.is_empty() || trimmed == "shell" {
        return Vec::new();
    }
    trimmed.split_whitespace().map(str::to_owned).collect()
}

fn wrap_resume_with_fresh_fallback(resume_argv: &[String], fresh_argv: &[String]) -> Vec<String> {
    let script = concat!(
        "n=$1; shift; ",
        "r=(\"${@:1:n}\"); ",
        "f=(\"${@:n+1}\"); ",
        "t0=$(date +%s); ",
        "\"${r[@]}\"; rc=$?; ",
        "now=$(date +%s); ",
        "if [ \"$rc\" -ne 0 ] && [ $((now - t0)) -lt 8 ]; then ",
        "printf '\\r\\n[cockpit] Warning: could not resume saved conversation (exit %d). Starting a fresh session...\\r\\n' \"$rc\"; ",
        "if [ \"${#f[@]}\" -gt 0 ]; then exec \"${f[@]}\"; fi; ",
        "fi; ",
        "exit \"$rc\""
    );
    let mut wrapped = Vec::with_capacity(
        4_usize
            .saturating_add(resume_argv.len())
            .saturating_add(fresh_argv.len()),
    );
    wrapped.push("bash".to_owned());
    wrapped.push("-c".to_owned());
    wrapped.push(script.to_owned());
    wrapped.push("_".to_owned());
    wrapped.push(resume_argv.len().to_string());
    wrapped.extend(resume_argv.iter().cloned());
    wrapped.extend(fresh_argv.iter().cloned());
    wrapped
}

fn preserve_extra_launch_flags(start_argv: &[String], resume_argv: &mut Vec<String>) {
    let mut skip_next = false;
    for arg in start_argv.iter().skip(1) {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "--session-id" || arg == "--resume" || arg == "-r" {
            skip_next = true;
            continue;
        }
        if arg.starts_with("--session-id=") || arg.starts_with("--resume=") {
            continue;
        }
        resume_argv.push(arg.clone());
    }
}

fn format_command_preview(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.chars().any(char::is_whitespace) {
                format!("'{}'", arg.replace('\'', "'\\''"))
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parses a user-edited command string into argv tokens, respecting single and double quotes.
#[must_use]
pub fn parse_command_line(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_token = false;

    for ch in raw.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            has_token = true;
            continue;
        }
        if ch == '\\' && !in_single {
            escaped = true;
            has_token = true;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            has_token = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            has_token = true;
            continue;
        }
        if ch.is_whitespace() && !in_single && !in_double {
            if has_token {
                args.push(std::mem::take(&mut cur));
                has_token = false;
            }
            continue;
        }
        cur.push(ch);
        has_token = true;
    }
    if has_token {
        args.push(cur);
    }
    args
}

/// Builds the reopen `argv`, optional newly generated `resume_id`, and optional user-facing warning.
#[must_use]
pub fn build_restore_argv(
    rec: &RecoverableSession,
    adapter: Option<&AgentAdapter>,
) -> (Vec<String>, Option<String>, Option<String>) {
    let start_argv = base_start_argv(rec);
    let Some(ad) = adapter else {
        return (start_argv, None, None);
    };
    if ad.resume_argv.is_empty() {
        return prepare_launch_argv(&start_argv, Some(ad)).pipe_with_warning(None);
    }

    let needs_id = ad.resume_argv.iter().any(|a| a.contains("{session_id}"));
    if !needs_id {
        let mut resumed = ad.resume_argv.clone();
        preserve_extra_launch_flags(&start_argv, &mut resumed);
        return (resumed, None, None);
    }

    if let Some(id) = rec.resume_id.as_deref().filter(|id| is_safe_resume_id(id)) {
        let mut resumed: Vec<String> = ad
            .resume_argv
            .iter()
            .map(|a| a.replace("{session_id}", id))
            .collect();
        preserve_extra_launch_flags(&start_argv, &mut resumed);
        let mut clean_start = start_argv.first().cloned().into_iter().collect::<Vec<_>>();
        if !clean_start.is_empty() {
            preserve_extra_launch_flags(&start_argv, &mut clean_start);
        }
        let (fresh, _) = prepare_launch_argv(&clean_start, Some(ad));
        let wrapped = wrap_resume_with_fresh_fallback(&resumed, &fresh);
        return (wrapped, None, None);
    }

    let (fresh, new_id) = prepare_launch_argv(&start_argv, Some(ad));
    (
        fresh,
        new_id,
        Some("Restored as a fresh session — previous conversation ID wasn't captured.".to_owned()),
    )
}

/// Returns the human-readable command preview that will run when restoring `rec`.
#[must_use]
pub fn preview_restore_command(rec: &RecoverableSession, adapter: Option<&AgentAdapter>) -> String {
    let start_argv = base_start_argv(rec);
    let preview_argv = match adapter {
        Some(ad) if !ad.resume_argv.is_empty() => {
            let needs_id = ad.resume_argv.iter().any(|a| a.contains("{session_id}"));
            if !needs_id {
                let mut resumed = ad.resume_argv.clone();
                preserve_extra_launch_flags(&start_argv, &mut resumed);
                resumed
            } else if let Some(id) = rec.resume_id.as_deref().filter(|id| is_safe_resume_id(id)) {
                let mut resumed: Vec<String> = ad
                    .resume_argv
                    .iter()
                    .map(|a| a.replace("{session_id}", id))
                    .collect();
                preserve_extra_launch_flags(&start_argv, &mut resumed);
                resumed
            } else {
                start_argv
            }
        }
        _ => start_argv,
    };
    format_command_preview(&preview_argv)
}

trait TupleExt {
    fn pipe_with_warning(
        self,
        warning: Option<String>,
    ) -> (Vec<String>, Option<String>, Option<String>);
}

impl TupleExt for (Vec<String>, Option<String>) {
    fn pipe_with_warning(
        self,
        warning: Option<String>,
    ) -> (Vec<String>, Option<String>, Option<String>) {
        (self.0, self.1, warning)
    }
}

/// Returns whether a recoverable session can resume a saved conversation vs. starting fresh.
#[must_use]
pub fn classify_recoverable(rec: &RecoverableSession, adapters: &[AgentAdapter]) -> (bool, bool) {
    let start_argv = base_start_argv(rec);
    let Some(ad) = resolve_adapter(&start_argv, adapters) else {
        return (false, false);
    };
    if ad.resume_argv.is_empty() {
        return (false, false);
    }
    let needs_id = ad.resume_argv.iter().any(|a| a.contains("{session_id}"));
    if !needs_id {
        return (true, false);
    }
    let has_valid = rec.resume_id.as_deref().is_some_and(is_safe_resume_id);
    (has_valid, !has_valid)
}

fn parse_fd_pattern(pattern: &str) -> Option<(&str, &str)> {
    let (raw_prefix, suffix) = pattern.split_once("{session_id}")?;
    let prefix = raw_prefix.trim_start_matches('*');
    Some((prefix, suffix))
}

fn match_fd_target<'a>(target: &'a str, prefix: &str, suffix: &str) -> Option<&'a str> {
    let cleaned = target.strip_suffix(" (deleted)").unwrap_or(target);
    let after_prefix = if prefix.is_empty() {
        cleaned
    } else {
        let idx = cleaned.rfind(prefix)?;
        cleaned.get(idx.checked_add(prefix.len())?..)?
    };
    let candidate = if suffix.is_empty() {
        after_prefix
    } else {
        after_prefix.strip_suffix(suffix)?
    };
    if !candidate.contains('/') && is_safe_resume_id(candidate) {
        Some(candidate)
    } else {
        None
    }
}

/// Zero-fork native Rust `/proc/<pid>/fd` matcher for `detect_fd_glob` patterns like `*/presence/{session_id}.lock`.
///
/// Walks `/proc/<pid>/task/*/children` (depth <= 6, max 64 processes) and selects the valid
/// match with the newest file modification time.
#[must_use]
pub fn detect_fd_glob(pane_pid: u32, pattern: &str) -> Option<String> {
    detect_fd_glob_in_proc(Path::new("/proc"), pane_pid, pattern)
}

/// Evaluates an ordered list of FD glob patterns and returns the first matched session ID.
#[must_use]
pub fn detect_fd_globs(pane_pid: u32, patterns: &[String]) -> Option<String> {
    patterns
        .iter()
        .find_map(|pat| detect_fd_glob(pane_pid, pat))
}

fn detect_fd_glob_in_proc(proc_root: &Path, pane_pid: u32, pattern: &str) -> Option<String> {
    let (prefix, suffix) = parse_fd_pattern(pattern)?;
    let mut queue = VecDeque::new();
    let mut seen = HashSet::new();
    queue.push_back((pane_pid, 0_u8));
    seen.insert(pane_pid);

    let mut best: Option<(SystemTime, String)> = None;
    let mut visited = 0_usize;

    while let Some((pid, depth)) = queue.pop_front() {
        if visited >= 64 {
            break;
        }
        visited = visited.saturating_add(1);

        let pid_dir = proc_root.join(pid.to_string());
        if let Ok(fd_entries) = fs::read_dir(pid_dir.join("fd")) {
            for entry in fd_entries.filter_map(Result::ok) {
                let Ok(target_path) = fs::read_link(entry.path()) else {
                    continue;
                };
                let target_str = target_path.to_string_lossy();
                let Some(id) = match_fd_target(&target_str, prefix, suffix) else {
                    continue;
                };
                let mtime = fs::metadata(&target_path)
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                let replace = best.as_ref().is_none_or(|(best_t, _)| mtime >= *best_t);
                if replace {
                    best = Some((mtime, id.to_owned()));
                }
            }
        }

        if depth < 6 {
            if let Ok(tasks) = fs::read_dir(pid_dir.join("task")) {
                for task in tasks.filter_map(Result::ok) {
                    let Ok(children_raw) = fs::read_to_string(task.path().join("children")) else {
                        continue;
                    };
                    for tok in children_raw.split_whitespace() {
                        if let Ok(child_pid) = tok.parse::<u32>() {
                            if seen.insert(child_pid) {
                                queue.push_back((child_pid, depth.saturating_add(1)));
                            }
                        }
                    }
                }
            }
        }
    }

    best.map(|(_, id)| id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cockpit_core::{NavigationContextId, SessionId, WorkspaceId};

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(prefix: &str) -> std::io::Result<Self> {
            let p = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
            fs::create_dir_all(&p)?;
            Ok(Self(p))
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_rec(argv: Vec<&str>, resume_id: Option<&str>) -> RecoverableSession {
        RecoverableSession {
            id: SessionId::new(),
            workspace_id: WorkspaceId::new(),
            navigation_context_id: NavigationContextId::new(),
            name: "test".to_owned(),
            label: None,
            command: argv.join(" "),
            argv: argv.into_iter().map(str::to_owned).collect(),
            mouse_mode: true,
            supports_image_paste: true,
            image_paste_mode: ImagePasteMode::Auto,
            working_dir: None,
            env: std::collections::HashMap::new(),
            resume_id: resume_id.map(str::to_owned),
        }
    }

    #[test]
    fn adapter_resolution_and_argv_builders_preserve_quotes_and_fallback(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let adapters = builtin_adapters();
        let agy_argv = vec![
            "/usr/local/bin/agy".to_owned(),
            "--model".to_owned(),
            "pro".to_owned(),
        ];
        let agy_ad = resolve_adapter(&agy_argv, &adapters).ok_or("agy adapter")?;
        assert_eq!(agy_ad.name, "agy");
        assert!(matches_needs_input_title(
            "⚑ 1 needs you · Antigravity CLI · Task",
            Some(agy_ad)
        ));
        assert!(!matches_ready_title("◇ Ready", Some(agy_ad)));

        let gem_argv = vec![
            "gemini".to_owned(),
            "-p".to_owned(),
            "fix bug with spaces".to_owned(),
        ];
        let gem_ad = resolve_adapter(&gem_argv, &adapters).ok_or("gemini adapter")?;
        assert!(matches_needs_input_title(
            "✋ Action Required",
            Some(gem_ad)
        ));
        assert!(matches_ready_title("◇  Ready (repo)", Some(gem_ad)));
        assert!(matches_needs_input_title("✋ Action Required", None));
        assert!(matches_ready_title("Ready (repo)", None));
        let (launched_no_cache, gen_id) =
            prepare_launch_argv_with_cache(&gem_argv, Some(gem_ad), None);
        let sid = gen_id.ok_or("generated uuid")?;
        assert_eq!(
            launched_no_cache,
            vec!["gemini", "-p", "fix bug with spaces", "--session-id", &sid]
        );
        let (launched_with_cache, gen_id_2) = prepare_launch_argv_with_cache(
            &gem_argv,
            Some(gem_ad),
            Some(Path::new("/tmp/wb-cache")),
        );
        let sid_2 = gen_id_2.ok_or("generated uuid 2")?;
        assert_eq!(
            launched_with_cache,
            vec![
                "gemini",
                "-p",
                "fix bug with spaces",
                "--session-id",
                sid_2.as_str(),
                "--include-directories",
                "/tmp/wb-cache",
            ]
        );

        // Resumed session wraps resume_argv + fresh_argv safely.
        let rec_ok = sample_rec(vec!["agy"], Some("conv-uuid-123"));
        let (restored, new_id, warn) = build_restore_argv(&rec_ok, Some(agy_ad));
        assert_eq!(new_id, None);
        assert_eq!(warn, None);
        assert_eq!(restored.first().map(String::as_str), Some("bash"));
        assert!(restored.contains(&"conv-uuid-123".to_owned()));

        // Missing resume_id falls back to fresh start + warning.
        let rec_missing = sample_rec(vec!["agy"], None);
        let (fresh, _, warn_missing) = build_restore_argv(&rec_missing, Some(agy_ad));
        assert_eq!(fresh, vec!["agy"]);
        assert!(warn_missing.is_some());

        // Unsafe resume IDs are rejected.
        assert!(!is_safe_resume_id("-rf"));
        assert!(!is_safe_resume_id("foo;rm"));
        assert!(is_safe_resume_id("d55efa9d-97b7-411c-8543-cedb14507360"));
        Ok(())
    }

    #[test]
    fn load_adapters_from_dir_overrides_builtin_and_detect_fd_glob_picks_newest(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("cockpit-adapters-test")?;
        let custom_json = serde_json::json!({
            "name": "agy",
            "match_bin": ["agy"],
            "resume_argv": ["agy", "--conversation", "{session_id}"],
            "detect_fd_glob": "*/presence/{session_id}.lock",
            "needs_input_title_cues": ["", "NEEDS_USER"],
            "ready_title_cues": ["", "READY_NOW"]
        });
        fs::write(dir.path().join("agy.json"), custom_json.to_string())?;
        let loaded = load_adapters_from_dir(dir.path());
        let agy = loaded.iter().find(|a| a.name == "agy").ok_or("agy")?;
        assert_eq!(
            agy.resume_argv,
            vec!["agy", "--conversation", "{session_id}"]
        );
        // Empty cues must be ignored while configured cues match.
        assert!(!matches_needs_input_title("normal title", Some(agy)));
        assert!(matches_needs_input_title("cli: NEEDS_USER", Some(agy)));
        assert!(!matches_ready_title("normal title", Some(agy)));
        assert!(matches_ready_title("cli: READY_NOW", Some(agy)));

        // Simulate /proc/<pid>/fd and /proc/<child>/fd with two lockfiles
        let proc_dir = dir.path().join("proc");
        let presence_dir = dir.path().join("presence");
        fs::create_dir_all(&presence_dir)?;
        let old_lock = presence_dir.join("11111111-1111-1111-1111-111111111111.lock");
        let new_lock = presence_dir.join("22222222-2222-2222-2222-222222222222.lock");
        fs::write(&old_lock, "")?;
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&new_lock, "")?;

        fs::create_dir_all(proc_dir.join("100/fd"))?;
        fs::create_dir_all(proc_dir.join("100/task/100"))?;
        fs::write(proc_dir.join("100/task/100/children"), "200\n")?;
        fs::create_dir_all(proc_dir.join("200/fd"))?;

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&old_lock, proc_dir.join("100/fd/10"))?;
            std::os::unix::fs::symlink(&new_lock, proc_dir.join("200/fd/20"))?;
            let found = detect_fd_glob_in_proc(&proc_dir, 100, "*/presence/{session_id}.lock");
            assert_eq!(
                found.as_deref(),
                Some("22222222-2222-2222-2222-222222222222")
            );
        }

        // Verify `(deleted)` suffix stripping in match_fd_target
        assert_eq!(
            match_fd_target(
                "/home/u/.gemini/presence/33333333-3333-3333-3333-333333333333.lock (deleted)",
                "/presence/",
                ".lock"
            ),
            Some("33333333-3333-3333-3333-333333333333")
        );

        // Verify fallback from presence/*.lock to conversations/*.db
        let conv_dir = dir.path().join("conversations");
        fs::create_dir_all(&conv_dir)?;
        let conv_db = conv_dir.join("44444444-4444-4444-4444-444444444444.db");
        fs::write(&conv_db, "")?;
        fs::create_dir_all(proc_dir.join("300/fd"))?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&conv_db, proc_dir.join("300/fd/17"))?;
            let patterns = [
                "*/presence/{session_id}.lock".to_owned(),
                "*/conversations/{session_id}.db".to_owned(),
            ];
            let found = patterns
                .iter()
                .find_map(|pat| detect_fd_glob_in_proc(&proc_dir, 300, pat));
            assert_eq!(
                found.as_deref(),
                Some("44444444-4444-4444-4444-444444444444")
            );
        }

        // Verify extra launch flags are preserved on resume and stripped of stale session IDs
        let builtins = builtin_adapters();
        let gem = resolve_adapter(&["gemini".to_owned()], &builtins).ok_or("gemini")?;
        let rec = RecoverableSession {
            id: cockpit_core::SessionId::new(),
            workspace_id: cockpit_core::WorkspaceId::new(),
            navigation_context_id: cockpit_core::NavigationContextId::new(),
            name: "gem-flags".to_owned(),
            label: None,
            command: "gemini --model gemini-2.5-pro --yolo --session-id old-id".to_owned(),
            argv: vec![
                "gemini".to_owned(),
                "--model".to_owned(),
                "gemini-2.5-pro".to_owned(),
                "--yolo".to_owned(),
                "--session-id".to_owned(),
                "old-id".to_owned(),
            ],
            working_dir: None,
            env: std::collections::HashMap::new(),
            resume_id: Some("12345678-1234-1234-1234-1234567890ab".to_owned()),
            mouse_mode: true,
            supports_image_paste: true,
            image_paste_mode: ImagePasteMode::Auto,
        };
        let preview = preview_restore_command(&rec, Some(gem));
        assert_eq!(
            preview,
            "gemini --resume 12345678-1234-1234-1234-1234567890ab --model gemini-2.5-pro --yolo"
        );
        let (wrapped, _, _) = build_restore_argv(&rec, Some(gem));
        assert!(wrapped.contains(&"--model".to_owned()));
        assert!(wrapped.contains(&"--yolo".to_owned()));
        assert!(!wrapped.contains(&"old-id".to_owned()));
        assert_eq!(
            parse_command_line("gemini --model \"gemini 2.5\" --yolo"),
            vec!["gemini", "--model", "gemini 2.5", "--yolo"]
        );
        Ok(())
    }
}
