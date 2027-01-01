//! Per-session declarative `AgentBehavior` helpers: launch argv expansion,
//! restore command building, zero-fork `/proc/<pid>/fd` session-ID detection, and title cue matching.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::Path;
use std::time::SystemTime;

use cockpit_core::{AgentBehavior, RecoverableSession, ResumeReadiness};
use uuid::Uuid;

/// Returns `true` when `title` matches any configured `NeedsInput` cue for `behavior`.
#[must_use]
pub fn matches_needs_input_title(title: &str, behavior: &AgentBehavior) -> bool {
    behavior
        .needs_input_title_cues
        .iter()
        .any(|cue| !cue.is_empty() && title.contains(cue))
}

/// Returns `true` when `title` matches any configured `Idle`/ready cue for `behavior`.
#[must_use]
pub fn matches_ready_title(title: &str, behavior: &AgentBehavior) -> bool {
    behavior
        .ready_title_cues
        .iter()
        .any(|cue| !cue.is_empty() && title.contains(cue))
}

/// Returns `true` when `title` matches any configured `Working` cue for `behavior`.
#[must_use]
pub fn matches_working_title(title: &str, behavior: &AgentBehavior) -> bool {
    behavior
        .working_title_cues
        .iter()
        .any(|cue| !cue.is_empty() && title.contains(cue))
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

/// Expands `behavior.start_extra_argv` (if any) when launching a fresh session.
#[must_use]
pub fn prepare_launch_argv(
    raw_argv: &[String],
    behavior: &AgentBehavior,
) -> (Vec<String>, Option<String>) {
    prepare_launch_argv_with_cache(
        raw_argv,
        behavior,
        crate::paths::whiteboard_cache_dir().as_deref(),
    )
}

/// Expands `behavior.start_extra_argv` with optional `{whiteboard_cache_dir}` substitution.
#[must_use]
pub fn prepare_launch_argv_with_cache(
    raw_argv: &[String],
    behavior: &AgentBehavior,
    whiteboard_cache_dir: Option<&Path>,
) -> (Vec<String>, Option<String>) {
    let mut out = raw_argv.to_vec();
    if behavior.start_extra_argv.is_empty() {
        return (out, None);
    }
    let already_has_id_flag = out
        .iter()
        .any(|a| a == "--session-id" || a == "--resume" || a == "-r");
    let uses_placeholder = !already_has_id_flag
        && behavior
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
    while idx < behavior.start_extra_argv.len() {
        let Some(extra) = behavior.start_extra_argv.get(idx) else {
            break;
        };
        let next_opt = behavior.start_extra_argv.get(idx.saturating_add(1));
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
    whiteboard_cache_dir: Option<&Path>,
) -> (Vec<String>, Option<String>, Option<String>) {
    let start_argv = base_start_argv(rec);
    let behavior = &rec.agent;
    if behavior.resume_argv.is_empty() {
        return prepare_launch_argv_with_cache(&start_argv, behavior, whiteboard_cache_dir)
            .pipe_with_warning(None);
    }

    let needs_id = behavior
        .resume_argv
        .iter()
        .any(|a| a.contains("{session_id}"));
    if !needs_id {
        let mut resumed = behavior.resume_argv.clone();
        preserve_extra_launch_flags(&start_argv, &mut resumed);
        return (resumed, None, None);
    }

    if let Some(id) = rec.resume_id.as_deref().filter(|id| is_safe_resume_id(id)) {
        let mut resumed: Vec<String> = behavior
            .resume_argv
            .iter()
            .map(|a| a.replace("{session_id}", id))
            .collect();
        preserve_extra_launch_flags(&start_argv, &mut resumed);
        let mut clean_start = start_argv.first().cloned().into_iter().collect::<Vec<_>>();
        if !clean_start.is_empty() {
            preserve_extra_launch_flags(&start_argv, &mut clean_start);
        }
        let (fresh, _) =
            prepare_launch_argv_with_cache(&clean_start, behavior, whiteboard_cache_dir);
        let wrapped = wrap_resume_with_fresh_fallback(&resumed, &fresh);
        return (wrapped, None, None);
    }

    let (fresh, new_id) =
        prepare_launch_argv_with_cache(&start_argv, behavior, whiteboard_cache_dir);
    (
        fresh,
        new_id,
        Some("Restored as a fresh session — previous conversation ID wasn't captured.".to_owned()),
    )
}

/// Returns the human-readable command preview that will run when restoring `rec`.
#[must_use]
pub fn preview_restore_command(rec: &RecoverableSession) -> String {
    let start_argv = base_start_argv(rec);
    let behavior = &rec.agent;
    let preview_argv = if !behavior.resume_argv.is_empty() {
        let needs_id = behavior
            .resume_argv
            .iter()
            .any(|a| a.contains("{session_id}"));
        if !needs_id {
            let mut resumed = behavior.resume_argv.clone();
            preserve_extra_launch_flags(&start_argv, &mut resumed);
            resumed
        } else if let Some(id) = rec.resume_id.as_deref().filter(|id| is_safe_resume_id(id)) {
            let mut resumed: Vec<String> = behavior
                .resume_argv
                .iter()
                .map(|a| a.replace("{session_id}", id))
                .collect();
            preserve_extra_launch_flags(&start_argv, &mut resumed);
            resumed
        } else {
            start_argv
        }
    } else {
        start_argv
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

/// Evaluates whether a session with `behavior` and `resume_id` can be safely suspended & resumed.
#[must_use]
pub fn resume_readiness(behavior: &AgentBehavior, resume_id: Option<&str>) -> ResumeReadiness {
    if behavior.resume_argv.is_empty() {
        return ResumeReadiness::NoResumeCommand;
    }
    let needs_id = behavior
        .resume_argv
        .iter()
        .any(|a| a.contains("{session_id}"));
    if needs_id && !resume_id.is_some_and(is_safe_resume_id) {
        return ResumeReadiness::MissingResumeId;
    }
    ResumeReadiness::Ready
}

/// Returns whether a recoverable session can resume a saved conversation vs. starting fresh.
#[must_use]
pub fn classify_recoverable(rec: &RecoverableSession) -> (bool, bool) {
    match resume_readiness(&rec.agent, rec.resume_id.as_deref()) {
        ResumeReadiness::NoResumeCommand => (false, false),
        ResumeReadiness::MissingResumeId => (false, true),
        ResumeReadiness::Ready => (true, false),
    }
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
    use std::path::PathBuf;

    use super::*;
    use cockpit_core::{ImagePasteMode, NavigationContextId, SessionId, WorkspaceId};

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

    fn sample_rec(
        argv: Vec<&str>,
        resume_id: Option<&str>,
        agent: AgentBehavior,
    ) -> RecoverableSession {
        RecoverableSession {
            id: SessionId::new(),
            workspace_id: WorkspaceId::new(),
            navigation_context_id: NavigationContextId::new(),
            name: "test".to_owned(),
            label: None,
            kind: cockpit_core::SessionKind::Tmux,
            acp: None,
            command: argv.join(" "),
            argv: argv.into_iter().map(str::to_owned).collect(),
            mouse_mode: true,
            supports_image_paste: true,
            image_paste_mode: ImagePasteMode::BracketedPath,
            agent,
            working_dir: None,
            env: std::collections::HashMap::new(),
            resume_id: resume_id.map(str::to_owned),
            notify_on: cockpit_core::default_notify_on(),
            allowed_spawn_profiles: Vec::new(),
            auto_approve_tools: Vec::new(),
            permission_role_ids: Vec::new(),
            profile_id: None,
            parent_session_id: None,
            spawn_depth: 0,
            spawn_state: None,
            cap_handle: None,
            spawn_ttl_secs: None,
        }
    }

    #[test]
    fn agent_behavior_and_argv_builders_preserve_quotes_and_fallback(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let agy_b = AgentBehavior::agy();
        assert!(matches_needs_input_title(
            "⚑ 1 needs you · Antigravity CLI · Task",
            &agy_b
        ));
        assert!(!matches_ready_title("◇ Ready", &agy_b));

        let gem_argv = vec![
            "gemini".to_owned(),
            "-p".to_owned(),
            "fix bug with spaces".to_owned(),
        ];
        let gem_b = AgentBehavior::gemini();
        assert!(matches_needs_input_title("✋ Action Required", &gem_b));
        assert!(matches_ready_title("◇  Ready (repo)", &gem_b));
        let empty_b = AgentBehavior::default();
        assert!(!matches_needs_input_title("✋ Action Required", &empty_b));
        assert!(!matches_ready_title("Ready (repo)", &empty_b));
        let (launched_no_cache, gen_id) = prepare_launch_argv_with_cache(&gem_argv, &gem_b, None);
        let sid = gen_id.ok_or("generated uuid")?;
        assert_eq!(
            launched_no_cache,
            vec!["gemini", "-p", "fix bug with spaces", "--session-id", &sid]
        );
        let (launched_with_cache, gen_id_2) =
            prepare_launch_argv_with_cache(&gem_argv, &gem_b, Some(Path::new("/tmp/wb-cache")));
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
        let rec_ok = sample_rec(vec!["agy"], Some("conv-uuid-123"), agy_b.clone());
        let (restored, new_id, warn) = build_restore_argv(&rec_ok, None);
        assert_eq!(new_id, None);
        assert_eq!(warn, None);
        assert_eq!(restored.first().map(String::as_str), Some("bash"));
        assert!(restored.contains(&"conv-uuid-123".to_owned()));

        // Missing resume_id falls back to fresh start + warning.
        let rec_missing = sample_rec(vec!["agy"], None, agy_b);
        let (fresh, _, warn_missing) = build_restore_argv(&rec_missing, None);
        assert_eq!(fresh, vec!["agy"]);
        assert!(warn_missing.is_some());

        // Unsafe resume IDs are rejected.
        assert!(!is_safe_resume_id("-rf"));
        assert!(!is_safe_resume_id("foo;rm"));
        assert!(is_safe_resume_id("d55efa9d-97b7-411c-8543-cedb14507360"));
        Ok(())
    }

    #[test]
    fn custom_behavior_cues_and_detect_fd_glob_pick_newest(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("cockpit-adapters-test")?;
        let custom = AgentBehavior {
            resume_argv: vec![
                "agy".to_owned(),
                "--conversation".to_owned(),
                "{session_id}".to_owned(),
            ],
            detect_fd_globs: vec!["*/presence/{session_id}.lock".to_owned()],
            needs_input_title_cues: vec!["".to_owned(), "NEEDS_USER".to_owned()],
            ready_title_cues: vec!["".to_owned(), "READY_NOW".to_owned()],
            ..AgentBehavior::default()
        };
        assert!(!matches_needs_input_title("normal title", &custom));
        assert!(matches_needs_input_title("cli: NEEDS_USER", &custom));
        assert!(!matches_ready_title("normal title", &custom));
        assert!(matches_ready_title("cli: READY_NOW", &custom));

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
        let rec = RecoverableSession {
            id: cockpit_core::SessionId::new(),
            workspace_id: cockpit_core::WorkspaceId::new(),
            navigation_context_id: cockpit_core::NavigationContextId::new(),
            name: "gem-flags".to_owned(),
            label: None,
            kind: cockpit_core::SessionKind::Tmux,
            acp: None,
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
            image_paste_mode: ImagePasteMode::AtPath,
            agent: AgentBehavior::gemini(),
            notify_on: cockpit_core::default_notify_on(),
            allowed_spawn_profiles: Vec::new(),
            auto_approve_tools: Vec::new(),
            permission_role_ids: Vec::new(),
            profile_id: None,
            parent_session_id: None,
            spawn_depth: 0,
            spawn_state: None,
            cap_handle: None,
            spawn_ttl_secs: None,
        };
        assert_eq!(
            resume_readiness(&rec.agent, rec.resume_id.as_deref()),
            ResumeReadiness::Ready
        );
        assert_eq!(
            resume_readiness(&rec.agent, None),
            ResumeReadiness::MissingResumeId
        );
        assert_eq!(
            resume_readiness(&AgentBehavior::default(), None),
            ResumeReadiness::NoResumeCommand
        );
        let preview = preview_restore_command(&rec);
        assert_eq!(
            preview,
            "gemini --resume 12345678-1234-1234-1234-1234567890ab --model gemini-2.5-pro --yolo"
        );
        let (wrapped, _, _) = build_restore_argv(&rec, None);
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
