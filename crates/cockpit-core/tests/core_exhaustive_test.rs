//! Exhaustive coverage & mutant-killing test suite for `cockpit-core`.

use std::collections::HashMap;

use cockpit_core::{
    BrowsingContext, BrowsingContextId, ClientId, CockpitState, DomainError, NavigationContext,
    NavigationContextId, PluginId, PluginSlot, PluginSnapshot, PluginState, PluginStatusFile,
    ProfileId, SessionId, SessionProfile, SessionRegistry, Tab, TabId, TabKind, ViewportGeometry,
    ViewportLease, Workspace, WorkspaceId, STATE_SCHEMA_VERSION,
};

#[test]
fn viewport_geometry_and_lease_invariants() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        ViewportGeometry::new(0, 40),
        Err(DomainError::InvalidGeometry { cols: 0, rows: 40 })
    );
    assert_eq!(
        ViewportGeometry::new(80, 0),
        Err(DomainError::InvalidGeometry { cols: 80, rows: 0 })
    );

    let valid = ViewportGeometry::new(160, 48)?;
    assert_eq!(valid.cols(), 160);
    assert_eq!(valid.rows(), 48);

    let bad_json = r#"{"cols":0,"rows":24}"#;
    assert!(serde_json::from_str::<ViewportGeometry>(bad_json).is_err());

    let bad_lease_json = r#"{"holder":null,"geometry":{"cols":80,"rows":0}}"#;
    assert!(serde_json::from_str::<ViewportLease>(bad_lease_json).is_err());

    let desktop = ClientId::new();
    let mobile = ClientId::new();
    let mobile_geom = ViewportGeometry::new(42, 28)?;
    let mut lease = ViewportLease::new(valid);

    assert_eq!(
        lease.authorize_resize(desktop, valid),
        Err(DomainError::ViewportLeaseDenied { client: desktop })
    );
    lease.claim(desktop);
    assert_eq!(lease.holder(), Some(desktop));
    assert_eq!(
        lease.authorize_resize(mobile, mobile_geom),
        Err(DomainError::ViewportLeaseDenied { client: mobile })
    );
    lease.release(mobile);
    assert_eq!(lease.holder(), Some(desktop));

    lease.claim(mobile);
    assert_eq!(lease.authorize_resize(mobile, mobile_geom), Ok(mobile_geom));
    lease.release(mobile);
    assert_eq!(lease.holder(), None);
    Ok(())
}

#[test]
fn newtype_defaults_and_workspace_accessors_work() -> Result<(), Box<dyn std::error::Error>> {
    let s1 = SessionId::default();
    assert_ne!(s1, SessionId::default());
    assert_eq!(s1.tmux_name(), format!("cockpit-{}", s1.0.simple()));
    assert_ne!(WorkspaceId::default(), WorkspaceId::default());
    assert_ne!(
        NavigationContextId::default(),
        NavigationContextId::default()
    );
    assert_ne!(ClientId::default(), ClientId::default());
    assert_ne!(TabId::default(), TabId::default());
    assert_ne!(ProfileId::default(), ProfileId::default());

    assert!(Workspace::new("x", "").is_err());
    assert!(Workspace::new("x", "relative/path").is_err());
    let ws = Workspace::new("  cockpit  ", "/tmp/cockpit")?;
    assert_eq!(ws.name(), "cockpit");
    assert_eq!(ws.root_path(), "/tmp/cockpit");

    let json = serde_json::to_string(&ws)?;
    let decoded: Workspace = serde_json::from_str(&json)?;
    assert_eq!(decoded, ws);
    Ok(())
}

#[test]
fn navigation_context_edge_cases_and_serde_invariants() -> Result<(), Box<dyn std::error::Error>> {
    let ws = WorkspaceId::new();
    let mut nav = NavigationContext::new(ws);
    assert_eq!(nav.workspace_id(), ws);

    let missing = TabId::new();
    assert_eq!(
        nav.focus_tab(missing),
        Err(DomainError::TabNotFound { tab: missing })
    );
    assert_eq!(
        nav.close_tab(missing),
        Err(DomainError::TabNotFound { tab: missing })
    );

    let t1 = TabId::new();
    let t2 = TabId::new();
    nav.open_tab(Tab {
        id: t1,
        title: "a.rs".to_owned(),
        payload: TabKind::File {
            path: "a.rs".to_owned(),
        },
    })?;
    nav.open_tab(Tab {
        id: t2,
        title: "b.rs".to_owned(),
        payload: TabKind::Diff {
            path: "b.rs".to_owned(),
        },
    })?;
    assert_eq!(nav.active_tab(), Some(t2));
    assert_eq!(
        nav.focus_tab(missing),
        Err(DomainError::TabNotFound { tab: missing })
    );
    let valid_nav_json = serde_json::to_string(&nav)?;
    assert_eq!(
        serde_json::from_str::<NavigationContext>(&valid_nav_json)?,
        nav
    );

    nav.set_expanded_dirs(vec!["src".to_owned(), "docs".to_owned()]);
    assert_eq!(nav.expanded_dirs(), &["src".to_owned(), "docs".to_owned()]);

    nav.close_tab(t1)?;
    assert_eq!(nav.active_tab(), Some(t2));
    assert_eq!(
        nav.focus_tab(missing),
        Err(DomainError::TabNotFound { tab: missing })
    );
    let valid_nav_json = serde_json::to_string(&nav)?;
    assert_eq!(
        serde_json::from_str::<NavigationContext>(&valid_nav_json)?,
        nav
    );

    nav.close_tab(t2)?;
    assert_eq!(nav.active_tab(), None);

    let dup_tab = Tab {
        id: t1,
        title: "a.rs".to_owned(),
        payload: TabKind::File {
            path: "a.rs".to_owned(),
        },
    };
    let dup_json = serde_json::json!({
        "id": nav.id(),
        "workspace_id": ws,
        "tabs": [&dup_tab, &dup_tab],
        "active_tab": t1,
    })
    .to_string();
    let parsed: Result<NavigationContext, _> = serde_json::from_str(&dup_json);
    assert!(parsed.is_err());
    Ok(())
}

