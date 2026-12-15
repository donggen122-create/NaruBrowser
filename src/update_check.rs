//! Public GA update manifest verification, SemVer 2.0.0 ordering, and
//! anti-TOCTOU artifact verification (Track G2).

use std::cmp::Ordering;
use std::fmt;
use std::io::Read;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
use url::{Host, Url};

use crate::integrity::{SignaturePolicy, SignatureStatus, EXPECTED_PUBLISHER_SHA256};

/// Maximum JSON request body accepted by `handle_update_request`.
pub const MAX_REQUEST_BYTES: usize = 256;
/// Maximum manifest payload size accepted over the network or from disk (64 KiB).
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// Supported release manifest schema version.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
/// Minimum valid installer/archive artifact size (1 KiB).
pub const MIN_ARTIFACT_BYTES: u64 = 1024;
/// Maximum valid installer/archive artifact size (512 MiB).
pub const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;
/// Connect timeout for release manifest HTTPS fetches.
pub const CONNECT_TIMEOUT_SECS: u64 = 5;
/// Total request timeout for release manifest HTTPS fetches.
pub const FETCH_TIMEOUT_SECS: u64 = 10;
/// Maximum allowed length of any manifest or release-notes URL.
pub const MAX_URL_LEN: usize = 512;
/// Maximum allowed SemVer string length.
pub const MAX_SEMVER_LEN: usize = 128;
/// Optional compile-time release manifest HTTPS URL configured at build time.
pub const COMPILE_TIME_MANIFEST_URL: Option<&str> = option_env!("NARU_UPDATE_MANIFEST_URL");

/// Structured error type for update checks and artifact verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    InvalidSemVer(String),
    InvalidManifestUrl(String),
    InvalidManifest(String),
    RedirectBlocked,
    HttpStatus(u16),
    ManifestTooLarge,
    Network(String),
    DowngradeRejected { current: String, remote: String },
    InvalidArtifactPath(String),
    ReparseOrHardlinkBlocked(String),
    ArtifactSizeOutOfRange { actual: u64, min: u64, max: u64 },
    ArtifactSizeMismatch { expected: u64, actual: u64 },
    ChecksumMismatch,
    PinConflict,
    SignatureRejected(String),
    Io(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSemVer(msg) => write!(f, "invalid SemVer: {msg}"),
            Self::InvalidManifestUrl(msg) => write!(f, "invalid manifest URL: {msg}"),
            Self::InvalidManifest(msg) => write!(f, "invalid manifest: {msg}"),
            Self::RedirectBlocked => write!(f, "HTTP redirect blocked"),
            Self::HttpStatus(code) => write!(f, "unexpected HTTP status {code}"),
            Self::ManifestTooLarge => write!(f, "manifest exceeds {MAX_MANIFEST_BYTES} bytes"),
            Self::Network(msg) => write!(f, "network error: {msg}"),
            Self::DowngradeRejected { current, remote } => {
                write!(f, "downgrade rejected: remote {remote} < current {current}")
            }
            Self::InvalidArtifactPath(msg) => write!(f, "invalid artifact path: {msg}"),
            Self::ReparseOrHardlinkBlocked(msg) => {
                write!(f, "reparse point or hardlink blocked: {msg}")
            }
            Self::ArtifactSizeOutOfRange { actual, min, max } => {
                write!(f, "artifact size {actual} outside [{min}, {max}]")
            }
            Self::ArtifactSizeMismatch { expected, actual } => {
                write!(f, "artifact size mismatch: expected {expected}, got {actual}")
            }
            Self::ChecksumMismatch => write!(f, "artifact SHA-256 checksum mismatch"),
            Self::PinConflict => write!(f, "publisher thumbprint pin conflict"),
            Self::SignatureRejected(msg) => write!(f, "signature rejected: {msg}"),
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

impl std::error::Error for UpdateError {}

impl UpdateError {
    /// Returns a Korean message safe to expose to the extension renderer or logs
    /// (never leaks raw URLs, query strings, local paths, or internal stacks).
    pub fn user_safe_message(&self) -> String {
        match self {
            Self::InvalidSemVer(_) => "버전 형식이 올바르지 않습니다.".to_string(),
            Self::InvalidManifestUrl(_) => {
                "업데이트 매니페스트 주소가 보안 정책에 맞지 않습니다.".to_string()
            }
            Self::InvalidManifest(_) => {
                "업데이트 매니페스트 형식이 올바르지 않습니다.".to_string()
            }
            Self::RedirectBlocked => {
                "보안 정책에 따라 업데이트 리다이렉트를 차단했습니다.".to_string()
            }
            Self::HttpStatus(code) => {
                format!("업데이트 서버가 예상하지 못한 응답을 보냈습니다 (HTTP {code}).")
            }
            Self::ManifestTooLarge => {
                "업데이트 매니페스트 크기가 허용 한도를 초과했습니다.".to_string()
            }
            Self::Network(_) => {
                "업데이트 서버에 연결하지 못했습니다. 네트워크 상태를 확인해 주세요.".to_string()
            }
            Self::DowngradeRejected { .. } => {
                "현재 설치된 버전보다 낮은 버전으로의 다운그레이드를 차단했습니다.".to_string()
            }
            Self::InvalidArtifactPath(_) => "검사할 파일 경로가 올바르지 않습니다.".to_string(),
            Self::ReparseOrHardlinkBlocked(_) => {
                "보안 정책에 따라 링크 또는 리파스 포인트 파일을 거부했습니다.".to_string()
            }
            Self::ArtifactSizeOutOfRange { .. } | Self::ArtifactSizeMismatch { .. } => {
                "설치 파일 크기가 매니페스트 정보와 일치하지 않습니다.".to_string()
            }
            Self::ChecksumMismatch => {
                "설치 파일의 SHA-256 무결성 검증에 실패했습니다.".to_string()
            }
            Self::PinConflict => {
                "게시자 인증서 지문이 빌드 고정 정책과 일치하지 않습니다.".to_string()
            }
            Self::SignatureRejected(_) => {
                "설치 파일의 Authenticode 디지털 서명 검증에 실패했습니다.".to_string()
            }
            Self::Io(_) => "파일을 읽는 중 오류가 발생했습니다.".to_string(),
        }
    }
}

/// Pre-release dot-separated identifier per SemVer 2.0.0 §9.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreIdent {
    Numeric(u64),
    AlphaNumeric(String),
}

impl Ord for PreIdent {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::AlphaNumeric(_)) => Ordering::Less,
            (Self::AlphaNumeric(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNumeric(a), Self::AlphaNumeric(b)) => a.as_bytes().cmp(b.as_bytes()),
        }
    }
}

impl PartialOrd for PreIdent {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for PreIdent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Numeric(n) => write!(f, "{n}"),
            Self::AlphaNumeric(s) => f.write_str(s),
        }
    }
}

