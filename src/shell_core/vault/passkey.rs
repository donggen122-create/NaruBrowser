//! Non-secret Passkey / WebAuthn credential metadata catalog (`<profile>/naru/vault_passkeys.json`).
//!
//! Hard security invariants:
//! - Zero private key / COSE key / seed / secret fields (`#[serde(deny_unknown_fields)]`).
//! - Strict `https://` origin matching `rp_id` (exact host or subdomain `*.{rp_id}`), rejecting
//!   `http://`, userinfo, port 0, opaque origins, non-root paths/queries/fragments, and BiDi/control chars.
//! - Handle-first anti-reparse (`FILE_FLAG_OPEN_REPARSE_POINT` + `GetFileInformationByHandle`),
//!   single-hardlink (`nNumberOfLinks == 1`), NTFS `PROTECTED_DACL` via `prepare_private_directory`,
//!   and `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)` atomic replacement.

use super::health::is_bidi_or_format_char;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use url::Url;

pub const PASSKEYS_FILE: &str = "vault_passkeys.json";
pub const PASSKEYS_SCHEMA_VERSION: u8 = 1;
pub const MAX_PASSKEY_ENTRIES: usize = 256;
pub const MAX_PASSKEYS_FILE_BYTES: usize = 256 * 1024;
pub const MAX_RP_ID_BYTES: usize = 253;
pub const MAX_PASSKEY_ORIGIN_BYTES: usize = 256;
pub const MIN_CREDENTIAL_ID_LEN: usize = 16;
pub const MAX_CREDENTIAL_ID_LEN: usize = 256;
pub const MAX_USER_DISPLAY_NAME_CHARS: usize = 80;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasskeyMetadata {
    /// Canonical lowercase UUIDv4.
    pub id: String,
    /// Valid lowercase domain (no scheme, no path, no BiDi/control).
    pub rp_id: String,
    /// Canonical strict `https://` origin matching `rp_id` (exact or subdomain).
    pub origin: String,
    /// 16..=256 chars, `[A-Za-z0-9_-]` base64url characters only.
    pub credential_id_b64url: String,
    /// 1..=80 chars, no control or BiDi/format characters.
    pub user_display_name: String,
    pub created_at_unix: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at_unix: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasskeyCatalog {
    pub version: u8,
    #[serde(default)]
    pub entries: Vec<PasskeyMetadata>,
}

impl Default for PasskeyCatalog {
    fn default() -> Self {
        Self {
            version: PASSKEYS_SCHEMA_VERSION,
            entries: Vec::new(),
        }
    }
}

/// Validates a canonical lowercase UUIDv4 string.
pub fn validate_passkey_id(raw: &str) -> Result<String, String> {
    if raw.chars().any(|ch| ch.is_control() || is_bidi_or_format_char(ch)) {
        return Err("패스키 식별자에 허용되지 않은 문자가 포함되어 있습니다.".into());
    }
    let parsed = uuid::Uuid::parse_str(raw)
        .map_err(|_| "패스키 식별자는 올바른 UUIDv4 형식이어야 합니다.".to_owned())?;
    if parsed.get_version_num() != 4 {
        return Err("패스키 식별자는 UUIDv4 형식이어야 합니다.".into());
    }
    let canonical = parsed.hyphenated().to_string();
    if canonical != raw {
        return Err("패스키 식별자는 소문자 정규 UUIDv4 형식이어야 합니다.".into());
    }
    Ok(canonical)
}

/// Validates and canonicalizes a WebAuthn RP ID (lowercase domain name; rejects IP literals,
/// schemes, paths, ports, wildcards, and control/BiDi chars).
pub fn canonicalize_rp_id(raw: &str) -> Result<String, String> {
    if raw.chars().any(|ch| ch.is_control() || is_bidi_or_format_char(ch)) {
        return Err("RP ID에 허용되지 않은 제어 문자나 서식 문자가 포함되어 있습니다.".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_RP_ID_BYTES {
        return Err("RP ID 길이가 올바르지 않습니다.".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with('.') || lower.ends_with('.') || lower.contains("..") {
        return Err("RP ID 도메인 형식이 올바르지 않습니다.".into());
    }
    if lower.parse::<std::net::IpAddr>().is_ok() {
        return Err("RP ID에는 IP 주소를 사용할 수 없습니다.".into());
    }
    let labels: Vec<&str> = lower.split('.').collect();
    if labels.len() == 1 && lower != "localhost" {
        return Err("RP ID는 유효한 도메인 이름(또는 localhost)이어야 합니다.".into());
    }
    for label in &labels {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err("RP ID에 허용되지 않은 도메인 라벨이 포함되어 있습니다.".into());
        }
    }
    // Reject all-numeric last label (e.g. malformed IPv4-like hostnames).
    if let Some(last) = labels.last() {
        if last.bytes().all(|b| b.is_ascii_digit()) {
            return Err("RP ID의 최상위 도메인이 올바르지 않습니다.".into());
        }
    }
    Ok(lower)
}

/// Canonicalizes a strict `https://` origin and verifies that its host equals `rp_id` or is a
/// strict subdomain (`*.{rp_id}`). Rejects `http://`, userinfo, port 0, opaque origins, and
/// non-origin path/query/fragment suffixes.
pub fn canonicalize_passkey_origin(raw: &str, rp_id: &str) -> Result<String, String> {
    let canonical_rp = canonicalize_rp_id(rp_id)?;
    if raw.len() > MAX_PASSKEY_ORIGIN_BYTES {
        return Err("패스키 오리진 길이가 허용 범위를 넘었습니다.".into());
    }
    if raw.chars().any(|ch| ch.is_control() || is_bidi_or_format_char(ch)) {
        return Err("패스키 오리진에 허용되지 않은 제어 문자나 서식 문자가 있습니다.".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") || trimmed == "://" {
        return Err("패스키 오리진이 비어 있거나 불투명합니다.".into());
    }
    let parsed = Url::parse(trimmed).map_err(|_| "올바른 패스키 오리진 형식이 아닙니다.".to_owned())?;
    if parsed.scheme() != "https" {
        return Err("패스키 오리진은 반드시 https:// 스킴이어야 합니다.".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("패스키 오리진에는 사용자 이름이나 비밀번호를 포함할 수 없습니다.".into());
    }
    if parsed.port() == Some(0) {
        return Err("패스키 오리진 포트가 올바르지 않습니다.".into());
    }
    if (!parsed.path().is_empty() && parsed.path() != "/")
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err("패스키 오리진에는 경로나 쿼리 문자열을 포함할 수 없습니다.".into());
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "패스키 오리진에 호스트 이름이 없습니다.".to_owned())?
        .to_ascii_lowercase();
    if host.parse::<std::net::IpAddr>().is_ok() || host.starts_with('[') {
        return Err("패스키 오리진에는 IP 주소를 사용할 수 없습니다.".into());
    }

    let host_matches_rp = host == canonical_rp
        || (host.len() > canonical_rp.len() + 1
            && host.ends_with(&canonical_rp)
            && host.as_bytes()[host.len() - canonical_rp.len() - 1] == b'.');
    if !host_matches_rp {
        return Err("패스키 오리진 호스트가 RP ID와 일치하지 않습니다.".into());
    }

    let canonical = match parsed.port() {
        Some(port) if port != 443 => format!("https://{host}:{port}"),
        _ => format!("https://{host}"),
    };
    if canonical.len() > MAX_PASSKEY_ORIGIN_BYTES {
        return Err("정규화된 패스키 오리진 길이가 허용 범위를 넘었습니다.".into());
    }
    Ok(canonical)
}

/// Validates a base64url-encoded credential ID (`16..=256` bytes, `[A-Za-z0-9_-]` only).
pub fn validate_credential_id_b64url(raw: &str) -> Result<String, String> {
    if raw.len() < MIN_CREDENTIAL_ID_LEN || raw.len() > MAX_CREDENTIAL_ID_LEN {
        return Err("credential_id_b64url 길이는 16~256자여야 합니다.".into());
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("credential_id_b64url은 base64url([A-Za-z0-9_-]) 문자만 허용됩니다.".into());
    }
    Ok(raw.to_owned())
}

/// Validates and trims a non-secret passkey user display name (`1..=80` chars, no control/BiDi).
pub fn sanitize_user_display_name(raw: &str) -> Result<String, String> {
    if raw.chars().any(|ch| ch.is_control() || is_bidi_or_format_char(ch)) {
        return Err("사용자 표시 이름에 허용되지 않은 제어 문자나 서식 문자가 있습니다.".into());
    }
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    if count == 0 || count > MAX_USER_DISPLAY_NAME_CHARS {
        return Err("사용자 표시 이름은 1~80자로 입력해 주세요.".into());
    }
    Ok(trimmed.to_owned())
}

/// Validates an already-canonical `PasskeyMetadata` entry (used on disk load and sync decrypt).
pub fn validate_passkey_metadata(entry: &PasskeyMetadata) -> Result<(), String> {
    let _ = validate_passkey_id(&entry.id)?;
    let canonical_rp = canonicalize_rp_id(&entry.rp_id)?;
    if canonical_rp != entry.rp_id {
        return Err("패스키 RP ID가 정규화 형식과 일치하지 않습니다.".into());
    }
    let canonical_origin = canonicalize_passkey_origin(&entry.origin, &canonical_rp)?;
    if canonical_origin != entry.origin {
        return Err("패스키 오리진이 정규화 형식과 일치하지 않습니다.".into());
    }
    let _ = validate_credential_id_b64url(&entry.credential_id_b64url)?;
    let sanitized_name = sanitize_user_display_name(&entry.user_display_name)?;
    if sanitized_name != entry.user_display_name {
        return Err("패스키 사용자 표시 이름이 정규화 형식과 일치하지 않습니다.".into());
    }
    Ok(())
}

pub fn validate_passkey_catalog(catalog: &PasskeyCatalog) -> Result<(), String> {
    if catalog.version != PASSKEYS_SCHEMA_VERSION {
        return Err("지원하지 않는 패스키 카탈로그 버전입니다.".into());
    }
    if catalog.entries.len() > MAX_PASSKEY_ENTRIES {
        return Err("패스키 메타데이터 개수가 최대 허용치(256개)를 넘었습니다.".into());
    }
    let mut seen_ids = HashSet::with_capacity(catalog.entries.len());
    let mut seen_creds = HashSet::with_capacity(catalog.entries.len());
    for entry in &catalog.entries {
        validate_passkey_metadata(entry)?;
        if !seen_ids.insert(entry.id.as_str()) {
            return Err("패스키 카탈로그에 중복된 id가 있습니다.".into());
        }
        if !seen_creds.insert(entry.credential_id_b64url.as_str()) {
            return Err("패스키 카탈로그에 중복된 credential_id_b64url이 있습니다.".into());
        }
    }
    Ok(())
}

fn passkeys_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join(super::super::DATA_DIR_NAME)
}

fn passkeys_path(profile_dir: &Path) -> PathBuf {
    passkeys_dir(profile_dir).join(PASSKEYS_FILE)
}

#[cfg(windows)]
pub(crate) fn verify_no_reparse_dir(dir: &Path) -> Result<(), String> {
    use std::os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle},
    };
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_READ, FILE_SHARE_WRITE,
            OPEN_EXISTING,
        },
    };

    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    if wide[..wide.len().saturating_sub(1)].contains(&0) {
        return Err("Vault 폴더 경로가 올바르지 않습니다.".into());
    }
    let handle = unsafe {
        CreateFileW(
            windows::core::PCWSTR(wide.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|_| "Vault 폴더 상태를 확인하지 못했습니다.".to_owned())?;
    let file = unsafe { File::from_raw_handle(handle.0) };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| "Vault 폴더 정보를 읽지 못했습니다.".to_owned())?;
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err("보안상 심볼릭 링크 또는 정션 폴더는 허용되지 않습니다.".into());
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) == 0 {
        return Err("Vault 폴더 경로가 디렉터리가 아닙니다.".into());
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn open_regular_file_checked(path: &Path) -> Result<Option<File>, String> {
    use std::os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle},
    };
    use windows::Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, HANDLE},
        Storage::FileSystem::{
            CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_GENERIC_READ, FILE_SHARE_READ, OPEN_EXISTING,
        },
    };

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    if wide[..wide.len().saturating_sub(1)].contains(&0) {
        return Err("Vault 파일 경로가 올바르지 않습니다.".into());
    }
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
            return Err("Vault 파일을 열지 못했습니다.".into());
        }
    };
    let file = unsafe { File::from_raw_handle(handle.0) };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| "Vault 파일 정보를 확인하지 못했습니다.".to_owned())?;
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err("보안상 심볼릭 링크 파일은 허용되지 않습니다.".into());
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return Err("Vault 파일 경로가 일반 파일이 아닙니다.".into());
    }
    if info.nNumberOfLinks != 1 {
        return Err("보안상 하드링크된 Vault 파일은 허용되지 않습니다.".into());
    }
    let meta = file
        .metadata()
        .map_err(|_| "Vault 파일 메타데이터를 읽지 못했습니다.".to_owned())?;
    if !meta.is_file() {
        return Err("Vault 파일이 일반 파일이 아닙니다.".into());
    }
    Ok(Some(file))
}