#[test]
fn session_registry_and_cockpit_state_mutations_and_errors(
) -> Result<(), Box<dyn std::error::Error>> {
    let reg = SessionRegistry::new();
    assert_eq!(reg.active_session(), None);
    let s1 = SessionId::new();
    let s2 = SessionId::new();
    let reg = SessionRegistry::new();
    assert_eq!(reg.active_session(), None);
    let missing = SessionId::new();

    let mut state = CockpitState::default();

    let workspace = Workspace::new("demo", "/tmp/demo")?;
    let ws_id = workspace.id();
    state.add_workspace(workspace.clone())?;
    assert_eq!(state.workspaces().len(), 1);
    assert_eq!(state.navigation_contexts().len(), 1);
    assert_eq!(
        state.add_workspace(workspace),
        Err(DomainError::DuplicateWorkspaceId { workspace: ws_id })
    );

    let bad_ws = WorkspaceId::new();
    assert_eq!(
        state.register_session(s1, bad_ws, "shell", "bash"),
        Err(DomainError::WorkspaceNotFound { workspace: bad_ws })
    );
    assert_eq!(
        state.register_session(s1, ws_id, "   ", "bash"),
        Err(DomainError::EmptySessionName)
    );

    let nav1 = state.register_session(s1, ws_id, "main", "bash")?;
    state.register_session(s2, ws_id, "second", "agy")?;
    assert_eq!(state.sessions().len(), 2);
    assert_eq!(
        state.register_session(s1, ws_id, "dup", "bash"),
        Err(DomainError::DuplicateSessionId { session: s1 })
    );
    assert_eq!(state.registry().active_session(), Some(s2));
    assert_eq!(state.switch_session(s1)?.id(), nav1);

    let tab_id = TabId::new();
    state.navigation_context_mut(nav1)?.open_tab(Tab {
        id: tab_id,
        title: "lib.rs".to_owned(),
        payload: TabKind::File {
            path: "src/lib.rs".to_owned(),
        },
    })?;
    let ctx_s1 = state
        .session_context(s1)
        .ok_or("expected s1 context after mutation")?;
    assert_eq!(ctx_s1.tabs().len(), 1);

    let state_json = serde_json::to_string(&state)?;
    assert_eq!(serde_json::from_str::<CockpitState>(&state_json)?, state);

    let bad_ver_json = serde_json::json!({
        "version": 99,
        "workspaces": [],
        "sessions": [],
        "registry": { "contexts": {}, "active_session": null }
    })
    .to_string();
    assert!(serde_json::from_str::<CockpitState>(&bad_ver_json).is_err());

    state.remove_session(s2)?;

    assert_eq!(
        state.rename_session(s1, "  "),
        Err(DomainError::EmptySessionName)
    );
    assert_eq!(
        state.rename_session(missing, "x"),
        Err(DomainError::SessionNotFound { session: missing })
    );
    state.rename_session(s1, "  renamed  ")?;
    state.set_session_options(s1, Some("  PR #42  ".to_owned()), false)?;
    assert_eq!(
        state.set_session_options(missing, None, true),
        Err(DomainError::SessionNotFound { session: missing })
    );
    let meta = state
        .sessions()
        .first()
        .ok_or("expected registered session")?;
    assert_eq!(meta.name, "renamed");
    assert_eq!(meta.label.as_deref(), Some("PR #42"));
    assert!(!meta.mouse_mode);
    state.set_session_options(s1, Some("   ".to_owned()), true)?;
    let meta_cleared = state
        .sessions()
        .first()
        .ok_or("expected registered session")?;
    assert_eq!(meta_cleared.label, None);
    assert!(meta_cleared.mouse_mode);

    assert_eq!(
        state.remove_session(missing),
        Err(DomainError::SessionNotFound { session: missing })
    );
    state.remove_session(s1)?;
    assert!(state.sessions().is_empty());

    let profile = SessionProfile {
        id: ProfileId::new(),
        name: "Agy".to_owned(),
        icon: "🚀".to_owned(),
        kind: cockpit_core::SessionKind::Tmux,
        acp: None,
        command: "agy".to_owned(),
        args: vec!["--fast".to_owned()],
        default_dir: Some("/tmp/demo".to_owned()),
        env: HashMap::new(),
        mouse_mode: true,
        supports_image_paste: true,
        image_paste_mode: cockpit_core::ImagePasteMode::Auto,
        agent: cockpit_core::AgentBehavior::default(),
        notify_on: cockpit_core::default_notify_on(),
        allowed_spawn_profiles: Vec::new(),
        auto_approve_tools: Vec::new(),
        permission_role_ids: Vec::new(),
    };
    let pid = profile.id;
    state.add_profile(profile);
    assert_eq!(state.profiles().len(), 1);
    let updated_profile = SessionProfile {
        id: pid,
        name: "Agy Updated".to_owned(),
        icon: "⚡".to_owned(),
        kind: cockpit_core::SessionKind::Tmux,
        acp: None,
        command: "agy".to_owned(),
        args: vec![],
        default_dir: None,
        env: HashMap::new(),
        mouse_mode: false,
        supports_image_paste: false,
        image_paste_mode: cockpit_core::ImagePasteMode::Disabled,
        agent: cockpit_core::AgentBehavior::default(),
        notify_on: cockpit_core::default_notify_on(),
        allowed_spawn_profiles: Vec::new(),
        auto_approve_tools: Vec::new(),
        permission_role_ids: Vec::new(),
    };
    assert!(state.update_profile(updated_profile.clone()));
    assert_eq!(state.profiles().first(), Some(&updated_profile));
    let missing_profile = SessionProfile {
        id: ProfileId::new(),
        ..updated_profile
    };
    assert!(!state.update_profile(missing_profile));
    assert!(state.remove_profile(pid));
    assert!(!state.remove_profile(pid));

    let legacy_profile_json = serde_json::json!({
        "id": ProfileId::new(),
        "name": "Legacy",
        "command": "bash"
    })
    .to_string();
    let legacy_profile: SessionProfile = serde_json::from_str(&legacy_profile_json)?;
    assert_eq!(legacy_profile.icon, "⚡");

    // Verify legacy agent migration & live runtime settings update
    let mut mig_state = CockpitState::new();
    let ws_obj = Workspace::new("m", "/tmp/m")?;
    let ws_m = ws_obj.id();
    mig_state.add_workspace(ws_obj)?;
    let ctx_m = mig_state.create_navigation_context("ctx", ws_m)?;
    let sid_m = SessionId::new();
    mig_state.register_session_in_context(sid_m, ws_m, ctx_m, "agy-old", "agy")?;
    mig_state.add_profile(SessionProfile {
        id: ProfileId::new(),
        name: "Gem".to_owned(),
        icon: "✨".to_owned(),
        kind: cockpit_core::SessionKind::Tmux,
        acp: None,
        command: "gemini".to_owned(),
        args: vec![],
        default_dir: None,
        env: HashMap::new(),
        mouse_mode: true,
        supports_image_paste: false,
        image_paste_mode: cockpit_core::ImagePasteMode::Auto,
        agent: cockpit_core::AgentBehavior::default(),
        notify_on: cockpit_core::default_notify_on(),
        allowed_spawn_profiles: Vec::new(),
        auto_approve_tools: Vec::new(),
        permission_role_ids: Vec::new(),
    });
    assert!(mig_state.migrate_legacy_agent_configs());
    assert!(!mig_state.migrate_legacy_agent_configs());
    assert_eq!(
        mig_state.sessions().first().map(|s| &s.agent),
        Some(&cockpit_core::AgentBehavior::agy())
    );
    assert_eq!(
        mig_state.profiles().first().map(|p| &p.agent),
        Some(&cockpit_core::AgentBehavior::gemini())
    );
    mig_state.update_session_runtime_settings(
        sid_m,
        cockpit_core::SessionRuntimeSettings {
            supports_image_paste: false,
            image_paste_mode: cockpit_core::ImagePasteMode::Disabled,
            resume_argv: vec!["custom".to_owned()],
            detect_fd_globs: vec!["*/x.lock".to_owned()],
            needs_input_title_cues: vec!["ASK".to_owned()],
            working_title_cues: vec!["RUN".to_owned()],
            ready_title_cues: vec!["DONE".to_owned()],
            bell_action: None,
            detect_pane_activity: false,
            detect_idle_silence: false,
            exit_policy: cockpit_core::ExitCodePolicy::default(),
            notify_on: vec![
                cockpit_core::AttentionState::NeedsInput,
                cockpit_core::AttentionState::Working,
            ],
        },
    )?;

    let mut exit_overrides = std::collections::HashMap::new();
    exit_overrides.insert(130, cockpit_core::ExitCodeAction::Close);
    let policy = cockpit_core::ExitCodePolicy {
        on_zero: cockpit_core::ExitCodeAction::Close,
        on_nonzero: cockpit_core::ExitCodeAction::Suspend,
        overrides: exit_overrides,
    };
    assert_eq!(
        policy.resolve(Some(0), None),
        cockpit_core::ExitCodeAction::Close
    );
    assert_eq!(
        policy.resolve(Some(1), None),
        cockpit_core::ExitCodeAction::Suspend
    );
    assert_eq!(
        policy.resolve(None, Some(9)),
        cockpit_core::ExitCodeAction::Suspend
    );
    assert_eq!(
        policy.resolve(Some(130), None),
        cockpit_core::ExitCodeAction::Close
    );
    assert_eq!(
        policy.resolve(None, None),
        cockpit_core::ExitCodeAction::Suspend
    );
    let parsed_policy: cockpit_core::ExitCodePolicy = serde_json::from_str("{}")?;
    assert_eq!(parsed_policy, cockpit_core::ExitCodePolicy::default());

    let legacy_disabled: cockpit_core::AgentBehavior =
        serde_json::from_str(r#"{"detect_bell":false}"#)?;
    assert_eq!(legacy_disabled.bell_action, None);
    let legacy_default: cockpit_core::AgentBehavior = serde_json::from_str(r#"{}"#)?;
    assert_eq!(
        legacy_default.bell_action,
        Some(cockpit_core::AttentionState::NeedsInput)
    );
    let explicit_null: cockpit_core::AgentBehavior =
        serde_json::from_str(r#"{"bell_action":null}"#)?;
    assert_eq!(explicit_null.bell_action, None);
    let explicit_idle: cockpit_core::AgentBehavior =
        serde_json::from_str(r#"{"bell_action":"idle"}"#)?;
    assert_eq!(
        explicit_idle.bell_action,
        Some(cockpit_core::AttentionState::Idle)
    );
    mig_state.set_session_notify_on(
        sid_m,
        vec![
            cockpit_core::AttentionState::Idle,
            cockpit_core::AttentionState::Idle,
        ],
    )?;
    assert_eq!(
        mig_state.sessions().first().map(|s| s.notify_on.as_slice()),
        Some(&[cockpit_core::AttentionState::Idle][..])
    );

    assert_eq!(
        mig_state.sessions().first().map(|s| s.supports_image_paste),
        Some(false)
    );
    assert_eq!(
        mig_state
            .sessions()
            .first()
            .map(|s| s.agent.resume_argv.as_slice()),
        Some(&["custom".to_owned()][..])
    );

    // Verify suspend/resume/gc_empty_context_if_unused invariants
    let suspended = mig_state.suspend_session(sid_m, 12345)?;
    assert_eq!(suspended.suspended_at, 12345);
    assert!(mig_state.sessions().is_empty());
    assert_eq!(mig_state.suspended_sessions().len(), 1);
    assert!(matches!(
        mig_state.delete_navigation_context(ctx_m),
        Err(DomainError::NavigationContextInUse { .. })
    ));
    let taken = mig_state
        .take_suspended_session(sid_m)
        .ok_or("missing suspended")?;
    mig_state.restore_suspended_session(taken);
    assert_eq!(mig_state.suspended_sessions().len(), 1);
    assert!(mig_state.remove_suspended_session(sid_m).is_some());
    assert!(mig_state.gc_empty_context_if_unused(ctx_m));
    assert!(!mig_state.gc_empty_context_if_unused(ctx_m));
    assert!(matches!(
        mig_state.set_session_notify_on(SessionId::new(), vec![]),
        Err(DomainError::SessionNotFound { .. })
    ));
    assert!(matches!(
        mig_state.suspend_session(SessionId::new(), 0),
        Err(DomainError::SessionNotFound { .. })
    ));

    // Verify active_session fallback when suspending one of two live sessions + remove_workspace
    let s_a = SessionId::new();
    let s_b = SessionId::new();
    mig_state.register_session(s_a, ws_m, "a", "bash")?;
    mig_state.register_session(s_b, ws_m, "b", "bash")?;
    let susp_b = mig_state.suspend_session(s_b, 999)?;
    assert_eq!(mig_state.registry().active_session(), Some(s_a));

    // Verify suspend_missing_sessions preserves live tmux sessions and auto-suspends missing ones
    let s_c = SessionId::new();
    mig_state.register_session(s_c, ws_m, "c", "bash")?;
    let moved = mig_state.suspend_missing_sessions(
        &[s_c.tmux_name()],
        &std::collections::HashSet::new(),
        1001,
    );
    assert_eq!(moved, 1);
    assert_eq!(mig_state.sessions().len(), 1);
    assert_eq!(mig_state.sessions().first().map(|s| s.id), Some(s_c));
    assert!(mig_state
        .suspended_sessions()
        .iter()
        .any(|s| s.session.id == s_a && s.suspended_at == 1001));
    assert_eq!(mig_state.registry().active_session(), Some(s_c));
    assert!(matches!(
        mig_state.register_session(s_b, ws_m, "dup-susp", "bash"),
        Err(DomainError::DuplicateSessionId { .. })
    ));
    assert!(!mig_state.gc_empty_context_if_unused(susp_b.session.navigation_context_id));
    let susp_json = serde_json::to_string(&mig_state)?;
    let _parsed_susp: CockpitState = serde_json::from_str(&susp_json)?;
    mig_state.remove_workspace(ws_m)?;
    assert!(mig_state.suspended_sessions().is_empty());

    // Verify TryFrom<RawCockpitState> suspended_sessions invariant checks
    let mut bad_base = CockpitState::new();
    let bw1 = Workspace::new("bw1", "/tmp/bw1")?;
    let bw2 = Workspace::new("bw2", "/tmp/bw2")?;
    let bw1_id = bw1.id();
    let bw2_id = bw2.id();
    bad_base.add_workspace(bw1)?;
    bad_base.add_workspace(bw2)?;
    let c1 = bad_base
        .navigation_contexts()
        .iter()
        .find(|c| c.workspace_id() == bw1_id)
        .ok_or("c1")?
        .id();
    let c2 = bad_base
        .navigation_contexts()
        .iter()
        .find(|c| c.workspace_id() == bw2_id)
        .ok_or("c2")?
        .id();
    let bad_val = serde_json::to_value(&bad_base)?;
    let dup_id = SessionId::new();
    let make_susp = |id: SessionId, ws: WorkspaceId, ctx: NavigationContextId| {
        serde_json::json!({
            "id": id,
            "workspace_id": ws,
            "navigation_context_id": ctx,
            "name": "s",
            "command": "bash",
            "suspended_at": 1
        })
    };
    for payload in [
        serde_json::json!([make_susp(dup_id, bw1_id, c1), make_susp(dup_id, bw1_id, c1)]),
        serde_json::json!([make_susp(SessionId::new(), WorkspaceId::new(), c1)]),
        serde_json::json!([make_susp(
            SessionId::new(),
            bw1_id,
            NavigationContextId::new()
        )]),
        serde_json::json!([make_susp(SessionId::new(), bw1_id, c2)]),
    ] {
        let mut candidate = bad_val.clone();
        if let Some(obj) = candidate.as_object_mut() {
            obj.insert("suspended_sessions".to_owned(), payload);
        }
        assert!(serde_json::from_value::<CockpitState>(candidate).is_err());
    }
    assert!(legacy_profile.mouse_mode);
    assert!(legacy_profile.args.is_empty());
    assert!(legacy_profile.default_dir.is_none());

    let mut fresh = CockpitState::new();
    assert!(fresh.seed_default_profiles_if_needed());
    assert_eq!(fresh.profiles().len(), 5);
    let agy_compaction = fresh
        .profiles()
        .iter()
        .find(|p| p.command == "agy")
        .and_then(|p| p.env.get("AGY_CLI_AUTO_COMPACT_OVERRIDE"));
    assert_eq!(agy_compaction, Some(&"100k".to_owned()));
    assert!(!fresh.seed_default_profiles_if_needed());
    let seeded_ids: Vec<ProfileId> = fresh.profiles().iter().map(|p| p.id).collect();
    for id in seeded_ids {
        assert!(fresh.remove_profile(id));
    }
    assert!(fresh.profiles().is_empty());
    assert!(!fresh.seed_default_profiles_if_needed());
    assert!(fresh.profiles().is_empty());

    let mut preloaded = CockpitState::new();
    preloaded.add_profile(legacy_profile);
    assert!(preloaded.seed_default_profiles_if_needed());
    assert_eq!(preloaded.profiles().len(), 1);

    state.register_session(s1, ws_id, "temp", "bash")?;
    assert_eq!(
        state.remove_workspace(bad_ws),
        Err(DomainError::WorkspaceNotFound { workspace: bad_ws })
    );
    state.remove_workspace(ws_id)?;
    assert!(state.workspaces().is_empty());
    assert!(state.sessions().is_empty());

    let ws_dup = Workspace::new("dup", "/tmp/dup")?;
    let dup_ws_json = serde_json::json!({
        "version": STATE_SCHEMA_VERSION,
        "workspaces": [&ws_dup, &ws_dup],
        "sessions": [],
        "registry": { "contexts": {}, "active_session": null }
    })
    .to_string();
    assert!(serde_json::from_str::<CockpitState>(&dup_ws_json).is_err());

    let orphan_sess_json = serde_json::json!({
        "version": STATE_SCHEMA_VERSION,
        "workspaces": [],
        "sessions": [{
            "id": s1,
            "workspace_id": ws_id,
            "name": "orphan",
            "command": "bash",
            "tmux_target": s1.tmux_name(),
            "attention": "idle"
        }],
        "registry": { "contexts": {}, "active_session": null }
    })
    .to_string();
    assert!(serde_json::from_str::<CockpitState>(&orphan_sess_json).is_err());

    Ok(())
}

#[test]
fn unified_navigation_contexts_and_workspace_defaults() -> Result<(), Box<dyn std::error::Error>> {
    let ws = Workspace::new("cockpit", "/tmp/cockpit")?;
    let ws_id = ws.id();
    let unknown_ws = WorkspaceId::new();

    assert_eq!(
        NavigationContext::named("   ", ws_id),
        Err(DomainError::EmptyNavigationContextName)
    );
    let mut named_ctx = NavigationContext::named("  API Refactor  ", ws_id)?;
    assert_eq!(named_ctx.name(), "API Refactor");
    assert_eq!(
        named_ctx.rename("  "),
        Err(DomainError::EmptyNavigationContextName)
    );
    named_ctx.rename("Core Refactor")?;
    assert_eq!(named_ctx.name(), "Core Refactor");

    let mut state = CockpitState::new();
    state.add_workspace(ws)?;

    assert_eq!(state.navigation_contexts().len(), 1);
    let default_ctx = state
        .navigation_contexts()
        .first()
        .ok_or("missing default context")?;
    let default_ctx_id = default_ctx.id();
    assert_eq!(default_ctx.name(), "Default");
    assert_eq!(
        state.delete_navigation_context(default_ctx_id),
        Err(DomainError::CannotDeleteLastNavigationContext { workspace: ws_id })
    );

    assert_eq!(
        state.create_navigation_context("Orphan", unknown_ws),
        Err(DomainError::WorkspaceNotFound {
            workspace: unknown_ws
        })
    );
    assert_eq!(
        state.create_navigation_context("   ", ws_id),
        Err(DomainError::EmptyNavigationContextName)
    );
    let ctx_id = state.create_navigation_context("Auth Audit", ws_id)?;
    assert_eq!(state.navigation_contexts().len(), 2);
    state.rename_navigation_context(ctx_id, "Security Audit")?;
    assert_eq!(
        state
            .navigation_context(ctx_id)
            .map(NavigationContext::name),
        Some("Security Audit")
    );
    assert_eq!(
        state.rename_navigation_context(ctx_id, "  "),
        Err(DomainError::EmptyNavigationContextName)
    );
    let missing_ctx = NavigationContextId::new();
    assert_eq!(
        state.navigation_context_mut(missing_ctx),
        Err(DomainError::NavigationContextNotFound {
            context: missing_ctx
        })
    );

    let s1 = SessionId::new();
    let s2 = SessionId::new();
    let unknown_sess = SessionId::new();
    state.register_session_in_context(s1, ws_id, ctx_id, "agent-1", "bash")?;
    state.register_session_in_context(s2, ws_id, ctx_id, "agent-2", "bash")?;
    assert_eq!(state.session_context_id(s1), Some(ctx_id));
    assert_eq!(state.session_context_id(s2), Some(ctx_id));

    assert_eq!(
        state.link_session_to_context(unknown_sess, ctx_id),
        Err(DomainError::SessionNotFound {
            session: unknown_sess
        })
    );
    assert_eq!(
        state.link_session_to_context(s1, missing_ctx),
        Err(DomainError::NavigationContextNotFound {
            context: missing_ctx
        })
    );

    let shared_tab = Tab {
        id: TabId::new(),
        title: "lib.rs".to_owned(),
        payload: TabKind::File {
            path: "src/lib.rs".to_owned(),
        },
    };
    state
        .navigation_context_mut(ctx_id)?
        .open_tab(shared_tab.clone())?;
    state
        .navigation_context_mut(ctx_id)?
        .set_expanded_dirs(vec!["src".to_owned()]);
    assert_eq!(state.session_context(s2).map(|c| c.tabs().len()), Some(1));

    let cloned_id = state.clone_navigation_context(ctx_id, "Security Clone", ws_id)?;
    let cloned_ctx = state
        .navigation_context(cloned_id)
        .ok_or("cloned context missing")?;
    assert_eq!(cloned_ctx.tabs().len(), 1);
    let cloned_tab = cloned_ctx.tabs().first().ok_or("missing cloned tab")?;
    assert_ne!(cloned_tab.id, shared_tab.id);
    assert_eq!(cloned_ctx.active_tab(), Some(cloned_tab.id));
    assert_eq!(cloned_ctx.expanded_dirs(), &["src".to_owned()]);

    assert_eq!(
        state.delete_navigation_context(ctx_id),
        Err(DomainError::NavigationContextInUse {
            context: ctx_id,
            sessions: 2
        })
    );

    state.remove_session(s1)?;
    state.remove_session(s2)?;
    assert_eq!(state.session_context_id(s1), None);
    assert!(state.navigation_context(ctx_id).is_some());
    state.delete_navigation_context(ctx_id)?;
    state.delete_navigation_context(cloned_id)?;
    assert_eq!(state.navigation_contexts().len(), 1);

    let personal_bc = BrowsingContext::new(BrowsingContextId::new("personal")?, "Personal", None)?;
    let work_bc = BrowsingContext::new(BrowsingContextId::new("work")?, "Work", None)?;
    state.add_browsing_context(personal_bc)?;
    state.add_browsing_context(work_bc)?;
    state.set_workspace_default_browsing_context(ws_id, Some(BrowsingContextId::new("work")?))?;
    assert_eq!(
        state.find_workspace(ws_id).and_then(|w| w
            .default_browsing_context_id()
            .map(BrowsingContextId::as_str)),
        Some("work")
    );
    state.remove_browsing_context(&BrowsingContextId::new("work")?)?;
    assert_eq!(
        state
            .find_workspace(ws_id)
            .and_then(Workspace::default_browsing_context_id),
        None
    );
    assert_eq!(
        state.remove_browsing_context(&BrowsingContextId::new("personal")?),
        Err(DomainError::CannotDeleteLastBrowsingContext)
    );

    let serialized = serde_json::to_string(&state)?;
    let restored: CockpitState = serde_json::from_str(&serialized)?;
    assert_eq!(restored, state);

    let mut multi_ws = Workspace::new("multi", "/tmp/root-a")?;
    assert_eq!(multi_ws.roots(), vec!["/tmp/root-a"]);
    assert!(multi_ws.add_root("relative/bad").is_err());
    multi_ws.add_root("/tmp/root-b/")?;
    multi_ws.add_root("/tmp/root-b")?;
    let multi_id = multi_ws.id();
    state.add_workspace(multi_ws)?;
    assert!(state.find_workspace_mut(multi_id).is_some());

    let ws2_ctx = state.create_navigation_context("WS2 Ctx", multi_id)?;
    let s3 = SessionId::new();
    state.register_session_in_context(s3, ws_id, default_ctx_id, "agent-3", "bash")?;
    assert_eq!(
        state.link_session_to_context(s3, ws2_ctx),
        Err(DomainError::CrossWorkspaceContextLink {
            session: s3,
            context: ws2_ctx
        })
    );
    state.remove_workspace(multi_id)?;
    assert!(state.navigation_context(ws2_ctx).is_none());
    state.remove_workspace(ws_id)?;
    assert!(state.navigation_contexts().is_empty());

    let v1_json = serde_json::json!({
        "version": 1,
        "workspaces": [],
        "sessions": [],
        "registry": { "active_session": null }
    })
    .to_string();
    assert!(serde_json::from_str::<CockpitState>(&v1_json).is_err());

    let orphan_ctx_json = serde_json::json!({
        "version": 2,
        "workspaces": [],
        "sessions": [],
        "registry": { "active_session": null },
        "navigation_contexts": [NavigationContext::named("Orphan", WorkspaceId::new())?]
    })
    .to_string();
    assert!(serde_json::from_str::<CockpitState>(&orphan_ctx_json).is_err());

    let w_a = Workspace::new("a", "/tmp/a")?;
    let w_a_id = w_a.id();
    let w_b = Workspace::new("b", "/tmp/b")?;
    let w_b_id = w_b.id();
    let nav_a = NavigationContext::named("NavA", w_a_id)?;
    let nav_a_id = nav_a.id();

    let no_ctx_json = serde_json::json!({
        "version": 2,
        "workspaces": [w_a],
        "sessions": [],
        "registry": { "active_session": null },
        "navigation_contexts": []
    })
    .to_string();
    let seeded: CockpitState = serde_json::from_str(&no_ctx_json)?;
    assert_eq!(seeded.navigation_contexts().len(), 1);

    let dup_ctx_json = serde_json::json!({
        "version": 2,
        "workspaces": [w_a],
        "sessions": [],
        "registry": { "active_session": null },
        "navigation_contexts": [nav_a, nav_a]
    })
    .to_string();
    assert!(serde_json::from_str::<CockpitState>(&dup_ctx_json).is_err());

    let mut bad_bc_ws = Workspace::new("badbc", "/tmp/badbc")?;
    bad_bc_ws.set_default_browsing_context_id(Some(BrowsingContextId::new("missing-bc")?));
    let bad_bc_json = serde_json::json!({
        "version": 2,
        "workspaces": [bad_bc_ws],
        "sessions": [],
        "registry": { "active_session": null }
    })
    .to_string();
    assert!(serde_json::from_str::<CockpitState>(&bad_bc_json).is_err());

    let sess_x = SessionId::new();
    let bad_sess_json = serde_json::json!({
        "version": 2,
        "workspaces": [w_a, w_b],
        "sessions": [{
            "id": sess_x,
            "workspace_id": w_b_id,
            "navigation_context_id": nav_a_id,
            "name": "s",
            "command": "bash",
            "tmux_target": sess_x.tmux_name(),
            "attention": "idle"
        }],
        "registry": { "active_session": sess_x },
        "navigation_contexts": [nav_a]
    })
    .to_string();
    assert!(serde_json::from_str::<CockpitState>(&bad_sess_json).is_err());

    let dangling_active_json = serde_json::json!({
        "version": 2,
        "workspaces": [],
        "sessions": [],
        "registry": { "active_session": SessionId::new() }
    })
    .to_string();
    assert!(serde_json::from_str::<CockpitState>(&dangling_active_json).is_err());

    let mut s_err = CockpitState::new();
    assert!(s_err.add_workspace(bad_bc_ws).is_err());
    s_err.add_workspace(w_a)?;
    s_err.add_workspace(w_b)?;
    let missing_ctx_id = NavigationContextId::new();
    let ctx_b_id = s_err.create_navigation_context("CtxB", w_b_id)?;
    assert!(s_err
        .clone_navigation_context(missing_ctx_id, "C", w_a_id)
        .is_err());
    assert!(s_err
        .clone_navigation_context(ctx_b_id, "C", w_a_id)
        .is_err());
    assert!(s_err
        .clone_navigation_context(ctx_b_id, "C", WorkspaceId::new())
        .is_err());
    assert!(s_err
        .set_workspace_default_browsing_context(WorkspaceId::new(), None)
        .is_err());
    assert!(s_err
        .set_workspace_default_browsing_context(w_a_id, Some(BrowsingContextId::new("nope")?))
        .is_err());
    assert!(s_err
        .register_session_in_context(SessionId::new(), WorkspaceId::new(), ctx_b_id, "s", "bash")
        .is_err());
    assert!(s_err
        .register_session_in_context(SessionId::new(), w_a_id, ctx_b_id, "   ", "bash")
        .is_err());
    assert!(s_err
        .register_session_in_context(SessionId::new(), w_a_id, missing_ctx_id, "s", "bash")
        .is_err());
    assert!(s_err
        .register_session_in_context(SessionId::new(), w_a_id, ctx_b_id, "s", "bash")
        .is_err());
    assert!(s_err.switch_session(SessionId::new()).is_err());

    Ok(())
}

#[test]
fn plugin_types_validation_and_sanitization_work() -> Result<(), Box<dyn std::error::Error>> {
    let ts = PluginId::new("tailscale")?;
    assert_eq!(ts.as_str(), "tailscale");
    assert_eq!(String::from(ts.clone()), "tailscale");
    assert_eq!(ts.systemd_unit_name(), "cockpit-plugin-tailscale.service");

    let max_len = "a".repeat(32);
    assert_eq!(PluginId::new(&max_len)?.as_str(), max_len);
    assert_eq!(PluginId::new("my-plugin-1")?.as_str(), "my-plugin-1");

    for bad in [
        "",
        "-leading",
        "UpperCase",
        "bad.dot",
        "bad/slash",
        "..",
        "foo@bar",
        "has space",
        &"a".repeat(33),
    ] {
        assert_eq!(
            PluginId::new(bad),
            Err(DomainError::InvalidPluginId(bad.to_owned())),
            "expected InvalidPluginId for {bad:?}"
        );
    }

    let json = serde_json::to_string(&ts)?;
    assert_eq!(json, "\"tailscale\"");
    assert_eq!(serde_json::from_str::<PluginId>(&json)?, ts);
    assert!(serde_json::from_str::<PluginId>("\"../evil\"").is_err());

    assert_eq!(PluginSlot::default(), PluginSlot::Ingress);
    assert_eq!(PluginState::default(), PluginState::Stopped);
    for slot in [PluginSlot::Ingress, PluginSlot::Tool] {
        let s = serde_json::to_string(&slot)?;
        assert_eq!(serde_json::from_str::<PluginSlot>(&s)?, slot);
    }
    for st in [
        PluginState::Stopped,
        PluginState::Starting,
        PluginState::NeedsAction,
        PluginState::Active,
        PluginState::Error,
    ] {
        let s = serde_json::to_string(&st)?;
        assert_eq!(serde_json::from_str::<PluginState>(&s)?, st);
    }

    let raw_xss = PluginStatusFile {
        state: PluginState::NeedsAction,
        summary: Some("x".repeat(200)),
        url: Some("javascript:alert(1)".to_owned()),
        url_label: Some("   ".to_owned()),
    };
    let clean_xss = raw_xss.sanitized();
    assert_eq!(clean_xss.state, PluginState::NeedsAction);
    assert_eq!(clean_xss.summary.as_deref().map(str::len), Some(160));
    assert_eq!(clean_xss.url, None);
    assert_eq!(clean_xss.url_label, None);

    let raw_ok = PluginStatusFile {
        state: PluginState::Active,
        summary: Some("   ".to_owned()),
        url: Some("https://example.ts.net/app".to_owned()),
        url_label: Some("Open ".to_owned() + &"b".repeat(50)),
    };
    let clean_ok = raw_ok.sanitized();
    assert_eq!(clean_ok.summary, None);
    assert_eq!(clean_ok.url.as_deref(), Some("https://example.ts.net/app"));
    assert_eq!(clean_ok.url_label.as_deref().map(str::len), Some(32));

    let raw_http = PluginStatusFile {
        state: PluginState::Active,
        summary: Some("Local".to_owned()),
        url: Some("http://100.64.0.1:8080".to_owned()),
        url_label: Some("Open".to_owned()),
    };
    assert_eq!(
        raw_http.sanitized().url.as_deref(),
        Some("http://100.64.0.1:8080")
    );
    for bad_url in [
        format!("https://example.ts.net/{}", "a".repeat(520)),
        "https://example.ts.net/bad space".to_owned(),
        "https://".to_owned(),
    ] {
        let bad_sf = PluginStatusFile {
            state: PluginState::Active,
            summary: None,
            url: Some(bad_url),
            url_label: None,
        };
        assert_eq!(bad_sf.sanitized().url, None);
    }

    let snap = PluginSnapshot {
        id: ts,
        label: "Tailscale".to_owned(),
        slot: PluginSlot::Ingress,
        state: PluginState::Active,
        summary: Some("Connected".to_owned()),
        url: Some("https://box.ts.net".to_owned()),
        url_label: Some("Open".to_owned()),
        can_manage: true,
    };
    let snap_json = serde_json::to_string(&snap)?;
    assert_eq!(serde_json::from_str::<PluginSnapshot>(&snap_json)?, snap);

    Ok(())
}

#[test]
fn browsing_context_validation_and_state_crud_work() -> Result<(), Box<dyn std::error::Error>> {
    use cockpit_core::{BrowsingContext, BrowsingContextId, WebTabUrl};

    let id1 = BrowsingContextId::new("a")?;
    assert_eq!(id1.as_str(), "a");
    let id32 = BrowsingContextId::new("0".repeat(32))?;
    assert_eq!(id32.as_str().len(), 32);
    let work = BrowsingContextId::new("work-google-1")?;
    assert_eq!(String::from(work.clone()), "work-google-1");
    let rt_id: BrowsingContextId = serde_json::from_str(&serde_json::to_string(&work)?)?;
    assert_eq!(rt_id, work);

    for bad in [
        "",
        "-leading",
        "Upper",
        "bad/slash",
        "..",
        "a.b",
        "a_b",
        "a@b",
        &"a".repeat(33),
    ] {
        assert!(matches!(
            BrowsingContextId::new(bad),
            Err(DomainError::InvalidBrowsingContextId(_))
        ));
        assert!(serde_json::from_str::<BrowsingContextId>(&format!("\"{bad}\"")).is_err());
    }

    let u1 = WebTabUrl::new("  https://docs.google.com/presentation/d/123?usp=sharing#slide=1  ")?;
    assert_eq!(
        u1.as_str(),
        "https://docs.google.com/presentation/d/123?usp=sharing#slide=1"
    );
    let u2 = WebTabUrl::new("http://localhost:3000/app")?;
    assert_eq!(String::from(u2.clone()), "http://localhost:3000/app");
    assert!(WebTabUrl::new("https://example.com?email=a@b.com").is_ok());
    assert!(WebTabUrl::new("https://example.com#a@b").is_ok());
    let max_url = format!("https://a.co/{}", "x".repeat(2048 - 13));
    assert_eq!(WebTabUrl::new(max_url)?.as_str().len(), 2048);
    let rt_url: WebTabUrl = serde_json::from_str(&serde_json::to_string(&u1)?)?;
    assert_eq!(rt_url, u1);

    for bad_url in [
        "",
        "   ",
        "file:///etc/passwd",
        "chrome://settings",
        "devtools://devtools/bundled/inspector.html",
        "javascript:alert(1)",
        "data:text/html,hi",
        "https://",
        "http://",
        "https:///path",
        "https://?q=1",
        "https://#frag",
        "https://\\evil",
        "https://user:pass@example.com",
        "https://example.com/bad space",
        "https://example.com/\nnewline",
        "https://example.com/\0nul",
        &format!("https://a.co/{}", "x".repeat(2040)),
    ] {
        assert!(matches!(
            WebTabUrl::new(bad_url),
            Err(DomainError::InvalidWebTabUrl(_))
        ));
    }

    assert!(
        serde_json::from_str::<BrowsingContext>(r#"{"id":"work","name":"   ","color":null}"#)
            .is_err()
    );
    let sanitized_bc: BrowsingContext =
        serde_json::from_str(r#"{"id":"work","name":"Work","color":"red;background:url(x)"}"#)?;
    assert_eq!(sanitized_bc.color, None);

    assert!(matches!(
        BrowsingContext::new(work.clone(), "   ", None),
        Err(DomainError::EmptyBrowsingContextName)
    ));
    let long_name = "W".repeat(80);
    let ctx_ok = BrowsingContext::new(work.clone(), long_name, Some(" #3fb950 ".to_owned()))?;
    assert_eq!(ctx_ok.name.len(), 64);
    assert_eq!(ctx_ok.color.as_deref(), Some("#3fb950"));
    for bad_color in ["red", "#12345", "#1234567", "#zzzzzz", "1234567"] {
        let c = BrowsingContext::new(work.clone(), "Work", Some(bad_color.to_owned()))?;
        assert_eq!(c.color, None);
    }

    let mut state = CockpitState::new();
    assert!(state.seed_default_browsing_contexts_if_needed());
    assert!(!state.seed_default_browsing_contexts_if_needed());
    assert_eq!(state.browsing_contexts().len(), 1);
    let personal_id = BrowsingContextId::new("personal")?;
    assert_eq!(
        state
            .browsing_context(&personal_id)
            .map(|c| c.name.as_str()),
        Some("Personal")
    );

    state.add_browsing_context(BrowsingContext::new(
        work.clone(),
        "Work",
        Some("#a371f7".to_owned()),
    )?)?;
    assert!(matches!(
        state.add_browsing_context(BrowsingContext::new(work.clone(), "Dup", None)?),
        Err(DomainError::DuplicateBrowsingContextId { .. })
    ));

    let updated = state.update_browsing_context(&work, "Work Prod", Some("#388bfd".to_owned()))?;
    assert_eq!(updated.name, "Work Prod");
    assert_eq!(updated.color.as_deref(), Some("#388bfd"));
    let missing_id = BrowsingContextId::new("missing")?;
    assert!(matches!(
        state.update_browsing_context(&missing_id, "X", None),
        Err(DomainError::BrowsingContextNotFound { .. })
    ));

    let state_json = serde_json::to_string(&state)?;
    let restored: CockpitState = serde_json::from_str(&state_json)?;
    assert_eq!(restored.browsing_contexts().len(), 2);

    let mut raw_val: serde_json::Value = serde_json::from_str(&state_json)?;
    if let Some(arr) = raw_val
        .get_mut("browsing_contexts")
        .and_then(serde_json::Value::as_array_mut)
    {
        if let Some(first) = arr.first().cloned() {
            arr.push(first);
        }
    }
    assert!(serde_json::from_value::<CockpitState>(raw_val).is_err());

    state.remove_browsing_context(&work)?;
    assert!(state.browsing_context(&work).is_none());
    assert!(matches!(
        state.remove_browsing_context(&work),
        Err(DomainError::BrowsingContextNotFound { .. })
    ));

    Ok(())
}

#[test]
fn session_launch_metadata_runtime_tracking_and_attention_transitions(
) -> Result<(), Box<dyn std::error::Error>> {
    use cockpit_core::{AttentionState, SessionMetadata};

    let legacy_json = r#"{
        "id": "11111111-1111-1111-1111-111111111111",
        "workspace_id": "22222222-2222-2222-2222-222222222222",
        "navigation_context_id": "33333333-3333-3333-3333-333333333333",
        "name": "legacy",
        "command": "agy",
        "tmux_target": "cockpit-1111",
        "attention": "idle"
    }"#;
    let legacy: SessionMetadata = serde_json::from_str(legacy_json)?;
    assert!(legacy.argv.is_empty());
    assert_eq!(legacy.working_dir, None);
    assert_eq!(legacy.resume_id, None);
    assert!(legacy.env.is_empty());

    let aliased_json = r#"{
        "id": "11111111-1111-1111-1111-111111111111",
        "workspace_id": "22222222-2222-2222-2222-222222222222",
        "navigation_context_id": "33333333-3333-3333-3333-333333333333",
        "name": "legacy",
        "command": "agy",
        "tmux_target": "cockpit-1111",
        "attention": "idle",
        "agent_session_id": "uuid-legacy"
    }"#;
    let aliased: SessionMetadata = serde_json::from_str(aliased_json)?;
    assert_eq!(aliased.resume_id.as_deref(), Some("uuid-legacy"));

    let mut state = CockpitState::new();
    let ws = Workspace::new("ws", "/tmp/ws")?;
    let ws_id = ws.id();
    state.add_workspace(ws)?;
    let sid = SessionId::new();
    state.register_session(sid, ws_id, "s1", "agy")?;

    let mut env = std::collections::HashMap::new();
    env.insert("FOO".to_owned(), "bar".to_owned());
    state.set_session_launch_metadata(
        sid,
        vec!["agy".to_owned(), "--model".to_owned(), "pro".to_owned()],
        Some(" /tmp/ws/sub ".to_owned()),
        env,
        Some("  ".to_owned()),
    )?;
    let meta = state.sessions().first().ok_or("missing session")?;
    assert_eq!(meta.working_dir.as_deref(), Some("/tmp/ws/sub"));
    assert_eq!(meta.argv, vec!["agy", "--model", "pro"]);
    assert_eq!(meta.resume_id, None);
    assert_eq!(meta.env.get("FOO").map(String::as_str), Some("bar"));

    assert!(!state.update_session_runtime_tracking(sid, Some("/tmp/ws/sub".to_owned()), None)?);
    assert!(state.update_session_runtime_tracking(
        sid,
        Some("/tmp/ws/other".to_owned()),
        Some("conv-123".to_owned())
    )?);
    assert!(!state.update_session_runtime_tracking(
        sid,
        Some("/tmp/ws/other".to_owned()),
        Some("conv-123".to_owned())
    )?);
    assert!(!state.update_session_runtime_tracking(sid, Some("   ".to_owned()), None)?);
    assert_eq!(
        state
            .sessions()
            .first()
            .and_then(|s| s.working_dir.as_deref()),
        Some("/tmp/ws/other")
    );
    assert_eq!(
        state
            .sessions()
            .first()
            .and_then(|s| s.resume_id.as_deref()),
        Some("conv-123")
    );

    assert!(state.archive_sessions_for_reboot("boot-1"));
    assert_eq!(state.boot_id(), Some("boot-1"));
    assert_eq!(state.sessions().len(), 1);
    assert!(state.recoverable_sessions().is_empty());
    assert!(!state.archive_sessions_for_reboot("boot-1"));

    assert!(state.archive_sessions_for_reboot("boot-2"));
    assert_eq!(state.boot_id(), Some("boot-2"));
    assert!(state.sessions().is_empty());
    assert_eq!(state.registry().active_session(), None);
    assert_eq!(state.recoverable_sessions().len(), 1);

    let s2 = SessionId::new();
    state.register_session(s2, ws_id, "s2", "bash")?;
    assert!(state.archive_sessions_for_reboot("boot-3"));
    assert_eq!(state.recoverable_sessions().len(), 2);

    let taken = state.take_recoverable_session(sid).ok_or("missing rec")?;
    assert_eq!(taken.id, sid);
    assert_eq!(taken.resume_id.as_deref(), Some("conv-123"));
    assert_eq!(state.discard_recoverable_sessions(Some(&[s2])), 1);
    assert!(state.recoverable_sessions().is_empty());

    let s3 = SessionId::new();
    state.register_session(s3, ws_id, "s3", "agy")?;
    assert_eq!(state.set_session_attention(s3, AttentionState::Idle)?, None);
    assert_eq!(
        state.set_session_attention(s3, AttentionState::Working)?,
        Some(AttentionState::Idle)
    );
    assert_eq!(
        state.set_session_attention(s3, AttentionState::NeedsInput)?,
        Some(AttentionState::Working)
    );

    let missing = SessionId::new();
    assert!(matches!(
        state.set_session_launch_metadata(
            missing,
            vec![],
            None,
            std::collections::HashMap::new(),
            None
        ),
        Err(DomainError::SessionNotFound { .. })
    ));
    assert!(matches!(
        state.update_session_runtime_tracking(missing, None, None),
        Err(DomainError::SessionNotFound { .. })
    ));
    assert!(matches!(
        state.set_session_attention(missing, AttentionState::Idle),
        Err(DomainError::SessionNotFound { .. })
    ));

    Ok(())
}

#[test]
fn workspace_add_and_remove_root_enforces_invariants() -> Result<(), Box<dyn std::error::Error>> {
    let mut ws = Workspace::new("multi", "/tmp/ws-a")?;
    ws.add_root("/tmp/ws-b")?;
    ws.add_root("/tmp/ws-c")?;
    ws.add_root("/tmp/ws-a")?;
    assert_eq!(
        ws.extra_roots(),
        &["/tmp/ws-b".to_owned(), "/tmp/ws-c".to_owned()]
    );

    ws.remove_root("/tmp/ws-b")?;
    assert!(!ws.extra_roots().contains(&"/tmp/ws-b".to_owned()));
    assert_eq!(ws.extra_roots(), &["/tmp/ws-c".to_owned()]);

    ws.remove_root("/tmp/ws-a")?;
    assert_eq!(ws.root_path(), "/tmp/ws-c");
    assert!(ws.extra_roots().is_empty());

    assert!(matches!(
        ws.remove_root("/tmp/ws-c"),
        Err(DomainError::InvalidWorkspacePath(_))
    ));
    assert!(matches!(
        ws.remove_root("/tmp/nonexistent"),
        Err(DomainError::InvalidWorkspacePath(_))
    ));
    Ok(())
}

#[test]
fn cockpit_state_mutant_killers() -> Result<(), Box<dyn std::error::Error>> {
    let mut state = CockpitState::default();
    let ws1 = Workspace::new("ws1", "/tmp/mk-ws1")?;
    let ws1_id = ws1.id();
    let ws2 = Workspace::new("ws2", "/tmp/mk-ws2")?;
    let ws2_id = ws2.id();
    state.add_workspace(ws1)?;
    state.add_workspace(ws2)?;
    assert_eq!(
        state
            .navigation_contexts()
            .iter()
            .filter(|c| c.workspace_id() == ws2_id)
            .count(),
        1
    );

    let ctx1 = state
        .navigation_contexts()
        .iter()
        .find(|c| c.workspace_id() == ws1_id)
        .ok_or("missing ws1 ctx")?
        .id();
    let ctx2 = state
        .navigation_contexts()
        .iter()
        .find(|c| c.workspace_id() == ws2_id)
        .ok_or("missing ws2 ctx")?
        .id();

    let t1 = TabId::new();
    let t2 = TabId::new();
    {
        let c = state.navigation_context_mut(ctx1)?;
        c.open_tab(Tab {
            id: t1,
            title: "first.rs".to_owned(),
            payload: TabKind::File {
                path: "first.rs".to_owned(),
            },
        })?;
        c.open_tab(Tab {
            id: t2,
            title: "second.rs".to_owned(),
            payload: TabKind::File {
                path: "second.rs".to_owned(),
            },
        })?;
        c.focus_tab(t1)?;
    }

    let cloned_id = state.clone_navigation_context(ctx1, "cloned-ctx", ws1_id)?;
    let cloned = state.navigation_context(cloned_id).ok_or("cloned")?;
    let active_cloned = cloned.active_tab().ok_or("active cloned")?;
    let active_tab = cloned
        .tabs()
        .iter()
        .find(|t| t.id == active_cloned)
        .ok_or("cloned tab")?;
    assert_eq!(active_tab.title, "first.rs");

    let s1 = SessionId::new();
    let s2 = SessionId::new();
    state.register_session_in_context(s1, ws1_id, ctx1, "s1", "bash")?;
    state.register_session_in_context(s2, ws1_id, ctx1, "s2", "bash")?;
    state.link_session_to_context(s2, cloned_id)?;
    assert_eq!(state.session_context_id(s2), Some(cloned_id));
    assert_eq!(state.session_context_id(s1), Some(ctx1));

    state.registry_mut().set_active_session(Some(s1));
    assert_eq!(state.registry().active_session(), Some(s1));

    let s_ws2 = SessionId::new();
    state.register_session_in_context(s_ws2, ws2_id, ctx2, "s_ws2", "bash")?;
    assert!(state.archive_sessions_for_reboot("boot-1"));
    assert!(state.archive_sessions_for_reboot("boot-2"));

    let s1_new = SessionId::new();
    let s2_new = SessionId::new();
    let s2_other = SessionId::new();
    state.register_session_in_context(s1_new, ws1_id, ctx1, "s1_new", "bash")?;
    state.register_session_in_context(s2_new, ws2_id, ctx2, "s2_new", "bash")?;
    state.register_session_in_context(s2_other, ws2_id, ctx2, "s2_other", "bash")?;
    state.registry_mut().set_active_session(Some(s2_other));
    state.remove_workspace(ws1_id)?;
    assert_eq!(state.registry().active_session(), Some(s2_other));
    assert!(!state.recoverable_sessions().is_empty());
    assert!(state
        .recoverable_sessions()
        .iter()
        .all(|r| r.workspace_id == ws2_id));

    let ws3 = Workspace::new("ws3", "/tmp/mk-ws3")?;
    let ws3_id = ws3.id();
    state.add_workspace(ws3)?;
    let ctx3 = state
        .navigation_contexts()
        .iter()
        .find(|c| c.workspace_id() == ws3_id)
        .ok_or("missing ws3 ctx")?
        .id();
    let s3 = SessionId::new();
    state.register_session_in_context(s3, ws3_id, ctx3, "s3", "bash")?;
    assert_eq!(state.registry().active_session(), Some(s3));
    state.remove_workspace(ws3_id)?;
    assert_eq!(state.registry().active_session(), Some(s2_new));
    Ok(())
}

#[test]
fn set_session_env_updates_live_suspended_and_rejects_missing(
) -> Result<(), Box<dyn std::error::Error>> {
    let mut state = CockpitState::default();
    let ws = Workspace::new("env-ws", "/tmp/env-ws")?;
    let ws_id = ws.id();
    state.add_workspace(ws)?;
    let ctx_id = state
        .navigation_contexts()
        .iter()
        .find(|c| c.workspace_id() == ws_id)
        .ok_or("missing env-ws ctx")?
        .id();
    let sid = SessionId::new();
    state.register_session_in_context(sid, ws_id, ctx_id, "env-session", "bash")?;

    let missing = SessionId::new();
    assert_eq!(
        state.set_session_env(missing, HashMap::new()),
        Err(DomainError::SessionNotFound { session: missing })
    );

    let mut live_env = HashMap::new();
    live_env.insert("FOO".to_string(), "bar".to_string());
    state.set_session_env(sid, live_env.clone())?;
    let live_meta = state
        .sessions()
        .iter()
        .find(|s| s.id == sid)
        .ok_or("missing live session")?;
    assert_eq!(live_meta.env, live_env);

    state.suspend_session(sid, 1234)?;
    let mut suspended_env = HashMap::new();
    suspended_env.insert("BAZ".to_string(), "qux".to_string());
    state.set_session_env(sid, suspended_env.clone())?;
    let suspended_meta = state
        .suspended_sessions()
        .iter()
        .find(|s| s.session.id == sid)
        .ok_or("missing suspended session")?;
    assert_eq!(suspended_meta.session.env, suspended_env);

    Ok(())
}

#[test]
fn acp_next_attention_covers_all_signals() {
    use cockpit_core::{acp_next_attention, AcpLifecycleSignal, AttentionState};

    assert_eq!(
        acp_next_attention(AttentionState::Idle, AcpLifecycleSignal::PromptStarted),
        AttentionState::Working
    );
    assert_eq!(
        acp_next_attention(AttentionState::Errored, AcpLifecycleSignal::PromptStarted),
        AttentionState::Working
    );
    assert_eq!(
        acp_next_attention(AttentionState::Working, AcpLifecycleSignal::TurnCompleted),
        AttentionState::Idle
    );
    assert_eq!(
        acp_next_attention(AttentionState::Errored, AcpLifecycleSignal::TurnCompleted),
        AttentionState::Errored
    );
    assert_eq!(
        acp_next_attention(AttentionState::Working, AcpLifecycleSignal::TurnCancelled),
        AttentionState::Idle
    );
    assert_eq!(
        acp_next_attention(
            AttentionState::Working,
            AcpLifecycleSignal::PermissionRequested
        ),
        AttentionState::NeedsInput
    );
    assert_eq!(
        acp_next_attention(
            AttentionState::NeedsInput,
            AcpLifecycleSignal::PermissionResolved {
                still_pending: true
            }
        ),
        AttentionState::NeedsInput
    );
    assert_eq!(
        acp_next_attention(
            AttentionState::NeedsInput,
            AcpLifecycleSignal::PermissionResolved {
                still_pending: false
            }
        ),
        AttentionState::Working
    );
    assert_eq!(
        acp_next_attention(
            AttentionState::Working,
            AcpLifecycleSignal::ProcessExited { clean: true }
        ),
        AttentionState::Idle
    );
    assert_eq!(
        acp_next_attention(
            AttentionState::Working,
            AcpLifecycleSignal::ProcessExited { clean: false }
        ),
        AttentionState::Errored
    );
    assert_eq!(
        acp_next_attention(AttentionState::Working, AcpLifecycleSignal::ProtocolError),
        AttentionState::Errored
    );
}

#[test]
fn suspend_missing_sessions_always_suspends_acp_and_preserves_live_tmux(
) -> Result<(), Box<dyn std::error::Error>> {
    use cockpit_core::{AcpProfileConfig, SessionKind};

    let mut state = CockpitState::default();
    let ws = Workspace::new("acp-ws", "/tmp/acp-ws")?;
    let ws_id = ws.id();
    state.add_workspace(ws)?;
    let ctx_id = state
        .navigation_contexts()
        .iter()
        .find(|c| c.workspace_id() == ws_id)
        .ok_or("missing acp-ws ctx")?
        .id();

    let tmux_sid = SessionId::new();
    state.register_session_in_context(tmux_sid, ws_id, ctx_id, "tmux-live", "bash")?;

    let acp_sid = SessionId::new();
    state.register_acp_session_in_context(
        acp_sid,
        ws_id,
        ctx_id,
        "acp-live",
        AcpProfileConfig {
            command: "agy".to_owned(),
            args: vec!["acp".to_owned()],
            default_model: Some("model-a".to_owned()),
            default_mode: None,
            default_thought_level: None,
        },
    )?;

    let live_tmux = vec![tmux_sid.tmux_name()];
    let mut live_acp = std::collections::HashSet::new();
    live_acp.insert(acp_sid);
    let kept = state.suspend_missing_sessions(&live_tmux, &live_acp, 9998);
    assert_eq!(kept, 0);
    assert_eq!(state.sessions().len(), 2);

    let moved = state.suspend_missing_sessions(&live_tmux, &std::collections::HashSet::new(), 9999);
    assert_eq!(moved, 1);
    assert_eq!(state.sessions().len(), 1);
    assert_eq!(state.sessions().first().map(|s| s.id), Some(tmux_sid));
    let susp = state
        .suspended_sessions()
        .first()
        .ok_or("missing suspended acp")?;
    assert_eq!(susp.session.id, acp_sid);
    assert_eq!(susp.session.kind, SessionKind::Acp);
    assert_eq!(
        susp.session
            .acp
            .as_ref()
            .map(|a| (a.command.as_str(), a.args.as_slice())),
        Some(("agy", &["acp".to_owned()][..]))
    );
    Ok(())
}

#[test]
fn legacy_v2_json_defaults_session_kind_to_tmux() -> Result<(), Box<dyn std::error::Error>> {
    use cockpit_core::{SessionKind, SessionMetadata, SessionProfile};

    let ws_id = WorkspaceId::new();
    let ctx_id = NavigationContextId::new();
    let sid = SessionId::new();
    let legacy_meta = serde_json::json!({
        "id": sid,
        "workspace_id": ws_id,
        "navigation_context_id": ctx_id,
        "name": "legacy",
        "command": "bash",
        "tmux_target": sid.tmux_name(),
        "attention": "idle"
    });
    let decoded: SessionMetadata = serde_json::from_value(legacy_meta)?;
    assert_eq!(decoded.kind, SessionKind::Tmux);
    assert_eq!(decoded.acp, None);

    let legacy_meta_no_tmux = serde_json::json!({
        "id": sid,
        "workspace_id": ws_id,
        "navigation_context_id": ctx_id,
        "name": "legacy-no-tmux",
        "command": "agy",
        "attention": "idle"
    });
    let decoded_no_tmux: SessionMetadata = serde_json::from_value(legacy_meta_no_tmux)?;
    assert_eq!(decoded_no_tmux.tmux_target, "");
    assert_eq!(decoded_no_tmux.kind, SessionKind::Tmux);

    let legacy_profile = serde_json::json!({
        "id": ProfileId::new(),
        "name": "Legacy Shell",
        "command": ""
    });
    let decoded_prof: SessionProfile = serde_json::from_value(legacy_profile)?;
    assert_eq!(decoded_prof.kind, SessionKind::Tmux);
    assert_eq!(decoded_prof.acp, None);
    Ok(())
}

#[test]
fn default_acp_profiles_are_seeded_and_idempotent() {
    use cockpit_core::SessionKind;

    let mut state = CockpitState::default();
    assert!(state.seed_default_profiles_if_needed());
    let acp_count = state
        .profiles()
        .iter()
        .filter(|p| p.kind == SessionKind::Acp)
        .count();
    assert_eq!(acp_count, 2);
    assert!(!state.ensure_default_acp_profiles());

    let mut legacy = CockpitState::default();
    legacy.add_profile(cockpit_core::SessionProfile {
        id: ProfileId::new(),
        name: "Bash".to_owned(),
        icon: "🐚".to_owned(),
        kind: SessionKind::Tmux,
        acp: None,
        command: String::new(),
        args: Vec::new(),
        default_dir: None,
        env: HashMap::new(),
        mouse_mode: true,
        supports_image_paste: false,
        image_paste_mode: cockpit_core::ImagePasteMode::Disabled,
        agent: cockpit_core::AgentBehavior::default(),
        notify_on: cockpit_core::default_notify_on(),
        allowed_spawn_profiles: Vec::new(),
        auto_approve_tools: Vec::new(),
        permission_role_ids: Vec::new(),
    });
    assert!(legacy.ensure_default_acp_profiles());
    let commands: Vec<(&str, &[String])> = legacy
        .profiles()
        .iter()
        .filter_map(|p| {
            p.acp
                .as_ref()
                .map(|a| (a.command.as_str(), a.args.as_slice()))
        })
        .collect();
    assert_eq!(
        commands,
        vec![
            ("agy", &["acp".to_owned()][..]),
            ("gemini", &["--acp".to_owned()][..]),
        ]
    );
    assert!(!legacy.ensure_default_acp_profiles());
}

#[test]
fn migrate_legacy_agent_configs_skips_acp_entries() -> Result<(), Box<dyn std::error::Error>> {
    use cockpit_core::{
        AcpProfileConfig, AgentBehavior, ImagePasteMode, RecoverableSession, SessionKind,
        SessionMetadata, SuspendedSession,
    };

    let ws_id = WorkspaceId::new();
    let ctx_id = NavigationContextId::new();
    let active_id = SessionId::new();
    let rec_id = SessionId::new();
    let susp_id = SessionId::new();
    let acp_profile_id = ProfileId::new();

    let acp_profile = SessionProfile {
        id: acp_profile_id,
        name: "ACP Agy".to_owned(),
        icon: "✦".to_owned(),
        kind: SessionKind::Acp,
        acp: Some(AcpProfileConfig::agy()),
        command: "agy".to_owned(),
        args: Vec::new(),
        default_dir: None,
        env: HashMap::new(),
        mouse_mode: false,
        supports_image_paste: false,
        image_paste_mode: ImagePasteMode::Disabled,
        agent: AgentBehavior::default(),
        notify_on: cockpit_core::default_notify_on(),
        allowed_spawn_profiles: Vec::new(),
        auto_approve_tools: Vec::new(),
        permission_role_ids: Vec::new(),
    };

    let active_acp: SessionMetadata = serde_json::from_value(serde_json::json!({
        "id": active_id,
        "workspace_id": ws_id,
        "navigation_context_id": ctx_id,
        "name": "acp-active",
        "kind": "acp",
        "acp": {
            "provider": "gemini",
            "args": []
        },
        "command": "gemini",
        "tmux_target": "",
        "attention": "idle"
    }))?;

    let mut rec_acp = RecoverableSession::from(&active_acp);
    rec_acp.id = rec_id;

    let mut susp_inner = RecoverableSession::from(&active_acp);
    susp_inner.id = susp_id;
    susp_inner.command = "agy".to_owned();

    let mut state_val = serde_json::to_value(CockpitState::default())?;
    let obj = state_val
        .as_object_mut()
        .ok_or("expected state json object")?;
    obj.insert(
        "workspaces".to_owned(),
        serde_json::json!([{ "id": ws_id, "name": "ws", "root_path": "/tmp/ws" }]),
    );
    obj.insert(
        "navigation_contexts".to_owned(),
        serde_json::json!([{ "id": ctx_id, "workspace_id": ws_id, "tabs": [] }]),
    );
    obj.insert("sessions".to_owned(), serde_json::json!([active_acp]));
    obj.insert(
        "recoverable_sessions".to_owned(),
        serde_json::json!([rec_acp]),
    );
    obj.insert(
        "suspended_sessions".to_owned(),
        serde_json::json!([SuspendedSession {
            session: susp_inner,
            suspended_at: 100
        }]),
    );
    obj.insert("profiles".to_owned(), serde_json::json!([acp_profile]));
    let mut state: CockpitState = serde_json::from_value(state_val)?;

    assert!(!state.migrate_legacy_agent_configs());

    let prof = state
        .profiles()
        .iter()
        .find(|p| p.id == acp_profile_id)
        .ok_or("missing profile")?;
    assert!(prof.agent.is_empty());
    assert!(!prof.supports_image_paste);
    assert_eq!(prof.image_paste_mode, ImagePasteMode::Disabled);

    let active = state
        .sessions()
        .iter()
        .find(|s| s.id == active_id)
        .ok_or("missing active")?;
    assert!(active.agent.is_empty());
    assert!(!active.supports_image_paste);

    let rec = state
        .recoverable_sessions()
        .iter()
        .find(|r| r.id == rec_id)
        .ok_or("missing rec")?;
    assert!(rec.agent.is_empty());
    assert!(!rec.supports_image_paste);

    let susp = state
        .suspended_sessions()
        .iter()
        .find(|s| s.session.id == susp_id)
        .ok_or("missing susp")?;
    assert!(susp.session.agent.is_empty());
    assert!(!susp.session.supports_image_paste);

    let moved = state.suspend_acp_sessions_on_startup(&std::collections::HashSet::new(), 200);
    assert_eq!(moved, 1);
    assert!(state.sessions().is_empty());
    Ok(())
}

#[test]
fn acp_profile_config_deserializes_legacy_provider_and_custom_command(
) -> Result<(), Box<dyn std::error::Error>> {
    use cockpit_core::AcpProfileConfig;

    let legacy_agy: AcpProfileConfig =
        serde_json::from_value(serde_json::json!({ "provider": "agy" }))?;
    assert_eq!(legacy_agy.command, "agy");
    assert_eq!(legacy_agy.args, vec!["acp".to_owned()]);

    let legacy_gemini: AcpProfileConfig =
        serde_json::from_value(serde_json::json!({ "provider": "gemini" }))?;
    assert_eq!(legacy_gemini.command, "gemini");
    assert_eq!(legacy_gemini.args, vec!["--acp".to_owned()]);

    let custom: AcpProfileConfig = serde_json::from_value(serde_json::json!({
        "command": "/opt/custom-acp",
        "args": ["--stdio", "--fast"]
    }))?;
    assert_eq!(custom.command, "/opt/custom-acp");
    assert_eq!(custom.args, vec!["--stdio".to_owned(), "--fast".to_owned()]);

    let empty_obj: AcpProfileConfig = serde_json::from_value(serde_json::json!({}))?;
    assert_eq!(empty_obj, AcpProfileConfig::agy());

    let explicit_empty: AcpProfileConfig =
        serde_json::from_value(serde_json::json!({ "command": "   " }))?;
    assert_eq!(explicit_empty.command, "");

    let empty_cmd_with_legacy: AcpProfileConfig = serde_json::from_value(serde_json::json!({
        "command": "",
        "provider": "gemini"
    }))?;
    assert_eq!(empty_cmd_with_legacy.command, "gemini");
    assert_eq!(empty_cmd_with_legacy.args, vec!["--acp".to_owned()]);
    Ok(())
}

#[test]
fn spawn_allowlist_and_lineage_fields_serde_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    use cockpit_core::{RecoverableSession, SessionMetadata, SpawnState};

    let legacy_profile: SessionProfile = serde_json::from_value(serde_json::json!({
        "id": ProfileId::new(),
        "name": "Legacy",
        "command": "bash"
    }))?;
    assert!(legacy_profile.allowed_spawn_profiles.is_empty());

    let ws_id = WorkspaceId::new();
    let ctx_id = NavigationContextId::new();
    let sid = SessionId::new();
    let parent_id = SessionId::new();
    let worker_profile_id = ProfileId::new();

    let legacy_session: SessionMetadata = serde_json::from_value(serde_json::json!({
        "id": sid,
        "workspace_id": ws_id,
        "navigation_context_id": ctx_id,
        "name": "legacy-sess",
        "command": "bash",
        "attention": "idle"
    }))?;
    assert!(legacy_session.allowed_spawn_profiles.is_empty());
    assert_eq!(legacy_session.parent_session_id, None);
    assert_eq!(legacy_session.spawn_depth, 0);
    assert_eq!(legacy_session.spawn_state, None);
    assert_eq!(legacy_session.cap_handle, None);
    assert_eq!(legacy_session.spawn_ttl_secs, None);

    let child = SessionMetadata {
        allowed_spawn_profiles: vec![worker_profile_id],
        parent_session_id: Some(parent_id),
        spawn_depth: 1,
        spawn_state: Some(SpawnState::Starting),
        cap_handle: Some("deadbeef".to_owned()),
        spawn_ttl_secs: Some(1800),
        ..legacy_session
    };
    let round_tripped: SessionMetadata = serde_json::from_str(&serde_json::to_string(&child)?)?;
    assert_eq!(round_tripped, child);

    let rec = RecoverableSession::from(&child);
    assert_eq!(rec.allowed_spawn_profiles, vec![worker_profile_id]);
    assert_eq!(rec.parent_session_id, Some(parent_id));
    assert_eq!(rec.spawn_depth, 1);
    assert_eq!(rec.spawn_state, Some(SpawnState::Starting));
    assert_eq!(rec.cap_handle.as_deref(), Some("deadbeef"));
    assert_eq!(rec.spawn_ttl_secs, Some(1800));
    Ok(())
}
