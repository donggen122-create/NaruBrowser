//! Naru Vault portable backup format. The authenticated header is the
//! eight-byte magic/version, a 16-byte salt, then a 12-byte AES-GCM nonce
//! (36 bytes total, bound as AES-256-GCM AAD).
//!
//! The encrypted body begins with a u8 entry count followed by records containing
//! little-endian u16 name and value byte lengths, a UTF-8 name and the
//! original UTF-16LE value. In v2 and v3 the top bit of the value length marks
//! TOTP enrollments, and the remaining 15 bits hold the exact byte length.
//! In v3 (`NARUVLT\x03`), the entries section is immediately followed inside the
//! same authenticated ciphertext by an OriginBinding metadata section.
//! Backups without origin bindings are written as v1 (ordinary) or v2 (with TOTP)
//! for full backward compatibility.

use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    mem::{size_of, MaybeUninit},
    num::NonZeroU32,
    path::Path,
};

#[cfg(test)]
use base64::{engine::general_purpose::STANDARD, Engine as _};
use ring::{
    aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN},
    pbkdf2::{self, PBKDF2_HMAC_SHA256},
    rand::{SecureRandom, SystemRandom},
};
use serde::Serialize;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use windows::{
    core::{HRESULT, PCWSTR},
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS},
        Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH},
    },
};

#[cfg(test)]
use super::credentials;
use super::{
    health::{self, OriginBinding, VaultOriginsStore},
    lock::VaultDek,
    name, seal_with_dek, totp, unlock_with_dek, Entries, Secret, MAX_NAMES, MAX_NAME_CHARS,
    MAX_SEALED_CHARS, MAX_VALUE_BYTES, TOTP_PREFIX,
};

const MAGIC_V1: &[u8; 8] = b"NARUVLT\x01";
const MAGIC_V2: &[u8; 8] = b"NARUVLT\x02";
const MAGIC_V3: &[u8; 8] = b"NARUVLT\x03";
const TOTP_FLAG: u16 = 1 << 15;
const SALT_BYTES: usize = 16;
const NONCE_START: usize = MAGIC_V1.len() + SALT_BYTES;
const HEADER_BYTES: usize = NONCE_START + NONCE_LEN;
const TAG_BYTES: usize = 16;
const MIN_FILE_BYTES: usize = HEADER_BYTES + TAG_BYTES;
const KEY_BYTES: usize = 32;
const ROUNDS: NonZeroU32 = match NonZeroU32::new(600_000) {
    Some(rounds) => rounds,
    None => unreachable!(),
};
const MIN_PASS_BYTES: usize = 12 * size_of::<u16>();
const MAX_NAME_BYTES: usize = MAX_NAME_CHARS * 4;
const MAX_USERNAME_LABEL_BYTES: usize = health::MAX_USERNAME_LABEL_CHARS * 4;
const ORIGIN_RECORD_FIXED_BYTES: usize = 2 + 2 + 2 + 8;
const MAX_ENTRIES_PAYLOAD_BYTES: usize = 1 + MAX_NAMES * (4 + MAX_NAME_BYTES + MAX_VALUE_BYTES);
const MAX_ORIGINS_PAYLOAD_BYTES: usize =
    1 + MAX_NAMES * (ORIGIN_RECORD_FIXED_BYTES + MAX_NAME_BYTES + health::MAX_ORIGIN_BYTES + MAX_USERNAME_LABEL_BYTES);
const MAX_V1_V2_FILE_BYTES: usize = HEADER_BYTES + MAX_ENTRIES_PAYLOAD_BYTES + TAG_BYTES;
const MAX_PAYLOAD_BYTES: usize = MAX_ENTRIES_PAYLOAD_BYTES + MAX_ORIGINS_PAYLOAD_BYTES;
const MAX_FILE_BYTES: usize = HEADER_BYTES + MAX_PAYLOAD_BYTES + TAG_BYTES;

