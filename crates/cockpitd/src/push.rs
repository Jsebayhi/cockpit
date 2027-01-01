//! Native Web Push (RFC 8291 `aes128gcm` + RFC 8292 VAPID ES256) for background PWA alerts.

use std::fs;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD as B64_URL};
use base64::Engine as _;
use cockpit_acp::PermissionOptionView;
use cockpit_core::{AttentionState, SessionId};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM};
use ring::agreement;
use ring::hkdf::{KeyType, Salt, HKDF_SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use rustls::RootCertStore;
use rustls_pki_types::{CertificateDer, ServerName};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio_rustls::TlsConnector;
use uuid::Uuid;

const MAX_SUBSCRIPTIONS: usize = 20;
const MAX_PLAINTEXT_BYTES: usize = 4079;
const PUSH_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CONCURRENT_PUSHES: usize = 4;

static PUSH_TLS_CONNECTOR: OnceLock<Result<TlsConnector, String>> = OnceLock::new();
static PUSH_SEMAPHORE: OnceLock<Semaphore> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushKeys {
    pub p256dh: String,
    pub auth: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushSubscription {
    pub endpoint: String,
    pub keys: PushKeys,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredVapid {
    pkcs8_b64: String,
}

#[derive(Debug)]
pub struct PushStore {
    subs_path: PathBuf,
    pkcs8: Vec<u8>,
    public_key_b64: String,
    subscriptions: Vec<PushSubscription>,
}

struct LenKeyType(usize);
impl KeyType for LenKeyType {
    fn len(&self) -> usize {
        self.0
    }
}

impl PushStore {
    /// Loads or generates the VAPID keypair and loads existing push subscriptions.
    #[must_use]
    pub fn load(state_dir: PathBuf) -> Self {
        let vapid_path = state_dir.join("vapid.json");
        let subs_path = state_dir.join("push_subscriptions.json");
        let pkcs8 = load_or_generate_vapid(&vapid_path);
        let public_key_b64 = EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            &pkcs8,
            &SystemRandom::new(),
        )
        .map(|kp| B64_URL.encode(kp.public_key().as_ref()))
        .unwrap_or_default();

        let subscriptions = load_json_or_backup(&subs_path);

        Self {
            subs_path,
            pkcs8,
            public_key_b64,
            subscriptions,
        }
    }

    #[must_use]
    pub fn public_key_b64url(&self) -> &str {
        &self.public_key_b64
    }

    #[must_use]
    pub fn subscribed_count(&self) -> usize {
        self.subscriptions.len()
    }

    pub fn subscribe(&mut self, sub: PushSubscription) -> Result<(), String> {
        validate_subscription(&sub)?;
        let mut staged = self.subscriptions.clone();
        staged.retain(|s| s.endpoint != sub.endpoint);
        staged.insert(0, sub);
        if staged.len() > MAX_SUBSCRIPTIONS {
            staged.truncate(MAX_SUBSCRIPTIONS);
        }
        save_json_private(&self.subs_path, &staged)
            .map_err(|e| format!("failed to persist push subscriptions: {e}"))?;
        self.subscriptions = staged;
        Ok(())
    }

    pub fn unsubscribe(&mut self, endpoint: &str) -> bool {
        let mut staged = self.subscriptions.clone();
        let before = staged.len();
        staged.retain(|s| s.endpoint != endpoint);
        if staged.len() != before && save_json_private(&self.subs_path, &staged).is_ok() {
            self.subscriptions = staged;
            return true;
        }
        false
    }

    fn snapshot(&self) -> (Vec<u8>, Vec<PushSubscription>) {
        (self.pkcs8.clone(), self.subscriptions.clone())
    }

    fn prune_endpoints(&mut self, gone: &[String]) -> usize {
        if gone.is_empty() {
            return 0;
        }
        let mut staged = self.subscriptions.clone();
        let before = staged.len();
        staged.retain(|s| !gone.contains(&s.endpoint));
        let pruned = before.saturating_sub(staged.len());
        if pruned > 0 && save_json_private(&self.subs_path, &staged).is_ok() {
            self.subscriptions = staged;
            return pruned;
        }
        0
    }
}

fn backup_corrupt_file(path: &Path) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let backup = path.with_extension(format!("json.corrupt.{ts}"));
    let _ = fs::rename(path, &backup);
}

fn load_json_or_backup<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    let Ok(raw) = fs::read_to_string(path) else {
        return T::default();
    };
    match serde_json::from_str::<T>(&raw) {
        Ok(val) => val,
        Err(err) => {
            tracing::error!(path = %path.display(), error = %err, "corrupt JSON store; backing up");
            backup_corrupt_file(path);
            T::default()
        }
    }
}

