//! What the runtime takes from outside instead of reading it itself: the
//! time, the local zone, fresh identifiers and the stop signal of a run.
//! Every one of them has a fake in the tests, so no test waits for real time.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Why a run is being stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelReason {
    /// The user pressed Stop: the session ends as `interrupted`.
    Interrupt,
    /// The conversation is being deleted or archived: it ends as `aborted`.
    Abort,
}

const LIVE: u8 = 0;
/// Not a stop of the run: the model call that is going on is cut short
/// ([`CancelToken::preempt`]).
const PREEMPT: u8 = 1;
const INTERRUPT: u8 = 2;
const ABORT: u8 = 3;

struct CancelInner {
    reason: AtomicU8,
    lock: Mutex<()>,
    changed: Condvar,
}

/// The stop signal of one run. The provider stream, a retry wait and every
/// running tool watch the same token.
#[derive(Clone)]
pub struct CancelToken(Arc<CancelInner>);

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    pub fn new() -> Self {
        Self(Arc::new(CancelInner {
            reason: AtomicU8::new(LIVE),
            lock: Mutex::new(()),
            changed: Condvar::new(),
        }))
    }

    /// Stops the run. An abort replaces an earlier interrupt, never the
    /// other way round.
    pub fn cancel(&self, reason: CancelReason) {
        let wanted = match reason {
            CancelReason::Interrupt => INTERRUPT,
            CancelReason::Abort => ABORT,
        };
        self.0.reason.fetch_max(wanted, Ordering::AcqRel);
        // Taking the lock orders this wake-up after a waiter's own check.
        let _guard = self.0.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.0.changed.notify_all();
    }

    /// Cuts the model call that is going on short without stopping the run:
    /// whoever watches the token sees it cancelled until the run takes the
    /// preemption back ([`Self::clear_preempt`]). A stop that comes
    /// meanwhile wins. Only the run loop uses this, and only while nothing
    /// but the provider stream watches the token.
    pub fn preempt(&self) {
        self.0.reason.fetch_max(PREEMPT, Ordering::AcqRel);
        let _guard = self.0.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.0.changed.notify_all();
    }

    /// Takes a preemption back. Returns whether the token was preempted
    /// (and not stopped since): it is live again then.
    pub fn clear_preempt(&self) -> bool {
        self.0
            .reason
            .compare_exchange(PREEMPT, LIVE, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.reason.load(Ordering::Acquire) != LIVE
    }

    pub fn reason(&self) -> Option<CancelReason> {
        match self.0.reason.load(Ordering::Acquire) {
            INTERRUPT => Some(CancelReason::Interrupt),
            ABORT => Some(CancelReason::Abort),
            _ => None,
        }
    }

    /// Blocks until the token is cancelled or `timeout` has passed. Returns
    /// whether it was cancelled.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let guard = self.0.lock.lock().unwrap_or_else(|e| e.into_inner());
        let _unused = self
            .0
            .changed
            .wait_timeout_while(guard, timeout, |_| !self.is_cancelled())
            .unwrap_or_else(|e| e.into_inner());
        self.is_cancelled()
    }

    /// Blocks until the token is cancelled.
    pub fn wait(&self) {
        let guard = self.0.lock.lock().unwrap_or_else(|e| e.into_inner());
        let _unused = self
            .0
            .changed
            .wait_while(guard, |_| !self.is_cancelled())
            .unwrap_or_else(|e| e.into_inner());
    }
}

/// The local time zone at one instant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Zone {
    /// The name the model is told, for example `Korea Standard Time`.
    pub name: String,
    /// Local time minus UTC, in milliseconds.
    pub offset_ms: i64,
}

pub trait Clock: Send + Sync {
    /// Milliseconds since the Unix epoch.
    fn now_ms(&self) -> i64;
    /// Waits `ms` milliseconds unless `cancel` fires first. Returns `false`
    /// when the wait was cancelled.
    fn sleep(&self, ms: u64, cancel: &CancelToken) -> bool;
    /// The zone of this computer at `utc_ms`.
    fn zone(&self, utc_ms: i64) -> Zone;
}

