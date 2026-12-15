//! Server-side state records and validation for Routine Webhooks & Channel Bridge
//! (NaruBrowser v1.1.0, Track 2).
//!
//! Stage 3 wiring in `server/src/state.rs`:
//! Add the following 6 fields to `Account`:
//! - `webhooks: Records<channels::WebhookSpec>`
//! - `webhook_events: Records<channels::WebhookEvent>`
//! - `webhook_event_sequence: u64`
//! - `channels: Records<channels::ChannelSpec>`
//! - `channel_inbound: Records<channels::ChannelInboundMessage>`
//! - `channel_replies: Records<channels::ChannelReply>`

use super::{next_counter, valid_id, Account, Failure, Records, State};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{compiler_fence, Ordering};
use subtle::ConstantTimeEq;
use url::{Host, Url};

pub const MAX_WEBHOOKS_PER_ACCOUNT: usize = 16;
pub const MAX_WEBHOOK_EVENTS: usize = 256;
pub const MAX_WEBHOOK_BODY_BYTES: usize = 64 * 1024;
pub const WEBHOOK_TIMESTAMP_SKEW_SECS: u64 = 300;
pub const WEBHOOK_RATE_WINDOW_SECS: u64 = 60;
pub const WEBHOOK_RATE_LIMIT_PER_MIN: u32 = 30;
pub const MAX_WEBHOOK_DELIVERY_ID_CACHE: usize = 256;

pub const MAX_CHANNELS_PER_ACCOUNT: usize = 8;
pub const MAX_CHANNEL_INBOUND: usize = 256;
pub const MAX_CHANNEL_REPLIES: usize = 256;
pub const MAX_SENDER_ALLOWLIST: usize = 32;
pub const MAX_SENDER_ID_CHARS: usize = 64;
pub const MAX_CHANNEL_TEXT_BYTES: usize = 8 * 1024;
pub const MAX_LABEL_CHARS: usize = 80;
pub const MAX_URL_BYTES: usize = 2048;
pub const MIN_SIGNING_KEY_BYTES: usize = 16;
pub const MAX_SIGNING_KEY_BYTES: usize = 128;

/// Inline BiDi/format character detector (aligned with client format/tag stripping).
pub fn is_bidi_or_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

fn volatile_zeroize(buf: &mut [u8]) {
    for byte in buf.iter_mut() {
        // SAFETY: `byte` is a valid aligned mutable reference inside `buf`.
        unsafe {
            std::ptr::write_volatile(byte, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// Pure `sha2::Sha256` RFC 2104 HMAC-SHA256 with volatile zeroization of key/pad buffers.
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

pub fn parse_sha256_signature_header(header: &str) -> Option<[u8; 32]> {
    let hex = header.trim().strip_prefix("sha256=")?;
    decode_hex_32(hex)
}

/// Anti-enumeration helper: executes a uniform constant-time HMAC-SHA256 check
/// against a fixed zero key so missing/disabled hooks do not leak existence via timing.
pub fn dummy_hmac_verify(data: &[u8], signature_header: Option<&str>) -> bool {
    let computed = hmac_sha256(&[0u8; 32], data);
    let expected = signature_header
        .and_then(parse_sha256_signature_header)
        .unwrap_or([0xAAu8; 32]);
    let _ = bool::from(computed.ct_eq(&expected));
    false
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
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

fn encode_lower_hex(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

/// HMAC-SHA256 / secret-token signing key (`16..=128` bytes; backwards compatible with 32-byte arrays).
/// `Debug` is redacted; NEVER included in public/admin views.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WebhookSigningKey(Vec<u8>);

impl Drop for WebhookSigningKey {
    fn drop(&mut self) {
        let cap = self.0.capacity();
        self.0.resize(cap, 0);
        volatile_zeroize(&mut self.0);
    }
}

impl fmt::Debug for WebhookSigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WebhookSigningKey([REDACTED])")
    }
}

impl WebhookSigningKey {
    pub fn parse_hex(hex: &str) -> Option<Self> {
        decode_hex_32(hex).map(|arr| Self(arr.to_vec()))
    }

    /// Parses a UTF-8 signing secret verbatim (e.g., Slack 32-char Events API Signing Secret
    /// or Telegram `secret_token`) without hex-decoding.
    pub fn parse_utf8_secret(raw: &str) -> Option<Self> {
        if !(MIN_SIGNING_KEY_BYTES..=MAX_SIGNING_KEY_BYTES).contains(&raw.len())
            || raw
                .chars()
                .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
        {
            return None;
        }
        Some(Self(raw.as_bytes().to_vec()))
    }

    pub fn is_valid_len(&self) -> bool {
        (MIN_SIGNING_KEY_BYTES..=MAX_SIGNING_KEY_BYTES).contains(&self.0.len())
    }

    #[cfg(test)]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn verify_signature(&self, payload: &[u8], signature_header: &str) -> bool {
        let computed = hmac_sha256(&self.0, payload);
        let Some(expected) = parse_sha256_signature_header(signature_header) else {
            let _ = bool::from(computed.ct_eq(&[0xAAu8; 32]));
            return false;
        };
        bool::from(computed.ct_eq(&expected))
    }

    pub fn parse_slack_signature_header(header: &str) -> Option<[u8; 32]> {
        let hex = header.trim().strip_prefix("v0=")?;
        decode_hex_32(hex)
    }

    /// Constant-time Slack Events API `v0={hmac_sha256(key, "v0:{ts}:" || raw_body)}` check.
    pub fn verify_slack_signature(
        &self,
        timestamp_raw: &str,
        raw_body: &[u8],
        signature_header: &str,
    ) -> bool {
        let prefix = format!("v0:{timestamp_raw}:");
        let mut signed_buf = Vec::with_capacity(prefix.len().saturating_add(raw_body.len()));
        signed_buf.extend_from_slice(prefix.as_bytes());
        signed_buf.extend_from_slice(raw_body);
        let computed = hmac_sha256(&self.0, &signed_buf);
        let Some(expected) = Self::parse_slack_signature_header(signature_header) else {
            let _ = bool::from(computed.ct_eq(&[0xAAu8; 32]));
            return false;
        };
        bool::from(computed.ct_eq(&expected))
    }

    /// Constant-time Telegram `X-Telegram-Bot-Api-Secret-Token` check supporting both
    /// legacy 64-hex signing keys and verbatim UTF-8 `secret_token` strings (via fixed-width digest).
    pub fn verify_telegram_secret_token(&self, token_header: &str) -> bool {
        let trimmed = token_header.trim();
        if trimmed.is_empty() {
            let _ = bool::from([0u8; 32].ct_eq(&[0xAAu8; 32]));
            return false;
        }
        if self.0.len() == 32 {
            if let Some(provided) = decode_hex_32(trimmed) {
                return bool::from(self.0.as_slice().ct_eq(&provided));
            }
        }
        let expected_hash: [u8; 32] = Sha256::digest(&self.0).into();
        let provided_hash: [u8; 32] = Sha256::digest(trimmed.as_bytes()).into();
        bool::from(expected_hash.ct_eq(&provided_hash))
    }
}

/// FIFO-tracked delivery record for idempotent duplicate `delivery_id` handling.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeenDelivery {
    pub delivery_id: String,
    pub event_id: String,
    pub received_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookSpec {
    pub id: String,
    pub label: String,
    pub routine_id: String,
    pub signing_key: WebhookSigningKey,
    pub enabled: bool,
    pub created_at: u64,
    #[serde(default)]
    pub rate_window_start: u64,
    #[serde(default)]
    pub rate_window_count: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_deliveries: Vec<SeenDelivery>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookEvent {
    pub id: String,
    pub sequence: u64,
    pub hook_id: String,
    pub routine_id: String,
    pub delivery_id: String,
    pub received_at: u64,
    pub payload_json: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acked_at: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Slack,
    Discord,
    Telegram,
    GenericWebhook,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelSpec {
    pub id: String,
    pub kind: ChannelKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbound_url: Option<String>,
    pub signing_key: WebhookSigningKey,
    #[serde(default)]
    pub sender_allowlist: Vec<String>,
    pub enabled: bool,
    pub created_at: u64,
    #[serde(default)]
    pub rate_window_start: u64,
    #[serde(default)]
    pub rate_window_count: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_deliveries: Vec<SeenDelivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_telegram_update_id: Option<u64>,
}

/// Platform headers extracted for unauthenticated public channel webhook ingress.
pub struct ChannelWebhookHeaders<'a> {
    pub naru_signature: Option<&'a str>,
    pub naru_timestamp: Option<u64>,
    pub naru_delivery_id: Option<&'a str>,
    pub slack_signature: Option<&'a str>,
    pub slack_timestamp_raw: Option<&'a str>,
    pub telegram_secret_token: Option<&'a str>,
}

/// Result of authenticating, parsing, and deduplicating an external platform channel webhook.
#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ChannelWebhookOutcome {
    Challenge { challenge: String },
    Ignored { reason: &'static str },
    Accepted { message_id: String, duplicate: bool },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelInboundMessage {
    pub id: String,
    pub sequence: u64,
    pub channel_id: String,
    pub sender_id: String,
    pub received_at: u64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acked_at: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyStatus {
    PendingApproval,
    Approved,
    Sent,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelReply {
    pub id: String,
    pub sequence: u64,
    pub channel_id: String,
    pub recipient_id: String,
    pub text: String,
    pub status: ReplyStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_device: Option<String>,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<u64>,
}

/// Public/admin view of a `WebhookSpec` — NEVER includes `signing_key`.
#[derive(Debug, Serialize)]
pub struct WebhookView<'a> {
    pub id: &'a str,
    pub label: &'a str,
    pub routine_id: &'a str,
    pub enabled: bool,
    pub created_at: u64,
    pub seen_deliveries: usize,
}

impl WebhookSpec {
    pub fn view(&self) -> WebhookView<'_> {
        WebhookView {
            id: &self.id,
            label: &self.label,
            routine_id: &self.routine_id,
            enabled: self.enabled,
            created_at: self.created_at,
            seen_deliveries: self.recent_deliveries.len(),
        }
    }
}

/// Public/admin view of a `ChannelSpec` — NEVER includes `signing_key`.
#[derive(Debug, Serialize)]
pub struct ChannelView<'a> {
    pub id: &'a str,
    pub kind: ChannelKind,
    pub label: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outbound_url: Option<&'a str>,
    pub sender_allowlist: &'a [String],
    pub enabled: bool,
    pub created_at: u64,
}

impl ChannelSpec {
    pub fn view(&self) -> ChannelView<'_> {
        ChannelView {
            id: &self.id,
            kind: self.kind,
            label: &self.label,
            outbound_url: self.outbound_url.as_deref(),
            sender_allowlist: &self.sender_allowlist,
            enabled: self.enabled,
            created_at: self.created_at,
        }
    }
}

/// Result of a webhook trigger ingestion.
#[derive(Debug, Serialize)]
pub struct WebhookTriggerOutcome {
    pub accepted: bool,
    pub event_id: String,
    pub duplicate: bool,
}

/// Checks whether an IPv4 address is globally routable (public).
pub fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _d] = ip.octets();
    if a == 0 || a == 10 || a == 127 || a >= 224 {
        return false;
    }
    if a == 100 && (64..=127).contains(&b) {
        return false;
    }
    if a == 169 && b == 254 {
        return false;
    }
    if a == 172 && (16..=31).contains(&b) {
        return false;
    }
    if a == 192 && b == 168 {
        return false;
    }
    if a == 192 && b == 0 && (c == 0 || c == 2) {
        return false;
    }
    if a == 192 && b == 88 && c == 99 {
        return false;
    }
    if a == 198 && (18..=19).contains(&b) {
        return false;
    }
    if a == 198 && b == 51 && c == 100 {
        return false;
    }
    if a == 203 && b == 0 && c == 113 {
        return false;
    }
    true
}

/// Checks whether an IPv6 address is globally routable (public).
pub fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    let segs = ip.segments();
    if segs[0..6] == [0, 0, 0, 0, 0, 0] {
        return false;
    }
    if segs[0..6] == [0, 0, 0, 0, 0, 0xffff] {
        return false;
    }
    if segs[0..6] == [0, 0, 0, 0, 0xffff, 0] {
        return false;
    }
    if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2..6] == [0, 0, 0, 0] {
        return false;
    }
    if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001 {
        return false;
    }
    if segs[0] == 0x0100 && segs[1..4] == [0, 0, 0] {
        return false;
    }
    if (segs[0] & 0xfe00) == 0xfc00 {
        return false;
    }
    if (segs[0] & 0xffc0) == 0xfe80 || (segs[0] & 0xffc0) == 0xfec0 {
        return false;
    }
    if (segs[0] & 0xff00) == 0xff00 {
        return false;
    }
    if segs[0] == 0x2001 && segs[1] == 0x0000 {
        return false;
    }
    if segs[0] == 0x2001 && segs[1] == 0x0001 {
        return false;
    }
    if segs[0] == 0x2001 && segs[1] == 0x0002 && segs[2] == 0x0000 {
        return false;
    }
    if segs[0] == 0x2001 && segs[1] == 0x0003 {
        return false;
    }
    if segs[0] == 0x2001 && segs[1] == 0x0004 && segs[2] == 0x0112 {
        return false;
    }
    if segs[0] == 0x2001 && ((segs[1] & 0xfff0) == 0x0010 || (segs[1] & 0xfff0) == 0x0020) {
        return false;
    }
    if segs[0] == 0x2001 && segs[1] == 0x0db8 {
        return false;
    }
    if segs[0] == 0x2002 {
        return false;
    }
    if segs[0] == 0x3fff && (segs[1] & 0xf000) == 0x0000 {
        return false;
    }
    (segs[0] & 0xe000) == 0x2000
}

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

