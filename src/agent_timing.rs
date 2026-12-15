//! Monotonic run limits shared by the browser host and provider workers.

use crate::agent_contract::{ACTIVE_TIME_LIMIT, APPROVAL_TIMEOUT, WALL_TIME_LIMIT};
use std::{
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

const READ_REPLY_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunTimeLimit {
    Active,
    Wall,
}

pub struct RunTiming {
    started_at: Instant,
    approval: Mutex<ApprovalTime>,
}

#[derive(Default)]
struct ApprovalTime {
    elapsed: Duration,
    current: Option<ApprovalWait>,
}

struct ApprovalWait {
    call_id: String,
    started_at: Instant,
    deadline: Instant,
}

impl ApprovalWait {
    fn elapsed(&self, now: Instant) -> Duration {
        now.min(self.deadline)
            .saturating_duration_since(self.started_at)
    }
}

impl RunTiming {
    pub fn new(started_at: Instant) -> Self {
        Self {
            started_at,
            approval: Mutex::new(ApprovalTime::default()),
        }
    }

    pub fn wall_deadline(&self) -> Instant {
        self.started_at + WALL_TIME_LIMIT
    }

    pub fn check(&self, now: Instant) -> Result<(), RunTimeLimit> {
        if now >= self.wall_deadline() {
            return Err(RunTimeLimit::Wall);
        }
        if self.active_elapsed(now, &self.approval()) >= ACTIVE_TIME_LIMIT {
            return Err(RunTimeLimit::Active);
        }
        Ok(())
    }

    pub fn next_deadline(&self, now: Instant) -> Instant {
        let approval = self.approval();
        let remaining = ACTIVE_TIME_LIMIT.saturating_sub(self.active_elapsed(now, &approval));
        if remaining.is_zero() {
            return now.min(self.wall_deadline());
        }
        let pause_until = approval
            .current
            .as_ref()
            .map_or(now, |wait| now.max(wait.deadline));
        (pause_until.min(self.wall_deadline()) + remaining).min(self.wall_deadline())
    }

    pub fn begin_approval_wait(&self, call_id: &str, now: Instant, deadline: Instant) {
        let deadline = deadline.min(self.wall_deadline());
        if now < self.started_at || now >= deadline {
            return;
        }
        let mut approval = self.approval();
        if approval.current.is_none() && self.active_elapsed(now, &approval) < ACTIVE_TIME_LIMIT {
            approval.current = Some(ApprovalWait {
                call_id: call_id.to_owned(),
                started_at: now,
                deadline,
            });
        }
    }

    pub fn end_approval_wait(&self, call_id: &str, now: Instant) {
        let mut approval = self.approval();
        let Some(wait) = approval
            .current
            .as_ref()
            .filter(|wait| wait.call_id == call_id)
        else {
            return;
        };
        let elapsed = wait.elapsed(now);
        approval.elapsed += elapsed;
        approval.current = None;
    }

    fn active_elapsed(&self, now: Instant, approval: &ApprovalTime) -> Duration {
        let current = approval
            .current
            .as_ref()
            .map_or(Duration::ZERO, |wait| wait.elapsed(now));
        now.saturating_duration_since(self.started_at)
            .saturating_sub(approval.elapsed + current)
    }

    fn approval(&self) -> MutexGuard<'_, ApprovalTime> {
        self.approval
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

pub(crate) fn tool_reply_timeout(requires_approval: bool) -> Duration {
    READ_REPLY_TIMEOUT
        + if requires_approval {
            APPROVAL_TIMEOUT
        } else {
            Duration::ZERO
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_time_before_the_approval_ui_and_after_its_deadline() {
        let start = Instant::now();
        let seconds = |value| start + Duration::from_secs(value);
        let timing = RunTiming::new(start);
        timing.begin_approval_wait("approval", seconds(100), seconds(220));
        assert_eq!(timing.next_deadline(seconds(200)), seconds(720));
        assert_eq!(timing.check(seconds(719)), Ok(()));
        assert_eq!(timing.check(seconds(720)), Err(RunTimeLimit::Active));
        timing.end_approval_wait("approval", seconds(250));
        assert_eq!(timing.next_deadline(seconds(300)), seconds(720));
    }

    #[test]
    fn duplicate_and_unrelated_events_do_not_move_the_approval_window() {
        let start = Instant::now();
        let seconds = |value| start + Duration::from_secs(value);
        let timing = RunTiming::new(start);
        timing.begin_approval_wait("first", seconds(40), seconds(160));
        timing.begin_approval_wait("first", seconds(60), seconds(180));
        timing.begin_approval_wait("other", seconds(60), seconds(180));
        timing.end_approval_wait("other", seconds(70));
        assert_eq!(timing.next_deadline(seconds(80)), seconds(720));
        timing.end_approval_wait("first", seconds(100));
        timing.end_approval_wait("first", seconds(160));
        assert_eq!(timing.next_deadline(seconds(110)), seconds(660));
    }

    #[test]
    fn wall_is_absolute_and_expired_active_time_cannot_be_paused() {
        let start = Instant::now();
        let timing = RunTiming::new(start);
        let active = start + ACTIVE_TIME_LIMIT;
        timing.begin_approval_wait("late", active, timing.wall_deadline());
        assert_eq!(timing.check(active), Err(RunTimeLimit::Active));
        assert_eq!(timing.next_deadline(active), active);
        assert_eq!(
            timing.check(timing.wall_deadline()),
            Err(RunTimeLimit::Wall)
        );
    }

    #[test]
    fn approval_time_accumulates_and_tool_waits_include_only_one_approval() {
        let start = Instant::now();
        let seconds = |value| start + Duration::from_secs(value);
        let timing = RunTiming::new(start);
        timing.begin_approval_wait("first", seconds(10), seconds(130));
        timing.end_approval_wait("first", seconds(110));
        timing.begin_approval_wait("second", seconds(120), seconds(240));
        timing.end_approval_wait("second", seconds(150));
        assert_eq!(timing.next_deadline(seconds(150)), seconds(730));
        assert_eq!(tool_reply_timeout(false), Duration::from_secs(90));
        assert_eq!(tool_reply_timeout(true), Duration::from_secs(210));
    }
}
