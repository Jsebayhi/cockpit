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

/// Classifies a live tmux session's attention transition for one poll tick.
///
/// Returns `Some(next_state)` only when an explicit cue or activity edge warrants
/// updating `AttentionState`.
#[must_use]
pub fn classify_attention(
    info: &LiveSessionInfo,
    entry: &mut TrackedSession,
    now_secs: u64,
    idle_threshold_secs: u64,
) -> Option<AttentionState> {
    let title = info.pane_title.as_deref().unwrap_or("");
    if info.window_bell_flag || title.contains("Action Required") || title.contains('✋') {
        entry.seen_working = false;
        if let Some(act) = info.session_activity {
            entry.last_activity = Some(act);
        }
        return Some(AttentionState::NeedsInput);
    }

    if let Some(act) = info.session_activity {
        match entry.last_activity {
            None => {
                // Initial observation on attach/startup: record baseline without false-positive alert.
                entry.last_activity = Some(act);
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

    if entry.seen_working {
        let ready_by_title = title.contains("Ready") || title.contains('◇');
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
    let Ok(live_sessions) = app
        .with_runtime_async(|rt| rt.list_live_sessions())
        .await
    else {
        return;
    };

    let by_name: HashMap<String, LiveSessionInfo> = live_sessions
        .into_iter()
        .map(|info| (info.tmux_name.clone(), info))
        .collect();

    let known_sessions: Vec<(SessionId, String)> = app
        .read_state_async(|guard| {
            guard
                .sessions()
                .iter()
                .map(|s| (s.id, s.tmux_target.clone()))
                .collect()
        })
        .await
        .unwrap_or_default();

    let known_ids: Vec<SessionId> = known_sessions.iter().map(|(id, _)| *id).collect();
    tracker.retain_known(&known_ids);

    for (session_id, tmux_target) in known_sessions {
        let Some(info) = by_name.get(&tmux_target) else {
            continue;
        };
        let entry = tracker.entry_for(session_id);
        if let Some(next_state) =
            classify_attention(info, entry, now_secs, app.idle_threshold_secs)
        {
            let _ = app.update_session_attention(session_id, next_state);
        }
    }
}

/// Runs the background 2-second inactivity monitor loop until `shutdown` becomes `true`.
pub async fn run_session_monitor(app: Arc<AppState>, mut shutdown: watch::Receiver<bool>) {
    let mut tracker = SessionMonitorTracker::new();
    let mut interval = tokio::time::interval(MONITOR_POLL_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval.tick().await;

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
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
            ..LiveSessionInfo::default()
        };

        // Initial attach records baseline without alerting.
        assert_eq!(classify_attention(&info, &mut entry, 100, 10), None);
        assert_eq!(entry.last_activity, Some(100));
        assert!(!entry.seen_working);

        // Activity advance -> Working.
        info.session_activity = Some(105);
        assert_eq!(
            classify_attention(&info, &mut entry, 106, 10),
            Some(AttentionState::Working)
        );
        assert!(entry.seen_working);

        // Below threshold -> None.
        assert_eq!(classify_attention(&info, &mut entry, 114, 10), None);

        // Reaches threshold -> Idle (once).
        assert_eq!(
            classify_attention(&info, &mut entry, 115, 10),
            Some(AttentionState::Idle)
        );
        assert!(!entry.seen_working);
        assert_eq!(classify_attention(&info, &mut entry, 130, 10), None);

        // Pane title "◇ Ready" transitions Working -> Idle immediately.
        info.session_activity = Some(140);
        assert_eq!(
            classify_attention(&info, &mut entry, 140, 10),
            Some(AttentionState::Working)
        );
        info.pane_title = Some("◇  Ready (repo)".to_owned());
        assert_eq!(
            classify_attention(&info, &mut entry, 141, 10),
            Some(AttentionState::Idle)
        );

        // Bell or Action Required transitions immediately to NeedsInput.
        info.pane_title = Some("✋  Action Required (repo)".to_owned());
        assert_eq!(
            classify_attention(&info, &mut entry, 142, 10),
            Some(AttentionState::NeedsInput)
        );

        info.pane_title = None;
        info.window_bell_flag = true;
        assert_eq!(
            classify_attention(&info, &mut entry, 143, 10),
            Some(AttentionState::NeedsInput)
        );
    }
}
