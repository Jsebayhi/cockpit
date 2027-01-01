//! Cockpit host compute daemon (`cockpitd`).
//!
//! Binds strictly to `127.0.0.1:<port>` by default (fronted by `tailscale serve` for VPN/phone).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::time::Duration;

use cockpit_ingress::IngressMode;
use cockpit_session::{AtomicStateStore, TmuxSessionRuntime};
use cockpitd::build_router;
use cockpitd::cap::{send_cap_request_blocking, CapErrorCode, CapRequest, CapResponse};
use cockpitd::cli::{
    format_doctor_human, help_text, is_tmux_supported, parse_args, parse_http_json_body,
    parse_tmux_version, render_desktop_entry, render_systemd_unit, version_text, CliCommand,
    CtlCommand, DoctorReport, ServiceStatusReport, COCKPIT_ICON_SVG, EXIT_DENIED, EXIT_ERR,
    EXIT_OK, EXIT_PREREQ, EXIT_TIMEOUT, EXIT_UNREACHABLE,
};
use cockpitd::lan::{
    ensure_lan_tls_acceptor, load_lan_auth, serve_lan_https, LanAuthCredentials, LanConfig,
};
use cockpitd::paths::ensure_cockpit_state_dir;
use cockpitd::state::{AppState, AuthConfig, IngressChannel};
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

fn print_line(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
}

fn eprint_line(line: &str) {
    let mut err = std::io::stderr().lock();
    let _ = writeln!(err, "{line}");
}

fn main() -> ExitCode {
    let env_port = std::env::var("PORT").ok();
    let raw_args: Vec<String> = std::env::args().collect();
    let is_ctl_alias = raw_args
        .first()
        .and_then(|s| std::path::Path::new(s).file_name())
        .and_then(|s| s.to_str())
        == Some("cockpit-ctl");
    let cli_args: Vec<String> = if is_ctl_alias {
        std::iter::once("ctl".to_owned())
            .chain(raw_args.into_iter().skip(1))
            .collect()
    } else {
        raw_args.into_iter().skip(1).collect()
    };
    let cmd = match parse_args(cli_args, env_port.as_deref()) {
        Ok(cmd) => cmd,
        Err(err) => {
            eprint_line(&err.message);
            return ExitCode::from(err.exit_code);
        }
    };

    let code = match cmd {
        CliCommand::Help => {
            print_line(help_text().trim_end());
            EXIT_OK
        }
        CliCommand::Version => {
            print_line(&version_text());
            EXIT_OK
        }
        CliCommand::Doctor { port, json } => run_doctor(port, json),
        CliCommand::Status { port, json } => run_status(port, json),
        CliCommand::ServiceInstall { port } => run_service_install(port),
        CliCommand::ServiceUninstall => run_service_uninstall(),
        CliCommand::ServiceStatus { json } => run_service_status(json),
        CliCommand::Open { port } => run_open(port),
        CliCommand::Ctl(ctl_cmd) => run_ctl(ctl_cmd),
        CliCommand::AcpShim {
            socket,
            cwd,
            command,
            args,
        } => {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    eprint_line(&format!("error: failed to build Tokio runtime: {err}"));
                    return ExitCode::from(EXIT_ERR);
                }
            };
            match runtime.block_on(cockpit_acp::run_acp_shim(cockpit_acp::AcpShimConfig {
                socket_path: socket,
                cwd,
                command,
                args,
            })) {
                Ok(()) => EXIT_OK,
                Err(err) => {
                    eprint_line(&format!("error: acp-shim failed: {err}"));
                    EXIT_ERR
                }
            }
        }
        CliCommand::Serve { port } => {
            tracing_subscriber::fmt()
                .with_env_filter(
                    EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
                )
                .init();

            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    eprint_line(&format!("error: failed to build Tokio runtime: {err}"));
                    return ExitCode::from(EXIT_ERR);
                }
            };

            match runtime.block_on(serve(port)) {
                Ok(()) => EXIT_OK,
                Err(err) => {
                    eprint_line(&format!("error: {err}"));
                    EXIT_ERR
                }
            }
        }
    };

    ExitCode::from(code)
}

