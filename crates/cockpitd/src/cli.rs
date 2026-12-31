//! Pure CLI argument parsing, diagnostics rendering, and systemd/desktop template helpers.

use std::path::PathBuf;

use serde::Serialize;

/// Default loopback HTTP port for `cockpitd`.
pub const DEFAULT_PORT: u16 = 7000;

/// Deterministic process exit codes for CLI & AI-agent automation.
pub const EXIT_OK: u8 = 0;
pub const EXIT_ERR: u8 = 1;
pub const EXIT_USAGE: u8 = 2;
pub const EXIT_PREREQ: u8 = 3;
pub const EXIT_UNREACHABLE: u8 = 4;
pub const EXIT_DENIED: u8 = 5;
pub const EXIT_TIMEOUT: u8 = 6;

/// Embedded SVG icon installed for the Linux `.desktop` launcher.
pub const COCKPIT_ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 192 192">
  <rect width="192" height="192" rx="40" fill="#0d1117"/>
  <rect x="20" y="24" width="152" height="144" rx="18" fill="#161b22" stroke="#30363d" stroke-width="6"/>
  <path d="M52 72 L86 96 L52 120" fill="none" stroke="#388bfd" stroke-width="12" stroke-linecap="round" stroke-linejoin="round"/>
  <line x1="98" y1="120" x2="140" y2="120" stroke="#3fb950" stroke-width="12" stroke-linecap="round"/>
</svg>
"##;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CtlCommand {
    Spawn {
        socket: Option<PathBuf>,
        profile: String,
        name: Option<String>,
        cwd: Option<String>,
        prompt: Option<String>,
        stdin: bool,
        wait: bool,
    },
    Send {
        socket: Option<PathBuf>,
        handle: String,
        prompt: Option<String>,
        stdin: bool,
    },
    Status {
        socket: Option<PathBuf>,
        handle: String,
    },
    Read {
        socket: Option<PathBuf>,
        handle: String,
        tail: Option<usize>,
        after_seq: Option<u64>,
    },
    Stop {
        socket: Option<PathBuf>,
        handle: String,
    },
}

/// Parsed CLI command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Serve {
        port: u16,
    },
    Help,
    Version,
    Doctor {
        port: u16,
        json: bool,
    },
    Status {
        port: u16,
        json: bool,
    },
    ServiceInstall {
        port: u16,
    },
    ServiceUninstall,
    ServiceStatus {
        json: bool,
    },
    Open {
        port: u16,
    },
    AcpShim {
        socket: PathBuf,
        cwd: PathBuf,
        command: String,
        args: Vec<String>,
    },
    Ctl(CtlCommand),
}

/// Structured CLI parse error with exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    pub exit_code: u8,
    pub message: String,
}

impl CliError {
    #[must_use]
    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            exit_code: EXIT_USAGE,
            message: message.into(),
        }
    }
}

/// Resolves the effective port from an optional `PORT` environment value.
pub fn resolve_default_port(env_port: Option<&str>) -> Result<u16, CliError> {
    match env_port.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => raw
            .parse::<u16>()
            .map_err(|_| CliError::usage(format!("invalid PORT environment variable: '{raw}'"))),
        None => Ok(DEFAULT_PORT),
    }
}

/// Parses CLI arguments (excluding `argv[0]`).
pub fn parse_args<I>(args: I, env_port: Option<&str>) -> Result<CliCommand, CliError>
where
    I: IntoIterator<Item = String>,
{
    let items: Vec<String> = args.into_iter().collect();

    let Some(first) = items.first() else {
        let default_port = resolve_default_port(env_port)?;
        return Ok(CliCommand::Serve { port: default_port });
    };

    if matches!(first.as_str(), "-h" | "--help" | "help") {
        return Ok(CliCommand::Help);
    }
    if matches!(first.as_str(), "-V" | "--version" | "version") {
        return Ok(CliCommand::Version);
    }
    if first == "acp-shim" {
        return parse_acp_shim_subcommand(items.get(1..).unwrap_or(&[]));
    }
    if first == "ctl" {
        return parse_ctl_subcommand(items.get(1..).unwrap_or(&[]));
    }

    let default_port = resolve_default_port(env_port)?;

    if first == "--port" || first.starts_with("--port=") {
        let port = parse_port_only_flags(&items, default_port)?;
        return Ok(CliCommand::Serve { port });
    }

    match first.as_str() {
        "serve" => {
            let (port, _) = parse_common_flags(items.get(1..).unwrap_or(&[]), default_port, false)?;
            Ok(CliCommand::Serve { port })
        }
        "doctor" => {
            let (port, json) =
                parse_common_flags(items.get(1..).unwrap_or(&[]), default_port, true)?;
            Ok(CliCommand::Doctor { port, json })
        }
        "status" => {
            let (port, json) =
                parse_common_flags(items.get(1..).unwrap_or(&[]), default_port, true)?;
            Ok(CliCommand::Status { port, json })
        }
        "open" => {
            let (port, _) = parse_common_flags(items.get(1..).unwrap_or(&[]), default_port, false)?;
            Ok(CliCommand::Open { port })
        }
        "service" => parse_service_subcommand(items.get(1..).unwrap_or(&[]), default_port),
        other if other.starts_with('-') => Err(CliError::usage(format!(
            "unknown option '{other}'. Run 'cockpitd --help' for usage."
        ))),
        other => Err(CliError::usage(format!(
            "unknown subcommand '{other}'. Run 'cockpitd --help' for usage."
        ))),
    }
}

