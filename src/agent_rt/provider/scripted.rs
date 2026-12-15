//! A provider that plays back steps prepared in advance. The unit tests and
//! the debug-build fixture of the live flow use it in place of a model.

use super::{
    Completion, FinishReason, Provider, ProviderError, ProviderErrorKind, ProviderFactory,
    ProviderRequest, StreamEvent,
};
use crate::agent_rt::clock::{CancelToken, Clock};
use crate::agent_rt::session::ModelRef;
use crate::agent_rt::transcript::{AssistantContent, Usage};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// A point a step waits at until the test lets it go on. It lets a test
/// send a command while the run is known to be inside a model call.
#[derive(Default)]
pub struct Gate {
    state: Mutex<(bool, bool)>,
    changed: Condvar,
}

impl Gate {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Blocks until a step has arrived at the gate.
    pub fn wait_reached(&self) {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let _unused = self
            .changed
            .wait_while(guard, |state| !state.0)
            .unwrap_or_else(|e| e.into_inner());
    }

    /// Lets the step that waits here (or arrives later) go on.
    pub fn release(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
        self.changed.notify_all();
    }

    /// Returns `false` when the run was stopped while it waited.
    fn pass(&self, cancel: &CancelToken) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.0 = true;
        self.changed.notify_all();
        while !guard.1 {
            if cancel.is_cancelled() {
                return false;
            }
            // The stop signal has its own condition variable; look at it
            // again after a short wait.
            guard = self
                .changed
                .wait_timeout(guard, Duration::from_millis(5))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }
}

enum Outcome {
    Complete(Completion),
    Fail(ProviderError),
    /// Waits until the run is stopped.
    Hang,
}

/// One model call of the script.
pub struct Step {
    /// Content that is streamed before the step fails or hangs.
    partial: Vec<AssistantContent>,
    /// Waited at before anything is streamed.
    gate: Option<Arc<Gate>>,
    /// Waited at after the content was streamed and before the step ends.
    end_gate: Option<Arc<Gate>>,
    /// How many deltas the text of a part arrives in.
    pieces: usize,
    /// The wait between two stream events, in milliseconds.
    pause_ms: u64,
    outcome: Outcome,
}

impl Step {
    fn new(outcome: Outcome) -> Self {
        Self {
            partial: Vec::new(),
            gate: None,
            end_gate: None,
            pieces: 2,
            pause_ms: 0,
            outcome,
        }
    }

    /// A complete message. It ends with `toolUse` when it has a tool call
    /// and with `stop` otherwise.
    pub fn content(content: Vec<AssistantContent>) -> Self {
        let finish = if content
            .iter()
            .any(|part| matches!(part, AssistantContent::ToolCall { .. }))
        {
            FinishReason::ToolUse
        } else {
            FinishReason::Stop
        };
        Self::new(Outcome::Complete(Completion {
            content,
            finish,
            usage: None,
            provider_data: None,
        }))
    }

    pub fn text(text: &str) -> Self {
        Self::content(vec![AssistantContent::text(text)])
    }

    /// Text marked as the final answer of the turn.
    pub fn final_answer(text: &str) -> Self {
        Self::content(vec![AssistantContent::final_answer(text)])
    }

    pub fn tool_calls(calls: Vec<(&str, &str, Value)>) -> Self {
        Self::content(
            calls
                .into_iter()
                .map(|(id, name, arguments)| AssistantContent::ToolCall {
                    id: id.into(),
                    name: name.into(),
                    arguments,
                })
                .collect(),
        )
    }

    pub fn tool_call(id: &str, name: &str, arguments: Value) -> Self {
        Self::tool_calls(vec![(id, name, arguments)])
    }

    pub fn fail(kind: ProviderErrorKind, message: &str) -> Self {
        Self::new(Outcome::Fail(ProviderError::new(kind, message)))
    }

    /// A call that never answers: it ends when the run is stopped.
    pub fn hang() -> Self {
        Self::new(Outcome::Hang)
    }

    pub fn finish(mut self, finish: FinishReason) -> Self {
        if let Outcome::Complete(completion) = &mut self.outcome {
            completion.finish = finish;
        }
        self
    }

    pub fn usage(mut self, usage: Usage) -> Self {
        if let Outcome::Complete(completion) = &mut self.outcome {
            completion.usage = Some(usage);
        }
        self
    }

    pub fn provider_data(mut self, data: Value) -> Self {
        if let Outcome::Complete(completion) = &mut self.outcome {
            completion.provider_data = Some(data);
        }
        self
    }

