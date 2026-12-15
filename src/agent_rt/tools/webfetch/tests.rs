//! The tests of `webfetch` with a server of their own on `127.0.0.1`. No
//! test asks any other host.

use super::testing::{Reply, TestServer};
use super::*;
use crate::agent_rt::clock::{CancelReason, CancelToken};
use crate::agent_rt::gate::{Permit, UserGate, NOBODY_TO_ASK};
use crate::agent_rt::permission::{PermissionEvaluator, PermissionRequest, PermissionRules, Rule};
use crate::agent_rt::session::{PermissionMode, SuspensionKind};
use crate::agent_rt::tools::testing::{text_of, Bench};
use fetch::Resolver;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// A gate that writes down every `network` question and refuses the
/// addresses that contain a word.
struct RecGate {
    evaluator: Arc<PermissionEvaluator>,
    seen: Mutex<Vec<String>>,
    deny: Option<String>,
    waited: Duration,
}

impl RecGate {
    fn new(bench: &Bench) -> Self {
        Self {
            evaluator: Arc::new(bench.evaluator(PermissionMode::Guard, PermissionRules::default())),
            seen: Mutex::new(Vec::new()),
            deny: None,
            waited: Duration::ZERO,
        }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl UserGate for RecGate {
    fn evaluator(&self) -> Arc<PermissionEvaluator> {
        Arc::clone(&self.evaluator)
    }

    fn permit(&self, request: &PermissionRequest<'_>, _shown: &Path) -> Permit {
        if let PermissionRequest::Network { url } = request {
            self.seen.lock().unwrap().push((*url).to_owned());
            if self.deny.as_deref().is_some_and(|word| url.contains(word)) {
                return Permit::denied("Permission denied: network access was refused by the test");
            }
        }
        Permit {
            denied: None,
            waited: self.waited,
        }
    }

    fn ask(&self, _kind: SuspensionKind, _request: Value) -> Result<Value, String> {
        Err(NOBODY_TO_ASK.into())
    }
}

fn run_with(
    bench: &Bench,
    gate: &dyn UserGate,
    tool: &WebFetch,
    arguments: Value,
) -> Result<ToolOutput, String> {
    super::super::schema::validate(WEBFETCH, &tool.parameters(), &arguments)?;
    let context = ToolContext {
        call_id: "test-call",
        session_id: "s",
        session_dir: &bench.session,
        cwd: &bench.cwd,
        clock: &bench.clock,
        ids: &bench.ids,
        cancel: &bench.cancel,
        todos: &bench.todos,
        image_scaler: None,
        gate,
        tabs: &bench.tabs,
        home: &bench.home,
    };
    tool.execute(&arguments, &context)
}

fn tool() -> WebFetch {
    WebFetch::for_test(None)
}

fn get(bench: &Bench, url: &str) -> Result<ToolOutput, String> {
    bench.run(&tool(), json!({ "url": url }))
}

fn resolver(table: Vec<(&'static str, Vec<SocketAddr>)>) -> Resolver {
    Arc::new(move |host, _port| {
        table
            .iter()
            .find(|(name, _)| *name == host)
            .map(|(_, addresses)| addresses.clone())
            .ok_or_else(|| std::io::Error::other("unknown host"))
    })
}

fn quick_page() -> Reply {
    Reply::html("<html><body><p>ok</p></body></html>")
}

#[test]
fn a_page_is_read_as_markdown_with_a_head_and_details() {
    const PAGE: &str = "<html><head><title>My Page</title></head><body><h1>Hi</h1>\
        <p>See <a href=\"/other\">other</a>.</p></body></html>";
    let server = TestServer::start(|path| match path {
        "/page" => Reply::html(PAGE),
        _ => Reply::html("").with_status("404 Not Found"),
    });
    let bench = Bench::new();
    let url = server.url("/page");
    let output = get(&bench, &url).unwrap();
    assert!(!output.is_error);
    let details = &output.details;
    // The id the model may cite is in the text and is the one of the details.
    let id = details["sources"][0]["id"].as_str().unwrap();
    assert_eq!(
        text_of(&output),
        format!(
            "# My Page\nSource: {url}\nSource id: {id}\n\n# Hi\n\nSee [other](http://127.0.0.1:{}/other).",
            server.port
        )
    );
    assert_eq!(details["url"], url);
    assert_eq!(details["finalUrl"], url);
    assert_eq!(details["status"], 200);
    assert_eq!(details["title"], "My Page");
    assert_eq!(details["contentType"], "text/html");
    assert_eq!(details["bytes"], PAGE.len());
    assert_eq!(details["truncated"], false);
    let sources = details["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0]["url"], url);
    assert_eq!(sources[0]["title"], "My Page");
    assert!(sources[0]["id"].as_str().unwrap().starts_with("web"));
}

#[test]
fn the_request_carries_no_cookie_no_credential_no_referer_and_names_naru() {
    let server = TestServer::start(|_| quick_page());
    let bench = Bench::new();
    get(&bench, &server.url("/x")).unwrap();
    let request = &server.requests()[0];
    assert_eq!(request.path, "/x");
    for name in [
        "cookie",
        "authorization",
        "proxy-authorization",
        "referer",
        "origin",
    ] {
        assert_eq!(request.header(name), None, "{name}");
    }
    assert!(request
        .header("user-agent")
        .unwrap()
        .starts_with("NaruBrowser-WebFetch/"));
    assert!(request.header("accept").unwrap().starts_with("text/html"));
    // The body is not asked for in a form that cannot be read.
    assert_eq!(request.header("accept-encoding"), None);
}

#[test]
fn a_page_without_a_title_has_the_host_as_its_source_title() {
    let server = TestServer::start(|_| quick_page());
    let bench = Bench::new();
    let url = server.url("/");
    let output = get(&bench, &url).unwrap();
    let id = output.details["sources"][0]["id"].as_str().unwrap();
    assert_eq!(
        text_of(&output),
        format!("Source: {url}\nSource id: {id}\n\nok")
    );
    assert!(output.details["title"].is_null());
    assert_eq!(output.details["sources"][0]["title"], "127.0.0.1");
}

#[test]
fn use_cookies_only_adds_a_line_and_no_cookie_is_sent() {
    let server = TestServer::start(|_| quick_page());
    let bench = Bench::new();
    let output = bench
        .run(&tool(), json!({"url": server.url("/"), "useCookies": true}))
        .unwrap();
    assert!(text_of(&output).starts_with(&format!("{COOKIES_NOTE}\n\nSource: ")));
    assert_eq!(server.requests()[0].header("cookie"), None);
}

#[test]
fn images_are_kept_only_when_asked_for() {
    let server = TestServer::start(|_| Reply::html("<p>a <img src=\"/i.png\" alt=\"pic\"></p>"));
    let bench = Bench::new();
    let plain = get(&bench, &server.url("/")).unwrap();
    assert!(text_of(&plain).ends_with("\n\na"));
    let with = bench
        .run(
            &tool(),
            json!({"url": server.url("/"), "include_images": true}),
        )
        .unwrap();
    assert!(text_of(&with).ends_with(&format!(
        "\n\na ![pic](http://127.0.0.1:{}/i.png)",
        server.port
    )));
}

// ------------------------------------------------------------ redirects

#[test]
fn redirects_are_followed_and_each_hop_is_asked_about() {
    let server = TestServer::start(|path| match path {
        "/a" => Reply::redirect(302, "/b"),
        "/b" => Reply::redirect(301, "/c?x=1#frag"),
        p if p.starts_with("/c") => Reply::html("<title>C</title><p>arrived</p>"),
        _ => Reply::html("").with_status("404 Not Found"),
    });
    let bench = Bench::new();
    let gate = RecGate::new(&bench);
    let output = run_with(&bench, &gate, &tool(), json!({"url": server.url("/a")})).unwrap();
    let last = server.url("/c?x=1");
    assert_eq!(output.details["finalUrl"], last);
    assert_eq!(output.details["url"], server.url("/a"));
    assert!(text_of(&output).contains("arrived"));
    assert_eq!(gate.seen(), [server.url("/a"), server.url("/b"), last]);
    assert_eq!(server.paths(), ["/a", "/b", "/c?x=1"]);
}

#[test]
fn five_redirects_are_followed_and_a_sixth_is_not() {
    let server = TestServer::start(|path| {
        let step: u32 = path.trim_start_matches("/r").parse().unwrap_or(99);
        if step < 5 {
            Reply::redirect(302, &format!("/r{}", step + 1))
        } else if step == 5 {
            Reply::redirect(302, "/ok")
        } else {
            quick_page()
        }
    });
    let bench = Bench::new();
    // /r1 -> /r2 -> /r3 -> /r4 -> /r5 -> /ok: five redirects.
    assert!(get(&bench, &server.url("/r1")).is_ok());
    assert_eq!(server.paths().len(), 6);
    // One more is too many.
    let error = get(&bench, &server.url("/r0")).unwrap_err();
    assert_eq!(error, "The page redirected more than 5 times.");
}

#[test]
fn a_redirect_to_an_address_that_is_not_allowed_is_not_followed() {
    let port = Arc::new(AtomicUsize::new(0));
    let in_handler = Arc::clone(&port);
    let server = TestServer::start(move |path| {
        let own = in_handler.load(Ordering::Acquire);
        match path {
            "/internal" => Reply::redirect(302, "http://10.1.2.3/x"),
            "/metadata" => Reply::redirect(302, "http://169.254.169.254/latest/meta-data"),
            "/name" => Reply::redirect(302, &format!("http://localhost:{own}/ok")),
            "/scheme" => Reply::redirect(302, "ftp://example.com/x"),
            "/file" => Reply::redirect(302, "file:///C:/Windows/win.ini"),
            "/user" => Reply::redirect(302, &format!("http://user:pw@127.0.0.1:{own}/ok")),
            "/invalid" => Reply::redirect(302, "http://[bad/"),
            _ => quick_page(),
        }
    });
    port.store(server.port as usize, Ordering::Release);
    let bench = Bench::new();
    let gate = RecGate::new(&bench);
    for (path, expected) in [
        ("/internal", addr::INTERNAL_ADDRESS),
        ("/metadata", addr::INTERNAL_ADDRESS),
        ("/name", addr::INTERNAL_ADDRESS),
        ("/scheme", addr::ONLY_HTTP),
        ("/file", addr::ONLY_HTTP),
        ("/user", addr::USER_INFO),
        (
            "/invalid",
            "The page redirected to an address that is not valid.",
        ),
    ] {
        let error = run_with(&bench, &gate, &tool(), json!({"url": server.url(path)})).unwrap_err();
        assert_eq!(error, expected, "{path}");
    }
    // Only the first hop of each was asked about and made.
    assert_eq!(gate.seen().len(), 7);
    assert_eq!(server.paths().len(), 7);
}

#[test]
fn a_redirect_without_a_target_is_the_answer() {
    let server =
        TestServer::start(|_| Reply::ok("text/plain", "stay here").with_status("302 Found"));
    let bench = Bench::new();
    let output = get(&bench, &server.url("/")).unwrap();
    assert!(text_of(&output).ends_with("stay here"));
    assert_eq!(output.details["status"], 302);
}

// ------------------------------------------------------------ permission

#[test]
fn a_refused_address_is_not_requested_and_a_refused_hop_stops_the_redirects() {
    let server = TestServer::start(|path| match path {
        "/go" => Reply::redirect(302, "/blocked"),
        _ => quick_page(),
    });
    let bench = Bench::new();
    let mut gate = RecGate::new(&bench);
    gate.deny = Some("/blocked".into());
    let direct = run_with(
        &bench,
        &gate,
        &tool(),
        json!({"url": server.url("/blocked")}),
    );
    assert!(direct.unwrap_err().starts_with("Permission denied"));
    assert!(server.paths().is_empty());
    let hop = run_with(&bench, &gate, &tool(), json!({"url": server.url("/go")}));
    assert!(hop.unwrap_err().starts_with("Permission denied"));
    assert_eq!(server.paths(), ["/go"]);
}

#[test]
fn the_rules_of_the_session_decide_and_what_would_be_asked_is_refused() {
    let server = TestServer::start(|_| quick_page());
    let mut bench = Bench::new();
    let host = format!("127.0.0.1:{}", server.port);
    let rules = |deny: Vec<Rule>, ask: Vec<Rule>, allow: Vec<Rule>| PermissionRules {
        deny,
        ask,
        allow,
        ..PermissionRules::default()
    };
    let network = || Rule::Network { url: host.clone() };

    // Nothing says no: allowed in every mode.
    for mode in [
        PermissionMode::ReadOnly,
        PermissionMode::Guard,
        PermissionMode::FullAccess,
    ] {
        bench.set_permission(mode, PermissionRules::default());
        assert!(get(&bench, &server.url("/")).is_ok(), "{mode:?}");
    }
    let asked = server.paths().len();

    bench.set_permission(
        PermissionMode::FullAccess,
        rules(vec![network()], vec![], vec![]),
    );
    let denied = get(&bench, &server.url("/")).unwrap_err();
    assert!(denied.starts_with("Permission denied: network access to http://127.0.0.1:"));
    // A session that cannot be asked refuses what would be asked.
    bench.set_permission(
        PermissionMode::FullAccess,
        rules(vec![], vec![network()], vec![]),
    );
    let refused = get(&bench, &server.url("/")).unwrap_err();
    assert!(
        refused.starts_with("Permission denied: network access to"),
        "{refused}"
    );
    bench.set_permission(
        PermissionMode::Guard,
        rules(vec![], vec![], vec![network()]),
    );
    assert!(get(&bench, &server.url("/")).is_ok());
    // Only the two allowed calls and the three of the first loop got there.
    assert_eq!(server.paths().len(), asked + 1);
}

#[test]
fn the_time_the_user_took_to_answer_is_not_counted() {
    let server = TestServer::start(|_| {
        let mut reply = Reply::ok("text/plain", "");
        reply.length = false;
        reply.trickle = Some(100);
        reply
    });
    let bench = Bench::new();
    let mut gate = RecGate::new(&bench);
    gate.waited = Duration::from_millis(1_500);
    let started = Instant::now();
    let error = run_with(
        &bench,
        &gate,
        &tool(),
        json!({"url": server.url("/"), "timeout": 1}),
    )
    .unwrap_err();
    assert_eq!(error, "The page did not finish loading within 1 seconds.");
    // One second plus the 1.5 seconds of the answer.
    assert!(
        started.elapsed() >= Duration::from_millis(2_400),
        "{:?}",
        started.elapsed()
    );
}

// ------------------------------------------------------------ kinds and text

#[test]
fn text_kinds_come_back_as_they_are_and_other_kinds_are_an_error() {
    let server = TestServer::start(|path| match path {
        "/plain" => Reply::ok("text/plain; charset=utf-8", "line one\r\nline two\r\n"),
        "/json" => Reply::ok("application/json", "{\"a\": 1}"),
        "/ld" => Reply::ok("application/ld+json", "{\"b\": 2}"),
        "/xml" => Reply::ok("application/xml", "<a><b>x</b></a>"),
        "/atom" => Reply::ok("application/atom+xml", "<feed/>"),
        "/csv" => Reply::ok("text/csv", "a,b\n1,2"),
        "/xhtml" => Reply::ok(
            "application/xhtml+xml",
            "<html><body><p>x<br/>y</p></body></html>",
        ),
        "/png" => Reply::ok("image/png", vec![0x89, b'P', b'N', b'G', 0, 1, 2]),
        "/pdf" => Reply::ok("application/pdf; x=y", b"%PDF-1.7".to_vec()),
        "/zip" => Reply::ok("application/zip", b"PK".to_vec()),
        "/octet" => Reply::ok("Application/Octet-Stream", b"data".to_vec()),
        "/guess-html" => Reply {
            headers: vec![],
            ..Reply::html("  <!DOCTYPE html><title>g</title><p>guessed</p>")
        },
        "/guess-text" => Reply {
            headers: vec![],
            ..Reply::ok("", "just words")
        },
        "/guess-binary" => Reply {
            headers: vec![],
            ..Reply::ok("", vec![1u8, 2, 0, 3])
        },
        _ => Reply::html("").with_status("404 Not Found"),
    });
    let bench = Bench::new();
    let body_of = |path: &str| -> String {
        let output = get(&bench, &server.url(path)).unwrap();
        let text = text_of(&output);
        text.split_once("\n\n").unwrap().1.to_owned()
    };
    assert_eq!(body_of("/plain"), "line one\nline two");
    assert_eq!(body_of("/json"), "{\"a\": 1}");
    assert_eq!(body_of("/ld"), "{\"b\": 2}");
    assert_eq!(body_of("/xml"), "<a><b>x</b></a>");
    assert_eq!(body_of("/atom"), "<feed/>");
    assert_eq!(body_of("/csv"), "a,b\n1,2");
    assert_eq!(body_of("/xhtml"), "x  \ny");
    assert_eq!(body_of("/guess-html"), "guessed");
    assert_eq!(body_of("/guess-text"), "just words");
    for (path, kind) in [
        ("/png", "image/png"),
        ("/pdf", "application/pdf"),
        ("/zip", "application/zip"),
        ("/octet", "application/octet-stream"),
        ("/guess-binary", "unknown"),
    ] {
        let error = get(&bench, &server.url(path)).unwrap_err();
        assert_eq!(
            error,
            format!("글로 읽을 수 없는 종류입니다({kind})"),
            "{path}"
        );
    }
    let output = get(&bench, &server.url("/plain")).unwrap();
    assert_eq!(output.details["contentType"], "text/plain");
}

#[test]
fn a_status_that_is_no_page_is_an_error_with_details() {
    let server = TestServer::start(|path| match path {
        "/gone" => Reply::html("<p>not here</p>").with_status("404 Not Found"),
        _ => Reply::html("<p>broken</p>").with_status("503 Service Unavailable"),
    });
    let bench = Bench::new();
    let output = get(&bench, &server.url("/gone")).unwrap();
    assert!(output.is_error);
    assert_eq!(
        text_of(&output),
        "The server answered with HTTP status 404."
    );
    assert_eq!(output.details["status"], 404);
    assert_eq!(output.details["finalUrl"], server.url("/gone"));
    let output = get(&bench, &server.url("/down")).unwrap();
    assert!(output.is_error);
    assert_eq!(output.details["status"], 503);
}

#[test]
fn an_empty_page_says_so() {
    let server = TestServer::start(|_| Reply::html("<html><head></head><body></body></html>"));
    let bench = Bench::new();
    let output = get(&bench, &server.url("/")).unwrap();
    assert!(text_of(&output).ends_with(&format!("\n\n{EMPTY_PAGE}")));
}

// ------------------------------------------------------------ encodings

// "한글 테스트" in EUC-KR.
const EUC_KR: [u8; 11] = [
    0xc7, 0xd1, 0xb1, 0xdb, 0x20, 0xc5, 0xd7, 0xbd, 0xba, 0xc6, 0xae,
];

#[cfg(windows)]
#[test]
fn an_euc_kr_page_is_read_by_header_by_meta_and_by_the_other_name() {
    let page = |meta: &str| {
        let mut bytes = format!("<html><head>{meta}<title>").into_bytes();
        bytes.extend_from_slice(&EUC_KR);
        bytes.extend_from_slice(b"</title></head><body><p>");
        bytes.extend_from_slice(&EUC_KR);
        bytes.extend_from_slice(b"</p></body></html>");
        bytes
    };
    let server = TestServer::start(move |path| match path {
        "/header" => Reply::ok("text/html; charset=EUC-KR", page("")),
        "/other-name" => Reply::ok("text/html;charset=\"ks_c_5601-1987\"", page("")),
        "/meta" => Reply::ok("text/html", page("<meta charset=\"euc-kr\">")),
        "/http-equiv" => Reply::ok(
            "text/html",
            page("<meta http-equiv=\"Content-Type\" content=\"text/html; charset=euc-kr\">"),
        ),
        "/plain" => Reply::ok("text/plain; charset=cp949", EUC_KR.to_vec()),
        "/unknown" => Reply::ok(
            "text/plain; charset=x-nothing",
            b"caf\xc3\xa9 \xff".to_vec(),
        ),
        "/none" => Reply::ok("text/html", page("")),
        _ => quick_page(),
    });
    let bench = Bench::new();
    for path in ["/header", "/other-name", "/meta", "/http-equiv"] {
        let output = get(&bench, &server.url(path)).unwrap();
        assert_eq!(output.details["title"], "한글 테스트", "{path}");
        assert!(text_of(&output).ends_with("한글 테스트"), "{path}");
    }
    let plain = get(&bench, &server.url("/plain")).unwrap();
    assert!(text_of(&plain).ends_with("\n\n한글 테스트"));
    // An unknown name is UTF-8 with the replacement character.
    let unknown = get(&bench, &server.url("/unknown")).unwrap();
    assert!(text_of(&unknown).ends_with("café \u{fffd}"));
    // With no name at all it is UTF-8, so the bytes do not make Korean.
    let none = get(&bench, &server.url("/none")).unwrap();
    assert!(!text_of(&none).contains("한글"));
}

#[test]
fn a_byte_order_mark_names_the_encoding_when_the_header_does_not() {
    let utf16: Vec<u8> = std::iter::once(0xfeff_u16)
        .chain("<p>안녕</p>".encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    let server = TestServer::start(move |path| match path {
        "/utf16" => Reply::ok("text/html", utf16.clone()),
        _ => Reply::ok(
            "text/html",
            [&[0xef, 0xbb, 0xbf][..], "<p>가나</p>".as_bytes()].concat(),
        ),
    });
    let bench = Bench::new();
    assert!(text_of(&get(&bench, &server.url("/utf16")).unwrap()).ends_with("안녕"));
    assert!(text_of(&get(&bench, &server.url("/utf8")).unwrap()).ends_with("가나"));
}

// ------------------------------------------------------------ size

#[test]
fn a_body_is_cut_at_five_mebibytes_whatever_the_server_says() {
    let size = MAX_BODY_BYTES + 10_240;
    let server = TestServer::start(move |path| match path {
        // No length: the body ends with the connection.
        "/big" => Reply::ok("text/plain", vec![b'a'; size]).without_length(),
        "/exact" => Reply::ok("text/plain", vec![b'b'; MAX_BODY_BYTES]).without_length(),
        _ => quick_page(),
    });
    let bench = Bench::new();
    let big = get(&bench, &server.url("/big")).unwrap();
    assert_eq!(big.details["bytes"], MAX_BODY_BYTES);
    assert_eq!(big.details["truncated"], true);
    let text = text_of(&big);
    assert!(text.ends_with(BODY_CUT_NOTE));
    assert!(text.matches('a').count() >= MAX_BODY_BYTES);
    let exact = get(&bench, &server.url("/exact")).unwrap();
    assert_eq!(exact.details["bytes"], MAX_BODY_BYTES);
    assert_eq!(exact.details["truncated"], false);
    assert!(!text_of(&exact).contains("were read"));
}

// ------------------------------------------------------------ time and stop

fn hanging_server() -> TestServer {
    TestServer::start(|_| {
        let mut reply = Reply::ok("text/plain", "");
        reply.length = false;
        reply.trickle = Some(1_200);
        reply
    })
}

#[test]
fn a_page_that_does_not_end_is_given_up_at_the_timeout() {
    let server = hanging_server();
    let bench = Bench::new();
    let started = Instant::now();
    let error = bench
        .run(&tool(), json!({"url": server.url("/"), "timeout": 1}))
        .unwrap_err();
    assert_eq!(error, "The page did not finish loading within 1 seconds.");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_stop_of_the_run_ends_the_call_within_about_a_second() {
    let server = hanging_server();
    let bench = Bench::new();
    let cancel: CancelToken = bench.cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        cancel.cancel(CancelReason::Abort);
    });
    let started = Instant::now();
    let error = get(&bench, &server.url("/")).unwrap_err();
    assert_eq!(error, OPERATION_ABORTED);
    assert!(
        started.elapsed() < Duration::from_millis(1_500),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_stop_before_the_call_makes_no_request() {
    let server = TestServer::start(|_| quick_page());
    let bench = Bench::new();
    bench.cancel.cancel(CancelReason::Interrupt);
    assert_eq!(
        get(&bench, &server.url("/")).unwrap_err(),
        OPERATION_ABORTED
    );
    assert!(server.paths().is_empty());
}

#[test]
fn a_look_up_that_hangs_is_stopped_by_the_stop_and_by_the_timeout() {
    let hang: Resolver = Arc::new(|_, _| {
        std::thread::sleep(Duration::from_secs(8));
        Ok(vec![])
    });
    let bench = Bench::new();
    let cancel = bench.cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        cancel.cancel(CancelReason::Abort);
    });
    let started = Instant::now();
    let stopped = bench
        .run(
            &WebFetch::for_test(Some(Arc::clone(&hang))),
            json!({"url": "http://slow.test/"}),
        )
        .unwrap_err();
    assert_eq!(stopped, OPERATION_ABORTED);
    assert!(
        started.elapsed() < Duration::from_millis(1_500),
        "{:?}",
        started.elapsed()
    );

    let fresh = Bench::new();
    let started = Instant::now();
    let timed_out = fresh
        .run(
            &WebFetch::for_test(Some(hang)),
            json!({"url": "http://slow.test/", "timeout": 1}),
        )
        .unwrap_err();
    assert_eq!(
        timed_out,
        "The page did not finish loading within 1 seconds."
    );
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
}

// ------------------------------------------------------------ addresses

#[test]
fn a_name_that_resolves_to_one_internal_address_is_refused_before_any_request() {
    let server = TestServer::start(|_| quick_page());
    let port = server.port;
    let table = resolver(vec![
        (
            "multi.test",
            vec![
                SocketAddr::from(([93, 184, 216, 34], 80)),
                SocketAddr::from(([10, 0, 0, 5], 80)),
            ],
        ),
        ("v6.test", vec!["[fd00::1]:80".parse().unwrap()]),
        ("empty.test", vec![]),
        ("good.test", vec![SocketAddr::from(([127, 0, 0, 1], port))]),
    ]);
    let tool = WebFetch::for_test(Some(table));
    let bench = Bench::new();
    let gate = RecGate::new(&bench);
    for host in ["multi.test", "v6.test"] {
        let error = run_with(
            &bench,
            &gate,
            &tool,
            json!({"url": format!("http://{host}:{port}/")}),
        )
        .unwrap_err();
        assert_eq!(error, addr::INTERNAL_ADDRESS, "{host}");
    }
    let error = run_with(&bench, &gate, &tool, json!({"url": "http://empty.test/"})).unwrap_err();
    assert_eq!(error, "The host name has no address.");
    let error = run_with(
        &bench,
        &gate,
        &tool,
        json!({"url": "http://unlisted.test/"}),
    )
    .unwrap_err();
    assert_eq!(error, "The host name could not be resolved.");
    // The session was asked about each address before its name was looked
    // up (a refused address is not even resolved), and nothing was requested.
    assert_eq!(gate.seen().len(), 4);
    assert!(server.paths().is_empty());
}

#[test]
fn the_connection_goes_to_the_addresses_that_were_checked_and_the_name_is_resolved_once() {
    let server = TestServer::start(|path| match path {
        "/hop" => Reply::redirect(302, "/page"),
        _ => quick_page(),
    });
    let port = server.port;
    let looked_up = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&looked_up);
    let table: Resolver = Arc::new(move |host, _| {
        counter.fetch_add(1, Ordering::AcqRel);
        assert_eq!(host, "pinned.test");
        Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))])
    });
    let tool = WebFetch::for_test(Some(table));
    let bench = Bench::new();
    // `pinned.test` is no name the system knows: the request can only have
    // reached the server through the address the resolver gave.
    let output = bench
        .run(
            &tool,
            json!({"url": format!("http://pinned.test:{port}/page")}),
        )
        .unwrap();
    assert!(text_of(&output).contains("ok"));
    assert_eq!(looked_up.load(Ordering::Acquire), 1);
    assert_eq!(
        server.requests()[0].header("host"),
        Some(format!("pinned.test:{port}").as_str())
    );
    // A redirect on the same name is a new hop: it is resolved and checked
    // again.
    bench
        .run(
            &tool,
            json!({"url": format!("http://pinned.test:{port}/hop")}),
        )
        .unwrap();
    assert_eq!(looked_up.load(Ordering::Acquire), 3);
}

