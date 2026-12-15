//! Carries in-app notices from agent runs to the built-in extension.

use crate::agent_rt::clock::CancelToken;
use crate::agent_rt::{Notice, NoticeHost, NoticeOutcome};
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

const MAX_QUEUED_NOTICES: usize = 8;
const CANCEL_POLL: Duration = Duration::from_millis(50);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct NoticeRequestView {
    pub id: String,
    pub conversation_id: String,
    #[serde(flatten)]
    pub notice: Notice,
}

pub(crate) struct PendingNotice {
    request: NoticeRequestView,
    deadline: Instant,
    cancel: CancelToken,
    answer: Sender<NoticeOutcome>,
}

impl PendingNotice {
    fn is_waiting(&self) -> bool {
        !self.cancel.is_cancelled() && Instant::now() < self.deadline
    }
}

pub(crate) enum NoticeMsg {
    Request(PendingNotice),
    Withdraw(String),
}

#[derive(Default)]
pub(crate) struct NoticeQueue {
    waiting: VecDeque<PendingNotice>,
}

impl NoticeQueue {
    pub(crate) fn handle(&mut self, message: NoticeMsg, enabled: bool) {
        self.waiting.retain(PendingNotice::is_waiting);
        match message {
            NoticeMsg::Request(pending) if pending.is_waiting() => {
                if !enabled {
                    let _ = pending.answer.send(NoticeOutcome::Disabled);
                } else if self.waiting.len() > MAX_QUEUED_NOTICES {
                    let _ = pending.answer.send(NoticeOutcome::Busy);
                } else {
                    self.waiting.push_back(pending);
                }
            }
            NoticeMsg::Request(_) => {}
            NoticeMsg::Withdraw(id) => self.waiting.retain(|item| item.request.id != id),
        }
    }

    pub(crate) fn disable(&mut self) {
        for item in self.waiting.drain(..) {
            let _ = item.answer.send(NoticeOutcome::Disabled);
        }
    }

    pub(crate) fn view(&self) -> Option<NoticeRequestView> {
        self.waiting
            .iter()
            .find(|item| item.is_waiting())
            .map(|item| item.request.clone())
    }

    pub(crate) fn complete(&mut self, id: &str, shown: bool, reason: Option<String>) -> bool {
        self.waiting.retain(PendingNotice::is_waiting);
        if self
            .waiting
            .front()
            .is_none_or(|item| item.request.id != id)
        {
            return false;
        }
        let item = self
            .waiting
            .pop_front()
            .expect("the notice is at the front");
        let outcome = if shown {
            NoticeOutcome::Shown
        } else {
            NoticeOutcome::Skipped(reason)
        };
        item.answer.send(outcome).is_ok()
    }
}

pub(crate) struct ShellNotice {
    send: Box<dyn Fn(NoticeMsg) -> bool + Send + Sync>,
}

impl ShellNotice {
    pub(crate) fn new(send: impl Fn(NoticeMsg) -> bool + Send + Sync + 'static) -> Self {
        Self {
            send: Box::new(send),
        }
    }
}

impl NoticeHost for ShellNotice {
    fn show(
        &self,
        conversation_id: &str,
        notice: Notice,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> NoticeOutcome {
        if cancel.is_cancelled() {
            return NoticeOutcome::Cancelled;
        }
        let id = uuid::Uuid::new_v4().to_string();
        let deadline = Instant::now() + timeout;
        let (answer, receiver) = mpsc::channel();
        if !(self.send)(NoticeMsg::Request(PendingNotice {
            request: NoticeRequestView {
                id: id.clone(),
                conversation_id: conversation_id.to_owned(),
                notice,
            },
            deadline,
            cancel: cancel.clone(),
            answer,
        })) {
            return NoticeOutcome::NoAnswer;
        }
        loop {
            if cancel.is_cancelled() {
                (self.send)(NoticeMsg::Withdraw(id));
                return NoticeOutcome::Cancelled;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                (self.send)(NoticeMsg::Withdraw(id));
                // Keep an answer the owner accepted before the deadline.
                return receiver.try_recv().unwrap_or(NoticeOutcome::NoAnswer);
            }
            match receiver.recv_timeout(remaining.min(CANCEL_POLL)) {
                Ok(_) | Err(RecvTimeoutError::Disconnected) if cancel.is_cancelled() => {
                    return NoticeOutcome::Cancelled;
                }
                Ok(outcome) => return outcome,
                Err(RecvTimeoutError::Disconnected) => return NoticeOutcome::NoAnswer,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;

    fn pending(id: usize) -> (PendingNotice, Receiver<NoticeOutcome>) {
        let (answer, receiver) = mpsc::channel();
        (
            PendingNotice {
                request: NoticeRequestView {
                    id: id.to_string(),
                    conversation_id: "conversation".into(),
                    notice: Notice {
                        title: "Title".into(),
                        message: "Message".into(),
                        require_interaction: true,
                        silent: true,
                    },
                },
                deadline: Instant::now() + Duration::from_secs(10),
                cancel: CancelToken::new(),
                answer,
            },
            receiver,
        )
    }

    #[test]
    fn notification_queue_exposes_one_request_at_a_time_and_refuses_overflow() {
        let mut queue = NoticeQueue::default();
        let receivers: Vec<_> = (0..=MAX_QUEUED_NOTICES)
            .map(|id| {
                let (notice, receiver) = pending(id);
                queue.handle(NoticeMsg::Request(notice), true);
                receiver
            })
            .collect();
        let (extra, receiver) = pending(MAX_QUEUED_NOTICES + 1);
        queue.handle(NoticeMsg::Request(extra), true);
        assert_eq!(receiver.try_recv().unwrap(), NoticeOutcome::Busy);
        assert!(!queue.complete("1", true, None));
        for (id, receiver) in receivers.iter().enumerate() {
            let id = id.to_string();
            assert_eq!(queue.view().unwrap().id, id);
            assert!(queue.complete(&id, true, None));
            assert_eq!(receiver.try_recv().unwrap(), NoticeOutcome::Shown);
        }
        assert!(queue.view().is_none());
    }
}
