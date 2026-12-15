//! Encrypted personal identity profile vault (`<profile>/naru/vault.identities.enc`).
//!
//! Also provides `sealed_store`, the shared AEAD (HKDF-SHA256 + AES-256-GCM) / DPAPI
//! (`CRYPTPROTECT_UI_FORBIDDEN` + domain entropy) persistence helper reused by `card_vault.rs`
//! to prevent cryptographic or NTFS boundary code duplication.
//!
//! Security invariants:
//! - Magic header `NARUIDNT\x01`, bound into AES-256-GCM AAD (`magic || ver || mode || salt || nonce`)
//!   or DPAPI domain entropy. Never silently downgrades to raw DPAPI when `VaultDek` is active.
//! - Uses handle-first anti-reparse (`FILE_FLAG_OPEN_REPARSE_POINT`), single-hardlink
//!   (`nNumberOfLinks == 1`), NTFS `PROTECTED_DACL`, and atomic replacement via `super::passkey`.
//! - `IdentityProfile` and `IdentityProfileInput` implement `Drop` with volatile zeroization
//!   (including spare capacity) and redact all personal fields in `Debug`.
//! - JSON responses expose ONLY masked summary views (`IdentityProfileSummary`), never plaintext PII.

use super::{
    autofill_guard::AutofillFieldKind,
    health::is_bidi_or_format_char,
    lock::VaultDek,
    passkey::{
        open_regular_file_checked, save_private_json_atomic, validate_passkey_id,
        verify_no_reparse_dir,
    },
    wipe, Secret,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fmt, fs,
    io::Read,
    path::Path,
    sync::atomic::{compiler_fence, Ordering},
};

pub const IDENTITY_FILE: &str = "vault.identities.enc";
pub const IDENTITY_MAGIC: &[u8; 9] = b"NARUIDNT\x01";
pub const IDENTITY_SCHEMA_VERSION: u8 = 1;
pub const IDENTITY_HKDF_INFO: &[u8] = b"naru-vault-identity-v1";
pub const MAX_IDENTITY_PROFILES: usize = 8;
pub const MAX_IDENTITY_FILE_BYTES: usize = 64 * 1024;

pub const MAX_IDENTITY_LABEL_CHARS: usize = 80;
pub const MAX_FULL_NAME_CHARS: usize = 80;
pub const MAX_EMAIL_CHARS: usize = 120;
pub const MAX_PHONE_CHARS: usize = 32;
pub const MAX_ADDRESS_CHARS: usize = 160;
pub const MAX_POSTAL_CODE_CHARS: usize = 20;
pub const MAX_COUNTRY_CHARS: usize = 64;

