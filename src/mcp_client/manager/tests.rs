//! The commands end to end, against the fake stdio server and against the
//! fake remote server with its authorization server (127.0.0.1 only). The
//! test is the user's browser: it asks for the authorization address and
//! follows the redirect to the callback itself.

use super::super::{
    connection::{AUTH_BEFORE_TOOLS, AUTH_REJECTED, BAD_HANDSHAKE, REQUIRES_AUTH, UNREACHABLE},
    credentials::{CLEANUP_FILE_NAME, FILE_NAME as CREDENTIALS_FILE},
    net::REDIRECT_REFUSED,
    oauth::{
        ISSUER_MISMATCH, NO_CODE_RESPONSE_TYPE, NO_REGISTRATION, NO_S256, RESOURCE_MISMATCH,
        UNSAFE_OAUTH_ENDPOINT,
    },
    store::{FILE_NAME as SERVERS_FILE, VALUES_FILE_NAME},
    test_support::{
        fake_remote::{Approval, Metadata, Options, Remote, ResourceMetadata},
        fake_server, free_port, FakeMode, TestDir,
    },
};
use super::*;
use crate::ai::credentials::protect;
use base64::Engine as _;
use std::{collections::HashMap, sync::mpsc::Sender};

mod sessions;

const WAIT: Duration = Duration::from_secs(30);

fn limits() -> Limits {
    Limits {
        startup: Duration::from_secs(15),
        test: Duration::from_secs(15),
        oauth_request: Duration::from_secs(15),
        reconnect_base: Duration::from_millis(20),
        reconnect_max: Duration::from_millis(80),
        ..Limits::default()
    }
}

/// The commands of one profile, with a callback port of its own.
struct Harness {
    dir: TestDir,
    mcp: Mcp,
    events: Receiver<McpEvent>,
    port: u16,
}

impl Harness {
    fn new() -> Self {
        Self::with(limits())
    }

    fn with(limits: Limits) -> Self {
        Self::open(TestDir::new(), free_port(), limits)
    }

    fn open(dir: TestDir, port: u16, limits: Limits) -> Self {
        let mcp = Mcp::load(
            &dir.0,
            Config {
                callback_port: port,
                limits,
            },
        );
        let (sender, events) = mpsc::channel();
        let sender: Mutex<Sender<McpEvent>> = Mutex::new(sender);
        mcp.set_sink(Arc::new(move |event| {
            let _ = sender.lock().unwrap().send(event);
        }));
        Self {
            dir,
            mcp,
            events,
            port,
        }
    }

    /// A new start of Naru with the same profile.
    fn restart(self) -> Self {
        let Self { dir, mcp, port, .. } = self;
        mcp.shutdown();
        drop(mcp);
        Self::open(dir, port, limits())
    }

    /// What a command answers, once its job has ended.
    fn finish(&self, started: Result<Started, String>) -> Result<Value, String> {
        match started? {
            Started::Done(fields) => Ok(fields),
            Started::Job(id) => loop {
                let event = self.events.recv_timeout(WAIT).expect("the job ends");
                if let Some((done, result)) = event.done {
                    if done == id {
                        return result;
                    }
                }
            },
        }
    }

    fn view(&self) -> Value {
        serde_json::to_value(self.mcp.view()).unwrap()
    }

    fn server(&self, name: &str) -> Value {
        self.view()["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|server| server["name"] == name)
            .unwrap_or_else(|| panic!("no server {name}"))
            .clone()
    }

    fn connection(&self, name: &str) -> Value {
        self.server(name)["connection"].clone()
    }

    fn save_as(
        &self,
        previous: Option<&str>,
        name: &str,
        server: Value,
        secret: Option<&str>,
    ) -> Result<Value, String> {
        let input: ServerInput = serde_json::from_value(server).unwrap();
        let secret = secret.map(Secret::from);
        self.finish(self.mcp.save(previous, name, input, secret.as_ref()))
    }

    fn save(&self, name: &str, transport: Value) -> Value {
        self.save_as(None, name, json!({"transport": transport}), None)
            .unwrap()
    }

    fn connect(&self, name: &str) -> Value {
        self.finish(self.mcp.connect(name)).unwrap()["connection"].clone()
    }

    fn refresh(&self, name: &str) -> Value {
        self.finish(self.mcp.refresh(name)).unwrap()["connection"].clone()
    }

    fn cancel(&self, name: &str) -> Value {
        self.finish(self.mcp.cancel(name)).unwrap()["connection"].clone()
    }

    fn callback_url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp/oauth/callback", self.port)
    }

    /// The credential of a server as the sealed file holds it.
    fn credential(&self, name: &str) -> Value {
        let path = self.dir.0.join("ai").join(CREDENTIALS_FILE);
        let Ok(sealed) = std::fs::read(path) else {
            return Value::Null;
        };
        let plain: Value = serde_json::from_slice(&protect(&sealed, false).unwrap()).unwrap();
        plain["servers"][name].clone()
    }

    /// Whether the callback address is open: its port cannot be taken
    /// then. (Asking the port itself would take seconds to be refused.)
    fn listening(&self) -> bool {
        TcpListener::bind(("127.0.0.1", self.port)).is_err()
    }

