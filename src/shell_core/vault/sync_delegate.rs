//! Lock-free E2EE vault and workspace sync merge delegates and CAS transport runners,
//! extracted from `crate::shell_core::vault`.

use super::*;

struct PendingSyncApply {
    new_entries: Entries,
    new_origins: health::VaultOriginsStore,
    new_passkeys: passkey::PasskeyCatalog,
    added: usize,
    updated: usize,
    conflicts_preserved: usize,
    tombstones_applied: usize,
}

struct HostVaultSyncDelegate<'a> {
    profile_dir: &'a Path,
    vault_path: &'a Path,
    account_id: &'a str,
    now: Instant,
    started: Instant,
    base_lock_epoch: Option<u64>,
    base_entries: Option<Entries>,
    base_origins: Option<health::VaultOriginsStore>,
    base_passkeys: Option<passkey::PasskeyCatalog>,
    pending_apply: Option<PendingSyncApply>,
    committed_entries: Option<Entries>,
    committed_counts: (usize, usize, usize, usize),
}

impl<'a> HostVaultSyncDelegate<'a> {
    fn new(
        profile_dir: &'a Path,
        vault_path: &'a Path,
        account_id: &'a str,
        now: Instant,
    ) -> Self {
        Self {
            profile_dir,
            vault_path,
            account_id,
            now,
            started: Instant::now(),
            base_lock_epoch: None,
            base_entries: None,
            base_origins: None,
            base_passkeys: None,
            pending_apply: None,
            committed_entries: None,
            committed_counts: (0, 0, 0, 0),
        }
    }

    fn effective_now(&self) -> Instant {
        self.now + self.started.elapsed()
    }
}

