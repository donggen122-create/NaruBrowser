//! What the unit tests of the runtime share: a folder that is removed again,
//! a clock that never waits and identifiers that count up.

use super::clock::{CancelToken, Clock, IdSource, Zone};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};

/// A fresh folder below the temporary directory, removed when dropped.
pub(crate) struct TestDir(PathBuf);

impl TestDir {
    pub(crate) fn new() -> Self {
        // A short name: the tests make deep folders below it.
        let unique = uuid::Uuid::new_v4().simple().to_string();
        let path = std::env::temp_dir().join(format!("naru-rt-{}", &unique[..12]));
        std::fs::create_dir_all(&path).unwrap();
        // The real spelling, so a test may compare paths with what the file
        // system reports.
        let path = std::fs::canonicalize(&path).unwrap();
        Self(strip_verbatim(path))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `\\?\C:\x` as `C:\x`: the form a user or a model writes.
fn strip_verbatim(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|text| text.strip_prefix("\\\\?\\")) {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path,
    }
}

/// 2026-11-13 06:04:05 UTC, a Friday; 15:04:05 in the zone of the clock.
pub(crate) const START_MS: i64 = 1_794_549_845_000;

/// A clock that stands still unless a test moves it. A sleep returns at
/// once and moves the clock by its length; with [`FakeClock::hold_sleeps`]
/// it blocks until the run is stopped instead.
pub(crate) struct FakeClock {
    now: AtomicI64,
    sleeps: Mutex<Vec<u64>>,
    hold: AtomicBool,
    sleeping: Mutex<usize>,
    changed: Condvar,
}

impl FakeClock {
    pub(crate) fn new() -> Self {
        Self {
            now: AtomicI64::new(START_MS),
            sleeps: Mutex::new(Vec::new()),
            hold: AtomicBool::new(false),
            sleeping: Mutex::new(0),
            changed: Condvar::new(),
        }
    }

    pub(crate) fn advance(&self, ms: i64) {
        self.now.fetch_add(ms, Ordering::AcqRel);
    }

    /// The lengths of the sleeps asked for so far.
    pub(crate) fn sleeps(&self) -> Vec<u64> {
        self.sleeps.lock().unwrap().clone()
    }

    /// From now on a sleep waits until its run is stopped.
    pub(crate) fn hold_sleeps(&self) {
        self.hold.store(true, Ordering::Release);
    }

    /// Blocks until a sleep is waiting.
    pub(crate) fn wait_sleeping(&self) {
        let guard = self.sleeping.lock().unwrap();
        let _unused = self.changed.wait_while(guard, |count| *count == 0).unwrap();
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> i64 {
        self.now.load(Ordering::Acquire)
    }

    fn sleep(&self, ms: u64, cancel: &CancelToken) -> bool {
        self.sleeps.lock().unwrap().push(ms);
        if self.hold.load(Ordering::Acquire) {
            *self.sleeping.lock().unwrap() += 1;
            self.changed.notify_all();
            cancel.wait();
            *self.sleeping.lock().unwrap() -= 1;
            return false;
        }
        if cancel.is_cancelled() {
            return false;
        }
        self.advance(ms as i64);
        true
    }

    fn zone(&self, _utc_ms: i64) -> Zone {
        Zone {
            name: "Korea Standard Time".into(),
            offset_ms: 9 * 3_600_000,
        }
    }
}

/// `id1`, `id2`, ...
#[derive(Default)]
pub(crate) struct SeqIds(AtomicU64);

impl IdSource for SeqIds {
    fn new_id(&self) -> String {
        format!("id{}", self.0.fetch_add(1, Ordering::AcqRel) + 1)
    }
}
