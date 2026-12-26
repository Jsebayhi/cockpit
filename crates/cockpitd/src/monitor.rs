//! Background tmux session inactivity monitor and `AttentionState` classifier.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cockpit_core::{AttentionState, SessionId};
use cockpit_session::LiveSessionInfo;
use tokio::sync::watch;

use crate::state::AppState;

const MONITOR_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Per-session activity tracking state used to detect `Working -> Idle` edges.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TrackedSession {
    pub last_activity: Option<u64>,
    pub last_session_activity: Option<u64>,
    pub last_window_activity: Option<u64>,
    pub last_pane_hash: Option<[u8; 32]>,
    pub pane_changed: bool,
    pub seen_working: bool,
    pub cue_active: bool,
}

/// Stateful tracker keyed by `SessionId` across monitor poll ticks.
#[derive(Debug, Default)]
pub struct SessionMonitorTracker {
    sessions: HashMap<SessionId, TrackedSession>,
    pub tick_count: u64,
}

impl SessionMonitorTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn entry_for(&mut self, session_id: SessionId) -> &mut TrackedSession {
        self.sessions.entry(session_id).or_default()
    }

    pub fn retain_known(&mut self, active_ids: &[SessionId]) {
        self.sessions.retain(|id, _| active_ids.contains(id));
    }
}

fn is_plain_shell(cmd: Option<&str>) -> bool {
    let Some(raw) = cmd else {
        return false;
    };
    let bin = raw.rsplit('/').next().unwrap_or(raw);
    matches!(bin, "bash" | "zsh" | "sh" | "fish" | "dash")
}

