//! The MCP exchange, independent of the transport (the specification, 4.4
//! and 4.5): `initialize` → `notifications/initialized`, `tools/list`
//! until the last page, and `tools/call`.

use super::{Failure, FailureKind, Tool};
use serde_json::{json, Map, Value};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

/// The version Naru asks for.
pub const PROTOCOL_VERSION: &str = "2025-11-25";
/// The versions Naru goes on with when the server answers with one of them.
pub const SUPPORTED_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const MAX_ERROR_CHARS: usize = 500;

pub(super) const BAD_RESPONSE: &str = "MCP 서버의 응답 형식이 올바르지 않습니다.";
pub(super) const TOO_LARGE: &str = "MCP 서버의 응답이 너무 큽니다(16MiB 초과).";
pub(super) const INVALID_TOOLS_PAGE: &str = "MCP 서버가 올바르지 않은 도구 목록을 보냈습니다.";
pub(super) const TOO_MANY_PAGES: &str = "MCP 서버의 도구 목록이 100쪽을 넘습니다.";
pub(super) const REPEATED_CURSOR: &str = "MCP 서버가 도구 목록의 같은 쪽을 다시 가리켰습니다.";
pub(super) const TOO_MANY_TOOLS: &str = "MCP 서버의 도구가 1,000개를 넘습니다.";

/// The limits of listing the tools of one server.
#[derive(Clone, Copy, Debug)]
pub(super) struct ListLimits {
    /// All pages together. One page may take what is left of it.
    pub total: Duration,
    pub max_pages: usize,
    pub max_tools: usize,
}

/// One connection. `request` returns the `result` of the answer to `id`.
pub(super) trait Wire {
    fn request(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, Failure>;
    fn notify(&mut self, method: &str, params: Option<Value>) -> Result<(), Failure>;
    /// The protocol version both sides go on with.
    fn negotiated(&mut self, _version: &str) {}
    /// `notifications/initialized` was sent.
    fn initialized(&mut self) {}
}

pub(super) fn request_frame(id: u64, method: &str, params: &Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

pub(super) fn notification_frame(method: &str, params: Option<&Value>) -> String {
    match params {
        Some(params) => json!({"jsonrpc": "2.0", "method": method, "params": params}),
        None => json!({"jsonrpc": "2.0", "method": method}),
    }
    .to_string()
}

/// What a message from the server is to the request `id`.
#[derive(Debug, PartialEq)]
pub(super) enum Incoming {
    Result(Value),
    /// The server refused the request; the text is ready to show.
    Error(String),
    /// A request of the server's own (`ping`, `roots/list`, ...).
    ServerRequest {
        id: Value,
        method: String,
    },
    /// A notification, or an answer to something else.
    Other,
    Malformed,
}

pub(super) fn classify(message: &Value, id: u64, method: &str) -> Incoming {
    let Some(object) = message.as_object() else {
        return Incoming::Malformed;
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Incoming::Malformed;
    }
    if let Some(theirs) = object.get("method").and_then(Value::as_str) {
        return match object.get("id") {
            Some(id) if !id.is_null() => Incoming::ServerRequest {
                id: id.clone(),
                method: theirs.to_owned(),
            },
            _ => Incoming::Other,
        };
    }
    if object.get("id").and_then(Value::as_u64) != Some(id) {
        // An answer without a usable id answers nothing we asked.
        return match object.get("id") {
            Some(Value::Number(_) | Value::String(_)) => Incoming::Other,
            _ => Incoming::Malformed,
        };
    }
    match (object.get("result"), object.get("error")) {
        (Some(result), None) => Incoming::Result(result.clone()),
        (None, Some(error)) => {
            let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
            let text = clean(
                error.get("message").and_then(Value::as_str).unwrap_or(""),
                MAX_ERROR_CHARS,
            );
            Incoming::Error(format!(
                "MCP 서버가 {method} 요청을 거절했습니다({code}): {text}"
            ))
        }
        _ => Incoming::Malformed,
    }
}

/// The answer to a request of the server's: `ping` is answered, nothing
/// else is offered.
pub(super) fn server_request_reply(id: &Value, method: &str) -> String {
    if method == "ping" {
        json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string()
    } else {
        json!({"jsonrpc": "2.0", "id": id,
            "error": {"code": -32601, "message": "Method not found"}})
        .to_string()
    }
}

/// One line without control characters, cut to `limit` characters.
pub(super) fn clean(text: &str, limit: usize) -> String {
    let line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    line.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

/// `initialize` and `notifications/initialized`. Returns the protocol
/// version both sides go on with.
pub(super) fn initialize(wire: &mut dyn Wire, timeout: Duration) -> Result<String, Failure> {
    let result = wire.request(
        1,
        "initialize",
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            // Neither roots nor sampling nor elicitation are offered.
            "capabilities": {},
            "clientInfo": {"name": "naru-browser", "version": env!("CARGO_PKG_VERSION")},
        }),
        timeout,
    )?;
    let protocol = result
        .get("protocolVersion")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::other(BAD_RESPONSE))?;
    if !SUPPORTED_VERSIONS.contains(&protocol) {
        return Err(Failure::other(format!(
            "MCP 서버의 프로토콜 버전({})을 지원하지 않습니다.",
            clean(protocol, 40)
        )));
    }
    wire.negotiated(protocol);
    wire.notify("notifications/initialized", None)?;
    wire.initialized();
    Ok(protocol.to_owned())
}

