//! A fake remote MCP server with its own OAuth authorization server, on
//! 127.0.0.1 only. The tests of `naru_browser::mcp_client` run it inside the
//! test process (`src/mcp_client/test_support.rs` includes this file), and
//! `fake_mcp_server http` runs it as a program for checking Naru by hand.
//!
//! [`HttpServer`] is a small HTTP/1.1 server: one request per connection,
//! answered by a function, with event streams that stay open. [`Remote`]
//! puts an MCP endpoint and the OAuth endpoints on it; [`Options`] says how
//! each of them behaves.

#![allow(dead_code)]

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
    thread::JoinHandle,
    time::Duration,
};

// ---------------------------------------------------------------- HTTP

/// One request as the server saw it.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    /// Lower-case names.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    pub fn form(&self) -> HashMap<String, String> {
        url::form_urlencoded::parse(&self.body)
            .into_owned()
            .collect()
    }

    /// The JSON-RPC method of the body.
    pub fn rpc(&self) -> String {
        self.json()["method"].as_str().unwrap_or("").to_owned()
    }

    pub fn bearer(&self) -> Option<&str> {
        self.header("authorization")?.strip_prefix("Bearer ")
    }
}

/// What writes an event stream; it returns when the stream is to end.
pub type StreamWriter = Box<dyn FnOnce(&mut Stream) + Send>;

pub enum Reply {
    Full {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// A `text/event-stream` that stays open while the function runs.
    Stream {
        headers: Vec<(String, String)>,
        write: StreamWriter,
    },
}

impl Reply {
    pub fn status(status: u16) -> Self {
        Self::Full {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn text(status: u16, kind: &str, body: impl Into<Vec<u8>>) -> Self {
        Self::Full {
            status,
            headers: vec![("Content-Type".into(), kind.into())],
            body: body.into(),
        }
    }

    pub fn json(status: u16, body: Value) -> Self {
        Self::text(status, "application/json", body.to_string())
    }

    pub fn redirect(location: &str) -> Self {
        Self::status(302).with("Location", location)
    }

    pub fn stream(write: impl FnOnce(&mut Stream) + Send + 'static) -> Self {
        Self::Stream {
            headers: Vec::new(),
            write: Box::new(write),
        }
    }

    pub fn with(mut self, name: &str, value: &str) -> Self {
        let (Self::Full { headers, .. } | Self::Stream { headers, .. }) = &mut self;
        headers.push((name.to_owned(), value.to_owned()));
        self
    }
}

/// An event stream that is being written.
pub struct Stream<'a> {
    socket: &'a mut TcpStream,
    stop: &'a AtomicBool,
}

impl Stream<'_> {
    /// Writes the text as it is; `false` when the client is gone.
    pub fn raw(&mut self, text: &str) -> bool {
        self.socket.write_all(text.as_bytes()).is_ok() && self.socket.flush().is_ok()
    }

    pub fn event(&mut self, id: Option<&str>, data: &str) -> bool {
        let id = id.map(|id| format!("id: {id}\n")).unwrap_or_default();
        self.raw(&format!("{id}data: {data}\n\n"))
    }

    /// Keeps the stream open until the client closes it or the server ends.
    pub fn hold(&mut self) {
        let _ = self
            .socket
            .set_read_timeout(Some(Duration::from_millis(50)));
        let mut byte = [0u8; 64];
        while !self.stop.load(Ordering::Acquire) {
            match self.socket.read(&mut byte) {
                Ok(0) => return,
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => return,
            }
        }
    }
}

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        302 => "Found",
        307 => "Temporary Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).ok()?;
    let mut parts = first.split_whitespace();
    let (method, target) = (parts.next()?.to_owned(), parts.next()?.to_owned());
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':')?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
    let length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).ok()?;
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    Some(Request {
        method,
        path: path.to_owned(),
        query: url::form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect(),
        headers,
        body,
    })
}