/// Strict SemVer 2.0.0 version where build metadata is excluded from equality
/// and precedence ordering per SemVer 2.0.0 §11.
#[derive(Debug, Clone)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreIdent>,
    pub build: Option<String>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Result<Self, UpdateError> {
        if raw.is_empty() || raw.len() > MAX_SEMVER_LEN {
            return Err(UpdateError::InvalidSemVer(
                "length must be between 1 and 128".to_string(),
            ));
        }
        if raw
            .bytes()
            .any(|b| b.is_ascii_whitespace() || !(0x21..=0x7e).contains(&b))
        {
            return Err(UpdateError::InvalidSemVer(
                "contains whitespace, control, or non-ASCII characters".to_string(),
            ));
        }

        let (main_and_pre, build) = match raw.split_once('+') {
            Some((left, right)) => {
                if right.is_empty() || right.contains('+') {
                    return Err(UpdateError::InvalidSemVer(
                        "invalid build metadata".to_string(),
                    ));
                }
                for seg in right.split('.') {
                    if !is_valid_semver_ident(seg) {
                        return Err(UpdateError::InvalidSemVer(
                            "invalid build metadata identifier".to_string(),
                        ));
                    }
                }
                (left, Some(right.to_string()))
            }
            None => (raw, None),
        };

        let (core, pre) = match main_and_pre.split_once('-') {
            Some((left, right)) => {
                if right.is_empty() {
                    return Err(UpdateError::InvalidSemVer(
                        "empty pre-release section".to_string(),
                    ));
                }
                let mut idents = Vec::new();
                for seg in right.split('.') {
                    if !is_valid_semver_ident(seg) {
                        return Err(UpdateError::InvalidSemVer(
                            "invalid pre-release identifier".to_string(),
                        ));
                    }
                    if seg.bytes().all(|b| b.is_ascii_digit()) {
                        if seg.len() > 1 && seg.starts_with('0') {
                            return Err(UpdateError::InvalidSemVer(
                                "leading zero in numeric pre-release identifier".to_string(),
                            ));
                        }
                        let num = seg.parse::<u64>().map_err(|_| {
                            UpdateError::InvalidSemVer("pre-release numeric overflow".to_string())
                        })?;
                        idents.push(PreIdent::Numeric(num));
                    } else {
                        idents.push(PreIdent::AlphaNumeric(seg.to_string()));
                    }
                }
                (left, idents)
            }
            None => (main_and_pre, Vec::new()),
        };

        let mut parts = core.split('.');
        let major_s = parts.next();
        let minor_s = parts.next();
        let patch_s = parts.next();
        if parts.next().is_some() {
            return Err(UpdateError::InvalidSemVer(
                "core version must have exactly 3 dot-separated parts".to_string(),
            ));
        }
        let (Some(major_s), Some(minor_s), Some(patch_s)) = (major_s, minor_s, patch_s) else {
            return Err(UpdateError::InvalidSemVer(
                "core version must have MAJOR.MINOR.PATCH".to_string(),
            ));
        };

        let major = parse_semver_core_part(major_s)?;
        let minor = parse_semver_core_part(minor_s)?;
        let patch = parse_semver_core_part(patch_s)?;

        Ok(Self {
            major,
            minor,
            patch,
            pre,
            build,
        })
    }
}

fn is_valid_semver_ident(seg: &str) -> bool {
    !seg.is_empty()
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn parse_semver_core_part(part: &str) -> Result<u64, UpdateError> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(UpdateError::InvalidSemVer(
            "core version parts must be ASCII digits".to_string(),
        ));
    }
    if part.len() > 1 && part.starts_with('0') {
        return Err(UpdateError::InvalidSemVer(
            "leading zero in core version part".to_string(),
        ));
    }
    part.parse::<u64>()
        .map_err(|_| UpdateError::InvalidSemVer("core version part overflow".to_string()))
}

impl PartialEq for SemVer {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for SemVer {}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => {
                    for (a, b) in self.pre.iter().zip(other.pre.iter()) {
                        let ord = a.cmp(b);
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                    self.pre.len().cmp(&other.pre.len())
                }
            })
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            f.write_str("-")?;
            for (idx, ident) in self.pre.iter().enumerate() {
                if idx > 0 {
                    f.write_str(".")?;
                }
                write!(f, "{ident}")?;
            }
        }
        if let Some(build) = &self.build {
            write!(f, "+{build}")?;
        }
        Ok(())
    }
}

/// Release distribution channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseChannel {
    Stable,
    Beta,
}

impl ReleaseChannel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }
}

/// Signed release manifest schema (`schema_version = 1`).
/// Unknown fields (including deprecated/unverified pins) are rejected fail-closed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseManifest {
    pub schema_version: u32,
    pub channel: ReleaseChannel,
    pub version: String,
    pub published_at: String,
    pub msi_url: String,
    pub msi_sha256: String,
    pub msi_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_notes_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbprint_pin: Option<String>,
}

fn has_forbidden_control_or_bidi(raw: &str) -> bool {
    raw.chars().any(|ch| {
        ch.is_control()
            || ch.general_category() == GeneralCategory::Format
            || matches!(
                ch,
                '\u{061C}'
                    | '\u{180E}'
                    | '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{206F}'
                    | '\u{FEFF}'
                    | '\u{FFF9}'..='\u{FFFB}'
            )
    })
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || a == 0 // 0.0.0.0/8 ("this network")
        || (a == 100 && (b & 0b1100_0000) == 64) // 100.64.0.0/10 (CGNAT)
        || (a == 192 && b == 0 && c == 0) // 192.0.0.0/24 (IETF Protocol Assignments)
        || (a == 192 && b == 0 && c == 2) // 192.0.2.0/24 (TEST-NET-1)
        || (a == 198 && (b == 18 || b == 19)) // 198.18.0.0/15 (Benchmarking)
        || (a == 198 && b == 51 && c == 100) // 198.51.100.0/24 (TEST-NET-2)
        || (a == 203 && b == 0 && c == 113) // 203.0.113.0/24 (TEST-NET-3)
        || ip.is_broadcast()
        || ip.is_multicast()
        || a >= 240 // 240.0.0.0/4 reserved/broadcast
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    let seg = ip.segments();
    let first = seg[0];
    if ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (first & 0xfe00) == 0xfc00 // fc00::/7 unique-local
        || (first & 0xffc0) == 0xfe80 // fe80::/10 link-local
        || (first & 0xffc0) == 0xfec0 // fec0::/10 deprecated site-local
        || (seg[0] == 0x0064
            && seg[1] == 0xff9b
            && seg[2] == 0
            && seg[3] == 0
            && seg[4] == 0
            && seg[5] == 0) // 64:ff9b::/96 NAT64 well-known prefix
        || (seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0x0001) // 64:ff9b:1::/48 NAT64 local-use
        || (seg[0] == 0x2001 && seg[1] == 0x0000) // 2001::/32 Teredo
        || (seg[0] == 0x2001 && seg[1] == 0x0db8) // 2001:db8::/32 Documentation
        || seg[0] == 0x2002 // 2002::/16 6to4
    {
        return true;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(v4);
    }
    if let Some(v4) = ip.to_ipv4() {
        return is_blocked_ipv4(v4);
    }
    false
}

fn is_blocked_domain(domain: &str) -> bool {
    let normalized = domain.trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() {
        return true;
    }
    if normalized == "localhost"
        || normalized.ends_with(".localhost")
        || normalized.ends_with(".local")
        || normalized.ends_with(".internal")
    {
        return true;
    }
    if let Ok(v4) = normalized.parse::<Ipv4Addr>() {
        return is_blocked_ipv4(v4);
    }
    let stripped = normalized
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&normalized);
    if let Ok(v6) = stripped.parse::<Ipv6Addr>() {
        return is_blocked_ipv6(v6);
    }
    if !normalized.contains('.') {
        return true;
    }
    false
}

fn is_loopback_host(host: &Host<&str>) -> bool {
    match host {
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Host::Domain(domain) => domain.trim_end_matches('.').eq_ignore_ascii_case("localhost"),
    }
}

