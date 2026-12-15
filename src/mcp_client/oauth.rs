//! OAuth for an MCP server whose authentication is `auto` (the
//! specification, section 3): discovery of the protected resource and of
//! its authorization server, the client (registered dynamically or by the
//! user), the authorization request with PKCE, the token requests and the
//! recovery from the errors an authorization server answers with.
//!
//! Nothing here opens a browser or waits for the user. [`authorize`] either
//! ends with tokens in the credential store or, for the provider of a
//! connect command, with the address the user has to visit.

use super::{
    credentials::{Credential, Credentials, Scope},
    model::{is_loopback_host, normalize_url, secure_url, HTTPS_REQUIRED},
    net::{read_body, read_prefix, BodyFault, Net, UNREACHABLE, USER_AGENT},
    zeroize::{constant_time_eq, wipe_json_value, wipe_slice, wipe_string, SecretString},
    Failure, FailureKind, PROTOCOL_VERSION,
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use rand::RngCore;
use reqwest::{
    blocking::Response,
    header::{HeaderMap, ACCEPT, AUTHORIZATION, WWW_AUTHENTICATE},
    Method,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use url::Url;

/// The name Naru registers itself with.
pub(super) const CLIENT_NAME: &str = "Naru Browser";
const MAX_METADATA_BYTES: usize = 1024 * 1024;

pub(super) const NEEDS_USER: &str = "MCP OAuth 인증에는 사용자 확인이 필요합니다.";
pub(super) const AUTHORIZATION_NOT_HTTPS: &str = "OAuth 인가 주소는 HTTPS여야 합니다.";
pub(super) const NO_REGISTRATION: &str = "인가 서버가 동적 클라이언트 등록을 지원하지 않습니다.";
pub(super) const CLIENT_MISSING: &str = "코드 교환에 필요한 OAuth 클라이언트 정보가 없습니다.";
pub(super) const ISSUER_MISMATCH: &str = "인가 서버의 발급자(issuer)가 일치하지 않습니다.";
pub(super) const BAD_METADATA: &str = "인가 서버의 메타데이터가 올바르지 않습니다.";
pub(super) const RESOURCE_MISMATCH: &str =
    "보호 자원 메타데이터의 resource가 이 MCP 서버의 주소와 맞지 않습니다.";
pub(super) const NO_CODE_RESPONSE_TYPE: &str = "인가 서버가 인가 코드 방식을 지원하지 않습니다.";
pub(super) const NO_S256: &str = "인가 서버가 PKCE S256을 지원하지 않습니다.";
const TOKEN_NOT_SECURE: &str = "OAuth 토큰 주소는 HTTPS여야 합니다.";
pub(super) const UNSAFE_OAUTH_ENDPOINT: &str =
    "보안 정책상 사설망·루프백 OAuth 주소로 연결할 수 없습니다.";
const VERIFIER_MISSING: &str = "인증 요청의 PKCE 검증값이 없습니다.";
const BAD_TOKEN_RESPONSE: &str = "인가 서버의 토큰 응답이 올바르지 않습니다.";
const BAD_REGISTRATION: &str = "인가 서버의 클라이언트 등록 응답이 올바르지 않습니다.";

/// Why the OAuth procedure stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AuthError {
    /// An OAuth error response: its `error` and what the server said.
    OAuth {
        code: String,
        description: String,
    },
    Failed(Failure),
}

impl AuthError {
    fn other(text: &str) -> Self {
        Self::Failed(Failure::other(text))
    }

    /// The failure of the connection this error ends.
    pub(super) fn into_failure(self) -> Failure {
        match self {
            Self::OAuth { code, description } => {
                let code = super::protocol::clean(&code, 80);
                let description = super::protocol::clean(&description, 300);
                Failure::other(if description.is_empty() {
                    format!("인가 서버가 요청을 거절했습니다({code}).")
                } else {
                    format!("인가 서버가 요청을 거절했습니다({code}): {description}")
                })
            }
            Self::Failed(failure) => failure,
        }
    }
}

/// The connection failed because only the user can go on: an authorization
/// request is ready, or would be for a provider that may send the user
/// somewhere. A server that answers 401 or 403 after everything was tried
/// is not this.
pub(super) fn needs_user(failure: &Failure) -> bool {
    failure.kind == FailureKind::AuthRequired && failure.text == NEEDS_USER
}

impl From<Failure> for AuthError {
    fn from(failure: Failure) -> Self {
        Self::Failed(failure)
    }
}

/// What only the provider of a connect command has: the `state` of its
/// authorization request, and what [`authorize`] left for the flow.
#[derive(Clone, Debug, Default)]
pub(super) struct Interactive {
    pub state: String,
    /// The address the user has to visit.
    pub authorization_url: Option<String>,
    /// The scope that was asked for.
    pub scope: Option<String>,
    /// Where the server said its resource metadata is.
    pub resource_metadata_url: Option<String>,
}

/// The OAuth side of one server for one piece of work.
pub(super) struct Provider<'a> {
    creds: &'a Credentials,
    name: String,
    server_url: Url,
    /// The client the user registered by hand, if any.
    client_id: Option<String>,
    identity: String,
    /// The generation of the credential when this provider was made.
    generation: u64,
    redirect_url: String,
    /// The limit of one request to an OAuth endpoint.
    timeout: Duration,
    /// Per-server single-flight mutex serializing concurrent token refreshes.
    refresh_lock: Arc<Mutex<()>>,
    /// Single-flight stale token hint distinguishing normal 401 refresh from
    /// step-up / bypass flows (`A-M5`).
    stale_token_hint: StaleTokenHint,
    pub interactive: Option<Interactive>,
}

#[derive(Clone, Debug)]
enum StaleTokenHint {
    Unspecified,
    Token(SecretString),
    Bypass,
}

/// The identity a credential is bound to.
pub(super) fn identity(server_url: &Url, client_id: Option<&str>) -> String {
    format!("{}|{}", normalize_url(server_url), client_id.unwrap_or(""))
}

/// 256-bit CSPRNG OAuth `state` parameter (base64url without padding, 43 chars).
pub(super) fn generate_state() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let state = URL_SAFE_NO_PAD.encode(bytes);
    wipe_slice(&mut bytes);
    state
}

/// Constant-time OAuth `state` verification.
pub(super) fn state_matches(expected: &str, actual: &str) -> bool {
    !expected.is_empty() && constant_time_eq(expected.as_bytes(), actual.as_bytes())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EndpointPurpose {
    ProtectedResourceMetadata,
    AuthorizationServerMetadata,
    Registration,
    Token,
    AuthorizationRedirect,
}

fn is_non_public_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_multicast()
        || octets[0] == 0
        // Shared CGNAT (100.64.0.0/10)
        || (octets[0] == 100 && (octets[1] & 0b1100_0000) == 0b0100_0000)
        // Benchmarking (198.18.0.0/15)
        || (octets[0] == 198 && (octets[1] & 0xfe) == 18)
        // Reserved Class E (240.0.0.0/4)
        || octets[0] >= 240
}

fn is_non_public_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            if allow_loopback && v4.is_loopback() {
                false
            } else {
                is_non_public_ipv4(v4)
            }
        }
        IpAddr::V6(v6) => {
            if let Some(mapped_v4) = v6.to_ipv4_mapped() {
                return is_non_public_ip(IpAddr::V4(mapped_v4), allow_loopback);
            }
            if allow_loopback && v6.is_loopback() {
                return false;
            }
            let seg = v6.segments();
            // Deprecated IPv4-compatible (`::/96`) and SIIT IPv4-translated (`::ffff:0:0/96`)
            let is_ipv4_compat_or_translated = seg[0..6] == [0, 0, 0, 0, 0, 0]
                || (seg[0..4] == [0, 0, 0, 0] && seg[4] == 0xffff && seg[5] == 0);
            // Well-Known NAT64 (`64:ff9b::/96`) and Local-Use NAT64 (`64:ff9b:1::/48`)
            let is_nat64 = seg[0] == 0x0064
                && seg[1] == 0xff9b
                && (seg[2..6] == [0, 0, 0, 0] || seg[2] == 0x0001);
            // Teredo (`2001:0000::/32`) and 6to4 (`2002::/16`)
            let is_tunnel = (seg[0] == 0x2001 && seg[1] == 0x0000) || seg[0] == 0x2002;
            // Deprecated Site-Local (`fec0::/10`)
            let is_site_local = (seg[0] & 0xffc0) == 0xfec0;
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_ipv4_compat_or_translated
                || is_nat64
                || is_tunnel
                || is_site_local
                // Unique Local Address (fc00::/7)
                || (seg[0] & 0xfe00) == 0xfc00
                // Link-Local Unicast (fe80::/10)
                || (seg[0] & 0xffc0) == 0xfe80
                // Documentation (2001:db8::/32)
                || (seg[0] == 0x2001 && seg[1] == 0x0db8)
        }
    }
}