/// DNS-free strict public HTTPS SSRF guard matching `src/channels.rs`.
pub fn validate_public_https_url(raw: &str) -> Result<Url, Failure> {
    let invalid = || Failure::new(400, "invalid_outbound_url");
    if raw.is_empty()
        || raw.len() > MAX_URL_BYTES
        || raw
            .chars()
            .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return Err(invalid());
    }
    let parsed = Url::parse(raw).map_err(|_| invalid())?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(invalid());
    }
    if parsed.port() == Some(0) {
        return Err(invalid());
    }
    let host = parsed.host().ok_or_else(invalid)?;
    match host {
        Host::Ipv4(v4) => {
            if !is_public_ipv4(v4) {
                return Err(invalid());
            }
        }
        Host::Ipv6(v6) => {
            if !is_public_ipv6(v6) {
                return Err(invalid());
            }
        }
        Host::Domain(domain) => {
            if domain.is_empty() || domain.ends_with('.') {
                return Err(invalid());
            }
            let lower = domain.to_ascii_lowercase();
            if let Ok(ip) = lower.parse::<IpAddr>() {
                if !is_public_ip(ip) {
                    return Err(invalid());
                }
            }
            if !lower.contains('.')
                || lower == "localhost"
                || lower.ends_with(".localhost")
                || lower.ends_with(".local")
                || lower.ends_with(".internal")
                || lower.ends_with(".home.arpa")
                || lower.ends_with(".localdomain")
                || lower.ends_with(".lan")
            {
                return Err(invalid());
            }
        }
    }
    Ok(parsed)
}

fn valid_channel_label(label: &str) -> bool {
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

fn valid_channel_text(text: &str) -> bool {
    let trimmed = text.trim();
    !trimmed.is_empty()
        && text.len() <= MAX_CHANNEL_TEXT_BYTES
        && !text
            .chars()
            .any(|ch| (ch.is_control() && !matches!(ch, '\n' | '\t')) || is_bidi_or_format_char(ch))
}

fn valid_delivery_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn derive_fallback_delivery_id(raw_body: &[u8]) -> String {
    let digest = Sha256::digest(raw_body);
    let hex = encode_lower_hex(&digest[..16]);
    format!("sha_{hex}")
}

fn check_and_advance_rate_window(
    channel: &ChannelSpec,
    now: u64,
) -> Result<(u64, u32), Failure> {
    if channel.rate_window_start == 0
        || now.saturating_sub(channel.rate_window_start) >= WEBHOOK_RATE_WINDOW_SECS
    {
        Ok((now, 1u32))
    } else if channel.rate_window_count >= WEBHOOK_RATE_LIMIT_PER_MIN {
        Err(Failure::new(429, "rate_limited"))
    } else {
        Ok((
            channel.rate_window_start,
            channel.rate_window_count.saturating_add(1),
        ))
    }
}

fn sanitize_external_channel_text(raw: &str) -> Option<String> {
    let mut cleaned = String::with_capacity(raw.len().min(MAX_CHANNEL_TEXT_BYTES));
    let mut prev_cr = false;
    for ch in raw.chars() {
        if prev_cr {
            prev_cr = false;
            if ch == '\n' {
                continue;
            }
        }
        if ch == '\r' {
            prev_cr = true;
            if cleaned.len() + 1 > MAX_CHANNEL_TEXT_BYTES {
                break;
            }
            cleaned.push('\n');
            continue;
        }
        if (ch.is_control() && !matches!(ch, '\n' | '\t')) || is_bidi_or_format_char(ch) {
            continue;
        }
        if cleaned.len() + ch.len_utf8() > MAX_CHANNEL_TEXT_BYTES {
            break;
        }
        cleaned.push(ch);
    }
    if cleaned.trim().is_empty() || !valid_channel_text(&cleaned) {
        None
    } else {
        Some(cleaned)
    }
}

/// Self-contained ledger mirroring the exact 6 fields added to `Account` in Stage 3.
#[cfg(test)]
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelLedger {
    #[serde(default)]
    pub webhooks: Records<WebhookSpec>,
    #[serde(default)]
    pub webhook_events: Records<WebhookEvent>,
    #[serde(default)]
    pub webhook_event_sequence: u64,
    #[serde(default)]
    pub channels: Records<ChannelSpec>,
    #[serde(default)]
    pub channel_inbound: Records<ChannelInboundMessage>,
    #[serde(default)]
    pub channel_replies: Records<ChannelReply>,
}

/// Shared borrowed view over the 6 `Account` channel/webhook fields.
pub struct LedgerRef<'a> {
    pub webhooks: &'a Records<WebhookSpec>,
    pub webhook_events: &'a Records<WebhookEvent>,
    pub webhook_event_sequence: u64,
    pub channels: &'a Records<ChannelSpec>,
    pub channel_inbound: &'a Records<ChannelInboundMessage>,
    pub channel_replies: &'a Records<ChannelReply>,
}

