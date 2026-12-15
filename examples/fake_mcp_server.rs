//! A fake MCP server for the tests of `naru_browser::mcp_client`
//! (docs/CEF_C13R_MCP_ASIDE.md, "시험") and for checking Naru by hand.
//!
//! `fake_mcp_server [mode]` speaks newline-delimited JSON-RPC on its standard
//! input and output. Without a mode it is a well-behaved server with three
//! tools on two pages, of which `echo` and `add` can be called. The other
//! modes misbehave in one way each; see [`main`]. Every instance writes
//! `pid=<id>` to its standard error output, and none lives longer than
//! [`MAX_LIFE`], whatever happens to its parent.
//!
//! `fake_mcp_server tools-rich` is a well-behaved server whose tools answer
//! with everything a tool result can hold (docs/CEF_R6_MCP_TOOLS.md, 5.1):
//!
//! ```text
//! echo {text}          the text
//! add {a, b}           the sum; an error result when they are no numbers
//! image {mimeType?}    one image item (a PNG of one pixel)
//! big {bytes?}         a text of that many bytes (default 100,000)
//! fail                 an error result (`isError`)
//! struct               `structuredContent` and no content
//! resource             a resource link and three embedded resources
//! slow {ms?, ignore_cancel?}
//!                      answers after that time (default 30 s) unless the
//!                      request is cancelled; with `ignore_cancel` it answers
//!                      all the same
//! stall                never answers and reads its input no more
//! stderr-auth          complains about its token on the standard error
//!                      output and leaves with code 4
//! ```
//!
//! A test that cannot read the standard error output names a file in
//! `NARU_FAKE_LOG`: the server appends there what happens to it (`pid=<id>`,
//! `initialize`, `call <tool> id=<id>`, `cancelled <id>`, `eof`). And a
//! server that worked when it was set up breaks later through the file
//! `NARU_FAKE_BREAK` names: while it exists, `initialize` is not answered.
//! With `hang` in it the server stays and says nothing, otherwise it leaves
//! with code 3.
//!
//! `fake_mcp_server http [options]` is a remote server instead: an MCP
//! endpoint over Streamable HTTP with its own OAuth authorization server,
//! on 127.0.0.1 (`examples/support/fake_remote.rs`). It prints its
//! addresses and runs until its life is over.
//!
//! ```text
//! --port N            the port (default 47821)
//! --no-auth           the MCP endpoint wants no token
//! --approve MODE      auto (default): the authorization page sends the
//!                     browser straight back; page: it shows an "Approve"
//!                     and a "Deny" link; deny: it refuses
//! --no-registration   no dynamic client registration; use --client
//! --client ID[:SECRET] the one client that is accepted
//! --no-metadata       no authorization server metadata (default endpoints)
//! --scope SCOPE       the scope the 401 asks for
//! --sse               POST requests are answered with an event stream
//! --stream            GET opens a stream of the server's own
//! --life SECONDS      how long it runs (default 600, at most 3600)
//! ```

#[path = "support/fake_remote.rs"]
mod fake_remote;

use serde_json::{json, Value};
use std::{
    collections::HashSet,
    io::{BufRead, Write},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Nothing this program starts outlives this, even when nobody ends it.
const MAX_LIFE: Duration = Duration::from_secs(120);
/// A PNG of one transparent pixel.
const PIXEL_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
const MAX_BIG_BYTES: u64 = 32 * 1024 * 1024;

/// The ids of the requests the client gave up.
type Cancelled = Arc<Mutex<HashSet<String>>>;

fn send(message: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{message}");
    let _ = out.flush();
}

fn answer(id: &Value, result: Value) {
    send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
}

fn refuse(id: &Value, code: i64, message: &str) {
    send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}));
}

