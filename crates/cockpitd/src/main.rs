//! Cockpit host compute daemon (`cockpitd`).
//!
//! Binds strictly to `127.0.0.1:<port>` by default (fronted by `tailscale serve` for VPN/phone).

use std::net::SocketAddr;
use std::sync::Arc;

use cockpit_ingress::IngressMode;
use cockpit_session::{AtomicStateStore, TmuxSessionRuntime};
use cockpitd::build_router;
use cockpitd::state::{AppState, AuthConfig};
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
    if initial_state.seed_default_profiles_if_needed() {
        store.save(&initial_state)?;
    }

    let allowed_tailscale_user = std::env::var("COCKPIT_TAILSCALE_USER")
        .ok()
        .filter(|s| !s.trim().is_empty());

    let app_state = Arc::new(AppState::new(
        initial_state,
        Box::new(runtime),
        store,
        AuthConfig {
            allowed_tailscale_user,
        },
    ));

    let router = build_router(app_state);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("cockpitd listening on http://{addr}");

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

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
