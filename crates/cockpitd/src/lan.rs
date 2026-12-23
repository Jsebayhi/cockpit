//! Home LAN HTTPS listener, Local-CA/self-signed TLS certificate generation,
//! pairing token management, and Gateway-MAC auto-teardown watchdog.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use cockpit_ingress::{IngressMode, MacAddress};
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use rcgen::{CertificateParams, DnType, KeyPair, SanType};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

/// Validated Home LAN HTTPS configuration.
#[derive(Debug, Clone)]
pub struct LanConfig {
    pub lan_ip: IpAddr,
    pub lan_port: u16,
    pub gateway_mac: MacAddress,
}

impl LanConfig {
    /// Loads optional Home LAN HTTPS config from environment variables.
    /// Returns `Ok(None)` when `COCKPIT_LAN_ENABLED` is not `"1"` / `"true"`.
    pub fn from_env() -> Result<Option<Self>, Box<dyn std::error::Error>> {
        let enabled = std::env::var("COCKPIT_LAN_ENABLED").ok().is_some_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
        });
        if !enabled {
            return Ok(None);
        }
        let lan_ip_str = std::env::var("COCKPIT_LAN_IP")
            .map_err(|_| "COCKPIT_LAN_ENABLED=1 requires COCKPIT_LAN_IP")?;
        let lan_port: u16 = std::env::var("COCKPIT_LAN_PORT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(7443);
        let preview_port = lan_port
            .checked_add(1)
            .ok_or("port overflow computing LAN preview port")?;
        let gateway_mac_str = std::env::var("COCKPIT_GATEWAY_MAC")
            .map_err(|_| "COCKPIT_LAN_ENABLED=1 requires COCKPIT_GATEWAY_MAC")?;

        // Enforce ADR 001 invariants via `cockpit-ingress`.
        let mode =
            IngressMode::home_lan_tls(&lan_ip_str, lan_port, preview_port, &gateway_mac_str)?;
        let IngressMode::HomeLanTls {
            bind_ip,
            control_port,
            pinned_gateway_mac,
            ..
        } = mode
        else {
            return Err("unexpected ingress mode variant".into());
        };

        Ok(Some(Self {
            lan_ip: bind_ip.get(),
            lan_port: control_port.get(),
            gateway_mac: pinned_gateway_mac,
        }))
    }

    #[must_use]
    pub fn url(&self) -> String {
        format!("https://{}:{}", self.lan_ip, self.lan_port)
    }
}

/// Writes a secret file atomically with `0600` permissions from creation (zero `0644` race window).
fn write_secret_file(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

/// Pure parser for Linux `/proc/net/route` + `/proc/net/arp` to resolve the lowest-metric
/// default gateway's MAC address (matching both gateway IP and interface with `ATF_COM` set).
#[must_use]
pub fn parse_default_gateway_mac(route_contents: &str, arp_contents: &str) -> Option<MacAddress> {
    let mut best_route: Option<(u32, String, String)> = None; // (metric, iface, gw_ip)
    for line in route_contents.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        let (Some(&iface), Some(&dest), Some(&gw_hex), Some(&flags_hex), Some(&metric_str)) = (
            cols.first(),
            cols.get(1),
            cols.get(2),
            cols.get(3),
            cols.get(6),
        ) else {
            continue;
        };
        if dest != "00000000" {
            continue;
        }
        let Ok(flags) = u32::from_str_radix(flags_hex, 16) else {
            continue;
        };
        // RTF_UP (0x1) | RTF_GATEWAY (0x2)
        if flags & 0x3 != 0x3 {
            continue;
        }
        let Ok(raw_gw) = u32::from_str_radix(gw_hex, 16) else {
            continue;
        };
        let metric = metric_str.parse::<u32>().unwrap_or(u32::MAX);
        let gw_ip = Ipv4Addr::from(raw_gw.to_le_bytes()).to_string();
        if best_route
            .as_ref()
            .is_none_or(|(best_m, _, _)| metric < *best_m)
        {
            best_route = Some((metric, iface.to_owned(), gw_ip));
        }
    }

    let (_, gw_iface, gw_ip) = best_route?;
    for line in arp_contents.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        let (Some(&ip), Some(&flags_hex), Some(&mac_str), Some(&dev)) =
            (cols.first(), cols.get(2), cols.get(3), cols.get(5))
        else {
            continue;
        };
        if ip != gw_ip || dev != gw_iface {
            continue;
        }
        let clean_flags = flags_hex.trim_start_matches("0x").trim_start_matches("0X");
        let Ok(arp_flags) = u32::from_str_radix(clean_flags, 16) else {
            continue;
        };
        // ATF_COM (0x2) indicates a completed ARP entry.
        if arp_flags & 0x2 == 0 {
            continue;
        }
        if let Ok(mac) = MacAddress::from_str(mac_str) {
            return Some(mac);
        }
    }
    None
}

