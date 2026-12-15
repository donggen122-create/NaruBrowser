//! Profile-local names and protected values. Only the native UI handles plaintext.

pub mod autofill_guard;
mod backup;
mod backup_ui;
pub mod card_vault;
pub mod health;
pub mod identity;
pub mod importers;
pub mod lock;
pub mod passkey;
pub mod passphrase;
pub mod payment_policy;
pub mod sync_crypto;
mod sync_delegate;
mod totp;
pub mod webauthn_win;
pub mod windows_hello;

pub use backup::{inspect_backup_header, BackupHeaderInfo};
pub(crate) use sync_delegate::{
    sync_vault_now_with_transport, sync_vault_pull_with_transport,
    sync_workspace_now_with_transport, sync_workspace_pull_with_transport,
};

use crate::ai::credentials;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fmt, fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Instant,
};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

const MAX_NAMES: usize = 32;
const MAX_NAME_CHARS: usize = 80;
const MAX_VALUE_BYTES: usize = 4_096;
const MAX_SEALED_CHARS: usize = 8_192;
const MAX_REQUEST: usize = 4_096;
const MAX_SYNC_REQUEST: usize = sync_crypto::MAX_SYNC_ENVELOPE_BYTES + 4_096;
const MAX_AUTOFILL_ORIGIN_BYTES: usize = 256;
const MAX_AUTOFILL_ANCESTORS: usize = 8;
const TOTP_PREFIX: &str = "totp:";
const DEK_PREFIX: &str = "dek1:";
const VAULT_FILE: &str = "vault.dpapi";
const VAULT_LOCK_FILE: &str = "vault.lock.dpapi";
static PROFILE_BUSY: Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());
static PROFILE_ENVELOPE_LOCKS: Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> =
    Mutex::new(BTreeMap::new());
static PROFILE_LOCKS: Mutex<BTreeMap<PathBuf, lock::VaultLockManager>> =
    Mutex::new(BTreeMap::new());
static PROFILE_STAGED_IMPORTS: Mutex<BTreeMap<PathBuf, importers::StagedImportBatch>> =
    Mutex::new(BTreeMap::new());

type Entries = BTreeMap<String, String>;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    List {},
    Add { name: String },
    Generate { name: String },
    GeneratePassphrase {
        name: String,
        #[serde(default)]
        options: passphrase::PassphraseOptions,
    },
    Replace { name: String },
    Delete { name: String },
    Copy { name: String },
    AddTotp { name: String },
    ReplaceTotp { name: String },
    ShowTotp { name: String },
    CopyTotp { name: String },
    DeleteTotp { name: String },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum VaultRequest {
    Item(Request),
    Backup(BackupRequest),
    Lock(LockRequest),
    Portability(PortabilityRequest),
    Autofill(AutofillRequest),
    Passkey(PasskeyRequest),
    Sync(SyncRequest),
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum PortabilityRequest {
    AuditHealth {},
    ListOrigins {},
    BindOrigin {
        name: String,
        origin: String,
        #[serde(default)]
        username_label: Option<String>,
    },
    UnbindOrigin {
        name: String,
    },
    PreviewImport {
        format: importers::ImportFormat,
    },
    CommitImport {
        import_token: String,
    },
}

#[derive(Clone, Copy, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum BackupRequest {
    ExportBackup {},
    RestoreBackup {},
    InspectBackupHeader {},
}

#[derive(Clone, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum LockRequest {
    LockStatus {},
    EnrollLock {},
    UnlockPassword {},
    UnlockRecovery {},
    UnlockWindowsHello {},
    ConfigureWindowsHello { enabled: bool },
    ResetMasterPassword {},
    LockNow {},
    SetAutoLockTimeout { idle_secs: u64 },
    DekKeyFingerprint {},
    ExportDekTransfer {},
    ImportDekTransfer {
        envelope: sync_crypto::DekTransferEnvelope,
        expected_sas: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum PasskeyRequest {
    ListPasskeys {},
    RegisterPasskeyMeta {
        rp_id: String,
        origin: String,
        credential_id_b64url: String,
        user_display_name: String,
    },
    DeletePasskeyMeta {
        id: String,
    },
}

#[allow(clippy::enum_variant_names)]
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum SyncRequest {
    ExportSyncEnvelope {
        account_id: String,
        object_id: String,
        #[serde(default)]
        version: Option<u64>,
    },
    ImportSyncEnvelope {
        account_id: String,
        object_id: String,
        #[serde(default)]
        min_version: Option<u64>,
        envelope: sync_crypto::VaultSyncEnvelope,
    },
    ExportWorkspaceSyncEnvelope {
        account_id: String,
        #[serde(default)]
        object_id: Option<String>,
        #[serde(default)]
        version: Option<u64>,
        #[serde(default)]
        extension_origin: Option<String>,
    },
    ImportWorkspaceSyncEnvelope {
        account_id: String,
        #[serde(default)]
        object_id: Option<String>,
        #[serde(default)]
        min_version: Option<u64>,
        #[serde(default)]
        extension_origin: Option<String>,
        envelope: sync_crypto::VaultSyncEnvelope,
    },
}

/// Diagnostic/verification bridge for the Vault UI to evaluate a candidate frame origin chain
/// against [`autofill_guard::verify_autofill_target`]. Actual page credential autofill injection
/// MUST build [`autofill_guard::FrameOriginChain`] natively from CEF's `CefFrame` ancestor tree
/// inside the host process rather than trusting renderer-supplied origin strings.
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum AutofillRequest {
    VerifyAutofillTarget {
        saved_origin: String,
        ancestors_top_to_target: Vec<String>,
        target_is_main: bool,
        target_sandboxed_opaque: bool,
        field_type: autofill_guard::AutofillFieldKind,
    },
    SuggestLoginSave {
        origin: String,
        #[serde(default)]
        username_label: Option<String>,
    },
}

pub struct Secret(pub(crate) Vec<u8>);

impl Secret {
    pub fn from_utf16le_str(text: &str) -> Self {
        Self(text.encode_utf16().flat_map(u16::to_le_bytes).collect())
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([REDACTED])")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        wipe(&mut self.0);
        for uninit in self.0.spare_capacity_mut() {
            unsafe { std::ptr::write_volatile(uninit.as_mut_ptr(), 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

pub(crate) fn profile_lock_key(profile_dir: &Path) -> PathBuf {
    let abs = fs::canonicalize(profile_dir)
        .or_else(|_| std::path::absolute(profile_dir))
        .unwrap_or_else(|_| profile_dir.to_path_buf());
    #[cfg(windows)]
    {
        let mut raw = abs.to_string_lossy().replace('/', "\\");
        if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
            raw = format!(r"\\{stripped}");
        } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            raw = stripped.to_owned();
        }
        while raw.len() > 3 && raw.ends_with('\\') {
            raw.pop();
        }
        PathBuf::from(raw.to_lowercase())
    }
    #[cfg(not(windows))]
    {
        abs
    }
}

fn profile_busy_mutex(key: &Path) -> Arc<Mutex<()>> {
    let mut map = PROFILE_BUSY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(map.entry(key.to_path_buf()).or_insert_with(|| Arc::new(Mutex::new(()))))
}

fn profile_envelope_mutex(key: &Path) -> Arc<Mutex<()>> {
    let mut map = PROFILE_ENVELOPE_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(map.entry(key.to_path_buf()).or_insert_with(|| Arc::new(Mutex::new(()))))
}

fn lock_envelope_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join(super::DATA_DIR_NAME).join(VAULT_LOCK_FILE)
}

fn load_lock_envelope(profile_dir: &Path) -> Result<Option<lock::VaultKeyEnvelope>, String> {
    let path = lock_envelope_path(profile_dir);
    credentials::load(&path).map_err(|_| "Vault 잠금 설정을 읽지 못했습니다.".to_owned())
}

fn save_lock_envelope(profile_dir: &Path, envelope: &lock::VaultKeyEnvelope) -> Result<(), String> {
    let path = lock_envelope_path(profile_dir);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|_| "Vault 폴더를 만들지 못했습니다.".to_owned())?;
    }
    credentials::save(&path, envelope).map_err(|_| "Vault 잠금 설정을 저장하지 못했습니다.".to_owned())
}

/// Acquires a short-lived zeroizing copy of the profile's unlocked `VaultDek`
/// and immediately drops `PROFILE_LOCKS` so `lock_now()` (`WTS_SESSION_LOCK`)
/// and sibling profiles are never blocked by modal UI or disk I/O.
fn checkout_profile_dek(
    profile_dir: &Path,
    envelope: &lock::VaultKeyEnvelope,
    now: Instant,
) -> Result<lock::VaultDek, String> {
    let key = profile_lock_key(profile_dir);
    let mut locks = PROFILE_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mgr = locks.entry(key).or_default();
    mgr.restore_backoff_from_envelope(envelope, now);
    let dek = mgr.ensure_unlocked(now).map_err(|err| err.to_string())?;
    Ok(dek.clone_zeroizing())
}

fn persist_enrollment_files<SaveVault>(
    profile_dir: &Path,
    envelope: &lock::VaultKeyEnvelope,
    vault_path: &Path,
    migrated: &Entries,
    save_vault: SaveVault,
) -> Result<(), String>
where
    SaveVault: FnOnce(&Path, &Entries) -> Result<(), String>,
{
    // Persist `vault.lock.dpapi` BEFORE overwriting `vault.dpapi` so a crash or
    // disk-full error between the two saves can never orphan `dek1:` entries;
    // roll back `vault.lock.dpapi` if migrating `vault.dpapi` fails immediately.
    save_lock_envelope(profile_dir, envelope)?;
    if !migrated.is_empty() {
        if let Err(err) = save_vault(vault_path, migrated) {
            let _ = fs::remove_file(lock_envelope_path(profile_dir));
            return Err(err);
        }
    }
    Ok(())
}

fn capture_lock_epoch(key: &Path) -> u64 {
    let mut locks = PROFILE_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.entry(key.to_path_buf()).or_default().lock_epoch()
}

fn capture_backoff_and_epoch(key: &Path) -> (lock::VaultLockManager, u64) {
    let mut locks = PROFILE_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let existing = locks.entry(key.to_path_buf()).or_default();
    let mut work_mgr = lock::VaultLockManager::new();
    work_mgr.copy_backoff_from(existing);
    (work_mgr, existing.lock_epoch())
}

fn secrets_equal(a: &Secret, b: &Secret) -> bool {
    if a.0.len() != b.0.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.0.iter().zip(b.0.iter()) {
        diff |= x ^ y;
    }
    // Prevent compiler short-circuiting on constant-time difference accumulator.
    unsafe { std::ptr::read_volatile(&diff) == 0 }
}

/// Builds a read-only lock status snapshot for `profile_dir` at `now` without holding
/// `PROFILE_LOCKS` across disk I/O or ever nesting `PROFILE_ENVELOPE_LOCKS` and `PROFILE_LOCKS`.
fn lock_status_snapshot(profile_dir: &Path, now: Instant) -> Result<Value, String> {
    let envelope = load_lock_envelope(profile_dir)?;
    lock_status_snapshot_for_envelope(profile_dir, envelope, now)
}

#[cfg(windows)]
/// Computes a read-only lock status snapshot directly from an already-opened,
/// caller-verified `vault.lock.dpapi` handle without re-opening the path.
pub fn lock_status_from_envelope_file(
    profile_dir: &Path,
    lock_file: &fs::File,
) -> Result<Value, String> {
    let envelope: lock::VaultKeyEnvelope = credentials::load_from_file(lock_file)?;
    lock_status_snapshot_for_envelope(profile_dir, Some(envelope), Instant::now())
}

fn lock_status_snapshot_for_envelope(
    profile_dir: &Path,
    envelope: Option<lock::VaultKeyEnvelope>,
    now: Instant,
) -> Result<Value, String> {
    let key = profile_lock_key(profile_dir);
    let mut locks = PROFILE_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mgr = locks.entry(key).or_default();
    if let Some(env) = &envelope {
        mgr.restore_backoff_from_envelope(env, now);
    }
    let status = mgr.status(envelope.as_ref(), now);
    let remaining_idle_secs = mgr.remaining_idle(now).map(|d| d.as_secs());
    let idle_timeout_secs = mgr.idle_timeout_secs();
    let backoff_remaining_secs = mgr
        .backoff_remaining(now)
        .map_or(0, |d| d.as_secs().max(1));
    let failed_attempts = mgr.failed_attempts();
    drop(locks);

    let (state, has_master_password, has_windows_hello, has_recovery_key, idle_field, backoff_field) =
        match (envelope.as_ref(), status) {
            (None, _) | (_, lock::VaultLockStatus::Uninitialized) => {
                ("uninitialized", false, false, false, Value::Null, 0u64)
            }
            (
                Some(env),
                lock::VaultLockStatus::Unlocked { .. },
            ) => (
                "unlocked",
                !env.master_slot.ciphertext_b64.is_empty(),
                env.has_windows_hello_slot(),
                !env.recovery_slot.ciphertext_b64.is_empty(),
                remaining_idle_secs.map_or(Value::Null, |secs| json!(secs)),
                0u64,
            ),
            (
                Some(_),
                lock::VaultLockStatus::Locked {
                    has_master_password,
                    has_windows_hello,
                    has_recovery_key,
                },
            ) => (
                "locked",
                has_master_password,
                has_windows_hello,
                has_recovery_key,
                Value::Null,
                backoff_remaining_secs,
            ),
        };

    let windows_hello_available =
        windows_hello::HelloAuthenticator::is_available(&windows_hello::WindowsHelloAuthenticator);

    Ok(json!({
        "state": state,
        "hasMasterPassword": has_master_password,
        "hasWindowsHello": has_windows_hello,
        "windowsHelloAvailable": windows_hello_available,
        "hasRecoveryKey": has_recovery_key,
        "remainingIdleSecs": idle_field,
        "idleTimeoutSecs": idle_timeout_secs,
        "backoffRemainingSecs": backoff_field,
        "failedAttempts": if state == "uninitialized" { 0 } else { failed_attempts },
    }))
}

/// Checks envelope presence and persisted/in-memory backoff BEFORE opening any native prompt
/// modal, capturing `lock_epoch` and releasing `PROFILE_LOCKS` immediately.
fn preflight_unlock_or_reset(
    profile_dir: &Path,
    key: &Path,
    now: Instant,
) -> Result<u64, String> {
    let envelope = load_lock_envelope(profile_dir)?
        .ok_or_else(|| lock::VaultLockError::Uninitialized.to_string())?;
    let mut locks = PROFILE_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mgr = locks.entry(key.to_path_buf()).or_default();
    mgr.restore_backoff_from_envelope(&envelope, now);
    if let Some(remaining) = mgr.backoff_remaining(now) {
        return Err(lock::VaultLockError::Backoff {
            remaining,
            failed_attempts: mgr.failed_attempts(),
        }
        .to_string());
    }
    Ok(mgr.lock_epoch())
}

/// Core enrollment logic requiring the caller to already hold `PROFILE_BUSY` for `key`.
/// Never nests `PROFILE_ENVELOPE_LOCKS` and `PROFILE_LOCKS`, and verifies `lock_epoch`
/// before committing the newly created DEK into memory (fail-closed: leaves the profile
/// locked and immediately wipes the temporary DEK if `lock_now()` ran concurrently).
fn enroll_profile_lock_with_busy_held(
    profile_dir: &Path,
    key: &Path,
    master_password: &Secret,
    has_windows_hello: bool,
    now: Instant,
    start_epoch: Option<u64>,
) -> Result<Secret, String> {
    let effective_epoch = start_epoch.unwrap_or_else(|| capture_lock_epoch(key));
    let pre_idle_secs = {
        let locks = PROFILE_LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        locks.get(key).map(lock::VaultLockManager::idle_timeout_secs)
    };

    let env_arc = profile_envelope_mutex(key);
    let env_guard = env_arc
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    if load_lock_envelope(profile_dir)?.is_some() {
        return Err("이 프로필에는 이미 Vault 마스터 잠금이 설정되어 있습니다.".into());
    }
    let (mut envelope, recovery_key) =
        lock::VaultKeyEnvelope::enroll(master_password, has_windows_hello)
            .map_err(|e| e.to_string())?;
    if let Some(secs) = pre_idle_secs {
        if secs != lock::AUTO_LOCK_IDLE_DURATION.as_secs()
            && lock::validate_auto_lock_idle_secs(secs).is_ok()
        {
            envelope.auto_lock_idle_secs = Some(secs);
        }
    }

    let mut mgr = lock::VaultLockManager::new();
    mgr.unlock_with_password(&envelope, master_password, now)
        .map_err(|e| e.to_string())?;

    let vault_path = profile_dir.join(super::DATA_DIR_NAME).join(VAULT_FILE);
    let existing = read_entries(&vault_path)?;
    let mut migrated = Entries::new();
    let dek = mgr.ensure_unlocked(now).map_err(|e| e.to_string())?;
    if !existing.is_empty() {
        for (entry_key, stored) in &existing {
            let is_totp = stored.starts_with(TOTP_PREFIX);
            let plain = unlock_entry_for_migration(
                entry_key,
                protected_value(&existing, entry_key, is_totp)?,
                dek,
            )?;
            let resealed = seal_with_dek(entry_key, &plain.0, is_totp, Some(dek))?;
            migrated.insert(entry_key.clone(), resealed);
        }
    }
    let migrated_identities = identity::prepare_enroll_dek_migration(profile_dir, dek)?;
    let migrated_card_secret = card_vault::prepare_enroll_dek_migration(profile_dir, dek)?;

    persist_enrollment_files(profile_dir, &envelope, &vault_path, &migrated, save)?;
    if let Some((ref orig_id, ref new_id)) = migrated_identities {
        if let Err(err) = identity::save_raw_migrated_file(profile_dir, new_id) {
            if !existing.is_empty() {
                let _ = save(&vault_path, &existing);
            }
            let _ = fs::remove_file(lock_envelope_path(profile_dir));
            let _ = orig_id;
            drop(env_guard);
            return Err(err);
        }
    }
    if let Some((_orig_card, ref new_card)) = migrated_card_secret {
        if let Err(err) = card_vault::save_raw_migrated_file(profile_dir, new_card) {
            if let Some((ref orig_id, _)) = migrated_identities {
                let _ = identity::save_raw_migrated_file(profile_dir, orig_id);
            }
            if !existing.is_empty() {
                let _ = save(&vault_path, &existing);
            }
            let _ = fs::remove_file(lock_envelope_path(profile_dir));
            drop(env_guard);
            return Err(err);
        }
    }
    drop(env_guard);

    let mut locks = PROFILE_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dst = locks.entry(key.to_path_buf()).or_default();
    // If `lock_now()` / `WTS_SESSION_LOCK` fired while enrolling, keep the profile locked
    // and wipe the freshly created DEK (`commit_unlocked_if_epoch` wipes `mgr` on mismatch).
    let _ = dst.commit_unlocked_if_epoch(effective_epoch, &mut mgr);
    drop(locks);

    Ok(recovery_key)
}

/// Enrolls a master password + 256-bit recovery key for `profile_dir`, persisting
/// `vault.lock.dpapi` FIRST before migrating any existing DPAPI-only entries in
/// `vault.dpapi` under the new AES-256-GCM `VaultDek`.
pub fn enroll_profile_lock(
    profile_dir: &Path,
    master_password: &Secret,
    has_windows_hello: bool,
    now: Instant,
) -> Result<Secret, String> {
    let key = profile_lock_key(profile_dir);
    let busy_arc = profile_busy_mutex(&key);
    let _busy = busy_arc
        .try_lock()
        .map_err(|_| "다른 Vault 작업이 끝난 뒤 다시 시도해 주세요.".to_owned())?;
    enroll_profile_lock_with_busy_held(profile_dir, &key, master_password, has_windows_hello, now, None)
}

/// Unlocks `profile_dir`'s Vault using its master password, atomically serializing
/// envelope load -> KDF verification -> backoff persistence per profile without
/// holding `PROFILE_LOCKS` across PBKDF2 or disk I/O or nesting envelope/lock mutexes.
pub fn unlock_profile_with_password(
    profile_dir: &Path,
    master_password: &Secret,
    now: Instant,
) -> Result<(), lock::VaultLockError> {
    unlock_profile_with_password_at_epoch(profile_dir, master_password, now, None)
}

fn unlock_profile_with_password_at_epoch(
    profile_dir: &Path,
    master_password: &Secret,
    now: Instant,
    start_epoch: Option<u64>,
) -> Result<(), lock::VaultLockError> {
    let key = profile_lock_key(profile_dir);
    let (mut work_mgr, captured_epoch) = capture_backoff_and_epoch(&key);
    let effective_epoch = start_epoch.unwrap_or(captured_epoch);

    let env_arc = profile_envelope_mutex(&key);
    let env_guard = env_arc
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let mut envelope =
        load_lock_envelope(profile_dir).map_err(|_| lock::VaultLockError::CorruptedEnvelope)?
            .ok_or(lock::VaultLockError::Uninitialized)?;

    work_mgr.restore_backoff_from_envelope(&envelope, now);
    let outcome = work_mgr.unlock_with_password(&envelope, master_password, now);
    if !matches!(outcome, Err(lock::VaultLockError::CorruptedEnvelope)) {
        work_mgr.sync_backoff_to_envelope(&mut envelope, now);
        save_lock_envelope(profile_dir, &envelope)
            .map_err(|_| lock::VaultLockError::CryptoFailure)?;
    }
    drop(env_guard);

    let mut locks = PROFILE_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dst = locks.entry(key).or_default();
    if outcome.is_ok() {
        dst.commit_unlocked_if_epoch(effective_epoch, &mut work_mgr)
    } else {
        dst.merge_backoff_from(&work_mgr);
        outcome
    }
}

/// Unlocks `profile_dir`'s Vault using its 256-bit recovery key, atomically persisting backoff state.
pub fn unlock_profile_with_recovery_key(
    profile_dir: &Path,
    recovery_key: &Secret,
    now: Instant,
) -> Result<(), lock::VaultLockError> {
    unlock_profile_with_recovery_key_at_epoch(profile_dir, recovery_key, now, None)
}

fn unlock_profile_with_recovery_key_at_epoch(
    profile_dir: &Path,
    recovery_key: &Secret,
    now: Instant,
    start_epoch: Option<u64>,
) -> Result<(), lock::VaultLockError> {
    let key = profile_lock_key(profile_dir);
    let (mut work_mgr, captured_epoch) = capture_backoff_and_epoch(&key);
    let effective_epoch = start_epoch.unwrap_or(captured_epoch);

    let env_arc = profile_envelope_mutex(&key);
    let env_guard = env_arc
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let mut envelope =
        load_lock_envelope(profile_dir).map_err(|_| lock::VaultLockError::CorruptedEnvelope)?
            .ok_or(lock::VaultLockError::Uninitialized)?;

    work_mgr.restore_backoff_from_envelope(&envelope, now);
    let outcome = work_mgr.unlock_with_recovery_key(&envelope, recovery_key, now);
    if !matches!(outcome, Err(lock::VaultLockError::CorruptedEnvelope)) {
        work_mgr.sync_backoff_to_envelope(&mut envelope, now);
        save_lock_envelope(profile_dir, &envelope)
            .map_err(|_| lock::VaultLockError::CryptoFailure)?;
    }
    drop(env_guard);

    let mut locks = PROFILE_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dst = locks.entry(key).or_default();
    if outcome.is_ok() {
        dst.commit_unlocked_if_epoch(effective_epoch, &mut work_mgr)
    } else {
        dst.merge_backoff_from(&work_mgr);
        outcome
    }
}

/// Resets `profile_dir`'s master password via its 256-bit recovery key under backoff protection,
/// committing the updated state into memory only after `save_lock_envelope` succeeds on disk
/// and verifying `lock_epoch` against concurrent `lock_now()` / `WTS_SESSION_LOCK`.
pub fn reset_profile_master_password(
    profile_dir: &Path,
    recovery_key: &Secret,
    new_master_password: &Secret,
    now: Instant,
) -> Result<(), lock::VaultLockError> {
    reset_profile_master_password_at_epoch(profile_dir, recovery_key, new_master_password, now, None)
}

fn reset_profile_master_password_at_epoch(
    profile_dir: &Path,
    recovery_key: &Secret,
    new_master_password: &Secret,
    now: Instant,
    start_epoch: Option<u64>,
) -> Result<(), lock::VaultLockError> {
    let key = profile_lock_key(profile_dir);
    let (mut work_mgr, captured_epoch) = capture_backoff_and_epoch(&key);
    let effective_epoch = start_epoch.unwrap_or(captured_epoch);

    let env_arc = profile_envelope_mutex(&key);
    let env_guard = env_arc
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let mut envelope =
        load_lock_envelope(profile_dir).map_err(|_| lock::VaultLockError::CorruptedEnvelope)?
            .ok_or(lock::VaultLockError::Uninitialized)?;

    work_mgr.restore_backoff_from_envelope(&envelope, now);
    let outcome = work_mgr.reset_master_password_with_recovery(
        &mut envelope,
        recovery_key,
        new_master_password,
        now,
    );
    if !matches!(
        outcome,
        Err(lock::VaultLockError::WeakPassword | lock::VaultLockError::CorruptedEnvelope)
    ) {
        save_lock_envelope(profile_dir, &envelope)
            .map_err(|_| lock::VaultLockError::CryptoFailure)?;
    }
    drop(env_guard);

    let mut locks = PROFILE_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dst = locks.entry(key).or_default();
    if outcome.is_ok() {
        dst.commit_unlocked_if_epoch(effective_epoch, &mut work_mgr)
    } else {
        dst.merge_backoff_from(&work_mgr);
        outcome
    }
}

/// Unlocks `profile_dir`'s Vault using Windows Hello OS user verification and the envelope's
/// DPAPI-bound `hello_slot`, strictly enforcing lock ordering
/// (`PROFILE_BUSY -> PROFILE_ENVELOPE_LOCKS -> PROFILE_LOCKS`), releasing both
/// `PROFILE_LOCKS` and `PROFILE_ENVELOPE_LOCKS` before blocking on the OS prompt, persisting
/// backoff on failure, and committing via `commit_unlocked_if_epoch`.
pub fn unlock_profile_with_windows_hello(
    profile_dir: &Path,
    authenticator: &dyn windows_hello::HelloAuthenticator,
    now: Instant,
) -> Result<bool, lock::VaultLockError> {
    let key = profile_lock_key(profile_dir);
    let busy_arc = profile_busy_mutex(&key);
    let _busy = busy_arc
        .try_lock()
        .map_err(|_| lock::VaultLockError::Locked)?;
    unlock_profile_with_windows_hello_with_busy_held(profile_dir, &key, authenticator, now)
}

fn unlock_profile_with_windows_hello_with_busy_held(
    profile_dir: &Path,
    key: &Path,
    authenticator: &dyn windows_hello::HelloAuthenticator,
    now: Instant,
) -> Result<bool, lock::VaultLockError> {
    // Phase 1: PROFILE_BUSY -> PROFILE_ENVELOPE_LOCKS -> PROFILE_LOCKS.
    // Validate envelope + hello_slot presence, check backoff, snapshot expected_epoch,
    // then drop BOTH PROFILE_LOCKS and PROFILE_ENVELOPE_LOCKS before the blocking OS prompt.
    let expected_epoch = {
        let env_arc = profile_envelope_mutex(key);
        let env_guard = env_arc
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let envelope = load_lock_envelope(profile_dir)
            .map_err(|_| lock::VaultLockError::CorruptedEnvelope)?
            .ok_or(lock::VaultLockError::Uninitialized)?;
        if envelope.version != lock::VAULT_KEY_VERSION {
            return Err(lock::VaultLockError::CorruptedEnvelope);
        }
        if !envelope.has_windows_hello_slot() {
            return Err(lock::VaultLockError::InvalidCredentials);
        }
        let mut locks = PROFILE_LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mgr = locks.entry(key.to_path_buf()).or_default();
        mgr.restore_backoff_from_envelope(&envelope, now);
        if let Some(remaining) = mgr.backoff_remaining(now) {
            return Err(lock::VaultLockError::Backoff {
                remaining,
                failed_attempts: mgr.failed_attempts(),
            });
        }
        let epoch = mgr.lock_epoch();
        drop(locks);
        drop(env_guard);
        epoch
    };

    // Phase 2: Blocking OS user-verification prompt OUTSIDE PROFILE_LOCKS & PROFILE_ENVELOPE_LOCKS
    // so `lock_now()` / `WTS_SESSION_LOCK` can run immediately and bump `lock_epoch`.
    let prompt_started = Instant::now();
    let verify_outcome = authenticator.verify_user_presence(
        "나루 Vault 잠금 해제",
        "Windows Hello로 본인 확인을 진행해 주세요.",
    );
    let post_now = now + prompt_started.elapsed();

    match verify_outcome {
        windows_hello::HelloVerifyOutcome::Cancelled => {
            return Ok(false);
        }
        windows_hello::HelloVerifyOutcome::Unavailable => {
            return Err(lock::VaultLockError::CryptoFailure);
        }
        windows_hello::HelloVerifyOutcome::Failed | windows_hello::HelloVerifyOutcome::Verified => {}
    }

    // Phase 3: Re-acquire PROFILE_ENVELOPE_LOCKS -> PROFILE_LOCKS in strict order.
    let env_arc = profile_envelope_mutex(key);
    let env_guard = env_arc
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let mut envelope = load_lock_envelope(profile_dir)
        .map_err(|_| lock::VaultLockError::CorruptedEnvelope)?
        .ok_or(lock::VaultLockError::Uninitialized)?;

    let mut work_mgr = {
        let mut locks = PROFILE_LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let existing = locks.entry(key.to_path_buf()).or_default();
        let mut w = lock::VaultLockManager::new();
        w.copy_backoff_from(existing);
        w
    };
    work_mgr.restore_backoff_from_envelope(&envelope, post_now);
    work_mgr.check_backoff_for_envelope(&envelope, post_now)?;

    let outcome = match verify_outcome {
        windows_hello::HelloVerifyOutcome::Verified => {
            let slot = envelope
                .hello_slot
                .as_ref()
                .ok_or(lock::VaultLockError::InvalidCredentials)?;
            match windows_hello::unwrap_dek_for_hello(slot) {
                Ok(dek) => {
                    work_mgr.install_unlocked_dek(&envelope, dek, post_now);
                    Ok(true)
                }
                Err(lock::VaultLockError::InvalidCredentials) => {
                    work_mgr.record_external_failure(post_now);
                    Err(lock::VaultLockError::InvalidCredentials)
                }
                Err(other) => Err(other),
            }
        }
        windows_hello::HelloVerifyOutcome::Failed => {
            work_mgr.record_external_failure(post_now);
            Err(lock::VaultLockError::InvalidCredentials)
        }
        windows_hello::HelloVerifyOutcome::Cancelled => Ok(false),
        windows_hello::HelloVerifyOutcome::Unavailable => Err(lock::VaultLockError::CryptoFailure),
    };

    if !matches!(
        outcome,
        Err(lock::VaultLockError::CorruptedEnvelope | lock::VaultLockError::CryptoFailure)
    ) {
        work_mgr.sync_backoff_to_envelope(&mut envelope, post_now);
        save_lock_envelope(profile_dir, &envelope)
            .map_err(|_| lock::VaultLockError::CryptoFailure)?;
    }

    // Strict lock order: PROFILE_ENVELOPE_LOCKS is still held while committing into PROFILE_LOCKS,
    // then PROFILE_LOCKS drops first and PROFILE_ENVELOPE_LOCKS drops second.
    let mut locks = PROFILE_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dst = locks.entry(key.to_path_buf()).or_default();
    let final_res = if outcome.is_ok() {
        dst.commit_unlocked_if_epoch(expected_epoch, &mut work_mgr)
            .map(|()| true)
    } else {
        dst.merge_backoff_from(&work_mgr);
        outcome
    };
    drop(locks);
    drop(env_guard);
    final_res
}

/// Enables or disables Windows Hello unlock on an already-unlocked Vault profile.
pub fn configure_profile_windows_hello(
    profile_dir: &Path,
    enabled: bool,
    authenticator: &dyn windows_hello::HelloAuthenticator,
    now: Instant,
) -> Result<Value, String> {
    let key = profile_lock_key(profile_dir);
    let busy_arc = profile_busy_mutex(&key);
    let _busy = busy_arc
        .try_lock()
        .map_err(|_| "다른 Vault 작업이 끝난 뒤 다시 시도해 주세요.".to_owned())?;
    configure_profile_windows_hello_with_busy_held(profile_dir, &key, enabled, authenticator, now)
}

fn configure_profile_windows_hello_with_busy_held(
    profile_dir: &Path,
    key: &Path,
    enabled: bool,
    authenticator: &dyn windows_hello::HelloAuthenticator,
    now: Instant,
) -> Result<Value, String> {
    let env_arc = profile_envelope_mutex(key);
    let env_guard = env_arc
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut envelope = load_lock_envelope(profile_dir)?
        .ok_or_else(|| lock::VaultLockError::Uninitialized.to_string())?;

    let (dek, expected_epoch) = {
        let mut locks = PROFILE_LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mgr = locks.entry(key.to_path_buf()).or_default();
        mgr.restore_backoff_from_envelope(&envelope, now);
        let dek = mgr
            .ensure_unlocked(now)
            .map_err(|e| e.to_string())?
            .clone_zeroizing();
        (dek, mgr.lock_epoch())
    };

    if enabled {
        if !authenticator.is_available() {
            drop(dek);
            return Err("이 기기에서는 Windows Hello 인증기를 사용할 수 없습니다.".into());
        }
        let slot = windows_hello::wrap_dek_for_hello(&dek).map_err(|e| e.to_string())?;
        drop(dek);
        envelope.set_hello_slot(Some(slot));
    } else {
        drop(dek);
        envelope.set_hello_slot(None);
    }

    if capture_lock_epoch(key) != expected_epoch {
        return Err(lock::VaultLockError::Locked.to_string());
    }
    save_lock_envelope(profile_dir, &envelope)?;
    drop(env_guard);

    Ok(json!({
        "ok": true,
        "lock": lock_status_snapshot(profile_dir, now)?,
    }))
}

/// Locks a single profile's Vault and wipes its in-memory DEK and any staged imports immediately.
pub fn lock_profile_now(profile_dir: &Path) {
    let key = profile_lock_key(profile_dir);
    {
        let mut locks = PROFILE_LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        locks.entry(key.clone()).or_default().lock_now();
    }
    let mut staged = PROFILE_STAGED_IMPORTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _ = staged.remove(&key);
}

/// Immediately locks all profile Vault sessions and wipes every cached DEK and staged import batch
/// (invoked on OS sleep/hibernate or `WM_WTSSESSION_CHANGE` / `WTS_SESSION_LOCK`).
pub fn lock_now() {
    {
        let mut locks = PROFILE_LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for mgr in locks.values_mut() {
            mgr.lock_now();
        }
    }
    let mut staged = PROFILE_STAGED_IMPORTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    staged.clear();
}

/// Periodic timer hook that expires and zeroizes every profile's in-memory Vault DEK once
/// 30 minutes (`AUTO_LOCK_IDLE_DURATION`) of inactivity have elapsed.
pub fn tick_auto_lock(now: Instant) {
    {
        let mut locks = PROFILE_LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for mgr in locks.values_mut() {
            let _ = mgr.status(None, now);
        }
    }
    let mut staged = PROFILE_STAGED_IMPORTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    staged.retain(|_, batch| !batch.is_expired(now));
}

fn wipe<T: Copy + Default>(value: &mut [T]) {
    for unit in value {
        // Do not elide clearing the temporary native input buffer.
        unsafe { std::ptr::write_volatile(unit, T::default()) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

fn generate_password() -> Result<Secret, String> {
    use rand::{rngs::OsRng, TryRngCore};
    const SYMBOLS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    const LENGTH: usize = 20;
    let mut random = Secret(vec![0; 32]);
    let mut password = Secret(vec![0; LENGTH]);
    for _ in 0..128 {
        OsRng.try_fill_bytes(&mut random.0)
            .map_err(|_| "Windows 난수를 가져오지 못했습니다.")?;
        let mut count = 0;
        for byte in random.0.iter().copied() {
            // Only complete multiples of the alphabet size give every character equal probability.
            if usize::from(byte) < 256 / SYMBOLS.len() * SYMBOLS.len() {
                password.0[count] = SYMBOLS[usize::from(byte) % SYMBOLS.len()];
                count += 1;
                if count == LENGTH {
                    break;
                }
            }
        }
        if count == LENGTH
            && password.0.iter().any(u8::is_ascii_lowercase)
            && password.0.iter().any(u8::is_ascii_uppercase)
            && password.0.iter().any(u8::is_ascii_digit)
        {
            // The native Vault stores input as UTF-16LE, including values copied later by Windows.
            return Ok(Secret(password.0.iter().flat_map(|&c| u16::from(c).to_le_bytes()).collect()));
        }
    }
    Err("비밀번호를 만들지 못했습니다. 다시 시도하세요.".into())
}

fn name(value: &str) -> Result<&str, String> {
    let value = value.trim();
    if value.is_empty()
        || value.chars().count() > MAX_NAME_CHARS
        || value.chars().any(char::is_control)
    {
        return Err("항목 이름은 제어 문자 없이 1~80자로 적어 주세요.".into());
    }
    Ok(value)
}

fn save(path: &Path, entries: &Entries) -> Result<(), String> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory).map_err(|_| "Vault 폴더를 만들지 못했습니다.")?;
    }
    credentials::save(path, entries).map_err(|_| "Vault를 저장하지 못했습니다.".into())
}

fn read_entries(path: &Path) -> Result<Entries, String> {
    let entries: Entries = credentials::load(path)
        .map_err(|_| "Vault를 읽지 못했습니다.")?
        .unwrap_or_default();
    if entries.len() > MAX_NAMES
        || entries.iter().any(|(key, value)| {
            name(key).ok() != Some(key.as_str()) || value.len() > MAX_SEALED_CHARS
        })
    {
        return Err("Vault의 저장 형식을 읽을 수 없습니다.".into());
    }
    Ok(entries)
}

fn listing(entries: &Entries, cancelled: bool) -> Value {
    let totp_names: Vec<_> = entries.iter()
        .filter(|(_, value)| value.starts_with(TOTP_PREFIX))
        .map(|(key, _)| key)
        .collect();
    json!({"ok": true, "names": entries.keys().collect::<Vec<_>>(), "totpNames": totp_names, "cancelled": cancelled})
}

fn protected_value<'a>(entries: &'a Entries, key: &str, expect_totp: bool) -> Result<&'a str, String> {
    let stored = entries.get(name(key)?).ok_or("항목을 찾을 수 없습니다.")?;
    match (stored.strip_prefix(TOTP_PREFIX), expect_totp) {
        (Some(encoded), true) => Ok(encoded),
        (None, false) => Ok(stored),
        _ => Err("항목 종류가 바뀌었습니다. 목록을 다시 열어 주세요.".into()),
    }
}

