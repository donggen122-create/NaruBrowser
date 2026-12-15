//! Unit tests of the browser host with the fake engine
//! (docs/CEF_R3_REPL.md, 8).

use super::engine::{Endpoint, EngineEvent};
use super::fake::{Action, FakeEngine, PNG};
use super::output::{images_omitted, DISPLAY_INVALID, OUTPUT_TRUNCATED};
use super::state::CONTEXT_RESTARTED;
use super::{
    BrowserHost, BrowserOptions, MessageTab, ReplEnv, SessionNotifier, StoredTabs, TabScope,
    TabStore, MODULES_UNAVAILABLE, NO_BROWSER, TAB_LIFECYCLE,
};
use crate::agent_rt::clock::CancelReason;
use crate::agent_rt::gate::testing::AnsweringGate;
use crate::agent_rt::permission::{BrowserAction, PermissionRules, Rule};
use crate::agent_rt::session::{PermissionMode, TabOwnership, TabRecord, TabSource};
use crate::agent_rt::tools::testing::{text_of, Bench};
use crate::agent_rt::tools::{ToolOutput, OPERATION_ABORTED};
use crate::agent_rt::transcript::ContentPart;
use base64::Engine as _;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SITE: &str = "https://shop.example/cart";

#[derive(Default)]
struct Notes {
    running: AtomicBool,
    seen: Mutex<Vec<(String, String, String)>>,
}

impl SessionNotifier for Notes {
    fn active_tab_closed(&self, session_id: &str, tab: &TabRecord) {
        if !self.running.load(Ordering::Acquire) {
            return;
        }
        self.seen.lock().unwrap().push((
            session_id.to_owned(),
            TAB_LIFECYCLE.to_owned(),
            format!(
                "The active browser tab for this session just closed. Closed tab: {} ({})",
                tab.title, tab.url
            ),
        ));
    }
}

fn options() -> BrowserOptions {
    BrowserOptions {
        run_timeout: Duration::from_secs(10),
        terminate_wait: Duration::from_millis(150),
        command_timeout: Duration::from_secs(3),
        context_timeout: Duration::from_secs(3),
        popup_grace: Duration::from_millis(400),
        inject_retries: 10,
        inject_retry_delay: Duration::from_millis(1),
        group_timeout: Duration::from_millis(500),
    }
}

struct World {
    bench: Bench,
    engine: Arc<FakeEngine>,
    host: Arc<BrowserHost>,
    notes: Arc<Notes>,
}

impl World {
    fn new() -> Self {
        Self::with(options())
    }

    fn with(options: BrowserOptions) -> Self {
        let engine = FakeEngine::new();
        let world = Self::on(Bench::new(), Arc::clone(&engine), options);
        world.engine.settle();
        world
    }

    /// A host for these folders and this engine: with the folders of an
    /// earlier world it is the same session after a restart of the runtime.
    fn on(bench: Bench, engine: Arc<FakeEngine>, options: BrowserOptions) -> Self {
        let host = BrowserHost::new(options);
        host.attach_engine(Arc::new(Arc::clone(&engine)));
        let notes = Arc::new(Notes::default());
        host.set_notifier(notes.clone());
        Self {
            bench,
            engine,
            host,
            notes,
        }
    }

    fn run(&self, code: &str) -> ToolOutput {
        self.run_with_tabs(code, &self.bench.tabs)
    }

    fn run_with_tabs(&self, code: &str, tabs: &dyn TabStore) -> ToolOutput {
        let env = ReplEnv {
            session_id: "s",
            session_dir: &self.bench.session,
            cwd: &self.bench.cwd,
            gate: self.bench.gate.as_ref(),
            cancel: &self.bench.cancel,
            ids: &self.bench.ids,
            tabs,
        };
        let output = self.host.run_repl(&env, code);
        self.engine.settle();
        output
    }

    /// Runs a script as the code of one run.
    fn play(&self, actions: Vec<Action>) -> ToolOutput {
        self.engine.script(actions);
        self.run("/* scripted */")
    }

    /// The answers of the host to the calls of the scripts so far.
    fn results(&self) -> Vec<Value> {
        self.engine.results()
    }

    fn last(&self) -> Value {
        self.results().pop().expect("a call was answered")
    }

    fn stored(&self) -> super::StoredTabs {
        self.bench.tabs.load()
    }

    /// Opens a tab at `url`; its target id.
    fn open(&self, url: &str) -> String {
        let output = self.play(vec![Action::Call(
            "tabs.open",
            json!({"url": url, "anchor": null}),
        )]);
        assert!(!output.is_error, "{}", text_of(&output));
        let reply = self.last();
        assert_eq!(reply["ok"], true, "{reply}");
        reply["v"]["tab"]["targetId"].as_str().unwrap().to_owned()
    }
}

struct ScopedTabs<'a> {
    store: &'a dyn TabStore,
    scope: TabScope,
}

impl TabStore for ScopedTabs<'_> {
    fn load(&self) -> StoredTabs {
        self.store.load()
    }

    fn save(&self, tabs: &StoredTabs) -> Result<(), String> {
        self.store.save(tabs)
    }

    fn scope(&self) -> TabScope {
        self.scope.clone()
    }
}

fn error_of(reply: &Value) -> (String, String) {
    assert_eq!(reply["ok"], false, "{reply}");
    (
        reply["e"]["name"].as_str().unwrap().to_owned(),
        reply["e"]["message"].as_str().unwrap().to_owned(),
    )
}

fn out(pieces: &[&str]) -> Action {
    Action::Notify("out", json!({"parts": pieces}))
}

fn png_base64() -> String {
    base64::engine::general_purpose::STANDARD.encode(PNG)
}

// ---------------------------------------------------------------- the run

#[test]
fn a_run_begins_evaluates_and_ends_and_returns_what_was_printed() {
    let world = World::new();
    world.engine.set_end_url(SITE);
    world.engine.hold_output("held back until the end");
    let output = world.play(vec![out(&["first", "second line"]), out(&["third"])]);
    assert!(!output.is_error);
    assert_eq!(
        output.content,
        [ContentPart::text(
            "first\nsecond line\nthird\nheld back until the end"
        )]
    );
    assert_eq!(output.details["currentUrl"], SITE);
    assert!(output.details["elapsedMs"].is_u64());

    // The context was made once, the prelude put in, and the code sent with
    // the name stack traces show.
    assert_eq!(world.engine.calls(), ["create_context s"]);
    assert_eq!(
        world.engine.evaluated("s"),
        ["<prelude>", "/* scripted */\n//# sourceURL=repl.js"]
    );
    let context: Vec<String> = world
        .engine
        .sent()
        .iter()
        .filter(|sent| sent.endpoint == Endpoint::Context("s".into()))
        .map(|sent| {
            let expression = sent.params["expression"].as_str().unwrap_or_default();
            match expression.split_once('(') {
                Some((call, _))
                    if expression != super::ops::PRELUDE_JS
                        && call.starts_with("globalThis.__naru") =>
                {
                    call.to_owned()
                }
                _ => sent.method.clone(),
            }
        })
        .collect();
    assert_eq!(
        context,
        [
            "Runtime.enable",
            "Runtime.addBinding",
            "Runtime.evaluate",
            "globalThis.__naruBeginRun",
            "Runtime.evaluate",
            "globalThis.__naruEndRun",
            "Runtime.releaseObjectGroup",
        ]
    );
    let begin = &world.engine.begins()[0];
    assert_eq!(begin["run"], 1);
    assert_eq!(begin["code"], "/* scripted */");
    assert_eq!(begin["tabs"], json!([]));
    assert_eq!(begin["active"], Value::Null);
    assert_eq!(begin["events"], json!([]));
    assert_eq!(world.engine.ends(), [json!({"reason": "done"})]);
    let evaluation = world
        .engine
        .sent()
        .into_iter()
        .find(|sent| sent.params["awaitPromise"] == true)
        .unwrap();
    assert_eq!(evaluation.params["replMode"], true);
    assert_eq!(evaluation.params["returnByValue"], false);

    // The next run uses the same context: no new one, no second prelude.
    let output = world.play(vec![]);
    assert_eq!(output.content, [ContentPart::text("(no output)")]);
    assert_eq!(world.engine.calls(), ["create_context s"]);
    assert_eq!(world.engine.evaluated("s").len(), 3);
    assert_eq!(world.engine.begins()[1]["run"], 2);
}

#[test]
fn modules_and_a_missing_browser_are_refused_before_anything_runs() {
    let world = World::new();
    let output = world.run("const fs = require('fs');");
    assert!(output.is_error);
    assert_eq!(text_of(&output), MODULES_UNAVAILABLE);
    assert_eq!(
        MODULES_UNAVAILABLE,
        "External modules are not available in the REPL."
    );
    assert!(world.engine.calls().is_empty());

    // Without an engine the tool says so.
    let bench = Bench::new();
    let host = BrowserHost::new(options());
    let env = ReplEnv {
        session_id: "s",
        session_dir: &bench.session,
        cwd: &bench.cwd,
        gate: bench.gate.as_ref(),
        cancel: &bench.cancel,
        ids: &bench.ids,
        tabs: &bench.tabs,
    };
    let output = host.run_repl(&env, "console.log(1)");
    assert!(output.is_error);
    assert_eq!(text_of(&output), NO_BROWSER);
}

#[test]
fn a_thrown_error_is_formatted_by_the_prelude_and_keeps_the_output() {
    let world = World::new();
    let output = world.play(vec![
        out(&["before the error"]),
        Action::Throw(json!({"text": "Uncaught", "exception": {
            "type": "object", "className": "TypeError", "objectId": "obj-1",
            "description": "TypeError: boom\n    at repl.js:2:9",
        }})),
    ]);
    assert!(output.is_error);
    assert_eq!(
        output.content,
        [
            ContentPart::text("Error: TypeError: boom\n    at repl.js:2:9"),
            ContentPart::text("before the error"),
        ]
    );
    // The thrown object itself was handed to the prelude.
    let formatted = world
        .engine
        .sent()
        .into_iter()
        .find(|sent| sent.method == "Runtime.callFunctionOn")
        .unwrap();
    assert_eq!(formatted.params["objectId"], "obj-1");
    assert_eq!(
        formatted.params["functionDeclaration"],
        "function(){return globalThis.__naruFormatError(this)}"
    );
    assert_eq!(world.engine.ends(), [json!({"reason": "error"})]);

    // A thrown string has no object: its value is formatted.
    let output = world.play(vec![Action::Throw(
        json!({"text": "Uncaught", "exception": {"type": "string", "value": "plain"}}),
    )]);
    assert_eq!(text_of(&output), "Error: plain");
}