fn load_or_generate_vapid(path: &Path) -> Vec<u8> {
    if let Ok(raw) = fs::read_to_string(path) {
        match serde_json::from_str::<StoredVapid>(&raw) {
            Ok(stored) => {
                if let Ok(bytes) = B64_URL.decode(stored.pkcs8_b64.as_bytes()) {
                    if EcdsaKeyPair::from_pkcs8(
                        &ECDSA_P256_SHA256_FIXED_SIGNING,
                        &bytes,
                        &SystemRandom::new(),
                    )
                    .is_ok()
                    {
                        return bytes;
                    }
                }
                tracing::error!(path = %path.display(), "invalid VAPID key bytes; backing up");
                backup_corrupt_file(path);
            }
            Err(err) => {
                tracing::error!(path = %path.display(), error = %err, "corrupt VAPID JSON; backing up");
                backup_corrupt_file(path);
            }
        }
    }
    let rng = SystemRandom::new();
    let doc = match EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng) {
        Ok(d) => d,
        Err(_) => return Vec::new(),
    };
    let bytes = doc.as_ref().to_vec();
    let _ = save_json_private(
        path,
        &StoredVapid {
            pkcs8_b64: B64_URL.encode(&bytes),
        },
    );
    bytes
}

pub(crate) fn save_json_private<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec_pretty(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let tmp_name = format!(
        "{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("store"),
        Uuid::new_v4()
    );
    let tmp = path.with_file_name(tmp_name);
    #[cfg(unix)]
    let write_res: io::Result<()> = {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&json).and_then(|()| f.sync_all())
    };
    #[cfg(not(unix))]
    let write_res: io::Result<()> = fs::write(&tmp, &json);
    if let Err(err) = write_res.and_then(|()| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct ParsedEndpoint {
    scheme_host_port: String,
    host: String,
    port: u16,
    path_and_query: String,
}

fn has_unsafe_url_chars(s: &str) -> bool {
    s.bytes()
        .any(|b| b <= 0x1f || b == 0x7f || b.is_ascii_whitespace() || b == b'#')
}

fn parse_https_endpoint(endpoint: &str) -> Result<ParsedEndpoint, String> {
    let trimmed = endpoint.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || has_unsafe_url_chars(trimmed) {
        return Err("push endpoint contains invalid characters or length".to_owned());
    }
    let rest = trimmed
        .strip_prefix("https://")
        .ok_or_else(|| "push endpoint must use https://".to_owned())?;
    let split_idx = rest.find(['/', '?']);
    let (authority, path_and_query) = match split_idx {
        Some(idx) => {
            let tail = &rest[idx..];
            if tail.starts_with('?') {
                (&rest[..idx], format!("/{tail}"))
            } else {
                (&rest[..idx], tail.to_owned())
            }
        }
        None => (rest, "/".to_owned()),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err("invalid push endpoint authority".to_owned());
    }
    let (host, port) = if authority.starts_with('[') {
        if let Some((h, p)) = authority.rsplit_once("]:") {
            let port_num = p
                .parse::<u16>()
                .map_err(|_| "invalid push endpoint port".to_owned())?;
            (format!("{h}]"), port_num)
        } else if authority.ends_with(']') {
            (authority.to_owned(), 443)
        } else {
            return Err("invalid IPv6 push endpoint host".to_owned());
        }
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port_num = p
            .parse::<u16>()
            .map_err(|_| "invalid push endpoint port".to_owned())?;
        (h.to_owned(), port_num)
    } else {
        (authority.to_owned(), 443)
    };
    if port != 443 {
        return Err("push endpoint must use port 443".to_owned());
    }
    let clean_host = host.trim_start_matches('[').trim_end_matches(']');
    if clean_host.is_empty() || clean_host.eq_ignore_ascii_case("localhost") {
        return Err("invalid push endpoint host".to_owned());
    }
    if let Ok(ip) = clean_host.parse::<IpAddr>() {
        if !is_public_ip(ip) {
            return Err("push endpoint must not target private or loopback IPs".to_owned());
        }
    }
    if !path_and_query.starts_with('/') {
        return Err("invalid push endpoint path".to_owned());
    }
    Ok(ParsedEndpoint {
        scheme_host_port: format!("https://{host}"),
        host: clean_host.to_owned(),
        port,
        path_and_query,
    })
}

fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            let is_cgnat = o[0] == 100 && (o[1] & 0xc0) == 64;
            let is_zero = o[0] == 0;
            let is_ietf_proto = o[0] == 192 && o[1] == 0 && o[2] == 0;
            let is_test_net_1 = o[0] == 192 && o[1] == 0 && o[2] == 2;
            let is_benchmark = o[0] == 198 && (o[1] == 18 || o[1] == 19);
            let is_test_net_2 = o[0] == 198 && o[1] == 51 && o[2] == 100;
            let is_test_net_3 = o[0] == 203 && o[1] == 0 && o[2] == 113;
            let is_reserved = o[0] >= 240;
            !v4.is_loopback()
                && !v4.is_private()
                && !v4.is_link_local()
                && !v4.is_unspecified()
                && !v4.is_multicast()
                && !v4.is_broadcast()
                && !is_cgnat
                && !is_zero
                && !is_ietf_proto
                && !is_test_net_1
                && !is_benchmark
                && !is_test_net_2
                && !is_test_net_3
                && !is_reserved
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped().or_else(|| v6.to_ipv4()) {
                return is_public_ip(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            let is_ula = (seg[0] & 0xfe00) == 0xfc00;
            let is_link_local = (seg[0] & 0xffc0) == 0xfe80;
            let is_site_local = (seg[0] & 0xffc0) == 0xfec0;
            let is_nat64 = seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0 && seg[3] == 0;
            let is_nat64_local = seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0x0001;
            let is_discard = seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0;
            let is_doc = seg[0] == 0x2001 && seg[1] == 0x0db8;
            !v6.is_loopback()
                && !v6.is_unspecified()
                && !v6.is_multicast()
                && !is_ula
                && !is_link_local
                && !is_site_local
                && !is_nat64
                && !is_nat64_local
                && !is_discard
                && !is_doc
        }
    }
}

