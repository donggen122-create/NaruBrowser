//! Routine Webhooks & Channel Bridge (NaruBrowser v1.1.0, Track 2).
//!
//! Provides:
//! - Cryptographic helpers using `rand::rngs::OsRng` (`TryRngCore`) and pure-Rust
//!   RFC 2104 HMAC-SHA256 (`sha2::Sha256`) with volatile-zeroized key/pad buffers
//!   and constant-time comparison (no `ring` or `subtle` dependency required).
//! - DNS-free public HTTPS SSRF guard (`validate_public_https_url`) and separate
//!   DNS-resolving guard (`resolve_and_verify_public_https_url`) blocking all
//!   loopback, private, link-local, CGNAT, ULA, NAT64 (`64:ff9b::/96`,
//!   `64:ff9b:1::/48`), IPv4-mapped (`::ffff:0:0/96`), multicast, 6to4, Teredo,
//!   documentation, benchmark, and reserved addresses.
//! - Prompt-injection-safe untrusted webhook payload wrapper
//!   (`wrap_untrusted_webhook_payload`).
//! - Hardened profile-local persistence (`<profile>/naru/channels.json`) with
//!   Windows NTFS `PROTECTED_DACL`, anti-reparse, anti-hardlink, and atomic replace.

use rand::{rngs::OsRng, TryRngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{compiler_fence, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
use url::{Host, Url};

#[path = "channels_delivery.rs"]
pub mod delivery;

pub const CHANNELS_FILE: &str = "channels.json";
pub const CHANNELS_SCHEMA_VERSION: u8 = 1;
pub const MAX_CHANNELS_FILE_BYTES: usize = 256 * 1024;
pub const MAX_SEEN_DELIVERIES: usize = 512;
pub const MAX_UNTRUSTED_PAYLOAD_BYTES: usize = 8 * 1024;
pub const MAX_UNTRUSTED_PAYLOAD_CHARS: usize = 4 * 1024;
pub const MAX_LOCAL_CHANNELS: usize = 8;
pub const MAX_LOCAL_WEBHOOKS: usize = 16;
pub const MAX_PENDING_REPLIES: usize = 64;
pub const MAX_URL_BYTES: usize = 2048;
pub const MAX_ID_LEN: usize = 64;
pub const MAX_LABEL_CHARS: usize = 80;
pub const MAX_SENDER_ALLOWLIST: usize = 32;
pub const MAX_SENDER_ID_CHARS: usize = 64;
pub const MAX_REPLY_TEXT_BYTES: usize = 8 * 1024;
pub const MAX_PLUGIN_EXE_PATH_BYTES: usize = 1024;

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static PROFILE_CHANNEL_LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> =
    OnceLock::new();
static LIVE_IN_FLIGHT_REPLIES: OnceLock<Mutex<HashSet<(PathBuf, String)>>> = OnceLock::new();

fn live_in_flight_set() -> &'static Mutex<HashSet<(PathBuf, String)>> {
    LIVE_IN_FLIGHT_REPLIES.get_or_init(|| Mutex::new(HashSet::new()))
}

pub(crate) struct LiveInFlightGuard {
    key: (PathBuf, String),
}

impl Drop for LiveInFlightGuard {
    fn drop(&mut self) {
        let mut guard = live_in_flight_set()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(&self.key);
    }
}

fn channel_profile_lock_key(profile_dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        crate::shell_core::vault::profile_lock_key(profile_dir)
    }
    #[cfg(not(windows))]
    {
        fs::canonicalize(profile_dir)
            .or_else(|_| std::path::absolute(profile_dir))
            .unwrap_or_else(|_| profile_dir.to_path_buf())
    }
}

pub(crate) fn acquire_live_in_flight(profile_dir: &Path, reply_id: &str) -> LiveInFlightGuard {
    let key = (
        channel_profile_lock_key(profile_dir),
        reply_id.to_owned(),
    );
    let mut guard = live_in_flight_set()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.insert(key.clone());
    LiveInFlightGuard { key }
}

pub(crate) fn is_live_in_flight(profile_dir: &Path, reply_id: &str) -> bool {
    let key = (
        channel_profile_lock_key(profile_dir),
        reply_id.to_owned(),
    );
    live_in_flight_set()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&key)
}

fn profile_channel_lock(profile_dir: &Path) -> Arc<Mutex<()>> {
    let key = channel_profile_lock_key(profile_dir);
    let map = PROFILE_CHANNEL_LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = map
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(guard.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
}

/// Zeroizes a byte slice using volatile writes followed by a `SeqCst` compiler fence.
pub fn volatile_zeroize(buf: &mut [u8]) {
    for byte in buf.iter_mut() {
        // SAFETY: `byte` is a valid, aligned, mutable reference within `buf`.
        unsafe {
            std::ptr::write_volatile(byte, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// Zeroizing buffer for transient secret material (signing keys, tokens).
/// Never implements `Serialize` and redacts its `Debug` output.
pub struct ZeroizingBytes(Vec<u8>);

impl ZeroizingBytes {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for ZeroizingBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ZeroizingBytes([REDACTED])")
    }
}

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        volatile_zeroize(&mut self.0);
        for uninit in self.0.spare_capacity_mut() {
            // SAFETY: writing 0 to spare capacity bytes before deallocation is valid.
            unsafe {
                std::ptr::write_volatile(uninit.as_mut_ptr(), 0);
            }
        }
        compiler_fence(Ordering::SeqCst);
    }
}

/// Generates `N` cryptographically secure random bytes using `OsRng` (`TryRngCore`).
pub fn generate_random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut buf = [0u8; N];
    OsRng
        .try_fill_bytes(&mut buf)
        .map_err(|err| format!("OS 난수 생성에 실패했습니다: {err}"))?;
    Ok(buf)
}

/// Generates a 32-byte (256-bit) webhook signing secret encoded as 64 lowercase hex chars,
/// volatile-zeroizing the raw stack buffer before returning.
pub fn generate_webhook_secret_hex() -> Result<ZeroizingBytes, String> {
    let mut raw = generate_random_bytes::<32>()?;
    let hex = encode_lower_hex(&raw);
    volatile_zeroize(&mut raw);
    Ok(ZeroizingBytes::new(hex.into_bytes()))
}

/// Constant-time byte-slice equality without short-circuiting.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= std::hint::black_box(x ^ y);
    }
    std::hint::black_box(diff) == 0
}

/// Pure-Rust RFC 2104 HMAC-SHA256 using `sha2::Sha256`.
/// Volatile-zeroizes the normalized key, `ipad`, `opad`, and intermediate hash before exit.
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k_buf = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let mut digest: [u8; 32] = Sha256::digest(key).into();
        k_buf[..32].copy_from_slice(&digest);
        volatile_zeroize(&mut digest);
    } else {
        k_buf[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k_buf[i];
        opad[i] ^= k_buf[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let mut inner_hash: [u8; 32] = inner.finalize().into();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let mac: [u8; 32] = outer.finalize().into();

    volatile_zeroize(&mut k_buf);
    volatile_zeroize(&mut ipad);
    volatile_zeroize(&mut opad);
    volatile_zeroize(&mut inner_hash);
    mac
}

/// Builds the `sha256=<64-lower-hex>` signature header over `{timestamp_secs}.{delivery_id}.{raw_body}`.
pub fn sign_webhook_payload(
    secret: &[u8],
    timestamp_secs: u64,
    delivery_id: &str,
    raw_body: &[u8],
) -> String {
    let prefix = format!("{timestamp_secs}.{delivery_id}.");
    let mut msg = Vec::with_capacity(prefix.len().saturating_add(raw_body.len()));
    msg.extend_from_slice(prefix.as_bytes());
    msg.extend_from_slice(raw_body);
    let mac = hmac_sha256(secret, &msg);
    format!("sha256={}", encode_lower_hex(&mac))
}

/// Constant-time verification of a `sha256=<64-hex>` header over `{timestamp_secs}.{delivery_id}.{raw_body}`.
pub fn verify_webhook_signature(
    secret: &[u8],
    timestamp_secs: u64,
    delivery_id: &str,
    raw_body: &[u8],
    signature_header: &str,
) -> bool {
    let prefix = format!("{timestamp_secs}.{delivery_id}.");
    let mut msg = Vec::with_capacity(prefix.len().saturating_add(raw_body.len()));
    msg.extend_from_slice(prefix.as_bytes());
    msg.extend_from_slice(raw_body);
    let computed = hmac_sha256(secret, &msg);
    let Some(expected) = parse_sha256_signature_header(signature_header) else {
        // Still perform a dummy comparison against a fixed pattern for uniform work.
        let _ = constant_time_eq(&computed, &[0xAAu8; 32]);
        return false;
    };
    constant_time_eq(&computed, &expected)
}

/// Constant-time verification of a `sha256=<64-hex>` header directly over `raw_body`.
pub fn verify_raw_hmac_sha256(secret: &[u8], raw_body: &[u8], signature_header: &str) -> bool {
    let computed = hmac_sha256(secret, raw_body);
    let Some(expected) = parse_sha256_signature_header(signature_header) else {
        let _ = constant_time_eq(&computed, &[0xAAu8; 32]);
        return false;
    };
    constant_time_eq(&computed, &expected)
}

pub fn parse_sha256_signature_header(header: &str) -> Option<[u8; 32]> {
    let hex = header.trim().strip_prefix("sha256=")?;
    decode_hex_32(hex)
}

/// Computes lowercase hex-encoded SHA-256 digest of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(data).into();
    encode_lower_hex(&digest)
}

fn encode_lower_hex(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let bytes = hex.as_bytes();
    for (slot, pair) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Checks explicit BiDi/zero-width format ranges in addition to Unicode `GeneralCategory::Format`.
pub fn is_bidi_or_format_char(ch: char) -> bool {
    matches!(ch.general_category(), GeneralCategory::Format)
        || matches!(
            ch,
            '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{061C}'
                | '\u{180E}'
        )
}

/// Checks whether an IPv4 address is publicly routable on the global internet.
pub fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _d] = ip.octets();
    // 0.0.0.0/8 (unspecified / "this network")
    if a == 0 {
        return false;
    }
    // 10.0.0.0/8 (RFC 1918 private)
    if a == 10 {
        return false;
    }
    // 100.64.0.0/10 (RFC 6598 CGNAT)
    if a == 100 && (64..=127).contains(&b) {
        return false;
    }
    // 127.0.0.0/8 (loopback)
    if a == 127 {
        return false;
    }
    // 169.254.0.0/16 (link-local & cloud metadata 169.254.169.254)
    if a == 169 && b == 254 {
        return false;
    }
    // 172.16.0.0/12 (RFC 1918 private)
    if a == 172 && (16..=31).contains(&b) {
        return false;
    }
    // 192.0.0.0/24 (IETF protocol assignments)
    if a == 192 && b == 0 && c == 0 {
        return false;
    }
    // 192.0.2.0/24 (TEST-NET-1 documentation)
    if a == 192 && b == 0 && c == 2 {
        return false;
    }
    // 192.88.99.0/24 (6to4 relay anycast)
    if a == 192 && b == 88 && c == 99 {
        return false;
    }
    // 192.168.0.0/16 (RFC 1918 private)
    if a == 192 && b == 168 {
        return false;
    }
    // 198.18.0.0/15 (benchmarking)
    if a == 198 && (18..=19).contains(&b) {
        return false;
    }
    // 198.51.100.0/24 (TEST-NET-2 documentation)
    if a == 198 && b == 51 && c == 100 {
        return false;
    }
    // 203.0.113.0/24 (TEST-NET-3 documentation)
    if a == 203 && b == 0 && c == 113 {
        return false;
    }
    // 224.0.0.0/4 (multicast) and 240.0.0.0/4 (reserved + 255.255.255.255 broadcast)
    if a >= 224 {
        return false;
    }
    true
}