fn take_flag_value(args: &[String], idx: &mut usize, flag: &str) -> Result<String, CliError> {
    let next_idx = idx
        .checked_add(1)
        .ok_or_else(|| CliError::usage("argument index overflow"))?;
    let val = args
        .get(next_idx)
        .ok_or_else(|| CliError::usage(format!("missing value after {flag}")))?;
    *idx = next_idx
        .checked_add(1)
        .ok_or_else(|| CliError::usage("argument index overflow"))?;
    Ok(val.clone())
}

fn step_idx(idx: &mut usize) -> Result<(), CliError> {
    *idx = idx
        .checked_add(1)
        .ok_or_else(|| CliError::usage("argument index overflow"))?;
    Ok(())
}

fn parse_ctl_subcommand(args: &[String]) -> Result<CliCommand, CliError> {
    let Some(sub) = args.first() else {
        return Err(CliError::usage(
            "missing ctl subcommand (expected: spawn, send, status, read, stop)",
        ));
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return Ok(CliCommand::Help);
    }
    let tail = args.get(1..).unwrap_or(&[]);
    match sub.as_str() {
        "spawn" => parse_ctl_spawn(tail),
        "send" => parse_ctl_send(tail),
        "status" => {
            parse_ctl_handle_only(tail, |socket, handle| CtlCommand::Status { socket, handle })
        }
        "stop" => parse_ctl_handle_only(tail, |socket, handle| CtlCommand::Stop { socket, handle }),
        "read" => parse_ctl_read(tail),
        other => Err(CliError::usage(format!(
            "unknown ctl subcommand '{other}' (expected: spawn, send, status, read, stop)"
        ))),
    }
}

fn parse_ctl_spawn(args: &[String]) -> Result<CliCommand, CliError> {
    let mut socket: Option<PathBuf> = None;
    let mut profile: Option<String> = None;
    let mut name: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut prompt: Option<String> = None;
    let mut stdin = false;
    let mut wait = false;
    let mut idx: usize = 0;

    while let Some(arg) = args.get(idx) {
        if matches!(arg.as_str(), "-h" | "--help") {
            return Ok(CliCommand::Help);
        }
        if arg == "--socket" {
            socket = Some(PathBuf::from(take_flag_value(args, &mut idx, "--socket")?));
        } else if let Some(val) = arg.strip_prefix("--socket=") {
            socket = Some(PathBuf::from(val));
            step_idx(&mut idx)?;
        } else if arg == "--profile" {
            profile = Some(take_flag_value(args, &mut idx, "--profile")?);
        } else if let Some(val) = arg.strip_prefix("--profile=") {
            profile = Some(val.to_owned());
            step_idx(&mut idx)?;
        } else if arg == "--name" {
            name = Some(take_flag_value(args, &mut idx, "--name")?);
        } else if let Some(val) = arg.strip_prefix("--name=") {
            name = Some(val.to_owned());
            step_idx(&mut idx)?;
        } else if arg == "--cwd" {
            cwd = Some(take_flag_value(args, &mut idx, "--cwd")?);
        } else if let Some(val) = arg.strip_prefix("--cwd=") {
            cwd = Some(val.to_owned());
            step_idx(&mut idx)?;
        } else if arg == "--prompt" {
            prompt = Some(take_flag_value(args, &mut idx, "--prompt")?);
        } else if let Some(val) = arg.strip_prefix("--prompt=") {
            prompt = Some(val.to_owned());
            step_idx(&mut idx)?;
        } else if arg == "--stdin" {
            stdin = true;
            step_idx(&mut idx)?;
        } else if arg == "--wait" {
            wait = true;
            step_idx(&mut idx)?;
        } else {
            return Err(CliError::usage(format!(
                "unexpected argument '{arg}' in ctl spawn"
            )));
        }
    }

    if stdin && prompt.is_some() {
        return Err(CliError::usage(
            "--stdin and --prompt are mutually exclusive",
        ));
    }
    let profile = profile
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| CliError::usage("missing required --profile for ctl spawn"))?;
    Ok(CliCommand::Ctl(CtlCommand::Spawn {
        socket,
        profile,
        name,
        cwd,
        prompt,
        stdin,
        wait,
    }))
}