pub fn validate_subscription(sub: &PushSubscription) -> Result<(), String> {
    parse_https_endpoint(&sub.endpoint)?;
    let p256 = B64_URL
        .decode(sub.keys.p256dh.trim().as_bytes())
        .map_err(|_| "invalid base64url p256dh key".to_owned())?;
    if p256.len() != 65 || p256.first() != Some(&0x04) {
        return Err("p256dh key must be a 65-byte uncompressed P-256 point".to_owned());
    }
    let auth = B64_URL
        .decode(sub.keys.auth.trim().as_bytes())
        .map_err(|_| "invalid base64url auth secret".to_owned())?;
    if auth.len() != 16 {
        return Err("auth secret must be 16 bytes".to_owned());
    }
    Ok(())
}

/// Builds an RFC 8292 VAPID `Authorization` header (`vapid t=<jwt>, k=<pub>`).
pub fn build_vapid_auth_header(
    pkcs8: &[u8],
    audience: &str,
    now_secs: u64,
) -> Result<String, String> {
    let rng = SystemRandom::new();
    let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8, &rng)
        .map_err(|_| "invalid VAPID keypair".to_owned())?;
    let header_b64 = B64_URL.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = serde_json::json!({
        "aud": audience,
        "exp": now_secs.saturating_add(43_200),
        "sub": "https://github.com/Jsebayhi/cockpit",
    });
    let claims_bytes = serde_json::to_vec(&claims).map_err(|e| format!("jwt encode error: {e}"))?;
    let claims_b64 = B64_URL.encode(&claims_bytes);
    let signing_input = format!("{header_b64}.{claims_b64}");
    let sig = kp
        .sign(&rng, signing_input.as_bytes())
        .map_err(|_| "vapid sign failed".to_owned())?;
    let sig_b64 = B64_URL.encode(sig.as_ref());
    let pub_b64 = B64_URL.encode(kp.public_key().as_ref());
    Ok(format!("vapid t={signing_input}.{sig_b64}, k={pub_b64}"))
}