impl crate::device_service::vault_sync_client::VaultSyncMergeDelegate for HostVaultSyncDelegate<'_> {
    fn prepare_initial(
        &mut self,
        object_id: &str,
    ) -> Result<(u64, crate::device_service::vault_sync_client::VaultSyncEnvelopeWire), crate::device_service::vault_sync_client::VaultSyncClientError> {
        use crate::device_service::vault_sync_client::VaultSyncClientError;
        let key = profile_lock_key(self.profile_dir);
        let eff_now = self.effective_now();
        with_busy_and_dek(self.profile_dir, eff_now, |dek_opt| {
            let dek = dek_opt.ok_or_else(|| {
                "E2EE Vault 동기화를 사용하려면 먼저 Vault 마스터 잠금을 설정하고 잠금을 해제해야 합니다."
                    .to_owned()
            })?;
            let persisted =
                sync_crypto::get_last_sync_version(self.profile_dir, self.account_id, object_id)?;
            let target_version = persisted
                .checked_add(1)
                .ok_or_else(|| "동기화 버전 번호가 허용 범위를 초과했습니다.".to_owned())?;
            let entries = read_entries(self.vault_path)?;
            let origins = health::load_origins(self.profile_dir)?;
            let passkeys = passkey::load_passkeys(self.profile_dir)?;
            let now_unix = unix_now_secs()?;
            let snapshot = sync_crypto::export_sync_snapshot(
                &entries,
                &origins,
                &passkeys.entries,
                Some(dek),
                now_unix,
            )?;
            let envelope = sync_crypto::seal_sync_envelope(
                dek,
                self.account_id,
                object_id,
                target_version,
                &snapshot,
            )
            .map_err(|e| e.to_string())?;
            self.base_lock_epoch = Some(capture_lock_epoch(&key));
            self.base_entries = Some(entries);
            self.base_origins = Some(origins);
            self.base_passkeys = Some(passkeys);
            self.pending_apply = None;
            Ok((persisted, sync_env_to_wire(envelope)))
        })
        .map_err(VaultSyncClientError::InvalidInput)
    }

    fn resolve_conflict_and_reseal(
        &mut self,
        object_id: &str,
        remote: Option<&crate::device_service::vault_sync_client::VaultSyncRecordDto>,
        conflict_current_version: Option<u64>,
    ) -> Result<(u64, crate::device_service::vault_sync_client::VaultSyncEnvelopeWire), crate::device_service::vault_sync_client::VaultSyncClientError> {
        use crate::device_service::vault_sync_client::VaultSyncClientError;
        let key = profile_lock_key(self.profile_dir);
        let eff_now = self.effective_now();
        with_busy_and_dek_err(
            self.profile_dir,
            eff_now,
            VaultSyncClientError::InvalidInput,
            |dek_opt| {
                let dek = dek_opt.ok_or_else(|| {
                    VaultSyncClientError::InvalidInput(
                        "E2EE Vault 동기화를 사용하려면 먼저 Vault 마스터 잠금을 설정하고 잠금을 해제해야 합니다."
                            .into(),
                    )
                })?;
                let persisted =
                    sync_crypto::get_last_sync_version(self.profile_dir, self.account_id, object_id)
                        .map_err(VaultSyncClientError::InvalidInput)?;
                let orig_entries =
                    read_entries(self.vault_path).map_err(VaultSyncClientError::InvalidInput)?;
                let orig_origins =
                    health::load_origins(self.profile_dir).map_err(VaultSyncClientError::InvalidInput)?;
                let orig_passkeys =
                    passkey::load_passkeys(self.profile_dir).map_err(VaultSyncClientError::InvalidInput)?;
                let now_unix = unix_now_secs().map_err(VaultSyncClientError::InvalidInput)?;
                let local_snapshot = sync_crypto::export_sync_snapshot(
                    &orig_entries,
                    &orig_origins,
                    &orig_passkeys.entries,
                    Some(dek),
                    now_unix,
                )
                .map_err(VaultSyncClientError::InvalidInput)?;
                match remote {
                    Some(rec) => {
                        if persisted > 0 && rec.version < persisted {
                            return Err(VaultSyncClientError::InvalidResponse(
                                "원격 동기화 봉투 버전이 이 기기보다 낮아 롤백이 차단되었습니다.".into(),
                            ));
                        }
                        let effective_min = persisted
                            .max(conflict_current_version.unwrap_or(1))
                            .max(1);
                        let remote_snapshot = sync_crypto::open_sync_envelope(
                            dek,
                            self.account_id,
                            object_id,
                            effective_min,
                            &wire_to_sync_env(&rec.envelope),
                        )
                        .map_err(|e| VaultSyncClientError::InvalidResponse(e.to_string()))?;
                        let report =
                            sync_crypto::merge_vault_snapshots(&local_snapshot, &remote_snapshot);
                        drop(local_snapshot);
                        drop(remote_snapshot);
                        let (new_entries, new_origins, merged_passkeys) =
                            sync_crypto::apply_merged_snapshot(&report.merged, Some(dek))
                                .map_err(VaultSyncClientError::InvalidInput)?;
                        let target_version = rec.version.checked_add(1).ok_or_else(|| {
                            VaultSyncClientError::InvalidInput(
                                "동기화 버전 번호가 허용 범위를 초과했습니다.".into(),
                            )
                        })?;
                        let sealed = sync_crypto::seal_sync_envelope(
                            dek,
                            self.account_id,
                            object_id,
                            target_version,
                            &report.merged,
                        )
                        .map_err(|e| VaultSyncClientError::InvalidInput(e.to_string()))?;
                        self.base_lock_epoch = Some(capture_lock_epoch(&key));
                        self.base_entries = Some(orig_entries);
                        self.base_origins = Some(orig_origins);
                        self.base_passkeys = Some(orig_passkeys);
                        self.pending_apply = Some(PendingSyncApply {
                            new_entries,
                            new_origins,
                            new_passkeys: passkey::PasskeyCatalog {
                                version: passkey::PASSKEYS_SCHEMA_VERSION,
                                entries: merged_passkeys,
                            },
                            added: report.added,
                            updated: report.updated,
                            conflicts_preserved: report.conflicts_preserved,
                            tombstones_applied: report.tombstones_applied,
                        });
                        Ok((rec.version, sync_env_to_wire(sealed)))
                    }
                    None => {
                        if persisted > 0 {
                            return Err(VaultSyncClientError::Conflict {
                                current_version: conflict_current_version,
                                message: "원격 동기화 봉투가 삭제되어 버전을 되돌릴 수 없습니다."
                                    .into(),
                            });
                        }
                        let sealed = sync_crypto::seal_sync_envelope(
                            dek,
                            self.account_id,
                            object_id,
                            1,
                            &local_snapshot,
                        )
                        .map_err(|e| VaultSyncClientError::InvalidInput(e.to_string()))?;
                        self.base_lock_epoch = Some(capture_lock_epoch(&key));
                        self.base_entries = Some(orig_entries);
                        self.base_origins = Some(orig_origins);
                        self.base_passkeys = Some(orig_passkeys);
                        self.pending_apply = None;
                        Ok((0, sync_env_to_wire(sealed)))
                    }
                }
            },
        )
    }

    fn commit_accepted(
        &mut self,
        object_id: &str,
        committed: &crate::device_service::vault_sync_client::VaultSyncRecordDto,
    ) -> Result<(), crate::device_service::vault_sync_client::VaultSyncClientError> {
        use crate::device_service::vault_sync_client::VaultSyncClientError;
        let key = profile_lock_key(self.profile_dir);
        let eff_now = self.effective_now();
        with_busy_and_dek_err(
            self.profile_dir,
            eff_now,
            VaultSyncClientError::InvalidInput,
            |dek_opt| {
                let _dek = dek_opt.ok_or_else(|| {
                    VaultSyncClientError::InvalidInput(
                        "동기화 중 Vault가 잠겨 로컬 반영이 중단되었습니다.".into(),
                    )
                })?;
                if self.base_lock_epoch != Some(capture_lock_epoch(&key)) {
                    return Err(VaultSyncClientError::InvalidInput(
                        "동기화 중 Vault 잠금 상태가 변경되어 로컬 반영이 중단되었습니다.".into(),
                    ));
                }
                let cur_entries =
                    read_entries(self.vault_path).map_err(VaultSyncClientError::InvalidInput)?;
                if let Some(pending) = self.pending_apply.take() {
                    let cur_origins = health::load_origins(self.profile_dir)
                        .map_err(VaultSyncClientError::InvalidInput)?;
                    let cur_passkeys = passkey::load_passkeys(self.profile_dir)
                        .map_err(VaultSyncClientError::InvalidInput)?;
                    if self.base_entries.as_ref() != Some(&cur_entries)
                        || self.base_origins.as_ref() != Some(&cur_origins)
                        || self.base_passkeys.as_ref() != Some(&cur_passkeys)
                    {
                        return Err(VaultSyncClientError::Conflict {
                            current_version: Some(committed.version),
                            message: "동기화 중 로컬 Vault가 변경되었습니다. 다시 시도해 주세요.".into(),
                        });
                    }
                    persist_merged_sync_snapshot(
                        self.vault_path,
                        self.profile_dir,
                        &cur_entries,
                        &pending.new_entries,
                        &cur_origins,
                        &pending.new_origins,
                        &cur_passkeys,
                        &pending.new_passkeys,
                    )
                    .map_err(VaultSyncClientError::InvalidInput)?;
                    self.committed_entries = Some(pending.new_entries);
                    self.committed_counts = (
                        pending.added,
                        pending.updated,
                        pending.conflicts_preserved,
                        pending.tombstones_applied,
                    );
                } else {
                    self.committed_entries = Some(cur_entries);
                }
                sync_crypto::set_last_sync_version(
                    self.profile_dir,
                    self.account_id,
                    object_id,
                    committed.version,
                )
                .map_err(VaultSyncClientError::InvalidInput)?;
                Ok(())
            },
        )
    }
}