/// Shared sealed-file crypto + atomic NTFS persistence helper for `identity.rs` and `card_vault.rs`.
pub(super) mod sealed_store {
    use super::*;
    use ring::{
        aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN},
        hkdf::{self, HKDF_SHA256},
        rand::{SecureRandom, SystemRandom},
    };
    use sha2::{Digest, Sha256};
    use std::mem::{size_of, MaybeUninit};

    pub const MAGIC_LEN: usize = 9;
    pub const FORMAT_VERSION: u8 = 1;
    pub const MODE_AEAD_DEK: u8 = 1;
    pub const MODE_DPAPI: u8 = 2;
    pub const SALT_LEN: usize = 32;
    pub const HEADER_LEN: usize = MAGIC_LEN + 1 + 1 + SALT_LEN + NONCE_LEN; // 55 bytes
    const KEY_BYTES: usize = 32;
    const TAG_BYTES: usize = 16;

    pub(in crate::shell_core::vault) fn wipe_string(s: &mut String) {
        // SAFETY: filling all bytes (including spare capacity) with 0x00 keeps UTF-8 valid before clear/drop.
        let vec = unsafe { s.as_mut_vec() };
        wipe(vec);
        for uninit in vec.spare_capacity_mut() {
            unsafe { std::ptr::write_volatile(uninit.as_mut_ptr(), 0) };
        }
        vec.clear();
        compiler_fence(Ordering::SeqCst);
    }

    pub(in crate::shell_core::vault) fn encode_utf16le_secret(text: &str) -> Result<Secret, String> {
        if text.is_empty() {
            return Err("비밀값이 비어 있습니다.".into());
        }
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        Ok(Secret(bytes))
    }

    struct ZeroizingKey([u8; KEY_BYTES]);

    impl Drop for ZeroizingKey {
        fn drop(&mut self) {
            wipe(&mut self.0);
        }
    }

    struct SubkeyType;

    impl hkdf::KeyType for SubkeyType {
        fn len(&self) -> usize {
            KEY_BYTES
        }
    }

    struct ZeroizingAeadKey(MaybeUninit<LessSafeKey>);

    impl ZeroizingAeadKey {
        fn from_raw(raw_key: &[u8; KEY_BYTES]) -> Result<Self, String> {
            let unbound = UnboundKey::new(&AES_256_GCM, raw_key)
                .map_err(|_| "암호화 키 초기화에 실패했습니다.".to_owned())?;
            Ok(Self(MaybeUninit::new(LessSafeKey::new(unbound))))
        }

        fn get(&self) -> &LessSafeKey {
            unsafe { self.0.assume_init_ref() }
        }
    }

    impl Drop for ZeroizingAeadKey {
        fn drop(&mut self) {
            unsafe {
                self.0.assume_init_drop();
                let ptr = self.0.as_mut_ptr().cast::<u8>();
                for offset in 0..size_of::<LessSafeKey>() {
                    ptr.add(offset).write_volatile(0);
                }
            }
            compiler_fence(Ordering::SeqCst);
        }
    }

    fn derive_subkey(dek: &VaultDek, salt: &[u8], info: &[u8]) -> Result<ZeroizingAeadKey, String> {
        let hkdf_salt = hkdf::Salt::new(HKDF_SHA256, salt);
        let prk = hkdf_salt.extract(dek.as_bytes());
        let infos = [info];
        let okm = prk
            .expand(&infos, SubkeyType)
            .map_err(|_| "HKDF 키 파생에 실패했습니다.".to_owned())?;
        let mut raw = ZeroizingKey([0u8; KEY_BYTES]);
        okm.fill(&mut raw.0)
            .map_err(|_| "HKDF 키 채우기에 실패했습니다.".to_owned())?;
        ZeroizingAeadKey::from_raw(&raw.0)
    }

    fn compute_dpapi_entropy(info: &[u8], header: &[u8]) -> ZeroizingKey {
        let mut hasher = Sha256::new();
        hasher.update(info);
        hasher.update(b":dpapi:");
        hasher.update(header);
        let digest = hasher.finalize();
        let mut out = ZeroizingKey([0u8; KEY_BYTES]);
        out.0.copy_from_slice(&digest);
        out
    }

    #[cfg(windows)]
    mod dpapi {
        use super::*;
        use std::ffi::c_void;
        use windows::{
            core::PCWSTR,
            Win32::{
                Foundation::{LocalFree, HLOCAL},
                Security::Cryptography::{
                    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN,
                    CRYPT_INTEGER_BLOB,
                },
            },
        };

        struct LocalDpapiGuard {
            ptr: *mut u8,
            len: usize,
            wipe_on_drop: bool,
        }

        impl Drop for LocalDpapiGuard {
            fn drop(&mut self) {
                if !self.ptr.is_null() {
                    if self.wipe_on_drop && self.len > 0 {
                        let slice = unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) };
                        wipe(slice);
                    }
                    unsafe {
                        let _ = LocalFree(Some(HLOCAL(self.ptr.cast::<c_void>())));
                    }
                    self.ptr = std::ptr::null_mut();
                    self.len = 0;
                }
            }
        }

        pub(super) fn protect(plaintext: &[u8], entropy: &[u8; KEY_BYTES]) -> Result<Vec<u8>, String> {
            let input = CRYPT_INTEGER_BLOB {
                cbData: u32::try_from(plaintext.len())
                    .map_err(|_| "암호화할 데이터가 너무 큽니다.".to_owned())?,
                pbData: plaintext.as_ptr().cast_mut(),
            };
            let entropy_blob = CRYPT_INTEGER_BLOB {
                cbData: entropy.len() as u32,
                pbData: entropy.as_ptr().cast_mut(),
            };
            let mut output = CRYPT_INTEGER_BLOB::default();
            unsafe {
                CryptProtectData(
                    &input,
                    PCWSTR::null(),
                    Some(&entropy_blob),
                    None,
                    None,
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
                .map_err(|_| "DPAPI 암호화에 실패했습니다.".to_owned())?;
            }
            let guard = LocalDpapiGuard {
                ptr: output.pbData,
                len: output.cbData as usize,
                wipe_on_drop: false,
            };
            if guard.ptr.is_null() || guard.len == 0 {
                return Err("DPAPI 암호화 출력이 비어 있습니다.".into());
            }
            let out = unsafe { std::slice::from_raw_parts(guard.ptr, guard.len) }.to_vec();
            drop(guard);
            Ok(out)
        }

        pub(super) fn unprotect(
            ciphertext: &[u8],
            entropy: &[u8; KEY_BYTES],
        ) -> Result<Secret, String> {
            let input = CRYPT_INTEGER_BLOB {
                cbData: u32::try_from(ciphertext.len())
                    .map_err(|_| "복호화할 데이터 크기가 올바르지 않습니다.".to_owned())?,
                pbData: ciphertext.as_ptr().cast_mut(),
            };
            let entropy_blob = CRYPT_INTEGER_BLOB {
                cbData: entropy.len() as u32,
                pbData: entropy.as_ptr().cast_mut(),
            };
            let mut output = CRYPT_INTEGER_BLOB::default();
            unsafe {
                CryptUnprotectData(
                    &input,
                    None,
                    Some(&entropy_blob),
                    None,
                    None,
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
                .map_err(|_| "DPAPI 복호화에 실패했습니다.".to_owned())?;
            }
            let guard = LocalDpapiGuard {
                ptr: output.pbData,
                len: output.cbData as usize,
                wipe_on_drop: true,
            };
            if guard.ptr.is_null() || guard.len == 0 {
                return Err("DPAPI 복호화 결과가 비어 있습니다.".into());
            }
            let plain =
                Secret(unsafe { std::slice::from_raw_parts(guard.ptr, guard.len) }.to_vec());
            drop(guard);
            Ok(plain)
        }
    }

    #[cfg(not(windows))]
    mod dpapi {
        use super::*;

        pub(super) fn protect(_plaintext: &[u8], _entropy: &[u8; KEY_BYTES]) -> Result<Vec<u8>, String> {
            Err("잠금 미등록 프로필의 DPAPI 저장은 Windows에서만 지원됩니다.".into())
        }

        pub(super) fn unprotect(
            _ciphertext: &[u8],
            _entropy: &[u8; KEY_BYTES],
        ) -> Result<Secret, String> {
            Err("잠금 미등록 프로필의 DPAPI 복호화는 Windows에서만 지원됩니다.".into())
        }
    }

    pub(super) fn seal_bytes(
        magic: &[u8; MAGIC_LEN],
        hkdf_info: &[u8],
        dek: Option<&VaultDek>,
        plaintext: &Secret,
        max_file_bytes: usize,
    ) -> Result<Vec<u8>, String> {
        let rng = SystemRandom::new();
        let mut salt = [0u8; SALT_LEN];
        rng.fill(&mut salt)
            .map_err(|_| "난수 salt 생성에 실패했습니다.".to_owned())?;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rng.fill(&mut nonce_bytes)
            .map_err(|_| "난수 nonce 생성에 실패했습니다.".to_owned())?;

        let mode = if dek.is_some() {
            MODE_AEAD_DEK
        } else {
            MODE_DPAPI
        };
        let mut header = Vec::with_capacity(HEADER_LEN);
        header.extend_from_slice(magic);
        header.push(FORMAT_VERSION);
        header.push(mode);
        header.extend_from_slice(&salt);
        header.extend_from_slice(&nonce_bytes);

        let sealed_payload = match dek {
            Some(dek) => {
                let key = derive_subkey(dek, &salt, hkdf_info)?;
                let nonce = Nonce::try_assume_unique_for_key(&nonce_bytes)
                    .map_err(|_| "AES-GCM nonce 생성에 실패했습니다.".to_owned())?;
                let mut work = Secret(plaintext.as_bytes().to_vec());
                let tag = key
                    .get()
                    .seal_in_place_separate_tag(nonce, Aad::from(&header), &mut work.0)
                    .map_err(|_| "AES-256-GCM 암호화에 실패했습니다.".to_owned())?;
                let mut combined = Vec::with_capacity(HEADER_LEN + work.0.len() + TAG_BYTES);
                combined.extend_from_slice(&header);
                combined.extend_from_slice(&work.0);
                combined.extend_from_slice(tag.as_ref());
                drop(work);
                drop(key);
                combined
            }
            None => {
                let entropy = compute_dpapi_entropy(hkdf_info, &header);
                let protected = dpapi::protect(plaintext.as_bytes(), &entropy.0)?;
                let mut combined = Vec::with_capacity(HEADER_LEN + protected.len());
                combined.extend_from_slice(&header);
                combined.extend_from_slice(&protected);
                combined
            }
        };

        if sealed_payload.len() > max_file_bytes {
            return Err("암호화 저장 파일 크기가 허용 한도를 넘었습니다.".into());
        }
        Ok(sealed_payload)
    }

    pub(super) fn open_bytes(
        magic: &[u8; MAGIC_LEN],
        hkdf_info: &[u8],
        dek: Option<&VaultDek>,
        sealed: &[u8],
        max_file_bytes: usize,
    ) -> Result<Secret, String> {
        if sealed.len() > max_file_bytes || sealed.len() <= HEADER_LEN {
            return Err("암호화된 Vault 파일 크기가 올바르지 않습니다.".into());
        }
        if &sealed[..MAGIC_LEN] != magic || sealed[MAGIC_LEN] != FORMAT_VERSION {
            return Err("암호화된 Vault 파일 매직 헤더 또는 버전이 올바르지 않습니다.".into());
        }
        let mode = sealed[MAGIC_LEN + 1];
        let header = &sealed[..HEADER_LEN];
        let salt = &sealed[MAGIC_LEN + 2..MAGIC_LEN + 2 + SALT_LEN];
        let nonce_bytes = &sealed[MAGIC_LEN + 2 + SALT_LEN..HEADER_LEN];
        let body = &sealed[HEADER_LEN..];

        match (mode, dek) {
            (MODE_AEAD_DEK, Some(dek)) => {
                if body.len() <= TAG_BYTES {
                    return Err("암호화된 Vault 데이터가 손상되었습니다.".into());
                }
                let key = derive_subkey(dek, salt, hkdf_info)?;
                let nonce = Nonce::try_assume_unique_for_key(nonce_bytes)
                    .map_err(|_| "암호화된 Vault nonce가 손상되었습니다.".to_owned())?;
                let mut work = Secret(body.to_vec());
                let plain_len = key
                    .get()
                    .open_in_place(nonce, Aad::from(header), &mut work.0)
                    .map_err(|_| "Vault 복호화 또는 무결성 검증에 실패했습니다.".to_owned())?
                    .len();
                work.0.truncate(plain_len);
                drop(key);
                Ok(work)
            }
            (MODE_AEAD_DEK, None) => {
                Err("Vault가 잠겨 있습니다. 먼저 잠금을 해제해 주세요.".into())
            }
            // Never silently downgrade to DPAPI when master lock DEK is enrolled.
            (MODE_DPAPI, Some(_)) => {
                Err("Vault 파일의 마스터 잠금 보호 형식이 올바르지 않습니다.".into())
            }
            (MODE_DPAPI, None) => {
                let entropy = compute_dpapi_entropy(hkdf_info, header);
                dpapi::unprotect(body, &entropy.0)
            }
            _ => Err("지원하지 않는 Vault 암호화 모드입니다.".into()),
        }
    }

    pub(super) fn load_sealed_bytes(
        profile_dir: &Path,
        file_name: &str,
        max_file_bytes: usize,
    ) -> Result<Option<Vec<u8>>, String> {
        let dir = profile_dir.join(super::super::super::DATA_DIR_NAME);
        if !dir.exists() {
            return Ok(None);
        }
        #[cfg(windows)]
        verify_no_reparse_dir(&dir)?;

        let path = dir.join(file_name);
        let Some(file) = open_regular_file_checked(&path)? else {
            return Ok(None);
        };
        let mut raw = Vec::new();
        file.take((max_file_bytes + 1) as u64)
            .read_to_end(&mut raw)
            .map_err(|_| "암호화된 Vault 파일을 읽지 못했습니다.".to_owned())?;
        if raw.len() > max_file_bytes {
            return Err("암호화된 Vault 파일 크기가 허용 한도를 넘었습니다.".into());
        }
        Ok(Some(raw))
    }

    pub(in crate::shell_core::vault) fn load_and_open_json<T: DeserializeOwned>(
        profile_dir: &Path,
        file_name: &str,
        magic: &[u8; MAGIC_LEN],
        hkdf_info: &[u8],
        dek: Option<&VaultDek>,
        max_file_bytes: usize,
    ) -> Result<Option<T>, String> {
        let Some(raw) = load_sealed_bytes(profile_dir, file_name, max_file_bytes)? else {
            return Ok(None);
        };
        let plain = open_bytes(magic, hkdf_info, dek, &raw, max_file_bytes)?;
        let parsed = serde_json::from_slice::<T>(plain.as_bytes())
            .map_err(|_| "복호화된 Vault 데이터 형식이 올바르지 않습니다.".to_owned());
        drop(plain);
        parsed.map(Some)
    }

    pub(in crate::shell_core::vault) type MigratedSealedBlobs = (Vec<u8>, Vec<u8>);

    #[allow(clippy::too_many_arguments)]
    pub(in crate::shell_core::vault) fn seal_and_save_json<T: Serialize>(
        profile_dir: &Path,
        file_name: &str,
        temp_prefix: &str,
        magic: &[u8; MAGIC_LEN],
        hkdf_info: &[u8],
        dek: Option<&VaultDek>,
        value: &T,
        max_file_bytes: usize,
    ) -> Result<(), String> {
        let plain = Secret(
            serde_json::to_vec(value)
                .map_err(|_| "Vault 데이터 직렬화에 실패했습니다.".to_owned())?,
        );
        let sealed = seal_bytes(magic, hkdf_info, dek, &plain, max_file_bytes);
        drop(plain);
        let sealed = sealed?;
        save_private_json_atomic(profile_dir, file_name, temp_prefix, &sealed)
    }

    pub(in crate::shell_core::vault) fn prepare_dek_migration<T: DeserializeOwned>(
        profile_dir: &Path,
        file_name: &str,
        magic: &[u8; MAGIC_LEN],
        hkdf_info: &[u8],
        dek: &VaultDek,
        max_file_bytes: usize,
    ) -> Result<Option<MigratedSealedBlobs>, String> {
        let Some(orig_raw) = load_sealed_bytes(profile_dir, file_name, max_file_bytes)? else {
            return Ok(None);
        };
        let plain = open_bytes(magic, hkdf_info, None, &orig_raw, max_file_bytes)?;
        let parsed = serde_json::from_slice::<T>(plain.as_bytes())
            .map_err(|_| "복호화된 Vault 데이터 형식이 올바르지 않습니다.".to_owned());
        if let Err(err) = parsed {
            drop(plain);
            return Err(err);
        }
        let migrated = seal_bytes(magic, hkdf_info, Some(dek), &plain, max_file_bytes);
        drop(plain);
        Ok(Some((orig_raw, migrated?)))
    }

    pub(in crate::shell_core::vault) fn save_raw_sealed_bytes(
        profile_dir: &Path,
        file_name: &str,
        temp_prefix: &str,
        raw: &[u8],
    ) -> Result<(), String> {
        save_private_json_atomic(profile_dir, file_name, temp_prefix, raw)
    }

    pub(in crate::shell_core::vault) fn delete_sealed_file(
        profile_dir: &Path,
        file_name: &str,
    ) -> Result<bool, String> {
        let dir = profile_dir.join(super::super::super::DATA_DIR_NAME);
        if !dir.exists() {
            return Ok(false);
        }
        #[cfg(windows)]
        verify_no_reparse_dir(&dir)?;

        let path = dir.join(file_name);
        #[cfg(windows)]
        {
            use std::mem::size_of;
            use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
            use windows::Win32::{
                Foundation::HANDLE,
                Storage::FileSystem::{
                    FileDispositionInfo, GetFileInformationByHandle, SetFileInformationByHandle,
                    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
                    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
                    FILE_FLAG_OPEN_REPARSE_POINT,
                },
            };

            const DELETE_AND_READ_ATTRS: u32 = 0x0001_0000 | 0x0080;
            const SHARE_ALL: u32 = 0x0000_0001 | 0x0000_0002 | 0x0000_0004;

            let file = match fs::OpenOptions::new()
                .access_mode(DELETE_AND_READ_ATTRS)
                .share_mode(SHARE_ALL)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(&path)
            {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(_) => return Err("삭제할 Vault 암호화 파일을 열지 못했습니다.".into()),
            };

            let handle = HANDLE(file.as_raw_handle());
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            unsafe { GetFileInformationByHandle(handle, &mut info) }
                .map_err(|_| "Vault 파일 핸들 정보를 확인하지 못했습니다.".to_owned())?;
            if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
                return Err("보안상 심볼릭 링크 파일은 삭제하지 않습니다.".into());
            }
            if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
                return Err("Vault 파일 경로가 일반 파일이 아닙니다.".into());
            }
            if info.nNumberOfLinks != 1 {
                return Err("보안상 하드링크가 있는 파일은 삭제하지 않습니다.".into());
            }

            let disp = FILE_DISPOSITION_INFO { DeleteFile: true };
            unsafe {
                SetFileInformationByHandle(
                    handle,
                    FileDispositionInfo,
                    (&disp as *const FILE_DISPOSITION_INFO).cast(),
                    size_of::<FILE_DISPOSITION_INFO>() as u32,
                )
            }
            .map_err(|_| "Vault 암호화 파일을 삭제하지 못했습니다.".to_owned())?;
            drop(file);
            Ok(true)
        }
        #[cfg(not(windows))]
        {
            let Some(file) = open_regular_file_checked(&path)? else {
                return Ok(false);
            };
            drop(file);
            fs::remove_file(&path)
                .map_err(|_| "Vault 암호화 파일을 삭제하지 못했습니다.".to_owned())?;
            Ok(true)
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityProfile {
    pub id: String,
    pub label: String,
    pub full_name: String,
    pub email: String,
    pub phone: String,
    pub address_line1: String,
    #[serde(default)]
    pub address_line2: String,
    #[serde(default)]
    pub city: String,
    pub postal_code: String,
    pub country: String,
    pub updated_at_unix: u64,
}

impl fmt::Debug for IdentityProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IdentityProfile")
            .field("id", &self.id)
            .field("label", &"[REDACTED]")
            .field("full_name", &"[REDACTED]")
            .field("email", &"[REDACTED]")
            .field("phone", &"[REDACTED]")
            .field("address_line1", &"[REDACTED]")
            .field("address_line2", &"[REDACTED]")
            .field("city", &"[REDACTED]")
            .field("postal_code", &"[REDACTED]")
            .field("country", &"[REDACTED]")
            .field("updated_at_unix", &self.updated_at_unix)
            .finish()
    }
}