/// Shared mutable view over the 6 `Account` channel/webhook fields.
pub struct LedgerMut<'a> {
    pub webhooks: &'a mut Records<WebhookSpec>,
    pub webhook_events: &'a mut Records<WebhookEvent>,
    pub webhook_event_sequence: &'a mut u64,
    pub channels: &'a mut Records<ChannelSpec>,
    pub channel_inbound: &'a mut Records<ChannelInboundMessage>,
    pub channel_replies: &'a mut Records<ChannelReply>,
}

#[cfg(test)]
impl ChannelLedger {
    pub fn as_ref(&self) -> LedgerRef<'_> {
        LedgerRef {
            webhooks: &self.webhooks,
            webhook_events: &self.webhook_events,
            webhook_event_sequence: self.webhook_event_sequence,
            channels: &self.channels,
            channel_inbound: &self.channel_inbound,
            channel_replies: &self.channel_replies,
        }
    }

    pub fn as_mut(&mut self) -> LedgerMut<'_> {
        LedgerMut {
            webhooks: &mut self.webhooks,
            webhook_events: &mut self.webhook_events,
            webhook_event_sequence: &mut self.webhook_event_sequence,
            channels: &mut self.channels,
            channel_inbound: &mut self.channel_inbound,
            channel_replies: &mut self.channel_replies,
        }
    }
}

impl<'a> LedgerRef<'a> {
    pub fn list_webhooks(&self) -> Vec<WebhookView<'a>> {
        self.webhooks.values().map(WebhookSpec::view).collect()
    }

    pub fn list_webhook_events(&self) -> Vec<&'a WebhookEvent> {
        let mut events: Vec<&'a WebhookEvent> = self
            .webhook_events
            .values()
            .filter(|ev| ev.acked_at.is_none())
            .collect();
        events.sort_unstable_by_key(|ev| ev.sequence);
        events
    }

    pub fn list_channels(&self) -> Vec<ChannelView<'a>> {
        self.channels.values().map(ChannelSpec::view).collect()
    }

    pub fn list_channel_inbound(
        &self,
        channel_id: &str,
    ) -> Result<Vec<&'a ChannelInboundMessage>, Failure> {
        if !self.channels.contains_key(channel_id) {
            return Err(Failure::not_found());
        }
        let mut msgs: Vec<&'a ChannelInboundMessage> = self
            .channel_inbound
            .values()
            .filter(|m| m.channel_id == channel_id && m.acked_at.is_none())
            .collect();
        msgs.sort_unstable_by_key(|m| m.sequence);
        Ok(msgs)
    }

    pub fn list_channel_replies(&self, channel_id: &str) -> Result<Vec<&'a ChannelReply>, Failure> {
        if !self.channels.contains_key(channel_id) {
            return Err(Failure::not_found());
        }
        let mut replies: Vec<&'a ChannelReply> = self
            .channel_replies
            .values()
            .filter(|r| r.channel_id == channel_id)
            .collect();
        replies.sort_unstable_by_key(|r| r.sequence);
        Ok(replies)
    }

    pub fn valid(&self) -> bool {
        if self.webhooks.len() > MAX_WEBHOOKS_PER_ACCOUNT
            || self.webhook_events.len() > MAX_WEBHOOK_EVENTS
            || self.channels.len() > MAX_CHANNELS_PER_ACCOUNT
            || self.channel_inbound.len() > MAX_CHANNEL_INBOUND
            || self.channel_replies.len() > MAX_CHANNEL_REPLIES
        {
            return false;
        }
        let webhooks_ok = self.webhooks.iter().all(|(id, spec)| {
            valid_id(id)
                && spec.id == *id
                && valid_channel_label(&spec.label)
                && valid_id(&spec.routine_id)
                && spec.signing_key.is_valid_len()
                && spec.recent_deliveries.len() <= MAX_WEBHOOK_DELIVERY_ID_CACHE
                && spec
                    .recent_deliveries
                    .iter()
                    .all(|d| valid_delivery_id(&d.delivery_id) && valid_id(&d.event_id))
        });
        let events_ok = self.webhook_events.iter().all(|(id, ev)| {
            valid_id(id)
                && ev.id == *id
                && ev.sequence > 0
                && ev.sequence <= self.webhook_event_sequence
                && valid_id(&ev.hook_id)
                && valid_id(&ev.routine_id)
                && valid_delivery_id(&ev.delivery_id)
                && ev.payload_json.len() <= MAX_WEBHOOK_BODY_BYTES
        });
        let channels_ok = self.channels.iter().all(|(id, ch)| {
            valid_id(id)
                && ch.id == *id
                && valid_channel_label(&ch.label)
                && ch.signing_key.is_valid_len()
                && ch
                    .outbound_url
                    .as_deref()
                    .is_none_or(|url| validate_public_https_url(url).is_ok())
                && ch.sender_allowlist.len() <= MAX_SENDER_ALLOWLIST
                && ch.sender_allowlist.iter().all(|s| valid_sender_id(s))
                && ch.recent_deliveries.len() <= MAX_WEBHOOK_DELIVERY_ID_CACHE
                && ch
                    .recent_deliveries
                    .iter()
                    .all(|d| valid_delivery_id(&d.delivery_id) && valid_id(&d.event_id))
        });
        let inbound_ok = self.channel_inbound.iter().all(|(id, m)| {
            valid_id(id)
                && m.id == *id
                && m.sequence > 0
                && valid_id(&m.channel_id)
                && valid_sender_id(&m.sender_id)
                && valid_channel_text(&m.text)
        });
        let replies_ok = self.channel_replies.iter().all(|(id, r)| {
            valid_id(id)
                && r.id == *id
                && r.sequence > 0
                && valid_id(&r.channel_id)
                && valid_sender_id(&r.recipient_id)
                && valid_channel_text(&r.text)
        });
        webhooks_ok && events_ok && channels_ok && inbound_ok && replies_ok
    }
}

impl<'a> LedgerMut<'a> {
    pub fn upsert_webhook(
        &mut self,
        id: &str,
        label: String,
        routine_id: String,
        signing_key: WebhookSigningKey,
        enabled: bool,
        now: u64,
    ) -> Result<(bool, bool), Failure> {
        if !valid_id(id) {
            return Err(Failure::new(400, "invalid_id"));
        }
        if !valid_channel_label(&label) {
            return Err(Failure::new(400, "invalid_label"));
        }
        if !valid_id(&routine_id) {
            return Err(Failure::new(400, "invalid_routine_id"));
        }
        let trimmed_label = label.trim().to_owned();
        if let Some(existing) = self.webhooks.get_mut(id) {
            existing.label = trimmed_label;
            existing.routine_id = routine_id;
            existing.signing_key = signing_key;
            existing.enabled = enabled;
            return Ok((false, true));
        }
        if self.webhooks.len() >= MAX_WEBHOOKS_PER_ACCOUNT {
            return Err(Failure::new(507, "webhook_capacity"));
        }
        self.webhooks.insert(
            id.to_owned(),
            WebhookSpec {
                id: id.to_owned(),
                label: trimmed_label,
                routine_id,
                signing_key,
                enabled,
                created_at: now,
                rate_window_start: 0,
                rate_window_count: 0,
                recent_deliveries: Vec::new(),
            },
        );
        Ok((true, true))
    }

    pub fn delete_webhook(&mut self, id: &str) -> Result<bool, Failure> {
        if !self.webhooks.contains_key(id) {
            return Err(Failure::not_found());
        }
        self.webhooks.retain(|k, _| k != id);
        self.webhook_events.retain(|_, ev| ev.hook_id != id);
        Ok(true)
    }