/// Executes lock-free E2EE push/conflict-merge sync using any caller-supplied `VaultSyncTransport`.
/// Never holds `PROFILE_BUSY`, `PROFILE_ENVELOPE_LOCKS`, or `PROFILE_LOCKS` across network calls.
pub(crate) fn sync_vault_now_with_transport<T: crate::device_service::vault_sync_client::VaultSyncTransport>(
    profile_dir: &Path,
    account_id: &str,
    object_id: &str,
    transport: &T,
    now: Instant,
) -> Result<Value, String> {
    if !crate::device_service::vault_sync_client::valid_sync_object_id(object_id) {
        return Err("동기화 object_id 형식이 올바르지 않습니다.".into());
    }
    let vault_path = profile_dir.join(crate::shell_core::DATA_DIR_NAME).join(VAULT_FILE);
    with_busy_and_dek(profile_dir, now, |dek| {
        if dek.is_none() {
            return Err("E2EE Vault 동기화를 사용하려면 먼저 Vault 마스터 잠금을 설정하고 잠금을 해제해야 합니다.".into());
        }
        Ok(())
    })?;

    let mut delegate = HostVaultSyncDelegate::new(profile_dir, &vault_path, account_id, now);
    let outcome =
        crate::device_service::vault_sync_client::sync_with_cas_retry(transport, &mut delegate, object_id)
            .map_err(|err| err.into_redacted_string())?;

    let final_entries = match delegate.committed_entries {
        Some(entries) => entries,
        None => read_entries(&vault_path)?,
    };
    let (added, updated, conflicts_preserved, tombstones_applied) = delegate.committed_counts;
    let mut result = listing(&final_entries, false);
    result["objectId"] = json!(object_id);
    result["version"] = json!(outcome.record.version);
    result["updatedAt"] = json!(outcome.record.updated_at);
    result["updatedByDevice"] = json!(outcome.record.updated_by_device);
    result["attempts"] = json!(outcome.attempts);
    result["conflictRetries"] = json!(outcome.conflict_retries);
    result["added"] = json!(added);
    result["updated"] = json!(updated);
    result["conflictsPreserved"] = json!(conflicts_preserved);
    result["tombstonesApplied"] = json!(tombstones_applied);
    Ok(result)
}

