//! The page an OAuth authorization comes back to (the specification, 3.7).
//!
//! Naru serves it without an external daemon: while an
//! authorization is in progress, and only then, it listens on
//! `http://127.0.0.1:21421/mcp/oauth/callback`. This module is the HTTP
//! side of that: reading the one request, deciding whether it may be a
//! callback at all, and the three pages it is answered with. What a
//! callback does is [`super::manager`]'s.
//!
//! The address is not a secret, so anything on this computer can ask for
//! it. A request counts only when it comes from this computer, names this
//! computer as its host, is a GET of the callback path and, when a browser
//! says where it comes from, is a navigation of a whole page. Even then it
//! does nothing without the `state` of a flow that is waiting.

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};

/// The port of the callback. defaulting cleanly from port 21420.
pub const CALLBACK_PORT: u16 = 21421;
pub const CALLBACK_PATH: &str = "/mcp/oauth/callback";

const MAX_REQUEST_BYTES: usize = 16 * 1024;
const READ_LIMIT: Duration = Duration::from_secs(5);

/// The address an authorization server sends the browser back to.
pub(super) fn redirect_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}{CALLBACK_PATH}")
}

/// The request line and the headers of a request.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct RawRequest {
    pub method: String,
    pub target: String,
    /// Lower-case names.
    pub headers: Vec<(String, String)>,
}

impl RawRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// What an authorization server sent back.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Callback {
    pub state: String,
    pub code: Option<String>,
    pub error: Option<String>,
    pub iss: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Page {
    Success,
    Cancelled,
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Answer {
    Page(Page),
    /// A request that is no callback: a status and one line.
    Text(u16, &'static str),
}

/// Reads the head of one request; `None` when none arrives in time.
pub(super) fn read_request(stream: &mut TcpStream) -> Option<RawRequest> {
    let deadline = Instant::now() + READ_LIMIT;
    stream
        .set_read_timeout(Some(Duration::from_millis(50)))
        .ok()?;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 1024];
    while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
        if bytes.len() >= MAX_REQUEST_BYTES || Instant::now() >= deadline {
            return None;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(count) => bytes.extend_from_slice(&chunk[..count]),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return None,
        }
    }
    parse_request(std::str::from_utf8(&bytes).ok()?)
}

fn parse_request(text: &str) -> Option<RawRequest> {
    let mut lines = text.split("\r\n");
    let mut words = lines.next()?.split(' ');
    let (method, target) = (words.next()?.to_owned(), words.next()?.to_owned());
    let headers = lines
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    Some(RawRequest {
        method,
        target,
        headers,
    })
}

/// The host of a `Host` header without its port.
fn host_of(header: &str) -> &str {
    if let Some(rest) = header.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("");
    }
    match header.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => host,
        _ => header,
    }
}

