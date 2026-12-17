//! Shared application state for `cockpitd`.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};

use cockpit_core::{CockpitState, SessionId, ViewportGeometry, ViewportLease};
use cockpit_session::{AtomicStateStore, SessionRuntime};
use tokio::sync::{broadcast, watch};

use crate::browser::BrowserManager;
use crate::plugins::PluginLocks;

/// Unspoofable listener-level ingress channel attached via Axum `Extension` per listener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngressChannel {
    /// Arrived on the loopback `127.0.0.1` listener (local host browser).
    Loopback,
    /// Arrived on the Home LAN HTTPS listener (`<private-lan-ip>:<lan-port>`).
    HomeLan,
    /// Arrived on the dedicated `remote-ingress.sock` Unix socket (external tunnel/proxy).
    RemoteProxy,
}

/// Independent authentication & ingress configuration for Remote Proxy plugins and Home LAN HTTPS.
#[derive(Debug, Clone, Default)]
pub struct AuthConfig {
    /// When `Some`, `RemoteProxy` (`remote-ingress.sock`) requests must carry `Tailscale-User-Login` matching this user.
    pub remote_allowed_user: Option<String>,
    /// When `Some`, Home LAN HTTPS requests must present this pairing token via `__Host-cockpit_lan` cookie or header.
    pub lan_token: Option<String>,
    /// Advertised Home LAN HTTPS URL (e.g. `https://192.168.1.42:7443`) when LAN mode is active.
    pub lan_url: Option<String>,
    /// Pinned home router gateway MAC when LAN mode is active.
    pub gateway_mac: Option<String>,
}

/// Shared daemon state injected into Axum handlers.
pub struct AppState {
    pub state: Mutex<CockpitState>,
    pub runtime: Mutex<Box<dyn SessionRuntime + Send>>,
    pub store: AtomicStateStore,
    pub leases: Mutex<HashMap<SessionId, ViewportLease>>,
    pub auth: RwLock<AuthConfig>,
    /// Reflects whether the Home LAN HTTPS listener is currently bound and healthy.
    pub lan_active: Arc<AtomicBool>,
    /// Cancellation sender for the currently running Home LAN HTTPS listener (if any).
    pub lan_shutdown_tx: Mutex<Option<watch::Sender<bool>>>,
    /// Per-plugin single-flight lock registry.
    pub plugin_locks: PluginLocks,
    /// Broadcast channel for real-time cross-client SSE events (e.g. `file_changed`).
    pub events_tx: broadcast::Sender<String>,
    /// Lazy-spawned host Chrome CDP manager for `BrowsingContext` Web Tabs.
    pub browser: Arc<BrowserManager>,
    /// Loopback port.
    pub loopback_port: u16,
}

impl AppState {
    pub fn new(
        initial_state: CockpitState,
        runtime: Box<dyn SessionRuntime + Send>,
        store: AtomicStateStore,
        auth: AuthConfig,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(128);
        Self {
            state: Mutex::new(initial_state),
            runtime: Mutex::new(runtime),
            store,
            leases: Mutex::new(HashMap::new()),
            auth: RwLock::new(auth),
            lan_active: Arc::new(AtomicBool::new(false)),
            lan_shutdown_tx: Mutex::new(None),
            plugin_locks: PluginLocks::default(),
            events_tx,
            browser: Arc::new(BrowserManager::new()),
            loopback_port: 7000,
        }
    }

    /// Broadcasts a JSON-encoded event to all connected SSE clients (best-effort, non-blocking).
    pub fn emit_event(&self, payload: String) {
        let _ = self.events_tx.send(payload);
    }

    pub fn with_loopback_port(mut self, port: u16) -> Self {
        self.loopback_port = port;
        self
    }

    /// Snapshots the current auth config safely.
    #[must_use]
    pub fn auth_snapshot(&self) -> AuthConfig {
        self.auth.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// Returns a default 120x40 geometry for newly initialized leases.
    pub fn default_geometry() -> Result<ViewportGeometry, cockpit_core::DomainError> {
        ViewportGeometry::new(120, 40)
    }
}
