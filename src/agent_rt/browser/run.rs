//! One run of the `repl` tool (docs/CEF_R3_REPL.md, 1 and 2.3;
//! cef-host/repl/OPS.md, 2.3).

use super::engine::{BrowserEngine, Endpoint, EngineError};
use super::output::Output;
use super::state::{ContextState, RunMessage, TabEntry, CONTEXT_RESTARTED};
use super::{
    js_string, ops, prelude_call, BrowserHost, BrowserSession, OpError, StoredTabs, TabStore,
};
use crate::agent_rt::clock::{CancelToken, IdSource};
use crate::agent_rt::gate::UserGate;
use crate::agent_rt::tools::{ToolOutput, OPERATION_ABORTED};
use crate::agent_rt::transcript::ContentPart;
use serde_json::{json, Value};
use std::cell::Cell;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const MODULES_UNAVAILABLE: &str = "External modules are not available in the REPL.";
/// The name the model's code has in stack traces.
const SOURCE_URL: &str = "\n//# sourceURL=repl.js";
const ILLEGAL_RETURN: &str = "SyntaxError: Illegal return statement";
/// How much of the code a timeout note quotes.
const TIMEOUT_QUOTE_CHARS: usize = 120;
/// The object group the value of the model's code is kept in until the run
/// ends.
const OBJECT_GROUP: &str = "naru-repl-run";

/// What a run of the tool is given by the agent run that calls it.
pub struct ReplEnv<'a> {
    pub session_id: &'a str,
    pub session_dir: &'a Path,
    pub cwd: &'a Path,
    /// The way to the user of the session: every operation is judged
    /// through it, and what the evaluator asks about waits there.
    pub gate: &'a dyn UserGate,
    pub cancel: &'a CancelToken,
    pub ids: &'a dyn IdSource,
    pub tabs: &'a dyn TabStore,
}

/// Whether the code reaches for a module: `import ... from`, `import "x"`,
/// `import(...)` or `require(...)`. The check is textual, like the one it
/// follows, so it also fires on such a word inside a string.
pub fn uses_modules(code: &str) -> bool {
    let bytes = code.as_bytes();
    let is_word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$';
    let mut index = 0;
    while index < bytes.len() {
        // Bytes are compared: an index need not be the start of a character.
        let word = if bytes[index..].starts_with(b"import") {
            "import"
        } else if bytes[index..].starts_with(b"require") {
            "require"
        } else {
            index += 1;
            continue;
        };
        // The word begins with an ASCII letter, so the text can be cut here.
        let rest = &code[index..];
        let before_ok = index == 0 || !(is_word(bytes[index - 1]) || bytes[index - 1] == b'.');
        // A static import begins a statement.
        let statement_start = matches!(
            code[..index].trim_end_matches([' ', '\t']).bytes().last(),
            None | Some(b'\n') | Some(b'\r') | Some(b';') | Some(b'{') | Some(b'}')
        );
        let after = &rest[word.len()..];
        let next = after.trim_start();
        let first = next.bytes().next();
        let hit = before_ok
            && match word {
                "require" => first == Some(b'('),
                _ => match first {
                    Some(b'(') => true,
                    Some(b'"') | Some(b'\'') | Some(b'{') | Some(b'*') => statement_start,
                    // `import name from`, `import name, {`
                    Some(byte) if is_word(byte) && after.len() != next.len() => {
                        let name_end = next
                            .bytes()
                            .position(|byte| !is_word(byte))
                            .unwrap_or(next.len());
                        let tail = next[name_end..].trim_start();
                        statement_start && (tail.starts_with("from") || tail.starts_with(','))
                    }
                    _ => false,
                },
            };
        if hit {
            return true;
        }
        index += word.len();
    }
    false
}

/// How the evaluation of the model's code ended.
enum Ending {
    Done,
    /// The code threw: the `exceptionDetails` of the answer.
    Threw(Value),
    /// The evaluation failed as a command.
    Failed(String),
    TimedOut,
    /// The run of the agent was stopped.
    Stopped,
    /// The hidden context went away while the code ran.
    ContextLost,
}

