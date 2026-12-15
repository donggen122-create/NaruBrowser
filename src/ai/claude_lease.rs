//! Materialize only the selected Naru profile's Claude credentials while in use.
//!
//! Sprint S4-3 (Track A-M2): Profile-scoped `CredentialLeaseManager` with
//! reference-counted `SharedActive` leases, per-run isolated `claude-config`
//! projection, `write_volatile` plaintext buffer zeroization, 0x00 disk scrub
//! before deletion, `ExclusiveAuth` mutual exclusion, and fail-closed
//! `Quarantined` transition on unconfirmed child process shutdown.

use crate::{
    agent_timing::RunTiming,
    ai::{credentials, Cancel, AGENT_LIMIT_ERROR},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    fs::{self, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    ops::{Deref, DerefMut},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{compiler_fence, Ordering},
        Arc, Condvar, Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

const POLL: Duration = Duration::from_millis(30);
const REMOVE_PLAINTEXT_ERROR: &str = "실행용 Claude 인증 파일을 지우지 못했습니다.";
const REMOVE_RECORD_ERROR: &str = "Claude 인증 기록을 지우지 못했습니다.";
pub(crate) const QUARANTINED: &str =
    "이 프로필의 Claude 종료를 확인하지 못했습니다. 나루를 다시 시작하세요.";
pub(crate) const BUSY_SHARED_AUTH_ERROR: &str =
    "실행 중인 Claude 대화가 끝난 뒤 계정을 변경할 수 있습니다.";
pub(crate) const BUSY_EXCLUSIVE_AUTH_ERROR: &str =
    "진행 중인 Claude 계정 인증 작업을 먼저 마치거나 취소하세요.";

const SYNTHETIC_MARKERS: &[&str] = &[
    "NARU_SYNTHETIC_CLAUDE_JOB",
    "NARU_SYNTHETIC_CLAUDE_R2",
    "NARU_SYNTHETIC_CLAUDE_S2",
    "NARU_SYNTHETIC_CLAUDE_S2_RECOVERY",
    "NARU_SYNTHETIC_CLAUDE_CODEX_TOOLS",
    "NARU_SYNTHETIC_CLAUDE_GUARD_STREAM",
];

const SYNTHETIC_LOCKS: &[&str] = &["cancel.lock", "cancel-scoped.lock"];

// The host owns the profile for the lifetime of the process. Keep its cleanup
// and quarantine state across separate managers and individual runs.
static PROFILE_MANAGERS: Mutex<BTreeMap<PathBuf, Arc<CredentialLeaseManager>>> =
    Mutex::new(BTreeMap::new());

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LeaseId(u64);

impl LeaseId {
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl fmt::Debug for LeaseId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LeaseId({})", self.0)
    }
}

#[derive(Clone)]
pub struct ActiveLeaseEntry {
    pub lease_id: LeaseId,
    pub isolated_config_dir: PathBuf,
    pub started_at: Instant,
    pub projected_sha256: Option<String>,
    pub generation: u64,
}

impl fmt::Debug for ActiveLeaseEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActiveLeaseEntry")
            .field("lease_id", &self.lease_id)
            .field("isolated_config_dir", &"<redacted>")
            .field("started_at", &self.started_at)
            .field("generation", &self.generation)
            .finish()
    }
}

#[derive(Clone)]
pub enum LeaseState {
    Sealed,
    SharedActive {
        generation: u64,
        active: HashMap<LeaseId, ActiveLeaseEntry>,
    },
    ExclusiveAuth {
        operation: &'static str,
        started_at: Instant,
    },
    /// Entered if any child CLI process fails OS termination confirmation;
    /// persists until the browser process restarts.
    Quarantined {
        since: Instant,
        preserved_config_dirs: Vec<PathBuf>,
    },
}

impl fmt::Debug for LeaseState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sealed => f.write_str("LeaseState::Sealed"),
            Self::SharedActive { generation, active } => f
                .debug_struct("LeaseState::SharedActive")
                .field("generation", generation)
                .field("active_count", &active.len())
                .finish(),
            Self::ExclusiveAuth {
                operation,
                started_at,
            } => f
                .debug_struct("LeaseState::ExclusiveAuth")
                .field("operation", operation)
                .field("started_at", started_at)
                .finish(),
            Self::Quarantined {
                since,
                preserved_config_dirs,
            } => f
                .debug_struct("LeaseState::Quarantined")
                .field("since", since)
                .field("preserved_count", &preserved_config_dirs.len())
                .finish(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum LeaseAcquireError {
    BusyShared { active_count: usize },
    BusyExclusive { operation: &'static str },
    Quarantined,
    Storage(String),
}

impl fmt::Display for LeaseAcquireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BusyShared { .. } => f.write_str(BUSY_SHARED_AUTH_ERROR),
            Self::BusyExclusive { .. } => f.write_str(BUSY_EXCLUSIVE_AUTH_ERROR),
            Self::Quarantined => f.write_str(QUARANTINED),
            Self::Storage(message) => f.write_str(message),
        }
    }
}

impl fmt::Debug for LeaseAcquireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BusyShared { active_count } => f
                .debug_struct("LeaseAcquireError::BusyShared")
                .field("active_count", active_count)
                .finish(),
            Self::BusyExclusive { operation } => f
                .debug_struct("LeaseAcquireError::BusyExclusive")
                .field("operation", operation)
                .finish(),
            Self::Quarantined => f.write_str("LeaseAcquireError::Quarantined"),
            Self::Storage(_) => f.write_str("LeaseAcquireError::Storage(<redacted>)"),
        }
    }
}

impl std::error::Error for LeaseAcquireError {}

struct ManagerInner {
    state: LeaseState,
    next_lease_id: u64,
    generation: u64,
    waiting_exclusive: usize,
    legacy_plain_users: usize,
    legacy_projected_sha256: Option<String>,
    discard_plain: bool,
    discard_sealed: bool,
    pending_isolated_wipes: Vec<PathBuf>,
    quarantined_inflight: HashMap<LeaseId, PathBuf>,
}

impl Default for ManagerInner {
    fn default() -> Self {
        Self {
            state: LeaseState::Sealed,
            next_lease_id: 0,
            generation: 0,
            waiting_exclusive: 0,
            legacy_plain_users: 0,
            legacy_projected_sha256: None,
            discard_plain: false,
            discard_sealed: false,
            pending_isolated_wipes: Vec::new(),
            quarantined_inflight: HashMap::new(),
        }
    }
}

pub struct CredentialLeaseManager {
    account_root: PathBuf,
    claude_dir: PathBuf,
    plain: PathBuf,
    sealed: PathBuf,
    inner: Mutex<ManagerInner>,
    changed: Condvar,
}

impl fmt::Debug for CredentialLeaseManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.inner().state.clone();
        f.debug_struct("CredentialLeaseManager")
            .field("profile", &"<redacted>")
            .field("state", &state)
            .finish()
    }
}

pub struct SharedCredentialLease {
    manager: Arc<CredentialLeaseManager>,
    lease_id: LeaseId,
    isolated_config_dir: PathBuf,
    armed_shutdown: bool,
    confirmed_shutdown: bool,
    finished: bool,
}

impl fmt::Debug for SharedCredentialLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedCredentialLease")
            .field("lease_id", &self.lease_id)
            .field("isolated_config_dir", &"<redacted>")
            .field("armed_shutdown", &self.armed_shutdown)
            .field("confirmed_shutdown", &self.confirmed_shutdown)
            .finish()
    }
}

pub struct ExclusiveCredentialLease {
    manager: Arc<CredentialLeaseManager>,
    operation: &'static str,
    finished: bool,
    retry_cleanup: bool,
}

impl fmt::Debug for ExclusiveCredentialLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExclusiveCredentialLease")
            .field("operation", &self.operation)
            .field("finished", &self.finished)
            .finish()
    }
}

