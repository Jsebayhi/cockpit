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

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::Router;
use cockpit_ingress::{IngressMode, MacAddress};
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use rcgen::{CertificateParams, DnType, KeyPair, SanType};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};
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

/// Writes a secret file atomically via a `0600` temp file + `fs::rename` (zero `0644` race window).
fn write_secret_file(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let tmp_name = format!(
        "{}.tmp-{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("secret"),
        Uuid::new_v4().simple()
    );
    let tmp_path = path.with_file_name(tmp_name);
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> Result<(), std::io::Error> {
        let mut f = opts.open(&tmp_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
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
        let gw_ip = Ipv4Addr::from(raw_gw.to_ne_bytes()).to_string();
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

/// Persisted write-only Home LAN auth credentials (`lan-auth.json`, mode `0600`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanAuthCredentials {
    pub password_hash: String,
    pub session_secret: String,
}

/// Validates a user-defined Home LAN password (8..=128 non-control characters).
#[must_use]
pub fn is_valid_lan_password(pw: &str) -> bool {
    let trimmed = pw.trim();
    (8..=128).contains(&trimmed.len()) && !trimmed.bytes().any(|b| b.is_ascii_control())
}

/// Hashes a Home LAN password with Argon2id and a 16-byte OS CSPRNG salt.
pub fn hash_lan_password(password: &str) -> Result<String, String> {
    let salt_uuid = Uuid::new_v4();
    let salt = SaltString::encode_b64(salt_uuid.as_bytes())
        .map_err(|e| format!("failed to encode Argon2 salt: {e}"))?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| format!("failed to hash LAN password: {e}"))
}

/// Verifies a candidate Home LAN password against an Argon2id PHC hash string.
#[must_use]
pub fn verify_lan_password(password: &str, password_hash: &str) -> bool {
    PasswordHash::new(password_hash).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

/// Signs a stateless `__Host-cockpit_lan` cookie value (`<expires_unix>.<blake3_mac>`).
#[must_use]
pub fn sign_lan_session_cookie(session_secret: &str, expires_unix: u64) -> String {
    let key = blake3::hash(session_secret.as_bytes());
    let mac = blake3::keyed_hash(key.as_bytes(), expires_unix.to_string().as_bytes()).to_hex();
    format!("{expires_unix}.{mac}")
}

/// Verifies a `__Host-cockpit_lan` cookie value against `session_secret` and `now_unix`.
#[must_use]
pub fn verify_lan_session_cookie(session_secret: &str, cookie_val: &str, now_unix: u64) -> bool {
    let trimmed = cookie_val.trim();
    let Some((exp_str, _)) = trimmed.split_once('.') else {
        return false;
    };
    let Ok(expires_unix) = exp_str.parse::<u64>() else {
        return false;
    };
    if expires_unix <= now_unix {
        return false;
    }
    let expected = sign_lan_session_cookie(session_secret, expires_unix);
    let a = expected.as_bytes();
    let b = trimmed.as_bytes();
    let max_len = a.len().max(b.len());
    let mut diff = usize::from(a.len() != b.len());
    for i in 0..max_len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

/// Loads persisted Home LAN credentials from `state_dir/lan-auth.json`, if present and valid.
#[must_use]
pub fn load_lan_auth(state_dir: &Path) -> Option<LanAuthCredentials> {
    let raw = fs::read_to_string(state_dir.join("lan-auth.json")).ok()?;
    let creds: LanAuthCredentials = serde_json::from_str(&raw).ok()?;
    if creds.password_hash.is_empty() || creds.session_secret.len() < 32 {
        return None;
    }
    Some(creds)
}

/// Validates, hashes (Argon2id), and persists a user-defined LAN password to `state_dir/lan-auth.json` (`0600`),
/// rotating `session_secret` so previously paired devices must re-authenticate.
pub fn save_lan_password(state_dir: &Path, password: &str) -> Result<LanAuthCredentials, String> {
    let trimmed = password.trim();
    if !is_valid_lan_password(trimmed) {
        return Err("LAN password must be 8–128 characters without control characters".to_owned());
    }
    fs::create_dir_all(state_dir).map_err(|e| format!("failed to create state dir: {e}"))?;
    let password_hash = hash_lan_password(trimmed)?;
    let session_secret = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let creds = LanAuthCredentials {
        password_hash,
        session_secret,
    };
    let json = serde_json::to_string_pretty(&creds)
        .map_err(|e| format!("failed to serialize LAN auth: {e}"))?;
    write_secret_file(
        &state_dir.join("lan-auth.json"),
        format!("{json}\n").as_bytes(),
    )
    .map_err(|e| format!("failed to save LAN password: {e}"))?;
    let _ = fs::remove_file(state_dir.join("lan-token"));
    Ok(creds)
}

/// Generates (or loads) a self-signed TLS certificate for `lan_ip` + `hostname` and builds a `TlsAcceptor`.
pub fn ensure_lan_tls_acceptor(
    tls_dir: &Path,
    lan_ip: IpAddr,
    hostname: &str,
) -> Result<TlsAcceptor, Box<dyn std::error::Error>> {
    fs::create_dir_all(tls_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(tls_dir, fs::Permissions::from_mode(0o700))?;
    }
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

/// Peer IP address injected per accepted Home LAN TLS connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanPeerIp(pub IpAddr);

struct PerIpConnGuard {
    ip: IpAddr,
    counts: Arc<std::sync::Mutex<std::collections::HashMap<IpAddr, usize>>>,
}

impl PerIpConnGuard {
    fn try_acquire(
        ip: IpAddr,
        counts: Arc<std::sync::Mutex<std::collections::HashMap<IpAddr, usize>>>,
        max_per_ip: usize,
    ) -> Option<Self> {
        let mut guard = counts.lock().ok()?;
        let count = guard.entry(ip).or_insert(0);
        if *count >= max_per_ip {
            return None;
        }
        *count = count.saturating_add(1);
        Some(Self {
            ip,
            counts: Arc::clone(&counts),
        })
    }
}

impl Drop for PerIpConnGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.counts.lock() {
            if let Some(count) = guard.get_mut(&self.ip) {
                if *count <= 1 {
                    guard.remove(&self.ip);
                } else {
                    *count = count.saturating_sub(1);
                }
            }
        }
    }
}

/// Runs the Home LAN HTTPS server until either `shutdown_rx` fires or the Gateway-MAC watchdog
/// detects the host has left the pinned home router. Actively tears down existing connections
/// and increments `lan_session_epoch` so upgraded WebSockets/SSE streams close immediately.
pub async fn serve_lan_https(
    cfg: LanConfig,
    acceptor: TlsAcceptor,
    router: Router,
    lan_active: Arc<AtomicBool>,
    mut shutdown_rx: watch::Receiver<bool>,
    lan_session_epoch: watch::Sender<u64>,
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
    let conn_sem = Arc::new(tokio::sync::Semaphore::new(128));
    let per_ip_counts: Arc<std::sync::Mutex<std::collections::HashMap<IpAddr, usize>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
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
                let Ok((stream, peer)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                let Ok(permit) = Arc::clone(&conn_sem).try_acquire_owned() else {
                    drop(stream);
                    continue;
                };
                let Some(ip_guard) = PerIpConnGuard::try_acquire(peer.ip(), Arc::clone(&per_ip_counts), 16) else {
                    drop(permit);
                    drop(stream);
                    continue;
                };
                let acceptor = acceptor.clone();
                let svc = router.clone().layer(axum::Extension(LanPeerIp(peer.ip())));
                let mut cancel = conn_cancel_rx.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let _ip_guard = ip_guard;
                    let tls_stream = tokio::select! {
                        res = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)) => {
                            match res {
                                Ok(Ok(s)) => s,
                                _ => return,
                            }
                        }
                        _ = cancel.changed() => return,
                    };
                    let io = TokioIo::new(tls_stream);
                    let hyper_svc = TowerToHyperService::new(svc);
                    let mut builder = hyper::server::conn::http1::Builder::new();
                    builder
                        .timer(hyper_util::rt::TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(15));
                    let conn = builder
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
    lan_session_epoch.send_modify(|epoch| *epoch = epoch.wrapping_add(1));
}