    /// Streams `partial` before the step fails or hangs.
    pub fn after_streaming(mut self, partial: Vec<AssistantContent>) -> Self {
        self.partial = partial;
        self
    }

    /// Waits at `gate` before anything is streamed.
    pub fn gated(mut self, gate: &Arc<Gate>) -> Self {
        self.gate = Some(Arc::clone(gate));
        self
    }

    /// Waits at `gate` after the content was streamed.
    pub fn gated_at_end(mut self, gate: &Arc<Gate>) -> Self {
        self.end_gate = Some(Arc::clone(gate));
        self
    }

    /// The text of a part arrives in `pieces` deltas with `pause_ms`
    /// between two stream events.
    pub fn paced(mut self, pieces: usize, pause_ms: u64) -> Self {
        self.pieces = pieces.max(1);
        self.pause_ms = pause_ms;
        self
    }

    /// Plays the step: the stream events, then how it ends.
    pub fn play(
        self,
        clock: &dyn Clock,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<Completion, ProviderError> {
        if let Some(gate) = &self.gate {
            if !gate.pass(cancel) {
                return Err(ProviderError::aborted());
            }
        }
        let mut send = |events: Vec<StreamEvent>| -> Result<(), ProviderError> {
            for event in events {
                if cancel.is_cancelled() {
                    return Err(ProviderError::aborted());
                }
                on_event(event);
                if self.pause_ms > 0 && !clock.sleep(self.pause_ms, cancel) {
                    return Err(ProviderError::aborted());
                }
            }
            Ok(())
        };
        if cancel.is_cancelled() {
            return Err(ProviderError::aborted());
        }
        send(events_of(&self.partial, false, self.pieces))?;
        if let Outcome::Complete(completion) = &self.outcome {
            send(events_of(&completion.content, true, self.pieces))?;
        }
        if let Some(gate) = &self.end_gate {
            if !gate.pass(cancel) {
                return Err(ProviderError::aborted());
            }
        }
        match self.outcome {
            Outcome::Complete(completion) => Ok(completion),
            Outcome::Fail(error) => Err(error),
            Outcome::Hang => {
                cancel.wait();
                Err(ProviderError::aborted())
            }
        }
    }
}

/// `text` in at most `pieces` runs of whole characters; nothing for an
/// empty text.
fn split_text(text: &str, pieces: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let size = chars.len().div_ceil(pieces.max(1)).max(1);
    chars
        .chunks(size)
        .map(|chunk| chunk.iter().collect())
        .collect()
}

/// The stream events of a message. `ended` is false for content that is cut
/// off by a failure.
fn events_of(content: &[AssistantContent], ended: bool, pieces: usize) -> Vec<StreamEvent> {
    let mut events = Vec::new();
    for (index, part) in content.iter().enumerate() {
        match part {
            AssistantContent::Text { text, phase } => {
                events.push(StreamEvent::TextStart {
                    index,
                    phase: phase.clone(),
                });
                for delta in split_text(text, pieces) {
                    events.push(StreamEvent::TextDelta { index, delta });
                }
                if ended {
                    events.push(StreamEvent::TextEnd { index });
                }
            }
            AssistantContent::Thinking { thinking } => {
                events.push(StreamEvent::ThinkingStart { index });
                for delta in split_text(thinking, pieces) {
                    events.push(StreamEvent::ThinkingDelta { index, delta });
                }
                if ended {
                    events.push(StreamEvent::ThinkingEnd { index });
                }
            }
            AssistantContent::ToolCall {
                id,
                name,
                arguments,
            } => {
                events.push(StreamEvent::ToolCallStart {
                    index,
                    id: id.clone(),
                    name: name.clone(),
                });
                for delta in split_text(&arguments.to_string(), pieces) {
                    events.push(StreamEvent::ToolCallDelta { index, delta });
                }
                if ended {
                    events.push(StreamEvent::ToolCallEnd {
                        index,
                        arguments: arguments.clone(),
                    });
                }
            }
        }
    }
    events
}

/// The clock a scripted step waits with when none was handed in.
struct RealClock;

impl Clock for RealClock {
    fn now_ms(&self) -> i64 {
        crate::agent_rt::clock::SystemClock.now_ms()
    }

    fn sleep(&self, ms: u64, cancel: &CancelToken) -> bool {
        !cancel.wait_timeout(Duration::from_millis(ms))
    }