fn parse_ctl_send(args: &[String]) -> Result<CliCommand, CliError> {
    let mut socket: Option<PathBuf> = None;
    let mut handle: Option<String> = None;
    let mut prompt: Option<String> = None;
    let mut stdin = false;
    let mut idx: usize = 0;

    while let Some(arg) = args.get(idx) {
        if matches!(arg.as_str(), "-h" | "--help") {
            return Ok(CliCommand::Help);
        }
        if arg == "--socket" {
            socket = Some(PathBuf::from(take_flag_value(args, &mut idx, "--socket")?));
        } else if let Some(val) = arg.strip_prefix("--socket=") {
            socket = Some(PathBuf::from(val));
            step_idx(&mut idx)?;
        } else if arg == "--prompt" {
            prompt = Some(take_flag_value(args, &mut idx, "--prompt")?);
        } else if let Some(val) = arg.strip_prefix("--prompt=") {
            prompt = Some(val.to_owned());
            step_idx(&mut idx)?;
        } else if arg == "--stdin" {
            stdin = true;
            step_idx(&mut idx)?;
        } else if !arg.starts_with('-') && handle.is_none() {
            handle = Some(arg.clone());
            step_idx(&mut idx)?;
        } else {
            return Err(CliError::usage(format!(
                "unexpected argument '{arg}' in ctl send"
            )));
        }
    }

    if stdin && prompt.is_some() {
        return Err(CliError::usage(
            "--stdin and --prompt are mutually exclusive",
        ));
    }
    if !stdin && prompt.is_none() {
        return Err(CliError::usage(
            "ctl send requires either --prompt <TEXT> or --stdin",
        ));
    }
    let handle = handle
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| CliError::usage("missing required <handle> for ctl send"))?;
    Ok(CliCommand::Ctl(CtlCommand::Send {
        socket,
        handle,
        prompt,
        stdin,
    }))
}

fn parse_ctl_handle_only<F>(args: &[String], build: F) -> Result<CliCommand, CliError>
where
    F: FnOnce(Option<PathBuf>, String) -> CtlCommand,
{
    let mut socket: Option<PathBuf> = None;
    let mut handle: Option<String> = None;
    let mut idx: usize = 0;

    while let Some(arg) = args.get(idx) {
        if matches!(arg.as_str(), "-h" | "--help") {
            return Ok(CliCommand::Help);
        }
        if arg == "--socket" {
            socket = Some(PathBuf::from(take_flag_value(args, &mut idx, "--socket")?));
        } else if let Some(val) = arg.strip_prefix("--socket=") {
            socket = Some(PathBuf::from(val));
            step_idx(&mut idx)?;
        } else if !arg.starts_with('-') && handle.is_none() {
            handle = Some(arg.clone());
            step_idx(&mut idx)?;
        } else {
            return Err(CliError::usage(format!(
                "unexpected argument '{arg}' in ctl command"
            )));
        }
    }

    let handle = handle
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| CliError::usage("missing required <handle> for ctl command"))?;
    Ok(CliCommand::Ctl(build(socket, handle)))
}

fn parse_ctl_read(args: &[String]) -> Result<CliCommand, CliError> {
    let mut socket: Option<PathBuf> = None;
    let mut handle: Option<String> = None;
    let mut tail: Option<usize> = None;
    let mut after_seq: Option<u64> = None;
    let mut idx: usize = 0;

    while let Some(arg) = args.get(idx) {
        if matches!(arg.as_str(), "-h" | "--help") {
            return Ok(CliCommand::Help);
        }
        if arg == "--socket" {
            socket = Some(PathBuf::from(take_flag_value(args, &mut idx, "--socket")?));
        } else if let Some(val) = arg.strip_prefix("--socket=") {
            socket = Some(PathBuf::from(val));
            step_idx(&mut idx)?;
        } else if arg == "--tail" {
            let val = take_flag_value(args, &mut idx, "--tail")?;
            tail = Some(
                val.parse::<usize>()
                    .map_err(|_| CliError::usage(format!("invalid --tail value: '{val}'")))?,
            );
        } else if let Some(val) = arg.strip_prefix("--tail=") {
            tail = Some(
                val.parse::<usize>()
                    .map_err(|_| CliError::usage(format!("invalid --tail value: '{val}'")))?,
            );
            step_idx(&mut idx)?;
        } else if arg == "--after-seq" {
            let val = take_flag_value(args, &mut idx, "--after-seq")?;
            after_seq = Some(
                val.parse::<u64>()
                    .map_err(|_| CliError::usage(format!("invalid --after-seq value: '{val}'")))?,
            );
        } else if let Some(val) = arg.strip_prefix("--after-seq=") {
            after_seq = Some(
                val.parse::<u64>()
                    .map_err(|_| CliError::usage(format!("invalid --after-seq value: '{val}'")))?,
            );
            step_idx(&mut idx)?;
        } else if !arg.starts_with('-') && handle.is_none() {
            handle = Some(arg.clone());
            step_idx(&mut idx)?;
        } else {
            return Err(CliError::usage(format!(
                "unexpected argument '{arg}' in ctl read"
            )));
        }
    }

    let handle = handle
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| CliError::usage("missing required <handle> for ctl read"))?;
    Ok(CliCommand::Ctl(CtlCommand::Read {
        socket,
        handle,
        tail,
        after_seq,
    }))
}