/// Encrypts `plaintext` with RFC 8291 `aes128gcm` content encoding.
pub fn encrypt_aes128gcm(
    ua_public_65: &[u8],
    auth_16: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, String> {
    if ua_public_65.len() != 65 || ua_public_65.first() != Some(&0x04) || auth_16.len() != 16 {
        return Err("invalid subscription key lengths".to_owned());
    }
    if plaintext.len() > MAX_PLAINTEXT_BYTES {
        return Err("push payload exceeds RFC 8188 single-record limit".to_owned());
    }
    let rng = SystemRandom::new();
    let mut salt = [0_u8; 16];
    rng.fill(&mut salt)
        .map_err(|_| "rng failure for salt".to_owned())?;

    let eph_priv = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
        .map_err(|_| "ephemeral keygen failed".to_owned())?;
    let eph_pub = eph_priv
        .compute_public_key()
        .map_err(|_| "ephemeral pubkey failed".to_owned())?;
    let eph_pub_bytes = eph_pub.as_ref();
    if eph_pub_bytes.len() != 65 {
        return Err("unexpected ephemeral public key length".to_owned());
    }

    let peer_pub = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, ua_public_65);
    let shared_secret = agreement::agree_ephemeral(eph_priv, &peer_pub, |secret| secret.to_vec())
        .map_err(|_| "ecdh agreement failed".to_owned())?;

    let mut info_ikm = Vec::with_capacity(144);
    info_ikm.extend_from_slice(b"WebPush: info\0");
    info_ikm.extend_from_slice(ua_public_65);
    info_ikm.extend_from_slice(eph_pub_bytes);

    let prk_auth = Salt::new(HKDF_SHA256, auth_16).extract(&shared_secret);
    let mut ikm = [0_u8; 32];
    let info_slices_ikm = [info_ikm.as_slice()];
    prk_auth
        .expand(&info_slices_ikm, LenKeyType(32))
        .and_then(|okm| okm.fill(&mut ikm))
        .map_err(|_| "hkdf ikm expand failed".to_owned())?;

    let prk_salt = Salt::new(HKDF_SHA256, &salt).extract(&ikm);
    let mut cek = [0_u8; 16];
    let cek_info = [b"Content-Encoding: aes128gcm\0".as_slice()];
    prk_salt
        .expand(&cek_info, LenKeyType(16))
        .and_then(|okm| okm.fill(&mut cek))
        .map_err(|_| "hkdf cek expand failed".to_owned())?;

    let mut nonce_bytes = [0_u8; 12];
    let nonce_info = [b"Content-Encoding: nonce\0".as_slice()];
    prk_salt
        .expand(&nonce_info, LenKeyType(12))
        .and_then(|okm| okm.fill(&mut nonce_bytes))
        .map_err(|_| "hkdf nonce expand failed".to_owned())?;

    let unbound = UnboundKey::new(&AES_128_GCM, &cek).map_err(|_| "aes key failed".to_owned())?;
    let aead = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let mut in_out = Vec::with_capacity(plaintext.len().saturating_add(17));
    in_out.extend_from_slice(plaintext);
    in_out.push(0x02);
    aead.seal_in_place_append_tag(nonce, Aad::empty(), &mut in_out)
        .map_err(|_| "aes128gcm seal failed".to_owned())?;

    let mut out = Vec::with_capacity(86_usize.saturating_add(in_out.len()));
    out.extend_from_slice(&salt);
    out.extend_from_slice(&4096_u32.to_be_bytes());
    out.push(65_u8);
    out.extend_from_slice(eph_pub_bytes);
    out.extend_from_slice(&in_out);
    Ok(out)
}

fn load_system_roots() -> Result<RootCertStore, String> {
    let mut store = RootCertStore::empty();
    let candidates = [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/cert.pem",
        "/etc/ssl/ca-bundle.pem",
    ];
    for path in candidates {
        let Ok(pem) = fs::read_to_string(path) else {
            continue;
        };
        let mut collecting = false;
        let mut b64 = String::new();
        for line in pem.lines() {
            let trimmed = line.trim();
            if trimmed == "-----BEGIN CERTIFICATE-----" {
                collecting = true;
                b64.clear();
            } else if trimmed == "-----END CERTIFICATE-----" {
                if collecting {
                    if let Ok(der) = B64_STD.decode(b64.as_bytes()) {
                        let _ = store.add(CertificateDer::from(der));
                    }
                    collecting = false;
                    b64.clear();
                }
            } else if collecting {
                b64.push_str(trimmed);
            }
        }
        if !store.is_empty() {
            return Ok(store);
        }
    }
    Err("no system root certificates found".to_owned())
}

fn cached_tls_connector() -> Result<&'static TlsConnector, String> {
    let res = PUSH_TLS_CONNECTOR.get_or_init(|| {
        let roots = load_system_roots()?;
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg_builder = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| "tls version config failed".to_owned())?;
        let tls_cfg = Arc::new(
            cfg_builder
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );
        Ok(TlsConnector::from(tls_cfg))
    });
    res.as_ref().map_err(Clone::clone)
}

#[derive(Debug, Default, Serialize)]
pub struct PushDispatchSummary {
    pub sent: usize,
    pub failed: usize,
    pub pruned: usize,
}