impl Drop for IdentityProfile {
    fn drop(&mut self) {
        sealed_store::wipe_string(&mut self.id);
        sealed_store::wipe_string(&mut self.label);
        sealed_store::wipe_string(&mut self.full_name);
        sealed_store::wipe_string(&mut self.email);
        sealed_store::wipe_string(&mut self.phone);
        sealed_store::wipe_string(&mut self.address_line1);
        sealed_store::wipe_string(&mut self.address_line2);
        sealed_store::wipe_string(&mut self.city);
        sealed_store::wipe_string(&mut self.postal_code);
        sealed_store::wipe_string(&mut self.country);
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityProfileInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub full_name: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub phone: String,
    #[serde(default)]
    pub address_line1: String,
    #[serde(default)]
    pub address_line2: String,
    #[serde(default)]
    pub city: String,
    #[serde(default)]
    pub postal_code: String,
    #[serde(default)]
    pub country: String,
}

impl fmt::Debug for IdentityProfileInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IdentityProfileInput")
            .field("id", &self.id)
            .field("label", &"[REDACTED]")
            .field("full_name", &"[REDACTED]")
            .field("email", &"[REDACTED]")
            .field("phone", &"[REDACTED]")
            .field("address_line1", &"[REDACTED]")
            .field("address_line2", &"[REDACTED]")
            .field("city", &"[REDACTED]")
            .field("postal_code", &"[REDACTED]")
            .field("country", &"[REDACTED]")
            .finish()
    }
}