/// Validates a manifest, artifact, or release-notes URL against SSRF and transport rules.
///
/// In production (`allow_loopback_http == false`), ONLY public `https://` URLs without
/// userinfo, control/BiDi characters, local/internal domains, or non-public IP literals
/// are permitted.
pub fn validate_manifest_url(raw: &str, allow_loopback_http: bool) -> Result<Url, UpdateError> {
    if raw.is_empty() || raw.len() > MAX_URL_LEN {
        return Err(UpdateError::InvalidManifestUrl(
            "URL must be 1..=512 bytes".to_string(),
        ));
    }
    if raw != raw.trim() || has_forbidden_control_or_bidi(raw) {
        return Err(UpdateError::InvalidManifestUrl(
            "URL contains whitespace, control, or BiDi/Format characters".to_string(),
        ));
    }
    let parsed = Url::parse(raw)
        .map_err(|_| UpdateError::InvalidManifestUrl("malformed URL".to_string()))?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(UpdateError::InvalidManifestUrl(
            "userinfo is forbidden in manifest URLs".to_string(),
        ));
    }

    let Some(host) = parsed.host() else {
        return Err(UpdateError::InvalidManifestUrl(
            "URL must include a host".to_string(),
        ));
    };

    match parsed.scheme() {
        "https" => {
            if allow_loopback_http && is_loopback_host(&host) {
                return Ok(parsed);
            }
            match host {
                Host::Domain(domain) if is_blocked_domain(domain) => {
                    Err(UpdateError::InvalidManifestUrl(
                        "local or internal hostname is blocked".to_string(),
                    ))
                }
                Host::Ipv4(ip) if is_blocked_ipv4(ip) => {
                    Err(UpdateError::InvalidManifestUrl(
                        "non-public IPv4 address is blocked".to_string(),
                    ))
                }
                Host::Ipv6(ip) if is_blocked_ipv6(ip) => {
                    Err(UpdateError::InvalidManifestUrl(
                        "non-public IPv6 address is blocked".to_string(),
                    ))
                }
                _ => Ok(parsed),
            }
        }
        "http" if allow_loopback_http && is_loopback_host(&host) => Ok(parsed),
        _ => Err(UpdateError::InvalidManifestUrl(
            "only public https:// URLs are allowed".to_string(),
        )),
    }
}

fn validate_rfc3339_timestamp(raw: &str) -> bool {
    if raw.len() < 20 || raw.len() > 64 || has_forbidden_control_or_bidi(raw) {
        return false;
    }
    let bytes = raw.as_bytes();
    // YYYY-MM-DDTHH:MM:SS
    let is_digits = |slice: &[u8]| slice.iter().all(|b| b.is_ascii_digit());
    if !is_digits(&bytes[0..4])
        || bytes[4] != b'-'
        || !is_digits(&bytes[5..7])
        || bytes[7] != b'-'
        || !is_digits(&bytes[8..10])
        || !matches!(bytes[10], b'T' | b't')
        || !is_digits(&bytes[11..13])
        || bytes[13] != b':'
        || !is_digits(&bytes[14..16])
        || bytes[16] != b':'
        || !is_digits(&bytes[17..19])
    {
        return false;
    }
    let parse2 = |slice: &[u8]| -> Option<u8> {
        let hi = slice[0].checked_sub(b'0')?;
        let lo = slice[1].checked_sub(b'0')?;
        Some(hi * 10 + lo)
    };
    let (Some(month), Some(day), Some(hour), Some(min), Some(sec)) = (
        parse2(&bytes[5..7]),
        parse2(&bytes[8..10]),
        parse2(&bytes[11..13]),
        parse2(&bytes[14..16]),
        parse2(&bytes[17..19]),
    ) else {
        return false;
    };
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || min > 59
        || sec > 60
    {
        return false;
    }

    let mut idx = 19usize;
    if idx < bytes.len() && bytes[idx] == b'.' {
        idx += 1;
        let frac_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == frac_start {
            return false;
        }
    }

    let tz = &bytes[idx..];
    if tz.len() == 1 && matches!(tz[0], b'Z' | b'z') {
        return true;
    }
    if tz.len() == 6
        && matches!(tz[0], b'+' | b'-')
        && is_digits(&tz[1..3])
        && tz[3] == b':'
        && is_digits(&tz[4..6])
    {
        let (Some(tz_h), Some(tz_m)) = (parse2(&tz[1..3]), parse2(&tz[4..6])) else {
            return false;
        };
        return tz_h <= 23 && tz_m <= 59;
    }
    false
}

/// Normalizes a strict 64-hex SHA-256 digest (case-insensitive, no delimiters) into
/// 64 lowercase ASCII hex bytes.
pub(crate) fn normalize_strict_sha256_hex(raw: &str) -> Option<[u8; 64]> {
    if raw.len() != 64 {
        return None;
    }
    let mut out = [0u8; 64];
    for (idx, byte) in raw.bytes().enumerate() {
        out[idx] = match byte {
            b'0'..=b'9' | b'a'..=b'f' => byte,
            b'A'..=b'F' => byte.to_ascii_lowercase(),
            _ => return None,
        };
    }
    Some(out)
}

/// Constant-time comparison of two 64-byte lowercase ASCII SHA-256 hex digests.
pub fn constant_time_eq_64(a: &[u8; 64], b: &[u8; 64]) -> bool {
    let mut diff = 0u8;
    let mut idx = 0usize;
    while idx < 64 {
        diff |= a[idx] ^ b[idx];
        idx += 1;
    }
    diff == 0
}

fn digest_to_hex64(digest: &[u8]) -> [u8; 64] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 64];
    for (idx, &byte) in digest.iter().take(32).enumerate() {
        out[idx * 2] = HEX[usize::from(byte >> 4)];
        out[idx * 2 + 1] = HEX[usize::from(byte & 0x0f)];
    }
    out
}

fn hex64_to_string(bytes: &[u8; 64]) -> String {
    let mut s = String::with_capacity(64);
    for &b in bytes {
        s.push(char::from(b));
    }
    s
}

impl ReleaseManifest {
    /// Validates all manifest fields, schema version, URLs, SHA-256 digests, and size bounds.
    pub fn validate(&self, allow_loopback_http: bool) -> Result<SemVer, UpdateError> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(UpdateError::InvalidManifest(format!(
                "unsupported schema_version {}",
                self.schema_version
            )));
        }
        let ver = SemVer::parse(&self.version)?;
        if self.channel == ReleaseChannel::Stable && !ver.pre.is_empty() {
            return Err(UpdateError::InvalidManifest(
                "stable channel cannot publish a pre-release version".to_string(),
            ));
        }
        if !validate_rfc3339_timestamp(&self.published_at) {
            return Err(UpdateError::InvalidManifest(
                "published_at must be an RFC 3339 timestamp".to_string(),
            ));
        }

        validate_manifest_url(&self.msi_url, allow_loopback_http)?;
        if normalize_strict_sha256_hex(&self.msi_sha256).is_none() {
            return Err(UpdateError::InvalidManifest(
                "msi_sha256 must be 64 hex characters".to_string(),
            ));
        }
        if !(MIN_ARTIFACT_BYTES..=MAX_ARTIFACT_BYTES).contains(&self.msi_bytes) {
            return Err(UpdateError::InvalidManifest(
                "msi_bytes out of allowed range".to_string(),
            ));
        }

        match (&self.zip_url, &self.zip_sha256, self.zip_bytes) {
            (None, None, None) => {}
            (Some(zip_url), Some(zip_sha256), Some(zip_bytes)) => {
                validate_manifest_url(zip_url, allow_loopback_http)?;
                if normalize_strict_sha256_hex(zip_sha256).is_none() {
                    return Err(UpdateError::InvalidManifest(
                        "zip_sha256 must be 64 hex characters".to_string(),
                    ));
                }
                if !(MIN_ARTIFACT_BYTES..=MAX_ARTIFACT_BYTES).contains(&zip_bytes) {
                    return Err(UpdateError::InvalidManifest(
                        "zip_bytes out of allowed range".to_string(),
                    ));
                }
            }
            _ => {
                return Err(UpdateError::InvalidManifest(
                    "zip_url, zip_sha256, and zip_bytes must all be present or all omitted"
                        .to_string(),
                ));
            }
        }

        if let Some(notes_url) = &self.release_notes_url {
            validate_manifest_url(notes_url, allow_loopback_http)?;
        }
        if let Some(pin) = &self.thumbprint_pin {
            if normalize_strict_sha256_hex(pin).is_none() {
                return Err(UpdateError::InvalidManifest(
                    "thumbprint_pin must be 64 hex characters".to_string(),
                ));
            }
        }

        Ok(ver)
    }
}