fn serve(
    mut stream: TcpStream,
    handler: &(dyn Fn(&Request) -> Reply + Send + Sync),
    stop: &AtomicBool,
) {
    let Some(request) = read_request(&mut stream) else {
        return;
    };
    let head = |status: u16, headers: &[(String, String)]| {
        let mut head = format!("HTTP/1.1 {status} {}\r\n", status_text(status));
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head
    };
    match handler(&request) {
        Reply::Full {
            status,
            headers,
            body,
        } => {
            let head = format!(
                "{}Content-Length: {}\r\nConnection: close\r\n\r\n",
                head(status, &headers),
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
        Reply::Stream { headers, write } => {
            let head = format!(
                "{}Content-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                head(200, &headers)
            );
            if stream.write_all(head.as_bytes()).is_ok() && stream.flush().is_ok() {
                write(&mut Stream {
                    socket: &mut stream,
                    stop,
                });
            }
        }
    }
}

/// A local HTTP/1.1 server on 127.0.0.1: one request per connection, each
/// on a thread of its own. It ends when it is dropped.
pub struct HttpServer {
    pub port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl HttpServer {
    /// `port` 0 takes any free port.
    pub fn start(
        port: u16,
        handler: impl Fn(&Request) -> Reply + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let handler: Arc<dyn Fn(&Request) -> Reply + Send + Sync> = Arc::new(handler);
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stopping.load(Ordering::Acquire) {
                    return;
                }
                let Ok(stream) = stream else { continue };
                let (handler, stop) = (handler.clone(), stopping.clone());
                std::thread::spawn(move || serve(stream, &*handler, &stop));
            }
        });
        Ok(Self {
            port,
            stop,
            thread: Some(thread),
        })
    }

    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wakes the accept loop.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// ---------------------------------------------------------------- remote

/// Where the metadata of the protected resource is published.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceMetadata {
    /// `/.well-known/oauth-protected-resource/mcp`.
    AtPath,
    /// `/.well-known/oauth-protected-resource` only.
    AtRoot,
    Missing,
}

/// How the authorization server publishes its metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metadata {
    /// `/.well-known/oauth-authorization-server`.
    OAuth,
    /// `/.well-known/openid-configuration` only.
    OpenId,
    /// None at all: the default endpoints `/authorize`, `/token` and
    /// `/register` are all there is.
    Missing,
    /// Published with another issuer than the server's.
    WrongIssuer,
    /// Every metadata address answers 500.
    Broken,
}

/// What the authorization page does with a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approval {
    /// Sends the browser straight back with a code.
    Auto,
    /// Sends it back with `error=access_denied`.
    Deny,
    /// Shows a page with an "approve" and a "deny" link.
    Page,
}

#[derive(Clone, Debug)]
pub struct Options {
    /// The MCP endpoint wants a bearer token.
    pub auth: bool,
    /// The 401 names where the resource metadata is.
    pub challenge_metadata: bool,
    /// The 401 names a scope.
    pub challenge_scope: Option<String>,
    pub resource_metadata: ResourceMetadata,
    /// The `resource` of the resource metadata; the MCP address when unset.
    pub resource: Option<String>,
    pub scopes_supported: Option<Vec<String>>,
    pub metadata: Metadata,
    /// The path of the issuer below the server, `""` or `"/tenant"`.
    pub issuer_path: String,
    /// Dynamic client registration is offered.
    pub registration: bool,
    /// A registered client gets a secret.
    pub registration_secret: bool,
    pub auth_methods: Vec<String>,
    pub pkce_methods: Option<Vec<String>>,
    pub response_types: Vec<String>,
    /// The metadata says callbacks carry `iss`.
    pub iss_supported: bool,
    /// The `iss` of the callback: `Some("")` is the right issuer.
    pub callback_iss: Option<String>,
    pub issue_refresh: bool,
    /// The token response names the scope.
    pub token_scope: bool,
    /// The OAuth error every refresh ends with.
    pub refresh_error: Option<String>,
    /// The OAuth error every code exchange ends with.
    pub exchange_error: Option<String>,
    /// A token without this scope gets 403 `insufficient_scope`.
    pub required_scope: Option<String>,
    pub approval: Approval,
    /// The client the user registered by hand: its id and secret. No other
    /// client is accepted then.
    pub client: Option<(String, Option<String>)>,
    /// POST requests are answered with an event stream.
    pub sse: bool,
    /// GET opens a stream of the server's own; otherwise 405.
    pub stream: bool,
    /// The server hands out a session id.
    pub session: bool,
    /// The MCP endpoint answers 401 whatever the token is.
    pub reject_tokens: bool,
    /// The addresses of the resource metadata answer with a redirect.
    pub redirect_resource_metadata: bool,
    /// The addresses of the authorization server's metadata answer with a
    /// redirect.
    pub redirect_server_metadata: bool,
    /// A header every MCP request has to carry (lower-case name, value);
    /// 401 without it.
    pub required_header: Option<(String, String)>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            auth: true,
            challenge_metadata: true,
            challenge_scope: None,
            resource_metadata: ResourceMetadata::AtPath,
            resource: None,
            scopes_supported: None,
            metadata: Metadata::OAuth,
            issuer_path: String::new(),
            registration: true,
            registration_secret: false,
            auth_methods: vec!["none".into(), "client_secret_basic".into()],
            pkce_methods: Some(vec!["S256".into()]),
            response_types: vec!["code".into()],
            iss_supported: false,
            callback_iss: None,
            issue_refresh: true,
            token_scope: true,
            refresh_error: None,
            exchange_error: None,
            required_scope: None,
            approval: Approval::Auto,
            client: None,
            sse: false,
            stream: false,
            session: true,
            reject_tokens: false,
            redirect_resource_metadata: false,
            redirect_server_metadata: false,
            required_header: None,
        }
    }
}

