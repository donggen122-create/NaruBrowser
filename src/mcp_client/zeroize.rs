//! Volatile memory zeroization, constant-time byte comparison and secret
//! redaction for MCP credentials, OAuth tokens and server secret values
//! (`CODE_REVIEW.md` D-6).

use std::sync::atomic::{compiler_fence, Ordering};

const MASK: &str = "[가림]";
const MIN_LITERAL_BYTES: usize = 4;
const MIN_PATTERN_SUFFIX_CHARS: usize = 8;

/// Overwrites every byte in `buf` with `0` using `write_volatile` followed by
/// a `SeqCst` compiler fence so the store cannot be elided as a dead store.
pub fn wipe_slice(buf: &mut [u8]) {
    for byte in buf.iter_mut() {
        // SAFETY: `byte` is a valid aligned mutable reference within `buf`.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

fn wipe_vec(vec: &mut Vec<u8>) {
    wipe_slice(vec.as_mut_slice());
    for uninit in vec.spare_capacity_mut() {
        // SAFETY: `MaybeUninit<u8>` has the layout of `u8`; volatile write of 0 initializes it.
        unsafe { std::ptr::write_volatile(uninit.as_mut_ptr(), 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Overwrites a `String`'s initialized bytes and spare capacity with `0`
/// followed by a `SeqCst` compiler fence, then clears its length.
pub(super) fn wipe_string(text: &mut String) {
    // SAFETY: `0x00` bytes are valid UTF-8 and we immediately clear `text`.
    unsafe {
        wipe_vec(text.as_mut_vec());
    }
    text.clear();
}

/// Recursively overwrites all `String` keys and string values inside a JSON
/// `Value` (including spare capacity) with `0`.
pub(super) fn wipe_json_value(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(text) => wipe_string(text),
        serde_json::Value::Array(items) => {
            for item in items.iter_mut() {
                wipe_json_value(item);
            }
            items.clear();
        }
        serde_json::Value::Object(map) => wipe_json_map(map),
        _ => {}
    }
}

/// Recursively overwrites all `String` keys and string values inside a JSON
/// object `Map` (including spare capacity) with `0`.
pub(super) fn wipe_json_map(map: &mut serde_json::Map<String, serde_json::Value>) {
    let entries = std::mem::take(map);
    for (mut key, mut value) in entries {
        wipe_string(&mut key);
        wipe_json_value(&mut value);
    }
}

/// Constant-time equality over two byte slices without external crates.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        let _ = std::hint::black_box((a.len(), b.len()));
        return false;
    }
    let mut diff = 0u8;
    for (&lhs, &rhs) in a.iter().zip(b.iter()) {
        diff |= std::hint::black_box(lhs ^ rhs);
    }
    std::hint::black_box(diff) == 0
}

/// Heap byte buffer whose contents and spare capacity are overwritten with
/// zeros on drop.
#[derive(Default)]
pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Clone for SecretBytes {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl std::fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        wipe_vec(&mut self.0);
    }
}

/// UTF-8 string whose backing buffer and spare capacity are overwritten with
/// zeros on drop and whose `Debug` output is always `"[REDACTED]"`.
#[derive(Clone, Default)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(text: String) -> Self {
        Self(text)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl PartialEq for SecretString {
    fn eq(&self, other: &Self) -> bool {
        constant_time_eq(self.0.as_bytes(), other.0.as_bytes())
    }
}

impl Eq for SecretString {}

impl From<&str> for SecretString {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        wipe_string(&mut self.0);
    }
}

/// Redacts explicit server secret values alongside common credential prefixes
/// (`Bearer `, `Basic `, `sk-`, `ghp_`, `github_pat_`, `xoxb-`, `glpat-`, etc.).
/// Backing secret literals are stored in [`SecretString`]s so they are
/// volatile-zeroized on drop and never exposed via `Debug`.
pub struct SecretRedactor {
    literals: Vec<SecretString>,
}

impl std::fmt::Debug for SecretRedactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretRedactor")
            .field("literal_count", &self.literals.len())
            .finish()
    }
}

impl SecretRedactor {
    pub fn new(secrets: Vec<String>) -> Self {
        let mut raw_literals: Vec<String> = Vec::new();
        for mut secret in secrets {
            if secret.len() >= MIN_LITERAL_BYTES {
                raw_literals.push(secret);
            } else {
                wipe_string(&mut secret);
            }
        }
        raw_literals.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        // Wipe duplicate secret buffers before dropping them.
        let mut deduped: Vec<SecretString> = Vec::with_capacity(raw_literals.len());
        for mut candidate in raw_literals {
            if deduped
                .last()
                .is_some_and(|prev| prev.expose() == candidate.as_str())
            {
                wipe_string(&mut candidate);
            } else {
                deduped.push(SecretString::new(candidate));
            }
        }
        Self { literals: deduped }
    }

    pub fn redact(&self, input: &str) -> String {
        let mut out = input.to_owned();
        for literal in &self.literals {
            out = out.replace(literal.expose(), MASK);
        }
        out = redact_auth_schemes(&out);
        redact_token_prefixes(&out)
    }
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '/' | '=')
}

fn is_identifier_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

