//! A browser engine for the unit tests: tabs that answer CDP the way a page
//! would, and a hidden context that plays the REPL prelude from a script.
//!
//! Like the real engine it has one thread everything is reported from, in
//! the order things were asked for, and no method waits for anything.

use super::engine::{
    AttachedTabRead, BrowserEngine, Endpoint, EngineError, EngineEvent, EngineSink, RequestId,
    Watch, ERROR_ATTACHED_TAB_LOADING, ERROR_NO_ENDPOINT, ERROR_STALE_ATTACHED_TAB,
    ERROR_UNAVAILABLE,
};
use super::ops::{PAGE_HELPER_JS, PRELUDE_JS};
use crate::agent_rt::clock::CancelToken;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

type Job = Box<dyn FnOnce() + Send>;
type EngineJob = Box<dyn FnOnce(&Arc<FakeEngine>) + Send>;

/// One step of the "model's code".
pub(crate) enum Action {
    /// A request of the prelude: waits for the answer of the host.
    Call(&'static str, Value),
    /// A notification of the prelude (`out`, `tab.activate`).
    Notify(&'static str, Value),
    /// Something that happens in the browser while the code runs.
    Engine(EngineJob),
    Sleep(u64),
    /// The code throws: the `exceptionDetails` of the evaluation.
    Throw(Value),
    /// The code never ends.
    Hang,
}

/// A command a tab or a context was sent.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sent {
    pub endpoint: Endpoint,
    pub session: Option<String>,
    pub method: String,
    pub params: Value,
}

type TabHandler =
    Box<dyn Fn(&str, Option<&str>, &str, &Value) -> Option<Result<Value, EngineError>> + Send>;
/// What a context answers a command with, by its key, the method and the
/// parameters; `None` leaves the command to the engine.
type ContextHandler = Box<dyn Fn(&str, &str, &Value) -> Option<Result<Value, EngineError>> + Send>;

#[derive(Default)]
struct Inner {
    sent: Vec<Sent>,
    /// Calls of the engine itself: `create_context s`, `close_tab T1`, ...
    calls: Vec<String>,
    contexts: Vec<String>,
    tabs: Vec<Value>,
    next_tab: u32,
    next_attached_epoch: u64,
    next_world: i64,
    watches: HashMap<String, Watch>,
    /// What the next evaluations of model code do, one script per run.
    scripts: Vec<Vec<Action>>,
    /// The answers of the host to the calls of the script, by number.
    replies: HashMap<u64, Value>,
    /// The answers in the order of the calls of all scripts.
    results: Vec<Value>,
    next_call: u64,
    /// What `__naruBeginRun`, `__naruEndRun` and `__naruEvent` were given.
    begins: Vec<Value>,
    ends: Vec<Value>,
    events: Vec<Value>,
    /// The tab `__naruBeginRun` says is `page`; without one, the active tab
    /// the host named.
    page: Option<String>,
    /// The address `__naruEndRun` reports for `page`.
    end_url: Option<String>,
    /// Output the prelude still holds back when the run ends.
    late_output: Vec<String>,
    /// The first evaluation of a run fails as a top-level `return` does.
    illegal_return: bool,
    /// `Runtime.terminateExecution` is never answered.
    terminate_hangs: bool,
    /// A stopped evaluation answers with an error, as a busy loop does.
    answer_after_terminate: bool,
    /// `create_context` fails this many times.
    context_failures: u32,
    group_error: Option<String>,
    /// The evaluation that hangs: (request, context).
    hanging: Option<(RequestId, String)>,
    tab_handler: Option<TabHandler>,
    context_handler: Option<ContextHandler>,
}

pub(crate) struct FakeEngine {
    sink: Mutex<Option<Arc<dyn EngineSink>>>,
    inner: Mutex<Inner>,
    changed: Condvar,
    jobs: Mutex<Sender<Job>>,
}

/// A small PNG.
pub(crate) const PNG: [u8; 12] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];

fn engine_error(message: &str) -> EngineError {
    EngineError {
        code: -32000,
        message: message.to_owned(),
    }
}

