//! Zero-knowledge E2EE Vault sync envelope state, opaque wire validation,
//! per-account quota enforcement, and strict CAS semantics.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};

use super::{check_version, next_counter, valid_id, Account, Failure, MAX_ACCOUNTS};

pub const MAX_VAULT_ENVELOPES_PER_ACCOUNT: usize = 2;
pub const MAX_VAULT_ENVELOPE_WIRE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_VAULT_SYNC_BODY_BYTES: usize = MAX_VAULT_ENVELOPE_WIRE_BYTES + 4_096;
pub const MAX_VAULT_ENVELOPE_RAW_CIPHERTEXT_BYTES: usize = 1_500_000;
pub const MAX_ACCOUNT_VAULT_SYNC_BYTES: usize = 8 * 1024 * 1024;
pub const VAULT_SYNC_MAGIC: &[u8; 10] = b"NARUVSYNC\x01";
pub const VAULT_SYNC_SALT_BYTES: usize = 32;
pub const VAULT_SYNC_NONCE_BYTES: usize = 12;
pub const VAULT_SYNC_MIN_CIPHERTEXT_BYTES: usize = 16;
pub const MAX_VAULT_RECORD_STORAGE_BYTES: usize = MAX_VAULT_ENVELOPE_WIRE_BYTES + 4_096;
pub const MAX_TOTAL_VAULT_SYNC_DB_BYTES: usize =
    MAX_ACCOUNTS * (MAX_ACCOUNT_VAULT_SYNC_BYTES + 16_384);

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VaultSyncEnvelopeWire {
    pub magic_b64: String,
    pub account_id: String,
    pub object_id: String,
    pub version: u64,
    pub salt_b64: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutVaultSyncRequest {
    pub expected_version: u64,
    pub envelope: VaultSyncEnvelopeWire,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteVaultSyncRequest {
    pub expected_version: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VaultSyncRecord {
    pub object_id: String,
    pub version: u64,
    pub updated_at: u64,
    pub updated_by_device: String,
    pub wire_bytes: usize,
    pub envelope: VaultSyncEnvelopeWire,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeleteVaultSyncView {
    pub object_id: String,
    pub deleted: bool,
    pub deleted_version: u64,
}

/// Validates a sync object ID (`1..=64` ASCII `[A-Za-z0-9._-]`, rejecting `.` and `..`).
pub fn valid_sync_object_id(object_id: &str) -> bool {
    (1..=64).contains(&object_id.len())
        && object_id != "."
        && !object_id.contains("..")
        && object_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

impl VaultSyncEnvelopeWire {
    pub fn validate_wire(
        &self,
        expected_account_id: &str,
        expected_object_id: &str,
    ) -> Result<usize, Failure> {
        if self.account_id != expected_account_id {
            return Err(Failure::new(403, "account_mismatch"));
        }
        if self.object_id != expected_object_id {
            return Err(Failure::new(400, "object_id_mismatch"));
        }
        if !valid_id(&self.account_id) || !valid_sync_object_id(&self.object_id) {
            return Err(Failure::new(400, "invalid_id"));
        }
        if self.version < 1 {
            return Err(Failure::new(400, "invalid_version"));
        }

        let wire_bytes = serde_json::to_vec(self)
            .map_err(|_| Failure::new(400, "invalid_envelope"))?
            .len();
        if wire_bytes > MAX_VAULT_ENVELOPE_WIRE_BYTES {
            return Err(Failure::new(413, "envelope_too_large"));
        }

        if self.magic_b64.len() > 32
            || self.salt_b64.len() > 64
            || self.nonce_b64.len() > 32
        {
            return Err(Failure::new(400, "invalid_envelope"));
        }

        let magic = STANDARD
            .decode(&self.magic_b64)
            .map_err(|_| Failure::new(400, "invalid_envelope"))?;
        if magic.as_slice() != VAULT_SYNC_MAGIC {
            return Err(Failure::new(400, "invalid_envelope"));
        }

        let salt = STANDARD
            .decode(&self.salt_b64)
            .map_err(|_| Failure::new(400, "invalid_envelope"))?;
        if salt.len() != VAULT_SYNC_SALT_BYTES {
            return Err(Failure::new(400, "invalid_envelope"));
        }

        let nonce = STANDARD
            .decode(&self.nonce_b64)
            .map_err(|_| Failure::new(400, "invalid_envelope"))?;
        if nonce.len() != VAULT_SYNC_NONCE_BYTES {
            return Err(Failure::new(400, "invalid_envelope"));
        }

        let ciphertext = STANDARD
            .decode(&self.ciphertext_b64)
            .map_err(|_| Failure::new(400, "invalid_envelope"))?;
        if ciphertext.len() < VAULT_SYNC_MIN_CIPHERTEXT_BYTES {
            return Err(Failure::new(400, "invalid_envelope"));
        }
        if ciphertext.len() > MAX_VAULT_ENVELOPE_RAW_CIPHERTEXT_BYTES {
            return Err(Failure::new(413, "envelope_too_large"));
        }

        Ok(wire_bytes)
    }
}

impl VaultSyncRecord {
    pub(super) fn valid_for(&self, account_id: &str, object_id: &str) -> Result<(), Failure> {
        if self.object_id != object_id
            || self.version < 1
            || self.envelope.version != self.version
            || !valid_id(&self.updated_by_device)
        {
            return Err(Failure::new(400, "invalid_envelope"));
        }
        let wire_bytes = self.envelope.validate_wire(account_id, object_id)?;
        if self.wire_bytes != wire_bytes {
            return Err(Failure::new(400, "invalid_envelope"));
        }
        Ok(())
    }
}

impl Account {
    pub fn vault_sync_envelope(&self, object_id: &str) -> Result<&VaultSyncRecord, Failure> {
        if !valid_sync_object_id(object_id) {
            return Err(Failure::new(400, "invalid_id"));
        }
        self.vault_sync_envelopes
            .get(object_id)
            .ok_or_else(Failure::not_found)
    }

    pub fn put_vault_sync_envelope(
        &mut self,
        account_id: &str,
        path_object_id: &str,
        device_id: &str,
        req: PutVaultSyncRequest,
        now: u64,
    ) -> Result<(&VaultSyncRecord, bool, bool), Failure> {
        if !valid_sync_object_id(path_object_id) || !valid_id(device_id) {
            return Err(Failure::new(400, "invalid_id"));
        }
        let wire_bytes = req
            .envelope
            .validate_wire(account_id, path_object_id)?;

        let existing = self.vault_sync_envelopes.get(path_object_id);
        let is_new = existing.is_none();
        let current_version = existing.map_or(0, |rec| rec.version);
        check_version(current_version, req.expected_version)?;

        let min_floor = if is_new {
            self.vault_sync_version_floors
                .get(path_object_id)
                .copied()
                .unwrap_or(0)
        } else {
            current_version
        };
        let next_version = next_counter(min_floor)?;
        if req.envelope.version != next_version {
            return Err(Failure::new(400, "invalid_version"));
        }

        if is_new && self.vault_sync_envelopes.len() >= MAX_VAULT_ENVELOPES_PER_ACCOUNT {
            return Err(Failure::new(507, "vault_sync_capacity"));
        }
        let other_wire_bytes = self
            .vault_sync_envelopes
            .iter()
            .filter(|(id, _)| id.as_str() != path_object_id)
            .map(|(_, rec)| rec.wire_bytes)
            .try_fold(0usize, |acc, item| acc.checked_add(item))
            .ok_or_else(|| Failure::new(507, "vault_sync_capacity"))?;
        if other_wire_bytes
            .checked_add(wire_bytes)
            .is_none_or(|total| total > MAX_ACCOUNT_VAULT_SYNC_BYTES)
        {
            return Err(Failure::new(507, "vault_sync_capacity"));
        }

        let record = VaultSyncRecord {
            object_id: path_object_id.to_owned(),
            version: next_version,
            updated_at: now,
            updated_by_device: device_id.to_owned(),
            wire_bytes,
            envelope: req.envelope,
        };
        self.vault_sync_envelopes
            .insert(path_object_id.to_owned(), record);
        Ok((self.vault_sync_envelope(path_object_id)?, is_new, true))
    }

    pub fn delete_vault_sync_envelope(
        &mut self,
        path_object_id: &str,
        expected_version: u64,
    ) -> Result<(DeleteVaultSyncView, bool), Failure> {
        if !valid_sync_object_id(path_object_id) {
            return Err(Failure::new(400, "invalid_id"));
        }
        if expected_version == 0 {
            return Err(Failure::new(400, "invalid_version"));
        }
        let current_version = self
            .vault_sync_envelopes
            .get(path_object_id)
            .map_or(0, |rec| rec.version);
        check_version(current_version, expected_version)?;
        let prev_floor = self
            .vault_sync_version_floors
            .get(path_object_id)
            .copied()
            .unwrap_or(0);
        self.vault_sync_version_floors
            .insert(path_object_id.to_owned(), prev_floor.max(current_version));
        self.vault_sync_envelopes
            .retain(|id, _| id != path_object_id);
        Ok((
            DeleteVaultSyncView {
                object_id: path_object_id.to_owned(),
                deleted: true,
                deleted_version: current_version,
            },
            true,
        ))
    }

    pub(crate) fn insert_restored_vault_sync(
        &mut self,
        account_id: &str,
        object_id: String,
        record: VaultSyncRecord,
    ) -> Result<(), Failure> {
        if !valid_sync_object_id(&object_id)
            || self.vault_sync_envelopes.contains_key(&object_id)
        {
            return Err(Failure::new(400, "invalid_envelope"));
        }
        record.valid_for(account_id, &object_id)?;
        if self.vault_sync_envelopes.len() >= MAX_VAULT_ENVELOPES_PER_ACCOUNT {
            return Err(Failure::new(507, "vault_sync_capacity"));
        }
        let next_total = self
            .vault_sync_envelopes
            .values()
            .map(|rec| rec.wire_bytes)
            .try_fold(record.wire_bytes, |acc, item| acc.checked_add(item))
            .ok_or_else(|| Failure::new(507, "vault_sync_capacity"))?;
        if next_total > MAX_ACCOUNT_VAULT_SYNC_BYTES {
            return Err(Failure::new(507, "vault_sync_capacity"));
        }
        self.vault_sync_envelopes.insert(object_id, record);
        Ok(())
    }

    pub(super) fn valid_vault_sync(&self, account_id: &str) -> bool {
        if self.vault_sync_envelopes.len() > MAX_VAULT_ENVELOPES_PER_ACCOUNT
            || self.vault_sync_version_floors.len() > 32
            || self
                .vault_sync_version_floors
                .keys()
                .any(|k| !valid_sync_object_id(k))
        {
            return false;
        }
        let mut total = 0usize;
        for (object_id, record) in self.vault_sync_envelopes.iter() {
            if !valid_sync_object_id(object_id) || record.valid_for(account_id, object_id).is_err()
            {
                return false;
            }
            let Some(next) = total.checked_add(record.wire_bytes) else {
                return false;
            };
            total = next;
        }
        total <= MAX_ACCOUNT_VAULT_SYNC_BYTES
    }
}
