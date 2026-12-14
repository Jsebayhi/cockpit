//! Shared application state for `cockpitd`.

use std::collections::HashMap;
use std::sync::Mutex;

use cockpit_core::{CockpitState, SessionId, ViewportGeometry, ViewportLease};
use cockpit_session::{AtomicStateStore, SessionRuntime};

/// Optional Tailscale identity allowlist for requests fronted by `tailscale serve`.
#[derive(Debug, Clone, Default)]
pub struct AuthConfig {
    /// When `Some`, requests carrying `Tailscale-User-Login` must match this exact user.
    pub allowed_tailscale_user: Option<String>,
}

/// Shared daemon state injected into Axum handlers.
pub struct AppState {
    pub state: Mutex<CockpitState>,
    pub runtime: Mutex<Box<dyn SessionRuntime + Send>>,
    pub store: AtomicStateStore,
    pub leases: Mutex<HashMap<SessionId, ViewportLease>>,
    pub auth: AuthConfig,
}

impl AppState {
    pub fn new(
        initial_state: CockpitState,
        runtime: Box<dyn SessionRuntime + Send>,
        store: AtomicStateStore,
        auth: AuthConfig,
    ) -> Self {
        Self {
            state: Mutex::new(initial_state),
            runtime: Mutex::new(runtime),
            store,
            leases: Mutex::new(HashMap::new()),
            auth,
        }
    }

    /// Returns a default 120x40 geometry for newly initialized leases.
    pub fn default_geometry() -> Result<ViewportGeometry, cockpit_core::DomainError> {
        ViewportGeometry::new(120, 40)
    }
}
