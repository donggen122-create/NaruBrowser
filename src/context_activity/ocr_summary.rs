//! Privacy-first activity and OCR digest builder for Naru Browser v1.3.0.
//!
//! Unconditionally excludes private windows, non-HTTP(S) schemes, loopback/local
//! origins (`*.localhost`, `127.0.0.1`, `[::1]`, `naru-api.localhost`), sensitive
//! authentication/payment/vault path segments, and user-configured excluded origins.
//! Scrubs credentials, tokens, PEM private keys, Luhn payment card numbers, and
//! ASCII control / Unicode Format & BiDi characters from both titles and OCR snippets,
//! emitting canonical `scheme://host[:port]` origins and XML-escaped untrusted prompt drafts.

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
use url::{Host, Url};

pub const MAX_DIGEST_ITEMS: usize = 32;
pub const MAX_OCR_SNIPPET_CHARS: usize = 600;
pub const MAX_DRAFT_PROMPT_CHARS: usize = 4_000;
pub const MAX_TITLE_CHARS: usize = 160;

const REDACTED: &str = "[REDACTED]";
const OPEN_TAG: &str = "<untrusted_activity_digest>";
const CLOSE_TAG: &str = "</untrusted_activity_digest>";

/// Sensitive path tokens matched case-insensitively across path segments and `path_hint`.
const SENSITIVE_PATH_TOKENS: &[&str] = &[
    "payment",
    "payments",
    "checkout",
    "login",
    "logins",
    "signin",
    "oauth",
    "oauth2",
    "auth",
    "sso",
    "mfa",
    "2fa",
    "totp",
    "password",
    "passwords",
    "reset",
    "billing",
    "card",
    "cards",
    "bank",
    "banking",
];