/// Detects the current default gateway router MAC address from `/proc/net/{route,arp}`.
#[must_use]
pub fn detect_default_gateway_mac() -> Option<MacAddress> {
    let route = fs::read_to_string("/proc/net/route").ok()?;
    let arp = fs::read_to_string("/proc/net/arp").ok()?;
    parse_default_gateway_mac(&route, &arp)
}

/// Detects the host's primary outbound private LAN IPv4 address using a non-transmitting UDP connect.
#[must_use]
pub fn detect_primary_lan_ip() -> Option<IpAddr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    let ip = sock.local_addr().ok()?.ip();
    if cockpit_ingress::PrivateLanIp::new(ip).is_ok() {
        Some(ip)
    } else {
        None
    }
}

/// Persists `lan.env` atomically with `0600` permissions.
pub fn write_lan_env(cfg: &LanConfig) -> Result<(), Box<dyn std::error::Error>> {
    let dir = crate::paths::ensure_cockpit_config_dir()?;
    let content = format!(
        "COCKPIT_LAN_ENABLED=1\nCOCKPIT_LAN_IP={}\nCOCKPIT_LAN_PORT={}\nCOCKPIT_GATEWAY_MAC={}\n",
        cfg.lan_ip, cfg.lan_port, cfg.gateway_mac
    );
    write_secret_file(&dir.join("lan.env"), content.as_bytes())?;
    Ok(())
}

/// Removes `lan.env` if present.
pub fn remove_lan_env() {
    if let Some(dir) = crate::paths::cockpit_config_dir() {
        let _ = fs::remove_file(dir.join("lan.env"));
    }
}

/// 256 short, unambiguous lowercase words for default 3-word LAN passphrases (24 bits CSPRNG).
const LAN_WORDS: [&str; 256] = [
    "acorn", "alder", "amber", "anchor", "apple", "apron", "arbor", "arrow", "aspen", "atlas",
    "attic", "audio", "augur", "azure", "bacon", "badge", "bagel", "baker", "bamboo", "banjo",
    "barge", "basil", "basin", "batch", "beach", "beard", "beaver", "beech", "berry", "bevel",
    "birch", "bison", "blade", "blank", "blaze", "blend", "blink", "block", "bloom", "board",
    "boast", "bonus", "boost", "booth", "boxer", "brace", "braid", "brain", "brake", "brand",
    "brass", "brave", "bread", "brick", "bride", "brief", "brine", "brisk", "broad", "brook",
    "broom", "brown", "brush", "buddy", "build", "cabin", "cable", "cache", "cadet", "camel",
    "canal", "candy", "canoe", "caper", "cargo", "carol", "carry", "carve", "cedar", "cello",
    "chafe", "chain", "chair", "chalk", "champ", "chant", "charm", "chart", "chase", "cheap",
    "check", "cheek", "chess", "chest", "chick", "chief", "child", "chili", "chill", "chime",
    "china", "chirp", "chord", "chore", "cider", "cigar", "cinch", "civic", "claim", "clamp",
    "clang", "clasp", "class", "clean", "clear", "clerk", "click", "cliff", "climb", "cling",
    "cloak", "clock", "clone", "close", "cloth", "cloud", "clove", "clown", "coach", "coast",
    "cobra", "cocoa", "comet", "comic", "coral", "couch", "cough", "could", "count", "court",
    "cover", "craft", "crane", "crash", "crate", "crave", "crawl", "craze", "creak", "cream",
    "creek", "creep", "crest", "crisp", "crook", "cross", "crowd", "crown", "crude", "cruel",
    "crumb", "crush", "crust", "cubic", "curry", "curve", "cycle", "daisy", "dance", "datum",
    "dealt", "debut", "decoy", "delta", "dense", "depot", "depth", "derby", "desk", "dial",
    "diary", "digit", "diner", "disco", "ditch", "diver", "dodge", "donor", "donut", "doubt",
    "dough", "draft", "drain", "drake", "drama", "drank", "drape", "drawn", "dream", "dress",
    "drift", "drill", "drink", "drive", "drone", "drove", "eager", "eagle", "early", "earth",
    "easel", "ebony", "edict", "eight", "elbow", "elder", "elect", "elite", "ember", "empty",
    "enact", "ended", "enter", "entry", "envoy", "equal", "equip", "erase", "erect", "error",
    "essay", "ether", "event", "every", "exact", "exile", "extra", "fable", "facet", "faint",
    "faith", "false", "fancy", "feast", "fence", "ferry", "fetch", "fever", "fiber", "field",
    "fifth", "fifty", "fight", "final", "finch", "orbit",
];