const FORMAT: &str = "백업 암호를 확인하거나 손상되지 않은 나루 Vault 백업 파일을 선택하세요.";
const EMPTY: &str = "백업할 Vault 항목이 없습니다.";
const PASS: &str = "백업 암호를 12자 이상 입력하세요.";
const CRYPTO: &str = "Vault 백업을 암호화하지 못했습니다. 다시 시도하세요.";
const VAULT_VALUE: &str = "Vault에서 백업할 값을 읽지 못했습니다.";
const PROTECT: &str = "복원할 값을 Windows Vault 형식으로 보호하지 못했습니다.";
const READ: &str = "Vault 백업 파일을 읽지 못했습니다. 파일과 읽기 권한을 확인하세요.";
const WRITE: &str = "Vault 백업 파일을 저장하지 못했습니다. 저장 위치와 쓰기 권한을 확인하세요.";
const EXISTS: &str = "이미 있는 파일입니다. 새 백업 파일 이름을 선택하세요.";
const REPARSE_ERR: &str = "보안상 심볼릭 링크 또는 리파스 포인트 백업 경로는 허용되지 않습니다.";
const HARDLINK_ERR: &str = "보안상 하드링크된 백업 파일은 허용되지 않습니다.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormatVersion {
    V1,
    V2,
    V3,
}

impl FormatVersion {
    fn from_magic(magic: &[u8]) -> Option<Self> {
        if magic == MAGIC_V1 {
            Some(Self::V1)
        } else if magic == MAGIC_V2 {
            Some(Self::V2)
        } else if magic == MAGIC_V3 {
            Some(Self::V3)
        } else {
            None
        }
    }

    const fn as_u8(self) -> u8 {
        match self {
            Self::V1 => 1,
            Self::V2 => 2,
            Self::V3 => 3,
        }
    }

    const fn supports_totp(self) -> bool {
        matches!(self, Self::V2 | Self::V3)
    }

    const fn includes_origins(self) -> bool {
        matches!(self, Self::V3)
    }

    const fn max_file_bytes(self) -> usize {
        match self {
            Self::V1 | Self::V2 => MAX_V1_V2_FILE_BYTES,
            Self::V3 => MAX_FILE_BYTES,
        }
    }
}

/// Non-secret metadata parsed from a `.naruvault` header without decrypting
/// or exposing salt, nonce, or plaintext values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupHeaderInfo {
    pub format_version: u8,
    pub file_bytes: u64,
    pub includes_origins: bool,
    pub supports_totp: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RestoreOutcome {
    pub imported: usize,
    pub skipped: usize,
    pub origins_imported: usize,
    pub origins_repaired: usize,
    pub format_version: u8,
}

struct Record<'a> {
    value: &'a [u8],
    is_totp: bool,
}

struct DecodedBackup<'a> {
    items: BTreeMap<&'a str, Record<'a>>,
    origins: BTreeMap<String, OriginBinding>,
}

/// Inspects the 36-byte header of a `.naruvault` file on a single handle-verified
/// regular disk file without decrypting or exposing salt/nonce/plaintext.
pub fn inspect_backup_header(path: &Path) -> Result<BackupHeaderInfo, String> {
    let (mut file, file_bytes) = open_backup_file_checked(path)?;
    let mut header = Secret(vec![0u8; HEADER_BYTES]);
    file.read_exact(&mut header.0).map_err(|_| FORMAT)?;
    let version = FormatVersion::from_magic(&header.0[..MAGIC_V1.len()]).ok_or(FORMAT)?;
    if file_bytes > version.max_file_bytes() as u64 {
        return Err(FORMAT.into());
    }
    Ok(BackupHeaderInfo {
        format_version: version.as_u8(),
        file_bytes,
        includes_origins: version.includes_origins(),
        supports_totp: version.supports_totp(),
    })
}

#[cfg(test)]
pub(super) fn export(entries: &Entries, pass: &Secret, path: &Path) -> Result<usize, String> {
    export_with_dek(entries, pass, path, None)
}

#[cfg(test)]
pub(super) fn export_with_dek(
    entries: &Entries,
    pass: &Secret,
    path: &Path,
    dek: Option<&VaultDek>,
) -> Result<usize, String> {
    export_with_origins_and_dek(entries, None, pass, path, dek)
}

pub(super) fn export_with_origins_and_dek(
    entries: &Entries,
    origins: Option<&VaultOriginsStore>,
    pass: &Secret,
    path: &Path,
    dek: Option<&VaultDek>,
) -> Result<usize, String> {
    if entries.is_empty() {
        return Err(EMPTY.into());
    }
    validate_pass(pass)?;
    if path.symlink_metadata().is_ok() {
        return Err(EXISTS.into());
    }
    let (magic, mut payload) = encode_with_origins_and_dek(entries, origins, dek)?;
    let header = seal(pass, magic, &mut payload)?;
    write_new(path, &header, &payload.0)?;
    Ok(entries.len())
}