#[test]
fn addresses_and_names_of_this_computer_are_refused_without_a_look_up_or_a_request() {
    let server = TestServer::start(|_| quick_page());
    let looked_up = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&looked_up);
    let table: Resolver = Arc::new(move |_, _| {
        counter.fetch_add(1, Ordering::AcqRel);
        Ok(vec![])
    });
    // Not the test tool: this one has the rules of a session.
    let production = WebFetch {
        settings: Settings {
            allow_loopback: false,
            resolver: table,
        },
    };
    let bench = Bench::new();
    let port = server.port;
    for url in [
        format!("http://127.0.0.1:{port}/"),
        format!("http://localhost:{port}/"),
        format!("http://[::1]:{port}/"),
        "http://10.0.0.1/".to_owned(),
        "http://192.168.1.1/".to_owned(),
        "http://169.254.169.254/latest/meta-data".to_owned(),
        "http://100.64.0.1/".to_owned(),
        "http://[fd00::1]/".to_owned(),
        "http://[::ffff:10.0.0.1]/".to_owned(),
        format!("http://[::ffff:127.0.0.1]:{port}/"),
        "http://0.0.0.0/".to_owned(),
        "http://2130706433/".to_owned(),
        "http://printer.local/".to_owned(),
        "http://wiki.internal/".to_owned(),
        "http://app.localhost/".to_owned(),
    ] {
        let error = bench.run(&production, json!({ "url": url })).unwrap_err();
        assert_eq!(error, addr::INTERNAL_ADDRESS, "{url}");
    }
    assert_eq!(looked_up.load(Ordering::Acquire), 0);
    assert!(server.paths().is_empty());
}