/// Classifies a live tmux session's attention transition for one poll tick.
///
/// Uses rising-edge tracking for `window_bell_flag` / title cues so sticky cues
/// never spam notifications, and accepts `current_attention` so sessions in
/// `Working` state recover cleanly after daemon restarts or API input.
#[must_use]
pub fn classify_attention(
    info: &LiveSessionInfo,
    entry: &mut TrackedSession,
    current_attention: AttentionState,
    now_secs: u64,
    idle_threshold_secs: u64,
    adapter: Option<&crate::adapters::AgentAdapter>,
) -> Option<AttentionState> {
    let title = info.pane_title.as_deref().unwrap_or("");
    let plain_shell = is_plain_shell(info.pane_current_command.as_deref());
    let cue_now = info.window_bell_flag
        || (!plain_shell && crate::adapters::matches_needs_input_title(title, adapter));

    if cue_now {
        entry.seen_working = false;
        entry.pane_changed = false;
        if let Some(act) = info.session_activity {
            entry.last_activity = Some(act);
            entry.last_session_activity = Some(act);
        }
        if !entry.cue_active {
            entry.cue_active = true;
            return Some(AttentionState::NeedsInput);
        }
        return None;
    }
    entry.cue_active = false;

    let working_by_title = !plain_shell && crate::adapters::matches_working_title(title, adapter);
    if working_by_title || entry.pane_changed {
        entry.pane_changed = false;
        entry.last_activity = Some(now_secs);
        if let Some(act) = info.session_activity {
            entry.last_session_activity = Some(act);
        }
        entry.seen_working = true;
        return (current_attention != AttentionState::Working).then_some(AttentionState::Working);
    }

    if let Some(act) = info.session_activity {
        match entry.last_session_activity {
            None => {
                // Initial observation on attach/startup: preserve Working so it can still transition to Idle.
                entry.last_session_activity = Some(act);
                if entry.last_activity.is_none() {
                    entry.last_activity = Some(act);
                }
                if current_attention == AttentionState::Working {
                    entry.seen_working = true;
                }
                return None;
            }
            Some(prev) if act != prev => {
                entry.last_session_activity = Some(act);
                entry.last_activity = Some(act);
                entry.seen_working = true;
                return Some(AttentionState::Working);
            }
            Some(_) => {}
        }
    }

    let is_working = entry.seen_working || current_attention == AttentionState::Working;
    if is_working {
        let ready_by_title = !plain_shell && crate::adapters::matches_ready_title(title, adapter);
        let ready_by_silence = entry
            .last_activity
            .is_some_and(|act| now_secs.saturating_sub(act) >= idle_threshold_secs);
        if ready_by_title || ready_by_silence {
            entry.seen_working = false;
            return Some(AttentionState::Idle);
        }
    }

    None
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

struct KnownSessionSnapshot {
    id: SessionId,
    tmux_target: String,
    attention: AttentionState,
    command: String,
    argv: Vec<String>,
    working_dir: Option<String>,
    resume_id: Option<String>,
}

/// Performs one non-blocking monitor pass over live tmux sessions.
pub async fn poll_sessions_once(
    app: &Arc<AppState>,
    tracker: &mut SessionMonitorTracker,
    now_secs: u64,
) {
    tracker.tick_count = tracker.tick_count.wrapping_add(1);
    let check_cwd = tracker.tick_count.is_multiple_of(5);

    let Ok(live_sessions) = app.with_runtime_async(|rt| rt.list_live_sessions()).await else {
        return;
    };

    let by_name: HashMap<String, LiveSessionInfo> = live_sessions
        .into_iter()
        .map(|info| (info.tmux_name.clone(), info))
        .collect();

    let known_sessions: Vec<KnownSessionSnapshot> = app
        .read_state_async(|guard| {
            guard
                .sessions()
                .iter()
                .map(|s| KnownSessionSnapshot {
                    id: s.id,
                    tmux_target: s.tmux_target.clone(),
                    attention: s.attention,
                    command: s.command.clone(),
                    argv: s.argv.clone(),
                    working_dir: s.working_dir.clone(),
                    resume_id: s.resume_id.clone(),
                })
                .collect()
        })
        .await
        .unwrap_or_default();

    let known_ids: Vec<SessionId> = known_sessions.iter().map(|s| s.id).collect();
    tracker.retain_known(&known_ids);

    // Reap sessions that exited normally during this same boot.
    let dead_ids: Vec<SessionId> = known_sessions
        .iter()
        .filter(|s| !by_name.contains_key(&s.tmux_target))
        .map(|s| s.id)
        .collect();
    if !dead_ids.is_empty() {
        let dead_for_save = dead_ids.clone();
        let _ = app
            .mutate_and_save_async(move |guard| -> Result<(), cockpit_core::DomainError> {
                for sid in &dead_for_save {
                    let _ = guard.remove_session(*sid);
                }
                Ok(())
            })
            .await;
        if let Ok(mut leases) = app.leases.lock() {
            for sid in &dead_ids {
                leases.remove(sid);
            }
        }
        if let Ok(mut warnings) = app.restore_warnings.lock() {
            for sid in &dead_ids {
                warnings.remove(sid);
            }
        }
    }

    let adapters = crate::adapters::load_adapters();
    let mut tracking_updates: Vec<(SessionId, Option<String>, Option<String>)> = Vec::new();

    for snap in known_sessions {
        let Some(info) = by_name.get(&snap.tmux_target) else {
            continue;
        };
        let start_argv: Vec<String> = if !snap.argv.is_empty() {
            snap.argv
        } else {
            snap.command.split_whitespace().map(str::to_owned).collect()
        };
        let adapter = crate::adapters::resolve_adapter(&start_argv, &adapters);
        let entry = tracker.entry_for(snap.id);
        let title = info.pane_title.as_deref().unwrap_or("");
        let plain_shell = is_plain_shell(info.pane_current_command.as_deref());
        let skip_pane_probe = plain_shell
            || info.window_bell_flag
            || crate::adapters::matches_needs_input_title(title, adapter)
            || crate::adapters::matches_working_title(title, adapter);
        if !skip_pane_probe
            && info.window_activity.is_some()
            && info.window_activity != entry.last_window_activity
        {
            entry.last_window_activity = info.window_activity;
            if let Ok(text) = app
                .with_runtime_async(move |rt| rt.capture_pane(snap.id, 0))
                .await
            {
                let hash = *blake3::hash(text.as_bytes()).as_bytes();
                if entry.last_pane_hash.is_some_and(|prev| prev != hash) {
                    entry.pane_changed = true;
                }
                entry.last_pane_hash = Some(hash);
            }
        }
        let next_state = classify_attention(
            info,
            entry,
            snap.attention,
            now_secs,
            app.idle_threshold_secs,
            adapter,
        );
        if let Some(st) = next_state {
            let _ = app.update_session_attention_async(snap.id, st).await;
        }

        let fd_patterns: Vec<String> =
            adapter.map_or_else(Vec::new, crate::adapters::AgentAdapter::fd_patterns);

        let should_detect_fd = !fd_patterns.is_empty()
            && (snap.resume_id.is_none() || next_state == Some(AttentionState::Idle));

        let next_id = match (should_detect_fd, info.pane_pid) {
            (true, Some(pid)) => {
                let detected = tokio::task::spawn_blocking(move || {
                    crate::adapters::detect_fd_globs(pid, &fd_patterns)
                })
                .await
                .ok()
                .flatten();
                detected.filter(|id| Some(id.as_str()) != snap.resume_id.as_deref())
            }
            _ => None,
        };

        let next_dir = if check_cwd {
            info.pane_current_path
                .as_deref()
                .filter(|p| Some(*p) != snap.working_dir.as_deref())
                .map(str::to_owned)
        } else {
            None
        };

        if next_dir.is_some() || next_id.is_some() {
            tracking_updates.push((snap.id, next_dir, next_id));
        }
    }

    if !tracking_updates.is_empty() {
        let _ = app
            .mutate_and_save_async(move |guard| -> Result<(), cockpit_core::DomainError> {
                for (sid, dir, rid) in tracking_updates {
                    let _ = guard.update_session_runtime_tracking(sid, dir, rid);
                }
                Ok(())
            })
            .await;
    }
}

/// Runs the background 2-second inactivity monitor loop until `shutdown` becomes `true` or closes.
pub async fn run_session_monitor(app: Arc<AppState>, mut shutdown: watch::Receiver<bool>) {
    let mut tracker = SessionMonitorTracker::new();
    let mut interval = tokio::time::interval(MONITOR_POLL_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval.tick().await;

    loop {
        tokio::select! {
            biased;
            res = shutdown.changed() => {
                if res.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            _ = interval.tick() => {
                poll_sessions_once(&app, &mut tracker, current_unix_secs()).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_attention_handles_working_to_idle_and_cues() {
        let mut entry = TrackedSession::default();
        let mut info = LiveSessionInfo {
            tmux_name: "cockpit-1".to_owned(),
            session_activity: Some(100),
            pane_current_command: Some("node".to_owned()),
            ..LiveSessionInfo::default()
        };

        // Initial attach records baseline without alerting.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 100, 10, None),
            None
        );
        assert_eq!(entry.last_activity, Some(100));
        assert!(!entry.seen_working);

        // Activity advance -> Working.
        info.session_activity = Some(105);
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 106, 10, None),
            Some(AttentionState::Working)
        );
        assert!(entry.seen_working);

        // Below threshold -> None.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 114, 10, None),
            None
        );

        // Reaches threshold -> Idle (once).
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 115, 10, None),
            Some(AttentionState::Idle)
        );
        assert!(!entry.seen_working);
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 130, 10, None),
            None
        );

        // Pane title "◇ Ready" transitions Working -> Idle immediately.
        info.session_activity = Some(140);
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 140, 10, None),
            Some(AttentionState::Working)
        );
        info.pane_title = Some("◇  Ready (repo)".to_owned());
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 141, 10, None),
            Some(AttentionState::Idle)
        );

        // Rising-edge cue: NeedsInput fires once while sticky cue remains active, then resets when cleared.
        info.pane_title = Some("✋  Action Required (repo)".to_owned());
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 142, 10, None),
            Some(AttentionState::NeedsInput)
        );
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::NeedsInput, 144, 10, None),
            None
        );

        info.pane_title = None;
        info.window_bell_flag = false;
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::NeedsInput, 145, 10, None),
            None
        );

        info.window_bell_flag = true;
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::NeedsInput, 146, 10, None),
            Some(AttentionState::NeedsInput)
        );
    }

    #[test]
    fn classify_attention_recovers_working_after_restart_and_ignores_plain_shell_titles() {
        let mut entry = TrackedSession::default();
        let mut info = LiveSessionInfo {
            tmux_name: "cockpit-2".to_owned(),
            session_activity: Some(200),
            pane_current_command: Some("bash".to_owned()),
            pane_title: Some("✋  Action Required (old)".to_owned()),
            ..LiveSessionInfo::default()
        };

        // Plain shell ignores sticky agent pane title, but records baseline and recovers Working.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 200, 10, None),
            None
        );
        assert!(entry.seen_working);

        // Once threshold passes, transitions cleanly back to Idle.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 210, 10, None),
            Some(AttentionState::Idle)
        );
        info.session_activity = Some(211);
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 211, 10, None),
            Some(AttentionState::Working)
        );
    }

    #[test]
    fn classify_attention_uses_adapter_title_cues_and_keeps_needs_input_sticky() {
        let adapters = crate::adapters::builtin_adapters();
        let agy_argv = vec!["agy".to_owned()];
        let agy = crate::adapters::resolve_adapter(&agy_argv, &adapters);
        assert!(agy.is_some());

        let mut entry = TrackedSession::default();
        let mut info = LiveSessionInfo {
            tmux_name: "cockpit-agy".to_owned(),
            session_activity: Some(100),
            pane_current_command: Some("agy".to_owned()),
            pane_title: Some("⚑ 1 needs you · Antigravity CLI · Task".to_owned()),
            ..LiveSessionInfo::default()
        };

        // Adapter cue triggers NeedsInput immediately.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 100, 10, agy),
            Some(AttentionState::NeedsInput)
        );
        // Even if terminal activity advances (e.g. TUI repaint) while cue remains, it stays NeedsInput.
        info.session_activity = Some(105);
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::NeedsInput, 106, 10, agy),
            None
        );
        // Even long after silence threshold, it must NOT downgrade to Idle.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::NeedsInput, 500, 10, agy),
            None
        );

        // Custom adapter cues override built-in cues.
        let custom = crate::adapters::AgentAdapter {
            name: "custom".to_owned(),
            match_bin: vec!["custom".to_owned()],
            start_extra_argv: Vec::new(),
            resume_argv: Vec::new(),
            detect_fd_glob: None,
            detect_fd_globs: Vec::new(),
            needs_input_title_cues: vec!["ASK_HUMAN".to_owned()],
            working_title_cues: Vec::new(),
            ready_title_cues: vec!["ALL_DONE".to_owned()],
            image_paste_mode: None,
        };
        let mut c_entry = TrackedSession::default();
        let mut c_info = LiveSessionInfo {
            tmux_name: "cockpit-custom".to_owned(),
            session_activity: Some(200),
            pane_current_command: Some("custom".to_owned()),
            pane_title: Some("ASK_HUMAN: approve?".to_owned()),
            ..LiveSessionInfo::default()
        };
        assert_eq!(
            classify_attention(
                &c_info,
                &mut c_entry,
                AttentionState::Idle,
                200,
                10,
                Some(&custom)
            ),
            Some(AttentionState::NeedsInput)
        );
        c_info.pane_title = Some("working".to_owned());
        c_info.session_activity = Some(205);
        assert_eq!(
            classify_attention(
                &c_info,
                &mut c_entry,
                AttentionState::NeedsInput,
                205,
                10,
                Some(&custom)
            ),
            Some(AttentionState::Working)
        );
        c_info.pane_title = Some("ALL_DONE".to_owned());
        assert_eq!(
            classify_attention(
                &c_info,
                &mut c_entry,
                AttentionState::Working,
                206,
                10,
                Some(&custom)
            ),
            Some(AttentionState::Idle)
        );
    }

    #[test]
    fn classify_attention_keeps_working_on_working_title_cue_even_past_silence_threshold() {
        let adapters = crate::adapters::builtin_adapters();
        let gemini = crate::adapters::resolve_adapter(&["gemini".to_owned()], &adapters);
        let mut entry = TrackedSession::default();
        let info = LiveSessionInfo {
            tmux_name: "cockpit-gem".to_owned(),
            pane_current_command: Some("node".to_owned()),
            pane_title: Some("✦  Working… (c4-brain)".to_owned()),
            session_activity: Some(100),
            ..LiveSessionInfo::default()
        };
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 500, 30, gemini),
            Some(AttentionState::Working)
        );
        // Subsequent ticks while still working return None and never drop to Idle.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 600, 30, gemini),
            None
        );
    }

    #[test]
    fn classify_attention_keeps_working_when_pane_changed_and_idles_when_static() {
        let mut entry = TrackedSession {
            pane_changed: true,
            ..TrackedSession::default()
        };
        let info = LiveSessionInfo {
            tmux_name: "cockpit-agy".to_owned(),
            pane_current_command: Some("agy".to_owned()),
            session_activity: Some(100),
            ..LiveSessionInfo::default()
        };
        // Pane output changed -> promote back to Working even though session_activity is old.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 500, 30, None),
            Some(AttentionState::Working)
        );
        // Still working until 30s after the last pane change (now=500 -> 530).
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 520, 30, None),
            None
        );
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 530, 30, None),
            Some(AttentionState::Idle)
        );
    }
}