impl CredentialLeaseManager {
    pub fn for_profile(account_root: &Path) -> Result<Arc<Self>, String> {
        let claude_dir =
            fs::canonicalize(account_root.join("claude")).map_err(|_| "Claude 인증 경로 오류")?;
        let canonical_root = claude_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| account_root.to_path_buf());
        let manager = PROFILE_MANAGERS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entry(claude_dir.clone())
            .or_insert_with(|| {
                Arc::new(Self {
                    account_root: canonical_root,
                    plain: claude_dir.join(".credentials.json"),
                    sealed: claude_dir.join("credentials.dpapi"),
                    claude_dir,
                    inner: Mutex::new(ManagerInner::default()),
                    changed: Condvar::new(),
                })
            })
            .clone();
        Ok(manager)
    }

    pub fn state_snapshot(&self) -> LeaseState {
        self.inner().state.clone()
    }

    pub fn acquire_shared(
        self: &Arc<Self>,
        account_root: &Path,
        run_root: &Path,
        cancel: &Cancel,
        timing: Option<&RunTiming>,
    ) -> Result<SharedCredentialLease, String> {
        wait_duration(cancel, timing)?;
        let claude_dir =
            fs::canonicalize(account_root.join("claude")).map_err(|_| "Claude 인증 경로 오류")?;
        if claude_dir != self.claude_dir {
            return Err("Claude 인증 경로 오류".into());
        }
        let canonical_run_root = ensure_plain_directory(run_root)?;
        let isolated_config_dir = canonical_run_root.join("claude-config");

        let mut inner = self.inner();
        loop {
            let wait = wait_duration(cancel, timing)?;
            match &inner.state {
                LeaseState::Quarantined { .. } => return Err(QUARANTINED.into()),
                LeaseState::ExclusiveAuth { .. } => {}
                LeaseState::Sealed if inner.waiting_exclusive > 0 => {}
                LeaseState::Sealed | LeaseState::SharedActive { .. } => break,
            }
            (inner, _) = self
                .changed
                .wait_timeout(inner, wait)
                .unwrap_or_else(|error| error.into_inner());
        }

        inner.discard_pending(&self.plain, &self.sealed)?;
        inner.ingest_legacy_plain_if_idle(&self.plain, &self.sealed)?;
        let projected_sha256 =
            project_isolated_credentials(&self.sealed, &isolated_config_dir)?;
        mirror_synthetic_markers(&self.account_root, &canonical_run_root);

        inner.next_lease_id = inner.next_lease_id.saturating_add(1);
        let lease_id = LeaseId(inner.next_lease_id);
        let next_gen = if matches!(inner.state, LeaseState::Sealed) {
            inner.generation = inner.generation.saturating_add(1);
            inner.generation
        } else {
            inner.generation
        };
        let entry = ActiveLeaseEntry {
            lease_id,
            isolated_config_dir: isolated_config_dir.clone(),
            started_at: Instant::now(),
            projected_sha256,
            generation: next_gen,
        };
        match &mut inner.state {
            LeaseState::Sealed => {
                let mut active = HashMap::new();
                active.insert(lease_id, entry);
                inner.state = LeaseState::SharedActive {
                    generation: next_gen,
                    active,
                };
            }
            LeaseState::SharedActive { active, .. } => {
                active.insert(lease_id, entry);
            }
            LeaseState::ExclusiveAuth { .. } | LeaseState::Quarantined { .. } => {
                let _ = wipe_and_remove_file(
                    &isolated_config_dir.join(".credentials.json"),
                    REMOVE_PLAINTEXT_ERROR,
                );
                let _ = fs::remove_dir(&isolated_config_dir);
                return Err(QUARANTINED.into());
            }
        }
        drop(inner);

        let shared_lease = SharedCredentialLease {
            manager: Arc::clone(self),
            lease_id,
            isolated_config_dir,
            armed_shutdown: false,
            confirmed_shutdown: true,
            finished: false,
        };
        let _ = shared_lease.lease_id().as_u64();
        Ok(shared_lease)
    }

    pub fn acquire_exclusive(
        self: &Arc<Self>,
        account_root: &Path,
        operation: &'static str,
    ) -> Result<ExclusiveCredentialLease, LeaseAcquireError> {
        let claude_dir = fs::canonicalize(account_root.join("claude"))
            .map_err(|_| LeaseAcquireError::Storage("Claude 인증 경로 오류".into()))?;
        if claude_dir != self.claude_dir {
            return Err(LeaseAcquireError::Storage("Claude 인증 경로 오류".into()));
        }
        let mut inner = self.inner();
        match &inner.state {
            LeaseState::Quarantined { .. } => return Err(LeaseAcquireError::Quarantined),
            LeaseState::SharedActive { active, .. } => {
                return Err(LeaseAcquireError::BusyShared {
                    active_count: active.len(),
                });
            }
            LeaseState::ExclusiveAuth {
                operation: active_op,
                ..
            } => {
                return Err(LeaseAcquireError::BusyExclusive {
                    operation: active_op,
                });
            }
            LeaseState::Sealed => {}
        }
        inner
            .discard_pending(&self.plain, &self.sealed)
            .map_err(LeaseAcquireError::Storage)?;
        if operation != "logout" {
            inner
                .restore_legacy_plain(&self.plain, &self.sealed)
                .map_err(LeaseAcquireError::Storage)?;
        }
        inner.state = LeaseState::ExclusiveAuth {
            operation,
            started_at: Instant::now(),
        };
        drop(inner);
        Ok(ExclusiveCredentialLease {
            manager: Arc::clone(self),
            operation,
            finished: false,
            retry_cleanup: false,
        })
    }

    fn inner(&self) -> MutexGuard<'_, ManagerInner> {
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn release_shared_on_drop(
        &self,
        lease_id: LeaseId,
        isolated_config_dir: &Path,
        armed_shutdown: bool,
        confirmed_shutdown: bool,
    ) -> Result<(), String> {
        self.release_shared_internal(
            lease_id,
            isolated_config_dir,
            armed_shutdown,
            confirmed_shutdown,
            false,
        )
    }

    fn release_shared_internal(
        &self,
        lease_id: LeaseId,
        isolated_config_dir: &Path,
        armed_shutdown: bool,
        confirmed_shutdown: bool,
        is_legacy_plain: bool,
    ) -> Result<(), String> {
        let unconfirmed = armed_shutdown && !confirmed_shutdown;
        if !unconfirmed && !is_legacy_plain {
            if let Some(run_root) = isolated_config_dir.parent() {
                mirror_synthetic_locks(run_root, &self.account_root);
            }
        }

        let mut inner = self.inner();
        if is_legacy_plain && inner.legacy_plain_users > 0 {
            inner.legacy_plain_users -= 1;
        }

        if unconfirmed {
            let mut drained = Vec::new();
            match &mut inner.state {
                LeaseState::SharedActive { active, .. } => {
                    active.remove(&lease_id);
                    for (other_id, entry) in active.drain() {
                        drained.push((other_id, entry.isolated_config_dir));
                    }
                    inner.state = LeaseState::Quarantined {
                        since: Instant::now(),
                        preserved_config_dirs: vec![isolated_config_dir.to_path_buf()],
                    };
                }
                LeaseState::Quarantined {
                    preserved_config_dirs,
                    ..
                } => {
                    if !preserved_config_dirs
                        .iter()
                        .any(|dir| dir == isolated_config_dir)
                    {
                        preserved_config_dirs.push(isolated_config_dir.to_path_buf());
                    }
                }
                LeaseState::Sealed | LeaseState::ExclusiveAuth { .. } => {
                    inner.state = LeaseState::Quarantined {
                        since: Instant::now(),
                        preserved_config_dirs: vec![isolated_config_dir.to_path_buf()],
                    };
                }
            }
            inner.quarantined_inflight.remove(&lease_id);
            for (other_id, dir) in drained {
                inner.quarantined_inflight.insert(other_id, dir);
            }
            if is_legacy_plain
                && inner.legacy_plain_users == 0
                && inner.quarantined_inflight.is_empty()
            {
                let _ = inner.discard_plain(&self.plain);
            }
            self.changed.notify_all();
            return Err(QUARANTINED.into());
        }

        // Shutdown was confirmed (or never armed).
        let (removed_entry, is_last_active) = match &mut inner.state {
            LeaseState::SharedActive { active, .. } => {
                let entry = active.remove(&lease_id);
                (entry, Some(active.is_empty()))
            }
            _ => (None, None),
        };
        if let Some(is_last) = is_last_active {
            let (result, wipe_ok) = if is_legacy_plain {
                if inner.legacy_plain_users == 0 {
                    let res = inner.seal_legacy(&self.plain, &self.sealed);
                    (res, !inner.discard_plain)
                } else {
                    (Ok(()), true)
                }
            } else {
                let projected_sha = removed_entry
                    .as_ref()
                    .and_then(|e| e.projected_sha256.as_deref());
                seal_and_wipe_isolated(isolated_config_dir, &self.sealed, projected_sha)
            };
            if !wipe_ok
                && !inner
                    .pending_isolated_wipes
                    .iter()
                    .any(|p| p == isolated_config_dir)
            {
                inner
                    .pending_isolated_wipes
                    .push(isolated_config_dir.to_path_buf());
            }
            if is_last {
                inner.state = LeaseState::Sealed;
            }
            self.changed.notify_all();
            return result;
        }
        match &mut inner.state {
            LeaseState::SharedActive { .. } => {
                self.changed.notify_all();
                Ok(())
            }
            LeaseState::Quarantined { .. } => {
                inner.quarantined_inflight.remove(&lease_id);
                let cleanup = if is_legacy_plain {
                    if inner.legacy_plain_users == 0 {
                        inner.discard_plain(&self.plain)
                    } else {
                        Ok(())
                    }
                } else {
                    let isolated_plain = isolated_config_dir.join(".credentials.json");
                    let res = wipe_and_remove_file(&isolated_plain, REMOVE_PLAINTEXT_ERROR);
                    let _ = fs::remove_dir(isolated_config_dir);
                    res
                };
                self.changed.notify_all();
                cleanup?;
                Err(QUARANTINED.into())
            }
            LeaseState::Sealed | LeaseState::ExclusiveAuth { .. } => {
                self.changed.notify_all();
                Ok(())
            }
        }
    }

    fn release_exclusive(&self, operation: &'static str) -> (Result<(), String>, bool) {
        let mut inner = self.inner();
        let result = if operation == "logout" {
            let plain = inner.discard_plain(&self.plain);
            let sealed = inner.discard_sealed(&self.sealed);
            plain
                .and(sealed)
                .map_err(|_| "나루의 Claude 인증 기록을 지우지 못했습니다.".into())
        } else {
            inner.seal_legacy(&self.plain, &self.sealed)
        };
        if !matches!(inner.state, LeaseState::Quarantined { .. }) {
            inner.state = LeaseState::Sealed;
        }
        let retry = matches!(inner.state, LeaseState::Sealed)
            && (inner.discard_plain || inner.discard_sealed);
        self.changed.notify_all();
        (result, retry)
    }
}