fn parse_acp_shim_subcommand(args: &[String]) -> Result<CliCommand, CliError> {
    let mut socket: Option<PathBuf> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut idx: usize = 0;

    while let Some(arg) = args.get(idx) {
        if arg == "--" {
            idx = idx
                .checked_add(1)
                .ok_or_else(|| CliError::usage("argument index overflow"))?;
            break;
        }
        if arg == "--socket" {
            let next_idx = idx
                .checked_add(1)
                .ok_or_else(|| CliError::usage("argument index overflow"))?;
            let val = args
                .get(next_idx)
                .ok_or_else(|| CliError::usage("missing value after --socket"))?;
            socket = Some(PathBuf::from(val));
            idx = next_idx
                .checked_add(1)
                .ok_or_else(|| CliError::usage("argument index overflow"))?;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--socket=") {
            socket = Some(PathBuf::from(val));
            idx = idx
                .checked_add(1)
                .ok_or_else(|| CliError::usage("argument index overflow"))?;
            continue;
        }
        if arg == "--cwd" {
            let next_idx = idx
                .checked_add(1)
                .ok_or_else(|| CliError::usage("argument index overflow"))?;
            let val = args
                .get(next_idx)
                .ok_or_else(|| CliError::usage("missing value after --cwd"))?;
            cwd = Some(PathBuf::from(val));
            idx = next_idx
                .checked_add(1)
                .ok_or_else(|| CliError::usage("argument index overflow"))?;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--cwd=") {
            cwd = Some(PathBuf::from(val));
            idx = idx
                .checked_add(1)
                .ok_or_else(|| CliError::usage("argument index overflow"))?;
            continue;
        }
        return Err(CliError::usage(format!(
            "unexpected argument '{arg}' in acp-shim"
        )));
    }

    let socket = socket
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| CliError::usage("missing required --socket for acp-shim"))?;
    let cwd = cwd
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| CliError::usage("missing required --cwd for acp-shim"))?;
    let tail = args.get(idx..).unwrap_or(&[]);
    let Some(command) = tail.first().filter(|c| !c.trim().is_empty()) else {
        return Err(CliError::usage("missing command after '--' for acp-shim"));
    };
    let cmd_args = tail.get(1..).unwrap_or(&[]).to_vec();
    Ok(CliCommand::AcpShim {
        socket,
        cwd,
        command: command.clone(),
        args: cmd_args,
    })
}

fn parse_port_only_flags(items: &[String], default_port: u16) -> Result<u16, CliError> {
    let (port, _) = parse_common_flags(items, default_port, false)?;
    Ok(port)
}

fn parse_service_subcommand(rest: &[String], default_port: u16) -> Result<CliCommand, CliError> {
    let Some(sub) = rest.first() else {
        return Err(CliError::usage(
            "missing service subcommand (expected: install, uninstall, status)",
        ));
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return Ok(CliCommand::Help);
    }
    let tail = rest.get(1..).unwrap_or(&[]);
    match sub.as_str() {
        "install" => {
            let (port, _) = parse_common_flags(tail, default_port, false)?;
            Ok(CliCommand::ServiceInstall { port })
        }
        "uninstall" => {
            let (_, _) = parse_common_flags(tail, default_port, false)?;
            Ok(CliCommand::ServiceUninstall)
        }
        "status" => {
            let (_, json) = parse_common_flags(tail, default_port, true)?;
            Ok(CliCommand::ServiceStatus { json })
        }
        other => Err(CliError::usage(format!(
            "unknown service subcommand '{other}' (expected: install, uninstall, status)"
        ))),
    }
}