/// Checks whether an IPv6 address is publicly routable on the global internet.
/// Blocks unspecified, loopback, IPv4-mapped (`::ffff:0:0/96`), IPv4-compatible (`::/96`),
/// IPv4-translated (`::ffff:0:0:0/96`), ULA (`fc00::/7`), link-local (`fe80::/10`),
/// deprecated site-local (`fec0::/10`), multicast (`ff00::/8`), NAT64 (`64:ff9b::/96` and
/// `64:ff9b:1::/48`), discard (`100::/64`), Teredo (`2001::/32`), benchmarking (`2001:2::/48`),
/// ORCHID (`2001:10::/28`, `2001:20::/28`), documentation (`2001:db8::/32`), 6to4 (`2002::/16`),
/// and everything outside global unicast `2000::/3`.
pub fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    let segs = ip.segments();
    // Unspecified (::) and loopback (::1) and IPv4-compatible (::/96)
    if segs[0] == 0 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0
    {
        return false;
    }
    // IPv4-mapped (::ffff:0:0/96) — blocked unconditionally
    if segs[0] == 0
        && segs[1] == 0
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0
        && segs[5] == 0xffff
    {
        return false;
    }
    // IPv4-translated (::ffff:0:0:0/96)
    if segs[0] == 0
        && segs[1] == 0
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0xffff
        && segs[5] == 0
    {
        return false;
    }
    // NAT64 well-known prefix (64:ff9b::/96)
    if segs[0] == 0x0064
        && segs[1] == 0xff9b
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0
        && segs[5] == 0
    {
        return false;
    }
    // NAT64 local-use prefix (64:ff9b:1::/48)
    if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001 {
        return false;
    }
    // RFC 9637 Documentation (3fff::/20)
    if segs[0] == 0x3fff && (segs[1] & 0xf000) == 0x0000 {
        return false;
    }
    // Discard-only (100::/64)
    if segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 {
        return false;
    }
    // ULA (fc00::/7)
    if (segs[0] & 0xfe00) == 0xfc00 {
        return false;
    }
    // Link-local (fe80::/10) and deprecated site-local (fec0::/10)
    if (segs[0] & 0xffc0) == 0xfe80 || (segs[0] & 0xffc0) == 0xfec0 {
        return false;
    }
    // Multicast (ff00::/8)
    if (segs[0] & 0xff00) == 0xff00 {
        return false;
    }
    // Teredo (2001:0000::/32) & IETF special-purpose (2001:1::/32, 2001:3::/32, 2001:4:112::/48)
    if segs[0] == 0x2001 && segs[1] == 0x0000 {
        return false;
    }
    if segs[0] == 0x2001 && (segs[1] == 0x0001 || segs[1] == 0x0003) {
        return false;
    }
    if segs[0] == 0x2001 && segs[1] == 0x0004 && segs[2] == 0x0112 {
        return false;
    }
    // Benchmarking (2001:0002::/48)
    if segs[0] == 0x2001 && segs[1] == 0x0002 && segs[2] == 0x0000 {
        return false;
    }
    // ORCHID / ORCHIDv2 (2001:10::/28, 2001:20::/28)
    if segs[0] == 0x2001 && ((segs[1] & 0xfff0) == 0x0010 || (segs[1] & 0xfff0) == 0x0020) {
        return false;
    }
    // Documentation (2001:db8::/32)
    if segs[0] == 0x2001 && segs[1] == 0x0db8 {
        return false;
    }
    // 6to4 (2002::/16)
    if segs[0] == 0x2002 {
        return false;
    }
    // Defense-in-depth: only allow IANA global unicast 2000::/3
    (segs[0] & 0xe000) == 0x2000
}

/// Checks whether an `IpAddr` is globally routable (public).
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

/// DNS-free validation of a public HTTPS URL.
/// Safe for deterministic unit tests and config validation.
pub fn validate_public_https_url(raw: &str) -> Result<Url, String> {
    if raw.is_empty() || raw.len() > MAX_URL_BYTES {
        return Err("URL 길이가 허용 범위(1..=2048바이트)를 벗어났습니다.".into());
    }
    if raw
        .chars()
        .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return Err(
            "URL에 허용되지 않는 제어 문자 또는 방향 제어 문자가 포함되어 있습니다.".into(),
        );
    }
    let parsed = Url::parse(raw).map_err(|_| "올바른 URL 형식이 아닙니다.".to_string())?;
    if parsed.scheme() != "https" {
        return Err("공개 HTTPS URL(https://)만 허용됩니다.".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("URL에 사용자 자격 증명(userinfo)을 포함할 수 없습니다.".into());
    }
    if let Some(0) = parsed.port() {
        return Err("유효하지 않은 포트 번호입니다.".into());
    }

    let Some(host) = parsed.host() else {
        return Err("URL에 호스트가 없습니다.".into());
    };

    match host {
        Host::Ipv4(v4) => {
            if !is_public_ipv4(v4) {
                return Err("사설·루프백·예약 IPv4 주소는 허용되지 않습니다.".into());
            }
        }
        Host::Ipv6(v6) => {
            if !is_public_ipv6(v6) {
                return Err("사설·루프백·예약 IPv6 주소는 허용되지 않습니다.".into());
            }
        }
        Host::Domain(domain) => {
            if domain.is_empty() || domain.ends_with('.') {
                return Err("비어 있거나 후행 점이 포함된 호스트명은 허용되지 않습니다.".into());
            }
            let normalized = domain.to_ascii_lowercase();
            // Reject embedded IP literals masquerading as domains.
            if let Ok(ip) = normalized.parse::<IpAddr>() {
                if !is_public_ip(ip) {
                    return Err("사설·루프백·예약 IP 주소는 허용되지 않습니다.".into());
                }
            }
            if !normalized.contains('.')
                || normalized == "localhost"
                || normalized.ends_with(".localhost")
                || normalized.ends_with(".local")
                || normalized.ends_with(".internal")
                || normalized.ends_with(".home.arpa")
                || normalized.ends_with(".localdomain")
                || normalized.ends_with(".lan")
            {
                return Err("로컬 또는 내부 도메인은 허용되지 않습니다.".into());
            }
        }
    }

    Ok(parsed)
}

/// Validates a public HTTPS URL AND resolves DNS via `ToSocketAddrs`, verifying
/// that EVERY resolved `SocketAddr` IP passes `is_public_ip` (DNS rebinding guard).
pub fn resolve_and_verify_public_https_url(raw: &str) -> Result<(Url, Vec<SocketAddr>), String> {
    let parsed = validate_public_https_url(raw)?;
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL에 호스트가 없습니다.".to_string())?;
    let port = parsed.port_or_known_default().unwrap_or(443);
    // Strip brackets from IPv6 host strings for ToSocketAddrs.
    let clean_host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    let resolved: Vec<SocketAddr> = (clean_host, port)
        .to_socket_addrs()
        .map_err(|err| format!("호스트 DNS 확인에 실패했습니다: {err}"))?
        .collect();
    if resolved.is_empty() {
        return Err("호스트 DNS 응답에 유효한 주소가 없습니다.".into());
    }
    for addr in &resolved {
        if !is_public_ip(addr.ip()) {
            return Err(format!(
                "DNS 확인 결과 사설·예약 주소({})가 포함되어 차단되었습니다.",
                addr.ip()
            ));
        }
    }
    Ok((parsed, resolved))
}

/// Sanitizes an attribute identifier (`source`, `delivery_id`) to strict `[A-Za-z0-9._:-]`, max 64 chars.
fn sanitize_tag_attr(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ':' | '-'))
        .take(MAX_ID_LEN)
        .collect();
    if cleaned.is_empty() {
        "unknown".to_string()
    } else {
        cleaned
    }
}

/// Wraps an untrusted webhook payload inside a fenced XML-like block for routine prompts:
/// 1. Sanitizes `source` and `delivery_id` to `[A-Za-z0-9._:-]` (max 64 chars).
/// 2. Strips ASCII control chars (except `\n`, `\t`) and Unicode Format/BiDi chars
///    BEFORE truncating to `MAX_UNTRUSTED_PAYLOAD_CHARS` and `MAX_UNTRUSTED_PAYLOAD_BYTES`
///    at a valid UTF-8 char boundary.
/// 3. Escapes `&`, `<`, and `>` inside the body so no closing tag or markup can break out.
pub fn wrap_untrusted_webhook_payload(
    source: &str,
    delivery_id: &str,
    raw_payload: &str,
) -> String {
    let safe_source = sanitize_tag_attr(source);
    let safe_delivery_id = sanitize_tag_attr(delivery_id);

    // Strip control (except \n, \t) & BiDi/format BEFORE truncating.
    let mut cleaned = String::with_capacity(raw_payload.len().min(MAX_UNTRUSTED_PAYLOAD_BYTES));
    let mut char_count = 0usize;
    for ch in raw_payload.chars() {
        if (ch.is_control() && !matches!(ch, '\n' | '\t')) || is_bidi_or_format_char(ch) {
            continue;
        }
        if char_count >= MAX_UNTRUSTED_PAYLOAD_CHARS {
            break;
        }
        if cleaned.len().saturating_add(ch.len_utf8()) > MAX_UNTRUSTED_PAYLOAD_BYTES {
            break;
        }
        cleaned.push(ch);
        char_count += 1;
    }

    // Escape &, <, and > so no </untrusted_webhook_payload> or tag injection can escape.
    let mut escaped = String::with_capacity(cleaned.len());
    for ch in cleaned.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            _ => escaped.push(ch),
        }
    }

    format!(
        "<untrusted_webhook_payload source=\"{safe_source}\" delivery_id=\"{safe_delivery_id}\">\n{escaped}\n</untrusted_webhook_payload>"
    )
}