/// Generates a random 3-word `-`-separated LAN passphrase (e.g. `amber-cedar-orbit`).
#[must_use]
pub fn generate_lan_passphrase() -> String {
    let uuid = Uuid::new_v4();
    let bytes = uuid.as_bytes();
    let w1 = bytes
        .first()
        .and_then(|&b| LAN_WORDS.get(usize::from(b)))
        .copied()
        .unwrap_or("amber");
    let w2 = bytes
        .get(1)
        .and_then(|&b| LAN_WORDS.get(usize::from(b)))
        .copied()
        .unwrap_or("cedar");
    let w3 = bytes
        .get(2)
        .and_then(|&b| LAN_WORDS.get(usize::from(b)))
        .copied()
        .unwrap_or("orbit");
    format!("{w1}-{w2}-{w3}")
}

/// Validates a custom or generated LAN pairing password (8..=128 cookie-safe ASCII chars).
#[must_use]
pub fn is_valid_lan_password(pw: &str) -> bool {
    let trimmed = pw.trim();
    (8..=128).contains(&trimmed.len())
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Returns `true` if `s` is a legacy 64-char hex pairing token from pre-v0.30.2.
#[must_use]
pub fn is_legacy_hex_token(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Ensures a `0600`-protected LAN pairing password exists in `state_dir/lan-token`.
/// Automatically migrates legacy 64-char hex tokens to a 3-word passphrase.
pub fn ensure_lan_pairing_token(state_dir: &Path) -> Result<String, Box<dyn std::error::Error>> {
    fs::create_dir_all(state_dir)?;
    let path = state_dir.join("lan-token");
    if let Ok(existing) = fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if is_valid_lan_password(trimmed) && !is_legacy_hex_token(trimmed) {
            return Ok(trimmed.to_owned());
        }
    }
    let passphrase = generate_lan_passphrase();
    write_secret_file(&path, format!("{passphrase}\n").as_bytes())?;
    Ok(passphrase)
}

/// Updates `state_dir/lan-token` to a validated custom password or a newly rolled 3-word passphrase.
pub fn set_lan_pairing_password(state_dir: &Path, custom: Option<&str>) -> Result<String, String> {
    fs::create_dir_all(state_dir).map_err(|e| format!("failed to create state dir: {e}"))?;
    let next = match custom {
        Some(raw) => {
            let trimmed = raw.trim();
            if !is_valid_lan_password(trimmed) {
                return Err(
                    "LAN password must be 8–128 characters (letters, digits, '-', '_', '.')"
                        .to_owned(),
                );
            }
            trimmed.to_owned()
        }
        None => generate_lan_passphrase(),
    };
    write_secret_file(&state_dir.join("lan-token"), format!("{next}\n").as_bytes())
        .map_err(|e| format!("failed to save LAN password: {e}"))?;
    Ok(next)
}

/// Generates (or loads) a self-signed TLS certificate for `lan_ip` + `hostname` and builds a `TlsAcceptor`.
pub fn ensure_lan_tls_acceptor(
    tls_dir: &Path,
    lan_ip: IpAddr,
    hostname: &str,
) -> Result<TlsAcceptor, Box<dyn std::error::Error>> {
    fs::create_dir_all(tls_dir)?;
    let cert_der_path = tls_dir.join("server.crt.der");
    let key_der_path = tls_dir.join("server.key.der");
    let meta_path = tls_dir.join("san.txt");
    let expected_meta = format!("{lan_ip}|{hostname}");

    let (cert_bytes, key_bytes) = if fs::read_to_string(&meta_path).ok().as_deref()
        == Some(expected_meta.as_str())
        && cert_der_path.is_file()
        && key_der_path.is_file()
    {
        (fs::read(&cert_der_path)?, fs::read(&key_der_path)?)
    } else {
        let mut params = CertificateParams::default();
        params
            .distinguished_name
            .push(DnType::CommonName, "Cockpit Local LAN");
        params.subject_alt_names.push(SanType::IpAddress(lan_ip));
        if let Ok(dns) = hostname.try_into() {
            params.subject_alt_names.push(SanType::DnsName(dns));
        }
        if let Ok(local_dns) = format!("{hostname}.local").try_into() {
            params.subject_alt_names.push(SanType::DnsName(local_dns));
        }
        let key_pair = KeyPair::generate()?;
        let cert = params.self_signed(&key_pair)?;
        let c_der = cert.der().to_vec();
        let k_der = key_pair.serialize_der();

        fs::write(&cert_der_path, &c_der)?;
        write_secret_file(&key_der_path, &k_der)?;
        fs::write(tls_dir.join("server.crt.pem"), cert.pem())?;
        fs::write(&meta_path, &expected_meta)?;
        (c_der, k_der)
    };

    let cert_chain = vec![CertificateDer::from(cert_bytes)];
    let private_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_bytes));

    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server_config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(cert_chain, private_key)?;

    Ok(TlsAcceptor::from(Arc::new(server_config)))
}