    /// Waits until the callback address is closed.
    fn closed(&self) -> bool {
        let limit = Instant::now() + Duration::from_secs(5);
        while self.listening() {
            if Instant::now() >= limit {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }
}

/// What the browser of the user got.
struct Got {
    status: u16,
    location: Option<String>,
    body: String,
}

/// One GET, the way a browser's address bar sends it; redirects are not
/// followed.
fn get(url: &str) -> Got {
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap();
    let response = client.get(url).send().unwrap();
    Got {
        status: response.status().as_u16(),
        location: response
            .headers()
            .get("location")
            .map(|value| value.to_str().unwrap().to_owned()),
        body: response.text().unwrap(),
    }
}

/// The user opens the authorization address and the authorization server
/// sends the browser back to Naru.
fn approve(authorization_url: &str) -> Got {
    let sent_back = get(authorization_url);
    assert_eq!(sent_back.status, 302, "{}", sent_back.body);
    get(&sent_back.location.unwrap())
}

fn query(url: &str) -> HashMap<String, String> {
    Url::parse(url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

fn oauth_server(remote: &Remote) -> Value {
    json!({"kind": "streamable-http", "url": remote.mcp_url()})
}

fn stdio_server(mode: FakeMode) -> Value {
    json!({"kind": "stdio", "command_line": super::super::model::join_command_line(
        &fake_server().to_string_lossy(), &[mode.arg().to_owned()])})
}

fn remote(edit: impl FnOnce(&mut Options)) -> Remote {
    let mut options = Options::default();
    edit(&mut options);
    Remote::start(0, options).unwrap()
}

/// Saves an OAuth server, connects it and lets the user approve.
fn connected(harness: &Harness, remote: &Remote, name: &str) {
    harness.save(name, oauth_server(remote));
    let connection = harness.connect(name);
    assert_eq!(connection["status"], "connecting", "{connection}");
    let page = approve(connection["authorization_url"].as_str().unwrap());
    assert_eq!(page.status, 200, "{}", page.body);
    assert_eq!(harness.connection(name)["status"], "connected");
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

// ---------------------------------------------------------------- OAuth

#[test]
fn an_oauth_server_is_connected_from_discovery_to_cached_tools() {
    let remote = remote(|_| {});
    let harness = Harness::new();
    // Saving an OAuth server asks nothing of it.
    let saved = harness.save("Granola", oauth_server(&remote));
    assert_eq!(
        saved,
        json!({"name": "Granola", "enabled": true, "credential_error": null,
            "connection": {"status": "connect", "auth_status": "required",
                "message": null, "authorization_url": null}})
    );
    assert!(remote.lock().requests.is_empty());
    assert!(!harness.listening());

    let connection = harness.connect("Granola");
    assert_eq!(connection["status"], "connecting");
    assert_eq!(connection["auth_status"], "required");
    assert_eq!(connection["message"], Value::Null);
    let address = connection["authorization_url"].as_str().unwrap().to_owned();
    // The state shows the same while the user is away.
    assert_eq!(harness.connection("Granola"), connection);
    assert!(harness.listening());

    // Discovery: the resource metadata below the path of the server, then
    // the metadata of the authorization server it names.
    let (registration, client_id) = {
        let state = remote.lock();
        let asked: Vec<&str> = state
            .requests
            .iter()
            .map(|request| request.path.as_str())
            .collect();
        assert_eq!(
            asked,
            [
                "/.well-known/oauth-protected-resource/mcp",
                "/.well-known/oauth-authorization-server",
                "/register",
            ]
        );
        for request in &state.requests[..2] {
            assert_eq!(request.header("accept"), Some("application/json"));
            assert_eq!(request.header("mcp-protocol-version"), Some("2025-11-25"));
        }
        (state.registrations[0].clone(), "fake-client-1")
    };
    // Naru registers itself as a native client with the callback address.
    assert_eq!(
        registration,
        json!({"client_name": "Naru Browser", "redirect_uris": [harness.callback_url()],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"], "application_type": "native"})
    );
    // The authorization request: PKCE S256, a state, the resource.
    assert!(address.starts_with(&format!("{}/authorize?", remote.origin())));
    let parameters = query(&address);
    assert_eq!(parameters["response_type"], "code");
    assert_eq!(parameters["client_id"], client_id);
    assert_eq!(parameters["code_challenge_method"], "S256");
    assert_eq!(parameters["code_challenge"].len(), 43);
    assert_eq!(parameters["redirect_uri"], harness.callback_url());
    assert_eq!(parameters["resource"], remote.mcp_url());
    assert_eq!(parameters["state"].len(), 43);
    assert_eq!(
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&parameters["state"])
            .unwrap()
            .len(),
        32
    );
    assert!(!parameters.contains_key("scope") && !parameters.contains_key("prompt"));
    // The verifier waits in the sealed file, bound to the server.
    let waiting = harness.credential("Granola");
    assert_eq!(waiting["identity"], format!("{}|", remote.mcp_url()));
    assert_eq!(waiting["clientInformation"]["client_id"], client_id);
    assert_eq!(waiting["clientInformation"]["client_name"], "Naru Browser");
    assert_eq!(waiting["codeVerifier"].as_str().unwrap().len(), 43);
    assert!(waiting.get("tokens").is_none());

    // The user approves; the callback exchanges the code and inspects the
    // server before it answers.
    let page = approve(&address);
    assert_eq!(page.status, 200);
    assert!(
        page.body.contains("<title>나루 MCP 연결됨</title>"),
        "{}",
        page.body
    );
    let server = harness.server("Granola");
    assert_eq!(
        server["connection"],
        json!({"status": "connected", "auth_status": "authorized",
            "message": null, "authorization_url": null})
    );
    assert_eq!(server["tools_cached"], 2);
    assert!(server["refreshed_at_ms"].as_u64().unwrap() > 0);
    assert!(server["enabled"] == true);

    {
        let state = remote.lock();
        // The exchange: the code, the verifier of the challenge (the server
        // checked it), the same redirect address and resource.
        let (form, authorization) = &state.token_requests[0];
        assert_eq!(state.token_requests.len(), 1);
        assert_eq!(form["grant_type"], "authorization_code");
        assert_eq!(form["code"], "fake-code-2");
        assert_eq!(
            form["code_verifier"],
            waiting["codeVerifier"].as_str().unwrap()
        );
        assert_eq!(form["redirect_uri"], harness.callback_url());
        assert_eq!(form["resource"], remote.mcp_url());
        // A public client names itself in the form.
        assert_eq!(form["client_id"], client_id);
        assert!(!form.contains_key("client_secret") && authorization.is_none());
        // Every MCP request carried the token; discovery was done again
        // for the exchange.
        let mcp = state.seen("POST", "/mcp");
        assert_eq!(
            mcp.iter().map(|request| request.rpc()).collect::<Vec<_>>(),
            ["initialize", "notifications/initialized", "tools/list"]
        );
        assert!(mcp
            .iter()
            .all(|request| request.bearer() == Some("fake-access-3")));
        assert_eq!(
            state
                .seen("GET", "/.well-known/oauth-authorization-server")
                .len(),
            2
        );
        assert_eq!(state.registrations.len(), 1);
        assert_eq!(state.deleted_sessions, 1);
    }

    // What is kept: the client, the tokens as they came, no verifier.
    let credential = harness.credential("Granola");
    assert_eq!(
        credential["tokens"],
        json!({"access_token": "fake-access-3", "token_type": "Bearer", "expires_in": 3600,
            "refresh_token": "fake-refresh-4"})
    );
    assert!(credential.get("codeVerifier").is_none());
    assert_eq!(
        credential["clientInformation"],
        waiting["clientInformation"]
    );
    // Nothing of it is on the disk in plain text, nor in the state.
    let folder = harness.dir.0.join("ai");
    let state_text = harness.view().to_string();
    for secret in ["fake-access-3", "fake-refresh-4", "fake-client-1"] {
        for file in [CREDENTIALS_FILE, SERVERS_FILE] {
            assert!(
                !contains(&std::fs::read(folder.join(file)).unwrap(), secret),
                "{file}"
            );
        }
        assert!(!state_text.contains(secret), "{secret}");
    }

    // A state is good for one callback, and the address is closed again.
    assert!(harness.closed());
    let tools = harness.finish(harness.mcp.tools("Granola")).unwrap();
    assert_eq!(
        tools["tools"],
        json!([
            {"name": "echo", "title": "Echo", "description": "Echoes the text."},
            {"name": "add", "title": null, "description": "Adds two numbers."},
        ])
    );
    assert_eq!(tools["refreshed_at_ms"], server["refreshed_at_ms"]);

    // The next start knows the server as connected without asking it.
    let asked = remote.lock().requests.len();
    let harness = harness.restart();
    assert_eq!(harness.connection("Granola")["status"], "connected");
    assert_eq!(harness.connection("Granola")["auth_status"], "authorized");
    assert_eq!(remote.lock().requests.len(), asked);
}

#[test]
fn metadata_is_found_in_its_other_forms_or_the_default_endpoints_are_used() {
    // The resource metadata at the root only, an issuer with a path that
    // publishes OpenID metadata only.
    let nested = remote(|options| {
        options.resource_metadata = ResourceMetadata::AtRoot;
        options.metadata = Metadata::OpenId;
        options.issuer_path = "/tenant".into();
    });
    let harness = Harness::new();
    harness.save("nested", oauth_server(&nested));
    let connection = harness.connect("nested");
    assert_eq!(connection["status"], "connecting", "{connection}");
    let address = connection["authorization_url"].as_str().unwrap().to_owned();
    assert!(address.starts_with(&format!("{}/tenant/authorize?", nested.origin())));
    let asked: Vec<String> = nested
        .lock()
        .requests
        .iter()
        .map(|request| request.path.clone())
        .collect();
    assert_eq!(
        asked,
        [
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-protected-resource",
            "/.well-known/oauth-authorization-server/tenant",
            "/.well-known/openid-configuration/tenant",
            "/tenant/register",
        ]
    );
    assert_eq!(approve(&address).status, 200);
    assert_eq!(harness.connection("nested")["status"], "connected");

    // Nothing is published at all: the server is its own authorization
    // server with the default endpoints, and no resource is named.
    let bare = remote(|options| {
        options.resource_metadata = ResourceMetadata::Missing;
        options.metadata = Metadata::Missing;
        options.challenge_metadata = false;
    });
    harness.save("bare", oauth_server(&bare));
    let connection = harness.connect("bare");
    assert_eq!(connection["status"], "connecting", "{connection}");
    let address = connection["authorization_url"].as_str().unwrap().to_owned();
    assert!(address.starts_with(&format!("{}/authorize?", bare.origin())));
    assert!(!query(&address).contains_key("resource"));
    let asked: Vec<String> = bare
        .lock()
        .requests
        .iter()
        .map(|request| request.path.clone())
        .collect();
    assert_eq!(
        asked,
        [
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-protected-resource",
            "/.well-known/oauth-authorization-server",
            "/.well-known/openid-configuration",
            "/register",
        ]
    );
    assert_eq!(approve(&address).status, 200);
    assert_eq!(harness.connection("bare")["status"], "connected");
    let (form, _) = bare.lock().token_requests[0].clone();
    assert!(!form.contains_key("resource"));
    assert_eq!(bare.lock().seen("POST", "/token").len(), 1);
}

#[test]
fn a_setup_that_cannot_work_is_an_invalid_server_with_the_reason() {
    let harness = Harness::new();
    type Edit = Box<dyn Fn(&mut Options)>;
    let cases: Vec<(&str, Edit, String)> = vec![
        (
            "issuer",
            Box::new(|options| options.metadata = Metadata::WrongIssuer),
            ISSUER_MISMATCH.into(),
        ),
        (
            "broken",
            Box::new(|options| options.metadata = Metadata::Broken),
            "인가 서버의 메타데이터를 읽지 못했습니다(HTTP 500).".into(),
        ),
        (
            "closed",
            Box::new(|options| options.registration = false),
            NO_REGISTRATION.into(),
        ),
        (
            "resource",
            Box::new(|options| options.resource = Some("https://other.example/mcp".into())),
            RESOURCE_MISMATCH.into(),
        ),
        (
            "plain",
            Box::new(|options| options.pkce_methods = Some(vec!["plain".into()])),
            NO_S256.into(),
        ),
        (
            "implicit",
            Box::new(|options| options.response_types = vec!["token".into()]),
            NO_CODE_RESPONSE_TYPE.into(),
        ),
        (
            "moved",
            Box::new(|options| options.redirect_server_metadata = true),
            REDIRECT_REFUSED.into(),
        ),
    ];
    for (name, edit, message) in cases {
        let remote = remote(edit);
        harness.save(name, oauth_server(&remote));
        let connection = harness.connect(name);
        assert_eq!(
            connection,
            json!({"status": "invalid_server", "auth_status": "required",
                "message": message, "authorization_url": null}),
            "{name}"
        );
        assert_eq!(harness.connection(name), connection);
        // Nobody was sent anywhere and nothing waits for a callback.
        assert!(remote.lock().authorizations.is_empty());
        assert!(!harness.listening(), "{name}");
    }
    // An address nothing listens at is not a wrong setup: it is a server
    // that cannot be reached.
    let port = free_port();
    harness.save(
        "nowhere",
        json!({"kind": "streamable-http", "url": format!("http://127.0.0.1:{port}/mcp")}),
    );
    assert_eq!(
        harness.connect("nowhere"),
        json!({"status": "unreachable", "auth_status": "required",
            "message": UNREACHABLE, "authorization_url": null})
    );

    // The metadata of the protected resource is only a help: when its
    // address cannot be asked, the server is taken as its own
    // authorization server and no resource is named.
    let unhelpful = remote(|options| options.redirect_resource_metadata = true);
    harness.save("unhelpful", oauth_server(&unhelpful));
    let connection = harness.connect("unhelpful");
    assert_eq!(connection["status"], "connecting", "{connection}");
    let address = connection["authorization_url"].as_str().unwrap().to_owned();
    assert!(address.starts_with(&format!("{}/authorize?", unhelpful.origin())));
    assert!(!query(&address).contains_key("resource"));
    assert_eq!(approve(&address).status, 200);
    assert_eq!(harness.connection("unhelpful")["status"], "connected");
}

#[test]
fn a_client_the_user_registered_is_used_with_its_secret() {
    let remote = remote(|options| {
        options.registration = false;
        options.client = Some(("my-client".into(), Some("my-secret-zq".into())));
        options.scopes_supported = Some(vec!["mcp:read".into(), "offline_access".into()]);
        options.token_scope = false;
    });
    let harness = Harness::new();
    let transport = json!({"kind": "streamable-http", "url": remote.mcp_url(),
        "auth": {"type": "auto", "client_id": " my-client "}});
    let saved = harness
        .save_as(
            None,
            "Notes",
            json!({"enabled": true, "transport": transport}),
            Some("my-secret-zq"),
        )
        .unwrap();
    assert_eq!(saved["credential_error"], Value::Null);
    assert_eq!(
        harness.server("Notes")["transport"],
        json!({"kind": "streamable-http", "url": remote.mcp_url(),
            "auth": {"type": "auto", "client_id": "my-client", "has_client_secret": true}})
    );
    // The secret is never handed out again, not even to the edit form.
    let got = harness.finish(harness.mcp.server_get("Notes")).unwrap();
    assert_eq!(
        got,
        json!({"server": {"enabled": true, "transport": {"kind": "streamable-http",
            "url": remote.mcp_url(), "auth": {"type": "auto", "client_id": "my-client"}}}})
    );
    assert!(!harness.view().to_string().contains("my-secret-zq"));
    assert_eq!(harness.credential("Notes")["clientSecret"], "my-secret-zq");
    assert_eq!(
        harness.credential("Notes")["identity"],
        format!("{}|my-client", remote.mcp_url())
    );

    let connection = harness.connect("Notes");
    let address = connection["authorization_url"].as_str().unwrap().to_owned();
    let parameters = query(&address);
    assert_eq!(parameters["client_id"], "my-client");
    // The scopes the resource supports; `offline_access` asks for consent.
    assert_eq!(parameters["scope"], "mcp:read offline_access");
    assert_eq!(parameters["prompt"], "consent");
    assert_eq!(approve(&address).status, 200);
    assert_eq!(harness.connection("Notes")["status"], "connected");
    {
        let state = remote.lock();
        // Nothing was registered; the secret went as HTTP basic.
        assert!(state.registrations.is_empty());
        assert!(state.seen("POST", "/register").is_empty());
        let (form, authorization) = &state.token_requests[0];
        use base64::Engine;
        let basic = base64::engine::general_purpose::STANDARD.encode("my-client:my-secret-zq");
        assert_eq!(
            authorization.as_deref(),
            Some(format!("Basic {basic}").as_str())
        );
        assert!(!form.contains_key("client_id") && !form.contains_key("client_secret"));
    }
    // The response named no scope: what was asked for is kept.
    assert_eq!(
        harness.credential("Notes")["tokens"]["scope"],
        "mcp:read offline_access"
    );
    assert!(harness
        .credential("Notes")
        .get("clientInformation")
        .is_none());

    // A save that changes nothing keeps the login; a blank secret deletes
    // the stored one.
    let transport = json!({"kind": "streamable-http", "url": remote.mcp_url(),
        "auth": {"type": "auto", "client_id": "my-client"}});
    harness
        .save_as(
            Some("Notes"),
            "Notes",
            json!({"transport": transport}),
            Some("   "),
        )
        .unwrap();
    assert_eq!(harness.connection("Notes")["status"], "connected");
    assert_eq!(
        harness.server("Notes")["transport"]["auth"]["has_client_secret"],
        false
    );
    assert!(harness.credential("Notes").get("clientSecret").is_none());
    assert!(harness.credential("Notes")["tokens"].is_object());
}

#[test]
fn a_callback_that_is_no_approval_leaves_the_server_unconnected() {
    let harness = Harness::new();
    // The user refuses.
    let denied = remote(|options| options.approval = Approval::Deny);
    harness.save("denied", oauth_server(&denied));
    let address = harness.connect("denied")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let page = approve(&address);
    assert_eq!(page.status, 200);
    assert!(page.body.contains("<title>나루 MCP 연결 취소됨</title>"));
    assert_eq!(
        harness.connection("denied"),
        json!({"status": "connect", "auth_status": "required",
            "message": AUTH_CANCELLED, "authorization_url": null})
    );
    assert!(harness.credential("denied").get("codeVerifier").is_none());
    assert!(denied.lock().token_requests.is_empty());

    // Another error, or neither a code nor an error. Another authorization
    // waits all the while, so the callback address stays open.
    let remote = remote(|_| {});
    harness.save("other", oauth_server(&remote));
    harness.save("waiting", oauth_server(&remote));
    assert_eq!(harness.connect("waiting")["status"], "connecting");
    for extra in ["&error=server_error", ""] {
        let address = harness.connect("other")["authorization_url"]
            .as_str()
            .unwrap()
            .to_owned();
        let state = &query(&address)["state"];
        let page = get(&format!("{}?state={state}{extra}", harness.callback_url()));
        assert_eq!(page.status, 400);
        assert!(page.body.contains("<title>나루 MCP 연결 실패</title>"));
        assert_eq!(harness.connection("other")["status"], "connect");
        assert_eq!(harness.connection("other")["message"], AUTH_FAILED);
        // The state is used up: the real answer comes too late.
        assert_eq!(approve(&address).status, 400);
        assert_eq!(harness.connection("other")["status"], "connect");
    }
    assert!(remote.lock().token_requests.is_empty());

    // The token endpoint refuses the code.
    let refusing = self::remote(|options| options.exchange_error = Some("invalid_grant".into()));
    harness.save("refusing", oauth_server(&refusing));
    let address = harness.connect("refusing")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(approve(&address).status, 400);
    assert_eq!(
        harness.connection("refusing"),
        json!({"status": "reconnect", "auth_status": "required",
            "message": AUTH_FAILED_RETRY, "authorization_url": null})
    );
    assert!(harness.credential("refusing").get("tokens").is_none());
    assert!(harness.credential("refusing").get("codeVerifier").is_none());

    // What is no callback at all changes nothing.
    let address = harness.connect("other")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let callback = harness.callback_url();
    let missing = get(&format!("{callback}?code=x"));
    assert_eq!(
        (missing.status, missing.body.as_str()),
        (400, "Missing OAuth state.")
    );
    let unknown = get(&format!("{callback}?state=not-a-flow&code=x"));
    assert_eq!(unknown.status, 400);
    assert!(unknown.body.contains("나루 MCP 연결 실패"));
    assert_eq!(
        get(&format!("http://127.0.0.1:{}/", harness.port)).status,
        404
    );
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap();
    let state = &query(&address)["state"];
    let posted = client
        .post(format!("{callback}?state={state}&code=x"))
        .send()
        .unwrap();
    assert_eq!(posted.status().as_u16(), 405);
    let other_host = client
        .get(format!("{callback}?state={state}&code=x"))
        .header("host", "evil.example")
        .send()
        .unwrap();
    assert_eq!(other_host.status().as_u16(), 403);
    assert_eq!(other_host.text().unwrap(), "Invalid Host header.");
    let background = client
        .get(format!("{callback}?state={state}&code=x"))
        .header("sec-fetch-site", "cross-site")
        .header("sec-fetch-mode", "no-cors")
        .header("sec-fetch-dest", "image")
        .send()
        .unwrap();
    assert_eq!(background.status().as_u16(), 403);
    // The flow is still waiting, and now it is answered.
    assert_eq!(harness.connection("other")["status"], "connecting");
    assert_eq!(approve(&address).status, 200);
    assert_eq!(harness.connection("other")["status"], "connected");
}

#[test]
fn the_issuer_of_a_callback_is_checked() {
    let harness = Harness::new();
    // The server says its callbacks name the issuer, and they do.
    let honest = remote(|options| {
        options.iss_supported = true;
        options.callback_iss = Some(String::new());
    });
    connected(&harness, &honest, "honest");
    // They name another one.
    let forged = remote(|options| options.callback_iss = Some("https://evil.example".into()));
    harness.save("forged", oauth_server(&forged));
    let address = harness.connect("forged")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(approve(&address).status, 400);
    assert_eq!(harness.connection("forged")["status"], "reconnect");
    assert_eq!(harness.connection("forged")["message"], AUTH_FAILED_RETRY);
    // They should name it and do not.
    let silent = remote(|options| options.iss_supported = true);
    harness.save("silent", oauth_server(&silent));
    let address = harness.connect("silent")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(approve(&address).status, 400);
    assert_eq!(harness.connection("silent")["status"], "reconnect");
    for remote in [&forged, &silent] {
        assert!(remote.lock().token_requests.is_empty());
    }
}

#[test]
fn a_flow_does_not_outlive_a_change_or_a_deletion_of_its_server() {
    let remote = remote(|_| {});
    let harness = Harness::new();
    harness.save("server", oauth_server(&remote));

    // The settings changed while the user was away, behind the back of
    // the flow: the code is not exchanged.
    let address = harness.connect("server")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    harness.mcp.shared.lock().renew_epoch("server");
    assert_eq!(approve(&address).status, 400);
    assert!(remote.lock().token_requests.is_empty());
    assert_ne!(harness.connection("server")["status"], "connected");
    assert!(harness.credential("server").get("tokens").is_none());

    // The credential was deleted while the user was away: the flow began
    // with an older generation and cannot bring it back.
    let address = harness.connect("server")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    harness.mcp.shared.creds.remove("server").unwrap();
    assert_eq!(approve(&address).status, 400);
    assert_eq!(harness.credential("server"), Value::Null);
    assert_eq!(harness.connection("server")["status"], "reconnect");
    assert_eq!(harness.connection("server")["auth_status"], "required");

    // Changing the server through the command ends the flow: its state is
    // worth nothing and the address is closed.
    let address = harness.connect("server")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let changed = json!({"kind": "streamable-http", "url": format!("{}/", remote.mcp_url()),
        "auth": {"type": "auto", "client_id": "other"}});
    harness
        .save_as(
            Some("server"),
            "server",
            json!({"transport": changed}),
            None,
        )
        .unwrap();
    assert!(harness.closed());
    assert_eq!(harness.connection("server")["status"], "connect");
    assert_eq!(
        harness.connection("server")["authorization_url"],
        Value::Null
    );
    assert_eq!(harness.credential("server"), Value::Null);

    // So does deleting it; a server of the same name starts from nothing.
    harness.save("gone", oauth_server(&remote));
    let address_gone = harness.connect("gone")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(harness.listening());
    let deleted = harness.finish(harness.mcp.delete("gone")).unwrap();
    assert_eq!(deleted, json!({"credential_error": null}));
    assert!(harness.closed());
    harness.save("gone", oauth_server(&remote));
    assert_eq!(harness.connection("gone")["status"], "connect");
    assert_eq!(harness.credential("gone"), Value::Null);
    // The old addresses lead nowhere any more.
    for old in [&address, &address_gone] {
        let sent_back = get(old);
        assert!(sent_back.status == 302 || sent_back.status == 400);
    }
    assert!(remote.lock().token_requests.is_empty());
}

#[test]
fn an_authorization_runs_out_after_its_time_and_can_be_cancelled() {
    let remote = remote(|_| {});
    let harness = Harness::with(Limits {
        flow_ttl: Duration::from_millis(400),
        ..limits()
    });
    harness.save("slow", oauth_server(&remote));
    let address = harness.connect("slow")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(harness.listening());
    // Nobody comes back in time.
    assert!(harness.closed());
    assert_eq!(
        harness.connection("slow"),
        json!({"status": "connect", "auth_status": "required",
            "message": AUTH_EXPIRED, "authorization_url": null})
    );
    assert!(harness.credential("slow").get("codeVerifier").is_none());
    // The owner thread was told.
    assert!(harness.events.try_iter().any(|event| event.done.is_none()));
    let late = get(&address);
    assert_eq!(late.status, 302);
    assert!(!harness.listening());
    assert!(remote.lock().token_requests.is_empty());

    let harness = Harness::new();
    harness.save("first", oauth_server(&remote));
    harness.save("second", oauth_server(&remote));
    let first = harness.connect("first")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = harness.connect("second")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    // The user closes the first window.
    assert_eq!(
        harness.cancel("first"),
        json!({"status": "connect", "auth_status": "required",
            "message": null, "authorization_url": null})
    );
    assert!(harness.credential("first").get("codeVerifier").is_none());
    assert_eq!(approve(&first).status, 400);
    assert_eq!(harness.connection("first")["status"], "connect");
    // The other flow still waits: the address stays open for it.
    assert!(harness.listening());
    assert_eq!(approve(&second).status, 200);
    assert!(harness.closed());
    // Cancelling a server that got connected leaves it connected.
    assert_eq!(harness.cancel("second")["status"], "connected");
    // Connecting again while a flow waits replaces it.
    let old = harness.connect("first")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let new = harness.connect("first")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(query(&old)["state"], query(&new)["state"]);
    assert_eq!(approve(&old).status, 400);
    assert_eq!(harness.connection("first")["status"], "connecting");
    assert_eq!(approve(&new).status, 200);
    // Switching a server off ends its authorization too.
    harness.save("third", oauth_server(&remote));
    let third = harness.connect("third")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let off = harness.finish(harness.mcp.enable("third", false)).unwrap();
    assert_eq!(off["enabled"], false);
    assert_eq!(off["connection"]["status"], "connect");
    assert!(harness.closed());
    assert_eq!(get(&third).status, 302);
    assert_eq!(harness.connection("third")["status"], "connect");
}

#[test]
fn an_authorization_cannot_start_while_the_callback_port_is_taken() {
    let remote = remote(|_| {});
    let harness = Harness::new();
    let _taken = TcpListener::bind(("127.0.0.1", harness.port)).unwrap();
    harness.save("server", oauth_server(&remote));
    let refused = harness.finish(harness.mcp.connect("server")).unwrap_err();
    assert_eq!(
        refused,
        format!(
            "인증을 시작하지 못했습니다. 콜백 포트({})를 열 수 없습니다.",
            harness.port
        )
    );
    // No flow waits and no verifier is left.
    assert_eq!(harness.connection("server")["status"], "connect");
    assert!(harness.credential("server").get("codeVerifier").is_none());
    assert_eq!(Config::default().callback_port, 21421);
}

#[test]
fn a_refused_token_is_renewed_once_per_request() {
    let remote = remote(|options| options.sse = true);
    let harness = Harness::new();
    connected(&harness, &remote, "server");
    let before = harness.credential("server")["tokens"].clone();

    // The access token ran out: the refresh token gets a new one and the
    // request is sent again.
    remote.lock().expire_access_tokens();
    remote.lock().requests.clear();
    let connection = harness.refresh("server");
    assert_eq!(connection["status"], "connected", "{connection}");
    assert_eq!(connection["auth_status"], "authorized");
    {
        let state = remote.lock();
        let refreshes: Vec<_> = state.token_requests[1..].to_vec();
        assert_eq!(refreshes.len(), 1);
        assert_eq!(refreshes[0].0["grant_type"], "refresh_token");
        assert_eq!(refreshes[0].0["refresh_token"], before["refresh_token"]);
        assert_eq!(refreshes[0].0["resource"], remote.mcp_url());
        let initialize: Vec<Option<String>> = state
            .seen("POST", "/mcp")
            .iter()
            .filter(|request| request.rpc() == "initialize")
            .map(|request| request.bearer().map(str::to_owned))
            .collect();
        // Once with the old token, once with the new one.
        assert_eq!(initialize.len(), 2);
        assert_eq!(initialize[0].as_deref(), before["access_token"].as_str());
        assert_ne!(initialize[0], initialize[1]);
        assert!(state.authorizations.len() == 1);
    }
    let after = harness.credential("server")["tokens"].clone();
    assert_ne!(after["access_token"], before["access_token"]);
    // The response had no refresh token: the old one stays.
    assert_eq!(after["refresh_token"], before["refresh_token"]);

    // The server refuses the new token too: one renewal, one more try,
    // and then the user is needed.
    remote.lock().options.reject_tokens = true;
    remote.lock().requests.clear();
    let connection = harness.refresh("server");
    assert_eq!(
        connection,
        json!({"status": "reconnect", "auth_status": "required",
            "message": REQUIRES_AUTH, "authorization_url": null})
    );
    {
        let state = remote.lock();
        assert_eq!(state.seen("POST", "/mcp").len(), 2);
        assert_eq!(state.token_requests.len(), 3);
        assert_eq!(state.authorizations.len(), 1);
    }
    // The tools of the last inspection that worked are still there.
    assert_eq!(harness.server("server")["tools_cached"], 2);
    // Connecting ends the same way: a renewal that the authorization
    // server grants is nothing the user could do better.
    assert_eq!(harness.connect("server"), connection);
    assert!(!harness.listening());
    assert_eq!(remote.lock().authorizations.len(), 1);
    remote.lock().options.reject_tokens = false;

    // The authorization server cannot answer the renewal: only the user
    // can go on, and an inspection cannot send the user anywhere.
    remote.lock().expire_access_tokens();
    remote.lock().options.refresh_error = Some("server_error".into());
    let connection = harness.refresh("server");
    assert_eq!(connection["status"], "reconnect");
    assert_eq!(connection["message"], REQUIRES_AUTH);
    assert!(harness.credential("server")["tokens"].is_object());
    assert!(!harness.listening());
    // The connect command can: the same failure starts an authorization.
    let connection = harness.connect("server");
    assert_eq!(connection["status"], "connecting", "{connection}");
    remote.lock().options.refresh_error = None;
    assert_eq!(
        approve(connection["authorization_url"].as_str().unwrap()).status,
        200
    );
    assert_eq!(harness.connection("server")["status"], "connected");
}

#[test]
fn a_grant_or_a_client_the_server_no_longer_knows_is_dropped() {
    let remote = remote(|_| {});
    let harness = Harness::new();
    connected(&harness, &remote, "server");
    let client = harness.credential("server")["clientInformation"]["client_id"].clone();

    // The refresh token is refused: the tokens go, the client stays.
    remote.lock().expire_access_tokens();
    remote.lock().forget_refresh_tokens();
    let connection = harness.refresh("server");
    assert_eq!(
        connection,
        json!({"status": "connect", "auth_status": "required",
            "message": REQUIRES_AUTH, "authorization_url": null})
    );
    let credential = harness.credential("server");
    assert!(credential.get("tokens").is_none());
    assert_eq!(credential["clientInformation"]["client_id"], client);
    assert_eq!(remote.lock().registrations.len(), 1);
    // Reconnecting works with the client that is still known.
    let connection = harness.connect("server");
    assert_eq!(
        approve(connection["authorization_url"].as_str().unwrap()).status,
        200
    );
    assert_eq!(remote.lock().registrations.len(), 1);

    // The client itself is refused: everything goes and Naru registers
    // anew.
    remote.lock().expire_access_tokens();
    remote.lock().forget_clients();
    let generation = harness.mcp.shared.creds.generation("server");
    let connection = harness.refresh("server");
    assert_eq!(connection["status"], "connect");
    assert_eq!(connection["message"], REQUIRES_AUTH);
    assert_eq!(
        harness.mcp.shared.creds.generation("server"),
        generation + 1
    );
    let credential = harness.credential("server");
    assert!(credential.get("tokens").is_none());
    assert_ne!(credential["clientInformation"]["client_id"], client);
    assert_eq!(remote.lock().registrations.len(), 2);
    let connection = harness.connect("server");
    assert_eq!(
        approve(connection["authorization_url"].as_str().unwrap()).status,
        200
    );
    assert_eq!(harness.connection("server")["status"], "connected");
}

#[test]
fn a_token_that_lacks_a_scope_is_stepped_up_by_the_user() {
    let remote = remote(|options| options.scopes_supported = Some(vec!["mcp:read".into()]));
    let harness = Harness::new();
    connected(&harness, &remote, "server");
    assert_eq!(harness.credential("server")["tokens"]["scope"], "mcp:read");

    // The server now wants a scope the token does not have: a renewal
    // would not help and is not tried.
    remote.lock().options.required_scope = Some("mcp:admin".into());
    let tokens = remote.lock().token_requests.len();
    let connection = harness.refresh("server");
    assert_eq!(connection["status"], "reconnect");
    assert_eq!(connection["message"], REQUIRES_AUTH);
    assert_eq!(remote.lock().token_requests.len(), tokens);
    // The user is asked for what the token has and what is missing.
    let connection = harness.connect("server");
    assert_eq!(connection["status"], "connecting", "{connection}");
    let address = connection["authorization_url"].as_str().unwrap();
    assert_eq!(query(address)["scope"], "mcp:read mcp:admin");
    assert_eq!(remote.lock().token_requests.len(), tokens);
    assert_eq!(approve(address).status, 200);
    assert_eq!(harness.connection("server")["status"], "connected");
    assert_eq!(
        harness.credential("server")["tokens"]["scope"],
        "mcp:read mcp:admin"
    );
}

// ---------------------------------------------------------------- commands

#[test]
fn a_server_without_oauth_is_inspected_when_it_is_saved_and_enabled_only_if_that_worked() {
    let harness = Harness::new();
    // A stdio server that works: saved, run at once, switched on.
    let saved = harness.save("Blender", stdio_server(FakeMode::Ok));
    assert_eq!(
        saved,
        json!({"name": "Blender", "enabled": true, "credential_error": null,
            "connection": {"status": "connected", "auth_status": "not_required",
                "message": null, "authorization_url": null}})
    );
    let server = harness.server("Blender");
    assert_eq!(
        (server["enabled"].clone(), server["tools_cached"].clone()),
        (json!(true), json!(3))
    );
    assert_eq!(
        server["transport"],
        json!({"kind": "stdio", "command_line": stdio_server(FakeMode::Ok)["command_line"],
            "env_names": []})
    );

    // One whose tools cannot be listed: saved, but switched off.
    let saved = harness.save("Broken", stdio_server(FakeMode::ListFails));
    assert_eq!(saved["enabled"], false);
    assert_eq!(saved["connection"]["status"], "invalid_server");
    assert_eq!(saved["connection"]["message"], BAD_HANDSHAKE);
    let server = harness.server("Broken");
    assert_eq!(
        (server["enabled"].clone(), server["tools_cached"].clone()),
        (json!(false), json!(0))
    );
    // A command that does not exist: what went wrong is the message.
    let saved = harness.save(
        "Missing",
        json!({"kind": "stdio", "command_line": r"C:\naru-no-such-folder\no-such-mcp.exe"}),
    );
    assert_eq!(saved["enabled"], false);
    assert_eq!(saved["connection"]["status"], "invalid_server");
    assert!(saved["connection"]["message"]
        .as_str()
        .unwrap()
        .starts_with("명령을 실행하지 못했습니다: "));

    // An HTTP server without authentication, and one with headers.
    let open = remote(|options| options.auth = false);
    let saved = harness.save(
        "Figma",
        json!({"kind": "streamable-http", "url": open.mcp_url(), "auth": {"type": "none"}}),
    );
    assert_eq!(saved["enabled"], true);
    assert_eq!(saved["connection"]["status"], "connected");
    assert_eq!(saved["connection"]["auth_status"], "not_required");
    let keyed = remote(|options| {
        options.auth = false;
        options.required_header = Some(("x-api-key".into(), "key-zq-123456".into()));
    });
    let with = |key: &str| {
        json!({"kind": "streamable-http", "url": keyed.mcp_url(),
            "auth": {"type": "headers", "headers": {"X-Api-Key": key}}})
    };
    let saved = harness.save("Keyed", with("wrong-key-000"));
    assert_eq!(saved["enabled"], false);
    assert_eq!(
        saved["connection"],
        json!({"status": "invalid_server", "auth_status": "not_required",
            "message": AUTH_REJECTED, "authorization_url": null})
    );
    // The form sends everything again with the corrected value.
    let saved = harness
        .save_as(
            Some("Keyed"),
            "Keyed",
            json!({"enabled": true, "transport": with("key-zq-123456")}),
            None,
        )
        .unwrap();
    assert_eq!(saved["enabled"], true);
    assert_eq!(saved["connection"]["status"], "connected");
    assert_eq!(
        harness.server("Keyed")["transport"],
        json!({"kind": "streamable-http", "url": keyed.mcp_url(),
            "auth": {"type": "headers", "client_id": null, "has_client_secret": false}})
    );
    assert_eq!(
        harness.server("Figma")["transport"]["auth"],
        json!({"type": "none", "client_id": null, "has_client_secret": false})
    );
    // Only an OAuth server has a client secret: one that comes with any
    // other server is not kept.
    let saved = harness
        .save_as(
            Some("Keyed"),
            "Keyed",
            json!({"enabled": true, "transport": with("key-zq-123456")}),
            Some("stray-secret-zq"),
        )
        .unwrap();
    assert_eq!(saved["credential_error"], Value::Null);
    assert_eq!(harness.credential("Keyed"), Value::Null);
    // The edit form gets the values back; the state and the files do not
    // show them.
    let got = harness.finish(harness.mcp.server_get("Keyed")).unwrap();
    assert_eq!(
        got["server"]["transport"]["auth"],
        json!({"type": "headers", "headers": {"X-Api-Key": "key-zq-123456"}})
    );
    assert!(!harness.view().to_string().contains("key-zq"));
    let folder = harness.dir.0.join("ai");
    for file in [SERVERS_FILE, VALUES_FILE_NAME] {
        assert!(
            !contains(&std::fs::read(folder.join(file)).unwrap(), "key-zq"),
            "{file}"
        );
    }
    // An OAuth server that lists its tools without a token is connected,
    // but not ready to run one.
    let lenient = remote(|options| options.auth = false);
    harness.save("Lenient", oauth_server(&lenient));
    let connection = harness.connect("Lenient");
    assert_eq!(connection["status"], "connecting");
    harness.cancel("Lenient");
    lenient.lock().options.metadata = Metadata::Missing;
    let connection = harness.refresh("Lenient");
    assert_eq!(
        connection,
        json!({"status": "connected", "auth_status": "required",
            "message": AUTH_BEFORE_TOOLS, "authorization_url": null})
    );
}

#[test]
fn a_changed_server_loses_its_cached_tools_and_its_login() {
    let remote = remote(|_| {});
    let harness = Harness::new();
    connected(&harness, &remote, "Granola");
    assert_eq!(harness.server("Granola")["tools_cached"], 2);

    // The same settings again: nothing is dropped.
    let same = harness
        .save_as(
            Some("Granola"),
            "Granola",
            json!({"transport": oauth_server(&remote)}),
            None,
        )
        .unwrap();
    assert_eq!(same["connection"]["status"], "connected");
    assert_eq!(harness.server("Granola")["tools_cached"], 2);
    assert!(harness.credential("Granola")["tokens"].is_object());

    // Another name: the tools and the login of the old one are gone.
    let renamed = harness
        .save_as(
            Some("Granola"),
            "Notes",
            json!({"transport": oauth_server(&remote)}),
            None,
        )
        .unwrap();
    assert_eq!(renamed["name"], "Notes");
    assert_eq!(
        renamed["connection"],
        json!({"status": "connect", "auth_status": "required",
            "message": null, "authorization_url": null})
    );
    let names: Vec<Value> = harness.view()["servers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|server| server["name"].clone())
        .collect();
    assert_eq!(names, ["Notes"]);
    assert_eq!(harness.server("Notes")["tools_cached"], 0);
    assert_eq!(harness.server("Notes")["refreshed_at_ms"], Value::Null);
    assert_eq!(harness.credential("Granola"), Value::Null);
    assert_eq!(harness.credential("Notes"), Value::Null);

    // Another setting: the same. Here the server is switched off.
    connected_again(&harness, "Notes");
    let off = harness
        .save_as(
            Some("Notes"),
            "Notes",
            json!({"enabled": false, "transport": oauth_server(&remote)}),
            None,
        )
        .unwrap();
    assert_eq!(off["enabled"], false);
    assert_eq!(off["connection"]["status"], "connect");
    assert_eq!(harness.server("Notes")["tools_cached"], 0);
    assert_eq!(harness.credential("Notes"), Value::Null);

    // A name that is taken gets a number; so does the name of a change.
    let saved = harness.save("Notes", oauth_server(&remote));
    assert_eq!(saved["name"], "Notes_2");
    let saved = harness
        .save_as(
            Some("Notes_2"),
            "Notes",
            json!({"transport": oauth_server(&remote)}),
            None,
        )
        .unwrap();
    assert_eq!(saved["name"], "Notes_2");
    harness.save("Third", oauth_server(&remote));
    let saved = harness
        .save_as(
            Some("Third"),
            "Notes",
            json!({"transport": oauth_server(&remote)}),
            None,
        )
        .unwrap();
    assert_eq!(saved["name"], "Notes_3");

    // What is no server is refused before anything changes.
    let refused = |previous: Option<&str>, name: &str, transport: Value| {
        harness
            .save_as(previous, name, json!({"transport": transport}), None)
            .unwrap_err()
    };
    assert_eq!(
        refused(Some("nobody"), "x", oauth_server(&remote)),
        NOT_FOUND
    );
    assert_eq!(refused(None, "bad name", oauth_server(&remote)), NAME_BAD);
    assert_eq!(
        refused(None, &"x".repeat(33), oauth_server(&remote)),
        NAME_BAD
    );
    assert_eq!(
        refused(
            None,
            "x",
            json!({"kind": "streamable-http", "url": "http://example.com/mcp"})
        ),
        "원격 MCP·OAuth 주소는 HTTPS여야 합니다."
    );
    let long = "s".repeat(10_001);
    assert_eq!(
        harness
            .save_as(
                None,
                "x",
                json!({"transport": oauth_server(&remote)}),
                Some(&long)
            )
            .unwrap_err(),
        "Client Secret은 10,000자까지 쓸 수 있습니다."
    );
    assert_eq!(harness.view()["servers"].as_array().unwrap().len(), 3);

    fn connected_again(harness: &Harness, name: &str) {
        let connection = harness.connect(name);
        assert_eq!(
            approve(connection["authorization_url"].as_str().unwrap()).status,
            200
        );
        assert_eq!(harness.server(name)["tools_cached"], 2);
    }
}

#[test]
fn switching_a_server_on_inspects_it_when_its_tools_are_not_cached() {
    let harness = Harness::new();
    let save_off = |name: &str, transport: Value| {
        harness
            .save_as(
                None,
                name,
                json!({"enabled": false, "transport": transport}),
                None,
            )
            .unwrap()
    };
    // Saved switched off: nothing is run.
    let saved = save_off("good", stdio_server(FakeMode::Ok));
    assert_eq!(saved["enabled"], false);
    assert_eq!(saved["connection"]["status"], "connect");
    assert_eq!(harness.server("good")["tools_cached"], 0);
    // Switching it on runs it.
    let on = harness.finish(harness.mcp.enable("good", true)).unwrap();
    assert_eq!(on["enabled"], true);
    assert_eq!(on["connection"]["status"], "connected");
    assert_eq!(harness.server("good")["tools_cached"], 3);
    // With cached tools nothing is asked: off and on again at once.
    let off = harness.mcp.enable("good", false).unwrap();
    assert!(matches!(off, Started::Done(_)));
    let on = harness.mcp.enable("good", true).unwrap();
    assert!(matches!(on, Started::Done(_)));
    assert_eq!(harness.server("good")["enabled"], true);

    // A server that does not work stays off, with the reason.
    save_off("bad", stdio_server(FakeMode::ListFails));
    let refused = harness.finish(harness.mcp.enable("bad", true)).unwrap_err();
    assert_eq!(refused, BAD_HANDSHAKE);
    assert_eq!(harness.server("bad")["enabled"], false);
    assert_eq!(harness.connection("bad")["status"], "invalid_server");

    // An OAuth server that only lacks its authorization is switched on.
    let remote = remote(|_| {});
    save_off("oauth", oauth_server(&remote));
    let on = harness.finish(harness.mcp.enable("oauth", true)).unwrap();
    assert_eq!(on["enabled"], true);
    assert_eq!(
        on["connection"],
        json!({"status": "connect", "auth_status": "required",
            "message": REQUIRES_AUTH, "authorization_url": null})
    );
    assert_eq!(harness.server("oauth")["enabled"], true);
    // An inspection never sends the user anywhere.
    assert!(remote.lock().authorizations.is_empty() && !harness.listening());

    assert_eq!(
        harness
            .finish(harness.mcp.enable("nobody", true))
            .unwrap_err(),
        NOT_FOUND
    );
    for unknown in [
        harness.mcp.connect("nobody"),
        harness.mcp.cancel("nobody"),
        harness.mcp.refresh("nobody"),
        harness.mcp.tools("nobody"),
        harness.mcp.server_get("nobody"),
        harness.mcp.delete("nobody"),
    ] {
        assert_eq!(harness.finish(unknown).unwrap_err(), NOT_FOUND);
    }
}

#[test]
fn what_was_known_of_a_connection_is_forgotten_when_its_server_is_saved_or_switched() {
    let harness = Harness::new();
    let unknown = json!({"status": "connect", "auth_status": "not_required",
        "message": null, "authorization_url": null});
    // A server that does not work is left switched off, with the reason.
    let saved = harness.save("bad", stdio_server(FakeMode::ListFails));
    assert_eq!(saved["enabled"], false);
    assert_eq!(harness.connection("bad")["status"], "invalid_server");
    // Saved again as it is now, nothing is run and the reason is gone.
    let again = harness
        .save_as(
            Some("bad"),
            "bad",
            json!({"enabled": false, "transport": stdio_server(FakeMode::ListFails)}),
            None,
        )
        .unwrap();
    assert_eq!(again["connection"], unknown);
    assert_eq!(harness.connection("bad"), unknown);
    // So it is when the server is switched.
    assert_eq!(harness.refresh("bad")["status"], "invalid_server");
    let off = harness.finish(harness.mcp.enable("bad", false)).unwrap();
    assert_eq!(off, json!({"enabled": false, "connection": unknown}));

    // A server that is switched on already is inspected all the same when
    // it is switched on and its tools are not cached.
    let remote = remote(|_| {});
    harness.save("oauth", oauth_server(&remote));
    assert!(remote.lock().requests.is_empty());
    let on = harness.finish(harness.mcp.enable("oauth", true)).unwrap();
    assert_eq!(on["enabled"], true);
    assert_eq!(on["connection"]["status"], "connect");
    assert_eq!(on["connection"]["message"], REQUIRES_AUTH);
    assert!(!remote.lock().requests.is_empty());
    assert!(remote.lock().authorizations.is_empty() && !harness.listening());
}

#[test]
fn a_test_initializes_with_the_settings_of_the_command_and_stores_nothing() {
    let harness = Harness::new();
    let test = |name: &str, transport: Value| {
        let input: ServerInput = serde_json::from_value(json!({"transport": transport})).unwrap();
        harness.finish(harness.mcp.test(name, input))
    };
    // The tools are not asked for: a server that cannot list them passes.
    assert_eq!(
        test("new", stdio_server(FakeMode::ListFails)).unwrap(),
        json!({"status": "connected"})
    );
    assert_eq!(harness.view(), json!({"servers": [], "error": null}));
    assert!(!harness.dir.0.join("ai").exists());

    let failed = test("new", stdio_server(FakeMode::Exit3)).unwrap_err();
    assert!(
        failed.starts_with("MCP 서버가 응답을 마치기 전에 종료되었습니다(종료 코드 3).\n"),
        "{failed}"
    );
    assert!(failed.contains("leaving with code 3"), "{failed}");
    let port = free_port();
    let failed = test(
        "new",
        json!({"kind": "streamable-http", "url": format!("http://127.0.0.1:{port}/mcp"),
            "auth": {"type": "none"}}),
    )
    .unwrap_err();
    assert_eq!(failed, UNREACHABLE);
    // An OAuth server that wants a token cannot be tested without one.
    let remote = remote(|_| {});
    let failed = test("new", oauth_server(&remote)).unwrap_err();
    assert_eq!(failed, "MCP OAuth 인증에는 사용자 확인이 필요합니다.");
    assert!(remote.lock().authorizations.is_empty());

    // A stored server is tested with what the form holds, not with what
    // is stored, and its status and tools stay as they are.
    harness.save("stored", stdio_server(FakeMode::Ok));
    let before = harness.server("stored");
    assert!(test("stored", stdio_server(FakeMode::Exit3)).is_err());
    assert_eq!(harness.server("stored"), before);
    assert_eq!(
        test("bad name", stdio_server(FakeMode::Ok)).unwrap_err(),
        NAME_BAD
    );
}

#[test]
fn deleting_a_server_removes_everything_and_tells_when_its_login_stays_on_disk() {
    let remote = remote(|_| {});
    let harness = Harness::new();
    connected(&harness, &remote, "Granola");
    harness.save("Blender", stdio_server(FakeMode::Ok));
    let deleted = harness.finish(harness.mcp.delete("Blender")).unwrap();
    assert_eq!(deleted, json!({"credential_error": null}));
    assert_eq!(harness.view()["servers"].as_array().unwrap().len(), 1);

    // The credential file cannot be replaced: the server is gone all the
    // same, the answer says so, and the next start finishes the deletion.
    let path = harness.dir.0.join("ai").join(CREDENTIALS_FILE);
    let sealed = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let deleted = harness.finish(harness.mcp.delete("Granola")).unwrap();
    assert_eq!(
        deleted,
        json!({"credential_error": "서버는 삭제했지만 OAuth 인증 정보를 지우지 못했습니다."})
    );
    assert_eq!(harness.view(), json!({"servers": [], "error": null}));
    assert!(harness.dir.0.join("ai").join(CLEANUP_FILE_NAME).is_file());
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, &sealed).unwrap();
    let harness = harness.restart();
    assert_eq!(harness.credential("Granola"), Value::Null);
    assert!(!harness.dir.0.join("ai").join(CLEANUP_FILE_NAME).exists());
    // A server of the same name is a stranger to the old tokens.
    harness.save("Granola", oauth_server(&remote));
    assert_eq!(harness.connection("Granola")["auth_status"], "required");
}

#[test]
fn a_redirect_of_the_server_is_refused_and_work_ends_with_naru() {
    let harness = Harness::new();
    let target = remote(|options| options.auth = false);
    let location = target.mcp_url();
    let moved = crate::mcp_client::test_support::fake_remote::HttpServer::start(0, move |_| {
        crate::mcp_client::test_support::fake_remote::Reply::redirect(&location)
    })
    .unwrap();
    let saved = harness.save(
        "moved",
        json!({"kind": "streamable-http", "url": format!("{}/mcp", moved.origin()),
            "auth": {"type": "none"}}),
    );
    assert_eq!(saved["enabled"], false);
    assert_eq!(saved["connection"]["status"], "invalid_server");
    assert_eq!(saved["connection"]["message"], BAD_HANDSHAKE);
    assert!(target.lock().requests.is_empty());

    // A server that hangs is ended by the shutdown, not waited for.
    let started = harness
        .mcp
        .save(
            None,
            "hang",
            serde_json::from_value(json!({"transport": stdio_server(FakeMode::HangWithChild)}))
                .unwrap(),
            None,
        )
        .unwrap();
    assert!(matches!(started, Started::Job(_)));
    std::thread::sleep(Duration::from_millis(600));
    let began = Instant::now();
    harness.mcp.shutdown();
    assert!(began.elapsed() < SHUTDOWN_WAIT);
    assert_eq!(
        harness.mcp.refresh("moved").unwrap_err(),
        "나루를 종료하고 있습니다."
    );
}

#[test]
fn concurrent_401_sessions_refresh_token_single_flight() {
    use crate::mcp_client::{
        test_support::fake_remote::{HttpServer, Reply},
        Call,
    };
    use std::sync::{atomic::AtomicUsize, Barrier};

    let barrier = Arc::new(Barrier::new(8));
    let refresh_calls = Arc::new(AtomicUsize::new(0));
    let origin_slot: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));

    let b_ref = barrier.clone();
    let r_ref = refresh_calls.clone();
    let o_ref = origin_slot.clone();

    let server = HttpServer::start(0, move |req| {
        let origin = o_ref.lock().unwrap().clone();
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/.well-known/oauth-protected-resource/mcp") => Reply::json(
                200,
                json!({
                    "resource": format!("{origin}/mcp"),
                    "authorization_servers": [origin],
                }),
            ),
            ("GET", "/.well-known/oauth-authorization-server") => Reply::json(
                200,
                json!({
                    "issuer": origin,
                    "authorization_endpoint": format!("{origin}/authorize"),
                    "token_endpoint": format!("{origin}/token"),
                    "registration_endpoint": format!("{origin}/register"),
                    "code_challenge_methods_supported": ["S256"],
                    "response_types_supported": ["code"],
                }),
            ),
            ("POST", "/register") => Reply::json(201, json!({"client_id": "sf-client"})),
            ("GET", "/authorize") => {
                let redirect = format!(
                    "{}?code=init-code&state={}",
                    req.param("redirect_uri").unwrap_or(""),
                    req.param("state").unwrap_or("")
                );
                Reply::redirect(&redirect)
            }
            ("POST", "/token") => {
                let form = req.form();
                match form.get("grant_type").map(String::as_str) {
                    Some("authorization_code") => Reply::json(
                        200,
                        json!({
                            "access_token": "expired-soon-token",
                            "refresh_token": "single-use-refresh-1",
                            "token_type": "Bearer"
                        }),
                    ),
                    Some("refresh_token") => {
                        // Single-use refresh token: any second refresh attempt is
                        // rejected with 400 invalid_grant!
                        let n = r_ref.fetch_add(1, Ordering::SeqCst);
                        if n == 0 && form.get("refresh_token").map(String::as_str) == Some("single-use-refresh-1") {
                            Reply::json(
                                200,
                                json!({
                                    "access_token": "fresh-shared-token",
                                    "refresh_token": "single-use-refresh-2",
                                    "token_type": "Bearer"
                                }),
                            )
                        } else {
                            Reply::json(400, json!({"error": "invalid_grant"}))
                        }
                    }
                    _ => Reply::status(400),
                }
            }
            ("POST", "/mcp") => {
                let msg = req.json();
                let rpc = req.rpc();
                let bearer = req.bearer();
                match (rpc.as_str(), bearer) {
                    ("initialize", Some("expired-soon-token" | "fresh-shared-token")) => {
                        Reply::json(
                            200,
                            json!({
                                "jsonrpc": "2.0",
                                "id": msg["id"],
                                "result": {
                                    "protocolVersion": "2025-06-18",
                                    "capabilities": {"tools": {}},
                                    "serverInfo": {"name": "sf", "version": "1.0"}
                                }
                            }),
                        )
                        .with("Mcp-Session-Id", "sf-session")
                    }
                    ("notifications/initialized", Some(_)) => Reply::status(202),
                    ("tools/list", Some("expired-soon-token" | "fresh-shared-token")) => {
                        Reply::json(
                            200,
                            json!({
                                "jsonrpc": "2.0",
                                "id": msg["id"],
                                "result": {
                                    "tools": [{"name": "ping_tool", "inputSchema": {"type": "object"}}]
                                }
                            }),
                        )
                    }
                    ("tools/call", Some("expired-soon-token")) => {
                        // Wait until all 8 sessions arrive with the expired token,
                        // then release all 8 into 401 simultaneously!
                        b_ref.wait();
                        Reply::status(401).with("WWW-Authenticate", "Bearer error=\"invalid_token\"")
                    }
                    ("tools/call", Some("fresh-shared-token")) => Reply::json(
                        200,
                        json!({
                            "jsonrpc": "2.0",
                            "id": msg["id"],
                            "result": {"content": [{"type": "text", "text": "ok-fresh"}]}
                        }),
                    ),
                    (_, _) => {
                        Reply::status(401).with("WWW-Authenticate", "Bearer error=\"invalid_token\"")
                    }
                }
            }
            ("DELETE", "/mcp") => Reply::status(204),
            _ => Reply::status(405),
        }
    })
    .unwrap();
    *origin_slot.lock().unwrap() = server.origin();

    let harness = Harness::new();
    let mcp_url = format!("{}/mcp", server.origin());
    harness.save("sf", json!({"kind": "streamable-http", "url": mcp_url}));
    let conn = harness.connect("sf");
    assert_eq!(conn["status"], "connecting");
    assert_eq!(approve(conn["authorization_url"].as_str().unwrap()).status, 200);
    assert_eq!(harness.connection("sf")["status"], "connected");

    let catalog = harness.mcp.catalog();
    let epoch = catalog.servers[0].epoch;
    let handle = harness.mcp.handle();

    // Open 8 independent sessions and warm up their initial handshakes while
    // `expired-soon-token` is still accepted for `initialize`.
    let sessions: Vec<_> = (0..8).map(|_| handle.open_session("sf")).collect();
    // Run 8 concurrent `tools/call` requests: each hits 401 at the barrier!
    std::thread::scope(|scope| {
        let mut joins = Vec::new();
        for session in &sessions {
            joins.push(scope.spawn(move || {
                let args = serde_json::Map::new();
                session.call(&Call {
                    epoch,
                    tool: "ping_tool",
                    arguments: &args,
                    timeout: Some(Duration::from_secs(15)),
                    cancelled: &|| false,
                })
            }));
        }
        for join in joins {
            let output = join.join().unwrap().expect("all 8 calls succeed via single-flight");
            assert_eq!(output.content[0].text.as_deref(), Some("ok-fresh"));
        }
    });

    // Exactly ONE refresh_token POST was sent across all 8 concurrent 401s!
    assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn save_when_job_queue_full_does_not_fabricate_credential_error() {
    let harness = Harness::new();
    // Fill `state.jobs` with 32 active jobs so spawning the save-inspection job
    // hits `TOO_MANY_JOBS` and falls back to `not_inspected`.
    let mut keep_alive = Vec::new();
    {
        let mut state = harness.mcp.shared.lock();
        for id in 1..=(MAX_JOBS as u64) {
            let (tx, rx) = mpsc::channel::<()>();
            keep_alive.push(tx);
            state.jobs.insert(
                id,
                super::Job {
                    name: format!("busy-{id}"),
                    cancel: Arc::new(AtomicBool::new(false)),
                    ended: rx,
                },
            );
        }
        state.next_job = (MAX_JOBS as u64) + 1;
    }

    let input: ServerInput =
        serde_json::from_value(json!({"transport": stdio_server(FakeMode::Ok)})).unwrap();
    let started = harness.mcp.save(None, "QueuedSave", input, None).unwrap();
    let Started::Done(saved) = started else {
        panic!("expected synchronous fallback when job slots are full");
    };
    assert_eq!(saved["name"], "QueuedSave");
    assert_eq!(saved["enabled"], false);
    // Regression check: `credential_error` must be null when no credential write failed!
    assert_eq!(saved["credential_error"], Value::Null);
    drop(keep_alive);
}

#[test]
fn callback_port_mismatch_and_ssrf_resource_metadata_hint_are_blocked() {
    use crate::mcp_client::test_support::fake_remote::{HttpServer, Reply};

    // 1. Callback listener rejects Host header naming a different port.
    let remote = remote(|_| {});
    let harness = Harness::new();
    harness.save("portcheck", oauth_server(&remote));
    let address = harness.connect("portcheck")["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let state = &query(&address)["state"];
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap();
    let wrong_port = client
        .get(format!("{}?state={state}&code=x", harness.callback_url()))
        .header("host", format!("127.0.0.1:{}", harness.port.wrapping_add(1)))
        .send()
        .unwrap();
    assert_eq!(wrong_port.status().as_u16(), 403);
    assert_eq!(wrong_port.text().unwrap(), "Invalid Host header.");
    assert_eq!(approve(&address).status, 200);

    // 2. SSRF protection: authorization server / resource metadata pointing at
    // link-local cloud metadata IP (169.254.169.254) or RFC1918 private LAN is
    // rejected Fail-Closed with UNSAFE_OAUTH_ENDPOINT.
    let ssrf_origin_slot: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let ssrf_origin_ref = ssrf_origin_slot.clone();
    let ssrf_server = HttpServer::start(0, move |req| {
        let origin = ssrf_origin_ref.lock().unwrap().clone();
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/.well-known/oauth-protected-resource/mcp") => Reply::json(
                200,
                json!({
                    "resource": format!("{origin}/mcp"),
                    "authorization_servers": ["https://169.254.169.254"],
                }),
            ),
            _ => Reply::status(401).with(
                "WWW-Authenticate",
                "Bearer resource_metadata=\"https://169.254.169.254/latest/meta-data\"",
            ),
        }
    })
    .unwrap();
    *ssrf_origin_slot.lock().unwrap() = ssrf_server.origin();
    harness.save(
        "ssrf",
        json!({"kind": "streamable-http", "url": format!("{}/mcp", ssrf_server.origin())}),
    );
    let conn = harness.connect("ssrf");
    assert_eq!(conn["status"], "invalid_server");
    assert_eq!(conn["message"], UNSAFE_OAUTH_ENDPOINT);

    // Also verify `WWW-Authenticate: Bearer resource_metadata="https://169.254.169.254/..."`
    // during an authenticated request refresh is blocked Fail-Closed rather than ignored.
    let ssrf_url = format!("{}/mcp", ssrf_server.origin());
    let ssrf_parsed = Url::parse(&ssrf_url).unwrap();
    let ssrf_id = oauth::identity(&ssrf_parsed, None);
    harness
        .mcp
        .shared
        .creds
        .update("ssrf", &ssrf_id, None, |cred| {
            cred.client_information = Some(
                json!({"client_id": "c1"})
                    .as_object()
                    .unwrap()
                    .clone(),
            );
            cred.tokens = Some(
                json!({"access_token": "expired", "refresh_token": "r1", "token_type": "Bearer"})
                    .as_object()
                    .unwrap()
                    .clone(),
            );
        })
        .unwrap();
    let refreshed = harness.refresh("ssrf");
    assert_eq!(refreshed["status"], "invalid_server");
    assert_eq!(refreshed["message"], BAD_HANDSHAKE);
}
