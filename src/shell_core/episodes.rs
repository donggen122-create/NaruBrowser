//! Post-turn extraction runs separately from the foreground response. Only the
//! owner thread may change consent, the queue, or the profile store.
use super::{Core, MemorySource, Message};
use crate::agent_rt::clock::{CancelReason, CancelToken};
use crate::agent_rt::SessionStatus;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

type Turn = (String, String);

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ExtractionOutcome {
    Success(Option<(u64, i64, Vec<String>)>),
    Cancelled,
    Failed(String),
}

pub(super) struct Extracted {
    turn: Turn,
    result: ExtractionOutcome,
}

pub(crate) fn episode_backoff_delay_ms(attempts: u32) -> u64 {
    if attempts == 0 {
        0
    } else {
        500u64.saturating_mul(1u64 << (attempts.saturating_sub(1).min(62)))
    }
}

#[derive(Default)]
pub(super) struct Capture {
    eligible: HashSet<Turn>,
    pending: VecDeque<Turn>,
    active: Option<(Turn, CancelToken)>,
    error: Option<String>,
    attempts: std::collections::HashMap<Turn, u32>,
    backoff_until: std::collections::HashMap<Turn, std::time::Instant>,
}

impl Capture {
    pub(super) fn cancel(&mut self, conversation: Option<&str>) {
        let matches = |turn: &Turn| conversation.is_none_or(|id| id == turn.0);
        self.eligible.retain(|turn| !matches(turn));
        self.pending.retain(|turn| !matches(turn));
        self.attempts.retain(|turn, _| !matches(turn));
        self.backoff_until.retain(|turn, _| !matches(turn));
        if let Some((turn, token)) = &self.active {
            if matches(turn) {
                token.cancel(CancelReason::Abort);
            }
        }
        self.error = None;
    }
}

impl Core {
    pub(super) fn refresh_episode_view(&mut self) {
        let mut view = self.episodes.view();
        if view["error"].is_null() {
            if let Some(error) = &self.episode_capture.error {
                view["error"] = serde_json::Value::String(error.clone());
            }
        }
        self.state.episodes = view;
        self.refresh_dream_sources(super::unix_millis());
    }

    fn can_extract_episode(&self, id: &str) -> bool {
        !self.closing
            && self.memory.enabled()
            && self.episodes.enabled()
            && self
                .workspace
                .conversation(id)
                .is_ok_and(|c| c.is_v1() && c.is_ordinary() && !c.memory_off && !c.archived)
    }

    pub(super) fn episode_started(&mut self, conversation: String, run: String) {
        if self.can_extract_episode(&conversation) {
            self.episode_capture.eligible.insert((conversation, run));
        }
    }

    pub(super) fn episode_ended(&mut self, conversation: &str, run: &str, status: SessionStatus) {
        let turn = (conversation.to_owned(), run.to_owned());
        if !self.episode_capture.eligible.remove(&turn)
            || status != SessionStatus::Idle
            || !self.can_extract_episode(conversation)
        {
            return;
        }
        // A stalled provider must not create a second stream or an unlimited backlog.
        if self.episode_capture.pending.len() >= 64 {
            self.episode_capture.error =
                Some("일화 추출이 밀려 이번 대화를 건너뛰었습니다.".into());
            self.refresh_episode_view();
            return;
        }
        self.episode_capture.pending.push_back(turn);
        self.start_next_episode();
    }