#[derive(Clone, Debug)]
struct Grant {
    client_id: String,
    challenge: String,
    redirect_uri: String,
    scope: Option<String>,
}

/// What the remote knows and saw.
pub struct RemoteState {
    pub options: Options,
    pub requests: Vec<Request>,
    /// The bodies of the client registrations.
    pub registrations: Vec<Value>,
    /// The parameters of the authorization requests.
    pub authorizations: Vec<HashMap<String, String>>,
    /// The token requests: their form and their `Authorization` header.
    pub token_requests: Vec<(HashMap<String, String>, Option<String>)>,
    /// Client id → secret.
    clients: HashMap<String, Option<String>>,
    codes: HashMap<String, Grant>,
    /// Access token → scope.
    access: HashMap<String, String>,
    /// Refresh token → (client, scope).
    refresh: HashMap<String, (String, String)>,
    counter: u32,
    pub deleted_sessions: u32,
}

impl RemoteState {
    fn next(&mut self, kind: &str) -> String {
        self.counter += 1;
        format!("fake-{kind}-{}", self.counter)
    }

    /// Makes every access token handed out so far worthless, as if it had
    /// run out.
    pub fn expire_access_tokens(&mut self) {
        self.access.clear();
    }

    pub fn forget_refresh_tokens(&mut self) {
        self.refresh.clear();
    }

    pub fn forget_clients(&mut self) {
        self.clients.clear();
    }

    pub fn valid_access_tokens(&self) -> Vec<String> {
        let mut tokens: Vec<String> = self.access.keys().cloned().collect();
        tokens.sort();
        tokens
    }

    /// The requests of one method to one path.
    pub fn seen(&self, method: &str, path: &str) -> Vec<Request> {
        self.requests
            .iter()
            .filter(|request| request.method == method && request.path == path)
            .cloned()
            .collect()
    }
}

/// The fake MCP server and its authorization server.
pub struct Remote {
    pub http: HttpServer,
    pub state: Arc<Mutex<RemoteState>>,
}

pub const MCP_PATH: &str = "/mcp";

impl Remote {
    pub fn start(port: u16, options: Options) -> std::io::Result<Self> {
        let state = Arc::new(Mutex::new(RemoteState {
            options,
            requests: Vec::new(),
            registrations: Vec::new(),
            authorizations: Vec::new(),
            token_requests: Vec::new(),
            clients: HashMap::new(),
            codes: HashMap::new(),
            access: HashMap::new(),
            refresh: HashMap::new(),
            counter: 0,
            deleted_sessions: 0,
        }));
        let shared = state.clone();
        let http = HttpServer::start(port, move |request| {
            let host = request.header("host").unwrap_or("127.0.0.1").to_owned();
            let origin = format!("http://{host}");
            let mut state = shared.lock().unwrap_or_else(|error| error.into_inner());
            state.requests.push(request.clone());
            respond(&mut state, &origin, request)
        })?;
        Ok(Self { http, state })
    }

    pub fn lock(&self) -> MutexGuard<'_, RemoteState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub fn origin(&self) -> String {
        self.http.origin()
    }

    pub fn mcp_url(&self) -> String {
        format!("{}{MCP_PATH}", self.origin())
    }

    pub fn issuer(&self) -> String {
        format!("{}{}", self.origin(), self.lock().options.issuer_path)
    }
}

fn oauth_error(status: u16, code: &str) -> Reply {
    Reply::json(
        status,
        json!({"error": code, "error_description": format!("fake {code}")}),
    )
}