/// Every tool of the server, page by page.
pub(super) fn list_tools(wire: &mut dyn Wire, limits: &ListLimits) -> Result<Vec<Tool>, Failure> {
    let deadline = Instant::now() + limits.total;
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    let mut seen = HashSet::new();
    for page in 0..limits.max_pages {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Failure::timeout());
        }
        let params = match &cursor {
            Some(cursor) => json!({"cursor": cursor}),
            None => json!({}),
        };
        let id = 2 + page as u64;
        let result = wire
            .request(id, "tools/list", params, left)
            .inspect_err(|failure| {
                // The server need not go on with a request nobody waits for.
                if matches!(failure.kind, FailureKind::Timeout | FailureKind::Cancelled) {
                    let _ = wire.notify(
                        "notifications/cancelled",
                        Some(json!({"requestId": id, "reason": failure.text})),
                    );
                }
            })?;
        let invalid = || Failure::other(INVALID_TOOLS_PAGE);
        let listed = result
            .get("tools")
            .and_then(Value::as_array)
            .ok_or_else(invalid)?;
        for value in listed {
            if tools.len() >= limits.max_tools {
                return Err(Failure::other(TOO_MANY_TOOLS));
            }
            tools.push(tool(value).ok_or_else(invalid)?);
        }
        match result.get("nextCursor") {
            None => return Ok(tools),
            Some(Value::String(next)) => {
                // An empty cursor asks for the first page again.
                if next.is_empty() || !seen.insert(next.clone()) {
                    return Err(Failure::other(REPEATED_CURSOR));
                }
                cursor = Some(next.clone());
            }
            Some(_) => return Err(invalid()),
        }
    }
    Err(Failure::other(TOO_MANY_PAGES))
}

/// `tools/call`: the result as the server sent it. A request that is given
/// up is not cancelled here: whoever gave it up says so with
/// [`cancel_request`], once the connection can be written to again.
pub(super) fn call_tool(
    wire: &mut dyn Wire,
    id: u64,
    name: &str,
    arguments: &Map<String, Value>,
    timeout: Duration,
) -> Result<Value, Failure> {
    wire.request(
        id,
        "tools/call",
        json!({"name": name, "arguments": arguments}),
        timeout,
    )
}

/// Tells the server that nobody waits for the answer to `id` any more.
pub(super) fn cancel_request(wire: &mut dyn Wire, id: u64, reason: &str) -> Result<(), Failure> {
    wire.notify(
        "notifications/cancelled",
        Some(json!({"requestId": id, "reason": reason})),
    )
}