/// Fetches and validates a remote release manifest over public HTTPS with redirects
/// and proxy overrides disabled and a strict 64 KiB body cap.
pub fn fetch_release_manifest(url: &str) -> Result<ReleaseManifest, UpdateError> {
    fetch_release_manifest_inner(url, false)
}

#[cfg(test)]
pub(crate) fn fetch_release_manifest_for_test(
    url: &str,
    allow_loopback_http: bool,
) -> Result<ReleaseManifest, UpdateError> {
    fetch_release_manifest_inner(url, allow_loopback_http)
}

fn fetch_release_manifest_inner(
    url: &str,
    allow_loopback_http: bool,
) -> Result<ReleaseManifest, UpdateError> {
    let parsed = validate_manifest_url(url, allow_loopback_http)?;

    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
        .timeout(Duration::from_secs(FETCH_TIMEOUT_SECS))
        .user_agent(concat!("NaruBrowser/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| UpdateError::Network(e.to_string()))?;

    let response = client
        .get(parsed)
        .send()
        .map_err(|e| UpdateError::Network(e.to_string()))?;

    let status = response.status();
    if status.is_redirection() {
        return Err(UpdateError::RedirectBlocked);
    }
    if status != reqwest::StatusCode::OK {
        return Err(UpdateError::HttpStatus(status.as_u16()));
    }
    if let Some(declared_len) = response.content_length() {
        if declared_len > MAX_MANIFEST_BYTES as u64 {
            return Err(UpdateError::ManifestTooLarge);
        }
    }

    let mut buf = Vec::new();
    let mut limited = response.take((MAX_MANIFEST_BYTES + 1) as u64);
    limited
        .read_to_end(&mut buf)
        .map_err(|e| UpdateError::Network(e.to_string()))?;
    if buf.len() > MAX_MANIFEST_BYTES {
        return Err(UpdateError::ManifestTooLarge);
    }

    let manifest: ReleaseManifest = serde_json::from_slice(&buf)
        .map_err(|e| UpdateError::InvalidManifest(e.to_string()))?;
    manifest.validate(allow_loopback_http)?;
    Ok(manifest)
}

/// Loads and validates a local release manifest file (max 64 KiB, non-reparse, single-link).
pub fn load_local_manifest(path: &Path) -> Result<ReleaseManifest, UpdateError> {
    let pinned = open_pinned_regular_file(path)?;
    if pinned.size > MAX_MANIFEST_BYTES as u64 {
        return Err(UpdateError::ManifestTooLarge);
    }
    let mut buf = Vec::new();
    let mut limited = pinned.file.take((MAX_MANIFEST_BYTES + 1) as u64);
    limited
        .read_to_end(&mut buf)
        .map_err(|e| UpdateError::Io(e.to_string()))?;
    if buf.len() > MAX_MANIFEST_BYTES {
        return Err(UpdateError::ManifestTooLarge);
    }
    let manifest: ReleaseManifest = serde_json::from_slice(&buf)
        .map_err(|e| UpdateError::InvalidManifest(e.to_string()))?;
    manifest.validate(false)?;
    Ok(manifest)
}

/// Result of comparing the installed version against a remote manifest version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateComparison {
    UpToDate { current: SemVer },
    UpdateAvailable { current: SemVer, latest: SemVer },
}

/// Compares `current` and `remote` SemVer values, rejecting downgrades fail-closed.
pub fn compare_versions(
    current: &SemVer,
    remote: &SemVer,
) -> Result<UpdateComparison, UpdateError> {
    match remote.cmp(current) {
        Ordering::Greater => Ok(UpdateComparison::UpdateAvailable {
            current: current.clone(),
            latest: remote.clone(),
        }),
        Ordering::Equal => Ok(UpdateComparison::UpToDate {
            current: current.clone(),
        }),
        Ordering::Less => Err(UpdateError::DowngradeRejected {
            current: current.to_string(),
            remote: remote.to_string(),
        }),
    }
}

/// Resolves the effective publisher SHA-256 thumbprint pin.
///
/// Compile-time pin precedence: an external manifest or runtime policy pin can NEVER
/// weaken, clear, or override a compile-time `EXPECTED_PUBLISHER_SHA256` pin.
pub fn resolve_effective_thumbprint(
    compile_time_pin: Option<&str>,
    candidate_pin: Option<&str>,
) -> Result<Option<String>, UpdateError> {
    let ct = match compile_time_pin {
        Some(raw) => Some(normalize_strict_sha256_hex(raw).ok_or(UpdateError::PinConflict)?),
        None => None,
    };
    let cand = match candidate_pin {
        Some(raw) => Some(normalize_strict_sha256_hex(raw).ok_or(UpdateError::PinConflict)?),
        None => None,
    };
    match (ct, cand) {
        (Some(a), Some(b)) => {
            if constant_time_eq_64(&a, &b) {
                Ok(Some(hex64_to_string(&a)))
            } else {
                Err(UpdateError::PinConflict)
            }
        }
        (Some(a), None) => Ok(Some(hex64_to_string(&a))),
        (None, Some(b)) => Ok(Some(hex64_to_string(&b))),
        (None, None) => Ok(None),
    }
}

/// Outcome of verifying a downloaded installer or archive artifact on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArtifactVerification {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
    pub signature: String,
    pub thumbprint_sha256: Option<String>,
}

struct PinnedArtifactFile {
    file: std::fs::File,
    size: u64,
    #[cfg(windows)]
    _ancestor_guards: Vec<std::fs::File>,
}

#[cfg(windows)]
fn is_clean_local_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return false;
    }
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    )
}

#[cfg(not(windows))]
fn is_clean_local_path(path: &Path) -> bool {
    use std::path::Component;
    path.is_absolute()
        && !path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}

#[cfg(windows)]
fn open_pinned_regular_file(path: &Path) -> Result<PinnedArtifactFile, UpdateError> {
    use std::fs::OpenOptions;
    use std::os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    };
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
        },
    };

    if !is_clean_local_path(path) {
        return Err(UpdateError::InvalidArtifactPath(
            "path must be an absolute local drive path without traversal".to_string(),
        ));
    }

    // Pin all ancestor directories (root -> parent) and verify none are reparse points.
    let mut ancestors: Vec<&Path> = path.parent().into_iter().flat_map(Path::ancestors).collect();
    ancestors.reverse();
    let mut ancestor_guards = Vec::with_capacity(ancestors.len());
    for dir in ancestors {
        let dir_handle = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(dir)
            .map_err(|e| UpdateError::Io(e.to_string()))?;
        let meta = dir_handle
            .metadata()
            .map_err(|e| UpdateError::Io(e.to_string()))?;
        if !meta.is_dir() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            return Err(UpdateError::ReparseOrHardlinkBlocked(
                "ancestor directory is a reparse point or non-directory".to_string(),
            ));
        }
        ancestor_guards.push(dir_handle);
    }

    // Open target file with FILE_SHARE_READ ONLY (blocks concurrent writes/deletes/renames)
    // and FILE_FLAG_OPEN_REPARSE_POINT so symlinks are opened directly and rejected.
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .map_err(|e| UpdateError::Io(e.to_string()))?;

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|e| UpdateError::Io(e.to_string()))?;

    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err(UpdateError::ReparseOrHardlinkBlocked(
            "artifact file is a reparse point".to_string(),
        ));
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return Err(UpdateError::InvalidArtifactPath(
            "artifact path points to a directory".to_string(),
        ));
    }
    if info.nNumberOfLinks != 1 {
        return Err(UpdateError::ReparseOrHardlinkBlocked(format!(
            "artifact has {} hardlinks (expected 1)",
            info.nNumberOfLinks
        )));
    }

    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    Ok(PinnedArtifactFile {
        file,
        size,
        _ancestor_guards: ancestor_guards,
    })
}