fn metadata(options: &Options, origin: &str) -> Value {
    let issuer = match options.metadata {
        Metadata::WrongIssuer => "https://another-issuer.example".to_owned(),
        _ => format!("{origin}{}", options.issuer_path),
    };
    let base = format!("{origin}{}", options.issuer_path);
    let mut value = json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"),
        "response_types_supported": options.response_types,
        "token_endpoint_auth_methods_supported": options.auth_methods,
        "authorization_response_iss_parameter_supported": options.iss_supported,
    });
    if options.registration {
        value["registration_endpoint"] = json!(format!("{base}/register"));
    }
    if let Some(methods) = &options.pkce_methods {
        value["code_challenge_methods_supported"] = json!(methods);
    }
    value
}

/// The client a token request comes from, when it proves to be one the
/// server knows.
fn token_client(
    state: &RemoteState,
    request: &Request,
    form: &HashMap<String, String>,
) -> Option<String> {
    let basic = request
        .header("authorization")
        .and_then(|value| value.strip_prefix("Basic "))
        .and_then(|pair| base64::engine::general_purpose::STANDARD.decode(pair).ok())
        .and_then(|pair| String::from_utf8(pair).ok())
        .and_then(|pair| {
            pair.split_once(':')
                .map(|(id, secret)| (id.to_owned(), Some(secret.to_owned())))
        });
    let (id, secret) = basic.or_else(|| {
        Some((
            form.get("client_id")?.clone(),
            form.get("client_secret").cloned(),
        ))
    })?;
    let known = match &state.options.client {
        Some((expected, expected_secret)) => expected == &id && expected_secret == &secret,
        None => state
            .clients
            .get(&id)
            .is_some_and(|registered| registered.is_none() || registered == &secret),
    };
    known.then_some(id)
}

fn token_response(state: &mut RemoteState, client: &str, scope: &str, refresh: bool) -> Reply {
    let access = state.next("access");
    state.access.insert(access.clone(), scope.to_owned());
    let mut body = json!({"access_token": access, "token_type": "Bearer", "expires_in": 3600});
    if state.options.token_scope && !scope.is_empty() {
        body["scope"] = json!(scope);
    }
    if refresh {
        let token = state.next("refresh");
        state
            .refresh
            .insert(token.clone(), (client.to_owned(), scope.to_owned()));
        body["refresh_token"] = json!(token);
    }
    Reply::json(200, body)
}

fn tools() -> Value {
    json!({"tools": [
        {"name": "echo", "title": "Echo", "description": "Echoes the text.",
         "inputSchema": {"type": "object",
            "properties": {"text": {"type": "string"}}, "required": ["text"]}},
        {"name": "add", "description": "Adds two numbers.",
         "inputSchema": {"type": "object", "required": ["a", "b"]}},
    ]})
}

fn mcp(state: &mut RemoteState, origin: &str, request: &Request) -> Reply {
    let options = state.options.clone();
    if let Some((name, value)) = &options.required_header {
        if request.header(name) != Some(value.as_str()) {
            return Reply::status(401);
        }
    }
    if options.auth {
        let challenge = |extra: &str| {
            let mut value = String::from("Bearer realm=\"fake\"");
            if options.challenge_metadata {
                value.push_str(&format!(
                    ", resource_metadata=\"{origin}/.well-known/oauth-protected-resource{MCP_PATH}\""
                ));
            }
            if let Some(scope) = &options.challenge_scope {
                value.push_str(&format!(", scope=\"{scope}\""));
            }
            value.push_str(extra);
            value
        };
        let scope = request.bearer().and_then(|token| state.access.get(token));
        let Some(scope) = scope.filter(|_| !options.reject_tokens) else {
            return Reply::status(401).with("WWW-Authenticate", &challenge(""));
        };
        if let Some(required) = &options.required_scope {
            if !scope.split_whitespace().any(|part| part == required) {
                return Reply::status(403).with(
                    "WWW-Authenticate",
                    &format!("Bearer error=\"insufficient_scope\", scope=\"{required}\""),
                );
            }
        }
    }
    match request.method.as_str() {
        "DELETE" => {
            state.deleted_sessions += 1;
            Reply::status(204)
        }
        "GET" if options.stream => Reply::stream(|stream| {
            stream.raw(": connected\n\n");
            stream.hold();
        }),
        "GET" => Reply::status(405),
        "POST" => {
            let message = request.json();
            let id = message["id"].clone();
            let result = match message["method"].as_str() {
                Some("initialize") => json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "naru-fake-remote", "version": "0.0.1"},
                }),
                Some("tools/list") => tools(),
                Some("ping") => json!({}),
                // Notifications and answers.
                _ if id.is_null() || message.get("method").is_none() => return Reply::status(202),
                _ => {
                    return Reply::json(
                        200,
                        json!({"jsonrpc": "2.0", "id": id,
                        "error": {"code": -32601, "message": "Method not found"}}),
                    )
                }
            };
            let answer = json!({"jsonrpc": "2.0", "id": id, "result": result});
            let mut reply = if options.sse {
                Reply::stream(move |stream| {
                    stream.event(Some("1"), &answer.to_string());
                })
            } else {
                Reply::json(200, answer)
            };
            if options.session && message["method"] == "initialize" {
                reply = reply.with("Mcp-Session-Id", "fake-session-1");
            }
            reply
        }
        _ => Reply::status(405),
    }
}

