//! Consolidation reads a snapshot of recent, locally saved episodes. All writes
//! and consent changes return to the shell owner thread.
use super::{provider_key, unix_millis, Core, Message, ModelRef, Provider};
use crate::agent_rt::clock::{CancelReason, CancelToken};
use crate::agent_rt::dream::{Input, Proposal};
use crate::episodic_memory::Episodes;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;

const DAY: u64 = 24 * 60 * 60 * 1000;
const WINDOW: u64 = 14 * DAY;

#[derive(Default)]
struct Sources {
    facts: Vec<Input>,
    conversations: HashMap<String, u64>,
    oldest: Option<u64>,
    hash: String,
}

impl Sources {
    fn read(episodes: &Episodes, now: u64) -> Self {
        let mut recent = Self::default();
        let mut digest = Sha256::new();
        for (id, text, conversation, at) in
            episodes.recent_facts(now.saturating_sub(WINDOW)).take(80)
        {
            digest.update((id.len() as u64).to_le_bytes());
            digest.update(id.as_bytes());
            digest.update((text.len() as u64).to_le_bytes());
            digest.update(text.as_bytes());
            recent.facts.push(Input {
                id: id.to_owned(),
                text: text.to_owned(),
            });
            recent
                .conversations
                .entry(conversation.to_owned())
                .or_insert(at);
            recent.oldest = Some(at);
        }
        recent.hash = format!("{:x}", digest.finalize());
        recent
    }

    fn auto_due(&self, last: u64, processed: bool) -> Option<u64> {
        if self.facts.len() < 2 || processed {
            return None;
        }
        let mut new_conversations = self.conversations.values().filter(|at| **at >= last);
        new_conversations.next()?;
        if new_conversations.take(4).count() == 4 {
            return Some(0);
        }
        Some((if last == 0 { self.oldest? } else { last }).saturating_add(DAY))
    }
}

struct Job {
    cancel: CancelToken,
    automatic: bool,
    started: u64,
    source_hash: String,
    facts: Arc<Vec<Input>>,
    model: ModelRef,
}

pub(super) struct Finished(Result<Vec<Proposal>, String>);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_schedule_requires_new_evidence_and_honors_the_day_or_five_conversations() {
        let mut sources = Sources {
            facts: vec![
                Input {
                    id: "f1".into(),
                    text: "a".into(),
                },
                Input {
                    id: "f2".into(),
                    text: "b".into(),
                },
            ],
            oldest: Some(10),
            ..Sources::default()
        };
        for i in 0..4 {
            sources.conversations.insert(format!("c{i}"), 20);
        }
        assert_eq!(sources.auto_due(0, false), Some(10 + DAY));
        assert_eq!(sources.auto_due(15, false), Some(15 + DAY));
        assert_eq!(sources.auto_due(21, false), None);
        sources.conversations.insert("fifth".into(), 30);
        assert_eq!(sources.auto_due(15, false), Some(0));
        assert_eq!(sources.auto_due(15, true), None);
        assert_eq!(sources.auto_due(25, false), Some(25 + DAY));
        sources.facts.pop();
        assert_eq!(sources.auto_due(15, false), None);
    }

    #[test]
    fn dream_available_allows_connected_byok_providers_and_excludes_claude_code() {
        use super::super::{mcp_client, AiModel, RoutineTime, RtFixture, RtSetup, DATA_DIR_NAME};
        use std::sync::mpsc;
        use std::time::Instant;

        let root = std::env::temp_dir().join(format!("naru-dream-test-{}", uuid::Uuid::new_v4()));
        let data_dir = root.join(DATA_DIR_NAME);
        std::fs::create_dir_all(&data_dir).unwrap();
        fn refuse(_: &str) -> Result<(), String> {
            Err("offline test".into())
        }
        let mut core = Core::new(
            &data_dir,
            Err("offline test".into()),
            refuse,
            Arc::new(Instant::now),
            mcp_client::Config::default(),
            RoutineTime::system(),
        );
        let (tx, _rx) = mpsc::channel();
        core.attach_runtime(
            RtSetup {
                enabled: true,
                fixture: RtFixture::Play(crate::agent_rt::provider::fixture::Scenario::Echo),
                ..RtSetup::default()
            },
            tx,
            crate::agent_rt::browser::BrowserHost::new(
                crate::agent_rt::browser::BrowserOptions::default(),
            ),
        );
        core.memory.set_enabled(true).unwrap();
        core.dream_worker.sources.facts = vec![
            Input {
                id: "f1".into(),
                text: "fact 1".into(),
            },
            Input {
                id: "f2".into(),
                text: "fact 2".into(),
            },
        ];
        core.state.models = vec![AiModel {
            id: "test-model".into(),
            name: "Test Model".into(),
            ..AiModel::default()
        }];
        core.state.model = "test-model".into();

        for status in &mut core.state.providers {
            if matches!(
                status.provider,
                Provider::OpenAiApi
                    | Provider::AnthropicApi
                    | Provider::GeminiApi
                    | Provider::ClaudeCode
            ) {
                status.available = true;
                status.connected = true;
            }
        }

        for allowed in [
            Provider::OpenAiApi,
            Provider::AnthropicApi,
            Provider::GeminiApi,
        ] {
            core.state.provider = allowed;
            assert!(core.dream_available(), "{allowed:?} should allow dream");
        }

        core.state.provider = Provider::ClaudeCode;
        assert!(!core.dream_available(), "ClaudeCode must remain excluded");

        let _ = std::fs::remove_dir_all(&root);
    }
}