pub(super) fn seal_with_dek(
    entry_name: &str,
    plain: &[u8],
    is_totp: bool,
    dek: Option<&lock::VaultDek>,
) -> Result<String, String> {
    let dpapi_sealed = match dek {
        Some(dek) => {
            let aead_blob = Secret(
                dek.seal_entry(entry_name, plain)
                    .map_err(|_| "값을 Vault 마스터 키로 암호화하지 못했습니다.".to_owned())?,
            );
            credentials::protect(&aead_blob.0, true)
                .map_err(|_| "값을 Windows Vault 보호 형식으로 바꾸지 못했습니다.".to_owned())?
        }
        None => credentials::protect(plain, true)
            .map_err(|_| "값을 Windows Vault 보호 형식으로 바꾸지 못했습니다.".to_owned())?,
    };
    let mut out = String::new();
    if is_totp {
        out.push_str(TOTP_PREFIX);
    }
    if dek.is_some() {
        out.push_str(DEK_PREFIX);
    }
    STANDARD.encode_string(dpapi_sealed, &mut out);
    if out.len() > MAX_SEALED_CHARS {
        return Err("보호한 값을 저장할 수 있는 크기를 넘었습니다.".into());
    }
    Ok(out)
}

pub(super) fn unlock_with_dek(
    entry_name: &str,
    encoded: &str,
    dek: Option<&lock::VaultDek>,
) -> Result<Secret, String> {
    match (encoded.strip_prefix(DEK_PREFIX), dek) {
        (Some(dek_body), Some(dek)) => {
            let dpapi_sealed = STANDARD
                .decode(dek_body)
                .map_err(|_| "보호한 값을 읽지 못했습니다.".to_owned())?;
            let aead_blob = Secret(
                credentials::protect(&dpapi_sealed, false)
                    .map_err(|_| "보호한 값을 열지 못했습니다.".to_owned())?,
            );
            dek.open_entry(entry_name, &aead_blob.0)
                .map_err(|_| "보호한 값을 열지 못했습니다.".to_owned())
        }
        (Some(_), None) => Err("Vault가 잠겨 있습니다. 먼저 잠금을 해제해 주세요.".into()),
        // Never silently downgrade to raw DPAPI when a profile master lock (`Some(dek)`) is active!
        (None, Some(_)) => Err("Vault 항목의 마스터 잠금 보호 형식이 올바르지 않습니다.".into()),
        (None, None) => {
            let sealed = STANDARD
                .decode(encoded)
                .map_err(|_| "보호한 값을 읽지 못했습니다.".to_owned())?;
            credentials::protect(&sealed, false)
                .map(Secret)
                .map_err(|_| "보호한 값을 열지 못했습니다.".into())
        }
    }
}

/// Explicit one-time migration helper used exclusively during [`enroll_profile_lock`]
/// to convert pre-enrollment DPAPI entries into `dek1:` entries.
fn unlock_entry_for_migration(
    entry_name: &str,
    encoded: &str,
    dek: &lock::VaultDek,
) -> Result<Secret, String> {
    if encoded.starts_with(DEK_PREFIX) {
        unlock_with_dek(entry_name, encoded, Some(dek))
    } else {
        unlock_with_dek(entry_name, encoded, None)
    }
}

#[cfg(test)]
fn apply(
    path: &Path,
    request: Request,
    enter: impl FnOnce(&str, bool) -> Result<Option<Secret>, String>,
    copy: impl FnOnce(&[u8]) -> Result<(), String>,
) -> Result<Value, String> {
    apply_with_dek_reacquire(path, request, || Ok(None), enter, copy)
}

fn profile_dir_for_vault_path(path: &Path) -> Option<&Path> {
    (path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        == Some(super::DATA_DIR_NAME))
    .then(|| path.parent().and_then(Path::parent))
    .flatten()
}

fn persist_item_mutation(
    path: &Path,
    key: &str,
    deleting: bool,
    original_entries: &Entries,
    entries: &Entries,
) -> Result<(), String> {
    let Some(profile_dir) = profile_dir_for_vault_path(path) else {
        return save(path, entries);
    };
    let mut origins = health::load_origins(profile_dir)?;
    let now_unix = unix_now_secs()?;
    if deleting {
        health::record_entry_tombstone(&mut origins, key, now_unix)?;
        origins.bindings.retain(|k, _| entries.contains_key(k));
        origins
            .entry_timestamps
            .retain(|k, _| entries.contains_key(k));
    } else {
        origins
            .entry_timestamps
            .retain(|k, _| entries.contains_key(k));
        health::touch_entry_timestamp(&mut origins, key, now_unix)?;
    }
    save(path, entries)?;
    if let Err(err) = health::save_origins(profile_dir, &origins) {
        if let Err(rb) = save(path, original_entries) {
            return Err(format!("{err} (Vault 항목 롤백도 실패했습니다: {rb})"));
        }
        return Err(err);
    }
    Ok(())
}

fn apply_with_dek_reacquire(
    path: &Path,
    request: Request,
    reacquire_dek: impl Fn() -> Result<Option<lock::VaultDek>, String>,
    enter: impl FnOnce(&str, bool) -> Result<Option<Secret>, String>,
    copy: impl FnOnce(&[u8]) -> Result<(), String>,
) -> Result<Value, String> {
    let mut entries = read_entries(path)?;
    let original_entries = entries.clone();
    let mut cancelled = false;
    let mut revealed = None;
    let mut passphrase_meta: Option<(u8, u32)> = None;
    let replacing = matches!(&request, Request::Replace { .. } | Request::ReplaceTotp { .. });
    let is_totp = matches!(&request, Request::AddTotp { .. } | Request::ReplaceTotp { .. }
        | Request::ShowTotp { .. } | Request::CopyTotp { .. } | Request::DeleteTotp { .. });
    let show_code = matches!(&request, Request::ShowTotp { .. });
    let generating = matches!(&request, Request::Generate { .. });
    match request {
        Request::List {} => {
            let _ = reacquire_dek()?;
        }
        Request::GeneratePassphrase { name: key, options } => {
            let key = name(&key)?;
            if entries.contains_key(key) {
                return Err("이 이름의 항목이 이미 있습니다.".into());
            }
            if entries.len() >= MAX_NAMES {
                return Err(format!(
                    "Vault에는 항목을 {MAX_NAMES}개까지 저장할 수 있습니다."
                ));
            }
            let generated = passphrase::generate_passphrase(&options)?;
            if generated.secret.0.is_empty() || generated.secret.0.len() > MAX_VALUE_BYTES {
                return Err("값의 길이가 올바르지 않습니다.".into());
            }
            let dek = reacquire_dek()?;
            let sealed = seal_with_dek(key, generated.secret.as_bytes(), false, dek.as_ref())?;
            drop(dek);
            passphrase_meta = Some((generated.word_count, generated.entropy_bits));
            drop(generated);
            entries.insert(key.to_owned(), sealed);
            persist_item_mutation(path, key, false, &original_entries, &entries)?;
        }
        Request::Add { name: key } | Request::Replace { name: key } | Request::Generate { name: key }
        | Request::AddTotp { name: key } | Request::ReplaceTotp { name: key } => {
            let key = name(&key)?;
            if replacing {
                protected_value(&entries, key, is_totp)?;
            }
            if !replacing && entries.contains_key(key) {
                return Err("이 이름의 항목이 이미 있습니다.".into());
            }
            if !replacing && entries.len() >= MAX_NAMES {
                return Err(format!(
                    "Vault에는 항목을 {MAX_NAMES}개까지 저장할 수 있습니다."
                ));
            }
            // Run blocking modal input completely OUTSIDE `PROFILE_LOCKS`, then
            // re-verify `ensure_unlocked` right before sealing & saving!
            let secret = if generating { Some(generate_password()?) } else { enter(key, replacing)? };
            if let Some(secret) = secret {
                if secret.0.is_empty() || secret.0.len() > MAX_VALUE_BYTES {
                    return Err("값의 길이가 올바르지 않습니다.".into());
                }
                if is_totp {
                    totp::validate(&secret.0)?;
                }
                let dek = reacquire_dek()?;
                let sealed = seal_with_dek(key, &secret.0, is_totp, dek.as_ref())?;
                drop(dek);
                entries.insert(key.to_owned(), sealed);
                persist_item_mutation(path, key, false, &original_entries, &entries)?;
            } else {
                cancelled = true;
            }
        }
        Request::Delete { name: key } | Request::DeleteTotp { name: key } => {
            let _ = reacquire_dek()?;
            let key = name(&key)?;
            protected_value(&entries, key, is_totp)?;
            entries.remove(key);
            persist_item_mutation(path, key, true, &original_entries, &entries)?;
        }
        Request::Copy { name: key } => {
            let clean_key = name(&key)?;
            let dek = reacquire_dek()?;
            let secret = unlock_with_dek(
                clean_key,
                protected_value(&entries, clean_key, false)?,
                dek.as_ref(),
            )?;
            drop(dek);
            copy(&secret.0)?;
        }
        Request::ShowTotp { name: key } | Request::CopyTotp { name: key } => {
            let clean_key = name(&key)?;
            let dek = reacquire_dek()?;
            let secret = unlock_with_dek(
                clean_key,
                protected_value(&entries, clean_key, true)?,
                dek.as_ref(),
            )?;
            drop(dek);
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| "인증번호를 만들려면 Windows의 날짜와 시간을 확인하세요.")?;
            let (code, expires_at) = totp::code(&secret.0, now.as_secs())?;
            if show_code {
                revealed = Some((code, expires_at));
            } else {
                let value = Secret(code.encode_utf16().flat_map(u16::to_le_bytes).collect());
                copy(&value.0)?;
            }
        }
    }
    let mut result = listing(&entries, cancelled);
    if let Some((code, expires_at)) = revealed {
        result["code"] = json!(code);
        result["expiresAt"] = json!(expires_at);
    }
    if let Some((word_count, entropy_bits)) = passphrase_meta {
        result["wordCount"] = json!(word_count);
        result["entropyBits"] = json!(entropy_bits);
    }
    Ok(result)
}

/// The CEF bridge calls this only from its top-level Vault page, on a
/// worker thread. Only an explicit reveal returns a short-lived code; saved values stay native.
pub fn handle_request(profile_dir: &Path, owner_hwnd: isize, body: &[u8]) -> Result<Value, String> {
    handle_request_at(profile_dir, owner_hwnd, body, Instant::now())
}

type LockPromptFn<'a> = &'a mut dyn FnMut(&str, &str, &str) -> Result<Option<Secret>, String>;

struct LockUiCallbacks<'a> {
    prompt: LockPromptFn<'a>,
    show_recovery_key: &'a mut dyn FnMut(&Secret) -> Result<(), String>,
}

fn valid_autofill_origin_str(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_AUTOFILL_ORIGIN_BYTES
        && !raw
            .chars()
            .any(|ch| ch.is_control() || ch.general_category() == GeneralCategory::Format)
}

const DEFAULT_EXTENSION_ORIGIN: &str = "chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok";

fn resolve_workspace_extension_origin(raw: Option<&str>) -> Result<String, String> {
    let candidate = raw.unwrap_or(DEFAULT_EXTENSION_ORIGIN).trim();
    let parsed = url::Url::parse(candidate)
        .map_err(|_| "올바른 확장 프로그램 오리진 형식이 아닙니다.".to_owned())?;
    if parsed.scheme() != "chrome-extension"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
    {
        return Err("허용되지 않은 워크스페이스 확장 오리진입니다.".into());
    }
    Ok(format!("chrome-extension://{}", parsed.host_str().unwrap_or_default()))
}