/// Validates and DNS-pins an outbound channel URL via `resolve_and_verify_public_https_url`,
/// and wraps the untrusted event payload in `<untrusted_webhook_payload>` delimiters so downstream
/// channel relay or routine prompts cannot execute SSRF or tag-injection.
pub fn prepare_outbound_channel_delivery(
    outbound_url: &str,
    source: &str,
    delivery_id: &str,
    raw_payload: &str,
) -> Result<(Url, Vec<SocketAddr>, String), String> {
    let (url, resolved_addrs) = resolve_and_verify_public_https_url(outbound_url)?;
    let wrapped = wrap_untrusted_webhook_payload(source, delivery_id, raw_payload);
    Ok((url, resolved_addrs, wrapped))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalChannelKind {
    Slack,
    Discord,
    Telegram,
    GenericWebhook,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalWebhookBinding {
    pub hook_id: String,
    pub label: String,
    pub routine_id: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalChannelConfig {
    pub id: String,
    pub kind: LocalChannelKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbound_url: Option<String>,
    #[serde(default)]
    pub sender_allowlist: Vec<String>,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_exe_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Vault entry *reference name* (never the plaintext secret).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_secret_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingOutboundReply {
    pub id: String,
    pub channel_id: String,
    pub recipient_id: String,
    pub text: String,
    pub created_at_unix: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_at_unix: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatched_at_unix: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_url_snapshot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_kind_snapshot: Option<LocalChannelKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_text_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_plugin_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_plugin_exe_path: Option<String>,
    /// Immutable snapshot of `channel.vault_secret_name` captured at human approval time
    /// to prevent Confused Deputy switching across Vault entries.
    /// Security boundary: intentional same-name Vault key rotation without re-approval is allowed,
    /// while switching to a different secret entry name fails closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_vault_secret_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routed_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routed_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_flight_since_unix: Option<u64>,
    #[serde(default)]
    pub attempt_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_redacted: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelsState {
    pub version: u8,
    #[serde(default)]
    pub webhooks: Vec<LocalWebhookBinding>,
    #[serde(default)]
    pub channels: Vec<LocalChannelConfig>,
    #[serde(default)]
    pub seen_deliveries: VecDeque<String>,
    #[serde(default)]
    pub pending_replies: Vec<PendingOutboundReply>,
}

impl Default for ChannelsState {
    fn default() -> Self {
        Self {
            version: CHANNELS_SCHEMA_VERSION,
            webhooks: Vec::new(),
            channels: Vec::new(),
            seen_deliveries: VecDeque::new(),
            pending_replies: Vec::new(),
        }
    }
}

pub(crate) fn valid_id(id: &str) -> bool {
    (1..=MAX_ID_LEN).contains(&id.len())
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn valid_label(label: &str) -> bool {
    let trimmed = label.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= MAX_LABEL_CHARS
        && !label
            .chars()
            .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
}

fn valid_sender_id(sender: &str) -> bool {
    let trimmed = sender.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= MAX_SENDER_ID_CHARS
        && !sender
            .chars()
            .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
}

/// Validates a Vault entry reference name (never accepts raw secret tokens or path separators).
pub fn valid_vault_secret_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_ID_LEN {
        return false;
    }
    if name
        .chars()
        .any(|ch| ch.is_control() || is_bidi_or_format_char(ch) || ch == '\0')
    {
        return false;
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("xoxb-")
        || lower.starts_with("xoxp-")
        || lower.starts_with("ghp_")
        || lower.starts_with("sk-")
        || lower.starts_with("bearer ")
    {
        return false;
    }
    true
}

fn valid_reply_text(text: &str) -> bool {
    let trimmed = text.trim();
    !trimmed.is_empty()
        && text.len() <= MAX_REPLY_TEXT_BYTES
        && !text
            .chars()
            .any(|ch| (ch.is_control() && !matches!(ch, '\n' | '\t')) || is_bidi_or_format_char(ch))
}

fn valid_plugin_exe_path_syntax(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_PLUGIN_EXE_PATH_BYTES
        || raw
            .chars()
            .any(|ch| ch.is_control() || is_bidi_or_format_char(ch) || ch == '\0')
        || trimmed.starts_with(r"\\")
    {
        return false;
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return false;
    }
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut comps = path.components();
    #[cfg(windows)]
    match comps.next() {
        Some(std::path::Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_)) => {}
        _ => return false,
    }
    for comp in comps {
        if matches!(comp, std::path::Component::ParentDir) {
            return false;
        }
        let seg = comp.as_os_str().to_string_lossy();
        if seg.contains(':') {
            return false;
        }
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
}

fn validate_state(state: &ChannelsState) -> Result<(), String> {
    if state.version != CHANNELS_SCHEMA_VERSION {
        return Err("지원하지 않는 채널 설정 버전입니다.".into());
    }
    if state.webhooks.len() > MAX_LOCAL_WEBHOOKS {
        return Err(format!(
            "웹훅은 최대 {MAX_LOCAL_WEBHOOKS}개까지 등록할 수 있습니다."
        ));
    }
    let mut hook_ids = BTreeSet::new();
    for hook in &state.webhooks {
        if !valid_id(&hook.hook_id) || !hook_ids.insert(hook.hook_id.as_str()) {
            return Err("유효하지 않거나 중복된 웹훅 ID입니다.".into());
        }
        if !valid_label(&hook.label) {
            return Err("유효하지 않은 웹훅 이름입니다.".into());
        }
        if !valid_id(&hook.routine_id) {
            return Err("유효하지 않은 루틴 ID입니다.".into());
        }
    }
    if state.channels.len() > MAX_LOCAL_CHANNELS {
        return Err(format!(
            "채널은 최대 {MAX_LOCAL_CHANNELS}개까지 등록할 수 있습니다."
        ));
    }
    let mut channel_ids = BTreeSet::new();
    for ch in &state.channels {
        if !valid_id(&ch.id) || !channel_ids.insert(ch.id.as_str()) {
            return Err("유효하지 않거나 중복된 채널 ID입니다.".into());
        }
        if !valid_label(&ch.label) {
            return Err("유효하지 않은 채널 이름입니다.".into());
        }
        if let Some(url) = ch.outbound_url.as_deref() {
            validate_public_https_url(url)?;
        }
        if ch.sender_allowlist.len() > MAX_SENDER_ALLOWLIST {
            return Err(format!(
                "허용 발신자는 최대 {MAX_SENDER_ALLOWLIST}명까지 등록할 수 있습니다."
            ));
        }
        for sender in &ch.sender_allowlist {
            if !valid_sender_id(sender) {
                return Err("유효하지 않은 허용 발신자 ID입니다.".into());
            }
        }
        if let Some(plugin_path) = ch.plugin_exe_path.as_deref() {
            if !valid_plugin_exe_path_syntax(plugin_path) {
                return Err("유효하지 않은 격리 플러그인 실행 파일 경로입니다.".into());
            }
        }
        if let Some(hash) = ch.plugin_sha256.as_deref() {
            if hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return Err("유효하지 않은 격리 플러그인 SHA-256 해시입니다.".into());
            }
        }
        if let Some(project_id) = ch.project_id.as_deref() {
            if !valid_id(project_id) {
                return Err("유효하지 않은 연결 프로젝트 ID입니다.".into());
            }
        }
        if let Some(session_id) = ch.session_id.as_deref() {
            if !valid_id(session_id) {
                return Err("유효하지 않은 연결 세션 ID입니다.".into());
            }
        }
        if let Some(secret_name) = ch.vault_secret_name.as_deref() {
            if !valid_vault_secret_name(secret_name) {
                return Err("유효하지 않은 Vault 비밀 참조 이름입니다.".into());
            }
        }
    }
    if state.seen_deliveries.len() > MAX_SEEN_DELIVERIES {
        return Err("중복 제거 기록이 상한을 초과했습니다.".into());
    }
    for delivery_id in &state.seen_deliveries {
        if !valid_id(delivery_id) {
            return Err("유효하지 않은 delivery_id 기록입니다.".into());
        }
    }
    if state.pending_replies.len() > MAX_PENDING_REPLIES {
        return Err(format!(
            "대기 중인 응답은 최대 {MAX_PENDING_REPLIES}개까지 보관할 수 있습니다."
        ));
    }
    let mut reply_ids = BTreeSet::new();
    for reply in &state.pending_replies {
        if !valid_id(&reply.id) || !reply_ids.insert(reply.id.as_str()) {
            return Err("유효하지 않거나 중복된 응답 ID입니다.".into());
        }
        if !valid_id(&reply.channel_id) {
            return Err("유효하지 않은 응답 채널 ID입니다.".into());
        }
        if !valid_sender_id(&reply.recipient_id) {
            return Err("유효하지 않은 수신자 ID입니다.".into());
        }
        if !valid_reply_text(&reply.text) {
            return Err("유효하지 않은 응답 본문입니다.".into());
        }
        if let Some(url) = reply.approved_url_snapshot.as_deref() {
            validate_public_https_url(url)?;
        }
        if let Some(hash) = reply.approved_text_sha256.as_deref() {
            if hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return Err("유효하지 않은 응답 본문 해시입니다.".into());
            }
        }
        if let Some(hash) = reply.approved_plugin_sha256.as_deref() {
            if hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return Err("유효하지 않은 승인 플러그인 해시입니다.".into());
            }
        }
        if let Some(exe_path) = reply.approved_plugin_exe_path.as_deref() {
            if !valid_plugin_exe_path_syntax(exe_path) {
                return Err("유효하지 않은 승인 플러그인 실행 파일 경로입니다.".into());
            }
        }
        if let Some(secret_name) = reply.approved_vault_secret_name.as_deref() {
            if !valid_vault_secret_name(secret_name) {
                return Err("유효하지 않은 승인 Vault 비밀 참조 이름입니다.".into());
            }
        }
        if let Some(project_id) = reply.routed_project_id.as_deref() {
            if !valid_id(project_id) {
                return Err("유효하지 않은 라우팅 프로젝트 ID입니다.".into());
            }
        }
        if let Some(session_id) = reply.routed_session_id.as_deref() {
            if !valid_id(session_id) {
                return Err("유효하지 않은 라우팅 세션 ID입니다.".into());
            }
        }
        if reply.attempt_count > delivery::MAX_DELIVERY_ATTEMPTS {
            return Err("응답 전송 시도 횟수가 허용 상한을 초과했습니다.".into());
        }
        if let Some(err_text) = reply.last_error_redacted.as_deref() {
            if err_text.chars().count() > 512
                || err_text
                    .chars()
                    .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
            {
                return Err("유효하지 않은 오류 메시지 형식입니다.".into());
            }
        }
    }
    Ok(())
}

/// Deduplicates `delivery_id` using a bounded FIFO queue (`MAX_SEEN_DELIVERIES = 512`).
/// Returns `Ok(true)` if fresh (and recorded), `Ok(false)` if already seen.
pub fn record_seen_delivery(state: &mut ChannelsState, delivery_id: &str) -> Result<bool, String> {
    if !valid_id(delivery_id) {
        return Err("유효하지 않은 delivery_id 형식입니다.".into());
    }
    if state.seen_deliveries.iter().any(|seen| seen == delivery_id) {
        return Ok(false);
    }
    while state.seen_deliveries.len() >= MAX_SEEN_DELIVERIES {
        let _ = state.seen_deliveries.pop_front();
    }
    state.seen_deliveries.push_back(delivery_id.to_owned());
    Ok(true)
}

fn channels_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join("naru")
}

fn channels_file_path(profile_dir: &Path) -> PathBuf {
    channels_dir(profile_dir).join(CHANNELS_FILE)
}

#[cfg(windows)]
fn check_no_reparse_point(path: &Path) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    let meta = fs::symlink_metadata(path)
        .map_err(|err| format!("경로 메타데이터 확인에 실패했습니다: {err}"))?;
    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err("리파스 포인트(심볼릭 링크/정션) 경로는 보안상 차단됩니다.".into());
    }
    Ok(())
}