#[test]
fn a_top_level_return_is_run_again_inside_a_function() {
    let world = World::new();
    world.engine.fail_illegal_return();
    let output = world.play(vec![out(&["ran"])]);
    assert!(!output.is_error, "{}", text_of(&output));
    assert_eq!(text_of(&output), "ran");
    let evaluated = world.engine.evaluated("s");
    assert_eq!(
        evaluated[1..],
        [
            "/* scripted */\n//# sourceURL=repl.js",
            "await (async () => {\n/* scripted */\n})()\n//# sourceURL=repl.js"
        ]
    );
    // One begin and one end for both tries.
    assert_eq!(world.engine.begins().len(), 1);
    assert_eq!(world.engine.ends().len(), 1);
}

#[test]
fn code_that_does_not_end_is_stopped_at_the_limit() {
    let world = World::with(BrowserOptions {
        run_timeout: Duration::from_millis(200),
        ..options()
    });
    let code = format!("console.log('start'); {}", "x".repeat(200));
    world
        .engine
        .script(vec![out(&["printed before"]), Action::Hang]);
    let output = world.run(&code);
    assert!(output.is_error);
    let quoted: String = code.chars().take(120).collect();
    assert_eq!(
        output.content,
        [
            ContentPart::text(format!(
                "Error: TimeoutError: The code did not finish within 0 seconds and was stopped.\n\
                 [timed out while running: {quoted}...]"
            )),
            ContentPart::text("printed before"),
        ]
    );
    let methods: Vec<String> = world
        .engine
        .sent()
        .iter()
        .map(|sent| sent.method.clone())
        .collect();
    assert!(methods.contains(&"Runtime.terminateExecution".to_owned()));
    assert_eq!(world.engine.ends(), [json!({"reason": "timeout"})]);
    // The context lives on: the next run needs no new one and is told
    // nothing about a restart.
    let output = world.play(vec![out(&["again"])]);
    assert_eq!(text_of(&output), "again");
    assert_eq!(world.engine.calls(), ["create_context s"]);
    assert_eq!(world.engine.begins()[1]["events"], json!([]));

    // An evaluation that answers once it is stopped (a busy loop) is not
    // waited for any longer than that.
    world.engine.answer_after_terminate();
    world.engine.script(vec![Action::Hang]);
    let started = std::time::Instant::now();
    let output = world.run("for (;;) {}");
    assert!(output.is_error);
    assert!(started.elapsed() < Duration::from_millis(200 + 140));
    assert!(text_of(&output).ends_with("[timed out while running: for (;;) {}...]"));
}

#[test]
fn a_context_that_cannot_be_stopped_is_replaced_and_the_model_is_told() {
    let world = World::with(BrowserOptions {
        run_timeout: Duration::from_millis(150),
        ..options()
    });
    world.engine.hang_terminate(true);
    let output = world.play(vec![Action::Hang]);
    assert!(output.is_error);
    assert!(text_of(&output).starts_with("Error: TimeoutError:"));
    // Nothing ended in the prelude; the context was closed instead.
    assert!(world.engine.ends().is_empty());
    assert_eq!(
        world.engine.calls(),
        ["create_context s", "close_context s"]
    );

    world.engine.hang_terminate(false);
    let output = world.play(vec![out(&["fresh"])]);
    assert_eq!(text_of(&output), "fresh");
    assert_eq!(
        world.engine.calls(),
        ["create_context s", "close_context s", "create_context s"]
    );
    assert_eq!(
        world.engine.begins()[1]["events"],
        json!([{"type": "line", "text": CONTEXT_RESTARTED}])
    );
    assert_eq!(
        CONTEXT_RESTARTED,
        "[system] The REPL context was restarted; variables from earlier calls are gone."
    );
    // Told once.
    world.play(vec![]);
    assert_eq!(world.engine.begins()[2]["events"], json!([]));
}

#[test]
fn a_lost_context_ends_the_run_and_the_next_run_makes_a_new_one() {
    let world = World::new();
    let output = world.play(vec![
        out(&["one"]),
        Action::Engine(Box::new(|engine| {
            engine.emit(EngineEvent::ContextGone {
                context: "s".into(),
            })
        })),
        Action::Sleep(2_000),
    ]);
    assert!(output.is_error);
    assert!(text_of(&output).starts_with("Error: The REPL context was lost while the code ran"));
    assert!(text_of(&output).ends_with("one"));
    let output = world.play(vec![out(&["two"])]);
    assert_eq!(text_of(&output), "two");
    assert_eq!(
        world.engine.calls(),
        ["create_context s", "create_context s"]
    );
    assert_eq!(
        world.engine.begins().last().unwrap()["events"][0]["text"],
        CONTEXT_RESTARTED
    );

    // The document of the context was replaced while nothing ran: the
    // prelude goes in again and the model is told.
    world.engine.emit(EngineEvent::Cdp {
        endpoint: Endpoint::Context("s".into()),
        session: None,
        method: "Runtime.executionContextsCleared".into(),
        params: json!({}),
    });
    world.engine.settle();
    world.play(vec![]);
    assert_eq!(world.engine.calls().len(), 2);
    let preludes = world
        .engine
        .evaluated("s")
        .iter()
        .filter(|expression| *expression == "<prelude>")
        .count();
    assert_eq!(preludes, 3);
    assert_eq!(
        world.engine.begins().last().unwrap()["events"][0]["text"],
        CONTEXT_RESTARTED
    );

    // A context that cannot be made is an error of the tool, and the next
    // call tries again.
    let world = World::new();
    world.engine.fail_contexts(1);
    let output = world.run("1 + 1");
    assert!(output.is_error);
    assert!(text_of(&output).starts_with("The REPL context could not be started:"));
    let output = world.play(vec![out(&["works"])]);
    assert_eq!(text_of(&output), "works");
}

#[test]
fn a_stopped_run_ends_as_aborted() {
    let world = World::new();
    let cancel = world.bench.cancel.clone();
    let output = world.play(vec![
        out(&["working"]),
        Action::Engine(Box::new(move |_| cancel.cancel(CancelReason::Interrupt))),
        Action::Hang,
    ]);
    assert!(output.is_error);
    assert_eq!(
        output.content,
        [
            ContentPart::text(OPERATION_ABORTED),
            ContentPart::text("working")
        ]
    );
    assert_eq!(world.engine.ends(), [json!({"reason": "error"})]);
}

// ---------------------------------------------------------------- output

#[test]
fn output_and_images_are_cut_to_the_limits_of_the_context() {
    let world = World::new();
    let big = "가".repeat(12_000);
    let output = world.play(vec![out(&[&big]), out(&["tail that does not fit"])]);
    let text = text_of(&output);
    assert!(text.ends_with(&format!("\n{OUTPUT_TRUNCATED}")));
    assert_eq!(
        OUTPUT_TRUNCATED,
        "... [REPL output truncated for context. Save to a file if you need the full output.]"
    );
    assert!(!text.contains("tail that does not fit"));
    assert!(text.len() <= 32_768 + 1 + OUTPUT_TRUNCATED.len());

    // Six images: the newest four go to the model, each after its line.
    let image = json!({"data": png_base64(), "format": "png"});
    let output = world.play(
        (0..6)
            .map(|_| Action::Call("display", image.clone()))
            .collect(),
    );
    let images: Vec<&str> = output
        .content
        .iter()
        .filter_map(|part| match part {
            ContentPart::Image { path, mime_type } => {
                assert_eq!(mime_type, "image/png");
                Some(path.as_str())
            }
            ContentPart::Text { .. } => None,
        })
        .collect();
    assert_eq!(
        images,
        [
            "tmp/repl-display-id3.png",
            "tmp/repl-display-id4.png",
            "tmp/repl-display-id5.png",
            "tmp/repl-display-id6.png"
        ]
    );
    assert_eq!(
        output.content[0],
        ContentPart::text(
            "Displayed image saved to: tmp/repl-display-id1.png [png]\n\
             Displayed image saved to: tmp/repl-display-id2.png [png]\n\
             Displayed image saved to: tmp/repl-display-id3.png [png]"
        )
    );
    assert_eq!(
        output.content.last().unwrap(),
        &ContentPart::text(images_omitted(2))
    );
    assert_eq!(
        images_omitted(2),
        "[2 older or oversized image(s) omitted from model context.]"
    );
    // Every image was saved, also the ones the model does not get.
    for number in 1..=6 {
        let saved = world
            .bench
            .session
            .join("tmp")
            .join(format!("repl-display-id{number}.png"));
        assert_eq!(std::fs::read(saved).unwrap(), PNG);
    }
    assert_eq!(
        world.results()[0]["v"],
        json!({"path": "tmp/repl-display-id1.png", "format": "png"})
    );
}

#[test]
fn display_checks_what_the_bytes_are() {
    let world = World::new();
    let jpeg = base64::engine::general_purpose::STANDARD.encode([0xFF, 0xD8, 0xFF, 0xE0, 1, 2]);
    world.play(vec![
        // What the message calls the format does not matter.
        Action::Call("display", json!({"data": jpeg, "format": "png"})),
        Action::Call(
            "display",
            json!({"data": "bm90IGFuIGltYWdl", "format": "png"}),
        ),
        Action::Call("display", json!({"data": "not base64!", "format": "png"})),
        Action::Call("display", json!({"format": "png"})),
    ]);
    let results = world.results();
    assert_eq!(
        results[0]["v"],
        json!({"path": "tmp/repl-display-id1.jpg", "format": "jpeg"})
    );
    for reply in &results[1..] {
        assert_eq!(error_of(reply), ("Error".into(), DISPLAY_INVALID.into()));
    }
    assert_eq!(
        DISPLAY_INVALID,
        "invalid image input: display() expects raw base64, a data URL, or image bytes (jpeg, \
         png, gif or webp)."
    );
}