fn authorize(
    state: &mut RemoteState,
    origin: &str,
    request: &Request,
    decided: Option<bool>,
) -> Reply {
    let parameters: HashMap<String, String> = request.query.iter().cloned().collect();
    state.authorizations.push(parameters.clone());
    let get = |key: &str| parameters.get(key).cloned().unwrap_or_default();
    let client = get("client_id");
    let known = match &state.options.client {
        Some((expected, _)) => expected == &client,
        None => state.clients.contains_key(&client),
    };
    if !known
        || get("response_type") != "code"
        || get("code_challenge_method") != "S256"
        || get("code_challenge").is_empty()
        || get("redirect_uri").is_empty()
    {
        return Reply::text(400, "text/plain", "bad authorization request");
    }
    let approve = match (decided, state.options.approval) {
        (Some(approve), _) => approve,
        (None, Approval::Auto) => true,
        (None, Approval::Deny) => false,
        (None, Approval::Page) => {
            let query = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(request.query.iter())
                .finish();
            let base = format!("{origin}{}", state.options.issuer_path);
            return Reply::text(
                200,
                "text/html; charset=utf-8",
                format!(
                    "<!doctype html><meta charset=\"utf-8\"><title>Fake authorization</title>\
                     <h1>Fake authorization server</h1>\
                     <p>Client <code>{}</code> asks for access.</p>\
                     <p><a id=\"approve\" href=\"{base}/authorize/approve?{query}\">Approve</a> \
                     <a id=\"deny\" href=\"{base}/authorize/deny?{query}\">Deny</a></p>",
                    client.replace('<', "&lt;")
                ),
            );
        }
    };
    let mut back = match url::Url::parse(&get("redirect_uri")) {
        Ok(url) => url,
        Err(_) => return Reply::text(400, "text/plain", "bad redirect_uri"),
    };
    {
        let mut query = back.query_pairs_mut();
        if approve {
            let code = state.next("code");
            state.codes.insert(
                code.clone(),
                Grant {
                    client_id: client,
                    challenge: get("code_challenge"),
                    redirect_uri: get("redirect_uri"),
                    scope: parameters.get("scope").cloned(),
                },
            );
            query.append_pair("code", &code);
        } else {
            query.append_pair("error", "access_denied");
        }
        if let Some(state_parameter) = parameters.get("state") {
            query.append_pair("state", state_parameter);
        }
        match state.options.callback_iss.as_deref() {
            Some("") => {
                query.append_pair("iss", &format!("{origin}{}", state.options.issuer_path));
            }
            Some(iss) => {
                query.append_pair("iss", iss);
            }
            None => {}
        }
    }
    Reply::redirect(back.as_str())
}