    /// Verifies HMAC-SHA256 signature (constant-time), optional timestamp skew (`±300s`),
    /// idempotent `delivery_id` deduplication (FIFO cap 256), per-hook rate limit (30/min),
    /// and enqueues a bounded `WebhookEvent` (cap 256).
    ///
    /// On unknown or disabled `hook_id`, runs `dummy_hmac_verify` for uniform timing
    /// and returns `Err(Failure::unauthorized())` (`401`).
    pub fn verify_and_enqueue_webhook(
        &mut self,
        hook_id: &str,
        signature_header: Option<&str>,
        timestamp_secs: Option<u64>,
        delivery_id: Option<&str>,
        raw_body: &[u8],
        now: u64,
    ) -> Result<(WebhookTriggerOutcome, bool), Failure> {
        if raw_body.len() > MAX_WEBHOOK_BODY_BYTES {
            return Err(Failure::new(413, "payload_too_large"));
        }

        // Look up hook; anti-enumeration: missing or disabled hook runs dummy HMAC and returns 401.
        let Some(hook_snapshot) = self.webhooks.get(hook_id).filter(|h| h.enabled).cloned() else {
            let _ = dummy_hmac_verify(raw_body, signature_header);
            return Err(Failure::unauthorized());
        };

        let Some(sig) = signature_header else {
            let _ = dummy_hmac_verify(raw_body, None);
            return Err(Failure::unauthorized());
        };

        // Determine signed payload & delivery_id with domain separation between timestamped and raw-body modes.
        let effective_delivery_id = match (timestamp_secs, delivery_id) {
            (Some(ts), Some(did)) => {
                if !valid_delivery_id(did) || now.abs_diff(ts) > WEBHOOK_TIMESTAMP_SKEW_SECS {
                    let _ = dummy_hmac_verify(raw_body, Some(sig));
                    return Err(Failure::unauthorized());
                }
                let prefix = format!("{ts}.{did}.");
                let mut signed_buf =
                    Vec::with_capacity(prefix.len().saturating_add(raw_body.len()));
                signed_buf.extend_from_slice(prefix.as_bytes());
                signed_buf.extend_from_slice(raw_body);
                if !hook_snapshot.signing_key.verify_signature(&signed_buf, sig) {
                    return Err(Failure::unauthorized());
                }
                did.to_owned()
            }
            (Some(ts), None) => {
                if now.abs_diff(ts) > WEBHOOK_TIMESTAMP_SKEW_SECS {
                    let _ = dummy_hmac_verify(raw_body, Some(sig));
                    return Err(Failure::unauthorized());
                }
                let prefix = format!("{ts}..");
                let mut signed_buf =
                    Vec::with_capacity(prefix.len().saturating_add(raw_body.len()));
                signed_buf.extend_from_slice(prefix.as_bytes());
                signed_buf.extend_from_slice(raw_body);
                if !hook_snapshot.signing_key.verify_signature(&signed_buf, sig) {
                    return Err(Failure::unauthorized());
                }
                derive_fallback_delivery_id(raw_body)
            }
            (None, Some(_unauth_did)) => {
                // Reject unauthenticated X-Naru-Delivery-Id without signed timestamp header to block replay/dedupe bypass.
                let _ = dummy_hmac_verify(raw_body, Some(sig));
                return Err(Failure::unauthorized());
            }
            (None, None) => {
                if !hook_snapshot.signing_key.verify_signature(raw_body, sig) {
                    return Err(Failure::unauthorized());
                }
                derive_fallback_delivery_id(raw_body)
            }
        };

        // Idempotent duplicate delivery_id check BEFORE rate-limiting or enqueueing.
        if let Some(seen) = hook_snapshot
            .recent_deliveries
            .iter()
            .find(|d| d.delivery_id == effective_delivery_id)
        {
            return Ok((
                WebhookTriggerOutcome {
                    accepted: true,
                    event_id: seen.event_id.clone(),
                    duplicate: true,
                },
                false,
            ));
        }

        // Validate UTF-8 JSON body.
        let payload_str =
            std::str::from_utf8(raw_body).map_err(|_| Failure::new(400, "invalid_json"))?;
        let parsed_json: serde_json::Value =
            serde_json::from_str(payload_str).map_err(|_| Failure::new(400, "invalid_json"))?;
        let canonical_payload =
            serde_json::to_string(&parsed_json).map_err(|_| Failure::new(400, "invalid_json"))?;
        if canonical_payload.len() > MAX_WEBHOOK_BODY_BYTES {
            return Err(Failure::new(413, "payload_too_large"));
        }

        // Enforce per-hook sliding 60-second rate limit.
        let (next_window_start, next_window_count) = if hook_snapshot.rate_window_start == 0
            || now.saturating_sub(hook_snapshot.rate_window_start) >= WEBHOOK_RATE_WINDOW_SECS
        {
            (now, 1u32)
        } else if hook_snapshot.rate_window_count >= WEBHOOK_RATE_LIMIT_PER_MIN {
            return Err(Failure::new(429, "rate_limited"));
        } else {
            (
                hook_snapshot.rate_window_start,
                hook_snapshot.rate_window_count.saturating_add(1),
            )
        };

        // Bounded queue (MAX_WEBHOOK_EVENTS = 256): evict oldest acked event if full.
        if self.webhook_events.len() >= MAX_WEBHOOK_EVENTS {
            let oldest_acked = self
                .webhook_events
                .values()
                .filter(|ev| ev.acked_at.is_some())
                .min_by_key(|ev| ev.sequence)
                .map(|ev| ev.id.clone());
            if let Some(evict_id) = oldest_acked {
                self.webhook_events.retain(|k, _| k != evict_id);
            } else {
                return Err(Failure::new(507, "webhook_queue_full"));
            }
        }

        let seq = next_counter(*self.webhook_event_sequence)?;
        *self.webhook_event_sequence = seq;
        let event_id = format!("ev_{seq}");

        if let Some(hook) = self.webhooks.get_mut(hook_id) {
            hook.rate_window_start = next_window_start;
            hook.rate_window_count = next_window_count;
            while hook.recent_deliveries.len() >= MAX_WEBHOOK_DELIVERY_ID_CACHE {
                let _ = hook.recent_deliveries.remove(0);
            }
            hook.recent_deliveries.push(SeenDelivery {
                delivery_id: effective_delivery_id.clone(),
                event_id: event_id.clone(),
                received_at: now,
            });
        }

        self.webhook_events.insert(
            event_id.clone(),
            WebhookEvent {
                id: event_id.clone(),
                sequence: seq,
                hook_id: hook_snapshot.id,
                routine_id: hook_snapshot.routine_id,
                delivery_id: effective_delivery_id,
                received_at: now,
                payload_json: canonical_payload,
                acked_at: None,
            },
        );

        Ok((
            WebhookTriggerOutcome {
                accepted: true,
                event_id,
                duplicate: false,
            },
            true,
        ))
    }