impl SharedCredentialLease {
    pub fn lease_id(&self) -> LeaseId {
        self.lease_id
    }

    pub fn config_dir(&self) -> &Path {
        &self.isolated_config_dir
    }

    pub fn require_confirmed_shutdown(&mut self) {
        self.armed_shutdown = true;
        self.confirmed_shutdown = false;
    }

    pub fn confirm_shutdown(&mut self) {
        self.confirmed_shutdown = true;
    }

    pub fn finish(&mut self) -> Result<(), String> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        self.manager.release_shared_internal(
            self.lease_id,
            &self.isolated_config_dir,
            self.armed_shutdown,
            self.confirmed_shutdown,
            false,
        )
    }
}

impl Drop for SharedCredentialLease {
    fn drop(&mut self) {
        if !self.finished {
            self.finished = true;
            // If armed_shutdown && !confirmed_shutdown, immediately transitions
            // the manager to Quarantined and preserves isolated_config_dir.
            // Otherwise scrubs .credentials.json with 0x00 + sync_all before deleting.
            let _ = self.manager.release_shared_on_drop(
                self.lease_id,
                &self.isolated_config_dir,
                self.armed_shutdown,
                self.confirmed_shutdown,
            );
        }
    }
}

impl ExclusiveCredentialLease {
    pub fn config_dir(&self) -> &Path {
        &self.manager.claude_dir
    }

    pub fn operation(&self) -> &'static str {
        self.operation
    }

    pub fn finish(&mut self) -> Result<(), String> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        let (result, retry) = self.manager.release_exclusive(self.operation);
        self.retry_cleanup = retry;
        result
    }
}