#[cfg(test)]
pub(super) fn restore(
    entries: &mut Entries,
    pass: &Secret,
    path: &Path,
) -> Result<(usize, usize), String> {
    restore_with_dek(entries, pass, path, None)
}

#[cfg(test)]
pub(super) fn restore_with_dek(
    entries: &mut Entries,
    pass: &Secret,
    path: &Path,
    dek: Option<&VaultDek>,
) -> Result<(usize, usize), String> {
    let mut ignored_origins = VaultOriginsStore::default();
    let outcome =
        restore_with_origins_and_dek(entries, &mut ignored_origins, pass, path, dek)?;
    Ok((outcome.imported, outcome.skipped))
}

pub(super) fn restore_with_origins_and_dek(
    entries: &mut Entries,
    origins: &mut VaultOriginsStore,
    pass: &Secret,
    path: &Path,
    dek: Option<&VaultDek>,
) -> Result<RestoreOutcome, String> {
    validate_pass(pass)?;
    let mut contents = read_file(path)?;
    let (version, plain) = open(pass, &mut contents)?;
    let decoded = decode(plain, version)?;

    let skipped = decoded
        .items
        .keys()
        .filter(|key| entries.contains_key(**key))
        .count();
    let added = decoded.items.len().saturating_sub(skipped);
    let total_after = entries
        .len()
        .checked_add(added)
        .ok_or_else(|| format!("복원하면 Vault의 최대 항목 수({MAX_NAMES}개)를 초과합니다."))?;
    if total_after > MAX_NAMES {
        return Err(format!(
            "복원하면 Vault의 최대 항목 수({MAX_NAMES}개)를 초과합니다."
        ));
    }

    // Stage ALL entry mutations and origin bindings locally before committing atomically via swap.
    let mut staged_entries = entries.clone();
    let mut staged_origins = origins.clone();
    staged_origins.version = health::ORIGINS_SCHEMA_VERSION;

    for (key, record) in decoded.items {
        if staged_entries.contains_key(key) {
            continue;
        }
        let encoded = seal_with_dek(key, record.value, record.is_totp, dek)
            .map_err(|_| PROTECT.to_owned())?;
        staged_entries.insert(key.to_owned(), encoded);
    }

    let mut origins_imported = 0usize;
    let mut origins_repaired = 0usize;
    for (key, binding) in decoded.origins {
        if !staged_entries.contains_key(&key) {
            return Err(FORMAT.into());
        }
        if staged_origins.bindings.contains_key(&key) {
            continue;
        }
        if staged_origins.bindings.len() >= MAX_NAMES {
            return Err(format!(
                "복원하면 Vault의 최대 오리진 연결 수({MAX_NAMES}개)를 초과합니다."
            ));
        }
        let existed_locally = entries.contains_key(&key);
        staged_origins.bindings.insert(key, binding);
        if existed_locally {
            origins_repaired += 1;
        } else {
            origins_imported += 1;
        }
    }

    std::mem::swap(entries, &mut staged_entries);
    std::mem::swap(origins, &mut staged_origins);

    Ok(RestoreOutcome {
        imported: added,
        skipped,
        origins_imported,
        origins_repaired,
        format_version: version.as_u8(),
    })
}

fn validate_pass(pass: &Secret) -> Result<(), String> {
    if pass.0.len() < MIN_PASS_BYTES || !valid_value(&pass.0) {
        return Err(PASS.into());
    }
    Ok(())
}

fn valid_value(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes.len() <= MAX_VALUE_BYTES && bytes.len().is_multiple_of(2)
}

#[cfg(test)]
fn encode(entries: &Entries) -> Result<(&'static [u8; 8], Secret), String> {
    encode_with_origins_and_dek(entries, None, None)
}