    pub fn ack_webhook_event(
        &mut self,
        event_id: &str,
        now: u64,
    ) -> Result<(WebhookEvent, bool), Failure> {
        let Some(event) = self.webhook_events.get_mut(event_id) else {
            return Err(Failure::not_found());
        };
        let changed = event.acked_at.is_none();
        if changed {
            event.acked_at = Some(now);
        }
        Ok((event.clone(), changed))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_channel(
        &mut self,
        id: &str,
        kind: ChannelKind,
        label: String,
        outbound_url: Option<String>,
        sender_allowlist: Vec<String>,
        signing_key: WebhookSigningKey,
        enabled: bool,
        now: u64,
    ) -> Result<(bool, bool), Failure> {
        if !valid_id(id) {
            return Err(Failure::new(400, "invalid_id"));
        }
        if !valid_channel_label(&label) {
            return Err(Failure::new(400, "invalid_label"));
        }
        let canonical_url = match outbound_url {
            Some(raw) if !raw.trim().is_empty() => {
                let parsed = validate_public_https_url(raw.trim())?;
                Some(parsed.into())
            }
            _ => None,
        };
        if sender_allowlist.len() > MAX_SENDER_ALLOWLIST {
            return Err(Failure::new(400, "allowlist_too_large"));
        }
        let mut clean_allowlist = Vec::with_capacity(sender_allowlist.len());
        for sender in sender_allowlist {
            if !valid_sender_id(&sender) {
                return Err(Failure::new(400, "invalid_sender_id"));
            }
            let trimmed = sender.trim().to_owned();
            if !clean_allowlist.contains(&trimmed) {
                clean_allowlist.push(trimmed);
            }
        }
        let trimmed_label = label.trim().to_owned();
        if let Some(existing) = self.channels.get_mut(id) {
            existing.kind = kind;
            existing.label = trimmed_label;
            existing.outbound_url = canonical_url;
            existing.sender_allowlist = clean_allowlist;
            existing.signing_key = signing_key;
            existing.enabled = enabled;
            return Ok((false, true));
        }
        if self.channels.len() >= MAX_CHANNELS_PER_ACCOUNT {
            return Err(Failure::new(507, "channel_capacity"));
        }
        self.channels.insert(
            id.to_owned(),
            ChannelSpec {
                id: id.to_owned(),
                kind,
                label: trimmed_label,
                outbound_url: canonical_url,
                signing_key,
                sender_allowlist: clean_allowlist,
                enabled,
                created_at: now,
                rate_window_start: 0,
                rate_window_count: 0,
                recent_deliveries: Vec::new(),
                last_telegram_update_id: None,
            },
        );
        Ok((true, true))
    }

    /// Authenticates and ingests an external platform webhook for Slack, Telegram, Discord,
    /// or GenericWebhook with pre-JSON cryptographic verification, bot-loop suppression,
    /// idempotent delivery deduplication, fail-closed non-empty `sender_allowlist`, and rate limits.
    pub fn verify_and_ingest_channel_webhook(
        &mut self,
        channel_id: &str,
        headers: &ChannelWebhookHeaders<'_>,
        raw_body: &[u8],
        now: u64,
    ) -> Result<(ChannelWebhookOutcome, bool), Failure> {
        if raw_body.len() > MAX_WEBHOOK_BODY_BYTES {
            return Err(Failure::new(413, "payload_too_large"));
        }

        let dummy_sig = headers.naru_signature.or(headers.slack_signature);
        let Some(channel_snapshot) = self.channels.get(channel_id).filter(|c| c.enabled).cloned()
        else {
            let _ = dummy_hmac_verify(raw_body, dummy_sig);
            return Err(Failure::unauthorized());
        };

        // Step 1: Verify platform cryptographic authenticator BEFORE touching JSON payload.
        let naru_delivery_id = match channel_snapshot.kind {
            ChannelKind::Slack => {
                let (Some(sig), Some(ts_raw)) =
                    (headers.slack_signature, headers.slack_timestamp_raw)
                else {
                    let _ = dummy_hmac_verify(raw_body, headers.slack_signature);
                    return Err(Failure::unauthorized());
                };
                let ts_trimmed = ts_raw.trim();
                let ts = (!ts_trimmed.is_empty() && ts_trimmed.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| ts_trimmed.parse::<u64>().ok())
                    .flatten()
                    .filter(|&parsed| now.abs_diff(parsed) <= WEBHOOK_TIMESTAMP_SKEW_SECS);
                let Some(_) = ts else {
                    let _ = dummy_hmac_verify(raw_body, Some(sig));
                    return Err(Failure::unauthorized());
                };
                if !channel_snapshot
                    .signing_key
                    .verify_slack_signature(ts_trimmed, raw_body, sig)
                {
                    return Err(Failure::unauthorized());
                }
                None
            }
            ChannelKind::Telegram => {
                let Some(tok) = headers.telegram_secret_token else {
                    let _ = dummy_hmac_verify(raw_body, None);
                    return Err(Failure::unauthorized());
                };
                if !channel_snapshot.signing_key.verify_telegram_secret_token(tok) {
                    let _ = dummy_hmac_verify(raw_body, None);
                    return Err(Failure::unauthorized());
                }
                None
            }
            ChannelKind::Discord | ChannelKind::GenericWebhook => {
                let Some(sig) = headers.naru_signature else {
                    let _ = dummy_hmac_verify(raw_body, None);
                    return Err(Failure::unauthorized());
                };
                match (headers.naru_timestamp, headers.naru_delivery_id) {
                    (Some(ts), Some(did)) => {
                        if !valid_delivery_id(did) || now.abs_diff(ts) > WEBHOOK_TIMESTAMP_SKEW_SECS
                        {
                            let _ = dummy_hmac_verify(raw_body, Some(sig));
                            return Err(Failure::unauthorized());
                        }
                        let prefix = format!("{ts}.{did}.");
                        let mut signed_buf =
                            Vec::with_capacity(prefix.len().saturating_add(raw_body.len()));
                        signed_buf.extend_from_slice(prefix.as_bytes());
                        signed_buf.extend_from_slice(raw_body);
                        if !channel_snapshot.signing_key.verify_signature(&signed_buf, sig) {
                            return Err(Failure::unauthorized());
                        }
                        Some(did.to_owned())
                    }
                    (Some(ts), None) => {
                        if now.abs_diff(ts) > WEBHOOK_TIMESTAMP_SKEW_SECS {
                            let _ = dummy_hmac_verify(raw_body, Some(sig));
                            return Err(Failure::unauthorized());
                        }
                        let prefix = format!("{ts}..");
                        let mut signed_buf =
                            Vec::with_capacity(prefix.len().saturating_add(raw_body.len()));
                        signed_buf.extend_from_slice(prefix.as_bytes());
                        signed_buf.extend_from_slice(raw_body);
                        if !channel_snapshot.signing_key.verify_signature(&signed_buf, sig) {
                            return Err(Failure::unauthorized());
                        }
                        None
                    }
                    (None, _) => {
                        // Public channel webhooks require signed timestamp skew bounds to prevent 256+ replay.
                        let _ = dummy_hmac_verify(raw_body, Some(sig));
                        return Err(Failure::unauthorized());
                    }
                }
            }
        };

        // Step 2: Parse authenticated UTF-8 JSON body.
        let payload_str =
            std::str::from_utf8(raw_body).map_err(|_| Failure::new(400, "invalid_json"))?;
        let payload: serde_json::Value =
            serde_json::from_str(payload_str).map_err(|_| Failure::new(400, "invalid_json"))?;

        // Step 3: Extract platform message or challenge/ignore outcome.
        let (delivery_id, sender_id, text) = match channel_snapshot.kind {
            ChannelKind::Slack => {
                let Some(event_type) = payload.get("type").and_then(|v| v.as_str()) else {
                    return Err(Failure::new(400, "invalid_json"));
                };
                if event_type == "url_verification" {
                    let Some(challenge) = payload.get("challenge").and_then(|v| v.as_str()) else {
                        return Err(Failure::new(400, "invalid_json"));
                    };
                    if challenge.is_empty()
                        || challenge.len() > 256
                        || challenge
                            .chars()
                            .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
                    {
                        return Err(Failure::new(400, "invalid_challenge"));
                    }
                    let (next_start, next_count) =
                        check_and_advance_rate_window(&channel_snapshot, now)?;
                    if let Some(ch) = self.channels.get_mut(channel_id) {
                        ch.rate_window_start = next_start;
                        ch.rate_window_count = next_count;
                    }
                    return Ok((
                        ChannelWebhookOutcome::Challenge {
                            challenge: challenge.to_owned(),
                        },
                        true,
                    ));
                }
                if event_type != "event_callback" {
                    return Ok((
                        ChannelWebhookOutcome::Ignored {
                            reason: "unsupported_event_type",
                        },
                        false,
                    ));
                }
                let Some(event) = payload.get("event").and_then(|v| v.as_object()) else {
                    return Err(Failure::new(400, "invalid_json"));
                };
                let inner_type = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let is_bot_event = event.get("bot_id").is_some_and(|v| !v.is_null())
                    || event.get("subtype").is_some_and(|v| !v.is_null())
                    || event.get("bot_profile").is_some_and(|v| !v.is_null());
                if !matches!(inner_type, "message" | "app_mention") || is_bot_event {
                    return Ok((
                        ChannelWebhookOutcome::Ignored {
                            reason: "bot_or_non_user_event",
                        },
                        false,
                    ));
                }
                let Some(user) = event
                    .get("user")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return Ok((
                        ChannelWebhookOutcome::Ignored {
                            reason: "missing_sender",
                        },
                        false,
                    ));
                };
                let Some(clean_text) = event
                    .get("text")
                    .and_then(|v| v.as_str())
                    .and_then(sanitize_external_channel_text)
                else {
                    return Ok((
                        ChannelWebhookOutcome::Ignored {
                            reason: "empty_text",
                        },
                        false,
                    ));
                };
                let did = payload
                    .get("event_id")
                    .and_then(|v| v.as_str())
                    .map(|eid| format!("sl_{eid}"))
                    .filter(|s| valid_delivery_id(s))
                    .unwrap_or_else(|| derive_fallback_delivery_id(raw_body));
                (did, user.to_owned(), clean_text)
            }
            ChannelKind::Telegram => {
                let Some(update_id) = payload.get("update_id").and_then(|v| v.as_u64()) else {
                    return Err(Failure::new(400, "invalid_json"));
                };
                let did = format!("tg_{update_id}");
                let Some(message) = payload.get("message").and_then(|v| v.as_object()) else {
                    return Ok((
                        ChannelWebhookOutcome::Ignored {
                            reason: "bot_or_non_text_update",
                        },
                        false,
                    ));
                };
                let from_obj = message.get("from").and_then(|v| v.as_object());
                if from_obj
                    .and_then(|f| f.get("is_bot"))
                    .and_then(|b| b.as_bool())
                    == Some(true)
                {
                    return Ok((
                        ChannelWebhookOutcome::Ignored {
                            reason: "bot_or_non_text_update",
                        },
                        false,
                    ));
                }
                let sender = from_obj.and_then(|f| f.get("id")).and_then(|id_val| {
                    if let Some(u) = id_val.as_u64() {
                        Some(u.to_string())
                    } else if let Some(i) = id_val.as_i64() {
                        Some(i.to_string())
                    } else {
                        id_val.as_str().map(|s| s.trim().to_owned())
                    }
                });
                let Some(sender) = sender.filter(|s| !s.is_empty()) else {
                    return Ok((
                        ChannelWebhookOutcome::Ignored {
                            reason: "missing_sender",
                        },
                        false,
                    ));
                };
                let Some(clean_text) = message
                    .get("text")
                    .and_then(|v| v.as_str())
                    .and_then(sanitize_external_channel_text)
                else {
                    return Ok((
                        ChannelWebhookOutcome::Ignored {
                            reason: "bot_or_non_text_update",
                        },
                        false,
                    ));
                };
                (did, sender, clean_text)
            }
            ChannelKind::Discord | ChannelKind::GenericWebhook => {
                let author_obj = payload.get("author").and_then(|v| v.as_object());
                if author_obj
                    .and_then(|a| a.get("bot"))
                    .and_then(|b| b.as_bool())
                    == Some(true)
                {
                    return Ok((
                        ChannelWebhookOutcome::Ignored {
                            reason: "bot_message",
                        },
                        false,
                    ));
                }
                let sender = payload
                    .get("sender_id")
                    .and_then(|v| v.as_str())
                    .or_else(|| author_obj.and_then(|a| a.get("id")).and_then(|v| v.as_str()))
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let Some(sender) = sender else {
                    return Ok((
                        ChannelWebhookOutcome::Ignored {
                            reason: "missing_sender",
                        },
                        false,
                    ));
                };
                let Some(clean_text) = payload
                    .get("text")
                    .and_then(|v| v.as_str())
                    .or_else(|| payload.get("content").and_then(|v| v.as_str()))
                    .and_then(sanitize_external_channel_text)
                else {
                    return Ok((
                        ChannelWebhookOutcome::Ignored {
                            reason: "empty_text",
                        },
                        false,
                    ));
                };
                let did = naru_delivery_id.unwrap_or_else(|| derive_fallback_delivery_id(raw_body));
                (did, sender.to_owned(), clean_text)
            }
        };

        // Step 4: Idempotent delivery deduplication & monotonic Telegram update_id floor BEFORE queue mutation.
        if let Some(seen) = channel_snapshot
            .recent_deliveries
            .iter()
            .find(|d| d.delivery_id == delivery_id)
        {
            return Ok((
                ChannelWebhookOutcome::Accepted {
                    message_id: seen.event_id.clone(),
                    duplicate: true,
                },
                false,
            ));
        }
        let parsed_tg_update_id = if channel_snapshot.kind == ChannelKind::Telegram {
            let update_id = delivery_id
                .strip_prefix("tg_")
                .and_then(|s| s.parse::<u64>().ok());
            if let (Some(uid), Some(last_uid)) = (update_id, channel_snapshot.last_telegram_update_id)
            {
                if uid <= last_uid {
                    return Ok((
                        ChannelWebhookOutcome::Ignored {
                            reason: "stale_telegram_update",
                        },
                        false,
                    ));
                }
            }
            update_id
        } else {
            None
        };

        // Step 5: Fail-closed sender allowlist (public webhooks NEVER allow an empty allowlist).
        if channel_snapshot.sender_allowlist.is_empty()
            || !valid_sender_id(&sender_id)
            || !channel_snapshot
                .sender_allowlist
                .iter()
                .any(|allowed| allowed == sender_id.trim())
        {
            return Err(Failure::new(403, "sender_not_allowed"));
        }

        // Step 6: Per-channel rate limit + bounded inbound queue insertion.
        let (next_window_start, next_window_count) =
            check_and_advance_rate_window(&channel_snapshot, now)?;

        if self.channel_inbound.len() >= MAX_CHANNEL_INBOUND {
            let oldest_acked = self
                .channel_inbound
                .values()
                .filter(|m| m.acked_at.is_some())
                .min_by_key(|m| m.sequence)
                .map(|m| m.id.clone());
            if let Some(evict_id) = oldest_acked {
                self.channel_inbound.retain(|k, _| k != evict_id);
            } else {
                return Err(Failure::new(507, "channel_inbound_full"));
            }
        }

        let mut next_seq = next_counter(
            self.channel_inbound
                .values()
                .map(|m| m.sequence)
                .max()
                .unwrap_or(0),
        )?;
        let mut msg_id = format!("in_{next_seq}");
        let mut attempts = 0usize;
        while self.channel_inbound.contains_key(&msg_id) {
            attempts += 1;
            if attempts > 64 {
                return Err(Failure::new(507, "channel_inbound_full"));
            }
            next_seq = next_counter(next_seq)?;
            msg_id = format!("in_{next_seq}");
        }

        if let Some(ch) = self.channels.get_mut(channel_id) {
            ch.rate_window_start = next_window_start;
            ch.rate_window_count = next_window_count;
            if let Some(uid) = parsed_tg_update_id {
                ch.last_telegram_update_id = Some(ch.last_telegram_update_id.map_or(uid, |prev| prev.max(uid)));
            }
            while ch.recent_deliveries.len() >= MAX_WEBHOOK_DELIVERY_ID_CACHE {
                let _ = ch.recent_deliveries.remove(0);
            }
            ch.recent_deliveries.push(SeenDelivery {
                delivery_id,
                event_id: msg_id.clone(),
                received_at: now,
            });
        }

        self.channel_inbound.insert(
            msg_id.clone(),
            ChannelInboundMessage {
                id: msg_id.clone(),
                sequence: next_seq,
                channel_id: channel_id.to_owned(),
                sender_id,
                received_at: now,
                text,
                acked_at: None,
            },
        );

        Ok((
            ChannelWebhookOutcome::Accepted {
                message_id: msg_id,
                duplicate: false,
            },
            true,
        ))
    }