impl Drop for ExclusiveCredentialLease {
    fn drop(&mut self) {
        let _ = self.finish();
        if self.retry_cleanup {
            let mut inner = self.manager.inner();
            if matches!(inner.state, LeaseState::Sealed) {
                let _ = inner.discard_pending(&self.manager.plain, &self.manager.sealed);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Legacy `CredentialLease` compatibility facade for `src/ai/claude.rs`
// backed by the same profile `CredentialLeaseManager` state machine.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Shared,
    Login,
    Logout,
}

pub(super) struct CredentialLease {
    manager: Arc<CredentialLeaseManager>,
    access: Access,
    lease_id: Option<LeaseId>,
    armed_shutdown: bool,
    shutdown_confirmed: bool,
    finished: bool,
    retry_cleanup: bool,
}

impl CredentialLease {
    pub(super) fn shared(
        root: &Path,
        cancel: &Cancel,
        timing: Option<&RunTiming>,
    ) -> Result<Self, String> {
        Self::begin(root, cancel, timing, Access::Shared)
    }

    pub(super) fn login(root: &Path, cancel: &Cancel) -> Result<Self, String> {
        wait_duration(cancel, None)?;
        let manager = CredentialLeaseManager::for_profile(root)?;
        if let Ok(mut fast) = manager.acquire_exclusive(root, "login") {
            let op = fast.operation();
            let _ = (fast.config_dir(), manager.state_snapshot(), op);
            fast.finished = true;
            return Ok(Self {
                manager,
                access: Access::Login,
                lease_id: None,
                armed_shutdown: false,
                shutdown_confirmed: true,
                finished: false,
                retry_cleanup: false,
            });
        }
        Self::begin(root, cancel, None, Access::Login)
    }

    pub(super) fn logout(
        root: &Path,
        cancel: &Cancel,
        cli: impl FnOnce() -> Result<i32, String>,
    ) -> Result<(), String> {
        let mut lease = Self::begin(root, cancel, None, Access::Logout)?;
        // Explicit logout clears both records even when restoring the input
        // for the CLI fails or the CLI itself is unavailable.
        let restored = lease
            .manager
            .inner()
            .restore_legacy_plain(&lease.manager.plain, &lease.manager.sealed);
        let result = restored.and_then(|()| cli());
        lease.finish()?;
        if result != Ok(0) {
            return Err(
                "나루의 Claude 인증을 지웠지만 CLI 로그아웃 성공을 확인하지 못했습니다.".into(),
            );
        }
        Ok(())
    }

    fn begin(
        root: &Path,
        cancel: &Cancel,
        timing: Option<&RunTiming>,
        access: Access,
    ) -> Result<Self, String> {
        wait_duration(cancel, timing)?;
        let manager = CredentialLeaseManager::for_profile(root)?;
        let exclusive = access != Access::Shared;
        let mut inner = manager.inner();
        if exclusive {
            inner.waiting_exclusive += 1;
        }
        let available = loop {
            let wait = match wait_duration(cancel, timing) {
                Ok(wait) => wait,
                Err(error) => break Err(error),
            };
            if matches!(inner.state, LeaseState::Quarantined { .. }) {
                break Err(QUARANTINED.into());
            }
            // An active Claude run can wait on another Claude run in this
            // profile. Give account changes priority only between sessions.
            let can_enter = if exclusive {
                matches!(inner.state, LeaseState::Sealed)
            } else {
                match &inner.state {
                    LeaseState::Sealed => inner.waiting_exclusive == 0,
                    LeaseState::SharedActive { .. } => true,
                    LeaseState::ExclusiveAuth { .. } | LeaseState::Quarantined { .. } => false,
                }
            };
            if can_enter {
                break Ok(());
            }
            (inner, _) = manager
                .changed
                .wait_timeout(inner, wait)
                .unwrap_or_else(|error| error.into_inner());
        };
        if exclusive {
            inner.waiting_exclusive -= 1;
            manager.changed.notify_all();
        }
        available?;

        let lease_id = if exclusive {
            if access != Access::Logout {
                inner.restore_legacy_plain(&manager.plain, &manager.sealed)?;
            } else {
                inner.discard_pending(&manager.plain, &manager.sealed)?;
            }
            inner.state = LeaseState::ExclusiveAuth {
                operation: if access == Access::Login {
                    "login"
                } else {
                    "logout"
                },
                started_at: Instant::now(),
            };
            None
        } else {
            if inner.legacy_plain_users == 0 {
                inner.restore_legacy_plain(&manager.plain, &manager.sealed)?;
            }
            inner.legacy_plain_users += 1;
            inner.next_lease_id = inner.next_lease_id.saturating_add(1);
            let id = LeaseId(inner.next_lease_id);
            let next_gen = if matches!(inner.state, LeaseState::Sealed) {
                inner.generation = inner.generation.saturating_add(1);
                inner.generation
            } else {
                inner.generation
            };
            let entry = ActiveLeaseEntry {
                lease_id: id,
                isolated_config_dir: manager.claude_dir.clone(),
                started_at: Instant::now(),
                projected_sha256: inner.legacy_projected_sha256.clone(),
                generation: next_gen,
            };
            match &mut inner.state {
                LeaseState::Sealed => {
                    let mut active = HashMap::new();
                    active.insert(id, entry);
                    inner.state = LeaseState::SharedActive {
                        generation: next_gen,
                        active,
                    };
                }
                LeaseState::SharedActive { active, .. } => {
                    active.insert(id, entry);
                }
                LeaseState::ExclusiveAuth { .. } | LeaseState::Quarantined { .. } => {
                    inner.legacy_plain_users -= 1;
                    return Err(QUARANTINED.into());
                }
            }
            Some(id)
        };
        drop(inner);
        Ok(Self {
            manager,
            access,
            lease_id,
            armed_shutdown: false,
            shutdown_confirmed: true,
            finished: false,
            retry_cleanup: false,
        })
    }

    #[cfg(test)]
    pub(super) fn require_confirmed_shutdown(&mut self) {
        self.armed_shutdown = true;
        self.shutdown_confirmed = false;
    }

    pub(super) fn finish(&mut self) -> Result<(), String> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        match self.access {
            Access::Shared => {
                let Some(id) = self.lease_id else {
                    return Ok(());
                };
                let result = self.manager.release_shared_internal(
                    id,
                    &self.manager.claude_dir,
                    self.armed_shutdown,
                    self.shutdown_confirmed,
                    true,
                );
                let inner = self.manager.inner();
                self.retry_cleanup = matches!(inner.state, LeaseState::Sealed)
                    && (inner.discard_plain || inner.discard_sealed);
                drop(inner);
                result
            }
            Access::Login => {
                let mut ex = ExclusiveCredentialLease {
                    manager: Arc::clone(&self.manager),
                    operation: "login",
                    finished: false,
                    retry_cleanup: false,
                };
                let res = ex.finish();
                self.retry_cleanup = ex.retry_cleanup;
                ex.finished = true;
                res
            }
            Access::Logout => {
                let mut ex = ExclusiveCredentialLease {
                    manager: Arc::clone(&self.manager),
                    operation: "logout",
                    finished: false,
                    retry_cleanup: false,
                };
                let res = ex.finish();
                self.retry_cleanup = ex.retry_cleanup;
                ex.finished = true;
                res
            }
        }
    }
}

impl Drop for CredentialLease {
    fn drop(&mut self) {
        let _ = self.finish();
        if self.retry_cleanup {
            let mut inner = self.manager.inner();
            if matches!(inner.state, LeaseState::Sealed) {
                let _ = inner.discard_pending(&self.manager.plain, &self.manager.sealed);
            }
        }
    }
}

impl ManagerInner {
    fn ingest_legacy_plain_if_idle(
        &mut self,
        plain: &Path,
        sealed: &Path,
    ) -> Result<(), String> {
        match read_plain_zeroizing_guarded(plain).and_then(|value| {
            value
                .map(|value| credentials::save(sealed, &*value))
                .transpose()
        }) {
            Ok(Some(())) => {
                if self.legacy_plain_users == 0 {
                    self.discard_plain(plain)?;
                }
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(error) => {
                if self.legacy_plain_users == 0 {
                    self.discard_plain(plain)?;
                }
                Err(error)
            }
        }
    }

    fn restore_legacy_plain(&mut self, plain: &Path, sealed: &Path) -> Result<(), String> {
        self.discard_pending(plain, sealed)?;
        // Only recover our own interrupted CLI run. A partial or unreadable
        // plaintext must not replace the previous sealed credentials.
        match read_plain_zeroizing_guarded(plain).and_then(|value| {
            value
                .map(|value| {
                    let hash = canonical_credential_sha256(&value);
                    credentials::save(sealed, &*value).map(|()| hash)
                })
                .transpose()
        }) {
            Ok(Some(hash)) => {
                self.legacy_projected_sha256 = Some(hash);
                return Ok(());
            }
            Ok(None) => {}
            Err(error) => {
                self.discard_plain(plain)?;
                return Err(error);
            }
        }
        let Some(value) = load_sealed_zeroizing(sealed)? else {
            self.legacy_projected_sha256 = None;
            return Ok(());
        };
        let projected_hash = canonical_credential_sha256(&value);
        let mut bytes = serde_json::to_vec(&*value).map_err(|_| "Claude 인증 복원 오류")?;
        drop(value);
        let write_res = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(plain)
                .map_err(|_| "Claude 인증을 복원하지 못했습니다.")?;
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| "Claude 인증을 복원하지 못했습니다.".to_owned())
        })();
        zeroize_bytes(&mut bytes);
        if write_res.is_err() {
            self.discard_plain(plain)?;
            return Err("Claude 인증을 복원하지 못했습니다.".into());
        }
        self.legacy_projected_sha256 = Some(projected_hash);
        Ok(())
    }

    fn seal_legacy(&mut self, plain: &Path, sealed: &Path) -> Result<(), String> {
        let projected = self.legacy_projected_sha256.take();
        let result = match read_plain_zeroizing_guarded(plain) {
            Ok(Some(value)) => {
                let current_hash = canonical_credential_sha256(&value);
                if projected.as_deref() == Some(current_hash.as_str())
                    && fs::symlink_metadata(sealed).is_ok()
                {
                    Ok(())
                } else {
                    credentials::save(sealed, &*value)
                }
            }
            Ok(None) => return self.discard_sealed(sealed),
            Err(error) => Err(error),
        };
        self.discard_plain(plain)?;
        result
    }

    fn discard_plain(&mut self, plain: &Path) -> Result<(), String> {
        self.discard_plain = true;
        wipe_and_remove_file(plain, REMOVE_PLAINTEXT_ERROR)?;
        self.discard_plain = false;
        self.legacy_projected_sha256 = None;
        Ok(())
    }

    fn discard_sealed(&mut self, sealed: &Path) -> Result<(), String> {
        self.discard_sealed = true;
        remove_file(sealed, REMOVE_RECORD_ERROR)?;
        self.discard_sealed = false;
        Ok(())
    }

    fn discard_pending(&mut self, plain: &Path, sealed: &Path) -> Result<(), String> {
        let plain_res = if self.discard_plain {
            self.discard_plain(plain)
        } else {
            Ok(())
        };
        let sealed_res = if self.discard_sealed {
            self.discard_sealed(sealed)
        } else {
            Ok(())
        };
        let mut isolated_res = Ok(());
        let pending = std::mem::take(&mut self.pending_isolated_wipes);
        for dir in pending {
            let isolated_plain = dir.join(".credentials.json");
            if let Err(err) = wipe_and_remove_file(&isolated_plain, REMOVE_PLAINTEXT_ERROR) {
                self.pending_isolated_wipes.push(dir);
                if isolated_res.is_ok() {
                    isolated_res = Err(err);
                }
            } else {
                let _ = fs::remove_dir(&dir);
            }
        }
        plain_res.and(sealed_res).and(isolated_res)
    }
}