/// Runs the Home LAN HTTPS server until either `shutdown_rx` fires or the Gateway-MAC watchdog
/// detects the host has left the pinned home router. Actively tears down existing connections.
pub async fn serve_lan_https(
    cfg: LanConfig,
    acceptor: TlsAcceptor,
    router: Router,
    lan_active: Arc<AtomicBool>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    // Initial Gateway-MAC verification before binding.
    match detect_default_gateway_mac() {
        Some(actual) if actual == cfg.gateway_mac => {}
        actual => {
            tracing::warn!(
                expected = %cfg.gateway_mac,
                actual = ?actual,
                "Home LAN HTTPS disabled: current default gateway MAC does not match pinned home router"
            );
            lan_active.store(false, Ordering::SeqCst);
            return;
        }
    }

    let addr = SocketAddr::new(cfg.lan_ip, cfg.lan_port);
    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(err) => {
            tracing::error!("Failed to bind Home LAN HTTPS listener on {addr}: {err}");
            lan_active.store(false, Ordering::SeqCst);
            return;
        }
    };
    lan_active.store(true, Ordering::SeqCst);
    tracing::info!(
        "cockpitd Home LAN HTTPS listening on https://{addr} (pinned gateway MAC: {})",
        cfg.gateway_mac
    );

    let (conn_cancel_tx, conn_cancel_rx) = watch::channel(false);
    let mut mac_check = tokio::time::interval(Duration::from_secs(30));
    mac_check.tick().await; // consume immediate first tick
    let mut consecutive_misses: u8 = 0;

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                tracing::info!("Home LAN HTTPS listener shutting down");
                break;
            }
            _ = mac_check.tick() => {
                match detect_default_gateway_mac() {
                    Some(actual) if actual == cfg.gateway_mac => {
                        consecutive_misses = 0;
                    }
                    actual => {
                        consecutive_misses = consecutive_misses.saturating_add(1);
                        if consecutive_misses >= 2 {
                            tracing::warn!(
                                expected = %cfg.gateway_mac,
                                actual = ?actual,
                                "Gateway MAC mismatch confirmed — auto-tearing down Home LAN HTTPS listener and active connections"
                            );
                            break;
                        }
                        tracing::warn!(
                            expected = %cfg.gateway_mac,
                            actual = ?actual,
                            "Gateway MAC check missed once; re-checking before teardown"
                        );
                    }
                }
            }
            accepted = listener.accept() => {
                let Ok((stream, _peer)) = accepted else {
                    continue;
                };
                let acceptor = acceptor.clone();
                let svc = router.clone();
                let mut cancel = conn_cancel_rx.clone();
                tokio::spawn(async move {
                    let Ok(tls_stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    let io = TokioIo::new(tls_stream);
                    let hyper_svc = TowerToHyperService::new(svc);
                    let conn = hyper::server::conn::http1::Builder::new()
                        .serve_connection(io, hyper_svc)
                        .with_upgrades();
                    tokio::pin!(conn);
                    tokio::select! {
                        _ = conn.as_mut() => {}
                        _ = cancel.changed() => {
                            conn.as_mut().graceful_shutdown();
                            let _ = tokio::time::timeout(Duration::from_secs(2), conn).await;
                        }
                    }
                });
            }
        }
    }

    lan_active.store(false, Ordering::SeqCst);
    let _ = conn_cancel_tx.send(true);
}