#[test]
fn display_scales_an_image_a_model_would_not_take() {
    use crate::file_attach::samples;
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let world = World::new();
    let small = samples::jpeg(2_000, 1_500);
    let made = json!({"width": 2000, "height": 1500, "originalWidth": 4000,
        "originalHeight": 3000, "data": encode(&small)})
    .to_string();
    world.engine.on_context(move |context, method, params| {
        // The context of the scaler; the one of the session plays the
        // model's code.
        if !context.starts_with("naru-image-scaler-") || method != "Runtime.evaluate" {
            return None;
        }
        let expression = params["expression"].as_str().unwrap_or_default();
        let value = if expression.starts_with("globalThis.__naruScale.run(") {
            made.as_str()
        } else {
            "ok"
        };
        Some(Ok(json!({"result": {"type": "string", "value": value}})))
    });
    let output = world.play(vec![
        // Wider and higher than a model takes.
        Action::Call(
            "display",
            json!({"data": encode(&samples::png(4_000, 3_000)), "format": "png"}),
        ),
        // One a model takes as it is.
        Action::Call(
            "display",
            json!({"data": encode(&samples::png(1_000, 800)), "format": "png"}),
        ),
    ]);
    let results = world.results();
    assert_eq!(
        results[0]["v"],
        json!({"path": "tmp/repl-display-id1.jpg", "format": "jpeg"})
    );
    assert_eq!(
        results[1]["v"],
        json!({"path": "tmp/repl-display-id2.png", "format": "png"})
    );
    let saved = |name: &str| std::fs::read(world.bench.session.join("tmp").join(name)).unwrap();
    assert_eq!(saved("repl-display-id1.jpg"), small);
    assert_eq!(saved("repl-display-id2.png"), samples::png(1_000, 800));
    assert!(
        text_of(&output).starts_with("Displayed image saved to: tmp/repl-display-id1.jpg [jpeg]\n")
    );
    // One context for the one image that was scaled, closed after it.
    let scaler: Vec<String> = world
        .engine
        .calls()
        .into_iter()
        .filter(|call| call.contains("naru-image-scaler-"))
        .collect();
    assert_eq!(scaler.len(), 2, "{scaler:?}");
    assert!(scaler[0].starts_with("create_context ") && scaler[1].starts_with("close_context "));
}

// ---------------------------------------------------------------- operations and permissions

#[test]
fn fs_readdir_lists_sorted_names_of_session_folders_only() {
    let world = World::new();
    let session = &world.bench.session;
    std::fs::create_dir_all(session.join("attachments/sub")).unwrap();
    let staging = "tmp/download-00000000000000000000000000000001";
    std::fs::create_dir_all(session.join(staging)).unwrap();
    std::fs::create_dir_all(session.join("artifacts")).unwrap();
    std::fs::write(session.join("artifacts/download-example.txt"), "done").unwrap();
    std::fs::write(session.join("attachments/b.txt"), "b").unwrap();
    std::fs::write(session.join("attachments/a.txt"), "a").unwrap();
    std::fs::write(session.join("tmp/note.txt"), "n").unwrap();
    world.play(vec![
        Action::Call("fs.readdir", json!({"path": "attachments"})),
        Action::Call("fs.readdir", json!({"path": "tmp"})),
        Action::Call("fs.readdir", json!({"path": "attachments/sub"})),
        Action::Call("fs.readdir", json!({"path": "artifacts"})),
        Action::Call("fs.readdir", json!({"path": staging})),
        Action::Call("fs.readdir", json!({"path": "attachments/../tmp"})),
        Action::Call("fs.readdir", json!({"path": "attachments/a.txt"})),
        Action::Call("fs.readdir", json!({"path": ""})),
        Action::Call("fs.readdir", json!({"path": "."})),
        Action::Call("fs.readdir", json!({})),
    ]);
    let results = world.results();
    assert_eq!(results[0]["v"], json!(["a.txt", "b.txt", "sub"]));
    assert_eq!(results[1]["v"], json!(["note.txt"]));
    assert_eq!(results[2]["v"], json!([]));
    assert_eq!(results[3]["v"], json!(["download-example.txt"]));
    for reply in &results[4..] {
        assert_eq!(error_of(reply).0, "TypeError");
    }
}

#[test]
fn operations_are_taken_from_the_table_and_tabs_from_the_session() {
    let world = World::new();
    world
        .engine
        .add_tab("U1", "https://user.example/", "User tab", true);
    world.play(vec![
        Action::Call("fs.unknown", json!({"path": "x"})),
        Action::Call(
            "helper",
            json!({"t": "U1", "f": "", "fn": "snapshot", "args": []}),
        ),
        Action::Call("page.navigate", json!({"t": "nope", "url": SITE})),
        Action::Call("page.console", json!({})),
        // A notification is not answered, a request with the name of one is refused.
        Action::Call("out", json!({"parts": ["as a request"]})),
        Action::Notify("tabs.list", json!({})),
        Action::Call("tabs.list", json!({})),
    ]);
    let results = world.results();
    assert_eq!(
        error_of(&results[0]),
        ("Error".into(), "Unknown operation: fs.unknown".into())
    );
    // A tab of the user that was never attached is not a tab of the session.
    assert_eq!(
        error_of(&results[1]),
        (
            "Error".into(),
            "Tab U1 is not tracked in this session.".into()
        )
    );
    assert_eq!(
        error_of(&results[2]).1,
        "Tab nope is not tracked in this session."
    );
    assert_eq!(
        error_of(&results[3]).1,
        "Tab  is not tracked in this session."
    );
    assert_eq!(error_of(&results[4]).1, "Unknown operation: out");
    assert_eq!(results[5]["v"][0]["targetId"], "U1");
    assert_eq!(results.len(), 6);
    assert!(world.engine.tab_methods("U1").is_empty());
}

#[test]
fn helper_functions_are_the_ones_of_the_table_and_judged_by_their_class() {
    let mut world = World::new();
    let tab = world.open(SITE);
    world.play(vec![
        Action::Call(
            "helper",
            json!({"t": tab, "f": "", "fn": "pageState", "args": []}),
        ),
        Action::Call("helper", json!({"t": tab, "fn": "evaluate", "args": []})),
        Action::Call("helper", json!({"t": tab, "fn": "elementFor", "args": []})),
        Action::Call("helper", json!({"t": tab, "fn": "constructor", "args": []})),
        Action::Call("helper", json!({"t": tab, "f": "../x", "fn": "pageState"})),
        Action::Call("helper", json!({"t": tab, "fn": "pageState", "args": "no"})),
    ]);
    let results = world.results();
    // The answer of the page helper is passed on as it is.
    assert_eq!(
        results[1]["v"],
        json!({"ok": true, "v": {"fn": "pageState"}})
    );
    for (reply, name) in results[2..5]
        .iter()
        .zip(["evaluate", "elementFor", "constructor"])
    {
        assert_eq!(
            error_of(reply).1,
            format!("Unknown page helper function: {name}")
        );
    }
    assert_eq!(error_of(&results[5]).0, "TypeError");
    assert_eq!(error_of(&results[6]).0, "TypeError");

    // With a rule against reading this site, a read helper is refused and
    // one without a class still runs; a modify helper is judged as modify.
    world.bench.set_permission(
        PermissionMode::Guard,
        PermissionRules {
            deny: vec![Rule::Browser {
                action: Some(BrowserAction::Read),
                url: Some("https://shop.example/*".into()),
            }],
            ask: vec![Rule::Browser {
                action: Some(BrowserAction::Modify),
                url: Some("https://shop.example/*".into()),
            }],
            ..PermissionRules::default()
        },
    );
    let before = world.results().len();
    world.play(vec![
        Action::Call("helper", json!({"t": tab, "fn": "snapshot", "args": [{}]})),
        Action::Call("helper", json!({"t": tab, "fn": "content"})),
        Action::Call("helper", json!({"t": tab, "fn": "count", "args": [[]]})),
        Action::Call(
            "helper",
            json!({"t": tab, "fn": "actionable", "args": [[], {}]}),
        ),
        Action::Call(
            "page.screenshot",
            json!({"t": tab, "type": "png", "fullPage": false}),
        ),
        Action::Call("input.text", json!({"t": tab, "text": "x"})),
        Action::Call("page.evaluate", json!({"t": tab, "f": "", "expr": "1"})),
    ]);
    let results = world.results().split_off(before);
    let read = format!("Permission denied: browser read on {SITE} is blocked by rule");
    // Nobody watches this run: a question is a refusal by policy.
    let modify = format!("Permission denied: browser modify on {SITE} is blocked by policy");
    assert_eq!(
        error_of(&results[0]),
        ("PermissionDeniedError".into(), read.clone())
    );
    assert_eq!(error_of(&results[1]).1, read);
    assert_eq!(results[2]["ok"], true);
    assert_eq!(
        error_of(&results[3]),
        ("PermissionDeniedError".into(), modify.clone())
    );
    assert_eq!(error_of(&results[4]).1, read);
    assert_eq!(error_of(&results[5]).1, modify);
    assert_eq!(error_of(&results[6]).1, modify);
    // Nothing of the refused operations reached the tab.
    let methods = world.engine.tab_methods(&tab);
    assert!(!methods.contains(&"Page.captureScreenshot".to_owned()));
    assert!(!methods.contains(&"Input.insertText".to_owned()));
}

#[test]
fn the_page_helper_is_put_in_again_when_the_document_changed() {
    let world = World::new();
    let tab = world.open(SITE);
    // The first three calls of the helper find their context gone.
    let failures = Arc::new(Mutex::new(3));
    let counter = Arc::clone(&failures);
    world.engine.on_tab(move |_, _, method, _| {
        let mut left = counter.lock().unwrap();
        (method == "Runtime.callFunctionOn" && *left > 0).then(|| {
            *left -= 1;
            Err(super::engine::EngineError {
                code: -32000,
                message: "Cannot find context with specified id".into(),
            })
        })
    });
    world.play(vec![Action::Call(
        "helper",
        json!({"t": tab, "f": "", "fn": "pageState", "args": []}),
    )]);
    assert_eq!(world.last()["ok"], true, "{}", world.last());
    let worlds = world.engine.tab_params(&tab, "Page.createIsolatedWorld");
    assert_eq!(worlds.len(), 4);
    assert_eq!(
        worlds[0],
        json!({"frameId": format!("F-{tab}"), "worldName": "naru-agent"})
    );

    // Ten tries, then the error is the answer.
    *failures.lock().unwrap() = 1_000;
    world.play(vec![Action::Call(
        "helper",
        json!({"t": tab, "f": "", "fn": "pageState", "args": []}),
    )]);
    assert_eq!(
        error_of(&world.last()).1,
        "Cannot find context with specified id"
    );
    assert_eq!(*failures.lock().unwrap(), 1_000 - 10);
    // A frame nobody numbered is not known.
    *failures.lock().unwrap() = 0;
    world.play(vec![Action::Call(
        "helper",
        json!({"t": tab, "f": "f9", "fn": "pageState", "args": []}),
    )]);
    assert_eq!(
        error_of(&world.last()).1,
        "Frame f9 is not known. Take a new snapshot."
    );
}

// ---------------------------------------------------------------- addresses