fn ensure_plain_directory(path: &Path) -> Result<PathBuf, String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| "Claude 실행 격리 경로를 확인하지 못했습니다.")?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err("Claude 실행 격리 경로가 안전하지 않습니다.".into());
    }
    fs::canonicalize(path).map_err(|_| "Claude 실행 격리 경로를 확인하지 못했습니다.".into())
}

fn create_isolated_config_directory(dir: &Path) -> Result<(), String> {
    match fs::symlink_metadata(dir) {
        Ok(metadata) => {
            if !metadata.is_dir()
                || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            {
                return Err("Claude 격리 설정 폴더가 안전하지 않습니다.".into());
            }
            return Ok(());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err("Claude 격리 설정 폴더를 확인하지 못했습니다.".into()),
    }
    // Fail-closed (B-4): never fall back to a default-inherited `fs::create_dir` if private ACL setup fails.
    crate::ai::claude_agent::create_private_chat_directory(dir)
        .map_err(|_| "Claude 격리 설정 폴더를 안전한 권한으로 만들지 못했습니다.".to_owned())?;
    let metadata =
        fs::symlink_metadata(dir).map_err(|_| "Claude 격리 설정 폴더를 확인하지 못했습니다.")?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err("Claude 격리 설정 폴더가 안전하지 않습니다.".into());
    }
    Ok(())
}

fn project_isolated_credentials(
    sealed: &Path,
    isolated_config_dir: &Path,
) -> Result<Option<String>, String> {
    create_isolated_config_directory(isolated_config_dir)?;
    let target_plain = isolated_config_dir.join(".credentials.json");
    if fs::symlink_metadata(&target_plain).is_ok() {
        wipe_and_remove_file(&target_plain, REMOVE_PLAINTEXT_ERROR)?;
    }
    let Some(value) = load_sealed_zeroizing(sealed)? else {
        return Ok(None);
    };
    let projected_sha256 = canonical_credential_sha256(&value);
    let mut bytes = serde_json::to_vec(&*value).map_err(|_| "Claude 인증 복원 오류")?;
    drop(value);
    let write_res = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(&target_plain)
            .map_err(|_| "Claude 인증을 복원하지 못했습니다.")?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|_| "Claude 인증을 복원하지 못했습니다.".to_owned())
    })();
    zeroize_bytes(&mut bytes);
    if let Err(err) = write_res {
        let _ = wipe_and_remove_file(&target_plain, REMOVE_PLAINTEXT_ERROR);
        return Err(err);
    }
    Ok(Some(projected_sha256))
}

fn seal_and_wipe_isolated(
    isolated_config_dir: &Path,
    sealed: &Path,
    projected_sha256: Option<&str>,
) -> (Result<(), String>, bool) {
    let isolated_plain = isolated_config_dir.join(".credentials.json");
    let seal_result = match read_plain_zeroizing_guarded(&isolated_plain) {
        Ok(Some(value)) => {
            let current_sha256 = canonical_credential_sha256(&value);
            if projected_sha256.is_some_and(|proj| proj == current_sha256)
                && fs::symlink_metadata(sealed).is_ok()
            {
                // Unchanged isolated projection: skip writing back to `credentials.dpapi` so a
                // sibling shared run that refreshed its token is never overwritten (Lost-Refresh fix).
                Ok(())
            } else {
                let should_save = match load_sealed_zeroizing(sealed) {
                    Ok(Some(existing)) => match (
                        extract_credential_expires_at(&existing),
                        extract_credential_expires_at(&value),
                    ) {
                        (Some(existing_exp), Some(new_exp)) => new_exp >= existing_exp,
                        _ => true,
                    },
                    _ => true,
                };
                if should_save {
                    credentials::save(sealed, &*value)
                } else {
                    Ok(())
                }
            }
        }
        Ok(None) => Ok(()),
        Err(error) => Err(error),
    };
    let wipe_result = wipe_and_remove_file(&isolated_plain, REMOVE_PLAINTEXT_ERROR);
    let wipe_ok = wipe_result.is_ok();
    let _ = fs::remove_dir(isolated_config_dir);
    (wipe_result.and(seal_result), wipe_ok)
}

fn is_regular_non_reparse_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| {
        meta.is_file() && (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0)
    })
}

fn mirror_synthetic_markers(account_root: &Path, run_root: &Path) {
    if account_root == run_root {
        return;
    }
    if !is_regular_non_reparse_file(&account_root.join("NARU_SYNTHETIC_CLAUDE_JOB")) {
        return;
    }
    for name in SYNTHETIC_MARKERS {
        let src = account_root.join(name);
        if is_regular_non_reparse_file(&src) {
            let dst = run_root.join(name);
            if fs::symlink_metadata(&dst).is_err() {
                let _ = fs::copy(&src, &dst);
            }
        }
    }
}

fn mirror_synthetic_locks(run_root: &Path, account_root: &Path) {
    if account_root == run_root {
        return;
    }
    if !is_regular_non_reparse_file(&account_root.join("NARU_SYNTHETIC_CLAUDE_JOB")) {
        return;
    }
    for name in SYNTHETIC_LOCKS {
        let src = run_root.join(name);
        if is_regular_non_reparse_file(&src) {
            let dst = account_root.join(name);
            if fs::symlink_metadata(&dst).is_ok() {
                continue;
            }
            if fs::rename(&src, &dst).is_err() {
                let _ = fs::copy(&src, &dst);
                let _ = fs::remove_file(&src);
            }
        }
    }
}

fn wait_duration(cancel: &Cancel, timing: Option<&RunTiming>) -> Result<Duration, String> {
    cancel.check()?;
    if let Some(timing) = timing {
        let now = Instant::now();
        timing.check(now).map_err(|_| AGENT_LIMIT_ERROR)?;
        return Ok(POLL.min(timing.next_deadline(now).saturating_duration_since(now)));
    }
    Ok(POLL)
}