fn parse_common_flags(
    args: &[String],
    default_port: u16,
    allow_json: bool,
) -> Result<(u16, bool), CliError> {
    let mut port = default_port;
    let mut json = false;
    let mut idx: usize = 0;

    while let Some(arg) = args.get(idx) {
        if arg == "-h" || arg == "--help" {
            return Err(CliError::usage(help_text()));
        }
        if arg == "--port" {
            let next_idx = idx
                .checked_add(1)
                .ok_or_else(|| CliError::usage("argument index overflow"))?;
            let val = args
                .get(next_idx)
                .ok_or_else(|| CliError::usage("missing value after --port"))?;
            port = val
                .parse::<u16>()
                .map_err(|_| CliError::usage(format!("invalid port number: '{val}'")))?;
            idx = next_idx
                .checked_add(1)
                .ok_or_else(|| CliError::usage("argument index overflow"))?;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--port=") {
            port = val
                .parse::<u16>()
                .map_err(|_| CliError::usage(format!("invalid port number: '{val}'")))?;
            idx = idx
                .checked_add(1)
                .ok_or_else(|| CliError::usage("argument index overflow"))?;
            continue;
        }
        if arg == "--json" && allow_json {
            json = true;
            idx = idx
                .checked_add(1)
                .ok_or_else(|| CliError::usage("argument index overflow"))?;
            continue;
        }
        return Err(CliError::usage(format!(
            "unexpected argument '{arg}'. Run 'cockpitd --help' for usage."
        )));
    }

    Ok((port, json))
}

/// Returns the formatted `--version` string.
#[must_use]
pub fn version_text() -> String {
    format!(
        "cockpitd {} ({})",
        env!("COCKPIT_EFFECTIVE_VERSION"),
        env!("COCKPIT_GIT_SHA")
    )
}

/// Returns the formatted `--help` text.
#[must_use]
pub fn help_text() -> String {
    format!(
        "cockpitd {} ({}) — Cockpit host compute daemon\n\
         \n\
         USAGE:\n\
         \x20 cockpitd [COMMAND] [OPTIONS]\n\
         \n\
         COMMANDS:\n\
         \x20 serve [--port <PORT>]       Run the daemon in the foreground (default)\n\
         \x20 doctor [--port <PORT>] [--json]  Check prerequisites (tmux >= 3.2, systemd, linger)\n\
         \x20 status [--port <PORT>] [--json]  Query live daemon health and sessions\n\
         \x20 open [--port <PORT>]        Ensure daemon is started and open UI in browser\n\
         \x20 service install [--port <PORT>]  Install systemd --user service & desktop launcher\n\
         \x20 service uninstall           Remove systemd --user service & desktop launcher\n\
         \x20 service status [--json]     Check systemd --user service state\n\
         \x20 ctl <spawn|send|status|read|stop>  Interact with per-session capability socket\n\
         \n\
         OPTIONS:\n\
         \x20 --port <PORT>   Loopback HTTP port (default: $PORT or {DEFAULT_PORT})\n\
         \x20 --json          Machine-readable JSON output (doctor, status, service status)\n\
         \x20 -h, --help      Print help information\n\
         \x20 -V, --version   Print version and git SHA\n\
         \n\
         EXIT CODES:\n\
         \x20 0  OK\n\
         \x20 1  Runtime error\n\
         \x20 2  Invalid CLI usage\n\
         \x20 3  Missing prerequisite (e.g. tmux < 3.2 or no systemd --user)\n\
         \x20 4  Daemon or service unreachable\n\
         \x20 5  Capability denied\n\
         \x20 6  Capability request timed out\n",
        env!("COCKPIT_EFFECTIVE_VERSION"),
        env!("COCKPIT_GIT_SHA")
    )
}

/// Parses `tmux -V` output (e.g. `"tmux 3.4"`, `"tmux 3.2a"`, `"tmux next-3.5"`) into `(major, minor)`.
#[must_use]
pub fn parse_tmux_version(raw: &str) -> Option<(u32, u32)> {
    let trimmed = raw.trim();
    let ver_part = trimmed.strip_prefix("tmux")?.trim();
    let ver_part = ver_part.strip_prefix("next-").unwrap_or(ver_part);
    let mut parts = ver_part.split('.');
    let major_str = parts.next()?;
    let minor_raw = parts.next()?;
    let minor_digits: String = minor_raw
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if minor_digits.is_empty() {
        return None;
    }
    let major = major_str.parse::<u32>().ok()?;
    let minor = minor_digits.parse::<u32>().ok()?;
    Some((major, minor))
}

/// Returns `true` when `(major, minor) >= (3, 2)`.
#[must_use]
pub fn is_tmux_supported(version: (u32, u32)) -> bool {
    version.0 > 3 || (version.0 == 3 && version.1 >= 2)
}

/// Escapes a value for use inside a double-quoted systemd `Environment="..."` directive.
#[must_use]
pub fn escape_systemd_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '\n' | '\r' => {}
            other => out.push(other),
        }
    }
    out
}

