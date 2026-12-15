//! 30-minute inactivity auto-lock with PBKDF2-HMAC-SHA256 (600,000 rounds) + AES-256-GCM
//! wrapped DEK, exponential lockout backoff, and 256-bit recovery key slot.

use super::{wipe, Secret, MAX_VALUE_BYTES};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use ring::{
    aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN},
    pbkdf2::{self, PBKDF2_HMAC_SHA256},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    mem::{size_of, MaybeUninit},
    num::NonZeroU32,
    time::{Duration, Instant},
};

/// Minimum configurable inactivity auto-lock threshold: 5 minutes (300 seconds).
pub const MIN_AUTO_LOCK_IDLE_SECS: u64 = 300;

/// Maximum configurable inactivity auto-lock threshold: 60 minutes (3,600 seconds).
pub const MAX_AUTO_LOCK_IDLE_SECS: u64 = 3_600;

/// Default automatic inactivity lock threshold: 30 minutes (1,800 seconds).
pub const AUTO_LOCK_IDLE_DURATION: Duration = Duration::from_secs(30 * 60);

/// Envelope wire format version.
pub const VAULT_KEY_VERSION: u8 = 1;

/// PBKDF2-HMAC-SHA256 iteration count (aligned with `vault::backup`).
pub const PBKDF2_ROUNDS: NonZeroU32 = match NonZeroU32::new(600_000) {
    Some(rounds) => rounds,
    None => unreachable!(),
};

const DEK_BYTES: usize = 32;
const RECOVERY_SEED_BYTES: usize = 32;
const SALT_BYTES: usize = 16;
const TAG_BYTES: usize = 16;
const MIN_MASTER_PASS_BYTES: usize = 12 * size_of::<u16>();

const SLOT_DOMAIN_MASTER: &[u8] = b"naru-vault-dek-v1:master";
const SLOT_DOMAIN_RECOVERY: &[u8] = b"naru-vault-dek-v1:recovery";
const ENTRY_DOMAIN_PREFIX: &[u8] = b"naru-vault-entry-v1:";

const LOCKOUT_THRESHOLD: u32 = 5;
const LOCKOUT_BASE_SECS: u64 = 15;
const LOCKOUT_MAX_SECS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultLockStatus {
    Uninitialized,
    Locked {
        has_master_password: bool,
        has_windows_hello: bool,
        has_recovery_key: bool,
    },
    Unlocked {
        expires_at_mono: Instant,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultLockError {
    Uninitialized,
    Locked,
    InvalidCredentials,
    Backoff {
        remaining: Duration,
        failed_attempts: u32,
    },
    WeakPassword,
    InvalidIdleTimeout,
    CorruptedEnvelope,
    CryptoFailure,
}

impl fmt::Display for VaultLockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Uninitialized => f.write_str("Vault 마스터 잠금이 아직 설정되지 않았습니다."),
            Self::Locked => f.write_str("Vault가 잠겨 있습니다. 먼저 잠금을 해제해 주세요."),
            Self::InvalidCredentials => f.write_str("마스터 암호 또는 복구 키가 올바르지 않습니다."),
            Self::Backoff { remaining, .. } => write!(
                f,
                "연속 오입력으로 잠시 잠겼습니다. {}초 뒤에 다시 시도해 주세요.",
                remaining.as_secs().max(1)
            ),
            Self::WeakPassword => {
                f.write_str("마스터 암호는 UTF-16 기준 12자 이상이어야 합니다.")
            }
            Self::InvalidIdleTimeout => write!(
                f,
                "자동 잠금 시간은 {MIN_AUTO_LOCK_IDLE_SECS}초(5분)에서 {MAX_AUTO_LOCK_IDLE_SECS}초(60분) 사이여야 합니다."
            ),
            Self::CorruptedEnvelope => f.write_str("Vault 키 봉투 형식이 손상되었습니다."),
            Self::CryptoFailure => f.write_str("Vault 암호화 연산을 수행하지 못했습니다."),
        }
    }
}

/// Validates a configurable idle auto-lock timeout (`300..=3600` seconds), failing closed outside bounds.
pub fn validate_auto_lock_idle_secs(secs: u64) -> Result<Duration, VaultLockError> {
    if !(MIN_AUTO_LOCK_IDLE_SECS..=MAX_AUTO_LOCK_IDLE_SECS).contains(&secs) {
        return Err(VaultLockError::InvalidIdleTimeout);
    }
    Ok(Duration::from_secs(secs))
}

impl std::error::Error for VaultLockError {}

/// In-memory 256-bit Data Encryption Key. Zeroized via `write_volatile(0)` on `Drop` or lock.
pub struct VaultDek(super::Secret);

impl fmt::Debug for VaultDek {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VaultDek([REDACTED])")
    }
}

impl VaultDek {
    fn generate(rng: &SystemRandom) -> Result<Self, VaultLockError> {
        let mut raw = Secret(vec![0u8; DEK_BYTES]);
        rng.fill(&mut raw.0)
            .map_err(|_| VaultLockError::CryptoFailure)?;
        Ok(Self(raw))
    }

    pub(crate) fn wipe_now(&mut self) {
        wipe(&mut self.0 .0);
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0 .0
    }