/// A tool needs a name and an input schema; the schema is kept whole.
fn tool(value: &Value) -> Option<Tool> {
    let object = value.as_object()?;
    let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
    let schema = object
        .get("inputSchema")
        .filter(|schema| schema.is_object())?;
    Some(Tool {
        name: text("name")?,
        title: text("title"),
        description: text("description"),
        input_schema: schema.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Answers from a script and records what was asked.
    struct Script {
        answers: VecDeque<Result<Value, Failure>>,
        asked: Vec<(u64, String, Value, Duration)>,
        notified: Vec<(String, Option<Value>)>,
        negotiated: Option<String>,
        initialized: bool,
    }

    impl Script {
        fn new(answers: Vec<Result<Value, Failure>>) -> Self {
            Self {
                answers: answers.into(),
                asked: Vec::new(),
                notified: Vec::new(),
                negotiated: None,
                initialized: false,
            }
        }
    }

    impl Wire for Script {
        fn request(
            &mut self,
            id: u64,
            method: &str,
            params: Value,
            timeout: Duration,
        ) -> Result<Value, Failure> {
            self.asked.push((id, method.to_owned(), params, timeout));
            self.answers.pop_front().expect("an answer is scripted")
        }
        fn notify(&mut self, method: &str, params: Option<Value>) -> Result<(), Failure> {
            self.notified.push((method.to_owned(), params));
            Ok(())
        }
        fn negotiated(&mut self, version: &str) {
            self.negotiated = Some(version.to_owned());
        }
        fn initialized(&mut self) {
            self.initialized = true;
        }
    }

    const LIMITS: ListLimits = ListLimits {
        total: Duration::from_secs(180),
        max_pages: 100,
        max_tools: 1000,
    };

    fn named(name: &str) -> Value {
        json!({"name": name, "inputSchema": {"type": "object"}})
    }

    #[test]
    fn initialize_asks_for_the_newest_version_and_takes_any_of_four() {
        for version in SUPPORTED_VERSIONS {
            let mut wire = Script::new(vec![Ok(json!({"protocolVersion": version,
                "capabilities": {}, "serverInfo": {"name": "fake"}}))]);
            assert_eq!(
                initialize(&mut wire, Duration::from_secs(10)).unwrap(),
                version
            );
            assert_eq!(wire.negotiated.as_deref(), Some(version));
            assert_eq!(wire.notified, [("notifications/initialized".into(), None)]);
            assert!(wire.initialized);
            let (id, method, params, timeout) = &wire.asked[0];
            assert_eq!((*id, method.as_str()), (1, "initialize"));
            assert_eq!(*timeout, Duration::from_secs(10));
            assert_eq!(
                params,
                &json!({"protocolVersion": "2025-11-25", "capabilities": {},
                    "clientInfo": {"name": "naru-browser", "version": env!("CARGO_PKG_VERSION")}})
            );
        }
        // Nothing is sent to a server whose version is refused.
        let mut wire = Script::new(vec![Ok(json!({"protocolVersion": "1999-01-01"}))]);
        let failure = initialize(&mut wire, Duration::from_secs(10)).unwrap_err();
        assert_eq!(failure.kind, FailureKind::Other);
        assert_eq!(
            failure.text,
            "MCP 서버의 프로토콜 버전(1999-01-01)을 지원하지 않습니다."
        );
        assert!(wire.notified.is_empty() && !wire.initialized);
        let mut wire = Script::new(vec![Ok(json!({"capabilities": {}}))]);
        assert_eq!(
            initialize(&mut wire, Duration::from_secs(10))
                .unwrap_err()
                .text,
            BAD_RESPONSE
        );
    }

    #[test]
    fn every_page_is_listed_and_the_input_schema_is_kept_whole() {
        let schema = json!({"type": "object", "properties": {"q": {"type": "string",
            "description": "검색어"}}, "required": ["q"], "additionalProperties": false});
        let mut wire = Script::new(vec![
            Ok(json!({"tools": [{"name": "search", "title": "웹 검색",
                "description": "웹을\n검색한다", "inputSchema": schema}], "nextCursor": "p2"})),
            Ok(json!({"tools": [{"name": "fetch", "inputSchema": {}, "title": 3}]})),
        ]);
        let tools = list_tools(&mut wire, &LIMITS).unwrap();
        assert_eq!(
            tools,
            [
                Tool {
                    name: "search".into(),
                    title: Some("웹 검색".into()),
                    description: Some("웹을\n검색한다".into()),
                    input_schema: schema,
                },
                Tool {
                    name: "fetch".into(),
                    title: None,
                    description: None,
                    input_schema: json!({}),
                },
            ]
        );
        assert_eq!(
            wire.asked
                .iter()
                .map(|(id, method, params, _)| (*id, method.as_str(), params.clone()))
                .collect::<Vec<_>>(),
            [
                (2, "tools/list", json!({})),
                (3, "tools/list", json!({"cursor": "p2"})),
            ]
        );
        // A page may take what is left of the whole list.
        assert!(wire
            .asked
            .iter()
            .all(|asked| asked.3 > Duration::from_secs(170) && asked.3 <= LIMITS.total));
    }

    #[test]
    fn the_list_is_refused_past_100_pages_1000_tools_or_a_repeated_cursor() {
        let error = |answers: Vec<Result<Value, Failure>>, limits: &ListLimits| {
            list_tools(&mut Script::new(answers), limits)
                .unwrap_err()
                .text
        };
        // A new cursor on every page: the hundredth page is the last asked.
        let endless: Vec<_> = (0..100)
            .map(|n| Ok(json!({"tools": [], "nextCursor": format!("c{n}")})))
            .collect();
        let mut wire = Script::new(endless);
        assert_eq!(
            list_tools(&mut wire, &LIMITS).unwrap_err().text,
            TOO_MANY_PAGES
        );
        assert_eq!(wire.asked.len(), 100);

        for cursors in [["x", "x"], ["x", ""]] {
            let answers = cursors
                .iter()
                .map(|cursor| Ok(json!({"tools": [], "nextCursor": cursor})))
                .collect();
            assert_eq!(error(answers, &LIMITS), REPEATED_CURSOR);
        }
        assert_eq!(
            error(
                vec![
                    Ok(json!({"tools": [], "nextCursor": "a"})),
                    Ok(json!({"tools": [], "nextCursor": "b"})),
                    Ok(json!({"tools": [], "nextCursor": "a"})),
                ],
                &LIMITS
            ),
            REPEATED_CURSOR
        );

        // Exactly 1,000 tools are fine; one more is not.
        let page = |from: usize, count: usize, cursor: Option<&str>| {
            let tools: Vec<Value> = (from..from + count)
                .map(|n| named(&format!("tool_{n}")))
                .collect();
            Ok(match cursor {
                Some(cursor) => json!({"tools": tools, "nextCursor": cursor}),
                None => json!({"tools": tools}),
            })
        };
        let mut wire = Script::new(vec![page(0, 600, Some("a")), page(600, 400, None)]);
        assert_eq!(list_tools(&mut wire, &LIMITS).unwrap().len(), 1000);
        assert_eq!(
            error(vec![page(0, 600, Some("a")), page(600, 401, None)], &LIMITS),
            TOO_MANY_TOOLS
        );
    }

    #[test]
    fn a_malformed_page_is_refused() {
        for bad in [
            json!({}),
            json!({"tools": {}}),
            json!({"tools": ["name"]}),
            json!({"tools": [{"inputSchema": {}}]}),
            json!({"tools": [{"name": 3, "inputSchema": {}}]}),
            json!({"tools": [{"name": "a"}]}),
            json!({"tools": [{"name": "a", "inputSchema": "object"}]}),
            json!({"tools": [], "nextCursor": 3}),
            json!({"tools": [], "nextCursor": null}),
        ] {
            let mut wire = Script::new(vec![Ok(bad.clone())]);
            let failure = list_tools(&mut wire, &LIMITS).unwrap_err();
            assert_eq!(failure.text, INVALID_TOOLS_PAGE, "{bad}");
            assert_eq!(failure.kind, FailureKind::Other);
        }
    }

    #[test]
    fn the_list_has_a_time_limit_and_a_request_given_up_is_cancelled() {
        // The whole list is out of time before a page is asked.
        let limits = ListLimits {
            total: Duration::ZERO,
            ..LIMITS
        };
        let mut wire = Script::new(Vec::new());
        assert_eq!(
            list_tools(&mut wire, &limits).unwrap_err().kind,
            FailureKind::Timeout
        );
        assert!(wire.asked.is_empty());

        // A page never takes longer than what is left of the whole.
        let limits = ListLimits {
            total: Duration::from_secs(5),
            ..LIMITS
        };
        let mut wire = Script::new(vec![
            Ok(json!({"tools": [named("a")], "nextCursor": "n"})),
            Err(Failure::timeout()),
        ]);
        let failure = list_tools(&mut wire, &limits).unwrap_err();
        assert_eq!(failure.kind, FailureKind::Timeout);
        assert!(wire
            .asked
            .iter()
            .all(|asked| asked.3 <= Duration::from_secs(5)));
        assert_eq!(
            wire.notified,
            [(
                "notifications/cancelled".into(),
                Some(json!({"requestId": 3, "reason": failure.text}))
            )]
        );
        // Another failure is not a request the server still works on.
        let mut wire = Script::new(vec![Err(Failure::other("끊김"))]);
        assert_eq!(list_tools(&mut wire, &LIMITS).unwrap_err().text, "끊김");
        assert!(wire.notified.is_empty());
    }

    #[test]
    fn a_tool_is_called_by_its_name_with_its_arguments() {
        let result = json!({"content": [{"type": "text", "text": "hi"}], "isError": false});
        let mut wire = Script::new(vec![Ok(result.clone()), Err(Failure::timeout())]);
        let arguments = json!({"text": "hi", "nested": {"n": 1}});
        let arguments = arguments.as_object().unwrap();
        assert_eq!(
            call_tool(&mut wire, 7, "echo", arguments, Duration::from_secs(60)).unwrap(),
            result
        );
        assert_eq!(
            wire.asked,
            [(
                7,
                "tools/call".into(),
                json!({"name": "echo", "arguments": {"text": "hi", "nested": {"n": 1}}}),
                Duration::from_secs(60)
            )]
        );
        // A call that is given up is cancelled by whoever gave it up.
        let failure =
            call_tool(&mut wire, 8, "echo", &Map::new(), Duration::from_secs(1)).unwrap_err();
        assert_eq!(failure.kind, FailureKind::Timeout);
        assert_eq!(wire.asked[1].2, json!({"name": "echo", "arguments": {}}));
        assert!(wire.notified.is_empty());
        cancel_request(&mut wire, 8, &failure.text).unwrap();
        assert_eq!(
            wire.notified,
            [(
                "notifications/cancelled".into(),
                Some(json!({"requestId": 8, "reason": failure.text}))
            )]
        );
    }

    #[test]
    fn messages_are_classified_by_what_they_answer() {
        let classify = |message: Value| classify(&message, 7, "tools/list");
        assert_eq!(
            classify(json!({"jsonrpc": "2.0", "id": 7, "result": {"a": 1}})),
            Incoming::Result(json!({"a": 1}))
        );
        assert_eq!(
            classify(json!({"jsonrpc": "2.0", "id": 7,
                "error": {"code": -32601, "message": "Method\nnot found"}})),
            Incoming::Error(
                "MCP 서버가 tools/list 요청을 거절했습니다(-32601): Method not found".into()
            )
        );
        assert_eq!(
            classify(json!({"jsonrpc": "2.0", "id": "srv-1", "method": "ping"})),
            Incoming::ServerRequest {
                id: json!("srv-1"),
                method: "ping".into()
            }
        );
        for other in [
            json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 6, "result": {}}),
            json!({"jsonrpc": "2.0", "id": "7", "result": {}}),
        ] {
            assert_eq!(classify(other.clone()), Incoming::Other, "{other}");
        }
        for malformed in [
            json!([]),
            json!("text"),
            json!({"id": 7, "result": {}}),
            json!({"jsonrpc": "1.0", "id": 7, "result": {}}),
            json!({"jsonrpc": "2.0", "id": 7}),
            json!({"jsonrpc": "2.0", "id": 7, "result": {}, "error": {}}),
            json!({"jsonrpc": "2.0", "result": {}}),
            json!({"jsonrpc": "2.0", "id": null, "result": {}}),
        ] {
            assert_eq!(
                classify(malformed.clone()),
                Incoming::Malformed,
                "{malformed}"
            );
        }
        // Only `ping` is answered; nothing else is offered to a server.
        assert_eq!(
            server_request_reply(&json!(4), "ping"),
            r#"{"id":4,"jsonrpc":"2.0","result":{}}"#
        );
        assert!(server_request_reply(&json!(4), "roots/list").contains("-32601"));
        assert_eq!(
            notification_frame("notifications/initialized", None),
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
        );
    }
}