async fn send_single_push(
    connector: &TlsConnector,
    pkcs8: &[u8],
    sub: &PushSubscription,
    payload_bytes: &[u8],
    now_secs: u64,
) -> Result<(u16, String), String> {
    let parsed = parse_https_endpoint(&sub.endpoint)?;
    let ua_pub = B64_URL
        .decode(sub.keys.p256dh.trim().as_bytes())
        .map_err(|_| "bad p256dh".to_owned())?;
    let auth = B64_URL
        .decode(sub.keys.auth.trim().as_bytes())
        .map_err(|_| "bad auth".to_owned())?;
    let body = encrypt_aes128gcm(&ua_pub, &auth, payload_bytes)?;
    let auth_header = build_vapid_auth_header(pkcs8, &parsed.scheme_host_port, now_secs)?;

    let io_fut = async {
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((parsed.host.as_str(), parsed.port))
            .await
            .map_err(|e| format!("dns lookup failed: {e}"))?
            .collect();
        if addrs.is_empty() || !addrs.iter().all(|a| is_public_ip(a.ip())) {
            return Err("endpoint resolved to non-public or empty IP".to_owned());
        }
        let target_addr = addrs
            .into_iter()
            .next()
            .ok_or_else(|| "empty resolved addresses".to_owned())?;

        let tcp = TcpStream::connect(target_addr)
            .await
            .map_err(|e| format!("tcp connect failed: {e}"))?;

        let server_name = ServerName::try_from(parsed.host.clone())
            .map_err(|_| "invalid TLS server name".to_owned())?;
        let mut tls = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| format!("tls handshake failed: {e}"))?;

        let req_head = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nTTL: 86400\r\nUrgency: high\r\nContent-Encoding: aes128gcm\r\nContent-Type: application/octet-stream\r\nAuthorization: {auth_header}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            parsed.path_and_query,
            parsed.host,
            body.len()
        );

        tls.write_all(req_head.as_bytes())
            .await
            .map_err(|e| format!("push write failed: {e}"))?;
        tls.write_all(&body)
            .await
            .map_err(|e| format!("push body write failed: {e}"))?;
        tls.flush()
            .await
            .map_err(|e| format!("push flush failed: {e}"))?;

        let mut resp_buf = [0_u8; 512];
        let mut total = 0_usize;
        while total < resp_buf.len() {
            let chunk = resp_buf.get_mut(total..).unwrap_or(&mut []);
            let n = tls
                .read(chunk)
                .await
                .map_err(|e| format!("push read failed: {e}"))?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n);
            if resp_buf.get(..total).is_some_and(|b| b.contains(&b'\n')) {
                break;
            }
        }
        let head = String::from_utf8_lossy(resp_buf.get(..total).unwrap_or(&[])).into_owned();
        let status = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .unwrap_or(502);
        Ok((status, head))
    };

    tokio::time::timeout(PUSH_TIMEOUT, io_fut)
        .await
        .map_err(|_| "push request timeout".to_owned())?
}

/// Sends a JSON push notification payload to all registered subscriptions and prunes 404/410s.
pub async fn send_json_to_all(
    store: &Arc<Mutex<PushStore>>,
    payload: serde_json::Value,
) -> PushDispatchSummary {
    let (pkcs8, subs) = match store.lock() {
        Ok(g) => g.snapshot(),
        Err(_) => return PushDispatchSummary::default(),
    };
    if subs.is_empty() || pkcs8.is_empty() {
        return PushDispatchSummary::default();
    }
    let Ok(connector) = cached_tls_connector() else {
        return PushDispatchSummary {
            sent: 0,
            failed: subs.len(),
            pruned: 0,
        };
    };
    let log_tag = payload
        .get("tag")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let log_title = payload
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let payload_bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let sem = PUSH_SEMAPHORE.get_or_init(|| Semaphore::new(MAX_CONCURRENT_PUSHES));

    let futs = subs.iter().map(|sub| {
        let pkcs8_ref = &pkcs8;
        let payload_ref = &payload_bytes;
        async move {
            let _permit = sem.acquire().await.ok();
            let res = send_single_push(connector, pkcs8_ref, sub, payload_ref, now_secs).await;
            (sub.endpoint.clone(), res)
        }
    });
    let results = futures_util::future::join_all(futs).await;

    let mut sent = 0_usize;
    let mut failed = 0_usize;
    let mut gone = Vec::new();
    for (endpoint, res) in results {
        match res {
            Ok((code, _)) if (200..300).contains(&code) => {
                tracing::info!(
                    status = code,
                    tag = %log_tag,
                    title = %log_title,
                    "web push delivered"
                );
                sent = sent.saturating_add(1);
            }
            Ok((code @ (404 | 410), body)) => {
                tracing::warn!(status = code, body = %body, "web push subscription expired; pruning");
                gone.push(endpoint);
            }
            Ok((code, body)) => {
                tracing::warn!(status = code, body = %body, "web push endpoint rejected request");
                failed = failed.saturating_add(1);
            }
            Err(err) => {
                tracing::warn!(error = %err, "web push delivery failed");
                failed = failed.saturating_add(1);
            }
        }
    }
    let pruned = if gone.is_empty() {
        0
    } else {
        let store_clone = Arc::clone(store);
        tokio::task::spawn_blocking(move || {
            store_clone
                .lock()
                .map_or(0, |mut g| g.prune_endpoints(&gone))
        })
        .await
        .unwrap_or(0)
    };
    PushDispatchSummary {
        sent,
        failed,
        pruned,
    }
}