impl Drop for IdentityProfileInput {
    fn drop(&mut self) {
        if let Some(id) = self.id.as_mut() {
            sealed_store::wipe_string(id);
        }
        sealed_store::wipe_string(&mut self.label);
        sealed_store::wipe_string(&mut self.full_name);
        sealed_store::wipe_string(&mut self.email);
        sealed_store::wipe_string(&mut self.phone);
        sealed_store::wipe_string(&mut self.address_line1);
        sealed_store::wipe_string(&mut self.address_line2);
        sealed_store::wipe_string(&mut self.city);
        sealed_store::wipe_string(&mut self.postal_code);
        sealed_store::wipe_string(&mut self.country);
    }
}

/// Non-secret masked summary view returned to Vault UI / JSON responses (zero plaintext PII).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityProfileSummary {
    pub id: String,
    pub label: String,
    pub masked_name: String,
    pub masked_email: String,
    pub masked_phone: String,
    pub has_address: bool,
    pub has_postal_code: bool,
    pub has_country: bool,
    pub updated_at_unix: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityStore {
    version: u8,
    #[serde(default)]
    profiles: Vec<IdentityProfile>,
}

impl Default for IdentityStore {
    fn default() -> Self {
        Self {
            version: IDENTITY_SCHEMA_VERSION,
            profiles: Vec::new(),
        }
    }
}

