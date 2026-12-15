//! Offline zero-plaintext Vault password health auditor and non-secret origin binding store.
//!
//! - `audit_vault_health` evaluates password strength, reuse, and missing 2FA/TOTP coverage using
//!   a per-audit ephemeral CSPRNG HMAC-SHA256 key (`sha2::Sha256`) and immediately volatile-wipes
//!   all decrypted secrets, decoded scalar buffers, and ephemeral HMAC tags before returning.
//! - `VaultOriginsStore` persists `<profile>/naru/vault.origins.json` atomically with Windows NTFS
//!   `PROTECTED_DACL`, anti-reparse, and anti-hardlink checks.

use super::{
    lock::VaultDek, name as validate_entry_name, unlock_with_dek, wipe, Secret, MAX_NAMES,
    TOTP_PREFIX,
};
use rand::{rngs::OsRng, TryRngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{compiler_fence, Ordering},
};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
use url::Url;

pub const ORIGINS_FILE: &str = "vault.origins.json";
pub const ORIGINS_SCHEMA_VERSION: u8 = 1;
pub const MAX_ORIGINS_FILE_BYTES: usize = 64 * 1024;
pub const MAX_ORIGIN_BYTES: usize = 256;
pub const MAX_USERNAME_LABEL_CHARS: usize = 120;
pub const MAX_SYNC_TOMBSTONES: usize = 128;
pub const MIN_STRONG_PASSWORD_CHARS: usize = 12;
pub const MIN_ENTROPY_BITS_FAIR: f64 = 50.0;
pub const MIN_ENTROPY_BITS_STRONG: f64 = 72.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthFlag {
    TooShort,
    LowEntropy,
    Reused,
    SingleClass,
    WhitespaceOnly,
    MissingTotp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultItemHealth {
    pub name: String,
    pub is_totp: bool,
    pub char_length_bucket: &'static str,
    pub flags: Vec<HealthFlag>,
    pub reuse_group_id: Option<u16>,
    pub has_origin_binding: bool,
    pub has_companion_totp: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultHealthReport {
    pub score: u8,
    pub total_entries: usize,
    pub password_entries: usize,
    pub totp_entries: usize,
    pub weak_count: usize,
    pub short_count: usize,
    pub reused_count: usize,
    pub missing_totp_count: usize,
    pub items: Vec<VaultItemHealth>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginBinding {
    /// Canonical origin: `https://host[:port]` or `http://localhost[:port]` / `http://127.0.0.1[:port]`.
    pub origin: String,
    /// Optional non-secret display username/account hint (never password/token).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username_label: Option<String>,
    pub updated_at_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VaultOriginsStore {
    pub version: u8,
    pub bindings: BTreeMap<String, OriginBinding>,
    /// Last-modified Unix timestamp (seconds) for all local Vault entries including unbound items.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub entry_timestamps: BTreeMap<String, u64>,
    /// Tombstone deletion Unix timestamps (seconds, bounded by `MAX_SYNC_TOMBSTONES`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tombstones: BTreeMap<String, u64>,
}

impl Default for VaultOriginsStore {
    fn default() -> Self {
        Self {
            version: ORIGINS_SCHEMA_VERSION,
            bindings: BTreeMap::new(),
            entry_timestamps: BTreeMap::new(),
            tombstones: BTreeMap::new(),
        }
    }
}

/// Returns `true` for Unicode `GeneralCategory::Format` (including BiDi override/isolate
/// characters) and explicit zero-width / BOM format code points.
pub fn is_bidi_or_format_char(ch: char) -> bool {
    ch.general_category() == GeneralCategory::Format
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

/// Canonicalizes a Vault origin binding to `https://host[:port]`, `http://localhost[:port]`,
/// or `http://127.0.0.1[:port]`, rejecting credentials, control chars, and BiDi/format chars.
pub fn canonicalize_binding_origin(raw: &str) -> Result<String, String> {
    if raw.len() > MAX_ORIGIN_BYTES {
        return Err("오리진 길이가 허용 범위를 넘었습니다.".into());
    }
    if raw.chars().any(|ch| ch.is_control() || is_bidi_or_format_char(ch)) {
        return Err("오리진에 허용되지 않은 제어 문자나 서식 문자가 포함되어 있습니다.".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("오리진을 입력해 주세요.".into());
    }

    let parsed = Url::parse(trimmed).map_err(|_| "올바른 오리진 형식이 아닙니다.".to_owned())?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("오리진에는 사용자 이름이나 비밀번호를 포함할 수 없습니다.".into());
    }

    let scheme = parsed.scheme().to_ascii_lowercase();
    let host_raw = parsed
        .host_str()
        .ok_or_else(|| "오리진에 호스트 이름이 없습니다.".to_owned())?;
    let host = host_raw.to_ascii_lowercase();
    if host.is_empty() {
        return Err("오리진에 호스트 이름이 없습니다.".into());
    }

    let allowed = match scheme.as_str() {
        "https" => true,
        "http" => host == "localhost" || host == "127.0.0.1",
        _ => false,
    };
    if !allowed {
        return Err(
            "HTTPS 또는 로컬 루프백(http://localhost, http://127.0.0.1) 오리진만 연결할 수 있습니다."
                .into(),
        );
    }

    let default_port = match scheme.as_str() {
        "https" => 443u16,
        "http" => 80u16,
        _ => return Err("지원하지 않는 오리진 스킴입니다.".into()),
    };
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| "오리진 포트를 확인할 수 없습니다.".to_owned())?;

    let canonical = if port == default_port {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}:{port}")
    };
    if canonical.len() > MAX_ORIGIN_BYTES {
        return Err("정규화된 오리진 길이가 허용 범위를 넘었습니다.".into());
    }
    Ok(canonical)
}

/// Validates and trims an optional non-secret username display label.
pub fn sanitize_username_label(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(value) = raw else {
        return Ok(None);
    };
    if value
        .chars()
        .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return Err("사용자 이름 표시값에 제어 문자나 서식 문자를 넣을 수 없습니다.".into());
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_USERNAME_LABEL_CHARS {
        return Err("사용자 이름 표시값은 120자 이하로 적어 주세요.".into());
    }
    Ok(Some(trimmed.to_owned()))
}

fn origins_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join(super::super::DATA_DIR_NAME)
}

fn origins_path(profile_dir: &Path) -> PathBuf {
    origins_dir(profile_dir).join(ORIGINS_FILE)
}

fn validate_store_entry_key(key: &str) -> Result<(), String> {
    if validate_entry_name(key).ok() != Some(key) {
        return Err("Vault 오리진 항목 이름이 올바르지 않습니다.".into());
    }
    if key.chars().any(is_bidi_or_format_char) {
        return Err("Vault 오리진 항목 이름에 허용되지 않은 서식 문자가 있습니다.".into());
    }
    Ok(())
}

fn validate_origins_store(store: &VaultOriginsStore) -> Result<(), String> {
    if store.version != ORIGINS_SCHEMA_VERSION {
        return Err("지원하지 않는 Vault 오리진 저장 형식 버전입니다.".into());
    }
    if store.bindings.len() > MAX_NAMES {
        return Err("Vault 오리진 연결 수가 최대 허용치(32개)를 넘었습니다.".into());
    }
    for (key, binding) in &store.bindings {
        validate_store_entry_key(key)?;
        let canonical = canonicalize_binding_origin(&binding.origin)?;
        if canonical != binding.origin {
            return Err("Vault 오리진 주소가 정규화 형식과 일치하지 않습니다.".into());
        }
        let sanitized = sanitize_username_label(binding.username_label.as_deref())?;
        if sanitized != binding.username_label {
            return Err("Vault 사용자 이름 표시값이 정규화 형식과 일치하지 않습니다.".into());
        }
    }
    if store.entry_timestamps.len() > MAX_NAMES {
        return Err("Vault 항목 시각 목록 수가 최대 허용치(32개)를 넘었습니다.".into());
    }
    for key in store.entry_timestamps.keys() {
        validate_store_entry_key(key)?;
    }
    if store.tombstones.len() > MAX_SYNC_TOMBSTONES {
        return Err("Vault 삭제 기록(tombstone) 수가 최대 허용치(128개)를 넘었습니다.".into());
    }
    for key in store.tombstones.keys() {
        validate_store_entry_key(key)?;
    }
    Ok(())
}

/// Evicts the oldest tombstones (lowest Unix timestamp, tie-breaking by entry name) so
/// `store.tombstones.len() <= MAX_SYNC_TOMBSTONES`.
pub(crate) fn prune_tombstones(store: &mut VaultOriginsStore) {
    while store.tombstones.len() > MAX_SYNC_TOMBSTONES {
        let Some(oldest_key) = store
            .tombstones
            .iter()
            .min_by(|(ka, ta), (kb, tb)| ta.cmp(tb).then_with(|| ka.cmp(kb)))
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        store.tombstones.remove(&oldest_key);
    }
}

/// Records `now_unix` for an added or updated Vault entry (bound or unbound) and removes any
/// prior tombstone for that entry.
pub(crate) fn touch_entry_timestamp(
    store: &mut VaultOriginsStore,
    entry_name: &str,
    now_unix: u64,
) -> Result<(), String> {
    let valid_name = validate_entry_name(entry_name)?;
    validate_store_entry_key(valid_name)?;
    if !store.entry_timestamps.contains_key(valid_name)
        && store.entry_timestamps.len() >= MAX_NAMES
    {
        return Err("Vault 항목 시각 저장 한도(32개)에 도달했습니다.".into());
    }
    store.tombstones.remove(valid_name);
    store.entry_timestamps.insert(valid_name.to_owned(), now_unix);
    if let Some(binding) = store.bindings.get_mut(valid_name) {
        binding.updated_at_unix = now_unix;
    }
    Ok(())
}

/// Records a deletion tombstone at `now_unix`, removing live `entry_timestamps`/`bindings` for
/// `entry_name` and pruning oldest tombstones past `MAX_SYNC_TOMBSTONES`.
pub(crate) fn record_entry_tombstone(
    store: &mut VaultOriginsStore,
    entry_name: &str,
    now_unix: u64,
) -> Result<(), String> {
    let valid_name = validate_entry_name(entry_name)?;
    validate_store_entry_key(valid_name)?;
    store.entry_timestamps.remove(valid_name);
    store.bindings.remove(valid_name);
    store.tombstones.insert(valid_name.to_owned(), now_unix);
    prune_tombstones(store);
    Ok(())
}

#[cfg(windows)]
fn verify_no_reparse_dir(dir: &Path) -> Result<(), String> {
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
        return Err("Vault 경로가 올바르지 않습니다.".into());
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
fn open_regular_file_checked(path: &Path) -> Result<Option<File>, String> {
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
        return Err("Vault 오리진 파일 경로가 올바르지 않습니다.".into());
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
            return Err("Vault 오리진 파일을 열지 못했습니다.".into());
        }
    };
    let file = unsafe { File::from_raw_handle(handle.0) };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| "Vault 오리진 파일 정보를 확인하지 못했습니다.".to_owned())?;
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err("보안상 심볼릭 링크 파일은 허용되지 않습니다.".into());
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return Err("Vault 오리진 파일 경로가 일반 파일이 아닙니다.".into());
    }
    if info.nNumberOfLinks != 1 {
        return Err("보안상 하드링크된 Vault 파일은 허용되지 않습니다.".into());
    }
    let meta = file
        .metadata()
        .map_err(|_| "Vault 오리진 파일 메타데이터를 읽지 못했습니다.".to_owned())?;
    if !meta.is_file() {
        return Err("Vault 오리진 파일이 일반 파일이 아닙니다.".into());
    }
    Ok(Some(file))
}