#[test]
fn addresses_of_the_browser_itself_are_refused() {
    let world = World::new();
    let tab = world.open(SITE);
    world.play(vec![
        Action::Call(
            "tabs.open",
            json!({"url": "https://naru-api.localhost/v1/state"}),
        ),
        Action::Call("tabs.open", json!({"url": "chrome://settings/"})),
        Action::Call(
            "page.navigate",
            json!({"t": tab, "url": "chrome-extension://abc/newtab.html"}),
        ),
        Action::Call(
            "page.navigate",
            json!({"t": tab, "url": "http://127.0.0.1:21421/mcp/oauth/callback?code=1"}),
        ),
        Action::Call(
            "page.navigate",
            json!({"t": tab, "url": "file:///C:/Windows/win.ini"}),
        ),
    ]);
    let refused = |url: &str| {
        (
            "Error".to_owned(),
            format!("Navigation to {url} is not allowed in Naru."),
        )
    };
    let results = world.results().split_off(1);
    assert_eq!(
        error_of(&results[0]),
        refused("https://naru-api.localhost/v1/state")
    );
    assert_eq!(error_of(&results[1]), refused("chrome://settings/"));
    assert_eq!(
        error_of(&results[2]),
        refused("chrome-extension://abc/newtab.html")
    );
    assert_eq!(
        error_of(&results[3]),
        refused("http://127.0.0.1:21421/mcp/oauth/callback?code=1")
    );
    assert_eq!(error_of(&results[4]), refused("file:///C:/Windows/win.ini"));
    // Nothing was opened and nothing navigated.
    assert_eq!(world.engine.open_tabs(), std::slice::from_ref(&tab));
    assert_eq!(world.engine.tab_params(&tab, "Page.navigate").len(), 1);

    // A navigation the page itself starts is cancelled by the guard of the
    // engine: the model reads about it, at once while its code runs.
    world.play(vec![
        Action::Engine(Box::new({
            let tab = tab.clone();
            move |engine| {
                engine.emit(EngineEvent::NavigationBlocked {
                    target_id: tab,
                    url: "https://naru-api.localhost/x".into(),
                })
            }
        })),
        Action::Sleep(50),
    ]);
    assert_eq!(
        world.engine.events().last().unwrap(),
        &json!({"type": "line", "text": "[system] Navigation to https://naru-api.localhost/x is not allowed in Naru."})
    );

    // A redirect of `goto` into a refused address: the navigation fails
    // with the refusal, not with the network error the page reports.
    let blocked_tab = tab.clone();
    let engine = Arc::downgrade(&world.engine);
    world.engine.on_tab(move |target, _, method, _| {
        (method == "Page.navigate").then(|| {
            if let Some(engine) = engine.upgrade() {
                engine.emit(EngineEvent::NavigationBlocked {
                    target_id: target.to_owned(),
                    url: "http://localhost:1/auth/callback".into(),
                });
                // The guard reports before the command is answered.
                std::thread::sleep(Duration::from_millis(30));
            }
            Ok(json!({"frameId": "F", "errorText": "net::ERR_ABORTED"}))
        })
    });
    world.play(vec![Action::Call(
        "page.navigate",
        json!({"t": blocked_tab, "url": "https://redirect.example/"}),
    )]);
    let reply = world.last();
    // The fake answers the command on the thread that reports the block,
    // so the block may be seen only after the answer: both are refusals.
    if reply["ok"] == false {
        assert_eq!(
            error_of(&reply).1,
            "Navigation to http://localhost:1/auth/callback is not allowed in Naru."
        );
    } else {
        assert_eq!(reply["v"], json!({"errorText": "net::ERR_ABORTED"}));
    }
}

#[test]
fn navigation_reports_the_committed_address_and_refreshes_the_focus() {
    let world = World::new();
    let tab = world.open(SITE);
    // Opening: emulation on, then the navigation, then off and on again.
    let focus: Vec<Value> = world
        .engine
        .tab_params(&tab, "Emulation.setFocusEmulationEnabled")
        .iter()
        .map(|params| params["enabled"].clone())
        .collect();
    // On for the run, off and on after the navigation, off when the run ends.
    assert_eq!(
        focus,
        [json!(true), json!(false), json!(true), json!(false)]
    );
    assert!(!world
        .engine
        .tab_methods(&tab)
        .contains(&"Page.bringToFront".to_owned()));

    world.play(vec![
        Action::Call(
            "page.navigate",
            json!({"t": tab, "url": "https://shop.example/next", "timeout": 5000}),
        ),
        Action::Call("input.text", json!({"t": tab, "text": "hello"})),
        Action::Call("page.history", json!({"t": tab, "delta": -1})),
        Action::Call("page.history", json!({"t": tab, "delta": 1})),
        Action::Call("page.history", json!({"t": tab, "delta": 2})),
        Action::Call("page.reload", json!({"t": tab})),
    ]);
    let results = world.results().split_off(1);
    assert_eq!(results[0]["v"], json!({"url": "https://shop.example/next"}));
    assert_eq!(results[1]["v"], json!({}));
    // The fake history has two entries and stands on the second.
    assert_eq!(results[2]["v"], json!({"url": "https://first.example/"}));
    assert_eq!(results[3]["v"], json!({"none": true}));
    assert_eq!(error_of(&results[4]).0, "TypeError");
    assert_eq!(results[5]["v"], json!({"url": "https://shop.example/next"}));
    assert_eq!(
        world.engine.tab_params(&tab, "Page.navigateToHistoryEntry"),
        [json!({"entryId": 1})]
    );
    // The table follows the address the tab reported.
    world.play(vec![]);
    assert_eq!(world.stored().tabs[0].url, "https://shop.example/next");
    assert_eq!(
        world.engine.begins().last().unwrap()["tabs"][0]["url"],
        "https://shop.example/next"
    );
}

// ---------------------------------------------------------------- the tab table

#[test]
fn opened_tabs_are_owned_and_attached_tabs_are_borrowed() {
    let world = World::new();
    world
        .engine
        .add_tab("U1", "https://user.example/", "User tab", true);
    world
        .engine
        .add_tab("U2", "chrome://settings/", "Settings", false);
    let tab = world.open(SITE);
    assert_eq!(tab, "T1");
    let opened = world.last();
    assert_eq!(
        opened["v"]["tab"],
        json!({"targetId": "T1", "url": SITE, "title": "", "ownership": "owned",
            "source": "open_tab", "viewport": {"width": 1280, "height": 800}})
    );
    assert!(opened["v"].get("warning").is_none());
    assert_eq!(
        world.engine.calls(),
        ["create_context s", "open_tab -", "group_tab T1"]
    );
    // A tab of the agent is watched and guarded from the start.
    let watch = world.engine.watch("T1");
    assert!(watch.events && watch.guard);

    world.play(vec![
        Action::Call("tabs.attachActive", json!({})),
        Action::Call("tabs.attach", json!({"targetId": "missing"})),
        Action::Call("tabs.attach", json!({"targetId": "U2"})),
        Action::Call(
            "tabs.open",
            json!({"url": "https://second.example/", "anchor": "U1"}),
        ),
        Action::Notify("tab.activate", json!({"t": "U1"})),
    ]);
    let results = world.results().split_off(1);
    assert_eq!(
        results[0]["v"]["tab"],
        json!({"targetId": "U1", "url": "https://user.example/", "title": "User tab",
            "ownership": "borrowed", "source": "attachment", "viewport": {"width": 1280, "height": 800}})
    );
    assert_eq!(
        error_of(&results[1]).1,
        "Tab missing belongs to a different browser profile."
    );
    assert!(error_of(&results[2]).1.contains("cannot be attached"));
    assert_eq!(results[3]["v"]["tab"]["targetId"], "T2");
    // The new tab was opened next to the tab the prelude named.
    assert!(world.engine.calls().contains(&"open_tab U1".to_owned()));

    // The table is stored with the session.
    let stored = world.stored();
    let rows: Vec<(&str, TabOwnership, TabSource)> = stored
        .tabs
        .iter()
        .map(|tab| (tab.target_id.as_str(), tab.ownership, tab.source))
        .collect();
    assert_eq!(
        rows,
        [
            ("T1", TabOwnership::Owned, TabSource::OpenTab),
            ("U1", TabOwnership::Borrowed, TabSource::Attachment),
            ("T2", TabOwnership::Owned, TabSource::OpenTab),
        ]
    );
    assert_eq!(stored.active.as_deref(), Some("U1"));
    // A borrowed tab is guarded only while the agent works.
    assert!(world.engine.watch("U1").events && !world.engine.watch("U1").guard);

    // closeTab: a tab of the agent is closed, a tab of the user is let go.
    world.play(vec![
        Action::Call("tabs.close", json!({"t": "T2"})),
        Action::Call("tabs.close", json!({"t": "U1"})),
        Action::Call("tabs.close", json!({"t": "U1"})),
        Action::Sleep(50),
    ]);
    let results = world.results();
    let closed = &results[results.len() - 3..];
    assert_eq!(closed[0]["v"], json!({"detached": false}));
    assert_eq!(closed[1]["v"], json!({"detached": true}));
    assert_eq!(
        error_of(&closed[2]).1,
        "Tab U1 is not tracked in this session."
    );
    assert_eq!(world.engine.open_tabs(), ["U1", "U2", "T1"]);
    assert!(!world.engine.watch("U1").events);
    // Closing its own tab is nothing the model has to be told about.
    assert!(world
        .engine
        .events()
        .iter()
        .all(|event| event["type"] != "tab.closed"));
    assert_eq!(world.stored().tabs.len(), 1);
    assert_eq!(world.stored().active.as_deref(), Some("T1"));
}