/// One run: what the handlers of the operations work with.
pub(super) struct Run<'a> {
    pub host: &'a BrowserHost,
    pub engine: Arc<dyn BrowserEngine>,
    pub session: Arc<BrowserSession>,
    pub env: &'a ReplEnv<'a>,
    /// When the time of the run is up. It moves on by the time the user
    /// takes to answer an approval: the clock stands still meanwhile
    /// (Naru runtime specification, 3.8).
    pub deadline: Cell<Instant>,
    pub output: Output,
    /// Deliverable files explicitly saved by this REPL invocation, in order.
    pub artifacts: Vec<String>,
    /// The request the model's code is evaluated with, while it is open.
    pub evaluation: Option<super::engine::RequestId>,
}

impl Run<'_> {
    pub fn context(&self) -> Endpoint {
        Endpoint::Context(self.session.id.clone())
    }

    /// The time a command may still take: its own limit, cut at the end of
    /// the run.
    pub fn budget(&self, limit: Duration) -> Duration {
        limit
            .min(
                self.deadline
                    .get()
                    .saturating_duration_since(Instant::now()),
            )
            .max(Duration::from_millis(1))
    }

    /// A CDP command to a tab, answered within the command limit.
    pub fn cdp(
        &self,
        target_id: &str,
        cdp_session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, OpError> {
        self.cdp_within(
            target_id,
            cdp_session,
            method,
            params,
            self.host.options().command_timeout,
        )
    }

    pub fn cdp_within(
        &self,
        target_id: &str,
        cdp_session: Option<&str>,
        method: &str,
        params: Value,
        limit: Duration,
    ) -> Result<Value, OpError> {
        let sent = self.host.start(
            self.engine.as_ref(),
            &Endpoint::Tab(target_id.to_owned()),
            cdp_session,
            method,
            params,
        );
        self.host
            .wait(sent, self.budget(limit), Some(self.env.cancel))
    }

    pub fn post(&self, target_id: &str, method: &str, params: Value) {
        self.host.post(
            self.engine.as_ref(),
            &Endpoint::Tab(target_id.to_owned()),
            None,
            method,
            params,
        );
    }

    /// Waits `ms` unless the run ends or is stopped first.
    pub fn pause(&self, ms: u64) -> bool {
        let wait = self.budget(Duration::from_millis(ms));
        !self.env.cancel.wait_timeout(wait) && Instant::now() < self.deadline.get()
    }

    /// The clock of the run did not run for this long.
    pub fn clock_stood_still(&self, waited: Duration) {
        if !waited.is_zero() {
            self.deadline.set(self.deadline.get() + waited);
        }
    }

    /// An evaluation in the hidden context that is not the model's code.
    fn in_context(&self, expression: String, limit: Duration) -> Result<Value, OpError> {
        let sent = self.host.start(
            self.engine.as_ref(),
            &self.context(),
            None,
            "Runtime.evaluate",
            json!({"expression": expression, "returnByValue": true}),
        );
        self.host.wait(sent, limit, None)
    }
}

fn error_output(text: impl Into<String>, started: Instant) -> ToolOutput {
    ToolOutput::error(text).with_details(json!({
        "elapsedMs": started.elapsed().as_millis() as u64,
        "currentUrl": Value::Null,
    }))
}

