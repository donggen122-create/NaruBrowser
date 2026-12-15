//! What a connection to a server is to the settings page (the
//! specification, 4.2 to 4.5): the status of a server, how a failure
//! becomes a status, and the two exchanges Naru has with a server outside
//! a conversation. A *test* only initializes. An *inspection* initializes
//! and lists every tool; no connection is kept afterwards.

use super::{
    credentials::Credential,
    http::{self, Reconnect, ServerNoticeSink},
    model::{Server, Transport, Values},
    net::Net,
    oauth::Provider,
    protocol::{self, ListLimits, Wire},
    stdio, Failure, FailureKind, Tool,
};
use serde::Serialize;
use std::{
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};

/// The limits of the specification (4.5, 3.12). Tests shorten them.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Starting the command or reaching the address, and `initialize`.
    pub startup: Duration,
    /// A connection test as a whole.
    pub test: Duration,
    /// Every page of the tool list together; a page may take what is left
    /// of it.
    pub list_total: Duration,
    pub max_pages: usize,
    pub max_tools: usize,
    /// One request to an OAuth endpoint.
    pub oauth_request: Duration,
    /// How long an authorization may take the user.
    pub flow_ttl: Duration,
    /// What a stdio server gets to leave by itself when its input closes.
    pub close_grace: Duration,
    /// The first wait before a broken response stream is taken up again,
    /// and the longest.
    pub reconnect_base: Duration,
    pub reconnect_max: Duration,
    /// One call of a tool (`docs/CEF_R6_MCP_TOOLS.md`, 1.8). Connecting
    /// before the first call has `startup` of its own.
    pub call: Duration,
    /// How long the connection of a conversation stays without a call.
    pub session_idle: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            startup: Duration::from_secs(10),
            test: Duration::from_secs(10),
            list_total: Duration::from_secs(180),
            max_pages: 100,
            max_tools: 1000,
            oauth_request: Duration::from_secs(60),
            flow_ttl: Duration::from_secs(600),
            close_grace: Duration::from_millis(500),
            reconnect_base: Duration::from_secs(1),
            reconnect_max: Duration::from_secs(30),
            call: Duration::from_secs(60),
            session_idle: Duration::from_secs(30 * 60),
        }
    }
}

/// What is shown of the standard error output with a failed start.
pub(super) const STDERR_SHOWN_CHARS: usize = 2000;
const MASK: &str = "[가림]";
/// Shorter values are not looked for: they would hide ordinary words.
const MIN_MASKED_BYTES: usize = 4;

pub(super) const REQUIRES_AUTH: &str = "이 서버는 인증이 필요합니다.";
pub(super) const AUTH_REJECTED: &str =
    "설정한 인증 정보가 거절되었습니다. 서버 설정을 고쳐 주세요.";
pub(super) const TIMED_OUT: &str = "연결 시간이 초과되었습니다.";
pub(super) const UNREACHABLE: &str = "MCP 서버에 연결할 수 없습니다.";
pub(super) const BAD_HANDSHAKE: &str = "이 주소는 올바른 MCP 연결 절차를 마치지 못했습니다.";
pub(super) const AUTH_BEFORE_TOOLS: &str = "도구를 실행하려면 먼저 인증해야 합니다.";
pub(super) const OAUTH_SETUP_FAILED: &str =
    "OAuth 설정을 마치지 못했습니다. 서버 주소와 OAuth 클라이언트 설정을 확인하세요.";
pub(super) const AUTH_CANCELLED: &str = "인증을 취소했습니다.";
pub(super) const AUTH_FAILED: &str = "인증에 실패했습니다.";
pub(super) const AUTH_FAILED_RETRY: &str = "인증에 실패했습니다. 다시 연결해 보세요.";
pub(super) const AUTH_EXPIRED: &str = "인증 시간이 지났습니다. 다시 연결해 보세요.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Not connected yet, or an authorization was cancelled or ran out.
    Connect,
    /// The user is at the authorization page.
    Connecting,
    Connected,
    /// There are tokens and the server refused them, or a callback failed.
    Reconnect,
    Unreachable,
    InvalidServer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthStatus {
    /// Not an OAuth server.
    NotRequired,
    /// There are tokens.
    Authorized,
    Required,
}

