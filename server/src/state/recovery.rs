use std::{collections::BTreeSet, sync::Arc};

use serde::{Deserialize, Serialize};

use super::{check_version, next_counter, Account, Failure, SecretHash, State};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RecoveryKey {
    version: u64,
    hash: SecretHash,
    consumed: bool,
    // Reserve replaced keys and administrator secrets against future enrollment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    retired: Vec<SecretHash>,
}

impl RecoveryKey {
    pub(super) fn uses_secret(&self, hash: SecretHash) -> bool {
        self.hash.matches(hash) || self.retired.iter().any(|previous| previous.matches(hash))
    }
}

pub(crate) enum RecoveryAccess {
    Active,
    Receipt,
}

#[derive(Serialize)]
pub(crate) struct RecoveryStatus<'a> {
    id: &'a str,
    enabled: bool,
    version: u64,
}

impl Account {
    pub(crate) fn recovery_status<'a>(&self, id: &'a str) -> RecoveryStatus<'a> {
        RecoveryStatus {
            id,
            enabled: self.recovery.as_ref().is_some_and(|key| !key.consumed),
            version: self.recovery.as_ref().map_or(0, |key| key.version),
        }
    }

    pub(crate) fn recovery_access(&self, hash: SecretHash) -> Option<RecoveryAccess> {
        let key = self
            .recovery
            .as_ref()
            .filter(|key| key.hash.matches(hash))?;
        Some(if key.consumed {
            RecoveryAccess::Receipt
        } else {
            RecoveryAccess::Active
        })
    }
}

impl State {
    pub(crate) fn set_recovery_key(
        &mut self,
        id: &str,
        expected: u64,
        hash: SecretHash,
    ) -> Result<bool, Failure> {
        let account = self.accounts.get(id).ok_or_else(Failure::unauthorized)?;
        let current = account.recovery_status(id).version;
        if expected.checked_add(1) == Some(current)
            && matches!(account.recovery_access(hash), Some(RecoveryAccess::Active))
        {
            return Ok(false);
        }
        check_version(current, expected)?;
        if self.credential_is_used(hash) {
            return Err(Failure::new(400, "credential_reused"));
        }

        let version = next_counter(current)?;
        let account = self.accounts.get_mut(id).expect("authenticated account");
        match &mut account.recovery {
            Some(key) => {
                let key = Arc::make_mut(key);
                key.retired.push(key.hash);
                key.version = version;
                key.hash = hash;
                key.consumed = false;
            }
            None => {
                account.recovery = Some(Arc::new(RecoveryKey {
                    version,
                    hash,
                    consumed: false,
                    retired: Vec::new(),
                }));
            }
        }
        Ok(true)
    }

    pub(crate) fn recover_account(
        &mut self,
        id: &str,
        hash: SecretHash,
        admin: SecretHash,
    ) -> Result<(), Failure> {
        let account = self.accounts.get(id).ok_or_else(Failure::unauthorized)?;
        if !matches!(account.recovery_access(hash), Some(RecoveryAccess::Active)) {
            return Err(Failure::unauthorized());
        }
        if self.credential_is_used(admin) {
            return Err(Failure::new(400, "credential_reused"));
        }

        let account = self.accounts.get_mut(id).expect("authenticated account");
        let key = Arc::make_mut(account.recovery.as_mut().expect("active recovery key"));
        key.version = next_counter(key.version)?;
        key.consumed = true;
        key.retired.push(account.admin_hash);
        account.admin_hash = admin;
        Ok(())
    }

    pub(super) fn valid_recovery_credentials(&self) -> bool {
        let mut hashes = BTreeSet::from([self.bootstrap_hash.0]);
        for account in self.accounts.values() {
            hashes.insert(account.admin_hash.0);
            hashes.extend(account.devices.values().map(|device| device.hash.0));
        }
        self.accounts
            .values()
            .filter_map(|account| account.recovery.as_ref())
            .all(|key| {
                key.version > 0
                    && (!key.consumed || key.version >= 2)
                    && hashes.insert(key.hash.0)
                    && key.retired.iter().all(|hash| hashes.insert(hash.0))
            })
    }
}