impl BrowserHost {
    /// Runs the model's code in the hidden context of the session and
    /// returns what it printed and displayed.
    pub fn run_repl(&self, env: &ReplEnv<'_>, code: &str) -> ToolOutput {
        let started = Instant::now();
        if uses_modules(code) {
            return error_output(MODULES_UNAVAILABLE, started);
        }
        let engine = match self.engine() {
            Ok(engine) => engine,
            Err(error) => return error_output(error.message, started),
        };
        let session = self.session(env.session_id);
        let _one_run = session.running.lock().unwrap_or_else(|e| e.into_inner());
        let mut run = Run {
            host: self,
            engine,
            session: Arc::clone(&session),
            env,
            deadline: Cell::new(started + self.options().run_timeout),
            output: Output::default(),
            artifacts: Vec::new(),
            evaluation: None,
        };
        self.set_tab_scope(&session, env.tabs.scope());
        run.load_tabs();
        if let Err(error) = run.ensure_context() {
            return error_output(
                format!("The REPL context could not be started: {}", error.message),
                started,
            );
        }
        let receiver = match run.begin(code) {
            Ok(receiver) => receiver,
            Err(error) => {
                run.close_run();
                return error_output(
                    format!("The REPL run could not be started: {}", error.message),
                    started,
                );
            }
        };
        let ending = run.evaluate(code, &receiver);
        let (error, current_url) = run.finish(code, ending, &receiver);
        run.store_tabs();

        let mut content = Vec::new();
        if let Some(text) = &error {
            content.push(ContentPart::text(text.clone()));
        }
        content.extend(std::mem::take(&mut run.output).into_content());
        if content.is_empty() {
            // A result has to say something; this is what an empty run says.
            content.push(ContentPart::text("(no output)"));
        }
        let mut details = json!({
            "elapsedMs": started.elapsed().as_millis() as u64,
            "currentUrl": current_url,
        });
        if !run.artifacts.is_empty() {
            details["filesChanged"] = json!(run.artifacts);
        }
        ToolOutput {
            content,
            details,
            is_error: error.is_some(),
            terminate: false,
        }
    }
}

