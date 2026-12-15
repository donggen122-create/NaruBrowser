//! Strongly-typed HTTP client for the Naru Server Routine Webhooks & Channel Bridge API
//! (`server/src/api/channels.rs`, NaruBrowser v1.2.0 Track 2).
//!
//! Security invariants:
//! - Strict `Actor::Admin` vs `Actor::Device` separation enforced both on token shape and
//!   per-endpoint RBAC matching `server/src/api/channels.rs` before any network I/O.
//! - Endpoint validation via `device_service::endpoint` (HTTPS or loopback HTTP only),
//!   `valid_id` on every path/body identifier, `redirect::Policy::none()`, `no_proxy()`,
//!   `min_tls_version(TLS_1_2)`, explicit connect/total timeouts, and bounded 256 KiB reads.
//! - Zero `.unwrap()` / `.expect()` in production paths; all errors scrubbed through
//!   `scrub_channel_error` to strip Bearer tokens, signing keys, `?query`, `#fragment`,
//!   URL userinfo, and ASCII control / Unicode BiDi characters.

use std::{
    fmt,
    io::Read,
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};

use reqwest::{
    blocking::Client,
    header::{HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE},
    redirect::Policy,
    tls::Version as TlsVersion,
    Method,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;

use crate::channels::{
    delivery::ServerWebhookEvent, is_bidi_or_format_char, sign_webhook_payload,
    validate_public_https_url, LocalChannelKind, ZeroizingBytes, MAX_LABEL_CHARS,
    MAX_REPLY_TEXT_BYTES, MAX_SENDER_ALLOWLIST, MAX_SENDER_ID_CHARS,
};

use super::{endpoint, valid_id, valid_secret};

pub const MAX_CHANNEL_API_RESPONSE_BYTES: usize = 256 * 1024;
pub const MAX_CHANNEL_API_REQUEST_BYTES: usize = 64 * 1024;
pub const MAX_WEBHOOK_BODY_BYTES: usize = 64 * 1024;
const MAX_SCRUBBED_ERROR_CHARS: usize = 320;

/// Strict caller role matching `server/src/api/channels.rs` RBAC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    /// Bare 32-byte base64url admin secret (no `<device_id>.` prefix).
    Admin,
    /// `<device_id>.<32-byte-base64url-secret>` device credential.
    Device,
}

impl Actor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Device => "device",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequiredActor {
    Admin,
    Device,
    Either,
}

/// Strongly-typed error surface for `ChannelsServerClient`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelsClientError {
    InvalidInput(String),
    ForbiddenRole { required: Actor, actual: Actor },
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
    PayloadTooLarge(String),
    ResponseTooLarge,
    HttpStatus { status: u16, message: String },
    Transport(String),
    InvalidResponse(String),
}

impl ChannelsClientError {
    pub fn into_redacted_string(self) -> String {
        scrub_channel_error(&self.to_string())
    }
}

impl fmt::Display for ChannelsClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "잘못된 채널 요청입니다: {}", scrub_channel_error(msg)),
            Self::ForbiddenRole { required, actual } => write!(
                f,
                "권한이 부족합니다({} 전용 작업을 {} 자격으로 호출할 수 없습니다).",
                required.as_str(),
                actual.as_str()
            ),
            Self::Unauthorized(msg) => write!(f, "서버 인증에 실패했습니다(401): {}", scrub_channel_error(msg)),
            Self::Forbidden(msg) => write!(f, "서버 접근 권한이 거부되었습니다(403): {}", scrub_channel_error(msg)),
            Self::NotFound(msg) => write!(f, "요청한 채널 리소스를 찾을 수 없습니다(404): {}", scrub_channel_error(msg)),
            Self::Conflict(msg) => write!(f, "채널 리소스 충돌이 발생했습니다(409): {}", scrub_channel_error(msg)),
            Self::PayloadTooLarge(msg) => write!(f, "요청 본문이 서버 허용 크기를 초과했습니다(413): {}", scrub_channel_error(msg)),
            Self::ResponseTooLarge => write!(
                f,
                "서버 응답이 허용 상한({MAX_CHANNEL_API_RESPONSE_BYTES}바이트)을 초과했습니다."
            ),
            Self::HttpStatus { status, message } => write!(
                f,
                "서버 요청이 실패했습니다(HTTP {status}): {}",
                scrub_channel_error(message)
            ),
            Self::Transport(msg) => write!(f, "채널 서버 통신에 실패했습니다: {}", scrub_channel_error(msg)),
            Self::InvalidResponse(msg) => write!(f, "채널 서버 응답 형식이 올바르지 않습니다: {}", scrub_channel_error(msg)),
        }
    }
}

impl std::error::Error for ChannelsClientError {}

impl From<ChannelsClientError> for String {
    fn from(err: ChannelsClientError) -> Self {
        err.into_redacted_string()
    }
}

/// Validates a 64-character hex signing key (32 bytes).
pub(crate) fn valid_signing_key_hex(hex: &str) -> bool {
    hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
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

fn valid_text(text: &str) -> bool {
    let trimmed = text.trim();
    !trimmed.is_empty()
        && text.len() <= MAX_REPLY_TEXT_BYTES
        && !text
            .chars()
            .any(|ch| (ch.is_control() && !matches!(ch, '\n' | '\t')) || is_bidi_or_format_char(ch))
}

/// Scrubs error strings so Bearer tokens, signing keys, URL userinfo, `?query`, `#fragment`,
/// and ASCII control / Unicode BiDi characters can never leak into logs, `channels.json`, or UI.
pub fn scrub_channel_error(raw: &str) -> String {
    // 1. Strip control and BiDi/format characters first (normalizing newlines/tabs to space).
    let mut cleaned = String::with_capacity(raw.len().min(MAX_SCRUBBED_ERROR_CHARS * 2));
    for ch in raw.chars() {
        if is_bidi_or_format_char(ch) {
            continue;
        }
        if ch.is_control() {
            if matches!(ch, '\n' | '\r' | '\t') {
                cleaned.push(' ');
            }
            continue;
        }
        cleaned.push(ch);
    }

    // 2. Token-by-token redaction over whitespace-separated segments while preserving punctuation.
    let mut out_tokens: Vec<String> = Vec::new();
    let mut redact_next = false;
    let mut expect_auth_scheme = false;
    let mut open_quote: Option<ValueQuote> = None;

    for token in cleaned.split_whitespace() {
        if let Some(active_quote) = open_quote {
            let close_seq = active_quote.as_str();
            let close_pos = match active_quote {
                ValueQuote::EscapedDouble | ValueQuote::EscapedSingle => token.find(close_seq),
                ValueQuote::Double | ValueQuote::Single => {
                    let close_b = close_seq.as_bytes()[0];
                    let bytes = token.as_bytes();
                    let mut i = 0usize;
                    let mut found = None;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' && i + 1 < bytes.len() {
                            i += 2;
                            continue;
                        }
                        if bytes[i] == close_b {
                            found = Some(i);
                            break;
                        }
                        i += 1;
                    }
                    found
                }
                ValueQuote::None => None,
            };
            let pending_redact = std::mem::take(&mut redact_next);
            let Some(pos) = close_pos else {
                // Continuation word inside an unclosed quoted secret.
                if pending_redact {
                    out_tokens.push("[REDACTED]".to_string());
                }
                continue;
            };
            open_quote = None;
            let tail = &token[pos + close_seq.len()..];
            let safe_tail = if tail.is_empty() {
                String::new()
            } else if let Some((scrubbed_kv, next_r, next_s, next_oq)) = scrub_secret_kv(tail) {
                redact_next = next_r;
                expect_auth_scheme = next_s;
                open_quote = next_oq;
                if scrubbed_kv.contains('?') || scrubbed_kv.contains('#') {
                    strip_query_and_fragment_token(&scrubbed_kv)
                } else {
                    scrubbed_kv
                }
            } else if tail.contains('?') || tail.contains('#') {
                strip_query_and_fragment_token(tail)
            } else {
                tail.to_string()
            };
            if pending_redact {
                out_tokens.push(format!("[REDACTED]{close_seq}{safe_tail}"));
            } else if let Some(last) = out_tokens.last_mut() {
                last.push_str(close_seq);
                last.push_str(&safe_tail);
            } else {
                out_tokens.push(format!("{close_seq}{safe_tail}"));
            }
            continue;
        }

        if redact_next {
            if expect_auth_scheme {
                let scheme_core = token
                    .trim_matches(|c: char| {
                        matches!(
                            c,
                            '"' | '\'' | '\\' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | ':'
                        )
                    })
                    .to_ascii_lowercase();
                if matches!(scheme_core.as_str(), "bearer" | "basic" | "token") {
                    out_tokens.push(token.to_string());
                    expect_auth_scheme = false;
                    redact_next = true;
                    continue;
                }
            }
            let (redacted_tok, next_r, next_s, next_oq) = redact_following_value(token);
            out_tokens.push(redacted_tok);
            redact_next = next_r;
            expect_auth_scheme = next_s;
            open_quote = next_oq;
            continue;
        }

        let lower = token.to_ascii_lowercase();
        if lower == "bearer" || lower == "authorization:" || lower == "authorization" {
            if lower.starts_with("authorization") {
                out_tokens.push("Authorization:".to_string());
                expect_auth_scheme = true;
            } else {
                out_tokens.push("Bearer".to_string());
                expect_auth_scheme = false;
            }
            redact_next = true;
            continue;
        }

        let scrubbed_embedded = scrub_embedded_url(token);
        let token_after_url = scrubbed_embedded.as_deref().unwrap_or(token);
        let scrubbed_pct_owned = scrub_percent_encoded_auth_token(token_after_url);
        let working_token = scrubbed_pct_owned.as_deref().unwrap_or(token_after_url);

        if let Some((scrubbed_kv, next_redact, next_scheme, next_oq)) =
            scrub_secret_kv(working_token)
        {
            let final_tok = if scrubbed_kv.contains('?') || scrubbed_kv.contains('#') {
                strip_query_and_fragment_token(&scrubbed_kv)
            } else {
                scrubbed_kv
            };
            out_tokens.push(final_tok);
            redact_next = next_redact;
            expect_auth_scheme = next_scheme;
            open_quote = next_oq;
            continue;
        }

        if looks_like_secret_token(working_token) {
            out_tokens.push("[REDACTED]".to_string());
            continue;
        }

        // Strip trailing ?query or #fragment even on relative path tokens.
        let stripped_qf = strip_query_and_fragment_token(working_token);
        out_tokens.push(stripped_qf);
    }

    let joined = out_tokens.join(" ");
    let mut truncated = String::with_capacity(joined.len().min(MAX_SCRUBBED_ERROR_CHARS));
    for (idx, ch) in joined.chars().enumerate() {
        if idx >= MAX_SCRUBBED_ERROR_CHARS {
            truncated.push_str("...");
            break;
        }
        truncated.push(ch);
    }
    if truncated.is_empty() {
        "알 수 없는 채널 오류가 발생했습니다.".to_string()
    } else {
        truncated
    }
}

