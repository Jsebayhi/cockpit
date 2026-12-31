//! Behavioral and boundary verification tests for ViewportLease, NavigationContext,
//! SessionRegistry, IngressMode security invariants, and MockSessionRuntime.

use std::path::PathBuf;

use cockpit_core::{
    BrowsingContextId, ClientId, CockpitState, DomainError, NavigationContext, SessionId, Tab,
    TabId, TabKind, ViewportGeometry, ViewportLease, WebTabUrl, Workspace, WorkspaceId,
};
use cockpit_ingress::{IngressError, IngressMode};
use cockpit_session::{SessionLaunchConfig, SessionRuntime};
use cockpit_testing::MockSessionRuntime;

#[test]
fn viewport_geometry_rejects_zero_dimensions_on_new_and_deserialize(
) -> Result<(), Box<dyn std::error::Error>> {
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
    let parsed: Result<ViewportGeometry, _> = serde_json::from_str(bad_json);
    assert!(parsed.is_err());

    let bad_lease_json = r#"{"holder":null,"geometry":{"cols":80,"rows":0}}"#;
    let parsed_lease: Result<ViewportLease, _> = serde_json::from_str(bad_lease_json);
    assert!(parsed_lease.is_err());
    Ok(())
}

#[test]
fn viewport_lease_enforces_single_writer_and_coordinates_with_runtime(
) -> Result<(), Box<dyn std::error::Error>> {
    let desktop = ClientId::new();
    let mobile = ClientId::new();

    let desktop_geom = ViewportGeometry::new(160, 48)?;
    let mobile_geom = ViewportGeometry::new(42, 28)?;

    let mut runtime = MockSessionRuntime::new();
    let session_id = SessionId::new();
    runtime.launch_session(SessionLaunchConfig {
        session_id,
        workspace_dir: PathBuf::from("/tmp"),
        command: vec!["agy".to_owned()],
        geometry: desktop_geom,
        env: std::collections::HashMap::new(),
        mouse_mode: true,
        cap_socket: None,
    })?;
    let mut lease = ViewportLease::new(desktop_geom);

    // Resize denied when nobody holds the lease.
    assert_eq!(
        lease.authorize_resize(desktop, desktop_geom),
        Err(DomainError::ViewportLeaseDenied { client: desktop })
    );

    lease.claim(desktop);
    assert_eq!(lease.holder(), Some(desktop));

    // Passive mobile resize is denied and never reaches runtime.
    assert_eq!(
        lease.authorize_resize(mobile, mobile_geom),
        Err(DomainError::ViewportLeaseDenied { client: mobile })
    );
    // Releasing by a non-holder does not evict desktop.
    lease.release(mobile);
    assert_eq!(lease.holder(), Some(desktop));

    // Explicit lease takeover allows resize and forwards to runtime.
    lease.claim(mobile);
    let granted = lease.authorize_resize(mobile, mobile_geom)?;
    runtime.resize_session(session_id, granted)?;

    let record = runtime
        .get(session_id)
        .ok_or("session missing from mock runtime")?;
    assert_eq!(record.geometry, mobile_geom);
    assert_eq!(record.resize_history, vec![desktop_geom, mobile_geom]);

    lease.release(mobile);
    assert_eq!(lease.holder(), None);
    runtime.terminate_session(session_id)?;
    assert!(runtime.is_empty());
    Ok(())
}

#[test]
fn navigation_context_enforces_unique_tabs_and_valid_active_tab(
) -> Result<(), Box<dyn std::error::Error>> {
    let ws = WorkspaceId::new();
    let mut nav = NavigationContext::new(ws);

    let slide_tab_id = TabId::new();
    nav.open_tab(Tab {
        id: slide_tab_id,
        title: "Q4 Architecture Slides".to_owned(),
        payload: TabKind::Web {
            url: WebTabUrl::new("https://docs.google.com/presentation/d/example")?,
            browsing_context_id: BrowsingContextId::new("work-google")?,
        },
    })?;

    // Duplicate TabId must be rejected.
    let dup = nav.open_tab(Tab {
        id: slide_tab_id,
        title: "Duplicate".to_owned(),
        payload: TabKind::File {
            path: "README.md".to_owned(),
        },
    });
    assert_eq!(dup, Err(DomainError::DuplicateTabId { tab: slide_tab_id }));

    let canvas_tab_id = TabId::new();
    nav.open_tab(Tab {
        id: canvas_tab_id,
        title: "System Sketch".to_owned(),
        payload: TabKind::Canvas {
            sketch_path: ".cockpit/sketches/arch.excalidraw".to_owned(),
        },
    })?;

    assert_eq!(nav.active_tab(), Some(canvas_tab_id));
    nav.focus_tab(slide_tab_id)?;
    assert_eq!(nav.active_tab(), Some(slide_tab_id));
    nav.close_tab(slide_tab_id)?;
    assert_eq!(nav.active_tab(), Some(canvas_tab_id));

    // Deserializing a dangling active_tab must fail.
    let dangling = format!(
        r#"{{"id":"{}","workspace_id":"{}","tabs":[],"active_tab":"{}"}}"#,
        nav.id().0,
        ws.0,
        TabId::new().0
    );
    let parsed: Result<NavigationContext, _> = serde_json::from_str(&dangling);
    assert!(parsed.is_err());
    Ok(())
}