/// The status of the connection to one server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Connection {
    pub status: Status,
    pub auth_status: AuthStatus,
    pub message: Option<String>,
    /// Where the user authorizes Naru; only while `connecting`.
    pub authorization_url: Option<String>,
}

impl Connection {
    pub(super) fn new(status: Status, auth_status: AuthStatus, message: Option<&str>) -> Self {
        Self {
            status,
            auth_status,
            message: message.map(str::to_owned),
            authorization_url: None,
        }
    }
}

pub(super) fn auth_status(oauth: bool, has_tokens: bool) -> AuthStatus {
    match (oauth, has_tokens) {
        (false, _) => AuthStatus::NotRequired,
        (true, true) => AuthStatus::Authorized,
        (true, false) => AuthStatus::Required,
    }
}

/// The status of a server nothing is known about: connected when its tools
/// are cached.
pub(super) fn default_status(oauth: bool, has_tokens: bool, cached: bool) -> Connection {
    if cached {
        connected_status(oauth, has_tokens)
    } else {
        Connection::new(Status::Connect, auth_status(oauth, has_tokens), None)
    }
}

/// An inspection worked. An OAuth server that listed its tools without a
/// token still needs one before a tool runs.
pub(super) fn connected_status(oauth: bool, has_tokens: bool) -> Connection {
    let auth = auth_status(oauth, has_tokens);
    Connection::new(
        Status::Connected,
        auth,
        (auth == AuthStatus::Required).then_some(AUTH_BEFORE_TOOLS),
    )
}

/// The status a failed inspection leaves (the table of the specification,
/// 4.2). `masked` is the failure's own text without the server's secrets.
pub(super) fn failure_status(failure: &Failure, oauth: bool, has_tokens: bool) -> Connection {
    let auth = auth_status(oauth, has_tokens);
    match failure.kind {
        FailureKind::AuthRequired if oauth => Connection::new(
            if has_tokens {
                Status::Reconnect
            } else {
                Status::Connect
            },
            AuthStatus::Required,
            Some(REQUIRES_AUTH),
        ),
        FailureKind::AuthRequired => {
            Connection::new(Status::InvalidServer, auth, Some(AUTH_REJECTED))
        }
        FailureKind::Timeout => Connection::new(Status::Unreachable, auth, Some(TIMED_OUT)),
        FailureKind::Network => Connection::new(Status::Unreachable, auth, Some(UNREACHABLE)),
        FailureKind::StdioStart => {
            let shown = if failure.stderr.is_empty() {
                failure.text.as_str()
            } else {
                failure.stderr.as_str()
            };
            Connection::new(Status::InvalidServer, auth, Some(shown))
        }
        FailureKind::Cancelled | FailureKind::Refused | FailureKind::Other => {
            Connection::new(Status::InvalidServer, auth, Some(BAD_HANDSHAKE))
        }
    }
}

/// `text` without the secret values of the server.
pub(super) fn mask(text: &str, secrets: &[&str]) -> String {
    // The longest first: a value that contains another is hidden whole.
    let mut values: Vec<&str> = secrets
        .iter()
        .copied()
        .filter(|value| value.len() >= MIN_MASKED_BYTES)
        .collect();
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    let mut masked = text.to_owned();
    for value in values {
        masked = masked.replace(value, MASK);
    }
    masked
}

/// The end of the standard error output as it is shown: masked, without
/// control characters, its last 2,000 characters.
pub(super) fn stderr_text(raw: &[u8], secrets: &[&str]) -> String {
    let text = String::from_utf8_lossy(raw).replace("\r\n", "\n");
    let text: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    // Masked before it is cut, so a value is never shown in part.
    let masked = mask(text.trim(), secrets);
    let skip = masked.chars().count().saturating_sub(STDERR_SHOWN_CHARS);
    masked
        .chars()
        .skip(skip)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// What an exchange with a server needs, secret values included. It never
/// leaves the process and is not printed.
#[derive(Clone)]
pub(super) struct Target {
    pub name: String,
    pub server: Server,
    pub values: Values,
}

/// What every exchange shares.
pub(super) struct Env<'a> {
    pub net: &'a Net,
    pub limits: &'a Limits,
    pub cancel: &'a Arc<AtomicBool>,
}