    pub fn delete_channel(&mut self, id: &str) -> Result<bool, Failure> {
        if !self.channels.contains_key(id) {
            return Err(Failure::not_found());
        }
        self.channels.retain(|k, _| k != id);
        self.channel_inbound.retain(|_, m| m.channel_id != id);
        self.channel_replies.retain(|_, r| r.channel_id != id);
        Ok(true)
    }

    pub fn enqueue_channel_inbound(
        &mut self,
        channel_id: &str,
        id: &str,
        sender_id: &str,
        text: String,
        now: u64,
    ) -> Result<(ChannelInboundMessage, bool), Failure> {
        if !valid_id(id) {
            return Err(Failure::new(400, "invalid_id"));
        }
        if !valid_sender_id(sender_id) {
            return Err(Failure::new(400, "invalid_sender_id"));
        }
        if !valid_channel_text(&text) {
            return Err(Failure::new(400, "invalid_text"));
        }
        let Some(channel) = self.channels.get(channel_id) else {
            return Err(Failure::not_found());
        };
        if !channel.enabled {
            return Err(Failure::new(403, "channel_disabled"));
        }
        let trimmed_sender = sender_id.trim();
        if channel.sender_allowlist.is_empty()
            || !channel.sender_allowlist.iter().any(|s| s == trimmed_sender)
        {
            return Err(Failure::new(403, "sender_not_allowed"));
        }
        if let Some(existing) = self.channel_inbound.get(id) {
            if existing.channel_id == channel_id
                && existing.sender_id == trimmed_sender
                && existing.text == text
            {
                return Ok((existing.clone(), false));
            }
            return Err(Failure::new(409, "inbound_exists"));
        }
        if self.channel_inbound.len() >= MAX_CHANNEL_INBOUND {
            let oldest_acked = self
                .channel_inbound
                .values()
                .filter(|m| m.acked_at.is_some())
                .min_by_key(|m| m.sequence)
                .map(|m| m.id.clone());
            if let Some(evict_id) = oldest_acked {
                self.channel_inbound.retain(|k, _| k != evict_id);
            } else {
                return Err(Failure::new(507, "channel_inbound_full"));
            }
        }
        let next_seq = next_counter(
            self.channel_inbound
                .values()
                .map(|m| m.sequence)
                .max()
                .unwrap_or(0),
        )?;
        let msg = ChannelInboundMessage {
            id: id.to_owned(),
            sequence: next_seq,
            channel_id: channel_id.to_owned(),
            sender_id: trimmed_sender.to_owned(),
            received_at: now,
            text,
            acked_at: None,
        };
        self.channel_inbound.insert(id.to_owned(), msg.clone());
        Ok((msg, true))
    }