#[test]
fn session_registry_preserves_navigation_context_across_session_switches(
) -> Result<(), Box<dyn std::error::Error>> {
    let mut state = CockpitState::new();
    let ws_a = Workspace::new("ws-a", "/tmp/ws-a")?;
    let ws_a_id = ws_a.id();
    let ws_b = Workspace::new("ws-b", "/tmp/ws-b")?;
    let ws_b_id = ws_b.id();
    state.add_workspace(ws_a)?;
    state.add_workspace(ws_b)?;

    let session_a = SessionId::new();
    let session_b = SessionId::new();

    let ctx_a_id = state.register_session(session_a, ws_a_id, "sess-a", "bash")?;
    let tab_a = TabId::new();
    state.navigation_context_mut(ctx_a_id)?.open_tab(Tab {
        id: tab_a,
        title: "main.rs".to_owned(),
        payload: TabKind::File {
            path: "src/main.rs".to_owned(),
        },
    })?;

    let ctx_b_id = state.register_session(session_b, ws_b_id, "sess-b", "bash")?;
    assert_ne!(ctx_a_id, ctx_b_id);
    assert_eq!(state.registry().active_session(), Some(session_b));

    let restored = state.switch_session(session_a)?;
    assert_eq!(restored.id(), ctx_a_id);
    assert_eq!(restored.active_tab(), Some(tab_a));
    assert_eq!(restored.tabs().len(), 1);
    Ok(())
}

#[test]
fn ingress_enforces_private_ip_mac_ports_and_deserialize_invariants(
) -> Result<(), Box<dyn std::error::Error>> {
    // Valid LoopbackOnly.
    assert!(IngressMode::loopback(8766, 8767).is_ok());

    // Port collisions rejected in both modes.
    assert_eq!(
        IngressMode::loopback(8766, 8766),
        Err(IngressError::PreviewOriginCollision(8766))
    );
    assert_eq!(
        IngressMode::home_lan_tls("192.168.1.50", 7443, 7443, "aa:bb:cc:dd:ee:ff"),
        Err(IngressError::PreviewOriginCollision(7443))
    );

    // Privileged / zero ports rejected.
    assert_eq!(
        IngressMode::loopback(0, 8767),
        Err(IngressError::PrivilegedPort(0))
    );
    assert_eq!(
        IngressMode::loopback(80, 8767),
        Err(IngressError::PrivilegedPort(80))
    );
    assert_eq!(
        IngressMode::loopback(1023, 8767),
        Err(IngressError::PrivilegedPort(1023))
    );

    // Unspecified, padded, invalid, loopback, and public IPs rejected for HomeLanTls.
    for bad_ip in [
        "0.0.0.0",
        "::",
        "::0",
        "0:0:0:0:0:0:0:0",
        "::ffff:0.0.0.0",
        " 0.0.0.0",
        "127.0.0.1",
        "8.8.8.8",
        "not-an-ip",
    ] {
        assert!(
            IngressMode::home_lan_tls(bad_ip, 7443, 7444, "aa:bb:cc:dd:ee:ff").is_err(),
            "expected HomeLanTls to reject bind_ip={bad_ip}"
        );
    }

    // Invalid, empty, zero, and broadcast MACs rejected.
    for bad_mac in [
        "",
        "00:00:00:00:00:00",
        "ff:ff:ff:ff:ff:ff",
        "aa:bb:cc",
        "zz:bb:cc:dd:ee:ff",
    ] {
        assert!(
            IngressMode::home_lan_tls("192.168.1.50", 7443, 7444, bad_mac).is_err(),
            "expected HomeLanTls to reject mac={bad_mac}"
        );
    }

    // Valid RFC 1918 IPv4 and IPv6 ULA accepted.
    assert!(IngressMode::home_lan_tls("192.168.1.50", 7443, 7444, "aa:bb:cc:dd:ee:ff").is_ok());
    assert!(
        IngressMode::home_lan_tls("fd12:3456:789a::1", 7443, 7444, "aa:bb:cc:dd:ee:ff").is_ok()
    );

    // Deserialization must enforce all invariants too.
    let bad_serde = r#"{"mode":"home_lan_tls","bind_ip":"8.8.8.8","control_port":7443,"preview_port":7443,"pinned_gateway_mac":""}"#;
    let parsed: Result<IngressMode, _> = serde_json::from_str(bad_serde);
    assert!(parsed.is_err());
    Ok(())
}