/// The secret values of a server: what it was given to run or to be asked
/// with, and what its OAuth credential holds. None of them may be shown.
pub(super) fn secret_values(values: &Values, credential: Option<&Credential>) -> Vec<String> {
    let mut secrets: Vec<String> = values.values().cloned().collect();
    if let Some(credential) = credential {
        secrets.extend(credential.client_secret.clone());
        secrets.extend(
            ["access_token", "refresh_token"]
                .iter()
                .filter_map(|key| credential.token(key).map(str::to_owned)),
        );
    }
    secrets
}

/// Connects to the server, lets `exchange` talk to it and ends the
/// connection. A failure comes back without the server's secret values.
pub(super) fn with_connection<T>(
    env: &Env,
    target: &Target,
    provider: Option<&mut Provider>,
    exchange: impl FnOnce(&mut dyn Wire) -> Result<T, Failure>,
) -> Result<T, Failure> {
    with_connection_and_notice(env, target, provider, None, exchange)
}

pub(super) fn with_connection_and_notice<T>(
    env: &Env,
    target: &Target,
    provider: Option<&mut Provider>,
    notice_sink: Option<ServerNoticeSink>,
    exchange: impl FnOnce(&mut dyn Wire) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let credential = provider.as_ref().map(|provider| provider.credential());
    let secrets = secret_values(&target.values, credential.as_ref());
    let secrets: Vec<&str> = secrets.iter().map(String::as_str).collect();
    let result = match &target.server.transport {
        Transport::Stdio { command, args, .. } => {
            let (result, raw_stderr) = stdio::run(
                &stdio::Target {
                    command,
                    args,
                    env: &target.values,
                },
                env.cancel.clone(),
                env.limits.close_grace,
                exchange,
            );
            result.map_err(|mut failure| {
                failure.stderr = stderr_text(&raw_stderr, &secrets);
                failure
            })
        }
        Transport::Http { url, .. } => http::run_with_notice(
            env.net,
            url,
            &target.values,
            provider,
            env.cancel,
            Reconnect {
                base: env.limits.reconnect_base,
                max: env.limits.reconnect_max,
            },
            notice_sink,
            exchange,
        ),
    };
    result.map_err(|mut failure| {
        failure.text = mask(&failure.text, &secrets);
        failure
    })
}

/// A connection test: `initialize` and nothing more.
pub(super) fn test(
    env: &Env,
    target: &Target,
    provider: Option<&mut Provider>,
) -> Result<(), Failure> {
    with_connection(env, target, provider, |wire| {
        protocol::initialize(wire, env.limits.test).map(|_| ())
    })
}

/// An inspection: `initialize`, then every tool.
pub(super) fn inspect(
    env: &Env,
    target: &Target,
    provider: Option<&mut Provider>,
) -> Result<Vec<Tool>, Failure> {
    let limits = ListLimits {
        total: env.limits.list_total,
        max_pages: env.limits.max_pages,
        max_tools: env.limits.max_tools,
    };
    with_connection(env, target, provider, |wire| {
        protocol::initialize(wire, env.limits.startup)?;
        protocol::list_tools(wire, &limits)
    })
}

#[cfg(test)]
mod tests {
    use super::super::{
        model::ServerInput,
        test_support::{assert_gone, fake_server, pids, FakeMode},
    };
    use super::*;
    use serde_json::json;
    use std::{sync::atomic::Ordering, time::Instant};

    fn failure(kind: FailureKind) -> Failure {
        Failure::new(kind, "원래 오류 글")
    }

