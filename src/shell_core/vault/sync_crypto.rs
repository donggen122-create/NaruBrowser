//! Zero-knowledge End-to-End Encrypted (E2EE) Vault sync envelope cryptography,
//! host-persisted monotonic rollback protection, and deterministic conflict-preserving merge.
//!
//! Cryptographic & D-6 invariants:
//! - Envelope magic: `NARUVSYNC\x01`, RFC 5869 HKDF-SHA256 (`ring::hkdf::HKDF_SHA256`) deriving a
//!   32-byte sync subkey from `VaultDek`, AES-256-GCM with AAD binding
//!   `SYNC_MAGIC || len(account_id) || account_id || len(object_id) || object_id || version || salt || nonce`.
//! - `SyncEntryRecord` and `VaultSyncSnapshot` implement `Drop` to volatile-zero `value_b64` bytes
//!   (+ spare capacity) via `write_volatile(0)` + `compiler_fence(SeqCst)`.
//! - Temporary HKDF key array and serialized snapshot plaintext buffers are volatile-zeroed on
//!   both `Ok` and `Err` paths.
//! - Host persists `last_sync_version` per `(account_id, object_id)` in `<profile>/naru/vault_sync_versions.json`
//!   using handle-first anti-reparse/single-hardlink/NTFS DACL atomic storage and enforces
//!   `env.version >= 1 && env.version >= persisted_version.max(min_version)`.

use super::{
    health::{
        canonicalize_binding_origin, is_bidi_or_format_char, prune_tombstones,
        record_entry_tombstone, sanitize_username_label, touch_entry_timestamp, OriginBinding,
        VaultOriginsStore,
    },
    lock::{validate_master_password, VaultDek, VaultLockError, PBKDF2_ROUNDS},
    name as validate_entry_name,
    passkey::{
        open_regular_file_checked, save_private_json_atomic, validate_passkey_metadata,
        PasskeyMetadata, MAX_PASSKEY_ENTRIES,
    },
    protected_value, seal_with_dek, totp, unlock_with_dek, wipe, Secret, MAX_NAMES,
    MAX_NAME_CHARS, MAX_VALUE_BYTES, TOTP_PREFIX,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fmt,
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{compiler_fence, Ordering},
};

pub const SYNC_MAGIC: &[u8; 10] = b"NARUVSYNC\x01";
pub const SYNC_FORMAT_VERSION: u8 = 1;
pub const WORKSPACE_SYNC_MAGIC: &[u8; 8] = b"NARUWS01";
pub const WORKSPACE_SYNC_FORMAT_VERSION: u8 = 1;
pub const DEFAULT_WORKSPACE_SYNC_OBJECT_ID: &str = "workspace-sessions";
pub const DEK_TRANSFER_MAGIC: &[u8; 8] = b"NARUDEK1";
pub const DEK_TRANSFER_VERSION: u8 = 1;
pub const DEK_TRANSFER_TTL_SECS: u64 = 15 * 60;
pub const DEK_TRANSFER_MAX_CLOCK_SKEW_SECS: u64 = 120;
pub const MAX_DEK_TRANSFER_ENVELOPE_BYTES: usize = 8 * 1024;
pub const MAX_SYNC_ENVELOPE_BYTES: usize = 2 * 1024 * 1024; // 2 MiB wire JSON ceiling
pub const MAX_VAULT_ENVELOPE_RAW_CIPHERTEXT_BYTES: usize = 1_500_000; // ~1.43 MiB raw AEAD ciphertext ceiling
pub const MAX_SYNC_ENTRIES: usize = 2_048;
pub const MAX_SYNC_PASSKEYS: usize = MAX_PASSKEY_ENTRIES;
pub const SYNC_VERSIONS_FILE: &str = "vault_sync_versions.json";
pub const SYNC_VERSIONS_SCHEMA_VERSION: u8 = 1;
pub const MAX_SYNC_VERSIONS_FILE_BYTES: usize = 64 * 1024;
pub const MAX_SYNC_VERSION_RECORDS: usize = 128;

const SYNC_SALT_BYTES: usize = 32;
const SYNC_NONCE_BYTES: usize = 12;
const SYNC_TAG_BYTES: usize = 16;
const SYNC_KEY_BYTES: usize = 32;
const DEK_TRANSFER_SALT_BYTES: usize = 16;
const DEK_TRANSFER_DEK_BYTES: usize = 32;
const SYNC_HKDF_INFO: &[u8] = b"naru-vault-sync-subkey-v1";
const WORKSPACE_SYNC_HKDF_INFO: &[u8] = b"naru-workspace-sync-subkey-v1";
const MAX_SYNC_ID_BYTES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DekTransferEnvelope {
    pub magic_b64: String,
    pub schema_version: u8,
    pub key_generation_id: String,
    pub created_at_unix: u64,
    pub expires_at_unix: u64,
    pub kdf_iterations: u32,
    pub salt_b64: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VaultSyncEnvelope {
    /// `base64(b"NARUVSYNC\x01")`.
    pub magic_b64: String,
    pub account_id: String,
    pub object_id: String,
    /// Monotonic sync version (`>= 1`).
    pub version: u64,
    /// 32-byte CSPRNG HKDF salt.
    pub salt_b64: String,
    /// 12-byte CSPRNG AES-256-GCM nonce.
    pub nonce_b64: String,
    /// Ciphertext concatenated with 16-byte GCM tag.
    pub ciphertext_b64: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncEntryRecord {
    pub name: String,
    /// `"password"` | `"totp"` | `"note"`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username_label: Option<String>,
    /// Base64-encoded UTF-16LE secret payload inside encrypted snapshot ONLY (wiped on `Drop`).
    pub value_b64: String,
    pub updated_at_unix: u64,
    #[serde(default)]
    pub deleted: bool,
}

impl fmt::Debug for SyncEntryRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncEntryRecord")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("origin", &self.origin)
            .field("username_label", &self.username_label)
            .field("value_b64", &"[REDACTED]")
            .field("updated_at_unix", &self.updated_at_unix)
            .field("deleted", &self.deleted)
            .finish()
    }
}

fn wipe_string_in_place(s: &mut String) {
    // SAFETY: writing 0x00 to every initialized and spare byte preserves UTF-8 validity (NUL bytes).
    let vec = unsafe { s.as_mut_vec() };
    wipe(vec);
    for uninit in vec.spare_capacity_mut() {
        unsafe { std::ptr::write_volatile(uninit.as_mut_ptr(), 0) };
    }
    vec.clear();
    compiler_fence(Ordering::SeqCst);
}