fn zeroize_bytes(bytes: &mut [u8]) {
    for byte in bytes {
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

fn zeroize_json_value(value: &mut Value) {
    match value {
        Value::String(s) => {
            // SAFETY: Zeroing UTF-8 bytes (`0x00`) preserves valid UTF-8 before clearing.
            unsafe { zeroize_bytes(s.as_bytes_mut()) };
            s.clear();
        }
        Value::Array(items) => {
            for item in items {
                zeroize_json_value(item);
            }
        }
        Value::Object(map) => {
            for val in map.values_mut() {
                zeroize_json_value(val);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

struct ZeroizingValue(Value);

impl Deref for ZeroizingValue {
    type Target = Value;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for ZeroizingValue {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for ZeroizingValue {
    fn drop(&mut self) {
        zeroize_json_value(&mut self.0);
    }
}

fn load_sealed_zeroizing(sealed: &Path) -> Result<Option<ZeroizingValue>, String> {
    credentials::load::<Value>(sealed).map(|opt| opt.map(ZeroizingValue))
}

fn canonical_credential_sha256(value: &Value) -> String {
    let mut bytes = serde_json::to_vec(value).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    zeroize_bytes(&mut bytes);
    let mut out = String::with_capacity(64);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn extract_credential_expires_at(value: &Value) -> Option<i64> {
    value
        .get("expiresAt")
        .and_then(Value::as_i64)
        .or_else(|| value.get("expires_at").and_then(Value::as_i64))
        .or_else(|| {
            value
                .get("claudeAiOauth")
                .and_then(|o| o.get("expiresAt").or_else(|| o.get("expires_at")))
                .and_then(Value::as_i64)
        })
}

fn read_plain_zeroizing_guarded(path: &Path) -> Result<Option<ZeroizingValue>, String> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Claude 인증 파일을 읽지 못했습니다.".into()),
    };
    let metadata = file
        .metadata()
        .map_err(|_| "Claude 인증 파일을 읽지 못했습니다.".to_owned())?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err("Claude 인증 파일이 안전하지 않습니다.".into());
    }
    let mut bytes = Vec::new();
    let read_res = file.take(262_145).read_to_end(&mut bytes);
    if read_res.is_err() {
        zeroize_bytes(&mut bytes);
        return Err("Claude 인증 파일을 읽지 못했습니다.".into());
    }
    if bytes.len() > 262_144 {
        zeroize_bytes(&mut bytes);
        return Err("Claude 인증 파일 크기가 올바르지 않습니다.".into());
    }
    let parsed = serde_json::from_slice::<Value>(&bytes)
        .map(|v| Some(ZeroizingValue(v)))
        .map_err(|_| "Claude 인증 파일 형식이 올바르지 않습니다.".to_owned());
    zeroize_bytes(&mut bytes);
    parsed
}

#[cfg(all(test, windows))]
fn read_plain_zeroizing(path: &Path) -> Result<Option<Value>, String> {
    read_plain_zeroizing_guarded(path)
        .map(|opt| opt.map(|mut zv| std::mem::replace(&mut *zv, Value::Null)))
}

pub(crate) fn scrub_file_zeros(path: &Path) -> Result<u64, String> {
    let mut file = match OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(_) => return Err(REMOVE_PLAINTEXT_ERROR.into()),
    };
    let metadata = file.metadata().map_err(|_| REMOVE_PLAINTEXT_ERROR)?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(REMOVE_PLAINTEXT_ERROR.into());
    }
    let len = metadata.len();
    file.seek(SeekFrom::Start(0))
        .map_err(|_| REMOVE_PLAINTEXT_ERROR)?;
    let zeros = [0u8; 4096];
    let mut remaining = len;
    while remaining > 0 {
        let chunk = (remaining as usize).min(zeros.len());
        file.write_all(&zeros[..chunk])
            .map_err(|_| REMOVE_PLAINTEXT_ERROR)?;
        remaining -= chunk as u64;
    }
    file.flush()
        .and_then(|()| file.sync_all())
        .map_err(|_| REMOVE_PLAINTEXT_ERROR)?;
    Ok(len)
}

fn wipe_and_remove_file(path: &Path, message: &str) -> Result<(), String> {
    let scrub_res = scrub_file_zeros(path);
    let remove_res = remove_file(path, message);
    scrub_res?;
    remove_res
}

fn remove_file(path: &Path, message: &str) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(message.into()),
    }
}

#[cfg(all(test, windows))]
mod claude_lease_tests {
    use super::*;
    use crate::{agent_contract::ACTIVE_TIME_LIMIT, ai::CANCELLED};
    use serde_json::json;
    use std::{
        os::windows::fs::OpenOptionsExt,
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Barrier,
        },
        thread,
    };

    struct TestProfile {
        root: PathBuf,
        plain: PathBuf,
        sealed: PathBuf,
        runs: Vec<PathBuf>,
    }

    impl TestProfile {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .join(format!("naru-claude-lease-test-{}", uuid::Uuid::new_v4()));
            let directory = root.join("claude");
            fs::create_dir_all(&directory).unwrap();
            Self {
                root,
                plain: directory.join(".credentials.json"),
                sealed: directory.join("credentials.dpapi"),
                runs: Vec::new(),
            }
        }

        fn new_run_dir(&mut self, label: &str) -> PathBuf {
            let dir = self.root.join(format!("run-{label}-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            self.runs.push(dir.clone());
            dir
        }

        fn seed(&self, value: &Value) {
            credentials::save(&self.sealed, value).unwrap();
        }

        fn sealed(&self) -> Option<Value> {
            credentials::load(&self.sealed).unwrap()
        }
    }

    impl Drop for TestProfile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.plain);
            let _ = fs::remove_file(&self.sealed);
            for run in &self.runs {
                let _ = fs::remove_dir_all(run);
            }
            let _ = fs::remove_dir(self.root.join("claude"));
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn overlapping_readers_restore_once_and_last_release_seals() {
        let profile = TestProfile::new();
        let original = json!({"fixture": "original"});
        let refreshed = json!({"fixture": "refreshed"});
        profile.seed(&original);
        let mut first = CredentialLease::shared(&profile.root, &Cancel::default(), None).unwrap();
        assert_eq!(
            read_plain_zeroizing(&profile.plain).unwrap(),
            Some(original.clone())
        );
        fs::write(&profile.plain, refreshed.to_string()).unwrap();

        let alias = profile.root.join(".");
        let (ready, received) = mpsc::channel();
        let worker = thread::spawn(move || {
            ready
                .send(CredentialLease::shared(&alias, &Cancel::default(), None))
                .unwrap();
        });
        let last = received
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        worker.join().unwrap();
        first.finish().unwrap();
        first.finish().unwrap();
        assert_eq!(
            read_plain_zeroizing(&profile.plain).unwrap(),
            Some(refreshed.clone())
        );
        assert_eq!(profile.sealed(), Some(original));

        drop(last);
        assert!(!profile.plain.exists());
        assert_eq!(profile.sealed(), Some(refreshed));
    }

    #[test]
    fn queued_account_change_allows_nested_lease_and_is_cancellable() {
        let first = TestProfile::new();
        let other = TestProfile::new();
        let held = CredentialLease::shared(&first.root, &Cancel::default(), None).unwrap();
        let flag = Arc::new(AtomicBool::new(false));
        let watched = flag.clone();
        let same_root = first.root.clone();
        let (ready, received) = mpsc::channel();
        let worker = thread::spawn(move || {
            let cancel = Cancel::watching(move || watched.load(Ordering::Acquire));
            ready
                .send(CredentialLease::login(&same_root, &cancel))
                .unwrap();
        });

        let until = Instant::now() + Duration::from_secs(2);
        while held.manager.inner().waiting_exclusive == 0 {
            assert!(Instant::now() < until);
            thread::yield_now();
        }
        assert!(received.try_recv().is_err());
        let nested_root = first.root.clone();
        let (nested_ready, nested_received) = mpsc::channel();
        let nested_worker = thread::spawn(move || {
            nested_ready
                .send(CredentialLease::shared(
                    &nested_root,
                    &Cancel::default(),
                    None,
                ))
                .unwrap();
        });
        let nested = nested_received
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        nested_worker.join().unwrap();
        drop(nested);
        let expired = RunTiming::new(Instant::now() - ACTIVE_TIME_LIMIT);
        assert_eq!(
            CredentialLease::shared(&first.root, &Cancel::default(), Some(&expired)).err(),
            Some(AGENT_LIMIT_ERROR.into())
        );

        let another_root = other.root.clone();
        let (other_ready, other_received) = mpsc::channel();
        let other_worker = thread::spawn(move || {
            other_ready
                .send(CredentialLease::login(&another_root, &Cancel::default()))
                .unwrap();
        });
        let other_lease = other_received
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        other_worker.join().unwrap();
        drop(other_lease);

        flag.store(true, Ordering::Release);
        assert_eq!(
            received.recv_timeout(Duration::from_secs(2)).unwrap().err(),
            Some(CANCELLED.into())
        );
        worker.join().unwrap();
        drop(held);
        drop(CredentialLease::login(&first.root, &Cancel::default()).unwrap());
    }

    #[test]
    fn invalid_plaintext_preserves_previous_record_and_allows_retry() {
        let profile = TestProfile::new();
        let original = json!({"fixture": "original"});
        profile.seed(&original);
        let mut lease = CredentialLease::shared(&profile.root, &Cancel::default(), None).unwrap();
        fs::write(&profile.plain, b"incomplete fixture").unwrap();
        assert!(lease.finish().is_err());
        assert!(!profile.plain.exists());
        assert_eq!(profile.sealed(), Some(original.clone()));

        // A partial plaintext from an interrupted prior process is recoverable too.
        fs::write(&profile.plain, b"incomplete fixture").unwrap();
        assert!(CredentialLease::shared(&profile.root, &Cancel::default(), None).is_err());
        assert!(!profile.plain.exists());
        let lease = CredentialLease::shared(&profile.root, &Cancel::default(), None).unwrap();
        assert_eq!(
            read_plain_zeroizing(&profile.plain).unwrap(),
            Some(original)
        );
        drop(lease);
        assert!(!profile.plain.exists());
    }

    #[test]
    fn unconfirmed_agent_shutdown_blocks_new_users_and_preserves_sealed_record() {
        let profile = TestProfile::new();
        let original = json!({"fixture": "original"});
        let unconfirmed = json!({"fixture": "unconfirmed"});
        profile.seed(&original);
        let cancel = Cancel::default();
        let mut agent = CredentialLease::shared(&profile.root, &cancel, None).unwrap();
        let mut chat = CredentialLease::shared(&profile.root, &cancel, None).unwrap();
        fs::write(&profile.plain, unconfirmed.to_string()).unwrap();
        agent.require_confirmed_shutdown();
        drop(agent);
        assert_eq!(
            read_plain_zeroizing(&profile.plain).unwrap(),
            Some(unconfirmed)
        );
        assert_eq!(
            CredentialLease::shared(&profile.root, &cancel, None).err(),
            Some(QUARANTINED.into())
        );
        assert!(chat.finish().is_err());
        assert!(!profile.plain.exists());
        assert_eq!(profile.sealed(), Some(original));
    }

    #[test]
    fn local_logout_clears_both_records_even_if_the_cli_is_missing_or_fails() {
        for result in [Err("CLI unavailable".into()), Ok(1), Ok(0)] {
            let profile = TestProfile::new();
            profile.seed(&json!({"fixture": "logout"}));
            let success = result == Ok(0);
            assert_eq!(
                CredentialLease::logout(&profile.root, &Cancel::default(), || {
                    assert!(profile.plain.exists());
                    result
                })
                .is_ok(),
                success
            );
            assert!(!profile.plain.exists());
            assert!(profile.sealed().is_none());
        }

        let profile = TestProfile::new();
        fs::write(&profile.sealed, b"unreadable fixture").unwrap();
        fs::write(&profile.plain, b"incomplete fixture").unwrap();
        assert!(
            CredentialLease::logout(&profile.root, &Cancel::default(), || panic!(
                "invalid input must not start the CLI"
            ))
            .is_err()
        );
        assert!(!profile.plain.exists());
        assert!(!profile.sealed.exists());
    }

    #[test]
    fn failed_local_logout_removal_is_retried_before_any_credential_restore() {
        let profile = TestProfile::new();
        profile.seed(&json!({"fixture": "logged out"}));
        let cancel = Cancel::default();
        // Allow reading the fixture but temporarily deny deletion.
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&profile.sealed)
            .unwrap();
        assert!(CredentialLease::logout(&profile.root, &cancel, || Ok(0)).is_err());
        assert!(CredentialLease::shared(&profile.root, &cancel, None).is_err());
        assert!(!profile.plain.exists());

        drop(locked);
        let lease = CredentialLease::shared(&profile.root, &cancel, None).unwrap();
        assert!(!profile.plain.exists());
        assert!(profile.sealed().is_none());
        drop(lease);
    }

    #[test]
    fn s4_multithreaded_shared_leases_project_isolated_configs_and_return_to_sealed() {
        let mut profile = TestProfile::new();
        let initial = json!({"accessToken": "tok-initial", "subscriptionType": "max"});
        profile.seed(&initial);
        let manager = CredentialLeaseManager::for_profile(&profile.root).unwrap();
        assert!(matches!(manager.state_snapshot(), LeaseState::Sealed));

        let run_dirs: Vec<PathBuf> = (0..4)
            .map(|idx| profile.new_run_dir(&format!("concurrent-{idx}")))
            .collect();
        let barrier = Arc::new(Barrier::new(4));
        let refreshed_done = Arc::new(Barrier::new(4));
        let updated = json!({"accessToken": "tok-refreshed-by-run-3", "subscriptionType": "max"});

        thread::scope(|scope| {
            let mut handles = Vec::new();
            for (idx, run_dir) in run_dirs.iter().enumerate() {
                let mgr = Arc::clone(&manager);
                let root = profile.root.clone();
                let run_dir = run_dir.clone();
                let sync = Arc::clone(&barrier);
                let after_refresh = Arc::clone(&refreshed_done);
                let expected = initial.clone();
                let refreshed = updated.clone();
                handles.push(scope.spawn(move || {
                    let cancel = Cancel::default();
                    let mut lease = mgr.acquire_shared(&root, &run_dir, &cancel, None).unwrap();
                    let cfg_dir = lease.config_dir().to_path_buf();
                    let cred_file = cfg_dir.join(".credentials.json");
                    assert!(cred_file.is_file());
                    assert_eq!(read_plain_zeroizing(&cred_file).unwrap(), Some(expected));
                    lease.require_confirmed_shutdown();
                    sync.wait();

                    // All 4 leases are active simultaneously without sharing CLAUDE_CONFIG_DIR.
                    match mgr.state_snapshot() {
                        LeaseState::SharedActive { generation, active } => {
                            assert_eq!(generation, 1);
                            assert_eq!(active.len(), 4);
                        }
                        other => panic!("expected SharedActive(4), got {other:?}"),
                    }
                    sync.wait();

                    if idx == 3 {
                        // Simulate token refresh by one of the isolated CLI runs and finish FIRST
                        // before non-refreshing runs (idx 0, 1, 2) finish, proving no Lost-Refresh.
                        fs::write(&cred_file, refreshed.to_string()).unwrap();
                        lease.confirm_shutdown();
                        lease.finish().unwrap();
                        assert!(!cred_file.exists());
                        assert!(!cfg_dir.exists());
                        after_refresh.wait();
                    } else {
                        after_refresh.wait();
                        lease.confirm_shutdown();
                        lease.finish().unwrap();
                        assert!(!cred_file.exists());
                        assert!(!cfg_dir.exists());
                    }
                }));
            }
            for handle in handles {
                handle.join().unwrap();
            }
        });

        assert!(matches!(manager.state_snapshot(), LeaseState::Sealed));
        assert!(!profile.plain.exists());
        assert_eq!(profile.sealed(), Some(updated));
    }

    #[test]
    fn r_a_concurrent_dual_refresh_preserves_newer_expires_at_regardless_of_release_order() {
        let mut profile = TestProfile::new();
        let initial = json!({
            "claudeAiOauth": {
                "accessToken": "tok-0",
                "refreshToken": "ref-0",
                "expiresAt": 1000
            }
        });
        profile.seed(&initial);
        let manager = CredentialLeaseManager::for_profile(&profile.root).unwrap();
        let run_newer = profile.new_run_dir("run-newer");
        let run_older = profile.new_run_dir("run-older");
        let cancel = Cancel::default();

        let mut lease_newer = manager
            .acquire_shared(&profile.root, &run_newer, &cancel, None)
            .unwrap();
        let mut lease_older = manager
            .acquire_shared(&profile.root, &run_older, &cancel, None)
            .unwrap();

        let newer_payload = json!({
            "claudeAiOauth": {
                "accessToken": "tok-2000",
                "refreshToken": "ref-2000",
                "expiresAt": 2000
            }
        });
        let older_payload = json!({
            "claudeAiOauth": {
                "accessToken": "tok-1500",
                "refreshToken": "ref-1500",
                "expiresAt": 1500
            }
        });

        fs::write(
            lease_newer.config_dir().join(".credentials.json"),
            newer_payload.to_string(),
        )
        .unwrap();
        fs::write(
            lease_older.config_dir().join(".credentials.json"),
            older_payload.to_string(),
        )
        .unwrap();

        // Newer refresh finishes first; older refresh finishes second and must NOT overwrite newer expiresAt.
        lease_newer.require_confirmed_shutdown();
        lease_newer.confirm_shutdown();
        lease_newer.finish().unwrap();

        lease_older.require_confirmed_shutdown();
        lease_older.confirm_shutdown();
        lease_older.finish().unwrap();

        assert!(matches!(manager.state_snapshot(), LeaseState::Sealed));
        assert_eq!(profile.sealed(), Some(newer_payload));
    }

    #[test]
    fn s4_exclusive_auth_conflicts_with_active_shared_and_redacts_debug_output() {
        let mut profile = TestProfile::new();
        let secret_token = "super-secret-oauth-token-value-12345";
        profile.seed(&json!({"accessToken": secret_token}));
        let manager = CredentialLeaseManager::for_profile(&profile.root).unwrap();
        let run_dir = profile.new_run_dir("exclusive-conflict");
        let cancel = Cancel::default();

        let mut shared = manager
            .acquire_shared(&profile.root, &run_dir, &cancel, None)
            .unwrap();

        // Debug formatting must never leak paths or tokens.
        let debug_text = format!(
            "{:?} {:?} {:?}",
            manager,
            shared,
            manager.state_snapshot()
        );
        assert!(!debug_text.contains(secret_token));
        assert!(!debug_text.contains(profile.root.to_str().unwrap_or("naru-claude-lease-test")));
        assert!(!debug_text.contains("claude-config"));

        // Attempting exclusive auth while a shared lease is active fails immediately without deadlock.
        let err = match manager.acquire_exclusive(&profile.root, "logout") {
            Ok(_) => panic!("expected BusyShared conflict"),
            Err(err) => err,
        };
        assert_eq!(err, LeaseAcquireError::BusyShared { active_count: 1 });
        assert_eq!(err.to_string(), BUSY_SHARED_AUTH_ERROR);

        shared.finish().unwrap();
        assert!(matches!(manager.state_snapshot(), LeaseState::Sealed));

        // Now exclusive auth succeeds and blocks a second exclusive attempt.
        let mut exclusive = manager.acquire_exclusive(&profile.root, "login").unwrap();
        assert!(matches!(
            manager.state_snapshot(),
            LeaseState::ExclusiveAuth {
                operation: "login",
                ..
            }
        ));
        let second_err = match manager.acquire_exclusive(&profile.root, "logout") {
            Ok(_) => panic!("expected BusyExclusive conflict"),
            Err(err) => err,
        };
        assert_eq!(
            second_err,
            LeaseAcquireError::BusyExclusive { operation: "login" }
        );
        exclusive.finish().unwrap();
        assert!(matches!(manager.state_snapshot(), LeaseState::Sealed));
    }

    #[test]
    fn s4_unconfirmed_isolated_drop_transitions_to_quarantined_and_preserves_directory() {
        let mut profile = TestProfile::new();
        let original = json!({"accessToken": "tok-quarantine-test"});
        profile.seed(&original);
        let manager = CredentialLeaseManager::for_profile(&profile.root).unwrap();
        let run_zombie = profile.new_run_dir("zombie");
        let run_healthy = profile.new_run_dir("healthy");
        let run_after = profile.new_run_dir("after");
        let cancel = Cancel::default();

        let mut zombie_lease = manager
            .acquire_shared(&profile.root, &run_zombie, &cancel, None)
            .unwrap();
        let mut healthy_lease = manager
            .acquire_shared(&profile.root, &run_healthy, &cancel, None)
            .unwrap();

        let zombie_config = zombie_lease.config_dir().to_path_buf();
        let zombie_cred = zombie_config.join(".credentials.json");
        let healthy_config = healthy_lease.config_dir().to_path_buf();
        let healthy_cred = healthy_config.join(".credentials.json");

        zombie_lease.require_confirmed_shutdown();
        healthy_lease.require_confirmed_shutdown();

        // Simulate unconfirmed shutdown on zombie_lease (dropped without confirm_shutdown).
        drop(zombie_lease);

        // Zombie's isolated config directory and plaintext file must be preserved (not deleted while child may live).
        assert!(zombie_config.is_dir());
        assert!(zombie_cred.is_file());
        match manager.state_snapshot() {
            LeaseState::Quarantined {
                preserved_config_dirs,
                ..
            } => {
                assert_eq!(preserved_config_dirs, vec![zombie_config.clone()]);
            }
            other => panic!("expected Quarantined state, got {other:?}"),
        }

        // Healthy sibling confirms shutdown: its own isolated file is scrubbed and removed,
        // but finish() still reports the profile quarantine.
        healthy_lease.confirm_shutdown();
        assert_eq!(healthy_lease.finish().err(), Some(QUARANTINED.into()));
        assert!(!healthy_cred.exists());

        // Any subsequent shared or exclusive acquisition is fail-closed rejected.
        assert_eq!(
            manager
                .acquire_shared(&profile.root, &run_after, &cancel, None)
                .err(),
            Some(QUARANTINED.into())
        );
        assert_eq!(
            manager.acquire_exclusive(&profile.root, "logout").err(),
            Some(LeaseAcquireError::Quarantined)
        );
        assert_eq!(profile.sealed(), Some(original));
    }

    #[test]
    fn s4_confirmed_release_overwrites_plaintext_with_zero_bytes_before_unlink() {
        let mut profile = TestProfile::new();
        let payload = json!({
            "accessToken": "secret-access-token-to-be-zeroed-on-disk",
            "refreshToken": "secret-refresh-token-to-be-zeroed-on-disk"
        });
        profile.seed(&payload);
        let manager = CredentialLeaseManager::for_profile(&profile.root).unwrap();
        let run_dir = profile.new_run_dir("zero-scrub");
        let cancel = Cancel::default();

        let mut lease = manager
            .acquire_shared(&profile.root, &run_dir, &cancel, None)
            .unwrap();
        let cred_path = lease.config_dir().join(".credentials.json");
        assert!(cred_path.is_file());

        // Hold a shared read/write/delete handle (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE = 7)
        // so we can inspect the exact on-disk bytes after finish() scrubs and unlinks the file.
        let mut observer = OpenOptions::new()
            .read(true)
            .share_mode(7)
            .open(&cred_path)
            .unwrap();
        let original_len = observer.metadata().unwrap().len() as usize;
        assert!(original_len > 32);

        lease.require_confirmed_shutdown();
        lease.confirm_shutdown();
        lease.finish().unwrap();

        let mut on_disk_after_scrub = Vec::new();
        observer.seek(SeekFrom::Start(0)).unwrap();
        observer.read_to_end(&mut on_disk_after_scrub).unwrap();
        assert_eq!(on_disk_after_scrub.len(), original_len);
        assert!(
            on_disk_after_scrub.iter().all(|&byte| byte == 0),
            "expected every byte on disk to be 0x00 before deletion"
        );

        drop(observer);
        assert!(!cred_path.exists());
    }

    #[test]
    fn f3_last_shared_lease_wipe_failure_transitions_to_sealed_and_recovers_in_acquire_exclusive() {
        let mut profile = TestProfile::new();
        let payload = json!({"accessToken": "tok-wipe-retry-exclusive"});
        profile.seed(&payload);
        let manager = CredentialLeaseManager::for_profile(&profile.root).unwrap();
        let run_dir = profile.new_run_dir("wipe-fail-last");
        let cancel = Cancel::default();

        let mut lease = manager
            .acquire_shared(&profile.root, &run_dir, &cancel, None)
            .unwrap();
        let cfg_dir = lease.config_dir().to_path_buf();
        let cred_path = cfg_dir.join(".credentials.json");
        assert!(cred_path.is_file());

        // Hold a handle with FILE_SHARE_READ only (1) so scrub/delete fails when the last shared lease finishes.
        let blocker = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&cred_path)
            .unwrap();

        lease.require_confirmed_shutdown();
        lease.confirm_shutdown();
        assert!(lease.finish().is_err());

        // State must transition to Sealed (not stuck in SharedActive { active: 0 }) while keeping pending wipe.
        assert!(matches!(manager.state_snapshot(), LeaseState::Sealed));
        assert_eq!(
            manager.acquire_exclusive(&profile.root, "login").err(),
            Some(LeaseAcquireError::Storage(REMOVE_PLAINTEXT_ERROR.into()))
        );

        // Once the transient file handle is released, acquire_exclusive retries discard_pending,
        // wipes the isolated file, and succeeds without deadlock.
        drop(blocker);
        let mut exclusive = manager.acquire_exclusive(&profile.root, "login").unwrap();
        assert!(!cred_path.exists());
        assert!(!cfg_dir.exists());
        exclusive.finish().unwrap();
        assert!(matches!(manager.state_snapshot(), LeaseState::Sealed));
    }
}