#[derive(Default)]
pub(super) struct Worker {
    sources: Sources,
    active: Option<Job>,
    retry_at: u64,
    error: Option<String>,
    notice: Option<String>,
}

impl Core {
    pub(super) fn refresh_dream_sources(&mut self, now: u64) {
        self.dream_worker.sources = Sources::read(&self.episodes, now);
        // Additional facts may arrive in flight. A removed or expired input
        // invalidates the entire request, including indirectly used context.
        if let Some(job) = &self.dream_worker.active {
            if !job.facts.iter().all(|input| {
                self.episodes
                    .recent_facts(now.saturating_sub(WINDOW))
                    .any(|(id, text, _, _)| id == input.id && text == input.text)
            }) {
                job.cancel.cancel(CancelReason::Abort);
            }
        }
        self.publish_dream();
    }

    fn dream_available(&self) -> bool {
        !self.closing
            && self.memory.enabled()
            && self.rt.as_ref().is_some_and(|rt| rt.enabled)
            && matches!(
                self.state.provider,
                Provider::OpenAiCodex
                    | Provider::OpenAiApi
                    | Provider::AnthropicApi
                    | Provider::GeminiApi
                    | Provider::LocalOpenAi
            )
            && self.provider_connected(self.state.provider)
            && self
                .state
                .models
                .iter()
                .any(|model| model.id == self.state.model)
            && self.dream_worker.sources.facts.len() >= 2
    }

    pub(super) fn sync_dream_availability(&mut self) {
        let available = self.dream_available();
        self.state.dream["available"] = serde_json::Value::Bool(available);
    }

    fn publish_dream(&mut self) {
        let mut view = self.dreams.view();
        view["running"] = serde_json::Value::Bool(self.dream_worker.active.is_some());
        view["available"] = serde_json::Value::Bool(self.dream_available());
        view["notice"] = serde_json::json!(self.dream_worker.notice);
        if view["error"].is_null() {
            view["error"] = serde_json::json!(self.dream_worker.error);
        }
        self.state.dream = view;
        self.refresh_recall_documents();
    }

    pub(super) fn cancel_dream(&mut self, only_automatic: bool) {
        if let Some(job) = &self.dream_worker.active {
            if !only_automatic || job.automatic {
                job.cancel.cancel(CancelReason::Abort);
            }
        }
    }

    fn auto_dream_at(&self) -> Option<u64> {
        if !self.dreams.automatic() || self.dream_worker.active.is_some() || !self.dream_available()
        {
            return None;
        }
        self.dream_worker
            .sources
            .auto_due(
                self.dreams.last_run_ms(),
                self.dreams
                    .already_processed(&self.dream_worker.sources.hash),
            )
            .map(|due| due.max(self.dream_worker.retry_at))
    }

    pub(super) fn dream_deadline(&self) -> Option<u64> {
        self.dream_worker
            .sources
            .oldest
            .map(|at| at.saturating_add(WINDOW))
            .into_iter()
            .chain(self.auto_dream_at())
            .min()
    }