    pub fn ack_channel_inbound(
        &mut self,
        channel_id: &str,
        msg_id: &str,
        now: u64,
    ) -> Result<(ChannelInboundMessage, bool), Failure> {
        let Some(msg) = self
            .channel_inbound
            .get_mut(msg_id)
            .filter(|m| m.channel_id == channel_id)
        else {
            return Err(Failure::not_found());
        };
        let changed = msg.acked_at.is_none();
        if changed {
            msg.acked_at = Some(now);
        }
        Ok((msg.clone(), changed))
    }

    /// Always creates an outbound reply in `ReplyStatus::PendingApproval`.
    pub fn create_channel_reply(
        &mut self,
        channel_id: &str,
        id: &str,
        recipient_id: &str,
        text: String,
        created_by_device: Option<&str>,
        now: u64,
    ) -> Result<(ChannelReply, bool), Failure> {
        if !valid_id(id) {
            return Err(Failure::new(400, "invalid_id"));
        }
        if !valid_sender_id(recipient_id) {
            return Err(Failure::new(400, "invalid_recipient_id"));
        }
        if !valid_channel_text(&text) {
            return Err(Failure::new(400, "invalid_text"));
        }
        let Some(channel) = self.channels.get(channel_id) else {
            return Err(Failure::not_found());
        };
        if !channel.enabled {
            return Err(Failure::new(403, "channel_disabled"));
        }
        let trimmed_recipient = recipient_id.trim();
        if let Some(existing) = self.channel_replies.get(id) {
            if existing.channel_id == channel_id
                && existing.recipient_id == trimmed_recipient
                && existing.text == text
                && existing.created_by_device.as_deref() == created_by_device
            {
                return Ok((existing.clone(), false));
            }
            return Err(Failure::new(409, "reply_exists"));
        }
        if self.channel_replies.len() >= MAX_CHANNEL_REPLIES {
            let oldest_terminal = self
                .channel_replies
                .values()
                .filter(|r| matches!(r.status, ReplyStatus::Sent | ReplyStatus::Cancelled))
                .min_by_key(|r| r.sequence)
                .map(|r| r.id.clone());
            if let Some(evict_id) = oldest_terminal {
                self.channel_replies.retain(|k, _| k != evict_id);
            } else {
                return Err(Failure::new(507, "channel_reply_queue_full"));
            }
        }
        let next_seq = next_counter(
            self.channel_replies
                .values()
                .map(|r| r.sequence)
                .max()
                .unwrap_or(0),
        )?;
        let reply = ChannelReply {
            id: id.to_owned(),
            sequence: next_seq,
            channel_id: channel_id.to_owned(),
            recipient_id: trimmed_recipient.to_owned(),
            text,
            status: ReplyStatus::PendingApproval,
            created_by_device: created_by_device.map(str::to_owned),
            created_at: now,
            decided_at: None,
            sent_at: None,
        };
        self.channel_replies.insert(id.to_owned(), reply.clone());
        Ok((reply, true))
    }

    pub fn approve_channel_reply(
        &mut self,
        channel_id: &str,
        reply_id: &str,
        now: u64,
    ) -> Result<(ChannelReply, bool), Failure> {
        let Some(reply) = self
            .channel_replies
            .get_mut(reply_id)
            .filter(|r| r.channel_id == channel_id)
        else {
            return Err(Failure::not_found());
        };
        match reply.status {
            ReplyStatus::PendingApproval => {
                reply.status = ReplyStatus::Approved;
                reply.decided_at = Some(now);
                Ok((reply.clone(), true))
            }
            ReplyStatus::Approved => Ok((reply.clone(), false)),
            ReplyStatus::Sent | ReplyStatus::Cancelled => {
                Err(Failure::new(409, "invalid_reply_state"))
            }
        }
    }

    pub fn cancel_channel_reply(
        &mut self,
        channel_id: &str,
        reply_id: &str,
        now: u64,
    ) -> Result<(ChannelReply, bool), Failure> {
        let Some(reply) = self
            .channel_replies
            .get_mut(reply_id)
            .filter(|r| r.channel_id == channel_id)
        else {
            return Err(Failure::not_found());
        };
        match reply.status {
            ReplyStatus::PendingApproval | ReplyStatus::Approved => {
                reply.status = ReplyStatus::Cancelled;
                reply.decided_at = Some(now);
                Ok((reply.clone(), true))
            }
            ReplyStatus::Cancelled => Ok((reply.clone(), false)),
            ReplyStatus::Sent => Err(Failure::new(409, "invalid_reply_state")),
        }
    }

    pub fn mark_channel_reply_sent(
        &mut self,
        channel_id: &str,
        reply_id: &str,
        now: u64,
    ) -> Result<(ChannelReply, bool), Failure> {
        let Some(reply) = self
            .channel_replies
            .get_mut(reply_id)
            .filter(|r| r.channel_id == channel_id)
        else {
            return Err(Failure::not_found());
        };
        match reply.status {
            ReplyStatus::Approved => {
                reply.status = ReplyStatus::Sent;
                reply.sent_at = Some(now);
                Ok((reply.clone(), true))
            }
            ReplyStatus::Sent => Ok((reply.clone(), false)),
            ReplyStatus::PendingApproval | ReplyStatus::Cancelled => {
                Err(Failure::new(409, "approval_required"))
            }
        }
    }
}

impl State {
    /// Finds the account owning a globally unique `hook_id`.
    pub fn find_webhook_account(&self, hook_id: &str) -> Option<&str> {
        self.accounts
            .iter()
            .find(|(_, account)| account.webhooks.contains_key(hook_id))
            .map(|(account_id, _)| account_id.as_str())
    }

    /// Returns `true` if `hook_id` is already owned by a different account.
    pub fn webhook_id_owned_by_other(&self, account_id: &str, hook_id: &str) -> bool {
        self.accounts.iter().any(|(other_id, account)| {
            other_id != account_id && account.webhooks.contains_key(hook_id)
        })
    }
}