/// Pulls the latest encrypted envelope via `transport` without holding any Vault mutexes across
/// network I/O, then merges and applies LWW updates and tombstones under `PROFILE_BUSY`.
pub(crate) fn sync_vault_pull_with_transport<T: crate::device_service::vault_sync_client::VaultSyncTransport>(
    profile_dir: &Path,
    account_id: &str,
    object_id: &str,
    transport: &T,
    now: Instant,
) -> Result<Value, String> {
    if !crate::device_service::vault_sync_client::valid_sync_object_id(object_id) {
        return Err("동기화 object_id 형식이 올바르지 않습니다.".into());
    }
    let vault_path = profile_dir.join(crate::shell_core::DATA_DIR_NAME).join(VAULT_FILE);
    let started = Instant::now();
    with_busy_and_dek(profile_dir, now, |dek| {
        if dek.is_none() {
            return Err("E2EE Vault 동기화를 사용하려면 먼저 Vault 마스터 잠금을 설정하고 잠금을 해제해야 합니다.".into());
        }
        Ok(())
    })?;

    // Fetch strictly outside all Vault locks.
    let fetched = transport
        .fetch_envelope(object_id)
        .map_err(|err| err.into_redacted_string())?;

    with_busy_and_dek(profile_dir, now + started.elapsed(), |dek_opt| {
        let dek = dek_opt.ok_or_else(|| {
            "E2EE Vault 동기화를 사용하려면 먼저 Vault 마스터 잠금을 설정하고 잠금을 해제해야 합니다."
                .to_owned()
        })?;
        let persisted = sync_crypto::get_last_sync_version(profile_dir, account_id, object_id)?;
        let orig_entries = read_entries(&vault_path)?;
        let Some(rec) = fetched else {
            let mut result = listing(&orig_entries, false);
            result["objectId"] = json!(object_id);
            result["exists"] = json!(false);
            result["changed"] = json!(false);
            result["version"] = json!(persisted);
            return Ok(result);
        };
        if persisted > 0 && rec.version < persisted {
            return Err("원격 동기화 봉투 버전이 이 기기보다 낮아 롤백이 차단되었습니다.".into());
        }
        let effective_min = persisted.max(1);
        let remote_snapshot = sync_crypto::open_sync_envelope(
            dek,
            account_id,
            object_id,
            effective_min,
            &wire_to_sync_env(&rec.envelope),
        )
        .map_err(|e| e.to_string())?;

        let orig_origins = health::load_origins(profile_dir)?;
        let orig_passkeys = passkey::load_passkeys(profile_dir)?;
        let now_unix = unix_now_secs()?;
        let local_snapshot = sync_crypto::export_sync_snapshot(
            &orig_entries,
            &orig_origins,
            &orig_passkeys.entries,
            Some(dek),
            now_unix,
        )?;
        let report = sync_crypto::merge_vault_snapshots(&local_snapshot, &remote_snapshot);
        drop(local_snapshot);
        drop(remote_snapshot);

        let (new_entries, new_origins, merged_passkeys) =
            sync_crypto::apply_merged_snapshot(&report.merged, Some(dek))?;
        let new_passkeys = passkey::PasskeyCatalog {
            version: passkey::PASSKEYS_SCHEMA_VERSION,
            entries: merged_passkeys,
        };

        persist_merged_sync_snapshot(
            &vault_path,
            profile_dir,
            &orig_entries,
            &new_entries,
            &orig_origins,
            &new_origins,
            &orig_passkeys,
            &new_passkeys,
        )?;
        sync_crypto::set_last_sync_version(profile_dir, account_id, object_id, rec.version)?;

        let mut result = listing(&new_entries, false);
        result["objectId"] = json!(object_id);
        result["exists"] = json!(true);
        result["changed"] = json!(true);
        result["version"] = json!(rec.version);
        result["updatedAt"] = json!(rec.updated_at);
        result["updatedByDevice"] = json!(rec.updated_by_device);
        result["added"] = json!(report.added);
        result["updated"] = json!(report.updated);
        result["conflictsPreserved"] = json!(report.conflicts_preserved);
        result["tombstonesApplied"] = json!(report.tombstones_applied);
        Ok(result)
    })
}