#[cfg(not(windows))]
pub(crate) fn open_regular_file_checked(path: &Path) -> Result<Option<File>, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Vault 파일 메타데이터를 읽지 못했습니다.".into()),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("보안상 일반 파일만 허용됩니다.".into());
    }
    File::open(path)
        .map(Some)
        .map_err(|_| "Vault 파일을 열지 못했습니다.".into())
}

#[cfg(windows)]
pub(crate) fn atomic_replace(source: &Path, target: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let src: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if src[..src.len().saturating_sub(1)].contains(&0)
        || dst[..dst.len().saturating_sub(1)].contains(&0)
    {
        return Err("Vault 파일 교체 경로가 올바르지 않습니다.".into());
    }
    unsafe {
        MoveFileExW(
            windows::core::PCWSTR(src.as_ptr()),
            windows::core::PCWSTR(dst.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|_| "Vault 파일 원자적 교체에 실패했습니다.".to_owned())
}

#[cfg(not(windows))]
pub(crate) fn atomic_replace(source: &Path, target: &Path) -> Result<(), String> {
    fs::rename(source, target).map_err(|_| "Vault 파일 교체에 실패했습니다.".into())
}

/// Atomically writes `bytes` into `<profile_dir>/naru/<file_name>` using handle-first
/// anti-reparse/single-hardlink verification, Windows NTFS `PROTECTED_DACL`, and `MoveFileExW`.
pub(crate) fn save_private_json_atomic(
    profile_dir: &Path,
    file_name: &str,
    temp_prefix: &str,
    bytes: &[u8],
) -> Result<(), String> {
    let dir = passkeys_dir(profile_dir);
    let temp_name = format!("{temp_prefix}.tmp-{}", uuid::Uuid::new_v4());

    #[cfg(windows)]
    {
        let abs_dir = std::path::absolute(&dir)
            .map_err(|_| "Vault 폴더 절대 경로를 확인하지 못했습니다.".to_owned())?;
        let held = crate::windows_security::prepare_private_directory(
            &abs_dir,
            crate::windows_security::AclPolicy::default(),
        )
        .map_err(|_| "Vault 폴더의 보안 권한을 설정하지 못했습니다.".to_owned())?;
        verify_no_reparse_dir(held.path())?;

        let temp_in_held = held.path().join(&temp_name);
        let target_in_held = held.path().join(file_name);

        if let Some(existing_handle) = open_regular_file_checked(&target_in_held)? {
            drop(existing_handle);
        }

        let write_result = (|| -> Result<(), String> {
            let mut file = held
                .open_private_file(&temp_name, false)
                .map_err(|_| "임시 Vault 파일을 만들지 못했습니다.".to_owned())?;
            file.write_all(bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| "Vault 파일을 기록하지 못했습니다.".to_owned())?;
            drop(file);
            atomic_replace(&temp_in_held, &target_in_held)
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&temp_in_held);
        }
        write_result
    }

    #[cfg(not(windows))]
    {
        fs::create_dir_all(&dir).map_err(|_| "Vault 폴더를 만들지 못했습니다.".to_owned())?;
        let target = dir.join(file_name);
        let temp_path = dir.join(&temp_name);
        if let Some(existing_handle) = open_regular_file_checked(&target)? {
            drop(existing_handle);
        }
        let write_result = (|| -> Result<(), String> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
                .map_err(|_| "임시 Vault 파일을 만들지 못했습니다.".to_owned())?;
            file.write_all(bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| "Vault 파일을 기록하지 못했습니다.".to_owned())?;
            drop(file);
            atomic_replace(&temp_path, &target)
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        write_result
    }
}

/// Loads `<profile_dir>/naru/vault_passkeys.json` with anti-reparse, single-hardlink, size cap,
/// and strict schema validation. Returns an empty v1 catalog if the file does not exist yet.
pub fn load_passkeys(profile_dir: &Path) -> Result<PasskeyCatalog, String> {
    let dir = passkeys_dir(profile_dir);
    let path = passkeys_path(profile_dir);
    if !dir.exists() {
        return Ok(PasskeyCatalog::default());
    }
    #[cfg(windows)]
    verify_no_reparse_dir(&dir)?;

    let Some(file) = open_regular_file_checked(&path)? else {
        return Ok(PasskeyCatalog::default());
    };
    let mut data = Vec::new();
    file.take((MAX_PASSKEYS_FILE_BYTES + 1) as u64)
        .read_to_end(&mut data)
        .map_err(|_| "패스키 카탈로그 파일을 읽지 못했습니다.".to_owned())?;
    if data.len() > MAX_PASSKEYS_FILE_BYTES {
        return Err("패스키 카탈로그 파일 크기가 허용 한도를 넘었습니다.".into());
    }
    let catalog: PasskeyCatalog = serde_json::from_slice(&data)
        .map_err(|_| "패스키 카탈로그 형식이 손상되었거나 허용되지 않은 필드가 있습니다.".to_owned())?;
    validate_passkey_catalog(&catalog)?;
    Ok(catalog)
}

/// Persists `<profile_dir>/naru/vault_passkeys.json` atomically after strict validation.
pub fn save_passkeys(profile_dir: &Path, catalog: &PasskeyCatalog) -> Result<(), String> {
    validate_passkey_catalog(catalog)?;
    let bytes = serde_json::to_vec_pretty(catalog)
        .map_err(|_| "패스키 카탈로그를 직렬화하지 못했습니다.".to_owned())?;
    if bytes.len() > MAX_PASSKEYS_FILE_BYTES {
        return Err("패스키 카탈로그 크기가 허용 한도를 넘었습니다.".into());
    }
    save_private_json_atomic(profile_dir, PASSKEYS_FILE, "vault_passkeys", &bytes)
}

/// Validates and registers a new non-secret `PasskeyMetadata` record into `<profile>/naru/vault_passkeys.json`.
pub fn register_passkey_meta(
    profile_dir: &Path,
    raw_rp_id: &str,
    raw_origin: &str,
    raw_credential_id_b64url: &str,
    raw_user_display_name: &str,
    now_unix: u64,
) -> Result<(PasskeyMetadata, PasskeyCatalog), String> {
    let rp_id = canonicalize_rp_id(raw_rp_id)?;
    let origin = canonicalize_passkey_origin(raw_origin, &rp_id)?;
    let credential_id_b64url = validate_credential_id_b64url(raw_credential_id_b64url)?;
    let user_display_name = sanitize_user_display_name(raw_user_display_name)?;

    let mut catalog = load_passkeys(profile_dir)?;
    if catalog
        .entries
        .iter()
        .any(|e| e.credential_id_b64url == credential_id_b64url)
    {
        return Err("이미 등록된 패스키 credential_id입니다.".into());
    }
    if catalog.entries.len() >= MAX_PASSKEY_ENTRIES {
        return Err("패스키 메타데이터 최대 저장 개수(256개)에 도달했습니다.".into());
    }

    let meta = PasskeyMetadata {
        id: uuid::Uuid::new_v4().hyphenated().to_string(),
        rp_id,
        origin,
        credential_id_b64url,
        user_display_name,
        created_at_unix: now_unix,
        last_used_at_unix: None,
    };
    catalog.entries.push(meta.clone());
    save_passkeys(profile_dir, &catalog)?;
    Ok((meta, catalog))
}

/// Deletes a `PasskeyMetadata` record by canonical UUIDv4 `id`.
pub fn delete_passkey_meta(
    profile_dir: &Path,
    id: &str,
) -> Result<(bool, PasskeyCatalog), String> {
    let valid_id = validate_passkey_id(id)?;
    let mut catalog = load_passkeys(profile_dir)?;
    let before = catalog.entries.len();
    catalog.entries.retain(|e| e.id != valid_id);
    let deleted = catalog.entries.len() < before;
    if deleted {
        save_passkeys(profile_dir, &catalog)?;
    }
    Ok((deleted, catalog))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempProfile(PathBuf);

    impl TempProfile {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("naru-passkey-{label}-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempProfile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn passkey_catalog_validates_rp_origin_rejects_private_keys_and_persists_safely() {
        let profile = TempProfile::new("roundtrip");

        // Reject private key / secret fields via deny_unknown_fields
        for forbidden in [
            r#"{"id":"550e8400-e29b-41d4-a716-446655440000","rp_id":"example.com","origin":"https://example.com","credential_id_b64url":"abcdefghijklmnop","user_display_name":"Alice","created_at_unix":1,"private_key":"deadbeef"}"#,
            r#"{"id":"550e8400-e29b-41d4-a716-446655440000","rp_id":"example.com","origin":"https://example.com","credential_id_b64url":"abcdefghijklmnop","user_display_name":"Alice","created_at_unix":1,"cose_key":"abc"}"#,
            r#"{"id":"550e8400-e29b-41d4-a716-446655440000","rp_id":"example.com","origin":"https://example.com","credential_id_b64url":"abcdefghijklmnop","user_display_name":"Alice","created_at_unix":1,"seed":"123"}"#,
        ] {
            assert!(serde_json::from_str::<PasskeyMetadata>(forbidden).is_err());
        }

        // Reject http://, userinfo, port 0, RP/origin mismatch, suffix spoofing
        assert!(canonicalize_passkey_origin("http://example.com", "example.com").is_err());
        assert!(canonicalize_passkey_origin("http://localhost:8080", "localhost").is_err());
        assert!(canonicalize_passkey_origin("https://user:pass@example.com", "example.com").is_err());
        assert!(canonicalize_passkey_origin("https://example.com:0", "example.com").is_err());
        assert!(canonicalize_passkey_origin("https://evil.com", "example.com").is_err());
        assert!(canonicalize_passkey_origin("https://notexample.com", "example.com").is_err());
        assert!(canonicalize_passkey_origin("https://example.com/login", "example.com").is_err());
        assert!(canonicalize_passkey_origin("https://example.com\u{202E}", "example.com").is_err());

        // Exact host & valid subdomain over HTTPS succeed
        assert_eq!(
            canonicalize_passkey_origin("https://Login.Example.COM:443", "Example.COM").unwrap(),
            "https://login.example.com"
        );
        assert_eq!(
            canonicalize_passkey_origin("https://localhost:8443", "localhost").unwrap(),
            "https://localhost:8443"
        );

        // Register, reload, duplicate rejection, and delete
        let (meta, cat) = register_passkey_meta(
            profile.path(),
            "example.com",
            "https://auth.example.com",
            "CredID_0123456789_-abc",
            "Alice Kim",
            1_795_400_000,
        )
        .unwrap();
        assert_eq!(cat.entries.len(), 1);
        assert_eq!(meta.origin, "https://auth.example.com");

        // Duplicate credential_id rejected
        assert!(register_passkey_meta(
            profile.path(),
            "example.com",
            "https://example.com",
            "CredID_0123456789_-abc",
            "Bob",
            1_795_400_001,
        )
        .is_err());

        let reloaded = load_passkeys(profile.path()).unwrap();
        assert_eq!(reloaded.version, PASSKEYS_SCHEMA_VERSION);
        assert_eq!(reloaded.entries, vec![meta.clone()]);

        let (deleted, after) = delete_passkey_meta(profile.path(), &meta.id).unwrap();
        assert!(deleted);
        assert!(after.entries.is_empty());
        assert!(load_passkeys(profile.path()).unwrap().entries.is_empty());
    }
}