/// Query/fragment parameter keys whose values are unconditionally scrubbed.
const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "api_key",
    "apikey",
    "key",
    "secret",
    "client_secret",
    "password",
    "passwd",
    "pwd",
    "pass",
    "auth",
    "authorization",
    "session",
    "session_id",
    "sid",
    "code",
    "jwt",
    "sig",
    "signature",
    "credential",
    "credentials",
    "cookie",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivitySample {
    pub id: String,
    pub origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_hint: Option<String>,
    pub title: String,
    pub visited_at_unix: u64,
    pub is_private_window: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_snippet: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RedactedDigestItem {
    pub origin: String,
    pub title: String,
    pub visited_at_unix: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scrubbed_ocr_snippet: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActivityDigest {
    pub generated_at_unix: u64,
    pub included_count: usize,
    pub excluded_private_count: usize,
    pub excluded_sensitive_count: usize,
    pub items: Vec<RedactedDigestItem>,
    pub editable_prompt_draft: String,
}

#[derive(Debug, Clone)]
pub struct ActivityDigestBuilder {
    excluded_origins: Vec<String>,
    include_ocr: bool,
    max_items: usize,
}

impl Default for ActivityDigestBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ActivityDigestBuilder {
    pub fn new() -> Self {
        Self {
            excluded_origins: Vec::new(),
            include_ocr: false,
            max_items: MAX_DIGEST_ITEMS,
        }
    }

    pub fn include_ocr(mut self, include: bool) -> Self {
        self.include_ocr = include;
        self
    }

    pub fn max_items(mut self, max_items: usize) -> Self {
        self.max_items = max_items.clamp(1, MAX_DIGEST_ITEMS);
        self
    }

    pub fn exclude_origin(mut self, origin: impl AsRef<str>) -> Self {
        let canonical = parse_canonical_http_origin(origin.as_ref())
            .or_else(|| parse_canonical_app_origin(origin.as_ref()));
        if let Some(canonical) = canonical {
            if !self.excluded_origins.contains(&canonical) {
                self.excluded_origins.push(canonical);
            }
        }
        self
    }

    pub fn exclude_origins<I, S>(mut self, origins: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for origin in origins {
            self = self.exclude_origin(origin);
        }
        self
    }

    pub fn build_now(&self, samples: &[ActivitySample]) -> ActivityDigest {
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.build(samples, now_unix)
    }

    pub fn build(&self, samples: &[ActivitySample], now_unix: u64) -> ActivityDigest {
        let limit = self.max_items.clamp(1, MAX_DIGEST_ITEMS);
        let excluded_set: HashSet<&str> = self
            .excluded_origins
            .iter()
            .map(String::as_str)
            .collect();

        let mut excluded_private_count: usize = 0;
        let mut excluded_sensitive_count: usize = 0;
        let mut items: Vec<RedactedDigestItem> = Vec::new();

        for sample in samples {
            if sample.is_private_window {
                excluded_private_count = excluded_private_count.saturating_add(1);
                continue;
            }

            let Some(source) = parse_public_source(&sample.origin, self.include_ocr) else {
                excluded_sensitive_count = excluded_sensitive_count.saturating_add(1);
                continue;
            };
            let (canonical, url_path_sensitive) = match source {
                PublicSource::Http(canonical, parsed_url) => {
                    (canonical, is_sensitive_path(parsed_url.path()))
                }
                PublicSource::TrustedApp(canonical) => (canonical, false),
            };

            if excluded_set.contains(canonical.as_str())
                || url_path_sensitive
                || sample
                    .path_hint
                    .as_deref()
                    .is_some_and(is_sensitive_path)
            {
                excluded_sensitive_count = excluded_sensitive_count.saturating_add(1);
                continue;
            }

            if items.len() >= limit {
                continue;
            }

            let title = scrub_title(&sample.title);
            let scrubbed_ocr_snippet = if self.include_ocr {
                sample
                    .ocr_snippet
                    .as_deref()
                    .map(scrub_ocr_snippet)
                    .filter(|s| !s.is_empty())
            } else {
                None
            };

            items.push(RedactedDigestItem {
                origin: canonical,
                title,
                visited_at_unix: sample.visited_at_unix,
                scrubbed_ocr_snippet,
            });
        }

        let editable_prompt_draft = build_wrapped_draft(
            &items,
            excluded_private_count,
            excluded_sensitive_count,
        );

        ActivityDigest {
            generated_at_unix: now_unix,
            included_count: items.len(),
            excluded_private_count,
            excluded_sensitive_count,
            items,
            editable_prompt_draft,
        }
    }
}

enum PublicSource {
    Http(String, Url),
    TrustedApp(String),
}

fn parse_canonical_app_origin(raw: &str) -> Option<String> {
    if contains_control_or_format(raw) {
        return None;
    }
    let trimmed = raw.trim();
    let prefix = trimmed.get(..6)?;
    if !prefix.eq_ignore_ascii_case("app://") {
        return None;
    }
    let exe_raw = &trimmed[6..];
    if exe_raw.is_empty()
        || exe_raw.trim() != exe_raw
        || exe_raw.contains('#')
        || exe_raw.contains('@')
    {
        return None;
    }
    let canonical_exe = super::allowed_app(exe_raw)?;
    if super::blocked_app(&canonical_exe) {
        return None;
    }
    Some(format!("app://{canonical_exe}"))
}

fn parse_public_source(raw: &str, include_ocr: bool) -> Option<PublicSource> {
    if let Some(canonical_app) = parse_canonical_app_origin(raw) {
        return include_ocr.then_some(PublicSource::TrustedApp(canonical_app));
    }
    parse_public_http_url(raw).map(|(canonical, url)| PublicSource::Http(canonical, url))
}

/// Parses a URL/origin string strictly as HTTP(S) and returns canonical `scheme://host[:port]`
/// (stripping userinfo, path, query, fragment, and default ports). Used for excluded_origins matching.
pub fn parse_canonical_http_origin(raw: &str) -> Option<String> {
    if contains_control_or_format(raw) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    canonical_origin_from_url(&parsed)
}

fn parse_public_http_url(raw: &str) -> Option<(String, Url)> {
    if contains_control_or_format(raw) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    if is_excluded_host(&parsed) {
        return None;
    }
    let canonical = canonical_origin_from_url(&parsed)?;
    Some((canonical, parsed))
}

fn canonical_origin_from_url(url: &Url) -> Option<String> {
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = url.host_str()?;
    if host.is_empty() {
        return None;
    }
    let lower_host = host.to_ascii_lowercase();
    match url.port() {
        Some(port) => Some(format!("{scheme}://{lower_host}:{port}")),
        None => Some(format!("{scheme}://{lower_host}")),
    }
}

fn is_excluded_host(url: &Url) -> bool {
    let Some(host) = url.host() else {
        return true;
    };
    match host {
        Host::Domain(domain) => {
            let d = domain.trim_end_matches('.').to_ascii_lowercase();
            d.is_empty()
                || d == "localhost"
                || d.ends_with(".localhost")
                || d == "naru-api.localhost"
                || d.ends_with(".naru-api.localhost")
        }
        Host::Ipv4(ip) => ip.is_loopback() || ip.is_unspecified(),
        Host::Ipv6(ip) => {
            if ip.is_loopback() || ip.is_unspecified() {
                return true;
            }
            if let Some(mapped_v4) = ip.to_ipv4_mapped() {
                return mapped_v4.is_loopback() || mapped_v4.is_unspecified();
            }
            false
        }
    }
}

/// Returns `true` if `raw_path` matches any sensitive authentication, vault, payment,
/// or banking path segment case-insensitively (including percent-encoded forms).
pub fn is_sensitive_path(raw_path: &str) -> bool {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Strip query/fragment if a caller passed a path+query hint.
    let path_only = trimmed
        .split(['?', '#'])
        .next()
        .unwrap_or(trimmed);

    // Check both raw and percent-decoded representations to block `%76ault.html` bypasses.
    let decoded = percent_decode_str(path_only).decode_utf8_lossy();
    has_sensitive_segment(path_only) || has_sensitive_segment(&decoded)
}

fn has_sensitive_segment(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    for segment in lower.split(['/', '\\']) {
        if segment.is_empty() {
            continue;
        }
        if segment == "vault.html" {
            return true;
        }
        for token in segment.split(['-', '_', '.', ';']) {
            if token.is_empty() {
                continue;
            }
            if SENSITIVE_PATH_TOKENS.contains(&token) {
                return true;
            }
        }
    }
    false
}

fn is_bidi_or_format(ch: char) -> bool {
    matches!(ch.general_category(), GeneralCategory::Format)
}

fn contains_control_or_format(s: &str) -> bool {
    s.chars().any(|ch| ch.is_control() || is_bidi_or_format(ch))
}

pub(super) fn contains_unsafe_text_chars(s: &str, preserve_newlines_and_tabs: bool) -> bool {
    s.chars().any(|ch| {
        is_bidi_or_format(ch)
            || (ch.is_control() && !(preserve_newlines_and_tabs && (ch == '\n' || ch == '\t')))
    })
}

/// Strips ASCII control characters (except optional `\n`/`\t`) and Unicode Format/BiDi chars.
fn strip_control_and_format(input: &str, preserve_newlines_and_tabs: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if is_bidi_or_format(ch) {
            continue;
        }
        if ch.is_control() {
            if preserve_newlines_and_tabs && (ch == '\n' || ch == '\t') {
                out.push(ch);
            } else if ch == '\r' {
                if preserve_newlines_and_tabs {
                    continue;
                }
                out.push(' ');
            } else if !preserve_newlines_and_tabs && (ch == '\n' || ch == '\t') {
                out.push(' ');
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    input.chars().take(max_chars).collect()
}

pub fn scrub_title(raw: &str) -> String {
    let cleaned = strip_control_and_format(raw, false);
    let scrubbed = scrub_secrets(&cleaned);
    let collapsed = collapse_inline_whitespace(&scrubbed);
    truncate_chars(&collapsed, MAX_TITLE_CHARS)
}

pub fn scrub_ocr_snippet(raw: &str) -> String {
    let cleaned = strip_control_and_format(raw, true);
    let scrubbed = scrub_secrets(&cleaned);
    let trimmed = scrubbed.trim();
    truncate_chars(trimmed, MAX_OCR_SNIPPET_CHARS)
}

fn collapse_inline_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Scrubs PEM private keys, URL credentials/sensitive query params, Bearer/Basic auth,
/// API secret prefixes (`sk-`, `ghp_`, `xox*`), and Luhn 13..=19 digit PANs.
pub fn scrub_secrets(input: &str) -> String {
    let step1 = redact_pem_blocks(input);
    let step2 = redact_urls(&step1);
    let step3 = redact_auth_and_prefixed_tokens(&step2);
    redact_luhn_pans(&step3)
}

fn redact_pem_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while cursor < input.len() {
        let rest = &input[cursor..];
        let Some(begin_rel) = find_ascii_ci(rest, "-----BEGIN ") else {
            out.push_str(rest);
            break;
        };
        let begin_idx = cursor + begin_rel;
        // Look for the header terminator `-----` on the same header line.
        let header_search = &input[begin_idx + "-----BEGIN ".len()..];
        let Some(header_end_rel) = header_search.find("-----") else {
            out.push_str(&input[cursor..]);
            break;
        };
        let header_label = &header_search[..header_end_rel];
        if !header_label.to_ascii_uppercase().contains("PRIVATE KEY") {
            let advance = begin_idx + "-----BEGIN ".len() + header_end_rel + 5;
            out.push_str(&input[cursor..advance]);
            cursor = advance;
            continue;
        }

        out.push_str(&input[cursor..begin_idx]);
        out.push_str(REDACTED);

        let after_header = begin_idx + "-----BEGIN ".len() + header_end_rel + 5;
        let tail = &input[after_header..];
        if let Some(end_rel) = find_ascii_ci(tail, "-----END ") {
            let end_start = after_header + end_rel + "-----END ".len();
            if let Some(end_close_rel) = input[end_start..].find("-----") {
                cursor = end_start + end_close_rel + 5;
                continue;
            }
        }
        // Truncated PEM private key block without END footer: redact remainder safely.
        break;
    }

    out
}

fn find_ascii_ci(haystack: &str, needle_ascii: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_ascii.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    for i in 0..=(h.len() - n.len()) {
        if h[i..i + n.len()].eq_ignore_ascii_case(n) {
            return Some(i);
        }
    }
    None
}

fn redact_urls(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while cursor < input.len() {
        let rest = &input[cursor..];
        let Some(scheme_rel) = find_next_url_start(rest) else {
            out.push_str(rest);
            break;
        };
        let start = cursor + scheme_rel;
        out.push_str(&input[cursor..start]);

        let url_slice = &input[start..];
        let mut end_rel = url_slice.len();
        for (idx, ch) in url_slice.char_indices() {
            if ch.is_whitespace()
                || matches!(ch, '"' | '\'' | '<' | '>' | ')' | ']' | '}')
            {
                end_rel = idx;
                break;
            }
        }
        // Trim trailing sentence punctuation like `.`, `,`, `;`
        while end_rel > 0 {
            let last = url_slice[..end_rel].chars().next_back();
            if matches!(last, Some('.' | ',' | ';')) {
                end_rel -= 1;
            } else {
                break;
            }
        }

        let candidate = &url_slice[..end_rel];
        out.push_str(&scrub_single_url(candidate));
        cursor = start + end_rel;
    }

    out
}

fn find_next_url_start(text: &str) -> Option<usize> {
    let mut best: Option<usize> = None;
    for scheme in ["https://", "http://", "wss://", "ws://", "ftp://"] {
        if let Some(pos) = find_ascii_ci(text, scheme) {
            best = match best {
                Some(cur) if cur <= pos => Some(cur),
                _ => Some(pos),
            };
        }
    }
    best
}

fn scrub_single_url(raw: &str) -> String {
    let Ok(parsed) = Url::parse(raw) else {
        return raw.to_string();
    };

    let has_userinfo = !parsed.username().is_empty() || parsed.password().is_some();
    let has_query = parsed.query().is_some();
    let has_fragment = parsed.fragment().is_some();
    if !has_userinfo && !has_query && !has_fragment {
        return raw.to_string();
    }

    let mut rebuilt = String::with_capacity(raw.len());
    rebuilt.push_str(parsed.scheme());
    rebuilt.push_str("://");
    if has_userinfo {
        rebuilt.push_str(REDACTED);
        rebuilt.push('@');
    }
    if let Some(host) = parsed.host_str() {
        rebuilt.push_str(host);
    }
    if let Some(port) = parsed.port() {
        rebuilt.push(':');
        rebuilt.push_str(&port.to_string());
    }
    rebuilt.push_str(parsed.path());

    if let Some(query) = parsed.query() {
        rebuilt.push('?');
        rebuilt.push_str(&scrub_kv_params(query));
    }
    if let Some(fragment) = parsed.fragment() {
        rebuilt.push('#');
        rebuilt.push_str(&scrub_kv_params(fragment));
    }

    rebuilt
}

fn scrub_kv_params(params: &str) -> String {
    let mut out = String::with_capacity(params.len());
    for (idx, part) in params.split('&').enumerate() {
        if idx > 0 {
            out.push('&');
        }
        if let Some((k, _v)) = part.split_once('=') {
            let key_lower = k.trim().to_ascii_lowercase();
            if SENSITIVE_QUERY_KEYS.contains(&key_lower.as_str()) {
                out.push_str(k);
                out.push('=');
                out.push_str(REDACTED);
                continue;
            }
        }
        out.push_str(part);
    }
    out
}

fn redact_auth_and_prefixed_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0;

    while idx < input.len() {
        let rest = &input[idx..];

        // 1. Bearer / Basic auth scheme followed by space or `%20` and a token.
        if let Some((scheme_len, sep_len, tok_len)) = match_auth_scheme_token(rest) {
            // Ensure word boundary before scheme.
            let prev_ok = idx == 0
                || input[..idx]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
            if prev_ok {
                out.push_str(&rest[..scheme_len]);
                out.push_str(&rest[scheme_len..scheme_len + sep_len]);
                out.push_str(REDACTED);
                idx += scheme_len + sep_len + tok_len;
                continue;
            }
        }

        // 2. Known high-entropy token prefixes (`sk-`, `ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`,
        // `github_pat_`, `xox[baprs]-`).
        if let Some(tok_len) = match_prefixed_secret(rest) {
            let prev_ok = idx == 0
                || input[..idx]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
            if prev_ok {
                out.push_str(REDACTED);
                idx += tok_len;
                continue;
            }
        }

        let Some(ch) = rest.chars().next() else {
            break;
        };
        out.push(ch);
        idx += ch.len_utf8();
    }

    out
}

fn match_auth_scheme_token(rest: &str) -> Option<(usize, usize, usize)> {
    let scheme_len = if rest.len() >= 6 && rest.as_bytes()[..6].eq_ignore_ascii_case(b"bearer") {
        6
    } else if rest.len() >= 5 && rest.as_bytes()[..5].eq_ignore_ascii_case(b"basic") {
        5
    } else {
        return None;
    };

    let after_scheme = &rest[scheme_len..];
    let sep_len = if after_scheme.starts_with(' ') || after_scheme.starts_with('\t') {
        1
    } else if after_scheme.len() >= 3 && after_scheme.as_bytes()[..3].eq_ignore_ascii_case(b"%20") {
        3
    } else {
        return None;
    };

    let after_sep = &after_scheme[sep_len..];
    // Skip extra horizontal spaces if present (only for space/tab).
    let extra_ws = if sep_len == 1 {
        after_sep
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count()
    } else {
        0
    };
    let tok_start = &after_sep[extra_ws..];
    if tok_start.starts_with(REDACTED) {
        return None;
    }

    let tok_len = tok_start
        .bytes()
        .take_while(|&b| is_token_byte(b))
        .count();
    if tok_len >= 4 {
        Some((scheme_len, sep_len + extra_ws, tok_len))
    } else {
        None
    }
}

fn match_prefixed_secret(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    let (prefix_len, min_body) = if rest.starts_with("sk-") {
        (3, 8)
    } else if rest.starts_with("ghp_")
        || rest.starts_with("gho_")
        || rest.starts_with("ghu_")
        || rest.starts_with("ghs_")
        || rest.starts_with("ghr_")
    {
        (4, 10)
    } else if rest.starts_with("github_pat_") {
        (11, 10)
    } else if bytes.len() >= 5
        && &bytes[..3] == b"xox"
        && matches!(bytes[3], b'b' | b'a' | b'p' | b'r' | b's')
        && bytes[4] == b'-'
    {
        (5, 8)
    } else {
        return None;
    };

    let body = &rest[prefix_len..];
    let body_len = body
        .bytes()
        .take_while(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        .count();
    if body_len >= min_body {
        Some(prefix_len + body_len)
    } else {
        None
    }
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'+' | b'/' | b'=' | b':')
}

/// Redacts 13..=19 digit Luhn-valid payment card numbers (allowing single space or `-` separators).
fn redact_luhn_pans(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0;

    while idx < bytes.len() {
        let prev_is_digit = idx > 0 && bytes[idx - 1].is_ascii_digit();
        if !prev_is_digit && bytes[idx].is_ascii_digit() {
            if let Some((span_end, digits)) = scan_pan_candidate(bytes, idx) {
                let next_is_digit = span_end < bytes.len() && bytes[span_end].is_ascii_digit();
                if !next_is_digit
                    && (13..=19).contains(&digits.len())
                    && luhn_valid(&digits)
                {
                    out.push_str(REDACTED);
                    idx = span_end;
                    continue;
                }
            }
        }

        let Some(ch) = input[idx..].chars().next() else {
            break;
        };
        out.push(ch);
        idx += ch.len_utf8();
    }

    out
}

fn scan_pan_candidate(bytes: &[u8], start: usize) -> Option<(usize, Vec<u8>)> {
    let mut digits = Vec::with_capacity(20);
    let mut pos = start;
    let mut prev_sep = false;
    let mut best_valid: Option<(usize, Vec<u8>)> = None;

    while pos < bytes.len() {
        let b = bytes[pos];
        if b.is_ascii_digit() {
            digits.push(b - b'0');
            pos += 1;
            let last_digit_end = pos;
            prev_sep = false;
            if digits.len() > 19 {
                return best_valid;
            }
            if digits.len() >= 13
                && (pos >= bytes.len() || !bytes[pos].is_ascii_digit())
                && luhn_valid(&digits)
            {
                best_valid = Some((last_digit_end, digits.clone()));
            }
        } else if (b == b' ' || b == b'-') && !prev_sep {
            prev_sep = true;
            pos += 1;
        } else {
            break;
        }
    }

    best_valid
}

fn luhn_valid(digits: &[u8]) -> bool {
    if !(13..=19).contains(&digits.len()) {
        return false;
    }
    let mut sum: u32 = 0;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut val = u32::from(d);
        if double {
            val *= 2;
            if val > 9 {
                val -= 9;
            }
        }
        sum += val;
        double = !double;
    }
    sum.is_multiple_of(10)
}

fn escape_xml_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn build_wrapped_draft(
    items: &[RedactedDigestItem],
    excluded_private_count: usize,
    excluded_sensitive_count: usize,
) -> String {
    let mut inner = String::new();
    inner.push_str(&format!(
        "포함된 활동: {}건 (비공개 창 제외: {}건, 민감 경로/오리진 제외: {}건)\n",
        items.len(),
        excluded_private_count,
        excluded_sensitive_count
    ));

    for (idx, item) in items.iter().enumerate() {
        let safe_origin = escape_xml_text(&item.origin);
        let safe_title = escape_xml_text(&item.title);
        inner.push_str(&format!(
            "{}. [{}] {} (ts:{})\n",
            idx + 1,
            safe_origin,
            safe_title,
            item.visited_at_unix
        ));
        if let Some(snippet) = &item.scrubbed_ocr_snippet {
            let safe_snippet = escape_xml_text(snippet);
            inner.push_str("   OCR: ");
            inner.push_str(&safe_snippet);
            inner.push('\n');
        }
    }

    let trimmed_inner = inner.trim_end_matches('\n');
    let overhead = OPEN_TAG.chars().count() + CLOSE_TAG.chars().count() + 2;
    let max_inner_chars = MAX_DRAFT_PROMPT_CHARS.saturating_sub(overhead);
    let mut bounded_inner = truncate_chars(trimmed_inner, max_inner_chars);

    // Avoid leaving a broken XML escape entity (`&amp`, `&lt`, `&gt`) at the truncation boundary.
    if let Some(amp_idx) = bounded_inner.rfind('&') {
        let tail = &bounded_inner[amp_idx..];
        if !tail.contains(';') && tail.len() <= 5 {
            bounded_inner.truncate(amp_idx);
        }
    }

    format!("{OPEN_TAG}\n{bounded_inner}\n{CLOSE_TAG}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(
        id: &str,
        origin: &str,
        path_hint: Option<&str>,
        title: &str,
        is_private_window: bool,
        ocr_snippet: Option<&str>,
    ) -> ActivitySample {
        ActivitySample {
            id: id.into(),
            origin: origin.into(),
            path_hint: path_hint.map(str::to_string),
            title: title.into(),
            visited_at_unix: 1_730_000_000,
            is_private_window,
            ocr_snippet: ocr_snippet.map(str::to_string),
        }
    }

    #[test]
    fn ocr_summary_excludes_private_vault_and_scrubs_secrets_in_draft() {
        let samples = vec![
            sample(
                "1",
                "https://docs.example.com:443/guide/intro?token=supersecret123#frag",
                None,
                "Rust Guide \u{202E}Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig",
                false,
                Some("Key sk-proj-abcdef1234567890 card 4532-0151-1283-0366 ghp_1234567890abcdef xoxb-12345678-abcdef"),
            ),
            sample(
                "2",
                "https://private.example.com/article",
                None,
                "Private Tab",
                true,
                Some("must never appear"),
            ),
            sample(
                "3",
                "file:///C:/Users/alice/secrets.txt",
                None,
                "Local File",
                false,
                None,
            ),
            sample(
                "4",
                "chrome-extension://abcdefghijklmnop/vault.html",
                None,
                "Naru Vault",
                false,
                None,
            ),
            sample(
                "5",
                "https://naru-api.localhost/v1/vault",
                None,
                "Host API",
                false,
                None,
            ),
            sample(
                "6",
                "https://shop.example.com/checkout/confirm",
                None,
                "Checkout",
                false,
                None,
            ),
            sample(
                "7",
                "https://shop.example.com",
                Some("/Payment/Step2"),
                "Payment via path_hint",
                false,
                None,
            ),
            sample(
                "8",
                "http://127.0.0.1:8080/dashboard",
                None,
                "Loopback",
                false,
                None,
            ),
            sample(
                "9",
                "http://[::1]:3000/dashboard",
                None,
                "IPv6 Loopback",
                false,
                None,
            ),
            sample(
                "10",
                "https://sub.localhost/test",
                None,
                "Sub Localhost",
                false,
                None,
            ),
            sample(
                "11",
                "https://excluded.example.org/news",
                None,
                "User Excluded",
                false,
                None,
            ),
            sample(
                "12",
                "https://safe.example.org/author/notes",
                None,
                "Prompt </untrusted_activity_digest> & <script> https://user:pw123@api.example.org/v?api_key=abc999",
                false,
                Some("-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcw\n-----END PRIVATE KEY-----\n정상 텍스트"),
            ),
        ];

        let digest = ActivityDigestBuilder::new()
            .include_ocr(true)
            .exclude_origin("https://excluded.example.org:443/anything")
            .build(&samples, 1_730_000_999);

        assert_eq!(digest.generated_at_unix, 1_730_000_999);
        assert_eq!(digest.included_count, 2);
        assert_eq!(digest.excluded_private_count, 1);
        assert_eq!(digest.excluded_sensitive_count, 9);

        // Canonical origin emitted without path, query, fragment, userinfo, or default port.
        assert_eq!(digest.items[0].origin, "https://docs.example.com");
        assert!(!digest.items[0].title.contains('\u{202E}'));
        assert!(!digest.items[0].title.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(digest.items[0].title.contains("Bearer [REDACTED]"));

        let ocr0 = digest.items[0].scrubbed_ocr_snippet.as_deref().unwrap();
        assert!(!ocr0.contains("sk-proj-abcdef1234567890"));
        assert!(!ocr0.contains("4532-0151-1283-0366"));
        assert!(!ocr0.contains("ghp_1234567890abcdef"));
        assert!(!ocr0.contains("xoxb-12345678-abcdef"));
        assert!(ocr0.contains("[REDACTED]"));

        assert_eq!(digest.items[1].origin, "https://safe.example.org");
        assert!(!digest.items[1].title.contains("user:pw123"));
        assert!(!digest.items[1].title.contains("abc999"));
        let ocr1 = digest.items[1].scrubbed_ocr_snippet.as_deref().unwrap();
        assert!(!ocr1.contains("MIIEvQIBADAN"));
        assert!(ocr1.contains("[REDACTED]"));
        assert!(ocr1.contains("정상 텍스트"));

        // Draft wraps untrusted content safely with XML escaping.
        assert!(digest.editable_prompt_draft.starts_with("<untrusted_activity_digest>\n"));
        assert!(digest.editable_prompt_draft.ends_with("\n</untrusted_activity_digest>"));
        assert!(digest.editable_prompt_draft.contains("&lt;/untrusted_activity_digest&gt;"));
        assert!(digest.editable_prompt_draft.contains("&amp;"));
        assert!(!digest.editable_prompt_draft.contains("<script>"));
    }

    #[test]
    fn sensitive_path_segments_excluded_case_insensitively_and_percent_decoded() {
        let sensitive_paths = [
            "/vault.html",
            "/VAULT.HTML",
            "/%76ault.html",
            "/payment",
            "/checkout",
            "/login",
            "/signin",
            "/oauth/authorize",
            "/auth/callback",
            "/sso/login",
            "/mfa/verify",
            "/2fa",
            "/totp",
            "/password/reset",
            "/reset-password",
            "/billing/invoices",
            "/card/add",
            "/bank/transfer",
        ];

        for p in sensitive_paths {
            assert!(is_sensitive_path(p), "expected sensitive path: {p}");
        }
        assert!(!is_sensitive_path("/articles/rust-guide"));
        assert!(!is_sensitive_path("/author/profile"));
        assert!(!is_sensitive_path("/shop/cardigan"));
    }

    #[test]
    fn ocr_default_off_clamps_max_items_and_truncates_utf8_boundaries() {
        let long_korean = "가".repeat(900);
        let samples: Vec<ActivitySample> = (0..40)
            .map(|i| {
                sample(
                    &format!("id-{i}"),
                    &format!("https://site{i}.example.com:8443/read"),
                    None,
                    &long_korean,
                    false,
                    Some(&long_korean),
                )
            })
            .collect();

        // Default include_ocr is false; max_items 0 clamps to 1; 999 clamps to 32.
        let one = ActivityDigestBuilder::new().max_items(0).build(&samples, 100);
        assert_eq!(one.included_count, 1);
        assert_eq!(one.items[0].origin, "https://site0.example.com:8443");
        assert!(one.items[0].scrubbed_ocr_snippet.is_none());

        let capped = ActivityDigestBuilder::new()
            .include_ocr(true)
            .max_items(999)
            .build(&samples, 100);
        assert_eq!(capped.included_count, MAX_DIGEST_ITEMS);
        assert_eq!(
            capped.items[0].scrubbed_ocr_snippet.as_deref().unwrap().chars().count(),
            MAX_OCR_SNIPPET_CHARS
        );
        assert!(capped.editable_prompt_draft.chars().count() <= MAX_DRAFT_PROMPT_CHARS);
        assert!(capped.editable_prompt_draft.starts_with(OPEN_TAG));
        assert!(capped.editable_prompt_draft.ends_with(CLOSE_TAG));
    }

    #[test]
    fn host_service_build_digest_reads_trusted_store_and_excludes_loopback_domains() {
        let id = uuid::Uuid::new_v4();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("context-activity-digest-tests")
            .join(id.to_string());
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("naru").join("context-activity.json");
        let today = crate::context_activity::utc_day();
        let stored = crate::context_activity::Stored {
            domains: std::collections::BTreeSet::from([
                "docs.example.com".to_string(),
                "localhost".to_string(),
                "127.0.0.1".to_string(),
            ]),
            days: vec![crate::context_activity::Day {
                day: today,
                entries: vec![
                    crate::context_activity::Entry {
                        kind: crate::context_activity::Kind::Domain,
                        name: "127.0.0.1".to_string(),
                        count: 4,
                    },
                    crate::context_activity::Entry {
                        kind: crate::context_activity::Kind::Domain,
                        name: "docs.example.com".to_string(),
                        count: 2,
                    },
                    crate::context_activity::Entry {
                        kind: crate::context_activity::Kind::Domain,
                        name: "localhost".to_string(),
                        count: 5,
                    },
                ],
            }],
            ..crate::context_activity::Stored::default()
        };
        crate::context_activity::save(&path, &stored).unwrap();

        let owner = format!("Global\\Naru.ContextActivity.DigestTest.{id}");
        let service = crate::context_activity::open_named(&root, &owner);
        let digest = service.build_digest(false, 10, &[]);
        assert_eq!(digest.included_count, 1);
        assert_eq!(digest.excluded_sensitive_count, 2);
        assert_eq!(digest.items[0].origin, "https://docs.example.com");

        let from_disk = crate::context_activity::read_host_activity_samples(&root);
        assert_eq!(from_disk.len(), 3);

        drop(service);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn redact_luhn_pans_catches_cards_followed_by_cvv_or_expiry_and_skips_long_ids() {
        let with_cvv = "Card: 4532 0151 1283 0366 123";
        let scrubbed_cvv = redact_luhn_pans(with_cvv);
        assert!(
            !scrubbed_cvv.contains("4532") && scrubbed_cvv.starts_with("Card: [REDACTED]"),
            "PAN+CVV leaked: {scrubbed_cvv}"
        );

        let with_year = "Card: 4532 0151 1283 0366 2028";
        let scrubbed_year = redact_luhn_pans(with_year);
        assert!(
            !scrubbed_year.contains("4532") && scrubbed_year.starts_with("Card: [REDACTED]"),
            "PAN+year leaked: {scrubbed_year}"
        );

        // Unbroken 20-digit tracking number without separator must NOT match partial prefix.
        let solid_20 = "Tracking: 45320151128303661234";
        assert_eq!(redact_luhn_pans(solid_20), solid_20);
    }

    #[test]
    fn trusted_app_sources_require_include_ocr_and_reject_browsers_paths_and_private() {
        let samples = vec![
            sample(
                "app-ok",
                "app://Notepad.EXE",
                None,
                "notes.txt - Notepad",
                false,
                Some("Reviewing token sk-proj-1234567890abcdef and notes"),
            ),
            sample(
                "app-space",
                "app://My Editor.exe",
                None,
                "main.rs",
                false,
                Some("fn main() {}"),
            ),
            sample(
                "app-browser-chrome",
                "app://chrome.exe",
                None,
                "Chrome",
                false,
                Some("must never pass"),
            ),
            sample(
                "app-browser-naru",
                "app://naru-cef.exe",
                None,
                "Naru",
                false,
                Some("must never pass"),
            ),
            sample(
                "app-bad-path",
                "app://notepad.exe/vault.html",
                None,
                "Path injection",
                false,
                Some("must never pass"),
            ),
            sample(
                "app-sensitive-hint",
                "app://notepad.exe",
                Some("/login"),
                "Sensitive hint",
                false,
                Some("must never pass"),
            ),
            sample(
                "app-private",
                "app://notepad.exe",
                None,
                "Private",
                true,
                Some("must never pass"),
            ),
            sample(
                "file-blocked",
                "file:///C:/secrets.txt",
                None,
                "Local File",
                false,
                Some("must never pass"),
            ),
            sample(
                "ext-blocked",
                "chrome-extension://abcdefghijklmnop/vault.html",
                None,
                "Ext",
                false,
                Some("must never pass"),
            ),
            sample(
                "loopback-blocked",
                "http://127.0.0.1:8080/dashboard",
                None,
                "Loopback",
                false,
                Some("must never pass"),
            ),
        ];

        // When include_ocr == false, app:// sources are excluded alongside sensitive schemes.
        let digest_off = ActivityDigestBuilder::new()
            .include_ocr(false)
            .build(&samples, 1_730_000_999);
        assert_eq!(digest_off.included_count, 0);
        assert_eq!(digest_off.excluded_private_count, 1);
        assert_eq!(digest_off.excluded_sensitive_count, 9);

        // When include_ocr == true, only allowed_app & !blocked_app app:// sources are allowed.
        let digest_on = ActivityDigestBuilder::new()
            .include_ocr(true)
            .exclude_origin("app://my editor.exe")
            .build(&samples, 1_730_000_999);
        assert_eq!(digest_on.included_count, 1);
        assert_eq!(digest_on.excluded_private_count, 1);
        assert_eq!(digest_on.excluded_sensitive_count, 8);
        assert_eq!(digest_on.items[0].origin, "app://notepad.exe");
        let ocr = digest_on.items[0].scrubbed_ocr_snippet.as_deref().unwrap();
        assert!(!ocr.contains("sk-proj-1234567890abcdef"));
        assert!(ocr.contains("[REDACTED]"));
    }
}