    #[test]
    fn the_limits_are_those_of_the_specification() {
        let limits = Limits::default();
        assert_eq!(limits.startup, Duration::from_secs(10));
        assert_eq!(limits.test, Duration::from_secs(10));
        assert_eq!(limits.list_total, Duration::from_secs(180));
        assert_eq!((limits.max_pages, limits.max_tools), (100, 1000));
        assert_eq!(limits.oauth_request, Duration::from_secs(60));
        assert_eq!(limits.flow_ttl, Duration::from_secs(600));
        assert_eq!(limits.close_grace, Duration::from_millis(500));
        assert_eq!(limits.reconnect_base, Duration::from_secs(1));
        assert_eq!(limits.reconnect_max, Duration::from_secs(30));
        assert_eq!(stdio::MAX_LINE_BYTES, 16 * 1024 * 1024);
        assert_eq!(http::MAX_MESSAGE_BYTES, 16 * 1024 * 1024);
        assert_eq!(stdio::MAX_STDERR_BYTES, 64 * 1024);
    }

    #[test]
    fn a_status_is_computed_from_the_cache_and_the_tokens() {
        let json = |connection: Connection| serde_json::to_value(connection).unwrap();
        // Nothing is known: connected when the tools are cached.
        assert_eq!(
            json(default_status(false, false, false)),
            json!({"status": "connect", "auth_status": "not_required",
                "message": null, "authorization_url": null})
        );
        assert_eq!(
            json(default_status(false, false, true)),
            json!({"status": "connected", "auth_status": "not_required",
                "message": null, "authorization_url": null})
        );
        assert_eq!(
            json(default_status(true, true, true)),
            json!({"status": "connected", "auth_status": "authorized",
                "message": null, "authorization_url": null})
        );
        assert_eq!(
            json(default_status(true, false, false)),
            json!({"status": "connect", "auth_status": "required",
                "message": null, "authorization_url": null})
        );
        // Listed without a token: connected, but not ready to run a tool.
        assert_eq!(
            json(connected_status(true, false)),
            json!({"status": "connected", "auth_status": "required",
                "message": AUTH_BEFORE_TOOLS, "authorization_url": null})
        );
    }

    #[test]
    fn a_failure_becomes_a_status_by_the_table() {
        let status = |kind, oauth, tokens| {
            let connection = failure_status(&failure(kind), oauth, tokens);
            assert_eq!(connection.authorization_url, None);
            (
                connection.status,
                connection.auth_status,
                connection.message.unwrap(),
            )
        };
        use AuthStatus::{Authorized, NotRequired, Required};
        use FailureKind::{AuthRequired, Cancelled, Network, Other, StdioStart, Timeout};
        // An OAuth server that wants an authorization.
        assert_eq!(
            status(AuthRequired, true, true),
            (Status::Reconnect, Required, REQUIRES_AUTH.into())
        );
        assert_eq!(
            status(AuthRequired, true, false),
            (Status::Connect, Required, REQUIRES_AUTH.into())
        );
        // Any other server: what the user configured was refused.
        assert_eq!(
            status(AuthRequired, false, false),
            (Status::InvalidServer, NotRequired, AUTH_REJECTED.into())
        );
        assert_eq!(
            status(Timeout, false, false),
            (Status::Unreachable, NotRequired, TIMED_OUT.into())
        );
        assert_eq!(
            status(Network, true, true),
            (Status::Unreachable, Authorized, UNREACHABLE.into())
        );
        assert_eq!(
            status(Network, true, false),
            (Status::Unreachable, Required, UNREACHABLE.into())
        );
        for kind in [Other, Cancelled] {
            assert_eq!(
                status(kind, false, false),
                (Status::InvalidServer, NotRequired, BAD_HANDSHAKE.into())
            );
        }
        // A command that did not start: what it wrote, or else the error.
        assert_eq!(
            status(StdioStart, false, false),
            (Status::InvalidServer, NotRequired, "원래 오류 글".into())
        );
        let mut with_output = failure(StdioStart);
        with_output.stderr = "missing API key".into();
        assert_eq!(
            failure_status(&with_output, false, false)
                .message
                .as_deref(),
            Some("missing API key")
        );
    }