fn encode_with_origins_and_dek(
    entries: &Entries,
    origins: Option<&VaultOriginsStore>,
    dek: Option<&VaultDek>,
) -> Result<(&'static [u8; 8], Secret), String> {
    if !(1..=MAX_NAMES).contains(&entries.len()) {
        return Err(VAULT_VALUE.into());
    }

    let mut matched_origins: Vec<(&str, String, Option<String>, u64)> = Vec::new();
    if let Some(store) = origins {
        if store.version != health::ORIGINS_SCHEMA_VERSION || store.bindings.len() > MAX_NAMES {
            return Err(VAULT_VALUE.into());
        }
        for (key, binding) in &store.bindings {
            if !entries.contains_key(key) {
                continue;
            }
            if name(key).ok() != Some(key.as_str())
                || key.chars().any(health::is_bidi_or_format_char)
            {
                return Err(VAULT_VALUE.into());
            }
            let canonical =
                health::canonicalize_binding_origin(&binding.origin).map_err(|_| VAULT_VALUE)?;
            let username = health::sanitize_username_label(binding.username_label.as_deref())
                .map_err(|_| VAULT_VALUE)?;
            matched_origins.push((key.as_str(), canonical, username, binding.updated_at_unix));
        }
    }

    let reserve_bytes = if matched_origins.is_empty() {
        MAX_ENTRIES_PAYLOAD_BYTES + TAG_BYTES
    } else {
        MAX_PAYLOAD_BYTES + TAG_BYTES
    };
    // Reserve the whole buffer before copying plaintext to prevent stale copies on reallocation.
    let mut plain = Secret(Vec::with_capacity(reserve_bytes));
    plain.0.push(entries.len() as u8);
    let mut magic = MAGIC_V1;
    for (key, encoded) in entries {
        if name(key).ok() != Some(key.as_str()) || encoded.len() > MAX_SEALED_CHARS {
            return Err(VAULT_VALUE.into());
        }
        let totp_value = encoded.strip_prefix(TOTP_PREFIX);
        let secret = unlock_with_dek(key, totp_value.unwrap_or(encoded), dek)
            .map_err(|_| VAULT_VALUE.to_owned())?;
        if !valid_value(&secret.0) {
            return Err(VAULT_VALUE.into());
        }
        let mut value_length = secret.0.len() as u16;
        if totp_value.is_some() {
            totp::validate(&secret.0).map_err(|_| VAULT_VALUE)?;
            magic = MAGIC_V2;
            value_length |= TOTP_FLAG;
        }
        plain.0.extend_from_slice(&(key.len() as u16).to_le_bytes());
        plain.0.extend_from_slice(&value_length.to_le_bytes());
        plain.0.extend_from_slice(key.as_bytes());
        plain.0.extend_from_slice(&secret.0);
    }

    if !matched_origins.is_empty() {
        magic = MAGIC_V3;
        plain.0.push(matched_origins.len() as u8);
        for (key, origin, username_label, updated_at_unix) in matched_origins {
            let user_bytes = username_label.as_deref().map(str::as_bytes).unwrap_or(&[]);
            let name_len = u16::try_from(key.len()).map_err(|_| VAULT_VALUE)?;
            let origin_len = u16::try_from(origin.len()).map_err(|_| VAULT_VALUE)?;
            let user_len = u16::try_from(user_bytes.len()).map_err(|_| VAULT_VALUE)?;
            plain.0.extend_from_slice(&name_len.to_le_bytes());
            plain.0.extend_from_slice(&origin_len.to_le_bytes());
            plain.0.extend_from_slice(&user_len.to_le_bytes());
            plain.0.extend_from_slice(&updated_at_unix.to_le_bytes());
            plain.0.extend_from_slice(key.as_bytes());
            plain.0.extend_from_slice(origin.as_bytes());
            plain.0.extend_from_slice(user_bytes);
        }
    }

    Ok((magic, plain))
}

fn take_slice<'a>(buf: &'a [u8], cursor: &mut usize, len: usize) -> Result<&'a [u8], String> {
    let end = cursor.checked_add(len).ok_or(FORMAT)?;
    let (_, tail) = buf.split_at_checked(*cursor).ok_or(FORMAT)?;
    let (chunk, _) = tail.split_at_checked(len).ok_or(FORMAT)?;
    *cursor = end;
    Ok(chunk)
}

