//! Cockpit host compute daemon (`cockpitd`).
//!
//! Binds strictly to `127.0.0.1:<port>` by default (fronted by `tailscale serve` for VPN/phone).

use std::net::SocketAddr;
use std::sync::Arc;

use cockpit_ingress::IngressMode;
use cockpit_session::{AtomicStateStore, TmuxSessionRuntime};
use cockpitd::build_router;
use cockpitd::lan::{
    ensure_lan_tls_acceptor, load_lan_auth, serve_lan_https, LanAuthCredentials, LanConfig,
};
use cockpitd::paths::ensure_cockpit_state_dir;
use cockpitd::state::{AppState, AuthConfig, IngressChannel};
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let port = parse_port_arg()?;
    let preview_port = port
        .checked_add(1)
        .ok_or("port overflow computing preview port")?;
    let _ingress = IngressMode::loopback(port, preview_port)?;

    let runtime = TmuxSessionRuntime::from_xdg_runtime_dir()?;
    let store = AtomicStateStore::from_xdg_state_home()?;
    let mut initial_state = store.load()?;
    let mut seeded = initial_state.seed_default_profiles_if_needed();
    if initial_state.seed_default_browsing_contexts_if_needed() {
        seeded = true;
    }
    if let Ok(raw_boot_id) = std::fs::read_to_string("/proc/sys/kernel/random/boot_id") {
        if initial_state.archive_sessions_for_reboot(raw_boot_id) {
            seeded = true;
        }
    }
    if seeded {
        store.save(&initial_state)?;
    }

    let remote_allowed_user = std::env::var("COCKPIT_REMOTE_ALLOWED_USER")
        .ok()
        .and_then(|s| {
            cockpitd::plugins::normalize_remote_allowed_user(Some(&s))
                .ok()
                .flatten()
        })
        .or_else(cockpitd::plugins::load_remote_allowed_user);

    let lan_cfg = match LanConfig::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            tracing::error!("Invalid Home LAN configuration; continuing loopback-only: {err}");
            None
        }
    };
    let (lan_auth, lan_url, lan_acceptor) = if let Some(ref cfg) = lan_cfg {
        let lan_init = (|| -> Result<(LanAuthCredentials, String, tokio_rustls::TlsAcceptor), Box<dyn std::error::Error>> {
            let state_dir = ensure_cockpit_state_dir()?;
            let creds = load_lan_auth(&state_dir)
                .ok_or("no LAN password set in lan-auth.json; set one from the host UI")?;
            let hostname = std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "cockpit".to_owned());
            let acceptor = ensure_lan_tls_acceptor(&state_dir.join("tls"), cfg.lan_ip, &hostname)?;
            Ok((creds, cfg.url(), acceptor))
        })();
        match lan_init {
            Ok((creds, url, acceptor)) => (Some(creds), Some(url), Some(acceptor)),
            Err(err) => {
                tracing::error!(
                    "Failed to initialize Home LAN TLS/auth; continuing loopback-only: {err}"
                );
                (None, None, None)
            }
        }
    } else {
        (None, None, None)
    };

    let lan_gateway_mac = lan_cfg.as_ref().map(|c| c.gateway_mac.to_string());
    let app_state = Arc::new(
        AppState::new(
            initial_state,
            Box::new(runtime),
            store,
            AuthConfig {
                remote_allowed_user,
                lan_auth,
                lan_url,
                gateway_mac: lan_gateway_mac,
            },
        )
        .with_loopback_port(port),
    );

    let loopback_router =
        build_router(Arc::clone(&app_state)).layer(axum::Extension(IngressChannel::Loopback));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let monitor_handle = tokio::spawn(cockpitd::monitor::run_session_monitor(
        Arc::clone(&app_state),
        shutdown_rx.clone(),
    ));

    #[cfg(unix)]
    let remote_unix_handle = {
        let remote_router = build_router(Arc::clone(&app_state))
            .layer(axum::Extension(IngressChannel::RemoteProxy));
        let unix_shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            cockpitd::plugins::serve_remote_ingress_unix_socket(remote_router, unix_shutdown).await;
        })
    };

    let lan_handle = match (lan_cfg, lan_acceptor) {
        (Some(cfg), Some(acceptor)) => {
            let (lan_tx, lan_rx) = watch::channel(false);
            if let Ok(mut guard) = app_state.lan_shutdown_tx.lock() {
                *guard = Some(lan_tx);
            }
            let lan_router = build_router(Arc::clone(&app_state))
                .layer(axum::Extension(IngressChannel::HomeLan));
            let lan_active = Arc::clone(&app_state.lan_active);
            Some(tokio::spawn(async move {
                serve_lan_https(cfg, acceptor, lan_router, lan_active, lan_rx).await;
            }))
        }
        _ => None,
    };

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("cockpitd listening on http://{addr}");

    let (sig_tx, mut sig_rx) = watch::channel(false);
    let shutdown_state = Arc::clone(&app_state);
    let serve_fut = std::future::IntoFuture::into_future(
        axum::serve(listener, loopback_router).with_graceful_shutdown(async move {
            shutdown_signal().await;
            let _ = sig_tx.send(true);
            let _ = shutdown_tx.send(true);
            if let Ok(mut guard) = shutdown_state.lan_shutdown_tx.lock() {
                if let Some(tx) = guard.take() {
                    let _ = tx.send(true);
                }
            }
            let browser_for_shutdown = Arc::clone(&shutdown_state.browser);
            tokio::spawn(async move {
                browser_for_shutdown.stop_all().await;
            });
        }),
    );
    tokio::pin!(serve_fut);

    tokio::select! {
        res = &mut serve_fut => {
            res?;
        }
        _ = sig_rx.changed() => {
            // Bound HTTP/SSE/WS connection draining so hot-redeploys finish in ~1-2s instead of 90s.
            let _ = tokio::time::timeout(std::time::Duration::from_secs(1), &mut serve_fut).await;
        }
    }

    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        if let Some(handle) = lan_handle {
            let _ = handle.await;
        }
        #[cfg(unix)]
        {
            let _ = remote_unix_handle.await;
        }
        let _ = monitor_handle.await;
        app_state.browser.stop_all().await;
    })
    .await;

    tracing::info!("cockpitd shut down cleanly; tmux sessions remain alive");
    Ok(())
}

fn parse_port_arg() -> Result<u16, Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--port" {
            let val = args.next().ok_or("missing value after --port")?;
            return Ok(val.parse::<u16>()?);
        }
        if let Some(val) = arg.strip_prefix("--port=") {
            return Ok(val.parse::<u16>()?);
        }
    }
    if let Ok(env_port) = std::env::var("PORT") {
        return Ok(env_port.parse::<u16>()?);
    }
    Ok(7000)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}