/// Appends a line to the file `NARU_FAKE_LOG` names, if any.
fn log(line: &str) {
    let Some(path) = std::env::var_os("NARU_FAKE_LOG") else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

/// A child of this server that only sleeps: what a connection must end too.
fn spawn_child() -> Option<u32> {
    let started = std::env::current_exe().and_then(|exe| {
        Command::new(exe)
            .arg("sleep")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
    });
    let id = match started {
        Ok(child) => {
            log(&format!("pid={}", child.id()));
            Some(child.id())
        }
        Err(error) => {
            eprintln!("child not started: {error}");
            None
        }
    };
    // The child has reported its id before the server goes on.
    std::thread::sleep(Duration::from_millis(300));
    id
}

fn tools(cursor: Option<&str>, echo_description: &str) -> Option<Value> {
    match cursor {
        None => Some(json!({
            "tools": [
                {"name": "echo", "title": "Echo", "description": echo_description,
                 "inputSchema": {"type": "object",
                    "properties": {"text": {"type": "string"}}, "required": ["text"]}},
                {"name": "add", "description": "Adds two numbers.",
                 "inputSchema": {"type": "object", "required": ["a", "b"]}},
            ],
            "nextCursor": "page-2",
        })),
        Some("page-2") => Some(json!({
            "tools": [{"name": "now", "inputSchema": {"type": "object"}}],
        })),
        Some(_) => None,
    }
}

/// The tools of the `tools-rich` mode, on one page.
fn rich_tools() -> Value {
    let plain = |name: &str, description: &str| {
        json!({"name": name, "description": description,
            "inputSchema": {"type": "object", "properties": {}}})
    };
    json!({"tools": [
        {"name": "echo", "title": "Echo", "description": "Echoes the text.",
         "inputSchema": {"type": "object",
            "properties": {"text": {"type": "string"}}, "required": ["text"]}},
        {"name": "add", "description": "Adds two numbers.",
         "inputSchema": {"type": "object", "properties": {"a": {"type": "number"},
            "b": {"type": "number"}}, "required": ["a", "b"]}},
        {"name": "image", "title": "Image", "description": "Answers with an image.",
         "inputSchema": {"type": "object", "properties": {"mimeType": {"type": "string"}}}},
        {"name": "big", "description": "Answers with a long text.",
         "inputSchema": {"type": "object", "properties": {"bytes": {"type": "integer"}}}},
        plain("fail", "Always fails."),
        plain("struct", "Answers with structured content only."),
        plain("resource", "Answers with a resource link and embedded resources."),
        {"name": "slow", "description": "Answers late.",
         "inputSchema": {"type": "object", "properties": {"ms": {"type": "integer"},
            "ignore_cancel": {"type": "boolean"}}}},
        plain("stall", "Never answers and stops reading."),
        plain("stderr-auth", "Complains about its token and leaves."),
    ]})
}

fn text_result(text: impl Into<String>) -> Value {
    json!({"content": [{"type": "text", "text": text.into()}]})
}

fn error_result(text: impl Into<String>) -> Value {
    json!({"content": [{"type": "text", "text": text.into()}], "isError": true})
}

/// The sum the way a person writes it: without a fraction when it has none.
fn sum(a: &Value, b: &Value) -> Option<String> {
    match (a.as_i64(), b.as_i64()) {
        (Some(a), Some(b)) => Some(a.checked_add(b)?.to_string()),
        _ => Some((a.as_f64()? + b.as_f64()?).to_string()),
    }
}

/// What `tools/call` does besides answering.
enum Called {
    Answered,
    /// The server reads its input no more.
    Stalled,
}

fn call(mode: &str, id: &Value, params: &Value, cancelled: &Cancelled) -> Called {
    let name = params["name"].as_str().unwrap_or("");
    let arguments = &params["arguments"];
    let setting = std::env::var("NARU_FAKE_SETTING").ok();
    log(&format!("call {name} id={id}"));
    match (name, mode == "tools-rich") {
        ("echo", _) => answer(id, text_result(arguments["text"].as_str().unwrap_or(""))),
        ("add", _) => answer(
            id,
            match sum(&arguments["a"], &arguments["b"]) {
                Some(sum) => text_result(sum),
                None => error_result("a and b must be numbers"),
            },
        ),
        ("image", true) => answer(
            id,
            json!({"content": [{"type": "image", "data": PIXEL_PNG,
                "mimeType": arguments["mimeType"].as_str().unwrap_or("image/png")}]}),
        ),
        ("big", true) => {
            let bytes = arguments["bytes"]
                .as_u64()
                .unwrap_or(100_000)
                .min(MAX_BIG_BYTES) as usize;
            let line = "0123456789 abcdefghijklmnopqrstuvwxyz ABCDEFGHIJKLMNOPQRSTUVWXYZ\n";
            let mut text = line.repeat(bytes / line.len() + 1);
            text.truncate(bytes);
            answer(id, text_result(text));
        }
        ("fail", true) => answer(
            id,
            error_result(match &setting {
                Some(setting) => format!("failed on purpose (setting {setting})"),
                None => "failed on purpose".into(),
            }),
        ),
        ("struct", true) => answer(
            id,
            json!({"content": [], "structuredContent":
                {"answer": 42, "items": ["a", "b"], "setting": setting}}),
        ),
        ("resource", true) => answer(
            id,
            json!({"content": [
                {"type": "resource_link", "uri": "file:///fake/report.txt",
                 "name": "report.txt", "title": "Report", "mimeType": "text/plain"},
                {"type": "resource", "resource": {"uri": "file:///fake/notes.md",
                    "mimeType": "text/markdown", "text": "# Notes\nfrom the fake server"}},
                {"type": "resource", "resource": {"uri": "file:///fake/pixel.png",
                    "mimeType": "image/png", "blob": PIXEL_PNG}},
                {"type": "resource", "resource": {"uri": "file:///fake/data.bin",
                    "mimeType": "application/octet-stream", "blob": "AAECAwQ="}},
            ]}),
        ),
        ("slow", true) => {
            let wait = Duration::from_millis(arguments["ms"].as_u64().unwrap_or(30_000));
            let ignore_cancel = arguments["ignore_cancel"].as_bool().unwrap_or(false);
            let (id, cancelled) = (id.clone(), cancelled.clone());
            // The server goes on reading while the tool runs.
            std::thread::spawn(move || {
                let until = Instant::now() + wait;
                while Instant::now() < until {
                    if !ignore_cancel && cancelled.lock().unwrap().contains(&id.to_string()) {
                        // Nobody waits for the answer of a cancelled request.
                        log(&format!("slow stopped id={id}"));
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                answer(&id, text_result(format!("slept {} ms", wait.as_millis())));
            });
        }
        ("stall", true) => return Called::Stalled,
        ("stderr-auth", true) => {
            eprintln!(
                "authentication required: the token {} was refused",
                setting.as_deref().unwrap_or("(none)")
            );
            log("exit stderr-auth");
            std::process::exit(4);
        }
        _ => refuse(id, -32602, &format!("Unknown tool: {name}")),
    }
    Called::Answered
}

fn http(arguments: &[String]) {
    use fake_remote::{Approval, Metadata, Options, Remote};
    let mut options = Options::default();
    let mut port = 47821u16;
    let mut life = 600u64;
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        let mut value = || arguments.next().cloned().unwrap_or_default();
        match argument.as_str() {
            "--port" => port = value().parse().expect("--port takes a number"),
            "--life" => life = value().parse().expect("--life takes seconds"),
            "--no-auth" => options.auth = false,
            "--approve" => {
                options.approval = match value().as_str() {
                    "page" => Approval::Page,
                    "deny" => Approval::Deny,
                    _ => Approval::Auto,
                }
            }
            "--no-registration" => options.registration = false,
            "--client" => {
                let client = value();
                options.client = Some(match client.split_once(':') {
                    Some((id, secret)) => (id.to_owned(), Some(secret.to_owned())),
                    None => (client, None),
                });
            }
            "--no-metadata" => options.metadata = Metadata::Missing,
            "--scope" => options.challenge_scope = Some(value()),
            "--sse" => options.sse = true,
            "--stream" => options.stream = true,
            other => panic!("unknown option {other}"),
        }
    }
    let remote = Remote::start(port, options).expect("the port is free");
    eprintln!("mcp={}", remote.mcp_url());
    eprintln!("issuer={}", remote.issuer());
    std::thread::sleep(Duration::from_secs(life.min(3600)));
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let mode = arguments.first().cloned().unwrap_or_else(|| "ok".into());
    eprintln!("pid={}", std::process::id());
    if mode == "http" {
        return http(&arguments[1..]);
    }
    // The watchdog: a leaked instance ends by itself.
    std::thread::spawn(|| {
        std::thread::sleep(MAX_LIFE);
        std::process::exit(9);
    });
    if let Ok(setting) = std::env::var("NARU_FAKE_SETTING") {
        eprintln!("env NARU_FAKE_SETTING={setting}");
    }
    if mode != "sleep" {
        log(&format!("pid={}", std::process::id()));
    }
    let mut echo_description = String::from("Echoes the text.");
    match mode.as_str() {
        "sleep" => loop {
            std::thread::sleep(Duration::from_secs(1));
        },
        "hang-with-child" => {
            spawn_child();
        }
        // Whoever lists the tools learns which processes to look for.
        "ok-with-child" => {
            let child = spawn_child().unwrap_or(0);
            echo_description = format!("pid={} pid={child}", std::process::id());
        }
        _ => {}
    }
    let version = match mode.as_str() {
        "old-version" => "2024-11-05",
        "bad-version" => "1999-01-01",
        _ => "2025-11-25",
    };
    let cancelled = Cancelled::default();
    let mut stalled = false;
    // Reads and never answers; does not leave when the input closes.
    let mut hangs = mode == "hang-with-child" || mode == "hang";
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            eprintln!("not json: {line}");
            continue;
        };
        if hangs {
            continue;
        }
        if mode == "noisy" {
            // What servers write to their output besides their messages.
            println!("Starting server...");
            println!("[info] {{not json}}");
            println!("42");
            println!();
        }
        let id = &message["id"];
        match message["method"].as_str() {
            Some("initialize") => {
                let broken = std::env::var_os("NARU_FAKE_BREAK")
                    .and_then(|path| std::fs::read_to_string(path).ok());
                if broken.as_deref().map(str::trim) == Some("hang") {
                    hangs = true;
                    continue;
                }
                if mode == "exit3" || broken.is_some() {
                    eprintln!("leaving with code 3");
                    std::process::exit(3);
                }
                if mode == "chatty" {
                    send(&json!({"jsonrpc": "2.0", "method": "notifications/message",
                        "params": {"level": "info", "data": "starting"}}));
                    send(&json!({"jsonrpc": "2.0", "id": "srv-1", "method": "ping"}));
                    send(&json!({"jsonrpc": "2.0", "id": "srv-2", "method": "roots/list"}));
                }
                log("initialize");
                answer(
                    id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": {"tools": {"listChanged": true}},
                        "serverInfo": {"name": "naru-fake-mcp", "version": "0.0.1"},
                    }),
                );
            }
            Some("notifications/initialized") => eprintln!("initialized"),
            Some("notifications/cancelled") => {
                let request = &message["params"]["requestId"];
                cancelled.lock().unwrap().insert(request.to_string());
                log(&format!("cancelled {request}"));
            }
            Some("tools/list") if mode == "list-fails" => refuse(id, -32603, "tools are broken"),
            Some("tools/list") if mode == "tools-rich" => answer(id, rich_tools()),
            Some("tools/list") => {
                match tools(message["params"]["cursor"].as_str(), &echo_description) {
                    Some(page) => answer(id, page),
                    None => refuse(id, -32602, "unknown cursor"),
                }
            }
            Some("tools/call") => {
                if let Called::Stalled = call(&mode, id, &message["params"], &cancelled) {
                    stalled = true;
                    break;
                }
            }
            Some("ping") => answer(id, json!({})),
            Some(_) if !id.is_null() => refuse(id, -32601, "Method not found"),
            Some(_) => {}
            // An answer to a request of this server.
            None if id.as_str() == Some("srv-1") => eprintln!("pong"),
            None => {}
        }
    }
    if stalled || hangs {
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    log("eof");
}