    pub(crate) fn from_secret(secret: Secret) -> Result<Self, VaultLockError> {
        if secret.0.len() != DEK_BYTES {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        Ok(Self(secret))
    }

    pub(crate) fn from_raw_32(mut raw_bytes: [u8; DEK_BYTES]) -> Self {
        let secret = Secret(raw_bytes.to_vec());
        wipe(&mut raw_bytes);
        Self(secret)
    }

    /// Creates a short-lived copy of this DEK whose backing [`Secret`] buffer is
    /// independently zeroized via `write_volatile(0)` + `SeqCst` fence on `Drop`.
    pub(crate) fn clone_zeroizing(&self) -> Self {
        Self(Secret(self.0 .0.clone()))
    }

    #[cfg(test)]
    pub(crate) fn raw_bytes_for_test(&self) -> &[u8] {
        &self.0 .0
    }

    /// Encrypts an entry value under this DEK using a fresh 96-bit CSPRNG nonce and
    /// entry-name AAD binding (`nonce[12] || ciphertext || tag[16]`).
    pub fn seal_entry(
        &self,
        entry_name: &str,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, VaultLockError> {
        if entry_name.is_empty() || plaintext.is_empty() || plaintext.len() > MAX_VALUE_BYTES {
            return Err(VaultLockError::CryptoFailure);
        }
        let rng = SystemRandom::new();
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rng.fill(&mut nonce_bytes)
            .map_err(|_| VaultLockError::CryptoFailure)?;

        let key = ZeroizingAeadKey::from_raw(&self.0 .0)?;
        let aad_buf = build_entry_aad(entry_name, &nonce_bytes);
        let nonce = Nonce::try_assume_unique_for_key(&nonce_bytes)
            .map_err(|_| VaultLockError::CryptoFailure)?;

        let mut out = Vec::with_capacity(NONCE_LEN + plaintext.len() + TAG_BYTES);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(plaintext);
        let tag = key
            .get()
            .seal_in_place_separate_tag(nonce, Aad::from(&aad_buf), &mut out[NONCE_LEN..])
            .map_err(|_| VaultLockError::CryptoFailure)?;
        out.extend_from_slice(tag.as_ref());
        Ok(out)
    }

    /// Decrypts an entry value previously sealed by [`Self::seal_entry`].
    pub fn open_entry(
        &self,
        entry_name: &str,
        sealed: &[u8],
    ) -> Result<Secret, VaultLockError> {
        if entry_name.is_empty() || sealed.len() <= NONCE_LEN + TAG_BYTES {
            return Err(VaultLockError::InvalidCredentials);
        }
        let (nonce_bytes, body) = sealed.split_at(NONCE_LEN);
        if body.len() > MAX_VALUE_BYTES + TAG_BYTES {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        let key = ZeroizingAeadKey::from_raw(&self.0 .0)?;
        let aad_buf = build_entry_aad(entry_name, nonce_bytes);
        let nonce = Nonce::try_assume_unique_for_key(nonce_bytes)
            .map_err(|_| VaultLockError::CorruptedEnvelope)?;

        let mut work = Secret(body.to_vec());
        let plain_len = key
            .get()
            .open_in_place(nonce, Aad::from(&aad_buf), &mut work.0)
            .map_err(|_| VaultLockError::InvalidCredentials)?
            .len();
        work.0.truncate(plain_len);
        Ok(work)
    }
}

struct ZeroizingAeadKey(MaybeUninit<LessSafeKey>);

impl ZeroizingAeadKey {
    fn from_raw(raw_key: &[u8]) -> Result<Self, VaultLockError> {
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
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct KdfWrappedSlot {
    pub salt_b64: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct VaultKeyEnvelope {
    pub version: u8,
    pub master_slot: KdfWrappedSlot,
    pub recovery_slot: KdfWrappedSlot,
    #[serde(default)]
    pub has_windows_hello: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hello_slot: Option<super::windows_hello::HelloWrappedSlot>,
    #[serde(default)]
    pub persisted_failed_attempts: u32,
    #[serde(default, alias = "persisted_lockout_remaining_secs")]
    pub persisted_lockout_until_unix_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_lock_idle_secs: Option<u64>,
}

impl VaultKeyEnvelope {
    /// Single source of truth for Windows Hello enablement: derived strictly from `hello_slot`.
    pub fn has_windows_hello_slot(&self) -> bool {
        self.hello_slot.is_some()
    }

    /// Updates `hello_slot` and keeps the legacy `has_windows_hello` flag strictly synchronized.
    pub fn set_hello_slot(&mut self, slot: Option<super::windows_hello::HelloWrappedSlot>) {
        self.has_windows_hello = slot.is_some();
        self.hello_slot = slot;
    }

    /// Generates a fresh 256-bit DEK and a 256-bit recovery key (encoded as UTF-16LE hex
    /// inside [`Secret`]), wrapping the DEK independently under both the master password
    /// and the recovery key with distinct salts and 96-bit nonces.
    pub fn enroll(
        master_password: &Secret,
        _has_windows_hello: bool,
    ) -> Result<(Self, Secret), VaultLockError> {
        validate_master_password(master_password)?;
        let rng = SystemRandom::new();
        let dek = VaultDek::generate(&rng)?;
        let recovery_key = generate_recovery_key(&rng)?;

        let master_slot = wrap_dek_slot(
            &rng,
            VAULT_KEY_VERSION,
            SLOT_DOMAIN_MASTER,
            master_password,
            &dek.0 .0,
            None,
        )?;
        let recovery_slot = wrap_dek_slot(
            &rng,
            VAULT_KEY_VERSION,
            SLOT_DOMAIN_RECOVERY,
            &recovery_key,
            &dek.0 .0,
            Some(&master_slot.nonce_b64),
        )?;

        Ok((
            Self {
                version: VAULT_KEY_VERSION,
                master_slot,
                recovery_slot,
                has_windows_hello: false,
                hello_slot: None,
                persisted_failed_attempts: 0,
                persisted_lockout_until_unix_secs: 0,
                auto_lock_idle_secs: None,
            },
            recovery_key,
        ))
    }

    /// Wraps an already-existing 256-bit DEK (e.g., transferred securely from another device)
    /// under a new profile master password and freshly generated 256-bit recovery key.
    pub fn enroll_with_existing_dek(
        dek: &VaultDek,
        master_password: &Secret,
    ) -> Result<(Self, Secret), VaultLockError> {
        validate_master_password(master_password)?;
        if dek.0 .0.len() != DEK_BYTES {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        let rng = SystemRandom::new();
        let recovery_key = generate_recovery_key(&rng)?;

        let master_slot = wrap_dek_slot(
            &rng,
            VAULT_KEY_VERSION,
            SLOT_DOMAIN_MASTER,
            master_password,
            &dek.0 .0,
            None,
        )?;
        let recovery_slot = wrap_dek_slot(
            &rng,
            VAULT_KEY_VERSION,
            SLOT_DOMAIN_RECOVERY,
            &recovery_key,
            &dek.0 .0,
            Some(&master_slot.nonce_b64),
        )?;

        Ok((
            Self {
                version: VAULT_KEY_VERSION,
                master_slot,
                recovery_slot,
                has_windows_hello: false,
                hello_slot: None,
                persisted_failed_attempts: 0,
                persisted_lockout_until_unix_secs: 0,
                auto_lock_idle_secs: None,
            },
            recovery_key,
        ))
    }

    pub(crate) fn rewrap_master_with_recovery_inner(
        &mut self,
        recovery_key: &Secret,
        new_master_password: &Secret,
    ) -> Result<VaultDek, VaultLockError> {
        if self.version != VAULT_KEY_VERSION {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        validate_master_password(new_master_password)?;
        let dek = unwrap_dek_slot(
            self.version,
            SLOT_DOMAIN_RECOVERY,
            &self.recovery_slot,
            recovery_key,
        )?;
        let rng = SystemRandom::new();
        let new_master_slot = wrap_dek_slot(
            &rng,
            self.version,
            SLOT_DOMAIN_MASTER,
            new_master_password,
            &dek.0 .0,
            Some(&self.master_slot.nonce_b64),
        )?;
        self.master_slot = new_master_slot;
        // Clear Windows Hello slot on master password reset so user explicitly re-enrolls.
        self.set_hello_slot(None);
        self.persisted_failed_attempts = 0;
        self.persisted_lockout_until_unix_secs = 0;
        Ok(dek)
    }
}

fn current_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub struct VaultLockManager {
    dek: Option<VaultDek>,
    last_activity: Option<Instant>,
    idle_timeout: Duration,
    failed_attempts: u32,
    lockout_until: Option<Instant>,
    lock_epoch: u64,
}

impl Default for VaultLockManager {
    fn default() -> Self {
        Self::new()
    }
}

impl VaultLockManager {
    pub const fn new() -> Self {
        Self {
            dek: None,
            last_activity: None,
            idle_timeout: AUTO_LOCK_IDLE_DURATION,
            failed_attempts: 0,
            lockout_until: None,
            lock_epoch: 0,
        }
    }

    pub fn idle_timeout(&self) -> Duration {
        self.idle_timeout
    }

    pub fn idle_timeout_secs(&self) -> u64 {
        self.idle_timeout.as_secs()
    }

    /// Updates the inactivity auto-lock timeout (`300..=3600` seconds), failing closed outside range.
    pub fn set_idle_timeout_secs(&mut self, secs: u64) -> Result<Duration, VaultLockError> {
        let validated = validate_auto_lock_idle_secs(secs)?;
        self.idle_timeout = validated;
        Ok(validated)
    }

    /// Applies the persisted `auto_lock_idle_secs` from `envelope` (falling back safely to
    /// `AUTO_LOCK_IDLE_DURATION` when absent or out of allowed bounds).
    pub fn apply_envelope_idle_timeout(&mut self, envelope: &VaultKeyEnvelope) {
        self.idle_timeout = match envelope.auto_lock_idle_secs {
            Some(secs) if (MIN_AUTO_LOCK_IDLE_SECS..=MAX_AUTO_LOCK_IDLE_SECS).contains(&secs) => {
                Duration::from_secs(secs)
            }
            _ => AUTO_LOCK_IDLE_DURATION,
        };
    }

    pub fn lock_epoch(&self) -> u64 {
        self.lock_epoch
    }

    pub fn backoff_remaining(&self, now: Instant) -> Option<Duration> {
        self.lockout_until
            .filter(|&until| until > now)
            .map(|until| until.saturating_duration_since(now))
    }

    pub fn remaining_idle(&mut self, now: Instant) -> Option<Duration> {
        self.expire_if_idle(now);
        let last = self.last_activity?;
        self.dek.as_ref()?;
        let expires = last.checked_add(self.idle_timeout)?;
        Some(expires.saturating_duration_since(now))
    }

    /// Restores persisted failure/backoff state and idle timeout from disk using an absolute UTC
    /// expiration timestamp (`persisted_lockout_until_unix_secs`, capped to
    /// `LOCKOUT_MAX_SECS` against clock skew) so restarts after lockout expiry
    /// never trigger false lockouts while active brute-force lockouts survive.
    pub fn restore_backoff_from_envelope(&mut self, envelope: &VaultKeyEnvelope, now: Instant) {
        self.restore_backoff_from_envelope_at_unix(envelope, now, current_unix_secs());
    }

    pub fn restore_backoff_from_envelope_at_unix(
        &mut self,
        envelope: &VaultKeyEnvelope,
        now: Instant,
        now_unix_secs: u64,
    ) {
        self.apply_envelope_idle_timeout(envelope);
        if envelope.persisted_failed_attempts > self.failed_attempts {
            self.failed_attempts = envelope.persisted_failed_attempts;
        }
        if envelope.persisted_lockout_until_unix_secs > now_unix_secs && self.lockout_until.is_none()
        {
            let secs = (envelope.persisted_lockout_until_unix_secs - now_unix_secs)
                .min(LOCKOUT_MAX_SECS);
            self.lockout_until = now.checked_add(Duration::from_secs(secs));
        }
    }

    pub fn sync_backoff_to_envelope(&self, envelope: &mut VaultKeyEnvelope, now: Instant) {
        self.sync_backoff_to_envelope_at_unix(envelope, now, current_unix_secs());
    }

    pub fn sync_backoff_to_envelope_at_unix(
        &self,
        envelope: &mut VaultKeyEnvelope,
        now: Instant,
        now_unix_secs: u64,
    ) {
        envelope.persisted_failed_attempts = self.failed_attempts;
        envelope.persisted_lockout_until_unix_secs = self
            .lockout_until
            .filter(|&until| until > now)
            .map_or(0, |until| {
                let remaining = until
                    .saturating_duration_since(now)
                    .as_secs()
                    .clamp(1, LOCKOUT_MAX_SECS);
                now_unix_secs.saturating_add(remaining)
            });
    }

    pub(crate) fn copy_backoff_from(&mut self, other: &Self) {
        self.idle_timeout = other.idle_timeout;
        self.failed_attempts = other.failed_attempts;
        self.lockout_until = other.lockout_until;
    }

    pub(crate) fn merge_backoff_from(&mut self, other: &Self) {
        if other.failed_attempts > self.failed_attempts {
            self.failed_attempts = other.failed_attempts;
        }
        self.lockout_until = match (self.lockout_until, other.lockout_until) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
    }

    pub(crate) fn wipe_dek_only(&mut self) {
        if let Some(mut dek) = self.dek.take() {
            dek.wipe_now();
        }
        self.last_activity = None;
    }

    pub(crate) fn take_unlocked_state_from(&mut self, other: &mut Self) {
        self.wipe_dek_only();
        self.dek = other.dek.take();
        self.last_activity = other.last_activity.take();
        self.idle_timeout = other.idle_timeout;
        self.failed_attempts = other.failed_attempts;
        self.lockout_until = other.lockout_until;
    }

    /// Commits the unlocked DEK from `other` only if `self.lock_epoch == expected_epoch`.
    /// If a concurrent `lock_now()` / `WTS_SESSION_LOCK` / idle expiry advanced `lock_epoch`,
    /// immediately wipes `other`'s DEK via `write_volatile(0)` and returns `Err(VaultLockError::Locked)`.
    pub(crate) fn commit_unlocked_if_epoch(
        &mut self,
        expected_epoch: u64,
        other: &mut Self,
    ) -> Result<(), VaultLockError> {
        if self.lock_epoch != expected_epoch {
            other.wipe_dek_only();
            return Err(VaultLockError::Locked);
        }
        self.take_unlocked_state_from(other);
        Ok(())
    }

    /// Returns current lock status at `now`, enforcing automatic idle lock once `idle_timeout` elapses.
    pub fn status(&mut self, envelope: Option<&VaultKeyEnvelope>, now: Instant) -> VaultLockStatus {
        self.expire_if_idle(now);
        let Some(env) = envelope else {
            return VaultLockStatus::Uninitialized;
        };
        if self.dek.is_some() {
            if let Some(last) = self.last_activity {
                if let Some(expires_at_mono) = last.checked_add(self.idle_timeout) {
                    return VaultLockStatus::Unlocked { expires_at_mono };
                }
            }
        }
        VaultLockStatus::Locked {
            has_master_password: !env.master_slot.ciphertext_b64.is_empty(),
            has_windows_hello: env.has_windows_hello_slot(),
            has_recovery_key: !env.recovery_slot.ciphertext_b64.is_empty(),
        }
    }

    /// Verifies the Vault is unlocked at `now`. If `last_activity` is >= 30 minutes old,
    /// immediately wipes the in-memory `VaultDek` via `write_volatile(0)` and returns `Locked`.
    /// Otherwise refreshes `last_activity` and returns a reference to `VaultDek`.
    pub fn ensure_unlocked(&mut self, now: Instant) -> Result<&VaultDek, VaultLockError> {
        self.expire_if_idle(now);
        if self.dek.is_none() {
            return Err(VaultLockError::Locked);
        }
        if self.last_activity.is_none_or(|prev| now >= prev) {
            self.last_activity = Some(now);
        }
        self.dek.as_ref().ok_or(VaultLockError::Locked)
    }

    pub fn touch_activity(&mut self, now: Instant) {
        self.expire_if_idle(now);
        if self.dek.is_some() && self.last_activity.is_none_or(|prev| now >= prev) {
            self.last_activity = Some(now);
        }
    }

    /// Immediately locks the Vault and wipes the in-memory DEK (`WTS_SESSION_LOCK` / sleep hook).
    /// Monotonically increments `lock_epoch` so any in-flight modal/PBKDF2 unlock or enrollment
    /// sees the epoch mismatch and discards its DEK instead of re-opening a locked session.
    pub fn lock_now(&mut self) {
        self.wipe_dek_only();
        self.lock_epoch = self.lock_epoch.wrapping_add(1);
    }

    pub fn failed_attempts(&self) -> u32 {
        self.failed_attempts
    }

    pub(crate) fn check_backoff_for_envelope(
        &mut self,
        envelope: &VaultKeyEnvelope,
        now: Instant,
    ) -> Result<(), VaultLockError> {
        if envelope.version != VAULT_KEY_VERSION {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        self.check_backoff(now)
    }

    pub(crate) fn record_external_failure(&mut self, now: Instant) {
        self.record_failure(now);
    }

    pub(crate) fn install_unlocked_dek(
        &mut self,
        envelope: &VaultKeyEnvelope,
        dek: VaultDek,
        now: Instant,
    ) {
        self.wipe_dek_only();
        self.apply_envelope_idle_timeout(envelope);
        self.dek = Some(dek);
        self.last_activity = Some(now);
        self.failed_attempts = 0;
        self.lockout_until = None;
    }

    pub fn unlock_with_password(
        &mut self,
        envelope: &VaultKeyEnvelope,
        pass: &Secret,
        now: Instant,
    ) -> Result<(), VaultLockError> {
        self.unlock_with_slot(envelope, SLOT_DOMAIN_MASTER, &envelope.master_slot, pass, now)
    }

    pub fn unlock_with_recovery_key(
        &mut self,
        envelope: &VaultKeyEnvelope,
        recovery: &Secret,
        now: Instant,
    ) -> Result<(), VaultLockError> {
        self.unlock_with_slot(
            envelope,
            SLOT_DOMAIN_RECOVERY,
            &envelope.recovery_slot,
            recovery,
            now,
        )
    }

    /// Enforces exponential lockout backoff before attempting recovery-key password reset,
    /// recording failed attempts if `recovery_key` is invalid and leaving the manager unlocked
    /// with the preserved DEK on success.
    pub fn reset_master_password_with_recovery(
        &mut self,
        envelope: &mut VaultKeyEnvelope,
        recovery_key: &Secret,
        new_master_password: &Secret,
        now: Instant,
    ) -> Result<(), VaultLockError> {
        if envelope.version != VAULT_KEY_VERSION {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        self.check_backoff(now)?;
        validate_master_password(new_master_password)?;
        if recovery_key.0.is_empty() || recovery_key.0.len() > MAX_VALUE_BYTES {
            self.record_failure(now);
            self.sync_backoff_to_envelope(envelope, now);
            return Err(VaultLockError::InvalidCredentials);
        }
        match envelope.rewrap_master_with_recovery_inner(recovery_key, new_master_password) {
            Ok(dek) => {
                self.wipe_dek_only();
                self.apply_envelope_idle_timeout(envelope);
                self.dek = Some(dek);
                self.last_activity = Some(now);
                self.failed_attempts = 0;
                self.lockout_until = None;
                self.sync_backoff_to_envelope(envelope, now);
                Ok(())
            }
            Err(VaultLockError::InvalidCredentials) => {
                self.record_failure(now);
                self.sync_backoff_to_envelope(envelope, now);
                Err(VaultLockError::InvalidCredentials)
            }
            Err(other) => Err(other),
        }
    }

    fn unlock_with_slot(
        &mut self,
        envelope: &VaultKeyEnvelope,
        domain: &[u8],
        slot: &KdfWrappedSlot,
        secret: &Secret,
        now: Instant,
    ) -> Result<(), VaultLockError> {
        if envelope.version != VAULT_KEY_VERSION {
            return Err(VaultLockError::CorruptedEnvelope);
        }
        self.check_backoff(now)?;
        if secret.0.is_empty() || secret.0.len() > MAX_VALUE_BYTES {
            self.record_failure(now);
            return Err(VaultLockError::InvalidCredentials);
        }
        match unwrap_dek_slot(envelope.version, domain, slot, secret) {
            Ok(dek) => {
                self.wipe_dek_only();
                self.apply_envelope_idle_timeout(envelope);
                self.dek = Some(dek);
                self.last_activity = Some(now);
                self.failed_attempts = 0;
                self.lockout_until = None;
                Ok(())
            }
            Err(VaultLockError::InvalidCredentials) => {
                self.record_failure(now);
                Err(VaultLockError::InvalidCredentials)
            }
            Err(other) => Err(other),
        }
    }

    fn expire_if_idle(&mut self, now: Instant) {
        if self.dek.is_some() {
            let expired = match self.last_activity {
                Some(last) => now.saturating_duration_since(last) >= self.idle_timeout,
                None => true,
            };
            if expired {
                self.lock_now();
            }
        }
    }

    fn check_backoff(&mut self, now: Instant) -> Result<(), VaultLockError> {
        if let Some(until) = self.lockout_until {
            if now < until {
                return Err(VaultLockError::Backoff {
                    remaining: until.saturating_duration_since(now),
                    failed_attempts: self.failed_attempts,
                });
            }
            self.lockout_until = None;
        }
        Ok(())
    }

    fn record_failure(&mut self, now: Instant) {
        self.failed_attempts = self.failed_attempts.saturating_add(1);
        if self.failed_attempts >= LOCKOUT_THRESHOLD {
            let exponent = (self.failed_attempts - LOCKOUT_THRESHOLD).min(2);
            let delay_secs = (LOCKOUT_BASE_SECS << exponent).min(LOCKOUT_MAX_SECS);
            self.lockout_until = now.checked_add(Duration::from_secs(delay_secs));
        }
    }
}

pub fn validate_master_password(pass: &Secret) -> Result<(), VaultLockError> {
    if pass.0.len() < MIN_MASTER_PASS_BYTES
        || pass.0.len() > MAX_VALUE_BYTES
        || !pass.0.len().is_multiple_of(2)
    {
        return Err(VaultLockError::WeakPassword);
    }
    let units = pass
        .0
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]));
    let mut has_non_whitespace = false;
    for decoded in char::decode_utf16(units) {
        let ch = decoded.map_err(|_| VaultLockError::WeakPassword)?;
        if ch.is_control() {
            return Err(VaultLockError::WeakPassword);
        }
        if !ch.is_whitespace() {
            has_non_whitespace = true;
        }
    }
    if !has_non_whitespace {
        return Err(VaultLockError::WeakPassword);
    }
    Ok(())
}

fn generate_recovery_key(rng: &SystemRandom) -> Result<Secret, VaultLockError> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut seed = Secret(vec![0u8; RECOVERY_SEED_BYTES]);
    rng.fill(&mut seed.0)
        .map_err(|_| VaultLockError::CryptoFailure)?;
    let mut utf16 = Secret(Vec::with_capacity(RECOVERY_SEED_BYTES * 4));
    for &byte in &seed.0 {
        let hi = u16::from(HEX[usize::from(byte >> 4)]);
        let lo = u16::from(HEX[usize::from(byte & 0x0f)]);
        utf16.0.extend_from_slice(&hi.to_le_bytes());
        utf16.0.extend_from_slice(&lo.to_le_bytes());
    }
    Ok(utf16)
}

fn derive_kek(secret: &Secret, salt: &[u8]) -> Result<ZeroizingAeadKey, VaultLockError> {
    let mut raw_kek = Secret(vec![0u8; DEK_BYTES]);
    pbkdf2::derive(
        PBKDF2_HMAC_SHA256,
        PBKDF2_ROUNDS,
        salt,
        &secret.0,
        &mut raw_kek.0,
    );
    ZeroizingAeadKey::from_raw(&raw_kek.0)
}

fn build_slot_aad(version: u8, domain: &[u8], salt: &[u8], nonce: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(domain.len() + 1 + salt.len() + nonce.len());
    aad.extend_from_slice(domain);
    aad.push(version);
    aad.extend_from_slice(salt);
    aad.extend_from_slice(nonce);
    aad
}

fn build_entry_aad(entry_name: &str, nonce: &[u8]) -> Vec<u8> {
    let name_bytes = entry_name.as_bytes();
    let mut aad = Vec::with_capacity(ENTRY_DOMAIN_PREFIX.len() + name_bytes.len() + 1 + nonce.len());
    aad.extend_from_slice(ENTRY_DOMAIN_PREFIX);
    aad.extend_from_slice(name_bytes);
    aad.push(0);
    aad.extend_from_slice(nonce);
    aad
}

fn wrap_dek_slot(
    rng: &SystemRandom,
    version: u8,
    domain: &[u8],
    secret: &Secret,
    dek_bytes: &[u8],
    forbid_nonce_b64: Option<&str>,
) -> Result<KdfWrappedSlot, VaultLockError> {
    let mut salt = [0u8; SALT_BYTES];
    rng.fill(&mut salt)
        .map_err(|_| VaultLockError::CryptoFailure)?;

    let mut nonce_bytes = [0u8; NONCE_LEN];
    let mut nonce_b64 = String::new();
    for _ in 0..8 {
        rng.fill(&mut nonce_bytes)
            .map_err(|_| VaultLockError::CryptoFailure)?;
        nonce_b64 = STANDARD.encode(nonce_bytes);
        if forbid_nonce_b64.is_none_or(|prev| prev != nonce_b64) {
            break;
        }
    }
    if forbid_nonce_b64.is_some_and(|prev| prev == nonce_b64) {
        return Err(VaultLockError::CryptoFailure);
    }

    let kek = derive_kek(secret, &salt)?;
    let aad = build_slot_aad(version, domain, &salt, &nonce_bytes);
    let nonce = Nonce::try_assume_unique_for_key(&nonce_bytes)
        .map_err(|_| VaultLockError::CryptoFailure)?;

    let mut work = Secret(Vec::with_capacity(dek_bytes.len() + TAG_BYTES));
    work.0.extend_from_slice(dek_bytes);
    let tag = kek
        .get()
        .seal_in_place_separate_tag(nonce, Aad::from(&aad), &mut work.0)
        .map_err(|_| VaultLockError::CryptoFailure)?;
    work.0.extend_from_slice(tag.as_ref());

    Ok(KdfWrappedSlot {
        salt_b64: STANDARD.encode(salt),
        nonce_b64,
        ciphertext_b64: STANDARD.encode(&work.0),
    })
}

fn unwrap_dek_slot(
    version: u8,
    domain: &[u8],
    slot: &KdfWrappedSlot,
    secret: &Secret,
) -> Result<VaultDek, VaultLockError> {
    let salt = STANDARD
        .decode(&slot.salt_b64)
        .map_err(|_| VaultLockError::CorruptedEnvelope)?;
    let nonce_bytes = STANDARD
        .decode(&slot.nonce_b64)
        .map_err(|_| VaultLockError::CorruptedEnvelope)?;
    let ciphertext = STANDARD
        .decode(&slot.ciphertext_b64)
        .map_err(|_| VaultLockError::CorruptedEnvelope)?;
    if salt.len() != SALT_BYTES
        || nonce_bytes.len() != NONCE_LEN
        || ciphertext.len() != DEK_BYTES + TAG_BYTES
    {
        return Err(VaultLockError::CorruptedEnvelope);
    }

    let kek = derive_kek(secret, &salt)?;
    let aad = build_slot_aad(version, domain, &salt, &nonce_bytes);
    let nonce = Nonce::try_assume_unique_for_key(&nonce_bytes)
        .map_err(|_| VaultLockError::CorruptedEnvelope)?;

    let mut plain = Secret(ciphertext);
    let open_len = kek
        .get()
        .open_in_place(nonce, Aad::from(&aad), &mut plain.0)
        .map_err(|_| VaultLockError::InvalidCredentials)?
        .len();
    if open_len != DEK_BYTES {
        return Err(VaultLockError::CorruptedEnvelope);
    }
    plain.0.truncate(DEK_BYTES);
    Ok(VaultDek(plain))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16_secret(text: &str) -> Secret {
        Secret(text.encode_utf16().flat_map(u16::to_le_bytes).collect())
    }

    #[test]
    fn auto_lock_boundary_29m59s_extends_and_30m00s_locks_and_wipes_dek() {
        let master = utf16_secret("CorrectHorseBatteryStaple!");
        let (envelope, _recovery) = VaultKeyEnvelope::enroll(&master, false).unwrap();
        assert_ne!(envelope.master_slot.nonce_b64, envelope.recovery_slot.nonce_b64);
        assert_ne!(envelope.master_slot.salt_b64, envelope.recovery_slot.salt_b64);

        let t0 = Instant::now();
        let mut mgr = VaultLockManager::new();
        assert_eq!(
            mgr.status(Some(&envelope), t0),
            VaultLockStatus::Locked {
                has_master_password: true,
                has_windows_hello: false,
                has_recovery_key: true,
            }
        );

        mgr.unlock_with_password(&envelope, &master, t0).unwrap();
        assert_eq!(mgr.ensure_unlocked(t0).unwrap().raw_bytes_for_test().len(), 32);

        // 29 minutes 59 seconds -> still unlocked and extends idle deadline!
        let t_29m59s = t0 + Duration::from_secs(29 * 60 + 59);
        assert!(mgr.ensure_unlocked(t_29m59s).is_ok());

        // Another 29 minutes 59 seconds after the refreshed timestamp -> still unlocked!
        let t_extended = t_29m59s + Duration::from_secs(29 * 60 + 59);
        assert!(mgr.ensure_unlocked(t_extended).is_ok());

        // Exact 30 minutes 00 seconds idle -> auto-locks immediately and wipes DEK!
        let t_expired = t_extended + AUTO_LOCK_IDLE_DURATION;
        assert_eq!(mgr.ensure_unlocked(t_expired).unwrap_err(), VaultLockError::Locked);
        assert!(mgr.dek.is_none());

        // Explicit OS session lock (`WTS_SESSION_LOCK`) locks immediately regardless of timer.
        mgr.unlock_with_password(&envelope, &master, t_expired).unwrap();
        let mut standalone_dek = unwrap_dek_slot(
            envelope.version,
            SLOT_DOMAIN_MASTER,
            &envelope.master_slot,
            &master,
        )
        .unwrap();
        assert!(standalone_dek.raw_bytes_for_test().iter().any(|&b| b != 0));
        standalone_dek.wipe_now();
        assert!(standalone_dek.raw_bytes_for_test().iter().all(|&b| b == 0));

        mgr.lock_now();
        assert_eq!(mgr.ensure_unlocked(t_expired).unwrap_err(), VaultLockError::Locked);
    }

    #[test]
    fn five_failed_attempts_trigger_15s_30s_60s_exponential_backoff_and_recovery_key_resets_master()
    {
        let master = utf16_secret("InitialMasterPassphrase123");
        let wrong = utf16_secret("WrongMasterPassphrase9999");
        let (mut envelope, recovery) = VaultKeyEnvelope::enroll(&master, true).unwrap();

        // Seal a secret entry with the original DEK so we can prove DEK continuity after recovery!
        let mut mgr = VaultLockManager::new();
        let mut now = Instant::now();
        mgr.unlock_with_password(&envelope, &master, now).unwrap();
        let sealed_item = mgr
            .ensure_unlocked(now)
            .unwrap()
            .seal_entry("github", b"s\0e\0c\0r\0e\0t\0")
            .unwrap();
        // Cross-entry substitution must fail due to entry_name AAD binding!
        assert!(mgr
            .ensure_unlocked(now)
            .unwrap()
            .open_entry("gitlab", &sealed_item)
            .is_err());
        mgr.lock_now();

        // Failures 1..=4 -> InvalidCredentials, no backoff yet
        for attempt in 1..=4 {
            assert_eq!(
                mgr.unlock_with_password(&envelope, &wrong, now).unwrap_err(),
                VaultLockError::InvalidCredentials
            );
            assert_eq!(mgr.failed_attempts(), attempt);
        }

        // 5th consecutive failure -> locks out for 15s
        assert_eq!(
            mgr.unlock_with_password(&envelope, &wrong, now).unwrap_err(),
            VaultLockError::InvalidCredentials
        );
        assert_eq!(mgr.failed_attempts(), 5);
        assert_eq!(
            mgr.unlock_with_password(&envelope, &master, now + Duration::from_secs(14))
                .unwrap_err(),
            VaultLockError::Backoff {
                remaining: Duration::from_secs(1),
                failed_attempts: 5,
            }
        );

        // After 15s, 6th failure -> locks out for 30s
        now += Duration::from_secs(15);
        assert_eq!(
            mgr.unlock_with_password(&envelope, &wrong, now).unwrap_err(),
            VaultLockError::InvalidCredentials
        );
        assert_eq!(
            mgr.unlock_with_password(&envelope, &master, now + Duration::from_secs(29))
                .unwrap_err(),
            VaultLockError::Backoff {
                remaining: Duration::from_secs(1),
                failed_attempts: 6,
            }
        );

        // After 30s, 7th failure -> locks out for 60s
        now += Duration::from_secs(30);
        assert_eq!(
            mgr.unlock_with_password(&envelope, &wrong, now).unwrap_err(),
            VaultLockError::InvalidCredentials
        );
        assert_eq!(
            mgr.unlock_with_password(&envelope, &master, now + Duration::from_secs(59))
                .unwrap_err(),
            VaultLockError::Backoff {
                remaining: Duration::from_secs(1),
                failed_attempts: 7,
            }
        );

        // Slot-swapping attack (passing master_slot as recovery_slot) must fail AAD check!
        now += Duration::from_secs(60);
        let mut swapped = envelope.clone();
        swapped.recovery_slot = swapped.master_slot.clone();
        assert_eq!(
            mgr.unlock_with_recovery_key(&swapped, &master, now)
                .unwrap_err(),
            VaultLockError::InvalidCredentials
        );

        // Wait out backoff, unlock via 256-bit recovery key, rotate master password, and verify DEK preserved!
        now += Duration::from_secs(60);
        mgr.unlock_with_recovery_key(&envelope, &recovery, now)
            .unwrap();
        assert_eq!(mgr.failed_attempts(), 0);

        let old_nonce = envelope.master_slot.nonce_b64.clone();
        let new_master = utf16_secret("RotatedMasterPassphrase456!");
        mgr.reset_master_password_with_recovery(&mut envelope, &recovery, &new_master, now)
            .unwrap();
        assert_ne!(envelope.master_slot.nonce_b64, old_nonce);

        // Whitespace-only 12+ character passphrases are rejected as WeakPassword
        assert_eq!(
            VaultKeyEnvelope::enroll(&utf16_secret("              "), false).unwrap_err(),
            VaultLockError::WeakPassword
        );

        mgr.lock_now();
        assert!(mgr.unlock_with_password(&envelope, &master, now).is_err());
        mgr.unlock_with_password(&envelope, &new_master, now)
            .unwrap();
        let recovered_plain = mgr
            .ensure_unlocked(now)
            .unwrap()
            .open_entry("github", &sealed_item)
            .unwrap();
        assert_eq!(recovered_plain.0, b"s\0e\0c\0r\0e\0t\0");
    }

    #[test]
    fn persisted_backoff_uses_absolute_utc_expiry_and_clamps_clock_skew() {
        let master = utf16_secret("CorrectMasterPassphrase!777");
        let wrong = utf16_secret("WrongMasterPassphrase!8888");
        let (mut envelope, _recovery) = VaultKeyEnvelope::enroll(&master, false).unwrap();

        let t0 = Instant::now();
        let unix_t0 = 1_795_340_000u64;
        let mut mgr = VaultLockManager::new();
        for _ in 0..5 {
            assert!(mgr.unlock_with_password(&envelope, &wrong, t0).is_err());
        }
        mgr.sync_backoff_to_envelope_at_unix(&mut envelope, t0, unix_t0);
        assert_eq!(envelope.persisted_failed_attempts, 5);
        assert_eq!(envelope.persisted_lockout_until_unix_secs, unix_t0 + 15);

        // Restarting 5 seconds later -> still locked out for the remaining 10s!
        let mut restarted_soon = VaultLockManager::new();
        restarted_soon.restore_backoff_from_envelope_at_unix(&envelope, t0, unix_t0 + 5);
        assert_eq!(
            restarted_soon
                .unlock_with_password(&envelope, &master, t0 + Duration::from_secs(9))
                .unwrap_err(),
            VaultLockError::Backoff {
                remaining: Duration::from_secs(1),
                failed_attempts: 5,
            }
        );

        // Restarting 2 hours later -> absolute UTC deadline already passed, so NO false lockout!
        let mut restarted_hours_later = VaultLockManager::new();
        restarted_hours_later.restore_backoff_from_envelope_at_unix(&envelope, t0, unix_t0 + 7_200);
        restarted_hours_later
            .unlock_with_password(&envelope, &master, t0)
            .expect("restart hours after lockout expiry must allow immediate valid unlock");

        // Backward wall-clock skew clamps remaining lockout to `LOCKOUT_MAX_SECS` (60s).
        envelope.persisted_lockout_until_unix_secs = unix_t0 + 86_400;
        let mut skewed = VaultLockManager::new();
        skewed.restore_backoff_from_envelope_at_unix(&envelope, t0, unix_t0);
        assert!(skewed
            .unlock_with_password(&envelope, &master, t0 + Duration::from_secs(60))
            .is_ok());
    }

    #[test]
    fn helpers_report_remaining_idle_backoff_and_monotonic_lock_epoch() {
        let master = utf16_secret("EpochAndHelperPassphrase!123");
        let wrong = utf16_secret("WrongEpochHelperPassphrase!9");
        let (envelope, _) = VaultKeyEnvelope::enroll(&master, false).unwrap();

        let t0 = Instant::now();
        let mut mgr = VaultLockManager::new();
        assert_eq!(mgr.lock_epoch(), 0);
        assert_eq!(mgr.remaining_idle(t0), None);
        assert_eq!(mgr.backoff_remaining(t0), None);

        // Unlock does not spuriously bump lock_epoch; remaining_idle counts down cleanly
        mgr.unlock_with_password(&envelope, &master, t0).unwrap();
        assert_eq!(mgr.lock_epoch(), 0);
        assert_eq!(mgr.remaining_idle(t0), Some(AUTO_LOCK_IDLE_DURATION));
        assert_eq!(
            mgr.remaining_idle(t0 + Duration::from_secs(120)),
            Some(AUTO_LOCK_IDLE_DURATION - Duration::from_secs(120))
        );

        // Idle expiration transitions Unlocked -> Locked and bumps lock_epoch
        let t_exp = t0 + AUTO_LOCK_IDLE_DURATION;
        assert_eq!(mgr.remaining_idle(t_exp), None);
        assert_eq!(mgr.lock_epoch(), 1);

        // Explicit lock_now increments lock_epoch even when already locked
        mgr.lock_now();
        assert_eq!(mgr.lock_epoch(), 2);

        // Commit with stale epoch discards DEK and returns Locked
        let mut work = VaultLockManager::new();
        work.unlock_with_password(&envelope, &master, t_exp).unwrap();
        assert_eq!(
            mgr.commit_unlocked_if_epoch(1, &mut work).unwrap_err(),
            VaultLockError::Locked
        );
        assert!(work.dek.is_none());
        assert_eq!(mgr.ensure_unlocked(t_exp).unwrap_err(), VaultLockError::Locked);

        // 5 failures populate backoff_remaining
        for _ in 0..5 {
            assert_eq!(
                mgr.unlock_with_password(&envelope, &wrong, t_exp).unwrap_err(),
                VaultLockError::InvalidCredentials
            );
        }
        assert_eq!(mgr.backoff_remaining(t_exp), Some(Duration::from_secs(15)));
        assert_eq!(
            mgr.backoff_remaining(t_exp + Duration::from_secs(15)),
            None
        );
    }

    #[test]
    fn configurable_idle_timeout_enforces_300s_to_3600s_bounds_and_envelope_persistence() {
        let master = utf16_secret("VariableIdleTimeoutPass!2026");
        let (mut envelope, _) = VaultKeyEnvelope::enroll(&master, false).unwrap();
        assert_eq!(envelope.auto_lock_idle_secs, None);

        // Backward compatibility: envelope without `auto_lock_idle_secs` key deserializes cleanly.
        let mut legacy_json = serde_json::to_value(&envelope).unwrap();
        assert!(legacy_json.get("auto_lock_idle_secs").is_none());
        let legacy_parsed: VaultKeyEnvelope = serde_json::from_value(legacy_json.clone()).unwrap();
        assert_eq!(legacy_parsed.auto_lock_idle_secs, None);

        // Out-of-bounds values rejected fail-closed
        let mut mgr = VaultLockManager::new();
        assert_eq!(mgr.idle_timeout_secs(), AUTO_LOCK_IDLE_DURATION.as_secs());
        for bad in [0, 1, 299, 3_601, 86_400, u64::MAX] {
            assert_eq!(
                mgr.set_idle_timeout_secs(bad).unwrap_err(),
                VaultLockError::InvalidIdleTimeout
            );
            assert_eq!(mgr.idle_timeout_secs(), AUTO_LOCK_IDLE_DURATION.as_secs());
        }

        // Minimum boundary: 300s (5 minutes)
        let t0 = Instant::now();
        envelope.auto_lock_idle_secs = Some(MIN_AUTO_LOCK_IDLE_SECS);
        mgr.unlock_with_password(&envelope, &master, t0).unwrap();
        assert_eq!(mgr.idle_timeout_secs(), 300);
        assert_eq!(mgr.remaining_idle(t0), Some(Duration::from_secs(300)));
        assert!(mgr.ensure_unlocked(t0 + Duration::from_secs(299)).is_ok());
        // Refreshed at t0 + 299 -> expires at +300 from refresh
        let t_min_exp = t0 + Duration::from_secs(299 + 300);
        assert_eq!(
            mgr.ensure_unlocked(t_min_exp).unwrap_err(),
            VaultLockError::Locked
        );
        assert!(mgr.dek.is_none());
        assert_eq!(mgr.lock_epoch(), 1);

        // Maximum boundary: 3600s (60 minutes)
        envelope.auto_lock_idle_secs = Some(MAX_AUTO_LOCK_IDLE_SECS);
        mgr.unlock_with_password(&envelope, &master, t_min_exp)
            .unwrap();
        assert_eq!(mgr.idle_timeout_secs(), 3600);
        assert!(mgr
            .ensure_unlocked(t_min_exp + Duration::from_secs(3599))
            .is_ok());
        let t_max_exp = t_min_exp + Duration::from_secs(3599 + 3600);
        assert_eq!(
            mgr.ensure_unlocked(t_max_exp).unwrap_err(),
            VaultLockError::Locked
        );
        assert_eq!(mgr.lock_epoch(), 2);

        // Tampered out-of-range envelope field falls back safely to default 1800s (never > 3600s)
        legacy_json["auto_lock_idle_secs"] = serde_json::json!(999_999u64);
        let tampered: VaultKeyEnvelope = serde_json::from_value(legacy_json).unwrap();
        mgr.apply_envelope_idle_timeout(&tampered);
        assert_eq!(mgr.idle_timeout_secs(), AUTO_LOCK_IDLE_DURATION.as_secs());
    }
}