struct HostWorkspaceSyncDelegate<'a> {
    profile_dir: &'a Path,
    account_id: &'a str,
    extension_origin: &'a str,
    now: Instant,
    started: Instant,
    base_lock_epoch: Option<u64>,
    pending_merged: Option<(crate::workspace_sessions::WorkspaceSessionsFile, usize, usize)>,
    committed_counts: (usize, usize, usize),
}

impl<'a> HostWorkspaceSyncDelegate<'a> {
    fn new(
        profile_dir: &'a Path,
        account_id: &'a str,
        extension_origin: &'a str,
        now: Instant,
    ) -> Self {
        Self {
            profile_dir,
            account_id,
            extension_origin,
            now,
            started: Instant::now(),
            base_lock_epoch: None,
            pending_merged: None,
            committed_counts: (0, 0, 0),
        }
    }

    fn effective_now(&self) -> Instant {
        self.now + self.started.elapsed()
    }
}

impl crate::device_service::vault_sync_client::VaultSyncMergeDelegate
    for HostWorkspaceSyncDelegate<'_>
{
    fn prepare_initial(
        &mut self,
        object_id: &str,
    ) -> Result<
        (u64, crate::device_service::vault_sync_client::VaultSyncEnvelopeWire),
        crate::device_service::vault_sync_client::VaultSyncClientError,
    > {
        use crate::device_service::vault_sync_client::VaultSyncClientError;
        let key = profile_lock_key(self.profile_dir);
        let eff_now = self.effective_now();
        with_busy_and_dek_err(
            self.profile_dir,
            eff_now,
            VaultSyncClientError::InvalidInput,
            |dek_opt| {
                let dek = dek_opt.ok_or_else(|| {
                    VaultSyncClientError::InvalidInput(
                        "워크스페이스 E2EE 동기화를 사용하려면 Vault 마스터 잠금을 해제해야 합니다."
                            .into(),
                    )
                })?;
                let persisted = sync_crypto::get_last_sync_version(
                    self.profile_dir,
                    self.account_id,
                    object_id,
                )
                .map_err(VaultSyncClientError::InvalidInput)?;
                let target_version = persisted.checked_add(1).ok_or_else(|| {
                    VaultSyncClientError::InvalidInput(
                        "동기화 버전 번호가 허용 범위를 초과했습니다.".into(),
                    )
                })?;
                let ws_file = crate::workspace_sessions::read_sessions_file(
                    self.profile_dir,
                    self.extension_origin,
                )
                .map_err(VaultSyncClientError::InvalidInput)?;
                let sealed = sync_crypto::seal_workspace_sync_envelope(
                    dek,
                    self.account_id,
                    object_id,
                    target_version,
                    &ws_file,
                    self.extension_origin,
                )
                .map_err(|e| VaultSyncClientError::InvalidInput(e.to_string()))?;
                self.base_lock_epoch = Some(capture_lock_epoch(&key));
                self.pending_merged = None;
                self.committed_counts = (0, 0, ws_file.sessions.len());
                Ok((persisted, sync_env_to_wire(sealed)))
            },
        )
    }

    fn resolve_conflict_and_reseal(
        &mut self,
        object_id: &str,
        remote: Option<&crate::device_service::vault_sync_client::VaultSyncRecordDto>,
        conflict_current_version: Option<u64>,
    ) -> Result<
        (u64, crate::device_service::vault_sync_client::VaultSyncEnvelopeWire),
        crate::device_service::vault_sync_client::VaultSyncClientError,
    > {
        use crate::device_service::vault_sync_client::VaultSyncClientError;
        let key = profile_lock_key(self.profile_dir);
        let eff_now = self.effective_now();
        with_busy_and_dek_err(
            self.profile_dir,
            eff_now,
            VaultSyncClientError::InvalidInput,
            |dek_opt| {
                let dek = dek_opt.ok_or_else(|| {
                    VaultSyncClientError::InvalidInput(
                        "워크스페이스 E2EE 동기화를 사용하려면 Vault 마스터 잠금을 해제해야 합니다."
                            .into(),
                    )
                })?;
                let persisted = sync_crypto::get_last_sync_version(
                    self.profile_dir,
                    self.account_id,
                    object_id,
                )
                .map_err(VaultSyncClientError::InvalidInput)?;
                let local_ws = crate::workspace_sessions::read_sessions_file(
                    self.profile_dir,
                    self.extension_origin,
                )
                .map_err(VaultSyncClientError::InvalidInput)?;
                match remote {
                    Some(rec) => {
                        if persisted > 0 && rec.version < persisted {
                            return Err(VaultSyncClientError::InvalidInput(
                                "원격 워크스페이스 봉투 버전이 이 기기보다 낮아 롤백이 차단되었습니다."
                                    .into(),
                            ));
                        }
                        let effective_min = persisted.max(1);
                        let remote_ws = sync_crypto::open_workspace_sync_envelope(
                            dek,
                            self.account_id,
                            object_id,
                            effective_min,
                            &wire_to_sync_env(&rec.envelope),
                            self.extension_origin,
                        )
                        .map_err(|e| VaultSyncClientError::InvalidInput(e.to_string()))?;
                        let next_version = rec.version.checked_add(1).ok_or_else(|| {
                            VaultSyncClientError::InvalidInput(
                                "동기화 버전 번호가 허용 범위를 초과했습니다.".into(),
                            )
                        })?;
                        let report = sync_crypto::merge_workspace_sessions(&local_ws, &remote_ws);
                        let total = report.merged.sessions.len();
                        let sealed = sync_crypto::seal_workspace_sync_envelope(
                            dek,
                            self.account_id,
                            object_id,
                            next_version,
                            &report.merged,
                            self.extension_origin,
                        )
                        .map_err(|e| VaultSyncClientError::InvalidInput(e.to_string()))?;
                        self.base_lock_epoch = Some(capture_lock_epoch(&key));
                        self.pending_merged = Some((report.merged, report.added, report.updated));
                        self.committed_counts = (report.added, report.updated, total);
                        Ok((rec.version, sync_env_to_wire(sealed)))
                    }
                    None => {
                        if persisted > 0 {
                            return Err(VaultSyncClientError::Conflict {
                                current_version: conflict_current_version,
                                message: "원격 동기화 봉투가 삭제되어 버전을 되돌릴 수 없습니다."
                                    .into(),
                            });
                        }
                        let sealed = sync_crypto::seal_workspace_sync_envelope(
                            dek,
                            self.account_id,
                            object_id,
                            1,
                            &local_ws,
                            self.extension_origin,
                        )
                        .map_err(|e| VaultSyncClientError::InvalidInput(e.to_string()))?;
                        self.base_lock_epoch = Some(capture_lock_epoch(&key));
                        self.pending_merged = None;
                        self.committed_counts = (0, 0, local_ws.sessions.len());
                        Ok((0, sync_env_to_wire(sealed)))
                    }
                }
            },
        )
    }

    fn commit_accepted(
        &mut self,
        object_id: &str,
        committed: &crate::device_service::vault_sync_client::VaultSyncRecordDto,
    ) -> Result<(), crate::device_service::vault_sync_client::VaultSyncClientError> {
        use crate::device_service::vault_sync_client::VaultSyncClientError;
        let key = profile_lock_key(self.profile_dir);
        let eff_now = self.effective_now();
        with_busy_and_dek_err(
            self.profile_dir,
            eff_now,
            VaultSyncClientError::InvalidInput,
            |dek_opt| {
                let _dek = dek_opt.ok_or_else(|| {
                    VaultSyncClientError::InvalidInput(
                        "동기화 중 Vault가 잠겨 로컬 반영이 중단되었습니다.".into(),
                    )
                })?;
                if self.base_lock_epoch != Some(capture_lock_epoch(&key)) {
                    return Err(VaultSyncClientError::InvalidInput(
                        "동기화 중 Vault 잠금 상태가 변경되어 로컬 반영이 중단되었습니다.".into(),
                    ));
                }
                if let Some((merged, added, updated)) = self.pending_merged.take() {
                    let total = merged.sessions.len();
                    crate::workspace_sessions::write_sessions_file(
                        self.profile_dir,
                        &merged,
                        self.extension_origin,
                    )
                    .map_err(VaultSyncClientError::InvalidInput)?;
                    self.committed_counts = (added, updated, total);
                }
                sync_crypto::set_last_sync_version(
                    self.profile_dir,
                    self.account_id,
                    object_id,
                    committed.version,
                )
                .map_err(VaultSyncClientError::InvalidInput)?;
                Ok(())
            },
        )
    }
}