fn read_prompt_from_stdin() -> Result<String, String> {
    let mut buf = String::new();
    std::io::stdin()
        .read_to_string(&mut buf)
        .map_err(|err| format!("failed to read prompt from stdin: {err}"))?;
    Ok(buf)
}

fn resolve_cap_socket(explicit: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(path) = explicit.filter(|p| !p.as_os_str().is_empty()) {
        return Ok(path);
    }
    std::env::var_os("COCKPIT_CAP_SOCKET")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "COCKPIT_CAP_SOCKET is not set and --socket was not provided".to_owned())
}

fn run_ctl(cmd: CtlCommand) -> u8 {
    let (explicit_socket, req) = match cmd {
        CtlCommand::Spawn {
            socket,
            profile,
            name,
            cwd,
            prompt,
            stdin,
            wait,
        } => {
            let resolved_prompt = if stdin {
                match read_prompt_from_stdin() {
                    Ok(p) => Some(p),
                    Err(err) => {
                        eprint_line(&format!("error: {err}"));
                        return EXIT_ERR;
                    }
                }
            } else {
                prompt
            };
            (
                socket,
                CapRequest::Spawn {
                    profile,
                    name,
                    cwd,
                    prompt: resolved_prompt,
                    wait: if wait { Some(true) } else { None },
                },
            )
        }
        CtlCommand::Send {
            socket,
            handle,
            prompt,
            stdin,
        } => {
            let resolved_prompt = if stdin {
                match read_prompt_from_stdin() {
                    Ok(p) => p,
                    Err(err) => {
                        eprint_line(&format!("error: {err}"));
                        return EXIT_ERR;
                    }
                }
            } else {
                prompt.unwrap_or_default()
            };
            (
                socket,
                CapRequest::Send {
                    handle,
                    prompt: resolved_prompt,
                },
            )
        }
        CtlCommand::Status { socket, handle } => (socket, CapRequest::Status { handle }),
        CtlCommand::Read {
            socket,
            handle,
            tail,
            after_seq,
        } => (
            socket,
            CapRequest::Read {
                handle,
                tail,
                after_seq,
            },
        ),
        CtlCommand::Stop { socket, handle } => (socket, CapRequest::Stop { handle }),
    };

    let socket_path = match resolve_cap_socket(explicit_socket) {
        Ok(path) => path,
        Err(err) => {
            eprint_line(&format!("error: {err}"));
            return EXIT_ERR;
        }
    };

    match send_cap_request_blocking(&socket_path, &req) {
        Ok(resp) => {
            if let Ok(json) = serde_json::to_string(&resp) {
                print_line(&json);
            }
            match resp {
                CapResponse::Ok { ok: true, .. } => EXIT_OK,
                CapResponse::Err {
                    code: CapErrorCode::Denied,
                    ..
                } => EXIT_DENIED,
                CapResponse::Err {
                    code: CapErrorCode::Timeout,
                    ..
                } => EXIT_TIMEOUT,
                _ => EXIT_ERR,
            }
        }
        Err(err) => {
            eprint_line(&format!("error: {err}"));
            EXIT_ERR
        }
    }
}