#[test]
fn explicit_tab_scope_filters_repl_tab_access_and_events_but_keeps_the_ui_picker() {
    let world = World::new();
    world
        .engine
        .add_tab("U1", "https://past.example/", "Past", true);
    world
        .engine
        .add_tab("U2", "https://selected.example/", "Selected", false);
    world
        .engine
        .add_tab("U3", "https://unrelated.example/", "Unrelated", false);
    let owned = world.open(SITE);
    world.play(vec![Action::Call("tabs.attachActive", json!({}))]);
    let stored = world.host.attach_message_tabs(
        "s",
        world.stored(),
        &[message_tab("U2", "https://selected.example/")],
    );
    world.bench.tabs.save(&stored).unwrap();
    world.engine.emit(EngineEvent::TabTitle {
        target_id: "U1".into(),
        title: "Private".into(),
    });
    world.engine.settle();

    let scoped = ScopedTabs {
        store: &world.bench.tabs,
        scope: TabScope::Attached(["U2".to_owned()].into()),
    };
    let before = world.results().len();
    world.engine.script(vec![
        Action::Call("tabs.list", json!({})),
        Action::Call("tabs.attach", json!({"targetId": "U1"})),
        Action::Call("tabs.attach", json!({"targetId": "missing"})),
        Action::Call("tabs.attachActive", json!({})),
        Action::Notify("tab.activate", json!({"t": "U1"})),
        Action::Call("page.evaluate", json!({"t": "U1", "expr": "location.href"})),
        Action::Call("page.fileChooser", json!({"t": "U1", "on": true})),
        Action::Call("tabs.attach", json!({"targetId": "U2"})),
    ]);
    let output = world.run_with_tabs("/* scoped */", &scoped);
    assert!(!output.is_error, "{}", text_of(&output));
    let results = world.results();
    let replies = &results[before..];
    assert_eq!(replies[0]["v"][0]["targetId"], "U2");
    assert_eq!(replies[0]["v"][1]["targetId"], owned);
    assert_eq!(replies[0]["v"].as_array().unwrap().len(), 2);
    assert_eq!(error_of(&replies[1]), error_of(&replies[2]));
    assert_eq!(
        error_of(&replies[3]).1,
        "No active browser tab is available to attach."
    );
    for denied in &replies[4..6] {
        assert_eq!(error_of(denied).1, "Tab U1 is not tracked in this session.");
    }
    assert_eq!(replies[6]["v"]["tab"]["targetId"], "U2");
    let begin = world.engine.begins().pop().unwrap();
    assert_eq!(begin["active"], Value::Null);
    assert_eq!(begin["tabs"].as_array().unwrap().len(), 2);
    assert!(!begin.to_string().contains("past.example"));
    assert!(!begin.to_string().contains("Private"));
    assert!(world.engine.calls().contains(&"close_context s".to_owned()));

    // Out-of-scope updates and borrowed popups cannot enter the next call.
    world
        .engine
        .popup("U1", "P1", "https://hidden-popup.example/");
    world
        .engine
        .popup("U2", "P2", "https://borrowed-popup.example/");
    world.engine.tab_event(
        "U1",
        "Page.javascriptDialogOpening",
        json!({"message": "private dialog"}),
    );
    world.engine.settle();
    world.run_with_tabs("/* next scoped call */", &scoped);
    let begin = world.engine.begins().pop().unwrap().to_string();
    for hidden in [
        "hidden-popup.example",
        "borrowed-popup.example",
        "private dialog",
    ] {
        assert!(!begin.contains(hidden), "{begin}");
    }
    assert_eq!(ids_of(&world.stored()), [owned.as_str(), "U1", "U2"]);
    let picker = world.host.open_tabs().unwrap();
    assert!(picker.iter().any(|tab| tab.target_id == "U3"));
}

#[test]
fn a_tab_that_went_to_a_page_of_the_browser_is_not_worked_on() {
    let world = World::new();
    world
        .engine
        .add_tab("U1", "https://user.example/", "User tab", true);
    world.play(vec![Action::Call("tabs.attach", json!({"targetId": "U1"}))]);
    assert_eq!(world.last()["ok"], true);
    let goes_to = |url: &str, loader: &str| {
        world.engine.tab_event(
            "U1",
            "Page.frameNavigated",
            json!({"frame": {"id": "F-U1", "loaderId": loader, "url": url}}),
        );
        world.engine.settle();
    };
    let typed = || world.engine.tab_params("U1", "Input.insertText").len();

    // While the agent works the engine is told so (what the tab opens then
    // must not come to the front); afterwards the tab is the user's again.
    let during = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&during);
    world.play(vec![Action::Engine(Box::new(move |engine| {
        *seen.lock().unwrap() = Some(engine.watch("U1"));
    }))]);
    let during = during.lock().unwrap().expect("the script ran");
    assert!(during.events && during.guard && during.working);
    let idle = world.engine.watch("U1");
    assert!(idle.events && !idle.guard && !idle.working);

    // The user takes the borrowed tab to the settings while the agent is
    // idle: no guard of the engine watches the tab then.
    goes_to("chrome://settings/", "L2");
    world.play(vec![
        Action::Call("input.text", json!({"t": "U1", "text": "x"})),
        Action::Call("page.reload", json!({"t": "U1"})),
        Action::Call("page.screenshot", json!({"t": "U1"})),
    ]);
    let results = world.results();
    for reply in &results[results.len() - 3..] {
        assert_eq!(
            error_of(reply),
            (
                "Error".to_owned(),
                "Tab U1 shows a page of the browser itself. The agent does not work on such a \
                 page."
                    .to_owned()
            )
        );
    }
    assert_eq!(typed(), 0);
    assert!(world.engine.tab_params("U1", "Page.reload").is_empty());

    // The same for a screen of Naru and for a callback of a sign-in.
    for url in [
        "https://naru-api.localhost/v1/state",
        "http://127.0.0.1:21421/mcp/oauth/callback?code=1",
        "file:///C:/Windows/win.ini",
    ] {
        goes_to(url, "L3");
        world.play(vec![Action::Call(
            "input.text",
            json!({"t": "U1", "text": "x"}),
        )]);
        assert!(
            error_of(&world.last())
                .1
                .contains("page of the browser itself"),
            "{url}"
        );
    }
    assert_eq!(typed(), 0);

    // The page of a failed load and the blank document are left alone, and
    // back on a web page the tab is worked on again.
    for (count, url) in [
        "chrome-error://chromewebdata/",
        "about:blank",
        "https://user.example/next",
    ]
    .into_iter()
    .enumerate()
    {
        goes_to(url, "L4");
        world.play(vec![Action::Call(
            "input.text",
            json!({"t": "U1", "text": "x"}),
        )]);
        assert_eq!(world.last()["ok"], true, "{url}");
        assert_eq!(typed(), count + 1, "{url}");
    }
}

