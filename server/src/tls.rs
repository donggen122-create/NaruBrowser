//! TLS 1.3 transport configuration, peer certificate SPKI verification,
//! and immediate revocation tracking for Naru device synchronization.

use std::{
    collections::HashSet,
    net::IpAddr,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        OnceLock, RwLock,
    },
};

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

#[cfg_attr(not(windows), allow(dead_code))]
static ALLOW_INSECURE_DEV_FS: AtomicBool = AtomicBool::new(false);

#[cfg_attr(not(windows), allow(dead_code))]
pub fn set_allow_insecure_dev_fs(allow: bool) {
    ALLOW_INSECURE_DEV_FS.store(allow, Ordering::SeqCst);
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn allow_insecure_dev_fs() -> bool {
    ALLOW_INSECURE_DEV_FS.load(Ordering::Acquire)
}

/// Minimum HMAC key length (256 bits) required for trusted reverse proxy mTLS attestation.
pub const MIN_PROXY_SECRET_BYTES: usize = 32;

/// Configuration for trusted reverse proxies terminating client mTLS.
#[derive(Debug, Clone, Default)]
pub struct TrustedMtlsProxyConfig {
    pub trusted_proxies: Vec<IpAddr>,
    pub proxy_secret: Option<Vec<u8>>,
}

impl TrustedMtlsProxyConfig {
    pub fn new(trusted_proxies: Vec<IpAddr>, proxy_secret: Option<Vec<u8>>) -> Self {
        Self {
            trusted_proxies,
            proxy_secret: proxy_secret.filter(|s| s.len() >= MIN_PROXY_SECRET_BYTES),
        }
    }

    pub fn from_env() -> Self {
        let mut trusted_proxies = Vec::new();
        if let Ok(val) = std::env::var("NARU_SERVER_TRUSTED_PROXY_IPS") {
            for ip_str in val.split(',') {
                let ip_str = ip_str.trim();
                if let Ok(ip) = ip_str.parse::<IpAddr>() {
                    trusted_proxies.push(ip);
                }
            }
        }
        let proxy_secret = std::env::var("NARU_SERVER_PROXY_SECRET")
            .ok()
            .filter(|s| !s.is_empty())
            .and_then(|s| {
                let bytes = s.into_bytes();
                if bytes.len() < MIN_PROXY_SECRET_BYTES {
                    eprintln!(
                        "WARNING: NARU_SERVER_PROXY_SECRET is shorter than {MIN_PROXY_SECRET_BYTES} bytes and will be ignored (fail-closed)."
                    );
                    None
                } else {
                    Some(bytes)
                }
            });
        Self {
            trusted_proxies,
            proxy_secret,
        }
    }

    pub fn is_trusted_proxy_ip(&self, ip: &IpAddr) -> bool {
        self.trusted_proxies.iter().any(|allowed| allowed == ip)
    }
}

/// Computes HMAC-SHA256 (RFC 2104) over message with key.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let hash = Sha256::digest(key);
        k[..32].copy_from_slice(&hash);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

/// Computes proxy attestation message payload: `spki_hex:serial_hex:not_after_unix`
pub fn proxy_attestation_payload(spki_hex: &str, serial_hex: &str, not_after_unix: u64) -> Vec<u8> {
    format!("{}:{}:{}", spki_hex, serial_hex, not_after_unix).into_bytes()
}

/// Verifies proxy attestation HMAC-SHA256 using ConstantTimeEq.
pub fn verify_proxy_attestation(
    secret: &[u8],
    spki_hex: &str,
    serial_hex: &str,
    not_after_unix: u64,
    expected_sig_hex: &str,
) -> bool {
    let payload = proxy_attestation_payload(spki_hex, serial_hex, not_after_unix);
    let computed_hmac = hmac_sha256(secret, &payload);
    if let Some(expected_bytes) = parse_spki_sha256_hex(expected_sig_hex) {
        bool::from(computed_hmac.ct_eq(&expected_bytes))
    } else {
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPeerCert {
    pub spki_sha256: [u8; 32],
    pub serial_hex: String,
    pub not_after_unix: u64,
}

impl VerifiedPeerCert {
    pub fn new(spki_sha256: [u8; 32], serial_hex: String, not_after_unix: u64) -> Self {
        Self {
            spki_sha256,
            serial_hex,
            not_after_unix,
        }
    }

    pub fn is_valid_at(&self, now_unix: u64) -> bool {
        self.not_after_unix > now_unix
    }

    /// Constant-time comparison between peer's SPKI SHA-256 and expected device SPKI.
    pub fn matches_device_spki(&self, expected: &[u8; 32]) -> bool {
        bool::from(self.spki_sha256.ct_eq(expected))
    }
}

/// Parses a 64-character hex string into a 32-byte array.
pub fn parse_spki_sha256_hex(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut bytes = [0u8; 32];
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    };
    for (slot, chunk) in bytes.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
        let hi = digit(chunk[0])?;
        let lo = digit(chunk[1])?;
        *slot = (hi << 4) | lo;
    }
    Some(bytes)
}

/// Converts a 32-byte SPKI hash into a 64-character lowercase hex string.
pub fn spki_to_hex(spki: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in spki {
        use std::fmt::Write;
        let _ = write!(&mut out, "{:02x}", b);
    }
    out
}

/// Thread-safe registry tracking revoked devices and client certificate SPKIs.
/// Any revocation immediately increments `revocation_epoch` so active Keep-Alive
/// or mTLS connections can be terminated without polling delay.
pub struct PeerRevocationRegistry {
    revocation_epoch: AtomicU64,
    revoked_devices: RwLock<HashSet<(String, String)>>,
    revoked_spkis: RwLock<HashSet<[u8; 32]>>,
}

impl Default for PeerRevocationRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl PeerRevocationRegistry {
    pub fn new() -> Self {
        Self {
            revocation_epoch: AtomicU64::new(0),
            revoked_devices: RwLock::new(HashSet::new()),
            revoked_spkis: RwLock::new(HashSet::new()),
        }
    }

    /// Marks a device (and optional SPKI) as revoked and increments epoch.
    pub fn revoke_device(&self, account: &str, device_id: &str, spki: Option<[u8; 32]>) {
        let mut set = match self.revoked_devices.write() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        set.insert((account.to_owned(), device_id.to_owned()));

        if let Some(s) = spki {
            let mut spki_set = match self.revoked_spkis.write() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            spki_set.insert(s);
        }

        self.revocation_epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// Checks whether a specific account/device pair has been revoked.
    pub fn is_device_revoked(&self, account: &str, device_id: &str) -> bool {
        let set = match self.revoked_devices.read() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        set.iter().any(|(a, d)| a == account && d == device_id)
    }

    /// Checks whether a specific SPKI hash has been revoked.
    pub fn is_spki_revoked(&self, spki: &[u8; 32]) -> bool {
        let set = match self.revoked_spkis.read() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        set.contains(spki)
    }

    /// Current revocation epoch counter.
    pub fn epoch(&self) -> u64 {
        self.revocation_epoch.load(Ordering::Acquire)
    }

    /// Clears all revocation state (used in testing).
    pub fn clear(&self) {
        let mut dev_set = match self.revoked_devices.write() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        dev_set.clear();

        let mut spki_set = match self.revoked_spkis.write() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        spki_set.clear();

        self.revocation_epoch.store(0, Ordering::SeqCst);
    }
}

static GLOBAL_REVOCATION: OnceLock<PeerRevocationRegistry> = OnceLock::new();

pub fn global_revocation_registry() -> &'static PeerRevocationRegistry {
    GLOBAL_REVOCATION.get_or_init(PeerRevocationRegistry::new)
}