#[cfg(not(windows))]
fn open_regular_file_checked(path: &Path) -> Result<Option<File>, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Vault 오리진 파일 메타데이터를 읽지 못했습니다.".into()),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("보안상 일반 파일만 허용됩니다.".into());
    }
    File::open(path)
        .map(Some)
        .map_err(|_| "Vault 오리진 파일을 열지 못했습니다.".into())
}

#[cfg(windows)]
fn atomic_replace(source: &Path, target: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let src: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if src[..src.len().saturating_sub(1)].contains(&0)
        || dst[..dst.len().saturating_sub(1)].contains(&0)
    {
        return Err("Vault 오리진 교체 경로가 올바르지 않습니다.".into());
    }
    unsafe {
        MoveFileExW(
            windows::core::PCWSTR(src.as_ptr()),
            windows::core::PCWSTR(dst.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|_| "Vault 오리진 파일 교체에 실패했습니다.".to_owned())
}

#[cfg(not(windows))]
fn atomic_replace(source: &Path, target: &Path) -> Result<(), String> {
    fs::rename(source, target).map_err(|_| "Vault 오리진 파일 교체에 실패했습니다.".into())
}

/// Parses and validates `vault.origins.json` directly from an already-opened reader
/// using the strict byte cap and schema validator.
pub fn load_origins_from_reader<R: Read>(reader: R) -> Result<VaultOriginsStore, String> {
    let mut data = Vec::new();
    reader
        .take((MAX_ORIGINS_FILE_BYTES + 1) as u64)
        .read_to_end(&mut data)
        .map_err(|_| "Vault 오리진 파일을 읽지 못했습니다.".to_owned())?;
    if data.len() > MAX_ORIGINS_FILE_BYTES {
        return Err("Vault 오리진 파일 크기가 허용 한도를 넘었습니다.".into());
    }
    let store: VaultOriginsStore = serde_json::from_slice(&data)
        .map_err(|_| "Vault 오리진 파일 형식이 손상되었습니다.".to_owned())?;
    validate_origins_store(&store)?;
    Ok(store)
}

/// Loads `<profile_dir>/naru/vault.origins.json` with anti-reparse, anti-hardlink, size cap,
/// and strict schema validation. Returns an empty v1 store if the file does not exist yet.
pub fn load_origins(profile_dir: &Path) -> Result<VaultOriginsStore, String> {
    let dir = origins_dir(profile_dir);
    let path = origins_path(profile_dir);
    if !dir.exists() {
        return Ok(VaultOriginsStore::default());
    }
    #[cfg(windows)]
    verify_no_reparse_dir(&dir)?;

    let Some(file) = open_regular_file_checked(&path)? else {
        return Ok(VaultOriginsStore::default());
    };
    load_origins_from_reader(file)
}

/// Persists `<profile_dir>/naru/vault.origins.json` atomically with Windows NTFS `PROTECTED_DACL`,
/// anti-reparse, and anti-hardlink protections.
pub fn save_origins(profile_dir: &Path, store: &VaultOriginsStore) -> Result<(), String> {
    validate_origins_store(store)?;
    let bytes = serde_json::to_vec_pretty(store)
        .map_err(|_| "Vault 오리진 정보를 직렬화하지 못했습니다.".to_owned())?;
    if bytes.len() > MAX_ORIGINS_FILE_BYTES {
        return Err("Vault 오리진 파일 크기가 허용 한도를 넘었습니다.".into());
    }

    let dir = origins_dir(profile_dir);
    let temp_name = format!("vault.origins.tmp-{}", uuid::Uuid::new_v4());

    #[cfg(windows)]
    {
        let abs_dir = std::path::absolute(&dir)
            .map_err(|_| "Vault 폴더 절대 경로를 확인하지 못했습니다.".to_owned())?;
        // Enforces anti-reparse on all ancestors and applies strict PROTECTED_DACL on NTFS volumes.
        let held = crate::windows_security::prepare_private_directory(
            &abs_dir,
            crate::windows_security::AclPolicy::default(),
        )
        .map_err(|_| "Vault 폴더의 보안 권한을 설정하지 못했습니다.".to_owned())?;
        verify_no_reparse_dir(held.path())?;

        let temp_in_held = held.path().join(&temp_name);
        let target_in_held = held.path().join(ORIGINS_FILE);

        // If an existing target file is present, verify it is neither a reparse point nor hardlinked.
        if let Some(existing_handle) = open_regular_file_checked(&target_in_held)? {
            drop(existing_handle);
        }

        let write_result = (|| -> Result<(), String> {
            let mut file = held
                .open_private_file(&temp_name, false)
                .map_err(|_| "임시 Vault 오리진 파일을 만들지 못했습니다.".to_owned())?;
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| "Vault 오리진 파일을 기록하지 못했습니다.".to_owned())?;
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
        fs::create_dir_all(&dir)
            .map_err(|_| "Vault 폴더를 만들지 못했습니다.".to_owned())?;
        if let Some(existing_handle) = open_regular_file_checked(&target)? {
            drop(existing_handle);
        }
        let write_result = (|| -> Result<(), String> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
                .map_err(|_| "임시 Vault 오리진 파일을 만들지 못했습니다.".to_owned())?;
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| "Vault 오리진 파일을 기록하지 못했습니다.".to_owned())?;
            drop(file);
            atomic_replace(&temp_path, &target)
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        write_result
    }
}

/// Associates an existing Vault entry with a canonical origin and optional display username label.
pub fn bind_origin(
    profile_dir: &Path,
    entries: &BTreeMap<String, String>,
    entry_name: &str,
    raw_origin: &str,
    username_label: Option<&str>,
    now_unix: u64,
) -> Result<VaultOriginsStore, String> {
    let valid_name = validate_entry_name(entry_name)?;
    if valid_name.chars().any(is_bidi_or_format_char) {
        return Err("항목 이름에 허용되지 않은 서식 문자가 포함되어 있습니다.".into());
    }
    if !entries.contains_key(valid_name) {
        return Err("연결할 Vault 항목을 찾을 수 없습니다.".into());
    }
    let origin = canonicalize_binding_origin(raw_origin)?;
    let label = sanitize_username_label(username_label)?;

    let mut store = load_origins(profile_dir)?;
    if !store.bindings.contains_key(valid_name) && store.bindings.len() >= MAX_NAMES {
        return Err("Vault 오리진 연결 수가 최대 허용치(32개)에 도달했습니다.".into());
    }
    store.bindings.insert(
        valid_name.to_owned(),
        OriginBinding {
            origin,
            username_label: label,
            updated_at_unix: now_unix,
        },
    );
    touch_entry_timestamp(&mut store, valid_name, now_unix)?;
    save_origins(profile_dir, &store)?;
    Ok(store)
}

/// Removes an origin binding for `entry_name`, updates `entry_timestamps` with `now_unix`, and persists.
pub fn unbind_origin_with_timestamp(
    profile_dir: &Path,
    entry_name: &str,
    now_unix: u64,
) -> Result<VaultOriginsStore, String> {
    let valid_name = validate_entry_name(entry_name)?;
    let mut store = load_origins(profile_dir)?;
    if store.bindings.remove(valid_name).is_some() {
        let _ = touch_entry_timestamp(&mut store, valid_name, now_unix);
        save_origins(profile_dir, &store)?;
    }
    Ok(store)
}

/// Removes an origin binding for `entry_name` and persists the updated store (updating timestamp).
pub fn unbind_origin(profile_dir: &Path, entry_name: &str) -> Result<VaultOriginsStore, String> {
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_secs().max(1));
    unbind_origin_with_timestamp(profile_dir, entry_name, now_unix)
}

/// Removes origin bindings and live entry timestamps whose Vault entry no longer exists in `entries`.
pub fn prune_orphan_origins(
    profile_dir: &Path,
    entries: &BTreeMap<String, String>,
) -> Result<(), String> {
    let mut store = load_origins(profile_dir)?;
    let before = (store.bindings.len(), store.entry_timestamps.len());
    store.bindings.retain(|k, _| entries.contains_key(k));
    store.entry_timestamps.retain(|k, _| entries.contains_key(k));
    if (store.bindings.len(), store.entry_timestamps.len()) != before {
        save_origins(profile_dir, &store)?;
    }
    Ok(())
}

/// Per-audit ephemeral 32-byte HMAC-SHA256 tag wiped via `write_volatile(0)` on `Drop`.
struct EphemeralTag([u8; 32]);

impl Drop for EphemeralTag {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

fn ct_eq_tag(a: &EphemeralTag, b: &EphemeralTag) -> bool {
    let mut diff = 0u8;
    for (&x, &y) in a.0.iter().zip(b.0.iter()) {
        diff |= x ^ y;
    }
    let equal = unsafe { std::ptr::read_volatile(&diff) == 0 };
    compiler_fence(Ordering::SeqCst);
    equal
}

/// RFC 2104 HMAC-SHA256 using `sha2::Sha256` with volatile zeroization of key/pad buffers.
fn hmac_sha256_ephemeral(key: &[u8], data: &[u8]) -> EphemeralTag {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let mut h = Sha256::new();
        h.update(key);
        let digest = h.finalize();
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for idx in 0..BLOCK_SIZE {
        ipad[idx] ^= key_block[idx];
        opad[idx] ^= key_block[idx];
    }

    let mut inner_hasher = Sha256::new();
    inner_hasher.update(ipad);
    inner_hasher.update(data);
    let mut inner_digest = [0u8; 32];
    inner_digest.copy_from_slice(&inner_hasher.finalize());

    let mut outer_hasher = Sha256::new();
    outer_hasher.update(opad);
    outer_hasher.update(inner_digest);
    let mut tag = [0u8; 32];
    tag.copy_from_slice(&outer_hasher.finalize());

    wipe(&mut key_block);
    wipe(&mut ipad);
    wipe(&mut opad);
    wipe(&mut inner_digest);
    EphemeralTag(tag)
}

/// Zeroizing buffer for transient scalar code points used during entropy calculation.
struct ZeroizingScalars(Vec<u32>);

impl Drop for ZeroizingScalars {
    fn drop(&mut self) {
        wipe(&mut self.0);
        for uninit in self.0.spare_capacity_mut() {
            unsafe { std::ptr::write_volatile(uninit.as_mut_ptr(), 0) };
        }
        compiler_fence(Ordering::SeqCst);
    }
}

struct PasswordMetrics {
    char_count: usize,
    whitespace_only: bool,
    single_class: bool,
    estimated_entropy_bits: f64,
}

fn length_bucket(char_count: usize) -> &'static str {
    if char_count < 8 {
        "lt8"
    } else if char_count < MIN_STRONG_PASSWORD_CHARS {
        "8_11"
    } else if char_count < 16 {
        "12_15"
    } else {
        "16_plus"
    }
}

fn analyze_utf16le_password(raw_utf16le: &[u8]) -> PasswordMetrics {
    let units = raw_utf16le
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]));

    let mut char_count = 0usize;
    let mut non_ws_count = 0usize;
    let mut has_lower = false;
    let mut has_upper = false;
    let mut has_digit = false;
    let mut has_ascii_sym = false;
    let mut has_non_ascii = false;

    let mut repeat_runs = 0usize;
    let mut seq_runs = 0usize;
    let mut prev_cp: Option<u32> = None;
    let mut prev_delta: Option<i64> = None;
    let mut seen_unique = ZeroizingScalars(Vec::with_capacity(raw_utf16le.len() / 2));

    for decoded in char::decode_utf16(units) {
        let ch = decoded.unwrap_or(char::REPLACEMENT_CHARACTER);
        let cp = ch as u32;
        char_count += 1;
        if !ch.is_whitespace() {
            non_ws_count += 1;
        }
        if ch.is_ascii_lowercase() {
            has_lower = true;
        } else if ch.is_ascii_uppercase() {
            has_upper = true;
        } else if ch.is_ascii_digit() {
            has_digit = true;
        } else if ch.is_ascii() {
            has_ascii_sym = true;
        } else {
            has_non_ascii = true;
        }

        if let Some(prev) = prev_cp {
            let delta = i64::from(cp) - i64::from(prev);
            if delta == 0 {
                repeat_runs += 1;
            } else if (delta == 1 || delta == -1) && prev_delta == Some(delta) {
                seq_runs += 1;
            }
            prev_delta = Some(delta);
        }
        prev_cp = Some(cp);

        if !seen_unique.0.contains(&cp) {
            seen_unique.0.push(cp);
        }
    }

    let unique_count = seen_unique.0.len();
    drop(seen_unique);
    // Wipe stack scalar variables before returning.
    if let Some(ref mut v) = prev_cp {
        unsafe { std::ptr::write_volatile(v, 0) };
    }
    if let Some(ref mut d) = prev_delta {
        unsafe { std::ptr::write_volatile(d, 0) };
    }
    compiler_fence(Ordering::SeqCst);

    let whitespace_only = char_count == 0 || non_ws_count == 0;
    let classes = usize::from(has_lower)
        + usize::from(has_upper)
        + usize::from(has_digit)
        + usize::from(has_ascii_sym)
        + usize::from(has_non_ascii);
    let single_class = !whitespace_only && classes <= 1;

    let mut pool = 0usize;
    if has_lower {
        pool += 26;
    }
    if has_upper {
        pool += 26;
    }
    if has_digit {
        pool += 10;
    }
    if has_ascii_sym {
        pool += 33;
    }
    if has_non_ascii {
        pool += 128;
    }

    let estimated_entropy_bits = if whitespace_only || pool <= 1 {
        0.0
    } else {
        let penalized = (char_count as f64)
            - 0.75 * (repeat_runs as f64)
            - 0.65 * (seq_runs as f64);
        let unique_cap = (unique_count as f64) * 1.5;
        let effective_len = penalized.min(unique_cap).max(0.0);
        effective_len * (pool as f64).log2()
    };

    PasswordMetrics {
        char_count,
        whitespace_only,
        single_class,
        estimated_entropy_bits,
    }
}

