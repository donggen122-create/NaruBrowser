//! Pure-Rust, zero-new-crate, two-phase Vault password manager importer.
//!
//! Supports:
//! - Bitwarden unencrypted JSON (`ImportFormat::BitwardenJson`)
//! - Bitwarden CSV (`ImportFormat::BitwardenCsv`)
//! - 1Password CSV (`ImportFormat::OnePasswordCsv`)
//! - Chrome / Edge / Firefox browser CSV (`ImportFormat::BrowserCsv`)
//!
//! Security guarantees:
//! - All intermediate CSV/JSON string and byte buffers are wrapped in volatile-zeroizing
//!   `Drop` guards so plaintext credentials are scrubbed on BOTH `Ok` and `Err` paths.
//! - Companion TOTP entries (`"{name} (TOTP)"`) decrement `remaining_slots` separately so
//!   total Vault entries never exceed `MAX_NAMES` (`32`).
//! - `StagedImportEntry` and `StagedImportBatch` never implement `Serialize` and redact
//!   secrets in `Debug`.

use super::{
    health::{
        canonicalize_binding_origin, is_bidi_or_format_char, sanitize_username_label,
        OriginBinding, VaultOriginsStore, MAX_USERNAME_LABEL_CHARS,
    },
    lock::VaultDek,
    name as validate_entry_name, seal_with_dek, totp, wipe, Secret, MAX_NAMES, MAX_NAME_CHARS,
    MAX_VALUE_BYTES,
};
use rand::{rngs::OsRng, TryRngCore};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fmt,
    fs::File,
    io::Read,
    path::Path,
    sync::atomic::{compiler_fence, Ordering},
    time::{Duration, Instant},
};
use url::Url;

pub const MAX_IMPORT_FILE_BYTES: usize = 2 * 1024 * 1024; // 2 MiB hard cap
pub const MAX_IMPORT_ROWS: usize = 256;
pub const MAX_CSV_FIELD_BYTES: usize = 8 * 1024;
pub const MAX_CSV_COLS: usize = 32;
pub const STAGED_IMPORT_TTL: Duration = Duration::from_secs(300);

const TOTP_SUFFIX: &str = " (TOTP)";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportFormat {
    BitwardenJson,
    BitwardenCsv,
    #[serde(rename = "onepassword_csv", alias = "one_password_csv")]
    OnePasswordCsv,
    BrowserCsv,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportRowStatus {
    Ready,
    Duplicate,
    Invalid,
    OverLimit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreviewRow {
    pub index: usize,
    pub name: String,
    pub origin: Option<String>,
    pub username_label: Option<String>,
    pub has_totp: bool,
    pub status: ImportRowStatus,
    pub reason_code: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreviewSummary {
    pub total: usize,
    pub ready: usize,
    pub duplicate: usize,
    pub invalid: usize,
    pub over_limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreviewResponse {
    pub import_token: String,
    pub format: ImportFormat,
    pub summary: ImportPreviewSummary,
    pub rows: Vec<ImportPreviewRow>,
}

/// Host-only staged entry. Contains zeroizing `Secret` buffers and NEVER implements `Serialize`.
pub struct StagedImportEntry {
    pub name: String,
    pub password_utf16le: Secret,
    pub origin: Option<String>,
    pub username_label: Option<String>,
    pub totp_name: Option<String>,
    pub totp_utf16le: Option<Secret>,
    pub origin_only_repair: bool,
}

impl fmt::Debug for StagedImportEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StagedImportEntry")
            .field("name", &self.name)
            .field("password_utf16le", &"[REDACTED]")
            .field("origin", &self.origin)
            .field("username_label", &self.username_label)
            .field("totp_name", &self.totp_name)
            .field(
                "totp_utf16le",
                &self.totp_utf16le.as_ref().map(|_| "[REDACTED]"),
            )
            .field("origin_only_repair", &self.origin_only_repair)
            .finish()
    }
}

/// Ephemeral host-side staging record wiped on Drop, commit, expiry, or `lock_now()`.
pub struct StagedImportBatch {
    pub token: String,
    pub format: ImportFormat,
    pub lock_epoch: u64,
    pub created_at: Instant,
    pub entries: Vec<StagedImportEntry>,
    pub summary: ImportPreviewSummary,
}

impl StagedImportBatch {
    pub fn is_expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.created_at) >= STAGED_IMPORT_TTL
    }
}

impl fmt::Debug for StagedImportBatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StagedImportBatch")
            .field("token", &"[REDACTED]")
            .field("format", &self.format)
            .field("lock_epoch", &self.lock_epoch)
            .field("entry_count", &self.entries.len())
            .field("summary", &self.summary)
            .finish()
    }
}