fn token(state: &mut RemoteState, request: &Request) -> Reply {
    let form = request.form();
    state.token_requests.push((
        form.clone(),
        request.header("authorization").map(str::to_owned),
    ));
    let Some(client) = token_client(state, request, &form) else {
        return oauth_error(401, "invalid_client");
    };
    let get = |key: &str| form.get(key).cloned().unwrap_or_default();
    match get("grant_type").as_str() {
        "authorization_code" => {
            if let Some(error) = state.options.exchange_error.clone() {
                return oauth_error(400, &error);
            }
            // A code is good for one exchange.
            let Some(grant) = state.codes.remove(&get("code")) else {
                return oauth_error(400, "invalid_grant");
            };
            let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(get("code_verifier").as_bytes()));
            if grant.client_id != client
                || grant.challenge != challenge
                || grant.redirect_uri != get("redirect_uri")
            {
                return oauth_error(400, "invalid_grant");
            }
            let refresh = state.options.issue_refresh;
            token_response(
                state,
                &client,
                grant.scope.as_deref().unwrap_or(""),
                refresh,
            )
        }
        "refresh_token" => {
            if let Some(error) = state.options.refresh_error.clone() {
                return if error == "server_error" {
                    Reply::text(503, "text/html", "<html>down</html>")
                } else {
                    oauth_error(400, &error)
                };
            }
            match state.refresh.get(&get("refresh_token")).cloned() {
                Some((owner, scope)) if owner == client => {
                    // The refresh token stays good: the response has none.
                    token_response(state, &client, &scope, false)
                }
                _ => oauth_error(400, "invalid_grant"),
            }
        }
        _ => oauth_error(400, "unsupported_grant_type"),
    }
}

fn respond(state: &mut RemoteState, origin: &str, request: &Request) -> Reply {
    let options = state.options.clone();
    let issuer_path = options.issuer_path.clone();
    let path = request.path.as_str();
    let endpoint = |name: &str| format!("{issuer_path}{name}");

    // The protected resource.
    let at_path = format!("/.well-known/oauth-protected-resource{MCP_PATH}");
    let published = match options.resource_metadata {
        ResourceMetadata::AtPath => path == at_path,
        ResourceMetadata::AtRoot => path == "/.well-known/oauth-protected-resource",
        ResourceMetadata::Missing => false,
    };
    let resource_path = path == at_path || path == "/.well-known/oauth-protected-resource";
    if options.redirect_resource_metadata && resource_path {
        return Reply::redirect(&format!("{origin}/elsewhere"));
    }
    if published && request.method == "GET" {
        let mut value = json!({
            "resource": options.resource.clone().unwrap_or(format!("{origin}{MCP_PATH}")),
            "authorization_servers": [format!("{origin}{issuer_path}")],
        });
        if let Some(scopes) = &options.scopes_supported {
            value["scopes_supported"] = json!(scopes);
        }
        return Reply::json(200, value);
    }

    // The authorization server's metadata.
    let oauth_metadata = format!("/.well-known/oauth-authorization-server{issuer_path}");
    let openid_metadata = format!("/.well-known/openid-configuration{issuer_path}");
    let openid_suffix = format!("{issuer_path}/.well-known/openid-configuration");
    if path == oauth_metadata || path == openid_metadata || path == openid_suffix {
        if options.redirect_server_metadata {
            return Reply::redirect(&format!("{origin}/elsewhere"));
        }
        return match options.metadata {
            Metadata::Broken => Reply::status(500),
            Metadata::Missing => Reply::status(404),
            Metadata::OAuth | Metadata::WrongIssuer if path == oauth_metadata => {
                Reply::json(200, metadata(&options, origin))
            }
            Metadata::OpenId if path == openid_metadata => {
                Reply::json(200, metadata(&options, origin))
            }
            _ => Reply::status(404),
        };
    }

    if path == MCP_PATH {
        return mcp(state, origin, request);
    }
    if path == endpoint("/register") && request.method == "POST" {
        if !options.registration {
            return Reply::status(404);
        }
        let body = request.json();
        state.registrations.push(body.clone());
        let id = state.next("client");
        let secret = options.registration_secret.then(|| state.next("secret"));
        state.clients.insert(id.clone(), secret.clone());
        let mut answer = body;
        answer["client_id"] = json!(id);
        answer["client_id_issued_at"] = json!(1_794_500_000);
        if let Some(secret) = secret {
            answer["client_secret"] = json!(secret);
            answer["token_endpoint_auth_method"] = json!("client_secret_basic");
        }
        return Reply::json(201, answer);
    }
    if request.method == "GET" {
        if path == endpoint("/authorize") {
            return authorize(state, origin, request, None);
        }
        if path == endpoint("/authorize/approve") {
            return authorize(state, origin, request, Some(true));
        }
        if path == endpoint("/authorize/deny") {
            return authorize(state, origin, request, Some(false));
        }
    }
    if path == endpoint("/token") && request.method == "POST" {
        return token(state, request);
    }
    Reply::status(404)
}
