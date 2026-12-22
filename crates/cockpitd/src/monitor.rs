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
    pub seen_working: bool,
    pub cue_active: bool,
}

/// Stateful tracker keyed by `SessionId` across monitor poll ticks.
#[derive(Debug, Default)]
pub struct SessionMonitorTracker {
    sessions: HashMap<SessionId, TrackedSession>,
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
) -> Option<AttentionState> {
    let title = info.pane_title.as_deref().unwrap_or("");
    let plain_shell = is_plain_shell(info.pane_current_command.as_deref());
    let cue_now = info.window_bell_flag
        || (!plain_shell && (title.contains("Action Required") || title.contains('✋')));

    if cue_now {
        entry.seen_working = false;
        if let Some(act) = info.session_activity {
            entry.last_activity = Some(act);
        }
        if !entry.cue_active {
            entry.cue_active = true;
            return Some(AttentionState::NeedsInput);
        }
        return None;
    }
    entry.cue_active = false;

    if let Some(act) = info.session_activity {
        match entry.last_activity {
            None => {
                // Initial observation on attach/startup: preserve Working so it can still transition to Idle.
                entry.last_activity = Some(act);
                if current_attention == AttentionState::Working {
                    entry.seen_working = true;
                }
                return None;
            }
            Some(prev) if act != prev => {
                entry.last_activity = Some(act);
                entry.seen_working = true;
                return Some(AttentionState::Working);
            }
            Some(_) => {}
        }
    }

    let is_working = entry.seen_working || current_attention == AttentionState::Working;
    if is_working {
        let ready_by_title = !plain_shell && (title.contains('◇') || title.starts_with("Ready ("));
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

/// Performs one non-blocking monitor pass over live tmux sessions.
pub async fn poll_sessions_once(
    app: &Arc<AppState>,
    tracker: &mut SessionMonitorTracker,
    now_secs: u64,
) {
    let Ok(live_sessions) = app.with_runtime_async(|rt| rt.list_live_sessions()).await else {
        return;
    };

    let by_name: HashMap<String, LiveSessionInfo> = live_sessions
        .into_iter()
        .map(|info| (info.tmux_name.clone(), info))
        .collect();

    let known_sessions: Vec<(SessionId, String, AttentionState)> = app
        .read_state_async(|guard| {
            guard
                .sessions()
                .iter()
                .map(|s| (s.id, s.tmux_target.clone(), s.attention))
                .collect()
        })
        .await
        .unwrap_or_default();

    let known_ids: Vec<SessionId> = known_sessions.iter().map(|(id, _, _)| *id).collect();
    tracker.retain_known(&known_ids);

    for (session_id, tmux_target, current_attention) in known_sessions {
        let Some(info) = by_name.get(&tmux_target) else {
            continue;
        };
        let entry = tracker.entry_for(session_id);
        if let Some(next_state) = classify_attention(
            info,
            entry,
            current_attention,
            now_secs,
            app.idle_threshold_secs,
        ) {
            let _ = app
                .update_session_attention_async(session_id, next_state)
                .await;
        }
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
            classify_attention(&info, &mut entry, AttentionState::Idle, 100, 10),
            None
        );
        assert_eq!(entry.last_activity, Some(100));
        assert!(!entry.seen_working);

        // Activity advance -> Working.
        info.session_activity = Some(105);
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 106, 10),
            Some(AttentionState::Working)
        );
        assert!(entry.seen_working);

        // Below threshold -> None.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 114, 10),
            None
        );

        // Reaches threshold -> Idle (once).
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 115, 10),
            Some(AttentionState::Idle)
        );
        assert!(!entry.seen_working);
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 130, 10),
            None
        );

        // Pane title "◇ Ready" transitions Working -> Idle immediately.
        info.session_activity = Some(140);
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 140, 10),
            Some(AttentionState::Working)
        );
        info.pane_title = Some("◇  Ready (repo)".to_owned());
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 141, 10),
            Some(AttentionState::Idle)
        );

        // Rising-edge cue: NeedsInput fires once while sticky cue remains active, then resets when cleared.
        info.pane_title = Some("✋  Action Required (repo)".to_owned());
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 142, 10),
            Some(AttentionState::NeedsInput)
        );
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::NeedsInput, 144, 10),
            None
        );

        info.pane_title = None;
        info.window_bell_flag = false;
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::NeedsInput, 145, 10),
            None
        );

        info.window_bell_flag = true;
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::NeedsInput, 146, 10),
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
            classify_attention(&info, &mut entry, AttentionState::Working, 200, 10),
            None
        );
        assert!(entry.seen_working);

        // Once threshold passes, transitions cleanly back to Idle.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 210, 10),
            Some(AttentionState::Idle)
        );
        info.session_activity = Some(211);
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 211, 10),
            Some(AttentionState::Working)
        );
    }
}