fn scrub_embedded_url(token: &str) -> Option<String> {
    let lower = token.to_ascii_lowercase();
    let scheme_pos = lower
        .find("https://")
        .or_else(|| lower.find("http://"))?;
    let prefix = &token[..scheme_pos];
    let rest = &token[scheme_pos..];
    // Trim common trailing wrapper punctuation like quotes, parens, commas, brackets.
    let trimmed = rest.trim_end_matches([')', ']', '}', ',', ';', '"', '\'']);
    let suffix = &rest[trimmed.len()..];

    let sanitized = match Url::parse(trimmed) {
        Ok(mut parsed) => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string()
        }
        Err(_) => {
            // Fallback manual stripping of userinfo, ?query, and #fragment.
            let no_qf = trimmed
                .split(&['?', '#'][..])
                .next()
                .unwrap_or("[REDACTED_URL]");
            if let Some((scheme, after)) = no_qf.split_once("://") {
                let (authority, path_rest) = match after.find('/') {
                    Some(idx) => (&after[..idx], &after[idx..]),
                    None => (after, ""),
                };
                let safe_authority = match authority.rsplit_once('@') {
                    Some((_, host)) => host,
                    None => authority,
                };
                format!("{scheme}://{safe_authority}{path_rest}")
            } else {
                "[REDACTED_URL]".to_string()
            }
        }
    };
    Some(format!("{prefix}{sanitized}{suffix}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ValueQuote {
    None,
    Double,
    Single,
    EscapedDouble,
    EscapedSingle,
}

impl ValueQuote {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Double => "\"",
            Self::Single => "'",
            Self::EscapedDouble => "\\\"",
            Self::EscapedSingle => "\\'",
        }
    }

    fn len(self) -> usize {
        self.as_str().len()
    }
}

fn detect_opening_quote(s: &str) -> ValueQuote {
    if s.starts_with("\\\"") {
        ValueQuote::EscapedDouble
    } else if s.starts_with("\\'") {
        ValueQuote::EscapedSingle
    } else if s.starts_with('"') {
        ValueQuote::Double
    } else if s.starts_with('\'') {
        ValueQuote::Single
    } else {
        ValueQuote::None
    }
}

/// Scans the value span after an optional opening quote and returns
/// `(value_end_in_rest, next_cursor_after_close_quote, found_closing_quote)`.
fn scan_value_span(rest: &str, quote: ValueQuote) -> (usize, usize, bool) {
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    match quote {
        ValueQuote::EscapedDouble => {
            while i + 1 < bytes.len() {
                if bytes[i] == b'\\' && bytes[i + 1] == b'"' {
                    return (i, i + 2, true);
                }
                i += 1;
            }
            (bytes.len(), bytes.len(), false)
        }
        ValueQuote::EscapedSingle => {
            while i + 1 < bytes.len() {
                if bytes[i] == b'\\' && bytes[i + 1] == b'\'' {
                    return (i, i + 2, true);
                }
                i += 1;
            }
            (bytes.len(), bytes.len(), false)
        }
        ValueQuote::Double => {
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    return (i, i + 1, true);
                }
                i += 1;
            }
            (bytes.len(), bytes.len(), false)
        }
        ValueQuote::Single => {
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'\'' {
                    return (i, i + 1, true);
                }
                i += 1;
            }
            (bytes.len(), bytes.len(), false)
        }
        ValueQuote::None => {
            while i < bytes.len() {
                if bytes[i] == b'\\'
                    && i + 1 < bytes.len()
                    && matches!(bytes[i + 1], b'"' | b'\'')
                {
                    return (i, i, false);
                }
                if matches!(
                    bytes[i],
                    b',' | b'}' | b']' | b')' | b'&' | b';' | b'"' | b'\'' | b'?' | b'#'
                ) {
                    return (i, i, false);
                }
                i += 1;
            }
            (bytes.len(), bytes.len(), false)
        }
    }
}

fn redact_following_value(token: &str) -> (String, bool, bool, Option<ValueQuote>) {
    let open = detect_opening_quote(token);
    let after_open = &token[open.len()..];
    let (val_end, after_close, closed) = scan_value_span(after_open, open);
    let tail_start = open.len() + if closed { after_close } else { val_end };
    let close_str = if closed { open.as_str() } else { "" };
    let prefix = format!("{}[REDACTED]{close_str}", open.as_str());
    let unclosed_q = if open != ValueQuote::None && !closed {
        Some(open)
    } else {
        None
    };
    let tail = &token[tail_start..];
    if tail.is_empty() {
        return (prefix, false, false, unclosed_q);
    }
    if let Some((scrubbed_tail, next_r, next_s, next_oq)) = scrub_secret_kv(tail) {
        let safe_tail = if scrubbed_tail.contains('?') || scrubbed_tail.contains('#') {
            strip_query_and_fragment_token(&scrubbed_tail)
        } else {
            scrubbed_tail
        };
        return (format!("{prefix}{safe_tail}"), next_r, next_s, next_oq.or(unclosed_q));
    }
    let safe_tail = if tail.contains('?') || tail.contains('#') {
        strip_query_and_fragment_token(tail)
    } else {
        tail.to_string()
    };
    (format!("{prefix}{safe_tail}"), false, false, unclosed_q)
}