fn decode<'a>(plain: &'a [u8], version: FormatVersion) -> Result<DecodedBackup<'a>, String> {
    let mut cursor = 0usize;
    let count_slice = take_slice(plain, &mut cursor, 1)?;
    let count = count_slice[0];
    if !(1..=MAX_NAMES).contains(&usize::from(count)) {
        return Err(FORMAT.into());
    }

    let mut items = BTreeMap::new();
    for _ in 0..count {
        let header = take_slice(plain, &mut cursor, 4)?;
        let name_bytes = usize::from(u16::from_le_bytes([header[0], header[1]]));
        let val_len_and_flags = u16::from_le_bytes([header[2], header[3]]);
        let is_totp = (val_len_and_flags & TOTP_FLAG) != 0;
        if is_totp && !version.supports_totp() {
            return Err(FORMAT.into());
        }
        let raw_val_len = usize::from(val_len_and_flags & 0x7FFF);
        if name_bytes == 0
            || name_bytes > MAX_NAME_BYTES
            || raw_val_len == 0
            || raw_val_len > MAX_VALUE_BYTES
            || !raw_val_len.is_multiple_of(2)
        {
            return Err(FORMAT.into());
        }
        let key_bytes = take_slice(plain, &mut cursor, name_bytes)?;
        let value = take_slice(plain, &mut cursor, raw_val_len)?;
        let key = str::from_utf8(key_bytes).map_err(|_| FORMAT)?;
        if name(key).ok() != Some(key) || !valid_value(value) {
            return Err(FORMAT.into());
        }
        if is_totp {
            totp::validate(value).map_err(|_| FORMAT)?;
        }
        if items.insert(key, Record { value, is_totp }).is_some() {
            return Err(FORMAT.into());
        }
    }

    let mut origins = BTreeMap::new();
    if version.includes_origins() {
        let origin_count_slice = take_slice(plain, &mut cursor, 1)?;
        let origin_count = usize::from(origin_count_slice[0]);
        if origin_count > MAX_NAMES {
            return Err(FORMAT.into());
        }
        for _ in 0..origin_count {
            let rec_hdr = take_slice(plain, &mut cursor, ORIGIN_RECORD_FIXED_BYTES)?;
            let name_len = usize::from(u16::from_le_bytes([rec_hdr[0], rec_hdr[1]]));
            let origin_len = usize::from(u16::from_le_bytes([rec_hdr[2], rec_hdr[3]]));
            let user_len = usize::from(u16::from_le_bytes([rec_hdr[4], rec_hdr[5]]));
            let updated_at_unix = u64::from_le_bytes([
                rec_hdr[6],
                rec_hdr[7],
                rec_hdr[8],
                rec_hdr[9],
                rec_hdr[10],
                rec_hdr[11],
                rec_hdr[12],
                rec_hdr[13],
            ]);
            if name_len == 0
                || name_len > MAX_NAME_BYTES
                || origin_len == 0
                || origin_len > health::MAX_ORIGIN_BYTES
                || user_len > MAX_USERNAME_LABEL_BYTES
            {
                return Err(FORMAT.into());
            }
            let key_bytes = take_slice(plain, &mut cursor, name_len)?;
            let origin_bytes = take_slice(plain, &mut cursor, origin_len)?;
            let user_bytes = take_slice(plain, &mut cursor, user_len)?;

            let key = str::from_utf8(key_bytes).map_err(|_| FORMAT)?;
            if name(key).ok() != Some(key)
                || key.chars().any(health::is_bidi_or_format_char)
                || !items.contains_key(key)
                || origins.contains_key(key)
            {
                return Err(FORMAT.into());
            }

            let origin_str = str::from_utf8(origin_bytes).map_err(|_| FORMAT)?;
            let canonical_origin =
                health::canonicalize_binding_origin(origin_str).map_err(|_| FORMAT)?;
            if canonical_origin != origin_str {
                return Err(FORMAT.into());
            }

            let username_label = if user_bytes.is_empty() {
                None
            } else {
                let user_str = str::from_utf8(user_bytes).map_err(|_| FORMAT)?;
                let sanitized =
                    health::sanitize_username_label(Some(user_str)).map_err(|_| FORMAT)?;
                if sanitized.as_deref() != Some(user_str) {
                    return Err(FORMAT.into());
                }
                sanitized
            };

            origins.insert(
                key.to_owned(),
                OriginBinding {
                    origin: canonical_origin,
                    username_label,
                    updated_at_unix,
                },
            );
        }
    }

    // Strict cursor exhaustion: reject 1+ trailing bytes on v1, v2, and v3.
    let (_, remaining) = plain.split_at_checked(cursor).ok_or(FORMAT)?;
    if !remaining.is_empty() {
        return Err(FORMAT.into());
    }

    Ok(DecodedBackup { items, origins })
}