fn http_get_local_json(port: u16, path: &str) -> Result<serde_json::Value, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .map_err(|e| format!("failed to connect to {addr}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("failed to write request: {e}"))?;

    let mut buf = Vec::new();
    stream
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to read response: {e}"))?;

    let body = parse_http_json_body(&buf).map_err(str::to_owned)?;
    serde_json::from_slice(body).map_err(|e| format!("invalid JSON from {path}: {e}"))
}

fn probe_tmux() -> (bool, Option<String>, bool) {
    let Ok(output) = Command::new("tmux").arg("-V").output() else {
        return (false, None, false);
    };
    if !output.status.success() {
        return (false, None, false);
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let supported = parse_tmux_version(&raw).is_some_and(is_tmux_supported);
    (true, Some(raw), supported)
}

fn is_systemd_user_available() -> bool {
    if !std::path::Path::new("/run/systemd/system").exists() {
        return false;
    }
    Command::new("systemctl")
        .args(["--user", "status"])
        .output()
        .is_ok()
}

fn check_linger_enabled() -> Option<bool> {
    let user = std::env::var("USER").ok().filter(|s| !s.is_empty())?;
    let out = Command::new("loginctl")
        .args(["show-user", &user, "-p", "Linger", "--value"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    match val.as_str() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

fn run_doctor(port: u16, json: bool) -> u8 {
    let (tmux_installed, tmux_version, tmux_supported) = probe_tmux();
    let systemd_user_available = is_systemd_user_available();
    let linger_enabled = check_linger_enabled();
    let xdg_runtime_dir_set = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .is_some_and(|s| !s.trim().is_empty());
    let daemon_reachable = http_get_local_json(port, "/healthz").is_ok();

    let mut warnings = Vec::new();
    if !tmux_installed {
        warnings.push("tmux is not installed (install tmux >= 3.2)".to_owned());
    } else if !tmux_supported {
        warnings.push("tmux >= 3.2 is required".to_owned());
    }
    if !systemd_user_available {
        warnings.push("systemd --user unavailable; run 'cockpitd serve' directly".to_owned());
    } else if linger_enabled == Some(false) {
        let user = std::env::var("USER").unwrap_or_else(|_| "$USER".to_owned());
        warnings.push(format!(
            "loginctl linger is disabled; run 'loginctl enable-linger {user}' so sessions survive logout"
        ));
    }

    let report = DoctorReport {
        ok: tmux_installed && tmux_supported,
        version: env!("COCKPIT_EFFECTIVE_VERSION").to_owned(),
        git_sha: env!("COCKPIT_GIT_SHA").to_owned(),
        tmux_installed,
        tmux_version,
        tmux_supported,
        systemd_user_available,
        linger_enabled,
        xdg_runtime_dir_set,
        daemon_reachable,
        port,
        warnings,
    };

    if json {
        if let Ok(rendered) = serde_json::to_string_pretty(&report) {
            print_line(&rendered);
        }
    } else {
        print_line(format_doctor_human(&report).trim_end());
    }

    if report.ok {
        EXIT_OK
    } else {
        EXIT_PREREQ
    }
}

fn run_status(port: u16, json: bool) -> u8 {
    let health = match http_get_local_json(port, "/healthz") {
        Ok(val) => val,
        Err(err) => {
            if json {
                let payload = serde_json::json!({
                    "reachable": false,
                    "port": port,
                    "error": err,
                });
                if let Ok(rendered) = serde_json::to_string_pretty(&payload) {
                    print_line(&rendered);
                }
            } else {
                eprint_line(&format!(
                    "cockpitd is not reachable on http://127.0.0.1:{port}: {err}"
                ));
            }
            return EXIT_UNREACHABLE;
        }
    };

    let state = http_get_local_json(port, "/api/v1/state").ok();
    if json {
        let sessions = state
            .as_ref()
            .and_then(|s| s.get("sessions"))
            .cloned()
            .unwrap_or_else(|| serde_json::json!([]));
        let workspaces = state
            .as_ref()
            .and_then(|s| s.get("workspaces"))
            .and_then(serde_json::Value::as_array)
            .map_or(0, Vec::len);
        let payload = serde_json::json!({
            "reachable": true,
            "url": format!("http://127.0.0.1:{port}"),
            "health": health,
            "workspace_count": workspaces,
            "sessions": sessions,
        });
        if let Ok(rendered) = serde_json::to_string_pretty(&payload) {
            print_line(&rendered);
        }
        return EXIT_OK;
    }

    let version = health
        .get("version")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let sha = health
        .get("git_sha")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let sess_count = state
        .as_ref()
        .and_then(|s| s.get("sessions"))
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    let ws_count = state
        .as_ref()
        .and_then(|s| s.get("workspaces"))
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);

    print_line(&format!(
        "cockpitd v{version} ({sha}) — http://127.0.0.1:{port} — {ws_count} workspace(s), {sess_count} session(s)"
    ));
    if let Some(sessions) = state
        .as_ref()
        .and_then(|s| s.get("sessions"))
        .and_then(serde_json::Value::as_array)
    {
        for sess in sessions {
            let name = sess
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("?");
            let cmd = sess
                .get("command")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("?");
            let att = sess
                .get("attention")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("?");
            print_line(&format!("  - {name} ({cmd}): {att}"));
        }
    }
    EXIT_OK
}

fn xdg_config_dir() -> Result<PathBuf, String> {
    if let Ok(val) = std::env::var("XDG_CONFIG_HOME") {
        if val.starts_with('/') {
            return Ok(PathBuf::from(val));
        }
    }
    let home = std::env::var("HOME").map_err(|_| "HOME is not set".to_owned())?;
    Ok(PathBuf::from(home).join(".config"))
}

fn xdg_data_dir() -> Result<PathBuf, String> {
    if let Ok(val) = std::env::var("XDG_DATA_HOME") {
        if val.starts_with('/') {
            return Ok(PathBuf::from(val));
        }
    }
    let home = std::env::var("HOME").map_err(|_| "HOME is not set".to_owned())?;
    Ok(PathBuf::from(home).join(".local/share"))
}

fn systemd_unit_path() -> Result<PathBuf, String> {
    Ok(xdg_config_dir()?.join("systemd/user/cockpitd.service"))
}

fn desktop_paths() -> Result<(PathBuf, PathBuf), String> {
    let data = xdg_data_dir()?;
    Ok((
        data.join("applications/cockpit.desktop"),
        data.join("icons/hicolor/scalable/apps/cockpit.svg"),
    ))
}

fn run_service_install(port: u16) -> u8 {
    if !is_systemd_user_available() {
        eprint_line("error: systemd --user is not available in this environment.");
        eprint_line(&format!(
            "Fallback: run 'cockpitd serve --port {port}' directly."
        ));
        return EXIT_PREREQ;
    }

    let exe_path = match std::env::current_exe() {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(err) => {
            eprint_line(&format!(
                "error: failed to resolve current executable: {err}"
            ));
            return EXIT_ERR;
        }
    };
    let unit_path = match systemd_unit_path() {
        Ok(p) => p,
        Err(err) => {
            eprint_line(&format!("error: {err}"));
            return EXIT_ERR;
        }
    };
    if let Some(parent) = unit_path.parent() {
        if let Err(err) = std::fs::create_dir_all(parent) {
            eprint_line(&format!(
                "error: failed to create {}: {err}",
                parent.display()
            ));
            return EXIT_ERR;
        }
    }

    let home = std::env::var("HOME").unwrap_or_default();
    let current_path =
        std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_owned());
    let path_env = format!("{home}/.local/bin:{home}/.cargo/bin:{current_path}");
    let unit = render_systemd_unit(&exe_path, port, &path_env);
    if let Err(err) = std::fs::write(&unit_path, unit) {
        eprint_line(&format!(
            "error: failed to write {}: {err}",
            unit_path.display()
        ));
        return EXIT_ERR;
    }

    for args in [
        &["--user", "daemon-reload"][..],
        &["--user", "enable", "cockpitd.service"][..],
        &["--user", "restart", "cockpitd.service"][..],
    ] {
        let status = Command::new("systemctl").args(args).status();
        if !status.is_ok_and(|s| s.success()) {
            eprint_line(&format!("error: systemctl {} failed", args.join(" ")));
            return EXIT_ERR;
        }
    }

    // Install browser-agnostic desktop launcher calling `cockpitd open`.
    if let Ok((desktop_file, icon_file)) = desktop_paths() {
        if let Some(p) = desktop_file.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        if let Some(p) = icon_file.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let _ = std::fs::write(&icon_file, COCKPIT_ICON_SVG);
        let _ = std::fs::write(&desktop_file, render_desktop_entry(&exe_path, port));
        if let Some(app_dir) = desktop_file.parent() {
            let _ = Command::new("update-desktop-database")
                .arg(app_dir)
                .output();
        }
    }

    let mut healthy = false;
    for _ in 0..10 {
        if http_get_local_json(port, "/healthz").is_ok() {
            healthy = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    if !healthy {
        eprint_line(&format!(
            "error: cockpitd.service started but http://127.0.0.1:{port}/healthz did not respond in 5s"
        ));
        return EXIT_UNREACHABLE;
    }

    print_line(&format!(
        "Cockpit service installed and running at http://127.0.0.1:{port}"
    ));
    if check_linger_enabled() == Some(false) {
        let user = std::env::var("USER").unwrap_or_else(|_| "$USER".to_owned());
        print_line(&format!(
            "Tip: run 'loginctl enable-linger {user}' so agent sessions survive desktop logout."
        ));
    }
    EXIT_OK
}

fn run_service_uninstall() -> u8 {
    if is_systemd_user_available() {
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--now", "cockpitd.service"])
            .status();
    }
    if let Ok(unit_path) = systemd_unit_path() {
        let _ = std::fs::remove_file(unit_path);
    }
    if is_systemd_user_available() {
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .status();
    }
    if let Ok((desktop_file, icon_file)) = desktop_paths() {
        let _ = std::fs::remove_file(&desktop_file);
        let _ = std::fs::remove_file(&icon_file);
        if let Some(app_dir) = desktop_file.parent() {
            let _ = Command::new("update-desktop-database")
                .arg(app_dir)
                .output();
        }
    }
    print_line("Cockpit service and desktop launcher removed.");
    EXIT_OK
}

fn run_service_status(json: bool) -> u8 {
    let unit_exists = systemd_unit_path().is_ok_and(|p| p.exists());
    let active_state = Command::new("systemctl")
        .args(["--user", "is-active", "cockpitd.service"])
        .output()
        .map_or_else(
            |_| "unknown".to_owned(),
            |o| String::from_utf8_lossy(&o.stdout).trim().to_owned(),
        );
    let enabled_state = Command::new("systemctl")
        .args(["--user", "is-enabled", "cockpitd.service"])
        .output()
        .map_or_else(
            |_| "unknown".to_owned(),
            |o| String::from_utf8_lossy(&o.stdout).trim().to_owned(),
        );
    let active = active_state == "active";
    let report = ServiceStatusReport {
        active,
        active_state,
        enabled_state,
        unit_exists,
    };

    if json {
        if let Ok(rendered) = serde_json::to_string_pretty(&report) {
            print_line(&rendered);
        }
    } else {
        print_line(&format!(
            "cockpitd.service: {} (enabled: {}, unit: {})",
            report.active_state,
            report.enabled_state,
            if report.unit_exists {
                "present"
            } else {
                "absent"
            }
        ));
    }

    if active {
        EXIT_OK
    } else {
        EXIT_UNREACHABLE
    }
}

fn run_open(port: u16) -> u8 {
    if http_get_local_json(port, "/healthz").is_err() {
        let unit_exists = systemd_unit_path().is_ok_and(|p| p.exists());
        if unit_exists && is_systemd_user_available() {
            let _ = Command::new("systemctl")
                .args(["--user", "start", "cockpitd.service"])
                .status();
            for _ in 0..10 {
                if http_get_local_json(port, "/healthz").is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }

    if http_get_local_json(port, "/healthz").is_err() {
        eprint_line(&format!(
            "error: cockpitd is not running on http://127.0.0.1:{port}."
        ));
        eprint_line(&format!(
            "Start it with 'cockpitd service install --port {port}' or 'cockpitd serve --port {port}'."
        ));
        return EXIT_UNREACHABLE;
    }

    let url = format!("http://127.0.0.1:{port}");
    let has_display = std::env::var("DISPLAY").is_ok_and(|v| !v.is_empty())
        || std::env::var("WAYLAND_DISPLAY").is_ok_and(|v| !v.is_empty());

    if has_display && Command::new("xdg-open").arg(&url).spawn().is_ok() {
        print_line(&format!("Opened {url}"));
        return EXIT_OK;
    }

    print_line(&format!("Cockpit is ready at {url}"));
    EXIT_OK
}

async fn serve(port: u16) -> Result<(), Box<dyn std::error::Error>> {
    let preview_port = port
        .checked_add(1)
        .ok_or("port overflow computing preview port")?;
    let _ingress = IngressMode::loopback(port, preview_port)?;

    let runtime = TmuxSessionRuntime::from_xdg_runtime_dir()?;
    let store = AtomicStateStore::from_xdg_state_home()?;
    let mut initial_state = store.load()?;
    let mut seeded = initial_state.seed_default_profiles_if_needed();
    if initial_state.ensure_default_acp_profiles() {
        seeded = true;
    }
    if initial_state.migrate_legacy_agent_configs() {
        seeded = true;
    }
    if initial_state.seed_default_browsing_contexts_if_needed() {
        seeded = true;
    }
    if let Ok(raw_boot_id) = std::fs::read_to_string("/proc/sys/kernel/random/boot_id") {
        if initial_state.archive_sessions_for_reboot(raw_boot_id) {
            seeded = true;
        }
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
    let mut builder = AppState::new(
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
    .with_loopback_port(port);
    if let (Some(shim_dir), Ok(exe)) = (
        cockpitd::paths::acp_shim_runtime_dir(),
        std::env::current_exe(),
    ) {
        builder = builder.with_acp_shim(shim_dir, exe);
    }
    let app_state = Arc::new(builder);
    app_state.attach_acp_bridge();

    let mut live_acp_ids = std::collections::HashSet::new();
    let acp_candidates: Vec<(cockpit_core::SessionId, String, PathBuf, Vec<String>)> = app_state
        .state
        .lock()
        .map(|guard| {
            guard
                .sessions()
                .iter()
                .filter(|s| s.kind == cockpit_core::SessionKind::Acp)
                .map(|s| {
                    let cwd = s
                        .working_dir
                        .as_deref()
                        .filter(|d| !d.is_empty())
                        .map(PathBuf::from)
                        .or_else(|| {
                            guard
                                .workspaces()
                                .iter()
                                .find(|w| w.id() == s.workspace_id)
                                .map(|w| PathBuf::from(w.root_path()))
                        })
                        .unwrap_or_else(|| PathBuf::from("."));
                    let effective_rules = guard.effective_rules_for_role_ids(
                        &s.permission_role_ids,
                        &s.auto_approve_tools,
                    );
                    (s.id, s.command.clone(), cwd, effective_rules)
                })
                .collect()
        })
        .unwrap_or_default();
    for (sid, command, cwd, auto_approve_tools) in acp_candidates {
        match app_state.acp.reattach_session(sid, command, cwd).await {
            Ok(handle) => {
                if !auto_approve_tools.is_empty() {
                    let _ = handle.set_auto_approve_tools(auto_approve_tools).await;
                }
                live_acp_ids.insert(sid);
                tracing::info!(session_id = ?sid, "reattached live acp-shim session on startup");
            }
            Err(err) => {
                tracing::debug!(
                    session_id = ?sid,
                    error = %err,
                    "acp-shim session not live on startup; will suspend"
                );
            }
        }
    }

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let live_tmux = app_state
        .runtime
        .lock()
        .ok()
        .map(|rt| rt.list_live_sessions());
    if let Ok(mut guard) = app_state.state.lock() {
        if !guard.sessions().is_empty() {
            match live_tmux {
                Some(Ok(live)) => {
                    let live_names: Vec<String> = live.into_iter().map(|i| i.tmux_name).collect();
                    let moved =
                        guard.suspend_missing_sessions(&live_names, &live_acp_ids, now_secs);
                    if moved > 0 {
                        seeded = true;
                        tracing::info!(
                            count = moved,
                            "auto-suspended persisted sessions missing from tmux/acp-shim on startup"
                        );
                    }
                }
                Some(Err(err)) => {
                    let moved = guard.suspend_acp_sessions_on_startup(&live_acp_ids, now_secs);
                    if moved > 0 {
                        seeded = true;
                    }
                    tracing::warn!(
                        error = %err,
                        acp_suspended = moved,
                        "skipping tmux startup auto-suspend: failed to query live tmux sessions"
                    );
                }
                None => {}
            }
        }
        if seeded {
            let _ = app_state.store.save(&guard);
        }
    }
    app_state.acp.sweep_stale_shim_sockets(&live_acp_ids).await;
    {
        let _ = cockpitd::paths::ensure_cap_runtime_dir();
        let live_session_ids: std::collections::HashSet<cockpit_core::SessionId> = app_state
            .state
            .lock()
            .map(|guard| guard.sessions().iter().map(|s| s.id).collect())
            .unwrap_or_default();
        app_state.cap.sweep_stale_sockets(&live_session_ids);
        app_state.cap.rebind_surviving_sessions(&app_state).await;
    }

    {
        let _ = cockpitd::paths::ensure_whiteboard_cache_dir();
        if let Ok(guard) = app_state.state.lock() {
            let active_ws: std::collections::HashSet<_> =
                guard.workspaces().iter().map(|w| w.id()).collect();
            let mut active_sess: std::collections::HashSet<_> =
                guard.sessions().iter().map(|s| s.id).collect();
            for rec in guard.recoverable_sessions() {
                active_sess.insert(rec.id);
            }
            if let Ok(_wb_guard) = app_state.whiteboard_lock.lock() {
                cockpitd::whiteboard::sweep_orphans(
                    &app_state.whiteboard_cache_dir,
                    &active_ws,
                    &active_sess,
                );
            }
            for sus in guard.suspended_sessions() {
                active_sess.insert(sus.session.id);
            }
            if let Ok(archives) = app_state.archives.lock() {
                for aid in archives.all_ids() {
                    active_sess.insert(aid);
                }
            }
            let _ = cockpit_acp::sweep_orphan_transcripts(&app_state.transcripts_dir, &active_sess);
        }
    }

    let loopback_router =
        build_router(Arc::clone(&app_state)).layer(axum::Extension(IngressChannel::Loopback));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let monitor_handle = tokio::spawn(cockpitd::monitor::run_session_monitor(
        Arc::clone(&app_state),
        shutdown_rx.clone(),
    ));
    let cap_reaper_handle = tokio::spawn(cockpitd::cap::run_cap_reaper(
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
            let lan_epoch = app_state.lan_session_epoch.clone();
            Some(tokio::spawn(async move {
                serve_lan_https(cfg, acceptor, lan_router, lan_active, lan_rx, lan_epoch).await;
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
            let _ = tokio::time::timeout(Duration::from_secs(1), &mut serve_fut).await;
        }
    }

    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        if let Some(handle) = lan_handle {
            let _ = handle.await;
        }
        #[cfg(unix)]
        {
            let _ = remote_unix_handle.await;
        }
        let _ = monitor_handle.await;
        let _ = cap_reaper_handle.await;
        if app_state.acp.is_shim_enabled() {
            app_state.acp.detach_all().await;
        } else {
            app_state.acp.shutdown_all().await;
        }
        app_state.browser.stop_all().await;
    })
    .await;

    tracing::info!("cockpitd shut down cleanly; tmux and acp-shim sessions remain alive");
    Ok(())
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