impl fmt::Debug for IdentityStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IdentityStore")
            .field("version", &self.version)
            .field("profile_count", &self.profiles.len())
            .finish()
    }
}

impl Drop for IdentityStore {
    fn drop(&mut self) {
        self.profiles.clear();
    }
}

fn sanitize_identity_text(
    raw: &str,
    max_chars: usize,
    field_name: &str,
) -> Result<String, String> {
    if raw
        .chars()
        .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return Err(format!(
            "{field_name}에 허용되지 않은 제어 문자나 서식 문자가 포함되어 있습니다."
        ));
    }
    let trimmed = raw.trim();
    if trimmed.chars().count() > max_chars {
        return Err(format!(
            "{field_name} 길이는 최대 {max_chars}자까지 허용됩니다."
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_identity_profile(profile: &IdentityProfile) -> Result<(), String> {
    let _ = validate_passkey_id(&profile.id)?;
    let label = sanitize_identity_text(&profile.label, MAX_IDENTITY_LABEL_CHARS, "프로필 별칭")?;
    if label.is_empty() || label != profile.label {
        return Err("신원 프로필 별칭이 올바르지 않습니다.".into());
    }
    let full_name = sanitize_identity_text(&profile.full_name, MAX_FULL_NAME_CHARS, "이름")?;
    let email = sanitize_identity_text(&profile.email, MAX_EMAIL_CHARS, "이메일")?;
    let phone = sanitize_identity_text(&profile.phone, MAX_PHONE_CHARS, "전화번호")?;
    let addr1 = sanitize_identity_text(&profile.address_line1, MAX_ADDRESS_CHARS, "주소 1")?;
    let addr2 = sanitize_identity_text(&profile.address_line2, MAX_ADDRESS_CHARS, "주소 2")?;
    let city = sanitize_identity_text(&profile.city, MAX_ADDRESS_CHARS, "도시")?;
    let postal = sanitize_identity_text(&profile.postal_code, MAX_POSTAL_CODE_CHARS, "우편번호")?;
    let country = sanitize_identity_text(&profile.country, MAX_COUNTRY_CHARS, "국가")?;

    if !email.is_empty() && (!email.contains('@') || email.chars().any(char::is_whitespace)) {
        return Err("올바른 이메일 주소 형식이 아닙니다.".into());
    }
    if full_name != profile.full_name
        || email != profile.email
        || phone != profile.phone
        || addr1 != profile.address_line1
        || addr2 != profile.address_line2
        || city != profile.city
        || postal != profile.postal_code
        || country != profile.country
    {
        return Err("신원 프로필 필드가 정규화 형식과 일치하지 않습니다.".into());
    }
    if full_name.is_empty()
        && email.is_empty()
        && phone.is_empty()
        && addr1.is_empty()
        && postal.is_empty()
    {
        return Err("신원 프로필에는 최소 하나 이상의 항목(이름/이메일/전화/주소/우편번호)이 필요합니다.".into());
    }
    Ok(())
}

fn validate_identity_store(store: &IdentityStore) -> Result<(), String> {
    if store.version != IDENTITY_SCHEMA_VERSION {
        return Err("지원하지 않는 신원 저장소 버전입니다.".into());
    }
    if store.profiles.len() > MAX_IDENTITY_PROFILES {
        return Err("신원 프로필 개수가 최대 허용치(8개)를 초과했습니다.".into());
    }
    let mut seen_ids = std::collections::HashSet::with_capacity(store.profiles.len());
    for profile in &store.profiles {
        validate_identity_profile(profile)?;
        if !seen_ids.insert(profile.id.as_str()) {
            return Err("신원 프로필 목록에 중복된 ID가 있습니다.".into());
        }
    }
    Ok(())
}

fn mask_name_for_summary(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    match chars.len() {
        0 => String::new(),
        1 => "*".to_owned(),
        2 => format!("{}*", chars[0]),
        _ => format!("{}***{}", chars[0], chars[chars.len() - 1]),
    }
}

fn mask_email_for_summary(email: &str) -> String {
    let Some((local, domain)) = email.split_once('@') else {
        return if email.is_empty() {
            String::new()
        } else {
            "***".to_owned()
        };
    };
    let first = local.chars().next().unwrap_or('*');
    format!("{first}***@{domain}")
}

fn mask_phone_for_summary(phone: &str) -> String {
    if phone.is_empty() {
        return String::new();
    }
    let digits: Vec<char> = phone.chars().filter(char::is_ascii_digit).collect();
    if digits.len() >= 4 {
        let tail: String = digits[digits.len() - 4..].iter().collect();
        format!("***-{tail}")
    } else {
        "****".to_owned()
    }
}

pub fn summarize_identity_profile(profile: &IdentityProfile) -> IdentityProfileSummary {
    IdentityProfileSummary {
        id: profile.id.clone(),
        label: profile.label.clone(),
        masked_name: mask_name_for_summary(&profile.full_name),
        masked_email: mask_email_for_summary(&profile.email),
        masked_phone: mask_phone_for_summary(&profile.phone),
        has_address: !profile.address_line1.is_empty() || !profile.address_line2.is_empty(),
        has_postal_code: !profile.postal_code.is_empty(),
        has_country: !profile.country.is_empty(),
        updated_at_unix: profile.updated_at_unix,
    }
}

fn load_store(profile_dir: &Path, dek: Option<&VaultDek>) -> Result<IdentityStore, String> {
    let Some(store) = sealed_store::load_and_open_json::<IdentityStore>(
        profile_dir,
        IDENTITY_FILE,
        IDENTITY_MAGIC,
        IDENTITY_HKDF_INFO,
        dek,
        MAX_IDENTITY_FILE_BYTES,
    )?
    else {
        return Ok(IdentityStore::default());
    };
    validate_identity_store(&store)?;
    Ok(store)
}

fn save_store(
    profile_dir: &Path,
    dek: Option<&VaultDek>,
    store: &IdentityStore,
) -> Result<(), String> {
    validate_identity_store(store)?;
    sealed_store::seal_and_save_json(
        profile_dir,
        IDENTITY_FILE,
        "vault_identities",
        IDENTITY_MAGIC,
        IDENTITY_HKDF_INFO,
        dek,
        store,
        MAX_IDENTITY_FILE_BYTES,
    )
}

pub(in crate::shell_core::vault) fn prepare_enroll_dek_migration(
    profile_dir: &Path,
    dek: &VaultDek,
) -> Result<Option<sealed_store::MigratedSealedBlobs>, String> {
    sealed_store::prepare_dek_migration::<IdentityStore>(
        profile_dir,
        IDENTITY_FILE,
        IDENTITY_MAGIC,
        IDENTITY_HKDF_INFO,
        dek,
        MAX_IDENTITY_FILE_BYTES,
    )
}

pub(in crate::shell_core::vault) fn save_raw_migrated_file(
    profile_dir: &Path,
    raw: &[u8],
) -> Result<(), String> {
    sealed_store::save_raw_sealed_bytes(profile_dir, IDENTITY_FILE, "vault_identities", raw)
}

/// Lists non-secret masked identity profile summaries (`0` plaintext PII).
pub fn list_identity_summaries(
    profile_dir: &Path,
    dek: Option<&VaultDek>,
) -> Result<Vec<IdentityProfileSummary>, String> {
    let store = load_store(profile_dir, dek)?;
    let summaries = store.profiles.iter().map(summarize_identity_profile).collect();
    drop(store);
    Ok(summaries)
}

/// Validates and stores (create or update) an identity profile inside `vault.identities.enc`,
/// returning ONLY masked summary views.
pub fn upsert_identity_profile(
    profile_dir: &Path,
    dek: Option<&VaultDek>,
    input: &IdentityProfileInput,
    now_unix: u64,
) -> Result<(IdentityProfileSummary, Vec<IdentityProfileSummary>), String> {
    let id = match input.id.as_deref() {
        Some(raw) => validate_passkey_id(raw)?,
        None => uuid::Uuid::new_v4().hyphenated().to_string(),
    };
    let mut label = sanitize_identity_text(&input.label, MAX_IDENTITY_LABEL_CHARS, "프로필 별칭")?;
    if label.is_empty() {
        label = "기본 신원".to_owned();
    }
    let profile = IdentityProfile {
        id: id.clone(),
        label,
        full_name: sanitize_identity_text(&input.full_name, MAX_FULL_NAME_CHARS, "이름")?,
        email: sanitize_identity_text(&input.email, MAX_EMAIL_CHARS, "이메일")?,
        phone: sanitize_identity_text(&input.phone, MAX_PHONE_CHARS, "전화번호")?,
        address_line1: sanitize_identity_text(&input.address_line1, MAX_ADDRESS_CHARS, "주소 1")?,
        address_line2: sanitize_identity_text(&input.address_line2, MAX_ADDRESS_CHARS, "주소 2")?,
        city: sanitize_identity_text(&input.city, MAX_ADDRESS_CHARS, "도시")?,
        postal_code: sanitize_identity_text(&input.postal_code, MAX_POSTAL_CODE_CHARS, "우편번호")?,
        country: sanitize_identity_text(&input.country, MAX_COUNTRY_CHARS, "국가")?,
        updated_at_unix: now_unix,
    };
    validate_identity_profile(&profile)?;

    let mut store = load_store(profile_dir, dek)?;
    if let Some(slot) = store.profiles.iter_mut().find(|p| p.id == id) {
        *slot = profile;
    } else {
        if store.profiles.len() >= MAX_IDENTITY_PROFILES {
            drop(profile);
            drop(store);
            return Err("신원 프로필은 최대 8개까지 저장할 수 있습니다.".into());
        }
        store.profiles.push(profile);
    }

    save_store(profile_dir, dek, &store)?;
    let updated_summary = store
        .profiles
        .iter()
        .find(|p| p.id == id)
        .map(summarize_identity_profile)
        .ok_or_else(|| "저장된 신원 프로필 요약을 생성하지 못했습니다.".to_owned())?;
    let all_summaries = store.profiles.iter().map(summarize_identity_profile).collect();
    drop(store);
    Ok((updated_summary, all_summaries))
}

pub fn delete_identity_profile(
    profile_dir: &Path,
    dek: Option<&VaultDek>,
    id: &str,
) -> Result<(bool, Vec<IdentityProfileSummary>), String> {
    let valid_id = validate_passkey_id(id)?;
    let mut store = load_store(profile_dir, dek)?;
    let before = store.profiles.len();
    store.profiles.retain(|p| p.id != valid_id);
    let deleted = store.profiles.len() < before;
    if deleted {
        save_store(profile_dir, dek, &store)?;
    }
    let summaries = store.profiles.iter().map(summarize_identity_profile).collect();
    drop(store);
    Ok((deleted, summaries))
}

/// Checks out a single decrypted identity field as UTF-16LE inside a zeroizing [`Secret`]
/// exclusively for host-side `AutofillInjectDriver` injection.
pub fn checkout_identity_field(
    profile_dir: &Path,
    profile_id: &str,
    field_type: AutofillFieldKind,
    dek: Option<&VaultDek>,
) -> Result<Secret, String> {
    if !field_type.is_identity() {
        return Err("신원 자동완성 필드 형식이 아닙니다.".into());
    }
    let valid_id = validate_passkey_id(profile_id)?;
    let store = load_store(profile_dir, dek)?;
    let Some(profile) = store.profiles.iter().find(|p| p.id == valid_id) else {
        drop(store);
        return Err("요청한 신원 프로필을 찾을 수 없습니다.".into());
    };

    let result = match field_type {
        AutofillFieldKind::IdentityFullName => {
            if profile.full_name.is_empty() {
                Err("신원 프로필에 이름이 등록되어 있지 않습니다.".into())
            } else {
                sealed_store::encode_utf16le_secret(&profile.full_name)
            }
        }
        AutofillFieldKind::IdentityEmail => {
            if profile.email.is_empty() {
                Err("신원 프로필에 이메일이 등록되어 있지 않습니다.".into())
            } else {
                sealed_store::encode_utf16le_secret(&profile.email)
            }
        }
        AutofillFieldKind::IdentityPhone => {
            if profile.phone.is_empty() {
                Err("신원 프로필에 전화번호가 등록되어 있지 않습니다.".into())
            } else {
                sealed_store::encode_utf16le_secret(&profile.phone)
            }
        }
        AutofillFieldKind::IdentityAddress => {
            let mut combined = String::new();
            if !profile.address_line1.is_empty() {
                combined.push_str(&profile.address_line1);
                if !profile.address_line2.is_empty() {
                    combined.push(' ');
                    combined.push_str(&profile.address_line2);
                }
            } else if !profile.address_line2.is_empty() {
                combined.push_str(&profile.address_line2);
            } else if !profile.city.is_empty() {
                combined.push_str(&profile.city);
            }
            let res = if combined.is_empty() {
                Err("신원 프로필에 주소가 등록되어 있지 않습니다.".into())
            } else {
                sealed_store::encode_utf16le_secret(&combined)
            };
            sealed_store::wipe_string(&mut combined);
            res
        }
        AutofillFieldKind::IdentityPostalCode => {
            if profile.postal_code.is_empty() {
                Err("신원 프로필에 우편번호가 등록되어 있지 않습니다.".into())
            } else {
                sealed_store::encode_utf16le_secret(&profile.postal_code)
            }
        }
        _ => Err("신원 자동완성 필드 형식이 아닙니다.".into()),
    };
    drop(store);
    result
}

#[allow(clippy::large_enum_variant, clippy::enum_variant_names)]
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum IdentityRequest {
    IdentityList {},
    IdentityUpsert { profile: IdentityProfileInput },
    IdentityDelete { id: String },
}

/// JSON request dispatcher for `/v1/vault` identity actions (`identity_list`,
/// `identity_upsert`, `identity_delete`), returning ONLY masked summary views.
pub fn handle_request(
    profile_dir: &Path,
    dek: Option<&VaultDek>,
    body: &[u8],
    now_unix: u64,
) -> Result<Value, String> {
    if body.len() > super::MAX_REQUEST {
        return Err("신원 Vault 요청 크기가 허용 한도를 넘었습니다.".into());
    }
    let req: IdentityRequest = serde_json::from_slice(body)
        .map_err(|_| "신원 Vault 요청 형식이 올바르지 않거나 허용되지 않은 필드가 있습니다.".to_owned())?;
    match req {
        IdentityRequest::IdentityList {} => {
            let profiles = list_identity_summaries(profile_dir, dek)?;
            Ok(json!({
                "ok": true,
                "maxProfiles": MAX_IDENTITY_PROFILES,
                "profiles": profiles,
            }))
        }
        IdentityRequest::IdentityUpsert { profile } => {
            let (saved, profiles) = upsert_identity_profile(profile_dir, dek, &profile, now_unix)?;
            drop(profile);
            Ok(json!({
                "ok": true,
                "profile": saved,
                "profiles": profiles,
            }))
        }
        IdentityRequest::IdentityDelete { id } => {
            let (deleted, profiles) = delete_identity_profile(profile_dir, dek, &id)?;
            Ok(json!({
                "ok": true,
                "deleted": deleted,
                "profiles": profiles,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;

    fn test_dek(byte: u8) -> VaultDek {
        VaultDek::from_secret(Secret(vec![byte; 32])).unwrap()
    }

    fn sample_input(label: &str, name: &str) -> IdentityProfileInput {
        IdentityProfileInput {
            id: None,
            label: label.into(),
            full_name: name.into(),
            email: "alice.kim@example.com".into(),
            phone: "010-1234-5678".into(),
            address_line1: "123 Gangnam-daero".into(),
            address_line2: "Apt 402".into(),
            city: "Seoul".into(),
            postal_code: "06000".into(),
            country: "KR".into(),
        }
    }

    #[test]
    fn identity_aead_roundtrip_tamper_aad_tag_wrong_dek_and_zero_plaintext_in_debug_or_json() {
        let dir = TestDir::new();
        let dek = test_dek(0xA5);
        let wrong_dek = test_dek(0x5A);

        let input = sample_input("개인 프로필", "Alice Kim");
        let debug_in = format!("{input:?}");
        assert!(!debug_in.contains("Alice Kim"));
        assert!(!debug_in.contains("alice.kim@example.com"));
        assert!(!debug_in.contains("010-1234-5678"));
        assert!(!debug_in.contains("123 Gangnam-daero"));

        let (summary, all) =
            upsert_identity_profile(dir.path(), Some(&dek), &input, 1_795_400_000).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(summary.masked_name, "A***m");
        assert_eq!(summary.masked_email, "a***@example.com");
        assert_eq!(summary.masked_phone, "***-5678");
        assert!(summary.has_address);
        assert!(summary.has_postal_code);

        // JSON response must NEVER contain plaintext identity PII
        let json_str = serde_json::to_string(&all).unwrap();
        for secret_text in [
            "Alice Kim",
            "alice.kim@example.com",
            "010-1234-5678",
            "123 Gangnam-daero",
            "Apt 402",
            "06000",
        ] {
            assert!(
                !json_str.contains(secret_text),
                "JSON summary leaked {secret_text}"
            );
        }

        // File magic and no plaintext on disk
        let enc_path = dir.path().join("naru").join(IDENTITY_FILE);
        let raw_bytes = fs::read(&enc_path).unwrap();
        assert!(raw_bytes.starts_with(IDENTITY_MAGIC));
        assert!(!raw_bytes
            .windows("Alice Kim".len())
            .any(|w| w == b"Alice Kim"));

        // Wrong DEK & locked (None) fail closed
        assert!(list_identity_summaries(dir.path(), Some(&wrong_dek)).is_err());
        assert!(list_identity_summaries(dir.path(), None).is_err());

        // Checkout individual fields cleanly
        let decode_utf16le = |sec: Secret| -> String {
            let units: Vec<u16> = sec
                .as_bytes()
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect();
            String::from_utf16(&units).unwrap()
        };
        assert_eq!(
            decode_utf16le(
                checkout_identity_field(
                    dir.path(),
                    &summary.id,
                    AutofillFieldKind::IdentityFullName,
                    Some(&dek)
                )
                .unwrap()
            ),
            "Alice Kim"
        );
        assert_eq!(
            decode_utf16le(
                checkout_identity_field(
                    dir.path(),
                    &summary.id,
                    AutofillFieldKind::IdentityAddress,
                    Some(&dek)
                )
                .unwrap()
            ),
            "123 Gangnam-daero Apt 402"
        );
        assert_eq!(
            decode_utf16le(
                checkout_identity_field(
                    dir.path(),
                    &summary.id,
                    AutofillFieldKind::IdentityPostalCode,
                    Some(&dek)
                )
                .unwrap()
            ),
            "06000"
        );

        // Non-identity field rejected
        assert!(checkout_identity_field(
            dir.path(),
            &summary.id,
            AutofillFieldKind::CardNumber,
            Some(&dek)
        )
        .is_err());

        // Tamper AAD (salt/header byte) -> fail closed
        let mut tampered_aad = raw_bytes.clone();
        tampered_aad[15] ^= 0xFF;
        fs::write(&enc_path, &tampered_aad).unwrap();
        assert!(list_identity_summaries(dir.path(), Some(&dek)).is_err());

        // Tamper GCM tag (last byte) -> fail closed
        let mut tampered_tag = raw_bytes.clone();
        let last_idx = tampered_tag.len() - 1;
        tampered_tag[last_idx] ^= 0xFF;
        fs::write(&enc_path, &tampered_tag).unwrap();
        assert!(list_identity_summaries(dir.path(), Some(&dek)).is_err());

        // Restore valid file and verify delete
        fs::write(&enc_path, &raw_bytes).unwrap();
        let (deleted, remaining) =
            delete_identity_profile(dir.path(), Some(&dek), &summary.id).unwrap();
        assert!(deleted);
        assert!(remaining.is_empty());
    }

    #[test]
    fn identity_enforces_max_8_profiles_bidi_control_caps_and_dpapi_fallback() {
        let dir = TestDir::new();
        let dek = test_dek(0x33);

        // Reject BiDi, control char, oversized field, bad email
        let mut bidi = sample_input("Home", "Bob\u{202E}");
        assert!(upsert_identity_profile(dir.path(), Some(&dek), &bidi, 100).is_err());
        bidi.full_name = "Bob".into();
        bidi.email = "not-an-email".into();
        assert!(upsert_identity_profile(dir.path(), Some(&dek), &bidi, 100).is_err());
        bidi.email = "bob@example.com".into();
        bidi.postal_code = "1".repeat(MAX_POSTAL_CODE_CHARS + 1);
        assert!(upsert_identity_profile(dir.path(), Some(&dek), &bidi, 100).is_err());

        // Max 8 profiles enforced
        for idx in 0..MAX_IDENTITY_PROFILES {
            let inp = sample_input(&format!("Profile {idx}"), &format!("User {idx}"));
            upsert_identity_profile(dir.path(), Some(&dek), &inp, 100 + idx as u64).unwrap();
        }
        let ninth = sample_input("Profile 8", "User 8");
        assert!(upsert_identity_profile(dir.path(), Some(&dek), &ninth, 200).is_err());

        // IdentityProfile Debug redacts PII and Drop volatile-zeroizes buffers
        let mut prof = IdentityProfile {
            id: uuid::Uuid::new_v4().hyphenated().to_string(),
            label: "SecretLabel".into(),
            full_name: "Sensitive Name".into(),
            email: "secret@example.com".into(),
            phone: "010-9999-8888".into(),
            address_line1: "Hidden Street 1".into(),
            address_line2: "Suite 9".into(),
            city: "Seoul".into(),
            postal_code: "12345".into(),
            country: "KR".into(),
            updated_at_unix: 10,
        };
        let dbg_out = format!("{prof:?}");
        assert!(!dbg_out.contains("Sensitive Name"));
        assert!(!dbg_out.contains("secret@example.com"));
        sealed_store::wipe_string(&mut prof.full_name);
        assert!(prof.full_name.is_empty());

        // DPAPI fallback (dek = None) roundtrip on Windows
        #[cfg(windows)]
        {
            let dpapi_dir = TestDir::new();
            let req = serde_json::to_vec(&json!({
                "action": "identity_upsert",
                "profile": {
                    "label": "집",
                    "full_name": "홍길동",
                    "email": "hong@example.com",
                    "phone": "010-1111-2222",
                    "address_line1": "서울시 중구 세종대로 110",
                    "postal_code": "04524",
                    "country": "KR"
                }
            }))
            .unwrap();
            let res = handle_request(dpapi_dir.path(), None, &req, 500).unwrap();
            assert_eq!(res["ok"], true);
            assert!(!res.to_string().contains("홍길동"));
            assert!(!res.to_string().contains("hong@example.com"));
            assert!(!res.to_string().contains("04524"));

            // Cannot downgrade when VaultDek becomes active
            assert!(list_identity_summaries(dpapi_dir.path(), Some(&dek)).is_err());

            let list_res =
                handle_request(dpapi_dir.path(), None, br#"{"action":"identity_list"}"#, 501)
                    .unwrap();
            assert_eq!(list_res["profiles"].as_array().unwrap().len(), 1);
        }
    }
}