fn scrub_percent_encoded_auth_token(token: &str) -> Option<String> {
    let mut current = token.to_owned();
    let mut matched = false;
    for scheme in ["bearer%20", "basic%20", "token%20"] {
        let mut search_from = 0usize;
        while search_from < current.len() {
            let lower = current.to_ascii_lowercase();
            let Some(rel_pos) = lower[search_from..].find(scheme) else {
                break;
            };
            let pos = search_from + rel_pos;
            let prefix_end = pos + scheme.len();
            let rest = &current[prefix_end..];
            let (val_end, _, _) = scan_value_span(rest, ValueQuote::None);
            let tail = &rest[val_end..];
            let mut next = String::with_capacity(prefix_end + 10 + tail.len());
            next.push_str(&current[..prefix_end]);
            next.push_str("[REDACTED]");
            next.push_str(tail);
            current = next;
            search_from = prefix_end + "[REDACTED]".len();
            matched = true;
        }
    }
    if !matched {
        return None;
    }
    if let Some((kv_scrubbed, _, _, _)) = scrub_secret_kv(&current) {
        Some(kv_scrubbed)
    } else {
        Some(current)
    }
}

const SECRET_KEYS: &[&str] = &[
    "signing_key_hex",
    "signing_key",
    "authorization",
    "access_token",
    "refresh_token",
    "device_secret",
    "admin_secret",
    "x-api-key",
    "x_api_key",
    "set-cookie",
    "set_cookie",
    "api_key",
    "apikey",
    "cookie",
    "password",
    "passwd",
    "bearer",
    "secret",
    "token",
    "sha256",
];

/// Checks whether a secret key + separator (`=` or `:`) starts at ASCII byte offset `pos`.
/// Returns `Some((value_start_idx, is_auth_key))`.
fn match_secret_key_at(lower_bytes: &[u8], pos: usize) -> Option<(usize, bool)> {
    let slice = &lower_bytes[pos..];
    for &key in SECRET_KEYS {
        let kb = key.as_bytes();
        let is_auth_key = key == "authorization";

        // 1. Backslash-escaped JSON quotes: \"key\": or \'key\': (or =)
        if slice.len() > kb.len() + 4 && slice[0] == b'\\' && matches!(slice[1], b'"' | b'\'') {
            let q = slice[1];
            if slice[2..2 + kb.len()] == *kb
                && slice[2 + kb.len()] == b'\\'
                && slice[3 + kb.len()] == q
                && matches!(slice[4 + kb.len()], b'=' | b':')
            {
                return Some((pos + kb.len() + 5, is_auth_key));
            }
        }

        // 2. Quoted JSON / JS key: "key": or 'key': (or =)
        if slice.len() > kb.len() + 2 && matches!(slice[0], b'"' | b'\'') {
            let q = slice[0];
            if slice[1..1 + kb.len()] == *kb
                && slice[1 + kb.len()] == q
                && matches!(slice[2 + kb.len()], b'=' | b':')
            {
                return Some((pos + kb.len() + 3, is_auth_key));
            }
        }

        // 3. Unquoted key: key= or key: (must start at token start or after non-alphanumeric byte)
        if (pos == 0 || !lower_bytes[pos - 1].is_ascii_alphanumeric())
            && slice.len() > kb.len()
            && slice[..kb.len()] == *kb
            && matches!(slice[kb.len()], b'=' | b':')
        {
            return Some((pos + kb.len() + 1, is_auth_key));
        }
    }
    None
}

fn scrub_secret_kv(token: &str) -> Option<(String, bool, bool, Option<ValueQuote>)> {
    let lower_ascii: Vec<u8> = token
        .as_bytes()
        .iter()
        .map(u8::to_ascii_lowercase)
        .collect();
    let len = token.len();
    let mut out = String::with_capacity(len);
    let mut cursor = 0usize;
    let mut i = 0usize;
    let mut matched_any = false;
    let mut next_redact = false;
    let mut next_scheme = false;
    let mut unclosed_quote: Option<ValueQuote> = None;

    while i < len {
        if !token.is_char_boundary(i) {
            i += 1;
            continue;
        }
        if let Some((val_start, is_auth_key)) = match_secret_key_at(&lower_ascii, i) {
            matched_any = true;
            out.push_str(&token[cursor..val_start]);

            if val_start >= len {
                cursor = len;
                next_redact = true;
                next_scheme = is_auth_key;
                unclosed_quote = None;
                break;
            }

            let after_sep = &token[val_start..];
            let open = detect_opening_quote(after_sep);
            let after_open = &after_sep[open.len()..];

            if after_open.is_empty() {
                out.push_str(open.as_str());
                cursor = len;
                next_redact = true;
                next_scheme = is_auth_key;
                unclosed_quote = None;
                break;
            }

            let (val_end, after_close, closed) = scan_value_span(after_open, open);
            let val_str = &after_open[..val_end];
            let val_lower = val_str.to_ascii_lowercase();

            // Auth scheme without credential in the same whitespace token (e.g.
            // `{"authorization":"Bearer`, `{'authorization':'Bearer`, `{\"authorization\":\"Bearer`,
            // `Authorization:Basic`, `Authorization:Bearer`): keep scheme and redact next token.
            if is_auth_key
                && !closed
                && val_start + open.len() + val_end == len
                && matches!(val_lower.as_str(), "bearer" | "basic" | "token")
            {
                out.push_str(open.as_str());
                out.push_str(val_str);
                cursor = len;
                next_redact = true;
                next_scheme = false;
                unclosed_quote = if open != ValueQuote::None {
                    Some(open)
                } else {
                    None
                };
                break;
            }

            out.push_str(open.as_str());
            out.push_str("[REDACTED]");
            if closed {
                out.push_str(open.as_str());
                cursor = val_start + open.len() + after_close;
                unclosed_quote = None;
            } else {
                cursor = val_start + open.len() + val_end;
                unclosed_quote = if open != ValueQuote::None && cursor == len {
                    Some(open)
                } else {
                    None
                };
            }
            i = cursor;
            continue;
        }
        i += 1;
    }

    if matched_any {
        if cursor < len {
            out.push_str(&token[cursor..]);
        }
        return Some((out, next_redact, next_scheme, unclosed_quote));
    }

    // Redact the value side of any `k=v` or `k:v` segment when `v` itself looks like a secret token.
    for sep in ['=', ':'] {
        if let Some((lhs, rhs)) = token.split_once(sep) {
            if !lhs.is_empty() && looks_like_secret_token(rhs) {
                return Some((format!("{lhs}{sep}[REDACTED]"), false, false, None));
            }
        }
    }
    None
}

fn looks_like_secret_token(token: &str) -> bool {
    let core = token.trim_matches(|c: char| {
        matches!(c, '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '.')
    });
    if core.is_empty() {
        return false;
    }
    // 64-hex signing key / HMAC digest
    if core.len() >= 64 && core.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    // Bare 43-char base64url admin secret
    if valid_secret(core) {
        return true;
    }
    // Device bearer token `<id>.<43-char-secret>`
    if let Some((dev_id, secret)) = core.split_once('.') {
        if valid_id(dev_id) && valid_secret(secret) {
            return true;
        }
    }
    false
}

fn strip_query_and_fragment_token(token: &str) -> String {
    if let Some(idx) = token.find(&['?', '#'][..]) {
        if idx == 0 {
            return "[REDACTED]".to_string();
        }
        return format!("{}[REDACTED]", &token[..idx]);
    }
    token.to_string()
}

/// Public/admin view of a server webhook (never contains `signing_key`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookView {
    pub id: String,
    pub label: String,
    pub routine_id: String,
    pub enabled: bool,
    pub created_at: u64,
    pub seen_deliveries: usize,
}