    pub(super) fn dream_tick(&mut self, now: u64) -> bool {
        let expired = self
            .dream_worker
            .sources
            .oldest
            .is_some_and(|at| at.saturating_add(WINDOW) <= now);
        if expired {
            self.refresh_dream_sources(now);
        }
        if self.auto_dream_at().is_some_and(|due| due <= now) {
            if let Err(error) = self.start_dream(true) {
                self.dream_worker.error = Some(error);
                self.dream_worker.retry_at = now.saturating_add(60 * 60 * 1000);
                self.publish_dream();
            }
            return true;
        }
        expired
    }

    pub(super) fn set_dream_auto(&mut self, enabled: bool) -> Result<(), String> {
        let result = self.dreams.set_automatic(enabled);
        if result.is_ok() && !enabled {
            self.cancel_dream(true);
        }
        self.publish_dream();
        result
    }

    pub(super) fn revert_dream(&mut self, id: &str) -> Result<(), String> {
        if self.dream_worker.active.is_some() {
            return Err("진행 중인 일화 정리가 끝난 뒤 되돌리세요.".into());
        }
        let result = self.dreams.revert(id);
        if result.is_ok() {
            self.dream_worker.error = None;
            self.dream_worker.notice = Some("정리 전 주제와 출처로 되돌렸습니다.".into());
        }
        self.publish_dream();
        result
    }

    pub(super) fn start_dream(&mut self, automatic: bool) -> Result<(), String> {
        if self.dream_worker.active.is_some() {
            return Err("이미 일화를 정리하고 있습니다.".into());
        }
        let started = unix_millis();
        if self
            .dream_worker
            .sources
            .oldest
            .is_some_and(|at| at.saturating_add(WINDOW) <= started)
        {
            self.refresh_dream_sources(started);
        }
        if !self.dream_available() {
            return Err(
                "기억 사용을 켜고 모델을 연결하세요. 최근 14일의 일화가 두 개 이상 필요합니다."
                    .into(),
            );
        }
        let rt = self.rt.as_ref().ok_or(super::RT_UNAVAILABLE)?;
        let runtime = Arc::clone(&rt.runtime);
        let sender = rt.sender.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let model = ModelRef {
            provider: provider_key(self.state.provider).into(),
            id: self.state.model.clone(),
        };
        let facts = Arc::new(self.dream_worker.sources.facts.clone());
        let cancel = CancelToken::new();
        let job = Job {
            cancel: cancel.clone(),
            automatic,
            started,
            source_hash: self.dream_worker.sources.hash.clone(),
            facts: Arc::clone(&facts),
            model: model.clone(),
        };
        std::thread::Builder::new()
            .name("naru-memory-consolidation".into())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    runtime.consolidate_episodes(model, &facts, &cancel)
                }))
                .unwrap_or_else(|_| Err("일화 정리를 마치지 못했습니다.".into()));
                let _ = sender.send(Message::DreamFinished(Finished(outcome)));
            })
            .map_err(|_| "일화 정리를 시작하지 못했습니다.".to_owned())?;
        self.dream_worker.active = Some(job);
        self.dream_worker.error = None;
        self.dream_worker.notice = None;
        self.publish_dream();
        Ok(())
    }

    pub(super) fn finish_dream(&mut self, done: Finished) {
        let now = unix_millis();
        if self
            .dream_worker
            .sources
            .oldest
            .is_some_and(|at| at.saturating_add(WINDOW) <= now)
        {
            self.refresh_dream_sources(now);
        }
        let Some(job) = self.dream_worker.active.take() else {
            return;
        };
        if !job.cancel.is_cancelled()
            && !self.closing
            && self.memory.enabled()
            && (!job.automatic || self.dreams.automatic())
        {
            let result = done.0.and_then(|proposals| {
                let empty = proposals.is_empty();
                self.dreams.apply(
                    &proposals,
                    &job.source_hash,
                    &job.model.id,
                    job.automatic,
                    job.started,
                )?;
                Ok(empty)
            });
            match result {
                Ok(empty) => {
                    self.dream_worker.retry_at = 0;
                    self.dream_worker.notice = Some(
                        if empty {
                            "정리를 마쳤습니다. 새로 정리할 주제가 없습니다."
                        } else {
                            "일화 정리를 마쳤습니다."
                        }
                        .into(),
                    );
                }
                Err(error) => {
                    self.dream_worker.error = Some(error);
                    self.dream_worker.retry_at = now.saturating_add(60 * 60 * 1000);
                }
            }
        } else {
            self.dream_worker.notice = Some("정리가 취소되었습니다.".into());
        }
        self.publish_dream();
    }
}