fn valid_callback_host(header: &str, expected_port: Option<u16>) -> bool {
    let trimmed = header.trim();
    if let Some(port) = expected_port {
        return trimmed.eq_ignore_ascii_case(&format!("127.0.0.1:{port}"))
            || trimmed.eq_ignore_ascii_case(&format!("localhost:{port}"))
            || trimmed.eq_ignore_ascii_case(&format!("[::1]:{port}"));
    }
    matches!(
        host_of(trimmed).to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

fn valid_callback_origin(origin: &str, expected_port: Option<u16>) -> bool {
    let trimmed = origin.trim();
    if trimmed.eq_ignore_ascii_case("null") {
        return true;
    }
    if let Some(port) = expected_port {
        return trimmed.eq_ignore_ascii_case(&format!("http://127.0.0.1:{port}"))
            || trimmed.eq_ignore_ascii_case(&format!("http://localhost:{port}"))
            || trimmed.eq_ignore_ascii_case(&format!("http://[::1]:{port}"));
    }
    matches!(
        host_of(trimmed.strip_prefix("http://").unwrap_or(""))
            .to_ascii_lowercase()
            .as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

/// The callback a request is, or the answer to a request that is none.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn check(peer: &SocketAddr, request: &RawRequest) -> Result<Callback, Answer> {
    check_for_port(peer, None, request)
}

/// Validates a loopback OAuth callback request bound to `expected_port`.
pub(super) fn check_for_port(
    peer: &SocketAddr,
    expected_port: Option<u16>,
    request: &RawRequest,
) -> Result<Callback, Answer> {
    if !peer.ip().is_loopback() {
        return Err(Answer::Text(403, "Local connections only."));
    }
    let host_count = request
        .headers
        .iter()
        .filter(|(key, _)| key == "host")
        .count();
    if host_count != 1
        || !request
            .header("host")
            .is_some_and(|host| valid_callback_host(host, expected_port))
    {
        return Err(Answer::Text(403, "Invalid Host header."));
    }
    let mut origins = request
        .headers
        .iter()
        .filter(|(key, _)| key == "origin")
        .map(|(_, value)| value.as_str());
    let first_origin = origins.next();
    if origins.next().is_some()
        || first_origin.is_some_and(|origin| !valid_callback_origin(origin, expected_port))
    {
        return Err(Answer::Text(403, "Cross-origin requests are not allowed."));
    }
    if request.method != "GET" {
        return Err(Answer::Text(405, "Method not allowed."));
    }
    if request.target.contains('#') {
        return Err(Answer::Text(404, "Not found."));
    }
    let (path, query) = request
        .target
        .split_once('?')
        .unwrap_or((&request.target, ""));
    if path != CALLBACK_PATH {
        return Err(Answer::Text(404, "Not found."));
    }
    // A browser says when another site caused the request. That is how an
    // authorization server sends the user back, but only as a navigation
    // of a whole page: never as an image, a frame or a script's request.
    // Even if `Sec-Fetch-Site` is absent (or `Origin: null` comes from a
    // sandboxed iframe `fetch()`), any present `Sec-Fetch-Mode` /
    // `Sec-Fetch-Dest` header must still name a top-level document navigation.
    let mode_invalid = request
        .headers
        .iter()
        .filter(|(key, _)| key == "sec-fetch-mode")
        .any(|(_, value)| value != "navigate")
        || request
            .headers
            .iter()
            .filter(|(key, _)| key == "sec-fetch-mode")
            .count()
            > 1;
    let dest_invalid = request
        .headers
        .iter()
        .filter(|(key, _)| key == "sec-fetch-dest")
        .any(|(_, value)| value != "document")
        || request
            .headers
            .iter()
            .filter(|(key, _)| key == "sec-fetch-dest")
            .count()
            > 1;
    let from_elsewhere = request
        .headers
        .iter()
        .filter(|(key, _)| key == "sec-fetch-site")
        .any(|(_, site)| !matches!(site.as_str(), "none" | "same-origin"));
    if mode_invalid
        || dest_invalid
        || (from_elsewhere
            && (request.header("sec-fetch-mode") != Some("navigate")
                || request.header("sec-fetch-dest") != Some("document")))
    {
        return Err(Answer::Text(403, "Top-level navigations only."));
    }
    let mut callback = Callback::default();
    let mut state = None;
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let slot = match name.as_ref() {
            "state" => &mut state,
            "code" => &mut callback.code,
            "error" => &mut callback.error,
            "iss" => &mut callback.iss,
            _ => continue,
        };
        // The first of a name counts.
        slot.get_or_insert(value.into_owned());
    }
    callback.state = state
        .filter(|state| !state.is_empty())
        .ok_or(Answer::Text(400, "Missing OAuth state."))?;
    Ok(callback)
}

const STYLE: &str = "body{font:15px/1.6 system-ui,sans-serif;margin:15vh auto;max-width:28em;\
padding:0 1.5em;color:#1f2328}h1{font-size:1.25em}";

fn page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"ko\"><head><meta charset=\"utf-8\"><title>{title}</title>\
         <style>{STYLE}</style></head><body>{body}</body></html>"
    )
}

/// The status and the HTML of a page. Nothing of the request is in it.
pub(super) fn page_of(kind: Page) -> (u16, String) {
    match kind {
        // The window closes itself; the line shows only where it may not.
        Page::Success => (
            200,
            page(
                "나루 MCP 연결됨",
                "<p id=\"done\" hidden>MCP 서버를 연결했습니다. 이 탭을 닫고 나루로 돌아가세요.</p>\
                 <script>window.close();setTimeout(function(){\
                 document.getElementById('done').hidden=false},500)</script>",
            ),
        ),
        Page::Cancelled => (
            200,
            page(
                "나루 MCP 연결 취소됨",
                "<h1>연결을 취소했습니다</h1><p>인증을 취소했습니다. 이 탭은 닫아도 됩니다.</p>",
            ),
        ),
        Page::Failed => (
            400,
            page(
                "나루 MCP 연결 실패",
                "<h1>연결하지 못했습니다</h1>\
                 <p>인증에 실패했습니다. 나루로 돌아가 다시 시도해 주세요.</p>",
            ),
        ),
    }
}

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Error",
    }
}