/// Dispatches a background Web Push notification for a session attention transition.
pub async fn dispatch_attention_push(
    store: Arc<Mutex<PushStore>>,
    session_id: SessionId,
    name: String,
    attention: AttentionState,
) {
    let (title, body) = match attention {
        AttentionState::NeedsInput => (
            format!("✋ {name} needs input"),
            "Action required in session.",
        ),
        AttentionState::Idle => (format!("💤 {name} is idle"), "Waiting for new input."),
        AttentionState::Working => (format!("⚙️ {name} is working"), "Agent resumed activity."),
        AttentionState::Errored => (
            format!("⚠️ {name} errored"),
            "Session encountered an error.",
        ),
        AttentionState::ReadyForReview => return,
    };
    let payload = serde_json::json!({
        "title": title,
        "body": body,
        "session_id": session_id,
        "tag": format!("cockpit-idle-{}", session_id.0),
    });
    let _ = send_json_to_all(&store, payload).await;
}

fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let mut end = 0;
    for (idx, ch) in input.char_indices() {
        let next = idx.saturating_add(ch.len_utf8());
        if next > max_bytes {
            break;
        }
        end = next;
    }
    input.get(..end).unwrap_or("").to_owned()
}

fn fit_body_to_limit(payload: &mut serde_json::Value, raw_body: &str) -> usize {
    let encoded_len = serde_json::to_vec(payload).map_or(usize::MAX, |b| b.len());
    if encoded_len <= MAX_PLAINTEXT_BYTES {
        return encoded_len;
    }
    let mut budget = raw_body
        .len()
        .saturating_sub(encoded_len.saturating_sub(MAX_PLAINTEXT_BYTES));
    loop {
        let truncated = truncate_utf8_bytes(raw_body, budget);
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("body".to_owned(), serde_json::Value::String(truncated));
        }
        let len = serde_json::to_vec(payload).map_or(usize::MAX, |b| b.len());
        if len <= MAX_PLAINTEXT_BYTES || budget == 0 {
            return len;
        }
        budget = budget.saturating_sub(len.saturating_sub(MAX_PLAINTEXT_BYTES).max(16));
    }
}

pub fn build_permission_push_payload(
    session_id: SessionId,
    session_name: &str,
    permission_id: Uuid,
    title: Option<&str>,
    options: &[PermissionOptionView],
) -> serde_json::Value {
    let safe_name = truncate_utf8_bytes(session_name, 120);
    let notif_title = format!("✋ {safe_name} needs approval");
    let raw_body = title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Tool execution requires approval.");
    let allow_option_id = options
        .iter()
        .find(|o| o.kind.as_deref() == Some("allow_once"))
        .map(|o| o.option_id.as_str());
    let deny_option_id = options
        .iter()
        .find(|o| o.kind.as_deref() == Some("reject_once"))
        .map(|o| o.option_id.as_str());
    let tag = format!("cockpit-perm-{}-{}", session_id.0, permission_id);

    let mut payload = serde_json::json!({
        "title": notif_title,
        "body": raw_body,
        "session_id": session_id,
        "tag": tag,
    });
    if let (Some(allow_id), Some(deny_id)) = (allow_option_id, deny_option_id) {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert(
                "permission".to_owned(),
                serde_json::json!({
                    "permission_id": permission_id,
                    "allow_option_id": allow_id,
                    "deny_option_id": deny_id,
                }),
            );
        }
    }

    if fit_body_to_limit(&mut payload, raw_body) > MAX_PLAINTEXT_BYTES {
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("permission");
            obj.insert(
                "body".to_owned(),
                serde_json::Value::String(raw_body.to_owned()),
            );
        }
        let _ = fit_body_to_limit(&mut payload, raw_body);
    }
    payload
}