#[test]
fn the_arguments_are_checked() {
    let bench = Bench::new();
    let fetch = |arguments: Value| bench.run(&tool(), arguments);
    assert_eq!(
        fetch(json!({"url": "ftp://example.com/x"})).unwrap_err(),
        addr::ONLY_HTTP
    );
    assert_eq!(
        fetch(json!({"url": "file:///C:/Windows/win.ini"})).unwrap_err(),
        addr::ONLY_HTTP
    );
    assert_eq!(
        fetch(json!({"url": "javascript:alert(1)"})).unwrap_err(),
        addr::ONLY_HTTP
    );
    assert_eq!(
        fetch(json!({"url": "https://user:pw@example.com/"})).unwrap_err(),
        addr::USER_INFO
    );
    assert_eq!(
        fetch(json!({"url": "not a url"})).unwrap_err(),
        addr::NOT_A_URL
    );
    // The schema stops what it can: the length, the timeout, other fields.
    let long = format!("https://example.com/{}", "a".repeat(2_048));
    for arguments in [
        json!({"url": long}),
        json!({"url": ""}),
        json!({}),
        json!({"url": "https://example.com/", "timeout": 0}),
        json!({"url": "https://example.com/", "timeout": 121}),
        json!({"url": "https://example.com/", "timeout": 1.5}),
        json!({"url": "https://example.com/", "include_images": "yes"}),
        json!({"url": "https://example.com/", "method": "POST"}),
    ] {
        let error = fetch(arguments.clone()).unwrap_err();
        assert!(
            error.starts_with("Invalid arguments for tool \"webfetch\""),
            "{arguments}: {error}"
        );
    }
}

#[test]
fn the_tool_has_a_title_a_description_and_a_schema() {
    let tool = tool();
    assert_eq!(tool.name(), "webfetch");
    assert_eq!(
        tool.title(&json!({"url": " https://example.com/a "}))
            .as_deref(),
        Some("https://example.com/a")
    );
    assert_eq!(tool.title(&json!({})), None);
    assert!(tool.description().contains("public"));
    let schema = tool.parameters();
    assert_eq!(schema["required"], json!(["url"]));
    assert_eq!(schema["additionalProperties"], false);
    assert!(tool.validates_arguments());
}