impl Account {
    pub fn channel_ledger_ref(&self) -> LedgerRef<'_> {
        LedgerRef {
            webhooks: &self.webhooks,
            webhook_events: &self.webhook_events,
            webhook_event_sequence: self.webhook_event_sequence,
            channels: &self.channels,
            channel_inbound: &self.channel_inbound,
            channel_replies: &self.channel_replies,
        }
    }

    pub fn channel_ledger_mut(&mut self) -> LedgerMut<'_> {
        LedgerMut {
            webhooks: &mut self.webhooks,
            webhook_events: &mut self.webhook_events,
            webhook_event_sequence: &mut self.webhook_event_sequence,
            channels: &mut self.channels,
            channel_inbound: &mut self.channel_inbound,
            channel_replies: &mut self.channel_replies,
        }
    }

    pub fn list_webhooks(&self) -> Vec<WebhookView<'_>> {
        self.channel_ledger_ref().list_webhooks()
    }

    pub fn webhook_view(&self, id: &str) -> Option<WebhookView<'_>> {
        self.webhooks.get(id).map(WebhookSpec::view)
    }

    pub fn list_webhook_events(&self) -> Vec<&WebhookEvent> {
        self.channel_ledger_ref().list_webhook_events()
    }

    pub fn list_channels(&self) -> Vec<ChannelView<'_>> {
        self.channel_ledger_ref().list_channels()
    }

    pub fn channel_view(&self, id: &str) -> Option<ChannelView<'_>> {
        self.channels.get(id).map(ChannelSpec::view)
    }

    pub fn list_channel_inbound(
        &self,
        channel_id: &str,
    ) -> Result<Vec<&ChannelInboundMessage>, Failure> {
        self.channel_ledger_ref().list_channel_inbound(channel_id)
    }

    pub fn list_channel_replies(&self, channel_id: &str) -> Result<Vec<&ChannelReply>, Failure> {
        self.channel_ledger_ref().list_channel_replies(channel_id)
    }

    pub(super) fn valid_channels(&self) -> bool {
        self.channel_ledger_ref().valid()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_key() -> WebhookSigningKey {
        WebhookSigningKey::parse_hex(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .unwrap()
    }

    fn sign(key: &WebhookSigningKey, ts: u64, delivery_id: &str, body: &[u8]) -> String {
        let mut msg = format!("{ts}.{delivery_id}.").into_bytes();
        msg.extend_from_slice(body);
        format!(
            "sha256={}",
            encode_lower_hex(&hmac_sha256(key.as_bytes(), &msg))
        )
    }

    #[test]
    fn signing_key_debug_is_redacted() {
        let key = test_key();
        assert_eq!(format!("{key:?}"), "WebhookSigningKey([REDACTED])");
    }

    #[test]
    fn ledger_webhook_hmac_idempotency_and_fifo_dedupe() {
        let mut ledger = ChannelLedger::default();
        let key = test_key();
        let (created, changed) = ledger
            .as_mut()
            .upsert_webhook(
                "hook_1",
                "Deploy Hook".into(),
                "r_1".into(),
                key.clone(),
                true,
                1000,
            )
            .unwrap();
        assert!(created && changed);

        let body = br#"{"deploy":true}"#;
        let sig = sign(&key, 1000, "deliv_1", body);
        let (out1, ch1) = ledger
            .as_mut()
            .verify_and_enqueue_webhook(
                "hook_1",
                Some(&sig),
                Some(1000),
                Some("deliv_1"),
                body,
                1005,
            )
            .unwrap();
        assert!(out1.accepted && !out1.duplicate && ch1);
        assert_eq!(out1.event_id, "ev_1");

        // Idempotent duplicate delivery returns existing event_id without re-enqueueing.
        let (out2, ch2) = ledger
            .as_mut()
            .verify_and_enqueue_webhook(
                "hook_1",
                Some(&sig),
                Some(1000),
                Some("deliv_1"),
                body,
                1006,
            )
            .unwrap();
        assert!(out2.accepted && out2.duplicate && !ch2);
        assert_eq!(out2.event_id, "ev_1");
        assert_eq!(ledger.as_ref().list_webhook_events().len(), 1);

        // Stale timestamp (> 300s) fails with 401.
        let stale_sig = sign(&key, 600, "deliv_stale", body);
        let err = ledger
            .as_mut()
            .verify_and_enqueue_webhook(
                "hook_1",
                Some(&stale_sig),
                Some(600),
                Some("deliv_stale"),
                body,
                1000,
            )
            .unwrap_err();
        assert_eq!(err.status, 401);

        // Unknown hook fails with 401 (anti-enumeration).
        let err = ledger
            .as_mut()
            .verify_and_enqueue_webhook(
                "no_such_hook",
                Some(&sig),
                Some(1000),
                Some("deliv_2"),
                body,
                1005,
            )
            .unwrap_err();
        assert_eq!(err.status, 401);
    }

    #[test]
    fn ledger_ssrf_and_approval_gated_replies() {
        let mut ledger = ChannelLedger::default();
        let key = test_key();

        let bad_urls = [
            "http://hooks.slack.com/x",
            "https://127.0.0.1/hook",
            "https://169.254.169.254/latest",
            "https://10.0.0.1/",
            "https://[::1]/",
            "https://[::ffff:127.0.0.1]/",
            "https://[64:ff9b:1::1]/",
            "https://localhost/",
        ];
        for bad in bad_urls {
            let err = ledger
                .as_mut()
                .upsert_channel(
                    "ch_bad",
                    ChannelKind::Slack,
                    "Bad".into(),
                    Some(bad.into()),
                    vec!["U1".into()],
                    key.clone(),
                    true,
                    100,
                )
                .unwrap_err();
            assert_eq!(err.status, 400, "expected 400 for {bad}");
        }

        ledger
            .as_mut()
            .upsert_channel(
                "ch_1",
                ChannelKind::Slack,
                "Ops".into(),
                Some("https://hooks.slack.com/services/T/B/X".into()),
                vec!["U1".into()],
                key,
                true,
                100,
            )
            .unwrap();

        let (reply, changed) = ledger
            .as_mut()
            .create_channel_reply("ch_1", "rep_1", "U1", "Ready".into(), Some("dev_1"), 110)
            .unwrap();
        assert!(changed);
        assert_eq!(reply.status, ReplyStatus::PendingApproval);

        // Cannot mark sent before approval.
        let err = ledger
            .as_mut()
            .mark_channel_reply_sent("ch_1", "rep_1", 115)
            .unwrap_err();
        assert_eq!(err.status, 409);

        let (approved, changed) = ledger
            .as_mut()
            .approve_channel_reply("ch_1", "rep_1", 120)
            .unwrap();
        assert!(changed);
        assert_eq!(approved.status, ReplyStatus::Approved);

        let (sent, changed) = ledger
            .as_mut()
            .mark_channel_reply_sent("ch_1", "rep_1", 130)
            .unwrap();
        assert!(changed);
        assert_eq!(sent.status, ReplyStatus::Sent);
        assert!(ledger.as_ref().valid());
    }

    #[test]
    fn delete_purges_orphans_and_rejects_unauth_delivery_id_and_doc_ipv6() {
        let mut ledger = ChannelLedger::default();
        let key = test_key();
        ledger
            .as_mut()
            .upsert_webhook("h_1", "Hook".into(), "r_1".into(), key.clone(), true, 100)
            .unwrap();
        let body = br#"{"x":1}"#;
        let raw_sig = format!("sha256={}", encode_lower_hex(&hmac_sha256(key.as_bytes(), body)));

        // Unauthenticated delivery_id without X-Naru-Timestamp must fail closed with 401.
        let unauth = ledger
            .as_mut()
            .verify_and_enqueue_webhook("h_1", Some(&raw_sig), None, Some("spoof_did"), body, 200)
            .unwrap_err();
        assert_eq!(unauth.status, 401);

        // Valid raw-body mode without timestamp uses fallback delivery_id, then delete_webhook purges events.
        let (ok, _) = ledger
            .as_mut()
            .verify_and_enqueue_webhook("h_1", Some(&raw_sig), None, None, body, 200)
            .unwrap();
        assert!(ok.accepted);
        assert_eq!(ledger.as_ref().list_webhook_events().len(), 1);
        assert!(ledger.as_mut().delete_webhook("h_1").unwrap());
        assert!(ledger.as_ref().list_webhook_events().is_empty());

        // Deleting a channel purges inbound and pending replies (prevents queue exhaustion / resurrection).
        ledger
            .as_mut()
            .upsert_channel("ch_x", ChannelKind::Discord, "Disc".into(), None, vec!["U1".into()], key, true, 100)
            .unwrap();
        ledger
            .as_mut()
            .enqueue_channel_inbound("ch_x", "in_1", "U1", "hi".into(), 110)
            .unwrap();
        ledger
            .as_mut()
            .create_channel_reply("ch_x", "rep_x", "U1", "bye".into(), Some("dev_1"), 120)
            .unwrap();
        assert!(ledger.as_mut().delete_channel("ch_x").unwrap());
        assert!(ledger.channel_inbound.is_empty());
        assert!(ledger.channel_replies.is_empty());
        assert!(ledger.as_ref().valid());

        // RFC 9637 3fff::/20 & IETF special IPv6 ranges are blocked, while Cloudflare public v6 is allowed.
        for bad in ["3fff::1", "3fff:0fff::1", "2001:1::1", "2001:3::1", "2001:4:112::1"] {
            assert!(!is_public_ipv6(bad.parse().unwrap()), "expected block for {bad}");
        }
        assert!(is_public_ipv6("3fff:1000::1".parse().unwrap()));
        assert!(is_public_ipv6("2606:4700:4700::1111".parse().unwrap()));
    }

    #[test]
    fn backward_compatible_channel_spec_deserialization_and_inbound_id_collision_avoidance() {
        let legacy_json = br#"{
            "id": "ch_legacy",
            "kind": "slack",
            "label": "Legacy",
            "outbound_url": "https://hooks.slack.com/services/T/B/X",
            "signing_key": [1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32],
            "sender_allowlist": ["U1"],
            "enabled": true,
            "created_at": 100
        }"#;
        let spec: ChannelSpec = serde_json::from_slice(legacy_json).unwrap();
        assert_eq!(spec.rate_window_start, 0);
        assert_eq!(spec.rate_window_count, 0);
        assert!(spec.recent_deliveries.is_empty());

        // Ensure webhook inbound message ID skips manually inserted `in_1` / `in_2` collisions cleanly.
        let mut ledger = ChannelLedger::default();
        let key = test_key();
        ledger
            .as_mut()
            .upsert_channel("ch_d", ChannelKind::Discord, "Disc".into(), None, vec!["U1".into()], key.clone(), true, 100)
            .unwrap();
        ledger
            .as_mut()
            .enqueue_channel_inbound("ch_d", "in_1", "U1", "manual".into(), 110)
            .unwrap();
        let body = br#"{"sender_id":"U1","text":"webhook"}"#;
        let sig = sign(&key, 200, "did_x", body);
        let hdrs = ChannelWebhookHeaders {
            naru_signature: Some(&sig),
            naru_timestamp: Some(200),
            naru_delivery_id: Some("did_x"),
            slack_signature: None,
            slack_timestamp_raw: None,
            telegram_secret_token: None,
        };
        let (out, changed) = ledger
            .as_mut()
            .verify_and_ingest_channel_webhook("ch_d", &hdrs, body, 200)
            .unwrap();
        assert!(changed);
        assert_eq!(
            out,
            ChannelWebhookOutcome::Accepted {
                message_id: "in_2".into(),
                duplicate: false
            }
        );
        assert!(ledger.as_ref().valid());
    }
}