pub async fn dispatch_permission_push(
    store: Arc<Mutex<PushStore>>,
    session_id: SessionId,
    session_name: String,
    permission_id: Uuid,
    title: Option<String>,
    options: Vec<PermissionOptionView>,
) {
    let payload = build_permission_push_payload(
        session_id,
        &session_name,
        permission_id,
        title.as_deref(),
        &options,
    );
    let _ = send_json_to_all(&store, payload).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vapid_key_persists_and_signs_valid_jwt() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("cockpit-push-{}", Uuid::new_v4()));
        let store1 = PushStore::load(dir.clone());
        let pub1 = store1.public_key_b64url().to_owned();
        assert!(!pub1.is_empty());
        assert_eq!(B64_URL.decode(pub1.as_bytes())?.len(), 65);

        let store2 = PushStore::load(dir.clone());
        assert_eq!(store2.public_key_b64url(), pub1);

        let header =
            build_vapid_auth_header(&store2.pkcs8, "https://fcm.googleapis.com", 1_700_000_000)?;
        assert!(header.starts_with("vapid t="));
        assert!(header.contains(", k="));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn aes128gcm_encrypts_with_expected_header_and_rejects_oversize(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let rng = SystemRandom::new();
        let ua_priv = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
            .map_err(|_| "keygen")?;
        let ua_pub = ua_priv.compute_public_key().map_err(|_| "pub")?;
        let auth = [7_u8; 16];
        let encrypted = encrypt_aes128gcm(ua_pub.as_ref(), &auth, br#"{"title":"hi"}"#)?;
        assert!(encrypted.len() > 86);
        assert_eq!(encrypted.get(16..20), Some(&4096_u32.to_be_bytes()[..]));
        assert_eq!(encrypted.get(20), Some(&65_u8));

        let too_big = vec![b'a'; MAX_PLAINTEXT_BYTES + 1];
        assert!(encrypt_aes128gcm(ua_pub.as_ref(), &auth, &too_big).is_err());
        Ok(())
    }

    #[test]
    fn permission_push_payload_selects_allow_once_and_reject_once_only() {
        let sid = SessionId::new();
        let pid = Uuid::new_v4();
        let options = vec![
            PermissionOptionView {
                option_id: "always".to_owned(),
                name: "Allow always".to_owned(),
                kind: Some("allow_always".to_owned()),
            },
            PermissionOptionView {
                option_id: "once".to_owned(),
                name: "Allow once".to_owned(),
                kind: Some("allow_once".to_owned()),
            },
            PermissionOptionView {
                option_id: "deny".to_owned(),
                name: "Deny".to_owned(),
                kind: Some("reject_once".to_owned()),
            },
        ];
        let payload =
            build_permission_push_payload(sid, "worker", pid, Some("Run cargo test"), &options);
        assert_eq!(
            payload.get("tag").and_then(serde_json::Value::as_str),
            Some(format!("cockpit-perm-{}-{}", sid.0, pid).as_str())
        );
        let perm = payload.get("permission");
        assert!(perm.is_some());
        assert_eq!(
            perm.and_then(|p| p.get("allow_option_id"))
                .and_then(serde_json::Value::as_str),
            Some("once")
        );
        assert_eq!(
            perm.and_then(|p| p.get("deny_option_id"))
                .and_then(serde_json::Value::as_str),
            Some("deny")
        );

        let always_only = vec![
            PermissionOptionView {
                option_id: "always".to_owned(),
                name: "Allow always".to_owned(),
                kind: Some("allow_always".to_owned()),
            },
            PermissionOptionView {
                option_id: "deny".to_owned(),
                name: "Deny".to_owned(),
                kind: Some("reject_once".to_owned()),
            },
        ];
        let omitted_always =
            build_permission_push_payload(sid, "worker", pid, Some("Run"), &always_only);
        assert!(omitted_always.get("permission").is_none());

        let missing_deny = vec![PermissionOptionView {
            option_id: "once".to_owned(),
            name: "Allow once".to_owned(),
            kind: Some("allow_once".to_owned()),
        }];
        let omitted_deny =
            build_permission_push_payload(sid, "worker", pid, Some("Run"), &missing_deny);
        assert!(omitted_deny.get("permission").is_none());
    }

    #[test]
    fn permission_push_payload_truncates_utf8_within_limit(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let sid = SessionId::new();
        let pid = Uuid::new_v4();
        let long_body = "é🚀".repeat(2000);
        let options = vec![
            PermissionOptionView {
                option_id: "once".to_owned(),
                name: "Allow once".to_owned(),
                kind: Some("allow_once".to_owned()),
            },
            PermissionOptionView {
                option_id: "deny".to_owned(),
                name: "Deny".to_owned(),
                kind: Some("reject_once".to_owned()),
            },
        ];
        let payload = build_permission_push_payload(sid, "worker", pid, Some(&long_body), &options);
        let encoded = serde_json::to_vec(&payload)?;
        assert!(encoded.len() <= MAX_PLAINTEXT_BYTES);
        assert!(payload
            .get("body")
            .is_some_and(serde_json::Value::is_string));

        let huge_options = vec![
            PermissionOptionView {
                option_id: "a".repeat(3000),
                name: "Allow once".to_owned(),
                kind: Some("allow_once".to_owned()),
            },
            PermissionOptionView {
                option_id: "d".repeat(3000),
                name: "Deny".to_owned(),
                kind: Some("reject_once".to_owned()),
            },
        ];
        let fallback_payload =
            build_permission_push_payload(sid, &"é".repeat(100), pid, Some("   "), &huge_options);
        let fallback_encoded = serde_json::to_vec(&fallback_payload)?;
        assert!(fallback_encoded.len() <= MAX_PLAINTEXT_BYTES);
        assert!(fallback_payload.get("permission").is_none());
        assert_eq!(
            fallback_payload
                .get("body")
                .and_then(serde_json::Value::as_str),
            Some("Tool execution requires approval.")
        );

        let none_title_payload = build_permission_push_payload(sid, "worker", pid, None, &options);
        assert_eq!(
            none_title_payload
                .get("body")
                .and_then(serde_json::Value::as_str),
            Some("Tool execution requires approval.")
        );
        Ok(())
    }

    #[test]
    fn subscription_validation_rejects_ssrf_crlf_ports_and_bad_keys(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("cockpit-sub-{}", Uuid::new_v4()));
        let mut store = PushStore::load(dir.clone());
        let good_pub = B64_URL.encode([4_u8; 65]);
        let bad_prefix_pub = B64_URL.encode([2_u8; 65]);
        let good_auth = B64_URL.encode([9_u8; 16]);

        for bad_ep in [
            "http://fcm.googleapis.com/fcm/send/abc",
            "https://localhost/push",
            "https://127.0.0.1/push",
            "https://192.168.1.10/push",
            "https://100.64.0.1/push",
            "https://[::ffff:127.0.0.1]/push",
            "https://[fd7a:115c:a1e0::1]/push",
            "https://[fe80::1]/push",
            "https://[64:ff9b:1::1]/push",
            "https://[100::1]/push",
            "https://fcm.googleapis.com:8443/push",
            "https://fcm.googleapis.com/push\r\nEvil: 1",
            "https://fcm.googleapis.com/push#frag",
        ] {
            let sub = PushSubscription {
                endpoint: bad_ep.to_owned(),
                keys: PushKeys {
                    p256dh: good_pub.clone(),
                    auth: good_auth.clone(),
                },
            };
            assert!(store.subscribe(sub).is_err(), "expected {bad_ep} to fail");
        }

        assert!(store
            .subscribe(PushSubscription {
                endpoint: "https://fcm.googleapis.com/fcm/send/bad-key".to_owned(),
                keys: PushKeys {
                    p256dh: bad_prefix_pub,
                    auth: good_auth.clone(),
                },
            })
            .is_err());

        let valid = PushSubscription {
            endpoint: "https://fcm.googleapis.com/fcm/send/test-token".to_owned(),
            keys: PushKeys {
                p256dh: good_pub,
                auth: good_auth,
            },
        };
        store.subscribe(valid.clone())?;
        assert_eq!(store.subscribed_count(), 1);
        assert!(store.unsubscribe(&valid.endpoint));
        assert_eq!(store.subscribed_count(), 0);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn push_store_recovers_from_corrupt_files_prunes_and_dispatches_empty(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("cockpit-push-corrupt-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("vapid.json"), "{not-valid-json")?;
        fs::write(dir.join("push_subscriptions.json"), "{not-valid-json")?;

        let mut store = PushStore::load(dir.clone());
        assert!(!store.public_key_b64url().is_empty());
        assert_eq!(store.subscribed_count(), 0);

        let good_pub = B64_URL.encode([4_u8; 65]);
        let good_auth = B64_URL.encode([9_u8; 16]);
        for idx in 0..=MAX_SUBSCRIPTIONS {
            let sub = PushSubscription {
                endpoint: format!("https://fcm.googleapis.com/fcm/send/ep-{idx}"),
                keys: PushKeys {
                    p256dh: good_pub.clone(),
                    auth: good_auth.clone(),
                },
            };
            store.subscribe(sub)?;
        }
        assert_eq!(store.subscribed_count(), MAX_SUBSCRIPTIONS);
        assert_eq!(
            store.prune_endpoints(&["https://fcm.googleapis.com/fcm/send/ep-1".to_owned()]),
            1
        );
        assert_eq!(store.subscribed_count(), MAX_SUBSCRIPTIONS - 1);

        let empty_dir = std::env::temp_dir().join(format!("cockpit-push-empty-{}", Uuid::new_v4()));
        let empty_store = Arc::new(Mutex::new(PushStore::load(empty_dir.clone())));
        for st in [
            AttentionState::NeedsInput,
            AttentionState::Idle,
            AttentionState::Working,
            AttentionState::ReadyForReview,
            AttentionState::Errored,
        ] {
            dispatch_attention_push(
                Arc::clone(&empty_store),
                SessionId::new(),
                "test".to_owned(),
                st,
            )
            .await;
        }

        let mut fail_store = PushStore::load(empty_dir.clone());
        fail_store.subscribe(PushSubscription {
            endpoint: "https://nonexistent.invalid/fcm/send/1".to_owned(),
            keys: PushKeys {
                p256dh: good_pub,
                auth: good_auth,
            },
        })?;
        let fail_arc = Arc::new(Mutex::new(fail_store));
        let summary = send_json_to_all(
            &fail_arc,
            serde_json::json!({ "title": "t", "tag": "g", "body": "b" }),
        )
        .await;
        assert_eq!(summary.sent, 0);
        assert_eq!(summary.failed, 1);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&empty_dir);
        Ok(())
    }
}