fn redact_auth_schemes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        let matched_scheme = ["Bearer ", "bearer ", "BEARER ", "Basic ", "basic ", "BASIC "]
            .into_iter()
            .find(|scheme| rest.starts_with(scheme));
        let Some(scheme) = matched_scheme else {
            let mut chars = rest.chars();
            if let Some(ch) = chars.next() {
                out.push(ch);
                rest = chars.as_str();
            } else {
                break;
            }
            continue;
        };
        let after_scheme = &rest[scheme.len()..];
        let trimmed = after_scheme.trim_start_matches(' ');
        let token_len: usize = trimmed
            .chars()
            .take_while(|&c| is_token_char(c))
            .map(char::len_utf8)
            .sum();
        if token_len >= MIN_PATTERN_SUFFIX_CHARS {
            out.push_str(scheme.trim_end());
            out.push(' ');
            out.push_str(MASK);
            rest = &trimmed[token_len..];
        } else {
            out.push_str(scheme);
            rest = after_scheme;
        }
    }
    out
}

fn redact_token_prefixes(input: &str) -> String {
    const PREFIXES: [&str; 9] = [
        "github_pat_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "xoxb-",
        "xoxp-",
        "glpat-",
        "sk-",
    ];
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    let mut prev_token_char = false;
    while !rest.is_empty() {
        let matched = if !prev_token_char {
            PREFIXES.into_iter().find(|prefix| rest.starts_with(prefix))
        } else {
            None
        };
        if let Some(prefix) = matched {
            let suffix = &rest[prefix.len()..];
            let suffix_chars = suffix.chars().take_while(|&c| is_token_char(c)).count();
            let suffix_bytes: usize = suffix
                .chars()
                .take_while(|&c| is_token_char(c))
                .map(char::len_utf8)
                .sum();
            if suffix_chars >= MIN_PATTERN_SUFFIX_CHARS {
                out.push_str(MASK);
                rest = &suffix[suffix_bytes..];
                prev_token_char = false;
                continue;
            }
        }
        let mut chars = rest.chars();
        if let Some(ch) = chars.next() {
            prev_token_char = is_identifier_char(ch);
            out.push(ch);
            rest = chars.as_str();
        } else {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wipe_slice_and_wipe_vec_zeroize_initialized_and_spare_capacity() {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(b"super-secret-oauth-refresh-token-123456");
        // Write non-zero bytes into spare capacity before shrinking/clearing to
        // verify spare capacity is scrubbed as well.
        buf.extend_from_slice(b"-tail-in-spare-capacity");
        buf.truncate(39);
        wipe_vec(&mut buf);
        assert!(buf.iter().all(|&b| b == 0));
        // SAFETY: `wipe_vec` just initialized every byte in `0..buf.capacity()` with `0`.
        let whole = unsafe { std::slice::from_raw_parts(buf.as_ptr(), buf.capacity()) };
        assert!(whole.iter().all(|&b| b == 0));

        let bytes = SecretBytes::new(b"secret-dpapi-plaintext".to_vec());
        assert_eq!(bytes.len(), 22);
        assert!(!bytes.is_empty());
        assert_eq!(format!("{bytes:?}"), "[REDACTED]");

        let secret = SecretString::from("my-client-secret-value");
        assert!(!secret.is_empty());
        assert_eq!(secret.expose(), "my-client-secret-value");
        assert_eq!(format!("{secret:?}"), "[REDACTED]");
    }

    #[test]
    fn constant_time_eq_compares_lengths_and_every_byte_position() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(
            b"0123456789abcdef0123456789abcdef",
            b"0123456789abcdef0123456789abcdef"
        ));
        assert!(!constant_time_eq(b"short", b"longer"));
        assert!(!constant_time_eq(
            b"X123456789abcdef0123456789abcdef",
            b"0123456789abcdef0123456789abcdef"
        ));
        assert!(!constant_time_eq(
            b"0123456789abcdeX0123456789abcdef",
            b"0123456789abcdef0123456789abcdef"
        ));
        assert!(!constant_time_eq(
            b"0123456789abcdef0123456789abcdeX",
            b"0123456789abcdef0123456789abcdef"
        ));
    }

    #[test]
    fn secret_redactor_masks_literals_longest_first_and_known_token_patterns() {
        let redactor = SecretRedactor::new(vec![
            "abc".into(), // < 4 bytes: ignored so ordinary words survive
            "hunter2".into(),
            "hunter2-extended".into(),
        ]);
        let input = "literal=hunter2-extended short=hunter2 keep=abc \
                     hdr=Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9 \
                     key1=sk-proj-1234567890abcdef \
                     key2=ghp_1234567890abcdefghij \
                     key3=xoxb-1234567890-abcdef";
        let masked = redactor.redact(input);
        assert_eq!(
            masked,
            "literal=[가림] short=[가림] keep=abc \
             hdr=Bearer [가림] \
             key1=[가림] \
             key2=[가림] \
             key3=[가림]"
        );
        let debug_repr = format!("{redactor:?}");
        assert!(debug_repr.contains("literal_count: 2"), "{debug_repr}");
        assert!(!debug_repr.contains("hunter2"), "{debug_repr}");
    }
}