    fn zone(&self, _utc_ms: i64) -> crate::agent_rt::clock::Zone {
        crate::agent_rt::clock::Zone {
            name: "UTC".into(),
            offset_ms: 0,
        }
    }
}

#[derive(Default)]
pub struct ScriptedProvider {
    steps: Mutex<VecDeque<Step>>,
    requests: Mutex<Vec<ProviderRequest>>,
    /// `refresh_credentials` has new credentials to offer.
    can_refresh: AtomicBool,
    refreshes: AtomicUsize,
    credential_error: Mutex<Option<ProviderError>>,
    context_window: Mutex<Option<u64>>,
    clock: Mutex<Option<Arc<dyn Clock>>>,
}

impl ScriptedProvider {
    pub fn new(steps: Vec<Step>) -> Arc<Self> {
        Arc::new(Self {
            steps: Mutex::new(steps.into()),
            ..Self::default()
        })
    }

    pub fn push(&self, step: Step) {
        self.steps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(step);
    }

    /// The requests the loop has made so far.
    pub fn requests(&self) -> Vec<ProviderRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Steps that have not been played yet.
    pub fn remaining(&self) -> usize {
        self.steps.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Makes this an OAuth provider whose credentials can be replaced.
    pub fn allow_refresh(&self) {
        self.can_refresh.store(true, Ordering::Release);
    }

    pub fn refreshes(&self) -> usize {
        self.refreshes.load(Ordering::Acquire)
    }

    /// Makes the credential check before the next request fail once.
    pub fn fail_credentials(&self, error: ProviderError) {
        *self
            .credential_error
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(error);
    }

    pub fn set_context_window(&self, tokens: Option<u64>) {
        *self
            .context_window
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = tokens;
    }

    /// The clock the pauses of a paced step wait with.
    pub fn set_clock(&self, clock: Arc<dyn Clock>) {
        *self.clock.lock().unwrap_or_else(|e| e.into_inner()) = Some(clock);
    }
}

impl Provider for ScriptedProvider {
    fn ensure_credentials(&self, _cancel: &CancelToken) -> Result<(), ProviderError> {
        match self
            .credential_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn refresh_credentials(&self, _cancel: &CancelToken) -> Result<bool, ProviderError> {
        if !self.can_refresh.load(Ordering::Acquire) {
            return Ok(false);
        }
        self.refreshes.fetch_add(1, Ordering::AcqRel);
        Ok(true)
    }

    fn context_window(&self, _model: &ModelRef) -> Option<u64> {
        *self
            .context_window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn stream(
        &self,
        request: &ProviderRequest,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<Completion, ProviderError> {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(request.clone());
        let step = self
            .steps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front();
        let Some(step) = step else {
            return Err(ProviderError::new(
                ProviderErrorKind::Other,
                "The scripted provider has no step left.",
            ));
        };
        let clock = self.clock.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match clock {
            Some(clock) => step.play(clock.as_ref(), cancel, on_event),
            None => step.play(&RealClock, cancel, on_event),
        }
    }
}

/// Hands out one scripted provider for every model, except for the provider
/// ids it was told to refuse.
pub struct ScriptedFactory {
    provider: Arc<ScriptedProvider>,
    refused: Vec<String>,
}

impl ScriptedFactory {
    pub fn new(provider: Arc<ScriptedProvider>) -> Self {
        Self {
            provider,
            refused: Vec::new(),
        }
    }

    pub fn refusing(mut self, provider_id: &str) -> Self {
        self.refused.push(provider_id.into());
        self
    }
}

impl ProviderFactory for ScriptedFactory {
    fn provider(&self, model: &ModelRef) -> Result<Arc<dyn Provider>, String> {
        if self.refused.contains(&model.provider) {
            return Err(format!(
                "The provider \"{}\" is not supported by this runtime.",
                model.provider
            ));
        }
        Ok(Arc::clone(&self.provider) as Arc<dyn Provider>)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::clock::CancelReason;
    use crate::agent_rt::provider::RequestOptions;
    use crate::agent_rt::test_support::FakeClock;
    use serde_json::json;

    fn request() -> ProviderRequest {
        ProviderRequest {
            session_id: "s".into(),
            model: ModelRef {
                provider: "scripted".into(),
                id: "m".into(),
            },
            system_shared: String::new(),
            system_session: String::new(),
            messages: Vec::new(),
            tools: Vec::new(),
            options: RequestOptions::default(),
        }
    }

    #[test]
    fn a_step_streams_its_content_and_returns_it() {
        let provider = ScriptedProvider::new(vec![Step::content(vec![
            AssistantContent::Thinking {
                thinking: "hm".into(),
            },
            AssistantContent::final_answer("답변입니다"),
            AssistantContent::ToolCall {
                id: "c1".into(),
                name: "get_time".into(),
                arguments: json!({}),
            },
        ])]);
        let mut events = Vec::new();
        let completion = provider
            .stream(&request(), &CancelToken::new(), &mut |event| {
                events.push(event)
            })
            .unwrap();
        assert_eq!(completion.finish, FinishReason::ToolUse);
        let deltas: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::TextDelta { index: 1, delta } => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        // Two deltas, so a consumer has to put them together.
        assert_eq!(deltas.len(), 2);
        assert_eq!(deltas.concat(), "답변입니다");
        assert_eq!(
            events.first(),
            Some(&StreamEvent::ThinkingStart { index: 0 })
        );
        assert!(events.contains(&StreamEvent::TextStart {
            index: 1,
            phase: Some("final_answer".into())
        }));
        assert_eq!(
            events.last(),
            Some(&StreamEvent::ToolCallEnd {
                index: 2,
                arguments: json!({})
            })
        );
        assert_eq!(provider.requests().len(), 1);
        // The script is over.
        let error = provider
            .stream(&request(), &CancelToken::new(), &mut |_| {})
            .unwrap_err();
        assert_eq!(error.kind, ProviderErrorKind::Other);
    }

    #[test]
    fn a_paced_step_waits_between_its_events_on_the_clock_it_was_given() {
        let provider = ScriptedProvider::new(vec![Step::text("가나다라마바").paced(3, 200)]);
        let clock = Arc::new(FakeClock::new());
        provider.set_clock(clock.clone());
        let mut deltas = Vec::new();
        provider
            .stream(&request(), &CancelToken::new(), &mut |event| {
                if let StreamEvent::TextDelta { delta, .. } = event {
                    deltas.push(delta);
                }
            })
            .unwrap();
        assert_eq!(deltas, ["가나", "다라", "마바"]);
        // Start, three deltas and the end: five events, a pause after each.
        assert_eq!(clock.sleeps(), [200; 5]);

        // A stop during a pause ends the step.
        let provider = ScriptedProvider::new(vec![Step::text("가나다").paced(3, 200)]);
        clock.hold_sleeps();
        provider.set_clock(clock.clone());
        let cancel = CancelToken::new();
        let stopper = cancel.clone();
        let waiting = clock.clone();
        let thread = std::thread::spawn(move || {
            waiting.wait_sleeping();
            stopper.cancel(CancelReason::Interrupt);
        });
        let error = provider
            .stream(&request(), &cancel, &mut |_| {})
            .unwrap_err();
        assert_eq!(error.kind, ProviderErrorKind::Aborted);
        thread.join().unwrap();
    }

    #[test]
    fn a_hanging_step_ends_when_the_run_is_stopped() {
        let provider = ScriptedProvider::new(vec![Step::hang()]);
        let cancel = CancelToken::new();
        let stopper = cancel.clone();
        let thread = std::thread::spawn(move || stopper.cancel(CancelReason::Interrupt));
        let error = provider
            .stream(&request(), &cancel, &mut |_| {})
            .unwrap_err();
        assert_eq!(error.kind, ProviderErrorKind::Aborted);
        thread.join().unwrap();
    }

    #[test]
    fn a_gate_holds_a_step_until_it_is_released() {
        let gate = Gate::new();
        let provider = ScriptedProvider::new(vec![Step::text("ok").gated(&gate)]);
        let worker = Arc::clone(&provider);
        let thread = std::thread::spawn(move || {
            worker
                .stream(&request(), &CancelToken::new(), &mut |_| {})
                .map(|completion| completion.finish)
        });
        gate.wait_reached();
        assert_eq!(provider.remaining(), 0);
        gate.release();
        assert_eq!(thread.join().unwrap(), Ok(FinishReason::Stop));
    }

    #[test]
    fn the_factory_refuses_the_providers_it_was_told_to() {
        let factory =
            ScriptedFactory::new(ScriptedProvider::new(Vec::new())).refusing("claude-code");
        let model = |provider: &str| ModelRef {
            provider: provider.into(),
            id: "m".into(),
        };
        assert!(factory.provider(&model("openai-codex")).is_ok());
        assert!(factory.provider(&model("claude-code")).is_err());
    }
}