/// Public/admin view of a server channel (never contains `signing_key`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelView {
    pub id: String,
    pub kind: LocalChannelKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbound_url: Option<String>,
    #[serde(default)]
    pub sender_allowlist: Vec<String>,
    pub enabled: bool,
    pub created_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelInboundMessageDto {
    pub id: String,
    pub sequence: u64,
    pub channel_id: String,
    pub sender_id: String,
    pub received_at: u64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acked_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyStatusDto {
    PendingApproval,
    Approved,
    Sent,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelReplyDto {
    pub id: String,
    pub sequence: u64,
    pub channel_id: String,
    pub recipient_id: String,
    pub text: String,
    pub status: ReplyStatusDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_device: Option<String>,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteResult {
    pub id: String,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookTriggerOutcomeDto {
    pub accepted: bool,
    pub event_id: String,
    pub duplicate: bool,
}

/// Request payload for `PUT /v1/accounts/{account}/webhooks/{hook_id}`.
/// Redacts `signing_key_hex` in `Debug`.
#[derive(Clone, Serialize)]
pub struct UpsertWebhookInput {
    pub label: String,
    pub routine_id: String,
    pub signing_key_hex: String,
    pub enabled: bool,
}

impl fmt::Debug for UpsertWebhookInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpsertWebhookInput")
            .field("label", &self.label)
            .field("routine_id", &self.routine_id)
            .field("signing_key_hex", &"[REDACTED]")
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// Request payload for `PUT /v1/accounts/{account}/channels/{channel_id}`.
/// Redacts `signing_key_hex` in `Debug`.
#[derive(Clone, Serialize)]
pub struct UpsertChannelInput {
    pub kind: LocalChannelKind,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outbound_url: Option<String>,
    pub signing_key_hex: String,
    pub sender_allowlist: Vec<String>,
    pub enabled: bool,
}

impl fmt::Debug for UpsertChannelInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpsertChannelInput")
            .field("kind", &self.kind)
            .field("label", &self.label)
            .field("outbound_url", &self.outbound_url)
            .field("signing_key_hex", &"[REDACTED]")
            .field("sender_allowlist", &self.sender_allowlist)
            .field("enabled", &self.enabled)
            .finish()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebhooksListEnvelope {
    webhooks: Vec<WebhookView>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebhookEventsEnvelope {
    events: Vec<ServerWebhookEvent>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelsListEnvelope {
    channels: Vec<ChannelView>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelInboundEnvelope {
    messages: Vec<ChannelInboundMessageDto>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelRepliesEnvelope {
    replies: Vec<ChannelReplyDto>,
}

/// Strongly-typed HTTP client for `server/src/api/channels.rs`.
pub struct ChannelsServerClient {
    base_url: Url,
    account_id: String,
    actor: Actor,
    token: ZeroizingBytes,
    connect_timeout: Duration,
    timeout: Duration,
}

impl fmt::Debug for ChannelsServerClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelsServerClient")
            .field("base_url", &self.base_url.as_str())
            .field("account_id", &self.account_id)
            .field("actor", &self.actor)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

fn validate_actor_token(actor: Actor, token: &str) -> Result<(), ChannelsClientError> {
    let ok = match (actor, token.split_once('.')) {
        (Actor::Admin, None) => valid_secret(token),
        (Actor::Device, Some((dev_id, secret))) => valid_id(dev_id) && valid_secret(secret),
        _ => false,
    };
    if !ok {
        return Err(ChannelsClientError::InvalidInput(format!(
            "{} 역할과 일치하는 서버 토큰이 아닙니다.",
            actor.as_str()
        )));
    }
    Ok(())
}

fn build_hardened_client(
    url: &Url,
    connect_timeout: Duration,
    timeout: Duration,
) -> Result<Client, ChannelsClientError> {
    let mut builder = Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .min_tls_version(TlsVersion::TLS_1_2)
        .connect_timeout(connect_timeout)
        .timeout(timeout);
    if url.host_str() == Some("localhost") {
        let port = url
            .port_or_known_default()
            .ok_or_else(|| ChannelsClientError::InvalidInput("유효하지 않은 포트입니다.".into()))?;
        builder = builder.resolve("localhost", SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
    }
    builder
        .build()
        .map_err(|err| ChannelsClientError::Transport(scrub_channel_error(&err.to_string())))
}

fn read_bounded_response(
    response: reqwest::blocking::Response,
    max_bytes: usize,
) -> Result<(u16, Vec<u8>), ChannelsClientError> {
    let status = response.status().as_u16();
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(ChannelsClientError::ResponseTooLarge);
    }
    let mut bytes = Vec::new();
    response
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|err| ChannelsClientError::Transport(scrub_channel_error(&err.to_string())))?;
    if bytes.len() > max_bytes {
        return Err(ChannelsClientError::ResponseTooLarge);
    }
    Ok((status, bytes))
}

fn extract_server_error_code(bytes: &[u8]) -> String {
    if let Ok(val) = serde_json::from_slice::<Value>(bytes) {
        if let Some(code) = val.get("error").and_then(Value::as_str) {
            return scrub_channel_error(code);
        }
        if let Some(msg) = val.get("message").and_then(Value::as_str) {
            return scrub_channel_error(msg);
        }
    }
    let preview = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]);
    scrub_channel_error(&preview)
}

fn map_error_status(status: u16, bytes: &[u8]) -> ChannelsClientError {
    let detail = extract_server_error_code(bytes);
    match status {
        401 => ChannelsClientError::Unauthorized(detail),
        403 => ChannelsClientError::Forbidden(detail),
        404 => ChannelsClientError::NotFound(detail),
        409 => ChannelsClientError::Conflict(detail),
        413 => ChannelsClientError::PayloadTooLarge(detail),
        _ => ChannelsClientError::HttpStatus {
            status,
            message: detail,
        },
    }
}

impl ChannelsServerClient {
    /// Creates a new strongly-typed client bound to one server endpoint, account, and actor role.
    pub fn new(
        raw_endpoint: &str,
        account_id: &str,
        actor: Actor,
        token: &str,
    ) -> Result<Self, ChannelsClientError> {
        let base_url = endpoint(raw_endpoint)
            .map_err(|err| ChannelsClientError::InvalidInput(scrub_channel_error(&err)))?;
        if !valid_id(account_id) {
            return Err(ChannelsClientError::InvalidInput(
                "유효하지 않은 account_id 형식입니다.".into(),
            ));
        }
        validate_actor_token(actor, token)?;
        Ok(Self {
            base_url,
            account_id: account_id.to_owned(),
            actor,
            token: ZeroizingBytes::new(token.as_bytes().to_vec()),
            connect_timeout: Duration::from_secs(5),
            timeout: Duration::from_secs(10),
        })
    }

    pub fn actor(&self) -> Actor {
        self.actor
    }

    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    fn require_role(&self, required: RequiredActor) -> Result<(), ChannelsClientError> {
        match (required, self.actor) {
            (RequiredActor::Either, _) => Ok(()),
            (RequiredActor::Admin, Actor::Admin) => Ok(()),
            (RequiredActor::Device, Actor::Device) => Ok(()),
            (RequiredActor::Admin, actual) => Err(ChannelsClientError::ForbiddenRole {
                required: Actor::Admin,
                actual,
            }),
            (RequiredActor::Device, actual) => Err(ChannelsClientError::ForbiddenRole {
                required: Actor::Device,
                actual,
            }),
        }
    }

    fn auth_header(&self) -> Result<HeaderValue, ChannelsClientError> {
        let token_str = std::str::from_utf8(self.token.as_bytes())
            .map_err(|_| ChannelsClientError::InvalidInput("토큰 인코딩이 올바르지 않습니다.".into()))?;
        let mut header = HeaderValue::from_str(&format!("Bearer {token_str}"))
            .map_err(|_| ChannelsClientError::InvalidInput("토큰 헤더 생성에 실패했습니다.".into()))?;
        header.set_sensitive(true);
        Ok(header)
    }

    fn send_json<T: DeserializeOwned>(
        &self,
        required: RequiredActor,
        method: Method,
        subpath: &str,
        body: Option<Vec<u8>>,
        expected_statuses: &[u16],
    ) -> Result<T, ChannelsClientError> {
        self.require_role(required)?;
        if let Some(ref bytes) = body {
            if bytes.len() > MAX_CHANNEL_API_REQUEST_BYTES {
                return Err(ChannelsClientError::PayloadTooLarge(
                    "요청 본문이 클라이언트 허용 상한(64 KiB)을 초과했습니다.".into(),
                ));
            }
        }

        let mut url = self.base_url.clone();
        url.set_path(&format!("/v1/accounts/{}/{}", self.account_id, subpath));

        let client = build_hardened_client(&url, self.connect_timeout, self.timeout)?;
        let auth = self.auth_header()?;
        let mut req = client.request(method, url).header(AUTHORIZATION, auth);
        if let Some(bytes) = body {
            req = req.header(CONTENT_TYPE, "application/json").body(bytes);
        }

        let response = req
            .send()
            .map_err(|err| ChannelsClientError::Transport(scrub_channel_error(&err.to_string())))?;
        let (status, bytes) = read_bounded_response(response, MAX_CHANNEL_API_RESPONSE_BYTES)?;
        if !expected_statuses.contains(&status) {
            return Err(map_error_status(status, &bytes));
        }

        serde_json::from_slice(&bytes).map_err(|err| {
            ChannelsClientError::InvalidResponse(scrub_channel_error(&err.to_string()))
        })
    }

    /// `GET /v1/accounts/{id}/webhooks` (Admin or Device).
    pub fn list_webhooks(&self) -> Result<Vec<WebhookView>, ChannelsClientError> {
        let env: WebhooksListEnvelope =
            self.send_json(RequiredActor::Either, Method::GET, "webhooks", None, &[200])?;
        Ok(env.webhooks)
    }

    /// `PUT /v1/accounts/{id}/webhooks/{hook_id}` (Admin only).
    pub fn upsert_webhook(
        &self,
        hook_id: &str,
        input: &UpsertWebhookInput,
    ) -> Result<WebhookView, ChannelsClientError> {
        self.require_role(RequiredActor::Admin)?;
        if !valid_id(hook_id) {
            return Err(ChannelsClientError::InvalidInput("유효하지 않은 hook_id입니다.".into()));
        }
        if !valid_label(&input.label) {
            return Err(ChannelsClientError::InvalidInput("유효하지 않은 웹훅 이름입니다.".into()));
        }
        if !valid_id(&input.routine_id) {
            return Err(ChannelsClientError::InvalidInput("유효하지 않은 routine_id입니다.".into()));
        }
        if !valid_signing_key_hex(&input.signing_key_hex) {
            return Err(ChannelsClientError::InvalidInput(
                "유효하지 않은 64자리 16진수 서명 키입니다.".into(),
            ));
        }
        let body = serde_json::to_vec(input)
            .map_err(|err| ChannelsClientError::InvalidInput(scrub_channel_error(&err.to_string())))?;
        self.send_json(
            RequiredActor::Admin,
            Method::PUT,
            &format!("webhooks/{hook_id}"),
            Some(body),
            &[200, 201],
        )
    }

    /// `DELETE /v1/accounts/{id}/webhooks/{hook_id}` (Admin only).
    pub fn delete_webhook(&self, hook_id: &str) -> Result<DeleteResult, ChannelsClientError> {
        self.require_role(RequiredActor::Admin)?;
        if !valid_id(hook_id) {
            return Err(ChannelsClientError::InvalidInput("유효하지 않은 hook_id입니다.".into()));
        }
        self.send_json(
            RequiredActor::Admin,
            Method::DELETE,
            &format!("webhooks/{hook_id}"),
            None,
            &[200],
        )
    }

    /// `GET /v1/accounts/{id}/webhooks/events` (Device only).
    pub fn list_webhook_events(&self) -> Result<Vec<ServerWebhookEvent>, ChannelsClientError> {
        let env: WebhookEventsEnvelope = self.send_json(
            RequiredActor::Device,
            Method::GET,
            "webhooks/events",
            None,
            &[200],
        )?;
        Ok(env.events)
    }

    /// `POST /v1/accounts/{id}/webhooks/events/{event_id}/ack` (Device only).
    pub fn ack_webhook_event(
        &self,
        event_id: &str,
    ) -> Result<ServerWebhookEvent, ChannelsClientError> {
        self.require_role(RequiredActor::Device)?;
        if !valid_id(event_id) {
            return Err(ChannelsClientError::InvalidInput("유효하지 않은 event_id입니다.".into()));
        }
        self.send_json(
            RequiredActor::Device,
            Method::POST,
            &format!("webhooks/events/{event_id}/ack"),
            None,
            &[200],
        )
    }

    /// `GET /v1/accounts/{id}/channels` (Admin or Device).
    pub fn list_channels(&self) -> Result<Vec<ChannelView>, ChannelsClientError> {
        let env: ChannelsListEnvelope =
            self.send_json(RequiredActor::Either, Method::GET, "channels", None, &[200])?;
        Ok(env.channels)
    }

    /// `PUT /v1/accounts/{id}/channels/{channel_id}` (Admin only).
    pub fn upsert_channel(
        &self,
        channel_id: &str,
        input: &UpsertChannelInput,
    ) -> Result<ChannelView, ChannelsClientError> {
        self.require_role(RequiredActor::Admin)?;
        if !valid_id(channel_id) {
            return Err(ChannelsClientError::InvalidInput("유효하지 않은 channel_id입니다.".into()));
        }
        if !valid_label(&input.label) {
            return Err(ChannelsClientError::InvalidInput("유효하지 않은 채널 이름입니다.".into()));
        }
        if let Some(ref url) = input.outbound_url {
            validate_public_https_url(url)
                .map_err(|err| ChannelsClientError::InvalidInput(scrub_channel_error(&err)))?;
        }
        if !valid_signing_key_hex(&input.signing_key_hex) {
            return Err(ChannelsClientError::InvalidInput(
                "유효하지 않은 64자리 16진수 서명 키입니다.".into(),
            ));
        }
        if input.sender_allowlist.len() > MAX_SENDER_ALLOWLIST
            || input.sender_allowlist.iter().any(|s| !valid_sender_id(s))
        {
            return Err(ChannelsClientError::InvalidInput(
                "유효하지 않은 허용 발신자 목록입니다.".into(),
            ));
        }
        let body = serde_json::to_vec(input)
            .map_err(|err| ChannelsClientError::InvalidInput(scrub_channel_error(&err.to_string())))?;
        self.send_json(
            RequiredActor::Admin,
            Method::PUT,
            &format!("channels/{channel_id}"),
            Some(body),
            &[200, 201],
        )
    }

    /// `DELETE /v1/accounts/{id}/channels/{channel_id}` (Admin only).
    pub fn delete_channel(&self, channel_id: &str) -> Result<DeleteResult, ChannelsClientError> {
        self.require_role(RequiredActor::Admin)?;
        if !valid_id(channel_id) {
            return Err(ChannelsClientError::InvalidInput("유효하지 않은 channel_id입니다.".into()));
        }
        self.send_json(
            RequiredActor::Admin,
            Method::DELETE,
            &format!("channels/{channel_id}"),
            None,
            &[200],
        )
    }

    /// `GET /v1/accounts/{id}/channels/{channel_id}/inbound` (Device only).
    pub fn list_channel_inbound(
        &self,
        channel_id: &str,
    ) -> Result<Vec<ChannelInboundMessageDto>, ChannelsClientError> {
        self.require_role(RequiredActor::Device)?;
        if !valid_id(channel_id) {
            return Err(ChannelsClientError::InvalidInput("유효하지 않은 channel_id입니다.".into()));
        }
        let env: ChannelInboundEnvelope = self.send_json(
            RequiredActor::Device,
            Method::GET,
            &format!("channels/{channel_id}/inbound"),
            None,
            &[200],
        )?;
        Ok(env.messages)
    }

    /// `POST /v1/accounts/{id}/channels/{channel_id}/inbound` (Device only).
    pub fn enqueue_channel_inbound(
        &self,
        channel_id: &str,
        msg_id: &str,
        sender_id: &str,
        text: &str,
    ) -> Result<ChannelInboundMessageDto, ChannelsClientError> {
        self.require_role(RequiredActor::Device)?;
        if !valid_id(channel_id) || !valid_id(msg_id) {
            return Err(ChannelsClientError::InvalidInput(
                "유효하지 않은 channel_id 또는 msg_id입니다.".into(),
            ));
        }
        if !valid_sender_id(sender_id) || !valid_text(text) {
            return Err(ChannelsClientError::InvalidInput(
                "유효하지 않은 발신자 ID 또는 메시지 본문입니다.".into(),
            ));
        }
        let body = serde_json::to_vec(&json!({
            "id": msg_id,
            "sender_id": sender_id,
            "text": text,
        }))
        .map_err(|err| ChannelsClientError::InvalidInput(scrub_channel_error(&err.to_string())))?;
        self.send_json(
            RequiredActor::Device,
            Method::POST,
            &format!("channels/{channel_id}/inbound"),
            Some(body),
            &[200, 201],
        )
    }

    /// `POST /v1/accounts/{id}/channels/{channel_id}/inbound/{msg_id}/ack` (Device only).
    pub fn ack_channel_inbound(
        &self,
        channel_id: &str,
        msg_id: &str,
    ) -> Result<ChannelInboundMessageDto, ChannelsClientError> {
        self.require_role(RequiredActor::Device)?;
        if !valid_id(channel_id) || !valid_id(msg_id) {
            return Err(ChannelsClientError::InvalidInput(
                "유효하지 않은 channel_id 또는 msg_id입니다.".into(),
            ));
        }
        self.send_json(
            RequiredActor::Device,
            Method::POST,
            &format!("channels/{channel_id}/inbound/{msg_id}/ack"),
            None,
            &[200],
        )
    }

    /// `GET /v1/accounts/{id}/channels/{channel_id}/replies` (Admin or Device).
    pub fn list_channel_replies(
        &self,
        channel_id: &str,
    ) -> Result<Vec<ChannelReplyDto>, ChannelsClientError> {
        if !valid_id(channel_id) {
            return Err(ChannelsClientError::InvalidInput("유효하지 않은 channel_id입니다.".into()));
        }
        let env: ChannelRepliesEnvelope = self.send_json(
            RequiredActor::Either,
            Method::GET,
            &format!("channels/{channel_id}/replies"),
            None,
            &[200],
        )?;
        Ok(env.replies)
    }

    /// `POST /v1/accounts/{id}/channels/{channel_id}/replies` (Device only).
    pub fn create_channel_reply(
        &self,
        channel_id: &str,
        reply_id: &str,
        recipient_id: &str,
        text: &str,
    ) -> Result<ChannelReplyDto, ChannelsClientError> {
        self.require_role(RequiredActor::Device)?;
        if !valid_id(channel_id) || !valid_id(reply_id) {
            return Err(ChannelsClientError::InvalidInput(
                "유효하지 않은 channel_id 또는 reply_id입니다.".into(),
            ));
        }
        if !valid_sender_id(recipient_id) || !valid_text(text) {
            return Err(ChannelsClientError::InvalidInput(
                "유효하지 않은 수신자 ID 또는 응답 본문입니다.".into(),
            ));
        }
        let body = serde_json::to_vec(&json!({
            "id": reply_id,
            "recipient_id": recipient_id,
            "text": text,
        }))
        .map_err(|err| ChannelsClientError::InvalidInput(scrub_channel_error(&err.to_string())))?;
        self.send_json(
            RequiredActor::Device,
            Method::POST,
            &format!("channels/{channel_id}/replies"),
            Some(body),
            &[200, 201],
        )
    }

    /// `POST /v1/accounts/{id}/channels/{channel_id}/replies/{reply_id}/approve` (Admin only).
    pub fn approve_channel_reply(
        &self,
        channel_id: &str,
        reply_id: &str,
    ) -> Result<ChannelReplyDto, ChannelsClientError> {
        self.require_role(RequiredActor::Admin)?;
        if !valid_id(channel_id) || !valid_id(reply_id) {
            return Err(ChannelsClientError::InvalidInput(
                "유효하지 않은 channel_id 또는 reply_id입니다.".into(),
            ));
        }
        self.send_json(
            RequiredActor::Admin,
            Method::POST,
            &format!("channels/{channel_id}/replies/{reply_id}/approve"),
            None,
            &[200],
        )
    }

    /// `POST /v1/accounts/{id}/channels/{channel_id}/replies/{reply_id}/cancel` (Admin only).
    pub fn cancel_channel_reply(
        &self,
        channel_id: &str,
        reply_id: &str,
    ) -> Result<ChannelReplyDto, ChannelsClientError> {
        self.require_role(RequiredActor::Admin)?;
        if !valid_id(channel_id) || !valid_id(reply_id) {
            return Err(ChannelsClientError::InvalidInput(
                "유효하지 않은 channel_id 또는 reply_id입니다.".into(),
            ));
        }
        self.send_json(
            RequiredActor::Admin,
            Method::POST,
            &format!("channels/{channel_id}/replies/{reply_id}/cancel"),
            None,
            &[200],
        )
    }

    /// `POST /v1/accounts/{id}/channels/{channel_id}/replies/{reply_id}/sent` (Device only).
    pub fn mark_channel_reply_sent(
        &self,
        channel_id: &str,
        reply_id: &str,
    ) -> Result<ChannelReplyDto, ChannelsClientError> {
        self.require_role(RequiredActor::Device)?;
        if !valid_id(channel_id) || !valid_id(reply_id) {
            return Err(ChannelsClientError::InvalidInput(
                "유효하지 않은 channel_id 또는 reply_id입니다.".into(),
            ));
        }
        self.send_json(
            RequiredActor::Device,
            Method::POST,
            &format!("channels/{channel_id}/replies/{reply_id}/sent"),
            None,
            &[200],
        )
    }
}

/// Sends a public HMAC-SHA256 authenticated webhook ingress request to
/// `POST /v1/accounts/{account_id}/hooks/{hook_id}` (no Bearer token, expects `202 Accepted`).
pub fn trigger_webhook_signed(
    raw_endpoint: &str,
    account_id: &str,
    hook_id: &str,
    signing_key: &[u8],
    timestamp_secs: u64,
    delivery_id: &str,
    raw_body: &[u8],
) -> Result<WebhookTriggerOutcomeDto, ChannelsClientError> {
    let mut url = endpoint(raw_endpoint)
        .map_err(|err| ChannelsClientError::InvalidInput(scrub_channel_error(&err)))?;
    if !valid_id(account_id) || !valid_id(hook_id) || !valid_id(delivery_id) {
        return Err(ChannelsClientError::InvalidInput(
            "유효하지 않은 account_id, hook_id 또는 delivery_id입니다.".into(),
        ));
    }
    if signing_key.len() != 32 {
        return Err(ChannelsClientError::InvalidInput(
            "웹훅 서명 키는 32바이트여야 합니다.".into(),
        ));
    }
    if raw_body.len() > MAX_WEBHOOK_BODY_BYTES {
        return Err(ChannelsClientError::PayloadTooLarge(
            "웹훅 본문이 허용 상한(64 KiB)을 초과했습니다.".into(),
        ));
    }
    url.set_path(&format!("/v1/accounts/{account_id}/hooks/{hook_id}"));

    let sig = sign_webhook_payload(signing_key, timestamp_secs, delivery_id, raw_body);
    let mut sig_val = HeaderValue::from_str(&sig)
        .map_err(|_| ChannelsClientError::InvalidInput("서명 헤더 생성 실패".into()))?;
    sig_val.set_sensitive(true);
    let ts_val = HeaderValue::from_str(&timestamp_secs.to_string())
        .map_err(|_| ChannelsClientError::InvalidInput("타임스탬프 헤더 생성 실패".into()))?;
    let deliv_val = HeaderValue::from_str(delivery_id)
        .map_err(|_| ChannelsClientError::InvalidInput("delivery_id 헤더 생성 실패".into()))?;

    let client = build_hardened_client(&url, Duration::from_secs(5), Duration::from_secs(10))?;
    let response = client
        .post(url)
        .header(CONTENT_TYPE, "application/json")
        .header(HeaderName::from_static("x-naru-webhook-signature"), sig_val)
        .header(HeaderName::from_static("x-naru-timestamp"), ts_val)
        .header(HeaderName::from_static("x-naru-delivery-id"), deliv_val)
        .body(raw_body.to_vec())
        .send()
        .map_err(|err| ChannelsClientError::Transport(scrub_channel_error(&err.to_string())))?;

    let (status, bytes) = read_bounded_response(response, MAX_CHANNEL_API_RESPONSE_BYTES)?;
    if status != 202 {
        return Err(map_error_status(status, &bytes));
    }
    serde_json::from_slice(&bytes)
        .map_err(|err| ChannelsClientError::InvalidResponse(scrub_channel_error(&err.to_string())))
}

/// Opens an authenticated `Actor::Device` client using the profile's stored
/// `sync-credentials.dpapi` device grant without ever returning the raw token across callers.
#[cfg(windows)]
pub fn open_device_client_from_profile(
    profile: &std::path::Path,
) -> Result<ChannelsServerClient, String> {
    let (endpoint, account_id, mut token) =
        super::credential::first_saved_device_client_params(profile)?;
    let client = ChannelsServerClient::new(&endpoint, &account_id, Actor::Device, &token)
        .map_err(|err| err.into_redacted_string());
    // SAFETY: Overwriting UTF-8 token bytes with NULs and immediately clearing leaves valid UTF-8.
    unsafe {
        for byte in token.as_mut_vec() {
            std::ptr::write_volatile(byte, 0);
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        token.clear();
    }
    client
}

#[cfg(not(windows))]
pub fn open_device_client_from_profile(
    _profile: &std::path::Path,
) -> Result<ChannelsServerClient, String> {
    Err("저장된 기기 인증 정보 조회는 현재 Windows에서만 지원됩니다.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    const ADMIN_SECRET: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const KEY_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn device_token() -> String {
        format!("dev-1.{ADMIN_SECRET}")
    }

    fn spawn_single_http_server(
        status_line: &'static str,
        body: Vec<u8>,
        expected_request_line: &'static str,
        expected_auth: Option<String>,
        use_chunked: bool,
    ) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim_end(), expected_request_line);

            let mut auth_seen: Option<String> = None;
            let mut content_length: usize = 0;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.trim_end().split_once(':') {
                    if name.eq_ignore_ascii_case("authorization") {
                        auth_seen = Some(value.trim().to_string());
                    } else if name.eq_ignore_ascii_case("content-length") {
                        content_length = value.trim().parse().unwrap_or(0);
                    }
                }
            }
            if let Some(expected) = expected_auth {
                assert_eq!(auth_seen.as_deref(), Some(expected.as_str()));
            }
            if content_length > 0 {
                let mut req_body = vec![0u8; content_length];
                let _ = reader.read_exact(&mut req_body);
            }

            if use_chunked {
                let head = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes());
                for chunk in body.chunks(8192) {
                    let hdr = format!("{:x}\r\n", chunk.len());
                    if stream.write_all(hdr.as_bytes()).is_err()
                        || stream.write_all(chunk).is_err()
                        || stream.write_all(b"\r\n").is_err()
                    {
                        return;
                    }
                }
                let _ = stream.write_all(b"0\r\n\r\n");
            } else {
                let head = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        (url, handle)
    }

    #[test]
    fn enforces_actor_token_separation_and_client_side_rbac() {
        // Admin actor rejects device token; Device actor rejects admin secret.
        assert!(ChannelsServerClient::new(
            "http://127.0.0.1:8080",
            "acct_1",
            Actor::Admin,
            &device_token()
        )
        .is_err());
        assert!(ChannelsServerClient::new(
            "http://127.0.0.1:8080",
            "acct_1",
            Actor::Device,
            ADMIN_SECRET
        )
        .is_err());

        let admin = ChannelsServerClient::new(
            "http://127.0.0.1:8080",
            "acct_1",
            Actor::Admin,
            ADMIN_SECRET,
        )
        .unwrap();
        let device = ChannelsServerClient::new(
            "http://127.0.0.1:8080",
            "acct_1",
            Actor::Device,
            &device_token(),
        )
        .unwrap();

        // Debug must redact token.
        let dbg_admin = format!("{admin:?}");
        assert!(!dbg_admin.contains(ADMIN_SECRET));
        assert!(dbg_admin.contains("[REDACTED]"));

        // Admin cannot call device-only endpoints (blocked before network).
        assert_eq!(
            admin.list_webhook_events(),
            Err(ChannelsClientError::ForbiddenRole {
                required: Actor::Device,
                actual: Actor::Admin
            })
        );
        assert_eq!(
            admin.ack_webhook_event("ev_1"),
            Err(ChannelsClientError::ForbiddenRole {
                required: Actor::Device,
                actual: Actor::Admin
            })
        );
        assert_eq!(
            admin.mark_channel_reply_sent("ch_1", "rep_1"),
            Err(ChannelsClientError::ForbiddenRole {
                required: Actor::Device,
                actual: Actor::Admin
            })
        );

        // Device cannot call admin-only endpoints (blocked before network).
        let hook_in = UpsertWebhookInput {
            label: "CI".into(),
            routine_id: "r_1".into(),
            signing_key_hex: KEY_HEX.into(),
            enabled: true,
        };
        assert_eq!(
            device.upsert_webhook("hook_1", &hook_in),
            Err(ChannelsClientError::ForbiddenRole {
                required: Actor::Admin,
                actual: Actor::Device
            })
        );
        assert_eq!(
            device.approve_channel_reply("ch_1", "rep_1"),
            Err(ChannelsClientError::ForbiddenRole {
                required: Actor::Admin,
                actual: Actor::Device
            })
        );
        assert_eq!(
            device.delete_channel("ch_1"),
            Err(ChannelsClientError::ForbiddenRole {
                required: Actor::Admin,
                actual: Actor::Device
            })
        );

        // Path traversal / invalid IDs rejected before network.
        assert!(matches!(
            admin.delete_webhook("../bad"),
            Err(ChannelsClientError::InvalidInput(_))
        ));
    }

    #[test]
    fn handles_401_403_413_202_and_admin_device_live_roundtrips() {
        // 1. Admin upsert_webhook -> 201
        let hook_resp = serde_json::to_vec(&json!({
            "id": "hook_1",
            "label": "CI Deploy",
            "routine_id": "r_1",
            "enabled": true,
            "created_at": 1000,
            "seen_deliveries": 0
        }))
        .unwrap();
        let (url, srv) = spawn_single_http_server(
            "201 Created",
            hook_resp,
            "PUT /v1/accounts/acct_1/webhooks/hook_1 HTTP/1.1",
            Some(format!("Bearer {ADMIN_SECRET}")),
            false,
        );
        let admin = ChannelsServerClient::new(&url, "acct_1", Actor::Admin, ADMIN_SECRET).unwrap();
        let view = admin
            .upsert_webhook(
                "hook_1",
                &UpsertWebhookInput {
                    label: "CI Deploy".into(),
                    routine_id: "r_1".into(),
                    signing_key_hex: KEY_HEX.into(),
                    enabled: true,
                },
            )
            .unwrap();
        assert_eq!(view.id, "hook_1");
        srv.join().unwrap();

        // 2. Public signed webhook trigger -> 202 Accepted
        let trig_resp = serde_json::to_vec(&json!({
            "accepted": true,
            "event_id": "ev_1",
            "duplicate": false
        }))
        .unwrap();
        let (url, srv) = spawn_single_http_server(
            "202 Accepted",
            trig_resp,
            "POST /v1/accounts/acct_1/hooks/hook_1 HTTP/1.1",
            None,
            false,
        );
        let outcome = trigger_webhook_signed(
            &url,
            "acct_1",
            "hook_1",
            &[0x11u8; 32],
            1_700_000_000,
            "deliv_1",
            br#"{"ok":true}"#,
        )
        .unwrap();
        assert!(outcome.accepted);
        assert_eq!(outcome.event_id, "ev_1");
        assert!(!outcome.duplicate);
        srv.join().unwrap();

        // 3. Server 401 Unauthorized
        let (url, srv) = spawn_single_http_server(
            "401 Unauthorized",
            br#"{"error":"unauthorized"}"#.to_vec(),
            "GET /v1/accounts/acct_1/webhooks/events HTTP/1.1",
            Some(format!("Bearer {}", device_token())),
            false,
        );
        let dev =
            ChannelsServerClient::new(&url, "acct_1", Actor::Device, &device_token()).unwrap();
        assert!(matches!(
            dev.list_webhook_events(),
            Err(ChannelsClientError::Unauthorized(_))
        ));
        srv.join().unwrap();

        // 4. Server 403 Forbidden
        let (url, srv) = spawn_single_http_server(
            "403 Forbidden",
            br#"{"error":"forbidden"}"#.to_vec(),
            "POST /v1/accounts/acct_1/channels/ch_1/replies/rep_1/approve HTTP/1.1",
            Some(format!("Bearer {ADMIN_SECRET}")),
            false,
        );
        let admin = ChannelsServerClient::new(&url, "acct_1", Actor::Admin, ADMIN_SECRET).unwrap();
        assert!(matches!(
            admin.approve_channel_reply("ch_1", "rep_1"),
            Err(ChannelsClientError::Forbidden(_))
        ));
        srv.join().unwrap();

        // 5. Server 413 Payload Too Large (and client-side >64KiB guard)
        let huge = vec![b'x'; MAX_WEBHOOK_BODY_BYTES + 1];
        assert!(matches!(
            trigger_webhook_signed(&url, "acct_1", "hook_1", &[0x11u8; 32], 1000, "d_big", &huge),
            Err(ChannelsClientError::PayloadTooLarge(_))
        ));
        let (url, srv) = spawn_single_http_server(
            "413 Payload Too Large",
            br#"{"error":"payload_too_large"}"#.to_vec(),
            "POST /v1/accounts/acct_1/hooks/hook_1 HTTP/1.1",
            None,
            false,
        );
        assert!(matches!(
            trigger_webhook_signed(&url, "acct_1", "hook_1", &[0x11u8; 32], 1000, "d_413", b"{}"),
            Err(ChannelsClientError::PayloadTooLarge(_))
        ));
        srv.join().unwrap();
    }

    #[test]
    fn enforces_256kib_response_size_cap_even_on_chunked_stream() {
        let oversized = vec![b'a'; MAX_CHANNEL_API_RESPONSE_BYTES + 4096];
        let (url, srv) = spawn_single_http_server(
            "200 OK",
            oversized,
            "GET /v1/accounts/acct_1/webhooks HTTP/1.1",
            Some(format!("Bearer {}", device_token())),
            true,
        );
        let dev =
            ChannelsServerClient::new(&url, "acct_1", Actor::Device, &device_token()).unwrap();
        assert_eq!(dev.list_webhooks(), Err(ChannelsClientError::ResponseTooLarge));
        srv.join().unwrap();
    }

    #[test]
    fn scrub_channel_error_redacts_tokens_keys_urls_and_bidi_controls() {
        let raw = format!(
            "failed Authorization: Bearer dev-1.{ADMIN_SECRET} key={KEY_HEX} \
             at https://alice:hunter2@hooks.example.com/hook?token=secret123#frag \
             with\u{202E}\u{0007}bad signing_key_hex:\"{KEY_HEX}\" bare {ADMIN_SECRET}"
        );
        let scrubbed = scrub_channel_error(&raw);
        assert!(!scrubbed.contains(ADMIN_SECRET), "admin secret leaked: {scrubbed}");
        assert!(!scrubbed.contains(KEY_HEX), "signing key leaked: {scrubbed}");
        assert!(!scrubbed.contains("hunter2"), "userinfo password leaked: {scrubbed}");
        assert!(!scrubbed.contains("alice"), "userinfo username leaked: {scrubbed}");
        assert!(!scrubbed.contains("secret123"), "query leaked: {scrubbed}");
        assert!(!scrubbed.contains("#frag"), "fragment leaked: {scrubbed}");
        assert!(!scrubbed.contains('\u{202E}'), "BiDi leaked: {scrubbed}");
        assert!(!scrubbed.contains('\u{0007}'), "control char leaked: {scrubbed}");
        assert!(scrubbed.contains("https://hooks.example.com/hook"));

        let multi_scheme = "err Authorization: Bearer short_oauth_jwt Authorization: Basic dXNlcjpwYXNz";
        let scrubbed_scheme = scrub_channel_error(multi_scheme);
        assert!(
            !scrubbed_scheme.contains("short_oauth_jwt"),
            "bearer jwt leaked: {scrubbed_scheme}"
        );
        assert!(
            !scrubbed_scheme.contains("dXNlcjpwYXNz"),
            "basic auth leaked: {scrubbed_scheme}"
        );
        assert!(
            scrubbed_scheme.contains("Authorization: Bearer [REDACTED]"),
            "unexpected bearer format: {scrubbed_scheme}"
        );
        assert!(
            scrubbed_scheme.contains("Authorization: Basic [REDACTED]"),
            "unexpected basic format: {scrubbed_scheme}"
        );

        let spaced_json = r#"{"token": "space_sep_secret", "authorization": "Bearer json_jwt_tok"} token= space_eq_secret"#;
        let scrubbed_json = scrub_channel_error(spaced_json);
        assert!(
            !scrubbed_json.contains("space_sep_secret"),
            "spaced JSON token leaked: {scrubbed_json}"
        );
        assert!(
            !scrubbed_json.contains("json_jwt_tok"),
            "spaced JSON bearer leaked: {scrubbed_json}"
        );
        assert!(
            !scrubbed_json.contains("space_eq_secret"),
            "spaced eq token leaked: {scrubbed_json}"
        );
    }

    #[test]
    fn scrub_channel_error_redacts_compact_json_and_nospace_basic_auth() {
        // 1. Compact double-quoted & single-quoted JSON with space after auth scheme
        let compact_dq = r#"{"authorization":"Bearer short_tok"}"#;
        let out_dq = scrub_channel_error(compact_dq);
        assert!(!out_dq.contains("short_tok"), "compact dq leaked: {out_dq}");
        assert!(out_dq.contains("[REDACTED]"), "expected redaction: {out_dq}");

        let compact_sq = "{'authorization':'Bearer short_tok'}";
        let out_sq = scrub_channel_error(compact_sq);
        assert!(!out_sq.contains("short_tok"), "compact sq leaked: {out_sq}");
        assert!(out_sq.contains("[REDACTED]"), "expected redaction: {out_sq}");

        // 2. Backslash-escaped JSON quotes (embedded body in debug/error strings)
        let escaped_json = r#"body={\"authorization\":\"Bearer escaped_jwt_tok\",\"token\":\"esc_s2\"}"#;
        let out_esc = scrub_channel_error(escaped_json);
        assert!(!out_esc.contains("escaped_jwt_tok"), "escaped bearer leaked: {out_esc}");
        assert!(!out_esc.contains("esc_s2"), "escaped second key leaked: {out_esc}");

        // 3. No-space scheme forms: Authorization:Basic & Authorization:Bearer
        let nospace = "err Authorization:Basic dXNlcjpwYXNz and Authorization:Bearer jwt.abc.def";
        let out_nospace = scrub_channel_error(nospace);
        assert!(!out_nospace.contains("dXNlcjpwYXNz"), "basic leaked: {out_nospace}");
        assert!(!out_nospace.contains("jwt.abc.def"), "bearer leaked: {out_nospace}");

        // 4. Multi-key compact JSON & extended sensitive keys
        let multi = r#"{"token":"s1","secret":"s2","access_token":"a3","refresh_token":"r4","x-api-key":"k5","cookie":"c6","set-cookie":"sc7","device_secret":"ds8","admin_secret":"as9","ok":true}"#;
        let out_multi = scrub_channel_error(multi);
        for leaked in ["s1", "s2", "a3", "r4", "k5", "c6", "sc7", "ds8", "as9"] {
            assert!(!out_multi.contains(leaked), "key value {leaked} leaked: {out_multi}");
        }
        assert!(out_multi.contains(r#""ok":true"#), "non-secret key clobbered: {out_multi}");

        // 5. Percent-encoded & query tokens
        let pct_query = "failed ?token=q_secret_1 and Bearer%20pct_tok_2 and /v1/x?access_token=q_secret_3";
        let out_pct = scrub_channel_error(pct_query);
        assert!(!out_pct.contains("q_secret_1"), "query token leaked: {out_pct}");
        assert!(!out_pct.contains("pct_tok_2"), "percent bearer leaked: {out_pct}");
        assert!(!out_pct.contains("q_secret_3"), "path query token leaked: {out_pct}");

        let multi_pct = scrub_channel_error("a=Bearer%20pct_s1&b=Basic%20pct_s2&c=Token%20pct_s3");
        for leaked in ["pct_s1", "pct_s2", "pct_s3"] {
            assert!(!multi_pct.contains(leaked), "multi percent auth {leaked} leaked: {multi_pct}");
        }

        // 6. H-4 & Audit 2 Low-3: embedded URL + secret kv cascade, plus multi-word quoted secret
        let cascade = "err token=s1?https://host.example/p?k=s2";
        let out_cascade = scrub_channel_error(cascade);
        assert!(!out_cascade.contains("s1"), "prefix kv leaked: {out_cascade}");
        assert!(!out_cascade.contains("s2"), "query tail leaked: {out_cascade}");

        let multiword_dq = r#"err {"password":"alpha beta gamma","ok":true}"#;
        let out_mw_dq = scrub_channel_error(multiword_dq);
        for leaked in ["alpha", "beta", "gamma"] {
            assert!(!out_mw_dq.contains(leaked), "multi-word dq leaked {leaked}: {out_mw_dq}");
        }
        assert!(out_mw_dq.contains("[REDACTED]"), "multi-word dq missing redaction: {out_mw_dq}");
        assert!(out_mw_dq.contains(r#""ok":true"#), "trailing key clobbered: {out_mw_dq}");

        let multiword_sq = r#"err {'secret':'hunter two phrase'}"#;
        let out_mw_sq = scrub_channel_error(multiword_sq);
        for leaked in ["hunter", "two", "phrase"] {
            assert!(!out_mw_sq.contains(leaked), "multi-word sq leaked {leaked}: {out_mw_sq}");
        }
        assert!(out_mw_sq.contains("[REDACTED]"), "multi-word sq missing redaction: {out_mw_sq}");
    }
}