/// The text a call of a prelude function was given: the argument of
/// `globalThis.<function>(<string literal>)`.
fn prelude_argument(expression: &str, function: &str) -> Option<Value> {
    let literal = expression
        .strip_prefix(&format!("globalThis.{function}("))?
        .strip_suffix(')')?;
    let text: String = serde_json::from_str(literal).ok()?;
    Some(serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

impl FakeEngine {
    pub(crate) fn new() -> Arc<Self> {
        let (sender, receiver) = channel::<Job>();
        std::thread::spawn(move || {
            while let Ok(job) = receiver.recv() {
                job();
            }
        });
        Arc::new(Self {
            sink: Mutex::new(None),
            inner: Mutex::new(Inner {
                next_world: 100,
                ..Inner::default()
            }),
            changed: Condvar::new(),
            jobs: Mutex::new(sender),
        })
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }

    /// Runs a job on the thread of the engine.
    fn on_engine(self: &Arc<Self>, job: impl FnOnce(&Arc<FakeEngine>) + Send + 'static) {
        let engine = Arc::clone(self);
        let _ = self
            .jobs
            .lock()
            .unwrap()
            .send(Box::new(move || job(&engine)));
    }

    fn emit_now(&self, event: EngineEvent) {
        let sink = self.sink.lock().unwrap().clone();
        if let Some(sink) = sink {
            sink.send(event);
        }
    }

    /// Reports an event, after everything that was asked for before.
    pub(crate) fn emit(self: &Arc<Self>, event: EngineEvent) {
        self.on_engine(move |engine| engine.emit_now(event));
    }

    /// Waits until everything that was asked for has been done.
    pub(crate) fn settle(self: &Arc<Self>) {
        let (sender, receiver) = channel();
        self.on_engine(move |_| {
            let _ = sender.send(());
        });
        let _ = receiver.recv_timeout(Duration::from_secs(10));
    }

    // ------------------------------------------------------------ setup

    /// What the model's code of the next run does.
    pub(crate) fn script(&self, actions: Vec<Action>) {
        self.inner().scripts.push(actions);
    }

    /// A tab of the user that is open already.
    pub(crate) fn add_tab(&self, target_id: &str, url: &str, title: &str, active: bool) {
        let mut inner = self.inner();
        inner.next_attached_epoch += 1;
        let epoch = inner.next_attached_epoch;
        inner.tabs.push(json!({
            "targetId": target_id, "url": url, "title": title, "active": active, "windowId": 1,
            "attachedEpoch": epoch,
        }));
    }

    pub(crate) fn replace_attached_document(&self, target_id: &str, url: &str) {
        let mut inner = self.inner();
        inner.next_attached_epoch += 1;
        let epoch = inner.next_attached_epoch;
        if let Some(tab) = inner.tabs.iter_mut().find(|tab| tab["targetId"] == target_id) {
            tab["url"] = json!(url);
            tab["attachedEpoch"] = json!(epoch);
        }
    }

    pub(crate) fn on_tab(
        &self,
        handler: impl Fn(&str, Option<&str>, &str, &Value) -> Option<Result<Value, EngineError>>
            + Send
            + 'static,
    ) {
        self.inner().tab_handler = Some(Box::new(handler));
    }

    pub(crate) fn on_context(
        &self,
        handler: impl Fn(&str, &str, &Value) -> Option<Result<Value, EngineError>> + Send + 'static,
    ) {
        self.inner().context_handler = Some(Box::new(handler));
    }

    pub(crate) fn set_page(&self, target_id: Option<&str>) {
        self.inner().page = target_id.map(str::to_owned);
    }

    pub(crate) fn set_end_url(&self, url: &str) {
        self.inner().end_url = Some(url.to_owned());
    }

    pub(crate) fn hold_output(&self, piece: &str) {
        self.inner().late_output.push(piece.to_owned());
    }

    pub(crate) fn fail_illegal_return(&self) {
        self.inner().illegal_return = true;
    }

    pub(crate) fn hang_terminate(&self, hangs: bool) {
        self.inner().terminate_hangs = hangs;
    }

    pub(crate) fn answer_after_terminate(&self) {
        self.inner().answer_after_terminate = true;
    }

    pub(crate) fn fail_contexts(&self, times: u32) {
        self.inner().context_failures = times;
    }

    pub(crate) fn fail_group(&self, message: &str) {
        self.inner().group_error = Some(message.to_owned());
    }

    // ------------------------------------------------------------ what happened

    pub(crate) fn sent(&self) -> Vec<Sent> {
        self.inner().sent.clone()
    }

    /// The methods sent to a tab, in their order.
    pub(crate) fn tab_methods(&self, target_id: &str) -> Vec<String> {
        self.inner()
            .sent
            .iter()
            .filter(|sent| sent.endpoint == Endpoint::Tab(target_id.to_owned()))
            .map(|sent| sent.method.clone())
            .collect()
    }

    /// The parameters of every command with this method sent to a tab.
    pub(crate) fn tab_params(&self, target_id: &str, method: &str) -> Vec<Value> {
        self.inner()
            .sent
            .iter()
            .filter(|sent| {
                sent.endpoint == Endpoint::Tab(target_id.to_owned()) && sent.method == method
            })
            .map(|sent| sent.params.clone())
            .collect()
    }

    pub(crate) fn calls(&self) -> Vec<String> {
        self.inner().calls.clone()
    }

    pub(crate) fn results(&self) -> Vec<Value> {
        self.inner().results.clone()
    }

    pub(crate) fn begins(&self) -> Vec<Value> {
        self.inner().begins.clone()
    }

    pub(crate) fn ends(&self) -> Vec<Value> {
        self.inner().ends.clone()
    }

    pub(crate) fn events(&self) -> Vec<Value> {
        self.inner().events.clone()
    }

    pub(crate) fn watch(&self, target_id: &str) -> Watch {
        self.inner()
            .watches
            .get(target_id)
            .copied()
            .unwrap_or_default()
    }

    pub(crate) fn open_tabs(&self) -> Vec<String> {
        self.inner()
            .tabs
            .iter()
            .filter_map(|tab| tab["targetId"].as_str().map(str::to_owned))
            .collect()
    }

    /// The expressions evaluated in a context that are not calls of the
    /// prelude's own functions: the prelude itself and the model's code.
    pub(crate) fn evaluated(&self, context: &str) -> Vec<String> {
        self.inner()
            .sent
            .iter()
            .filter(|sent| {
                sent.endpoint == Endpoint::Context(context.to_owned())
                    && sent.method == "Runtime.evaluate"
            })
            .filter_map(|sent| sent.params["expression"].as_str().map(str::to_owned))
            .filter_map(|expression| {
                if expression == PRELUDE_JS {
                    Some("<prelude>".to_owned())
                } else if expression.starts_with("globalThis.__naru") {
                    None
                } else {
                    Some(expression)
                }
            })
            .collect()
    }

    // ------------------------------------------------------------ the context

    fn reply(&self, id: RequestId, result: Result<Value, EngineError>) {
        self.emit_now(EngineEvent::Reply { id, result });
    }

    fn string_result(text: impl Into<String>) -> Result<Value, EngineError> {
        Ok(json!({"result": {"type": "string", "value": text.into()}}))
    }

    fn context_command(
        self: &Arc<Self>,
        id: RequestId,
        context: &str,
        method: &str,
        params: &Value,
    ) {
        if !self.inner().contexts.iter().any(|known| known == context) {
            self.reply(id, Err(EngineError::new(super::engine::ERROR_NO_ENDPOINT)));
            return;
        }
        let custom = self
            .inner()
            .context_handler
            .as_ref()
            .and_then(|handler| handler(context, method, params));
        if let Some(result) = custom {
            self.reply(id, result);
            return;
        }
        let expression = params["expression"].as_str().unwrap_or_default();
        let result = match method {
            "Runtime.terminateExecution" => {
                let (hangs, answer, hanging) = {
                    let mut inner = self.inner();
                    (
                        inner.terminate_hangs,
                        inner.answer_after_terminate,
                        inner.hanging.take(),
                    )
                };
                if hangs {
                    return;
                }
                self.reply(id, Ok(json!({})));
                if let (true, Some((evaluation, _))) = (answer, hanging) {
                    self.reply(evaluation, Err(engine_error("Internal error")));
                }
                return;
            }
            "Runtime.callFunctionOn" => {
                Self::string_result("Error: TypeError: boom\n    at repl.js:2:9")
            }
            "Runtime.evaluate" if expression == PRELUDE_JS => Self::string_result("installed"),
            "Runtime.evaluate" if expression.starts_with("globalThis.__naruBeginRun(") => {
                let info = prelude_argument(expression, "__naruBeginRun").unwrap_or_default();
                let mut inner = self.inner();
                let page = inner
                    .page
                    .clone()
                    .map(Value::String)
                    .unwrap_or_else(|| info["active"].clone());
                let answer = json!({"run": info["run"], "page": page, "tabs": info["tabs"].as_array().map_or(0, Vec::len)});
                inner.begins.push(info);
                Self::string_result(answer.to_string())
            }
            "Runtime.evaluate" if expression.starts_with("globalThis.__naruEndRun(") => {
                let info = prelude_argument(expression, "__naruEndRun").unwrap_or_default();
                let (late, url) = {
                    let mut inner = self.inner();
                    inner.ends.push(info);
                    (
                        std::mem::take(&mut inner.late_output),
                        inner.end_url.clone(),
                    )
                };
                // Output that was held back arrives before the answer.
                if !late.is_empty() {
                    self.binding(context, 0, "out", json!({"parts": late}));
                }
                Self::string_result(
                    json!({"run": 1, "page": null, "url": url, "timers": 0, "pending": 0})
                        .to_string(),
                )
            }
            "Runtime.evaluate" if expression.starts_with("globalThis.__naruReply(") => {
                if let Some(answer) = prelude_argument(expression, "__naruReply") {
                    let mut inner = self.inner();
                    if let Some(number) = answer["i"].as_u64() {
                        inner.replies.insert(number, answer);
                    }
                    self.changed.notify_all();
                }
                Ok(json!({"result": {"type": "undefined"}}))
            }
            "Runtime.evaluate" if expression.starts_with("globalThis.__naruEvent(") => {
                if let Some(event) = prelude_argument(expression, "__naruEvent") {
                    self.inner().events.push(event);
                }
                Ok(json!({"result": {"type": "undefined"}}))
            }
            "Runtime.evaluate" if expression.starts_with("globalThis.__naruFormatError(") => {
                Self::string_result(format!(
                    "Error: {}",
                    expression
                        .trim_start_matches("globalThis.__naruFormatError(")
                        .trim_end_matches(')')
                        .trim_matches('"')
                ))
            }
            // The model's code.
            "Runtime.evaluate" if params["replMode"] == true && params["awaitPromise"] == true => {
                self.evaluate(id, context, expression);
                return;
            }
            _ => Ok(json!({})),
        };
        self.reply(id, result);
    }

    fn binding(&self, context: &str, number: u64, op: &str, arguments: Value) {
        self.emit_now(EngineEvent::Cdp {
            endpoint: Endpoint::Context(context.to_owned()),
            session: None,
            method: "Runtime.bindingCalled".into(),
            params: json!({
                "name": "__naru",
                "payload": json!({"i": number, "op": op, "a": arguments}).to_string(),
            }),
        });
    }

    /// Plays the script of the run on a thread of its own, as the code of
    /// the model runs in a process of its own.
    fn evaluate(self: &Arc<Self>, id: RequestId, context: &str, expression: &str) {
        let script = {
            let mut inner = self.inner();
            if inner.illegal_return && !expression.starts_with("await (async () => {") {
                drop(inner);
                self.reply(
                    id,
                    Ok(
                        json!({"result": {"type": "undefined"}, "exceptionDetails": {
                            "text": "Uncaught",
                            "exception": {"type": "object", "className": "SyntaxError",
                                "description": "SyntaxError: Illegal return statement"},
                        }}),
                    ),
                );
                return;
            }
            if inner.scripts.is_empty() {
                Vec::new()
            } else {
                inner.scripts.remove(0)
            }
        };
        let engine = Arc::clone(self);
        let context = context.to_owned();
        std::thread::spawn(move || {
            for action in script {
                match action {
                    Action::Call(op, arguments) => {
                        let number = {
                            let mut inner = engine.inner();
                            inner.next_call += 1;
                            inner.next_call
                        };
                        let target = context.clone();
                        engine.on_engine(move |engine| {
                            engine.binding(&target, number, op, arguments)
                        });
                        let inner = engine.inner();
                        let (mut inner, _) = engine
                            .changed
                            .wait_timeout_while(inner, Duration::from_secs(10), |inner| {
                                !inner.replies.contains_key(&number)
                            })
                            .unwrap();
                        let answer = inner.replies.get(&number).cloned().unwrap_or(Value::Null);
                        inner.results.push(answer);
                    }
                    Action::Notify(op, arguments) => {
                        let target = context.clone();
                        engine.on_engine(move |engine| engine.binding(&target, 0, op, arguments));
                    }
                    Action::Engine(job) => {
                        job(&engine);
                        engine.settle();
                    }
                    Action::Sleep(ms) => std::thread::sleep(Duration::from_millis(ms)),
                    Action::Throw(details) => {
                        engine.on_engine(move |engine| {
                            engine.reply(
                                id,
                                Ok(json!({"result": {"type": "undefined"}, "exceptionDetails": details})),
                            );
                        });
                        return;
                    }
                    Action::Hang => {
                        engine.inner().hanging = Some((id, context));
                        return;
                    }
                }
            }
            engine.on_engine(move |engine| {
                engine.reply(id, Ok(json!({"result": {"type": "undefined"}})));
            });
        });
    }

    // ------------------------------------------------------------ tabs

    fn tab_command(
        self: &Arc<Self>,
        id: RequestId,
        target_id: &str,
        session: Option<&str>,
        method: &str,
        params: &Value,
    ) {
        let (known, custom) = {
            let inner = self.inner();
            let known = inner.tabs.iter().any(|tab| tab["targetId"] == target_id);
            let custom = inner
                .tab_handler
                .as_ref()
                .and_then(|handler| handler(target_id, session, method, params));
            (known, custom)
        };
        if !known {
            self.reply(id, Err(EngineError::new(super::engine::ERROR_NO_ENDPOINT)));
            return;
        }
        if let Some(result) = custom {
            self.reply(id, result);
            return;
        }
        let expression = params["expression"].as_str().unwrap_or_default();
        let result = match method {
            "Page.getFrameTree" => {
                let inner = self.inner();
                let found = inner.tabs.iter().find(|tab| tab["targetId"] == target_id);
                let url = found.map(|tab| tab["url"].clone()).unwrap_or_default();
                let security_origin = url
                    .as_str()
                    .and_then(|u| url::Url::parse(u).ok())
                    .filter(|u| matches!(u.scheme(), "http" | "https") && u.origin().is_tuple())
                    .map(|u| u.origin().ascii_serialization())
                    .unwrap_or_default();
                let loader = found
                    .and_then(|tab| tab["loaderId"].as_str())
                    .unwrap_or("L1");
                Ok(json!({"frameTree": {"frame": {
                    "id": format!("F-{target_id}"), "loaderId": loader, "url": url,
                    "securityOrigin": security_origin,
                }}}))
            }
            "Page.createIsolatedWorld" => {
                let mut inner = self.inner();
                inner.next_world += 1;
                Ok(json!({"executionContextId": inner.next_world}))
            }
            "Runtime.evaluate" if expression == PAGE_HELPER_JS => Self::string_result("installed"),
            "Runtime.evaluate" if expression.starts_with("[window.innerWidth") => {
                Ok(json!({"result": {"type": "object", "value": [1280, 800]}}))
            }
            "Runtime.evaluate" => Ok(json!({"result": {"type": "number", "value": 42}})),
            "Runtime.callFunctionOn" => {
                let name = params["arguments"][0]["value"]
                    .as_str()
                    .unwrap_or("evaluate");
                Self::string_result(json!({"ok": true, "v": {"fn": name}}).to_string())
            }
            "Page.navigate" => {
                let url = params["url"].as_str().unwrap_or_default().to_owned();
                let watched = {
                    let mut inner = self.inner();
                    inner.next_attached_epoch += 1;
                    let epoch = inner.next_attached_epoch;
                    if let Some(tab) = inner
                        .tabs
                        .iter_mut()
                        .find(|tab| tab["targetId"] == target_id)
                    {
                        tab["url"] = json!(url);
                        tab["loaderId"] = json!(format!("L-{url}"));
                        if tab.get("attachedEpoch").is_some() {
                            tab["attachedEpoch"] = json!(epoch);
                        }
                    }
                    inner
                        .watches
                        .get(target_id)
                        .is_some_and(|watch| watch.events)
                };
                // The new document is reported before the command is answered.
                if watched {
                    self.emit_now(EngineEvent::Cdp {
                        endpoint: Endpoint::Tab(target_id.to_owned()),
                        session: None,
                        method: "Page.frameNavigated".into(),
                        params: json!({"frame": {
                            "id": format!("F-{target_id}"), "loaderId": format!("L-{url}"), "url": url,
                        }}),
                    });
                }
                Ok(json!({"frameId": format!("F-{target_id}"), "loaderId": format!("L-{url}")}))
            }
            "Page.getNavigationHistory" => Ok(json!({"currentIndex": 1, "entries": [
                {"id": 1, "url": "https://first.example/"},
                {"id": 2, "url": "https://second.example/"},
            ]})),
            "Page.getLayoutMetrics" => {
                Ok(json!({"cssContentSize": {"x": 0, "y": 0, "width": 1280, "height": 30_000}}))
            }
            "Page.captureScreenshot" => {
                use base64::Engine as _;
                Ok(json!({"data": base64::engine::general_purpose::STANDARD.encode(PNG)}))
            }
            _ => Ok(json!({})),
        };
        self.reply(id, result);
    }
}

impl BrowserEngine for Arc<FakeEngine> {
    fn attach(&self, sink: Arc<dyn EngineSink>) {
        *self.sink.lock().unwrap() = Some(sink);
    }

    fn create_context(&self, id: RequestId, context: &str) {
        let context = context.to_owned();
        self.on_engine(move |engine| {
            let failed = {
                let mut inner = engine.inner();
                inner.calls.push(format!("create_context {context}"));
                if inner.context_failures > 0 {
                    inner.context_failures -= 1;
                    true
                } else {
                    inner.contexts.push(context);
                    false
                }
            };
            engine.reply(
                id,
                if failed {
                    Err(EngineError::new("the hidden browser was not created"))
                } else {
                    Ok(json!({}))
                },
            );
        });
    }

    fn close_context(&self, context: &str) {
        let context = context.to_owned();
        self.on_engine(move |engine| {
            let mut inner = engine.inner();
            inner.calls.push(format!("close_context {context}"));
            inner.contexts.retain(|known| *known != context);
        });
    }

    fn send(
        &self,
        id: RequestId,
        endpoint: &Endpoint,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) {
        let sent = Sent {
            endpoint: endpoint.clone(),
            session: session.map(str::to_owned),
            method: method.to_owned(),
            params,
        };
        self.on_engine(move |engine| {
            engine.inner().sent.push(sent.clone());
            match &sent.endpoint {
                Endpoint::Context(context) => {
                    engine.context_command(id, context, &sent.method, &sent.params)
                }
                Endpoint::Tab(target_id) => engine.tab_command(
                    id,
                    target_id,
                    sent.session.as_deref(),
                    &sent.method,
                    &sent.params,
                ),
            }
        });
    }

    fn print_pdf(&self, id: RequestId, _: &str, _: Value, _: Arc<super::engine::PdfOutput>) {
        self.on_engine(move |engine| engine.emit_now(EngineEvent::Reply {
            id, result: Err(super::engine::EngineError::new("PDF printing unavailable in fake engine")),
        }));
    }

    fn list_tabs(&self, id: RequestId) {
        self.on_engine(move |engine| {
            let tabs = {
                let mut inner = engine.inner();
                inner.calls.push("list_tabs".into());
                inner.tabs.clone()
            };
            engine.reply(id, Ok(json!({"tabs": tabs})));
        });
    }

    fn read_attached_tab(
        &self,
        id: RequestId,
        target_id: &str,
        url: &str,
        epoch: Option<u64>,
        read: AttachedTabRead,
        cancel: &CancelToken,
    ) {
        let (target_id, url) = (target_id.to_owned(), url.to_owned());
        let cancel = cancel.clone();
        self.on_engine(move |engine| {
            if cancel.is_cancelled() {
                engine.reply(id, Err(EngineError::new(ERROR_UNAVAILABLE)));
                return;
            }
            let tab = {
                let mut inner = engine.inner();
                inner.calls.push(format!("read_attached_tab {target_id}"));
                inner.tabs.iter().find(|tab| tab["targetId"] == target_id).cloned()
            };
            let Some(tab) = tab else {
                engine.reply(id, Err(EngineError::new(ERROR_NO_ENDPOINT)));
                return;
            };
            let current = tab["attachedEpoch"].as_u64();
            let current_url = tab["url"].as_str().and_then(crate::agent_url_policy::normalized_url);
            if current_url.as_deref() != Some(url.as_str())
                || current.is_none_or(|current| current == 0 || epoch.is_some_and(|wanted| current != wanted))
            {
                engine.reply(id, Err(EngineError::new(ERROR_STALE_ATTACHED_TAB)));
                return;
            }
            if tab["loading"] == true {
                engine.reply(id, Err(EngineError::new(ERROR_ATTACHED_TAB_LOADING)));
                return;
            }
            match read {
                AttachedTabRead::Metadata => {
                    engine.reply(id, Ok(json!({"epoch": current, "title": tab["title"]})));
                }
                AttachedTabRead::Snapshot(command) => {
                    let (method, params) = command.into_command();
                    engine.inner().sent.push(Sent {
                        endpoint: Endpoint::Tab(target_id.clone()),
                        session: None,
                        method: method.to_owned(),
                        params: params.clone(),
                    });
                    engine.tab_command(id, &target_id, None, method, &params);
                }
            }
        });
    }

    fn open_tab(&self, id: RequestId, anchor: Option<&str>) {
        let anchor = anchor.map(str::to_owned);
        self.on_engine(move |engine| {
            let tab = {
                let mut inner = engine.inner();
                loop {
                    inner.next_tab += 1;
                    let candidate = format!("T{}", inner.next_tab);
                    if !inner.tabs.iter().any(|tab| tab["targetId"] == candidate) {
                        break;
                    }
                }
                inner
                    .calls
                    .push(format!("open_tab {}", anchor.as_deref().unwrap_or("-")));
                let tab = json!({
                    "targetId": format!("T{}", inner.next_tab), "url": "about:blank",
                    "title": "", "active": false, "windowId": 1,
                });
                inner.tabs.push(tab.clone());
                tab
            };
            engine.reply(id, Ok(json!({"tab": tab})));
        });
    }

    fn close_tab(&self, target_id: &str) {
        let target_id = target_id.to_owned();
        self.on_engine(move |engine| {
            let existed = {
                let mut inner = engine.inner();
                inner.calls.push(format!("close_tab {target_id}"));
                let before = inner.tabs.len();
                inner
                    .tabs
                    .retain(|tab| tab["targetId"] != target_id.as_str());
                inner.tabs.len() != before
            };
            if existed {
                engine.emit_now(EngineEvent::TabClosed { target_id });
            }
        });
    }

    fn watch_tab(&self, target_id: &str, watch: Watch) {
        let target_id = target_id.to_owned();
        self.on_engine(move |engine| {
            engine.inner().watches.insert(target_id, watch);
        });
    }

    fn decide_download(&self, _: &str, _: u64, _: u32, _: Option<super::download::DownloadFile>) {}

    fn group_tab(&self, id: RequestId, target_id: &str) {
        let target_id = target_id.to_owned();
        self.on_engine(move |engine| {
            let error = {
                let mut inner = engine.inner();
                inner.calls.push(format!("group_tab {target_id}"));
                inner.group_error.clone()
            };
            engine.reply(
                id,
                match error {
                    Some(message) => Err(EngineError::new(message)),
                    None => Ok(json!({})),
                },
            );
        });
    }
}

impl FakeEngine {
    /// The user closes a tab.
    pub(crate) fn user_closes(self: &Arc<Self>, target_id: &str) {
        let target_id = target_id.to_owned();
        self.on_engine(move |engine| {
            engine
                .inner()
                .tabs
                .retain(|tab| tab["targetId"] != target_id.as_str());
            engine.emit_now(EngineEvent::TabClosed { target_id });
        });
    }

    /// A tab opens a popup.
    pub(crate) fn popup(self: &Arc<Self>, opener: &str, target_id: &str, url: &str) {
        let tab = json!({
            "targetId": target_id, "url": url, "title": "Popup", "active": false, "windowId": 1,
        });
        let opener = opener.to_owned();
        self.on_engine(move |engine| {
            engine.inner().tabs.push(tab.clone());
            engine.emit_now(EngineEvent::Popup { opener, tab });
        });
    }

    /// A CDP event of a tab.
    pub(crate) fn tab_event(self: &Arc<Self>, target_id: &str, method: &str, params: Value) {
        self.emit(EngineEvent::Cdp {
            endpoint: Endpoint::Tab(target_id.to_owned()),
            session: None,
            method: method.to_owned(),
            params,
        });
    }
}