impl Run<'_> {
    /// Reads the tab table of the session once. A tab of the table that is
    /// not open any more (the browser was restarted since) is dropped.
    fn load_tabs(&self) {
        if self.session.lock().loaded {
            return;
        }
        let stored = self.env.tabs.load();
        let open: Option<Vec<Value>> = if stored.tabs.is_empty() {
            Some(Vec::new())
        } else {
            self.host
                .ask(
                    "list_tabs",
                    self.host.options().command_timeout,
                    Some(self.env.cancel),
                    |id| self.engine.list_tabs(id),
                )
                .ok()
                .and_then(|value| value.get("tabs").and_then(Value::as_array).cloned())
        };
        let mut kept = Vec::new();
        {
            let mut state = self.session.lock();
            if state.loaded {
                return;
            }
            state.loaded = true;
            for mut record in stored.tabs {
                let live = open.as_ref().and_then(|tabs| {
                    tabs.iter()
                        .find(|tab| tab["targetId"].as_str() == Some(record.target_id.as_str()))
                });
                let Some(live) = live else {
                    state.dirty = true;
                    continue;
                };
                if let Some(url) = live["url"].as_str().filter(|url| !url.is_empty()) {
                    if record.url != url {
                        record.url = url.to_owned();
                        record.last_snapshot = None;
                    }
                }
                if let Some(title) = live["title"].as_str() {
                    record.title = title.to_owned();
                }
                kept.push(record.target_id.clone());
                state.tabs.push(TabEntry::new(record));
            }
            state.active = stored.active.filter(|active| state.tracks(active));
        }
        for target_id in kept {
            self.host.refresh_watch(&target_id);
        }
    }

    /// Writes the tab table back when it changed.
    fn store_tabs(&self) {
        let stored = {
            let mut state = self.session.lock();
            if !state.dirty {
                return;
            }
            state.dirty = false;
            StoredTabs {
                tabs: state.records(),
                active: state.active.clone(),
            }
        };
        if self.env.tabs.save(&stored).is_err() {
            self.session.lock().dirty = true;
        }
    }

    /// Makes the hidden context when there is none and puts the prelude
    /// into it (cef-host/repl/OPS.md, 2.1).
    fn ensure_context(&self) -> Result<(), OpError> {
        let state = self.session.lock().context;
        if state == ContextState::None {
            let context = self.session.id.clone();
            self.host.ask(
                "create_context",
                self.host.options().context_timeout,
                Some(self.env.cancel),
                |id| self.engine.create_context(id, &context),
            )?;
            self.session.lock().context = ContextState::Bare;
        }
        if self.session.lock().context == ContextState::Ready {
            return Ok(());
        }
        let limit = self.host.options().command_timeout;
        let installed = (|| {
            for (method, params) in [
                ("Runtime.enable", json!({})),
                ("Runtime.addBinding", json!({"name": "__naru"})),
            ] {
                let sent =
                    self.host
                        .start(self.engine.as_ref(), &self.context(), None, method, params);
                self.host.wait(sent, limit, Some(self.env.cancel))?;
            }
            let sent = self.host.start(
                self.engine.as_ref(),
                &self.context(),
                None,
                "Runtime.evaluate",
                json!({"expression": ops::PRELUDE_JS, "replMode": true, "returnByValue": true}),
            );
            let answer = self.host.wait(sent, limit, Some(self.env.cancel))?;
            match answer.pointer("/result/value").and_then(Value::as_str) {
                Some("installed") | Some("present") => Ok(()),
                _ => Err(OpError::new(format!(
                    "the REPL prelude did not install: {}",
                    exception_text(&answer["exceptionDetails"])
                ))),
            }
        })();
        match installed {
            Ok(()) => {
                // `Runtime.enable` reports the context that exists as
                // "cleared, then created": that is not a lost document.
                self.session.lock().context = ContextState::Ready;
                Ok(())
            }
            Err(error) => {
                self.drop_context();
                Err(error)
            }
        }
    }

    /// Closes the hidden context; the next run makes a new one.
    fn drop_context(&self) {
        let mut state = self.session.lock();
        if state.context != ContextState::None {
            state.context = ContextState::None;
            state.restarted = true;
            self.engine.close_context(&self.session.id);
        }
    }

    /// `__naruBeginRun`: the prelude gets the tab table and what happened
    /// since the last run. From here on events go to the prelude directly.
    fn begin(&self, code: &str) -> Result<Receiver<RunMessage>, OpError> {
        let (sender, receiver) = channel();
        let sent = {
            let mut state = self.session.lock();
            let mut events = Vec::new();
            if std::mem::take(&mut state.restarted) && state.runs > 0 {
                events.push(super::events::line(CONTEXT_RESTARTED));
            }
            events.append(&mut state.pending_events);
            state.runs += 1;
            state.download_run = self.host.new_id();
            let info = json!({
                "run": state.runs,
                "code": code,
                "tabs": state.tabs.iter().filter(|tab| state.tab_scope.allows(&tab.record.target_id,
                    tab.record.ownership == crate::agent_rt::session::TabOwnership::Owned))
                    .map(TabEntry::to_prelude).collect::<Vec<_>>(),
                "active": state.active.as_deref().filter(|active| state.visible_tab(active)),
                "events": events,
            });
            state.running = true;
            state.run_tx = Some(sender);
            state.evaluator = Some(self.env.gate.evaluator());
            // Sent while the state is locked: an event that arrives now is
            // handed to the prelude after this call, never before it.
            self.host.start(
                self.engine.as_ref(),
                &self.context(),
                None,
                "Runtime.evaluate",
                json!({
                    "expression": prelude_call("__naruBeginRun", &info.to_string()),
                    "returnByValue": true,
                }),
            )
        };
        let answer = self.host.wait(
            sent,
            self.host.options().command_timeout,
            Some(self.env.cancel),
        )?;
        let begun = answer
            .pointer("/result/value")
            .and_then(Value::as_str)
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .ok_or_else(|| {
                OpError::new(format!(
                    "the REPL prelude did not begin the run: {}",
                    exception_text(&answer["exceptionDetails"])
                ))
            })?;
        // `page` of this run is the active tab of the session.
        let targets: Vec<String> = {
            let mut state = self.session.lock();
            if let Some(page) = begun["page"].as_str() {
                if state.visible_tab(page) && state.active.as_deref() != Some(page) {
                    state.active = Some(page.to_owned());
                    state.dirty = true;
                }
            }
            state
                .tabs
                .iter()
                .map(|tab| tab.record.target_id.clone())
                .collect()
        };
        // A borrowed tab is guarded while the agent works.
        for target_id in targets {
            self.host.refresh_watch(&target_id);
        }
        Ok(receiver)
    }

    /// Sends the model's code and serves the prelude until the code ends,
    /// the time is up or the run is stopped.
    fn evaluate(&mut self, code: &str, receiver: &Receiver<RunMessage>) -> Ending {
        let params = |expression: String| {
            json!({
                "expression": expression, "replMode": true, "awaitPromise": true,
                "returnByValue": false, "objectGroup": OBJECT_GROUP,
            })
        };
        let session_id = self.session.id.clone();
        self.evaluation = Some(self.host.start_evaluation(
            self.engine.as_ref(),
            &session_id,
            params(format!("{code}{SOURCE_URL}")),
        ));
        let mut wrapped = false;
        loop {
            if self.env.cancel.is_cancelled() {
                return Ending::Stopped;
            }
            let left = self
                .deadline
                .get()
                .saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ending::TimedOut;
            }
            match receiver.recv_timeout(left.min(Duration::from_millis(50))) {
                Ok(RunMessage::Binding(payload)) => self.binding(&payload),
                Ok(RunMessage::DownloadFinished { target, result }) => {
                    // The transfer may have finished after cancellation, or its
                    // tab may have closed before this thread processed the event.
                    let mut state = self.session.lock();
                    if self.env.cancel.is_cancelled() || !state.running || !state.tracks(&target) {
                        continue;
                    }
                    let published = result.and_then(|(file, actual)| {
                        file.finish(&actual)
                            .map(|path| (file.name.clone(), path))
                            .map_err(|_| {
                                "The completed download could not be saved in this session."
                                    .to_owned()
                            })
                    });
                    let event = match published {
                        Ok((name, path)) => {
                            self.artifacts.push(path.clone());
                            json!({"type":"download", "targetId":target, "name":name, "path":path})
                        }
                        Err(error) => {
                            json!({"type":"downloadFailed", "targetId":target, "error":error})
                        }
                    };
                    self.host.deliver(&self.session.id, &mut state, event);
                }
                Ok(RunMessage::Download {
                    target,
                    run,
                    id,
                    original,
                    url,
                    name,
                }) => self.download(&target, run, id, &original, &url, &name),
                Ok(RunMessage::PopupAsk { opener, tab }) => self.popup_asked(&opener, &tab),
                Ok(RunMessage::Evaluated(Ok(answer))) => {
                    self.evaluation = None;
                    let details = &answer["exceptionDetails"];
                    if details.is_null() {
                        return Ending::Done;
                    }
                    let description = details
                        .pointer("/exception/description")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    // A top-level `return`: once more inside a function. The
                    // value is not used either way.
                    if !wrapped && description.starts_with(ILLEGAL_RETURN) {
                        wrapped = true;
                        self.evaluation = Some(self.host.start_evaluation(
                            self.engine.as_ref(),
                            &session_id,
                            params(format!("await (async () => {{\n{code}\n}})(){SOURCE_URL}")),
                        ));
                        continue;
                    }
                    return Ending::Threw(details.clone());
                }
                Ok(RunMessage::Evaluated(Err(EngineError { message, .. }))) => {
                    self.evaluation = None;
                    return Ending::Failed(message);
                }
                Ok(RunMessage::ContextLost) => return Ending::ContextLost,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ending::ContextLost,
            }
        }
    }

    /// Ends the run in the prelude and in the session. Returns the error
    /// text of the result, when the run failed, and the address of `page`.
    fn finish(
        &mut self,
        code: &str,
        ending: Ending,
        receiver: &Receiver<RunMessage>,
    ) -> (Option<String>, Value) {
        let options = *self.host.options();
        let mut context_alive = true;
        let (reason, mut error) = match ending {
            Ending::Done => ("done", None),
            Ending::Threw(details) => ("error", Some(self.format_error(&details))),
            Ending::Failed(message) => ("error", Some(format!("Error: {message}"))),
            Ending::ContextLost => {
                context_alive = false;
                (
                    "error",
                    Some(
                        "Error: The REPL context was lost while the code ran; variables from \
                         earlier calls are gone."
                            .to_owned(),
                    ),
                )
            }
            ending @ (Ending::TimedOut | Ending::Stopped) => {
                // The code is cut off. A run that is waiting for something
                // never answers, so the answer is waited for only briefly.
                let sent = self.host.start(
                    self.engine.as_ref(),
                    &self.context(),
                    None,
                    "Runtime.terminateExecution",
                    json!({}),
                );
                let terminated = self.host.wait(sent, options.terminate_wait, None).is_ok();
                if terminated {
                    let until = Instant::now() + options.terminate_wait;
                    loop {
                        let left = until.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            break;
                        }
                        match receiver.recv_timeout(left) {
                            Ok(RunMessage::Evaluated(_)) | Err(_) => break,
                            Ok(RunMessage::ContextLost) => {
                                context_alive = false;
                                break;
                            }
                            // Output that was on its way still counts.
                            Ok(RunMessage::Binding(payload)) => self.notification(&payload),
                            // Nobody is asked about a popup any more.
                            Ok(
                                RunMessage::PopupAsk { .. }
                                | RunMessage::Download { .. }
                                | RunMessage::DownloadFinished { .. },
                            ) => {}
                        }
                    }
                } else {
                    // Nothing stops this context any more: the next run
                    // gets a new one.
                    context_alive = false;
                    self.drop_context();
                }
                if matches!(ending, Ending::TimedOut) {
                    let quoted: String = code.chars().take(TIMEOUT_QUOTE_CHARS).collect();
                    (
                        "timeout",
                        Some(format!(
                            "Error: TimeoutError: The code did not finish within {} seconds \
                             and was stopped.\n[timed out while running: {quoted}...]",
                            options.run_timeout.as_secs()
                        )),
                    )
                } else {
                    ("error", Some(OPERATION_ABORTED.to_owned()))
                }
            }
        };

        // `__naruEndRun`: timers are cleared, waiting calls are refused and
        // output that is still held back arrives before the answer.
        let mut current_url = Value::Null;
        let sent = {
            let mut state = self.session.lock();
            state.running = false;
            state.last_run_end = Some(Instant::now());
            (context_alive && state.context == ContextState::Ready).then(|| {
                self.host.start(
                    self.engine.as_ref(),
                    &self.context(),
                    None,
                    "Runtime.evaluate",
                    json!({
                        "expression": prelude_call("__naruEndRun", &json!({"reason": reason}).to_string()),
                        "returnByValue": true,
                    }),
                )
            })
        };
        if let Some(sent) = sent {
            match self.host.wait(
                sent,
                options.command_timeout.min(Duration::from_secs(5)),
                None,
            ) {
                Ok(answer) => {
                    let ended = answer
                        .pointer("/result/value")
                        .and_then(Value::as_str)
                        .and_then(|text| serde_json::from_str::<Value>(text).ok())
                        .unwrap_or_default();
                    if let Some(url) = ended["url"].as_str() {
                        current_url = json!(url);
                    }
                }
                Err(failure) => {
                    // The prelude does not answer: nothing of this context
                    // can be trusted for a next run.
                    self.drop_context();
                    error.get_or_insert(format!("Error: {}", failure.message));
                }
            }
            self.host.post(
                self.engine.as_ref(),
                &self.context(),
                None,
                "Runtime.releaseObjectGroup",
                json!({"objectGroup": OBJECT_GROUP}),
            );
        }
        while let Ok(message) = receiver.try_recv() {
            if let RunMessage::Binding(payload) = message {
                self.notification(&payload);
            }
        }
        // An evaluation that never answered is not waited for any longer.
        if let Some(evaluation) = self.evaluation.take() {
            self.host.forget(evaluation);
        }
        self.close_run();
        (error, current_url)
    }

    /// The session side of the end of a run: no channel, no focus
    /// emulation, no guard on borrowed tabs.
    pub(super) fn close_run(&self) {
        // (target, focus emulated, sessions whose file chooser is intercepted)
        let targets: Vec<(String, bool, Option<Vec<String>>)> = {
            let mut state = self.session.lock();
            state.running = false;
            state.run_tx = None;
            state.last_run_end.get_or_insert_with(Instant::now);
            state
                .tabs
                .iter_mut()
                .map(|tab| {
                    let emulated = std::mem::take(&mut tab.focus_on);
                    tab.focus_stale = false;
                    // The listeners of the call are gone: the user's picker
                    // works again, and no chooser outlives the call.
                    tab.choosers.clear();
                    let intercepted = std::mem::take(&mut tab.chooser)
                        .then(|| tab.children.values().cloned().collect());
                    (tab.record.target_id.clone(), emulated, intercepted)
                })
                .collect()
        };
        for (target_id, emulated, intercepted) in targets {
            if emulated {
                self.post(
                    &target_id,
                    "Emulation.setFocusEmulationEnabled",
                    json!({"enabled": false}),
                );
            }
            if let Some(children) = intercepted {
                let off = json!({"enabled": false});
                self.post(
                    &target_id,
                    "Page.setInterceptFileChooserDialog",
                    off.clone(),
                );
                for child in children {
                    self.host.post(
                        self.engine.as_ref(),
                        &Endpoint::Tab(target_id.clone()),
                        Some(child.as_str()),
                        "Page.setInterceptFileChooserDialog",
                        off.clone(),
                    );
                }
            }
            self.host.refresh_watch(&target_id);
        }
    }

    /// The text an error result begins with: `Error: <name>: <message>`,
    /// the stack down to the lines of the model's code and the causes. The
    /// prelude writes it (`__naruFormatError`), so the rules are in one
    /// place.
    fn format_error(&self, details: &Value) -> String {
        let exception = &details["exception"];
        let limit = Duration::from_secs(5);
        let formatted = match exception["objectId"].as_str() {
            Some(object_id) => {
                let sent = self.host.start(
                    self.engine.as_ref(),
                    &self.context(),
                    None,
                    "Runtime.callFunctionOn",
                    json!({
                        "objectId": object_id,
                        "functionDeclaration": "function(){return globalThis.__naruFormatError(this)}",
                        "returnByValue": true,
                    }),
                );
                self.host.wait(sent, limit, None)
            }
            None => {
                // A thrown string, number or nothing at all.
                let value = exception
                    .get("value")
                    .cloned()
                    .or_else(|| exception.get("description").cloned())
                    .unwrap_or(Value::Null);
                self.in_context(format!("globalThis.__naruFormatError({value})"), limit)
            }
        };
        formatted
            .ok()
            .and_then(|answer| {
                answer
                    .pointer("/result/value")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| format!("Error: {}", exception_text(details)))
    }

    /// One call of the prelude: checked against the table, carried out and
    /// answered.
    fn binding(&mut self, payload: &str) {
        let Ok(message) = serde_json::from_str::<Value>(payload) else {
            return;
        };
        let number = message["i"].as_u64().unwrap_or(0);
        let op = message["op"].as_str().unwrap_or_default().to_owned();
        let arguments = match message.get("a") {
            Some(arguments @ Value::Object(_)) => arguments.clone(),
            _ => json!({}),
        };
        let known = ops::table().op(&op);
        if number == 0 {
            // A notification: nothing is answered, an unknown one is dropped.
            if known.is_some_and(|info| !info.reply) {
                let _ = self.handle(&op, &arguments);
            }
            return;
        }
        let result = match known {
            Some(info) if info.reply => self.handle(&op, &arguments),
            _ => Err(OpError::new(format!("Unknown operation: {op}"))),
        };
        let reply = match result {
            Ok(Reply::Value(value)) => {
                let mut reply = json!({"i": number, "ok": true});
                if !value.is_null() {
                    reply["v"] = value;
                }
                reply.to_string()
            }
            // The page helper answered in JSON already: spliced in, not
            // parsed (cef-host/repl/OPS.md, 2.2).
            Ok(Reply::Raw(text)) => format!("{{\"i\":{number},\"ok\":true,\"v\":{text}}}"),
            Err(error) => json!({
                "i": number, "ok": false,
                "e": {"name": error.name, "message": error.message},
            })
            .to_string(),
        };
        self.host.post(
            self.engine.as_ref(),
            &self.context(),
            None,
            "Runtime.evaluate",
            json!({"expression": format!("globalThis.__naruReply({})", js_string(&reply))}),
        );
    }

    /// A tab of the session opened a tab at an address the evaluator asks
    /// about (the event came on the engine's thread, which cannot wait):
    /// the user is asked here, and the tab joins the session when that is
    /// allowed. The code of the model keeps running meanwhile; only the
    /// clock of the run stands still.
    fn popup_asked(&self, opener: &str, tab: &Value) {
        let url = tab["url"].as_str().unwrap_or_default();
        match self.permit(ops::OpClass::Modify, url) {
            Ok(()) => {
                let ownership = self
                    .session
                    .lock()
                    .tab(opener)
                    .map(|tab| tab.record.ownership);
                if let Some(ownership) = ownership {
                    super::events::attach_popup(self.host, &self.session, opener, tab, ownership);
                }
            }
            Err(error) => {
                let mut state = self.session.lock();
                self.host.deliver(
                    &self.session.id,
                    &mut state,
                    super::events::popup_warning(tab, &format!("{}.", error.message)),
                );
            }
        }
    }

    /// After the code has ended only notifications are taken.
    fn notification(&mut self, payload: &str) {
        let Ok(message) = serde_json::from_str::<Value>(payload) else {
            return;
        };
        if message["i"].as_u64().unwrap_or(0) == 0 {
            self.binding(payload);
        }
    }
}