#[test]
fn the_tab_table_comes_back_after_a_restart_without_the_tabs_that_are_gone() {
    let world = World::new();
    world
        .engine
        .add_tab("U1", "https://user.example/", "User tab", true);
    let first = world.open(SITE);
    let second = world.open("https://second.example/");
    world.play(vec![
        Action::Call("tabs.attach", json!({"targetId": "U1"})),
        Action::Call(
            "snap.swap",
            json!({"t": first, "key": "i", "url": SITE, "tree": "- button \"Buy\" [ref=e1]"}),
        ),
        Action::Notify("tab.activate", json!({"t": first})),
    ]);
    assert_eq!(world.last()["v"], Value::Null);
    assert_eq!(world.stored().tabs.len(), 3);

    // The runtime starts again; one tab was closed in the meantime.
    let World { bench, engine, .. } = world;
    engine.user_closes(&second);
    engine.settle();
    let world = World::on(bench, engine, options());
    world.play(vec![Action::Call(
        "snap.swap",
        json!({"t": first, "key": "i", "url": SITE, "tree": "- button \"Pay\" [ref=e1]"}),
    )]);
    let begin = world.engine.begins().pop().unwrap();
    let tabs: Vec<(&str, &str)> = begin["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tab| {
            (
                tab["targetId"].as_str().unwrap(),
                tab["ownership"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(tabs, [(first.as_str(), "owned"), ("U1", "borrowed")]);
    assert_eq!(begin["active"], first.as_str());
    // The snapshot the next one is compared with was kept.
    assert_eq!(
        world.last()["v"],
        json!({"key": "i", "url": SITE, "tree": "- button \"Buy\" [ref=e1]"})
    );
    assert_eq!(world.stored().tabs.len(), 2);
    assert_eq!(
        world.stored().tabs[0].last_snapshot.as_ref().unwrap().tree,
        "- button \"Pay\" [ref=e1]"
    );
    // What the prelude says is `page` is the active tab of the session.
    world.engine.set_page(Some("U1"));
    world.play(vec![]);
    assert_eq!(world.stored().active.as_deref(), Some("U1"));
}

#[test]
fn a_tab_that_fails_while_it_is_opened_is_closed_again() {
    let world = World::new();
    world.engine.fail_group("the extension did not answer");
    world.engine.on_tab(|_, _, method, params| {
        (method == "Page.navigate" && params["url"] == "https://down.example/")
            .then(|| Ok(json!({"frameId": "F", "errorText": "net::ERR_NAME_NOT_RESOLVED"})))
    });
    world.play(vec![
        Action::Call("tabs.open", json!({"url": "https://down.example/"})),
        Action::Call("tabs.open", json!({"url": SITE})),
        Action::Sleep(50),
    ]);
    let results = world.results();
    assert_eq!(
        error_of(&results[0]).1,
        "openTab: net::ERR_NAME_NOT_RESOLVED at https://down.example/"
    );
    // The tab group is a nicety: without it the tab opens with a warning.
    assert_eq!(
        results[1]["v"]["warning"],
        "The new tab could not be put into the agent tab group: the extension did not answer"
    );
    assert_eq!(world.engine.open_tabs(), ["T2"]);
    assert!(world.engine.calls().contains(&"close_tab T1".to_owned()));
    assert_eq!(world.stored().tabs.len(), 1);
}

// ---------------------------------------------------------------- screenshots and input

#[test]
fn a_screenshot_is_saved_only_inside_the_session_folder() {
    let mut world = World::new();
    let tab = world.open(SITE);
    let outside = world.bench.cwd.join("shot.png");
    let shot = |extra: Value| {
        let mut arguments = json!({"t": tab, "type": "png", "fullPage": false});
        arguments
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        Action::Call("page.screenshot", arguments)
    };
    let output = world.play(vec![
        shot(json!({})),
        shot(json!({"path": "tmp/shots/one.png"})),
        shot(json!({"path": "artifacts/result.png"})),
        shot(json!({"path": "shot.png"})),
        shot(json!({"path": outside.to_string_lossy()})),
        shot(json!({"path": "tmp/../../escape.png"})),
        shot(json!({"type": "bmp"})),
        shot(json!({"fullPage": true, "type": "jpeg", "quality": 60})),
        shot(json!({"clip": {"x": 1, "y": 2, "width": 30, "height": 40}})),
    ]);
    assert_eq!(
        output.details["filesChanged"],
        json!(["artifacts/result.png"])
    );
    let results = world.results().split_off(1);
    assert_eq!(
        results[0]["v"],
        json!({"data": png_base64(), "mime": "image/png"})
    );
    let saved = world
        .bench
        .session
        .join("tmp")
        .join("shots")
        .join("one.png");
    assert_eq!(results[1]["v"]["path"], saved.to_string_lossy().as_ref());
    assert_eq!(std::fs::read(&saved).unwrap(), PNG);
    assert!(world
        .bench
        .session
        .join("artifacts")
        .join("result.png")
        .is_file());
    for reply in &results[3..5] {
        assert!(
            error_of(reply).1.contains("is outside the session folder"),
            "{reply}"
        );
    }
    assert!(error_of(&results[5])
        .1
        .contains("escapes the session directory"));
    assert!(!outside.exists());
    assert_eq!(error_of(&results[6]).0, "TypeError");
    let captures = world.engine.tab_params(&tab, "Page.captureScreenshot");
    assert_eq!(captures[0], json!({"format": "png"}));
    // The whole page, as far as one texture reaches.
    assert_eq!(
        captures[captures.len() - 2],
        json!({"format": "jpeg", "quality": 60, "captureBeyondViewport": true,
            "clip": {"x": 0, "y": 0, "width": 1280.0, "height": 16_384.0, "scale": 1}})
    );
    assert_eq!(
        captures[captures.len() - 1]["clip"],
        json!({"x": 1.0, "y": 2.0, "width": 30.0, "height": 40.0, "scale": 1})
    );

    // A session that may not write files takes screenshots but saves none.
    world
        .bench
        .set_permission(PermissionMode::ReadOnly, PermissionRules::default());
    world.play(vec![shot(json!({})), shot(json!({"path": "tmp/two.png"}))]);
    let results = world.results();
    assert_eq!(results[results.len() - 2]["ok"], true);
    let (name, message) = error_of(&results[results.len() - 1]);
    assert_eq!(name, "PermissionDeniedError");
    assert!(
        message.starts_with("Permission denied: write access to "),
        "{message}"
    );
    assert!(message.ends_with("is blocked by mode"), "{message}");
    assert!(!world.bench.session.join("tmp").join("two.png").exists());

    // The files the runtime keeps a session in are not a place for a
    // screenshot, whatever the mode: the path goes through the same check
    // as the file tools.
    world
        .bench
        .set_permission(PermissionMode::FullAccess, PermissionRules::default());
    let state = world.bench.session.join("session.json");
    std::fs::write(&state, b"{\"kept\":true}").unwrap();
    let transcript = world.bench.session.join("messages.jsonl");
    world.play(vec![
        shot(json!({"path": state.to_string_lossy()})),
        shot(json!({"path": transcript.to_string_lossy()})),
        shot(json!({"path": "tmp/three.png"})),
    ]);
    let results = world.results();
    for (reply, path) in results[results.len() - 3..]
        .iter()
        .zip([&state, &transcript])
    {
        assert_eq!(
            error_of(reply),
            (
                "PermissionDeniedError".to_owned(),
                format!(
                    "Permission denied: write access to {} is blocked by policy",
                    path.display()
                )
            )
        );
    }
    assert_eq!(results[results.len() - 1]["ok"], true);
    assert_eq!(std::fs::read(&state).unwrap(), b"{\"kept\":true}");
    assert!(!transcript.exists());
    assert!(world.bench.session.join("tmp").join("three.png").is_file());
}

#[test]
fn input_is_sent_as_cdp_events_at_page_coordinates() {
    let world = World::new();
    let tab = world.open(SITE);
    world.play(vec![
        Action::Call("input.mouse", json!({"t": tab, "f": "", "type": "click", "x": 10.5, "y": 20,
            "button": "left", "clickCount": 2, "modifiers": 8, "delay": 0})),
        Action::Call("input.mouse", json!({"t": tab, "type": "wheel", "x": 1, "y": 2, "deltaX": 0, "deltaY": 120})),
        Action::Call("input.mouse", json!({"t": tab, "type": "smash", "x": 1, "y": 2})),
        Action::Call("input.mouse", json!({"t": tab, "type": "click", "x": "left", "y": 2})),
        Action::Call("input.keys", json!({"t": tab, "delay": 0, "seq": [
            {"type": "keyDown", "key": "a", "code": "KeyA", "vk": 65, "modifiers": 0, "text": "a"},
            {"type": "keyUp", "key": "a", "code": "KeyA", "vk": 65, "modifiers": 0},
        ]})),
        Action::Call("input.keys", json!({"t": tab, "seq": [{"type": "keyPress", "key": "a", "code": "KeyA"}]})),
        Action::Call("input.tap", json!({"t": tab, "f": "", "x": 5, "y": 6, "modifiers": 0})),
    ]);
    let results = world.results().split_off(1);
    assert_eq!(results[0]["v"], json!({}));
    let mouse = world.engine.tab_params(&tab, "Input.dispatchMouseEvent");
    let kinds: Vec<(&str, Value)> = mouse
        .iter()
        .map(|event| (event["type"].as_str().unwrap(), event["clickCount"].clone()))
        .collect();
    assert_eq!(
        kinds,
        [
            ("mouseMoved", Value::Null),
            ("mousePressed", json!(1)),
            ("mouseReleased", json!(1)),
            ("mousePressed", json!(2)),
            ("mouseReleased", json!(2)),
            ("mouseWheel", Value::Null),
        ]
    );
    assert_eq!(mouse[1]["x"], 10.5);
    assert_eq!(mouse[1]["modifiers"], 8);
    assert_eq!(mouse[5]["deltaY"], 120.0);
    assert_eq!(error_of(&results[2]).0, "TypeError");
    assert_eq!(error_of(&results[3]).0, "TypeError");
    let keys = world.engine.tab_params(&tab, "Input.dispatchKeyEvent");
    assert_eq!(keys.len(), 2);
    assert_eq!(
        keys[0],
        json!({"type": "keyDown", "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65,
            "nativeVirtualKeyCode": 65, "modifiers": 0, "location": 0, "text": "a", "unmodifiedText": "a"})
    );
    assert_eq!(error_of(&results[5]).0, "TypeError");
    let touches = world.engine.tab_params(&tab, "Input.dispatchTouchEvent");
    assert_eq!(touches[0]["touchPoints"], json!([{"x": 5.0, "y": 6.0}]));
    assert_eq!(touches[1]["type"], "touchEnd");
}

#[test]
fn page_scripts_run_through_one_operation() {
    let world = World::new();
    let tab = world.open(SITE);
    world.engine.on_tab(|_, _, method, params| {
        let expression = params["expression"].as_str().unwrap_or_default();
        (method == "Runtime.evaluate" && expression == "boom()").then(|| {
            Ok(
                json!({"result": {"type": "undefined"}, "exceptionDetails": {"exception": {
                "description": "ReferenceError: boom is not defined\n    at <anonymous>:1:1"}}}),
            )
        })
    });
    world.play(vec![
        Action::Call("page.evaluate", json!({"t": tab, "f": "", "fn": "(a) => a.n + 1", "arg": {"n": 1}, "world": "main", "userGesture": true})),
        Action::Call("page.evaluate", json!({"t": tab, "f": "", "expr": "document.title", "world": "isolated"})),
        Action::Call("page.evaluate", json!({"t": tab, "f": "", "expr": "boom()"})),
        Action::Call("page.evaluate", json!({"t": tab, "f": "", "chain": [{"k": "css", "s": "li"}], "fn": "el => el.id", "all": true})),
        Action::Call("page.evaluate", json!({"t": tab, "f": "", "expr": "1", "world": "other"})),
    ]);
    let results = world.results().split_off(1);
    assert_eq!(results[0]["v"], json!({"v": 42}));
    assert_eq!(results[1]["v"], json!({"v": 42}));
    assert_eq!(
        error_of(&results[2]).1,
        "Evaluation failed: ReferenceError: boom is not defined"
    );
    assert_eq!(
        results[3]["v"],
        json!({"ok": true, "v": {"fn": "evaluate"}})
    );
    assert_eq!(error_of(&results[4]).0, "TypeError");
    let evaluations: Vec<Value> = world
        .engine
        .tab_params(&tab, "Runtime.evaluate")
        .into_iter()
        .filter(|params| params["awaitPromise"] == true)
        .collect();
    assert_eq!(evaluations[0]["expression"], "((a) => a.n + 1)({\"n\":1})");
    assert_eq!(evaluations[0]["userGesture"], true);
    assert!(evaluations[0].get("contextId").is_none());
    assert!(evaluations[1]["contextId"].is_i64());
    let calls = world.engine.tab_params(&tab, "Runtime.callFunctionOn");
    assert_eq!(
        calls.last().unwrap()["functionDeclaration"],
        "function(chain, arg){return globalThis.__naruHelper.evaluateAll(chain, (el => el.id), arg)}"
    );
}

// ---------------------------------------------------------------- events

#[test]
fn dialogs_are_accepted_at_once_and_told_to_the_model() {
    let world = World::new();
    let tab = world.open(SITE);
    // While nothing runs: accepted, and kept for the next run.
    world.engine.tab_event(
        &tab,
        "Page.javascriptDialogOpening",
        json!({"type": "prompt", "message": "Your name?", "defaultPrompt": "nobody", "url": SITE}),
    );
    world.engine.settle();
    assert_eq!(
        world.engine.tab_params(&tab, "Page.handleJavaScriptDialog"),
        [json!({"accept": true, "promptText": "nobody"})]
    );
    let dialogs = |world: &World| -> Vec<Value> {
        world
            .engine
            .events()
            .into_iter()
            .filter(|event| event["type"] == "dialog")
            .collect()
    };
    assert!(dialogs(&world).is_empty());
    // While code runs: accepted and handed to the prelude directly.
    let during = tab.clone();
    world.play(vec![
        Action::Engine(Box::new(move |engine| {
            engine.tab_event(
                &during,
                "Page.javascriptDialogOpening",
                json!({"type": "confirm", "message": "Delete?", "defaultPrompt": ""}),
            )
        })),
        Action::Sleep(50),
    ]);
    assert_eq!(
        world.engine.begins().last().unwrap()["events"],
        json!([{"type": "dialog", "targetId": tab, "kind": "prompt", "message": "Your name?", "defaultValue": "nobody"}])
    );
    assert_eq!(
        dialogs(&world),
        [json!({"type": "dialog", "targetId": tab, "kind": "confirm", "message": "Delete?"})]
    );
    assert_eq!(
        world
            .engine
            .tab_params(&tab, "Page.handleJavaScriptDialog")
            .len(),
        2
    );
    // Console messages of the page are kept for `page.console`.
    world.engine.tab_event(
        &tab,
        "Runtime.consoleAPICalled",
        json!({"type": "warning", "timestamp": 12.5, "args": [{"type": "string", "value": "careful"}, {"type": "number", "value": 3}]}),
    );
    world.engine.settle();
    world.play(vec![
        Action::Call("page.console", json!({"t": tab})),
        Action::Call("page.console", json!({"t": tab, "clear": true})),
        Action::Call("page.console", json!({"t": tab})),
    ]);
    let results = world.results();
    assert_eq!(
        results[results.len() - 3]["v"],
        json!([{"type": "warning", "text": "careful 3", "ts": 12.5}])
    );
    assert_eq!(results[results.len() - 1]["v"], json!([]));
}

#[test]
fn a_popup_of_a_session_tab_joins_the_session_while_the_agent_works() {
    let world = World::new();
    world
        .engine
        .add_tab("U1", "https://user.example/", "User tab", true);
    let tab = world.open(SITE);
    // During a run: attached with the ownership of its opener; `page` stays.
    let opener = tab.clone();
    world.play(vec![
        Action::Call("tabs.attach", json!({"targetId": "U1"})),
        Action::Notify("tab.activate", json!({"t": tab})),
        Action::Engine(Box::new(move |engine| {
            engine.popup(&opener, "P1", "https://shop.example/pay");
            engine.popup("U1", "P2", "https://user.example/help");
            // A popup of the agent that shows nothing is closed.
            engine.popup(&opener, "P3", "about:blank");
            // One to an address the agent may not use is not attached.
            engine.popup("U1", "P4", "https://naru-api.localhost/v1/state");
        })),
        Action::Sleep(80),
    ]);
    let popups: Vec<Value> = world
        .engine
        .events()
        .into_iter()
        .filter(|event| event["type"] == "popup")
        .collect();
    assert_eq!(popups.len(), 2);
    assert_eq!(popups[0]["opener"], tab.as_str());
    assert_eq!(popups[0]["tab"]["ownership"], "owned");
    assert_eq!(popups[0]["tab"]["source"], "popup");
    assert_eq!(popups[1]["tab"]["ownership"], "borrowed");
    assert!(world.engine.calls().contains(&"close_tab P3".to_owned()));
    let warning = world
        .engine
        .events()
        .into_iter()
        .find(|event| event["type"] == "line")
        .unwrap();
    assert_eq!(
        warning["text"],
        "[warning] Failed to attach popup https://naru-api.localhost/v1/state: Navigation to \
         https://naru-api.localhost/v1/state is not allowed in Naru. Use listBrowserTabs() and \
         attachBrowserTab(targetId) to retry explicitly."
    );
    let stored = world.stored();
    let ids: Vec<&str> = stored
        .tabs
        .iter()
        .map(|tab| tab.target_id.as_str())
        .collect();
    assert_eq!(ids, [tab.as_str(), "U1", "P1", "P2"]);
    assert_eq!(stored.tabs[2].source, TabSource::Popup);
    assert_eq!(stored.active.as_deref(), Some(tab.as_str()));

    // Shortly after the run a popup still joins; it is told with the next run.
    world
        .engine
        .popup(&tab, "P5", "https://shop.example/receipt");
    world.engine.settle();
    // Later it is a tab of the user like any other.
    std::thread::sleep(Duration::from_millis(500));
    world.engine.popup(&tab, "P6", "https://shop.example/late");
    world.engine.settle();
    world.play(vec![]);
    let begin = world.engine.begins().pop().unwrap();
    assert_eq!(begin["events"].as_array().unwrap().len(), 1);
    assert_eq!(begin["events"][0]["tab"]["targetId"], "P5");
    let tabs: Vec<&str> = begin["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tab| tab["targetId"].as_str().unwrap())
        .collect();
    assert_eq!(tabs, [tab.as_str(), "U1", "P1", "P2", "P5"]);
}

#[test]
fn a_tab_closed_from_outside_leaves_the_table_and_the_model_hears_of_the_active_one() {
    let world = World::new();
    let first = world.open(SITE);
    let second = world.open("https://second.example/");
    // Not the active tab, no run of the agent: only the table changes.
    world.engine.user_closes(&first);
    world.engine.settle();
    assert!(world.notes.seen.lock().unwrap().is_empty());
    // The active tab, while the agent is at work between two calls.
    world.notes.running.store(true, Ordering::Release);
    world.engine.tab_event(
        &second,
        "Page.frameNavigated",
        json!({"frame": {"id": "F", "loaderId": "L9", "url": "https://second.example/done"}}),
    );
    world.engine.emit(EngineEvent::TabTitle {
        target_id: second.clone(),
        title: "Done".into(),
    });
    world.engine.user_closes(&second);
    world.engine.settle();
    assert_eq!(
        *world.notes.seen.lock().unwrap(),
        [(
            "s".to_owned(),
            TAB_LIFECYCLE.to_owned(),
            "The active browser tab for this session just closed. Closed tab: Done \
             (https://second.example/done)"
                .to_owned()
        )]
    );
    assert_eq!(TAB_LIFECYCLE, "tab_lifecycle");
    // The next run is told what changed while nothing ran, in its order.
    world.play(vec![]);
    let begin = world.engine.begins().pop().unwrap();
    assert_eq!(begin["tabs"], json!([]));
    assert_eq!(begin["active"], Value::Null);
    let kinds: Vec<&str> = begin["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        ["tab.closed", "tab.updated", "tab.updated", "tab.closed"]
    );
    assert_eq!(begin["events"][3]["targetId"], second.as_str());
    assert!(world.stored().tabs.is_empty());
}

#[test]
fn closing_a_session_closes_its_context_and_the_tabs_the_agent_opened() {
    let world = World::new();
    world
        .engine
        .add_tab("U1", "https://user.example/", "User tab", false);
    let first = world.open(SITE);
    let second = world.open("https://second.example/");
    world.play(vec![Action::Call("tabs.attach", json!({"targetId": "U1"}))]);
    world.host.close_session("s", true);
    // The tabs are closed from a thread of their own.
    for _ in 0..100 {
        if world.engine.open_tabs() == ["U1"] {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(world.engine.open_tabs(), ["U1"]);
    let calls = world.engine.calls();
    assert!(calls.contains(&"close_context s".to_owned()));
    assert!(calls.contains(&format!("close_tab {first}")));
    assert!(calls.contains(&format!("close_tab {second}")));
    // The tab of the user is let go, not closed.
    assert!(!world.engine.watch("U1").events);

    // A session that is closed without being discarded keeps its tabs.
    let world = World::new();
    let tab = world.open(SITE);
    world.host.close_session("s", false);
    std::thread::sleep(Duration::from_millis(150));
    world.engine.settle();
    assert!(world.engine.calls().contains(&"close_context s".to_owned()));
    assert_eq!(world.engine.open_tabs(), [tab]);
    assert!(!world
        .engine
        .calls()
        .iter()
        .any(|call| call.starts_with("close_tab")));

    // Shutting down closes the contexts of every session.
    let world = World::new();
    world.play(vec![]);
    world.host.shutdown();
    world.engine.settle();
    assert_eq!(
        world.engine.calls(),
        ["create_context s", "close_context s"]
    );
}

#[test]
fn a_tab_the_user_looks_at_is_not_closed_with_the_session() {
    let world = World::new();
    let front = world.open(SITE);
    let back = world.open("https://second.example/");
    // The user switched to the first tab of the agent.
    world.engine.user_closes(&front);
    world.engine.settle();
    world.engine.add_tab(&front, SITE, "Cart", true);
    // The stored table still has both tabs: a runtime that starts now
    // reads them back.
    let World { bench, engine, .. } = world;
    assert_eq!(bench.tabs.load().tabs.len(), 2);
    let world = World::on(bench, engine, options());
    world.play(vec![]);
    assert_eq!(
        world.engine.begins().last().unwrap()["tabs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    world.host.close_session("s", true);
    for _ in 0..100 {
        if !world.engine.open_tabs().contains(&back) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(world.engine.open_tabs(), [front]);
}

// ---------------------------------------------------------------- asking the user

/// Rules that ask before anything is changed on the shop and on the pay
/// site, with a user behind the gate who answers from a list.
fn asking(world: &mut World) -> Arc<AnsweringGate> {
    let rules = PermissionRules {
        ask: vec![
            Rule::Browser {
                action: Some(BrowserAction::Modify),
                url: Some("shop.example".into()),
            },
            Rule::Browser {
                action: Some(BrowserAction::Modify),
                url: Some("pay.example".into()),
            },
        ],
        ..PermissionRules::default()
    };
    let gate = Arc::new(AnsweringGate::new(
        world.bench.evaluator(PermissionMode::Guard, rules),
    ));
    world.bench.gate = gate.clone();
    gate
}

#[test]
fn an_operation_the_evaluator_asks_about_waits_for_the_user_while_the_clock_of_the_run_stands_still(
) {
    let mut world = World::with(BrowserOptions {
        run_timeout: Duration::from_millis(600),
        ..options()
    });
    let tab = world.open(SITE);
    let gate = asking(&mut world);
    let typing = || Action::Call("input.text", json!({"t": tab, "text": "x"}));

    // The user takes longer to answer than a run may last: the run goes
    // on all the same, because its clock did not run meanwhile.
    gate.answer(true, Duration::from_millis(900));
    let output = world.play(vec![typing(), out(&["after the answer"])]);
    assert!(!output.is_error, "{}", text_of(&output));
    assert_eq!(text_of(&output), "after the answer");
    assert_eq!(world.last()["ok"], true);
    assert!(output.details["elapsedMs"].as_u64().unwrap() >= 900);
    assert_eq!(
        gate.asked(),
        [json!({"type": "browser", "action": "modify", "url": SITE})]
    );
    assert!(world
        .engine
        .tab_methods(&tab)
        .contains(&"Input.insertText".to_owned()));

    // A refusal reaches the code as an error it can catch; the run goes on.
    let sent = world.engine.tab_methods(&tab).len();
    gate.answer(false, Duration::ZERO);
    let output = world.play(vec![typing(), out(&["after the refusal"])]);
    assert!(!output.is_error);
    assert_eq!(
        error_of(&world.results()[world.results().len() - 1]),
        (
            "PermissionDeniedError".into(),
            format!("Permission denied: browser modify on {SITE} is blocked by user")
        )
    );
    assert_eq!(world.engine.tab_methods(&tab).len(), sent);

    // The time of the answer is added to the limit, not taken from it:
    // code that hangs after the answer is stopped a full limit later.
    gate.answer(true, Duration::from_millis(700));
    let output = world.play(vec![typing(), Action::Hang]);
    assert!(output.is_error);
    assert!(text_of(&output).starts_with("Error: TimeoutError:"));
    assert!(output.details["elapsedMs"].as_u64().unwrap() >= 1_300);
    assert_eq!(gate.asked().len(), 3);

    // With nobody behind the gate the same operation is refused by policy.
    let output = world.play(vec![typing()]);
    assert!(!output.is_error);
    assert_eq!(
        error_of(&world.last()).1,
        format!("Permission denied: browser modify on {SITE} is blocked by policy")
    );
}

#[test]
fn a_popup_the_evaluator_asks_about_is_asked_for_by_the_run_and_refused_without_one() {
    let mut world = World::new();
    let tab = world.open("https://free.example/");
    let gate = asking(&mut world);
    let checkout = "https://pay.example/checkout";
    let refund = "https://pay.example/refund";

    // During a run the user is asked; the tab joins when that is allowed.
    gate.answer(true, Duration::from_millis(50));
    gate.answer(false, Duration::ZERO);
    let opener = tab.clone();
    world.play(vec![
        Action::Engine(Box::new(move |engine| {
            engine.popup(&opener, "P1", "https://pay.example/checkout");
            engine.popup(&opener, "P2", "https://pay.example/refund");
        })),
        Action::Sleep(300),
    ]);
    assert_eq!(
        gate.asked(),
        [
            json!({"type": "browser", "action": "modify", "url": checkout}),
            json!({"type": "browser", "action": "modify", "url": refund}),
        ]
    );
    let events = world.engine.events();
    let popups: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "popup")
        .collect();
    assert_eq!(popups.len(), 1);
    assert_eq!(popups[0]["tab"]["targetId"], "P1");
    assert_eq!(popups[0]["opener"], tab.as_str());
    let warnings: Vec<&str> = events
        .iter()
        .filter(|event| event["type"] == "line")
        .filter_map(|event| event["text"].as_str())
        .collect();
    assert_eq!(
        warnings,
        [format!(
            "[warning] Failed to attach popup {refund}: Permission denied: browser modify on \
             {refund} is blocked by user. Use listBrowserTabs() and attachBrowserTab(targetId) to \
             retry explicitly."
        )]
    );
    let ids: Vec<String> = world
        .stored()
        .tabs
        .iter()
        .map(|tab| tab.target_id.clone())
        .collect();
    assert_eq!(ids, [tab.clone(), "P1".to_owned()]);

    // Right after a run there is no tool call to wait in: the question is
    // a refusal, told with the next run.
    gate.answer(true, Duration::ZERO);
    world.engine.popup(&tab, "P3", "https://pay.example/later");
    world.engine.settle();
    assert_eq!(gate.asked().len(), 2);
    world.play(vec![]);
    let begin = world.engine.begins().pop().unwrap();
    assert_eq!(
        begin["events"][0]["text"],
        "[warning] Failed to attach popup https://pay.example/later: Permission denied: browser \
         modify on https://pay.example/later is blocked by policy. Use listBrowserTabs() and \
         attachBrowserTab(targetId) to retry explicitly."
    );
    assert_eq!(world.stored().tabs.len(), 2);
}

// ---------------------------------------------------------------- tabs of a message

fn message_tab(target_id: &str, url: &str) -> MessageTab {
    MessageTab {
        target_id: target_id.into(),
        url: url.into(),
        title: format!("tab {target_id}"),
    }
}

fn ids_of(tabs: &StoredTabs) -> Vec<&str> {
    tabs.tabs.iter().map(|tab| tab.target_id.as_str()).collect()
}

#[test]
fn a_table_takes_the_tabs_of_a_message_as_borrowed_ones_and_keeps_its_page() {
    let mut table = StoredTabs::default();
    let added = table.attach(&[
        message_tab("U1", SITE),
        message_tab("U2", "https://docs.example/a"),
        // Named twice in one message, and without an id.
        message_tab("U1", "https://other.example/"),
        message_tab("", "https://example.com/"),
    ]);
    assert_eq!(added, ["U1", "U2"]);
    assert_eq!(ids_of(&table), ["U1", "U2"]);
    // The first tab is `page` of a session that had none.
    assert_eq!(table.active.as_deref(), Some("U1"));
    let first = &table.tabs[0];
    assert_eq!(first.url, SITE);
    assert_eq!(first.title, "tab U1");
    assert_eq!(first.ownership, TabOwnership::Borrowed);
    assert_eq!(first.source, TabSource::Attachment);
    assert_eq!(first.last_snapshot, None);
    // A later message: its tab joins, `page` stays, and a tab that is
    // there is left as it is.
    let added = table.attach(&[
        message_tab("U3", "https://third.example/"),
        message_tab("U2", "https://changed.example/"),
    ]);
    assert_eq!(added, ["U3"]);
    assert_eq!(ids_of(&table), ["U1", "U2", "U3"]);
    assert_eq!(table.active.as_deref(), Some("U1"));
    assert_eq!(table.tabs[1].url, "https://docs.example/a");
    // A table whose active tab is gone gets the tab of the message, even
    // when the tab itself was in the table.
    table.active = None;
    assert!(table.attach(&[message_tab("U2", SITE)]).is_empty());
    assert_eq!(table.active.as_deref(), Some("U2"));
    assert!(table.attach(&[]).is_empty());
}

#[test]
fn the_tabs_of_a_message_reach_the_table_the_repl_works_with() {
    let world = World::new();
    world.engine.add_tab("U1", SITE, "Cart", true);
    world
        .engine
        .add_tab("U2", "https://docs.example/a", "Docs", false);

    // Before the first run the table is the one of `session.json`: the
    // host changes that and asks the engine nothing.
    let stored = world.host.attach_message_tabs(
        "s",
        world.stored(),
        &[
            message_tab("U1", "https://shop.example/old"),
            message_tab("GONE", "https://closed.example/"),
        ],
    );
    assert_eq!(ids_of(&stored), ["U1", "GONE"]);
    assert_eq!(stored.active.as_deref(), Some("U1"));
    assert_eq!(stored.tabs[0].ownership, TabOwnership::Borrowed);
    assert_eq!(stored.tabs[0].source, TabSource::Attachment);
    world.bench.tabs.save(&stored).unwrap();
    world.engine.settle();
    assert!(world.engine.calls().is_empty());
    assert!(!world.engine.watch("U1").events);

    // The first run reads it: the tab of the message is `page`, with the
    // address it shows now, and the tab that closed meanwhile is dropped.
    world.play(vec![]);
    let begin = world.engine.begins().pop().unwrap();
    assert_eq!(begin["active"], "U1");
    assert_eq!(
        begin["tabs"],
        json!([{"targetId": "U1", "url": SITE, "title": "Cart", "ownership": "borrowed",
            "source": "attachment", "viewport": {"width": 1440, "height": 900}}])
    );
    assert_eq!(ids_of(&world.stored()), ["U1"]);

    // From then on the table in memory is the table: a tab of a later
    // message is in it for the next run, and `page` stays.
    let stored = world.host.attach_message_tabs(
        "s",
        world.stored(),
        &[
            message_tab("U2", "https://docs.example/a"),
            message_tab("U1", "https://other.example/"),
        ],
    );
    assert_eq!(ids_of(&stored), ["U1", "U2"]);
    assert_eq!(stored.active.as_deref(), Some("U1"));
    assert_eq!(stored.tabs[0].url, SITE);
    world.engine.settle();
    // What the tab reports from now on is followed.
    assert!(world.engine.watch("U2").events);
    world.play(vec![]);
    let begin = world.engine.begins().pop().unwrap();
    assert_eq!(begin["tabs"].as_array().unwrap().len(), 2);
    assert_eq!(begin["tabs"][1]["targetId"], "U2");
    assert_eq!(begin["tabs"][1]["source"], "attachment");
    assert_eq!(begin["active"], "U1");
    assert_eq!(ids_of(&world.stored()), ["U1", "U2"]);

    // The active tab closes while a message that names the other one
    // waits: when that message goes out its tab is in the table again
    // and, the session having no page any more, becomes it.
    world.engine.user_closes("U2");
    world.engine.user_closes("U1");
    world.engine.settle();
    let stored = world.host.attach_message_tabs(
        "s",
        StoredTabs::default(),
        &[message_tab("U2", "https://docs.example/a")],
    );
    assert_eq!(ids_of(&stored), ["U2"]);
    assert_eq!(stored.active.as_deref(), Some("U2"));
    // A message without tabs changes nothing.
    assert_eq!(
        world.host.attach_message_tabs("s", stored.clone(), &[]),
        stored
    );
}

// ---------------------------------------------------------------- file chooser

#[test]
fn file_choosers_are_intercepted_for_one_run_and_take_session_files_once() {
    let world = World::new();
    let tab = world.open(SITE);
    std::fs::write(world.bench.session.join("attachments").join("a.txt"), "a").unwrap();
    // One document, and the file input of the chooser in it.
    world
        .engine
        .on_tab(|target, _, method, params| match method {
            "Page.getFrameTree" => Some(Ok(json!({"frameTree": {"frame": {
                "id": format!("F-{target}"), "loaderId": "L-chooser", "url": SITE,
            }}}))),
            "DOM.resolveNode" if params["backendNodeId"] == 31 => {
                Some(Ok(json!({"object": {"objectId": "input-31"}})))
            }
            "Runtime.callFunctionOn" if params["objectId"] == "input-31" => Some(Ok(
                json!({"result": {"type": "object", "value": [SITE, "https://shop.example"]}}),
            )),
            _ => None,
        });
    let opened = tab.clone();
    let output = world.play(vec![
        Action::Call("page.fileChooser", json!({"t": tab, "on": true})),
        Action::Engine(Box::new(move |engine| {
            engine.tab_event(
                &opened,
                "Page.fileChooserOpened",
                json!({"frameId": format!("F-{opened}"), "mode": "selectSingle", "backendNodeId": 31}),
            )
        })),
        Action::Sleep(50),
        // Two files for a single input: refused, and the chooser stays.
        Action::Call(
            "page.chooserSetFiles",
            json!({"t": tab, "id": 1, "paths": ["attachments/a.txt", "attachments/a.txt"]}),
        ),
        Action::Call(
            "page.chooserSetFiles",
            json!({"t": tab, "id": 1, "paths": ["attachments/a.txt"]}),
        ),
        // Used once.
        Action::Call(
            "page.chooserSetFiles",
            json!({"t": tab, "id": 1, "paths": ["attachments/a.txt"]}),
        ),
    ]);
    assert!(!output.is_error, "{}", text_of(&output));
    let results = world.results();
    let last = &results[results.len() - 4..];
    assert_eq!(last[0]["ok"], true, "{}", last[0]);
    assert!(error_of(&last[1]).1.contains("only one file"));
    assert_eq!(last[2]["ok"], true, "{}", last[2]);
    assert!(error_of(&last[3]).1.contains("no longer available"));
    assert!(world.engine.events().contains(
        &json!({"type": "filechooser", "targetId": tab, "id": 1, "multiple": false, "input": true})
    ));
    let assigned = world.engine.tab_params(&tab, "DOM.setFileInputFiles");
    assert_eq!(assigned.len(), 1);
    assert_eq!(assigned[0]["objectId"], "input-31");
    assert!(assigned[0]["files"][0].as_str().unwrap().ends_with("a.txt"));
    // Switched on for the listener, off when the run ended.
    assert_eq!(
        world
            .engine
            .tab_params(&tab, "Page.setInterceptFileChooserDialog"),
        [json!({"enabled": true}), json!({"enabled": false})]
    );

    // After the run nothing is intercepted, kept or handed to a later run.
    world.engine.tab_event(
        &tab,
        "Page.fileChooserOpened",
        json!({"frameId": format!("F-{tab}"), "mode": "selectSingle", "backendNodeId": 31}),
    );
    world.engine.settle();
    world.play(vec![Action::Call(
        "page.chooserSetFiles",
        json!({"t": tab, "id": 1, "paths": ["attachments/a.txt"]}),
    )]);
    assert!(error_of(&world.last()).1.contains("no longer available"));
    assert_eq!(world.engine.begins().last().unwrap()["events"], json!([]));
    assert_eq!(
        world
            .engine
            .tab_params(&tab, "Page.setInterceptFileChooserDialog")
            .len(),
        2
    );
}