/// The clock of this computer.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as i64)
            .unwrap_or(0)
    }

    fn sleep(&self, ms: u64, cancel: &CancelToken) -> bool {
        !cancel.wait_timeout(Duration::from_millis(ms))
    }

    #[cfg(windows)]
    fn zone(&self, utc_ms: i64) -> Zone {
        use crate::local_time::{SystemZone, TimeZone};
        let zone = SystemZone::current();
        // The key starts with the Windows zone id, which is English on every
        // display language; the display name is localized.
        let key = zone.key();
        let id = key.split('|').next().unwrap_or_default().trim();
        Zone {
            name: if id.is_empty() {
                zone.name()
            } else {
                id.to_owned()
            },
            offset_ms: zone.offset_ms(utc_ms),
        }
    }

    #[cfg(not(windows))]
    fn zone(&self, _utc_ms: i64) -> Zone {
        Zone {
            name: "UTC".into(),
            offset_ms: 0,
        }
    }
}

/// Fresh identifiers: run ids, turn ids, steering ids and the names of
/// temporary files.
pub trait IdSource: Send + Sync {
    fn new_id(&self) -> String;
}

/// Random UUIDs.
pub struct UuidIds;

impl IdSource for UuidIds {
    fn new_id(&self) -> String {
        uuid::Uuid::new_v4().to_string()
    }
}

/// A short identifier for a file name: the first twelve letters and digits
/// of a fresh id.
pub fn short_id(ids: &dyn IdSource) -> String {
    ids.new_id()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(12)
        .collect()
}

/// `UTC+09:00` for an offset in milliseconds.
pub fn format_offset(offset_ms: i64) -> String {
    let minutes = offset_ms.div_euclid(60_000);
    let sign = if minutes < 0 { '-' } else { '+' };
    let minutes = minutes.abs();
    format!("UTC{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_abort_replaces_an_interrupt_but_not_the_other_way_round() {
        let token = CancelToken::new();
        assert!(!token.is_cancelled());
        assert_eq!(token.reason(), None);
        token.cancel(CancelReason::Interrupt);
        assert_eq!(token.reason(), Some(CancelReason::Interrupt));
        token.cancel(CancelReason::Abort);
        assert_eq!(token.reason(), Some(CancelReason::Abort));
        token.cancel(CancelReason::Interrupt);
        assert_eq!(token.reason(), Some(CancelReason::Abort));

        // A preemption is seen as a cancellation, has no reason of a stop
        // and can be taken back; a stop is stronger and stays.
        let token = CancelToken::new();
        assert!(!token.clear_preempt());
        token.preempt();
        assert!(token.is_cancelled());
        assert_eq!(token.reason(), None);
        assert!(token.clear_preempt());
        assert!(!token.is_cancelled());
        token.preempt();
        token.cancel(CancelReason::Interrupt);
        assert!(!token.clear_preempt());
        assert_eq!(token.reason(), Some(CancelReason::Interrupt));
        token.preempt();
        assert_eq!(token.reason(), Some(CancelReason::Interrupt));
        // A cancelled token never blocks a waiter.
        assert!(token.wait_timeout(Duration::from_secs(3600)));
        token.wait();
    }

    #[test]
    fn a_waiter_wakes_when_another_thread_cancels() {
        let token = CancelToken::new();
        let waiter = token.clone();
        let thread = std::thread::spawn(move || waiter.wait());
        token.cancel(CancelReason::Interrupt);
        thread.join().unwrap();
    }

    #[test]
    fn offsets_are_written_with_a_sign_hours_and_minutes() {
        assert_eq!(format_offset(9 * 3_600_000), "UTC+09:00");
        assert_eq!(format_offset(0), "UTC+00:00");
        assert_eq!(format_offset(-(3 * 3_600_000 + 30 * 60_000)), "UTC-03:30");
        assert_eq!(format_offset(5 * 3_600_000 + 45 * 60_000), "UTC+05:45");
    }

    #[test]
    fn a_short_id_keeps_twelve_letters_and_digits() {
        struct Fixed;
        impl IdSource for Fixed {
            fn new_id(&self) -> String {
                "0b9c0d7e-6f1a-4d55-9d0e-3f6f6b1f0a11".into()
            }
        }
        assert_eq!(short_id(&Fixed), "0b9c0d7e6f1a");
        assert_eq!(UuidIds.new_id().len(), 36);
    }
}