/// What a handler answers with.
pub(super) enum Reply {
    Value(Value),
    /// JSON text of the page helper, passed on as it is.
    Raw(String),
}

/// The first line of what an evaluation threw.
pub(super) fn exception_text(details: &Value) -> String {
    details
        .pointer("/exception/description")
        .and_then(Value::as_str)
        .or_else(|| details.pointer("/exception/value").and_then(Value::as_str))
        .or_else(|| details["text"].as_str())
        .unwrap_or("unknown error")
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_access_is_recognized_in_its_usual_forms() {
        for code in [
            "import fs from 'fs'",
            "import {a, b} from \"x\";",
            "import * as p from 'path'",
            "import 'side-effect'",
            "x();import'y'",
            "const m = await import('x')",
            "const m = await import ( name )",
            "const fs = require('fs')",
            "x = 1;\nrequire (\"fs\")",
            "import a, {b} from 'x'",
        ] {
            assert!(uses_modules(code), "{code}");
        }
        for code in [
            "const important = 1",
            "console.log(page.url())",
            "obj.require('x')",
            "obj.import('x')",
            "const requirement = require_ok(1)",
            "let imports = 3; imports(1)",
            "// nothing to import here",
            "await page.goto('https://example.com/import')",
            "const text = 'required'",
            "await page.locator('e1').fill('나루 시험 import 없음');",
            "console.log('한글만 있는 줄')",
        ] {
            assert!(!uses_modules(code), "{code}");
        }
    }

    #[test]
    fn the_first_line_of_an_exception_is_its_text() {
        assert_eq!(
            exception_text(
                &json!({"exception": {"description": "TypeError: x\n    at repl.js:1:1"}})
            ),
            "TypeError: x"
        );
        assert_eq!(
            exception_text(&json!({"exception": {"value": "plain"}})),
            "plain"
        );
        assert_eq!(exception_text(&json!({"text": "Uncaught"})), "Uncaught");
        assert_eq!(exception_text(&Value::Null), "unknown error");
    }
}