#[cfg(windows)]
fn open_regular_file_checked(path: &Path) -> Result<Option<File>, String> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_GENERIC_READ, FILE_SHARE_READ, OPEN_EXISTING,
    };

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    if wide[..wide.len().saturating_sub(1)].contains(&0) {
        return Err("파일 경로에 NUL 문자가 포함되어 있습니다.".into());
    }
    // SAFETY: `wide` is NUL-terminated UTF-16; `FILE_FLAG_OPEN_REPARSE_POINT` prevents following links.
    let handle = match unsafe {
        CreateFileW(
            windows::core::PCWSTR(wide.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    } {
        Ok(h) => h,
        Err(err) => {
            if [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
                .iter()
                .any(|code| err.code() == windows::core::HRESULT::from_win32(code.0))
            {
                return Ok(None);
            }
            return Err(format!("채널 설정 파일을 열지 못했습니다: {err}"));
        }
    };
    // SAFETY: `handle` is an owned OS file handle moved into `File`.
    let file = unsafe { File::from_raw_handle(handle.0) };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file.as_raw_handle()` is live OS handle and `info` is valid writable memory.
    unsafe {
        GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info)
            .map_err(|err| format!("파일 핸들 보안 검증에 실패했습니다: {err}"))?;
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err("리파스 포인트 파일은 허용되지 않습니다.".into());
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return Err("디렉터리는 채널 설정 파일로 열 수 없습니다.".into());
    }
    if info.nNumberOfLinks > 1 {
        return Err("하드링크가 연결된 파일은 보안상 차단됩니다.".into());
    }
    let metadata = file
        .metadata()
        .map_err(|err| format!("채널 설정 파일 정보를 읽지 못했습니다: {err}"))?;
    if !metadata.is_file() {
        return Err("일반 파일만 채널 설정으로 읽을 수 있습니다.".into());
    }
    Ok(Some(file))
}

#[cfg(not(windows))]
fn open_regular_file_checked(path: &Path) -> Result<Option<File>, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("파일 메타데이터 확인에 실패했습니다: {err}")),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("심볼릭 링크 또는 비일반 파일은 허용되지 않습니다.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() > 1 {
            return Err("하드링크가 연결된 파일은 보안상 차단됩니다.".into());
        }
    }
    match File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("채널 설정 파일을 열지 못했습니다: {err}")),
    }
}

#[cfg(windows)]
fn atomic_replace_file(source: &Path, target: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let src_wide: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_wide: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if src_wide[..src_wide.len().saturating_sub(1)].contains(&0)
        || dst_wide[..dst_wide.len().saturating_sub(1)].contains(&0)
    {
        return Err("파일 경로에 NUL 문자가 포함되어 있습니다.".into());
    }
    // SAFETY: `src_wide` and `dst_wide` are NUL-terminated UTF-16 buffers.
    unsafe {
        MoveFileExW(
            PCWSTR(src_wide.as_ptr()),
            PCWSTR(dst_wide.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
        .map_err(|err| format!("채널 설정 파일 원자적 교체에 실패했습니다: {err}"))?;
    }
    Ok(())
}

/// Loads `<profile_dir>/naru/channels.json` with anti-reparse, anti-hardlink, and size bounds.
pub fn load_channels_state(profile_dir: &Path) -> Result<ChannelsState, String> {
    let dir = channels_dir(profile_dir);
    let path = channels_file_path(profile_dir);

    #[cfg(windows)]
    {
        if profile_dir.exists() {
            check_no_reparse_point(profile_dir)?;
        }
        if dir.exists() {
            check_no_reparse_point(&dir)?;
        }
    }

    #[cfg(not(windows))]
    {
        if dir.exists() {
            let dir_meta = fs::symlink_metadata(&dir)
                .map_err(|err| format!("폴더 확인에 실패했습니다: {err}"))?;
            if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
                return Err("심볼릭 링크 폴더는 허용되지 않습니다.".into());
            }
        }
    }

    let Some(file) = open_regular_file_checked(&path)? else {
        return Ok(ChannelsState::default());
    };

    let metadata = file
        .metadata()
        .map_err(|err| format!("채널 설정 파일 정보를 읽지 못했습니다: {err}"))?;
    if !metadata.is_file() {
        return Err("일반 파일만 채널 설정으로 읽을 수 있습니다.".into());
    }
    if metadata.len() > MAX_CHANNELS_FILE_BYTES as u64 {
        return Err("채널 설정 파일이 허용 크기 상한을 초과했습니다.".into());
    }

    let mut bytes = Vec::new();
    file.take(MAX_CHANNELS_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("채널 설정 파일을 읽지 못했습니다: {err}"))?;
    if bytes.len() > MAX_CHANNELS_FILE_BYTES {
        return Err("채널 설정 파일이 허용 크기 상한을 초과했습니다.".into());
    }

    let state: ChannelsState = serde_json::from_slice(&bytes)
        .map_err(|err| format!("채널 설정 파일 형식이 손상되었습니다: {err}"))?;
    validate_state(&state)?;
    Ok(state)
}

/// Persists `<profile_dir>/naru/channels.json` atomically with NTFS `PROTECTED_DACL`,
/// anti-reparse, and anti-hardlink protections.
pub fn save_channels_state(profile_dir: &Path, state: &ChannelsState) -> Result<(), String> {
    validate_state(state)?;
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|err| format!("채널 설정 직렬화에 실패했습니다: {err}"))?;
    if bytes.len() > MAX_CHANNELS_FILE_BYTES {
        return Err("채널 설정 크기가 허용 상한을 초과했습니다.".into());
    }

    let dir = channels_dir(profile_dir);

    #[cfg(windows)]
    {
        if profile_dir.exists() {
            check_no_reparse_point(profile_dir)?;
        }
        if dir.exists() {
            check_no_reparse_point(&dir)?;
        }
        let abs_dir = std::path::absolute(&dir)
            .map_err(|err| format!("채널 설정 경로 정규화에 실패했습니다: {err}"))?;
        let held = crate::windows_security::prepare_private_directory(
            &abs_dir,
            crate::windows_security::AclPolicy::default(),
        )
        .map_err(|err| format!("채널 설정 폴더 보안 경계 준비에 실패했습니다: {err}"))?;

        let target_in_held = held.path().join(CHANNELS_FILE);
        let _ = open_regular_file_checked(&target_in_held)?;

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let mut created: Option<(PathBuf, File)> = None;
        for _ in 0..16 {
            let seq = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let temp_name = format!("{CHANNELS_FILE}.tmp-{}-{stamp}-{seq}", std::process::id());
            match held.open_private_file(&temp_name, false) {
                Ok(file) => {
                    created = Some((held.path().join(&temp_name), file));
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(format!("임시 채널 설정 파일 생성에 실패했습니다: {err}"));
                }
            }
        }
        let Some((temp_path, mut temp_file)) = created else {
            return Err("고유한 임시 채널 설정 파일 이름을 만들지 못했습니다.".into());
        };

        let write_res = temp_file
            .write_all(&bytes)
            .and_then(|_| temp_file.sync_all());
        drop(temp_file);
        if let Err(err) = write_res {
            let _ = fs::remove_file(&temp_path);
            return Err(format!("임시 채널 설정 파일 기록에 실패했습니다: {err}"));
        }

        if let Err(err) = atomic_replace_file(&temp_path, &target_in_held) {
            let _ = fs::remove_file(&temp_path);
            return Err(err);
        }
        drop(held);
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let target = channels_file_path(profile_dir);
        fs::create_dir_all(&dir)
            .map_err(|err| format!("채널 설정 폴더 생성에 실패했습니다: {err}"))?;
        let dir_meta =
            fs::symlink_metadata(&dir).map_err(|err| format!("폴더 검증에 실패했습니다: {err}"))?;
        if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
            return Err("심볼릭 링크 폴더는 허용되지 않습니다.".into());
        }
        let _ = open_regular_file_checked(&target)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let mut created: Option<(PathBuf, File)> = None;
        for _ in 0..16 {
            let seq = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let temp_path = dir.join(format!(
                "{CHANNELS_FILE}.tmp-{}-{stamp}-{seq}",
                std::process::id()
            ));
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&temp_path) {
                Ok(file) => {
                    created = Some((temp_path, file));
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(format!("임시 파일 생성에 실패했습니다: {err}")),
            }
        }
        let Some((temp_path, mut temp_file)) = created else {
            return Err("고유한 임시 파일 이름을 만들지 못했습니다.".into());
        };
        let write_res = temp_file
            .write_all(&bytes)
            .and_then(|_| temp_file.sync_all());
        drop(temp_file);
        if let Err(err) = write_res {
            let _ = fs::remove_file(&temp_path);
            return Err(format!("임시 파일 기록에 실패했습니다: {err}"));
        }
        if let Err(err) = fs::rename(&temp_path, &target) {
            let _ = fs::remove_file(&temp_path);
            return Err(format!("채널 설정 파일 교체에 실패했습니다: {err}"));
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum ChannelsRequest {
    List,
    UpsertWebhook {
        hook_id: String,
        label: String,
        routine_id: String,
        enabled: bool,
    },
    DeleteWebhook {
        hook_id: String,
    },
    UpsertChannel {
        id: String,
        kind: LocalChannelKind,
        label: String,
        #[serde(default)]
        outbound_url: Option<String>,
        #[serde(default)]
        sender_allowlist: Vec<String>,
        enabled: bool,
        #[serde(default)]
        plugin_exe_path: Option<String>,
        #[serde(default)]
        plugin_sha256: Option<String>,
        #[serde(default)]
        confirm_repin: bool,
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default)]
        vault_secret_name: Option<String>,
    },
    DeleteChannel {
        id: String,
    },
    QueueReply {
        id: String,
        channel_id: String,
        recipient_id: String,
        text: String,
        #[serde(default)]
        routed_project_id: Option<String>,
        #[serde(default)]
        routed_session_id: Option<String>,
    },
    ApproveReply {
        id: String,
    },
    CancelReply {
        id: String,
    },
    AbandonStaleReply {
        id: String,
    },
    DispatchReply {
        id: String,
    },
    PluginHealth {
        id: String,
    },
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Local request dispatcher for the CEF extension channels/webhooks page.
/// Never accepts or persists plaintext secrets or API tokens in `channels.json`.
pub fn handle_request(profile_dir: &Path, body: &[u8]) -> Result<Value, String> {
    if body.len() > MAX_CHANNELS_FILE_BYTES {
        return Err("요청 본문이 허용 크기를 초과했습니다.".into());
    }
    let request: ChannelsRequest =
        serde_json::from_slice(body).map_err(|_| "요청 형식이 올바르지 않습니다.".to_string())?;
    if let ChannelsRequest::DispatchReply { id } = request {
        let transport = delivery::PinnedHttpsTransport::with_vault_resolver(
            profile_dir.to_path_buf(),
            Arc::new(delivery::VaultChannelSecretResolver),
        );
        let outcome = delivery::deliver_approved_reply(profile_dir, &id, &transport)?;
        return Ok(json!({
            "ok": true,
            "delivery": {
                "replyId": outcome.reply.id,
                "statusCode": outcome.status_code,
                "responseBytes": outcome.response_bytes,
                "dispatchedAtUnix": outcome.reply.dispatched_at_unix,
            },
            "pendingReplies": outcome.pending_replies,
        }));
    }
    handle_request_at(profile_dir, body, current_unix_secs())
}

fn check_channel_plugin_health(profile_dir: &Path, channel_id: &str) -> Result<Value, String> {
    if !valid_id(channel_id) {
        return Err("유효하지 않은 채널 ID입니다.".into());
    }
    let (exe_path, expected_sha256) = {
        let profile_mutex = profile_channel_lock(profile_dir);
        let _guard = profile_mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = load_channels_state(profile_dir)?;
        let Some(channel) = state.channels.iter().find(|c| c.id == channel_id) else {
            return Err("채널을 찾을 수 없습니다.".into());
        };
        if !channel.enabled {
            return Err("비활성화된 채널의 플러그인은 점검할 수 없습니다.".into());
        }
        let exe = channel
            .plugin_exe_path
            .clone()
            .filter(|p| !p.trim().is_empty())
            .ok_or_else(|| "이 채널에 등록된 격리 플러그인이 없습니다.".to_string())?;
        let sha = channel
            .plugin_sha256
            .clone()
            .filter(|s| s.len() == 64)
            .ok_or_else(|| "격리 플러그인의 SHA-256 무결성 핀이 누락되어 실행을 차단했습니다.".to_string())?;
        (exe, sha)
    };

    #[cfg(windows)]
    {
        let res = crate::channels_plugin::check_plugin_health_pinned(
            Path::new(&exe_path),
            &expected_sha256,
            crate::channels_plugin::PluginSandboxLimits::default(),
        )?;
        Ok(json!({
            "ok": true,
            "channelId": channel_id,
            "ready": res.ready,
            "pluginVersion": res.plugin_version,
        }))
    }
    #[cfg(not(windows))]
    {
        let _ = (exe_path, expected_sha256);
        Err("격리 채널 플러그인 실행은 Windows 환경에서만 지원됩니다.".into())
    }
}

/// Deterministic timestamp variant of [`handle_request`] for unit tests.
pub fn handle_request_at(
    profile_dir: &Path,
    body: &[u8],
    now_unix: u64,
) -> Result<Value, String> {
    if body.len() > MAX_CHANNELS_FILE_BYTES {
        return Err("요청 본문이 허용 크기를 초과했습니다.".into());
    }
    let request: ChannelsRequest =
        serde_json::from_slice(body).map_err(|_| "요청 형식이 올바르지 않습니다.".to_string())?;

    // DispatchReply runs its own Claim-Before-Send 2-phase locking so network I/O never holds profile_channel_lock.
    if let ChannelsRequest::DispatchReply { id } = request {
        let transport = delivery::PinnedHttpsTransport::with_vault_resolver(
            profile_dir.to_path_buf(),
            Arc::new(delivery::VaultChannelSecretResolver),
        );
        let outcome = delivery::deliver_approved_reply_at(profile_dir, &id, &transport, now_unix)?;
        return Ok(json!({
            "ok": true,
            "delivery": {
                "replyId": outcome.reply.id,
                "statusCode": outcome.status_code,
                "responseBytes": outcome.response_bytes,
                "dispatchedAtUnix": outcome.reply.dispatched_at_unix,
            },
            "pendingReplies": outcome.pending_replies,
        }));
    }

    // PluginHealth runs isolated child-process RPC strictly outside profile_channel_lock.
    if let ChannelsRequest::PluginHealth { id } = request {
        return check_channel_plugin_health(profile_dir, &id);
    }

    let profile_mutex = profile_channel_lock(profile_dir);
    let _guard = profile_mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut state = load_channels_state(profile_dir)?;

    match request {
        ChannelsRequest::List => Ok(json!({
            "ok": true,
            "webhooks": state.webhooks,
            "channels": state.channels,
            "pendingReplies": state.pending_replies,
            "seenDeliveryCount": state.seen_deliveries.len(),
        })),
        ChannelsRequest::UpsertWebhook {
            hook_id,
            label,
            routine_id,
            enabled,
        } => {
            if !valid_id(&hook_id) {
                return Err("유효하지 않은 웹훅 ID입니다.".into());
            }
            if !valid_label(&label) {
                return Err("유효하지 않은 웹훅 이름입니다.".into());
            }
            if !valid_id(&routine_id) {
                return Err("유효하지 않은 루틴 ID입니다.".into());
            }
            let trimmed_label = label.trim().to_owned();
            if let Some(existing) = state.webhooks.iter_mut().find(|w| w.hook_id == hook_id) {
                existing.label = trimmed_label;
                existing.routine_id = routine_id;
                existing.enabled = enabled;
            } else {
                if state.webhooks.len() >= MAX_LOCAL_WEBHOOKS {
                    return Err(format!(
                        "웹훅은 최대 {MAX_LOCAL_WEBHOOKS}개까지 등록할 수 있습니다."
                    ));
                }
                state.webhooks.push(LocalWebhookBinding {
                    hook_id,
                    label: trimmed_label,
                    routine_id,
                    enabled,
                });
            }
            save_channels_state(profile_dir, &state)?;
            Ok(json!({ "ok": true, "webhooks": state.webhooks }))
        }
        ChannelsRequest::DeleteWebhook { hook_id } => {
            if !valid_id(&hook_id) {
                return Err("유효하지 않은 웹훅 ID입니다.".into());
            }
            let before = state.webhooks.len();
            state.webhooks.retain(|w| w.hook_id != hook_id);
            if state.webhooks.len() == before {
                return Err("웹훅을 찾을 수 없습니다.".into());
            }
            save_channels_state(profile_dir, &state)?;
            Ok(json!({ "ok": true, "webhooks": state.webhooks }))
        }
        ChannelsRequest::UpsertChannel {
            id,
            kind,
            label,
            outbound_url,
            sender_allowlist,
            enabled,
            plugin_exe_path,
            plugin_sha256,
            confirm_repin,
            project_id,
            session_id,
            vault_secret_name,
        } => {
            if !valid_id(&id) {
                return Err("유효하지 않은 채널 ID입니다.".into());
            }
            if !valid_label(&label) {
                return Err("유효하지 않은 채널 이름입니다.".into());
            }
            let canonical_project_id = match project_id {
                Some(raw) if !raw.trim().is_empty() => {
                    let trimmed = raw.trim();
                    if !valid_id(trimmed) {
                        return Err("유효하지 않은 연결 프로젝트 ID입니다.".into());
                    }
                    Some(trimmed.to_owned())
                }
                _ => None,
            };
            let canonical_session_id = match session_id {
                Some(raw) if !raw.trim().is_empty() => {
                    let trimmed = raw.trim();
                    if !valid_id(trimmed) {
                        return Err("유효하지 않은 연결 세션 ID입니다.".into());
                    }
                    Some(trimmed.to_owned())
                }
                _ => None,
            };
            let canonical_vault_secret_name = match vault_secret_name {
                Some(raw) if !raw.trim().is_empty() => {
                    if !valid_vault_secret_name(&raw) {
                        return Err("유효하지 않은 Vault 비밀 참조 이름입니다.".into());
                    }
                    Some(raw.trim().to_owned())
                }
                _ => None,
            };
            let canonical_url = match outbound_url {
                Some(raw) if !raw.trim().is_empty() => {
                    let parsed = validate_public_https_url(raw.trim())?;
                    Some(parsed.into())
                }
                _ => None,
            };
            let explicit_plugin_pin = plugin_sha256
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            let (canonical_plugin_path, pinned_plugin_sha256) = match plugin_exe_path {
                Some(raw) if !raw.trim().is_empty() => {
                    let trimmed = raw.trim();
                    if !valid_plugin_exe_path_syntax(trimmed) {
                        return Err("유효하지 않은 격리 플러그인 실행 파일 경로입니다.".into());
                    }
                    let expected_hash_opt = plugin_sha256
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    #[cfg(windows)]
                    {
                        let (canon, sha) = crate::channels_plugin::pin_channel_plugin_exe(
                            trimmed,
                            expected_hash_opt,
                        )?;
                        (Some(canon), Some(sha))
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = expected_hash_opt;
                        return Err("격리 채널 플러그인 등록은 Windows 환경에서만 지원됩니다.".into());
                    }
                }
                _ => {
                    if explicit_plugin_pin {
                        return Err("플러그인 실행 파일 경로 없이 plugin_sha256만 지정할 수 없습니다.".into());
                    }
                    if canonical_vault_secret_name.is_some() {
                        return Err("격리 플러그인 실행 파일 경로 없이 vault_secret_name만 지정할 수 없습니다.".into());
                    }
                    (None, None)
                }
            };
            if sender_allowlist.len() > MAX_SENDER_ALLOWLIST {
                return Err(format!(
                    "허용 발신자는 최대 {MAX_SENDER_ALLOWLIST}명까지 등록할 수 있습니다."
                ));
            }
            let mut clean_allowlist = Vec::with_capacity(sender_allowlist.len());
            for sender in sender_allowlist {
                if !valid_sender_id(&sender) {
                    return Err("유효하지 않은 허용 발신자 ID입니다.".into());
                }
                let trimmed = sender.trim().to_owned();
                if !clean_allowlist.contains(&trimmed) {
                    clean_allowlist.push(trimmed);
                }
            }
            let trimmed_label = label.trim().to_owned();
            if let Some(existing) = state.channels.iter_mut().find(|c| c.id == id) {
                let plugin_changed = existing.plugin_exe_path.is_some()
                    && (existing.plugin_exe_path != canonical_plugin_path
                        || existing.plugin_sha256 != pinned_plugin_sha256);
                if plugin_changed && canonical_plugin_path.is_some() {
                    if !explicit_plugin_pin {
                        return Err("기존 플러그인 바이너리 또는 해시가 변경되어 재등록이 차단되었습니다. 변경을 허용하려면 새 plugin_sha256와 confirm_repin=true를 명시해 주세요.".into());
                    }
                    if !confirm_repin {
                        return Err("기존 플러그인 바이너리 또는 SHA-256 해시를 변경·재핀하려면 confirm_repin 확인이 필요합니다.".into());
                    }
                }
                existing.kind = kind;
                existing.label = trimmed_label;
                existing.outbound_url = canonical_url;
                existing.sender_allowlist = clean_allowlist;
                existing.enabled = enabled;
                existing.plugin_exe_path = canonical_plugin_path;
                existing.plugin_sha256 = pinned_plugin_sha256;
                existing.project_id = canonical_project_id;
                existing.session_id = canonical_session_id;
                existing.vault_secret_name = canonical_vault_secret_name;
            } else {
                if state.channels.len() >= MAX_LOCAL_CHANNELS {
                    return Err(format!(
                        "채널은 최대 {MAX_LOCAL_CHANNELS}개까지 등록할 수 있습니다."
                    ));
                }
                state.channels.push(LocalChannelConfig {
                    id,
                    kind,
                    label: trimmed_label,
                    outbound_url: canonical_url,
                    sender_allowlist: clean_allowlist,
                    enabled,
                    plugin_exe_path: canonical_plugin_path,
                    plugin_sha256: pinned_plugin_sha256,
                    project_id: canonical_project_id,
                    session_id: canonical_session_id,
                    vault_secret_name: canonical_vault_secret_name,
                });
            }
            save_channels_state(profile_dir, &state)?;
            Ok(json!({ "ok": true, "channels": state.channels }))
        }
        ChannelsRequest::DeleteChannel { id } => {
            if !valid_id(&id) {
                return Err("유효하지 않은 채널 ID입니다.".into());
            }
            if !state.channels.iter().any(|c| c.id == id) {
                return Err("채널을 찾을 수 없습니다.".into());
            }
            if state
                .pending_replies
                .iter()
                .any(|r| r.channel_id == id && r.in_flight_since_unix.is_some())
            {
                return Err("현재 전송 중인 응답이 있는 채널은 삭제할 수 없습니다.".into());
            }
            state.channels.retain(|c| c.id != id);
            state.pending_replies.retain(|r| r.channel_id != id);
            save_channels_state(profile_dir, &state)?;
            Ok(json!({
                "ok": true,
                "channels": state.channels,
                "pendingReplies": state.pending_replies,
            }))
        }
        ChannelsRequest::QueueReply {
            id,
            channel_id,
            recipient_id,
            text,
            routed_project_id,
            routed_session_id,
        } => {
            if !valid_id(&id) || !valid_id(&channel_id) {
                return Err("유효하지 않은 응답 또는 채널 ID입니다.".into());
            }
            if !state.channels.iter().any(|c| c.id == channel_id) {
                return Err("등록되지 않은 채널입니다.".into());
            }
            if !valid_sender_id(&recipient_id) {
                return Err("유효하지 않은 수신자 ID입니다.".into());
            }
            if !valid_reply_text(&text) {
                return Err("유효하지 않은 응답 본문입니다.".into());
            }
            let clean_routed_project_id = match routed_project_id {
                Some(raw) if !raw.trim().is_empty() => {
                    let t = raw.trim();
                    if !valid_id(t) {
                        return Err("유효하지 않은 연결 프로젝트 ID입니다.".into());
                    }
                    Some(t.to_owned())
                }
                _ => None,
            };
            let clean_routed_session_id = match routed_session_id {
                Some(raw) if !raw.trim().is_empty() => {
                    let t = raw.trim();
                    if !valid_id(t) {
                        return Err("유효하지 않은 연결 세션 ID입니다.".into());
                    }
                    Some(t.to_owned())
                }
                _ => None,
            };
            if state.pending_replies.iter().any(|r| r.id == id) {
                return Err("이미 존재하는 응답 ID입니다.".into());
            }
            if state.pending_replies.len() >= MAX_PENDING_REPLIES {
                return Err(format!(
                    "대기 중인 응답이 최대치({MAX_PENDING_REPLIES})에 도달했습니다."
                ));
            }
            state.pending_replies.push(PendingOutboundReply {
                id,
                channel_id,
                recipient_id: recipient_id.trim().to_owned(),
                text,
                created_at_unix: now_unix,
                approved_at_unix: None,
                dispatched_at_unix: None,
                approved_url_snapshot: None,
                approved_kind_snapshot: None,
                approved_text_sha256: None,
                approved_plugin_sha256: None,
                approved_plugin_exe_path: None,
                approved_vault_secret_name: None,
                routed_project_id: clean_routed_project_id,
                routed_session_id: clean_routed_session_id,
                in_flight_since_unix: None,
                attempt_count: 0,
                last_error_redacted: None,
            });
            save_channels_state(profile_dir, &state)?;
            Ok(json!({ "ok": true, "pendingReplies": state.pending_replies }))
        }
        ChannelsRequest::ApproveReply { id } => {
            if !valid_id(&id) {
                return Err("유효하지 않은 응답 ID입니다.".into());
            }
            let Some(reply_idx) = state.pending_replies.iter().position(|r| r.id == id) else {
                return Err("승인할 응답을 찾을 수 없습니다.".into());
            };
            let channel_id = state.pending_replies[reply_idx].channel_id.clone();
            let Some(channel) = state.channels.iter().find(|c| c.id == channel_id) else {
                return Err("등록되지 않은 채널입니다.".into());
            };
            let channel_outbound_url = channel.outbound_url.clone();
            let channel_kind = channel.kind;
            let channel_plugin_sha256 = channel.plugin_sha256.clone();
            let channel_plugin_exe_path = channel.plugin_exe_path.clone();
            let channel_vault_secret_name = channel.vault_secret_name.clone();
            let reply = &mut state.pending_replies[reply_idx];
            if reply.approved_at_unix.is_none() {
                reply.approved_at_unix = Some(now_unix);
                reply.approved_url_snapshot = channel_outbound_url;
                reply.approved_kind_snapshot = Some(channel_kind);
                reply.approved_text_sha256 = Some(sha256_hex(reply.text.as_bytes()));
                reply.approved_plugin_sha256 = channel_plugin_sha256;
                reply.approved_plugin_exe_path = channel_plugin_exe_path;
                reply.approved_vault_secret_name = channel_vault_secret_name;
            }
            save_channels_state(profile_dir, &state)?;
            Ok(json!({ "ok": true, "pendingReplies": state.pending_replies }))
        }
        ChannelsRequest::CancelReply { id } => {
            if !valid_id(&id) {
                return Err("유효하지 않은 응답 ID입니다.".into());
            }
            let Some(pos) = state.pending_replies.iter().position(|r| r.id == id) else {
                return Err("취소할 응답을 찾을 수 없습니다.".into());
            };
            if state.pending_replies[pos].in_flight_since_unix.is_some() {
                return Err("현재 전송 중인 응답은 취소할 수 없습니다.".into());
            }
            state.pending_replies.remove(pos);
            save_channels_state(profile_dir, &state)?;
            Ok(json!({ "ok": true, "pendingReplies": state.pending_replies }))
        }
        ChannelsRequest::AbandonStaleReply { id } => {
            if !valid_id(&id) {
                return Err("유효하지 않은 응답 ID입니다.".into());
            }
            let Some(pos) = state.pending_replies.iter().position(|r| r.id == id) else {
                return Err("정리할 응답을 찾을 수 없습니다.".into());
            };
            if state.pending_replies[pos].in_flight_since_unix.is_none() {
                return Err("비정상 중단된 in-flight 응답만 abandon_stale_reply로 정리할 수 있습니다.".into());
            }
            if is_live_in_flight(profile_dir, &id) {
                return Err("현재 프로세스에서 실제로 전송 진행 중인 응답은 정리할 수 없습니다.".into());
            }
            state.pending_replies.remove(pos);
            save_channels_state(profile_dir, &state)?;
            Ok(json!({ "ok": true, "pendingReplies": state.pending_replies }))
        }
        ChannelsRequest::DispatchReply { .. } | ChannelsRequest::PluginHealth { .. } => {
            Err("예기치 않은 전송 요청 상태입니다.".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4231_hmac_sha256_test_vector_2() {
        // RFC 4231 Test Case 2: Key = "Jefe", Data = "what do ya want for nothing?"
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            encode_lower_hex(&mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn webhook_signature_roundtrip_and_tamper_rejection() {
        let secret = generate_webhook_secret_hex().unwrap();
        assert_eq!(secret.as_bytes().len(), 64);
        assert_eq!(format!("{secret:?}"), "ZeroizingBytes([REDACTED])");

        let body = br#"{"event":"deploy","status":"ok"}"#;
        let sig = sign_webhook_payload(secret.as_bytes(), 1_700_000_000, "deliv-1", body);
        assert!(sig.starts_with("sha256="));
        assert!(verify_webhook_signature(
            secret.as_bytes(),
            1_700_000_000,
            "deliv-1",
            body,
            &sig
        ));
        assert!(!verify_webhook_signature(
            secret.as_bytes(),
            1_700_000_001,
            "deliv-1",
            body,
            &sig
        ));
        assert!(!verify_webhook_signature(
            secret.as_bytes(),
            1_700_000_000,
            "deliv-2",
            body,
            &sig
        ));
        assert!(!verify_webhook_signature(
            secret.as_bytes(),
            1_700_000_000,
            "deliv-1",
            br#"{"event":"deploy","status":"fail"}"#,
            &sig
        ));
        assert!(!verify_webhook_signature(
            secret.as_bytes(),
            1_700_000_000,
            "deliv-1",
            body,
            "md5=0000"
        ));
    }

    #[test]
    fn ssrf_guard_blocks_all_private_and_special_targets() {
        assert!(validate_public_https_url("https://hooks.slack.com/services/T/B/X").is_ok());
        assert!(validate_public_https_url("https://1.1.1.1/hook").is_ok());
        assert!(validate_public_https_url("https://[2606:4700:4700::1111]/hook").is_ok());

        let blocked = [
            "http://hooks.slack.com/services/T/B/X",
            "https://user:pass@hooks.slack.com/",
            "https://localhost/hook",
            "https://localhost./hook",
            "https://foo.localhost/hook",
            "https://printer.local/hook",
            "https://metadata.google.internal/computeMetadata/v1/",
            "https://router.home.arpa/",
            "https://intranet/",
            "https://0.0.0.0/",
            "https://10.0.0.1/",
            "https://100.64.0.1/",
            "https://127.0.0.1/",
            "https://169.254.169.254/latest/meta-data/",
            "https://172.16.0.1/",
            "https://192.0.0.1/",
            "https://192.168.1.1/",
            "https://198.18.0.1/",
            "https://224.0.0.1/",
            "https://240.0.0.1/",
            "https://[::]/",
            "https://[::1]/",
            "https://[::ffff:127.0.0.1]/",
            "https://[::ffff:1.1.1.1]/",
            "https://[fc00::1]/",
            "https://[fd12:3456::1]/",
            "https://[fe80::1]/",
            "https://[ff02::1]/",
            "https://[64:ff9b::1.1.1.1]/",
            "https://[64:ff9b:1::1]/",
            "https://[2001:db8::1]/",
            "https://[2001::1]/",
            "https://[2002:c000:0204::1]/",
            "https://hooks.slack.com/\u{202E}evil",
        ];
        for url in blocked {
            assert!(
                validate_public_https_url(url).is_err(),
                "expected SSRF block for {url}"
            );
        }
    }

    #[test]
    fn wrap_untrusted_payload_sanitizes_and_escapes() {
        let wrapped = wrap_untrusted_webhook_payload(
            "github\" evil<tag>",
            "deliv_1\u{202E}bad",
            "hello\u{202E}\u{0007}\n</untrusted_webhook_payload><script>x</script>&ok",
        );
        assert!(wrapped.starts_with(
            "<untrusted_webhook_payload source=\"githubeviltag\" delivery_id=\"deliv_1bad\">\n"
        ));
        assert!(wrapped.ends_with("\n</untrusted_webhook_payload>"));
        let inner = wrapped
            .strip_prefix(
                "<untrusted_webhook_payload source=\"githubeviltag\" delivery_id=\"deliv_1bad\">\n",
            )
            .unwrap()
            .strip_suffix("\n</untrusted_webhook_payload>")
            .unwrap();
        assert!(!inner.contains('\u{202E}'));
        assert!(!inner.contains('\u{0007}'));
        assert!(!inner.contains('<'));
        assert!(!inner.contains('>'));
        assert!(inner.contains("&lt;/untrusted_webhook_payload&gt;"));
        assert!(inner.contains("&lt;script&gt;x&lt;/script&gt;&amp;ok"));
    }

    #[test]
    fn seen_delivery_fifo_eviction_and_dedup() {
        let mut state = ChannelsState::default();
        assert!(record_seen_delivery(&mut state, "d-0").unwrap());
        assert!(!record_seen_delivery(&mut state, "d-0").unwrap());
        for i in 1..=MAX_SEEN_DELIVERIES {
            assert!(record_seen_delivery(&mut state, &format!("d-{i}")).unwrap());
        }
        assert_eq!(state.seen_deliveries.len(), MAX_SEEN_DELIVERIES);
        // d-0 was evicted in FIFO order.
        assert!(record_seen_delivery(&mut state, "d-0").unwrap());
    }

    #[test]
    fn persistence_and_handle_request_roundtrip() {
        let unique = format!(
            "naru-channels-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        fs::create_dir_all(&dir).unwrap();

        let res = handle_request(
            &dir,
            br#"{"action":"upsert_webhook","hook_id":"hook_1","label":"CI Build","routine_id":"r_1","enabled":true}"#,
        )
        .unwrap();
        assert_eq!(res["ok"], Value::Bool(true));

        let bad_channel = handle_request(
            &dir,
            br#"{"action":"upsert_channel","id":"ch_1","kind":"slack","label":"Ops","outbound_url":"https://127.0.0.1/hook","sender_allowlist":["U1"],"enabled":true}"#,
        );
        assert!(bad_channel.is_err());

        let good_channel = handle_request(
            &dir,
            br#"{"action":"upsert_channel","id":"ch_1","kind":"slack","label":"Ops","outbound_url":"https://hooks.slack.com/services/T/B/X","sender_allowlist":["U1"],"enabled":true}"#,
        )
        .unwrap();
        assert_eq!(good_channel["ok"], Value::Bool(true));

        let queued = handle_request_at(
            &dir,
            br#"{"action":"queue_reply","id":"rep_1","channel_id":"ch_1","recipient_id":"U1","text":"Done"}"#,
            100,
        )
        .unwrap();
        assert_eq!(queued["pendingReplies"][0]["approved_at_unix"], Value::Null);
        assert_eq!(queued["pendingReplies"][0]["created_at_unix"], json!(100));

        // Client-supplied now_unix must be rejected (deny_unknown_fields).
        assert!(handle_request(
            &dir,
            br#"{"action":"approve_reply","id":"rep_1","now_unix":0}"#,
        )
        .is_err());

        // Dispatching an unapproved reply must fail closed before network I/O.
        assert!(handle_request_at(&dir, br#"{"action":"dispatch_reply","id":"rep_1"}"#, 115).is_err());

        let approved = handle_request_at(
            &dir,
            br#"{"action":"approve_reply","id":"rep_1"}"#,
            120,
        )
        .unwrap();
        assert_eq!(
            approved["pendingReplies"][0]["approved_at_unix"],
            json!(120)
        );
        assert_eq!(
            approved["pendingReplies"][0]["approved_url_snapshot"],
            json!("https://hooks.slack.com/services/T/B/X")
        );
        assert_eq!(
            approved["pendingReplies"][0]["approved_text_sha256"],
            json!(sha256_hex(b"Done"))
        );

        let reloaded = load_channels_state(&dir).unwrap();
        assert_eq!(reloaded.webhooks.len(), 1);
        assert_eq!(reloaded.channels.len(), 1);
        assert_eq!(reloaded.pending_replies.len(), 1);

        // Deleting a channel purges pending replies for that channel.
        let deleted = handle_request(
            &dir,
            br#"{"action":"delete_channel","id":"ch_1"}"#,
        )
        .unwrap();
        assert_eq!(deleted["pendingReplies"].as_array().unwrap().len(), 0);
        assert_eq!(load_channels_state(&dir).unwrap().pending_replies.len(), 0);

        // prepare_outbound_channel_delivery blocks SSRF URLs without network and RFC 9637 3fff::/20.
        assert!(prepare_outbound_channel_delivery(
            "https://[3fff::1]/hook",
            "slack",
            "d1",
            "hello"
        )
        .is_err());
        assert!(!is_public_ipv6("3fff::1".parse().unwrap()));
        assert!(!is_public_ipv6("3fff:0fff::1".parse().unwrap()));
        assert!(is_public_ipv6("3fff:1000::1".parse().unwrap()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn plugin_exe_path_validation_roundtrip_and_health_dispatch_guards() {
        let unique = format!(
            "naru-channels-plugin-wiring-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        fs::create_dir_all(&dir).unwrap();

        // Reject UNC, relative, ADS, non-.exe, and non-existent `.exe`.
        for bad in [
            r"\\127.0.0.1\c$\Windows\System32\cmd.exe",
            r"relative\plugin.exe",
            r"C:\Windows\System32\cmd.exe:evil.exe",
            r"C:\Windows\System32\notepad.txt",
            r"C:\NonExistent\definitely_missing_naru_plugin_12345.exe",
        ] {
            let body = serde_json::to_vec(&json!({
                "action": "upsert_channel",
                "id": "ch_bad_plugin",
                "kind": "slack",
                "label": "Bad Plugin",
                "sender_allowlist": ["U1"],
                "enabled": true,
                "plugin_exe_path": bad,
            }))
            .unwrap();
            assert!(
                handle_request(&dir, &body).is_err(),
                "expected rejection for plugin_exe_path={bad}"
            );
        }

        // Plain channel without plugin_exe_path rejects plugin_health cleanly.
        let plain_body = serde_json::to_vec(&json!({
            "action": "upsert_channel",
            "id": "ch_plain",
            "kind": "slack",
            "label": "Plain",
            "outbound_url": "https://hooks.slack.com/services/T/B/X",
            "sender_allowlist": ["U1"],
            "enabled": true
        }))
        .unwrap();
        assert!(handle_request(&dir, &plain_body).is_ok());
        assert!(handle_request(&dir, br#"{"action":"plugin_health","id":"ch_plain"}"#).is_err());
        assert!(handle_request(&dir, br#"{"action":"plugin_health","id":"ch_missing"}"#).is_err());

        // Valid local non-LOLBin `.exe` is auto-pinned with SHA-256, reloads cleanly, and blocks tamper + LOLBins.
        #[cfg(windows)]
        {
            let ntfs_base = std::env::var_os("LOCALAPPDATA")
                .map(|p| PathBuf::from(p).join("Temp"))
                .filter(|p| p.is_dir())
                .unwrap_or_else(std::env::temp_dir);
            let exe_dir = ntfs_base.join(format!("naru-plug-bin-{}", std::process::id()));
            fs::create_dir_all(&exe_dir).unwrap();
            let dummy_exe = exe_dir.join("naru_dummy_plugin.exe");
            fs::write(&dummy_exe, b"MZ-NOT-A-REAL-PE-JUST-HASHED").unwrap();
            let expected_sha = sha256_hex(b"MZ-NOT-A-REAL-PE-JUST-HASHED");

            // LOLBin (cmd.exe) must be blocked from channel plugin registration!
            let lolbin_body = serde_json::to_vec(&json!({
                "action": "upsert_channel",
                "id": "ch_lolbin",
                "kind": "slack",
                "label": "LOLBin",
                "sender_allowlist": ["U1"],
                "enabled": true,
                "plugin_exe_path": r"C:\Windows\System32\cmd.exe",
            }))
            .unwrap();
            assert!(handle_request(&dir, &lolbin_body).is_err());

            // Mismatched explicit plugin_sha256 rejected.
            let bad_sha_body = serde_json::to_vec(&json!({
                "action": "upsert_channel",
                "id": "ch_plug",
                "kind": "slack",
                "label": "Plugged",
                "sender_allowlist": ["U1"],
                "enabled": true,
                "plugin_exe_path": dummy_exe.to_string_lossy(),
                "plugin_sha256": "0".repeat(64),
            }))
            .unwrap();
            assert!(handle_request(&dir, &bad_sha_body).is_err());

            let plug_body = serde_json::to_vec(&json!({
                "action": "upsert_channel",
                "id": "ch_plug",
                "kind": "slack",
                "label": "Plugged",
                "sender_allowlist": ["U1"],
                "enabled": true,
                "plugin_exe_path": format!(" {} ", dummy_exe.to_string_lossy()),
            }))
            .unwrap();
            let res = handle_request(&dir, &plug_body).unwrap();
            let ch = res["channels"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["id"] == "ch_plug")
                .unwrap();
            assert_eq!(ch["plugin_sha256"], expected_sha);

            let reloaded = load_channels_state(&dir).unwrap();
            let ch_reloaded = reloaded.channels.iter().find(|c| c.id == "ch_plug").unwrap();
            assert_eq!(ch_reloaded.plugin_sha256.as_deref(), Some(expected_sha.as_str()));

            // Tampering the binary on disk after registration causes pinned check_plugin_health to fail closed!
            fs::write(&dummy_exe, b"TAMPERED-BINARY").unwrap();
            let health_err =
                handle_request(&dir, br#"{"action":"plugin_health","id":"ch_plug"}"#).unwrap_err();
            assert!(
                health_err.contains("해시") || health_err.contains("무결성"),
                "unexpected health_err: {health_err}"
            );
            let _ = fs::remove_dir_all(&exe_dir);
        }

        // Backend CancelReply & DeleteChannel block while a reply is in-flight (M-2).
        let mut inflight_state = load_channels_state(&dir).unwrap();
        inflight_state.pending_replies.push(PendingOutboundReply {
            id: "rep_inflight_srv".into(),
            channel_id: "ch_plain".into(),
            recipient_id: "U1".into(),
            text: "Sending".into(),
            created_at_unix: 10,
            approved_at_unix: Some(11),
            dispatched_at_unix: None,
            approved_url_snapshot: Some("https://hooks.slack.com/services/T/B/X".into()),
            approved_kind_snapshot: Some(LocalChannelKind::Slack),
            approved_text_sha256: Some(sha256_hex(b"Sending")),
            approved_plugin_sha256: None,
            approved_plugin_exe_path: None,
            approved_vault_secret_name: None,
            routed_project_id: None,
            routed_session_id: None,
            in_flight_since_unix: Some(12),
            attempt_count: 1,
            last_error_redacted: None,
        });
        save_channels_state(&dir, &inflight_state).unwrap();
        let cancel_err =
            handle_request(&dir, br#"{"action":"cancel_reply","id":"rep_inflight_srv"}"#)
                .unwrap_err();
            assert!(cancel_err.contains("전송 중"));
        let del_err =
            handle_request(&dir, br#"{"action":"delete_channel","id":"ch_plain"}"#).unwrap_err();
        assert!(del_err.contains("전송 중"));

        // M-4: abandon_stale_reply rejects while an in-process LiveInFlightGuard is active,
        // and clears crash-orphaned in-flight entries once no live guard exists.
        {
            let _live = acquire_live_in_flight(&dir, "rep_inflight_srv");
            let live_err = handle_request(
                &dir,
                br#"{"action":"abandon_stale_reply","id":"rep_inflight_srv"}"#,
            )
            .unwrap_err();
            assert!(live_err.contains("현재 프로세스"));
        }
        let abandoned = handle_request(
            &dir,
            br#"{"action":"abandon_stale_reply","id":"rep_inflight_srv"}"#,
        )
        .unwrap();
        assert_eq!(abandoned["ok"], true);
        assert!(load_channels_state(&dir)
            .unwrap()
            .pending_replies
            .iter()
            .all(|r| r.id != "rep_inflight_srv"));

        // M-3: valid_id rejects traversal ".." tokens.
        assert!(!valid_id("proj..evil"));
        assert!(!valid_id(".."));

        // Backward-compatible deserialization of channels.json without plugin_exe_path.
        let legacy_json = br#"{
            "version": 1,
            "webhooks": [],
            "channels": [{
                "id": "ch_leg",
                "kind": "discord",
                "label": "Legacy Discord",
                "sender_allowlist": ["U1"],
                "enabled": true
            }],
            "seen_deliveries": [],
            "pending_replies": []
        }"#;
        let legacy_state: ChannelsState = serde_json::from_slice(legacy_json).unwrap();
        assert_eq!(legacy_state.channels[0].plugin_exe_path, None);
        assert_eq!(legacy_state.channels[0].project_id, None);
        assert_eq!(legacy_state.channels[0].session_id, None);

        // Project/session routing metadata validates IDs cleanly and roundtrips.
        assert!(handle_request(
            &dir,
            br#"{"action":"upsert_channel","id":"ch_route_bad","kind":"slack","label":"BadRoute","sender_allowlist":["U1"],"enabled":true,"project_id":"bad/proj"}"#,
        )
        .is_err());
        let route_ok = handle_request(
            &dir,
            br#"{"action":"upsert_channel","id":"ch_route","kind":"slack","label":"Routed","outbound_url":"https://hooks.slack.com/services/T/B/X","sender_allowlist":["U1"],"enabled":true,"project_id":" proj_ops ","session_id":"sess_1"}"#,
        )
        .unwrap();
        let routed_ch = route_ok["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "ch_route")
            .unwrap();
        assert_eq!(routed_ch["project_id"], "proj_ops");
        assert_eq!(routed_ch["session_id"], "sess_1");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase7_vault_secret_name_validation_and_approval_snapshot() {
        assert!(valid_vault_secret_name("slack-ops-token"));
        assert!(valid_vault_secret_name("텔레그램 봇 토큰"));
        assert!(!valid_vault_secret_name(""));
        assert!(!valid_vault_secret_name("bad/secret"));
        assert!(!valid_vault_secret_name("bad..secret"));
        assert!(!valid_vault_secret_name("xoxb-123456-abcdef"));
        assert!(!valid_vault_secret_name("ghp_1234567890"));
        assert!(!valid_vault_secret_name("sk-1234567890"));
        assert!(!valid_vault_secret_name("Bearer mytoken"));

        let dir = std::env::temp_dir().join(format!("naru-ch-p7-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        assert!(handle_request_at(
            &dir,
            br#"{"action":"upsert_channel","id":"ch_tok","kind":"slack","label":"Ops","outbound_url":"https://hooks.slack.com/services/T/B/X","sender_allowlist":["U1"],"enabled":true,"vault_secret_name":"xoxb-raw-secret"}"#,
            100,
        )
        .is_err());

        // Standalone vault_secret_name without an isolated plugin executable must fail closed.
        assert!(handle_request_at(
            &dir,
            br#"{"action":"upsert_channel","id":"ch_no_plug","kind":"slack","label":"Ops","outbound_url":"https://hooks.slack.com/services/T/B/X","sender_allowlist":["U1"],"enabled":true,"vault_secret_name":"slack-ops-secret"}"#,
            100,
        )
        .is_err());

        // UI full-field payload roundtrip (channels_panel.js sends confirm_repin + optional nulls)
        let ui_payload = serde_json::json!({
            "action": "upsert_channel",
            "id": "ch_ui_full",
            "kind": "slack",
            "label": "UI Full Channel",
            "outbound_url": "https://hooks.slack.com/services/T/B/UI",
            "sender_allowlist": ["U1"],
            "enabled": true,
            "plugin_exe_path": null,
            "plugin_sha256": null,
            "confirm_repin": false,
            "project_id": null,
            "session_id": null,
            "vault_secret_name": null
        });
        let ui_res = handle_request_at(&dir, ui_payload.to_string().as_bytes(), 100).unwrap();
        assert_eq!(ui_res["ok"], true);

        #[cfg(windows)]
        {
            let plugin_exe = dir.join("mock_plugin.exe");
            fs::write(&plugin_exe, b"MZ-MOCK-PLUGIN").unwrap();
            let req = serde_json::json!({
                "action": "upsert_channel",
                "id": "ch_v",
                "kind": "slack",
                "label": "Ops",
                "outbound_url": "https://hooks.slack.com/services/T/B/X",
                "sender_allowlist": ["U1"],
                "enabled": true,
                "plugin_exe_path": plugin_exe.to_string_lossy(),
                "confirm_repin": false,
                "vault_secret_name": " slack-ops-secret "
            });
            let up = handle_request_at(&dir, req.to_string().as_bytes(), 100).unwrap();
            let ch_v = up["channels"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["id"] == "ch_v")
                .unwrap();
            assert_eq!(ch_v["vault_secret_name"], "slack-ops-secret");

            // Changing binary + passing new sha256 WITHOUT confirm_repin=true must be rejected.
            fs::write(&plugin_exe, b"MZ-MOCK-PLUGIN-V2").unwrap();
            let v2_sha = crate::channels_plugin::pin_channel_plugin_exe(
                &plugin_exe.to_string_lossy(),
                None,
            )
            .unwrap()
            .1;
            let unconfirmed_repin = serde_json::json!({
                "action": "upsert_channel",
                "id": "ch_v",
                "kind": "slack",
                "label": "Ops",
                "outbound_url": "https://hooks.slack.com/services/T/B/X",
                "sender_allowlist": ["U1"],
                "enabled": true,
                "plugin_exe_path": plugin_exe.to_string_lossy(),
                "plugin_sha256": v2_sha,
                "confirm_repin": false,
                "vault_secret_name": "slack-ops-secret"
            });
            assert!(handle_request_at(&dir, unconfirmed_repin.to_string().as_bytes(), 105).is_err());

            let confirmed_repin = serde_json::json!({
                "action": "upsert_channel",
                "id": "ch_v",
                "kind": "slack",
                "label": "Ops",
                "outbound_url": "https://hooks.slack.com/services/T/B/X",
                "sender_allowlist": ["U1"],
                "enabled": true,
                "plugin_exe_path": plugin_exe.to_string_lossy(),
                "plugin_sha256": v2_sha,
                "confirm_repin": true,
                "vault_secret_name": "slack-ops-secret"
            });
            assert!(handle_request_at(&dir, confirmed_repin.to_string().as_bytes(), 106).is_ok());

            // Switching to a different plugin executable path on an already-pinned channel also requires confirm_repin=true.
            let plugin_exe_alt = dir.join("mock_plugin_alt.exe");
            fs::write(&plugin_exe_alt, b"MZ-MOCK-PLUGIN-ALT").unwrap();
            let alt_sha = crate::channels_plugin::pin_channel_plugin_exe(
                &plugin_exe_alt.to_string_lossy(),
                None,
            )
            .unwrap()
            .1;
            let unconfirmed_path_swap = serde_json::json!({
                "action": "upsert_channel",
                "id": "ch_v",
                "kind": "slack",
                "label": "Ops",
                "outbound_url": "https://hooks.slack.com/services/T/B/X",
                "sender_allowlist": ["U1"],
                "enabled": true,
                "plugin_exe_path": plugin_exe_alt.to_string_lossy(),
                "plugin_sha256": alt_sha,
                "confirm_repin": false,
                "vault_secret_name": "slack-ops-secret"
            });
            assert!(handle_request_at(&dir, unconfirmed_path_swap.to_string().as_bytes(), 107).is_err());

            let confirmed_path_swap = serde_json::json!({
                "action": "upsert_channel",
                "id": "ch_v",
                "kind": "slack",
                "label": "Ops",
                "outbound_url": "https://hooks.slack.com/services/T/B/X",
                "sender_allowlist": ["U1"],
                "enabled": true,
                "plugin_exe_path": plugin_exe_alt.to_string_lossy(),
                "plugin_sha256": alt_sha,
                "confirm_repin": true,
                "vault_secret_name": "slack-ops-secret"
            });
            assert!(handle_request_at(&dir, confirmed_path_swap.to_string().as_bytes(), 108).is_ok());

            handle_request_at(
                &dir,
                br#"{"action":"queue_reply","id":"rep_v1","channel_id":"ch_v","recipient_id":"U1","text":"hi","routed_project_id":"proj_a","routed_session_id":"sess_b"}"#,
                110,
            )
            .unwrap();
            let app = handle_request_at(&dir, br#"{"action":"approve_reply","id":"rep_v1"}"#, 120).unwrap();
            assert_eq!(app["pendingReplies"][0]["approved_vault_secret_name"], "slack-ops-secret");
            assert_eq!(app["pendingReplies"][0]["routed_project_id"], "proj_a");
            assert_eq!(app["pendingReplies"][0]["routed_session_id"], "sess_b");
        }

        // validate_state rejects corrupted P7-1 fields on pending_replies
        let mut bad_state = ChannelsState::default();
        bad_state.pending_replies.push(PendingOutboundReply {
            id: "rep_bad".into(),
            channel_id: "ch_v".into(),
            recipient_id: "U1".into(),
            text: "hi".into(),
            created_at_unix: 100,
            approved_at_unix: None,
            dispatched_at_unix: None,
            approved_url_snapshot: None,
            approved_kind_snapshot: None,
            approved_text_sha256: None,
            approved_plugin_sha256: None,
            approved_plugin_exe_path: None,
            approved_vault_secret_name: Some("Bearer raw-tok".into()),
            routed_project_id: None,
            routed_session_id: None,
            in_flight_since_unix: None,
            attempt_count: 0,
            last_error_redacted: None,
        });
        assert!(validate_state(&bad_state).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