/// Renders the `cockpitd.service` systemd user unit file.
#[must_use]
pub fn render_systemd_unit(exe_path: &str, port: u16, path_env: &str) -> String {
    let escaped_exe = escape_systemd_value(exe_path);
    let escaped_path = escape_systemd_value(path_env);
    format!(
        "[Unit]\n\
         Description=Cockpit Host Compute Daemon\n\
         After=network.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart=\"{escaped_exe}\" serve --port {port}\n\
         Restart=on-failure\n\
         RestartSec=1\n\
         KillMode=process\n\
         TimeoutStopSec=5\n\
         Environment=RUST_LOG=info\n\
         Environment=TERM=xterm-256color\n\
         Environment=\"PATH={escaped_path}\"\n\
         EnvironmentFile=-%E/cockpit/lan.env\n\
         EnvironmentFile=-%E/cockpit/env\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n"
    )
}

/// Renders a browser-agnostic `.desktop` launcher invoking `cockpitd open`.
#[must_use]
pub fn render_desktop_entry(exe_path: &str, port: u16) -> String {
    let escaped_exe = escape_systemd_value(exe_path);
    format!(
        "[Desktop Entry]\n\
         Version=1.0\n\
         Type=Application\n\
         Name=Cockpit\n\
         Comment=Mission control for parallel CLI AI coding agents\n\
         Exec=\"{escaped_exe}\" open --port {port}\n\
         Icon=cockpit\n\
         Terminal=false\n\
         Categories=Development;Utility;\n\
         StartupNotify=true\n"
    )
}

/// Extracts the JSON body from a `200 OK` HTTP/1.x response buffer.
pub fn parse_http_json_body(raw: &[u8]) -> Result<&[u8], &'static str> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("malformed HTTP response (missing header terminator)")?;
    let header_bytes = raw.get(..header_end).ok_or("malformed HTTP header slice")?;
    let header_str = std::str::from_utf8(header_bytes).map_err(|_| "non-UTF8 HTTP headers")?;
    let status_line = header_str.lines().next().ok_or("empty HTTP status line")?;
    if !status_line.starts_with("HTTP/1.") || !status_line.contains(" 200") {
        return Err("daemon returned non-200 HTTP status");
    }
    let body_start = header_end
        .checked_add(4)
        .ok_or("HTTP body offset overflow")?;
    raw.get(body_start..).ok_or("missing HTTP body")
}

/// Machine-readable output for `cockpitd doctor --json`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DoctorReport {
    pub ok: bool,
    pub version: String,
    pub git_sha: String,
    pub tmux_installed: bool,
    pub tmux_version: Option<String>,
    pub tmux_supported: bool,
    pub systemd_user_available: bool,
    pub linger_enabled: Option<bool>,
    pub xdg_runtime_dir_set: bool,
    pub daemon_reachable: bool,
    pub port: u16,
    pub warnings: Vec<String>,
}

/// Formats `DoctorReport` for human consumption.
#[must_use]
pub fn format_doctor_human(report: &DoctorReport) -> String {
    let tmux_str = report.tmux_version.as_deref().unwrap_or("not found");
    let linger_str = match report.linger_enabled {
        Some(true) => "enabled",
        Some(false) => "disabled (sessions may stop on logout)",
        None => "unknown",
    };
    let mut out = format!(
        "Cockpit Doctor — cockpitd {} ({})\n\
         - tmux: {} ({})\n\
         - systemd --user: {}\n\
         - user linger: {}\n\
         - XDG_RUNTIME_DIR: {}\n\
         - daemon (127.0.0.1:{}): {}\n",
        report.version,
        report.git_sha,
        tmux_str,
        if report.tmux_supported {
            "ok"
        } else {
            "requires >= 3.2"
        },
        if report.systemd_user_available {
            "available"
        } else {
            "unavailable (foreground 'cockpitd serve' fallback)"
        },
        linger_str,
        if report.xdg_runtime_dir_set {
            "set"
        } else {
            "unset"
        },
        report.port,
        if report.daemon_reachable {
            "running"
        } else {
            "not running"
        },
    );
    for w in &report.warnings {
        out.push_str("  warning: ");
        out.push_str(w);
        out.push('\n');
    }
    out
}