    #[test]
    fn only_the_secrets_of_the_server_are_hidden_and_2000_characters_shown() {
        let secrets = ["hunter2-long", "abc", "hunter2-long-and-longer"];
        assert_eq!(
            mask("a hunter2-long b hunter2-long-and-longer c abc", &secrets),
            "a [가림] b [가림] c abc"
        );
        // What only looks like a key is the server's own business.
        let plain = "auth: Bearer ghp_abcdefghijklmnop1234 password=1234";
        assert_eq!(mask(plain, &secrets), plain);

        let long = format!("first line\n{}\nlast line\n", "가".repeat(3000));
        let shown = stderr_text(long.as_bytes(), &[]);
        assert_eq!(shown.chars().count(), STDERR_SHOWN_CHARS);
        assert!(shown.ends_with("last line") && !shown.contains("first"));
        // A value that starts before the shown part is not shown in part.
        let secret = "s".repeat(64);
        let text = format!("{}{secret}{}", "x".repeat(100), "y".repeat(1990));
        let shown = stderr_text(text.as_bytes(), &[&secret]);
        assert!(!shown.contains("sss"), "{}", &shown[..40]);
        // Control characters do not reach the state.
        assert_eq!(
            stderr_text(b"\x1b[31mred\x1b[0m\r\nline\x00 two\n", &[]),
            "[31mred[0m\nline two"
        );
    }

    // ------------------------------------------------------------ stdio

    fn stdio_target(mode: FakeMode, env: &[(&str, &str)]) -> Target {
        let line = super::super::model::join_command_line(
            &fake_server().to_string_lossy(),
            &[mode.arg().to_owned()],
        );
        let env: serde_json::Map<String, serde_json::Value> = env
            .iter()
            .map(|(name, value)| ((*name).to_owned(), json!(value)))
            .collect();
        let input: ServerInput = serde_json::from_value(json!({"transport": {
            "kind": "stdio", "command_line": line, "env": env}}))
        .unwrap();
        let (server, values) = input.normalize(true).unwrap();
        Target {
            name: "fake".into(),
            server,
            values,
        }
    }

    fn limits() -> Limits {
        Limits {
            startup: Duration::from_secs(15),
            test: Duration::from_secs(15),
            ..Limits::default()
        }
    }

    fn inspect_stdio(target: &Target, limits: &Limits) -> Result<Vec<Tool>, Failure> {
        let cancel = Arc::new(AtomicBool::new(false));
        let env = Env {
            net: &Net::default(),
            limits,
            cancel: &cancel,
        };
        inspect(&env, target, None)
    }

    #[test]
    fn a_stdio_server_is_initialized_and_its_tools_listed_with_their_schemas() {
        let tools = inspect_stdio(&stdio_target(FakeMode::Ok, &[]), &limits()).unwrap();
        // Two pages: the cursor of the first was sent back.
        assert_eq!(
            serde_json::to_value(&tools).unwrap(),
            json!([
                {"name": "echo", "title": "Echo", "description": "Echoes the text.",
                 "inputSchema": {"type": "object",
                    "properties": {"text": {"type": "string"}}, "required": ["text"]}},
                {"name": "add", "description": "Adds two numbers.",
                 "inputSchema": {"type": "object", "required": ["a", "b"]}},
                {"name": "now", "inputSchema": {"type": "object"}},
            ])
        );
        // Older versions of the protocol are gone on with, an unknown one
        // is not.
        assert_eq!(
            inspect_stdio(&stdio_target(FakeMode::OldVersion, &[]), &limits())
                .unwrap()
                .len(),
            3
        );
        let failure =
            inspect_stdio(&stdio_target(FakeMode::BadVersion, &[]), &limits()).unwrap_err();
        assert_eq!(
            failure.text,
            "MCP 서버의 프로토콜 버전(1999-01-01)을 지원하지 않습니다."
        );
        assert_eq!(failure.kind, FailureKind::Other);
        assert_gone(&failure.stderr, 1);
    }