impl Drop for StagedImportBatch {
    fn drop(&mut self) {
        self.entries.clear();
        // SAFETY: clearing all bytes to 0 keeps valid UTF-8 (NULs) before String deallocates.
        let token_bytes = unsafe { self.token.as_mut_vec() };
        wipe_vec_bytes(token_bytes);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportCommitOutcome {
    pub imported: usize,
    pub totp_imported: usize,
    pub skipped_duplicates: usize,
    pub invalid: usize,
    pub over_limit: usize,
    #[serde(default)]
    pub origins_repaired: usize,
}

fn wipe_vec_bytes(buf: &mut Vec<u8>) {
    wipe(buf.as_mut_slice());
    for uninit in buf.spare_capacity_mut() {
        unsafe { std::ptr::write_volatile(uninit.as_mut_ptr(), 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Volatile-zeroizing UTF-8 string guard wiped on BOTH `Ok` and `Err` unwind/return paths.
struct ZeroizingString(String);

impl ZeroizingString {
    fn new() -> Self {
        Self(String::new())
    }

    fn with_capacity(cap: usize) -> Self {
        Self(String::with_capacity(cap))
    }

    fn as_str(&self) -> &str {
        self.0.as_str()
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn push(&mut self, ch: char) {
        self.0.push(ch);
    }

    fn push_str(&mut self, s: &str) {
        self.0.push_str(s);
    }
}

impl Default for ZeroizingString {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for ZeroizingString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ZeroizingString([REDACTED])")
    }
}

impl Drop for ZeroizingString {
    fn drop(&mut self) {
        let bytes = unsafe { self.0.as_mut_vec() };
        wipe_vec_bytes(bytes);
    }
}

impl<'de> Deserialize<'de> for ZeroizingString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        String::deserialize(deserializer).map(ZeroizingString)
    }
}

/// Volatile-zeroizing raw byte buffer guard.
struct ZeroizingBytes(Vec<u8>);

impl ZeroizingBytes {
    fn from_slice(src: &[u8]) -> Self {
        let mut buf = Vec::with_capacity(src.len());
        buf.extend_from_slice(src);
        Self(buf)
    }

    fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        wipe_vec_bytes(&mut self.0);
    }
}

/// Container for parsed RFC 4180 CSV rows whose every cell is a `ZeroizingString`.
struct ZeroizingCsvTable(Vec<Vec<ZeroizingString>>);

impl Drop for ZeroizingCsvTable {
    fn drop(&mut self) {
        self.0.clear();
    }
}

struct RawImportCandidate {
    name: ZeroizingString,
    origin: ZeroizingString,
    username: ZeroizingString,
    password: ZeroizingString,
    totp: ZeroizingString,
}

impl RawImportCandidate {
    fn new() -> Self {
        Self {
            name: ZeroizingString::new(),
            origin: ZeroizingString::new(),
            username: ZeroizingString::new(),
            password: ZeroizingString::new(),
            totp: ZeroizingString::new(),
        }
    }
}

#[derive(Deserialize)]
struct BitwardenExport {
    #[serde(default)]
    encrypted: Option<bool>,
    #[serde(default)]
    items: Vec<BitwardenItem>,
}

#[derive(Deserialize)]
struct BitwardenItem {
    #[serde(rename = "type", default)]
    item_type: Option<u8>,
    #[serde(default)]
    name: Option<ZeroizingString>,
    #[serde(default)]
    login: Option<BitwardenLogin>,
}

#[derive(Deserialize)]
struct BitwardenLogin {
    #[serde(default)]
    username: Option<ZeroizingString>,
    #[serde(default)]
    password: Option<ZeroizingString>,
    #[serde(default)]
    totp: Option<ZeroizingString>,
    #[serde(default)]
    uris: Vec<BitwardenUri>,
}

#[derive(Deserialize)]
struct BitwardenUri {
    #[serde(default)]
    uri: Option<ZeroizingString>,
}

/// Escapes leading spreadsheet formula prefixes (`=`, `+`, `-`, `@`, `\t`, `\r`) if CSV
/// serialization is ever displayed or exported. (`.naru-vault` encrypted export remains
/// the sole Vault export format.)
pub fn escape_csv_formula(value: &str) -> String {
    match value.chars().next() {
        Some('=' | '+' | '-' | '@' | '\t' | '\r') => format!("'{value}"),
        _ => value.to_owned(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CsvState {
    FieldStart,
    Unquoted,
    Quoted,
    QuoteInQuoted,
}

fn push_csv_field(row: &mut Vec<ZeroizingString>, field: &mut ZeroizingString) -> Result<(), String> {
    if row.len() >= MAX_CSV_COLS {
        return Err("CSV 열 개수가 허용 한도(32개)를 넘었습니다.".into());
    }
    let finished = std::mem::take(field);
    row.push(finished);
    Ok(())
}

fn push_csv_row(
    rows: &mut Vec<Vec<ZeroizingString>>,
    row: &mut Vec<ZeroizingString>,
) -> Result<(), String> {
    if rows.len() > MAX_IMPORT_ROWS {
        return Err("가져오기 행 수가 허용 한도(256개)를 넘었습니다.".into());
    }
    let finished = std::mem::take(row);
    rows.push(finished);
    Ok(())
}

/// Strict RFC 4180 CSV parser storing every field inside a volatile-zeroizing `ZeroizingString`.
fn parse_rfc4180_csv(input: &str) -> Result<ZeroizingCsvTable, String> {
    let trimmed_bom = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let mut rows = ZeroizingCsvTable(Vec::new());
    let mut row: Vec<ZeroizingString> = Vec::new();
    let mut field = ZeroizingString::with_capacity(256);
    let mut state = CsvState::FieldStart;

    let mut chars = trimmed_bom.chars().peekable();
    while let Some(ch) = chars.next() {
        match state {
            CsvState::FieldStart => match ch {
                '"' => state = CsvState::Quoted,
                ',' => {
                    push_csv_field(&mut row, &mut field)?;
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        let _ = chars.next();
                    }
                    if !row.is_empty() || !field.is_empty() {
                        push_csv_field(&mut row, &mut field)?;
                        push_csv_row(&mut rows.0, &mut row)?;
                    }
                }
                '\n' => {
                    if !row.is_empty() || !field.is_empty() {
                        push_csv_field(&mut row, &mut field)?;
                        push_csv_row(&mut rows.0, &mut row)?;
                    }
                }
                other => {
                    if field.len() + other.len_utf8() > MAX_CSV_FIELD_BYTES {
                        return Err("CSV 필드 크기가 허용 한도를 넘었습니다.".into());
                    }
                    field.push(other);
                    state = CsvState::Unquoted;
                }
            },
            CsvState::Unquoted => match ch {
                ',' => {
                    push_csv_field(&mut row, &mut field)?;
                    state = CsvState::FieldStart;
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        let _ = chars.next();
                    }
                    push_csv_field(&mut row, &mut field)?;
                    push_csv_row(&mut rows.0, &mut row)?;
                    state = CsvState::FieldStart;
                }
                '\n' => {
                    push_csv_field(&mut row, &mut field)?;
                    push_csv_row(&mut rows.0, &mut row)?;
                    state = CsvState::FieldStart;
                }
                '"' => {
                    return Err("CSV 따옴표 형식이 올바르지 않습니다.".into());
                }
                other => {
                    if field.len() + other.len_utf8() > MAX_CSV_FIELD_BYTES {
                        return Err("CSV 필드 크기가 허용 한도를 넘었습니다.".into());
                    }
                    field.push(other);
                }
            },
            CsvState::Quoted => match ch {
                '"' => state = CsvState::QuoteInQuoted,
                other => {
                    if field.len() + other.len_utf8() > MAX_CSV_FIELD_BYTES {
                        return Err("CSV 필드 크기가 허용 한도를 넘었습니다.".into());
                    }
                    field.push(other);
                }
            },
            CsvState::QuoteInQuoted => match ch {
                '"' => {
                    if field.len() + 1 > MAX_CSV_FIELD_BYTES {
                        return Err("CSV 필드 크기가 허용 한도를 넘었습니다.".into());
                    }
                    field.push('"');
                    state = CsvState::Quoted;
                }
                ',' => {
                    push_csv_field(&mut row, &mut field)?;
                    state = CsvState::FieldStart;
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        let _ = chars.next();
                    }
                    push_csv_field(&mut row, &mut field)?;
                    push_csv_row(&mut rows.0, &mut row)?;
                    state = CsvState::FieldStart;
                }
                '\n' => {
                    push_csv_field(&mut row, &mut field)?;
                    push_csv_row(&mut rows.0, &mut row)?;
                    state = CsvState::FieldStart;
                }
                _ => {
                    return Err("CSV 닫는 따옴표 뒤에 허용되지 않은 문자가 있습니다.".into());
                }
            },
        }
    }

    match state {
        CsvState::Quoted => {
            return Err("CSV 파일에 닫히지 않은 따옴표가 있습니다.".into());
        }
        CsvState::FieldStart => {
            if !row.is_empty() {
                push_csv_field(&mut row, &mut field)?;
                push_csv_row(&mut rows.0, &mut row)?;
            }
        }
        CsvState::Unquoted | CsvState::QuoteInQuoted => {
            push_csv_field(&mut row, &mut field)?;
            push_csv_row(&mut rows.0, &mut row)?;
        }
    }

    Ok(rows)
}

fn find_header_col(headers: &[String], aliases: &[&str]) -> Option<usize> {
    headers
        .iter()
        .position(|h| aliases.iter().any(|alias| h == alias))
}

fn copy_cell(row: &[ZeroizingString], idx: Option<usize>) -> ZeroizingString {
    let mut out = ZeroizingString::new();
    if let Some(col) = idx {
        if let Some(cell) = row.get(col) {
            out.push_str(cell.as_str());
        }
    }
    out
}

fn extract_bitwarden_json(raw: &ZeroizingBytes) -> Result<Vec<RawImportCandidate>, String> {
    let parsed: BitwardenExport = serde_json::from_slice(raw.as_slice())
        .map_err(|_| "Bitwarden JSON 형식을 읽을 수 없습니다.".to_owned())?;
    if parsed.encrypted == Some(true) {
        return Err(
            "암호화된 Bitwarden JSON 파일은 지원하지 않습니다. 암호화되지 않은 JSON 내보내기를 선택해 주세요."
                .into(),
        );
    }
    if parsed.items.len() > MAX_IMPORT_ROWS {
        return Err("가져오기 항목 수가 허용 한도(256개)를 넘었습니다.".into());
    }

    let mut out = Vec::new();
    for item in parsed.items {
        if item.item_type != Some(1) {
            continue;
        }
        let mut candidate = RawImportCandidate::new();
        if let Some(name) = item.name {
            candidate.name = name;
        }
        if let Some(login) = item.login {
            if let Some(u) = login.username {
                candidate.username = u;
            }
            if let Some(p) = login.password {
                candidate.password = p;
            }
            if let Some(t) = login.totp {
                candidate.totp = t;
            }
            let mut fallback_uri: Option<ZeroizingString> = None;
            for uri_entry in login.uris {
                let Some(uri_val) = uri_entry.uri else {
                    continue;
                };
                let cleaned = strip_control_and_bidi(uri_val.as_str());
                if canonicalize_binding_origin(&cleaned).is_ok() {
                    candidate.origin = uri_val;
                    fallback_uri = None;
                    break;
                }
                if fallback_uri.is_none() && !cleaned.trim().is_empty() {
                    fallback_uri = Some(uri_val);
                }
            }
            if candidate.origin.is_empty() {
                if let Some(fb) = fallback_uri {
                    candidate.origin = fb;
                }
            }
        }
        out.push(candidate);
    }
    Ok(out)
}

fn extract_csv_candidates(
    raw: &ZeroizingBytes,
    format: ImportFormat,
) -> Result<Vec<RawImportCandidate>, String> {
    let text = std::str::from_utf8(raw.as_slice())
        .map_err(|_| "가져오기 파일이 올바른 UTF-8 텍스트가 아닙니다.".to_owned())?;
    let table = parse_rfc4180_csv(text)?;
    if table.0.is_empty() {
        return Err("CSV 파일에 헤더 행이 없습니다.".into());
    }

    let headers: Vec<String> = table.0[0]
        .iter()
        .map(|cell| strip_control_and_bidi(cell.as_str()).trim().to_ascii_lowercase())
        .collect();

    let (type_col, name_col, url_col, user_col, pass_col, totp_col) = match format {
        ImportFormat::BitwardenCsv => (
            find_header_col(&headers, &["type"]),
            find_header_col(&headers, &["name"]),
            find_header_col(&headers, &["login_uri", "uri", "url"]),
            find_header_col(&headers, &["login_username", "username"]),
            find_header_col(&headers, &["login_password", "password"]),
            find_header_col(&headers, &["login_totp", "totp"]),
        ),
        ImportFormat::OnePasswordCsv => (
            find_header_col(&headers, &["type"]),
            find_header_col(&headers, &["title", "name"]),
            find_header_col(&headers, &["url", "website", "urls", "login_uri"]),
            find_header_col(&headers, &["username", "user", "email", "login_username"]),
            find_header_col(&headers, &["password", "pass", "login_password"]),
            find_header_col(
                &headers,
                &[
                    "otpauth",
                    "one-time password",
                    "one-time password (totp)",
                    "totp",
                    "otp",
                    "2fa",
                    "two-factor",
                ],
            ),
        ),
        ImportFormat::BrowserCsv => (
            None,
            find_header_col(&headers, &["name", "title"]),
            find_header_col(&headers, &["url", "origin", "website"]),
            find_header_col(&headers, &["username", "user"]),
            find_header_col(&headers, &["password"]),
            find_header_col(&headers, &["totp", "otpauth"]),
        ),
        ImportFormat::BitwardenJson => {
            return Err("CSV 파서에 JSON 형식이 전달되었습니다.".into());
        }
    };

    if pass_col.is_none() {
        return Err("CSV 헤더에서 비밀번호(password) 열을 찾을 수 없습니다.".into());
    }

    let mut out = Vec::new();
    for row in table.0.iter().skip(1) {
        if row.iter().all(|cell| cell.as_str().trim().is_empty()) {
            continue;
        }
        if let Some(tc) = type_col {
            if let Some(kind_cell) = row.get(tc) {
                let kind = kind_cell.as_str().trim().to_ascii_lowercase();
                if !kind.is_empty() && kind != "login" {
                    continue;
                }
            }
        }
        let candidate = RawImportCandidate {
            name: copy_cell(row, name_col),
            origin: copy_cell(row, url_col),
            username: copy_cell(row, user_col),
            password: copy_cell(row, pass_col),
            totp: copy_cell(row, totp_col),
        };
        out.push(candidate);
    }
    Ok(out)
}

fn strip_control_and_bidi(raw: &str) -> String {
    raw.chars()
        .filter(|&ch| !ch.is_control() && !is_bidi_or_format_char(ch))
        .collect()
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

fn build_entry_name(raw_name: &str, canonical_origin: Option<&str>) -> Option<String> {
    let cleaned = strip_control_and_bidi(raw_name);
    let trimmed = cleaned.trim();
    let candidate = if !trimmed.is_empty() {
        truncate_chars(trimmed, MAX_NAME_CHARS)
    } else if let Some(origin) = canonical_origin {
        let host = Url::parse(origin)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_default();
        let cleaned_host = strip_control_and_bidi(&host);
        truncate_chars(cleaned_host.trim(), MAX_NAME_CHARS)
    } else {
        String::new()
    };
    let validated = validate_entry_name(&candidate).ok()?;
    Some(validated.to_owned())
}

pub(super) fn build_companion_totp_name(base_name: &str) -> Option<String> {
    let max_base_chars = MAX_NAME_CHARS.saturating_sub(TOTP_SUFFIX.chars().count());
    let base_trimmed = truncate_chars(base_name, max_base_chars);
    let candidate = format!("{}{TOTP_SUFFIX}", base_trimmed.trim_end());
    let validated = validate_entry_name(&candidate).ok()?;
    Some(validated.to_owned())
}

fn generate_import_token() -> Result<String, String> {
    let mut raw = [0u8; 16];
    OsRng
        .try_fill_bytes(&mut raw)
        .map_err(|_| "가져오기 토큰을 생성하지 못했습니다.".to_owned())?;
    let mut token = String::with_capacity(4 + 32);
    token.push_str("imp_");
    for byte in raw {
        use fmt::Write as _;
        let _ = write!(&mut token, "{byte:02x}");
    }
    wipe(&mut raw);
    Ok(token)
}

/// Phase 1: Parses and validates an unencrypted password manager export into a zero-plaintext
/// preview response and an ephemeral host-side `StagedImportBatch`.
///
/// All raw bytes and intermediate CSV/JSON string buffers are volatile-zeroized on both `Ok`
/// and `Err` paths.
pub fn parse_and_stage_import(
    raw_bytes: &[u8],
    format: ImportFormat,
    existing: &BTreeMap<String, String>,
    existing_origins: &VaultOriginsStore,
    lock_epoch: u64,
    now: Instant,
) -> Result<(ImportPreviewResponse, StagedImportBatch), String> {
    if raw_bytes.is_empty() {
        return Err("가져오기 파일이 비어 있습니다.".into());
    }
    if raw_bytes.len() > MAX_IMPORT_FILE_BYTES {
        return Err("가져오기 파일 크기가 2 MiB 허용 한도를 넘었습니다.".into());
    }

    let raw_guard = ZeroizingBytes::from_slice(raw_bytes);
    let raw_slice = raw_guard.as_slice();
    if raw_slice.starts_with(b"SQLite format 3\0")
        || (raw_slice.starts_with(b"v20") && std::str::from_utf8(raw_slice).is_err())
    {
        return Err(
            "보안상 암호화된 항목은 원본 브라우저의 공식 내보내기 기능을 이용해 주세요."
                .into(),
        );
    }
    let candidates = match format {
        ImportFormat::BitwardenJson => extract_bitwarden_json(&raw_guard)?,
        ImportFormat::BitwardenCsv
        | ImportFormat::OnePasswordCsv
        | ImportFormat::BrowserCsv => extract_csv_candidates(&raw_guard, format)?,
    };
    drop(raw_guard);

    let mut remaining_slots = MAX_NAMES.saturating_sub(existing.len());
    let mut staged_names: HashSet<String> = HashSet::new();
    let mut preview_rows: Vec<ImportPreviewRow> = Vec::with_capacity(candidates.len());
    let mut staged_entries: Vec<StagedImportEntry> = Vec::new();

    let mut ready = 0usize;
    let mut duplicate = 0usize;
    let mut invalid = 0usize;
    let mut over_limit = 0usize;

    for (index, candidate) in candidates.into_iter().enumerate() {
        let cleaned_origin_raw = strip_control_and_bidi(candidate.origin.as_str());
        let origin = if cleaned_origin_raw.trim().is_empty() {
            None
        } else {
            canonicalize_binding_origin(cleaned_origin_raw.trim()).ok()
        };

        let cleaned_user = strip_control_and_bidi(candidate.username.as_str());
        let truncated_user = truncate_chars(cleaned_user.trim(), MAX_USERNAME_LABEL_CHARS);
        let username_label = sanitize_username_label(Some(&truncated_user)).ok().flatten();

        let Some(entry_name) = build_entry_name(candidate.name.as_str(), origin.as_deref()) else {
            invalid += 1;
            preview_rows.push(ImportPreviewRow {
                index,
                name: String::new(),
                origin,
                username_label,
                has_totp: false,
                status: ImportRowStatus::Invalid,
                reason_code: Some("bad_name"),
            });
            continue;
        };

        let raw_totp = candidate.totp.as_str().trim();
        let has_raw_totp = !raw_totp.is_empty();
        let parsed_totp = if has_raw_totp {
            let totp_secret = Secret::from_utf16le_str(raw_totp);
            if totp_secret.as_bytes().len() <= MAX_VALUE_BYTES
                && totp::validate(totp_secret.as_bytes()).is_ok()
            {
                Some(totp_secret)
            } else {
                None
            }
        } else {
            None
        };

        let pw_str = candidate.password.as_str();
        if pw_str.is_empty() {
            invalid += 1;
            let reason = if has_raw_totp && parsed_totp.is_none() {
                "bad_totp"
            } else {
                "empty_password"
            };
            preview_rows.push(ImportPreviewRow {
                index,
                name: entry_name,
                origin,
                username_label,
                has_totp: false,
                status: ImportRowStatus::Invalid,
                reason_code: Some(reason),
            });
            continue;
        }
        if has_raw_totp && parsed_totp.is_none() {
            invalid += 1;
            preview_rows.push(ImportPreviewRow {
                index,
                name: entry_name,
                origin,
                username_label,
                has_totp: false,
                status: ImportRowStatus::Invalid,
                reason_code: Some("bad_totp"),
            });
            continue;
        }
        if pw_str
            .chars()
            .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
        {
            invalid += 1;
            preview_rows.push(ImportPreviewRow {
                index,
                name: entry_name,
                origin,
                username_label,
                has_totp: false,
                status: ImportRowStatus::Invalid,
                reason_code: Some("invalid_password_chars"),
            });
            continue;
        }

        let password_utf16le = Secret::from_utf16le_str(pw_str);
        if password_utf16le.as_bytes().len() > MAX_VALUE_BYTES {
            invalid += 1;
            preview_rows.push(ImportPreviewRow {
                index,
                name: entry_name,
                origin,
                username_label,
                has_totp: false,
                status: ImportRowStatus::Invalid,
                reason_code: Some("value_too_large"),
            });
            continue;
        }

        if staged_names.contains(&entry_name) {
            duplicate += 1;
            preview_rows.push(ImportPreviewRow {
                index,
                name: entry_name,
                origin,
                username_label,
                has_totp: false,
                status: ImportRowStatus::Duplicate,
                reason_code: Some("duplicate_entry"),
            });
            continue;
        }

        if existing.contains_key(&entry_name) {
            let need_primary_origin =
                origin.is_some() && !existing_origins.bindings.contains_key(&entry_name);
            let companion_need_origin = match parsed_totp
                .as_ref()
                .and_then(|_| build_companion_totp_name(&entry_name))
            {
                Some(companion)
                    if origin.is_some()
                        && existing.contains_key(&companion)
                        && !staged_names.contains(&companion)
                        && !existing_origins.bindings.contains_key(&companion) =>
                {
                    Some(companion)
                }
                _ => None,
            };
            if need_primary_origin || companion_need_origin.is_some() {
                staged_names.insert(entry_name.clone());
                if let Some(ref comp) = companion_need_origin {
                    staged_names.insert(comp.clone());
                }
                let has_totp = companion_need_origin.is_some();
                ready += 1;
                preview_rows.push(ImportPreviewRow {
                    index,
                    name: entry_name.clone(),
                    origin: origin.clone(),
                    username_label: username_label.clone(),
                    has_totp,
                    status: ImportRowStatus::Ready,
                    reason_code: Some("origin_binding_recovery"),
                });
                staged_entries.push(StagedImportEntry {
                    name: entry_name,
                    password_utf16le: Secret::from_utf16le_str(""),
                    origin,
                    username_label,
                    totp_name: companion_need_origin,
                    totp_utf16le: None,
                    origin_only_repair: true,
                });
                continue;
            }
            duplicate += 1;
            preview_rows.push(ImportPreviewRow {
                index,
                name: entry_name,
                origin,
                username_label,
                has_totp: false,
                status: ImportRowStatus::Duplicate,
                reason_code: Some("duplicate_entry"),
            });
            continue;
        }

        let companion_plan = match parsed_totp {
            Some(totp_secret) => {
                let Some(companion) = build_companion_totp_name(&entry_name) else {
                    invalid += 1;
                    preview_rows.push(ImportPreviewRow {
                        index,
                        name: entry_name,
                        origin,
                        username_label,
                        has_totp: false,
                        status: ImportRowStatus::Invalid,
                        reason_code: Some("bad_totp"),
                    });
                    continue;
                };
                if existing.contains_key(&companion) || staged_names.contains(&companion) {
                    duplicate += 1;
                    preview_rows.push(ImportPreviewRow {
                        index,
                        name: entry_name,
                        origin,
                        username_label,
                        has_totp: false,
                        status: ImportRowStatus::Duplicate,
                        reason_code: Some("duplicate_entry"),
                    });
                    continue;
                }
                if remaining_slots < 2 {
                    over_limit += 1;
                    preview_rows.push(ImportPreviewRow {
                        index,
                        name: entry_name,
                        origin,
                        username_label,
                        has_totp: false,
                        status: ImportRowStatus::OverLimit,
                        reason_code: Some("vault_full"),
                    });
                    continue;
                }
                Some((companion, totp_secret))
            }
            None => None,
        };

        if remaining_slots == 0 {
            over_limit += 1;
            preview_rows.push(ImportPreviewRow {
                index,
                name: entry_name,
                origin,
                username_label,
                has_totp: false,
                status: ImportRowStatus::OverLimit,
                reason_code: Some("vault_full"),
            });
            continue;
        }

        // Consume 1 slot for the primary password entry.
        remaining_slots -= 1;
        staged_names.insert(entry_name.clone());

        // Consume a second slot atomically for the companion TOTP entry when present.
        let (totp_name, totp_utf16le) = if let Some((companion, totp_secret)) = companion_plan {
            remaining_slots -= 1;
            staged_names.insert(companion.clone());
            (Some(companion), Some(totp_secret))
        } else {
            (None, None)
        };

        let has_totp = totp_utf16le.is_some();
        ready += 1;
        preview_rows.push(ImportPreviewRow {
            index,
            name: entry_name.clone(),
            origin: origin.clone(),
            username_label: username_label.clone(),
            has_totp,
            status: ImportRowStatus::Ready,
            reason_code: None,
        });
        staged_entries.push(StagedImportEntry {
            name: entry_name,
            password_utf16le,
            origin,
            username_label,
            totp_name,
            totp_utf16le,
            origin_only_repair: false,
        });
    }

    let summary = ImportPreviewSummary {
        total: preview_rows.len(),
        ready,
        duplicate,
        invalid,
        over_limit,
    };
    let token = generate_import_token()?;
    let preview = ImportPreviewResponse {
        import_token: token.clone(),
        format,
        summary: summary.clone(),
        rows: preview_rows,
    };
    let batch = StagedImportBatch {
        token,
        format,
        lock_epoch,
        created_at: now,
        entries: staged_entries,
        summary,
    };
    Ok((preview, batch))
}

/// Phase 2: Atomically commits a staged import batch into `entries` and `origins`.
///
/// Re-checks duplicate names and `MAX_NAMES` (`32`) capacity against live Vault state,
/// seals every entry into cloned staging maps, swaps atomically only if every seal succeeds,
/// and consumes/drops `batch` to wipe all `Secret` buffers immediately.
pub fn commit_staged_import(
    batch: StagedImportBatch,
    entries: &mut BTreeMap<String, String>,
    origins: &mut VaultOriginsStore,
    dek: Option<&VaultDek>,
    now_unix: u64,
) -> Result<ImportCommitOutcome, String> {
    let mut next_entries = entries.clone();
    let mut next_origins = origins.clone();
    let mut remaining_slots = MAX_NAMES.saturating_sub(next_entries.len());

    let mut imported = 0usize;
    let mut totp_imported = 0usize;
    let mut skipped_duplicates = batch.summary.duplicate;
    let invalid = batch.summary.invalid;
    let mut over_limit = batch.summary.over_limit;
    let mut origins_repaired = 0usize;

    for staged in &batch.entries {
        if staged.origin_only_repair || next_entries.contains_key(&staged.name) {
            let mut repaired_any = false;
            if let Some(ref origin) = staged.origin {
                if next_entries.contains_key(&staged.name)
                    && !next_origins.bindings.contains_key(&staged.name)
                    && next_origins.bindings.len() < MAX_NAMES
                {
                    next_origins.bindings.insert(
                        staged.name.clone(),
                        OriginBinding {
                            origin: origin.clone(),
                            username_label: staged.username_label.clone(),
                            updated_at_unix: now_unix,
                        },
                    );
                    super::health::touch_entry_timestamp(&mut next_origins, &staged.name, now_unix)?;
                    origins_repaired += 1;
                    repaired_any = true;
                }
                if let Some(ref comp) = staged.totp_name {
                    if next_entries.contains_key(comp)
                        && !next_origins.bindings.contains_key(comp)
                        && next_origins.bindings.len() < MAX_NAMES
                    {
                        next_origins.bindings.insert(
                            comp.clone(),
                            OriginBinding {
                                origin: origin.clone(),
                                username_label: staged.username_label.clone(),
                                updated_at_unix: now_unix,
                            },
                        );
                        super::health::touch_entry_timestamp(&mut next_origins, comp, now_unix)?;
                        origins_repaired += 1;
                        repaired_any = true;
                    }
                }
            }
            if !repaired_any {
                skipped_duplicates += 1;
            }
            continue;
        }
        if remaining_slots == 0 {
            over_limit += 1;
            continue;
        }

        let sealed_pw = seal_with_dek(&staged.name, staged.password_utf16le.as_bytes(), false, dek)?;
        next_entries.insert(staged.name.clone(), sealed_pw);
        remaining_slots -= 1;
        imported += 1;

        if let Some(ref origin) = staged.origin {
            if next_origins.bindings.contains_key(&staged.name)
                || next_origins.bindings.len() < MAX_NAMES
            {
                next_origins.bindings.insert(
                    staged.name.clone(),
                    OriginBinding {
                        origin: origin.clone(),
                        username_label: staged.username_label.clone(),
                        updated_at_unix: now_unix,
                    },
                );
            }
        }
        super::health::touch_entry_timestamp(&mut next_origins, &staged.name, now_unix)?;

        if let (Some(ref totp_name), Some(ref totp_secret)) =
            (&staged.totp_name, &staged.totp_utf16le)
        {
            if !next_entries.contains_key(totp_name) && remaining_slots > 0 {
                let sealed_totp = seal_with_dek(totp_name, totp_secret.as_bytes(), true, dek)?;
                next_entries.insert(totp_name.clone(), sealed_totp);
                remaining_slots -= 1;
                totp_imported += 1;

                if let Some(ref origin) = staged.origin {
                    if next_origins.bindings.contains_key(totp_name)
                        || next_origins.bindings.len() < MAX_NAMES
                    {
                        next_origins.bindings.insert(
                            totp_name.clone(),
                            OriginBinding {
                                origin: origin.clone(),
                                username_label: staged.username_label.clone(),
                                updated_at_unix: now_unix,
                            },
                        );
                    }
                }
                super::health::touch_entry_timestamp(&mut next_origins, totp_name, now_unix)?;
            }
        }
    }

    // All seals succeeded; swap atomically and immediately drop batch to wipe Secrets.
    *entries = next_entries;
    *origins = next_origins;
    drop(batch);

    Ok(ImportCommitOutcome {
        imported,
        totp_imported,
        skipped_duplicates,
        invalid,
        over_limit,
        origins_repaired,
    })
}

/// Reads an external export file natively inside the host process into a zeroizing `Secret`,
/// enforcing regular-file, anti-reparse, anti-hardlink, and `MAX_IMPORT_FILE_BYTES` (2 MiB) caps.
pub fn read_import_file_bounded(path: &Path) -> Result<Secret, String> {
    #[cfg(windows)]
    let file = {
        use std::os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle},
        };
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{
                CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
                FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_READ, OPEN_EXISTING,
            },
        };

        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        if wide[..wide.len().saturating_sub(1)].contains(&0) {
            return Err("가져오기 파일 경로가 올바르지 않습니다.".into());
        }
        let handle = unsafe {
            CreateFileW(
                windows::core::PCWSTR(wide.as_ptr()),
                FILE_GENERIC_READ.0,
                FILE_SHARE_READ,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }
        .map_err(|_| "가져오기 파일을 열지 못했습니다.".to_owned())?;
        let file = unsafe { File::from_raw_handle(handle.0) };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(|_| "가져오기 파일 정보를 확인하지 못했습니다.".to_owned())?;
        if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            return Err("보안상 심볼릭 링크 파일에서는 가져올 수 없습니다.".into());
        }
        if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
            return Err("디렉터리는 가져오기 파일로 선택할 수 없습니다.".into());
        }
        if info.nNumberOfLinks != 1 {
            return Err("보안상 하드링크된 파일에서는 가져올 수 없습니다.".into());
        }
        file
    };