pub(crate) fn sync_workspace_now_with_transport<
    T: crate::device_service::vault_sync_client::VaultSyncTransport,
>(
    profile_dir: &Path,
    account_id: &str,
    object_id: &str,
    extension_origin: &str,
    transport: &T,
    now: Instant,
) -> Result<Value, String> {
    if !crate::device_service::vault_sync_client::valid_sync_object_id(object_id) {
        return Err("동기화 object_id 형식이 올바르지 않습니다.".into());
    }
    with_busy_and_dek(profile_dir, now, |dek| {
        if dek.is_none() {
            return Err("워크스페이스 E2EE 동기화를 사용하려면 Vault 마스터 잠금을 설정하고 잠금을 해제해야 합니다.".into());
        }
        Ok(())
    })?;
    let mut delegate =
        HostWorkspaceSyncDelegate::new(profile_dir, account_id, extension_origin, now);
    let outcome = crate::device_service::vault_sync_client::sync_with_cas_retry(
        transport,
        &mut delegate,
        object_id,
    )
    .map_err(|err| err.into_redacted_string())?;
    let (added, updated, total_sessions) = delegate.committed_counts;
    Ok(json!({
        "ok": true,
        "objectId": object_id,
        "version": outcome.record.version,
        "updatedAt": outcome.record.updated_at,
        "added": added,
        "updated": updated,
        "totalSessions": total_sessions,
    }))
}