pub(super) fn respond(stream: &mut TcpStream, answer: Answer) {
    let (status, kind, script, body) = match answer {
        Answer::Page(kind) => {
            let (status, html) = page_of(kind);
            let script = if kind == Page::Success {
                " script-src 'unsafe-inline';"
            } else {
                ""
            };
            (status, "text/html; charset=utf-8", script, html)
        }
        Answer::Text(status, text) => (status, "text/plain; charset=utf-8", "", text.to_owned()),
    };
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {kind}\r\nCache-Control: no-store\r\n\
         Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline';{script}\r\n\
         Referrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        status_text(status),
        body.len()
    );
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local() -> SocketAddr {
        "127.0.0.1:50000".parse().unwrap()
    }

    fn request(target: &str, headers: &[(&str, &str)]) -> RawRequest {
        RawRequest {
            method: "GET".into(),
            target: target.into(),
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        }
    }

    const HOST: (&str, &str) = ("host", "127.0.0.1:21421");

    #[test]
    fn the_callback_address_is_on_this_computer_and_agents_may_not_open_it() {
        assert_eq!(
            redirect_url(CALLBACK_PORT),
            "http://127.0.0.1:21421/mcp/oauth/callback"
        );
        use crate::agent_url_policy::allowed_agent_url;
        for url in [
            redirect_url(CALLBACK_PORT),
            format!("{}?state=x&code=y", redirect_url(CALLBACK_PORT)),
            format!("http://localhost:{CALLBACK_PORT}/"),
            format!("http://[::1]:{CALLBACK_PORT}/anything"),
            // Whatever the port: the path alone is refused too.
            format!("http://127.0.0.1:47811{CALLBACK_PATH}"),
            "http://localhost:3000/MCP/oauth/callback/".to_owned(),
        ] {
            assert!(!allowed_agent_url(&url), "{url}");
        }
        assert!(allowed_agent_url("https://example.com/mcp/oauth/callback"));
    }

    #[test]
    fn a_request_is_read_into_its_line_and_headers() {
        let parsed = parse_request(
            "GET /mcp/oauth/callback?state=s&code=c HTTP/1.1\r\nHost: 127.0.0.1:21421\r\n\
             Sec-Fetch-Mode:navigate\r\n\r\nignored",
        )
        .unwrap();
        assert_eq!(parsed.method, "GET");
        assert_eq!(parsed.target, "/mcp/oauth/callback?state=s&code=c");
        assert_eq!(parsed.header("host"), Some("127.0.0.1:21421"));
        assert_eq!(parsed.header("sec-fetch-mode"), Some("navigate"));
        assert_eq!(parse_request("GET\r\n\r\n"), None);
        for (header, host) in [
            ("127.0.0.1:21421", "127.0.0.1"),
            ("localhost", "localhost"),
            ("[::1]:21421", "::1"),
            ("example.com:80", "example.com"),
        ] {
            assert_eq!(host_of(header), host);
        }
    }

    #[test]
    fn a_callback_carries_the_state_and_what_came_with_it() {
        let callback = check(
            &local(),
            &request(
                "/mcp/oauth/callback?code=the%20code&state=abc&iss=https%3A%2F%2Fauth.example&state=second&x=y",
                &[HOST],
            ),
        )
        .unwrap();
        assert_eq!(
            callback,
            Callback {
                state: "abc".into(),
                code: Some("the code".into()),
                error: None,
                iss: Some("https://auth.example".into()),
            }
        );
        let denied = check(
            &local(),
            &request("/mcp/oauth/callback?error=access_denied&state=abc", &[HOST]),
        )
        .unwrap();
        assert_eq!(denied.error.as_deref(), Some("access_denied"));
        assert_eq!(denied.code, None);
        // The way a browser comes back from an authorization server.
        let navigated = request(
            "/mcp/oauth/callback?state=abc&code=c",
            &[
                ("host", "localhost:21421"),
                ("sec-fetch-site", "cross-site"),
                ("sec-fetch-mode", "navigate"),
                ("sec-fetch-dest", "document"),
            ],
        );
        assert!(check(&local(), &navigated).is_ok());
    }

    #[test]
    fn what_is_no_callback_is_answered_with_one_line() {
        let refused =
            |peer: &str, request: RawRequest| check(&peer.parse().unwrap(), &request).unwrap_err();
        let good = "/mcp/oauth/callback?state=abc&code=c";
        assert_eq!(
            refused("192.168.0.7:50000", request(good, &[HOST])),
            Answer::Text(403, "Local connections only.")
        );
        for host in [
            None,
            Some("example.com"),
            Some("evil.example:21421"),
            Some("evil.localhost:21421"),
            Some("0.0.0.0:21421"),
            Some(""),
        ] {
            let headers: Vec<(&str, &str)> = host.map(|host| ("host", host)).into_iter().collect();
            assert_eq!(
                refused("127.0.0.1:50000", request(good, &headers)),
                Answer::Text(403, "Invalid Host header."),
                "{host:?}"
            );
        }
        // Port-bound check refuses mismatched port, duplicate Host and cross-origin Origin headers.
        assert!(check_for_port(&local(), Some(21421), &request(good, &[HOST])).is_ok());
        assert_eq!(
            check_for_port(
                &local(),
                Some(21421),
                &request(good, &[("host", "127.0.0.1:9999")])
            ),
            Err(Answer::Text(403, "Invalid Host header."))
        );
        assert_eq!(
            check_for_port(
                &local(),
                Some(21421),
                &request(good, &[HOST, ("host", "127.0.0.1:21421")])
            ),
            Err(Answer::Text(403, "Invalid Host header."))
        );
        assert_eq!(
            check_for_port(
                &local(),
                Some(21421),
                &request(good, &[HOST, ("origin", "https://evil.example")])
            ),
            Err(Answer::Text(403, "Cross-origin requests are not allowed."))
        );
        // Duplicate / polluted Origin headers (e.g. valid first + malicious second)
        // must be rejected rather than checking only the first header.
        assert_eq!(
            check_for_port(
                &local(),
                Some(21421),
                &request(
                    good,
                    &[
                        HOST,
                        ("origin", "null"),
                        ("origin", "https://evil.example"),
                    ]
                )
            ),
            Err(Answer::Text(403, "Cross-origin requests are not allowed."))
        );
        assert_eq!(
            check_for_port(
                &local(),
                Some(21421),
                &request(
                    good,
                    &[
                        HOST,
                        ("origin", "http://127.0.0.1:21421"),
                        ("origin", "http://127.0.0.1:21421"),
                    ]
                )
            ),
            Err(Answer::Text(403, "Cross-origin requests are not allowed."))
        );
        // Sandboxed iframe fetch() sending `Origin: null` with non-navigation
        // Fetch Metadata (`Sec-Fetch-Mode: cors`) must also be rejected.
        assert_eq!(
            check_for_port(
                &local(),
                Some(21421),
                &request(
                    good,
                    &[
                        HOST,
                        ("origin", "null"),
                        ("sec-fetch-mode", "cors"),
                        ("sec-fetch-dest", "empty"),
                    ]
                )
            ),
            Err(Answer::Text(403, "Top-level navigations only."))
        );
        let mut post = request(good, &[HOST]);
        post.method = "POST".into();
        assert_eq!(
            refused("127.0.0.1:50000", post),
            Answer::Text(405, "Method not allowed.")
        );
        for path in [
            "/",
            "/mcp/oauth/callback/",
            "/auth/callback?state=abc",
            "/mcp/oauth",
        ] {
            assert_eq!(
                refused("[::1]:50000", request(path, &[HOST])),
                Answer::Text(404, "Not found."),
                "{path}"
            );
        }
        for target in [
            "/mcp/oauth/callback",
            "/mcp/oauth/callback?code=c",
            "/mcp/oauth/callback?state=&code=c",
        ] {
            assert_eq!(
                refused("127.0.0.1:50000", request(target, &[HOST])),
                Answer::Text(400, "Missing OAuth state."),
                "{target}"
            );
        }
        // Another site may send the user here, but not load the address in
        // the background.
        for (mode, dest) in [
            ("no-cors", "image"),
            ("navigate", "iframe"),
            ("cors", "empty"),
        ] {
            for site in ["cross-site", "same-site"] {
                let request = request(
                    good,
                    &[
                        HOST,
                        ("sec-fetch-site", site),
                        ("sec-fetch-mode", mode),
                        ("sec-fetch-dest", dest),
                    ],
                );
                assert_eq!(
                    refused("127.0.0.1:50000", request),
                    Answer::Text(403, "Top-level navigations only."),
                    "{site} {mode} {dest}"
                );
            }
        }
    }

    #[test]
    fn the_three_pages_say_what_happened_and_nothing_of_the_request() {
        let (status, success) = page_of(Page::Success);
        assert_eq!(status, 200);
        assert!(success.contains("<title>나루 MCP 연결됨</title>"));
        // The window closes itself; the line appears after half a second.
        assert!(success.contains("window.close()") && success.contains(",500)"));
        assert!(success.contains("hidden>"));
        let (status, cancelled) = page_of(Page::Cancelled);
        assert_eq!(status, 200);
        assert!(cancelled.contains("<title>나루 MCP 연결 취소됨</title>"));
        assert!(!cancelled.contains("<script"));
        let (status, failed) = page_of(Page::Failed);
        assert_eq!(status, 400);
        assert!(failed.contains("<title>나루 MCP 연결 실패</title>"));
        assert!(!failed.contains("<script"));
    }
}