#[cfg(not(windows))]
fn open_pinned_regular_file(path: &Path) -> Result<PinnedArtifactFile, UpdateError> {
    if !is_clean_local_path(path) {
        return Err(UpdateError::InvalidArtifactPath(
            "path must be an absolute clean path".to_string(),
        ));
    }
    let sym_meta = std::fs::symlink_metadata(path).map_err(|e| UpdateError::Io(e.to_string()))?;
    if sym_meta.file_type().is_symlink() || !sym_meta.is_file() {
        return Err(UpdateError::ReparseOrHardlinkBlocked(
            "artifact must be a regular non-symlink file".to_string(),
        ));
    }
    let file = std::fs::File::open(path).map_err(|e| UpdateError::Io(e.to_string()))?;
    let meta = file.metadata().map_err(|e| UpdateError::Io(e.to_string()))?;
    if !meta.is_file() {
        return Err(UpdateError::InvalidArtifactPath(
            "artifact must be a regular file".to_string(),
        ));
    }
    Ok(PinnedArtifactFile {
        file,
        size: meta.len(),
    })
}

/// Verifies an installer or archive artifact file on disk with zero TOCTOU:
/// 1. Validates clean local path and non-reparse ancestor directories.
/// 2. Pins the file with `FILE_SHARE_READ`-only + `FILE_FLAG_OPEN_REPARSE_POINT`
///    and verifies `nNumberOfLinks == 1`.
/// 3. Streams SHA-256 over the pinned handle and compares in constant time.
/// 4. While STILL holding the pinned `FILE_SHARE_READ` handle open, runs
///    `crate::integrity::verify_pe_signature` for non-`.zip` artifacts.
pub fn verify_artifact_file(
    path: &Path,
    expected_sha256: &str,
    expected_bytes: Option<u64>,
    policy: SignaturePolicy<'_>,
) -> Result<ArtifactVerification, UpdateError> {
    let expected_norm = normalize_strict_sha256_hex(expected_sha256).ok_or_else(|| {
        UpdateError::InvalidManifest("expected_sha256 must be 64 hex characters".to_string())
    })?;

    let effective_thumbprint =
        resolve_effective_thumbprint(EXPECTED_PUBLISHER_SHA256, policy.expected_thumbprint)?;
    let effective_require_signed =
        policy.require_signed || EXPECTED_PUBLISHER_SHA256.is_some() || effective_thumbprint.is_some();

    let mut pinned = open_pinned_regular_file(path)?;

    if !(MIN_ARTIFACT_BYTES..=MAX_ARTIFACT_BYTES).contains(&pinned.size) {
        return Err(UpdateError::ArtifactSizeOutOfRange {
            actual: pinned.size,
            min: MIN_ARTIFACT_BYTES,
            max: MAX_ARTIFACT_BYTES,
        });
    }
    if let Some(exp) = expected_bytes {
        if pinned.size != exp {
            return Err(UpdateError::ArtifactSizeMismatch {
                expected: exp,
                actual: pinned.size,
            });
        }
    }

    // Stream-hash with a 64 KiB buffer through the pinned handle while capturing leading magic bytes.
    let mut hasher = Sha256::new();
    let mut chunk = [0u8; 64 * 1024];
    let mut total_read = 0u64;
    let mut magic = [0u8; 8];
    let mut magic_len = 0usize;
    loop {
        let n = pinned
            .file
            .read(&mut chunk)
            .map_err(|e| UpdateError::Io(e.to_string()))?;
        if n == 0 {
            break;
        }
        if magic_len < magic.len() {
            let take = (magic.len() - magic_len).min(n);
            magic[magic_len..magic_len + take].copy_from_slice(&chunk[..take]);
            magic_len += take;
        }
        total_read = total_read
            .checked_add(n as u64)
            .ok_or_else(|| UpdateError::Io("artifact byte counter overflow".to_string()))?;
        if total_read > MAX_ARTIFACT_BYTES {
            return Err(UpdateError::ArtifactSizeOutOfRange {
                actual: total_read,
                min: MIN_ARTIFACT_BYTES,
                max: MAX_ARTIFACT_BYTES,
            });
        }
        hasher.update(&chunk[..n]);
    }
    if total_read != pinned.size {
        return Err(UpdateError::ArtifactSizeMismatch {
            expected: pinned.size,
            actual: total_read,
        });
    }

    let actual_hex = digest_to_hex64(&hasher.finalize());
    if !constant_time_eq_64(&actual_hex, &expected_norm) {
        return Err(UpdateError::ChecksumMismatch);
    }

    let is_zip = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));

    // Keep `pinned` (`FILE_SHARE_READ`-only handle + ancestor guards) alive across
    // `verify_pe_signature` to eliminate any TOCTOU swap window between SHA-256 and Authenticode.
    let (signature, thumbprint_sha256) = if is_zip {
        if magic_len >= 2 && magic[..2] == [0x4D, 0x5A] {
            return Err(UpdateError::SignatureRejected(
                "file with .zip extension has PE executable magic bytes".to_string(),
            ));
        }
        if magic_len >= 8 && magic == [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1] {
            return Err(UpdateError::SignatureRejected(
                "file with .zip extension has MSI installer magic bytes".to_string(),
            ));
        }
        let has_zip_magic = magic_len >= 4
            && (magic[..4] == [0x50, 0x4B, 0x03, 0x04] || magic[..4] == [0x50, 0x4B, 0x05, 0x06]);
        if !has_zip_magic {
            return Err(UpdateError::SignatureRejected(
                "file with .zip extension does not carry ZIP magic bytes".to_string(),
            ));
        }
        ("not_applicable_zip".to_string(), None)
    } else {
        match crate::integrity::verify_pe_signature(path, effective_thumbprint.as_deref()) {
            SignatureStatus::ValidTrustedPublisher { thumbprint_sha256 } => {
                ("signed_valid".to_string(), Some(thumbprint_sha256))
            }
            SignatureStatus::Unsigned if !effective_require_signed => {
                ("unsigned_local_dev".to_string(), None)
            }
            SignatureStatus::Unsigned => {
                return Err(UpdateError::SignatureRejected(
                    "artifact is unsigned under require_signed policy".to_string(),
                ));
            }
            SignatureStatus::UntrustedOrTampered { win32_status } => {
                return Err(UpdateError::SignatureRejected(format!(
                    "untrusted or tampered signature (0x{win32_status:08X})"
                )));
            }
        }
    };

    drop(pinned);

    Ok(ArtifactVerification {
        path: path.to_string_lossy().into_owned(),
        sha256: hex64_to_string(&actual_hex),
        bytes: total_read,
        signature,
        thumbprint_sha256,
    })
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum UpdateApiRequest {
    Status {},
    Check {},
}

/// Handles `status` (offline-safe) and `check` update requests from the Settings UI or CLI.
///
/// The manifest URL is NEVER accepted from `body`; only the caller-supplied compile-time or
/// host-configured URL is ever queried.
pub fn handle_update_request(
    body: &[u8],
    configured_manifest_url: Option<&str>,
    current_version: &str,
) -> Result<serde_json::Value, String> {
    handle_update_request_inner(body, configured_manifest_url, current_version, false)
}

