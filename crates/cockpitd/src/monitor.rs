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
    pub pending_pane_change_at: Option<u64>,
    pub seen_working: bool,
    pub bell_active: bool,
    pub needs_input_cue_active: bool,
}

/// Attention transition emitted by [`classify_attention_transition`], including whether a terminal bell triggered it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttentionTransition {
    pub state: AttentionState,
    pub from_bell: bool,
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
/// Uses independent rising-edge latches for terminal bells (`bell_action`) and title cues
/// so sticky bells never block subsequent `Working` transitions or spam notifications.
#[must_use]
pub fn classify_attention(
    info: &LiveSessionInfo,
    entry: &mut TrackedSession,
    current_attention: AttentionState,
    now_secs: u64,
    idle_threshold_secs: u64,
    behavior: &cockpit_core::AgentBehavior,
) -> Option<AttentionState> {
    classify_attention_transition(
        info,
        entry,
        current_attention,
        now_secs,
        idle_threshold_secs,
        behavior,
    )
    .map(|t| t.state)
}

/// Classifies a live tmux session's attention transition along with bell-origin metadata.
#[must_use]
pub fn classify_attention_transition(
    info: &LiveSessionInfo,
    entry: &mut TrackedSession,
    current_attention: AttentionState,
    now_secs: u64,
    idle_threshold_secs: u64,
    behavior: &cockpit_core::AgentBehavior,
) -> Option<AttentionTransition> {
    let title = info.pane_title.as_deref().unwrap_or("");
    let plain_shell = is_plain_shell(info.pane_current_command.as_deref());

    if info.window_bell_flag {
        if !entry.bell_active {
            entry.bell_active = true;
            if let Some(target) = behavior.bell_action {
                entry.pane_changed = false;
                entry.pending_pane_change_at = None;
                if let Some(act) = info.session_activity {
                    entry.last_activity = Some(act);
                    entry.last_session_activity = Some(act);
                }
                match target {
                    AttentionState::NeedsInput => {
                        entry.seen_working = false;
                        return Some(AttentionTransition {
                            state: AttentionState::NeedsInput,
                            from_bell: true,
                        });
                    }
                    AttentionState::Idle => {
                        entry.seen_working = false;
                        return Some(AttentionTransition {
                            state: AttentionState::Idle,
                            from_bell: true,
                        });
                    }
                    AttentionState::Working => {
                        entry.seen_working = true;
                        return (current_attention != AttentionState::Working).then_some(
                            AttentionTransition {
                                state: AttentionState::Working,
                                from_bell: true,
                            },
                        );
                    }
                    AttentionState::ReadyForReview | AttentionState::Errored => {}
                }
            }
        }
    } else {
        entry.bell_active = false;
    }

    let title_needs_input =
        !plain_shell && crate::adapters::matches_needs_input_title(title, behavior);
    if title_needs_input {
        entry.seen_working = false;
        entry.pane_changed = false;
        entry.pending_pane_change_at = None;
        if let Some(act) = info.session_activity {
            entry.last_activity = Some(act);
            entry.last_session_activity = Some(act);
        }
        if !entry.needs_input_cue_active {
            entry.needs_input_cue_active = true;
            return Some(AttentionTransition {
                state: AttentionState::NeedsInput,
                from_bell: false,
            });
        }
        return None;
    }
    entry.needs_input_cue_active = false;

    let working_by_title = !plain_shell && crate::adapters::matches_working_title(title, behavior);
    let ready_by_title = !plain_shell && crate::adapters::matches_ready_title(title, behavior);
    if working_by_title {
        entry.pane_changed = false;
        entry.pending_pane_change_at = None;
        entry.last_activity = Some(now_secs);
        if let Some(act) = info.session_activity {
            entry.last_session_activity = Some(act);
        }
        entry.seen_working = true;
        return (current_attention != AttentionState::Working).then_some(AttentionTransition {
            state: AttentionState::Working,
            from_bell: false,
        });
    }
    if ready_by_title {
        entry.pane_changed = false;
        entry.pending_pane_change_at = None;
        if let Some(act) = info.session_activity {
            entry.last_session_activity = Some(act);
        }
        if entry.seen_working || current_attention == AttentionState::Working {
            entry.seen_working = false;
            return Some(AttentionTransition {
                state: AttentionState::Idle,
                from_bell: false,
            });
        }
        return None;
    }
    if entry.pane_changed {
        entry.pane_changed = false;
        if behavior.detect_pane_activity {
            if current_attention == AttentionState::Working || entry.seen_working {
                entry.pending_pane_change_at = None;
                entry.last_activity = Some(now_secs);
                if let Some(act) = info.session_activity {
                    entry.last_session_activity = Some(act);
                }
                return None;
            }
            if entry
                .pending_pane_change_at
                .is_some_and(|t| now_secs.saturating_sub(t) <= 6)
            {
                entry.pending_pane_change_at = None;
                entry.last_activity = Some(now_secs);
                if let Some(act) = info.session_activity {
                    entry.last_session_activity = Some(act);
                }
                entry.seen_working = true;
                return Some(AttentionTransition {
                    state: AttentionState::Working,
                    from_bell: false,
                });
            }
            entry.pending_pane_change_at = Some(now_secs);
            if let Some(act) = info.session_activity {
                entry.last_session_activity = Some(act);
            }
            return None;
        }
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
                entry.pending_pane_change_at = None;
                entry.last_session_activity = Some(act);
                entry.last_activity = Some(act);
                entry.seen_working = true;
                return (current_attention != AttentionState::Working).then_some(
                    AttentionTransition {
                        state: AttentionState::Working,
                        from_bell: false,
                    },
                );
            }
            Some(_) => {}
        }
    }

    let is_working = entry.seen_working || current_attention == AttentionState::Working;
    if is_working {
        let ready_by_silence = behavior.detect_idle_silence
            && entry
                .last_activity
                .is_some_and(|act| now_secs.saturating_sub(act) >= idle_threshold_secs);
        if ready_by_silence {
            entry.seen_working = false;
            return Some(AttentionTransition {
                state: AttentionState::Idle,
                from_bell: false,
            });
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
    agent: cockpit_core::AgentBehavior,
    working_dir: Option<String>,
    resume_id: Option<String>,
}

pub(crate) async fn handle_dead_pane(
    app: &Arc<AppState>,
    sid: SessionId,
    exit_policy: &cockpit_core::ExitCodePolicy,
    dead_status: Option<i32>,
    dead_signal: Option<i32>,
    now_secs: u64,
) -> bool {
    let lock = app.session_lifecycle_lock(sid);
    let _guard = lock.lock().await;
    let action = exit_policy.resolve(dead_status, dead_signal);
    let persisted = match action {
        cockpit_core::ExitCodeAction::Suspend => app
            .mutate_and_save_async(move |guard| -> Result<(), cockpit_core::DomainError> {
                let _ = guard.suspend_session(sid, now_secs);
                Ok(())
            })
            .await
            .map_err(|err| format!("{err:?}")),
        cockpit_core::ExitCodeAction::Close | cockpit_core::ExitCodeAction::Archive => {
            let archived = app
                .read_state_async(move |guard| {
                    guard.sessions().iter().find(|s| s.id == sid).map(|meta| {
                        let ws_name = guard
                            .find_workspace(meta.workspace_id)
                            .map_or_else(|| "Workspace".to_owned(), |w| w.name().to_owned());
                        let nav_name = guard
                            .navigation_context(meta.navigation_context_id)
                            .map(|c| c.name().to_owned());
                        cockpit_core::ArchivedSession {
                            session: cockpit_core::RecoverableSession::from(meta),
                            workspace_name: ws_name,
                            navigation_context_name: nav_name,
                            archived_at: now_secs,
                            archived_from: cockpit_core::ArchivedFrom::Live,
                        }
                    })
                })
                .await
                .ok()
                .flatten();
            let Some(archived) = archived else {
                return false;
            };
            let archives_add = Arc::clone(&app.archives);
            let archive_res = tokio::task::spawn_blocking(move || {
                archives_add
                    .lock()
                    .map_err(|_| "archive lock poisoned".to_owned())
                    .and_then(|mut g| g.add(archived).map_err(|err| format!("{err:?}")))
            })
            .await
            .map_err(|err| format!("{err:?}"))
            .and_then(|res| res);
            if let Err(err) = archive_res {
                tracing::error!(
                    session_id = ?sid,
                    error = %err,
                    "failed to persist archived session exit; keeping tmux pane for retry"
                );
                return false;
            }
            app.mutate_and_save_async(move |guard| -> Result<(), cockpit_core::DomainError> {
                let _ = guard.remove_session(sid);
                Ok(())
            })
            .await
            .map_err(|err| format!("{err:?}"))
        }
    };
    if let Err(err) = persisted {
        tracing::error!(
            session_id = ?sid,
            error = %err,
            "failed to persist session exit transition; keeping tmux pane for retry"
        );
        return false;
    }
    let _ = app
        .with_runtime_async(move |rt| {
            let _ = rt.terminate_session(sid);
            Ok::<_, std::convert::Infallible>(())
        })
        .await;
    let remove_children = !matches!(action, cockpit_core::ExitCodeAction::Suspend);
    app.cap.unbind_sessions(&[sid]);
    crate::cap::cascade_stop_children(app, sid, remove_children).await;
    app.cleanup_ephemeral_session_maps(&[sid]);
    app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
    true
}

pub async fn reconcile_exited_session(
    app: &Arc<AppState>,
    session_id: SessionId,
    now_secs: u64,
) -> bool {
    let target_meta = app
        .read_state_async(move |guard| {
            guard
                .sessions()
                .iter()
                .find(|s| s.id == session_id && s.kind == cockpit_core::SessionKind::Tmux)
                .map(|s| (s.tmux_target.clone(), s.agent.exit_policy.clone()))
        })
        .await
        .ok()
        .flatten();
    let Some((tmux_target, exit_policy)) = target_meta else {
        return false;
    };
    let Ok(live_sessions) = app.with_runtime_async(|rt| rt.list_live_sessions()).await else {
        return false;
    };
    if let Some(info) = live_sessions
        .into_iter()
        .find(|s| s.tmux_name == tmux_target)
    {
        if !info.pane_dead {
            return false;
        }
        return handle_dead_pane(
            app,
            session_id,
            &exit_policy,
            info.pane_dead_status,
            info.pane_dead_signal,
            now_secs,
        )
        .await;
    }
    let lock = app.session_lifecycle_lock(session_id);
    let _guard = lock.lock().await;
    let res = app
        .mutate_and_save_async(move |guard| -> Result<(), cockpit_core::DomainError> {
            let _ = guard.suspend_session(session_id, now_secs);
            Ok(())
        })
        .await;
    match res {
        Ok(()) => {
            tracing::warn!(
                session_id = ?session_id,
                "tmux session disappeared unexpectedly; auto-suspended"
            );
            app.cap.unbind_sessions(&[session_id]);
            crate::cap::cascade_stop_children(app, session_id, false).await;
            app.cleanup_ephemeral_session_maps(&[session_id]);
            app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
            true
        }
        Err(err) => {
            tracing::error!(
                session_id = ?session_id,
                error = ?err,
                "failed to persist auto-suspend for missing tmux session"
            );
            false
        }
    }
}

/// Performs one non-blocking monitor pass over live tmux sessions.
pub async fn poll_sessions_once(
    app: &Arc<AppState>,
    tracker: &mut SessionMonitorTracker,
    now_secs: u64,
) {
    tracker.tick_count = tracker.tick_count.wrapping_add(1);
    let check_cwd = tracker.tick_count.is_multiple_of(5);

    let known_sessions: Vec<KnownSessionSnapshot> = app
        .read_state_async(|guard| {
            guard
                .sessions()
                .iter()
                .filter(|s| s.kind == cockpit_core::SessionKind::Tmux)
                .map(|s| KnownSessionSnapshot {
                    id: s.id,
                    tmux_target: s.tmux_target.clone(),
                    attention: s.attention,
                    agent: s.agent.clone(),
                    working_dir: s.working_dir.clone(),
                    resume_id: s.resume_id.clone(),
                })
                .collect()
        })
        .await
        .unwrap_or_default();

    let Ok(live_sessions) = app.with_runtime_async(|rt| rt.list_live_sessions()).await else {
        return;
    };

    let by_name: HashMap<String, LiveSessionInfo> = live_sessions
        .into_iter()
        .map(|info| (info.tmux_name.clone(), info))
        .collect();

    let known_ids: Vec<SessionId> = known_sessions.iter().map(|s| s.id).collect();
    tracker.retain_known(&known_ids);

    let missing_ids: Vec<SessionId> = known_sessions
        .iter()
        .filter(|s| !by_name.contains_key(&s.tmux_target))
        .map(|s| s.id)
        .collect();
    if !missing_ids.is_empty() {
        let missing_for_save = missing_ids.clone();
        let save_res = app
            .mutate_and_save_async(move |guard| -> Result<(), cockpit_core::DomainError> {
                for sid in &missing_for_save {
                    let _ = guard.suspend_session(*sid, now_secs);
                }
                Ok(())
            })
            .await;
        match save_res {
            Ok(()) => {
                tracing::warn!(
                    count = missing_ids.len(),
                    "tmux sessions disappeared unexpectedly at runtime; auto-suspended"
                );
                app.cap.unbind_sessions(&missing_ids);
                for &sid in &missing_ids {
                    crate::cap::cascade_stop_children(app, sid, false).await;
                }
                app.cleanup_ephemeral_session_maps(&missing_ids);
                app.emit_event(serde_json::json!({ "type": "state_changed" }).to_string());
            }
            Err(err) => {
                tracing::error!(
                    error = ?err,
                    "failed to persist auto-suspend for missing tmux sessions; will retry"
                );
            }
        }
    }

    let mut tracking_updates: Vec<(SessionId, Option<String>, Option<String>)> = Vec::new();

    for snap in known_sessions {
        let Some(info) = by_name.get(&snap.tmux_target) else {
            continue;
        };
        if info.pane_dead {
            let _ = handle_dead_pane(
                app,
                snap.id,
                &snap.agent.exit_policy,
                info.pane_dead_status,
                info.pane_dead_signal,
                now_secs,
            )
            .await;
            continue;
        }
        let behavior = &snap.agent;
        let entry = tracker.entry_for(snap.id);
        let title = info.pane_title.as_deref().unwrap_or("");
        let plain_shell = is_plain_shell(info.pane_current_command.as_deref());
        let skip_pane_probe = plain_shell
            || !behavior.detect_pane_activity
            || crate::adapters::matches_needs_input_title(title, behavior)
            || crate::adapters::matches_working_title(title, behavior)
            || crate::adapters::matches_ready_title(title, behavior);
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
        let transition = classify_attention_transition(
            info,
            entry,
            snap.attention,
            now_secs,
            app.idle_threshold_secs,
            behavior,
        );
        let next_state = transition.map(|t| t.state);
        if let Some(tr) = transition {
            let _ = app
                .update_session_attention_with_origin_async(snap.id, tr.state, tr.from_bell)
                .await;
        }

        let fd_patterns = snap.agent.detect_fd_globs.clone();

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
        if let Err(err) = app
            .mutate_and_save_async(move |guard| -> Result<(), cockpit_core::DomainError> {
                for (sid, dir, rid) in tracking_updates {
                    let _ = guard.update_session_runtime_tracking(sid, dir, rid);
                }
                Ok(())
            })
            .await
        {
            tracing::error!(
                error = ?err,
                "failed to persist session runtime tracking updates"
            );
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
        let gemini = cockpit_core::AgentBehavior::gemini();
        let mut entry = TrackedSession::default();
        let mut info = LiveSessionInfo {
            tmux_name: "cockpit-1".to_owned(),
            session_activity: Some(100),
            pane_current_command: Some("node".to_owned()),
            ..LiveSessionInfo::default()
        };

        // Initial attach records baseline without alerting.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 100, 10, &gemini),
            None
        );
        assert_eq!(entry.last_activity, Some(100));
        assert!(!entry.seen_working);

        // Activity advance -> Working.
        info.session_activity = Some(105);
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 106, 10, &gemini),
            Some(AttentionState::Working)
        );
        assert!(entry.seen_working);

        // Below threshold -> None.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 114, 10, &gemini),
            None
        );

        // Reaches threshold -> Idle (once).
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 115, 10, &gemini),
            Some(AttentionState::Idle)
        );
        assert!(!entry.seen_working);
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 130, 10, &gemini),
            None
        );

        // Pane title "◇ Ready" transitions Working -> Idle immediately.
        info.session_activity = Some(140);
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 140, 10, &gemini),
            Some(AttentionState::Working)
        );
        info.pane_title = Some("◇  Ready (repo)".to_owned());
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 141, 10, &gemini),
            Some(AttentionState::Idle)
        );

        // Rising-edge cue: NeedsInput fires once while sticky cue remains active, then resets when cleared.
        info.pane_title = Some("✋  Action Required (repo)".to_owned());
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 142, 10, &gemini),
            Some(AttentionState::NeedsInput)
        );
        assert_eq!(
            classify_attention(
                &info,
                &mut entry,
                AttentionState::NeedsInput,
                144,
                10,
                &gemini
            ),
            None
        );

        info.pane_title = None;
        info.window_bell_flag = false;
        assert_eq!(
            classify_attention(
                &info,
                &mut entry,
                AttentionState::NeedsInput,
                145,
                10,
                &gemini
            ),
            None
        );

        info.window_bell_flag = true;
        assert_eq!(
            classify_attention(
                &info,
                &mut entry,
                AttentionState::NeedsInput,
                146,
                10,
                &gemini
            ),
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
        let empty = cockpit_core::AgentBehavior::default();
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 200, 10, &empty),
            None
        );
        assert!(entry.seen_working);

        // Once threshold passes, transitions cleanly back to Idle.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 210, 10, &empty),
            Some(AttentionState::Idle)
        );
        info.session_activity = Some(211);
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 211, 10, &empty),
            Some(AttentionState::Working)
        );
    }

    #[test]
    fn classify_attention_uses_adapter_title_cues_and_keeps_needs_input_sticky() {
        let agy = cockpit_core::AgentBehavior::agy();

        let mut entry = TrackedSession::default();
        let mut info = LiveSessionInfo {
            tmux_name: "cockpit-agy".to_owned(),
            session_activity: Some(100),
            pane_current_command: Some("agy".to_owned()),
            pane_title: Some("⚑ 1 needs you · Antigravity CLI · Task".to_owned()),
            ..LiveSessionInfo::default()
        };

        // Behavior cue triggers NeedsInput immediately.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 100, 10, &agy),
            Some(AttentionState::NeedsInput)
        );
        // Even if terminal activity advances (e.g. TUI repaint) while cue remains, it stays NeedsInput.
        info.session_activity = Some(105);
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::NeedsInput, 106, 10, &agy),
            None
        );
        // Even long after silence threshold, it must NOT downgrade to Idle.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::NeedsInput, 500, 10, &agy),
            None
        );

        // Custom behavior cues override built-in cues.
        let custom = cockpit_core::AgentBehavior {
            needs_input_title_cues: vec!["ASK_HUMAN".to_owned()],
            ready_title_cues: vec!["ALL_DONE".to_owned()],
            ..cockpit_core::AgentBehavior::default()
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
                &custom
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
                &custom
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
                &custom
            ),
            Some(AttentionState::Idle)
        );
    }

    #[test]
    fn classify_attention_keeps_working_on_working_title_cue_even_past_silence_threshold() {
        let gemini = cockpit_core::AgentBehavior::gemini();
        let mut entry = TrackedSession::default();
        let info = LiveSessionInfo {
            tmux_name: "cockpit-gem".to_owned(),
            pane_current_command: Some("node".to_owned()),
            pane_title: Some("✦  Working… (c4-brain)".to_owned()),
            session_activity: Some(100),
            ..LiveSessionInfo::default()
        };
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 500, 30, &gemini),
            Some(AttentionState::Working)
        );
        // Subsequent ticks while still working return None and never drop to Idle.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 600, 30, &gemini),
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
        // First pane change from Idle is debounced (prevents single TUI redraws from oscillating).
        let empty = cockpit_core::AgentBehavior::default();
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 500, 30, &empty),
            None
        );
        // Second confirming pane change within 6s promotes back to Working even though session_activity is old.
        entry.pane_changed = true;
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 502, 30, &empty),
            Some(AttentionState::Working)
        );
        // Still working until 30s after the last pane change (now=502 -> 532).
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 520, 30, &empty),
            None
        );
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Working, 532, 30, &empty),
            Some(AttentionState::Idle)
        );
    }

    #[test]
    fn ready_title_prevents_redraw_oscillation_spam() {
        let gemini = cockpit_core::AgentBehavior::gemini();
        let mut entry = TrackedSession::default();
        let mut info = LiveSessionInfo {
            tmux_name: "cockpit-gem".to_owned(),
            pane_current_command: Some("node".to_owned()),
            pane_title: Some("◇  Ready (c4-brain)".to_owned()),
            session_activity: Some(100),
            ..LiveSessionInfo::default()
        };
        // Even if pane_changed or session_activity advances while title says Ready, Idle stays None.
        entry.pane_changed = true;
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 100, 30, &gemini),
            None
        );
        info.session_activity = Some(105);
        entry.pane_changed = true;
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 105, 30, &gemini),
            None
        );
    }

    #[test]
    fn single_pane_redraw_while_idle_is_debounced_until_second_tick() {
        let empty = cockpit_core::AgentBehavior::default();
        let mut entry = TrackedSession {
            last_session_activity: Some(100),
            pane_changed: true,
            ..TrackedSession::default()
        };
        let info = LiveSessionInfo {
            tmux_name: "cockpit-agy".to_owned(),
            pane_current_command: Some("agy".to_owned()),
            session_activity: Some(100),
            ..LiveSessionInfo::default()
        };
        // First redraw at t=200 -> recorded as pending, stays Idle.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 200, 30, &empty),
            None
        );
        // Second redraw >6s later (t=210) -> treated as another isolated redraw, stays Idle.
        entry.pane_changed = true;
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 210, 30, &empty),
            None
        );
        // Confirming redraw within 6s (t=212) -> promotes to Working.
        entry.pane_changed = true;
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 212, 30, &empty),
            Some(AttentionState::Working)
        );
    }

    #[test]
    fn per_session_trigger_flags_disable_bell_pane_activity_and_idle_silence() {
        let disabled = cockpit_core::AgentBehavior {
            bell_action: None,
            detect_pane_activity: false,
            detect_idle_silence: false,
            ..cockpit_core::AgentBehavior::default()
        };
        let mut entry = TrackedSession {
            last_session_activity: Some(100),
            last_activity: Some(100),
            pane_changed: true,
            ..TrackedSession::default()
        };
        let mut info = LiveSessionInfo {
            tmux_name: "cockpit-custom".to_owned(),
            pane_current_command: Some("node".to_owned()),
            window_bell_flag: true,
            session_activity: Some(100),
            ..LiveSessionInfo::default()
        };
        // Bell disabled -> no NeedsInput; pane_activity disabled -> no Working.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 100, 10, &disabled),
            None
        );
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 102, 10, &disabled),
            None
        );
        // Idle silence disabled -> Working never falls back to Idle by timer alone.
        info.window_bell_flag = false;
        assert_eq!(
            classify_attention(
                &info,
                &mut entry,
                AttentionState::Working,
                500,
                10,
                &disabled
            ),
            None
        );
    }

    #[test]
    fn bell_action_idle_fires_on_rising_edge_and_sticky_bell_does_not_block_working() {
        let bell_idle = cockpit_core::AgentBehavior {
            bell_action: Some(AttentionState::Idle),
            ..cockpit_core::AgentBehavior::default()
        };
        let mut entry = TrackedSession {
            last_session_activity: Some(100),
            ..TrackedSession::default()
        };
        let mut info = LiveSessionInfo {
            tmux_name: "cockpit-bell-idle".to_owned(),
            pane_current_command: Some("node".to_owned()),
            window_bell_flag: true,
            session_activity: Some(100),
            ..LiveSessionInfo::default()
        };
        assert_eq!(
            classify_attention_transition(
                &info,
                &mut entry,
                AttentionState::Idle,
                100,
                30,
                &bell_idle
            ),
            Some(AttentionTransition {
                state: AttentionState::Idle,
                from_bell: true,
            })
        );
        // Sticky window_bell_flag stays true, but subsequent session activity still transitions to Working.
        info.session_activity = Some(105);
        assert_eq!(
            classify_attention_transition(
                &info,
                &mut entry,
                AttentionState::Idle,
                105,
                30,
                &bell_idle
            ),
            Some(AttentionTransition {
                state: AttentionState::Working,
                from_bell: false,
            })
        );
    }

    #[test]
    fn single_redraw_with_session_activity_bump_does_not_fallthrough_next_tick() {
        let empty = cockpit_core::AgentBehavior::default();
        let mut entry = TrackedSession {
            last_session_activity: Some(100),
            pane_changed: true,
            ..TrackedSession::default()
        };
        let info = LiveSessionInfo {
            tmux_name: "cockpit-agy".to_owned(),
            pane_current_command: Some("agy".to_owned()),
            session_activity: Some(101),
            ..LiveSessionInfo::default()
        };
        // Tick 1: isolated pane_changed + session_activity bump is debounced.
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 200, 30, &empty),
            None
        );
        // Tick 2: no pane_changed, same session_activity=101 -> must NOT fall through to Working!
        assert_eq!(
            classify_attention(&info, &mut entry, AttentionState::Idle, 202, 30, &empty),
            None
        );
    }
}
