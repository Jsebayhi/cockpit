//! Native Web Push (RFC 8291 `aes128gcm` + RFC 8292 VAPID ES256) for background PWA alerts.

use std::fs;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD as B64_URL};
use base64::Engine as _;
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
use tokio_rustls::TlsConnector;

const MAX_SUBSCRIPTIONS: usize = 20;
const PUSH_TIMEOUT: Duration = Duration::from_secs(10);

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

        let subscriptions = fs::read_to_string(&subs_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<PushSubscription>>(&raw).ok())
            .unwrap_or_default();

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
        self.subscriptions.retain(|s| s.endpoint != sub.endpoint);
        self.subscriptions.insert(0, sub);
        if self.subscriptions.len() > MAX_SUBSCRIPTIONS {
            self.subscriptions.truncate(MAX_SUBSCRIPTIONS);
        }
        save_json_private(&self.subs_path, &self.subscriptions)
            .map_err(|e| format!("failed to persist push subscriptions: {e}"))
    }

    pub fn unsubscribe(&mut self, endpoint: &str) -> bool {
        let before = self.subscriptions.len();
        self.subscriptions.retain(|s| s.endpoint != endpoint);
        if self.subscriptions.len() != before {
            let _ = save_json_private(&self.subs_path, &self.subscriptions);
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
        let before = self.subscriptions.len();
        self.subscriptions.retain(|s| !gone.contains(&s.endpoint));
        let pruned = before.saturating_sub(self.subscriptions.len());
        if pruned > 0 {
            let _ = save_json_private(&self.subs_path, &self.subscriptions);
        }
        pruned
    }
}