/// Runs an offline, zero-plaintext health audit across all Vault entries.
///
/// Plaintext values are decrypted strictly transiently inside `Secret` buffers, analyzed for
/// length, entropy, single-class weakness, reuse (via per-audit ephemeral HMAC-SHA256), and
/// missing companion TOTP coverage, then immediately volatile-wiped.
pub fn audit_vault_health(
    entries: &BTreeMap<String, String>,
    origins: &VaultOriginsStore,
    dek: Option<&VaultDek>,
) -> Result<VaultHealthReport, String> {
    let mut ephemeral_key = Secret(vec![0u8; 32]);
    OsRng
        .try_fill_bytes(&mut ephemeral_key.0)
        .map_err(|_| "감사 임시 키를 생성하지 못했습니다.".to_owned())?;

    let mut totp_names_lower: HashSet<String> = HashSet::new();
    let mut totp_origins: HashSet<&str> = HashSet::new();
    for (entry_name, stored) in entries {
        if stored.starts_with(TOTP_PREFIX) {
            totp_names_lower.insert(entry_name.to_lowercase());
            if let Some(binding) = origins.bindings.get(entry_name) {
                totp_origins.insert(binding.origin.as_str());
            }
        }
    }

    let mut items: Vec<VaultItemHealth> = Vec::with_capacity(entries.len());
    let mut password_tags: Vec<(usize, EphemeralTag)> = Vec::new();
    let mut password_entries = 0usize;
    let mut totp_entries = 0usize;

    for (entry_name, stored) in entries {
        let is_totp = stored.starts_with(TOTP_PREFIX);
        let binding = origins.bindings.get(entry_name);
        let has_origin_binding = binding.is_some();

        if is_totp {
            totp_entries += 1;
            items.push(VaultItemHealth {
                name: entry_name.clone(),
                is_totp: true,
                char_length_bucket: "totp",
                flags: Vec::new(),
                reuse_group_id: None,
                has_origin_binding,
                has_companion_totp: true,
            });
            continue;
        }

        password_entries += 1;
        let plain = unlock_with_dek(entry_name, stored, dek)?;
        let tag = hmac_sha256_ephemeral(ephemeral_key.as_bytes(), plain.as_bytes());
        let metrics = analyze_utf16le_password(plain.as_bytes());
        // Drop and volatile-zeroize plaintext immediately after computing metrics and HMAC tag.
        drop(plain);

        let mut flags = Vec::new();
        if metrics.whitespace_only {
            flags.push(HealthFlag::WhitespaceOnly);
        }
        if metrics.char_count < MIN_STRONG_PASSWORD_CHARS {
            flags.push(HealthFlag::TooShort);
        }
        if metrics.estimated_entropy_bits < MIN_ENTROPY_BITS_FAIR {
            flags.push(HealthFlag::LowEntropy);
        }
        if metrics.single_class {
            flags.push(HealthFlag::SingleClass);
        }

        let lower_name = entry_name.to_lowercase();
        let has_companion_totp = totp_names_lower.contains(&format!("{lower_name} (totp)"))
            || totp_names_lower.contains(&format!("{lower_name} totp"))
            || binding.is_some_and(|b| totp_origins.contains(b.origin.as_str()));
        if !has_companion_totp {
            flags.push(HealthFlag::MissingTotp);
        }

        let item_index = items.len();
        items.push(VaultItemHealth {
            name: entry_name.clone(),
            is_totp: false,
            char_length_bucket: length_bucket(metrics.char_count),
            flags,
            reuse_group_id: None,
            has_origin_binding,
            has_companion_totp,
        });
        password_tags.push((item_index, tag));
    }

    // Group reused passwords in deterministic entry-name order without storing any hash/tag in output.
    let mut assigned = vec![false; password_tags.len()];
    let mut next_group_id: u16 = 1;
    for i in 0..password_tags.len() {
        if assigned[i] {
            continue;
        }
        let mut group_members = vec![i];
        for j in (i + 1)..password_tags.len() {
            if !assigned[j] && ct_eq_tag(&password_tags[i].1, &password_tags[j].1) {
                group_members.push(j);
            }
        }
        if group_members.len() >= 2 {
            let gid = next_group_id;
            next_group_id = next_group_id.saturating_add(1);
            for member_pos in group_members {
                assigned[member_pos] = true;
                let item_idx = password_tags[member_pos].0;
                items[item_idx].reuse_group_id = Some(gid);
                if !items[item_idx].flags.contains(&HealthFlag::Reused) {
                    items[item_idx].flags.push(HealthFlag::Reused);
                }
            }
        }
    }

    // Explicitly drop ephemeral tags and key before assembling final report.
    drop(password_tags);
    drop(ephemeral_key);

    let mut short_count = 0usize;
    let mut low_entropy_count = 0usize;
    let mut single_class_count = 0usize;
    let mut weak_count = 0usize;
    let mut reused_count = 0usize;
    let mut missing_totp_count = 0usize;

    for item in &items {
        if item.is_totp {
            continue;
        }
        let is_short = item.flags.contains(&HealthFlag::TooShort);
        let is_low_entropy = item.flags.contains(&HealthFlag::LowEntropy);
        let is_single_class = item.flags.contains(&HealthFlag::SingleClass);
        let is_ws = item.flags.contains(&HealthFlag::WhitespaceOnly);
        let is_reused = item.flags.contains(&HealthFlag::Reused);
        let is_missing_totp = item.flags.contains(&HealthFlag::MissingTotp);

        if is_short {
            short_count += 1;
        }
        if is_low_entropy {
            low_entropy_count += 1;
        }
        if is_single_class {
            single_class_count += 1;
        }
        if is_short || is_low_entropy || is_single_class || is_ws {
            weak_count += 1;
        }
        if is_reused {
            reused_count += 1;
        }
        if is_missing_totp {
            missing_totp_count += 1;
        }
    }

    let score = if password_entries == 0 {
        100u8
    } else {
        let denom = password_entries as f64;
        let penalty = 25.0 * (short_count as f64 / denom)
            + 20.0 * (low_entropy_count as f64 / denom)
            + 15.0 * (single_class_count as f64 / denom)
            + 30.0 * (reused_count as f64 / denom);
        (100.0 - penalty).round().clamp(0.0, 100.0) as u8
    };

    Ok(VaultHealthReport {
        score,
        total_entries: entries.len(),
        password_entries,
        totp_entries,
        weak_count,
        short_count,
        reused_count,
        missing_totp_count,
        items,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell_core::vault::seal_with_dek;

    fn temp_profile(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "naru-vault-health-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn canonicalize_binding_origin_accepts_https_and_loopback_and_rejects_unsafe() {
        assert_eq!(
            canonicalize_binding_origin("HTTPS://Login.Example.COM:443/signin?next=/").unwrap(),
            "https://login.example.com"
        );
        assert_eq!(
            canonicalize_binding_origin("https://login.example.com:8443/auth").unwrap(),
            "https://login.example.com:8443"
        );
        assert_eq!(
            canonicalize_binding_origin("http://localhost:8080/login").unwrap(),
            "http://localhost:8080"
        );
        assert_eq!(
            canonicalize_binding_origin("http://127.0.0.1:80/login").unwrap(),
            "http://127.0.0.1"
        );

        for bad in [
            "",
            "http://example.com/login",
            "https://user:pass@example.com",
            "javascript:alert(1)",
            "file:///C:/login.html",
            "https://example.com/\u{202E}evil",
            "https://example.com/\n",
        ] {
            assert!(
                canonicalize_binding_origin(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn sanitize_username_label_rejects_control_bidi_and_overlong() {
        assert_eq!(sanitize_username_label(None).unwrap(), None);
        assert_eq!(sanitize_username_label(Some("   ")).unwrap(), None);
        assert_eq!(
            sanitize_username_label(Some("  alice@example.com  ")).unwrap(),
            Some("alice@example.com".to_owned())
        );
        assert!(sanitize_username_label(Some("alice\u{202E}bob")).is_err());
        assert!(sanitize_username_label(Some("alice\nbob")).is_err());
        let too_long = "a".repeat(MAX_USERNAME_LABEL_CHARS + 1);
        assert!(sanitize_username_label(Some(&too_long)).is_err());
    }

    #[test]
    fn origins_store_roundtrips_binds_unbinds_and_prunes_orphans() {
        let profile = temp_profile("origins");
        let mut entries = BTreeMap::new();
        entries.insert("GitHub".to_owned(), "sealed-a".to_owned());
        entries.insert("Work".to_owned(), "sealed-b".to_owned());

        let store = bind_origin(
            &profile,
            &entries,
            "GitHub",
            "https://github.com/login",
            Some("octocat"),
            1_700_000_000,
        )
        .unwrap();
        assert_eq!(store.bindings["GitHub"].origin, "https://github.com");
        assert_eq!(
            store.bindings["GitHub"].username_label.as_deref(),
            Some("octocat")
        );

        // Unknown entry fails closed
        assert!(bind_origin(
            &profile,
            &entries,
            "Missing",
            "https://example.com",
            None,
            1_700_000_001,
        )
        .is_err());

        let reloaded = load_origins(&profile).unwrap();
        assert_eq!(reloaded, store);

        // Orphan pruning removes deleted entries
        entries.remove("GitHub");
        prune_orphan_origins(&profile, &entries).unwrap();
        assert!(load_origins(&profile).unwrap().bindings.is_empty());

        let _ = fs::remove_dir_all(&profile);
    }

    #[test]
    fn audit_detects_weak_reused_missing_totp_without_leaking_plaintext() {
        let mut entries = BTreeMap::new();
        let strong_pw = "K9#mP2@xL7$vQ4&z";
        let weak_reused = "123456789012";
        let short_pw = "abc123";

        let s1 = Secret::from_utf16le_str(strong_pw);
        let s2 = Secret::from_utf16le_str(weak_reused);
        let s3 = Secret::from_utf16le_str(weak_reused);
        let s4 = Secret::from_utf16le_str(short_pw);
        let s_totp = Secret::from_utf16le_str("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");

        entries.insert(
            "Primary".to_owned(),
            seal_with_dek("Primary", s1.as_bytes(), false, None).unwrap(),
        );
        entries.insert(
            "Primary (TOTP)".to_owned(),
            seal_with_dek("Primary (TOTP)", s_totp.as_bytes(), true, None).unwrap(),
        );
        entries.insert(
            "ReuseA".to_owned(),
            seal_with_dek("ReuseA", s2.as_bytes(), false, None).unwrap(),
        );
        entries.insert(
            "ReuseB".to_owned(),
            seal_with_dek("ReuseB", s3.as_bytes(), false, None).unwrap(),
        );
        entries.insert(
            "ShortSite".to_owned(),
            seal_with_dek("ShortSite", s4.as_bytes(), false, None).unwrap(),
        );

        let origins = VaultOriginsStore::default();
        let report = audit_vault_health(&entries, &origins, None).unwrap();

        assert_eq!(report.total_entries, 5);
        assert_eq!(report.password_entries, 4);
        assert_eq!(report.totp_entries, 1);
        assert_eq!(report.reused_count, 2);
        assert_eq!(report.short_count, 1);
        assert_eq!(report.missing_totp_count, 3);
        assert!(report.score < 100);

        let primary = report.items.iter().find(|i| i.name == "Primary").unwrap();
        assert!(primary.flags.is_empty());
        assert!(primary.has_companion_totp);
        assert_eq!(primary.char_length_bucket, "16_plus");

        let reuse_a = report.items.iter().find(|i| i.name == "ReuseA").unwrap();
        let reuse_b = report.items.iter().find(|i| i.name == "ReuseB").unwrap();
        assert!(reuse_a.flags.contains(&HealthFlag::Reused));
        assert!(reuse_a.flags.contains(&HealthFlag::SingleClass));
        assert!(reuse_a.flags.contains(&HealthFlag::LowEntropy));
        assert!(reuse_a.flags.contains(&HealthFlag::MissingTotp));
        assert_eq!(reuse_a.reuse_group_id, Some(1));
        assert_eq!(reuse_b.reuse_group_id, Some(1));

        // Ensure zero plaintext leakage in serialized JSON and Debug representation
        let json_text = serde_json::to_string(&report).unwrap();
        let debug_text = format!("{report:?}");
        for secret in [strong_pw, weak_reused, short_pw, "GEZDGNBVGY3TQOJQ"] {
            assert!(!json_text.contains(secret));
            assert!(!debug_text.contains(secret));
        }
    }

    #[test]
    fn v1_origins_json_loads_cleanly_and_tombstones_prune_oldest_at_limit() {
        // Backward compatibility: legacy v1 vault.origins.json without entry_timestamps/tombstones
        let v1_json = br#"{
          "version": 1,
          "bindings": {
            "GitHub": {
              "origin": "https://github.com",
              "username_label": "octocat",
              "updated_at_unix": 1700000000
            }
          }
        }"#;
        let mut store = load_origins_from_reader(&v1_json[..]).unwrap();
        assert!(store.entry_timestamps.is_empty());
        assert!(store.tombstones.is_empty());
        // Serializing without timestamps/tombstones omits empty maps cleanly
        let reserialized = serde_json::to_string(&store).unwrap();
        assert!(!reserialized.contains("entry_timestamps"));
        assert!(!reserialized.contains("tombstones"));

        // Touching unbound item records timestamp and clears tombstone
        touch_entry_timestamp(&mut store, "UnboundNote", 500).unwrap();
        assert_eq!(store.entry_timestamps.get("UnboundNote"), Some(&500));

        // Recording tombstone removes entry_timestamps + bindings and enforces FIFO pruning > 128
        record_entry_tombstone(&mut store, "GitHub", 600).unwrap();
        assert!(!store.bindings.contains_key("GitHub"));
        assert!(!store.entry_timestamps.contains_key("GitHub"));
        assert_eq!(store.tombstones.get("GitHub"), Some(&600));

        for idx in 0..(MAX_SYNC_TOMBSTONES + 5) {
            record_entry_tombstone(&mut store, &format!("Tomb-{idx:03}"), 1000 + idx as u64).unwrap();
        }
        assert_eq!(store.tombstones.len(), MAX_SYNC_TOMBSTONES);
        // Oldest ("GitHub" @ 600, Tomb-000..004) were evicted; newest survive
        assert!(!store.tombstones.contains_key("GitHub"));
        assert!(!store.tombstones.contains_key("Tomb-000"));
        assert!(store.tombstones.contains_key(&format!("Tomb-{:03}", MAX_SYNC_TOMBSTONES + 4)));

        // Validation rejects BiDi keys and oversized tombstone maps
        let mut invalid = VaultOriginsStore::default();
        invalid.entry_timestamps.insert("bad\u{202E}name".into(), 1);
        assert!(validate_origins_store(&invalid).is_err());

        let mut too_many_tombs = VaultOriginsStore::default();
        for idx in 0..=MAX_SYNC_TOMBSTONES {
            too_many_tombs.tombstones.insert(format!("t-{idx}"), idx as u64);
        }
        assert!(validate_origins_store(&too_many_tombs).is_err());
    }
}