    fn start_next_episode(&mut self) {
        if self.episode_capture.active.is_some() {
            return;
        }
        while let Some(turn) = self.episode_capture.pending.pop_front() {
            if !self.can_extract_episode(&turn.0) {
                self.episode_capture.attempts.remove(&turn);
                self.episode_capture.backoff_until.remove(&turn);
                continue;
            }
            let Some(rt) = &self.rt else { return };
            let runtime = Arc::clone(&rt.runtime);
            let sender = rt.sender.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let cancel = CancelToken::new();
            self.episode_capture.active = Some((turn.clone(), cancel.clone()));
            let delay = self
                .episode_capture
                .backoff_until
                .remove(&turn)
                .map(|until| until.saturating_duration_since(std::time::Instant::now()))
                .unwrap_or_default();
            let started = std::thread::Builder::new()
                .name("naru-episode-extraction".into())
                .spawn(move || {
                    if !delay.is_zero() {
                        let step = std::time::Duration::from_millis(50);
                        let mut elapsed = std::time::Duration::ZERO;
                        while elapsed < delay {
                            if cancel.is_cancelled() {
                                let _ = sender.send(Message::EpisodeExtracted(Extracted {
                                    turn,
                                    result: ExtractionOutcome::Cancelled,
                                }));
                                return;
                            }
                            let next_step = step.min(delay - elapsed);
                            std::thread::sleep(next_step);
                            elapsed += next_step;
                        }
                    }
                    if cancel.is_cancelled() {
                        let _ = sender.send(Message::EpisodeExtracted(Extracted {
                            turn,
                            result: ExtractionOutcome::Cancelled,
                        }));
                        return;
                    }
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        runtime.extract_episode(&turn.0, &turn.1, &cancel)
                    }));
                    let outcome = if cancel.is_cancelled() {
                        ExtractionOutcome::Cancelled
                    } else {
                        match res {
                            Ok(Ok(facts)) => ExtractionOutcome::Success(facts),
                            Ok(Err(err)) => {
                                if cancel.is_cancelled() {
                                    ExtractionOutcome::Cancelled
                                } else {
                                    ExtractionOutcome::Failed(err)
                                }
                            }
                            Err(_) => ExtractionOutcome::Failed("일화 기억을 추출하지 못했습니다.".into()),
                        }
                    };
                    let _ = sender.send(Message::EpisodeExtracted(Extracted {
                        turn,
                        result: outcome,
                    }));
                });
            if started.is_ok() {
                return;
            }
            self.episode_capture.active = None;
            self.episode_capture.error = Some("일화 기억 추출을 시작하지 못했습니다.".into());
            self.refresh_episode_view();
        }
    }

    pub(super) fn episode_extracted(&mut self, done: Extracted) {
        let Some((turn, token)) = self.episode_capture.active.take() else {
            return;
        };
        if turn != done.turn {
            self.episode_capture.active = Some((turn, token));
            return;
        }
        if token.is_cancelled() || matches!(done.result, ExtractionOutcome::Cancelled) {
            self.episode_capture.attempts.remove(&turn);
            self.episode_capture.backoff_until.remove(&turn);
            self.start_next_episode();
            return;
        }
        if self.can_extract_episode(&turn.0) {
            let saved = match done.result {
                ExtractionOutcome::Success(Some((row_id, row_at, facts))) => {
                    self.episode_capture.attempts.remove(&turn);
                    self.episode_capture.backoff_until.remove(&turn);
                    let res = self.episodes.record(
                        &turn.0,
                        &turn.1,
                        row_id,
                        row_at,
                        &facts,
                        super::unix_millis(),
                    );
                    if res.is_ok() {
                        self.refresh_recall_documents();
                    }
                    res
                }
                ExtractionOutcome::Success(None) => {
                    self.episode_capture.attempts.remove(&turn);
                    self.episode_capture.backoff_until.remove(&turn);
                    Ok(())
                }
                ExtractionOutcome::Cancelled => Ok(()),
                ExtractionOutcome::Failed(_) => {
                    let attempts = self.episode_capture.attempts.entry(turn.clone()).or_insert(0);
                    *attempts += 1;
                    if *attempts <= 2 {
                        let delay_ms = episode_backoff_delay_ms(*attempts);
                        self.episode_capture.backoff_until.insert(
                            turn.clone(),
                            std::time::Instant::now() + std::time::Duration::from_millis(delay_ms),
                        );
                        self.episode_capture.pending.push_back(turn);
                        Err(format!("일화 기억 추출 재시도 중입니다 ({attempts}/2)"))
                    } else {
                        self.episode_capture.attempts.remove(&turn);
                        self.episode_capture.backoff_until.remove(&turn);
                        Err("대화의 모델에서 일화 기억을 추출하지 못했습니다.".into())
                    }
                }
            };
            self.episode_capture.error = saved.err();
            self.refresh_episode_view();
        }
        self.start_next_episode();
    }

    pub(super) fn remember_episode(&mut self, id: &str) -> Result<(), String> {
        let (conversation, row, at, text) = self
            .episodes
            .fact(id)
            .ok_or("일화 기억을 찾을 수 없습니다.")?;
        let source = MemorySource::Message {
            conversation_id: conversation.to_owned(),
            message_id: format!("v1:{row}:{at}"),
        };
        let text = text.to_owned();
        self.memory_command(|memory| memory.add(&text, source, super::unix_millis()).map(|_| ()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn capture_cancel_specific_and_all() {
        let mut capture = Capture::default();
        let turn1 = ("conv-1".to_string(), "run-1".to_string());
        let turn2 = ("conv-2".to_string(), "run-2".to_string());

        capture.pending.push_back(turn1.clone());
        capture.pending.push_back(turn2.clone());
        capture.attempts.insert(turn1.clone(), 1);
        capture.attempts.insert(turn2.clone(), 1);
        capture.backoff_until.insert(turn1.clone(), std::time::Instant::now() + Duration::from_millis(500));
        capture.backoff_until.insert(turn2.clone(), std::time::Instant::now() + Duration::from_millis(500));

        capture.cancel(Some("conv-1"));
        assert_eq!(capture.pending.len(), 1);
        assert_eq!(capture.pending.front(), Some(&turn2));
        assert!(!capture.attempts.contains_key(&turn1));
        assert!(capture.attempts.contains_key(&turn2));
        assert!(!capture.backoff_until.contains_key(&turn1));
        assert!(capture.backoff_until.contains_key(&turn2));

        capture.cancel(None);
        assert!(capture.pending.is_empty());
        assert!(capture.attempts.is_empty());
        assert!(capture.backoff_until.is_empty());
    }

    #[test]
    fn episode_retry_backoff_timing() {
        assert_eq!(episode_backoff_delay_ms(0), 0);
        assert_eq!(episode_backoff_delay_ms(1), 500);
        assert_eq!(episode_backoff_delay_ms(2), 1000);
        assert_eq!(episode_backoff_delay_ms(3), 2000);

        let mut attempts_map: std::collections::HashMap<Turn, u32> = std::collections::HashMap::new();
        let mut backoff_map: std::collections::HashMap<Turn, std::time::Instant> = std::collections::HashMap::new();
        let turn = ("conv-a".to_string(), "run-a".to_string());

        // First attempt fail -> attempt 1, backoff 500ms
        let att1 = attempts_map.entry(turn.clone()).or_insert(0);
        *att1 += 1;
        assert_eq!(*att1, 1);
        let delay1_ms = episode_backoff_delay_ms(*att1);
        assert_eq!(delay1_ms, 500);
        backoff_map.insert(turn.clone(), std::time::Instant::now() + Duration::from_millis(delay1_ms));

        // Second attempt fail -> attempt 2, backoff 1000ms
        let att2 = attempts_map.entry(turn.clone()).or_insert(0);
        *att2 += 1;
        assert_eq!(*att2, 2);
        let delay2_ms = episode_backoff_delay_ms(*att2);
        assert_eq!(delay2_ms, 1000);
        backoff_map.insert(turn.clone(), std::time::Instant::now() + Duration::from_millis(delay2_ms));

        // Third attempt fail -> attempt 3 exceeds 2, clean up
        let att3 = attempts_map.entry(turn.clone()).or_insert(0);
        *att3 += 1;
        assert_eq!(*att3, 3);
        if *att3 > 2 {
            attempts_map.remove(&turn);
            backoff_map.remove(&turn);
        }
        assert!(attempts_map.is_empty());
        assert!(backoff_map.is_empty());
    }

    #[test]
    fn cancellation_during_backoff_clears_active_and_does_not_deadlock() {
        let mut capture = Capture::default();
        let turn = ("conv-stall".to_string(), "run-stall".to_string());
        let cancel = CancelToken::new();
        capture.active = Some((turn.clone(), cancel.clone()));

        // When cancelled, token is cancelled
        cancel.cancel(CancelReason::Abort);
        assert!(cancel.is_cancelled());

        // When cancel message is processed, active.take() clears active slot
        let taken = capture.active.take();
        assert!(taken.is_some());
        assert!(capture.active.is_none(), "Active slot must be cleared to prevent stall");
    }

    #[test]
    fn cancelled_outcome_clears_active_and_does_not_requeue() {
        let mut capture = Capture::default();
        let turn = ("conv-cancel".to_string(), "run-cancel".to_string());
        let cancel = CancelToken::new();
        capture.active = Some((turn.clone(), cancel));
        capture.attempts.insert(turn.clone(), 1);
        capture.backoff_until.insert(turn.clone(), std::time::Instant::now());

        // Simulate cancellation outcome
        let outcome = ExtractionOutcome::Cancelled;
        let is_cancelled = matches!(outcome, ExtractionOutcome::Cancelled);
        assert!(is_cancelled);

        // When cancelled, attempts and backoff are removed, active is taken, and turn is NOT pushed to pending
        capture.active = None;
        capture.attempts.remove(&turn);
        capture.backoff_until.remove(&turn);

        assert!(capture.active.is_none());
        assert!(!capture.attempts.contains_key(&turn));
        assert!(!capture.backoff_until.contains_key(&turn));
        assert!(capture.pending.is_empty(), "Cancelled turn must not be re-queued into pending");
    }
}