/// Machine-readable output for `cockpitd service status --json`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ServiceStatusReport {
    pub active: bool,
    pub active_state: String,
    pub enabled_state: String,
    pub unit_exists: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_owned()).collect()
    }

    #[test]
    fn parses_default_and_serve_ports() {
        assert_eq!(
            parse_args(s(&[]), None),
            Ok(CliCommand::Serve { port: 7000 })
        );
        assert_eq!(
            parse_args(s(&[]), Some("7123")),
            Ok(CliCommand::Serve { port: 7123 })
        );
        assert_eq!(
            parse_args(s(&["--port", "7200"]), None),
            Ok(CliCommand::Serve { port: 7200 })
        );
        assert_eq!(
            parse_args(s(&["--port=7300"]), None),
            Ok(CliCommand::Serve { port: 7300 })
        );
        assert_eq!(
            parse_args(s(&["serve", "--port", "7400"]), None),
            Ok(CliCommand::Serve { port: 7400 })
        );
    }

    #[test]
    fn parses_help_version_and_subcommands() {
        assert_eq!(parse_args(s(&["--help"]), None), Ok(CliCommand::Help));
        assert_eq!(parse_args(s(&["-h"]), None), Ok(CliCommand::Help));
        assert_eq!(parse_args(s(&["help"]), None), Ok(CliCommand::Help));
        assert_eq!(parse_args(s(&["--version"]), None), Ok(CliCommand::Version));
        assert_eq!(parse_args(s(&["-V"]), None), Ok(CliCommand::Version));
        assert_eq!(
            parse_args(s(&["doctor", "--json", "--port=7010"]), None),
            Ok(CliCommand::Doctor {
                port: 7010,
                json: true
            })
        );
        assert_eq!(
            parse_args(s(&["status", "--json"]), None),
            Ok(CliCommand::Status {
                port: 7000,
                json: true
            })
        );
        assert_eq!(
            parse_args(s(&["open", "--port", "7005"]), None),
            Ok(CliCommand::Open { port: 7005 })
        );
        assert_eq!(
            parse_args(s(&["service", "install", "--port=7002"]), None),
            Ok(CliCommand::ServiceInstall { port: 7002 })
        );
        assert_eq!(
            parse_args(s(&["service", "uninstall"]), None),
            Ok(CliCommand::ServiceUninstall)
        );
        assert_eq!(
            parse_args(s(&["service", "status", "--json"]), None),
            Ok(CliCommand::ServiceStatus { json: true })
        );
        assert_eq!(
            parse_args(s(&["service", "--help"]), None),
            Ok(CliCommand::Help)
        );
        assert_eq!(
            parse_args(
                s(&[
                    "acp-shim",
                    "--socket",
                    "/tmp/a.sock",
                    "--cwd=/work",
                    "--",
                    "agy",
                    "--acp"
                ]),
                None
            ),
            Ok(CliCommand::AcpShim {
                socket: PathBuf::from("/tmp/a.sock"),
                cwd: PathBuf::from("/work"),
                command: "agy".to_owned(),
                args: s(&["--acp"]),
            })
        );
    }

    #[test]
    fn rejects_invalid_flags_and_subcommands_with_exit_usage() {
        for bad in [
            s(&["--unknown"]),
            s(&["bogus"]),
            s(&["--port"]),
            s(&["--port=abc"]),
            s(&["serve", "--json"]),
            s(&["service"]),
            s(&["service", "bogus"]),
            s(&["acp-shim", "--cwd", "/work", "--", "agy"]),
            s(&["acp-shim", "--socket", "/tmp/a.sock", "--", "agy"]),
            s(&["acp-shim", "--socket", "/tmp/a.sock", "--cwd", "/work"]),
            s(&[
                "acp-shim",
                "--socket",
                "/tmp/a.sock",
                "--cwd",
                "/work",
                "--",
            ]),
            s(&["acp-shim", "--bogus", "x"]),
        ] {
            let err = parse_args(bad, None).err();
            assert_eq!(err.map(|e| e.exit_code), Some(EXIT_USAGE));
        }
        assert_eq!(
            resolve_default_port(Some("bad")).err().map(|e| e.exit_code),
            Some(EXIT_USAGE)
        );
    }

    #[test]
    fn parses_tmux_versions_accurately() {
        assert_eq!(parse_tmux_version("tmux 3.4\n"), Some((3, 4)));
        assert_eq!(parse_tmux_version("tmux 3.2a"), Some((3, 2)));
        assert_eq!(parse_tmux_version("tmux 3.1c"), Some((3, 1)));
        assert_eq!(parse_tmux_version("tmux next-3.5"), Some((3, 5)));
        assert_eq!(parse_tmux_version("tmux 4.0"), Some((4, 0)));
        assert_eq!(parse_tmux_version("tmux bad"), None);
        assert_eq!(parse_tmux_version("screen 4.9"), None);

        assert!(is_tmux_supported((3, 2)));
        assert!(is_tmux_supported((3, 4)));
        assert!(is_tmux_supported((4, 0)));
        assert!(!is_tmux_supported((3, 1)));
        assert!(!is_tmux_supported((2, 9)));
    }

    #[test]
    fn renders_escaped_systemd_unit_and_desktop_entry() {
        assert_eq!(escape_systemd_value(r#"/bin:"a%b\c"#), r#"/bin:\"a%%b\\c"#);
        let unit =
            render_systemd_unit("/home/u/.local/bin/cockpitd", 7000, "/usr/bin:/home/u/%bin");
        assert!(unit.contains("ExecStart=\"/home/u/.local/bin/cockpitd\" serve --port 7000"));
        assert!(unit.contains("Environment=\"PATH=/usr/bin:/home/u/%%bin\""));
        assert!(unit.contains("KillMode=process"));
        assert!(unit.contains("EnvironmentFile=-%E/cockpit/lan.env"));
        assert!(unit.contains("EnvironmentFile=-%E/cockpit/env"));
        assert!(!unit.contains("%h/.config/"));

        let desktop = render_desktop_entry("/home/u/.local/bin/cockpitd", 7000);
        assert!(desktop.contains("Exec=\"/home/u/.local/bin/cockpitd\" open --port 7000"));
        assert!(desktop.contains("Icon=cockpit"));
    }

    #[test]
    fn parses_http_json_body_and_formats_reports() {
        let ok_resp =
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"status\":\"ok\"}";
        assert_eq!(
            parse_http_json_body(ok_resp),
            Ok(&b"{\"status\":\"ok\"}"[..])
        );

        let err_resp = b"HTTP/1.1 500 Internal Server Error\r\n\r\nfail";
        assert!(parse_http_json_body(err_resp).is_err());
        assert!(parse_http_json_body(b"garbage").is_err());

        let report = DoctorReport {
            ok: true,
            version: "0.31.0".to_owned(),
            git_sha: "abc1234".to_owned(),
            tmux_installed: true,
            tmux_version: Some("tmux 3.4".to_owned()),
            tmux_supported: true,
            systemd_user_available: true,
            linger_enabled: Some(false),
            xdg_runtime_dir_set: true,
            daemon_reachable: true,
            port: 7000,
            warnings: vec!["Run loginctl enable-linger".to_owned()],
        };
        let human = format_doctor_human(&report);
        assert!(human.contains("tmux 3.4 (ok)"));
        assert!(human.contains("disabled"));
        assert!(human.contains("warning: Run loginctl enable-linger"));
        assert!(help_text().contains("ctl <spawn|send|status|read|stop>"));
        assert!(!help_text().is_empty());
        assert!(version_text().starts_with("cockpitd "));
        assert!(COCKPIT_ICON_SVG.contains("<svg"));
    }

    #[test]
    fn parses_ctl_subcommands_and_rejects_invalid_combinations() {
        assert_eq!(
            parse_args(
                s(&[
                    "ctl",
                    "spawn",
                    "--profile",
                    "gcli",
                    "--name=sub",
                    "--cwd",
                    "/work",
                    "--prompt",
                    "hello",
                    "--wait",
                    "--socket=/tmp/cap.sock"
                ]),
                None
            ),
            Ok(CliCommand::Ctl(CtlCommand::Spawn {
                socket: Some(PathBuf::from("/tmp/cap.sock")),
                profile: "gcli".to_owned(),
                name: Some("sub".to_owned()),
                cwd: Some("/work".to_owned()),
                prompt: Some("hello".to_owned()),
                stdin: false,
                wait: true,
            }))
        );
        assert_eq!(
            parse_args(
                s(&["ctl", "send", "h1", "--stdin", "--socket", "/tmp/c.sock"]),
                None
            ),
            Ok(CliCommand::Ctl(CtlCommand::Send {
                socket: Some(PathBuf::from("/tmp/c.sock")),
                handle: "h1".to_owned(),
                prompt: None,
                stdin: true,
            }))
        );
        assert_eq!(
            parse_args(s(&["ctl", "status", "h1"]), None),
            Ok(CliCommand::Ctl(CtlCommand::Status {
                socket: None,
                handle: "h1".to_owned(),
            }))
        );
        assert_eq!(
            parse_args(
                s(&["ctl", "read", "h1", "--tail", "20", "--after-seq=5"]),
                None
            ),
            Ok(CliCommand::Ctl(CtlCommand::Read {
                socket: None,
                handle: "h1".to_owned(),
                tail: Some(20),
                after_seq: Some(5),
            }))
        );
        assert_eq!(
            parse_args(s(&["ctl", "stop", "h1"]), None),
            Ok(CliCommand::Ctl(CtlCommand::Stop {
                socket: None,
                handle: "h1".to_owned(),
            }))
        );
        assert_eq!(
            parse_args(s(&["ctl", "--help"]), None),
            Ok(CliCommand::Help)
        );

        for bad in [
            s(&["ctl"]),
            s(&["ctl", "bogus"]),
            s(&["ctl", "spawn"]),
            s(&["ctl", "spawn", "--profile", "p", "--prompt", "a", "--stdin"]),
            s(&["ctl", "send", "h1"]),
            s(&["ctl", "send", "h1", "--prompt", "a", "--stdin"]),
            s(&["ctl", "send", "--prompt", "a"]),
            s(&["ctl", "status"]),
            s(&["ctl", "stop"]),
            s(&["ctl", "read"]),
            s(&["ctl", "read", "h1", "--tail", "nope"]),
            s(&["ctl", "read", "h1", "--after-seq=nope"]),
        ] {
            assert_eq!(
                parse_args(bad, None).err().map(|e| e.exit_code),
                Some(EXIT_USAGE)
            );
        }
    }
}