impl Drop for SyncEntryRecord {
    fn drop(&mut self) {
        wipe_string_in_place(&mut self.value_b64);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VaultSyncSnapshot {
    pub schema_version: u8,
    pub exported_at_unix: u64,
    pub entries: Vec<SyncEntryRecord>,
    pub passkeys: Vec<PasskeyMetadata>,
}

impl Drop for VaultSyncSnapshot {
    fn drop(&mut self) {
        for entry in &mut self.entries {
            wipe_string_in_place(&mut entry.value_b64);
        }
        compiler_fence(Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeReport {
    pub merged: VaultSyncSnapshot,
    pub added: usize,
    pub updated: usize,
    pub conflicts_preserved: usize,
    pub tombstones_applied: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SyncVersionsStore {
    version: u8,
    #[serde(default)]
    versions: BTreeMap<String, u64>,
}

impl Default for SyncVersionsStore {
    fn default() -> Self {
        Self {
            version: SYNC_VERSIONS_SCHEMA_VERSION,
            versions: BTreeMap::new(),
        }
    }
}

/// Validates a sync identifier (`account_id` or `object_id`): `1..=64` ASCII `[A-Za-z0-9._-]`,
/// rejecting path traversal (`..`), slashes, whitespace, and control/BiDi characters.
pub fn validate_sync_id(raw: &str) -> Result<&str, VaultLockError> {
    if raw.is_empty()
        || raw.len() > MAX_SYNC_ID_BYTES
        || raw.contains("..")
        || raw
            .bytes()
            .any(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')))
    {
        return Err(VaultLockError::CorruptedEnvelope);
    }
    Ok(raw)
}

fn build_sync_aad_with_magic(
    magic: &[u8],
    account_id: &str,
    object_id: &str,
    version: u64,
    salt: &[u8],
    nonce: &[u8],
) -> Vec<u8> {
    let mut aad = Vec::with_capacity(
        magic.len() + 4 + account_id.len() + 4 + object_id.len() + 8 + salt.len() + nonce.len(),
    );
    aad.extend_from_slice(magic);
    aad.extend_from_slice(&(account_id.len() as u32).to_be_bytes());
    aad.extend_from_slice(account_id.as_bytes());
    aad.extend_from_slice(&(object_id.len() as u32).to_be_bytes());
    aad.extend_from_slice(object_id.as_bytes());
    aad.extend_from_slice(&version.to_be_bytes());
    aad.extend_from_slice(salt);
    aad.extend_from_slice(nonce);
    aad
}

/// Deterministic 16-char lowercase hex fingerprint of `VaultDek` (non-secret key generation ID).
pub fn dek_key_generation_id(dek: &VaultDek) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"naru-dek-gen-v1:");
    hasher.update(dek.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Computes a 6-digit Short Authentication String (SAS) confirmation code bound to every field
/// of a [`DekTransferEnvelope`] so out-of-band confirmation defeats MITM/substitution attacks.
pub fn compute_dek_transfer_sas_code(env: &DekTransferEnvelope) -> Result<String, VaultLockError> {
    if env.schema_version != DEK_TRANSFER_VERSION
        || env.key_generation_id.len() != 16
        || !env
            .key_generation_id
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(VaultLockError::CorruptedEnvelope);
    }
    let mut hasher = Sha256::new();
    hasher.update(DEK_TRANSFER_MAGIC);
    hasher.update([env.schema_version]);
    hasher.update(env.key_generation_id.as_bytes());
    hasher.update(env.created_at_unix.to_be_bytes());
    hasher.update(env.expires_at_unix.to_be_bytes());
    hasher.update(env.kdf_iterations.to_be_bytes());
    hasher.update((env.salt_b64.len() as u32).to_be_bytes());
    hasher.update(env.salt_b64.as_bytes());
    hasher.update((env.nonce_b64.len() as u32).to_be_bytes());
    hasher.update(env.nonce_b64.as_bytes());
    hasher.update((env.ciphertext_b64.len() as u32).to_be_bytes());
    hasher.update(env.ciphertext_b64.as_bytes());
    let digest = hasher.finalize();
    let val = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    Ok(format!("{val:06}"))
}

fn build_dek_transfer_aad(
    schema_version: u8,
    key_generation_id: &str,
    created_at_unix: u64,
    expires_at_unix: u64,
    kdf_iterations: u32,
    salt: &[u8],
    nonce: &[u8],
) -> Vec<u8> {
    let mut aad = Vec::with_capacity(
        DEK_TRANSFER_MAGIC.len()
            + 1
            + key_generation_id.len()
            + 8
            + 8
            + 4
            + salt.len()
            + nonce.len(),
    );
    aad.extend_from_slice(DEK_TRANSFER_MAGIC);
    aad.push(schema_version);
    aad.extend_from_slice(key_generation_id.as_bytes());
    aad.extend_from_slice(&created_at_unix.to_be_bytes());
    aad.extend_from_slice(&expires_at_unix.to_be_bytes());
    aad.extend_from_slice(&kdf_iterations.to_be_bytes());
    aad.extend_from_slice(salt);
    aad.extend_from_slice(nonce);
    aad
}

fn ct_eq_ascii(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    let equal = unsafe { std::ptr::read_volatile(&diff) == 0 };
    compiler_fence(Ordering::SeqCst);
    equal
}

fn validate_utf16le_secret(bytes: &[u8]) -> Result<(), VaultLockError> {
    if bytes.is_empty() || bytes.len() > MAX_VALUE_BYTES || !bytes.len().is_multiple_of(2) {
        return Err(VaultLockError::CorruptedEnvelope);
    }
    let units = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]));
    for decoded in char::decode_utf16(units) {
        if decoded.is_err() {
            return Err(VaultLockError::CorruptedEnvelope);
        }
    }
    Ok(())
}

/// Validates every field of a `VaultSyncSnapshot` before sealing and after decryption.
pub fn validate_sync_snapshot(snapshot: &VaultSyncSnapshot) -> Result<(), VaultLockError> {
    if snapshot.schema_version != SYNC_FORMAT_VERSION {
        return Err(VaultLockError::CorruptedEnvelope);
    }
    if snapshot.entries.len() > MAX_SYNC_ENTRIES || snapshot.passkeys.len() > MAX_SYNC_PASSKEYS {
        return Err(VaultLockError::CorruptedEnvelope);
    }

    let mut seen_names = HashSet::with_capacity(snapshot.entries.len());
    for entry in &snapshot.entries {
        if validate_entry_name(&entry.name).ok() != Some(entry.name.as_str()) {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        if entry.name.chars().any(is_bidi_or_format_char) {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        if !seen_names.insert(entry.name.as_str()) {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        if !matches!(entry.kind.as_str(), "password" | "totp" | "note") {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        if let Some(origin) = entry.origin.as_deref() {
            let canon =
                canonicalize_binding_origin(origin).map_err(|_| VaultLockError::CorruptedEnvelope)?;
            if canon != origin {
                return Err(VaultLockError::CorruptedEnvelope);
            }
        }
        if let Some(label) = entry.username_label.as_deref() {
            let clean = sanitize_username_label(Some(label))
                .map_err(|_| VaultLockError::CorruptedEnvelope)?;
            if clean.as_deref() != Some(label) {
                return Err(VaultLockError::CorruptedEnvelope);
            }
        }
        if entry.deleted {
            if !entry.value_b64.is_empty() {
                let decoded = Secret(
                    STANDARD
                        .decode(&entry.value_b64)
                        .map_err(|_| VaultLockError::CorruptedEnvelope)?,
                );
                if !decoded.as_bytes().is_empty() {
                    return Err(VaultLockError::CorruptedEnvelope);
                }
            }
        } else {
            if entry.value_b64.is_empty() || entry.value_b64.len() > (MAX_VALUE_BYTES * 4 / 3 + 8) {
                return Err(VaultLockError::CorruptedEnvelope);
            }
            let decoded = Secret(
                STANDARD
                    .decode(&entry.value_b64)
                    .map_err(|_| VaultLockError::CorruptedEnvelope)?,
            );
            validate_utf16le_secret(decoded.as_bytes())?;
            if entry.kind == "totp" {
                totp::validate(decoded.as_bytes())
                    .map_err(|_| VaultLockError::CorruptedEnvelope)?;
            }
        }
    }

    let mut seen_pk_ids = HashSet::with_capacity(snapshot.passkeys.len());
    let mut seen_pk_creds = HashSet::with_capacity(snapshot.passkeys.len());
    for pk in &snapshot.passkeys {
        validate_passkey_metadata(pk).map_err(|_| VaultLockError::CorruptedEnvelope)?;
        if !seen_pk_ids.insert(pk.id.as_str())
            || !seen_pk_creds.insert(pk.credential_id_b64url.as_str())
        {
            return Err(VaultLockError::CorruptedEnvelope);
        }
    }

    Ok(())
}

#[cfg(windows)]
mod crypto_impl {
    use super::*;
    use ring::{
        aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN},
        hkdf::{self, HKDF_SHA256},
        pbkdf2::{self, PBKDF2_HMAC_SHA256},
        rand::{SecureRandom, SystemRandom},
    };
    use std::mem::{size_of, MaybeUninit};

    struct ZeroizingKeyBytes([u8; SYNC_KEY_BYTES]);

    impl Drop for ZeroizingKeyBytes {
        fn drop(&mut self) {
            wipe(&mut self.0);
        }
    }

    struct SyncKeyType;

    impl hkdf::KeyType for SyncKeyType {
        fn len(&self) -> usize {
            SYNC_KEY_BYTES
        }
    }

    struct ZeroizingAeadKey(MaybeUninit<LessSafeKey>);

    impl ZeroizingAeadKey {
        fn from_raw(raw_key: &[u8; SYNC_KEY_BYTES]) -> Result<Self, VaultLockError> {
            let unbound =
                UnboundKey::new(&AES_256_GCM, raw_key).map_err(|_| VaultLockError::CryptoFailure)?;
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

    fn derive_sync_subkey(
        dek: &VaultDek,
        salt: &[u8],
        hkdf_info: &[u8],
    ) -> Result<ZeroizingAeadKey, VaultLockError> {
        let hkdf_salt = hkdf::Salt::new(HKDF_SHA256, salt);
        let prk = hkdf_salt.extract(dek.as_bytes());
        let info = [hkdf_info];
        let okm = prk
            .expand(&info, SyncKeyType)
            .map_err(|_| VaultLockError::CryptoFailure)?;
        let mut raw_key = ZeroizingKeyBytes([0u8; SYNC_KEY_BYTES]);
        okm.fill(&mut raw_key.0)
            .map_err(|_| VaultLockError::CryptoFailure)?;
        // `raw_key` is volatile-zeroed on Drop on both Ok and Err paths.
        ZeroizingAeadKey::from_raw(&raw_key.0)
    }

    fn seal_bytes_envelope_inner(
        dek: &VaultDek,
        magic: &[u8],
        hkdf_info: &[u8],
        account_id: &str,
        object_id: &str,
        version: u64,
        mut plain: Secret,
    ) -> Result<VaultSyncEnvelope, VaultLockError> {
        let _ = validate_sync_id(account_id)?;
        let _ = validate_sync_id(object_id)?;
        if version < 1 {
            return Err(VaultLockError::CorruptedEnvelope);
        }

        let rng = SystemRandom::new();
        let mut salt = [0u8; SYNC_SALT_BYTES];
        rng.fill(&mut salt)
            .map_err(|_| VaultLockError::CryptoFailure)?;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rng.fill(&mut nonce_bytes)
            .map_err(|_| VaultLockError::CryptoFailure)?;

        // Check ceiling before encryption so ciphertext <= MAX_VAULT_ENVELOPE_RAW_CIPHERTEXT_BYTES
        // and wire JSON stays within MAX_SYNC_ENVELOPE_BYTES (2 MiB).
        let max_plain_bytes = MAX_VAULT_ENVELOPE_RAW_CIPHERTEXT_BYTES.saturating_sub(SYNC_TAG_BYTES);
        if plain.0.len() > max_plain_bytes {
            return Err(VaultLockError::CorruptedEnvelope);
        }

        let key = derive_sync_subkey(dek, &salt, hkdf_info)?;
        let aad = build_sync_aad_with_magic(magic, account_id, object_id, version, &salt, &nonce_bytes);
        let nonce = Nonce::try_assume_unique_for_key(&nonce_bytes)
            .map_err(|_| VaultLockError::CryptoFailure)?;

        let tag = key
            .get()
            .seal_in_place_separate_tag(nonce, Aad::from(&aad), &mut plain.0)
            .map_err(|_| VaultLockError::CryptoFailure)?;
        plain.0.extend_from_slice(tag.as_ref());

        let env = VaultSyncEnvelope {
            magic_b64: STANDARD.encode(magic),
            account_id: account_id.to_owned(),
            object_id: object_id.to_owned(),
            version,
            salt_b64: STANDARD.encode(salt),
            nonce_b64: STANDARD.encode(nonce_bytes),
            ciphertext_b64: STANDARD.encode(&plain.0),
        };
        drop(plain);
        drop(key);

        let wire_bytes = serde_json::to_vec(&env)
            .map_err(|_| VaultLockError::CryptoFailure)?
            .len();
        if wire_bytes > MAX_SYNC_ENVELOPE_BYTES || estimate_envelope_bytes(&env) > MAX_SYNC_ENVELOPE_BYTES {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        Ok(env)
    }

    fn open_bytes_envelope_inner(
        dek: &VaultDek,
        expected_magic: &[u8],
        hkdf_info: &[u8],
        expected_account_id: &str,
        expected_object_id: &str,
        min_version: u64,
        env: &VaultSyncEnvelope,
    ) -> Result<Secret, VaultLockError> {
        let _ = validate_sync_id(expected_account_id)?;
        let _ = validate_sync_id(expected_object_id)?;

        // Enforce MAX_SYNC_ENVELOPE_BYTES BEFORE any base64 decoding.
        if estimate_envelope_bytes(env) > MAX_SYNC_ENVELOPE_BYTES
            || env.magic_b64.len() > 32
            || env.salt_b64.len() > 64
            || env.nonce_b64.len() > 32
        {
            return Err(VaultLockError::CorruptedEnvelope);
        }

        if env.account_id != expected_account_id || env.object_id != expected_object_id {
            return Err(VaultLockError::InvalidCredentials);
        }
        let required_min = min_version.max(1);
        if env.version < required_min {
            return Err(VaultLockError::InvalidCredentials);
        }

        let magic = STANDARD
            .decode(&env.magic_b64)
            .map_err(|_| VaultLockError::CorruptedEnvelope)?;
        if magic.as_slice() != expected_magic {
            return Err(VaultLockError::CorruptedEnvelope);
        }

        let salt = STANDARD
            .decode(&env.salt_b64)
            .map_err(|_| VaultLockError::CorruptedEnvelope)?;
        if salt.len() != SYNC_SALT_BYTES {
            return Err(VaultLockError::CorruptedEnvelope);
        }

        let nonce_bytes = STANDARD
            .decode(&env.nonce_b64)
            .map_err(|_| VaultLockError::CorruptedEnvelope)?;
        if nonce_bytes.len() != SYNC_NONCE_BYTES {
            return Err(VaultLockError::CorruptedEnvelope);
        }

        let ciphertext = STANDARD
            .decode(&env.ciphertext_b64)
            .map_err(|_| VaultLockError::CorruptedEnvelope)?;
        if ciphertext.len() < SYNC_TAG_BYTES || ciphertext.len() > MAX_SYNC_ENVELOPE_BYTES {
            return Err(VaultLockError::CorruptedEnvelope);
        }

        let key = derive_sync_subkey(dek, &salt, hkdf_info)?;
        let aad = build_sync_aad_with_magic(
            expected_magic,
            expected_account_id,
            expected_object_id,
            env.version,
            &salt,
            &nonce_bytes,
        );
        let nonce = Nonce::try_assume_unique_for_key(&nonce_bytes)
            .map_err(|_| VaultLockError::CorruptedEnvelope)?;

        let mut work = Secret(ciphertext);
        let plain_len = key
            .get()
            .open_in_place(nonce, Aad::from(&aad), &mut work.0)
            .map_err(|_| VaultLockError::InvalidCredentials)?
            .len();
        work.0.truncate(plain_len);
        drop(key);
        Ok(work)
    }

    pub(super) fn seal_sync_envelope_inner(
        dek: &VaultDek,
        account_id: &str,
        object_id: &str,
        version: u64,
        snapshot: &VaultSyncSnapshot,
    ) -> Result<VaultSyncEnvelope, VaultLockError> {
        validate_sync_snapshot(snapshot)?;
        let plain = Secret(
            serde_json::to_vec(snapshot).map_err(|_| VaultLockError::CryptoFailure)?,
        );
        seal_bytes_envelope_inner(
            dek,
            SYNC_MAGIC,
            SYNC_HKDF_INFO,
            account_id,
            object_id,
            version,
            plain,
        )
    }

    pub(super) fn open_sync_envelope_inner(
        dek: &VaultDek,
        expected_account_id: &str,
        expected_object_id: &str,
        min_version: u64,
        env: &VaultSyncEnvelope,
    ) -> Result<VaultSyncSnapshot, VaultLockError> {
        let work = open_bytes_envelope_inner(
            dek,
            SYNC_MAGIC,
            SYNC_HKDF_INFO,
            expected_account_id,
            expected_object_id,
            min_version,
            env,
        )?;
        let snapshot: VaultSyncSnapshot =
            serde_json::from_slice(&work.0).map_err(|_| VaultLockError::CorruptedEnvelope)?;
        drop(work);
        validate_sync_snapshot(&snapshot)?;
        Ok(snapshot)
    }

    pub(super) fn seal_workspace_sync_envelope_inner(
        dek: &VaultDek,
        account_id: &str,
        object_id: &str,
        version: u64,
        file: &crate::workspace_sessions::WorkspaceSessionsFile,
        extension_origin: &str,
    ) -> Result<VaultSyncEnvelope, VaultLockError> {
        let normalized =
            crate::workspace_sessions::validate_and_normalize_file(file.clone(), extension_origin)
                .map_err(|_| VaultLockError::CorruptedEnvelope)?;
        let plain = Secret(
            serde_json::to_vec(&normalized).map_err(|_| VaultLockError::CryptoFailure)?,
        );
        seal_bytes_envelope_inner(
            dek,
            WORKSPACE_SYNC_MAGIC,
            WORKSPACE_SYNC_HKDF_INFO,
            account_id,
            object_id,
            version,
            plain,
        )
    }

    pub(super) fn open_workspace_sync_envelope_inner(
        dek: &VaultDek,
        expected_account_id: &str,
        expected_object_id: &str,
        min_version: u64,
        env: &VaultSyncEnvelope,
        extension_origin: &str,
    ) -> Result<crate::workspace_sessions::WorkspaceSessionsFile, VaultLockError> {
        let work = open_bytes_envelope_inner(
            dek,
            WORKSPACE_SYNC_MAGIC,
            WORKSPACE_SYNC_HKDF_INFO,
            expected_account_id,
            expected_object_id,
            min_version,
            env,
        )?;
        let parsed: crate::workspace_sessions::WorkspaceSessionsFile =
            serde_json::from_slice(&work.0).map_err(|_| VaultLockError::CorruptedEnvelope)?;
        drop(work);
        crate::workspace_sessions::validate_and_normalize_file(parsed, extension_origin)
            .map_err(|_| VaultLockError::CorruptedEnvelope)
    }

    pub(super) fn seal_dek_transfer_inner(
        dek: &VaultDek,
        transfer_passphrase: &Secret,
        now_unix: u64,
    ) -> Result<(DekTransferEnvelope, String), VaultLockError> {
        validate_master_password(transfer_passphrase)?;
        if dek.as_bytes().len() != DEK_TRANSFER_DEK_BYTES {
            return Err(VaultLockError::CryptoFailure);
        }
        let rng = SystemRandom::new();
        let mut salt = [0u8; DEK_TRANSFER_SALT_BYTES];
        rng.fill(&mut salt)
            .map_err(|_| VaultLockError::CryptoFailure)?;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rng.fill(&mut nonce_bytes)
            .map_err(|_| VaultLockError::CryptoFailure)?;

        let mut raw_kek = ZeroizingKeyBytes([0u8; SYNC_KEY_BYTES]);
        pbkdf2::derive(
            PBKDF2_HMAC_SHA256,
            PBKDF2_ROUNDS,
            &salt,
            &transfer_passphrase.0,
            &mut raw_kek.0,
        );
        let key = ZeroizingAeadKey::from_raw(&raw_kek.0)?;
        drop(raw_kek);

        let key_generation_id = dek_key_generation_id(dek);
        let expires_at_unix = now_unix.saturating_add(DEK_TRANSFER_TTL_SECS);
        let kdf_iterations = PBKDF2_ROUNDS.get();
        let aad = build_dek_transfer_aad(
            DEK_TRANSFER_VERSION,
            &key_generation_id,
            now_unix,
            expires_at_unix,
            kdf_iterations,
            &salt,
            &nonce_bytes,
        );
        let nonce = Nonce::try_assume_unique_for_key(&nonce_bytes)
            .map_err(|_| VaultLockError::CryptoFailure)?;
        let mut buf = Secret(dek.as_bytes().to_vec());
        let tag = key
            .get()
            .seal_in_place_separate_tag(nonce, Aad::from(&aad), &mut buf.0)
            .map_err(|_| VaultLockError::CryptoFailure)?;
        buf.0.extend_from_slice(tag.as_ref());
        drop(key);

        let env = DekTransferEnvelope {
            magic_b64: STANDARD.encode(DEK_TRANSFER_MAGIC),
            schema_version: DEK_TRANSFER_VERSION,
            key_generation_id,
            created_at_unix: now_unix,
            expires_at_unix,
            kdf_iterations,
            salt_b64: STANDARD.encode(salt),
            nonce_b64: STANDARD.encode(nonce_bytes),
            ciphertext_b64: STANDARD.encode(&buf.0),
        };
        drop(buf);
        let sas = compute_dek_transfer_sas_code(&env)?;
        Ok((env, sas))
    }

    pub(super) fn open_dek_transfer_inner(
        env: &DekTransferEnvelope,
        transfer_passphrase: &Secret,
        expected_sas: &str,
        now_unix: u64,
    ) -> Result<VaultDek, VaultLockError> {
        let sas_trimmed = expected_sas.trim();
        if sas_trimmed.len() != 6 || !sas_trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return Err(VaultLockError::InvalidCredentials);
        }
        let wire_len = env.magic_b64.len()
            + env.key_generation_id.len()
            + env.salt_b64.len()
            + env.nonce_b64.len()
            + env.ciphertext_b64.len()
            + 192;
        if wire_len > MAX_DEK_TRANSFER_ENVELOPE_BYTES
            || env.schema_version != DEK_TRANSFER_VERSION
            || env.kdf_iterations != PBKDF2_ROUNDS.get()
        {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        if env.expires_at_unix < env.created_at_unix
            || env.expires_at_unix > env.created_at_unix.saturating_add(DEK_TRANSFER_TTL_SECS)
            || env.created_at_unix > now_unix.saturating_add(DEK_TRANSFER_MAX_CLOCK_SKEW_SECS)
            || now_unix > env.expires_at_unix
        {
            return Err(VaultLockError::InvalidCredentials);
        }
        let computed_sas = compute_dek_transfer_sas_code(env)?;
        if !ct_eq_ascii(sas_trimmed, &computed_sas) {
            return Err(VaultLockError::InvalidCredentials);
        }
        let magic = STANDARD
            .decode(&env.magic_b64)
            .map_err(|_| VaultLockError::CorruptedEnvelope)?;
        if magic.as_slice() != DEK_TRANSFER_MAGIC {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        let salt = STANDARD
            .decode(&env.salt_b64)
            .map_err(|_| VaultLockError::CorruptedEnvelope)?;
        if salt.len() != DEK_TRANSFER_SALT_BYTES {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        let nonce_bytes = STANDARD
            .decode(&env.nonce_b64)
            .map_err(|_| VaultLockError::CorruptedEnvelope)?;
        if nonce_bytes.len() != NONCE_LEN {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        let ciphertext = STANDARD
            .decode(&env.ciphertext_b64)
            .map_err(|_| VaultLockError::CorruptedEnvelope)?;
        if ciphertext.len() != DEK_TRANSFER_DEK_BYTES + SYNC_TAG_BYTES {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        validate_master_password(transfer_passphrase)?;

        let mut raw_kek = ZeroizingKeyBytes([0u8; SYNC_KEY_BYTES]);
        pbkdf2::derive(
            PBKDF2_HMAC_SHA256,
            PBKDF2_ROUNDS,
            &salt,
            &transfer_passphrase.0,
            &mut raw_kek.0,
        );
        let key = ZeroizingAeadKey::from_raw(&raw_kek.0)?;
        drop(raw_kek);

        let aad = build_dek_transfer_aad(
            env.schema_version,
            &env.key_generation_id,
            env.created_at_unix,
            env.expires_at_unix,
            env.kdf_iterations,
            &salt,
            &nonce_bytes,
        );
        let nonce = Nonce::try_assume_unique_for_key(&nonce_bytes)
            .map_err(|_| VaultLockError::CorruptedEnvelope)?;
        let mut work = Secret(ciphertext);
        let plain_len = key
            .get()
            .open_in_place(nonce, Aad::from(&aad), &mut work.0)
            .map_err(|_| VaultLockError::InvalidCredentials)?
            .len();
        drop(key);
        if plain_len != DEK_TRANSFER_DEK_BYTES {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        work.0.truncate(DEK_TRANSFER_DEK_BYTES);
        let mut raw_dek = [0u8; DEK_TRANSFER_DEK_BYTES];
        raw_dek.copy_from_slice(&work.0);
        drop(work);
        let dek = VaultDek::from_raw_32(raw_dek);
        if dek_key_generation_id(&dek) != env.key_generation_id {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        Ok(dek)
    }
}

#[cfg(not(windows))]
mod crypto_impl {
    use super::*;

    pub(super) fn seal_sync_envelope_inner(
        _dek: &VaultDek,
        _account_id: &str,
        _object_id: &str,
        _version: u64,
        _snapshot: &VaultSyncSnapshot,
    ) -> Result<VaultSyncEnvelope, VaultLockError> {
        Err(VaultLockError::CryptoFailure)
    }

    pub(super) fn open_sync_envelope_inner(
        _dek: &VaultDek,
        _expected_account_id: &str,
        _expected_object_id: &str,
        _min_version: u64,
        _env: &VaultSyncEnvelope,
    ) -> Result<VaultSyncSnapshot, VaultLockError> {
        Err(VaultLockError::CryptoFailure)
    }

    pub(super) fn seal_workspace_sync_envelope_inner(
        _dek: &VaultDek,
        _account_id: &str,
        _object_id: &str,
        _version: u64,
        _file: &crate::workspace_sessions::WorkspaceSessionsFile,
        _extension_origin: &str,
    ) -> Result<VaultSyncEnvelope, VaultLockError> {
        Err(VaultLockError::CryptoFailure)
    }

    pub(super) fn open_workspace_sync_envelope_inner(
        _dek: &VaultDek,
        _expected_account_id: &str,
        _expected_object_id: &str,
        _min_version: u64,
        _env: &VaultSyncEnvelope,
        _extension_origin: &str,
    ) -> Result<crate::workspace_sessions::WorkspaceSessionsFile, VaultLockError> {
        Err(VaultLockError::CryptoFailure)
    }

    pub(super) fn seal_dek_transfer_inner(
        _dek: &VaultDek,
        _transfer_passphrase: &Secret,
        _now_unix: u64,
    ) -> Result<(DekTransferEnvelope, String), VaultLockError> {
        Err(VaultLockError::CryptoFailure)
    }

    pub(super) fn open_dek_transfer_inner(
        _env: &DekTransferEnvelope,
        _transfer_passphrase: &Secret,
        _expected_sas: &str,
        _now_unix: u64,
    ) -> Result<VaultDek, VaultLockError> {
        Err(VaultLockError::CryptoFailure)
    }
}

fn estimate_envelope_bytes(env: &VaultSyncEnvelope) -> usize {
    env.magic_b64.len()
        .saturating_add(env.account_id.len())
        .saturating_add(env.object_id.len())
        .saturating_add(env.salt_b64.len())
        .saturating_add(env.nonce_b64.len())
        .saturating_add(env.ciphertext_b64.len())
        .saturating_add(160)
}

pub fn seal_sync_envelope(
    dek: &VaultDek,
    account_id: &str,
    object_id: &str,
    version: u64,
    snapshot: &VaultSyncSnapshot,
) -> Result<VaultSyncEnvelope, VaultLockError> {
    crypto_impl::seal_sync_envelope_inner(dek, account_id, object_id, version, snapshot)
}

pub fn open_sync_envelope(
    dek: &VaultDek,
    expected_account_id: &str,
    expected_object_id: &str,
    min_version: u64,
    env: &VaultSyncEnvelope,
) -> Result<VaultSyncSnapshot, VaultLockError> {
    crypto_impl::open_sync_envelope_inner(
        dek,
        expected_account_id,
        expected_object_id,
        min_version,
        env,
    )
}

pub fn seal_dek_transfer(
    dek: &VaultDek,
    transfer_passphrase: &Secret,
    now_unix: u64,
) -> Result<(DekTransferEnvelope, String), VaultLockError> {
    crypto_impl::seal_dek_transfer_inner(dek, transfer_passphrase, now_unix)
}

pub fn open_dek_transfer(
    env: &DekTransferEnvelope,
    transfer_passphrase: &Secret,
    expected_sas: &str,
    now_unix: u64,
) -> Result<VaultDek, VaultLockError> {
    crypto_impl::open_dek_transfer_inner(env, transfer_passphrase, expected_sas, now_unix)
}

pub fn seal_workspace_sync_envelope(
    dek: &VaultDek,
    account_id: &str,
    object_id: &str,
    version: u64,
    file: &crate::workspace_sessions::WorkspaceSessionsFile,
    extension_origin: &str,
) -> Result<VaultSyncEnvelope, VaultLockError> {
    crypto_impl::seal_workspace_sync_envelope_inner(
        dek,
        account_id,
        object_id,
        version,
        file,
        extension_origin,
    )
}

pub fn open_workspace_sync_envelope(
    dek: &VaultDek,
    expected_account_id: &str,
    expected_object_id: &str,
    min_version: u64,
    env: &VaultSyncEnvelope,
    extension_origin: &str,
) -> Result<crate::workspace_sessions::WorkspaceSessionsFile, VaultLockError> {
    crypto_impl::open_workspace_sync_envelope_inner(
        dek,
        expected_account_id,
        expected_object_id,
        min_version,
        env,
        extension_origin,
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceMergeReport {
    pub merged: crate::workspace_sessions::WorkspaceSessionsFile,
    pub added: usize,
    pub updated: usize,
}

/// Deterministic LWW merge of workspace sessions by `session.id` (newest `updated_at_unix` wins,
/// capped at `MAX_WORKSPACE_SESSIONS`).
pub fn merge_workspace_sessions(
    local: &crate::workspace_sessions::WorkspaceSessionsFile,
    remote: &crate::workspace_sessions::WorkspaceSessionsFile,
) -> WorkspaceMergeReport {
    use crate::workspace_sessions::{WorkspaceSession, WorkspaceSessionsFile, MAX_WORKSPACE_SESSIONS, WORKSPACE_SESSION_VERSION};

    let mut by_id: BTreeMap<String, WorkspaceSession> = BTreeMap::new();
    for s in &local.sessions {
        by_id.insert(s.id.clone(), s.clone());
    }
    let mut added = 0usize;
    let mut updated = 0usize;
    for r in &remote.sessions {
        match by_id.get(&r.id) {
            Some(existing) => {
                if r.updated_at_unix > existing.updated_at_unix {
                    by_id.insert(r.id.clone(), r.clone());
                    updated += 1;
                }
            }
            None => {
                by_id.insert(r.id.clone(), r.clone());
                added += 1;
            }
        }
    }
    let mut list: Vec<WorkspaceSession> = by_id.into_values().collect();
    list.sort_by(|a, b| b.updated_at_unix.cmp(&a.updated_at_unix).then_with(|| a.id.cmp(&b.id)));
    list.truncate(MAX_WORKSPACE_SESSIONS);
    WorkspaceMergeReport {
        merged: WorkspaceSessionsFile {
            version: WORKSPACE_SESSION_VERSION,
            sessions: list,
        },
        added,
        updated,
    }
}

fn sync_versions_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join(super::super::DATA_DIR_NAME)
}

fn sync_versions_path(profile_dir: &Path) -> PathBuf {
    sync_versions_dir(profile_dir).join(SYNC_VERSIONS_FILE)
}

fn sync_version_key(account_id: &str, object_id: &str) -> Result<String, String> {
    let _ = validate_sync_id(account_id).map_err(|_| "올바른 account_id 형식이 아닙니다.".to_owned())?;
    let _ = validate_sync_id(object_id).map_err(|_| "올바른 object_id 형식이 아닙니다.".to_owned())?;
    Ok(format!("{account_id}/{object_id}"))
}

fn load_sync_versions_store(profile_dir: &Path) -> Result<SyncVersionsStore, String> {
    let dir = sync_versions_dir(profile_dir);
    let path = sync_versions_path(profile_dir);
    if !dir.exists() {
        return Ok(SyncVersionsStore::default());
    }
    #[cfg(windows)]
    super::passkey::verify_no_reparse_dir(&dir)?;

    let Some(file) = open_regular_file_checked(&path)? else {
        return Ok(SyncVersionsStore::default());
    };
    let mut data = Vec::new();
    file.take((MAX_SYNC_VERSIONS_FILE_BYTES + 1) as u64)
        .read_to_end(&mut data)
        .map_err(|_| "동기화 버전 파일을 읽지 못했습니다.".to_owned())?;
    if data.len() > MAX_SYNC_VERSIONS_FILE_BYTES {
        return Err("동기화 버전 파일 크기가 허용 한도를 넘었습니다.".into());
    }
    let store: SyncVersionsStore = serde_json::from_slice(&data)
        .map_err(|_| "동기화 버전 파일 형식이 손상되었습니다.".to_owned())?;
    if store.version != SYNC_VERSIONS_SCHEMA_VERSION
        || store.versions.len() > MAX_SYNC_VERSION_RECORDS
    {
        return Err("동기화 버전 파일 형식이 올바르지 않습니다.".into());
    }
    Ok(store)
}

/// Reads the host-persisted monotonic `last_sync_version` for `(account_id, object_id)` (`0` if unseen).
pub fn get_last_sync_version(
    profile_dir: &Path,
    account_id: &str,
    object_id: &str,
) -> Result<u64, String> {
    let key = sync_version_key(account_id, object_id)?;
    let store = load_sync_versions_store(profile_dir)?;
    Ok(store.versions.get(&key).copied().unwrap_or(0))
}

/// Atomically persists the updated monotonic `last_sync_version` for `(account_id, object_id)`.
pub fn set_last_sync_version(
    profile_dir: &Path,
    account_id: &str,
    object_id: &str,
    version: u64,
) -> Result<(), String> {
    if version < 1 {
        return Err("동기화 버전은 1 이상이어야 합니다.".into());
    }
    let key = sync_version_key(account_id, object_id)?;
    let mut store = load_sync_versions_store(profile_dir)?;
    if let Some(&prev) = store.versions.get(&key) {
        if version < prev {
            return Err("이전 동기화 버전으로 롤백할 수 없습니다.".into());
        }
    } else if store.versions.len() >= MAX_SYNC_VERSION_RECORDS {
        return Err("저장 가능한 동기화 버전 항목 수를 초과했습니다.".into());
    }
    store.versions.insert(key, version);
    let bytes = serde_json::to_vec_pretty(&store)
        .map_err(|_| "동기화 버전 저장소를 직렬화하지 못했습니다.".to_owned())?;
    if bytes.len() > MAX_SYNC_VERSIONS_FILE_BYTES {
        return Err("동기화 버전 파일 크기가 허용 한도를 넘었습니다.".into());
    }
    save_private_json_atomic(profile_dir, SYNC_VERSIONS_FILE, "vault_sync_versions", &bytes)
}

fn entry_content_equal(a: &SyncEntryRecord, b: &SyncEntryRecord) -> bool {
    a.kind == b.kind
        && a.origin == b.origin
        && a.username_label == b.username_label
        && a.value_b64 == b.value_b64
        && a.deleted == b.deleted
}

fn build_conflict_copy_name(base_name: &str, record: &SyncEntryRecord) -> String {
    let mut hasher = Sha256::new();
    hasher.update(record.kind.as_bytes());
    hasher.update(b"\x00");
    if let Some(origin) = record.origin.as_deref() {
        hasher.update(origin.as_bytes());
    }
    hasher.update(b"\x00");
    if let Some(label) = record.username_label.as_deref() {
        hasher.update(label.as_bytes());
    }
    hasher.update(b"\x00");
    hasher.update(record.value_b64.as_bytes());
    let digest = hasher.finalize();
    let hash8 = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    let suffix = format!(" (conflict-{hash8})");
    let max_prefix_chars = MAX_NAME_CHARS.saturating_sub(suffix.chars().count());
    let prefix: String = base_name.trim().chars().take(max_prefix_chars).collect();
    let prefix_trimmed = prefix.trim_end();
    if prefix_trimmed.is_empty() {
        format!("item{suffix}")
    } else {
        format!("{prefix_trimmed}{suffix}")
    }
}

/// Deterministically merges `local` and `remote` Vault sync snapshots without silent data loss:
/// - Matching content keeps the newer timestamp.
/// - Divergent live entries keep the strictly newer entry as primary (equal timestamps keep local
///   primary) and emit a bounded deterministic conflict copy `<name> (conflict-<8hex>)`,
///   deduplicating if an identical conflict copy already exists.
/// - Tombstones (`deleted: true`) win only when their `updated_at_unix` is strictly newer than a
///   live edit.
/// - Passkeys are merged by `credential_id_b64url` union.
pub fn merge_vault_snapshots(
    local: &VaultSyncSnapshot,
    remote: &VaultSyncSnapshot,
) -> MergeReport {
    let mut merged_entries: BTreeMap<String, SyncEntryRecord> = BTreeMap::new();
    for entry in &local.entries {
        merged_entries.insert(entry.name.clone(), entry.clone());
    }

    let mut added = 0usize;
    let mut updated = 0usize;
    let mut conflicts_preserved = 0usize;
    let mut tombstones_applied = 0usize;
    let mut pending_conflicts: Vec<SyncEntryRecord> = Vec::new();

    for remote_entry in &remote.entries {
        match merged_entries.get(&remote_entry.name).cloned() {
            None => {
                merged_entries.insert(remote_entry.name.clone(), remote_entry.clone());
                if remote_entry.deleted {
                    tombstones_applied += 1;
                } else {
                    added += 1;
                }
            }
            Some(local_entry) => {
                match (local_entry.deleted, remote_entry.deleted) {
                    (true, true) => {
                        if remote_entry.updated_at_unix > local_entry.updated_at_unix {
                            merged_entries.insert(remote_entry.name.clone(), remote_entry.clone());
                        }
                    }
                    (false, true) => {
                        // Tombstone applies ONLY if strictly newer than local live edit.
                        if remote_entry.updated_at_unix > local_entry.updated_at_unix {
                            merged_entries.insert(remote_entry.name.clone(), remote_entry.clone());
                            tombstones_applied += 1;
                        }
                    }
                    (true, false) => {
                        // Live remote edit wins if >= local tombstone timestamp.
                        if remote_entry.updated_at_unix >= local_entry.updated_at_unix {
                            merged_entries.insert(remote_entry.name.clone(), remote_entry.clone());
                            updated += 1;
                        }
                    }
                    (false, false) => {
                        if entry_content_equal(&local_entry, remote_entry) {
                            if remote_entry.updated_at_unix > local_entry.updated_at_unix {
                                merged_entries
                                    .insert(remote_entry.name.clone(), remote_entry.clone());
                            }
                        } else if remote_entry.updated_at_unix > local_entry.updated_at_unix {
                            // Remote strictly newer -> remote is primary, local preserved as conflict copy.
                            merged_entries.insert(remote_entry.name.clone(), remote_entry.clone());
                            updated += 1;
                            let mut conflict_copy = local_entry;
                            conflict_copy.name =
                                build_conflict_copy_name(&conflict_copy.name, &conflict_copy);
                            pending_conflicts.push(conflict_copy);
                        } else {
                            // Local newer OR equal-timestamp tie-breaker -> keep local primary,
                            // preserve remote as conflict copy.
                            let mut conflict_copy = remote_entry.clone();
                            conflict_copy.name =
                                build_conflict_copy_name(&conflict_copy.name, &conflict_copy);
                            pending_conflicts.push(conflict_copy);
                        }
                    }
                }
            }
        }
    }

    for conflict_copy in pending_conflicts {
        if let Some(existing) = merged_entries.get(&conflict_copy.name) {
            if entry_content_equal(existing, &conflict_copy) {
                continue;
            }
        }
        if merged_entries.len() < MAX_SYNC_ENTRIES {
            merged_entries.insert(conflict_copy.name.clone(), conflict_copy);
            conflicts_preserved += 1;
        }
    }

    let mut passkey_map: BTreeMap<String, PasskeyMetadata> = BTreeMap::new();
    for pk in &local.passkeys {
        passkey_map.insert(pk.credential_id_b64url.clone(), pk.clone());
    }
    for pk in &remote.passkeys {
        match passkey_map.get(&pk.credential_id_b64url) {
            Some(existing) => {
                let remote_newer = pk.last_used_at_unix > existing.last_used_at_unix
                    || (pk.last_used_at_unix == existing.last_used_at_unix
                        && pk.created_at_unix > existing.created_at_unix);
                if remote_newer {
                    passkey_map.insert(pk.credential_id_b64url.clone(), pk.clone());
                }
            }
            None => {
                if passkey_map.len() < MAX_SYNC_PASSKEYS {
                    passkey_map.insert(pk.credential_id_b64url.clone(), pk.clone());
                }
            }
        }
    }

    let merged = VaultSyncSnapshot {
        schema_version: SYNC_FORMAT_VERSION,
        exported_at_unix: local.exported_at_unix.max(remote.exported_at_unix),
        entries: merged_entries.into_values().collect(),
        passkeys: passkey_map.into_values().collect(),
    };

    MergeReport {
        merged,
        added,
        updated,
        conflicts_preserved,
        tombstones_applied,
    }
}

/// Resolves the authoritative `updated_at_unix` timestamp for `entry_name`, preferring
/// `VaultOriginsStore.entry_timestamps` (covering unbound items), falling back to
/// `OriginBinding.updated_at_unix`, and finally `0`.
pub fn resolve_entry_timestamp(origins: &VaultOriginsStore, entry_name: &str) -> u64 {
    origins
        .entry_timestamps
        .get(entry_name)
        .copied()
        .or_else(|| origins.bindings.get(entry_name).map(|b| b.updated_at_unix))
        .unwrap_or(0)
}

/// Exports the local encrypted Vault entries, bound + unbound `updated_at_unix` timestamps,
/// deletion tombstones, and passkeys into a `VaultSyncSnapshot`.
pub fn export_sync_snapshot(
    entries: &BTreeMap<String, String>,
    origins: &VaultOriginsStore,
    passkeys: &[PasskeyMetadata],
    dek: Option<&VaultDek>,
    now_unix: u64,
) -> Result<VaultSyncSnapshot, String> {
    let mut records = Vec::with_capacity(entries.len().saturating_add(origins.tombstones.len()));
    for (entry_name, stored) in entries {
        let is_totp = stored.starts_with(TOTP_PREFIX);
        let raw_encoded = protected_value(entries, entry_name, is_totp)?;
        let secret = unlock_with_dek(entry_name, raw_encoded, dek)?;
        let value_b64 = STANDARD.encode(secret.as_bytes());
        drop(secret);
        let binding = origins.bindings.get(entry_name);
        let updated_at_unix = resolve_entry_timestamp(origins, entry_name);
        records.push(SyncEntryRecord {
            name: entry_name.clone(),
            kind: if is_totp {
                "totp".to_owned()
            } else {
                "password".to_owned()
            },
            origin: binding.map(|b| b.origin.clone()),
            username_label: binding.and_then(|b| b.username_label.clone()),
            value_b64,
            updated_at_unix,
            deleted: false,
        });
    }
    for (tomb_name, &tomb_ts) in &origins.tombstones {
        if entries.contains_key(tomb_name) {
            continue;
        }
        records.push(SyncEntryRecord {
            name: tomb_name.clone(),
            kind: "password".to_owned(),
            origin: None,
            username_label: None,
            value_b64: String::new(),
            updated_at_unix: tomb_ts,
            deleted: true,
        });
    }
    Ok(VaultSyncSnapshot {
        schema_version: SYNC_FORMAT_VERSION,
        exported_at_unix: now_unix,
        entries: records,
        passkeys: passkeys.to_vec(),
    })
}

/// Materializes a merged `VaultSyncSnapshot` into sealed `entries`, a `VaultOriginsStore`
/// preserving both bound/unbound `entry_timestamps` and pruned `tombstones`, and `passkeys`.
pub type MergedVaultState = (BTreeMap<String, String>, VaultOriginsStore, Vec<PasskeyMetadata>);

pub fn apply_merged_snapshot(
    merged: &VaultSyncSnapshot,
    dek: Option<&VaultDek>,
) -> Result<MergedVaultState, String> {
    let live_count = merged.entries.iter().filter(|e| !e.deleted).count();
    if live_count > MAX_NAMES {
        return Err(format!(
            "병합된 Vault 항목 수({live_count})가 최대 저장 한도({MAX_NAMES}개)를 초과합니다."
        ));
    }
    let mut new_entries = BTreeMap::new();
    let mut new_origins = VaultOriginsStore::default();
    for rec in &merged.entries {
        if rec.deleted {
            record_entry_tombstone(&mut new_origins, &rec.name, rec.updated_at_unix)?;
            continue;
        }
        let is_totp = rec.kind == "totp";
        let plain = Secret(
            STANDARD
                .decode(&rec.value_b64)
                .map_err(|_| "동기화 항목 비밀값을 해석하지 못했습니다.".to_owned())?,
        );
        let sealed = seal_with_dek(&rec.name, plain.as_bytes(), is_totp, dek)?;
        drop(plain);
        new_entries.insert(rec.name.clone(), sealed);
        touch_entry_timestamp(&mut new_origins, &rec.name, rec.updated_at_unix)?;
        if let Some(origin) = &rec.origin {
            if new_origins.bindings.len() < MAX_NAMES {
                new_origins.bindings.insert(
                    rec.name.clone(),
                    OriginBinding {
                        origin: origin.clone(),
                        username_label: rec.username_label.clone(),
                        updated_at_unix: rec.updated_at_unix,
                    },
                );
            }
        }
    }
    prune_tombstones(&mut new_origins);
    Ok((new_entries, new_origins, merged.passkeys.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn utf16le_b64(text: &str) -> String {
        let raw: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        STANDARD.encode(raw)
    }

    fn sample_entry(name: &str, value: &str, updated: u64, deleted: bool) -> SyncEntryRecord {
        SyncEntryRecord {
            name: name.to_owned(),
            kind: "password".to_owned(),
            origin: Some("https://example.com".to_owned()),
            username_label: Some("alice@example.com".to_owned()),
            value_b64: if deleted {
                String::new()
            } else {
                utf16le_b64(value)
            },
            updated_at_unix: updated,
            deleted,
        }
    }

    #[cfg(windows)]
    #[test]
    fn sync_crypto_roundtrip_aad_tamper_rollback_and_conflict_merge() {
        let dek = VaultDek::from_secret(Secret(vec![0x7Cu8; 32])).unwrap();
        let snap = VaultSyncSnapshot {
            schema_version: SYNC_FORMAT_VERSION,
            exported_at_unix: 1_795_500_000,
            entries: vec![sample_entry("GitHub", "SecretPass!1234", 100, false)],
            passkeys: vec![PasskeyMetadata {
                id: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
                rp_id: "github.com".to_owned(),
                origin: "https://github.com".to_owned(),
                credential_id_b64url: "cred_github_0123456789".to_owned(),
                user_display_name: "Alice".to_owned(),
                created_at_unix: 100,
                last_used_at_unix: None,
            }],
        };

        let env = seal_sync_envelope(&dek, "acct-1", "vault-primary", 3, &snap).unwrap();
        assert_eq!(STANDARD.decode(&env.magic_b64).unwrap(), SYNC_MAGIC);

        let opened = open_sync_envelope(&dek, "acct-1", "vault-primary", 3, &env).unwrap();
        assert_eq!(opened, snap);

        // Wrong account_id / object_id / rollback version fails closed
        assert!(open_sync_envelope(&dek, "acct-2", "vault-primary", 1, &env).is_err());
        assert!(open_sync_envelope(&dek, "acct-1", "vault-other", 1, &env).is_err());
        assert!(open_sync_envelope(&dek, "acct-1", "vault-primary", 4, &env).is_err());

        // AAD tamper (mutating version inside envelope without re-sealing) fails AEAD tag
        let mut tampered_ver = env.clone();
        tampered_ver.version = 4;
        assert_eq!(
            open_sync_envelope(&dek, "acct-1", "vault-primary", 4, &tampered_ver).unwrap_err(),
            VaultLockError::InvalidCredentials
        );

        // Wrong DEK fails AEAD tag
        let wrong_dek = VaultDek::from_secret(Secret(vec![0x33u8; 32])).unwrap();
        assert_eq!(
            open_sync_envelope(&wrong_dek, "acct-1", "vault-primary", 1, &env).unwrap_err(),
            VaultLockError::InvalidCredentials
        );

        // Oversized envelope rejected pre-decode
        let mut oversized = env.clone();
        oversized.ciphertext_b64 = "A".repeat(MAX_SYNC_ENVELOPE_BYTES + 10);
        assert_eq!(
            open_sync_envelope(&dek, "acct-1", "vault-primary", 1, &oversized).unwrap_err(),
            VaultLockError::CorruptedEnvelope
        );

        // Merge: equal timestamps keep local primary & emit bounded conflict copy, dedup on re-import
        let long_name = "L".repeat(MAX_NAME_CHARS);
        let local = VaultSyncSnapshot {
            schema_version: SYNC_FORMAT_VERSION,
            exported_at_unix: 200,
            entries: vec![
                sample_entry(&long_name, "LocalPass!1111", 200, false),
                sample_entry("DeletedByRemote", "OldPass!1111", 100, false),
            ],
            passkeys: vec![],
        };
        let remote = VaultSyncSnapshot {
            schema_version: SYNC_FORMAT_VERSION,
            exported_at_unix: 210,
            entries: vec![
                sample_entry(&long_name, "RemotePass!2222", 200, false),
                sample_entry("DeletedByRemote", "", 210, true),
                sample_entry("BrandNew", "NewPass!3333", 210, false),
            ],
            passkeys: snap.passkeys.clone(),
        };

        let report1 = merge_vault_snapshots(&local, &remote);
        assert_eq!(report1.added, 1);
        assert_eq!(report1.conflicts_preserved, 1);
        assert_eq!(report1.tombstones_applied, 1);
        let primary = report1
            .merged
            .entries
            .iter()
            .find(|e| e.name == long_name)
            .unwrap();
        assert_eq!(primary.value_b64, utf16le_b64("LocalPass!1111"));
        let conflict = report1
            .merged
            .entries
            .iter()
            .find(|e| e.name.contains("(conflict-"))
            .unwrap();
        assert!(conflict.name.chars().count() <= MAX_NAME_CHARS);
        assert_eq!(conflict.value_b64, utf16le_b64("RemotePass!2222"));

        // Re-importing the exact same remote snapshot deduplicates the conflict copy!
        let report2 = merge_vault_snapshots(&report1.merged, &remote);
        assert_eq!(report2.conflicts_preserved, 0);
        assert_eq!(report2.merged.entries.len(), report1.merged.entries.len());

        // Host version store persistence + rollback rejection
        let tmp = std::env::temp_dir().join(format!("naru-sync-ver-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();
        assert_eq!(get_last_sync_version(&tmp, "acct-1", "vault-primary").unwrap(), 0);
        set_last_sync_version(&tmp, "acct-1", "vault-primary", 5).unwrap();
        assert_eq!(get_last_sync_version(&tmp, "acct-1", "vault-primary").unwrap(), 5);
        assert!(set_last_sync_version(&tmp, "acct-1", "vault-primary", 4).is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[cfg(windows)]
    #[test]
    fn unbound_entry_lww_protects_newer_local_and_newer_remote_edits() {
        let dek = VaultDek::from_secret(Secret(vec![0x5Au8; 32])).unwrap();

        // Case 1: Local unbound edit at t2=200 > Remote unbound edit at t1=100 -> local MUST stay primary!
        let mut local_entries = BTreeMap::new();
        let local_secret = Secret::from_utf16le_str("LocalNewerPass!200");
        local_entries.insert(
            "UnboundItem".to_owned(),
            seal_with_dek("UnboundItem", local_secret.as_bytes(), false, Some(&dek)).unwrap(),
        );
        let mut local_origins = VaultOriginsStore::default();
        touch_entry_timestamp(&mut local_origins, "UnboundItem", 200).unwrap();

        let local_snap =
            export_sync_snapshot(&local_entries, &local_origins, &[], Some(&dek), 250).unwrap();
        let remote_older = VaultSyncSnapshot {
            schema_version: SYNC_FORMAT_VERSION,
            exported_at_unix: 100,
            entries: vec![SyncEntryRecord {
                name: "UnboundItem".to_owned(),
                kind: "password".to_owned(),
                origin: None,
                username_label: None,
                value_b64: utf16le_b64("RemoteOlderPass!100"),
                updated_at_unix: 100,
                deleted: false,
            }],
            passkeys: vec![],
        };

        let report_local_wins = merge_vault_snapshots(&local_snap, &remote_older);
        assert_eq!(report_local_wins.conflicts_preserved, 1);
        let (applied_entries, applied_origins, _) =
            apply_merged_snapshot(&report_local_wins.merged, Some(&dek)).unwrap();
        assert_eq!(applied_origins.entry_timestamps.get("UnboundItem"), Some(&200));
        let unlocked_primary =
            unlock_with_dek("UnboundItem", &applied_entries["UnboundItem"], Some(&dek)).unwrap();
        assert_eq!(unlocked_primary.as_bytes(), local_secret.as_bytes());
        assert!(applied_entries
            .keys()
            .any(|k| k.starts_with("UnboundItem (conflict-")));

        // Case 2: Local unbound edit at t1=100 < Remote unbound edit at t2=200 -> remote becomes primary,
        // local preserved as conflict copy!
        let mut local_entries2 = BTreeMap::new();
        let local_older_secret = Secret::from_utf16le_str("LocalOlderPass!100");
        local_entries2.insert(
            "UnboundItem".to_owned(),
            seal_with_dek("UnboundItem", local_older_secret.as_bytes(), false, Some(&dek))
                .unwrap(),
        );
        let mut local_origins2 = VaultOriginsStore::default();
        touch_entry_timestamp(&mut local_origins2, "UnboundItem", 100).unwrap();
        let local_snap2 =
            export_sync_snapshot(&local_entries2, &local_origins2, &[], Some(&dek), 150).unwrap();
        let remote_newer = VaultSyncSnapshot {
            schema_version: SYNC_FORMAT_VERSION,
            exported_at_unix: 200,
            entries: vec![SyncEntryRecord {
                name: "UnboundItem".to_owned(),
                kind: "password".to_owned(),
                origin: None,
                username_label: None,
                value_b64: utf16le_b64("RemoteNewerPass!200"),
                updated_at_unix: 200,
                deleted: false,
            }],
            passkeys: vec![],
        };

        let report_remote_wins = merge_vault_snapshots(&local_snap2, &remote_newer);
        assert_eq!(report_remote_wins.updated, 1);
        assert_eq!(report_remote_wins.conflicts_preserved, 1);
        let (applied_entries2, applied_origins2, _) =
            apply_merged_snapshot(&report_remote_wins.merged, Some(&dek)).unwrap();
        assert_eq!(
            applied_origins2.entry_timestamps.get("UnboundItem"),
            Some(&200)
        );
        let unlocked_remote =
            unlock_with_dek("UnboundItem", &applied_entries2["UnboundItem"], Some(&dek)).unwrap();
        assert_eq!(
            unlocked_remote.as_bytes(),
            Secret::from_utf16le_str("RemoteNewerPass!200").as_bytes()
        );
        let conflict_key = applied_entries2
            .keys()
            .find(|k| k.starts_with("UnboundItem (conflict-"))
            .unwrap()
            .clone();
        assert_eq!(applied_origins2.entry_timestamps.get(&conflict_key), Some(&100));
    }

    #[cfg(windows)]
    #[test]
    fn unbound_tombstone_propagates_and_allows_newer_remote_resurrection() {
        let dek = VaultDek::from_secret(Secret(vec![0x6Bu8; 32])).unwrap();

        // Local entry deleted at t3=300 -> tombstone persisted in VaultOriginsStore
        let local_entries = BTreeMap::new();
        let mut local_origins = VaultOriginsStore::default();
        record_entry_tombstone(&mut local_origins, "EphemeralNote", 300).unwrap();

        let local_snap =
            export_sync_snapshot(&local_entries, &local_origins, &[], Some(&dek), 300).unwrap();
        assert_eq!(local_snap.entries.len(), 1);
        assert!(local_snap.entries[0].deleted);
        assert_eq!(local_snap.entries[0].updated_at_unix, 300);

        // Remote still has older live version at t2=200 < t3=300 -> tombstone MUST win & persist
        let remote_stale_live = VaultSyncSnapshot {
            schema_version: SYNC_FORMAT_VERSION,
            exported_at_unix: 250,
            entries: vec![SyncEntryRecord {
                name: "EphemeralNote".to_owned(),
                kind: "password".to_owned(),
                origin: None,
                username_label: None,
                value_b64: utf16le_b64("StalePass!200"),
                updated_at_unix: 200,
                deleted: false,
            }],
            passkeys: vec![],
        };
        let report_deleted = merge_vault_snapshots(&local_snap, &remote_stale_live);
        let (entries_after_del, origins_after_del, _) =
            apply_merged_snapshot(&report_deleted.merged, Some(&dek)).unwrap();
        assert!(!entries_after_del.contains_key("EphemeralNote"));
        assert_eq!(origins_after_del.tombstones.get("EphemeralNote"), Some(&300));

        // Remote re-creates the entry at t4=300 (>= t3=300) -> resurrection MUST succeed and clear tombstone
        let remote_recreated = VaultSyncSnapshot {
            schema_version: SYNC_FORMAT_VERSION,
            exported_at_unix: 350,
            entries: vec![SyncEntryRecord {
                name: "EphemeralNote".to_owned(),
                kind: "password".to_owned(),
                origin: None,
                username_label: None,
                value_b64: utf16le_b64("ResurrectedPass!300"),
                updated_at_unix: 300,
                deleted: false,
            }],
            passkeys: vec![],
        };
        let local_after_del_snap =
            export_sync_snapshot(&entries_after_del, &origins_after_del, &[], Some(&dek), 320)
                .unwrap();
        let report_resurrected = merge_vault_snapshots(&local_after_del_snap, &remote_recreated);
        assert_eq!(report_resurrected.updated, 1);
        let (entries_resurrected, origins_resurrected, _) =
            apply_merged_snapshot(&report_resurrected.merged, Some(&dek)).unwrap();
        assert!(entries_resurrected.contains_key("EphemeralNote"));
        assert!(!origins_resurrected.tombstones.contains_key("EphemeralNote"));
        assert_eq!(
            origins_resurrected.entry_timestamps.get("EphemeralNote"),
            Some(&300)
        );
    }

    #[cfg(windows)]
    #[test]
    fn seal_sync_envelope_enforces_raw_ciphertext_ceiling() {
        let dek = VaultDek::from_secret(Secret(vec![0x99u8; 32])).unwrap();
        // Build a valid snapshot slightly above MAX_VAULT_ENVELOPE_RAW_CIPHERTEXT_BYTES
        let mut oversized_entries = Vec::new();
        let chunk = utf16le_b64(&"A".repeat(1_900));
        // 420 entries * ~3,900 JSON bytes > 1,500,000 bytes
        for idx in 0..420 {
            oversized_entries.push(SyncEntryRecord {
                name: format!("Item-{idx:04}"),
                kind: "password".to_owned(),
                origin: None,
                username_label: None,
                value_b64: chunk.clone(),
                updated_at_unix: 100,
                deleted: false,
            });
        }
        let oversized_snap = VaultSyncSnapshot {
            schema_version: SYNC_FORMAT_VERSION,
            exported_at_unix: 100,
            entries: oversized_entries,
            passkeys: vec![],
        };
        assert_eq!(
            seal_sync_envelope(&dek, "acct-1", "vault-primary", 1, &oversized_snap).unwrap_err(),
            VaultLockError::CorruptedEnvelope
        );
    }

    #[cfg(windows)]
    #[test]
    fn dek_transfer_roundtrip_sas_ttl_and_domain_separated_workspace_sync() {
        use crate::workspace_sessions::{
            WorkspaceSession, WorkspaceSessionsFile, WorkspaceTab, WORKSPACE_SESSION_VERSION,
        };

        let dek = VaultDek::from_secret(Secret(vec![0x42u8; 32])).unwrap();
        let gen_id = dek_key_generation_id(&dek);
        assert_eq!(gen_id.len(), 16);

        let transfer_pass = Secret::from_utf16le_str("DeviceTransferPass!987");
        let (env, sas) = seal_dek_transfer(&dek, &transfer_pass, 1_795_600_000).unwrap();
        assert_eq!(sas.len(), 6);
        assert!(sas.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(env.key_generation_id, gen_id);

        // Wrong SAS fails closed.
        let wrong_sas = if sas == "000000" { "000001" } else { "000000" };
        assert_eq!(
            open_dek_transfer(&env, &transfer_pass, wrong_sas, 1_795_600_100).unwrap_err(),
            VaultLockError::InvalidCredentials
        );
        // Expired envelope fails closed.
        assert_eq!(
            open_dek_transfer(
                &env,
                &transfer_pass,
                &sas,
                1_795_600_000 + DEK_TRANSFER_TTL_SECS + 1
            )
            .unwrap_err(),
            VaultLockError::InvalidCredentials
        );
        // Wrong passphrase fails AEAD open.
        let wrong_pass = Secret::from_utf16le_str("WrongTransferPass!111");
        assert_eq!(
            open_dek_transfer(&env, &wrong_pass, &sas, 1_795_600_100).unwrap_err(),
            VaultLockError::InvalidCredentials
        );
        // Valid open recovers exact DEK with identical key_generation_id.
        let recovered = open_dek_transfer(&env, &transfer_pass, &sas, 1_795_600_100).unwrap();
        assert_eq!(dek_key_generation_id(&recovered), gen_id);

        // Workspace sessions E2EE roundtrip + domain separation from Vault sync.
        let ext_origin = "chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok";
        let ws_file = WorkspaceSessionsFile {
            version: WORKSPACE_SESSION_VERSION,
            sessions: vec![WorkspaceSession {
                id: "ws-1".to_owned(),
                name: "리서치".to_owned(),
                created_at_unix: 100,
                updated_at_unix: 200,
                active_index: 0,
                split_index: None,
                tabs: vec![WorkspaceTab {
                    url: "https://example.org/docs".to_owned(),
                    title: "Docs".to_owned(),
                    pinned: false,
                    group_id: None,
                }],
                tab_groups: vec![],
            }],
        };
        let ws_env = seal_workspace_sync_envelope(
            &recovered,
            "acct-1",
            DEFAULT_WORKSPACE_SYNC_OBJECT_ID,
            2,
            &ws_file,
            ext_origin,
        )
        .unwrap();
        let opened_ws = open_workspace_sync_envelope(
            &dek,
            "acct-1",
            DEFAULT_WORKSPACE_SYNC_OBJECT_ID,
            2,
            &ws_env,
            ext_origin,
        )
        .unwrap();
        assert_eq!(opened_ws, ws_file);
        // Vault sync decoder must reject workspace sync magic/AAD (domain separation).
        assert!(
            open_sync_envelope(&dek, "acct-1", DEFAULT_WORKSPACE_SYNC_OBJECT_ID, 1, &ws_env)
                .is_err()
        );
    }
}