struct BackupKey(MaybeUninit<LessSafeKey>);

impl BackupKey {
    fn get(&self) -> &LessSafeKey {
        // The key is initialized in derive_key and stays initialized until Drop.
        unsafe { self.0.assume_init_ref() }
    }
}

impl Drop for BackupKey {
    fn drop(&mut self) {
        // Drop ring's key then clear its in-place storage, including the expanded AES key.
        // MaybeUninit permits overwriting the storage after the value has been dropped.
        unsafe {
            self.0.assume_init_drop();
            let bytes = self.0.as_mut_ptr().cast::<u8>();
            for offset in 0..size_of::<LessSafeKey>() {
                bytes.add(offset).write_volatile(0);
            }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

fn derive_key(pass: &Secret, salt: &[u8]) -> Result<BackupKey, String> {
    let mut raw_key = Secret(vec![0; KEY_BYTES]);
    // The passphrase is the native input's raw UTF-16LE bytes, with neither BOM nor terminator.
    // Its exact code units, including leading and trailing whitespace, feed the KDF unchanged.
    pbkdf2::derive(PBKDF2_HMAC_SHA256, ROUNDS, salt, &pass.0, &mut raw_key.0);
    let key = UnboundKey::new(&AES_256_GCM, &raw_key.0).map_err(|_| CRYPTO)?;
    Ok(BackupKey(MaybeUninit::new(LessSafeKey::new(key))))
}

fn seal(
    pass: &Secret,
    magic: &[u8; 8],
    payload: &mut Secret,
) -> Result<[u8; HEADER_BYTES], String> {
    let mut header = [0; HEADER_BYTES];
    header[..magic.len()].copy_from_slice(magic);
    let random = SystemRandom::new();
    random
        .fill(&mut header[magic.len()..NONCE_START])
        .map_err(|_| CRYPTO)?;
    random
        .fill(&mut header[NONCE_START..])
        .map_err(|_| CRYPTO)?;
    let key = derive_key(pass, &header[magic.len()..NONCE_START])?;
    let nonce = Nonce::try_assume_unique_for_key(&header[NONCE_START..]).map_err(|_| CRYPTO)?;
    let tag = key
        .get()
        .seal_in_place_separate_tag(nonce, Aad::from(&header), &mut payload.0)
        .map_err(|_| CRYPTO)?;
    payload.0.extend_from_slice(tag.as_ref());
    Ok(header)
}

fn open<'a>(pass: &Secret, contents: &'a mut Secret) -> Result<(FormatVersion, &'a [u8]), String> {
    let total_len = contents.0.len();
    let (header, encrypted) = contents
        .0
        .split_at_mut_checked(HEADER_BYTES)
        .ok_or(FORMAT)?;
    let version = FormatVersion::from_magic(&header[..MAGIC_V1.len()]).ok_or(FORMAT)?;
    if total_len > version.max_file_bytes() || encrypted.len() <= TAG_BYTES {
        return Err(FORMAT.into());
    }
    let key = derive_key(pass, &header[MAGIC_V1.len()..NONCE_START])?;
    let nonce = Nonce::try_assume_unique_for_key(&header[NONCE_START..]).map_err(|_| FORMAT)?;
    key.get()
        .open_in_place(nonce, Aad::from(&*header), encrypted)
        .map(|plain| (version, &*plain))
        .map_err(|_| FORMAT.into())
}

#[cfg(windows)]
fn wide_path(path: &Path, err_msg: &str) -> Result<Vec<u16>, String> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.is_empty() || wide.contains(&0) {
        return Err(err_msg.into());
    }
    wide.push(0);
    Ok(wide)
}

#[cfg(windows)]
fn verify_no_reparse_parent_dir(dir: &Path) -> Result<(), String> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_READ, FILE_SHARE_WRITE,
            OPEN_EXISTING,
        },
    };
    let wide = wide_path(dir, WRITE)?;
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|_| WRITE.to_owned())?;
    let file = unsafe { File::from_raw_handle(handle.0) };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| WRITE.to_owned())?;
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err(REPARSE_ERR.into());
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) == 0 {
        return Err(WRITE.into());
    }
    Ok(())
}

#[cfg(not(windows))]
fn verify_no_reparse_parent_dir(dir: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(dir).map_err(|_| WRITE)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(REPARSE_ERR.into());
    }
    Ok(())
}