fn load_or_generate_vapid(path: &PathBuf) -> Vec<u8> {
    if let Ok(raw) = fs::read_to_string(path) {
        if let Ok(stored) = serde_json::from_str::<StoredVapid>(&raw) {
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

fn save_json_private<T: Serialize>(path: &PathBuf, value: &T) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec_pretty(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_extension("json.tmp");
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, &json)?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

#[derive(Debug, Clone)]
struct ParsedEndpoint {
    scheme_host_port: String,
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_https_endpoint(endpoint: &str) -> Result<ParsedEndpoint, String> {
    let trimmed = endpoint.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .ok_or_else(|| "push endpoint must use https://".to_owned())?;
    let (authority, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err("invalid push endpoint authority".to_owned());
    }
    let (host, port) = if let Some((h, p)) = authority.rsplit_once(':') {
        if let Ok(port_num) = p.parse::<u16>() {
            (h.to_owned(), port_num)
        } else {
            (authority.to_owned(), 443)
        }
    } else {
        (authority.to_owned(), 443)
    };
    let clean_host = host.trim_start_matches('[').trim_end_matches(']');
    if clean_host.is_empty() || clean_host.eq_ignore_ascii_case("localhost") {
        return Err("invalid push endpoint host".to_owned());
    }
    if let Ok(ip) = clean_host.parse::<IpAddr>() {
        if !is_public_ip(ip) {
            return Err("push endpoint must not target private or loopback IPs".to_owned());
        }
    }
    let scheme_host_port = if port == 443 {
        format!("https://{host}")
    } else {
        format!("https://{host}:{port}")
    };
    Ok(ParsedEndpoint {
        scheme_host_port,
        host: clean_host.to_owned(),
        port,
        path_and_query: path_part.to_owned(),
    })
}

fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !v4.is_loopback()
                && !v4.is_private()
                && !v4.is_link_local()
                && !v4.is_unspecified()
                && !v4.is_multicast()
                && !v4.is_broadcast()
        }
        IpAddr::V6(v6) => !v6.is_loopback() && !v6.is_unspecified() && !v6.is_multicast(),
    }
}

pub fn validate_subscription(sub: &PushSubscription) -> Result<(), String> {
    parse_https_endpoint(&sub.endpoint)?;
    let p256 = B64_URL
        .decode(sub.keys.p256dh.trim().as_bytes())
        .map_err(|_| "invalid base64url p256dh key".to_owned())?;
    if p256.len() != 65 {
        return Err("p256dh key must be 65 bytes".to_owned());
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
    if ua_public_65.len() != 65 || auth_16.len() != 16 {
        return Err("invalid subscription key lengths".to_owned());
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

    let addrs: Vec<SocketAddr> = tokio::time::timeout(
        PUSH_TIMEOUT,
        tokio::net::lookup_host((parsed.host.as_str(), parsed.port)),
    )
    .await
    .map_err(|_| "dns lookup timeout".to_owned())?
    .map_err(|e| format!("dns lookup failed: {e}"))?
    .collect();
    let target_addr = addrs
        .into_iter()
        .find(|a| is_public_ip(a.ip()))
        .ok_or_else(|| "endpoint resolved to non-public or empty IP".to_owned())?;

    let tcp = tokio::time::timeout(PUSH_TIMEOUT, TcpStream::connect(target_addr))
        .await
        .map_err(|_| "tcp connect timeout".to_owned())?
        .map_err(|e| format!("tcp connect failed: {e}"))?;

    let server_name = ServerName::try_from(parsed.host.clone())
        .map_err(|_| "invalid TLS server name".to_owned())?;
    let mut tls = tokio::time::timeout(PUSH_TIMEOUT, connector.connect(server_name, tcp))
        .await
        .map_err(|_| "tls handshake timeout".to_owned())?
        .map_err(|e| format!("tls handshake failed: {e}"))?;

    let host_hdr = if parsed.port == 443 {
        parsed.host.clone()
    } else {
        format!("{}:{}", parsed.host, parsed.port)
    };
    let req_head = format!(
        "POST {} HTTP/1.1\r\nHost: {host_hdr}\r\nTTL: 86400\r\nUrgency: high\r\nContent-Encoding: aes128gcm\r\nContent-Type: application/octet-stream\r\nAuthorization: {auth_header}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        parsed.path_and_query,
        body.len()
    );

    tokio::time::timeout(PUSH_TIMEOUT, async {
        tls.write_all(req_head.as_bytes()).await?;
        tls.write_all(&body).await?;
        tls.flush().await
    })
    .await
    .map_err(|_| "push write timeout".to_owned())?
    .map_err(|e| format!("push write failed: {e}"))?;

    let mut resp_buf = [0_u8; 512];
    let n = tokio::time::timeout(PUSH_TIMEOUT, tls.read(&mut resp_buf))
        .await
        .map_err(|_| "push read timeout".to_owned())?
        .map_err(|e| format!("push read failed: {e}"))?;
    let head = String::from_utf8_lossy(resp_buf.get(..n).unwrap_or(&[])).into_owned();
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(502);
    Ok((status, head))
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
    let Ok(roots) = load_system_roots() else {
        return PushDispatchSummary {
            sent: 0,
            failed: subs.len(),
            pruned: 0,
        };
    };
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let Ok(cfg_builder) =
        rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions()
    else {
        return PushDispatchSummary {
            sent: 0,
            failed: subs.len(),
            pruned: 0,
        };
    };
    let tls_cfg = Arc::new(
        cfg_builder
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let connector = TlsConnector::from(tls_cfg);
    let payload_bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());

    let mut sent = 0_usize;
    let mut failed = 0_usize;
    let mut gone = Vec::new();
    for sub in &subs {
        match send_single_push(&connector, &pkcs8, sub, &payload_bytes, now_secs).await {
            Ok((code, _)) if (200..300).contains(&code) => {
                tracing::info!(status = code, "web push delivered");
                sent = sent.saturating_add(1);
            }
            Ok((code @ (404 | 410), body)) => {
                tracing::warn!(status = code, body = %body, "web push subscription expired; pruning");
                gone.push(sub.endpoint.clone());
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
    let pruned = if let Ok(mut g) = store.lock() {
        g.prune_endpoints(&gone)
    } else {
        0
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
            "Action required in terminal session.",
        ),
        AttentionState::Idle => (format!("💤 {name} is idle"), "Waiting for new input."),
        AttentionState::Working => (format!("⚙️ {name} is working"), "Agent resumed activity."),
        AttentionState::ReadyForReview | AttentionState::Errored => return,
    };
    let payload = serde_json::json!({
        "title": title,
        "body": body,
        "session_id": session_id,
        "tag": format!("cockpit-idle-{}", session_id.0),
    });
    let _ = send_json_to_all(&store, payload).await;
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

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
    fn aes128gcm_encrypts_with_expected_header() -> Result<(), Box<dyn std::error::Error>> {
        let rng = SystemRandom::new();
        let ua_priv = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
            .map_err(|_| "keygen")?;
        let ua_pub = ua_priv.compute_public_key().map_err(|_| "pub")?;
        let auth = [7_u8; 16];
        let encrypted = encrypt_aes128gcm(ua_pub.as_ref(), &auth, br#"{"title":"hi"}"#)?;
        assert!(encrypted.len() > 86);
        assert_eq!(encrypted.get(16..20), Some(&4096_u32.to_be_bytes()[..]));
        assert_eq!(encrypted.get(20), Some(&65_u8));
        Ok(())
    }

    #[test]
    fn subscription_validation_rejects_ssrf_and_bad_keys() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = std::env::temp_dir().join(format!("cockpit-sub-{}", Uuid::new_v4()));
        let mut store = PushStore::load(dir.clone());
        let good_pub = B64_URL.encode([4_u8; 65]);
        let good_auth = B64_URL.encode([9_u8; 16]);

        for bad_ep in [
            "http://fcm.googleapis.com/fcm/send/abc",
            "https://localhost/push",
            "https://127.0.0.1/push",
            "https://192.168.1.10/push",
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
}
