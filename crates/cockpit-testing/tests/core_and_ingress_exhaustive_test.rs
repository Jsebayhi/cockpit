//! Exhaustive coverage & mutant-killing test suite for `cockpit-core` and `cockpit-ingress`.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use cockpit_core::{
    ClientId, CockpitState, DomainError, NavigationContext, NavigationContextId, ProfileId,
    SessionId, SessionProfile, SessionRegistry, Tab, TabId, TabKind, Workspace, WorkspaceId,
    STATE_SCHEMA_VERSION,
};
use cockpit_ingress::{IngressError, IngressMode, MacAddress, PrivateLanIp, UnprivilegedPort};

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
    // Focusing a missing tab on a NON-empty NavigationContext must still fail.
    assert_eq!(
        nav.focus_tab(missing),
        Err(DomainError::TabNotFound { tab: missing })
    );
    // Valid NavigationContext with 2 distinct tabs must roundtrip cleanly.
    let valid_nav_json = serde_json::to_string(&nav)?;
    assert_eq!(
        serde_json::from_str::<NavigationContext>(&valid_nav_json)?,
        nav
    );

    // Closing a non-active tab must preserve active_tab.
    nav.close_tab(t1)?;
    assert_eq!(nav.active_tab(), Some(t2));
    // Focusing a missing tab on a NON-empty NavigationContext must still fail.
    assert_eq!(
        nav.focus_tab(missing),
        Err(DomainError::TabNotFound { tab: missing })
    );
    // Valid NavigationContext with 2 distinct tabs must roundtrip cleanly.
    let valid_nav_json = serde_json::to_string(&nav)?;
    assert_eq!(
        serde_json::from_str::<NavigationContext>(&valid_nav_json)?,
        nav
    );

    // Closing the last tab clears active_tab to None.
    nav.close_tab(t2)?;
    assert_eq!(nav.active_tab(), None);

    // Duplicate tab IDs in JSON must be rejected by TryFrom<RawNavigationContext>.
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
    let mut reg = SessionRegistry::new();
    let ws = WorkspaceId::new();
    let s1 = SessionId::new();
    let s2 = SessionId::new();
    let missing = SessionId::new();

    assert_eq!(reg.active_context(), None);
    assert_eq!(
        reg.switch_session(missing),
        Err(DomainError::SessionNotFound { session: missing })
    );
    assert_eq!(
        reg.unbind_session(missing),
        Err(DomainError::SessionNotFound { session: missing })
    );

    reg.bind_session(s1, ws)?;
    assert!(reg.context(s1).is_some());
    assert_eq!(
        reg.bind_session(s1, ws),
        Err(DomainError::DuplicateSessionId { session: s1 })
    );
    reg.bind_session(s2, ws)?;
    assert!(reg.active_context().is_some());

    // Unbinding active session falls back to remaining session s1.
    reg.unbind_session(s2)?;
    assert_eq!(reg.active_session(), Some(s1));
    reg.unbind_session(s1)?;
    assert_eq!(reg.active_session(), None);

    // Dangling active_session in JSON must fail deserialization.
    let bad_reg = serde_json::json!({ "contexts": {}, "active_session": s1 }).to_string();
    let parsed_reg: Result<SessionRegistry, _> = serde_json::from_str(&bad_reg);
    assert!(parsed_reg.is_err());

    // CockpitState lifecycle & validation.
    let mut state = CockpitState::default();

    let workspace = Workspace::new("demo", "/tmp/demo")?;
    let ws_id = workspace.id();
    state.add_workspace(workspace.clone())?;
    assert_eq!(state.workspaces().len(), 1);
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

    state.register_session(s1, ws_id, "main", "bash")?;
    state.register_session(s2, ws_id, "second", "agy")?;
    assert_eq!(state.sessions().len(), 2);
    assert_eq!(
        state.register_session(s1, ws_id, "dup", "bash"),
        Err(DomainError::DuplicateSessionId { session: s1 })
    );

    // Mutate NavigationContext via registry_mut and verify roundtrip deserialization.
    let tab_id = TabId::new();
    state.registry_mut().context_mut(s1)?.open_tab(Tab {
        id: tab_id,
        title: "lib.rs".to_owned(),
        payload: TabKind::File {
            path: "src/lib.rs".to_owned(),
        },
    })?;
    let ctx_s1 = state
        .registry()
        .context(s1)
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

    // Rename & remove session.
    assert_eq!(
        state.rename_session(s1, "  "),
        Err(DomainError::EmptySessionName)
    );
    assert_eq!(
        state.rename_session(missing, "x"),
        Err(DomainError::SessionNotFound { session: missing })
    );
    state.rename_session(s1, "  renamed  ")?;
    let meta = state
        .sessions()
        .first()
        .ok_or("expected registered session")?;
    assert_eq!(meta.name, "renamed");

    assert_eq!(
        state.remove_session(missing),
        Err(DomainError::SessionNotFound { session: missing })
    );
    state.remove_session(s1)?;
    assert!(state.sessions().is_empty());

    // Profiles add/remove.
    let profile = SessionProfile {
        id: ProfileId::new(),
        name: "Agy".to_owned(),
        command: "agy".to_owned(),
        env: HashMap::new(),
    };
    let pid = profile.id;
    state.add_profile(profile);
    assert_eq!(state.profiles().len(), 1);
    assert!(state.remove_profile(pid));
    assert!(!state.remove_profile(pid));

    // Reject duplicate workspace IDs and unknown session workspaces on Deserialize.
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
fn ingress_exhaustive_ip_mac_port_and_serde_roundtrips() -> Result<(), Box<dyn std::error::Error>> {
    let p = UnprivilegedPort::new(1024)?;
    assert_eq!(p.get(), 1024);

    // IPv4-mapped IPv6 private accepted; mapped public & mapped unspecified rejected; global IPv6 rejected.
    let mapped_priv = PrivateLanIp::from_str("::ffff:192.168.1.42")?;
    assert!(matches!(mapped_priv.get(), IpAddr::V6(_)));
    assert!(PrivateLanIp::from_str("::ffff:8.8.8.8").is_err());
    assert!(PrivateLanIp::from_str("2001:db8::1").is_err());
    assert_eq!(
        PrivateLanIp::new(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        Err(IngressError::NonPrivateLanIp(IpAddr::V4(
            Ipv4Addr::LOCALHOST
        )))
    );
    assert_eq!(
        PrivateLanIp::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
        Err(IngressError::WildcardBindForbidden(IpAddr::V6(
            Ipv6Addr::UNSPECIFIED
        )))
    );

    // MAC address accessors, Display, and extra-octet / wrong-len rejections.
    let mac = MacAddress::from_str("aa:bb:cc:dd:ee:01")?;
    assert_eq!(mac.octets(), [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x01]);
    assert_eq!(mac.to_string(), "aa:bb:cc:dd:ee:01");
    assert!(MacAddress::from_str("aa:bb:cc:dd:ee:01:02").is_err());
    assert!(MacAddress::from_str("a:bb:cc:dd:ee:01").is_err());

    // Serde roundtrips for both IngressMode variants.
    let loopback = IngressMode::loopback(7000, 7001)?;
    let loopback_json = serde_json::to_string(&loopback)?;
    assert_eq!(
        serde_json::from_str::<IngressMode>(&loopback_json)?,
        loopback
    );

    let lan = IngressMode::home_lan_tls("10.0.0.5", 7443, 7444, "aa:bb:cc:dd:ee:01")?;
    let lan_json = serde_json::to_string(&lan)?;
    assert_eq!(serde_json::from_str::<IngressMode>(&lan_json)?, lan);

    Ok(())
}