/// Handle-first file opener enforcing anti-reparse, anti-hardlink (`nNumberOfLinks == 1`),
/// `FILE_TYPE_DISK`, and bounded size (`52 <= len <= MAX_FILE_BYTES`) on the same open handle.
#[cfg(windows)]
fn open_backup_file_checked(path: &Path) -> Result<(File, u64), String> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            CreateFileW, GetFileInformationByHandle, GetFileType, BY_HANDLE_FILE_INFORMATION,
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_GENERIC_READ, FILE_SHARE_READ, FILE_TYPE_DISK, OPEN_EXISTING,
        },
    };
    let wide = wide_path(path, READ)?;
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|_| READ.to_owned())?;
    let file = unsafe { File::from_raw_handle(handle.0) };
    let raw_handle = HANDLE(file.as_raw_handle());
    if unsafe { GetFileType(raw_handle) } != FILE_TYPE_DISK {
        return Err(FORMAT.into());
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(raw_handle, &mut info) }.map_err(|_| READ.to_owned())?;
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err(REPARSE_ERR.into());
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return Err(FORMAT.into());
    }
    if info.nNumberOfLinks != 1 {
        return Err(HARDLINK_ERR.into());
    }
    let file_len = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    if file_len < MIN_FILE_BYTES as u64 || file_len > MAX_FILE_BYTES as u64 {
        return Err(FORMAT.into());
    }
    Ok((file, file_len))
}

#[cfg(not(windows))]
fn open_backup_file_checked(path: &Path) -> Result<(File, u64), String> {
    let meta = fs::symlink_metadata(path).map_err(|_| READ)?;
    if meta.file_type().is_symlink() {
        return Err(REPARSE_ERR.into());
    }
    if !meta.is_file() {
        return Err(FORMAT.into());
    }
    let file_len = meta.len();
    if file_len < MIN_FILE_BYTES as u64 || file_len > MAX_FILE_BYTES as u64 {
        return Err(FORMAT.into());
    }
    let file = File::open(path).map_err(|_| READ)?;
    Ok((file, file_len))
}

fn read_file(path: &Path) -> Result<Secret, String> {
    let (file, file_len) = open_backup_file_checked(path)?;
    let mut contents = Secret(Vec::with_capacity(file_len as usize));
    file.take((MAX_FILE_BYTES + 1) as u64)
        .read_to_end(&mut contents.0)
        .map_err(|_| READ)?;
    if contents.0.len() < MIN_FILE_BYTES || contents.0.len() > MAX_FILE_BYTES {
        return Err(FORMAT.into());
    }
    Ok(contents)
}

fn write_new(path: &Path, header: &[u8], encrypted: &[u8]) -> Result<(), String> {
    let directory = path.parent().ok_or(WRITE)?;
    if path.file_name().is_none() {
        return Err(WRITE.into());
    }
    verify_no_reparse_parent_dir(directory)?;
    let temp = directory.join(format!(".naru-vault-{}.tmp", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|_| WRITE)?;
    let prepared = file
        .write_all(header)
        .and_then(|()| file.write_all(encrypted))
        .and_then(|()| file.sync_all());
    drop(file);
    let published = prepared
        .map_err(|_| WRITE.into())
        .and_then(|()| publish(&temp, path));
    if published.is_err() {
        let _ = fs::remove_file(temp);
    }
    published
}

#[cfg(windows)]
fn publish(source: &Path, target: &Path) -> Result<(), String> {
    let source = wide_path(source, WRITE)?;
    let target = wide_path(target, WRITE)?;
    // A same-directory move exposes the already flushed file in one step.
    // The only flag is write-through, so a racing destination is preserved.
    unsafe {
        MoveFileExW(
            PCWSTR(source.as_ptr()),
            PCWSTR(target.as_ptr()),
            MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|error| {
        if [ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS]
            .iter()
            .any(|code| error.code() == HRESULT::from_win32(code.0))
        {
            EXISTS.into()
        } else {
            WRITE.into()
        }
    })
}

#[cfg(not(windows))]
fn publish(source: &Path, target: &Path) -> Result<(), String> {
    if target.symlink_metadata().is_ok() {
        return Err(EXISTS.into());
    }
    fs::rename(source, target).map_err(|_| WRITE.into())
}

#[cfg(test)]
mod tests;