pub(crate) fn sync_workspace_pull_with_transport<
    T: crate::device_service::vault_sync_client::VaultSyncTransport,
>(
    profile_dir: &Path,
    account_id: &str,
    object_id: &str,
    extension_origin: &str,
    transport: &T,
    now: Instant,
) -> Result<Value, String> {
    if !crate::device_service::vault_sync_client::valid_sync_object_id(object_id) {
        return Err("동기화 object_id 형식이 올바르지 않습니다.".into());
    }
    let started = Instant::now();
    with_busy_and_dek(profile_dir, now, |dek| {
        if dek.is_none() {
            return Err("워크스페이스 E2EE 동기화를 사용하려면 Vault 마스터 잠금을 설정하고 잠금을 해제해야 합니다.".into());
        }
        Ok(())
    })?;
    let fetched = transport
        .fetch_envelope(object_id)
        .map_err(|err| err.into_redacted_string())?;
    with_busy_and_dek(profile_dir, now + started.elapsed(), |dek_opt| {
        let dek = dek_opt.ok_or_else(|| {
            "워크스페이스 E2EE 동기화를 사용하려면 Vault 마스터 잠금을 해제해야 합니다.".to_owned()
        })?;
        let persisted = sync_crypto::get_last_sync_version(profile_dir, account_id, object_id)?;
        let Some(rec) = fetched else {
            let local_ws = crate::workspace_sessions::read_sessions_file(profile_dir, extension_origin)?;
            return Ok(json!({
                "ok": true,
                "objectId": object_id,
                "exists": false,
                "changed": false,
                "version": persisted,
                "totalSessions": local_ws.sessions.len(),
            }));
        };
        if persisted > 0 && rec.version < persisted {
            return Err("원격 워크스페이스 봉투 버전이 이 기기보다 낮아 롤백이 차단되었습니다.".into());
        }
        let remote_ws = sync_crypto::open_workspace_sync_envelope(
            dek,
            account_id,
            object_id,
            persisted.max(1),
            &wire_to_sync_env(&rec.envelope),
            extension_origin,
        )
        .map_err(|e| e.to_string())?;
        let local_ws = crate::workspace_sessions::read_sessions_file(profile_dir, extension_origin)?;
        let report = sync_crypto::merge_workspace_sessions(&local_ws, &remote_ws);
        let total_sessions = report.merged.sessions.len();
        crate::workspace_sessions::write_sessions_file(
            profile_dir,
            &report.merged,
            extension_origin,
        )?;
        sync_crypto::set_last_sync_version(profile_dir, account_id, object_id, rec.version)?;
        Ok(json!({
            "ok": true,
            "objectId": object_id,
            "exists": true,
            "changed": true,
            "version": rec.version,
            "updatedAt": rec.updated_at,
            "added": report.added,
            "updated": report.updated,
            "totalSessions": total_sessions,
        }))
    })
}