fn handle_update_request_inner(
    body: &[u8],
    configured_manifest_url: Option<&str>,
    current_version: &str,
    allow_loopback_http: bool,
) -> Result<serde_json::Value, String> {
    if body.len() > MAX_REQUEST_BYTES {
        return Err("업데이트 요청 크기가 허용 한도를 초과했습니다.".to_string());
    }
    let req: UpdateApiRequest = serde_json::from_slice(body)
        .map_err(|_| "업데이트 요청 형식이 올바르지 않습니다.".to_string())?;
    let current_ver =
        SemVer::parse(current_version).map_err(|e| e.user_safe_message())?;

    let configured_url = configured_manifest_url
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match req {
        UpdateApiRequest::Status {} => {
            let configured = configured_url.is_some();
            Ok(serde_json::json!({
                "ok": true,
                "status": if configured { "configured" } else { "unconfigured" },
                "currentVersion": current_ver.to_string(),
                "configured": configured,
            }))
        }
        UpdateApiRequest::Check {} => {
            let Some(url) = configured_url else {
                return Ok(serde_json::json!({
                    "ok": true,
                    "status": "unconfigured",
                    "currentVersion": current_ver.to_string(),
                    "updateAvailable": false,
                }));
            };

            let manifest = fetch_release_manifest_inner(url, allow_loopback_http)
                .map_err(|e| e.user_safe_message())?;
            let _ = resolve_effective_thumbprint(
                crate::integrity::EXPECTED_PUBLISHER_SHA256,
                manifest.thumbprint_pin.as_deref(),
            )
            .map_err(|e| e.user_safe_message())?;
            let remote_ver =
                SemVer::parse(&manifest.version).map_err(|e| e.user_safe_message())?;
            let cmp = compare_versions(&current_ver, &remote_ver)
                .map_err(|e| e.user_safe_message())?;

            match cmp {
                UpdateComparison::UpToDate { current } => Ok(serde_json::json!({
                    "ok": true,
                    "status": "up_to_date",
                    "currentVersion": current.to_string(),
                    "latestVersion": remote_ver.to_string(),
                    "channel": manifest.channel.as_str(),
                    "updateAvailable": false,
                })),
                UpdateComparison::UpdateAvailable { current, latest } => {
                    let mut map = serde_json::Map::new();
                    map.insert("ok".to_string(), serde_json::Value::Bool(true));
                    map.insert(
                        "status".to_string(),
                        serde_json::Value::String("update_available".to_string()),
                    );
                    map.insert(
                        "currentVersion".to_string(),
                        serde_json::Value::String(current.to_string()),
                    );
                    map.insert(
                        "latestVersion".to_string(),
                        serde_json::Value::String(latest.to_string()),
                    );
                    map.insert(
                        "channel".to_string(),
                        serde_json::Value::String(manifest.channel.as_str().to_string()),
                    );
                    map.insert(
                        "publishedAt".to_string(),
                        serde_json::Value::String(manifest.published_at),
                    );
                    map.insert(
                        "msiBytes".to_string(),
                        serde_json::Value::Number(manifest.msi_bytes.into()),
                    );
                    if let Some(notes) = manifest.release_notes_url {
                        map.insert(
                            "releaseNotesUrl".to_string(),
                            serde_json::Value::String(notes),
                        );
                    }
                    map.insert("updateAvailable".to_string(), serde_json::Value::Bool(true));
                    Ok(serde_json::Value::Object(map))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use std::fs;
    use std::io::Write;
    use std::net::TcpListener;
    use std::thread;

    fn sample_manifest_json(version: &str, channel: &str) -> String {
        let sha = "a".repeat(64);
        format!(
            r#"{{
                "schema_version": 1,
                "channel": "{channel}",
                "version": "{version}",
                "published_at": "2026-11-23T00:00:00Z",
                "msi_url": "https://downloads.example/naru/{version}/NaruBrowser-{version}-win64.msi",
                "msi_sha256": "{sha}",
                "msi_bytes": 1048576,
                "release_notes_url": "https://downloads.example/naru/{version}/notes"
            }}"#
        )
    }

    fn spawn_single_http_response(raw_response: Vec<u8>) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0u8; 2048];
                let _ = stream.read(&mut req_buf);
                let _ = stream.write_all(&raw_response);
                let _ = stream.flush();
            }
        });
        (format!("http://127.0.0.1:{}/manifest.json", addr.port()), handle)
    }

    fn sha256_hex(data: &[u8]) -> String {
        hex64_to_string(&digest_to_hex64(&Sha256::digest(data)))
    }

    #[test]
    fn semver_parsing_and_semver2_precedence_and_build_metadata() {
        // SemVer 2.0.0 §11 canonical ordering chain
        let ordered = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "1.0.1",
            "1.1.0",
            "2.0.0-alpha",
            "2.0.0",
        ];
        let parsed: Vec<SemVer> = ordered
            .iter()
            .map(|s| SemVer::parse(s).expect("valid semver"))
            .collect();
        for pair in parsed.windows(2) {
            assert!(
                pair[0] < pair[1],
                "expected {} < {}",
                pair[0],
                pair[1]
            );
        }

        // Build metadata MUST be ignored for equality and ordering
        let a = SemVer::parse("1.0.0+20130313144700").unwrap();
        let b = SemVer::parse("1.0.0+exp.sha.5114f85").unwrap();
        assert_eq!(a, b);
        assert_eq!(a.cmp(&b), Ordering::Equal);

        let pre_a = SemVer::parse("1.0.0-beta.1+build.1").unwrap();
        let pre_b = SemVer::parse("1.0.0-beta.1+build.99").unwrap();
        assert_eq!(pre_a, pre_b);

        // Invalid forms rejected
        for bad in [
            "",
            "1.0",
            "1.0.0.0",
            "01.0.0",
            "1.02.0",
            "1.0.03",
            "1.0.0-01",
            "1.0.0-",
            "1.0.0+",
            "1.0.0+a+b",
            " 1.0.0",
            "1.0.0\n",
            "v1.0.0",
            "1.0.0-alpha..1",
            "1.0.0+build..1",
            &"1".repeat(129),
        ] {
            assert!(
                SemVer::parse(bad).is_err(),
                "expected invalid SemVer to fail: {bad:?}"
            );
        }
    }

    #[test]
    fn compare_versions_rejects_downgrade_and_classifies_upgrade_and_equal() {
        let v100 = SemVer::parse("1.0.0").unwrap();
        let v101 = SemVer::parse("1.0.1").unwrap();
        let v090 = SemVer::parse("0.9.0").unwrap();
        let v100_build = SemVer::parse("1.0.0+20261123").unwrap();

        assert_eq!(
            compare_versions(&v100, &v100_build).unwrap(),
            UpdateComparison::UpToDate { current: v100.clone() }
        );
        assert_eq!(
            compare_versions(&v100, &v101).unwrap(),
            UpdateComparison::UpdateAvailable {
                current: v100.clone(),
                latest: v101,
            }
        );
        assert!(matches!(
            compare_versions(&v100, &v090),
            Err(UpdateError::DowngradeRejected { .. })
        ));
    }

    #[test]
    fn validate_manifest_url_blocks_ssrf_local_private_bidi_and_non_https() {
        // Allowed public HTTPS URLs
        for ok in [
            "https://downloads.example/naru/manifest.json",
            "https://releases.naru.app:8443/v1/manifest.json",
            "https://93.184.216.34/manifest.json",
            "https://[2606:2800:220:1:248:1893:25c8:1946]/manifest.json",
        ] {
            assert!(
                validate_manifest_url(ok, false).is_ok(),
                "expected public HTTPS URL to pass: {ok}"
            );
        }

        // Rejected in production (`allow_loopback_http == false`)
        let blocked = [
            "",
            "http://downloads.example/manifest.json",
            "http://127.0.0.1:8080/manifest.json",
            "ftp://downloads.example/manifest.json",
            "file:///C:/manifest.json",
            "https://user:pass@downloads.example/manifest.json",
            "https://user@downloads.example/manifest.json",
            "https://localhost/manifest.json",
            "https://localhost./manifest.json",
            "https://naru-api.localhost/v1/vault",
            "https://sub.naru-api.localhost/manifest.json",
            "https://printer.local/manifest.json",
            "https://metadata.internal/manifest.json",
            "https://127.0.0.1/manifest.json",
            "https://127.255.255.254/manifest.json",
            "https://10.0.0.1/manifest.json",
            "https://172.16.0.1/manifest.json",
            "https://172.31.255.255/manifest.json",
            "https://192.168.1.1/manifest.json",
            "https://169.254.169.254/latest/meta-data/",
            "https://100.64.0.1/manifest.json",
            "https://100.127.255.254/manifest.json",
            "https://0.0.0.0/manifest.json",
            "https://0.1.2.3/manifest.json",
            "https://224.0.0.1/manifest.json",
            "https://255.255.255.255/manifest.json",
            "https://[::1]/manifest.json",
            "https://[::]/manifest.json",
            "https://[fc00::1]/manifest.json",
            "https://[fd12:3456::1]/manifest.json",
            "https://[fe80::1]/manifest.json",
            "https://[ff02::1]/manifest.json",
            "https://[::ffff:127.0.0.1]/manifest.json",
            "https://[::ffff:169.254.169.254]/manifest.json",
            "https://[::ffff:10.0.0.1]/manifest.json",
            "https://[::ffff:192.168.1.10]/manifest.json",
            "https://[::ffff:100.64.0.1]/manifest.json",
            "https://downloads.example/\u{202E}manifest.json",
            "https://downloads.example/manifest\r\n.json",
            " https://downloads.example/manifest.json",
        ];
        for url in blocked {
            assert!(
                validate_manifest_url(url, false).is_err(),
                "expected URL to be rejected in production: {url:?}"
            );
        }

        // Length > 512 rejected
        let long_url = format!("https://downloads.example/{}", "a".repeat(500));
        assert!(validate_manifest_url(&long_url, false).is_err());

        // Test-only loopback HTTP allows ONLY loopback, still rejects non-loopback HTTP
        assert!(validate_manifest_url("http://127.0.0.1:18080/m.json", true).is_ok());
        assert!(validate_manifest_url("http://localhost:18080/m.json", true).is_ok());
        assert!(validate_manifest_url("http://downloads.example/m.json", true).is_err());
    }

    #[test]
    fn manifest_rejects_unknown_fields_including_removed_publisher_cn_pin_and_partial_zip() {
        // Removed dead field `publisher_cn_pin` MUST be rejected by `deny_unknown_fields`
        let sha = "b".repeat(64);
        let with_dead_pin = format!(
            r#"{{
                "schema_version": 1,
                "channel": "stable",
                "version": "1.0.0",
                "published_at": "2026-11-23T00:00:00Z",
                "msi_url": "https://downloads.example/app.msi",
                "msi_sha256": "{sha}",
                "msi_bytes": 2048,
                "publisher_cn_pin": "CN=Naru"
            }}"#
        );
        assert!(serde_json::from_str::<ReleaseManifest>(&with_dead_pin).is_err());

        // Stable channel with pre-release version rejected
        let stable_pre: ReleaseManifest =
            serde_json::from_str(&sample_manifest_json("1.0.0-rc.1", "stable")).unwrap();
        assert!(stable_pre.validate(false).is_err());

        // Beta channel with pre-release version accepted
        let beta_pre: ReleaseManifest =
            serde_json::from_str(&sample_manifest_json("1.0.0-rc.1", "beta")).unwrap();
        assert!(beta_pre.validate(false).is_ok());

        // Partial zip metadata rejected
        let partial_zip = format!(
            r#"{{
                "schema_version": 1,
                "channel": "stable",
                "version": "1.0.0",
                "published_at": "2026-11-23T00:00:00Z",
                "msi_url": "https://downloads.example/app.msi",
                "msi_sha256": "{sha}",
                "msi_bytes": 2048,
                "zip_url": "https://downloads.example/app.zip"
            }}"#
        );
        let m: ReleaseManifest = serde_json::from_str(&partial_zip).unwrap();
        assert!(m.validate(false).is_err());
    }

    #[test]
    fn loopback_http_fetch_handles_200_302_oversize_and_handle_update_request() {
        // 1. 200 OK valid manifest
        let body = sample_manifest_json("1.1.0", "stable");
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let (url, h) = spawn_single_http_response(resp.into_bytes());
        let fetched = fetch_release_manifest_for_test(&url, true).expect("200 manifest");
        let _ = h.join();
        assert_eq!(fetched.version, "1.1.0");
        assert_eq!(fetched.channel, ReleaseChannel::Stable);

        // 2. 302 redirect MUST be blocked
        let redirect_resp = b"HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        let (url, h) = spawn_single_http_response(redirect_resp);
        let err = fetch_release_manifest_for_test(&url, true).unwrap_err();
        let _ = h.join();
        assert_eq!(err, UpdateError::RedirectBlocked);

        // 3. > 64 KiB Content-Length header rejected before reading body
        let header_oversize = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{{}}",
            MAX_MANIFEST_BYTES + 1
        );
        let (url, h) = spawn_single_http_response(header_oversize.into_bytes());
        let err = fetch_release_manifest_for_test(&url, true).unwrap_err();
        let _ = h.join();
        assert_eq!(err, UpdateError::ManifestTooLarge);

        // 4. > 64 KiB streaming body (without Content-Length) rejected
        let mut streaming_oversize =
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n"
                .to_vec();
        streaming_oversize.extend(std::iter::repeat_n(b' ', MAX_MANIFEST_BYTES + 64));
        let (url, h) = spawn_single_http_response(streaming_oversize);
        let err = fetch_release_manifest_for_test(&url, true).unwrap_err();
        let _ = h.join();
        assert_eq!(err, UpdateError::ManifestTooLarge);

        // 5. handle_update_request: downgrade rejected via loopback
        let old_body = sample_manifest_json("0.9.0", "stable");
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            old_body.len(),
            old_body
        );
        let (url, h) = spawn_single_http_response(resp.into_bytes());
        let err = handle_update_request_inner(br#"{"action":"check"}"#, Some(&url), "1.0.0", true)
            .unwrap_err();
        let _ = h.join();
        assert!(err.contains("다운그레이드"));

        // 6. handle_update_request: update_available via loopback
        let new_body = sample_manifest_json("1.2.0", "stable");
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            new_body.len(),
            new_body
        );
        let (url, h) = spawn_single_http_response(resp.into_bytes());
        let ok = handle_update_request_inner(br#"{"action":"check"}"#, Some(&url), "1.0.0", true)
            .expect("update_available reply");
        let _ = h.join();
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["status"], "update_available");
        assert_eq!(ok["latestVersion"], "1.2.0");
        assert_eq!(ok["updateAvailable"], true);
        assert_eq!(
            ok["releaseNotesUrl"],
            "https://downloads.example/naru/1.2.0/notes"
        );
    }

    #[test]
    fn handle_update_request_status_and_strict_body_validation() {
        // Offline status: unconfigured
        let unconf = handle_update_request(br#"{"action":"status"}"#, None, "1.0.0").unwrap();
        assert_eq!(unconf["ok"], true);
        assert_eq!(unconf["status"], "unconfigured");
        assert_eq!(unconf["configured"], false);
        assert_eq!(unconf["currentVersion"], "1.0.0");

        // Offline status: configured (no network call)
        let conf = handle_update_request(
            br#"{"action":"status"}"#,
            Some("https://downloads.example/manifest.json"),
            "1.0.0",
        )
        .unwrap();
        assert_eq!(conf["status"], "configured");
        assert_eq!(conf["configured"], true);

        // Offline check: unconfigured
        let chk = handle_update_request(br#"{"action":"check"}"#, None, "1.0.0").unwrap();
        assert_eq!(chk["status"], "unconfigured");
        assert_eq!(chk["updateAvailable"], false);

        // Rejects URL supplied in request body (SSRF boundary)
        assert!(handle_update_request(
            br#"{"action":"check","url":"https://evil.example/manifest.json"}"#,
            None,
            "1.0.0"
        )
        .is_err());

        // Rejects oversized body > 256 bytes
        let big = vec![b' '; MAX_REQUEST_BYTES + 1];
        assert!(handle_update_request(&big, None, "1.0.0").is_err());
    }

    #[test]
    fn resolve_effective_thumbprint_never_weakens_compile_time_pin() {
        let pin_a = "1".repeat(64);
        let pin_b = "2".repeat(64);

        assert_eq!(resolve_effective_thumbprint(None, None).unwrap(), None);
        assert_eq!(
            resolve_effective_thumbprint(None, Some(&pin_b)).unwrap(),
            Some(pin_b.clone())
        );
        // Compile-time pin preserved even when manifest omits thumbprint_pin
        assert_eq!(
            resolve_effective_thumbprint(Some(&pin_a), None).unwrap(),
            Some(pin_a.clone())
        );
        // Matching compile-time and manifest pin succeeds
        assert_eq!(
            resolve_effective_thumbprint(Some(&pin_a), Some(&pin_a.to_ascii_uppercase())).unwrap(),
            Some(pin_a.clone())
        );
        // Conflicting manifest pin MUST fail closed
        assert_eq!(
            resolve_effective_thumbprint(Some(&pin_a), Some(&pin_b)).unwrap_err(),
            UpdateError::PinConflict
        );
    }

    #[cfg(windows)]
    #[test]
    fn verify_artifact_file_checks_sha256_zip_authenticode_hardlinks_and_reparse() {
        use crate::agent_rt::test_support::TestDir;
        use std::os::windows::fs::symlink_file;
        use std::process::Command;

        let dir = TestDir::new();

        // 1. Valid .zip artifact (starts with PK\x03\x04 magic bytes)
        let zip_path = dir.path().join("NaruBrowser-1.0.0-win64.zip");
        let mut zip_bytes = vec![0x5Au8; 4096];
        zip_bytes[..4].copy_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
        fs::write(&zip_path, &zip_bytes).unwrap();

        // 1b. Masqueraded PE / MSI / non-ZIP payloads with .zip extension MUST fail closed
        let mut pe_as_zip = vec![0u8; 4096];
        pe_as_zip[..2].copy_from_slice(&[0x4D, 0x5A]);
        let pe_zip_path = dir.path().join("fake-pe.zip");
        fs::write(&pe_zip_path, &pe_as_zip).unwrap();
        let pe_zip_sha: String = Sha256::digest(&pe_as_zip)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert!(matches!(
            verify_artifact_file(&pe_zip_path, &pe_zip_sha, Some(4096), SignaturePolicy::from_build_env()),
            Err(UpdateError::SignatureRejected(_))
        ));

        let mut msi_as_zip = vec![0u8; 4096];
        msi_as_zip[..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        let msi_zip_path = dir.path().join("fake-msi.zip");
        fs::write(&msi_zip_path, &msi_as_zip).unwrap();
        let msi_zip_sha: String = Sha256::digest(&msi_as_zip)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert!(matches!(
            verify_artifact_file(&msi_zip_path, &msi_zip_sha, Some(4096), SignaturePolicy::from_build_env()),
            Err(UpdateError::SignatureRejected(_))
        ));

        let non_pk_zip = vec![0x5Au8; 4096];
        let non_pk_path = dir.path().join("raw-data.zip");
        fs::write(&non_pk_path, &non_pk_zip).unwrap();
        let non_pk_sha: String = Sha256::digest(&non_pk_zip)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert!(matches!(
            verify_artifact_file(&non_pk_path, &non_pk_sha, Some(4096), SignaturePolicy::from_build_env()),
            Err(UpdateError::SignatureRejected(_))
        ));

        for bad_url in [
            "https://intranet/manifest.json",
            "https://192.0.2.1/manifest.json",
            "https://198.18.0.1/manifest.json",
            "https://[64:ff9b::7f00:1]/manifest.json",
            "https://[64:ff9b:1::1]/manifest.json",
            "https://[2001::1]/manifest.json",
            "https://[2001:db8::1]/manifest.json",
            "https://[2002:7f00:1::1]/manifest.json",
        ] {
            assert!(
                validate_manifest_url(bad_url, false).is_err(),
                "expected SSRF guard to reject {bad_url}"
            );
        }
        let zip_hash = sha256_hex(&zip_bytes);

        let verified = verify_artifact_file(
            &zip_path,
            &zip_hash,
            Some(zip_bytes.len() as u64),
            SignaturePolicy::release(None),
        )
        .expect("zip verification");
        assert_eq!(verified.signature, "not_applicable_zip");
        assert_eq!(verified.sha256, zip_hash);
        assert_eq!(verified.bytes, 4096);

        // 2. Checksum mismatch rejected
        let wrong_hash = "0".repeat(64);
        assert_eq!(
            verify_artifact_file(&zip_path, &wrong_hash, Some(4096), SignaturePolicy::release(None))
                .unwrap_err(),
            UpdateError::ChecksumMismatch
        );

        // 3. Size mismatch rejected
        assert!(matches!(
            verify_artifact_file(&zip_path, &zip_hash, Some(2048), SignaturePolicy::release(None)),
            Err(UpdateError::ArtifactSizeMismatch { .. })
        ));

        // 4. Hardlinked file (`nNumberOfLinks > 1`) rejected fail-closed!
        let hl_orig = dir.path().join("orig.zip");
        let hl_link = dir.path().join("hardlink.zip");
        fs::write(&hl_orig, &zip_bytes).unwrap();
        fs::hard_link(&hl_orig, &hl_link).expect("create NTFS hardlink");
        assert!(matches!(
            verify_artifact_file(&hl_link, &zip_hash, Some(4096), SignaturePolicy::release(None)),
            Err(UpdateError::ReparseOrHardlinkBlocked(_))
        ));

        // 5. Reparse-point ancestor (NTFS directory junction) rejected fail-closed!
        let real_sub = dir.path().join("real-sub");
        fs::create_dir(&real_sub).unwrap();
        let nested_zip = real_sub.join("pkg.zip");
        fs::write(&nested_zip, &zip_bytes).unwrap();
        let junction_dir = dir.path().join("junction-sub");
        let mklink = Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction_dir.to_string_lossy(),
                &real_sub.to_string_lossy(),
            ])
            .status();
        if let Ok(status) = mklink {
            if status.success() {
                let via_junction = junction_dir.join("pkg.zip");
                assert!(matches!(
                    verify_artifact_file(
                        &via_junction,
                        &zip_hash,
                        Some(4096),
                        SignaturePolicy::release(None)
                    ),
                    Err(UpdateError::ReparseOrHardlinkBlocked(_))
                ));
                let _ = fs::remove_dir(&junction_dir);
            }
        }

        // File symlink rejected (if developer mode / privileges permit creating one)
        let sym_path = dir.path().join("sym.zip");
        if symlink_file(&zip_path, &sym_path).is_ok() {
            assert!(matches!(
                verify_artifact_file(&sym_path, &zip_hash, Some(4096), SignaturePolicy::release(None)),
                Err(UpdateError::ReparseOrHardlinkBlocked(_))
            ));
        }

        // 6. Unsigned PE binary: pinned FILE_SHARE_READ handle stays open across verify_pe_signature!
        let exe_copy = dir.path().join("unsigned-test.exe");
        fs::copy(std::env::current_exe().unwrap(), &exe_copy).unwrap();
        let exe_bytes = fs::read(&exe_copy).unwrap();
        let exe_hash = sha256_hex(&exe_bytes);

        let dev_res = verify_artifact_file(
            &exe_copy,
            &exe_hash,
            Some(exe_bytes.len() as u64),
            SignaturePolicy {
                require_signed: false,
                expected_thumbprint: None,
            },
        )
        .expect("unsigned PE allowed in dev mode with pinned handle");
        assert_eq!(dev_res.signature, "unsigned_local_dev");

        // Same unsigned PE rejected under release policy
        assert!(matches!(
            verify_artifact_file(
                &exe_copy,
                &exe_hash,
                Some(exe_bytes.len() as u64),
                SignaturePolicy::release(None)
            ),
            Err(UpdateError::SignatureRejected(_))
        ));
    }
}