    #[cfg(not(windows))]
    let file = {
        let meta = std::fs::symlink_metadata(path)
            .map_err(|_| "가져오기 파일 정보를 확인하지 못했습니다.".to_owned())?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("보안상 일반 파일에서만 가져올 수 있습니다.".into());
        }
        File::open(path).map_err(|_| "가져오기 파일을 열지 못했습니다.".to_owned())?
    };

    let metadata = file
        .metadata()
        .map_err(|_| "가져오기 파일 크기를 확인하지 못했습니다.".to_owned())?;
    if !metadata.is_file() {
        return Err("일반 파일에서만 가져올 수 있습니다.".into());
    }
    if metadata.len() > MAX_IMPORT_FILE_BYTES as u64 {
        return Err("가져오기 파일 크기가 2 MiB 허용 한도를 넘었습니다.".into());
    }

    let mut out = Secret(Vec::with_capacity(metadata.len() as usize));
    file.take((MAX_IMPORT_FILE_BYTES + 1) as u64)
        .read_to_end(&mut out.0)
        .map_err(|_| "가져오기 파일을 읽지 못했습니다.".to_owned())?;
    if out.0.len() > MAX_IMPORT_FILE_BYTES {
        return Err("가져오기 파일 크기가 2 MiB 허용 한도를 넘었습니다.".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell_core::vault::{unlock_with_dek, TOTP_PREFIX};

    const VALID_TOTP_SEED: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

    #[test]
    fn rfc4180_csv_handles_bom_escaped_quotes_and_multiline_and_rejects_unclosed() {
        let csv = "\u{FEFF}name,url,username,password\r\n\"Site \"\"Alpha\"\"\",https://alpha.example,alice,\"pw\nline2\"\r\n";
        let table = parse_rfc4180_csv(csv).unwrap();
        assert_eq!(table.0.len(), 2);
        assert_eq!(table.0[1][0].as_str(), "Site \"Alpha\"");
        assert_eq!(table.0[1][3].as_str(), "pw\nline2");

        // Unclosed quote fails cleanly
        assert!(parse_rfc4180_csv("name,password\n\"unclosed,secret").is_err());
        // Stray character after closing quote fails cleanly
        assert!(parse_rfc4180_csv("name,password\n\"abc\"x,secret").is_err());
    }

    #[test]
    fn browser_csv_and_1password_csv_stage_and_commit_atomically() {
        let csv = concat!(
            "Title,URL,Username,Password,OTPAuth\n",
            "GitHub,https://github.com/login,octocat,Str0ng!Pass#1234,GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ\n",
            "DupSite,https://dup.example,bob,AnotherStr0ng!99,\n",
            "DupSite,https://dup.example,bob,AnotherStr0ng!99,\n",
            "EmptyPw,https://empty.example,eve,,\n"
        );
        let mut entries = BTreeMap::new();
        let mut origins = VaultOriginsStore::default();
        let now = Instant::now();

        let (preview, batch) = parse_and_stage_import(
            csv.as_bytes(),
            ImportFormat::OnePasswordCsv,
            &entries,
            &origins,
            7,
            now,
        )
        .unwrap();

        assert_eq!(preview.summary.total, 4);
        assert_eq!(preview.summary.ready, 2);
        assert_eq!(preview.summary.duplicate, 1);
        assert_eq!(preview.summary.invalid, 1);
        assert_eq!(preview.summary.over_limit, 0);
        assert!(preview.rows[0].has_totp);

        // Preview JSON must never contain plaintext passwords or TOTP seeds
        let preview_json = serde_json::to_string(&preview).unwrap();
        assert!(!preview_json.contains("Str0ng!Pass#1234"));
        assert!(!preview_json.contains(VALID_TOTP_SEED));

        let outcome = commit_staged_import(batch, &mut entries, &mut origins, None, 1_700_000_000)
            .unwrap();
        assert_eq!(outcome.imported, 2);
        assert_eq!(outcome.totp_imported, 1);
        assert_eq!(outcome.skipped_duplicates, 1);
        assert_eq!(outcome.invalid, 1);
        assert_eq!(entries.len(), 3);
        assert!(entries.contains_key("GitHub"));
        assert!(entries["GitHub (TOTP)"].starts_with(TOTP_PREFIX));
        assert_eq!(origins.bindings["GitHub"].origin, "https://github.com");
        assert_eq!(
            origins.bindings["GitHub"].username_label.as_deref(),
            Some("octocat")
        );

        let decrypted = unlock_with_dek("GitHub", &entries["GitHub"], None).unwrap();
        assert_eq!(
            decrypted.as_bytes(),
            Secret::from_utf16le_str("Str0ng!Pass#1234").as_bytes()
        );
    }

    #[test]
    fn bitwarden_json_companion_totp_respects_max_names_32_cap_strictly() {
        let mut existing = BTreeMap::new();
        for idx in 0..30 {
            existing.insert(format!("Existing-{idx:02}"), "sealed".to_owned());
        }
        // Only 2 slots remain out of 32!
        // Item 1 has password + valid TOTP -> consumes BOTH remaining slots (2 -> 0).
        // Item 2 must be marked OverLimit!
        let bw_json = serde_json::json!({
            "encrypted": false,
            "items": [
                {
                    "type": 1,
                    "name": "Bank\u{202E}One",
                    "login": {
                        "username": "alice@bank.example",
                        "password": "Complex!Password#1",
                        "totp": VALID_TOTP_SEED,
                        "uris": [{ "uri": "https://bank.example/signin" }]
                    }
                },
                {
                    "type": 1,
                    "name": "OverflowSite",
                    "login": {
                        "username": "bob",
                        "password": "Complex!Password#2",
                        "uris": [{ "uri": "https://overflow.example" }]
                    }
                },
                {
                    "type": 2,
                    "name": "Secure Note Ignored"
                }
            ]
        })
        .to_string();

        let mut origins = VaultOriginsStore::default();
        let (preview, batch) = parse_and_stage_import(
            bw_json.as_bytes(),
            ImportFormat::BitwardenJson,
            &existing,
            &origins,
            1,
            Instant::now(),
        )
        .unwrap();

        assert_eq!(preview.summary.total, 2);
        assert_eq!(preview.summary.ready, 1);
        assert_eq!(preview.summary.over_limit, 1);
        assert_eq!(preview.rows[0].name, "BankOne"); // BiDi U+202E stripped
        assert!(preview.rows[0].has_totp);
        assert_eq!(preview.rows[1].status, ImportRowStatus::OverLimit);
        assert_eq!(preview.rows[1].reason_code, Some("vault_full"));

        let outcome =
            commit_staged_import(batch, &mut existing, &mut origins, None, 1_700_000_010).unwrap();
        assert_eq!(outcome.imported, 1);
        assert_eq!(outcome.totp_imported, 1);
        assert_eq!(outcome.over_limit, 1);
        assert_eq!(existing.len(), MAX_NAMES);
    }

    #[test]
    fn encrypted_bitwarden_json_is_rejected() {
        let encrypted = br#"{"encrypted":true,"items":[]}"#;
        let existing = BTreeMap::new();
        let origins = VaultOriginsStore::default();
        assert!(parse_and_stage_import(
            encrypted,
            ImportFormat::BitwardenJson,
            &existing,
            &origins,
            1,
            Instant::now()
        )
        .is_err());
    }

    #[test]
    fn formula_escaping_neutralizes_spreadsheet_injection_prefixes() {
        assert_eq!(escape_csv_formula("=cmd|'/C calc'!A0"), "'=cmd|'/C calc'!A0");
        assert_eq!(escape_csv_formula("+1+1"), "'+1+1");
        assert_eq!(escape_csv_formula("-2+3"), "'-2+3");
        assert_eq!(escape_csv_formula("@SUM(A1)"), "'@SUM(A1)");
        assert_eq!(escape_csv_formula("normal"), "normal");
    }

    #[test]
    fn sqlite_and_non_utf8_v20_inputs_return_policy_notice_without_panicking() {
        let existing = BTreeMap::new();
        let origins = VaultOriginsStore::default();
        for payload in [b"SQLite format 3\0chrome-login-db".as_slice(), b"v20\xFF\xFE\x00cipher".as_slice()] {
            let err = parse_and_stage_import(
                payload,
                ImportFormat::BrowserCsv,
                &existing,
                &origins,
                1,
                Instant::now(),
            )
            .expect_err("encrypted/binary payload must fail closed cleanly");
            assert!(
                err.contains("보안상 암호화된 항목은 원본 브라우저의 공식 내보내기 기능을 이용해 주세요."),
                "unexpected error message: {err}"
            );
        }
    }
}