fn reject_forbidden_transfer_secret_keys(val: &Value) -> Result<(), String> {
    fn walk(v: &Value, depth: usize) -> Result<(), String> {
        if depth > 12 {
            return Err("요청 JSON 중첩 깊이가 허용 한도를 넘었습니다.".into());
        }
        match v {
            Value::Object(map) => {
                for (k, child) in map {
                    let lower = k.to_ascii_lowercase();
                    if matches!(
                        lower.as_str(),
                        "passphrase" | "password" | "secret" | "dek" | "raw_dek" | "recovery_key" | "value"
                    ) {
                        return Err(format!(
                            "보안상 JSON 요청에 평문 비밀 필드({k})를 포함할 수 없습니다."
                        ));
                    }
                    walk(child, depth + 1)?;
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    walk(item, depth + 1)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    walk(val, 0)
}

/// Evaluates metadata-only login save/update suggestion for `origin` (and optional `username_label`).
/// Never decrypts `vault.dpapi` and never returns plaintext passwords.
pub fn suggest_login_save_metadata(
    profile_dir: &Path,
    origin: &str,
    username_label: Option<&str>,
) -> Result<Value, String> {
    let canonical = match health::canonicalize_binding_origin(origin) {
        Ok(c) => c,
        Err(_) => {
            return Ok(json!({
                "ok": true,
                "isSupportedOrigin": false,
            }));
        }
    };
    let clean_username = health::sanitize_username_label(username_label)?;
    let origins = health::load_origins(profile_dir)?;
    let matched = origins
        .bindings
        .iter()
        .find(|(_, b)| {
            b.origin == canonical
                && (clean_username.is_none()
                    || b.username_label.as_deref() == clean_username.as_deref())
        })
        .or_else(|| origins.bindings.iter().find(|(_, b)| b.origin == canonical));

    let mode = if matched.is_some() { "replace" } else { "add" };
    let host = url::Url::parse(&canonical)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "site".to_owned());
    let raw_suggested = if let Some((existing_name, _)) = matched {
        existing_name.clone()
    } else if let Some(ref user) = clean_username {
        format!("{host} ({user})")
    } else {
        host
    };
    let suggested_entry_name: String = raw_suggested
        .chars()
        .filter(|c| !c.is_control() && !health::is_bidi_or_format_char(*c))
        .take(MAX_NAME_CHARS)
        .collect();
    let effective_username = clean_username
        .or_else(|| matched.and_then(|(_, b)| b.username_label.clone()));

    Ok(json!({
        "ok": true,
        "isSupportedOrigin": true,
        "origin": canonical,
        "mode": mode,
        "existingEntryName": matched.map(|(n, _)| n.as_str()),
        "suggestedEntryName": suggested_entry_name,
        "usernameLabel": effective_username,
    }))
}

fn handle_autofill_request(
    profile_dir: &Path,
    request: AutofillRequest,
    now: Instant,
) -> Result<Value, String> {
    match request {
        AutofillRequest::VerifyAutofillTarget {
            saved_origin,
            ancestors_top_to_target,
            target_is_main,
            target_sandboxed_opaque,
            field_type,
        } => {
            if !valid_autofill_origin_str(&saved_origin)
                || ancestors_top_to_target.is_empty()
                || ancestors_top_to_target.len() > MAX_AUTOFILL_ANCESTORS
                || ancestors_top_to_target
                    .iter()
                    .any(|entry| !valid_autofill_origin_str(entry))
            {
                return Err("자동완성 오리진 요청 형식이 올바르지 않습니다.".into());
            }
            let snapshot = lock_status_snapshot(profile_dir, now)?;
            let vault_locked =
                snapshot.get("state").and_then(Value::as_str) == Some("locked");
            let chain = autofill_guard::FrameOriginChain {
                ancestors_top_to_target,
                target_is_main,
                target_sandboxed_opaque,
                field_type,
            };
            let decision = autofill_guard::verify_autofill_target(&saved_origin, &chain);
            let allowed = !vault_locked && decision == autofill_guard::AutofillDecision::Allow;
            Ok(json!({
                "ok": true,
                "allowed": allowed,
                "decision": decision.as_code(),
                "vaultLocked": vault_locked,
            }))
        }
        AutofillRequest::SuggestLoginSave {
            origin,
            username_label,
        } => suggest_login_save_metadata(profile_dir, &origin, username_label.as_deref()),
    }
}

pub(super) fn unix_now_secs() -> Result<u64, String> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| "시스템 시계를 확인할 수 없습니다.".to_owned())
}

fn ct_eq_str(a: &str, b: &str) -> bool {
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
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    equal
}

/// Verifies that the profile Vault is currently unlocked whenever a master password / Windows
/// Hello lock envelope is enrolled, failing closed cleanly when locked or busy.
pub fn ensure_unlocked_if_enrolled(profile_dir: &Path, now: Instant) -> Result<(), String> {
    let key = profile_lock_key(profile_dir);
    let busy_arc = profile_busy_mutex(&key);
    let _busy = busy_arc
        .try_lock()
        .map_err(|_| "다른 Vault 작업이 끝난 뒤 다시 시도해 주세요.")?;
    let envelope = load_lock_envelope(profile_dir)?;
    if let Some(env) = &envelope {
        let _dek = checkout_profile_dek(profile_dir, env, now)?;
    }
    Ok(())
}

/// Returns the current `lock_epoch` for a profile (`0` if uninitialized).
pub fn profile_lock_epoch(profile_dir: &Path) -> u64 {
    let key = profile_lock_key(profile_dir);
    capture_lock_epoch(&key)
}

fn with_busy_and_dek_err<T, E>(
    profile_dir: &Path,
    now: Instant,
    map_err: fn(String) -> E,
    f: impl FnOnce(Option<&lock::VaultDek>) -> Result<T, E>,
) -> Result<T, E> {
    let key = profile_lock_key(profile_dir);
    let busy_arc = profile_busy_mutex(&key);
    let _busy = busy_arc
        .try_lock()
        .map_err(|_| map_err("다른 Vault 작업이 끝난 뒤 다시 시도해 주세요.".into()))?;

    let envelope = load_lock_envelope(profile_dir).map_err(map_err)?;
    let dek = match &envelope {
        Some(env) => Some(checkout_profile_dek(profile_dir, env, now).map_err(map_err)?),
        None => None,
    };
    let result = f(dek.as_ref());
    drop(dek);
    result
}

fn with_busy_and_dek<T>(
    profile_dir: &Path,
    now: Instant,
    f: impl FnOnce(Option<&lock::VaultDek>) -> Result<T, String>,
) -> Result<T, String> {
    with_busy_and_dek_err(profile_dir, now, std::convert::identity, f)
}

/// Checks out a single entry secret in UTF-16LE `Secret` form exclusively for active host
/// autofill after verifying profile lock state. `AutofillFieldKind::Username` is explicitly
/// forbidden here because username autofill reads only `OriginBinding.username_label`, and
/// `Card*` fields require [`checkout_card_field_for_host_autofill`] with explicit merchant origin.
pub fn checkout_secret_for_host_autofill(
    profile_dir: &Path,
    entry_name: &str,
    field_type: autofill_guard::AutofillFieldKind,
    now: Instant,
) -> Result<Secret, String> {
    if field_type == autofill_guard::AutofillFieldKind::Username {
        return Err("사용자 이름 자동완성은 Vault 암호를 복호화하지 않습니다.".into());
    }
    if field_type == autofill_guard::AutofillFieldKind::Other {
        return Err("지원되지 않는 자동완성 필드 형식입니다.".into());
    }
    if field_type.is_card() {
        return Err("결제 카드 자동완성은 가맹점 오리진 검증 전용 경로를 사용해야 합니다.".into());
    }
    if field_type.is_identity() {
        return with_busy_and_dek(profile_dir, now, |dek| {
            identity::checkout_identity_field(profile_dir, entry_name, field_type, dek)
        });
    }

    let clean_key = name(entry_name)?;
    with_busy_and_dek(profile_dir, now, |dek| {
        let path = profile_dir.join(super::DATA_DIR_NAME).join(VAULT_FILE);
        let entries = read_entries(&path)?;

        match field_type {
            autofill_guard::AutofillFieldKind::Password => {
                let stored = protected_value(&entries, clean_key, false)?;
                unlock_with_dek(clean_key, stored, dek)
            }
            autofill_guard::AutofillFieldKind::TotpCode => {
                let companion = importers::build_companion_totp_name(clean_key)
                    .unwrap_or_else(|| format!("{clean_key} (TOTP)"));
                let using_companion;
                let totp_key = if entries
                    .get(clean_key)
                    .is_some_and(|v| v.starts_with(TOTP_PREFIX))
                {
                    using_companion = false;
                    clean_key
                } else if entries
                    .get(&companion)
                    .is_some_and(|v| v.starts_with(TOTP_PREFIX))
                {
                    using_companion = true;
                    companion.as_str()
                } else {
                    return Err("연결된 TOTP 항목을 찾을 수 없습니다.".into());
                };
                if using_companion {
                    let origins = health::load_origins(profile_dir)?;
                    if let (Some(base_b), Some(comp_b)) = (
                        origins.bindings.get(clean_key),
                        origins.bindings.get(totp_key),
                    ) {
                        if base_b.origin != comp_b.origin {
                            return Err("동반 TOTP 항목의 연결 오리진이 기본 항목과 일치하지 않습니다.".into());
                        }
                    } else if origins.bindings.contains_key(totp_key)
                        && !origins.bindings.contains_key(clean_key)
                    {
                        return Err("동반 TOTP 항목의 연결 오리진을 확인할 수 없습니다.".into());
                    }
                }
                let stored = protected_value(&entries, totp_key, true)?;
                let secret = unlock_with_dek(totp_key, stored, dek)?;
                let now_secs = unix_now_secs()?;
                let (mut code, expires_at) = totp::code(&secret.0, now_secs)?;
                drop(secret);
                let valid_code = expires_at > now_secs
                    && (code.len() == 6 || code.len() == 8)
                    && code.bytes().all(|b| b.is_ascii_digit());
                if !valid_code {
                    // SAFETY: overwriting all bytes with 0 leaves valid UTF-8 NULs before deallocation.
                    let code_bytes = unsafe { code.as_mut_vec() };
                    wipe(code_bytes);
                    return Err("유효한 TOTP 코드를 생성하지 못했습니다.".into());
                }
                let utf16le: Vec<u8> = code.encode_utf16().flat_map(u16::to_le_bytes).collect();
                // SAFETY: overwriting all bytes with 0 leaves valid UTF-8 NULs before deallocation.
                let code_bytes = unsafe { code.as_mut_vec() };
                wipe(code_bytes);
                Ok(Secret(utf16le))
            }
            _ => Err("지원되지 않는 자동완성 필드 형식입니다.".into()),
        }
    })
}

/// Checks out a single entry secret from Vault as UTF-8 inside `ZeroizingBytes` strictly for
/// server-approved isolated channel plugin initialization (`initialize` JSON-RPC frame).
/// Decodes stored UTF-16LE secret material cleanly and volatile-zeroizes all intermediate buffers.
/// Fails closed if Vault is locked, busy, uninitialized, or missing the requested entry.
pub fn checkout_channel_secret(
    profile_dir: &Path,
    entry_name: &str,
    now: Instant,
) -> Result<crate::channels::ZeroizingBytes, String> {
    let clean_key = name(entry_name)?;
    with_busy_and_dek(profile_dir, now, |dek| {
        let path = profile_dir.join(super::DATA_DIR_NAME).join(VAULT_FILE);
        let entries = read_entries(&path)?;
        let stored = protected_value(&entries, clean_key, false)?;
        let secret = unlock_with_dek(clean_key, stored, dek)?;
        let raw = &secret.0;
        if raw.len() % 2 != 0 {
            return Err("채널 비밀 항목의 인코딩 형식이 올바르지 않습니다.".into());
        }
        struct ZeroizingU16Units(Vec<u16>);
        impl Drop for ZeroizingU16Units {
            fn drop(&mut self) {
                let cap = self.0.capacity();
                if cap > 0 {
                    let ptr = self.0.as_mut_ptr();
                    for idx in 0..cap {
                        // SAFETY: `ptr` owns `cap` elements of `u16` up to `capacity()`.
                        unsafe { std::ptr::write_volatile(ptr.add(idx), 0) };
                    }
                    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                }
            }
        }

        struct ZeroizingU8Buf(Vec<u8>);
        impl Drop for ZeroizingU8Buf {
            fn drop(&mut self) {
                let cap = self.0.capacity();
                if cap > 0 {
                    let ptr = self.0.as_mut_ptr();
                    for idx in 0..cap {
                        // SAFETY: `ptr` owns `cap` bytes up to `capacity()`.
                        unsafe { std::ptr::write_volatile(ptr.add(idx), 0) };
                    }
                    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                }
            }
        }

        let mut units = ZeroizingU16Units(Vec::with_capacity(raw.len() / 2));
        for chunk in raw.as_chunks::<2>().0 {
            units.0.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        let mut utf8 = ZeroizingU8Buf(Vec::with_capacity(units.0.len().saturating_mul(3)));
        for decoded in char::decode_utf16(units.0.iter().copied()) {
            let Ok(ch) = decoded else {
                return Err("채널 비밀 항목을 UTF-8로 복호화하지 못했습니다.".into());
            };
            if ch.is_control() || crate::channels::is_bidi_or_format_char(ch) {
                return Err("채널 비밀 값에 허용되지 않는 제어 문자가 포함되어 있습니다.".into());
            }
            let mut enc = [0u8; 4];
            let s = ch.encode_utf8(&mut enc);
            utf8.0.extend_from_slice(s.as_bytes());
            crate::channels::volatile_zeroize(&mut enc);
        }
        drop(units);
        let is_blank = std::str::from_utf8(&utf8.0)
            .map(|s| s.trim().is_empty())
            .unwrap_or(true);
        if is_blank {
            return Err("Vault 채널 비밀 값이 비어 있습니다.".into());
        }
        let taken = std::mem::take(&mut utf8.0);
        drop(utf8);
        Ok(crate::channels::ZeroizingBytes::new(taken))
    })
}

/// Checks out a single payment-card field (`CardNumber` / `CardHolder` / `CardExpiry*`) in
/// UTF-16LE `Secret` form exclusively for active host autofill after checking profile lock state
/// and verifying policy allowlist/expiry inside `card_vault::checkout_card_field`.
pub fn checkout_card_field_for_host_autofill(
    profile_dir: &Path,
    card_id: &str,
    expected_origin: &str,
    field_type: autofill_guard::AutofillFieldKind,
    now_unix: u64,
    now: Instant,
) -> Result<Secret, String> {
    if !field_type.is_card() {
        return Err("결제 카드 자동완성 필드 형식이 아닙니다.".into());
    }
    with_busy_and_dek(profile_dir, now, |dek| {
        card_vault::checkout_card_field(profile_dir, card_id, expected_origin, field_type, dek, now_unix)
    })
}

/// Internal Rust-only API (never exposed as plaintext JSON to JS) that verifies `kind == "totp"`
/// AND exact canonical origin binding match (fail-closed) before checking out the unlocked DEK,
/// decrypting the TOTP secret, generating the live 6- or 8-digit TOTP code at `now_unix_secs`,
/// verifying remaining validity window, and returning it as UTF-16LE inside a zeroizing [`Secret`].
pub fn checkout_live_totp_code(
    profile_dir: &Path,
    entry_name: &str,
    expected_origin: &str,
    now_unix_secs: u64,
) -> Result<Secret, String> {
    let canonical_expected = health::canonicalize_binding_origin(expected_origin)?;
    let clean_key = name(entry_name)?;
    let key = profile_lock_key(profile_dir);
    let busy_arc = profile_busy_mutex(&key);
    let _busy = busy_arc
        .try_lock()
        .map_err(|_| "다른 Vault 작업이 끝난 뒤 다시 시도해 주세요.")?;

    let envelope = load_lock_envelope(profile_dir)?;
    let dek = match &envelope {
        Some(env) => Some(checkout_profile_dek(profile_dir, env, Instant::now())?),
        None => None,
    };

    let path = profile_dir.join(super::DATA_DIR_NAME).join(VAULT_FILE);
    let entries = read_entries(&path)?;
    // Fail-closed: entry must exist and be strictly kind == "totp".
    let stored = protected_value(&entries, clean_key, true)?;

    // Fail-closed: entry must have a stored origin binding matching `expected_origin`.
    let origins = health::load_origins(profile_dir)?;
    let binding = origins
        .bindings
        .get(clean_key)
        .ok_or_else(|| "TOTP 항목에 연결된 오리진이 없습니다.".to_owned())?;
    let bound_canonical = health::canonicalize_binding_origin(&binding.origin)?;
    if bound_canonical != canonical_expected {
        return Err("TOTP 항목의 연결 오리진이 요청 오리진과 일치하지 않습니다.".into());
    }

    let secret = unlock_with_dek(clean_key, stored, dek.as_ref())?;
    drop(dek);
    let (mut code, expires_at) = totp::code(&secret.0, now_unix_secs)?;
    drop(secret);

    let code_valid = expires_at > now_unix_secs
        && (code.len() == 6 || code.len() == 8)
        && code.bytes().all(|b| b.is_ascii_digit());
    if !code_valid {
        // SAFETY: overwriting bytes with 0 leaves valid UTF-8 NULs before drop.
        let code_bytes = unsafe { code.as_mut_vec() };
        wipe(code_bytes);
        return Err("유효한 실시간 TOTP 인증 코드를 생성하지 못했습니다.".into());
    }

    let utf16le: Vec<u8> = code.encode_utf16().flat_map(u16::to_le_bytes).collect();
    // SAFETY: overwriting all bytes with 0 leaves valid UTF-8 NULs before deallocation.
    let code_bytes = unsafe { code.as_mut_vec() };
    wipe(code_bytes);
    Ok(Secret(utf16le))
}

/// Fail-closed host autofill checkout for TOTP codes supporting both standalone TOTP entries
/// and companion `"{entry_name} (TOTP)"` entries while always enforcing canonical origin match.
pub fn checkout_live_totp_for_host(
    profile_dir: &Path,
    entry_name: &str,
    expected_origin: &str,
    now_unix_secs: u64,
) -> Result<Secret, String> {
    let canonical_expected = health::canonicalize_binding_origin(expected_origin)?;
    let clean_key = name(entry_name)?;
    let key = profile_lock_key(profile_dir);
    let busy_arc = profile_busy_mutex(&key);
    let _busy = busy_arc
        .try_lock()
        .map_err(|_| "다른 Vault 작업이 끝난 뒤 다시 시도해 주세요.")?;

    let envelope = load_lock_envelope(profile_dir)?;
    let dek = match &envelope {
        Some(env) => Some(checkout_profile_dek(profile_dir, env, Instant::now())?),
        None => None,
    };

    let path = profile_dir.join(super::DATA_DIR_NAME).join(VAULT_FILE);
    let entries = read_entries(&path)?;
    let origins = health::load_origins(profile_dir)?;

    let companion = format!("{clean_key} (TOTP)");
    let (totp_key, effective_binding) =
        if entries.get(clean_key).is_some_and(|v| v.starts_with(TOTP_PREFIX)) {
            (clean_key, origins.bindings.get(clean_key))
        } else if entries
            .get(&companion)
            .is_some_and(|v| v.starts_with(TOTP_PREFIX))
        {
            if let (Some(base_b), Some(comp_b)) = (
                origins.bindings.get(clean_key),
                origins.bindings.get(&companion),
            ) {
                let base_canon = health::canonicalize_binding_origin(&base_b.origin)?;
                let comp_canon = health::canonicalize_binding_origin(&comp_b.origin)?;
                if base_canon != comp_canon {
                    return Err(
                        "동반 TOTP 항목의 연결 오리진이 기본 항목과 일치하지 않습니다.".into(),
                    );
                }
            }
            let binding = origins
                .bindings
                .get(&companion)
                .or_else(|| origins.bindings.get(clean_key));
            (companion.as_str(), binding)
        } else {
            return Err("연결된 TOTP 항목을 찾을 수 없습니다.".into());
        };

    let binding =
        effective_binding.ok_or_else(|| "TOTP 항목에 연결된 오리진이 없습니다.".to_owned())?;
    let bound_canonical = health::canonicalize_binding_origin(&binding.origin)?;
    if bound_canonical != canonical_expected {
        return Err("TOTP 항목의 연결 오리진이 요청 오리진과 일치하지 않습니다.".into());
    }

    let stored = protected_value(&entries, totp_key, true)?;
    let secret = unlock_with_dek(totp_key, stored, dek.as_ref())?;
    drop(dek);
    let (mut code, expires_at) = totp::code(&secret.0, now_unix_secs)?;
    drop(secret);

    let code_valid = expires_at > now_unix_secs
        && (code.len() == 6 || code.len() == 8)
        && code.bytes().all(|b| b.is_ascii_digit());
    if !code_valid {
        // SAFETY: overwriting bytes with 0 leaves valid UTF-8 NULs before drop.
        let code_bytes = unsafe { code.as_mut_vec() };
        wipe(code_bytes);
        return Err("유효한 실시간 TOTP 인증 코드를 생성하지 못했습니다.".into());
    }

    let utf16le: Vec<u8> = code.encode_utf16().flat_map(u16::to_le_bytes).collect();
    // SAFETY: overwriting all bytes with 0 leaves valid UTF-8 NULs before deallocation.
    let code_bytes = unsafe { code.as_mut_vec() };
    wipe(code_bytes);
    Ok(Secret(utf16le))
}

fn handle_passkey_request(
    profile_dir: &Path,
    request: PasskeyRequest,
    reacquire_dek: &dyn Fn() -> Result<Option<lock::VaultDek>, String>,
) -> Result<Value, String> {
    let _dek = reacquire_dek()?;
    match request {
        PasskeyRequest::ListPasskeys {} => {
            let catalog = passkey::load_passkeys(profile_dir)?;
            Ok(json!({
                "ok": true,
                "passkeys": catalog.entries,
            }))
        }
        PasskeyRequest::RegisterPasskeyMeta {
            rp_id,
            origin,
            credential_id_b64url,
            user_display_name,
        } => {
            let now_unix = unix_now_secs()?;
            let (meta, catalog) = passkey::register_passkey_meta(
                profile_dir,
                &rp_id,
                &origin,
                &credential_id_b64url,
                &user_display_name,
                now_unix,
            )?;
            Ok(json!({
                "ok": true,
                "passkey": meta,
                "passkeys": catalog.entries,
            }))
        }
        PasskeyRequest::DeletePasskeyMeta { id } => {
            let (deleted, catalog) = passkey::delete_passkey_meta(profile_dir, &id)?;
            Ok(json!({
                "ok": true,
                "deleted": deleted,
                "passkeys": catalog.entries,
            }))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn persist_merged_sync_snapshot(
    vault_path: &Path,
    profile_dir: &Path,
    original_entries: &Entries,
    new_entries: &Entries,
    original_origins: &health::VaultOriginsStore,
    new_origins: &health::VaultOriginsStore,
    original_passkeys: &passkey::PasskeyCatalog,
    new_passkeys: &passkey::PasskeyCatalog,
) -> Result<(), String> {
    persist_restored_backup(
        vault_path,
        profile_dir,
        original_entries,
        new_entries,
        original_origins,
        new_origins,
        save,
        health::save_origins,
    )?;

    if new_passkeys != original_passkeys {
        if let Err(pk_err) = passkey::save_passkeys(profile_dir, new_passkeys) {
            let _ = persist_restored_backup(
                vault_path,
                profile_dir,
                new_entries,
                original_entries,
                new_origins,
                original_origins,
                save,
                health::save_origins,
            );
            return Err(pk_err);
        }
    }
    Ok(())
}

fn wire_to_sync_env(
    wire: &crate::device_service::vault_sync_client::VaultSyncEnvelopeWire,
) -> sync_crypto::VaultSyncEnvelope {
    sync_crypto::VaultSyncEnvelope {
        magic_b64: wire.magic_b64.clone(),
        account_id: wire.account_id.clone(),
        object_id: wire.object_id.clone(),
        version: wire.version,
        salt_b64: wire.salt_b64.clone(),
        nonce_b64: wire.nonce_b64.clone(),
        ciphertext_b64: wire.ciphertext_b64.clone(),
    }
}

fn sync_env_to_wire(
    env: sync_crypto::VaultSyncEnvelope,
) -> crate::device_service::vault_sync_client::VaultSyncEnvelopeWire {
    crate::device_service::vault_sync_client::VaultSyncEnvelopeWire {
        magic_b64: env.magic_b64,
        account_id: env.account_id,
        object_id: env.object_id,
        version: env.version,
        salt_b64: env.salt_b64,
        nonce_b64: env.nonce_b64,
        ciphertext_b64: env.ciphertext_b64,
    }
}

fn handle_sync_request(
    profile_dir: &Path,
    vault_path: &Path,
    request: SyncRequest,
    reacquire_dek: &dyn Fn() -> Result<Option<lock::VaultDek>, String>,
) -> Result<Value, String> {
    let dek = reacquire_dek()?.ok_or_else(|| {
        "E2EE Vault 동기화를 사용하려면 먼저 Vault 마스터 잠금을 설정하고 잠금을 해제해야 합니다."
            .to_owned()
    })?;
    let now_unix = unix_now_secs()?;

    match request {
        SyncRequest::ExportSyncEnvelope {
            account_id,
            object_id,
            version,
        } => {
            let persisted =
                sync_crypto::get_last_sync_version(profile_dir, &account_id, &object_id)?;
            let target_version = match version {
                Some(v) => {
                    if v < 1 || v < persisted {
                        return Err("동기화 버전이 기존 버전보다 작거나 올바르지 않습니다.".into());
                    }
                    v
                }
                None => persisted
                    .checked_add(1)
                    .ok_or_else(|| "동기화 버전 번호가 허용 범위를 초과했습니다.".to_owned())?,
            };

            let entries = read_entries(vault_path)?;
            let origins = health::load_origins(profile_dir)?;
            let passkeys = passkey::load_passkeys(profile_dir)?;
            let snapshot = sync_crypto::export_sync_snapshot(
                &entries,
                &origins,
                &passkeys.entries,
                Some(&dek),
                now_unix,
            )?;
            let entry_count = snapshot.entries.len();
            let passkey_count = snapshot.passkeys.len();

            let envelope = sync_crypto::seal_sync_envelope(
                &dek,
                &account_id,
                &object_id,
                target_version,
                &snapshot,
            )
            .map_err(|e| e.to_string())?;
            drop(snapshot);
            drop(dek);

            sync_crypto::set_last_sync_version(
                profile_dir,
                &account_id,
                &object_id,
                target_version,
            )?;

            Ok(json!({
                "ok": true,
                "envelope": envelope,
                "version": target_version,
                "entryCount": entry_count,
                "passkeyCount": passkey_count,
            }))
        }
        SyncRequest::ImportSyncEnvelope {
            account_id,
            object_id,
            min_version,
            envelope,
        } => {
            let persisted =
                sync_crypto::get_last_sync_version(profile_dir, &account_id, &object_id)?;
            let effective_min = persisted.max(min_version.unwrap_or(1)).max(1);
            let remote_snapshot = sync_crypto::open_sync_envelope(
                &dek,
                &account_id,
                &object_id,
                effective_min,
                &envelope,
            )
            .map_err(|e| e.to_string())?;

            let original_entries = read_entries(vault_path)?;
            let original_origins = health::load_origins(profile_dir)?;
            let original_passkeys = passkey::load_passkeys(profile_dir)?;

            let local_snapshot = sync_crypto::export_sync_snapshot(
                &original_entries,
                &original_origins,
                &original_passkeys.entries,
                Some(&dek),
                now_unix,
            )?;
            let report = sync_crypto::merge_vault_snapshots(&local_snapshot, &remote_snapshot);
            drop(local_snapshot);
            drop(remote_snapshot);

            let (new_entries, new_origins, merged_passkeys) =
                sync_crypto::apply_merged_snapshot(&report.merged, Some(&dek))?;
            drop(dek);

            let new_passkeys = passkey::PasskeyCatalog {
                version: passkey::PASSKEYS_SCHEMA_VERSION,
                entries: merged_passkeys,
            };

            persist_merged_sync_snapshot(
                vault_path,
                profile_dir,
                &original_entries,
                &new_entries,
                &original_origins,
                &new_origins,
                &original_passkeys,
                &new_passkeys,
            )?;

            sync_crypto::set_last_sync_version(
                profile_dir,
                &account_id,
                &object_id,
                envelope.version,
            )?;

            let mut result = listing(&new_entries, false);
            result["added"] = json!(report.added);
            result["updated"] = json!(report.updated);
            result["conflictsPreserved"] = json!(report.conflicts_preserved);
            result["tombstonesApplied"] = json!(report.tombstones_applied);
            result["version"] = json!(envelope.version);
            Ok(result)
        }
        SyncRequest::ExportWorkspaceSyncEnvelope {
            account_id,
            object_id,
            version,
            extension_origin,
        } => {
            let obj_id = object_id
                .as_deref()
                .unwrap_or(sync_crypto::DEFAULT_WORKSPACE_SYNC_OBJECT_ID)
                .to_owned();
            let ext_origin = resolve_workspace_extension_origin(extension_origin.as_deref())?;
            let persisted =
                sync_crypto::get_last_sync_version(profile_dir, &account_id, &obj_id)?;
            let target_version = match version {
                Some(v) => {
                    if v < 1 || v < persisted {
                        return Err("동기화 버전이 기존 버전보다 작거나 올바르지 않습니다.".into());
                    }
                    v
                }
                None => persisted
                    .checked_add(1)
                    .ok_or_else(|| "동기화 버전 번호가 허용 범위를 초과했습니다.".to_owned())?,
            };
            let ws_file = crate::workspace_sessions::read_sessions_file(profile_dir, &ext_origin)?;
            let session_count = ws_file.sessions.len();
            let envelope = sync_crypto::seal_workspace_sync_envelope(
                &dek,
                &account_id,
                &obj_id,
                target_version,
                &ws_file,
                &ext_origin,
            )
            .map_err(|e| e.to_string())?;
            drop(dek);
            sync_crypto::set_last_sync_version(profile_dir, &account_id, &obj_id, target_version)?;
            Ok(json!({
                "ok": true,
                "objectId": obj_id,
                "envelope": envelope,
                "version": target_version,
                "sessionCount": session_count,
            }))
        }
        SyncRequest::ImportWorkspaceSyncEnvelope {
            account_id,
            object_id,
            min_version,
            extension_origin,
            envelope,
        } => {
            let obj_id = object_id
                .as_deref()
                .unwrap_or(sync_crypto::DEFAULT_WORKSPACE_SYNC_OBJECT_ID)
                .to_owned();
            let ext_origin = resolve_workspace_extension_origin(extension_origin.as_deref())?;
            let persisted =
                sync_crypto::get_last_sync_version(profile_dir, &account_id, &obj_id)?;
            let effective_min = persisted.max(min_version.unwrap_or(1)).max(1);
            let remote_ws = sync_crypto::open_workspace_sync_envelope(
                &dek,
                &account_id,
                &obj_id,
                effective_min,
                &envelope,
                &ext_origin,
            )
            .map_err(|e| e.to_string())?;
            drop(dek);
            let local_ws = crate::workspace_sessions::read_sessions_file(profile_dir, &ext_origin)?;
            let report = sync_crypto::merge_workspace_sessions(&local_ws, &remote_ws);
            crate::workspace_sessions::write_sessions_file(profile_dir, &report.merged, &ext_origin)?;
            sync_crypto::set_last_sync_version(profile_dir, &account_id, &obj_id, envelope.version)?;
            Ok(json!({
                "ok": true,
                "objectId": obj_id,
                "version": envelope.version,
                "added": report.added,
                "updated": report.updated,
                "totalSessions": report.merged.sessions.len(),
            }))
        }
    }
}

#[allow(clippy::enum_variant_names)]
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum VaultServerSyncAction {
    SyncVaultStatus {
        #[serde(default)]
        object_id: Option<String>,
    },
    SyncVaultNow {
        #[serde(default)]
        object_id: Option<String>,
    },
    SyncVaultPull {
        #[serde(default)]
        object_id: Option<String>,
    },
    SyncWorkspaceNow {
        #[serde(default)]
        object_id: Option<String>,
        #[serde(default)]
        extension_origin: Option<String>,
    },
    SyncWorkspacePull {
        #[serde(default)]
        object_id: Option<String>,
        #[serde(default)]
        extension_origin: Option<String>,
    },
}

pub(crate) const DEFAULT_SYNC_OBJECT_ID: &str = "vault-primary";

#[cfg(windows)]
fn wipe_utf8_string(secret: &mut String) {
    identity::sealed_store::wipe_string(secret);
}

fn validate_server_sync_object_id(raw: Option<&str>) -> Result<String, String> {
    let candidate = raw.unwrap_or(DEFAULT_SYNC_OBJECT_ID).trim();
    if !crate::device_service::vault_sync_client::valid_sync_object_id(candidate) {
        return Err("동기화 object_id 형식이 올바르지 않습니다.".into());
    }
    Ok(candidate.to_owned())
}

fn try_unlocked_dek_generation_id(profile_dir: &Path, now: Instant) -> Option<String> {
    let envelope = load_lock_envelope(profile_dir).ok().flatten()?;
    let dek = checkout_profile_dek(profile_dir, &envelope, now).ok()?;
    let id = sync_crypto::dek_key_generation_id(&dek);
    drop(dek);
    Some(id)
}

fn handle_server_sync_action(
    profile_dir: &Path,
    action: VaultServerSyncAction,
    now: Instant,
) -> Result<Value, String> {
    #[cfg(windows)]
    {
        match action {
            VaultServerSyncAction::SyncVaultStatus { object_id } => {
                let obj_id = validate_server_sync_object_id(object_id.as_deref())?;
                let has_master_lock = load_lock_envelope(profile_dir)?.is_some();
                let key_gen_id = try_unlocked_dek_generation_id(profile_dir, now);
                let ws_obj_id = sync_crypto::DEFAULT_WORKSPACE_SYNC_OBJECT_ID;
                match crate::device_service::credential::first_saved_device_client_params(profile_dir) {
                    Ok((endpoint, account_id, mut token)) => {
                        wipe_utf8_string(&mut token);
                        let last_version =
                            sync_crypto::get_last_sync_version(profile_dir, &account_id, &obj_id)?;
                        let ws_last_version =
                            sync_crypto::get_last_sync_version(profile_dir, &account_id, ws_obj_id)?;
                        Ok(json!({
                            "ok": true,
                            "objectId": obj_id,
                            "enrolled": true,
                            "masterLockEnabled": has_master_lock,
                            "accountId": account_id,
                            "endpoint": endpoint,
                            "lastVersion": last_version,
                            "keyGenerationId": key_gen_id,
                            "workspaceObjectId": ws_obj_id,
                            "workspaceLastVersion": ws_last_version,
                            "requiresSharedDek": true,
                            "dekRecoveryGuidance": "새 PC나 새 프로필은 독립 DEK를 생성하므로 서버 계정 복구만으로 기존 Vault 봉투를 복호화할 수 없습니다. .naruvault 암호화 백업으로 복원하거나 아래 '기기 간 키(DEK) 안전 이전'으로 동일 키를 이관해 주세요.",
                        }))
                    }
                    Err(_) => Ok(json!({
                        "ok": true,
                        "objectId": obj_id,
                        "enrolled": false,
                        "masterLockEnabled": has_master_lock,
                        "lastVersion": 0,
                        "keyGenerationId": key_gen_id,
                        "workspaceObjectId": ws_obj_id,
                        "workspaceLastVersion": 0,
                        "requiresSharedDek": true,
                        "dekRecoveryGuidance": "새 PC나 새 프로필은 독립 DEK를 생성하므로 서버 계정 복구만으로 기존 Vault 봉투를 복호화할 수 없습니다. .naruvault 암호화 백업으로 복원하거나 아래 '기기 간 키(DEK) 안전 이전'으로 동일 키를 이관해 주세요.",
                    })),
                }
            }
            VaultServerSyncAction::SyncVaultNow { object_id } => {
                let obj_id = validate_server_sync_object_id(object_id.as_deref())?;
                let (endpoint, account_id, mut token) =
                    crate::device_service::credential::first_saved_device_client_params(profile_dir)?;
                let client_res =
                    crate::device_service::vault_sync_client::VaultSyncClient::new(
                        &endpoint,
                        &account_id,
                        &token,
                    );
                wipe_utf8_string(&mut token);
                let client = client_res.map_err(|err| err.into_redacted_string())?;
                sync_vault_now_with_transport(profile_dir, &account_id, &obj_id, &client, now)
            }
            VaultServerSyncAction::SyncVaultPull { object_id } => {
                let obj_id = validate_server_sync_object_id(object_id.as_deref())?;
                let (endpoint, account_id, mut token) =
                    crate::device_service::credential::first_saved_device_client_params(profile_dir)?;
                let client_res =
                    crate::device_service::vault_sync_client::VaultSyncClient::new(
                        &endpoint,
                        &account_id,
                        &token,
                    );
                wipe_utf8_string(&mut token);
                let client = client_res.map_err(|err| err.into_redacted_string())?;
                sync_vault_pull_with_transport(profile_dir, &account_id, &obj_id, &client, now)
            }
            VaultServerSyncAction::SyncWorkspaceNow {
                object_id,
                extension_origin,
            } => {
                let obj_id = validate_server_sync_object_id(
                    Some(object_id.as_deref().unwrap_or(sync_crypto::DEFAULT_WORKSPACE_SYNC_OBJECT_ID)),
                )?;
                let ext_origin = resolve_workspace_extension_origin(extension_origin.as_deref())?;
                let (endpoint, account_id, mut token) =
                    crate::device_service::credential::first_saved_device_client_params(profile_dir)?;
                let client_res =
                    crate::device_service::vault_sync_client::VaultSyncClient::new(
                        &endpoint,
                        &account_id,
                        &token,
                    );
                wipe_utf8_string(&mut token);
                let client = client_res.map_err(|err| err.into_redacted_string())?;
                sync_workspace_now_with_transport(
                    profile_dir,
                    &account_id,
                    &obj_id,
                    &ext_origin,
                    &client,
                    now,
                )
            }
            VaultServerSyncAction::SyncWorkspacePull {
                object_id,
                extension_origin,
            } => {
                let obj_id = validate_server_sync_object_id(
                    Some(object_id.as_deref().unwrap_or(sync_crypto::DEFAULT_WORKSPACE_SYNC_OBJECT_ID)),
                )?;
                let ext_origin = resolve_workspace_extension_origin(extension_origin.as_deref())?;
                let (endpoint, account_id, mut token) =
                    crate::device_service::credential::first_saved_device_client_params(profile_dir)?;
                let client_res =
                    crate::device_service::vault_sync_client::VaultSyncClient::new(
                        &endpoint,
                        &account_id,
                        &token,
                    );
                wipe_utf8_string(&mut token);
                let client = client_res.map_err(|err| err.into_redacted_string())?;
                sync_workspace_pull_with_transport(
                    profile_dir,
                    &account_id,
                    &obj_id,
                    &ext_origin,
                    &client,
                    now,
                )
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (profile_dir, action, now);
        Err("서버 E2EE Vault 동기화는 Windows에서만 사용할 수 있습니다.".into())
    }
}

#[allow(clippy::enum_variant_names)]
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum WebAuthnVaultRequest {
    WebauthnStatus {},
    WebauthnMakeCredential {
        rp_id: String,
        rp_name: String,
        origin: String,
        challenge_b64url: String,
        user_id_b64url: String,
        user_name: String,
        user_display_name: String,
        #[serde(default)]
        exclude_credential_ids_b64url: Vec<String>,
        #[serde(default)]
        require_resident_key: bool,
        #[serde(default)]
        authenticator_attachment: webauthn_win::AuthenticatorAttachment,
        #[serde(default)]
        timeout_ms: Option<u32>,
    },
    WebauthnGetAssertion {
        rp_id: String,
        origin: String,
        challenge_b64url: String,
        #[serde(default)]
        allow_credential_ids_b64url: Vec<String>,
        #[serde(default)]
        authenticator_attachment: webauthn_win::AuthenticatorAttachment,
        #[serde(default)]
        timeout_ms: Option<u32>,
    },
}

fn handle_webauthn_vault_request(
    profile_dir: &Path,
    owner_hwnd: isize,
    bridge: &dyn webauthn_win::WebAuthnBridge,
    reacquire_dek: &dyn Fn() -> Result<Option<lock::VaultDek>, String>,
    req: WebAuthnVaultRequest,
) -> Result<Value, String> {
    match req {
        WebAuthnVaultRequest::WebauthnStatus {} => Ok(json!({
            "ok": true,
            "available": bridge.is_available(),
            "apiVersion": bridge.api_version(),
        })),
        WebAuthnVaultRequest::WebauthnMakeCredential {
            rp_id,
            rp_name,
            origin,
            challenge_b64url,
            user_id_b64url,
            user_name,
            user_display_name,
            exclude_credential_ids_b64url,
            require_resident_key,
            authenticator_attachment,
            timeout_ms,
        } => {
            let make_req = webauthn_win::MakeCredentialRequest {
                rp_id,
                rp_name,
                origin,
                challenge_b64url,
                user_id_b64url,
                user_name,
                user_display_name,
                exclude_credential_ids_b64url,
                require_resident_key,
                authenticator_attachment,
                timeout_ms,
                is_off_the_record: false,
            };
            let prepared =
                webauthn_win::prepare_make_credential(&make_req).map_err(|e| e.to_string())?;
            let existing = passkey::load_passkeys(profile_dir)?;
            if existing.entries.len() >= passkey::MAX_PASSKEY_ENTRIES {
                return Err("패스키 메타데이터 최대 저장 개수(256개)에 도달했습니다.".into());
            }
            let result = bridge
                .make_credential(owner_hwnd, &prepared)
                .map_err(|e| e.to_string())?;
            let _ = passkey::validate_credential_id_b64url(&result.credential_id_b64url)?;
            // Re-verify unlock state AFTER the blocking Windows Security prompt before persisting.
            let _ = reacquire_dek()?;
            let now_unix = unix_now_secs()?;
            let (meta, catalog) = passkey::register_passkey_meta(
                profile_dir,
                &prepared.rp_id,
                &prepared.origin,
                &result.credential_id_b64url,
                &prepared.user_display_name,
                now_unix,
            )?;
            Ok(json!({
                "ok": true,
                "result": result,
                "passkey": meta,
                "passkeys": catalog.entries,
            }))
        }
        WebAuthnVaultRequest::WebauthnGetAssertion {
            rp_id,
            origin,
            challenge_b64url,
            allow_credential_ids_b64url,
            authenticator_attachment,
            timeout_ms,
        } => {
            let assert_req = webauthn_win::GetAssertionRequest {
                rp_id,
                origin,
                challenge_b64url,
                allow_credential_ids_b64url,
                authenticator_attachment,
                timeout_ms,
                is_off_the_record: false,
            };
            let result =
                webauthn_win::get_assertion_with_bridge(bridge, owner_hwnd, &assert_req)
                    .map_err(|e| e.to_string())?;
            let _ = reacquire_dek()?;
            Ok(json!({
                "ok": true,
                "result": result,
            }))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_portability_request<ImportPickerFn>(
    profile_dir: &Path,
    key: &Path,
    vault_path: &Path,
    request: PortabilityRequest,
    now: Instant,
    reacquire_dek: &dyn Fn() -> Result<Option<lock::VaultDek>, String>,
    import_picker: ImportPickerFn,
    modal_elapsed: &std::cell::Cell<std::time::Duration>,
) -> Result<Value, String>
where
    ImportPickerFn: FnOnce(importers::ImportFormat) -> Result<Option<PathBuf>, String>,
{
    match request {
        PortabilityRequest::ListOrigins {} => {
            let _dek = reacquire_dek()?;
            let store = health::load_origins(profile_dir)?;
            Ok(json!({ "ok": true, "bindings": store.bindings }))
        }
        PortabilityRequest::AuditHealth {} => {
            let dek = reacquire_dek()?;
            let entries = read_entries(vault_path)?;
            let origins = health::load_origins(profile_dir)?;
            let report = health::audit_vault_health(&entries, &origins, dek.as_ref())?;
            Ok(json!({ "ok": true, "report": report }))
        }
        PortabilityRequest::BindOrigin {
            name: entry_name,
            origin,
            username_label,
        } => {
            let _dek = reacquire_dek()?;
            let entries = read_entries(vault_path)?;
            let now_unix = unix_now_secs()?;
            let store = health::bind_origin(
                profile_dir,
                &entries,
                &entry_name,
                &origin,
                username_label.as_deref(),
                now_unix,
            )?;
            Ok(json!({ "ok": true, "bindings": store.bindings }))
        }
        PortabilityRequest::UnbindOrigin { name: entry_name } => {
            let _dek = reacquire_dek()?;
            let now_unix = unix_now_secs()?;
            let store = health::unbind_origin_with_timestamp(profile_dir, &entry_name, now_unix)?;
            Ok(json!({ "ok": true, "bindings": store.bindings }))
        }
        PortabilityRequest::PreviewImport { format } => {
            let _preflight_dek = reacquire_dek()?;
            let start_epoch = capture_lock_epoch(key);
            let ui_started = Instant::now();
            let chosen = import_picker(format)?;
            modal_elapsed.set(modal_elapsed.get() + ui_started.elapsed());
            let Some(import_path) = chosen else {
                return Ok(json!({ "ok": true, "cancelled": true }));
            };
            let _dek = reacquire_dek()?;
            if capture_lock_epoch(key) != start_epoch {
                return Err("Vault 잠금 상태가 변경되어 가져오기를 중단했습니다.".into());
            }
            let raw_secret = importers::read_import_file_bounded(&import_path)?;
            let entries = read_entries(vault_path)?;
            let origins = health::load_origins(profile_dir)?;
            let effective_now = now + modal_elapsed.get();
            let (preview, batch) = importers::parse_and_stage_import(
                raw_secret.as_bytes(),
                format,
                &entries,
                &origins,
                start_epoch,
                effective_now,
            )?;
            drop(raw_secret);
            let mut staged = PROFILE_STAGED_IMPORTS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            staged.insert(key.to_path_buf(), batch);
            Ok(json!({
                "ok": true,
                "cancelled": false,
                "preview": preview,
            }))
        }
        PortabilityRequest::CommitImport { import_token } => {
            let batch = {
                let mut staged = PROFILE_STAGED_IMPORTS
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                staged.remove(key)
            };
            let Some(batch) = batch else {
                return Err("준비된 가져오기 항목이 없습니다. 먼저 파일을 선택해 미리보기를 진행해 주세요.".into());
            };
            let dek = reacquire_dek()?;
            let current_epoch = capture_lock_epoch(key);
            if current_epoch != batch.lock_epoch
                || batch.is_expired(now)
                || !ct_eq_str(import_token.trim(), &batch.token)
            {
                drop(dek);
                drop(batch);
                return Err("가져오기 토큰이 만료되었거나 Vault 잠금 상태가 변경되었습니다.".into());
            }
            let now_unix = unix_now_secs()?;
            let (entries, outcome) = commit_staged_import_persisted(
                vault_path,
                profile_dir,
                batch,
                dek.as_ref(),
                now_unix,
                save,
                health::save_origins,
            )?;
            drop(dek);
            let mut result = listing(&entries, false);
            result["outcome"] = json!(outcome);
            Ok(result)
        }
    }
}

fn commit_staged_import_persisted<SaveEntries, SaveOrigins>(
    vault_path: &Path,
    profile_dir: &Path,
    batch: importers::StagedImportBatch,
    dek: Option<&lock::VaultDek>,
    now_unix: u64,
    mut save_entries: SaveEntries,
    save_origins: SaveOrigins,
) -> Result<(Entries, importers::ImportCommitOutcome), String>
where
    SaveEntries: FnMut(&Path, &Entries) -> Result<(), String>,
    SaveOrigins: FnOnce(&Path, &health::VaultOriginsStore) -> Result<(), String>,
{
    let mut entries = read_entries(vault_path)?;
    let original_entries = entries.clone();
    let mut origins = health::load_origins(profile_dir)?;
    let original_origins = origins.clone();
    let outcome =
        importers::commit_staged_import(batch, &mut entries, &mut origins, dek, now_unix)?;
    let entries_changed = entries != original_entries;
    let origins_changed = origins != original_origins;
    if entries_changed {
        save_entries(vault_path, &entries)?;
    }
    if origins_changed {
        if let Err(origin_err) = save_origins(profile_dir, &origins) {
            if entries_changed {
                if let Err(rollback_err) = save_entries(vault_path, &original_entries) {
                    return Err(format!(
                        "{origin_err} (Vault 항목 롤백도 실패했습니다: {rollback_err})"
                    ));
                }
            }
            return Err(origin_err);
        }
    }
    Ok((entries, outcome))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn persist_restored_backup<SaveEntries, SaveOrigins>(
    vault_path: &Path,
    profile_dir: &Path,
    original_entries: &Entries,
    entries: &Entries,
    original_origins: &health::VaultOriginsStore,
    origins: &health::VaultOriginsStore,
    mut save_entries: SaveEntries,
    save_origins: SaveOrigins,
) -> Result<(), String>
where
    SaveEntries: FnMut(&Path, &Entries) -> Result<(), String>,
    SaveOrigins: FnOnce(&Path, &health::VaultOriginsStore) -> Result<(), String>,
{
    let entries_changed = entries != original_entries;
    let origins_changed = origins != original_origins;
    if entries_changed {
        save_entries(vault_path, entries)?;
    }
    if origins_changed {
        if let Err(origin_err) = save_origins(profile_dir, origins) {
            if entries_changed {
                if let Err(rollback_err) = save_entries(vault_path, original_entries) {
                    return Err(format!(
                        "{origin_err} (Vault 항목 롤백도 실패했습니다: {rollback_err})"
                    ));
                }
            }
            return Err(origin_err);
        }
    }
    Ok(())
}

fn set_profile_auto_lock_timeout_with_busy_held(
    profile_dir: &Path,
    key: &Path,
    idle_secs: u64,
    now: Instant,
) -> Result<Value, String> {
    let _ = lock::validate_auto_lock_idle_secs(idle_secs).map_err(|e| e.to_string())?;
    let envelope = load_lock_envelope(profile_dir)?;

    if let Some(env) = envelope {
        let expected_epoch = {
            let mut locks = PROFILE_LOCKS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mgr = locks.entry(key.to_path_buf()).or_default();
            mgr.restore_backoff_from_envelope(&env, now);
            let _ = mgr.ensure_unlocked(now).map_err(|e| e.to_string())?;
            mgr.lock_epoch()
        };

        // Hold `profile_envelope_mutex` continuously across disk read -> lock_epoch validation ->
        // save -> final in-memory commit (rolling back disk if `lock_profile_now()` intervened).
        // `PROFILE_LOCKS` is never acquired across disk I/O and never acquires `PROFILE_ENVELOPE_LOCKS`.
        let env_arc = profile_envelope_mutex(key);
        let _env_guard = env_arc
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let prev_env = load_lock_envelope(profile_dir)?
            .ok_or_else(|| lock::VaultLockError::Uninitialized.to_string())?;
        if capture_lock_epoch(key) != expected_epoch {
            return Err(lock::VaultLockError::Locked.to_string());
        }
        let mut disk_env = prev_env.clone();
        disk_env.auto_lock_idle_secs = Some(idle_secs);
        save_lock_envelope(profile_dir, &disk_env)?;

        let mut locks = PROFILE_LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mgr = locks.entry(key.to_path_buf()).or_default();
        if mgr.lock_epoch() != expected_epoch {
            drop(locks);
            let _ = save_lock_envelope(profile_dir, &prev_env);
            return Err(lock::VaultLockError::Locked.to_string());
        }
        mgr.set_idle_timeout_secs(idle_secs)
            .map_err(|e| e.to_string())?;
        mgr.touch_activity(now);
    } else {
        let mut locks = PROFILE_LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mgr = locks.entry(key.to_path_buf()).or_default();
        mgr.set_idle_timeout_secs(idle_secs)
            .map_err(|e| e.to_string())?;
    }

    Ok(json!({
        "ok": true,
        "lock": lock_status_snapshot(profile_dir, now)?,
    }))
}

fn clear_staged_import_for(key: &Path) {
    let mut staged = PROFILE_STAGED_IMPORTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _ = staged.remove(key);
}

fn handle_lock_modal_request(
    profile_dir: &Path,
    key: &Path,
    request: LockRequest,
    now: Instant,
    lock_ui: &mut LockUiCallbacks<'_>,
    hello_auth: &dyn windows_hello::HelloAuthenticator,
) -> Result<Value, String> {
    let mut modal_elapsed = std::time::Duration::ZERO;
    let mut prompt_timed = |title: &str, label: &str, accept: &str| -> Result<Option<Secret>, String> {
        let started = Instant::now();
        let out = (lock_ui.prompt)(title, label, accept);
        modal_elapsed += started.elapsed();
        out
    };

    match request {
        LockRequest::EnrollLock {} => {
            clear_staged_import_for(key);
            if load_lock_envelope(profile_dir)?.is_some() {
                return Err("이 프로필에는 이미 Vault 마스터 잠금이 설정되어 있습니다.".into());
            }
            let start_epoch = capture_lock_epoch(key);
            let Some(first) = prompt_timed(
                "나루 Vault 마스터 잠금 설정",
                "새 마스터 암호 (12자 이상)",
                "다음",
            )?
            else {
                return Ok(json!({
                    "ok": true,
                    "cancelled": true,
                    "recoveryKeyShownNatively": false,
                    "lock": lock_status_snapshot(profile_dir, now + modal_elapsed)?,
                }));
            };
            lock::validate_master_password(&first).map_err(|e| e.to_string())?;
            let Some(second) = prompt_timed(
                "나루 Vault 마스터 잠금 확인",
                "같은 마스터 암호를 한 번 더 입력하세요",
                "설정",
            )?
            else {
                return Ok(json!({
                    "ok": true,
                    "cancelled": true,
                    "recoveryKeyShownNatively": false,
                    "lock": lock_status_snapshot(profile_dir, now + modal_elapsed)?,
                }));
            };
            if !secrets_equal(&first, &second) {
                return Err("두 번 입력한 마스터 암호가 일치하지 않습니다.".into());
            }
            drop(second);

            let recovery_key = enroll_profile_lock_with_busy_held(
                profile_dir,
                key,
                &first,
                false,
                now + modal_elapsed,
                Some(start_epoch),
            )?;
            drop(first);

            let show_started = Instant::now();
            let show_result = (lock_ui.show_recovery_key)(&recovery_key);
            modal_elapsed += show_started.elapsed();
            drop(recovery_key);
            show_result?;

            Ok(json!({
                "ok": true,
                "cancelled": false,
                "recoveryKeyShownNatively": true,
                "lock": lock_status_snapshot(profile_dir, now + modal_elapsed)?,
            }))
        }
        LockRequest::UnlockPassword {} => {
            let start_epoch = preflight_unlock_or_reset(profile_dir, key, now)?;
            let Some(secret) = prompt_timed(
                "나루 Vault 잠금 해제",
                "마스터 암호를 입력하세요",
                "해제",
            )?
            else {
                return Ok(json!({
                    "ok": true,
                    "cancelled": true,
                    "lock": lock_status_snapshot(profile_dir, now + modal_elapsed)?,
                }));
            };
            unlock_profile_with_password_at_epoch(
                profile_dir,
                &secret,
                now + modal_elapsed,
                Some(start_epoch),
            )
            .map_err(|e| e.to_string())?;
            Ok(json!({
                "ok": true,
                "cancelled": false,
                "lock": lock_status_snapshot(profile_dir, now + modal_elapsed)?,
            }))
        }
        LockRequest::UnlockRecovery {} => {
            let start_epoch = preflight_unlock_or_reset(profile_dir, key, now)?;
            let Some(secret) = prompt_timed(
                "복구 키로 Vault 잠금 해제",
                "64자리 복구 키를 입력하세요",
                "해제",
            )?
            else {
                return Ok(json!({
                    "ok": true,
                    "cancelled": true,
                    "lock": lock_status_snapshot(profile_dir, now + modal_elapsed)?,
                }));
            };
            unlock_profile_with_recovery_key_at_epoch(
                profile_dir,
                &secret,
                now + modal_elapsed,
                Some(start_epoch),
            )
            .map_err(|e| e.to_string())?;
            Ok(json!({
                "ok": true,
                "cancelled": false,
                "lock": lock_status_snapshot(profile_dir, now + modal_elapsed)?,
            }))
        }
        LockRequest::ResetMasterPassword {} => {
            clear_staged_import_for(key);
            let start_epoch = preflight_unlock_or_reset(profile_dir, key, now)?;
            let Some(recovery) = prompt_timed(
                "복구 키로 마스터 암호 재설정",
                "64자리 복구 키를 입력하세요",
                "다음",
            )?
            else {
                return Ok(json!({
                    "ok": true,
                    "cancelled": true,
                    "lock": lock_status_snapshot(profile_dir, now + modal_elapsed)?,
                }));
            };
            let Some(new_pass) = prompt_timed(
                "새 마스터 암호 입력",
                "새 마스터 암호 (12자 이상)",
                "다음",
            )?
            else {
                return Ok(json!({
                    "ok": true,
                    "cancelled": true,
                    "lock": lock_status_snapshot(profile_dir, now + modal_elapsed)?,
                }));
            };
            lock::validate_master_password(&new_pass).map_err(|e| e.to_string())?;
            let Some(confirm_pass) = prompt_timed(
                "새 마스터 암호 확인",
                "같은 마스터 암호를 한 번 더 입력하세요",
                "재설정",
            )?
            else {
                return Ok(json!({
                    "ok": true,
                    "cancelled": true,
                    "lock": lock_status_snapshot(profile_dir, now + modal_elapsed)?,
                }));
            };
            if !secrets_equal(&new_pass, &confirm_pass) {
                return Err("두 번 입력한 마스터 암호가 일치하지 않습니다.".into());
            }
            drop(confirm_pass);
            reset_profile_master_password_at_epoch(
                profile_dir,
                &recovery,
                &new_pass,
                now + modal_elapsed,
                Some(start_epoch),
            )
            .map_err(|e| e.to_string())?;
            Ok(json!({
                "ok": true,
                "cancelled": false,
                "lock": lock_status_snapshot(profile_dir, now + modal_elapsed)?,
            }))
        }
        LockRequest::UnlockWindowsHello {} => {
            let unlocked = unlock_profile_with_windows_hello_with_busy_held(
                profile_dir,
                key,
                hello_auth,
                now,
            )
            .map_err(|e| e.to_string())?;
            Ok(json!({
                "ok": true,
                "cancelled": !unlocked,
                "lock": lock_status_snapshot(profile_dir, now)?,
            }))
        }
        LockRequest::ConfigureWindowsHello { enabled } => {
            configure_profile_windows_hello_with_busy_held(
                profile_dir,
                key,
                enabled,
                hello_auth,
                now,
            )
        }
        LockRequest::SetAutoLockTimeout { idle_secs } => {
            set_profile_auto_lock_timeout_with_busy_held(profile_dir, key, idle_secs, now)
        }
        LockRequest::DekKeyFingerprint {} => {
            let Some(env) = load_lock_envelope(profile_dir)? else {
                return Err("Vault 마스터 잠금이 설정되어 있지 않습니다.".into());
            };
            let dek = checkout_profile_dek(profile_dir, &env, now)?;
            let gen_id = sync_crypto::dek_key_generation_id(&dek);
            drop(dek);
            Ok(json!({
                "ok": true,
                "keyGenerationId": gen_id,
            }))
        }
        LockRequest::ExportDekTransfer {} => {
            let Some(env) = load_lock_envelope(profile_dir)? else {
                return Err("키 이전을 생성하려면 먼저 Vault 마스터 잠금을 설정해야 합니다.".into());
            };
            let start_epoch = capture_lock_epoch(key);
            let _preflight = checkout_profile_dek(profile_dir, &env, now)?;
            drop(_preflight);
            let Some(pass) = prompt_timed(
                "Vault 키(DEK) 안전 이전 봉투 생성",
                "이전 봉투를 보호할 일회성 암호 (12자 이상)",
                "봉투 생성",
            )?
            else {
                return Ok(json!({
                    "ok": true,
                    "cancelled": true,
                }));
            };
            lock::validate_master_password(&pass).map_err(|e| e.to_string())?;
            if capture_lock_epoch(key) != start_epoch {
                return Err(lock::VaultLockError::Locked.to_string());
            }
            let dek = checkout_profile_dek(profile_dir, &env, now + modal_elapsed)?;
            let now_unix = unix_now_secs()?;
            let (transfer_env, sas_code) =
                sync_crypto::seal_dek_transfer(&dek, &pass, now_unix).map_err(|e| e.to_string())?;
            drop(dek);
            drop(pass);
            Ok(json!({
                "ok": true,
                "cancelled": false,
                "keyGenerationId": transfer_env.key_generation_id,
                "sasCode": sas_code,
                "expiresAtUnix": transfer_env.expires_at_unix,
                "envelope": transfer_env,
            }))
        }
        LockRequest::ImportDekTransfer {
            envelope: transfer_env,
            expected_sas,
        } => {
            clear_staged_import_for(key);
            if load_lock_envelope(profile_dir)?.is_some() {
                return Err("이미 마스터 잠금이 설정된 프로필에서는 DEK를 덮어쓸 수 없습니다. 새 프로필에서 실행해 주세요.".into());
            }
            let vault_path = profile_dir.join(super::DATA_DIR_NAME).join(VAULT_FILE);
            if !read_entries(&vault_path)?.is_empty() {
                return Err("이미 항목이 저장된 프로필에서는 키를 덮어쓸 수 없습니다. 빈 프로필에서 실행해 주세요.".into());
            }
            let Some(transfer_pass) = prompt_timed(
                "Vault 키(DEK) 안전 이전 가져오기",
                "이전 봉투 생성 시 입력한 일회성 암호 (12자 이상)",
                "다음",
            )?
            else {
                return Ok(json!({
                    "ok": true,
                    "cancelled": true,
                }));
            };
            let now_unix = unix_now_secs()?;
            let dek = sync_crypto::open_dek_transfer(
                &transfer_env,
                &transfer_pass,
                &expected_sas,
                now_unix,
            )
            .map_err(|e| e.to_string())?;
            drop(transfer_pass);

            let Some(master_first) = prompt_timed(
                "이 기기의 Vault 마스터 암호 설정",
                "새 마스터 암호 (12자 이상)",
                "다음",
            )?
            else {
                return Ok(json!({
                    "ok": true,
                    "cancelled": true,
                }));
            };
            lock::validate_master_password(&master_first).map_err(|e| e.to_string())?;
            let Some(master_second) = prompt_timed(
                "이 기기의 Vault 마스터 암호 확인",
                "같은 마스터 암호를 한 번 더 입력하세요",
                "설정",
            )?
            else {
                return Ok(json!({
                    "ok": true,
                    "cancelled": true,
                }));
            };
            if !secrets_equal(&master_first, &master_second) {
                return Err("두 번 입력한 마스터 암호가 일치하지 않습니다.".into());
            }
            drop(master_second);

            let start_epoch = capture_lock_epoch(key);
            let env_arc = profile_envelope_mutex(key);
            let _env_guard = env_arc
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if load_lock_envelope(profile_dir)?.is_some() {
                return Err("이미 마스터 잠금이 설정된 프로필에서는 DEK를 덮어쓸 수 없습니다.".into());
            }
            let (new_envelope, recovery_key) =
                lock::VaultKeyEnvelope::enroll_with_existing_dek(&dek, &master_first)
                    .map_err(|e| e.to_string())?;
            drop(master_first);

            save_lock_envelope(profile_dir, &new_envelope)?;
            let gen_id = sync_crypto::dek_key_generation_id(&dek);
            {
                let mut locks = PROFILE_LOCKS
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let mgr = locks.entry(key.to_path_buf()).or_default();
                if mgr.lock_epoch() == start_epoch {
                    mgr.install_unlocked_dek(&new_envelope, dek, now + modal_elapsed);
                }
            }

            let show_started = Instant::now();
            let show_result = (lock_ui.show_recovery_key)(&recovery_key);
            modal_elapsed += show_started.elapsed();
            drop(recovery_key);
            show_result?;

            Ok(json!({
                "ok": true,
                "cancelled": false,
                "imported": true,
                "recoveryKeyShownNatively": true,
                "keyGenerationId": gen_id,
                "lock": lock_status_snapshot(profile_dir, now + modal_elapsed)?,
            }))
        }
        LockRequest::LockStatus {} | LockRequest::LockNow {} => {
            Err("Vault 요청 형식이 올바르지 않습니다.".into())
        }
    }
}

pub fn handle_request_at(
    profile_dir: &Path,
    owner_hwnd: isize,
    body: &[u8],
    now: Instant,
) -> Result<Value, String> {
    let mut lock_prompt = |title: &str, label: &str, accept: &str| {
        native::prompt(owner_hwnd, title, label, accept)
    };
    let mut lock_show_recovery = |recovery_key: &Secret| {
        native::show_recovery_key(owner_hwnd, recovery_key)
    };
    let mut lock_ui = LockUiCallbacks {
        prompt: &mut lock_prompt,
        show_recovery_key: &mut lock_show_recovery,
    };
    handle_request_with_all_ui_and_import_and_hello_with_owner(
        profile_dir,
        owner_hwnd,
        body,
        now,
        |item_key, replacing, enroll| {
            if enroll {
                let title = if replacing {
                    "나루 Vault 인증키 교체"
                } else {
                    "나루 Vault 인증키 등록"
                };
                native::prompt(
                    owner_hwnd,
                    title,
                    &format!("{item_key}\nBase32 인증키 또는 otpauth://totp 주소"),
                    "저장",
                )
            } else {
                native::enter(owner_hwnd, item_key, replacing)
            }
        },
        |value| native::copy(owner_hwnd, value),
        |path, operation, reacquire| {
            backup_ui::run(profile_dir, path, owner_hwnd, operation, reacquire)
        },
        |format| backup_ui::choose_import_file(owner_hwnd, format),
        &mut lock_ui,
        &windows_hello::WindowsHelloAuthenticator,
        &webauthn_win::WindowsWebAuthnBridge,
    )
}

#[cfg(test)]
fn handle_request_with_ui<EnterFn, CopyFn, BackupFn>(
    profile_dir: &Path,
    body: &[u8],
    now: Instant,
    enter_ui: EnterFn,
    copy_ui: CopyFn,
    backup_runner: BackupFn,
) -> Result<Value, String>
where
    EnterFn: FnOnce(&str, bool, bool) -> Result<Option<Secret>, String>,
    CopyFn: FnOnce(&[u8]) -> Result<(), String>,
    BackupFn: FnOnce(
        &Path,
        BackupRequest,
        &dyn Fn() -> Result<Option<lock::VaultDek>, String>,
    ) -> Result<Value, String>,
{
    let mut unexpected_prompt = |_: &str, _: &str, _: &str| -> Result<Option<Secret>, String> {
        Err("unexpected lock prompt callback".into())
    };
    let mut unexpected_recovery = |_: &Secret| -> Result<(), String> {
        Err("unexpected recovery display callback".into())
    };
    let mut lock_ui = LockUiCallbacks {
        prompt: &mut unexpected_prompt,
        show_recovery_key: &mut unexpected_recovery,
    };
    handle_request_with_all_ui(
        profile_dir,
        body,
        now,
        enter_ui,
        copy_ui,
        backup_runner,
        &mut lock_ui,
    )
}

#[cfg(test)]
fn handle_request_with_all_ui<EnterFn, CopyFn, BackupFn>(
    profile_dir: &Path,
    body: &[u8],
    now: Instant,
    enter_ui: EnterFn,
    copy_ui: CopyFn,
    backup_runner: BackupFn,
    lock_ui: &mut LockUiCallbacks<'_>,
) -> Result<Value, String>
where
    EnterFn: FnOnce(&str, bool, bool) -> Result<Option<Secret>, String>,
    CopyFn: FnOnce(&[u8]) -> Result<(), String>,
    BackupFn: FnOnce(
        &Path,
        BackupRequest,
        &dyn Fn() -> Result<Option<lock::VaultDek>, String>,
    ) -> Result<Value, String>,
{
    handle_request_with_all_ui_and_import(
        profile_dir,
        body,
        now,
        enter_ui,
        copy_ui,
        backup_runner,
        |_| Err("unexpected import file dialog callback".into()),
        lock_ui,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn handle_request_with_all_ui_and_import<EnterFn, CopyFn, BackupFn, ImportPickerFn>(
    profile_dir: &Path,
    body: &[u8],
    now: Instant,
    enter_ui: EnterFn,
    copy_ui: CopyFn,
    backup_runner: BackupFn,
    import_picker: ImportPickerFn,
    lock_ui: &mut LockUiCallbacks<'_>,
) -> Result<Value, String>
where
    EnterFn: FnOnce(&str, bool, bool) -> Result<Option<Secret>, String>,
    CopyFn: FnOnce(&[u8]) -> Result<(), String>,
    BackupFn: FnOnce(
        &Path,
        BackupRequest,
        &dyn Fn() -> Result<Option<lock::VaultDek>, String>,
    ) -> Result<Value, String>,
    ImportPickerFn: FnOnce(importers::ImportFormat) -> Result<Option<PathBuf>, String>,
{
    handle_request_with_all_ui_and_import_and_hello(
        profile_dir,
        body,
        now,
        enter_ui,
        copy_ui,
        backup_runner,
        import_picker,
        lock_ui,
        &windows_hello::WindowsHelloAuthenticator,
    )
}

enum DispatchedVaultRequest {
    Core(VaultRequest),
    Identity,
    CardSecret,
    WebAuthn(WebAuthnVaultRequest),
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn handle_request_with_all_ui_and_import_and_hello<EnterFn, CopyFn, BackupFn, ImportPickerFn>(
    profile_dir: &Path,
    body: &[u8],
    now: Instant,
    enter_ui: EnterFn,
    copy_ui: CopyFn,
    backup_runner: BackupFn,
    import_picker: ImportPickerFn,
    lock_ui: &mut LockUiCallbacks<'_>,
    hello_auth: &dyn windows_hello::HelloAuthenticator,
) -> Result<Value, String>
where
    EnterFn: FnOnce(&str, bool, bool) -> Result<Option<Secret>, String>,
    CopyFn: FnOnce(&[u8]) -> Result<(), String>,
    BackupFn: FnOnce(
        &Path,
        BackupRequest,
        &dyn Fn() -> Result<Option<lock::VaultDek>, String>,
    ) -> Result<Value, String>,
    ImportPickerFn: FnOnce(importers::ImportFormat) -> Result<Option<PathBuf>, String>,
{
    handle_request_with_all_ui_and_import_and_hello_with_owner(
        profile_dir,
        0,
        body,
        now,
        enter_ui,
        copy_ui,
        backup_runner,
        import_picker,
        lock_ui,
        hello_auth,
        &webauthn_win::WindowsWebAuthnBridge,
    )
}

#[allow(clippy::too_many_arguments)]
fn handle_request_with_all_ui_and_import_and_hello_with_owner<
    EnterFn,
    CopyFn,
    BackupFn,
    ImportPickerFn,
>(
    profile_dir: &Path,
    owner_hwnd: isize,
    body: &[u8],
    now: Instant,
    enter_ui: EnterFn,
    copy_ui: CopyFn,
    backup_runner: BackupFn,
    import_picker: ImportPickerFn,
    lock_ui: &mut LockUiCallbacks<'_>,
    hello_auth: &dyn windows_hello::HelloAuthenticator,
    webauthn_bridge: &dyn webauthn_win::WebAuthnBridge,
) -> Result<Value, String>
where
    EnterFn: FnOnce(&str, bool, bool) -> Result<Option<Secret>, String>,
    CopyFn: FnOnce(&[u8]) -> Result<(), String>,
    BackupFn: FnOnce(
        &Path,
        BackupRequest,
        &dyn Fn() -> Result<Option<lock::VaultDek>, String>,
    ) -> Result<Value, String>,
    ImportPickerFn: FnOnce(importers::ImportFormat) -> Result<Option<PathBuf>, String>,
{
    if body.len() > MAX_SYNC_REQUEST {
        return Err("Vault 요청이 너무 큽니다.".into());
    }
    let raw_val: Value =
        serde_json::from_slice(body).map_err(|_| "Vault 요청 형식이 올바르지 않습니다.")?;
    let action_name = raw_val.get("action").and_then(Value::as_str);
    if body.len() > MAX_REQUEST
        && !matches!(
            action_name,
            Some("import_sync_envelope" | "import_workspace_sync_envelope" | "import_dek_transfer")
        )
    {
        return Err("Vault 요청이 너무 큽니다.".into());
    }

    if matches!(
        action_name,
        Some("export_dek_transfer" | "import_dek_transfer" | "dek_key_fingerprint")
    ) {
        reject_forbidden_transfer_secret_keys(&raw_val)?;
    }

    // Lock-free E2EE server sync actions run strictly BEFORE `PROFILE_BUSY` so zero Vault
    // mutexes (`PROFILE_BUSY` / `PROFILE_ENVELOPE_LOCKS` / `PROFILE_LOCKS`) are held across HTTPS.
    if matches!(
        action_name,
        Some(
            "sync_vault_status"
                | "sync_vault_now"
                | "sync_vault_pull"
                | "sync_workspace_now"
                | "sync_workspace_pull"
        )
    ) {
        let sync_action: VaultServerSyncAction = serde_json::from_slice(body)
            .map_err(|_| "서버 동기화 요청 형식이 올바르지 않습니다.")?;
        return handle_server_sync_action(profile_dir, sync_action, now);
    }

    let dispatched = match action_name {
        Some("identity_list" | "identity_upsert" | "identity_delete") => {
            DispatchedVaultRequest::Identity
        }
        Some("card_secret_status" | "card_secret_enroll_prompt" | "card_secret_delete") => {
            card_vault::reject_forbidden_card_keys(&raw_val)?;
            DispatchedVaultRequest::CardSecret
        }
        Some("webauthn_status" | "webauthn_make_credential" | "webauthn_get_assertion") => {
            let webauthn_req: WebAuthnVaultRequest = serde_json::from_slice(body)
                .map_err(|_| "패스키 WebAuthn 요청 형식이 올바르지 않습니다.")?;
            DispatchedVaultRequest::WebAuthn(webauthn_req)
        }
        _ => {
            let request: VaultRequest =
                serde_json::from_slice(body).map_err(|_| "Vault 요청 형식이 올바르지 않습니다.")?;
            DispatchedVaultRequest::Core(request)
        }
    };

    // Non-blocking lock status, immediate lock-now (equivalent to `WTS_SESSION_LOCK`), and
    // read-only autofill diagnostics execute BEFORE `PROFILE_BUSY` so an open modal dialog can
    // never stall `lock_now` or lock status polling.
    if let DispatchedVaultRequest::Core(ref core_req) = dispatched {
        match core_req {
            VaultRequest::Lock(LockRequest::LockStatus {}) => {
                return Ok(json!({
                    "ok": true,
                    "lock": lock_status_snapshot(profile_dir, now)?,
                }));
            }
            VaultRequest::Lock(LockRequest::LockNow {}) => {
                lock_profile_now(profile_dir);
                return Ok(json!({
                    "ok": true,
                    "lock": lock_status_snapshot(profile_dir, now)?,
                }));
            }
            VaultRequest::Autofill(_) => {}
            _ => {}
        }
    }
    let dispatched = match dispatched {
        DispatchedVaultRequest::Core(VaultRequest::Autofill(autofill_req)) => {
            return handle_autofill_request(profile_dir, autofill_req, now);
        }
        other => other,
    };

    let key = profile_lock_key(profile_dir);
    let busy_arc = profile_busy_mutex(&key);
    let _busy = busy_arc
        .try_lock()
        .map_err(|_| "다른 Vault 작업이 끝난 뒤 다시 시도해 주세요.")?;

    if let DispatchedVaultRequest::Core(VaultRequest::Lock(lock_req)) = dispatched {
        return handle_lock_modal_request(profile_dir, &key, lock_req, now, lock_ui, hello_auth);
    }

    let envelope = load_lock_envelope(profile_dir)?;
    let path = profile_dir.join(super::DATA_DIR_NAME).join(VAULT_FILE);
    let modal_elapsed = std::cell::Cell::new(std::time::Duration::ZERO);
    let backup_modal_started = std::cell::Cell::new(None::<Instant>);

    // Pre-flight check BEFORE opening any native UI dialog, immediately releasing
    // `PROFILE_LOCKS` afterwards so `lock_now()` (`WTS_SESSION_LOCK`) and other
    // profiles never block on modal dialogs!
    if let Some(env) = &envelope {
        let _preflight = checkout_profile_dek(profile_dir, env, now)?;
    }

    let reacquire_dek = || -> Result<Option<lock::VaultDek>, String> {
        match &envelope {
            Some(env) => {
                let extra = modal_elapsed.get()
                    + backup_modal_started
                        .get()
                        .map(|started| started.elapsed())
                        .unwrap_or_default();
                checkout_profile_dek(profile_dir, env, now + extra).map(Some)
            }
            None => Ok(None),
        }
    };

    match dispatched {
        DispatchedVaultRequest::Identity => {
            let dek = reacquire_dek()?;
            let now_unix = unix_now_secs()?;
            identity::handle_request(profile_dir, dek.as_ref(), body, now_unix)
        }
        DispatchedVaultRequest::CardSecret => {
            backup_modal_started.set(Some(Instant::now()));
            card_vault::handle_request_with_reacquire(profile_dir, owner_hwnd, &reacquire_dek, body)
        }
        DispatchedVaultRequest::WebAuthn(webauthn_req) => {
            backup_modal_started.set(Some(Instant::now()));
            handle_webauthn_vault_request(
                profile_dir,
                owner_hwnd,
                webauthn_bridge,
                &reacquire_dek,
                webauthn_req,
            )
        }
        DispatchedVaultRequest::Core(VaultRequest::Item(item)) => {
            let enroll = matches!(&item, Request::AddTotp { .. } | Request::ReplaceTotp { .. });
            apply_with_dek_reacquire(
                &path,
                item,
                reacquire_dek,
                |item_key, replacing| {
                    let ui_started = Instant::now();
                    let out = enter_ui(item_key, replacing, enroll);
                    modal_elapsed.set(modal_elapsed.get() + ui_started.elapsed());
                    out
                },
                copy_ui,
            )
        }
        DispatchedVaultRequest::Core(VaultRequest::Backup(operation)) => {
            backup_modal_started.set(Some(Instant::now()));
            backup_runner(&path, operation, &reacquire_dek)
        }
        DispatchedVaultRequest::Core(VaultRequest::Portability(portability)) => {
            handle_portability_request(
                profile_dir,
                &key,
                &path,
                portability,
                now,
                &reacquire_dek,
                import_picker,
                &modal_elapsed,
            )
        }
        DispatchedVaultRequest::Core(VaultRequest::Passkey(passkey_req)) => {
            handle_passkey_request(profile_dir, passkey_req, &reacquire_dek)
        }
        DispatchedVaultRequest::Core(VaultRequest::Sync(sync_req)) => {
            handle_sync_request(profile_dir, &path, sync_req, &reacquire_dek)
        }
        DispatchedVaultRequest::Core(VaultRequest::Lock(_))
        | DispatchedVaultRequest::Core(VaultRequest::Autofill(_)) => {
            Err("Vault 요청 형식이 올바르지 않습니다.".into())
        }
    }
}

#[cfg(not(windows))]
mod native {
    use super::Secret;

    pub(super) fn prompt(_: isize, _: &str, _: &str, _: &str) -> Result<Option<Secret>, String> {
        Err("Vault 입력은 Windows에서 사용할 수 있습니다.".into())
    }

    pub(super) fn enter(_: isize, _: &str, _: bool) -> Result<Option<Secret>, String> {
        Err("Vault 입력은 Windows에서 사용할 수 있습니다.".into())
    }

    pub(super) fn show_recovery_key(_: isize, _: &Secret) -> Result<(), String> {
        Err("Vault 복구 키 표시는 Windows에서 사용할 수 있습니다.".into())
    }

    pub(super) fn copy(_: isize, _: &[u8]) -> Result<(), String> {
        Err("Vault 복사는 Windows에서 사용할 수 있습니다.".into())
    }
}

#[cfg(windows)]
mod native {
    use super::{wipe, Secret, MAX_VALUE_BYTES};
    use std::{ffi::c_void, ptr};
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::{GlobalFree, HGLOBAL, HINSTANCE, HWND, LPARAM, WPARAM},
            System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
            UI::WindowsAndMessaging::{
                DialogBoxIndirectParamW, EndDialog, GetDlgItemTextW, GetWindowLongPtrW,
                GetWindowThreadProcessId, IsWindow, SendDlgItemMessageW, SetDlgItemTextW,
                SetWindowLongPtrW, DLGTEMPLATE, DS_CENTER, DS_MODALFRAME, DS_SETFONT,
                ES_AUTOHSCROLL, ES_PASSWORD, GWLP_HINSTANCE, IDCANCEL, IDOK, WINDOW_LONG_PTR_INDEX,
                WM_CLOSE, WM_COMMAND, WM_INITDIALOG, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP,
                WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
            },
        },
    };

    const MAX_UNITS: usize = MAX_VALUE_BYTES / 2;
    const DWLP_USER: WINDOW_LONG_PTR_INDEX =
        WINDOW_LONG_PTR_INDEX(2 * std::mem::size_of::<isize>() as i32);
    const VALUE_ID: i32 = 100;
    const LABEL_ID: i32 = 101;
    const ERROR_ID: i32 = 102;
    const COPY_RECOVERY_ID: i32 = 103;
    const EM_SETLIMITTEXT: u32 = 0x00c5;
    const WM_PAINT: u32 = 0x000f;
    const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;
    const DT_CENTER: u32 = 0x0000_0001;
    const DT_WORDBREAK: u32 = 0x0000_0010;
    const DT_NOPREFIX: u32 = 0x0000_0800;
    const TRANSPARENT_BK_MODE: i32 = 1;
    const CF_UNICODETEXT: u32 = 13;
    #[cfg(not(test))]
    const CLIPBOARD_CLEAR_DELAY: std::time::Duration = std::time::Duration::from_secs(45);
    const CLIPBOARD_ERROR: &str = "Windows 클립보드에 복사하지 못했습니다.";

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct PaintStruct {
        hdc: *mut c_void,
        f_erase: i32,
        rc_paint: Rect,
        f_restore: i32,
        f_inc_update: i32,
        rgb_reserved: [u8; 32],
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(owner: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn GetClipboardSequenceNumber() -> u32;
        fn RegisterClipboardFormatW(name: *const u16) -> u32;
        fn SetClipboardData(format: u32, memory: *mut c_void) -> *mut c_void;
        fn SetWindowDisplayAffinity(hwnd: *mut c_void, affinity: u32) -> i32;
        fn BeginPaint(hwnd: *mut c_void, paint: *mut PaintStruct) -> *mut c_void;
        fn EndPaint(hwnd: *mut c_void, paint: *const PaintStruct) -> i32;
        fn DrawTextW(
            hdc: *mut c_void,
            text: *const u16,
            count: i32,
            rect: *mut Rect,
            format: u32,
        ) -> i32;
        fn GetClientRect(hwnd: *mut c_void, rect: *mut Rect) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    }

    pub(super) fn owner(raw: isize) -> Result<HWND, String> {
        let owner = HWND(raw as *mut c_void);
        let mut process = 0;
        if unsafe { IsWindow(Some(owner)).as_bool() }
            && unsafe { GetWindowThreadProcessId(owner, Some(&mut process)) } != 0
            && process == std::process::id()
        {
            return Ok(owner);
        }
        Err("Vault를 연 나루 창을 찾을 수 없습니다.".into())
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    struct Input {
        label: Vec<u16>,
        value: [u16; MAX_UNITS + 1],
        used: usize,
    }

    impl Drop for Input {
        fn drop(&mut self) {
            wipe(&mut self.value);
        }
    }

    struct RecoveryDialogState {
        owner_hwnd: isize,
        label: Vec<u16>,
        display_units: Vec<u16>,
        raw_bytes: Vec<u8>,
    }

    impl Drop for RecoveryDialogState {
        fn drop(&mut self) {
            wipe(&mut self.display_units);
            wipe(&mut self.raw_bytes);
        }
    }

    fn format_recovery_display_units(raw_utf16le: &[u8]) -> Result<Vec<u16>, String> {
        if raw_utf16le.is_empty()
            || raw_utf16le.len() > MAX_VALUE_BYTES
            || !raw_utf16le.len().is_multiple_of(2)
        {
            return Err("복구 키를 표시하지 못했습니다.".into());
        }
        let unit_count = raw_utf16le.len() / 2;
        let mut formatted = Vec::with_capacity(unit_count + 4);
        for (idx, pair) in raw_utf16le.as_chunks::<2>().0.iter().enumerate() {
            if idx > 0 && idx.is_multiple_of(32) {
                formatted.push(u16::from(b'\r'));
                formatted.push(u16::from(b'\n'));
            }
            formatted.push(u16::from_le_bytes([pair[0], pair[1]]));
        }
        Ok(formatted)
    }

    unsafe extern "system" fn dialog_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> isize {
        match message {
            WM_INITDIALOG => {
                let input = unsafe { &*(lparam.0 as *const Input) };
                unsafe {
                    SetWindowLongPtrW(hwnd, DWLP_USER, lparam.0);
                    let _ = SetWindowDisplayAffinity(hwnd.0, WDA_EXCLUDEFROMCAPTURE);
                    let _ = SetDlgItemTextW(hwnd, LABEL_ID, PCWSTR(input.label.as_ptr()));
                    SendDlgItemMessageW(
                        hwnd,
                        VALUE_ID,
                        EM_SETLIMITTEXT,
                        WPARAM(MAX_UNITS),
                        LPARAM(0),
                    );
                }
                1
            }
            WM_COMMAND if wparam.0 as u16 == IDOK.0 as u16 => {
                let input = unsafe { (GetWindowLongPtrW(hwnd, DWLP_USER) as *mut Input).as_mut() };
                let Some(input) = input else { return 0 };
                input.used = unsafe { GetDlgItemTextW(hwnd, VALUE_ID, &mut input.value) } as usize;
                if input.used == 0 {
                    let error = wide("값을 입력해 주세요.");
                    let _ = unsafe { SetDlgItemTextW(hwnd, ERROR_ID, PCWSTR(error.as_ptr())) };
                    return 1;
                }
                let _ = unsafe { SetDlgItemTextW(hwnd, VALUE_ID, PCWSTR([0u16].as_ptr())) };
                let _ = unsafe { EndDialog(hwnd, 1) };
                1
            }
            WM_CLOSE => {
                let _ = unsafe { EndDialog(hwnd, 0) };
                1
            }
            WM_COMMAND if wparam.0 as u16 == IDCANCEL.0 as u16 => {
                let _ = unsafe { EndDialog(hwnd, 0) };
                1
            }
            _ => 0,
        }
    }

    unsafe extern "system" fn recovery_dialog_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> isize {
        match message {
            WM_INITDIALOG => {
                let state = unsafe { (lparam.0 as *const RecoveryDialogState).as_ref() };
                let Some(state) = state else { return 0 };
                unsafe {
                    SetWindowLongPtrW(hwnd, DWLP_USER, lparam.0);
                    let _ = SetWindowDisplayAffinity(hwnd.0, WDA_EXCLUDEFROMCAPTURE);
                    let _ = SetDlgItemTextW(hwnd, LABEL_ID, PCWSTR(state.label.as_ptr()));
                }
                1
            }
            WM_PAINT => {
                let state =
                    unsafe { (GetWindowLongPtrW(hwnd, DWLP_USER) as *const RecoveryDialogState).as_ref() };
                let Some(state) = state else { return 0 };
                let mut ps = PaintStruct {
                    hdc: ptr::null_mut(),
                    f_erase: 0,
                    rc_paint: Rect::default(),
                    f_restore: 0,
                    f_inc_update: 0,
                    rgb_reserved: [0; 32],
                };
                let hdc = unsafe { BeginPaint(hwnd.0, &mut ps) };
                if !hdc.is_null() {
                    let mut client = Rect::default();
                    let _ = unsafe { GetClientRect(hwnd.0, &mut client) };
                    let mut paint_rect = Rect {
                        left: 16,
                        top: (client.bottom * 36) / 100,
                        right: (client.right - 16).max(16),
                        bottom: (client.bottom * 66) / 100,
                    };
                    let _ = unsafe { SetBkMode(hdc, TRANSPARENT_BK_MODE) };
                    let _ = unsafe {
                        DrawTextW(
                            hdc,
                            state.display_units.as_ptr(),
                            state.display_units.len() as i32,
                            &mut paint_rect,
                            DT_CENTER | DT_WORDBREAK | DT_NOPREFIX,
                        )
                    };
                }
                let _ = unsafe { EndPaint(hwnd.0, &ps) };
                1
            }
            WM_COMMAND if wparam.0 as u16 == COPY_RECOVERY_ID as u16 => {
                let state =
                    unsafe { (GetWindowLongPtrW(hwnd, DWLP_USER) as *const RecoveryDialogState).as_ref() };
                let Some(state) = state else { return 0 };
                let status = match copy(state.owner_hwnd, &state.raw_bytes) {
                    Ok(()) => wide("복구 키를 클립보드에 복사했습니다. (45초 뒤 자동 삭제)"),
                    Err(msg) => wide(&msg),
                };
                let _ = unsafe { SetDlgItemTextW(hwnd, ERROR_ID, PCWSTR(status.as_ptr())) };
                1
            }
            WM_CLOSE => {
                let _ = unsafe { EndDialog(hwnd, 1) };
                1
            }
            WM_COMMAND
                if wparam.0 as u16 == IDOK.0 as u16 || wparam.0 as u16 == IDCANCEL.0 as u16 =>
            {
                let _ = unsafe { EndDialog(hwnd, 1) };
                1
            }
            _ => 0,
        }
    }

    fn push_u32(words: &mut Vec<u16>, value: u32) {
        words.extend([value as u16, (value >> 16) as u16]);
    }

    fn template(title: &str, accept: &str) -> Vec<u32> {
        let mut words = Vec::new();
        push_u32(
            &mut words,
            WS_POPUP.0
                | WS_CAPTION.0
                | WS_SYSMENU.0
                | DS_MODALFRAME as u32
                | DS_CENTER as u32
                | DS_SETFONT as u32,
        );
        push_u32(&mut words, 0);
        // Five controls, dialog position and dimensions, no menu, default dialog class.
        words.extend([5, 0, 0, 260, 98, 0, 0]);
        words.extend(wide(title));
        words.push(9);
        words.extend(wide("Segoe UI"));
        let controls = [
            (
                WS_CHILD.0 | WS_VISIBLE.0,
                [12, 8, 236, 24],
                LABEL_ID,
                0x82,
                "",
            ),
            (
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_TABSTOP.0
                    | WS_BORDER.0
                    | ES_PASSWORD as u32
                    | ES_AUTOHSCROLL as u32,
                [12, 34, 236, 16],
                VALUE_ID,
                0x81,
                "",
            ),
            (
                WS_CHILD.0 | WS_VISIBLE.0,
                [12, 53, 236, 11],
                ERROR_ID,
                0x82,
                "",
            ),
            (
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | 1,
                [140, 72, 50, 16],
                IDOK.0,
                0x80,
                accept,
            ),
            (
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0,
                [198, 72, 50, 16],
                IDCANCEL.0,
                0x80,
                "취소",
            ),
        ];
        for (style, rect, id, class, caption) in controls {
            if !words.len().is_multiple_of(2) {
                words.push(0);
            }
            push_u32(&mut words, style);
            push_u32(&mut words, 0);
            words.extend(rect);
            words.extend([id as u16, 0xffff, class]);
            words.extend(wide(caption));
            words.push(0); // No per-control creation data.
        }
        // A dialog template and each control coordinate block are DWORD aligned.
        words
            .chunks(2)
            .map(|word| u32::from(word[0]) | (u32::from(*word.get(1).unwrap_or(&0)) << 16))
            .collect()
    }

    fn recovery_template(title: &str) -> Vec<u32> {
        let mut words = Vec::new();
        push_u32(
            &mut words,
            WS_POPUP.0
                | WS_CAPTION.0
                | WS_SYSMENU.0
                | DS_MODALFRAME as u32
                | DS_CENTER as u32
                | DS_SETFONT as u32,
        );
        push_u32(&mut words, 0);
        // Four controls (no EDIT control; 64-hex key is rendered directly in WM_PAINT).
        words.extend([4, 0, 0, 320, 130, 0, 0]);
        words.extend(wide(title));
        words.push(9);
        words.extend(wide("Segoe UI"));
        let controls = [
            (
                WS_CHILD.0 | WS_VISIBLE.0,
                [12, 8, 296, 28],
                LABEL_ID,
                0x82,
                "",
            ),
            (
                WS_CHILD.0 | WS_VISIBLE.0,
                [12, 86, 296, 12],
                ERROR_ID,
                0x82,
                "",
            ),
            (
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0,
                [12, 104, 92, 16],
                COPY_RECOVERY_ID,
                0x80,
                "복구 키 복사",
            ),
            (
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | 1,
                [198, 104, 110, 16],
                IDOK.0,
                0x80,
                "안전하게 보관했습니다",
            ),
        ];
        for (style, rect, id, class, caption) in controls {
            if !words.len().is_multiple_of(2) {
                words.push(0);
            }
            push_u32(&mut words, style);
            push_u32(&mut words, 0);
            words.extend(rect);
            words.extend([id as u16, 0xffff, class]);
            words.extend(wide(caption));
            words.push(0);
        }
        words
            .chunks(2)
            .map(|word| u32::from(word[0]) | (u32::from(*word.get(1).unwrap_or(&0)) << 16))
            .collect()
    }

    pub(super) fn enter(
        owner_hwnd: isize,
        key: &str,
        replacing: bool,
    ) -> Result<Option<Secret>, String> {
        let title = if replacing { "나루 Vault 값 교체" } else { "나루 Vault에 추가" };
        prompt(owner_hwnd, title, &format!("{key}\n저장할 값"), "저장")
    }

    pub(super) fn prompt(owner_hwnd: isize, title: &str, label: &str, accept: &str) -> Result<Option<Secret>, String> {
        let owner = owner(owner_hwnd)?;
        let data = template(title, accept);
        let mut input = Input {
            label: wide(label),
            value: [0; MAX_UNITS + 1],
            used: 0,
        };
        let result = unsafe {
            let instance = HINSTANCE(GetWindowLongPtrW(owner, GWLP_HINSTANCE) as *mut c_void);
            DialogBoxIndirectParamW(
                Some(instance),
                data.as_ptr().cast::<DLGTEMPLATE>(),
                Some(owner),
                Some(dialog_proc),
                LPARAM((&mut input as *mut Input) as isize),
            )
        };
        match result {
            0 => Ok(None),
            1 => Ok(Some(Secret(
                input.value[..input.used]
                    .iter()
                    .flat_map(|unit| unit.to_le_bytes())
                    .collect(),
            ))),
            _ => Err("Windows Vault 입력창을 열지 못했습니다.".into()),
        }
    }

    /// Displays the freshly enrolled 256-bit recovery key exclusively inside a native Win32 modal
    /// painted directly via `WM_PAINT` (`DrawTextW`, no `EDIT` control heap copy) with
    /// `WDA_EXCLUDEFROMCAPTURE` enabled and `write_volatile(0)` wiping on `Drop`.
    pub(super) fn show_recovery_key(owner_hwnd: isize, recovery_key: &Secret) -> Result<(), String> {
        let owner = owner(owner_hwnd)?;
        let display_units = format_recovery_display_units(&recovery_key.0)?;
        let data = recovery_template("나루 Vault 복구 키 보관");
        let mut state = RecoveryDialogState {
            owner_hwnd,
            label: wide(
                "마스터 암호를 잊었을 때 복구할 수 있는 256비트 복구 키입니다. 안전한 곳에 보관하세요. 이 창을 닫으면 다시 볼 수 없습니다.",
            ),
            display_units,
            raw_bytes: recovery_key.0.clone(),
        };
        let result = unsafe {
            let instance = HINSTANCE(GetWindowLongPtrW(owner, GWLP_HINSTANCE) as *mut c_void);
            DialogBoxIndirectParamW(
                Some(instance),
                data.as_ptr().cast::<DLGTEMPLATE>(),
                Some(owner),
                Some(recovery_dialog_proc),
                LPARAM((&mut state as *mut RecoveryDialogState) as isize),
            )
        };
        drop(state);
        if result < 0 {
            return Err("Windows 복구 키 표시창을 열지 못했습니다.".into());
        }
        Ok(())
    }

    struct Clipboard;

    impl Drop for Clipboard {
        fn drop(&mut self) {
            unsafe { CloseClipboard() };
        }
    }

    fn put(format: u32, bytes: &[u8], nul_bytes: usize) -> Result<(), String> {
        let capacity = bytes.len() + nul_bytes;
        let memory =
            unsafe { GlobalAlloc(GMEM_MOVEABLE, capacity) }.map_err(|_| CLIPBOARD_ERROR)?;
        let buffer = unsafe { GlobalLock(memory) }.cast::<u8>();
        if buffer.is_null() {
            let _ = unsafe { GlobalFree(Some(memory)) };
            return Err(CLIPBOARD_ERROR.into());
        }
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
            ptr::write_bytes(buffer.add(bytes.len()), 0, nul_bytes);
            let _ = GlobalUnlock(memory);
        }
        if unsafe { SetClipboardData(format, memory.0) }.is_null() {
            clear_memory(memory, capacity);
            return Err(CLIPBOARD_ERROR.into());
        }
        // Windows owns the memory after SetClipboardData succeeds.
        Ok(())
    }

    fn clear_memory(memory: HGLOBAL, capacity: usize) {
        let buffer = unsafe { GlobalLock(memory) }.cast::<u8>();
        if !buffer.is_null() {
            wipe(unsafe { std::slice::from_raw_parts_mut(buffer, capacity) });
            let _ = unsafe { GlobalUnlock(memory) };
        }
        let _ = unsafe { GlobalFree(Some(memory)) };
    }

    #[cfg(not(test))]
    fn schedule_clipboard_clear(owner_hwnd: isize, expected_seq: u32, delay: std::time::Duration) {
        let _ = std::thread::Builder::new()
            .name("naru-vault-clip-clear".into())
            .spawn(move || {
                std::thread::sleep(delay);
                clear_clipboard_if_unchanged(owner_hwnd, expected_seq);
            });
    }

    fn clear_clipboard_if_unchanged(owner_hwnd: isize, expected_seq: u32) {
        if expected_seq == 0 {
            return;
        }
        if unsafe { GetClipboardSequenceNumber() } != expected_seq {
            return;
        }
        // Fallback to task clipboard association (`NULL` HWND) when the originating browser window closed.
        let target = owner(owner_hwnd).map_or(ptr::null_mut(), |h| h.0);
        if unsafe { OpenClipboard(target) } == 0
            && (target.is_null() || unsafe { OpenClipboard(ptr::null_mut()) } == 0)
        {
            return;
        }
        let _clipboard = Clipboard;
        // Re-check sequence number after acquiring the clipboard to avoid clearing newer user copies.
        if unsafe { GetClipboardSequenceNumber() } == expected_seq {
            let _ = unsafe { EmptyClipboard() };
        }
    }

    pub(super) fn copy(owner_hwnd: isize, value: &[u8]) -> Result<(), String> {
        let owner = owner(owner_hwnd)?;
        if value.is_empty() || value.len() > MAX_VALUE_BYTES || !value.len().is_multiple_of(2) {
            return Err(CLIPBOARD_ERROR.into());
        }
        let clipboard = if unsafe { OpenClipboard(owner.0) } != 0 {
            Clipboard
        } else {
            return Err(CLIPBOARD_ERROR.into());
        };
        if unsafe { EmptyClipboard() } == 0 {
            return Err(CLIPBOARD_ERROR.into());
        }

        // Install clipboard history and cloud sync exclusions before releasing any plaintext.
        for name in ["CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"] {
            let format = unsafe { RegisterClipboardFormatW(wide(name).as_ptr()) };
            if format == 0 {
                return Err(CLIPBOARD_ERROR.into());
            }
            put(format, &0u32.to_le_bytes(), 0)?;
        }
        let exclusion = unsafe {
            RegisterClipboardFormatW(wide("ExcludeClipboardContentFromMonitorProcessing").as_ptr())
        };
        if exclusion == 0 {
            return Err(CLIPBOARD_ERROR.into());
        }
        put(exclusion, &0u32.to_le_bytes(), 0)?;
        put(CF_UNICODETEXT, value, 2)?;
        // Read sequence number atomically while clipboard ownership is still held.
        let sequence = unsafe { GetClipboardSequenceNumber() };
        drop(clipboard);

        #[cfg(not(test))]
        schedule_clipboard_clear(owner_hwnd, sequence, CLIPBOARD_CLEAR_DELAY);
        #[cfg(test)]
        let _ = (sequence, clear_clipboard_if_unchanged as fn(isize, u32));
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn format_recovery_units_for_test(raw_utf16le: &[u8]) -> Result<Vec<u16>, String> {
        format_recovery_display_units(raw_utf16le)
    }
}

#[cfg(test)]
#[test]
fn vault_request_handles_names_without_a_value_field() {
    assert!(serde_json::from_str::<Request>(r#"{"action":"list"}"#).is_ok());
    assert!(serde_json::from_str::<Request>(r#"{"action":"add","name":"fixture"}"#).is_ok());
    assert!(serde_json::from_str::<Request>(
        r#"{"action":"add","name":"fixture","value":"synthetic"}"#,
    )
    .is_err());
    assert!(serde_json::from_str::<Request>(r#"{"action":"list","value":"synthetic"}"#).is_err());
    assert!(name(" \t ").is_err());
    assert!(name("line\nbreak").is_err());
    for action in ["export_backup", "restore_backup"] {
        assert!(serde_json::from_value::<VaultRequest>(json!({"action": action})).is_ok());
        for extra in ["path", "password", "value", "name"] {
            let mut supplied = json!({"action": action});
            supplied[extra] = json!("fixture");
            assert!(serde_json::from_value::<VaultRequest>(supplied).is_err());
        }
    }
    for action in [
        "lock_status",
        "enroll_lock",
        "unlock_password",
        "unlock_recovery",
        "reset_master_password",
        "lock_now",
    ] {
        assert!(serde_json::from_value::<VaultRequest>(json!({"action": action})).is_ok());
        for extra in [
            "password",
            "master_password",
            "recovery_key",
            "value",
            "secret",
            "dek",
            "name",
        ] {
            let mut supplied = json!({"action": action});
            supplied[extra] = json!("synthetic");
            assert!(
                serde_json::from_value::<VaultRequest>(supplied).is_err(),
                "action {action} must reject unknown/plaintext field {extra}"
            );
        }
    }
    let valid_autofill = json!({
        "action": "verify_autofill_target",
        "saved_origin": "https://login.example.com",
        "ancestors_top_to_target": ["https://login.example.com/signin"],
        "target_is_main": true,
        "target_sandboxed_opaque": false,
        "field_type": "password"
    });
    assert!(serde_json::from_value::<VaultRequest>(valid_autofill.clone()).is_ok());
    for extra in ["password", "recovery_key", "master_password", "value"] {
        let mut supplied = valid_autofill.clone();
        supplied[extra] = json!("synthetic");
        assert!(serde_json::from_value::<VaultRequest>(supplied).is_err());
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;

    fn never_enter(_: &str, _: bool) -> Result<Option<Secret>, String> {
        panic!("unexpected native input")
    }
    fn never_copy(_: &[u8]) -> Result<(), String> {
        panic!("unexpected clipboard access")
    }

    #[test]
    fn vault_generated_password_matches_native_text_and_never_replaces_an_existing_name() {
        let sample = generate_password().unwrap();
        assert_eq!(sample.0.len(), 40);
        let chars: Vec<_> = sample
            .0
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[low, high]| {
                assert_eq!(high, 0);
                low
            })
            .collect();
        assert!(chars.iter().all(u8::is_ascii_alphanumeric));
        assert!(chars.iter().any(u8::is_ascii_lowercase));
        assert!(chars.iter().any(u8::is_ascii_uppercase));
        assert!(chars.iter().any(u8::is_ascii_digit));
        let profile = TestDir::new();
        let path = profile.path().join(VAULT_FILE);
        let make = || Request::Generate { name: "시험 항목".into() };
        let reply = apply(&path, make(), never_enter, never_copy).unwrap();
        assert_eq!(reply, json!({"ok": true, "names": ["시험 항목"], "totpNames": [], "cancelled": false}));
        let before = fs::read(&path).unwrap();
        assert!(apply(&path, make(), never_enter, never_copy).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn vault_totp_copy_uses_only_the_current_code_and_rejects_cross_kind_actions() {
        let profile = TestDir::new();
        let path = profile.path().join(VAULT_FILE);
        let key = || String::from("test authenticator");
        let seed = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        let native_text = |s: &str| Secret(s.encode_utf16().flat_map(u16::to_le_bytes).collect());
        let added = apply(&path, Request::AddTotp { name: key() },
            |_, _| Ok(Some(native_text(seed))), never_copy).unwrap();
        assert_eq!(added["names"], added["totpNames"]);
        assert_eq!(added["totpNames"], json!([key()]));
        assert!(added.get("code").is_none());
        let saved = fs::read(&path).unwrap();
        assert!(!saved.windows(seed.len()).any(|bytes| bytes == seed.as_bytes()));
        let original = native_text(seed);
        assert!(!saved.windows(original.0.len()).any(|bytes| bytes == original.0));
        for request in [Request::Copy { name: key() }, Request::Replace { name: key() },
            Request::Delete { name: key() }, Request::Add { name: key() }] {
            assert!(apply(&path, request, never_enter, never_copy).is_err());
        }
        assert!(apply(&path, Request::ReplaceTotp { name: key() },
            |_, _| Ok(Some(native_text("not a valid key!"))), never_copy).is_err());
        assert_eq!(fs::read(&path).unwrap(), saved);
        let before = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let mut copied = Vec::new();
        let reply = apply(&path, Request::CopyTotp { name: key() }, never_enter,
            |value| { copied.extend_from_slice(value); Ok(()) }).unwrap();
        let after = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert!(reply.get("code").is_none());
        assert!([before, after].iter().any(|t| {
            let (expected, _) = totp::code(&native_text(seed).0, *t).unwrap();
            copied == native_text(&expected).0
        }));
    }

    #[test]
    fn vault_value_is_encrypted_and_only_copy_opens_it() {
        let profile = TestDir::new();
        let other = TestDir::new();
        let path = profile.path().join(VAULT_FILE);
        let original = b"s\0y\0n\0t\0h\0e\0t\0i\0c\0";
        let new_value = b"t\0e\0s\0t\0";
        let reply = apply(
            &path,
            Request::Add {
                name: "note".into(),
            },
            |_, replacing| {
                assert!(!replacing);
                Ok(Some(Secret(original.to_vec())))
            },
            never_copy,
        )
        .unwrap();
        assert_eq!(reply["names"], json!(["note"]));
        assert!(!fs::read(&path)
            .unwrap()
            .windows(original.len())
            .any(|window| window == original));
        let isolated = apply(
            &other.path().join(VAULT_FILE),
            Request::List {},
            never_enter,
            never_copy,
        )
        .unwrap();
        assert_eq!(isolated["names"], json!([]));

        let copy = |wanted| {
            apply(
                &path,
                Request::Copy {
                    name: "note".into(),
                },
                never_enter,
                |bytes| {
                    assert_eq!(bytes, wanted);
                    Ok(())
                },
            )
            .unwrap()
        };
        copy(original.as_slice());
        let cancelled = apply(
            &path,
            Request::Replace {
                name: "note".into(),
            },
            |_, _| Ok(None),
            never_copy,
        )
        .unwrap();
        assert_eq!(cancelled["cancelled"], true);
        copy(original.as_slice());
        apply(
            &path,
            Request::Replace {
                name: "note".into(),
            },
            |_, replacing| {
                assert!(replacing);
                Ok(Some(Secret(new_value.to_vec())))
            },
            never_copy,
        )
        .unwrap();
        copy(new_value.as_slice());
        let listed = apply(&path, Request::List {}, never_enter, never_copy).unwrap();
        assert_eq!(
            listed,
            json!({"ok":true,"names":["note"],"totpNames":[],"cancelled":false})
        );
        let deleted = apply(
            &path,
            Request::Delete {
                name: "note".into(),
            },
            never_enter,
            never_copy,
        )
        .unwrap();
        assert_eq!(deleted["names"], json!([]));
        assert!(apply(
            &path,
            Request::Copy {
                name: "note".into()
            },
            never_enter,
            never_copy
        )
        .is_err());
    }

    pub(in crate::shell_core::vault) static GLOBAL_LOCK_TEST_MUTEX: Mutex<()> = Mutex::new(());

    #[test]
    fn handle_request_enforces_per_profile_lock_30min_auto_lock_and_dek_encryption() {
        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile_a = TestDir::new();
        let profile_b = TestDir::new();
        let pass_a = Secret::from_utf16le_str("AlphaMasterPassphrase!123");
        let pass_b = Secret::from_utf16le_str("BravoMasterPassphrase!456");
        let t0 = Instant::now();

        // Seed a legacy DPAPI-only item in profile_a before enrolling master lock
        let vault_a = profile_a.path().join(super::super::DATA_DIR_NAME).join(VAULT_FILE);
        apply(
            &vault_a,
            Request::Generate {
                name: "legacy-entry".into(),
            },
            never_enter,
            never_copy,
        )
        .unwrap();

        // Enroll locks on both profiles independently
        let recovery_a = enroll_profile_lock(profile_a.path(), &pass_a, false, t0).unwrap();
        let _recovery_b = enroll_profile_lock(profile_b.path(), &pass_b, false, t0).unwrap();

        // Legacy entry in profile_a was migrated to `dek1:` double-sealed format!
        let migrated_map = read_entries(&vault_a).unwrap();
        assert!(migrated_map["legacy-entry"].starts_with(DEK_PREFIX));

        // While unlocked, `handle_request_at` succeeds on profile_a and generates a new `dek1:` item
        let gen_body = br#"{"action":"generate","name":"api-token"}"#;
        let ok_reply = handle_request_at(profile_a.path(), 0, gen_body, t0).unwrap();
        assert_eq!(ok_reply["names"], json!(["api-token", "legacy-entry"]));

        // Locking profile_a does NOT lock profile_b (per-profile isolation!)
        lock_profile_now(profile_a.path());
        let list_body = br#"{"action":"list"}"#;
        let err_a = handle_request_at(profile_a.path(), 0, list_body, t0).unwrap_err();
        assert!(err_a.contains("잠겨"));
        assert!(handle_request_at(profile_b.path(), 0, list_body, t0).is_ok());

        // Unlock profile_a via recovery key, verify 29m59s extends, and 30m00s auto-locks!
        unlock_profile_with_recovery_key(profile_a.path(), &recovery_a, t0).unwrap();
        let t_29m59s = t0 + std::time::Duration::from_secs(29 * 60 + 59);
        assert!(handle_request_at(profile_a.path(), 0, list_body, t_29m59s).is_ok());

        let t_expired = t_29m59s + lock::AUTO_LOCK_IDLE_DURATION;
        assert!(handle_request_at(profile_a.path(), 0, list_body, t_expired).is_err());

        // Global `lock_now()` (`WTS_SESSION_LOCK`) locks profile_b immediately too!
        lock_now();
        assert!(handle_request_at(profile_b.path(), 0, list_body, t_29m59s).is_err());
    }

    #[test]
    fn modal_ui_never_deadlocks_lock_now_or_other_profiles_and_dek_backup_blocks_downgrade() {
        use std::sync::{mpsc, Barrier};

        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile_a = TestDir::new();
        let profile_b = TestDir::new();
        let backup_dir = TestDir::new();
        let pass_a = Secret::from_utf16le_str("AlphaModalLockTestPass!123");
        let pass_b = Secret::from_utf16le_str("BravoModalLockTestPass!456");
        let t0 = Instant::now();

        let _rec_a = enroll_profile_lock(profile_a.path(), &pass_a, false, t0).unwrap();
        let _rec_b = enroll_profile_lock(profile_b.path(), &pass_b, false, t0).unwrap();

        // 1. Windows case/verbatim path normalization: locking via `\\?\` uppercase path
        // must lock the exact same profile entry opened via standard path!
        let upper_verbatim = PathBuf::from(format!(
            r"\\?\{}",
            profile_a.path().to_string_lossy().to_uppercase()
        ));
        assert_eq!(profile_lock_key(profile_a.path()), profile_lock_key(&upper_verbatim));

        // 2. Spawn a thread on Profile A that blocks inside the modal `enter_ui` callback.
        // While it is waiting in the modal dialog:
        //   - Profile B must still execute `handle_request_at` immediately without blocking!
        //   - `lock_now()` (`WTS_SESSION_LOCK`) must return immediately without deadlocking!
        //   - Once the modal dialog returns, Profile A's `reacquire_dek` must see the wiped
        //     session and fail closed WITHOUT saving the secret!
        let in_modal = Arc::new(Barrier::new(2));
        let release_modal = Arc::new(Barrier::new(2));
        let in_modal_w = Arc::clone(&in_modal);
        let release_modal_w = Arc::clone(&release_modal);
        let prof_a_path = profile_a.path().to_path_buf();

        let (done_tx, done_rx) = mpsc::channel();
        let ui_worker = std::thread::spawn(move || {
            let add_body = br#"{"action":"add","name":"modal-item"}"#;
            let res = handle_request_with_ui(
                &prof_a_path,
                add_body,
                t0,
                |_key, _replacing, _enroll| {
                    in_modal_w.wait();
                    release_modal_w.wait();
                    Ok(Some(Secret::from_utf16le_str("typed-while-screen-locked")))
                },
                never_copy,
                |_, _, _| unreachable!(),
            );
            let _ = done_tx.send(res);
        });

        // Wait until Profile A is actively parked inside the modal dialog!
        in_modal.wait();

        // Sibling Profile B is NOT blocked by Profile A's open modal dialog!
        let gen_b = handle_request_at(
            profile_b.path(),
            0,
            br#"{"action":"generate","name":"b-secret"}"#,
            t0,
        )
        .expect("profile B must not block on profile A modal UI");
        assert_eq!(gen_b["names"], json!(["b-secret"]));

        // `lock_now()` (`WTS_SESSION_LOCK`) completes in milliseconds without deadlocking!
        let lock_started = Instant::now();
        lock_now();
        assert!(lock_started.elapsed() < std::time::Duration::from_millis(200));

        // Let Profile A's modal dialog finish: saving must fail closed because DEK was wiped!
        release_modal.wait();
        let modal_outcome = done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("worker finished");
        ui_worker.join().unwrap();
        assert!(modal_outcome.is_err(), "post-lock modal commit must fail closed");
        let vault_a_path = profile_a.path().join(super::super::DATA_DIR_NAME).join(VAULT_FILE);
        assert!(read_entries(&vault_a_path).unwrap().is_empty());

        // 3. Re-unlock Profile B, export its `dek1:` entries, restore into unlocked Profile A
        // -> every restored item in Profile A is `dek1:` sealed, AND raw-DPAPI downgrade is rejected!
        unlock_profile_with_password(profile_b.path(), &pass_b, t0).unwrap();
        unlock_profile_with_password(profile_a.path(), &pass_a, t0).unwrap();

        let backup_file = backup_dir.path().join("dek-roundtrip.naruvault");
        let backup_pass = Secret::from_utf16le_str("PortableBackupPassphrase!999");
        let vault_b_path = profile_b.path().join(super::super::DATA_DIR_NAME).join(VAULT_FILE);
        let entries_b = read_entries(&vault_b_path).unwrap();
        let env_b = load_lock_envelope(profile_b.path()).unwrap().unwrap();
        let dek_b = checkout_profile_dek(profile_b.path(), &env_b, t0).unwrap();
        assert_eq!(
            backup::export_with_dek(&entries_b, &backup_pass, &backup_file, Some(&dek_b)).unwrap(),
            1
        );

        let env_a = load_lock_envelope(profile_a.path()).unwrap().unwrap();
        let dek_a = checkout_profile_dek(profile_a.path(), &env_a, t0).unwrap();
        let mut entries_a = Entries::new();
        assert_eq!(
            backup::restore_with_dek(&mut entries_a, &backup_pass, &backup_file, Some(&dek_a))
                .unwrap(),
            (1, 0)
        );
        assert!(entries_a["b-secret"].starts_with(DEK_PREFIX));
        save(&vault_a_path, &entries_a).unwrap();

        // Injecting an unprefixed raw-DPAPI value into a lock-enabled profile (`Some(&dek_a)`)
        // must be rejected (no silent downgrade fallback)!
        let downgraded = seal_with_dek("b-secret", b"p\0l\0a\0i\0n\0", false, None).unwrap();
        assert!(!downgraded.starts_with(DEK_PREFIX));
        assert!(unlock_with_dek("b-secret", &downgraded, Some(&dek_a)).is_err());
    }

    #[test]
    fn enroll_rolls_back_lock_envelope_when_migrated_vault_save_fails() {
        let profile = TestDir::new();
        let pass = Secret::from_utf16le_str("RollbackVaultPassphrase!123");
        let (envelope, _recovery) = lock::VaultKeyEnvelope::enroll(&pass, false).unwrap();
        let vault_path = profile.path().join(super::super::DATA_DIR_NAME).join(VAULT_FILE);
        let mut migrated = Entries::new();
        migrated.insert("legacy-item".to_owned(), "dek1:placeholder".to_owned());

        let err = persist_enrollment_files(
            profile.path(),
            &envelope,
            &vault_path,
            &migrated,
            |_path, _entries| Err("simulated disk full".to_owned()),
        )
        .unwrap_err();
        assert!(err.contains("simulated disk full"));
        assert!(
            !lock_envelope_path(profile.path()).exists(),
            "vault.lock.dpapi must be rolled back when migrated vault.dpapi save fails"
        );
        assert!(load_lock_envelope(profile.path()).unwrap().is_none());
    }

    #[test]
    fn lock_lifecycle_e2e_via_request_bridge_enforces_backoff_zero_plaintext_and_dek_continuity() {
        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile = TestDir::new();
        let t0 = Instant::now();

        // 1. Initial status is uninitialized
        let init = handle_request_at(profile.path(), 0, br#"{"action":"lock_status"}"#, t0).unwrap();
        assert_eq!(init["lock"]["state"], "uninitialized");
        assert_eq!(init["lock"]["remainingIdleSecs"], Value::Null);
        assert_eq!(init["lock"]["backoffRemainingSecs"], 0);

        // Helper to drive lock requests with scripted prompt responses
        let run_lock = |body: &[u8],
                        now: Instant,
                        mut responses: std::collections::VecDeque<Option<Secret>>,
                        captured_recovery: &mut Option<Secret>|
         -> Result<Value, String> {
            let mut prompt_calls = 0usize;
            let mut prompt_cb = |_t: &str, _l: &str, _a: &str| {
                prompt_calls += 1;
                Ok(responses.pop_front().unwrap_or(None))
            };
            let mut recovery_cb = |secret: &Secret| {
                *captured_recovery = Some(Secret::from_bytes(secret.as_bytes().to_vec()));
                Ok(())
            };
            let mut lock_ui = LockUiCallbacks {
                prompt: &mut prompt_cb,
                show_recovery_key: &mut recovery_cb,
            };
            handle_request_with_all_ui(
                profile.path(),
                body,
                now,
                |_, _, _| Err("unexpected item prompt".into()),
                never_copy,
                |_, _, _| Err("unexpected backup".into()),
                &mut lock_ui,
            )
        };

        // 2. Enroll cancelled -> remains uninitialized
        let mut recovery_holder = None;
        let cancelled = run_lock(
            br#"{"action":"enroll_lock"}"#,
            t0,
            std::collections::VecDeque::from([None]),
            &mut recovery_holder,
        )
        .unwrap();
        assert_eq!(cancelled["cancelled"], true);
        assert_eq!(cancelled["recoveryKeyShownNatively"], false);
        assert_eq!(cancelled["lock"]["state"], "uninitialized");
        assert!(recovery_holder.is_none());

        // 3. Enroll rejects weak password before 2nd prompt and rejects mismatched confirmation
        let weak_err = run_lock(
            br#"{"action":"enroll_lock"}"#,
            t0,
            std::collections::VecDeque::from([Some(Secret::from_utf16le_str("short"))]),
            &mut recovery_holder,
        )
        .unwrap_err();
        assert!(weak_err.contains("12자"));
        let mismatch_err = run_lock(
            br#"{"action":"enroll_lock"}"#,
            t0,
            std::collections::VecDeque::from([
                Some(Secret::from_utf16le_str("StrongMasterPass!1234")),
                Some(Secret::from_utf16le_str("DifferentMasterPass!9")),
            ]),
            &mut recovery_holder,
        )
        .unwrap_err();
        assert!(mismatch_err.contains("일치하지"));

        // 4. Enroll succeeds without `_busy` double-lock deadlock; recovery key shown natively only!
        let master1 = "StrongMasterPass!1234";
        let enrolled = run_lock(
            br#"{"action":"enroll_lock"}"#,
            t0,
            std::collections::VecDeque::from([
                Some(Secret::from_utf16le_str(master1)),
                Some(Secret::from_utf16le_str(master1)),
            ]),
            &mut recovery_holder,
        )
        .unwrap();
        assert_eq!(enrolled["ok"], true);
        assert_eq!(enrolled["cancelled"], false);
        assert_eq!(enrolled["recoveryKeyShownNatively"], true);
        assert_eq!(enrolled["lock"]["state"], "unlocked");
        assert!(enrolled["lock"]["remainingIdleSecs"].as_u64().is_some());
        let recovery_key = recovery_holder.take().expect("native recovery modal invoked");
        assert_eq!(recovery_key.as_bytes().len(), 128);
        let formatted = native::format_recovery_units_for_test(recovery_key.as_bytes()).unwrap();
        assert_eq!(formatted.len(), 66); // 64 hex chars + "\r\n"

        // Zero-Plaintext-JS: serialized response contains neither master password nor recovery key!
        let enrolled_json = serde_json::to_string(&enrolled).unwrap();
        assert!(!enrolled_json.contains(master1));
        let recovery_ascii: String = recovery_key
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| char::from(p[0]))
            .collect();
        assert!(!enrolled_json.contains(&recovery_ascii));

        // 5. Generate an item under DEK, capture its copied bytes, then lock_now
        let gen = handle_request_at(
            profile.path(),
            0,
            br#"{"action":"generate","name":"dek-secret"}"#,
            t0,
        )
        .unwrap();
        assert_eq!(gen["names"], json!(["dek-secret"]));
        let mut original_copied = Vec::new();
        handle_request_with_ui(
            profile.path(),
            br#"{"action":"copy","name":"dek-secret"}"#,
            t0,
            |_, _, _| unreachable!(),
            |bytes| {
                original_copied.extend_from_slice(bytes);
                Ok(())
            },
            |_, _, _| unreachable!(),
        )
        .unwrap();
        assert_eq!(original_copied.len(), 40);

        let locked = handle_request_at(profile.path(), 0, br#"{"action":"lock_now"}"#, t0).unwrap();
        assert_eq!(locked["lock"]["state"], "locked");
        assert!(handle_request_at(profile.path(), 0, br#"{"action":"list"}"#, t0).is_err());

        // 6. Five wrong passwords trigger persisted 15s backoff; pre-modal check blocks 6th prompt
        //    for UnlockPassword, UnlockRecovery, AND ResetMasterPassword without opening any modal!
        let wrong = "WrongPasswordAttempt!99";
        for _ in 0..5 {
            assert!(run_lock(
                br#"{"action":"unlock_password"}"#,
                t0,
                std::collections::VecDeque::from([Some(Secret::from_utf16le_str(wrong))]),
                &mut recovery_holder,
            )
            .is_err());
        }
        for action_body in [
            br#"{"action":"unlock_password"}"#.as_slice(),
            br#"{"action":"unlock_recovery"}"#.as_slice(),
            br#"{"action":"reset_master_password"}"#.as_slice(),
        ] {
            let mut prompt_opened = false;
            let mut prompt_cb = |_: &str, _: &str, _: &str| -> Result<Option<Secret>, String> {
                prompt_opened = true;
                Ok(None)
            };
            let mut recovery_cb = |_: &Secret| Ok(());
            let mut lock_ui = LockUiCallbacks {
                prompt: &mut prompt_cb,
                show_recovery_key: &mut recovery_cb,
            };
            let err = handle_request_with_all_ui(
                profile.path(),
                action_body,
                t0 + std::time::Duration::from_secs(5),
                |_, _, _| unreachable!(),
                never_copy,
                |_, _, _| unreachable!(),
                &mut lock_ui,
            )
            .unwrap_err();
            assert!(!prompt_opened, "backoff must block before opening native modal");
            assert!(err.contains("잠겼습니다"));
        }

        // 7. After 15s backoff, wrong recovery key increments failure (6th -> 30s backoff)
        let t1 = t0 + std::time::Duration::from_secs(16);
        assert!(run_lock(
            br#"{"action":"unlock_recovery"}"#,
            t1,
            std::collections::VecDeque::from([Some(Secret::from_utf16le_str(wrong))]),
            &mut recovery_holder,
        )
        .is_err());
        let st_after_rec_fail =
            handle_request_at(profile.path(), 0, br#"{"action":"lock_status"}"#, t1).unwrap();
        assert_eq!(st_after_rec_fail["lock"]["failedAttempts"], 6);
        assert!(st_after_rec_fail["lock"]["backoffRemainingSecs"].as_u64().unwrap() >= 29);

        // 8. After 30s backoff, unlock with recovery key succeeds, then reset master password
        //    preserves the existing DEK so `dek-secret` still decrypts identically!
        let t2 = t1 + std::time::Duration::from_secs(31);
        let unlocked_rec = run_lock(
            br#"{"action":"unlock_recovery"}"#,
            t2,
            std::collections::VecDeque::from([Some(Secret::from_bytes(
                recovery_key.as_bytes().to_vec(),
            ))]),
            &mut recovery_holder,
        )
        .unwrap();
        assert_eq!(unlocked_rec["lock"]["state"], "unlocked");

        let master2 = "RotatedMasterPass!5678";
        let reset_ok = run_lock(
            br#"{"action":"reset_master_password"}"#,
            t2,
            std::collections::VecDeque::from([
                Some(Secret::from_bytes(recovery_key.as_bytes().to_vec())),
                Some(Secret::from_utf16le_str(master2)),
                Some(Secret::from_utf16le_str(master2)),
            ]),
            &mut recovery_holder,
        )
        .unwrap();
        assert_eq!(reset_ok["lock"]["state"], "unlocked");

        handle_request_at(profile.path(), 0, br#"{"action":"lock_now"}"#, t2).unwrap();
        let unlocked_new = run_lock(
            br#"{"action":"unlock_password"}"#,
            t2,
            std::collections::VecDeque::from([Some(Secret::from_utf16le_str(master2))]),
            &mut recovery_holder,
        )
        .unwrap();
        assert_eq!(unlocked_new["lock"]["state"], "unlocked");

        let mut after_reset_copied = Vec::new();
        handle_request_with_ui(
            profile.path(),
            br#"{"action":"copy","name":"dek-secret"}"#,
            t2,
            |_, _, _| unreachable!(),
            |bytes| {
                after_reset_copied.extend_from_slice(bytes);
                Ok(())
            },
            |_, _, _| unreachable!(),
        )
        .unwrap();
        assert_eq!(after_reset_copied, original_copied);
    }

    #[test]
    fn concurrent_lock_now_during_modal_aborts_unlock_dek_commit_and_keeps_enroll_locked() {
        use std::sync::{mpsc, Barrier};

        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile = TestDir::new();
        let t0 = Instant::now();
        let master = "BarrierMasterPassphrase!1";

        // 1. Concurrent `lock_now` during `enroll_lock` modal completes immediately and
        //    keeps the profile locked (DEK never cached in PROFILE_LOCKS) due to `lock_epoch`!
        let in_enroll_modal = Arc::new(Barrier::new(2));
        let release_enroll_modal = Arc::new(Barrier::new(2));
        let in_e = Arc::clone(&in_enroll_modal);
        let rel_e = Arc::clone(&release_enroll_modal);
        let prof_path = profile.path().to_path_buf();
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut step = 0usize;
            let mut prompt_cb = |_: &str, _: &str, _: &str| -> Result<Option<Secret>, String> {
                step += 1;
                if step == 1 {
                    in_e.wait();
                    rel_e.wait();
                }
                Ok(Some(Secret::from_utf16le_str(master)))
            };
            let mut rec_cb = |_: &Secret| Ok(());
            let mut lock_ui = LockUiCallbacks {
                prompt: &mut prompt_cb,
                show_recovery_key: &mut rec_cb,
            };
            let out = handle_request_with_all_ui(
                &prof_path,
                br#"{"action":"enroll_lock"}"#,
                t0,
                |_, _, _| unreachable!(),
                never_copy,
                |_, _, _| unreachable!(),
                &mut lock_ui,
            );
            let _ = tx.send(out);
        });

        in_enroll_modal.wait();
        let lock_started = Instant::now();
        let lock_reply =
            handle_request_at(profile.path(), 0, br#"{"action":"lock_now"}"#, t0).unwrap();
        assert!(lock_started.elapsed() < std::time::Duration::from_millis(200));
        assert_eq!(lock_reply["ok"], true);

        release_enroll_modal.wait();
        let enroll_res = rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("enroll finished")
            .expect("enroll persisted envelope and displayed recovery key");
        worker.join().unwrap();
        assert_eq!(enroll_res["recoveryKeyShownNatively"], true);
        assert_eq!(
            enroll_res["lock"]["state"], "locked",
            "concurrent lock_now during enroll must prevent DEK from remaining unlocked"
        );
        assert!(handle_request_at(profile.path(), 0, br#"{"action":"list"}"#, t0).is_err());

        // 2. Concurrent `lock_now()` (`WTS_SESSION_LOCK`) while `unlock_password` is parked in
        //    its modal dialog MUST discard the newly unwrapped DEK and fail closed (`Locked`)!
        let in_unlock_modal = Arc::new(Barrier::new(2));
        let release_unlock_modal = Arc::new(Barrier::new(2));
        let in_u = Arc::clone(&in_unlock_modal);
        let rel_u = Arc::clone(&release_unlock_modal);
        let prof_path2 = profile.path().to_path_buf();
        let (tx2, rx2) = mpsc::channel();
        let worker2 = std::thread::spawn(move || {
            let mut prompt_cb = |_: &str, _: &str, _: &str| -> Result<Option<Secret>, String> {
                in_u.wait();
                rel_u.wait();
                Ok(Some(Secret::from_utf16le_str(master)))
            };
            let mut rec_cb = |_: &Secret| Ok(());
            let mut lock_ui = LockUiCallbacks {
                prompt: &mut prompt_cb,
                show_recovery_key: &mut rec_cb,
            };
            let out = handle_request_with_all_ui(
                &prof_path2,
                br#"{"action":"unlock_password"}"#,
                t0,
                |_, _, _| unreachable!(),
                never_copy,
                |_, _, _| unreachable!(),
                &mut lock_ui,
            );
            let _ = tx2.send(out);
        });

        in_unlock_modal.wait();
        let lock_started2 = Instant::now();
        lock_now();
        assert!(lock_started2.elapsed() < std::time::Duration::from_millis(200));

        release_unlock_modal.wait();
        let unlock_err = rx2
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("unlock finished")
            .unwrap_err();
        worker2.join().unwrap();
        assert!(
            unlock_err.contains("잠겨"),
            "unlock across concurrent lock_now must fail closed as Locked, got: {unlock_err}"
        );
        let post_status =
            handle_request_at(profile.path(), 0, br#"{"action":"lock_status"}"#, t0).unwrap();
        assert_eq!(post_status["lock"]["state"], "locked");
        assert!(handle_request_at(profile.path(), 0, br#"{"action":"list"}"#, t0).is_err());
    }

    #[test]
    fn verify_autofill_target_enforces_lock_state_origins_and_input_bounds() {
        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile = TestDir::new();
        let t0 = Instant::now();

        let ask = |payload: Value| {
            let bytes = serde_json::to_vec(&payload).unwrap();
            handle_request_at(profile.path(), 0, &bytes, t0)
        };

        // 1. Allowed on HTTPS and HTTP localhost when uninitialized
        let ok_https = ask(json!({
            "action": "verify_autofill_target",
            "saved_origin": "https://login.example.com",
            "ancestors_top_to_target": ["https://login.example.com/signin"],
            "target_is_main": true,
            "target_sandboxed_opaque": false,
            "field_type": "password"
        }))
        .unwrap();
        assert_eq!(
            ok_https,
            json!({ "ok": true, "allowed": true, "decision": "allow", "vaultLocked": false })
        );

        let ok_local = ask(json!({
            "action": "verify_autofill_target",
            "saved_origin": "http://localhost:8080",
            "ancestors_top_to_target": ["http://localhost:8080/auth"],
            "target_is_main": true,
            "target_sandboxed_opaque": false,
            "field_type": "username"
        }))
        .unwrap();
        assert_eq!(ok_local["allowed"], true);
        assert_eq!(ok_local["decision"], "allow");

        // 2. Cross-origin ancestor and opaque sandbox denied
        let cross = ask(json!({
            "action": "verify_autofill_target",
            "saved_origin": "https://bank.example.com",
            "ancestors_top_to_target": ["https://evil.example", "https://bank.example.com/login"],
            "target_is_main": false,
            "target_sandboxed_opaque": false,
            "field_type": "password"
        }))
        .unwrap();
        assert_eq!(cross["allowed"], false);
        assert_eq!(cross["decision"], "deny_cross_origin_ancestor");

        let opaque = ask(json!({
            "action": "verify_autofill_target",
            "saved_origin": "https://bank.example.com",
            "ancestors_top_to_target": ["https://bank.example.com/login"],
            "target_is_main": true,
            "target_sandboxed_opaque": true,
            "field_type": "totp_code"
        }))
        .unwrap();
        assert_eq!(opaque["allowed"], false);
        assert_eq!(opaque["decision"], "deny_opaque_sandbox");

        // 3. When Vault is locked, `allowed` MUST ALWAYS be `false` even for a valid HTTPS frame!
        let pass = Secret::from_utf16le_str("AutofillLockGuardPass!123");
        enroll_profile_lock(profile.path(), &pass, false, t0).unwrap();
        lock_profile_now(profile.path());
        let while_locked = ask(json!({
            "action": "verify_autofill_target",
            "saved_origin": "https://login.example.com",
            "ancestors_top_to_target": ["https://login.example.com/signin"],
            "target_is_main": true,
            "target_sandboxed_opaque": false,
            "field_type": "password"
        }))
        .unwrap();
        assert_eq!(while_locked["vaultLocked"], true);
        assert_eq!(while_locked["allowed"], false);

        // 4. Input bounds & control/BiDi sanitization rejected fail-closed
        assert!(ask(json!({
            "action": "verify_autofill_target",
            "saved_origin": "https://login.example.com",
            "ancestors_top_to_target": [],
            "target_is_main": true,
            "target_sandboxed_opaque": false,
            "field_type": "password"
        }))
        .is_err());

        let too_many: Vec<String> = (0..9)
            .map(|_| "https://login.example.com".to_owned())
            .collect();
        assert!(ask(json!({
            "action": "verify_autofill_target",
            "saved_origin": "https://login.example.com",
            "ancestors_top_to_target": too_many,
            "target_is_main": false,
            "target_sandboxed_opaque": false,
            "field_type": "password"
        }))
        .is_err());

        let too_long = format!("https://login.example.com/{}", "a".repeat(250));
        assert!(ask(json!({
            "action": "verify_autofill_target",
            "saved_origin": too_long,
            "ancestors_top_to_target": ["https://login.example.com"],
            "target_is_main": true,
            "target_sandboxed_opaque": false,
            "field_type": "password"
        }))
        .is_err());

        // BiDi override U+202E and control char rejected
        assert!(ask(json!({
            "action": "verify_autofill_target",
            "saved_origin": "https://login.example.com/\u{202E}evil",
            "ancestors_top_to_target": ["https://login.example.com"],
            "target_is_main": true,
            "target_sandboxed_opaque": false,
            "field_type": "password"
        }))
        .is_err());

        assert!(ask(json!({
            "action": "verify_autofill_target",
            "saved_origin": "https://login.example.com",
            "ancestors_top_to_target": ["https://login.example.com\n"],
            "target_is_main": true,
            "target_sandboxed_opaque": false,
            "field_type": "password"
        }))
        .is_err());
    }

    #[test]
    fn commit_import_rolls_back_vault_entries_when_save_origins_fails() {
        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile = TestDir::new();
        let vp = profile.path().join(super::super::DATA_DIR_NAME).join(VAULT_FILE);
        let mut initial = Entries::new();
        initial.insert(
            "Existing".to_owned(),
            seal_with_dek("Existing", Secret::from_utf16le_str("KeepMe!1").as_bytes(), false, None)
                .unwrap(),
        );
        save(&vp, &initial).unwrap();

        let csv = concat!(
            "Title,URL,Username,Password,OTPAuth\n",
            "AlphaSite,https://alpha.example/login,alice,Str0ng!Pass#1234,GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ\n"
        );
        let origins_before = health::load_origins(profile.path()).unwrap();
        let (_, batch) = importers::parse_and_stage_import(
            csv.as_bytes(),
            importers::ImportFormat::OnePasswordCsv,
            &initial,
            &origins_before,
            0,
            Instant::now(),
        )
        .unwrap();

        let err = commit_staged_import_persisted(
            &vp,
            profile.path(),
            batch,
            None,
            1_700_000_000,
            save,
            |_, _| Err("simulated save_origins failure".to_owned()),
        )
        .unwrap_err();
        assert!(err.contains("simulated save_origins failure"));

        let after = read_entries(&vp).unwrap();
        assert_eq!(
            after, initial,
            "vault.dpapi must roll back cleanly when save_origins fails"
        );
        let origins_after = health::load_origins(profile.path()).unwrap();
        assert!(origins_after.bindings.is_empty());
    }

    #[test]
    fn reimporting_after_crash_between_vault_and_origins_recovers_missing_origins_without_duplicating_passwords() {
        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile = TestDir::new();
        let vp = profile.path().join(super::super::DATA_DIR_NAME).join(VAULT_FILE);
        let now = Instant::now();

        let csv_path = profile.path().join("recovery-import.csv");
        let csv_body = concat!(
            "Title,URL,Username,Password,OTPAuth\n",
            "GitHub,https://github.com/login,octocat,Str0ng!Pass#1234,GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ\n"
        );
        fs::write(&csv_path, csv_body).unwrap();

        // Simulate prior partial persistence where credentials were written but origins were lost before save_origins completed.
        let mut partial = Entries::new();
        partial.insert(
            "GitHub".to_owned(),
            seal_with_dek(
                "GitHub",
                Secret::from_utf16le_str("OriginalSavedSecret!99").as_bytes(),
                false,
                None,
            )
            .unwrap(),
        );
        partial.insert(
            "GitHub (TOTP)".to_owned(),
            seal_with_dek(
                "GitHub (TOTP)",
                Secret::from_utf16le_str("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ").as_bytes(),
                true,
                None,
            )
            .unwrap(),
        );
        save(&vp, &partial).unwrap();

        let mut dummy_prompt = |_: &str, _: &str, _: &str| Ok(None);
        let mut dummy_rec = |_: &Secret| Ok(());
        let mut lock_ui = LockUiCallbacks {
            prompt: &mut dummy_prompt,
            show_recovery_key: &mut dummy_rec,
        };

        let preview_req = br#"{"action":"preview_import","format":"onepassword_csv"}"#;
        let preview_res = handle_request_with_all_ui_and_import(
            profile.path(),
            preview_req,
            now,
            |_, _, _| unreachable!(),
            never_copy,
            |_, _, _| unreachable!(),
            |_| Ok(Some(csv_path.clone())),
            &mut lock_ui,
        )
        .unwrap();
        assert_eq!(preview_res["ok"], true);
        assert_eq!(preview_res["preview"]["summary"]["ready"], 1);
        assert_eq!(
            preview_res["preview"]["rows"][0]["reasonCode"],
            "origin_binding_recovery"
        );
        let token = preview_res["preview"]["importToken"].as_str().unwrap().to_owned();

        let commit_req =
            serde_json::to_vec(&json!({ "action": "commit_import", "import_token": token }))
                .unwrap();
        let commit_res = handle_request_with_all_ui_and_import(
            profile.path(),
            &commit_req,
            now,
            |_, _, _| unreachable!(),
            never_copy,
            |_, _, _| unreachable!(),
            |_| unreachable!(),
            &mut lock_ui,
        )
        .unwrap();
        assert_eq!(commit_res["ok"], true);
        assert_eq!(commit_res["outcome"]["imported"], 0);
        assert_eq!(commit_res["outcome"]["originsRepaired"], 2);

        // Verify password ciphertexts and counts were NOT overwritten or duplicated.
        let entries_after = read_entries(&vp).unwrap();
        assert_eq!(entries_after, partial);
        assert_eq!(entries_after.len(), 2);

        // Verify BOTH primary and companion TOTP origin bindings were recovered.
        let origins_after = health::load_origins(profile.path()).unwrap();
        assert_eq!(origins_after.bindings["GitHub"].origin, "https://github.com");
        assert_eq!(
            origins_after.bindings["GitHub"].username_label.as_deref(),
            Some("octocat")
        );
        assert_eq!(
            origins_after.bindings["GitHub (TOTP)"].origin,
            "https://github.com"
        );

        // A second re-import of the same CSV now classifies the row as duplicate (0 repaired).
        let second_preview = handle_request_with_all_ui_and_import(
            profile.path(),
            preview_req,
            now,
            |_, _, _| unreachable!(),
            never_copy,
            |_, _, _| unreachable!(),
            |_| Ok(Some(csv_path.clone())),
            &mut lock_ui,
        )
        .unwrap();
        assert_eq!(second_preview["preview"]["summary"]["ready"], 0);
        assert_eq!(second_preview["preview"]["summary"]["duplicate"], 1);
    }

    #[test]
    fn generate_passphrase_request_seals_natively_without_returning_plaintext() {
        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile = TestDir::new();
        let t0 = Instant::now();
        let pass = Secret::from_utf16le_str("PassphraseVaultLock!2026");
        enroll_profile_lock(profile.path(), &pass, false, t0).unwrap();

        let req = serde_json::to_vec(&json!({
            "action": "generate_passphrase",
            "name": "EmailPassphrase",
            "options": {
                "word_count": 6,
                "separator": "_",
                "capitalize": true,
                "include_number": true
            }
        }))
        .unwrap();
        let res = handle_request_at(profile.path(), 0, &req, t0).unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["names"], json!(["EmailPassphrase"]));
        assert_eq!(res["wordCount"], 6);
        assert!(res["entropyBits"].as_u64().unwrap() >= 55);

        // Verify stored secret decrypts natively to a valid 6-word + 4-digit passphrase and
        // never leaked into the JSON response (Zero-Plaintext-JS).
        let secret = checkout_secret_for_host_autofill(
            profile.path(),
            "EmailPassphrase",
            autofill_guard::AutofillFieldKind::Password,
            t0,
        )
        .unwrap();
        let units: Vec<u16> = secret
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| u16::from_le_bytes(*p))
            .collect();
        let decoded = String::from_utf16(&units).unwrap();
        assert!(decoded.len() >= passphrase::MIN_PASSPHRASE_CHARS);
        assert_eq!(decoded.split('_').count(), 7);
        let serialized_reply = serde_json::to_string(&res).unwrap();
        assert!(
            !serialized_reply.contains(&decoded),
            "generated passphrase plaintext must never appear in JS response"
        );

        // Locked Vault must fail closed on `generate_passphrase`
        lock_profile_now(profile.path());
        let second_req = serde_json::to_vec(&json!({
            "action": "generate_passphrase",
            "name": "BlockedWhileLocked"
        }))
        .unwrap();
        assert!(handle_request_at(profile.path(), 0, &second_req, t0).is_err());
    }

    #[test]
    fn set_auto_lock_timeout_enforces_lock_state_bounds_persistence_and_expiry() {
        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile = TestDir::new();
        let t0 = Instant::now();

        // Default status reports 1800s idleTimeoutSecs
        let init_status =
            handle_request_at(profile.path(), 0, br#"{"action":"lock_status"}"#, t0).unwrap();
        assert_eq!(init_status["lock"]["idleTimeoutSecs"], 1800);

        let master = Secret::from_utf16le_str("AutoLockTimeoutMaster!2026");
        enroll_profile_lock(profile.path(), &master, false, t0).unwrap();

        // Reject out-of-range values fail-closed
        assert!(handle_request_at(
            profile.path(),
            0,
            br#"{"action":"set_auto_lock_timeout","idle_secs":299}"#,
            t0
        )
        .is_err());
        assert!(handle_request_at(
            profile.path(),
            0,
            br#"{"action":"set_auto_lock_timeout","idle_secs":3601}"#,
            t0
        )
        .is_err());

        // Reject when Vault is locked
        lock_profile_now(profile.path());
        assert!(handle_request_at(
            profile.path(),
            0,
            br#"{"action":"set_auto_lock_timeout","idle_secs":300}"#,
            t0
        )
        .is_err());

        // Unlock and update to 300s (5 minutes) -> persists to vault.lock.dpapi & enforces expiry
        unlock_profile_with_password(profile.path(), &master, t0).unwrap();
        let updated = handle_request_at(
            profile.path(),
            0,
            br#"{"action":"set_auto_lock_timeout","idle_secs":300}"#,
            t0,
        )
        .unwrap();
        assert_eq!(updated["ok"], true);
        assert_eq!(updated["lock"]["state"], "unlocked");
        assert_eq!(updated["lock"]["idleTimeoutSecs"], 300);

        let persisted = load_lock_envelope(profile.path()).unwrap().unwrap();
        assert_eq!(persisted.auto_lock_idle_secs, Some(300));

        // 299s -> still unlocked; 299s + 300s -> auto-locked!
        let still_ok = handle_request_at(
            profile.path(),
            0,
            br#"{"action":"list"}"#,
            t0 + std::time::Duration::from_secs(299),
        );
        assert!(still_ok.is_ok());

        let t_expired = t0 + std::time::Duration::from_secs(299 + 300);
        let expired_list = handle_request_at(profile.path(), 0, br#"{"action":"list"}"#, t_expired);
        assert!(expired_list.is_err());
        let expired_status =
            handle_request_at(profile.path(), 0, br#"{"action":"lock_status"}"#, t_expired)
                .unwrap();
        assert_eq!(expired_status["lock"]["state"], "locked");
        assert_eq!(expired_status["lock"]["idleTimeoutSecs"], 300);
    }

    #[test]
    fn persist_restored_backup_rolls_back_vault_dpapi_when_save_origins_fails() {
        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile = TestDir::new();
        let vp = profile.path().join(super::super::DATA_DIR_NAME).join(VAULT_FILE);
        let mut original_entries = Entries::new();
        original_entries.insert(
            "Existing".to_owned(),
            seal_with_dek(
                "Existing",
                Secret::from_utf16le_str("OriginalKeep!1").as_bytes(),
                false,
                None,
            )
            .unwrap(),
        );
        save(&vp, &original_entries).unwrap();

        let mut next_entries = original_entries.clone();
        next_entries.insert(
            "Restored".to_owned(),
            seal_with_dek(
                "Restored",
                Secret::from_utf16le_str("RestoredPass!2").as_bytes(),
                false,
                None,
            )
            .unwrap(),
        );
        let original_origins = health::VaultOriginsStore::default();
        let mut next_origins = original_origins.clone();
        next_origins.bindings.insert(
            "Restored".to_owned(),
            health::OriginBinding {
                origin: "https://restored.example".to_owned(),
                username_label: Some("bob".to_owned()),
                updated_at_unix: 1_750_000_000,
            },
        );

        let err = persist_restored_backup(
            &vp,
            profile.path(),
            &original_entries,
            &next_entries,
            &original_origins,
            &next_origins,
            save,
            |_, _| Err("simulated backup save_origins failure".to_owned()),
        )
        .unwrap_err();
        assert!(err.contains("simulated backup save_origins failure"));

        let after = read_entries(&vp).unwrap();
        assert_eq!(
            after, original_entries,
            "vault.dpapi must roll back cleanly if save_origins fails during backup restore"
        );
    }

    #[test]
    fn inspect_backup_header_request_routes_through_backup_action() {
        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile = TestDir::new();
        let t0 = Instant::now();
        let res = handle_request_with_ui(
            profile.path(),
            br#"{"action":"inspect_backup_header"}"#,
            t0,
            |_, _, _| unreachable!(),
            never_copy,
            |_path, operation, _reacquire| {
                assert!(matches!(operation, BackupRequest::InspectBackupHeader {}));
                Ok(json!({
                    "ok": true,
                    "cancelled": false,
                    "header": {
                        "formatVersion": 3,
                        "fileBytes": 256,
                        "includesOrigins": true,
                        "supportsTotp": true
                    }
                }))
            },
        )
        .unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["header"]["formatVersion"], 3);
        assert_eq!(res["header"]["includesOrigins"], true);
    }

    #[test]
    fn set_profile_auto_lock_timeout_rejects_locked_epoch_without_mutating_envelope() {
        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile = TestDir::new();
        let master = Secret::from_utf16le_str("AuditFixPassphrase!2026");
        let t0 = Instant::now();
        enroll_profile_lock(profile.path(), &master, false, t0).unwrap();

        let applied = handle_request_at(
            profile.path(),
            0,
            br#"{"action":"set_auto_lock_timeout","idle_secs":600}"#,
            t0 + std::time::Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(applied["lock"]["idleTimeoutSecs"], 600);

        lock_profile_now(profile.path());
        let err = handle_request_at(
            profile.path(),
            0,
            br#"{"action":"set_auto_lock_timeout","idle_secs":900}"#,
            t0 + std::time::Duration::from_secs(2),
        )
        .unwrap_err();
        assert!(err.contains("잠겨"), "err={err}");

        let env = load_lock_envelope(profile.path()).unwrap().unwrap();
        assert_eq!(env.auto_lock_idle_secs, Some(600));
    }

    struct MockHelloAuth {
        available: bool,
        outcome: Mutex<windows_hello::HelloVerifyOutcome>,
        on_prompt: Option<Box<dyn Fn() + Send + Sync>>,
    }

    impl windows_hello::HelloAuthenticator for MockHelloAuth {
        fn is_available(&self) -> bool {
            self.available
        }

        fn verify_user_presence(
            &self,
            _prompt_caption: &str,
            _prompt_message: &str,
        ) -> windows_hello::HelloVerifyOutcome {
            if let Some(hook) = &self.on_prompt {
                hook();
            }
            *self
                .outcome
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }
    }

    #[test]
    fn hello_unlock_wraps_dek_enforces_backoff_and_rejects_stale_lock_epoch() {
        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile = TestDir::new();
        let master = Secret::from_utf16le_str("WindowsHelloMasterPass!2026");
        let t0 = Instant::now();
        let recovery = enroll_profile_lock(profile.path(), &master, false, t0).unwrap();

        let status0 = lock_status_snapshot(profile.path(), t0).unwrap();
        assert_eq!(status0["hasWindowsHello"], false);
        assert!(status0["windowsHelloAvailable"].is_boolean());

        // Configure Windows Hello while unlocked
        let ok_auth = MockHelloAuth {
            available: true,
            outcome: Mutex::new(windows_hello::HelloVerifyOutcome::Verified),
            on_prompt: None,
        };
        let enabled = configure_profile_windows_hello(profile.path(), true, &ok_auth, t0).unwrap();
        assert_eq!(enabled["lock"]["hasWindowsHello"], true);
        let env = load_lock_envelope(profile.path()).unwrap().unwrap();
        assert!(env.hello_slot.is_some());

        // Lock and unlock via Windows Hello
        lock_profile_now(profile.path());
        assert_eq!(
            lock_status_snapshot(profile.path(), t0).unwrap()["state"],
            "locked"
        );
        assert!(unlock_profile_with_windows_hello(profile.path(), &ok_auth, t0).unwrap());
        assert_eq!(
            lock_status_snapshot(profile.path(), t0).unwrap()["state"],
            "unlocked"
        );

        // Concurrent lock_now() firing DURING blocking OS prompt must not deadlock
        // and must reject stale lock_epoch (fail-closed)
        lock_profile_now(profile.path());
        let profile_for_hook = profile.path().to_path_buf();
        let racing_auth = MockHelloAuth {
            available: true,
            outcome: Mutex::new(windows_hello::HelloVerifyOutcome::Verified),
            on_prompt: Some(Box::new(move || {
                // Simulates WTS_SESSION_LOCK firing while Windows Hello modal is open.
                lock_profile_now(&profile_for_hook);
            })),
        };
        assert_eq!(
            unlock_profile_with_windows_hello(profile.path(), &racing_auth, t0).unwrap_err(),
            lock::VaultLockError::Locked
        );
        assert_eq!(
            lock_status_snapshot(profile.path(), t0).unwrap()["state"],
            "locked"
        );

        // 5 consecutive Hello failures trigger 15s exponential backoff; Cancelled cannot bypass
        let fail_auth = MockHelloAuth {
            available: true,
            outcome: Mutex::new(windows_hello::HelloVerifyOutcome::Failed),
            on_prompt: None,
        };
        for _ in 0..5 {
            assert_eq!(
                unlock_profile_with_windows_hello(profile.path(), &fail_auth, t0).unwrap_err(),
                lock::VaultLockError::InvalidCredentials
            );
        }
        let cancel_auth = MockHelloAuth {
            available: true,
            outcome: Mutex::new(windows_hello::HelloVerifyOutcome::Cancelled),
            on_prompt: None,
        };
        assert!(matches!(
            unlock_profile_with_windows_hello(
                profile.path(),
                &cancel_auth,
                t0 + std::time::Duration::from_secs(5),
            ),
            Err(lock::VaultLockError::Backoff {
                failed_attempts: 5,
                ..
            })
        ));

        // After backoff expires, Cancelled returns Ok(false) without recording a failure,
        // and Verified returns Ok(true) and unlocks cleanly.
        let t_after = t0 + std::time::Duration::from_secs(20);
        assert!(!unlock_profile_with_windows_hello(profile.path(), &cancel_auth, t_after).unwrap());
        assert_eq!(
            lock_status_snapshot(profile.path(), t_after).unwrap()["state"],
            "locked"
        );
        assert!(unlock_profile_with_windows_hello(profile.path(), &ok_auth, t_after).unwrap());

        // Master password reset via recovery key clears hello_slot (Amendment #6)
        let new_master = Secret::from_utf16le_str("RotatedHelloMasterPass!2027");
        reset_profile_master_password(profile.path(), &recovery, &new_master, t_after).unwrap();
        let env_after_reset = load_lock_envelope(profile.path()).unwrap().unwrap();
        assert!(env_after_reset.hello_slot.is_none());
        assert!(!env_after_reset.has_windows_hello_slot());
    }

    #[test]
    fn vault_passkey_e2ee_sync_actions_and_live_totp_checkout() {
        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile = TestDir::new();
        let master = Secret::from_utf16le_str("SyncAndTotpMasterPass!2026");
        let t0 = Instant::now();
        enroll_profile_lock(profile.path(), &master, false, t0).unwrap();

        // Add password + TOTP entries and bind origins
        let add_pw = handle_request_with_ui(
            profile.path(),
            br#"{"action":"add","name":"GitHub"}"#,
            t0,
            |_, _, _| Ok(Some(Secret::from_utf16le_str("TopSecretPass!99"))),
            never_copy,
            |_, _, _| unreachable!(),
        )
        .unwrap();
        assert_eq!(add_pw["ok"], true);

        let add_totp = handle_request_with_ui(
            profile.path(),
            br#"{"action":"add_totp","name":"GitHub TOTP"}"#,
            t0,
            |_, _, _| Ok(Some(Secret::from_utf16le_str("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"))),
            never_copy,
            |_, _, _| unreachable!(),
        )
        .unwrap();
        assert_eq!(add_totp["ok"], true);

        handle_request_at(
            profile.path(),
            0,
            br#"{"action":"bind_origin","name":"GitHub","origin":"https://github.com","username_label":"alice"}"#,
            t0,
        )
        .unwrap();
        handle_request_at(
            profile.path(),
            0,
            br#"{"action":"bind_origin","name":"GitHub TOTP","origin":"https://github.com"}"#,
            t0,
        )
        .unwrap();

        // checkout_live_totp_code enforces kind == "totp" AND canonical origin match (fail-closed)
        // RFC 6238 SHA-1 test vector at t = 59s -> "287082" (Wait: key "12345678901234567890" = GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ, 6-digit = 287082)
        let totp_secret =
            checkout_live_totp_code(profile.path(), "GitHub TOTP", "https://github.com:443", 59)
                .unwrap();
        let units: Vec<u16> = totp_secret
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let decoded_code = String::from_utf16(&units).unwrap();
        assert_eq!(decoded_code, "287082");

        // Wrong origin fails closed
        assert!(checkout_live_totp_code(
            profile.path(),
            "GitHub TOTP",
            "https://evil.example",
            59
        )
        .is_err());
        // Password entry fails closed (kind != "totp")
        assert!(
            checkout_live_totp_code(profile.path(), "GitHub", "https://github.com", 59).is_err()
        );

        // Passkey metadata CRUD via JSON actions
        let reg = handle_request_at(
            profile.path(),
            0,
            br#"{"action":"register_passkey_meta","rp_id":"github.com","origin":"https://github.com","credential_id_b64url":"CredID_0123456789_abcd","user_display_name":"Alice"}"#,
            t0,
        )
        .unwrap();
        assert_eq!(reg["ok"], true);
        let pk_id = reg["passkey"]["id"].as_str().unwrap().to_owned();

        let listed = handle_request_at(profile.path(), 0, br#"{"action":"list_passkeys"}"#, t0)
            .unwrap();
        assert_eq!(listed["passkeys"].as_array().unwrap().len(), 1);

        // Export E2EE sync envelope (auto-increments version to 1; zero plaintext in response)
        let exported = handle_request_at(
            profile.path(),
            0,
            br#"{"action":"export_sync_envelope","account_id":"acct-1","object_id":"vault-primary"}"#,
            t0,
        )
        .unwrap();
        assert_eq!(exported["ok"], true);
        assert_eq!(exported["version"], 1);
        assert_eq!(exported["entryCount"], 2);
        assert_eq!(exported["passkeyCount"], 1);
        let exported_text = exported.to_string();
        assert!(!exported_text.contains("TopSecretPass!99"));
        assert!(!exported_text.contains("GEZDGNBVGY3TQOJQ"));

        // Second export auto-increments version to 2
        let exported2 = handle_request_at(
            profile.path(),
            0,
            br#"{"action":"export_sync_envelope","account_id":"acct-1","object_id":"vault-primary"}"#,
            t0,
        )
        .unwrap();
        assert_eq!(exported2["version"], 2);

        // Importing stale version 1 with client-forged min_version: 0 MUST fail closed due to host persisted_version == 2!
        let stale_import = json!({
            "action": "import_sync_envelope",
            "account_id": "acct-1",
            "object_id": "vault-primary",
            "min_version": 0,
            "envelope": exported["envelope"],
        });
        assert!(handle_request_at(
            profile.path(),
            0,
            serde_json::to_vec(&stale_import).unwrap().as_slice(),
            t0,
        )
        .is_err());

        // Importing version 2 succeeds cleanly
        let ok_import = json!({
            "action": "import_sync_envelope",
            "account_id": "acct-1",
            "object_id": "vault-primary",
            "envelope": exported2["envelope"],
        });
        let imported = handle_request_at(
            profile.path(),
            0,
            serde_json::to_vec(&ok_import).unwrap().as_slice(),
            t0,
        )
        .unwrap();
        assert_eq!(imported["ok"], true);
        assert_eq!(imported["conflictsPreserved"], 0);
        assert_eq!(imported["tombstonesApplied"], 0);

        // Delete passkey metadata
        let del = handle_request_at(
            profile.path(),
            0,
            serde_json::to_vec(&json!({ "action": "delete_passkey_meta", "id": pk_id }))
                .unwrap()
                .as_slice(),
            t0,
        )
        .unwrap();
        assert_eq!(del["deleted"], true);
        assert!(del["passkeys"].as_array().unwrap().is_empty());

        // M-6: LockRequest::UnlockWindowsHello returns cancelled: true without recording failure
        let ok_auth = MockHelloAuth {
            available: true,
            outcome: Mutex::new(windows_hello::HelloVerifyOutcome::Verified),
            on_prompt: None,
        };
        let mut noop_prompt = |_t: &str, _l: &str, _a: &str| Ok(None);
        let mut noop_recovery = |_s: &Secret| Ok(());
        let mut lock_ui = LockUiCallbacks {
            prompt: &mut noop_prompt,
            show_recovery_key: &mut noop_recovery,
        };
        let enrolled_hello = handle_lock_modal_request(
            profile.path(),
            &profile_lock_key(profile.path()),
            LockRequest::ConfigureWindowsHello { enabled: true },
            t0,
            &mut lock_ui,
            &ok_auth,
        )
        .unwrap();
        assert_eq!(enrolled_hello["ok"], true);
        lock_profile_now(profile.path());
        let cancel_auth = MockHelloAuth {
            available: true,
            outcome: Mutex::new(windows_hello::HelloVerifyOutcome::Cancelled),
            on_prompt: None,
        };
        let hello_cancel_res = handle_lock_modal_request(
            profile.path(),
            &profile_lock_key(profile.path()),
            LockRequest::UnlockWindowsHello {},
            t0,
            &mut lock_ui,
            &cancel_auth,
        )
        .unwrap();
        assert_eq!(hello_cancel_res["ok"], true);
        assert_eq!(hello_cancel_res["cancelled"], true);
        assert_eq!(hello_cancel_res["lock"]["state"], "locked");
        assert_eq!(hello_cancel_res["lock"]["failedAttempts"], 0);

        let hello_ok_res = handle_lock_modal_request(
            profile.path(),
            &profile_lock_key(profile.path()),
            LockRequest::UnlockWindowsHello {},
            t0,
            &mut lock_ui,
            &ok_auth,
        )
        .unwrap();
        assert_eq!(hello_ok_res["cancelled"], false);
        assert_eq!(hello_ok_res["lock"]["state"], "unlocked");

        // M-3: Unbound local entry does not clobber remote updates or tombstones on import_sync_envelope
        let dek = checkout_profile_dek(
            profile.path(),
            &load_lock_envelope(profile.path()).unwrap().unwrap(),
            t0,
        )
        .unwrap();
        let data_dir = profile.path().join(super::super::DATA_DIR_NAME);
        let vault_path = data_dir.join(VAULT_FILE);
        handle_request_with_ui(
            profile.path(),
            br#"{"action":"add","name":"UnboundNote"}"#,
            t0,
            |_, _, _| Ok(Some(Secret::from_utf16le_str("LocalOldSecret"))),
            never_copy,
            |_, _, _| unreachable!(),
        )
        .unwrap();

        // B-1: checkout_live_totp_for_host validates standalone + origin-mismatch fail-closed
        let host_totp =
            checkout_live_totp_for_host(profile.path(), "GitHub TOTP", "https://github.com:443", 59)
                .unwrap();
        let host_units: Vec<u16> = host_totp
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        assert_eq!(String::from_utf16(&host_units).unwrap(), "287082");
        assert!(checkout_live_totp_for_host(
            profile.path(),
            "GitHub TOTP",
            "https://evil.example",
            59,
        )
        .is_err());
        let persisted_v = sync_crypto::get_last_sync_version(
            profile.path(),
            "acct-1",
            "vault-primary",
        )
        .unwrap();
        let local_unbound_ts = health::load_origins(profile.path())
            .unwrap()
            .entry_timestamps
            .get("UnboundNote")
            .copied()
            .expect("UnboundNote should persist entry_timestamps");
        let newer_tomb_ts = local_unbound_ts.saturating_add(60);
        let stale_remote_snap = sync_crypto::VaultSyncSnapshot {
            schema_version: sync_crypto::SYNC_FORMAT_VERSION,
            exported_at_unix: 1000,
            entries: vec![sync_crypto::SyncEntryRecord {
                name: "UnboundNote".to_owned(),
                kind: "password".to_owned(),
                origin: None,
                username_label: None,
                value_b64: String::new(),
                updated_at_unix: 1000,
                deleted: true,
            }],
            passkeys: Vec::new(),
        };
        let stale_remote_env = sync_crypto::seal_sync_envelope(
            &dek,
            "acct-1",
            "vault-primary",
            persisted_v + 1,
            &stale_remote_snap,
        )
        .unwrap();
        let stale_import = handle_request_at(
            profile.path(),
            0,
            serde_json::to_vec(&json!({
                "action": "import_sync_envelope",
                "account_id": "acct-1",
                "object_id": "vault-primary",
                "envelope": stale_remote_env,
            }))
            .unwrap()
            .as_slice(),
            t0,
        )
        .unwrap();
        // Persistent unbound timestamp protects newer local entry against older remote tombstone.
        assert_eq!(stale_import["tombstonesApplied"], 0);
        assert!(read_entries(&vault_path).unwrap().contains_key("UnboundNote"));

        let remote_snap = sync_crypto::VaultSyncSnapshot {
            schema_version: sync_crypto::SYNC_FORMAT_VERSION,
            exported_at_unix: newer_tomb_ts,
            entries: vec![sync_crypto::SyncEntryRecord {
                name: "UnboundNote".to_owned(),
                kind: "password".to_owned(),
                origin: None,
                username_label: None,
                value_b64: String::new(),
                updated_at_unix: newer_tomb_ts,
                deleted: true,
            }],
            passkeys: Vec::new(),
        };
        let remote_env = sync_crypto::seal_sync_envelope(
            &dek,
            "acct-1",
            "vault-primary",
            persisted_v + 2,
            &remote_snap,
        )
        .unwrap();
        let tombstone_import = handle_request_at(
            profile.path(),
            0,
            serde_json::to_vec(&json!({
                "action": "import_sync_envelope",
                "account_id": "acct-1",
                "object_id": "vault-primary",
                "envelope": remote_env,
            }))
            .unwrap()
            .as_slice(),
            t0,
        )
        .unwrap();
        assert_eq!(tombstone_import["tombstonesApplied"], 1);
        assert_eq!(tombstone_import["conflictsPreserved"], 0);
        let after_entries = read_entries(&vault_path).unwrap();
        assert!(!after_entries.contains_key("UnboundNote"));
        let after_origins = health::load_origins(profile.path()).unwrap();
        assert!(!after_origins.entry_timestamps.contains_key("UnboundNote"));
        assert_eq!(after_origins.tombstones.get("UnboundNote").copied(), Some(newer_tomb_ts));
    }

    #[test]
    fn v140_lock_free_cas_server_sync_with_conflict_merge_unbound_timestamps_and_tombstones() {
        use crate::device_service::vault_sync_client::{
            DeleteVaultSyncResultDto, VaultSyncClientError, VaultSyncEnvelopeWire, VaultSyncRecordDto,
            VaultSyncTransport,
        };
        use std::sync::Mutex as StdMutex;

        struct MockSyncServer {
            profile_dir: PathBuf,
            state: StdMutex<(Option<VaultSyncRecordDto>, usize)>,
        }

        impl MockSyncServer {
            fn assert_no_vault_busy_lock_held(&self) {
                let key = profile_lock_key(&self.profile_dir);
                let busy = profile_busy_mutex(&key);
                assert!(
                    busy.try_lock().is_ok(),
                    "VaultSyncTransport must NEVER be called while PROFILE_BUSY is held"
                );
            }
        }

        impl VaultSyncTransport for MockSyncServer {
            fn fetch_envelope(
                &self,
                object_id: &str,
            ) -> Result<Option<VaultSyncRecordDto>, VaultSyncClientError> {
                self.assert_no_vault_busy_lock_held();
                let guard = self.state.lock().unwrap();
                Ok(guard
                    .0
                    .as_ref()
                    .filter(|rec| rec.object_id == object_id)
                    .cloned())
            }

            fn put_envelope_cas(
                &self,
                object_id: &str,
                expected_version: u64,
                envelope: &VaultSyncEnvelopeWire,
            ) -> Result<VaultSyncRecordDto, VaultSyncClientError> {
                self.assert_no_vault_busy_lock_held();
                let mut guard = self.state.lock().unwrap();
                let current_v = guard.0.as_ref().map_or(0, |r| r.version);
                if expected_version != current_v {
                    return Err(VaultSyncClientError::Conflict {
                        current_version: Some(current_v),
                        message: "version_conflict".into(),
                    });
                }
                let rec = VaultSyncRecordDto {
                    object_id: object_id.to_owned(),
                    version: envelope.version,
                    updated_at: 1_800_000_000 + envelope.version,
                    updated_by_device: "desk-1".to_owned(),
                    wire_bytes: 512,
                    envelope: envelope.clone(),
                };
                guard.0 = Some(rec.clone());
                guard.1 += 1;
                Ok(rec)
            }

            fn delete_envelope(
                &self,
                _object_id: &str,
                _expected_version: u64,
            ) -> Result<DeleteVaultSyncResultDto, VaultSyncClientError> {
                unreachable!("not used")
            }
        }

        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile = TestDir::new();
        let t0 = Instant::now();
        let master = Secret("MasterLockSyncTest-2026!!".encode_utf16().flat_map(u16::to_le_bytes).collect());
        let _recovery = enroll_profile_lock(profile.path(), &master, false, t0).unwrap();

        // 1. Add bound & unbound items and verify persistent entry_timestamps + tombstones.
        handle_request_with_all_ui(
            profile.path(),
            br#"{"action":"add","name":"LocalUnbound"}"#,
            t0,
            |_, _, _| Ok(Some(Secret("unbound-secret-1".encode_utf16().flat_map(u16::to_le_bytes).collect()))),
            |_| Ok(()),
            |_, _, _| unreachable!(),
            &mut LockUiCallbacks {
                prompt: &mut |_, _, _| Err("unexpected".into()),
                show_recovery_key: &mut |_| Err("unexpected".into()),
            },
        )
        .unwrap();
        handle_request_with_all_ui(
            profile.path(),
            br#"{"action":"add","name":"DeleteMe"}"#,
            t0,
            |_, _, _| Ok(Some(Secret("doomed-secret".encode_utf16().flat_map(u16::to_le_bytes).collect()))),
            |_| Ok(()),
            |_, _, _| unreachable!(),
            &mut LockUiCallbacks {
                prompt: &mut |_, _, _| Err("unexpected".into()),
                show_recovery_key: &mut |_| Err("unexpected".into()),
            },
        )
        .unwrap();
        let origins_after_add = health::load_origins(profile.path()).unwrap();
        assert!(origins_after_add.entry_timestamps.contains_key("LocalUnbound"));
        assert!(origins_after_add.entry_timestamps.contains_key("DeleteMe"));

        handle_request_at(
            profile.path(),
            0,
            br#"{"action":"delete","name":"DeleteMe"}"#,
            t0,
        )
        .unwrap();
        let origins_after_del = health::load_origins(profile.path()).unwrap();
        assert!(!origins_after_del.entry_timestamps.contains_key("DeleteMe"));
        assert!(origins_after_del.tombstones.contains_key("DeleteMe"));

        // 2. Seed a remote version-1 envelope with an extra item BEFORE pushing -> forces 409 conflict retry.
        let dek = checkout_profile_dek(
            profile.path(),
            &load_lock_envelope(profile.path()).unwrap().unwrap(),
            t0,
        )
        .unwrap();
        let remote_snap = sync_crypto::VaultSyncSnapshot {
            schema_version: sync_crypto::SYNC_FORMAT_VERSION,
            exported_at_unix: 1_900_000_000,
            entries: vec![sync_crypto::SyncEntryRecord {
                name: "RemoteShared".to_owned(),
                kind: "password".to_owned(),
                origin: Some("https://remote.example".to_owned()),
                username_label: Some("remote@example.com".to_owned()),
                value_b64: STANDARD.encode(
                    "remote-pass-2026"
                        .encode_utf16()
                        .flat_map(u16::to_le_bytes)
                        .collect::<Vec<u8>>(),
                ),
                updated_at_unix: 1_900_000_000,
                deleted: false,
            }],
            passkeys: Vec::new(),
        };
        let remote_env =
            sync_crypto::seal_sync_envelope(&dek, "acct-1", "default", 1, &remote_snap).unwrap();
        let server = MockSyncServer {
            profile_dir: profile.path().to_path_buf(),
            state: StdMutex::new((
                Some(VaultSyncRecordDto {
                    object_id: "default".to_owned(),
                    version: 1,
                    updated_at: 1_900_000_000,
                    updated_by_device: "laptop-1".to_owned(),
                    wire_bytes: 512,
                    envelope: sync_env_to_wire(remote_env),
                }),
                0,
            )),
        };

        let synced = sync_vault_now_with_transport(
            profile.path(),
            "acct-1",
            "default",
            &server,
            t0,
        )
        .unwrap();
        assert_eq!(synced["version"], 2);
        assert_eq!(synced["conflictRetries"], 1);
        assert_eq!(synced["added"], 1);
        assert!(synced["names"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "LocalUnbound"));
        assert!(synced["names"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "RemoteShared"));

        // 3. Reject remote rollback on pull (`version 1 < persisted 2`).
        {
            let mut st = server.state.lock().unwrap();
            let v1_env =
                sync_crypto::seal_sync_envelope(&dek, "acct-1", "default", 1, &remote_snap).unwrap();
            st.0.as_mut().unwrap().version = 1;
            st.0.as_mut().unwrap().envelope = sync_env_to_wire(v1_env);
        }
        let pull_err =
            sync_vault_pull_with_transport(profile.path(), "acct-1", "default", &server, t0)
                .unwrap_err();
        assert!(pull_err.contains("롤백"));
    }

    #[test]
    fn v140_identity_card_guard_and_webauthn_dispatch_enforce_security_boundaries() {
        use webauthn_win::{
            GetAssertionResult, MakeCredentialResult, PreparedGetAssertion,
            PreparedMakeCredential, WebAuthnBridge, WebAuthnError,
        };

        struct MockWebAuthn<'a> {
            lock_on_prompt: Option<&'a Path>,
        }

        impl WebAuthnBridge for MockWebAuthn<'_> {
            fn is_available(&self) -> bool {
                true
            }
            fn api_version(&self) -> u32 {
                webauthn_win::WEBAUTHN_API_VERSION_6
            }
            fn make_credential(
                &self,
                _owner_hwnd: isize,
                input: &PreparedMakeCredential,
            ) -> Result<MakeCredentialResult, WebAuthnError> {
                if let Some(dir) = self.lock_on_prompt {
                    lock_profile_now(dir);
                }
                Ok(MakeCredentialResult {
                    rp_id: input.rp_id.clone(),
                    origin: input.origin.clone(),
                    credential_id_b64url: "cred_id_0123456789abcdef".to_owned(),
                    client_data_json_b64url: "Y2xpZW50".to_owned(),
                    attestation_object_b64url: "YXR0ZXN0".to_owned(),
                    authenticator_data_b64url: "YXV0aA".to_owned(),
                    format_type: "none".to_owned(),
                    resident_key: Some(true),
                    used_transport: Some(4),
                })
            }
            fn get_assertion(
                &self,
                _owner_hwnd: isize,
                input: &PreparedGetAssertion,
            ) -> Result<GetAssertionResult, WebAuthnError> {
                Ok(GetAssertionResult {
                    rp_id: input.rp_id.clone(),
                    origin: input.origin.clone(),
                    credential_id_b64url: "cred_id_0123456789abcdef".to_owned(),
                    client_data_json_b64url: "Y2xpZW50".to_owned(),
                    authenticator_data_b64url: "YXV0aA".to_owned(),
                    signature_b64url: "c2ln".to_owned(),
                    user_handle_b64url: Some("dXNlcg".to_owned()),
                    used_transport: Some(4),
                })
            }
        }

        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile = TestDir::new();
        let t0 = Instant::now();
        let master = Secret("Track4SecurityTest-2026!".encode_utf16().flat_map(u16::to_le_bytes).collect());
        let _recovery = enroll_profile_lock(profile.path(), &master, false, t0).unwrap();

        // 1. Identity upsert -> list (masked) -> checkout_secret_for_host_autofill -> delete
        let up = handle_request_at(
            profile.path(),
            0,
            serde_json::to_vec(&json!({
                "action": "identity_upsert",
                "profile": {
                    "label": "개인",
                    "full_name": "Kim Naru",
                    "email": "naru@example.com",
                    "phone": "010-1234-5678",
                    "address_line1": "Sejong-daero 1",
                    "postal_code": "03171",
                    "country": "KR"
                }
            }))
            .unwrap()
            .as_slice(),
            t0,
        )
        .unwrap();
        assert_eq!(up["ok"], true);
        let id = up["profile"]["id"].as_str().unwrap().to_owned();
        let dumped = serde_json::to_string(&up).unwrap();
        assert!(!dumped.contains("Kim Naru"));

        let secret_name = checkout_secret_for_host_autofill(
            profile.path(),
            &id,
            autofill_guard::AutofillFieldKind::IdentityFullName,
            t0,
        )
        .unwrap();
        let units: Vec<u16> = secret_name
            .0
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        assert_eq!(String::from_utf16(&units).unwrap(), "Kim Naru");

        // 2. CardNumber must be rejected on non-origin checkout_secret_for_host_autofill,
        //    and card_secret_* JSON must reject PAN keys even before modal/storage.
        assert!(checkout_secret_for_host_autofill(
            profile.path(),
            "card-1",
            autofill_guard::AutofillFieldKind::CardNumber,
            t0,
        )
        .is_err());
        assert!(handle_request_at(
            profile.path(),
            0,
            br#"{"action":"card_secret_enroll_prompt","card_id":"card-1","pan":"4111111111111111"}"#,
            t0,
        )
        .is_err());
        let card_st = handle_request_at(
            profile.path(),
            0,
            br#"{"action":"card_secret_status"}"#,
            t0,
        )
        .unwrap();
        assert_eq!(card_st["hasCardSecret"], false);

        // 3. WebAuthn status + make_credential + get_assertion via MockWebAuthn
        let ok_bridge = MockWebAuthn {
            lock_on_prompt: None,
        };
        let mut unexpected_prompt = |_: &str, _: &str, _: &str| Err("unexpected".into());
        let mut unexpected_rec = |_: &Secret| Err("unexpected".into());
        let mut lock_ui = LockUiCallbacks {
            prompt: &mut unexpected_prompt,
            show_recovery_key: &mut unexpected_rec,
        };
        let st = handle_request_with_all_ui_and_import_and_hello_with_owner(
            profile.path(),
            0,
            br#"{"action":"webauthn_status"}"#,
            t0,
            |_, _, _| Err("unexpected".into()),
            |_| Err("unexpected".into()),
            |_, _, _| Err("unexpected".into()),
            |_| Err("unexpected".into()),
            &mut lock_ui,
            &windows_hello::WindowsHelloAuthenticator,
            &ok_bridge,
        )
        .unwrap();
        assert_eq!(st["available"], true);

        let mk_res = handle_request_with_all_ui_and_import_and_hello_with_owner(
            profile.path(),
            0,
            serde_json::to_vec(&json!({
                "action": "webauthn_make_credential",
                "rp_id": "example.com",
                "rp_name": "Example",
                "origin": "https://login.example.com",
                "challenge_b64url": "0123456789abcdef",
                "user_id_b64url": "dXNlci0x",
                "user_name": "alice@example.com",
                "user_display_name": "Alice"
            }))
            .unwrap()
            .as_slice(),
            t0,
            |_, _, _| Err("unexpected".into()),
            |_| Err("unexpected".into()),
            |_, _, _| Err("unexpected".into()),
            |_| Err("unexpected".into()),
            &mut lock_ui,
            &windows_hello::WindowsHelloAuthenticator,
            &ok_bridge,
        )
        .unwrap();
        assert_eq!(mk_res["passkey"]["rp_id"], "example.com");

        // Locking mid-prompt aborts registering passkey metadata (fail-closed).
        let lock_bridge = MockWebAuthn {
            lock_on_prompt: Some(profile.path()),
        };
        let before_count = passkey::load_passkeys(profile.path()).unwrap().entries.len();
        let locked_err = handle_request_with_all_ui_and_import_and_hello_with_owner(
            profile.path(),
            0,
            serde_json::to_vec(&json!({
                "action": "webauthn_make_credential",
                "rp_id": "second.example.com",
                "rp_name": "Second",
                "origin": "https://second.example.com",
                "challenge_b64url": "fedcba9876543210",
                "user_id_b64url": "dXNlci0y",
                "user_name": "bob@second.example.com",
                "user_display_name": "Bob"
            }))
            .unwrap()
            .as_slice(),
            t0,
            |_, _, _| Err("unexpected".into()),
            |_| Err("unexpected".into()),
            |_, _, _| Err("unexpected".into()),
            |_| Err("unexpected".into()),
            &mut lock_ui,
            &windows_hello::WindowsHelloAuthenticator,
            &lock_bridge,
        )
        .unwrap_err();
        assert!(locked_err.contains("잠겨"));
        assert_eq!(
            passkey::load_passkeys(profile.path()).unwrap().entries.len(),
            before_count
        );
    }

    #[test]
    fn v140_enroll_profile_lock_migrates_dpapi_identity_and_card_secret_and_guards_card_delete() {
        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let profile = TestDir::new();
        let t0 = Instant::now();

        assert_eq!(
            validate_server_sync_object_id(None).unwrap(),
            DEFAULT_SYNC_OBJECT_ID
        );

        // 1. Seed Identity & Card Secret under pre-lock DPAPI protection.
        let up = handle_request_at(
            profile.path(),
            0,
            serde_json::to_vec(&json!({
                "action": "identity_upsert",
                "profile": {
                    "label": "직장",
                    "full_name": "Kim Naru",
                    "email": "naru@example.com",
                    "phone": "010-9999-8888",
                    "address_line1": "Sejong-daero 2",
                    "postal_code": "03172",
                    "country": "KR"
                }
            }))
            .unwrap()
            .as_slice(),
            t0,
        )
        .unwrap();
        let id = up["profile"]["id"].as_str().unwrap().to_owned();

        let mut store = payment_policy::PaymentPolicyStore::new();
        store
            .upsert_card(payment_policy::CardPolicy {
                card_id: "card-1".to_owned(),
                label: "Work Card".to_owned(),
                last4: "1111".to_owned(),
                brand: payment_policy::CardBrand::Visa,
                exp_month: 12,
                exp_year: 2029,
                currency: "KRW".to_owned(),
                per_tx_limit_minor: 100_000,
                daily_limit_minor: Some(200_000),
                monthly_limit_minor: 500_000,
                allowed_merchants: vec!["https://shop.example.com".to_owned()],
                enabled: true,
            })
            .unwrap();
        payment_policy::save_payment_policy(profile.path(), &store).unwrap();
        card_vault::enroll_card_secret_with_prompt(profile.path(), None, "card-1", |_| {
            Ok(Some(card_vault::NativeCardSecretInput {
                cardholder_name: "Kim Naru".into(),
                pan_raw: "4111 1111 1111 1111".into(),
            }))
        })
        .unwrap();

        // 2. Enroll Master Password profile lock -> must migrate both DPAPI files to VAULT_DEK.
        let master = Secret(
            "MigrationPass-2026!"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect(),
        );
        let _recovery = enroll_profile_lock(profile.path(), &master, false, t0).unwrap();

        let listed = handle_request_at(profile.path(), 0, br#"{"action":"identity_list"}"#, t0).unwrap();
        assert_eq!(listed["profiles"].as_array().unwrap().len(), 1);
        assert!(checkout_secret_for_host_autofill(
            profile.path(),
            &id,
            autofill_guard::AutofillFieldKind::IdentityFullName,
            t0,
        )
        .is_ok());

        let status =
            handle_request_at(profile.path(), 0, br#"{"action":"card_secret_status"}"#, t0).unwrap();
        assert_eq!(status["hasCardSecret"], true);
        assert_eq!(status["cardId"], "card-1");

        // 3. Mismatched card_id must NOT delete the stored card secret; matching card_id succeeds.
        assert!(handle_request_at(
            profile.path(),
            0,
            br#"{"action":"card_secret_delete","card_id":"wrong-card"}"#,
            t0,
        )
        .is_err());
        let still_there =
            handle_request_at(profile.path(), 0, br#"{"action":"card_secret_status"}"#, t0).unwrap();
        assert_eq!(still_there["hasCardSecret"], true);

        let deleted = handle_request_at(
            profile.path(),
            0,
            br#"{"action":"card_secret_delete","card_id":"card-1"}"#,
            t0,
        )
        .unwrap();
        assert_eq!(deleted["deleted"], true);
        let gone =
            handle_request_at(profile.path(), 0, br#"{"action":"card_secret_status"}"#, t0).unwrap();
        assert_eq!(gone["hasCardSecret"], false);

        // 4. Locking the profile seals migrated identities file against DPAPI bypass.
        lock_profile_now(profile.path());
        assert!(handle_request_at(profile.path(), 0, br#"{"action":"identity_list"}"#, t0).is_err());
    }

    #[test]
    fn suggest_login_save_metadata_handles_add_replace_and_rejects_insecure_origin() {
        let profile = TestDir::new();
        let t0 = Instant::now();

        // Insecure http:// or javascript: fails closed cleanly with isSupportedOrigin=false.
        let insecure = suggest_login_save_metadata(
            profile.path(),
            "http://example.com/signin",
            Some("alice@example.com"),
        )
        .unwrap();
        assert_eq!(insecure["isSupportedOrigin"], false);

        // Fresh HTTPS origin suggests "add".
        let add_hint = suggest_login_save_metadata(
            profile.path(),
            "https://git.example.com/login",
            Some("alice@example.com"),
        )
        .unwrap();
        assert_eq!(add_hint["isSupportedOrigin"], true);
        assert_eq!(add_hint["mode"], "add");
        assert_eq!(add_hint["origin"], "https://git.example.com");
        assert_eq!(add_hint["suggestedEntryName"], "git.example.com (alice@example.com)");

        // Bind existing entry -> suggests "replace" with existingEntryName.
        let add_body = json!({"action":"add","name":"Work Git"}).to_string();
        let _ = handle_request_with_ui(
            profile.path(),
            add_body.as_bytes(),
            t0,
            |_, _, _| Ok(Some(Secret::from_utf16le_str("TopSecretPass!1234"))),
            |_| Ok(()),
            |_, _, _| Ok(json!({"ok":true})),
        )
        .unwrap();
        let bind_body = json!({
            "action":"bind_origin",
            "name":"Work Git",
            "origin":"https://git.example.com",
            "username_label":"alice@example.com"
        })
        .to_string();
        let _ = handle_request_at(profile.path(), 0, bind_body.as_bytes(), t0).unwrap();

        let replace_hint = handle_request_at(
            profile.path(),
            0,
            br#"{"action":"suggest_login_save","origin":"https://git.example.com/sessions","username_label":"alice@example.com"}"#,
            t0,
        )
        .unwrap();
        assert_eq!(replace_hint["isSupportedOrigin"], true);
        assert_eq!(replace_hint["mode"], "replace");
        assert_eq!(replace_hint["existingEntryName"], "Work Git");
        assert!(replace_hint.get("password").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn dek_transfer_and_workspace_e2ee_roundtrip_across_two_profiles() {
        let _global_lock_guard = GLOBAL_LOCK_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let src_profile = TestDir::new();
        let dst_profile = TestDir::new();
        let t0 = Instant::now();

        let master_src = Secret::from_utf16le_str("SourceMasterPass!123");
        let _ = enroll_profile_lock(src_profile.path(), &master_src, false, t0).unwrap();

        // Save a workspace session on source profile.
        let ext_origin = "chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok";
        let ws = crate::workspace_sessions::WorkspaceSessionsFile {
            version: crate::workspace_sessions::WORKSPACE_SESSION_VERSION,
            sessions: vec![crate::workspace_sessions::WorkspaceSession {
                id: "ws-e2ee-1".to_owned(),
                name: "업무 탭".to_owned(),
                created_at_unix: 500,
                updated_at_unix: 600,
                active_index: 0,
                split_index: None,
                tabs: vec![crate::workspace_sessions::WorkspaceTab {
                    url: "https://example.org/workspace".to_owned(),
                    title: "Workspace".to_owned(),
                    pinned: false,
                    group_id: None,
                }],
                tab_groups: vec![],
            }],
        };
        crate::workspace_sessions::write_sessions_file(src_profile.path(), &ws, ext_origin).unwrap();

        // Export DEK transfer envelope with transfer passphrase prompt.
        let transfer_pass = "TransferSecret!2026";
        let mut src_prompt = |_: &str, _: &str, _: &str| -> Result<Option<Secret>, String> {
            Ok(Some(Secret::from_utf16le_str(transfer_pass)))
        };
        let mut src_recovery = |_: &Secret| -> Result<(), String> { Ok(()) };
        let mut src_ui = LockUiCallbacks {
            prompt: &mut src_prompt,
            show_recovery_key: &mut src_recovery,
        };
        let exported_dek = handle_request_with_all_ui(
            src_profile.path(),
            br#"{"action":"export_dek_transfer"}"#,
            t0,
            |_, _, _| Ok(None),
            |_| Ok(()),
            |_, _, _| Ok(json!({"ok":true})),
            &mut src_ui,
        )
        .unwrap();
        assert_eq!(exported_dek["ok"], true);
        let sas_code = exported_dek["sasCode"].as_str().unwrap().to_owned();
        let key_gen = exported_dek["keyGenerationId"].as_str().unwrap().to_owned();

        // Forbidden secret key in JSON body is strictly rejected.
        let forbidden_req = json!({
            "action": "export_dek_transfer",
            "passphrase": "leak"
        })
        .to_string();
        assert!(handle_request_at(src_profile.path(), 0, forbidden_req.as_bytes(), t0).is_err());

        // Export encrypted workspace sessions envelope from source profile.
        let ws_export = handle_request_at(
            src_profile.path(),
            0,
            br#"{"action":"export_workspace_sync_envelope","account_id":"acct-1"}"#,
            t0,
        )
        .unwrap();
        assert_eq!(ws_export["sessionCount"], 1);

        // Import DEK into clean destination profile (prompts transfer pass + master x2 + recovery display).
        let mut dst_step = 0usize;
        let mut dst_prompt = |_: &str, _: &str, _: &str| -> Result<Option<Secret>, String> {
            dst_step += 1;
            let text = match dst_step {
                1 => transfer_pass,
                _ => "DestMasterPass!999",
            };
            Ok(Some(Secret::from_utf16le_str(text)))
        };
        let mut recovery_shown = false;
        let mut dst_recovery = |_: &Secret| -> Result<(), String> {
            recovery_shown = true;
            Ok(())
        };
        let mut dst_ui = LockUiCallbacks {
            prompt: &mut dst_prompt,
            show_recovery_key: &mut dst_recovery,
        };
        let import_dek_body = json!({
            "action": "import_dek_transfer",
            "envelope": exported_dek["envelope"],
            "expected_sas": sas_code
        })
        .to_string();
        let imported_dek = handle_request_with_all_ui(
            dst_profile.path(),
            import_dek_body.as_bytes(),
            t0,
            |_, _, _| Ok(None),
            |_| Ok(()),
            |_, _, _| Ok(json!({"ok":true})),
            &mut dst_ui,
        )
        .unwrap();
        assert_eq!(imported_dek["imported"], true);
        assert_eq!(imported_dek["keyGenerationId"], key_gen);
        assert!(recovery_shown);

        // Destination profile can now decrypt source profile's workspace sessions E2EE envelope!
        let ws_import_body = json!({
            "action": "import_workspace_sync_envelope",
            "account_id": "acct-1",
            "envelope": ws_export["envelope"]
        })
        .to_string();
        let ws_imported =
            handle_request_at(dst_profile.path(), 0, ws_import_body.as_bytes(), t0).unwrap();
        assert_eq!(ws_imported["added"], 1);
        assert_eq!(ws_imported["totalSessions"], 1);
    }
}