/// Blocks SSRF redirection from a remote HTTPS MCP server to loopback,
/// link-local (169.254.x.x / fe80::/10), RFC1918 or IPv6 ULA addresses.
/// Loopback OAuth endpoints are permitted only when `server_url` is itself on
/// loopback.
pub(super) fn validate_oauth_endpoint(
    server_url: &Url,
    target_url: &Url,
    purpose: EndpointPurpose,
) -> Result<(), AuthError> {
    if matches!(target_url.scheme(), "javascript" | "data" | "vbscript") {
        return Err(AuthError::other(BAD_METADATA));
    }
    if !target_url.username().is_empty() || target_url.password().is_some() {
        return Err(AuthError::other(UNSAFE_OAUTH_ENDPOINT));
    }
    let server_is_loopback = server_url.host_str().is_some_and(is_loopback_host);
    if !server_is_loopback {
        if target_url.scheme() != "https" {
            return Err(AuthError::other(match purpose {
                EndpointPurpose::Token => TOKEN_NOT_SECURE,
                EndpointPurpose::AuthorizationRedirect => AUTHORIZATION_NOT_HTTPS,
                _ => HTTPS_REQUIRED,
            }));
        }
    } else {
        match purpose {
            EndpointPurpose::Token => {
                if !secure_token_endpoint(target_url) {
                    return Err(AuthError::other(TOKEN_NOT_SECURE));
                }
            }
            EndpointPurpose::AuthorizationRedirect => {
                if !secure_url(target_url) {
                    return Err(AuthError::other(AUTHORIZATION_NOT_HTTPS));
                }
            }
            _ => {
                if !secure_url(target_url) {
                    return Err(AuthError::other(HTTPS_REQUIRED));
                }
            }
        }
    }
    match target_url.host() {
        None => Err(AuthError::other(BAD_METADATA)),
        Some(url::Host::Ipv4(v4)) => {
            if is_non_public_ip(IpAddr::V4(v4), server_is_loopback) {
                Err(AuthError::other(UNSAFE_OAUTH_ENDPOINT))
            } else {
                Ok(())
            }
        }
        Some(url::Host::Ipv6(v6)) => {
            if is_non_public_ip(IpAddr::V6(v6), server_is_loopback) {
                Err(AuthError::other(UNSAFE_OAUTH_ENDPOINT))
            } else {
                Ok(())
            }
        }
        Some(url::Host::Domain(domain)) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            if lower.is_empty() || matches!(lower.as_str(), "0.0.0.0" | "::") {
                return Err(AuthError::other(UNSAFE_OAUTH_ENDPOINT));
            }
            if !server_is_loopback
                && (is_loopback_host(&lower)
                    || lower == "localhost"
                    || lower.ends_with(".localhost")
                    || lower.ends_with(".local")
                    || lower.ends_with(".internal"))
            {
                return Err(AuthError::other(UNSAFE_OAUTH_ENDPOINT));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
type TestDnsResolver = dyn Fn(&str, u16) -> Result<Vec<SocketAddr>, ()>;

#[cfg(test)]
thread_local! {
    static TEST_DNS_RESOLVER: std::cell::RefCell<Option<Box<TestDnsResolver>>> =
        std::cell::RefCell::new(None);
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PinnedDomain {
    domain: String,
    addrs: Vec<SocketAddr>,
}

fn resolve_domain_addrs(
    domain: &str,
    port: u16,
    server_is_loopback: bool,
) -> Result<Vec<SocketAddr>, Failure> {
    #[cfg(test)]
    {
        let hooked = TEST_DNS_RESOLVER.with(|slot| {
            slot.borrow()
                .as_ref()
                .map(|resolver| resolver(domain, port))
        });
        if let Some(result) = hooked {
            let addrs = result.map_err(|()| Failure::new(FailureKind::Network, UNREACHABLE))?;
            if addrs.is_empty() {
                return Err(Failure::new(FailureKind::Network, UNREACHABLE));
            }
            return Ok(addrs);
        }
    }
    let lower = domain.trim_end_matches('.').to_ascii_lowercase();
    if server_is_loopback && (lower == "localhost" || lower.ends_with(".localhost")) {
        if let Ok(iter) = (domain, port).to_socket_addrs() {
            let loopback_addrs: Vec<SocketAddr> =
                iter.filter(|addr| addr.ip().is_loopback()).collect();
            if !loopback_addrs.is_empty() {
                return Ok(loopback_addrs);
            }
        }
        return Ok(vec![
            SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port)),
        ]);
    }
    let addrs: Vec<SocketAddr> = (domain, port)
        .to_socket_addrs()
        .map_err(|_| Failure::new(FailureKind::Network, UNREACHABLE))?
        .collect();
    if addrs.is_empty() {
        return Err(Failure::new(FailureKind::Network, UNREACHABLE));
    }
    Ok(addrs)
}

/// Validates `target_url` and, when `target_url` uses a domain name, resolves
/// its DNS records up front (even when `server_url` is on loopback), rejects
/// any non-public IP (or fails closed on DNS failure), and returns the exact
/// validated `SocketAddr` list to pin via `ClientBuilder::resolve_to_addrs` so
/// DNS rebinding TOCTOU cannot occur on connection establishment.
fn validate_and_resolve_oauth_endpoint(
    server_url: &Url,
    target_url: &Url,
    purpose: EndpointPurpose,
) -> Result<Option<PinnedDomain>, AuthError> {
    validate_oauth_endpoint(server_url, target_url, purpose)?;
    let server_is_loopback = server_url.host_str().is_some_and(is_loopback_host);
    match target_url.host() {
        Some(url::Host::Domain(domain)) => {
            let default_port = if target_url.scheme() == "http" {
                80
            } else {
                443
            };
            let port = target_url.port_or_known_default().unwrap_or(default_port);
            let lookup_host = domain.trim_end_matches('.');
            let addrs = resolve_domain_addrs(lookup_host, port, server_is_loopback)?;
            for addr in &addrs {
                if is_non_public_ip(addr.ip(), server_is_loopback) {
                    return Err(AuthError::other(UNSAFE_OAUTH_ENDPOINT));
                }
            }
            Ok(Some(PinnedDomain {
                domain: domain.to_owned(),
                addrs,
            }))
        }
        Some(url::Host::Ipv4(_)) | Some(url::Host::Ipv6(_)) => Ok(None),
        None => Err(AuthError::other(BAD_METADATA)),
    }
}

fn build_oauth_request(
    net: &Net,
    url: &Url,
    pinned: Option<&PinnedDomain>,
    method: Method,
    timeout: Duration,
) -> Result<reqwest::blocking::RequestBuilder, Failure> {
    let Some(pinned) = pinned else {
        return net.request(method, url, timeout);
    };
    if !secure_url(url) {
        return Err(Failure::other(HTTPS_REQUIRED));
    }
    if timeout.is_zero() {
        return Err(Failure::timeout());
    }
    let direct = url.host_str().is_some_and(is_loopback_host)
        || pinned.addrs.iter().all(|addr| addr.ip().is_loopback());
    let mut builder = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .user_agent(USER_AGENT)
        .resolve_to_addrs(&pinned.domain, &pinned.addrs);
    if direct {
        builder = builder.no_proxy();
    }
    let client = builder
        .build()
        .map_err(|_| Failure::other("네트워크 작업을 시작하지 못했습니다."))?;
    Ok(client.request(method, url.clone()).timeout(timeout))
}

impl<'a> Provider<'a> {
    pub(super) fn new(
        creds: &'a Credentials,
        name: &str,
        server_url: &Url,
        client_id: Option<&str>,
        redirect_url: &str,
        timeout: Duration,
    ) -> Self {
        Self {
            creds,
            name: name.to_owned(),
            server_url: server_url.clone(),
            client_id: client_id.map(str::to_owned),
            identity: identity(server_url, client_id),
            generation: creds.generation(name),
            redirect_url: redirect_url.to_owned(),
            timeout,
            refresh_lock: Arc::new(Mutex::new(())),
            stale_token_hint: StaleTokenHint::Unspecified,
            interactive: None,
        }
    }

    pub(super) fn with_refresh_lock(mut self, refresh_lock: Arc<Mutex<()>>) -> Self {
        self.refresh_lock = refresh_lock;
        self
    }

    pub(super) fn refresh_lock(&self) -> Arc<Mutex<()>> {
        Arc::clone(&self.refresh_lock)
    }

    pub(super) fn set_stale_access_token(&mut self, token: Option<SecretString>) {
        self.stale_token_hint = match token {
            Some(token) => StaleTokenHint::Token(token),
            None => StaleTokenHint::Bypass,
        };
    }

    /// The provider of a flow that began earlier, with the generation it
    /// began with.
    pub(super) fn with_generation(mut self, generation: u64) -> Self {
        self.generation = generation;
        self
    }

    pub(super) fn interactive(mut self, state: String) -> Self {
        self.interactive = Some(Interactive {
            state,
            ..Interactive::default()
        });
        self
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    pub(super) fn credential(&self) -> Credential {
        self.creds.read(&self.name, &self.identity)
    }

    fn credential_with_revision(&self) -> (Credential, u64) {
        self.creds.read_with_revision(&self.name, &self.identity)
    }

    pub(super) fn access_token_secret(&self) -> Option<SecretString> {
        self.credential()
            .token("access_token")
            .map(SecretString::from)
    }

    pub(super) fn has_tokens(&self) -> bool {
        self.credential().tokens.is_some()
    }

    fn save(&self, edit: impl FnOnce(&mut Credential)) -> Result<(), AuthError> {
        self.creds
            .update(&self.name, &self.identity, Some(self.generation), edit)
            .map_err(|error| AuthError::other(&error))
    }

    fn save_cas(&self, expected_revision: u64, edit: impl FnOnce(&mut Credential)) -> Result<(), AuthError> {
        self.creds
            .update_cas(
                &self.name,
                &self.identity,
                Some(self.generation),
                expected_revision,
                edit,
            )
            .map(|_| ())
            .map_err(|error| AuthError::other(&error))
    }

    /// Removes a part of the credential, unless it was deleted since this
    /// provider was made.
    pub(super) fn invalidate(&mut self, scope: Scope) -> Result<(), AuthError> {
        let current = self.creds.generation(&self.name) == self.generation;
        let result = self
            .creds
            .invalidate(&self.name, &self.identity, self.generation, scope);
        if current && scope == Scope::All {
            // This provider goes on with the credential it just emptied.
            self.generation = self.creds.generation(&self.name);
        }
        result.map_err(|error| AuthError::other(&error))
    }

    /// The client of the token requests: the one the user registered, or
    /// the one that was registered dynamically.
    fn client(&self) -> Option<Client> {
        let mut credential = self.credential();
        if let Some(id) = &self.client_id {
            return Some(Client {
                id: id.clone(),
                secret: credential.client_secret.take().map(SecretString::new),
                auth_method: None,
            });
        }
        let information = credential.client_information.as_ref()?;
        let text = |key: &str| {
            information
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        Some(Client {
            id: text("client_id")?,
            secret: text("client_secret").map(SecretString::new),
            auth_method: text("token_endpoint_auth_method"),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Client {
    id: String,
    secret: Option<SecretString>,
    /// What the registration answered it would use.
    auth_method: Option<String>,
}

/// The code an authorization came back with.
#[derive(Clone, Debug)]
pub(super) struct Code {
    pub code: String,
    /// The `iss` parameter of the callback.
    pub iss: Option<String>,
}

/// What [`authorize`] is asked to do.
#[derive(Clone, Debug, Default)]
pub(super) struct Request {
    /// Exchange this code for tokens.
    pub code: Option<Code>,
    /// The scope the server named in its challenge.
    pub scope: Option<String>,
    /// `resource_metadata` of the challenge.
    pub resource_metadata_url: Option<String>,
    /// The token lacks a scope: a refresh would not help.
    pub skip_refresh: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// Tokens are stored.
    Authorized,
    /// The user has to visit the address the provider holds.
    Redirect,
}

// ---------------------------------------------------------------- challenge

/// The parameters of a `WWW-Authenticate: Bearer` header.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Challenge {
    pub resource_metadata: Option<String>,
    pub scope: Option<String>,
    pub error: Option<String>,
}

impl Challenge {
    pub(super) fn of(headers: &HeaderMap) -> Self {
        headers
            .get_all(WWW_AUTHENTICATE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find_map(Self::parse)
            .unwrap_or_default()
    }

    fn parse(header: &str) -> Option<Self> {
        #[derive(Debug)]
        enum Item {
            Scheme(String),
            Param(String, String),
        }

        let is_tchar = |c: char| {
            c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    '!' | '#' | '$' | '%' | '&' | '\'' | '*' | '+' | '-' | '.' | '^' | '_' | '`' | '|' | '~'
                )
        };
        let bytes = header.trim();
        if bytes.is_empty() {
            return None;
        }
        let mut chars = bytes.chars().peekable();
        let mut items = Vec::new();
        while chars.peek().is_some() {
            while chars.peek().is_some_and(|c| c.is_whitespace() || *c == ',') {
                chars.next();
            }
            if chars.peek().is_none() {
                break;
            }
            let mut token = String::new();
            while chars.peek().is_some_and(|&c| is_tchar(c)) {
                if let Some(c) = chars.next() {
                    token.push(c);
                }
            }
            if token.is_empty() {
                // Skip malformed character so parsing terminates cleanly.
                chars.next();
                continue;
            }
            while chars.peek().is_some_and(|c| c.is_whitespace() && *c != '\n') {
                chars.next();
            }
            if chars.peek() == Some(&'=') {
                chars.next();
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
                // Bare token68 (e.g. `Basic dXNlcjpwYXNz==`) is a single value, not key=val, when
                // immediately after a scheme and containing trailing `=`; for Bearer/DPoP params,
                // read either RFC 7235 quoted-string (with `\"` / `\\` escapes) or token.
                let value = if chars.peek() == Some(&'"') {
                    chars.next();
                    let mut out = String::new();
                    let mut escaped = false;
                    for ch in chars.by_ref() {
                        if escaped {
                            out.push(ch);
                            escaped = false;
                        } else if ch == '\\' {
                            escaped = true;
                        } else if ch == '"' {
                            break;
                        } else {
                            out.push(ch);
                        }
                    }
                    out
                } else {
                    let mut out = String::new();
                    while chars
                        .peek()
                        .is_some_and(|&c| c != ',' && !c.is_whitespace())
                    {
                        if let Some(c) = chars.next() {
                            out.push(c);
                        }
                    }
                    out
                };
                items.push(Item::Param(token, value));
            } else {
                items.push(Item::Scheme(token));
            }
        }

        // Locate the first `Bearer` or `DPoP` challenge followed by at least one
        // item (or trailing parameters), matching RFC 7235 multi-challenge lists.
        let mut index = 0;
        while index < items.len() {
            let Item::Scheme(scheme) = &items[index] else {
                index += 1;
                continue;
            };
            let supported =
                scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("dpop");
            index += 1;
            let start = index;
            while index < items.len() && !matches!(items[index], Item::Scheme(_)) {
                index += 1;
            }
            if !supported {
                continue;
            }
            // Bare `Bearer` without parameters returns `None` (preserved contract).
            if start == index && bytes.eq_ignore_ascii_case(scheme) {
                return None;
            }
            let mut out = Self::default();
            for item in &items[start..index] {
                if let Item::Param(name, value) = item {
                    if name.eq_ignore_ascii_case("resource_metadata")
                        && out.resource_metadata.is_none()
                    {
                        out.resource_metadata = Some(value.clone());
                    } else if name.eq_ignore_ascii_case("scope") && out.scope.is_none() {
                        out.scope = Some(value.clone());
                    } else if name.eq_ignore_ascii_case("error") && out.error.is_none() {
                        out.error = Some(value.clone());
                    }
                }
            }
            return Some(out);
        }
        None
    }
}

/// The scopes of both texts, each once, in the order they came.
pub(super) fn merge_scopes(existing: Option<&str>, required: Option<&str>) -> Option<String> {
    let mut scopes: Vec<&str> = Vec::new();
    for scope in existing
        .into_iter()
        .chain(required)
        .flat_map(str::split_whitespace)
    {
        if !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
    (!scopes.is_empty()).then(|| scopes.join(" "))
}

// ---------------------------------------------------------------- discovery

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProtectedResource {
    resource: String,
    authorization_servers: Vec<String>,
    scopes_supported: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ServerMetadata {
    issuer: String,
    authorization_endpoint: Url,
    token_endpoint: Url,
    registration_endpoint: Option<Url>,
    response_types_supported: Vec<String>,
    code_challenge_methods_supported: Option<Vec<String>>,
    token_endpoint_auth_methods_supported: Vec<String>,
    iss_parameter_supported: bool,
}

enum Fetched {
    Json(Value),
    /// 4xx or 502: nothing is published at this address.
    Missing,
    Status(u16),
    Invalid,
}

fn fetch_metadata(
    net: &Net,
    url: &Url,
    pinned: Option<&PinnedDomain>,
    timeout: Duration,
) -> Result<Fetched, Failure> {
    let deadline = Instant::now() + timeout;
    let request = build_oauth_request(net, url, pinned, Method::GET, timeout)?
        .header(ACCEPT, "application/json")
        .header("MCP-Protocol-Version", PROTOCOL_VERSION);
    let mut response = net.send(request)?;
    let status = response.status().as_u16();
    if (400..500).contains(&status) || status == 502 {
        return Ok(Fetched::Missing);
    }
    if !response.status().is_success() {
        let _ = read_prefix(&mut response, 256);
        return Ok(Fetched::Status(status));
    }
    match read_body(&mut response, MAX_METADATA_BYTES, deadline) {
        Ok(body) => Ok(serde_json::from_slice(&body).map_or(Fetched::Invalid, Fetched::Json)),
        Err(BodyFault::Timeout) => Err(Failure::timeout()),
        Err(_) => Ok(Fetched::Invalid),
    }
}

/// `url` with another path and neither query nor fragment.
fn at_path(url: &Url, path: &str) -> Url {
    let mut url = url.clone();
    url.set_path(path);
    url.set_query(None);
    url.set_fragment(None);
    url
}

/// Where the metadata of the protected resource is looked for: below the
/// well-known path with the path of the server, then without it.
fn protected_resource_urls(server_url: &Url) -> Vec<Url> {
    let path = server_url.path().trim_end_matches('/');
    let mut urls = vec![at_path(
        server_url,
        &format!("/.well-known/oauth-protected-resource{path}"),
    )];
    if !path.is_empty() {
        urls.push(at_path(server_url, "/.well-known/oauth-protected-resource"));
    }
    urls
}

/// Where the metadata of an authorization server is looked for, in order.
fn authorization_server_urls(server: &Url) -> Vec<Url> {
    let path = server.path().trim_end_matches('/');
    let mut urls = vec![
        at_path(
            server,
            &format!("/.well-known/oauth-authorization-server{path}"),
        ),
        at_path(server, &format!("/.well-known/openid-configuration{path}")),
    ];
    if !path.is_empty() {
        urls.push(at_path(
            server,
            &format!("{path}/.well-known/openid-configuration"),
        ));
    }
    urls
}

fn strings(value: &Value, key: &str) -> Option<Vec<String>> {
    value.get(key)?.as_array().map(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    })
}

fn parse_protected_resource(value: &Value) -> Option<ProtectedResource> {
    Some(ProtectedResource {
        resource: value.get("resource")?.as_str()?.to_owned(),
        authorization_servers: strings(value, "authorization_servers").unwrap_or_default(),
        scopes_supported: strings(value, "scopes_supported"),
    })
}

/// An address of the metadata; a script address is never one.
fn endpoint(value: &Value, key: &str) -> Result<Option<Url>, AuthError> {
    let Some(text) = value.get(key).filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let url = text
        .as_str()
        .and_then(|text| Url::parse(text).ok())
        .filter(|url| !matches!(url.scheme(), "javascript" | "data" | "vbscript"))
        .ok_or_else(|| AuthError::other(BAD_METADATA))?;
    Ok(Some(url))
}

fn parse_server_metadata(value: &Value) -> Result<ServerMetadata, AuthError> {
    let bad = || AuthError::other(BAD_METADATA);
    Ok(ServerMetadata {
        issuer: value
            .get("issuer")
            .and_then(Value::as_str)
            .ok_or_else(bad)?
            .to_owned(),
        authorization_endpoint: endpoint(value, "authorization_endpoint")?.ok_or_else(bad)?,
        token_endpoint: endpoint(value, "token_endpoint")?.ok_or_else(bad)?,
        registration_endpoint: endpoint(value, "registration_endpoint")?,
        response_types_supported: strings(value, "response_types_supported").ok_or_else(bad)?,
        code_challenge_methods_supported: strings(value, "code_challenge_methods_supported"),
        token_endpoint_auth_methods_supported: strings(
            value,
            "token_endpoint_auth_methods_supported",
        )
        .unwrap_or_default(),
        iss_parameter_supported: value
            .get("authorization_response_iss_parameter_supported")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn same_issuer(issuer: &str, server: &Url) -> bool {
    Url::parse(issuer).is_ok_and(|issuer| {
        issuer.as_str().trim_end_matches('/') == server.as_str().trim_end_matches('/')
    })
}

/// The metadata of the protected resource, from where the challenge said
/// or from the well-known paths. Not finding any is no error, and neither
/// is an address that cannot be asked (a redirect, an address outside the
/// HTTPS rule, no answer in time): the procedure goes on without it. Only
/// a network that cannot be reached ends it.
fn discover_protected_resource(
    net: &Net,
    provider: &Provider,
    hint: Option<&str>,
) -> Result<Option<ProtectedResource>, AuthError> {
    // A hint that is no address is no hint.
    let urls = match hint.and_then(|hint| Url::parse(hint).ok()) {
        Some(url) => {
            validate_oauth_endpoint(
                &provider.server_url,
                &url,
                EndpointPurpose::ProtectedResourceMetadata,
            )?;
            vec![url]
        }
        None => protected_resource_urls(&provider.server_url),
    };
    for (index, url) in urls.iter().enumerate() {
        let pinned = validate_and_resolve_oauth_endpoint(
            &provider.server_url,
            url,
            EndpointPurpose::ProtectedResourceMetadata,
        )?;
        match fetch_metadata(net, url, pinned.as_ref(), provider.timeout) {
            Ok(Fetched::Json(value)) => return Ok(parse_protected_resource(&value)),
            Ok(Fetched::Missing) if index + 1 < urls.len() => {}
            Err(failure) if failure.kind == FailureKind::Network => return Err(failure.into()),
            _ => return Ok(None),
        }
    }
    Ok(None)
}

/// The metadata of the authorization server; `None` when it publishes none.
fn discover_authorization_server(
    net: &Net,
    provider: &Provider,
    server: &Url,
) -> Result<Option<ServerMetadata>, AuthError> {
    for url in authorization_server_urls(server) {
        let pinned = validate_and_resolve_oauth_endpoint(
            &provider.server_url,
            &url,
            EndpointPurpose::AuthorizationServerMetadata,
        )?;
        match fetch_metadata(net, &url, pinned.as_ref(), provider.timeout)? {
            Fetched::Missing => {}
            Fetched::Status(status) => {
                return Err(AuthError::Failed(Failure::other(format!(
                    "인가 서버의 메타데이터를 읽지 못했습니다(HTTP {status})."
                ))))
            }
            Fetched::Invalid => return Err(AuthError::other(BAD_METADATA)),
            Fetched::Json(value) => {
                let metadata = parse_server_metadata(&value)?;
                if !same_issuer(&metadata.issuer, server) {
                    return Err(AuthError::other(ISSUER_MISMATCH));
                }
                return Ok(Some(metadata));
            }
        }
    }
    Ok(None)
}

/// The `resource` of the requests: what the metadata of the protected
/// resource names, when that covers the address of the server.
fn select_resource(
    server_url: &Url,
    metadata: Option<&ProtectedResource>,
) -> Result<Option<String>, AuthError> {
    let Some(metadata) = metadata else {
        return Ok(None);
    };
    let mismatch = || AuthError::other(RESOURCE_MISMATCH);
    let resource = Url::parse(&metadata.resource).map_err(|_| mismatch())?;
    let below = |path: &str| format!("{}/", path.trim_end_matches('/'));
    if resource.origin() != server_url.origin()
        || !below(server_url.path()).starts_with(&below(resource.path()))
    {
        return Err(mismatch());
    }
    Ok(Some(resource.into()))
}

struct Endpoints {
    authorization: Url,
    token: Url,
    registration: Option<Url>,
}

impl Endpoints {
    /// The endpoints of the metadata, or the default paths of a server that
    /// publishes none.
    fn new(server: &Url, metadata: Option<&ServerMetadata>) -> Self {
        match metadata {
            Some(metadata) => Self {
                authorization: metadata.authorization_endpoint.clone(),
                token: metadata.token_endpoint.clone(),
                registration: metadata.registration_endpoint.clone(),
            },
            None => Self {
                authorization: at_path(server, "/authorize"),
                token: at_path(server, "/token"),
                registration: Some(at_path(server, "/register")),
            },
        }
    }
}

// ---------------------------------------------------------------- requests

/// The OAuth error of a response that is not a success.
fn error_response(status: u16, body: &[u8]) -> AuthError {
    let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    match value.get("error").and_then(Value::as_str) {
        Some(code) => AuthError::OAuth {
            code: code.to_owned(),
            description: value
                .get("error_description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        },
        None => AuthError::OAuth {
            code: "server_error".into(),
            description: format!("HTTP {status}"),
        },
    }
}

fn body_of(mut response: Response, deadline: Instant) -> Result<(u16, Vec<u8>), AuthError> {
    let status = response.status().as_u16();
    match read_body(&mut response, MAX_METADATA_BYTES, deadline) {
        Ok(body) => Ok((status, body)),
        Err(BodyFault::Timeout) => Err(Failure::timeout().into()),
        Err(_) => Ok((status, Vec::new())),
    }
}

/// Registers Naru as a client and returns the answer as it came.
fn register_client(
    net: &Net,
    provider: &Provider,
    endpoints: &Endpoints,
    scope: Option<&str>,
) -> Result<Map<String, Value>, AuthError> {
    let url = endpoints
        .registration
        .as_ref()
        .ok_or_else(|| AuthError::other(NO_REGISTRATION))?;
    let pinned = validate_and_resolve_oauth_endpoint(
        &provider.server_url,
        url,
        EndpointPurpose::Registration,
    )?;
    let mut body = json!({
        "client_name": CLIENT_NAME,
        "redirect_uris": [provider.redirect_url],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        // The redirect address is on this computer.
        "application_type": "native",
    });
    if let Some(scope) = scope {
        body["scope"] = json!(scope);
    }
    let deadline = Instant::now() + provider.timeout;
    let request = build_oauth_request(net, url, pinned.as_ref(), Method::POST, provider.timeout)?
        .header(ACCEPT, "application/json")
        .json(&body);
    let (status, body) = body_of(net.send(request)?, deadline)?;
    let body = super::zeroize::SecretBytes::new(body);
    if !(200..300).contains(&status) {
        return Err(error_response(status, body.as_slice()));
    }
    let mut parsed = serde_json::from_slice::<Value>(body.as_slice()).unwrap_or(Value::Null);
    let info = parsed
        .as_object()
        .filter(|information| information.get("client_id").is_some_and(Value::is_string))
        .cloned();
    wipe_json_value(&mut parsed);
    info.ok_or_else(|| AuthError::other(BAD_REGISTRATION))
}

#[derive(Debug, PartialEq, Eq)]
enum ClientAuth {
    Basic,
    Post,
    None,
}

/// How the client authenticates at the token endpoint: what the
/// registration answered when the server supports it or names no method
/// at all, otherwise the most careful way the server offers for what the
/// client has.
fn select_client_auth(client: &Client, supported: &[String]) -> ClientAuth {
    let has_secret = client.secret.is_some();
    let offers = |method: &str| supported.iter().any(|offered| offered == method);
    if let Some(method) = client
        .auth_method
        .as_deref()
        .filter(|method| supported.is_empty() || offers(method))
    {
        match method {
            "client_secret_basic" => return ClientAuth::Basic,
            "client_secret_post" => return ClientAuth::Post,
            "none" => return ClientAuth::None,
            _ => {}
        }
    }
    if supported.is_empty() {
        return if has_secret {
            ClientAuth::Basic
        } else {
            ClientAuth::None
        };
    }
    if has_secret && offers("client_secret_basic") {
        ClientAuth::Basic
    } else if has_secret && offers("client_secret_post") {
        ClientAuth::Post
    } else if offers("none") || !has_secret {
        ClientAuth::None
    } else {
        ClientAuth::Post
    }
}

/// The token endpoint has to be `https`, or on this computer by one of its
/// three plain names.
fn secure_token_endpoint(url: &Url) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => matches!(
            url.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
        ),
        _ => false,
    }
}

/// One request to the token endpoint. Returns the token response.
fn token_request(
    net: &Net,
    provider: &Provider,
    endpoints: &Endpoints,
    metadata: Option<&ServerMetadata>,
    client: &Client,
    mut parameters: Vec<(&'static str, String)>,
) -> Result<Map<String, Value>, AuthError> {
    if !secure_token_endpoint(&endpoints.token) {
        return Err(AuthError::other(TOKEN_NOT_SECURE));
    }
    let pinned = validate_and_resolve_oauth_endpoint(
        &provider.server_url,
        &endpoints.token,
        EndpointPurpose::Token,
    )?;
    let supported = metadata.map_or(&[][..], |metadata| {
        &metadata.token_endpoint_auth_methods_supported
    });
    let deadline = Instant::now() + provider.timeout;
    let mut request = build_oauth_request(
        net,
        &endpoints.token,
        pinned.as_ref(),
        Method::POST,
        provider.timeout,
    )?
    .header(ACCEPT, "application/json");
    let secret = client
        .secret
        .as_ref()
        .map(SecretString::expose)
        .unwrap_or_default();
    match select_client_auth(client, supported) {
        ClientAuth::Basic => {
            let raw_pair = SecretString::new(format!("{}:{secret}", client.id));
            let pair = SecretString::new(STANDARD.encode(raw_pair.expose()));
            let header_text = SecretString::new(format!("Basic {}", pair.expose()));
            let mut header = reqwest::header::HeaderValue::from_str(header_text.expose())
                .map_err(|_| AuthError::other(BAD_TOKEN_RESPONSE))?;
            drop(header_text);
            header.set_sensitive(true);
            request = request.header(AUTHORIZATION, header);
        }
        ClientAuth::Post => {
            parameters.push(("client_id", client.id.clone()));
            parameters.extend(
                client
                    .secret
                    .as_ref()
                    .map(|secret| ("client_secret", secret.expose().to_owned())),
            );
        }
        ClientAuth::None => parameters.push(("client_id", client.id.clone())),
    }
    let response_result = net.send(request.form(&parameters));
    for (_, val) in &mut parameters {
        wipe_string(val);
    }
    let (status, body) = body_of(response_result?, deadline)?;
    let body = super::zeroize::SecretBytes::new(body);
    let mut value: Value = serde_json::from_slice(body.as_slice()).unwrap_or(Value::Null);
    if !(200..300).contains(&status) || value.get("error").is_some_and(Value::is_string) {
        wipe_json_value(&mut value);
        return Err(error_response(status, body.as_slice()));
    }
    let tokens = value
        .as_object()
        .filter(|tokens| {
            ["access_token", "token_type"]
                .iter()
                .all(|key| tokens.get(*key).is_some_and(Value::is_string))
        })
        .cloned();
    wipe_json_value(&mut value);
    tokens.ok_or_else(|| AuthError::other(BAD_TOKEN_RESPONSE))
}

/// The `iss` of the callback has to be the issuer of the metadata, when
/// there is an `iss` or when the server says it sends one. A server that
/// publishes no metadata has no issuer an `iss` could be.
fn check_issuer(metadata: Option<&ServerMetadata>, iss: Option<&str>) -> Result<(), AuthError> {
    let announced = metadata.is_some_and(|metadata| metadata.iss_parameter_supported);
    if iss.is_none() && !announced {
        return Ok(());
    }
    let matches = match (metadata, iss) {
        (Some(metadata), Some(iss)) => iss == metadata.issuer,
        _ => false,
    };
    if matches {
        Ok(())
    } else {
        Err(AuthError::other(ISSUER_MISMATCH))
    }
}

/// A PKCE verifier and its S256 challenge.
fn pkce() -> (SecretString, String) {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let verifier = SecretString::new(URL_SAFE_NO_PAD.encode(bytes));
    wipe_slice(&mut bytes);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.expose().as_bytes()));
    (verifier, challenge)
}

/// Builds the authorization request. The provider of a connect command
/// keeps its address and the verifier; any other provider cannot send the
/// user anywhere.
fn start_authorization(
    provider: &mut Provider,
    endpoints: &Endpoints,
    metadata: Option<&ServerMetadata>,
    client: &Client,
    scope: Option<String>,
    resource: Option<&str>,
    resource_metadata_url: Option<&str>,
) -> Result<Outcome, AuthError> {
    if let Some(metadata) = metadata {
        if !metadata
            .response_types_supported
            .iter()
            .any(|kind| kind == "code")
        {
            return Err(AuthError::other(NO_CODE_RESPONSE_TYPE));
        }
        if metadata
            .code_challenge_methods_supported
            .as_ref()
            .is_some_and(|methods| !methods.iter().any(|method| method == "S256"))
        {
            return Err(AuthError::other(NO_S256));
        }
    }
    let (verifier, challenge) = pkce();
    let mut url = endpoints.authorization.clone();
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", &client.id)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("redirect_uri", &provider.redirect_url);
        if let Some(interactive) = &provider.interactive {
            query.append_pair("state", &interactive.state);
        }
        if let Some(scope) = &scope {
            query.append_pair("scope", scope);
            if scope
                .split_whitespace()
                .any(|part| part == "offline_access")
            {
                query.append_pair("prompt", "consent");
            }
        }
        if let Some(resource) = resource {
            query.append_pair("resource", resource);
        }
    }
    if !secure_url(&url) {
        return Err(AuthError::other(AUTHORIZATION_NOT_HTTPS));
    }
    validate_oauth_endpoint(
        &provider.server_url,
        &url,
        EndpointPurpose::AuthorizationRedirect,
    )?;
    if provider.interactive.is_none() {
        return Err(AuthError::Failed(Failure::new(
            FailureKind::AuthRequired,
            NEEDS_USER,
        )));
    }
    provider.save(|credential| credential.code_verifier = Some(verifier.expose().to_owned()))?;
    if let Some(interactive) = provider.interactive.as_mut() {
        interactive.authorization_url = Some(url.into());
        interactive.scope = scope;
        interactive.resource_metadata_url = resource_metadata_url.map(str::to_owned);
    }
    Ok(Outcome::Redirect)
}

// ---------------------------------------------------------------- procedure

fn authorize_once(
    net: &Net,
    provider: &mut Provider,
    request: &Request,
) -> Result<Outcome, AuthError> {
    let hint = request.resource_metadata_url.as_deref();
    let resource_metadata = discover_protected_resource(net, provider, hint)?;
    let server = match resource_metadata
        .as_ref()
        .and_then(|metadata| metadata.authorization_servers.first())
    {
        Some(server) => Url::parse(server).map_err(|_| AuthError::other(BAD_METADATA))?,
        // The server is its own authorization server.
        None => at_path(&provider.server_url, "/"),
    };
    if !secure_url(&server) {
        return Err(AuthError::other(HTTPS_REQUIRED));
    }
    validate_oauth_endpoint(
        &provider.server_url,
        &server,
        EndpointPurpose::AuthorizationServerMetadata,
    )?;
    let resource = select_resource(&provider.server_url, resource_metadata.as_ref())?;
    let metadata = discover_authorization_server(net, provider, &server)?;
    let endpoints = match &metadata {
        Some(metadata) => Endpoints::new(&server, Some(metadata)),
        None => Endpoints::new(&server, None),
    };
    let scope = request.scope.clone().or_else(|| {
        resource_metadata
            .as_ref()
            .and_then(|metadata| metadata.scopes_supported.as_ref())
            .filter(|scopes| !scopes.is_empty())
            .map(|scopes| scopes.join(" "))
    });

    let client = match provider.client() {
        Some(client) => client,
        None if request.code.is_some() => return Err(AuthError::other(CLIENT_MISSING)),
        None => {
            let information = register_client(net, provider, &endpoints, scope.as_deref())?;
            provider.save(|credential| credential.client_information = Some(information))?;
            provider
                .client()
                .ok_or_else(|| AuthError::other(BAD_REGISTRATION))?
        }
    };

    if let Some(code) = &request.code {
        check_issuer(metadata.as_ref(), code.iss.as_deref())?;
        let verifier = provider
            .credential()
            .code_verifier
            .as_deref()
            .map(SecretString::from)
            .ok_or_else(|| AuthError::other(VERIFIER_MISSING))?;
        let mut parameters = vec![
            ("grant_type", "authorization_code".to_owned()),
            ("code", code.code.clone()),
            ("code_verifier", verifier.expose().to_owned()),
            ("redirect_uri", provider.redirect_url.clone()),
        ];
        parameters.extend(resource.clone().map(|resource| ("resource", resource)));
        let mut tokens = token_request(
            net,
            provider,
            &endpoints,
            metadata.as_ref(),
            &client,
            parameters,
        )?;
        // A response without a scope granted what was asked for.
        if let (false, Some(scope)) = (tokens.contains_key("scope"), &request.scope) {
            tokens.insert("scope".into(), json!(scope));
        }
        provider.save(|credential| credential.tokens = Some(tokens))?;
        return Ok(Outcome::Authorized);
    }

    let (stored_credential, stored_revision) = provider.credential_with_revision();
    let stored = &stored_credential.tokens;
    let refresh = stored
        .as_ref()
        .and_then(|tokens| tokens.get("refresh_token"))
        .and_then(Value::as_str)
        .filter(|_| !request.skip_refresh)
        .map(SecretString::from);
    if let Some(refresh) = refresh {
        let mut parameters = vec![
            ("grant_type", "refresh_token".to_owned()),
            ("refresh_token", refresh.expose().to_owned()),
        ];
        parameters.extend(resource.clone().map(|resource| ("resource", resource)));
        let renewed = token_request(
            net,
            provider,
            &endpoints,
            metadata.as_ref(),
            &client,
            parameters,
        )
        .and_then(|mut tokens| {
            // What the response does not renew stays as it was.
            for key in ["refresh_token", "scope"] {
                if let (false, Some(old)) = (
                    tokens.contains_key(key),
                    stored.as_ref().and_then(|tokens| tokens.get(key)),
                ) {
                    tokens.insert(key.into(), old.clone());
                }
            }
            provider.save_cas(stored_revision, |credential| credential.tokens = Some(tokens))
        });
        match renewed {
            Ok(()) => return Ok(Outcome::Authorized),
            // The authorization server said why not: that is the answer.
            Err(AuthError::OAuth { code, description }) if code != "server_error" => {
                return Err(AuthError::OAuth { code, description })
            }
            Err(AuthError::Failed(failure))
                if matches!(
                    failure.text.as_str(),
                    TOKEN_NOT_SECURE | UNSAFE_OAUTH_ENDPOINT
                ) =>
            {
                return Err(failure.into())
            }
            // If another thread updated tokens concurrently (CAS conflict),
            // check if fresh tokens now exist before falling back to interactive login.
            Err(AuthError::Failed(failure))
                if failure.text == super::credentials::CHANGED && provider.has_tokens() =>
            {
                return Ok(Outcome::Authorized);
            }
            // It could not answer, or was not reached: only the user can
            // go on.
            Err(_) => {}
        }
    }

    start_authorization(
        provider,
        &endpoints,
        metadata.as_ref(),
        &client,
        scope,
        resource.as_deref(),
        hint,
    )
}

/// The OAuth procedure of one server: exchanges a code, or renews the
/// tokens, or prepares the authorization request. A client the server no
/// longer knows and a grant it no longer accepts are dropped and the
/// procedure is tried once more from the start.
///
/// Refresh candidates (`request.code.is_none() && !request.skip_refresh`)
/// serialize behind `provider.refresh_lock()` and perform double-checked
/// reload against the stale access token so concurrent callers (including
/// direct `oauth::authorize` callers outside `HttpWire::send`) never trigger
/// duplicate rotating-refresh-token exchanges or race-induced `Scope::Tokens`
/// invalidation.
fn stored_covers_requested_scope(granted_scope: Option<&str>, requested_scope: &str) -> bool {
    let Some(granted) = granted_scope else {
        return false;
    };
    requested_scope
        .split_whitespace()
        .all(|needed| granted.split_whitespace().any(|have| have == needed))
}

pub(super) fn authorize(
    net: &Net,
    provider: &mut Provider,
    request: &Request,
) -> Result<Outcome, AuthError> {
    let hint = std::mem::replace(&mut provider.stale_token_hint, StaleTokenHint::Unspecified);
    let serialize_refresh = request.code.is_none() && !request.skip_refresh;
    let observed_access = if serialize_refresh {
        match hint {
            StaleTokenHint::Token(token) => Some(token),
            StaleTokenHint::Unspecified if request.scope.is_none() => {
                provider.access_token_secret()
            }
            // When `StaleTokenHint::Bypass` is set or an explicit step-up `request.scope`
            // is requested without a matching stale token, do not blindly short-circuit!
            StaleTokenHint::Unspecified | StaleTokenHint::Bypass => None,
        }
    } else {
        None
    };
    let refresh_lock = provider.refresh_lock();
    let _refresh_guard = if serialize_refresh {
        let guard = refresh_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(stale) = observed_access.as_ref() {
            let current_cred = provider.credential();
            let current_tok = current_cred.token("access_token").map(SecretString::from);
            let scope_satisfied = request
                .scope
                .as_deref()
                .is_none_or(|req_s| stored_covers_requested_scope(current_cred.token("scope"), req_s));
            if scope_satisfied && current_tok.as_ref().is_some_and(|cur| cur != stale) {
                return Ok(Outcome::Authorized);
            }
        }
        Some(guard)
    } else {
        None
    };

    match authorize_once(net, provider, request) {
        Err(AuthError::OAuth { code, .. })
            if matches!(code.as_str(), "invalid_client" | "unauthorized_client") =>
        {
            provider.invalidate(Scope::All)?;
            authorize_once(net, provider, request)
        }
        Err(AuthError::OAuth { code, .. }) if code == "invalid_grant" => {
            provider.invalidate(Scope::Tokens)?;
            authorize_once(net, provider, request)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn texts(urls: Vec<Url>) -> Vec<String> {
        urls.into_iter().map(String::from).collect()
    }

    #[test]
    fn metadata_is_looked_for_at_the_well_known_paths_in_order() {
        assert_eq!(
            texts(protected_resource_urls(&url(
                "https://mcp.example.com/mcp/?x=1#f"
            ))),
            [
                "https://mcp.example.com/.well-known/oauth-protected-resource/mcp",
                "https://mcp.example.com/.well-known/oauth-protected-resource",
            ]
        );
        assert_eq!(
            texts(protected_resource_urls(&url("http://127.0.0.1:3845"))),
            ["http://127.0.0.1:3845/.well-known/oauth-protected-resource"]
        );
        assert_eq!(
            texts(authorization_server_urls(&url("https://auth.example.com"))),
            [
                "https://auth.example.com/.well-known/oauth-authorization-server",
                "https://auth.example.com/.well-known/openid-configuration",
            ]
        );
        assert_eq!(
            texts(authorization_server_urls(&url(
                "https://auth.example.com/tenant/a/"
            ))),
            [
                "https://auth.example.com/.well-known/oauth-authorization-server/tenant/a",
                "https://auth.example.com/.well-known/openid-configuration/tenant/a",
                "https://auth.example.com/tenant/a/.well-known/openid-configuration",
            ]
        );
    }

    #[test]
    fn the_challenge_of_a_server_is_read_from_its_header() {
        let parse = |header: &str| Challenge::parse(header).unwrap();
        assert_eq!(
            parse(
                r#"Bearer resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/mcp", scope="read write", error="insufficient_scope""#
            ),
            Challenge {
                resource_metadata: Some(
                    "https://mcp.example.com/.well-known/oauth-protected-resource/mcp".into()
                ),
                scope: Some("read write".into()),
                error: Some("insufficient_scope".into()),
            }
        );
        assert_eq!(
            parse("bearer error=invalid_token, scope=files"),
            Challenge {
                resource_metadata: None,
                scope: Some("files".into()),
                error: Some("invalid_token".into()),
            }
        );
        // `error_description` is not `error`, `myscope` not `scope`.
        assert_eq!(
            parse(r#"Bearer realm="mcp", error_description="scope=admin needed", myscope="x""#),
            Challenge::default()
        );
        assert_eq!(Challenge::parse(r#"Basic realm="x", scope="a""#), None);
        assert_eq!(Challenge::parse("Bearer"), None);

        assert_eq!(
            merge_scopes(Some("read write"), Some("write admin")).as_deref(),
            Some("read write admin")
        );
        assert_eq!(merge_scopes(None, Some("a")).as_deref(), Some("a"));
        assert_eq!(merge_scopes(None, None), None);
    }

    fn metadata(value: Value) -> Result<ServerMetadata, AuthError> {
        parse_server_metadata(&value)
    }

    fn full() -> Value {
        json!({"issuer": "https://auth.example.com",
            "authorization_endpoint": "https://auth.example.com/authorize",
            "token_endpoint": "https://auth.example.com/token",
            "registration_endpoint": "https://auth.example.com/register",
            "response_types_supported": ["code"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["client_secret_basic", "none"],
            "authorization_response_iss_parameter_supported": true})
    }

    #[test]
    fn the_metadata_of_an_authorization_server_needs_its_four_fields() {
        let parsed = metadata(full()).unwrap();
        assert_eq!(parsed.issuer, "https://auth.example.com");
        assert_eq!(
            parsed.token_endpoint.as_str(),
            "https://auth.example.com/token"
        );
        assert!(parsed.iss_parameter_supported);
        assert!(same_issuer(
            &parsed.issuer,
            &url("https://auth.example.com/")
        ));
        assert!(same_issuer(
            "https://auth.example.com/t/",
            &url("https://auth.example.com/t")
        ));
        assert!(!same_issuer(
            &parsed.issuer,
            &url("https://other.example.com/")
        ));
        assert!(!same_issuer("not a url", &url("https://auth.example.com/")));

        for missing in [
            "issuer",
            "authorization_endpoint",
            "token_endpoint",
            "response_types_supported",
        ] {
            let mut value = full();
            value.as_object_mut().unwrap().remove(missing);
            assert_eq!(
                metadata(value),
                Err(AuthError::other(BAD_METADATA)),
                "{missing}"
            );
        }
        // What is optional may be missing.
        let mut value = full();
        for optional in [
            "registration_endpoint",
            "code_challenge_methods_supported",
            "token_endpoint_auth_methods_supported",
            "authorization_response_iss_parameter_supported",
        ] {
            value.as_object_mut().unwrap().remove(optional);
        }
        let parsed = metadata(value).unwrap();
        assert!(parsed.registration_endpoint.is_none() && !parsed.iss_parameter_supported);
        // A script address is never an endpoint.
        for script in [
            "javascript:alert(1)",
            "data:text/html,x",
            "vbscript:x",
            "not a url",
        ] {
            for key in [
                "authorization_endpoint",
                "token_endpoint",
                "registration_endpoint",
            ] {
                let mut value = full();
                value[key] = json!(script);
                assert_eq!(
                    metadata(value),
                    Err(AuthError::other(BAD_METADATA)),
                    "{key} {script}"
                );
            }
        }

        let none = Endpoints::new(&url("https://mcp.example.com/"), None);
        assert_eq!(
            none.authorization.as_str(),
            "https://mcp.example.com/authorize"
        );
        assert_eq!(none.token.as_str(), "https://mcp.example.com/token");
        assert_eq!(
            none.registration.unwrap().as_str(),
            "https://mcp.example.com/register"
        );
    }

    #[test]
    fn the_resource_has_to_cover_the_address_of_the_server() {
        let resource = |server: &str, resource: &str| {
            select_resource(
                &url(server),
                Some(&ProtectedResource {
                    resource: resource.into(),
                    authorization_servers: Vec::new(),
                    scopes_supported: None,
                }),
            )
        };
        assert_eq!(
            select_resource(&url("https://mcp.example.com/mcp"), None),
            Ok(None)
        );
        assert_eq!(
            resource("https://mcp.example.com/mcp", "https://mcp.example.com/mcp")
                .unwrap()
                .as_deref(),
            Some("https://mcp.example.com/mcp")
        );
        assert_eq!(
            resource("https://mcp.example.com/mcp/v1", "https://mcp.example.com")
                .unwrap()
                .as_deref(),
            Some("https://mcp.example.com/")
        );
        for (server, other) in [
            (
                "https://mcp.example.com/mcp",
                "https://evil.example.com/mcp",
            ),
            ("https://mcp.example.com/mcp", "http://mcp.example.com/mcp"),
            (
                "https://mcp.example.com/mcp",
                "https://mcp.example.com/mcp2",
            ),
            (
                "https://mcp.example.com/mcp",
                "https://mcp.example.com/mcp/deeper",
            ),
            (
                "https://mcp.example.com/mcpx",
                "https://mcp.example.com/mcp",
            ),
            ("https://mcp.example.com/mcp", "not a url"),
        ] {
            assert_eq!(
                resource(server, other),
                Err(AuthError::other(RESOURCE_MISMATCH)),
                "{server} {other}"
            );
        }
    }

    #[test]
    fn the_client_authenticates_the_way_the_server_supports() {
        let client = |secret: Option<&str>, method: Option<&str>| Client {
            id: "id".into(),
            secret: secret.map(SecretString::from),
            auth_method: method.map(str::to_owned),
        };
        let offered = |methods: &[&str]| -> Vec<String> {
            methods.iter().map(|method| (*method).to_owned()).collect()
        };
        let all = offered(&["client_secret_basic", "client_secret_post", "none"]);
        // What the registration answered, when the server supports it.
        assert_eq!(
            select_client_auth(&client(Some("s"), Some("client_secret_post")), &all),
            ClientAuth::Post
        );
        assert_eq!(
            select_client_auth(&client(Some("s"), Some("none")), &all),
            ClientAuth::None
        );
        assert_eq!(
            select_client_auth(
                &client(Some("s"), Some("client_secret_post")),
                &offered(&["client_secret_basic"])
            ),
            ClientAuth::Basic
        );
        // Otherwise basic before post with a secret, none without.
        assert_eq!(
            select_client_auth(&client(Some("s"), None), &all),
            ClientAuth::Basic
        );
        assert_eq!(
            select_client_auth(
                &client(Some("s"), None),
                &offered(&["client_secret_post", "none"])
            ),
            ClientAuth::Post
        );
        assert_eq!(
            select_client_auth(&client(None, None), &all),
            ClientAuth::None
        );
        assert_eq!(
            select_client_auth(&client(None, Some("private_key_jwt")), &all),
            ClientAuth::None
        );
        // A server that names no method: what the registration answered,
        // or else basic with a secret.
        assert_eq!(
            select_client_auth(&client(Some("s"), None), &[]),
            ClientAuth::Basic
        );
        assert_eq!(
            select_client_auth(&client(Some("s"), Some("client_secret_post")), &[]),
            ClientAuth::Post
        );
        assert_eq!(
            select_client_auth(&client(Some("s"), Some("private_key_jwt")), &[]),
            ClientAuth::Basic
        );
        assert_eq!(
            select_client_auth(&client(None, None), &[]),
            ClientAuth::None
        );

        for good in [
            "https://auth.example.com/token",
            "http://localhost:9000/token",
            "http://127.0.0.1:9000/token",
            "http://[::1]:9000/token",
        ] {
            assert!(secure_token_endpoint(&url(good)), "{good}");
        }
        // Narrower than the rule for the other addresses.
        for bad in [
            "http://auth.example.com/token",
            "http://127.0.0.2:9000/token",
            "http://app.localhost/token",
            "http://0.0.0.0/token",
        ] {
            assert!(!secure_token_endpoint(&url(bad)), "{bad}");
        }
    }

    #[test]
    fn pkce_is_s256_of_32_random_bytes_and_the_issuer_of_a_callback_is_checked() {
        let (verifier, challenge) = pkce();
        assert_eq!(URL_SAFE_NO_PAD.decode(verifier.expose()).unwrap().len(), 32);
        assert_eq!(
            challenge,
            URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.expose().as_bytes()))
        );
        assert_ne!(pkce().0, verifier);

        // 256-bit CSPRNG state + constant-time state verification.
        let s1 = generate_state();
        let s2 = generate_state();
        assert_eq!(s1.len(), 43);
        assert_eq!(URL_SAFE_NO_PAD.decode(&s1).unwrap().len(), 32);
        assert_ne!(s1, s2);
        assert!(state_matches(&s1, &s1));
        assert!(!state_matches(&s1, &s2));
        assert!(!state_matches("", ""));
        assert!(!state_matches(&s1, ""));

        let with = metadata(full()).unwrap();
        let mut silent = with.clone();
        silent.iss_parameter_supported = false;
        let mismatch = Err(AuthError::other(ISSUER_MISMATCH));
        // The server says it sends `iss`: it has to be there and right.
        assert_eq!(
            check_issuer(Some(&with), Some("https://auth.example.com")),
            Ok(())
        );
        assert_eq!(check_issuer(Some(&with), None), mismatch);
        assert_eq!(
            check_issuer(Some(&with), Some("https://evil.example.com")),
            mismatch
        );
        // It does not say so: an `iss` that comes is still checked.
        assert_eq!(check_issuer(Some(&silent), None), Ok(()));
        assert_eq!(
            check_issuer(Some(&silent), Some("https://auth.example.com")),
            Ok(())
        );
        assert_eq!(
            check_issuer(Some(&silent), Some("https://evil.example.com")),
            mismatch
        );
        // A server without metadata has no issuer: an `iss` is never its.
        assert_eq!(check_issuer(None, None), Ok(()));
        assert_eq!(
            check_issuer(None, Some("https://auth.example.com")),
            mismatch
        );
    }

    #[test]
    fn an_oauth_error_is_read_from_the_body_or_is_a_server_error() {
        assert_eq!(
            error_response(
                400,
                br#"{"error":"invalid_grant","error_description":"expired"}"#
            ),
            AuthError::OAuth {
                code: "invalid_grant".into(),
                description: "expired".into()
            }
        );
        assert_eq!(
            error_response(503, b"<html>down</html>"),
            AuthError::OAuth {
                code: "server_error".into(),
                description: "HTTP 503".into()
            }
        );
        let failure = AuthError::OAuth {
            code: "invalid_client".into(),
            description: "unknown\nclient".into(),
        }
        .into_failure();
        assert!(!needs_user(&failure));
        assert!(needs_user(&Failure::new(
            FailureKind::AuthRequired,
            NEEDS_USER
        )));
        assert!(!needs_user(&Failure::new(
            FailureKind::AuthRequired,
            "MCP 서버가 인증을 요구합니다(HTTP 401)."
        )));
        assert_eq!(failure.kind, FailureKind::Other);
        assert_eq!(
            failure.text,
            "인가 서버가 요청을 거절했습니다(invalid_client): unknown client"
        );
        assert_eq!(
            identity(&url("https://MCP.example.com/mcp/#x"), Some("abc")),
            "https://mcp.example.com/mcp|abc"
        );
        assert_eq!(
            identity(&url("https://mcp.example.com/mcp"), None),
            "https://mcp.example.com/mcp|"
        );
    }

    #[test]
    fn rfc7235_challenge_handles_multi_challenges_escaped_quotes_and_case_insensitivity() {
        let header = r#"Basic realm="a, \"b\"", Bearer Resource_Metadata="https://mcp.example.com/meta?k=\"v\"", error_description="scope=admin", SCOPE="mcp:read mcp:write", ERROR=insufficient_scope"#;
        assert_eq!(
            Challenge::parse(header),
            Some(Challenge {
                resource_metadata: Some(r#"https://mcp.example.com/meta?k="v""#.into()),
                scope: Some("mcp:read mcp:write".into()),
                error: Some("insufficient_scope".into()),
            })
        );
    }

    #[test]
    fn validate_oauth_endpoint_blocks_ssrf_to_private_link_local_and_loopback_networks() {
        let remote_server = url("https://mcp.example.com/mcp");
        let loopback_server = url("http://127.0.0.1:8080/mcp");

        // Public HTTPS endpoint is allowed for a remote server.
        assert_eq!(
            validate_oauth_endpoint(
                &remote_server,
                &url("https://93.184.216.34/oauth/token"),
                EndpointPurpose::Token
            ),
            Ok(())
        );

        // Remote HTTPS MCP server redirecting metadata/auth/token/registration to loopback,
        // AWS/cloud IMDS link-local (169.254.169.254), RFC1918, CGNAT, ULA, or IPv4-mapped IPv6
        // must all be blocked!
        for ssrf_target in [
            "https://127.0.0.1:8443/token",
            "https://localhost/token",
            "https://sub.localhost/token",
            "https://[::1]/token",
            "https://[::ffff:127.0.0.1]/token",
            "https://169.254.169.254/latest/meta-data/",
            "https://[::ffff:169.254.169.254]/latest/meta-data/",
            "https://[fe80::1]/token",
            "https://10.0.0.5/token",
            "https://172.16.4.2/token",
            "https://192.168.1.10/token",
            "https://100.64.0.1/token",
            "https://[fd12:3456:789a::1]/token",
            "https://0.0.0.0/token",
            "https://internal.local/token",
            "https://metadata.google.internal/token",
            "https://user:pass@93.184.216.34/token",
        ] {
            for purpose in [
                EndpointPurpose::ProtectedResourceMetadata,
                EndpointPurpose::AuthorizationServerMetadata,
                EndpointPurpose::Registration,
                EndpointPurpose::Token,
                EndpointPurpose::AuthorizationRedirect,
            ] {
                assert_eq!(
                    validate_oauth_endpoint(&remote_server, &url(ssrf_target), purpose),
                    Err(AuthError::other(UNSAFE_OAUTH_ENDPOINT)),
                    "must block SSRF target {ssrf_target} for {purpose:?}"
                );
            }
        }

        // Loopback MCP server MAY use loopback OAuth endpoints, but STILL may NOT reach
        // cloud metadata link-local (169.254.169.254) or RFC1918 LAN hosts!
        assert_eq!(
            validate_oauth_endpoint(
                &loopback_server,
                &url("http://127.0.0.1:8080/token"),
                EndpointPurpose::Token
            ),
            Ok(())
        );
        for lan_or_imds in [
            "https://169.254.169.254/latest/meta-data/",
            "https://10.0.0.1/token",
            "https://192.168.0.1/token",
            "https://[fd00::1]/token",
        ] {
            assert_eq!(
                validate_oauth_endpoint(
                    &loopback_server,
                    &url(lan_or_imds),
                    EndpointPurpose::ProtectedResourceMetadata
                ),
                Err(AuthError::other(UNSAFE_OAUTH_ENDPOINT)),
                "loopback server must still block {lan_or_imds}"
            );
        }
    }

    fn with_dns_hook<T>(
        hook: impl Fn(&str, u16) -> Result<Vec<SocketAddr>, ()> + 'static,
        f: impl FnOnce() -> T,
    ) -> T {
        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                TEST_DNS_RESOLVER.with(|slot| {
                    *slot.borrow_mut() = None;
                });
            }
        }
        TEST_DNS_RESOLVER.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(hook));
        });
        let _guard = ResetGuard;
        f()
    }

    #[test]
    fn ipv6_special_ranges_nat64_6to4_teredo_site_local_and_v4_compat_are_blocked() {
        let remote_server = url("https://mcp.example.com/mcp");
        let loopback_server = url("http://127.0.0.1:8080/mcp");

        // Public IPv6 addresses remain permitted.
        for public_v6 in [
            "https://[2606:4700:4700::1111]/oauth/token",
            "https://[2001:4860:4860::8888]/oauth/token",
        ] {
            assert_eq!(
                validate_oauth_endpoint(&remote_server, &url(public_v6), EndpointPurpose::Token),
                Ok(()),
                "{public_v6}"
            );
        }

        // NAT64 (`64:ff9b::/96`, `64:ff9b:1::/48`), Teredo (`2001:0000::/32`),
        // 6to4 (`2002::/16`), Site-Local (`fec0::/10`), IPv4-compatible (`::/96`),
        // and SIIT IPv4-translated (`::ffff:0:0/96`) must be blocked even for loopback servers.
        for special_v6 in [
            "https://[::127.0.0.1]/token",
            "https://[::169.254.169.254]/token",
            "https://[::ffff:0:127.0.0.1]/token",
            "https://[64:ff9b::169.254.169.254]/token",
            "https://[64:ff9b:1::a00:1]/token",
            "https://[2001:0000:4136:e378:8000:63bf:3fff:fdd2]/token",
            "https://[2002:7f00:0001::1]/token",
            "https://[2002:a9fe:a9fe::1]/token",
            "https://[fec0::1]/token",
        ] {
            for server in [&remote_server, &loopback_server] {
                assert_eq!(
                    validate_oauth_endpoint(server, &url(special_v6), EndpointPurpose::Token),
                    Err(AuthError::other(UNSAFE_OAUTH_ENDPOINT)),
                    "must block {special_v6} for server {server}"
                );
            }
        }
    }

    #[test]
    fn dns_resolution_blocks_loopback_server_domain_to_imds_fails_closed_and_pins_addrs() {
        let loopback_server = url("http://127.0.0.1:8080/mcp");
        let remote_server = url("https://mcp.example.com/mcp");

        // 1. Even when `server_is_loopback == true`, an OAuth endpoint domain resolving to
        // cloud metadata `169.254.169.254` or RFC1918 `10.0.0.1` must be blocked!
        with_dns_hook(
            |_domain, port| Ok(vec![SocketAddr::from(([169, 254, 169, 254], port))]),
            || {
                let res = validate_and_resolve_oauth_endpoint(
                    &loopback_server,
                    &url("https://imds-rebind.example.com/token"),
                    EndpointPurpose::Token,
                );
                assert_eq!(res, Err(AuthError::other(UNSAFE_OAUTH_ENDPOINT)));
            },
        );

        // 2. DNS failure or empty resolution must Fail-Closed (`FailureKind::Network`),
        // never silently bypassing validation.
        with_dns_hook(
            |_domain, _port| Err(()),
            || {
                let err = validate_and_resolve_oauth_endpoint(
                    &remote_server,
                    &url("https://unresolvable.example.com/token"),
                    EndpointPurpose::Token,
                )
                .unwrap_err();
                assert_eq!(
                    err,
                    AuthError::Failed(Failure::new(FailureKind::Network, UNREACHABLE))
                );
            },
        );
        with_dns_hook(
            |_domain, _port| Ok(Vec::new()),
            || {
                let err = validate_and_resolve_oauth_endpoint(
                    &remote_server,
                    &url("https://empty-dns.example.com/token"),
                    EndpointPurpose::Token,
                )
                .unwrap_err();
                assert_eq!(
                    err,
                    AuthError::Failed(Failure::new(FailureKind::Network, UNREACHABLE))
                );
            },
        );

        // 3. Valid public resolution produces exact `PinnedDomain` socket addresses.
        with_dns_hook(
            |_domain, port| Ok(vec![SocketAddr::from(([93, 184, 216, 34], port))]),
            || {
                let pinned = validate_and_resolve_oauth_endpoint(
                    &remote_server,
                    &url("https://auth.example.com:8443/token"),
                    EndpointPurpose::Token,
                )
                .unwrap()
                .expect("domain must produce pinned addrs");
                assert_eq!(pinned.domain, "auth.example.com");
                assert_eq!(
                    pinned.addrs,
                    vec![SocketAddr::from(([93, 184, 216, 34], 8443))]
                );
            },
        );
    }

    #[test]
    fn direct_authorize_serializes_concurrent_rotating_refresh_without_invalidating_tokens() {
        use super::super::test_support::fake_remote::{HttpServer, Reply};

        let token_hits = Arc::new( std::sync::atomic::AtomicUsize::new(0) );
        let hits_for_srv = Arc::clone(&token_hits);
        // Simulate a strict rotating-refresh-token server: only the first
        // exchange of `ref-initial` succeeds (and pauses 60ms so the sibling
        // thread contends on `authorize`); any second exchange of `ref-initial`
        // returns `invalid_grant`!
        let server = HttpServer::start(0, move |req| {
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", p) if p.starts_with("/.well-known/") => Reply::status(404),
                ("POST", "/token") => {
                    let body_str = String::from_utf8_lossy(&req.body);
                    let n = hits_for_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if n == 0 && body_str.contains("refresh_token=ref-initial") {
                        std::thread::sleep(Duration::from_millis(60));
                        Reply::json(
                            200,
                            json!({
                                "access_token": "acc-rotated-2",
                                "token_type": "Bearer",
                                "refresh_token": "ref-rotated-2",
                            }),
                        )
                    } else {
                        Reply::json(
                            400,
                            json!({
                                "error": "invalid_grant",
                                "error_description": "reused rotating refresh token",
                            }),
                        )
                    }
                }
                _ => Reply::status(404),
            }
        })
        .unwrap();

        let dir = std::env::temp_dir().join(format!("naru-oauth-sf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let creds = Arc::new(Credentials::open(&dir));
        let server_url = url(&format!("{}/mcp", server.origin()));
        let id = identity(&server_url, Some("cli-1"));
        creds
            .update("srv", &id, None, |cred| {
                cred.tokens = Some(
                    json!({
                        "access_token": "acc-initial",
                        "token_type": "Bearer",
                        "refresh_token": "ref-initial",
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                );
            })
            .unwrap();

        let shared_lock = Arc::new(Mutex::new(()));
        let barrier = Arc::new(std::sync::Barrier::new(2));
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for _ in 0..2 {
                let creds = Arc::clone(&creds);
                let lock = Arc::clone(&shared_lock);
                let barrier = Arc::clone(&barrier);
                let server_url = server_url.clone();
                handles.push(scope.spawn(move || {
                    let net = Net::default();
                    let mut provider = Provider::new(
                        &creds,
                        "srv",
                        &server_url,
                        Some("cli-1"),
                        "http://127.0.0.1:21421/mcp/oauth/callback",
                        Duration::from_secs(5),
                    )
                    .with_refresh_lock(lock);
                    barrier.wait();
                    authorize(&net, &mut provider, &Request::default())
                }));
            }
            for h in handles {
                assert_eq!(h.join().unwrap(), Ok(Outcome::Authorized));
            }
        });

        assert_eq!(token_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        let stored = creds.read("srv", &id);
        assert_eq!(stored.token("access_token"), Some("acc-rotated-2"));
        assert_eq!(stored.token("refresh_token"), Some("ref-rotated-2"));

        // Step-up request (`request.scope = Some("mcp:read mcp:admin")`, `skip_refresh: true`
        // or `Bypass` hint) must NOT short-circuit to `Authorized` when stored token only covers `mcp:read`!
        assert!(stored_covers_requested_scope(Some("mcp:read mcp:write"), "mcp:read"));
        assert!(!stored_covers_requested_scope(Some("mcp:read"), "mcp:read mcp:admin"));
        assert!(!stored_covers_requested_scope(None, "mcp:admin"));

        let mut step_up_provider = Provider::new(
            &creds,
            "srv",
            &server_url,
            Some("cli-1"),
            "http://127.0.0.1:21421/mcp/oauth/callback",
            Duration::from_secs(5),
        )
        .interactive(generate_state());
        step_up_provider.set_stale_access_token(Some(SecretString::from("acc-old-stale")));
        let step_outcome = authorize(
            &Net::default(),
            &mut step_up_provider,
            &Request {
                code: None,
                scope: Some("mcp:read mcp:admin".into()),
                resource_metadata_url: None,
                skip_refresh: true,
            },
        )
        .unwrap();
        assert_eq!(step_outcome, Outcome::Redirect);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