    #[test]
    fn what_a_server_writes_besides_its_messages_is_skipped() {
        // Lines that are not JSON come before every answer; the server also
        // asks and announces things of its own.
        for mode in [FakeMode::Noisy, FakeMode::Chatty] {
            let target = stdio_target(mode, &[]);
            let tools = inspect_stdio(&target, &limits()).unwrap();
            assert_eq!(tools.len(), 3, "{mode:?}");
        }
        // A test only initializes: no tool is asked for.
        let cancel = Arc::new(AtomicBool::new(false));
        let limits = limits();
        let env = Env {
            net: &Net::default(),
            limits: &limits,
            cancel: &cancel,
        };
        test(&env, &stdio_target(FakeMode::ListFails, &[]), None).unwrap();
        let failure = inspect_stdio(&stdio_target(FakeMode::ListFails, &[]), &limits).unwrap_err();
        assert_eq!(
            failure.text,
            "MCP 서버가 tools/list 요청을 거절했습니다(-32603): tools are broken"
        );
    }

    #[test]
    fn a_command_that_does_not_start_shows_what_it_wrote() {
        let missing = Target {
            name: "missing".into(),
            server: Server {
                enabled: true,
                transport: Transport::Stdio {
                    command: r"C:\naru-no-such-folder\no-such-mcp-server.exe".into(),
                    args: Vec::new(),
                    env_names: Vec::new(),
                },
            },
            values: Values::new(),
        };
        let failure = inspect_stdio(&missing, &limits()).unwrap_err();
        assert_eq!(failure.kind, FailureKind::StdioStart);
        assert!(
            failure.text.starts_with("명령을 실행하지 못했습니다: "),
            "{}",
            failure.text
        );
        let status = failure_status(&failure, false, false);
        assert_eq!(status.status, Status::InvalidServer);
        assert_eq!(status.message.as_deref(), Some(failure.text.as_str()));

        // It started and left before it answered: its last words are shown,
        // without the value it was given.
        let secret = "naru-test-env-value-1234";
        let target = stdio_target(FakeMode::Exit3, &[("NARU_FAKE_SETTING", secret)]);
        let failure = inspect_stdio(&target, &limits()).unwrap_err();
        assert_eq!(failure.kind, FailureKind::StdioStart);
        assert_eq!(
            failure.text,
            "MCP 서버가 응답을 마치기 전에 종료되었습니다(종료 코드 3)."
        );
        let status = failure_status(&failure, false, false);
        let message = status.message.unwrap();
        assert!(message.contains("leaving with code 3"), "{message}");
        assert!(
            message.contains("env NARU_FAKE_SETTING=[가림]"),
            "{message}"
        );
        assert!(!message.contains(secret));
        assert_eq!(status.status, Status::InvalidServer);
    }

    #[test]
    fn a_server_that_hangs_is_given_up_at_the_limit_and_its_process_tree_ended() {
        // The server starts a child of its own and then answers nothing.
        let short = Limits {
            startup: Duration::from_secs(2),
            ..Limits::default()
        };
        // The fake server is built before the time is taken.
        let target = stdio_target(FakeMode::HangWithChild, &[]);
        let started = Instant::now();
        let failure = inspect_stdio(&target, &short).unwrap_err();
        assert_eq!(failure.kind, FailureKind::Timeout);
        assert!(started.elapsed() < Duration::from_secs(10));
        // The server and its child both reported their ids; both are gone.
        assert_gone(&failure.stderr, 2);
        assert_eq!(
            failure_status(&failure, false, false).message.as_deref(),
            Some(TIMED_OUT)
        );

        // The children of a server end with a connection that worked too:
        // the server tells their ids as a tool's description.
        let tools = inspect_stdio(&stdio_target(FakeMode::OkWithChild, &[]), &limits()).unwrap();
        let reported = tools[0].description.clone().unwrap();
        assert_eq!(pids(&reported).len(), 2, "{reported}");
        assert_gone(&reported, 2);
    }

    #[test]
    fn a_cancelled_connection_ends_the_server_at_once() {
        let target = stdio_target(FakeMode::HangWithChild, &[]);
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(700));
            flag.store(true, Ordering::Release);
        });
        let limits = limits();
        let env = Env {
            net: &Net::default(),
            limits: &limits,
            cancel: &cancel,
        };
        let started = Instant::now();
        let failure = inspect(&env, &target, None).unwrap_err();
        canceller.join().unwrap();
        assert_eq!(failure.kind, FailureKind::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(8));
        assert_gone(&failure.stderr, 2);
    }
}
