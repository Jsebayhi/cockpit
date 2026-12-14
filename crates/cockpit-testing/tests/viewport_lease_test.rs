//! Behavioral verification tests for ViewportLease, NavigationContext,
//! IngressMode security invariants, and MockSessionRuntime.

use cockpit_core::{
    BrowsingContextId, ClientId, DomainError, NavigationContext, Tab, TabId, TabKind,
    ViewportGeometry, ViewportLease, WorkspaceId,
};
use cockpit_ingress::{IngressError, IngressMode};
use cockpit_session::SessionRuntime;
use cockpit_testing::MockSessionRuntime;

#[test]
fn viewport_lease_blocks_passive_mobile_resize() -> Result<(), Box<dyn std::error::Error>> {
    let desktop = ClientId::new();
    let mobile = ClientId::new();

    let desktop_geom = ViewportGeometry::new(160, 48)?;
    let mobile_geom = ViewportGeometry::new(42, 28)?;

    let mut lease = ViewportLease::new(desktop_geom);
    lease.claim(desktop);

    let denied = lease.authorize_resize(mobile, mobile_geom);
    assert_eq!(
        denied,
        Err(DomainError::ViewportLeaseDenied { client: mobile })
    );
    assert_eq!(lease.geometry(), desktop_geom);

    lease.claim(mobile);
    let granted = lease.authorize_resize(mobile, mobile_geom)?;
    assert_eq!(granted, mobile_geom);
    assert_eq!(lease.geometry(), mobile_geom);

    lease.release(mobile);
    assert_eq!(lease.holder(), None);
    Ok(())
}

#[test]
fn navigation_context_preserves_tabs_including_web_and_canvas(
) -> Result<(), Box<dyn std::error::Error>> {
    let ws = WorkspaceId::new();
    let mut nav = NavigationContext::new(ws);

    let slide_tab_id = TabId::new();
    nav.open_tab(Tab {
        id: slide_tab_id,
        title: "Q4 Architecture Slides".to_owned(),
        payload: TabKind::Web {
            url: "https://docs.google.com/presentation/d/example".to_owned(),
            browsing_context_id: BrowsingContextId("work-google".to_owned()),
        },
    });

    let canvas_tab_id = TabId::new();
    nav.open_tab(Tab {
        id: canvas_tab_id,
        title: "System Sketch".to_owned(),
        payload: TabKind::Canvas {
            sketch_path: ".cockpit/sketches/arch.excalidraw".to_owned(),
        },
    });

    assert_eq!(nav.active_tab, Some(canvas_tab_id));
    nav.focus_tab(slide_tab_id)?;
    assert_eq!(nav.active_tab, Some(slide_tab_id));

    nav.close_tab(slide_tab_id)?;
    assert_eq!(nav.active_tab, Some(canvas_tab_id));
    Ok(())
}

#[test]
fn ingress_enforces_preview_origin_separation_and_forbids_wildcard(
) -> Result<(), Box<dyn std::error::Error>> {
    let colliding = IngressMode::LoopbackOnly {
        control_port: 8766,
        preview_port: 8766,
    };
    assert_eq!(
        colliding.validate(),
        Err(IngressError::PreviewOriginCollision(8766))
    );

    let wildcard = IngressMode::HomeLanTls {
        bind_ip: "0.0.0.0".to_owned(),
        control_port: 7443,
        preview_port: 7444,
        pinned_gateway_mac: "aa:bb:cc:dd:ee:ff".to_owned(),
    };
    assert_eq!(
        wildcard.validate(),
        Err(IngressError::WildcardBindForbidden)
    );

    let valid_lan = IngressMode::HomeLanTls {
        bind_ip: "192.168.1.50".to_owned(),
        control_port: 7443,
        preview_port: 7444,
        pinned_gateway_mac: "aa:bb:cc:dd:ee:ff".to_owned(),
    };
    valid_lan.validate()?;
    Ok(())
}

#[test]
fn mock_session_runtime_tracks_lifecycle_without_host_shells(
) -> Result<(), Box<dyn std::error::Error>> {
    let mut runtime = MockSessionRuntime::new();
    let ws = WorkspaceId::new();
    let initial = ViewportGeometry::new(120, 40)?;
    let resized = ViewportGeometry::new(160, 48)?;

    let session_id = runtime.create_session(ws, initial)?;
    assert_eq!(runtime.len(), 1);

    runtime.resize_session(session_id, resized)?;
    let record = runtime
        .get(session_id)
        .ok_or("created session missing from mock runtime")?;
    assert_eq!(record.geometry, resized);
    assert_eq!(record.resize_history, vec![initial, resized]);

    runtime.terminate_session(session_id)?;
    assert!(runtime.is_empty());
    Ok(())
}
