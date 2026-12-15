//! Documented public subscription OAuth, not Codex-token reuse or private backend APIs.
use super::{
    credentials, http_run, http_run_for,
    openai_agent::{run_openai_agent, ModelStep, OpenAiStepAssembler},
    project_instructions, user_content, AiEvent, AiModel, Cancel, ChatRequest, Provider, Sink,
    AGENT_LIMIT_ERROR, MAX_OUTPUT, SYSTEM,
};
use crate::agent_contract::{
    self as contract, AgentRequest, Effect, ErrorCode, RunKey, ToolError, ToolRequest, ToolResult,
    ToolStatus,
};
use crate::agent_timing::{tool_reply_timeout, RunTiming};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError},
        Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const ISSUER: &str = "https://auth.openai.com";
const AUTHORIZE: &str = "https://auth.openai.com/api/accounts/authorize";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
pub(crate) const RESOURCE: &str = "https://api.openai.com/v1";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const PROVIDER: Provider = Provider::OpenAiCodex;
const AGENT_REPLY_POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Serialize, Deserialize)]
struct Registration {
    host_id: String,
    client_id: Option<String>,
    subject: Option<String>,
    email: Option<String>,
    tokens: Option<Tokens>,
    #[serde(default)]
    models: Vec<AiModel>,
    /// When `models` was asked for, in seconds since 1970. A list stored
    /// before this was written down has none and counts as old.
    #[serde(default)]
    models_fetched_at: Option<u64>,
}
#[derive(Serialize, Deserialize)]
struct Tokens {
    access: String,
    refresh: String,
    id: String,
    expires_at: u64,
    scope: String,
}
#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    expires_in: u64,
    #[serde(default)]
    scope: Option<String>,
    token_type: String,
}
#[derive(Clone, Deserialize)]
struct Identity {
    sub: String,
    nonce: String,
    #[serde(default)]
    email: Option<String>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn path(root: &Path) -> std::path::PathBuf {
    root.join("openai/account.dpapi")
}
fn load(root: &Path) -> Result<Registration, String> {
    Ok(
        credentials::load(&path(root))?.unwrap_or_else(|| Registration {
            host_id: format!("urn:uuid:{}", uuid::Uuid::new_v4()),
            client_id: None,
            subject: None,
            email: None,
            tokens: None,
            models: vec![],
            models_fetched_at: None,
        }),
    )
}
pub(crate) fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .user_agent("NaruBrowser/0.2")
        .build()
        .map_err(|_| "보안 HTTP 연결을 만들지 못했습니다.".into())
}
pub fn status(root: &Path, sink: &Sink) -> Result<(), String> {
    let registration = load(root)?;
    let connected = registration
        .tokens
        .as_ref()
        .is_some_and(|tokens| has_plan_scope(&tokens.scope));
    sink(AiEvent::Status {
        provider: PROVIDER,
        available: true,
        connected,
        account: registration.email,
        detail: if connected {
            "ChatGPT 구독 OAuth · 나루 전용 연결"
        } else {
            "Continue with ChatGPT로 연결하세요."
        }
        .into(),
    });
    sink(AiEvent::Models {
        provider: PROVIDER,
        models: if connected {
            registration.models
        } else {
            vec![]
        },
    });
    Ok(())
}

/// A stored model list older than this is asked for again.
const MODELS_MAX_AGE_SECS: u64 = 24 * 60 * 60;

/// After a try the list is not asked for again for this long, whatever came
/// of it: the status is published often, the network may be down.
const MODELS_RETRY_SECS: u64 = 10 * 60;

fn models_are_old(fetched_at: Option<u64>, now: u64) -> bool {
    fetched_at.is_none_or(|at| now.saturating_sub(at) >= MODELS_MAX_AGE_SECS)
}

/// Asks for the model list again when the stored one is old, and publishes
/// the new one. The list is otherwise the one of the day the account was
/// connected: a model that came later is missing from it, and so is what a
/// newer build reads of a model (its levels of thinking, its faster tier;
/// docs/CEF_REALUSE_CHECK.md, 4). A failure changes nothing and says
/// nothing: the stored list stays, and the next status tries again.
pub fn refresh_models_if_old(
    root: &Path,
    cancel: &Cancel,
    sink: &Sink,
    lock: &Mutex<()>,
) -> Result<(), String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST_TRY: AtomicU64 = AtomicU64::new(0);
    // A test run on a copy of a credential asks the service for nothing.
    if cfg!(debug_assertions) && std::env::var_os("NARU_TEST_NO_TOKEN_REFRESH").is_some() {
        return Ok(());
    }
    let stored = load(root)?;
    let connected = stored
        .tokens
        .as_ref()
        .is_some_and(|tokens| has_plan_scope(&tokens.scope));
    let time = now();
    if !connected || !models_are_old(stored.models_fetched_at, time) {
        return Ok(());
    }
    let last = LAST_TRY.load(Ordering::Acquire);
    if last != 0 && time.saturating_sub(last) < MODELS_RETRY_SECS {
        return Ok(());
    }
    LAST_TRY.store(time.max(1), Ordering::Release);
    let access = access_token(root, cancel, lock, None, false)?;
    let models = http_run(cancel, 30, async {
        fetch_models(&client()?, &access).await
    })?;
    {
        let _guard = lock.lock().map_err(|_| "인증 저장 잠금 오류")?;
        cancel.check()?;
        let mut registration = load(root)?;
        // Disconnected, or connected to another account, while the list
        // was on its way: it belongs to nobody now.
        if registration.tokens.is_none() || registration.subject != stored.subject {
            return Ok(());
        }
        registration.models = models.clone();
        registration.models_fetched_at = Some(now());
        credentials::save(&path(root), &registration)?;
    }
    sink(AiEvent::Models {
        provider: PROVIDER,
        models,
    });
    Ok(())
}

pub fn connect(
    root: &Path,
    cancel: &Cancel,
    sink: &Sink,
    auth_lock: &Mutex<()>,
) -> Result<(), String> {
    let mut registration = {
        let _lock = auth_lock.lock().map_err(|_| "인증 저장 잠금 오류")?;
        cancel.check()?;
        let registration = load(root)?;
        credentials::save(&path(root), &registration)?;
        registration
    };
    let listener =
        TcpListener::bind(("127.0.0.1", 0)).map_err(|_| "로그인 콜백 포트를 열지 못했습니다.")?;
    listener
        .set_nonblocking(true)
        .map_err(|_| "로그인 수신을 준비하지 못했습니다.")?;
    let port = listener
        .local_addr()
        .map_err(|_| "로그인 포트를 확인하지 못했습니다.")?
        .port();
    let redirect = format!("http://127.0.0.1:{port}/auth/callback");
    let state = random_secret();
    let nonce = random_secret();
    let verifier = random_secret();
    let auth_url = authorization_url(&registration, &redirect, &state, &nonce, &verifier)?;
    sink(AiEvent::LoginUrl {
        provider: PROVIDER,
        url: auth_url,
    });
    let started = Instant::now();
    let (code, client_id) = loop {
        super::deadline_check(cancel, started, 300)?;
        match listener.accept() {
            Ok((mut stream, address)) if address.ip().is_loopback() => {
                match read_callback(
                    &mut stream,
                    port,
                    cancel,
                    started + Duration::from_secs(300),
                )
                .and_then(|query| {
                    validate_callback(query, &state, registration.client_id.as_deref())
                }) {
                    Ok(result) => {
                        callback_response(&mut stream, true);
                        break result;
                    }
                    Err(message) if message == super::CANCELLED => return Err(message),
                    Err(message) if message == "로그인을 허용하지 않았습니다." => {
                        callback_response(&mut stream, false);
                        return Err(message);
                    }
                    Err(_) => callback_response(&mut stream, false),
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(30))
            }
            Err(_) => return Err("로그인 콜백을 받지 못했습니다.".into()),
        }
    };
    drop(listener);
    let previous_subject = registration.subject.clone();
    let result = http_run(cancel, 45, async {
        let http = client()?;
        let response = http
            .post(TOKEN)
            .form(&[
                ("grant_type", "authorization_code"),
                ("client_id", &client_id),
                ("code", &code),
                ("code_verifier", &verifier),
                ("redirect_uri", &redirect),
                ("resource", RESOURCE),
            ])
            .send()
            .await
            .map_err(|_| "OAuth 코드 교환에 연결하지 못했습니다.")?;
        let token: TokenResponse = parse_response(response).await?;
        check_token(&token)?;
        let id = token
            .id_token
            .as_deref()
            .ok_or("로그인 응답에 ID 토큰이 없습니다.")?;
        let identity = validate_identity(&http, id, &client_id, &nonce).await?;
        if previous_subject
            .as_ref()
            .is_some_and(|subject| subject != &identity.sub)
        {
            return Err("선택한 ChatGPT 계정과 로그인 계정이 다릅니다.".into());
        }
        let models = fetch_models(&http, &token.access_token).await?;
        Ok((token, identity, models))
    })?;
    let (token, identity, models) = result;
    registration.client_id = Some(client_id);
    registration.subject = Some(identity.sub);
    registration.email = identity.email;
    registration.models = models;
    registration.models_fetched_at = Some(now());
    registration.tokens = Some(Tokens {
        access: token.access_token,
        refresh: token.refresh_token.ok_or("갱신 토큰이 없습니다.")?,
        id: token.id_token.ok_or("ID 토큰이 없습니다.")?,
        expires_at: now().saturating_add(token.expires_in),
        scope: token.scope.ok_or("허용 범위가 없습니다.")?,
    });
    let _lock = auth_lock.lock().map_err(|_| "인증 저장 잠금 오류")?;
    cancel.check()?;
    credentials::save(&path(root), &registration)
}

fn random_secret() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}
fn authorization_url(
    reg: &Registration,
    redirect: &str,
    state: &str,
    nonce: &str,
    verifier: &str,
) -> Result<String, String> {
    let mut url = url::Url::parse(AUTHORIZE).map_err(|_| "OAuth 주소 오류")?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut params = url.query_pairs_mut();
    params.extend_pairs([
        (
            "client_id",
            reg.client_id.as_deref().unwrap_or("dynamic_agent_client"),
        ),
        ("ext_agent_host_id", &reg.host_id),
        ("response_type", "code"),
        ("redirect_uri", redirect),
        ("scope", SCOPES),
        ("resource", RESOURCE),
        ("state", state),
        ("nonce", nonce),
        ("code_challenge_method", "S256"),
        ("code_challenge", &challenge),
    ]);
    if reg.client_id.is_none() {
        params.append_pair("agent_name_hint", "Naru Browser");
    }
    // Deliberately omit token hints from UI-visible URLs; the browser can ask
    // the user to select their account. No token ever crosses the shell IPC.
    drop(params);
    Ok(url.into())
}
fn read_callback(
    stream: &mut TcpStream,
    port: u16,
    cancel: &Cancel,
    login_deadline: Instant,
) -> Result<HashMap<String, String>, String> {
    // Bound the whole header read, not just each byte's idle interval. Polling
    // also lets cancellation interrupt a connected peer that sends no header.
    let deadline = login_deadline.min(Instant::now() + Duration::from_secs(2));
    stream
        .set_read_timeout(Some(Duration::from_millis(30)))
        .map_err(|_| "콜백 읽기 오류")?;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 1024];
    while bytes.len() < 16_384 && !bytes.windows(4).any(|v| v == b"\r\n\r\n") {
        cancel.check()?;
        if Instant::now() >= deadline {
            return Err("콜백 읽기 시간이 초과되었습니다.".into());
        }
        let count = match stream.read(&mut chunk) {
            Ok(count) => count,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                continue
            }
            Err(_) => return Err("콜백 읽기 오류".into()),
        };
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    cancel.check()?;
    if Instant::now() >= login_deadline {
        return Err("AI 요청 시간이 초과되었습니다.".into());
    }
    if bytes.len() >= 16_384 {
        return Err("콜백 크기 오류".into());
    }
    let request = std::str::from_utf8(&bytes).map_err(|_| "콜백 문자 오류")?;
    let mut words = request.lines().next().unwrap_or("").split_whitespace();
    if words.next() != Some("GET") {
        return Err("콜백 메서드 오류".into());
    }
    let target = words.next().ok_or("콜백 경로 오류")?;
    if !target.starts_with("/auth/callback?") {
        return Err("콜백 경로 오류".into());
    }
    let expected_host = format!("127.0.0.1:{port}");
    if !request.lines().skip(1).any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("host") && value.trim() == expected_host
        })
    }) {
        return Err("콜백 호스트 오류".into());
    }
    let parsed = url::Url::parse(&format!("http://{expected_host}{target}"))
        .map_err(|_| "콜백 주소 오류")?;
    let mut query = HashMap::new();
    for (key, value) in parsed.query_pairs() {
        if query.insert(key.into_owned(), value.into_owned()).is_some() {
            return Err("중복 콜백 값".into());
        }
    }
    Ok(query)
}
fn validate_callback(
    query: HashMap<String, String>,
    state: &str,
    returning_client: Option<&str>,
) -> Result<(String, String), String> {
    if query.get("state").map(String::as_str) != Some(state) {
        return Err("로그인 state가 다릅니다.".into());
    }
    if query.contains_key("error") {
        return Err("로그인을 허용하지 않았습니다.".into());
    }
    let client = match returning_client {
        Some(expected) => {
            if query.get("client_id").is_some_and(|id| id != expected) {
                return Err("로그인 client_id가 다릅니다.".into());
            }
            expected.to_owned()
        }
        None => query
            .get("client_id")
            .filter(|id| id.starts_with("oaiapp_") && id.len() <= 256)
            .cloned()
            .ok_or("앱 등록 ID가 없습니다.")?,
    };
    let code = query
        .get("code")
        .filter(|code| !code.is_empty() && code.len() <= 8192)
        .cloned()
        .ok_or("로그인 코드가 없습니다.")?;
    Ok((code, client))
}
fn callback_response(stream: &mut TcpStream, success: bool) {
    let body = if success {
        "Naru received the sign-in callback. Return to Naru to check the final connection result."
    } else {
        "This sign-in callback was rejected. Return to Naru and try again."
    };
    let response = format!("HTTP/1.1 {}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", if success { "200 OK" } else { "400 Bad Request" }, body.len(), body);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.write_all(response.as_bytes());
}
fn has_plan_scope(scope: &str) -> bool {
    ["chatgpt.tokens.use.direct", "resource.invoke"]
        .iter()
        .all(|required| scope.split_whitespace().any(|part| &part == required))
}
fn check_token(token: &TokenResponse) -> Result<(), String> {
    if !token.token_type.eq_ignore_ascii_case("bearer")
        || token.access_token.is_empty()
        || token.expires_in == 0
        || !token
            .scope
            .as_ref()
            .is_some_and(|scope| has_plan_scope(scope))
    {
        Err("ChatGPT 구독 사용 권한이 승인되지 않았습니다.".into())
    } else {
        Ok(())
    }
}
async fn validate_identity(
    http: &reqwest::Client,
    token: &str,
    client_id: &str,
    nonce: &str,
) -> Result<Identity, String> {
    use jsonwebtoken::{decode, decode_header, jwk::JwkSet, Algorithm, DecodingKey, Validation};
    let header = decode_header(token).map_err(|_| "ID 토큰 형식이 올바르지 않습니다.")?;
    if header.alg != Algorithm::RS256 {
        return Err("허용되지 않은 ID 토큰 서명입니다.".into());
    }
    let kid = header.kid.ok_or("ID 토큰 키 식별자가 없습니다.")?;
    let jwks: JwkSet = parse_response(
        http.get(format!("{ISSUER}/.well-known/jwks.json"))
            .send()
            .await
            .map_err(|_| "공식 서명키를 확인하지 못했습니다.")?,
    )
    .await?;
    let key = jwks.find(&kid).ok_or("공식 서명키를 찾지 못했습니다.")?;
    let key = DecodingKey::from_jwk(key).map_err(|_| "서명키 형식 오류")?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_audience(&[client_id]);
    validation.set_issuer(&[ISSUER]);
    validation.set_required_spec_claims(&["sub", "exp", "iat", "aud", "iss"]);
    validation.leeway = 5;
    let identity = decode::<Identity>(token, &key, &validation)
        .map_err(|_| "로그인 ID 토큰의 서명·발급자·대상·유효기간 검증에 실패했습니다.")?
        .claims;
    if identity.nonce != nonce || identity.sub.is_empty() {
        return Err("로그인 nonce 또는 계정 식별자가 올바르지 않습니다.".into());
    }
    Ok(identity)
}
async fn parse_response<T: serde::de::DeserializeOwned>(
    mut response: reqwest::Response,
) -> Result<T, String> {
    let status = response.status();
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "서버 응답 읽기에 실패했습니다.")?
    {
        if bytes.len() + chunk.len() > 1_048_576 {
            return Err("서버 응답이 허용 크기를 넘습니다.".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        return Err(format!(
            "ChatGPT 연결 요청이 거절되었습니다 (HTTP {}).",
            status.as_u16()
        ));
    }
    serde_json::from_slice(&bytes).map_err(|_| "서버 응답 형식이 올바르지 않습니다.".into())
}
async fn fetch_models(http: &reqwest::Client, access: &str) -> Result<Vec<AiModel>, String> {
    let value: Value = parse_response(
        http.get(format!("{RESOURCE}/models"))
            .bearer_auth(access)
            .send()
            .await
            .map_err(|_| "모델 목록을 불러오지 못했습니다.")?,
    )
    .await?;
    // A debug build that is told a file (`NARU_TEST_DUMP_MODELS`) keeps the
    // list as the backend sent it: what it says about a model (reasoning
    // levels, speed tiers) is not written down anywhere else.
    #[cfg(debug_assertions)]
    if let Some(file) = std::env::var_os("NARU_TEST_DUMP_MODELS").filter(|value| !value.is_empty())
    {
        if let Ok(text) = serde_json::to_string_pretty(&value) {
            let _ = std::fs::write(file, text);
        }
    }
    let models = value["models"]
        .as_array()
        .ok_or("구독 모델 목록 형식이 올바르지 않습니다.")?
        .iter()
        .filter(|model| model["visibility"] == "list")
        .filter_map(|model| {
            let id = model["slug"].as_str()?;
            if id.len() > 128
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.:".contains(&c))
            {
                return None;
            }
            Some(AiModel {
                id: id.into(),
                name: model["display_name"]
                    .as_str()
                    .unwrap_or(id)
                    .chars()
                    .take(160)
                    .collect(),
                // What the backend says of the levels of thinking and the
                // faster tier of the model; the names are checked when they
                // are read (docs/CEF_R9_SESSIONS.md, 4).
                reasoning_levels: model["supported_reasoning_levels"]
                    .as_array()
                    .map(|levels| {
                        levels
                            .iter()
                            .filter_map(|level| level["effort"].as_str().or_else(|| level.as_str()))
                            .take(16)
                            .map(str::to_owned)
                            .collect()
                    }),
                default_reasoning_level: model["default_reasoning_level"]
                    .as_str()
                    .map(str::to_owned),
                fast_tier: ["additional_speed_tiers", "speed_tiers"]
                    .iter()
                    .find_map(|key| model[*key].as_array())
                    .map(|tiers| {
                        tiers
                            .iter()
                            .any(|tier| matches!(tier.as_str(), Some("fast" | "priority")))
                    }),
                ..AiModel::default()
            })
        })
        .take(100)
        .collect();
    Ok(models)
}

/// The access token for the adapter of the agent runtime; see
/// [`super::OpenAiAccess::access_token`].
pub(crate) fn fresh_access_token(
    root: &Path,
    cancel: &Cancel,
    lock: &Mutex<()>,
    force_refresh: bool,
) -> Result<String, String> {
    access_token(root, cancel, lock, None, force_refresh)
}

/// `force_refresh` replaces the token even when it has not expired yet.
fn access_token(
    root: &Path,
    cancel: &Cancel,
    lock: &Mutex<()>,
    timing: Option<&RunTiming>,
    force_refresh: bool,
) -> Result<String, String> {
    let _guard = lock.lock().map_err(|_| "인증 저장 잠금 오류")?;
    cancel.check()?;
    if let Some(timing) = timing {
        timing
            .check(Instant::now())
            .map_err(|_| AGENT_LIMIT_ERROR)?;
    }
    let mut reg = load(root)?;
    let client_id = reg
        .client_id
        .as_deref()
        .ok_or("ChatGPT에 먼저 연결하세요.")?;
    let tokens = reg.tokens.as_mut().ok_or("ChatGPT에 먼저 연결하세요.")?;
    if !has_plan_scope(&tokens.scope) {
        return Err("ChatGPT 구독 권한이 없습니다.".into());
    }
    if force_refresh || tokens.expires_at <= now() + 60 {
        // A test run that works on a copy of the credential must never
        // refresh it: the refresh token is replaced by a refresh, and the
        // application the copy was taken from would lose its connection
        // (tests/cef-realaccount-live.cjs). Debug builds only.
        if cfg!(debug_assertions) && std::env::var_os("NARU_TEST_NO_TOKEN_REFRESH").is_some() {
            return Err(
                "시험 실행에서는 ChatGPT 연결을 갱신하지 않습니다(접근 토큰이 만료되었거나 거절되었습니다)."
                    .into(),
            );
        }
        let refreshed = http_run_for(cancel, Duration::from_secs(30), timing, async {
            parse_response::<TokenResponse>(
                client()?
                    .post(TOKEN)
                    .form(&[
                        ("grant_type", "refresh_token"),
                        ("client_id", client_id),
                        ("refresh_token", &tokens.refresh),
                        ("resource", RESOURCE),
                    ])
                    .send()
                    .await
                    .map_err(|_| "ChatGPT 연결 갱신에 실패했습니다.")?,
            )
            .await
        })?;
        if !refreshed.token_type.eq_ignore_ascii_case("bearer")
            || refreshed.access_token.is_empty()
            || refreshed.expires_in == 0
        {
            return Err("갱신 응답이 올바르지 않습니다.".into());
        }
        let scope = refreshed.scope.unwrap_or_else(|| tokens.scope.clone());
        if !has_plan_scope(&scope) {
            return Err("ChatGPT 구독 사용 권한이 해제되었습니다.".into());
        }
        tokens.access = refreshed.access_token;
        tokens.refresh = refreshed
            .refresh_token
            .unwrap_or_else(|| tokens.refresh.clone());
        tokens.expires_at = now().saturating_add(refreshed.expires_in);
        tokens.scope = scope;
        cancel.check()?;
        credentials::save(&path(root), &reg)?;
    }
    Ok(reg.tokens.ok_or("인증 정보가 없습니다.")?.access)
}
pub fn send(
    root: &Path,
    request: &ChatRequest,
    cancel: &Cancel,
    sink: &Sink,
    lock: &Mutex<()>,
) -> Result<(), String> {
    let access = access_token(root, cancel, lock, None, false)?;
    let body = request_body(request);
    http_run(cancel, 180, async {
        let mut response = client()?
            .post(format!("{RESOURCE}/responses"))
            .bearer_auth(&access)
            .json(&body)
            .send()
            .await
            .map_err(|_| "ChatGPT 응답에 연결하지 못했습니다.")?;
        if !response.status().is_success() {
            return Err(format!(
                "ChatGPT 요청이 거절되었습니다 (HTTP {}).",
                response.status().as_u16()
            ));
        }
        let mut parser = Sse::default();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "ChatGPT 응답 연결이 끊겼습니다.")?
        {
            cancel.check()?;
            for data in parser.push(&chunk)? {
                if data == "[DONE]" {
                    continue;
                }
                let event: Value = serde_json::from_str(&data)
                    .map_err(|_| "AI 스트림 형식이 올바르지 않습니다.")?;
                match event["type"].as_str().unwrap_or("") {
                    "response.output_text.delta" => {
                        let text = event["delta"].as_str().unwrap_or(""); parser.output += text.chars().count();
                        if parser.output > MAX_OUTPUT { return Err("응답 길이 한도에 도달해 요청을 중단했습니다.".into()); }
                        sink(AiEvent::Delta { provider: PROVIDER, request_id: request.request_id, text: text.into() });
                    }
                    "response.completed" if event["response"]["status"] == "completed" => return Ok(()),
                    "response.failed" | "response.incomplete" | "error" => return Err(stream_failure(&event)),
                    "response.output_item.added" if !matches!(event["item"]["type"].as_str(), Some("message" | "reasoning")) => return Err("채팅 전용 요청에서 실행 항목을 받아 중단했습니다. 어떤 도구도 실행하지 않았습니다.".into()),
                    _ => {}
                }
            }
        }
        Err("완료 확인 전에 ChatGPT 응답 스트림이 끝났습니다.".into())
    })
}
fn request_body(request: &ChatRequest) -> Value {
    let mut input: Vec<Value> = request
        .history
        .iter()
        .map(|m| json!({"role":m.role,"content":m.text}))
        .collect();
    let text = user_content(request);
    if request.images.is_empty() {
        input.push(json!({"role":"user","content":text}));
    } else {
        // The text first, then every image as a data URL
        // (docs/CEF_C11_FILES.md).
        let mut content = vec![json!({"type":"input_text","text":text})];
        content.extend(request.images.iter().map(
            |image| json!({"type":"input_image","image_url":image.data.data_url(image.format)}),
        ));
        input.push(json!({"role":"user","content":content}));
    }
    // An empty tool list is a protocol constraint. There is no executor in this
    // module, no hosted tool, MCP connection, shell, or browser capability.
    let instructions = project_instructions(request)
        .map(|project| format!("{SYSTEM}\n\n{project}"))
        .unwrap_or_else(|| SYSTEM.to_owned());
    json!({"model":request.model,"instructions":instructions,"input":input,"tools":[],"tool_choice":"none","store":false,"stream":true})
}

pub(super) struct AgentCredentials<'a> {
    pub(super) root: &'a Path,
    pub(super) lock: &'a Mutex<()>,
}

pub(super) fn send_agent(
    credentials: AgentCredentials<'_>,
    request: &AgentRequest,
    run: &RunKey,
    enabled_tools: &[&str],
    timing: &RunTiming,
    cancel: &Cancel,
    sink: &Sink,
) -> Result<String, String> {
    run_openai_agent(
        request,
        run,
        enabled_tools,
        timing,
        |body| {
            let access = access_token(
                credentials.root,
                cancel,
                credentials.lock,
                Some(timing),
                false,
            )?;
            agent_step(&access, &body, cancel, timing, |text| {
                sink(AiEvent::AgentProgress {
                    provider: PROVIDER,
                    request_id: request.request_id,
                    run_id: run.run_id.clone(),
                    text,
                });
            })
        },
        |tool| dispatch_agent_tool(request.request_id, tool, cancel, timing, sink),
        || cancel.cancelled(),
    )
}

#[cfg(any(test, debug_assertions))]
pub(super) fn send_fixture_agent(
    request: &AgentRequest,
    run: &RunKey,
    enabled_tools: &[&str],
    timing: &RunTiming,
    cancel: &Cancel,
    sink: &Sink,
    fixture: &super::agent_fixture::Fixture,
) -> Result<String, String> {
    let mut model = fixture.model();
    run_openai_agent(
        request,
        run,
        enabled_tools,
        timing,
        |body| model.step(&body),
        |tool| dispatch_agent_tool(request.request_id, tool, cancel, timing, sink),
        || cancel.cancelled(),
    )
}

fn agent_step(
    access: &str,
    body: &Value,
    cancel: &Cancel,
    timing: &RunTiming,
    mut progress: impl FnMut(String),
) -> Result<ModelStep, String> {
    http_run_for(
        cancel,
        contract::PROVIDER_RESPONSE_TIMEOUT,
        Some(timing),
        async {
            let mut response = client()?
                .post(format!("{RESOURCE}/responses"))
                .bearer_auth(access)
                .json(body)
                .send()
                .await
                .map_err(|_| "ChatGPT 응답에 연결하지 못했습니다.")?;
            if !response.status().is_success() {
                return Err(format!(
                    "ChatGPT 요청이 거절되었습니다 (HTTP {}).",
                    response.status().as_u16()
                ));
            }
            let mut parser = Sse::default();
            let mut assembler = OpenAiStepAssembler::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| "ChatGPT 응답 연결이 끊겼습니다.")?
            {
                cancel.check()?;
                let mut terminated = false;
                for data in parser.push_with_limit(&chunk, contract::MAX_PROVIDER_EVENT_BYTES)? {
                    cancel.check()?;
                    if terminated {
                        return Err("ChatGPT 스트림 종료 뒤 추가 이벤트가 도착했습니다.".into());
                    }
                    if data == "[DONE]" {
                        terminated = true;
                        continue;
                    }
                    let event: Value = serde_json::from_str(&data)
                        .map_err(|_| "AI 스트림 형식이 올바르지 않습니다.")?;
                    if matches!(
                        event["type"].as_str(),
                        Some("response.failed" | "response.incomplete" | "error")
                    ) {
                        return Err(stream_failure(&event));
                    }
                    if let Some(text) = assembler.accept(&event)? {
                        progress(text);
                    }
                }
                // Validate every complete event already delivered in this chunk,
                // including a duplicate terminal, before accepting the response.
                if terminated || assembler.is_complete() {
                    return assembler.finish();
                }
            }
            assembler.finish()
        },
    )
}

fn stream_failure(event: &Value) -> String {
    let code = event["error"]["code"]
        .as_str()
        .or_else(|| event["response"]["error"]["code"].as_str())
        .or_else(|| event["code"].as_str());
    match code {
        Some("subscription_sharing_usage_limit_exceeded" | "insufficient_quota") => {
            super::SUBSCRIPTION_LIMIT_ERROR.into()
        }
        Some("rate_limit_exceeded") => {
            "ChatGPT 요청이 일시적으로 제한되었습니다. 잠시 후 다시 시도해 주세요.".into()
        }
        _ => {
            "ChatGPT가 응답을 완료하지 못했습니다. 구독 사용 한도와 연결 상태를 확인하세요.".into()
        }
    }
}

fn dispatch_agent_tool(
    request_id: u64,
    request: ToolRequest,
    cancel: &Cancel,
    timing: &RunTiming,
    sink: &Sink,
) -> Result<ToolResult, String> {
    if cancel.cancelled() {
        return Ok(ToolResult::failed(
            &request,
            ToolStatus::Cancelled,
            Effect::None,
            ToolError::new(ErrorCode::Cancelled),
        ));
    }
    // The desktop owns actual browser and approval deadlines. This outer
    // deadline bounds a lost reply even if the desktop proxy still exists.
    let now = Instant::now();
    timing.check(now).map_err(|_| AGENT_LIMIT_ERROR)?;
    let deadline = now + tool_reply_timeout(request.call.requires_approval());
    let (reply, replies) = mpsc::sync_channel(1);
    sink(AiEvent::AgentToolRequested {
        provider: PROVIDER,
        request_id,
        request: request.clone(),
        reply,
    });
    wait_for_agent_reply(&request, &replies, cancel, timing, deadline)
}

fn wait_for_agent_reply(
    request: &ToolRequest,
    replies: &Receiver<ToolResult>,
    cancel: &Cancel,
    timing: &RunTiming,
    deadline: Instant,
) -> Result<ToolResult, String> {
    let effect = if request.call.requires_approval() {
        Effect::Unknown
    } else {
        Effect::None
    };
    let lost = || {
        ToolResult::failed(
            request,
            ToolStatus::Error,
            effect,
            ToolError::new(ErrorCode::TransportLost),
        )
    };
    let cancelled = || {
        ToolResult::failed(
            request,
            ToolStatus::Cancelled,
            effect,
            ToolError::new(ErrorCode::Cancelled),
        )
    };
    loop {
        if cancel.cancelled() {
            return Ok(cancelled());
        }
        let now = Instant::now();
        timing.check(now).map_err(|_| AGENT_LIMIT_ERROR)?;
        let left = deadline.saturating_duration_since(now);
        if left.is_zero() {
            return Ok(lost());
        }
        match replies.recv_timeout(left.min(AGENT_REPLY_POLL_INTERVAL)) {
            Ok(_) if cancel.cancelled() => return Ok(cancelled()),
            Ok(result) => {
                let now = Instant::now();
                timing.check(now).map_err(|_| AGENT_LIMIT_ERROR)?;
                return Ok(if now < deadline && result.validate_for(request).is_ok() {
                    result
                } else {
                    lost()
                });
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(lost()),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

pub fn disconnect(root: &Path, cancel: &Cancel, lock: &Mutex<()>) -> Result<(), String> {
    let _guard = lock.lock().map_err(|_| "인증 저장 잠금 오류")?;
    let mut reg = load(root)?;
    let tokens = reg.tokens.take();
    reg.models.clear();
    reg.models_fetched_at = None;
    let result = if let (Some(tokens), Some(client_id)) = (tokens, reg.client_id.as_deref()) {
        http_run(cancel, 20, async {
            let http = client()?;
            let discovery: Value = parse_response(
                http.get(format!("{ISSUER}/.well-known/openid-configuration"))
                    .send()
                    .await
                    .map_err(|_| "연결 해제 서버에 연결하지 못했습니다.")?,
            )
            .await?;
            let endpoint = discovery["revocation_endpoint"]
                .as_str()
                .ok_or("연결 해제 주소가 없습니다.")?;
            let url = url::Url::parse(endpoint).map_err(|_| "연결 해제 주소 오류")?;
            if url.scheme() != "https"
                || url.host_str() != Some("auth.openai.com")
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return Err("연결 해제 주소 검증 실패".into());
            }
            let response = http
                .post(url)
                .form(&[
                    ("token", tokens.refresh.as_str()),
                    ("token_type_hint", "refresh_token"),
                    ("client_id", client_id),
                ])
                .send()
                .await
                .map_err(|_| "원격 연결 해제를 확인하지 못했습니다.")?;
            if response.status().as_u16() != 200 {
                return Err("원격 연결 해제를 확인하지 못했습니다.".into());
            }
            Ok(())
        })
    } else {
        Ok(())
    };
    credentials::save(&path(root), &reg)?;
    result.map_err(|_| "나루의 인증 정보는 삭제했습니다. 원격 해제는 확인되지 않았으므로 ChatGPT 설정에서 앱 연결을 확인하세요.".into())
}

#[derive(Default)]
struct Sse {
    pending: Vec<u8>,
    data: String,
    output: usize,
}
impl Sse {
    fn push(&mut self, chunk: &[u8]) -> Result<Vec<String>, String> {
        self.push_with_limit(chunk, 262_144)
    }

    fn push_with_limit(&mut self, chunk: &[u8], event_limit: usize) -> Result<Vec<String>, String> {
        if self.pending.len() + chunk.len() > 1_048_576 {
            return Err("AI 스트림 항목 크기가 한도를 넘습니다.".into());
        }
        self.pending.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some(end) = self.pending.iter().position(|b| *b == b'\n') {
            let raw: Vec<u8> = self.pending.drain(..=end).collect();
            let line = std::str::from_utf8(&raw)
                .map_err(|_| "AI 스트림 문자 형식 오류")?
                .trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                if !self.data.is_empty() {
                    events.push(std::mem::take(&mut self.data));
                }
            } else if let Some(data) = line.strip_prefix("data:") {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(data.strip_prefix(' ').unwrap_or(data));
            }
            if self.data.len() > event_limit {
                return Err("AI 스트림 이벤트가 한도를 넘습니다.".into());
            }
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn subscription_limit_is_distinguished_without_echoing_provider_messages() {
        let event = json!({"type":"error","error":{"code":"subscription_sharing_usage_limit_exceeded", "message":"private diagnostic"}});
        assert_eq!(
            stream_failure(&event),
            super::super::SUBSCRIPTION_LIMIT_ERROR
        );
        assert!(!stream_failure(&json!({"error":{"message":"secret"}})).contains("secret"));
        assert_eq!(
            stream_failure(&json!({"response":{"error":{"code":"insufficient_quota"}}})),
            super::super::SUBSCRIPTION_LIMIT_ERROR
        );
    }
    fn callback_pair() -> (TcpStream, TcpStream, u16) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let peer = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (stream, _) = listener.accept().unwrap();
        (stream, peer, port)
    }
    #[test]
    fn callback_cancellation_interrupts_an_idle_connected_peer() {
        let (mut stream, _peer, port) = callback_pair();
        let cancel = std::sync::Arc::new(Cancel::default());
        let worker_cancel = cancel.clone();
        let worker = std::thread::spawn(move || {
            read_callback(
                &mut stream,
                port,
                &worker_cancel,
                Instant::now() + Duration::from_secs(10),
            )
        });
        std::thread::sleep(Duration::from_millis(50));
        let cancelled_at = Instant::now();
        cancel.set();
        assert_eq!(worker.join().unwrap().unwrap_err(), super::super::CANCELLED);
        assert!(cancelled_at.elapsed() < Duration::from_secs(1));
    }
    #[test]
    fn callback_deadline_applies_even_while_the_peer_keeps_sending() {
        let (mut stream, mut peer, port) = callback_pair();
        let writer = std::thread::spawn(move || {
            for _ in 0..30 {
                if peer.write_all(b"G").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let started = Instant::now();
        let result = read_callback(
            &mut stream,
            port,
            &Cancel::default(),
            started + Duration::from_millis(80),
        );
        assert!(result.unwrap_err().contains("시간"));
        assert!(started.elapsed() < Duration::from_secs(1));
        drop(stream);
        writer.join().unwrap();
    }
    #[test]
    fn callback_reads_valid_headers_and_rejects_duplicate_parameters() {
        for query in ["state=s&code=c", "state=s&state=other&code=c"] {
            let (mut stream, mut peer, port) = callback_pair();
            write!(
                peer,
                "GET /auth/callback?{query} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
            )
            .unwrap();
            let result = read_callback(
                &mut stream,
                port,
                &Cancel::default(),
                Instant::now() + Duration::from_secs(1),
            );
            if query.contains("other") {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap().get("code").map(String::as_str), Some("c"));
            }
        }
    }
    #[test]
    fn callback_rejects_wrong_state_client_and_missing_registration() {
        let mut query = HashMap::from([
            ("state".into(), "good".into()),
            ("code".into(), "code".into()),
            ("client_id".into(), "oaiapp_test".into()),
        ]);
        assert!(validate_callback(query.clone(), "good", None).is_ok());
        assert!(validate_callback(query.clone(), "bad", None).is_err());
        assert!(validate_callback(query.clone(), "good", Some("oaiapp_other")).is_err());
        query.remove("client_id");
        assert!(validate_callback(query, "good", None).is_err());
    }
    #[test]
    fn a_model_list_is_old_after_a_day_or_when_nobody_wrote_down_its_time() {
        let now = 1_800_000_000;
        assert!(models_are_old(None, now));
        assert!(!models_are_old(Some(now), now));
        assert!(!models_are_old(Some(now - MODELS_MAX_AGE_SECS + 1), now));
        assert!(models_are_old(Some(now - MODELS_MAX_AGE_SECS), now));
        // A clock that went back does not make the list old.
        assert!(!models_are_old(Some(now + 500), now));
        // A registration written by an older build has no time.
        let old: Registration = serde_json::from_value(json!({
            "host_id": "urn:uuid:test", "client_id": null, "subject": null,
            "email": null, "tokens": null, "models": []
        }))
        .unwrap();
        assert_eq!(old.models_fetched_at, None);
    }

    #[test]
    fn oauth_uses_pkce_and_official_dynamic_registration_without_token_hints() {
        let reg = Registration {
            host_id: "urn:uuid:test".into(),
            client_id: None,
            subject: None,
            email: None,
            tokens: None,
            models: vec![],
            models_fetched_at: None,
        };
        let url = authorization_url(
            &reg,
            "http://127.0.0.1:1455/auth/callback",
            "s",
            "n",
            "verifier",
        )
        .unwrap();
        let url = url::Url::parse(&url).unwrap();
        let params: HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(url.host_str(), Some("auth.openai.com"));
        assert_eq!(params["client_id"], "dynamic_agent_client");
        assert_eq!(params["code_challenge_method"], "S256");
        assert!(!params.contains_key("id_token_hint"));
        assert!(!params.contains_key("client_secret"));
    }
    #[test]
    fn chat_payload_has_no_tools_and_preserves_history_as_messages() {
        let request = ChatRequest {
            request_id: 9,
            provider: PROVIDER,
            model: "example".into(),
            prompt: "test".into(),
            instructions: Some("Answer in Korean.".into()),
            context: Vec::new(),
            images: Vec::new(),
            image_provenance: None,
            history: vec![super::super::ChatMessage {
                role: "assistant".into(),
                text: "previous".into(),
            }],
        };
        let body = request_body(&request);
        assert_eq!(body["tools"], json!([]));
        assert_eq!(body["tool_choice"], "none");
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(body["input"][0]["content"], "previous");
        let instructions = body["instructions"].as_str().unwrap();
        assert!(instructions.starts_with(SYSTEM));
        assert!(instructions.contains("Answer in Korean."));
        assert_eq!(body["input"][1]["content"], "test");
        assert!(body.get("max_output_tokens").is_none());
    }
    #[test]
    fn images_follow_the_text_as_input_image_data_urls() {
        use crate::ai::{ImageInput, PageContext};
        use crate::file_attach::{samples, ImageData, ImageFormat};
        use crate::page_context::ContextKind;
        let png = samples::png(4, 2);
        let jpeg = samples::jpeg(8, 6);
        let request = ChatRequest {
            request_id: 9,
            provider: PROVIDER,
            model: "example".into(),
            prompt: "무엇이 보이나요".into(),
            instructions: None,
            context: vec![PageContext {
                kind: ContextKind::File,
                title: "notes.txt".into(),
                url: String::new(),
                text: "파일 본문".into(),
            }],
            images: vec![
                ImageInput {
                    name: "a.png".into(),
                    format: ImageFormat::Png,
                    width: 4,
                    height: 2,
                    data: ImageData::new(png.clone()),
                },
                ImageInput {
                    name: "b.jpg".into(),
                    format: ImageFormat::Jpeg,
                    width: 8,
                    height: 6,
                    data: ImageData::new(jpeg.clone()),
                },
            ],
            image_provenance: None,
            history: vec![super::super::ChatMessage {
                role: "user".into(),
                text: "previous".into(),
            }],
        };
        let body = request_body(&request);
        // Earlier messages stay plain text; only this one has parts.
        assert_eq!(body["input"][0]["content"], "previous");
        let content = body["input"][1]["content"].as_array().unwrap();
        assert_eq!(content.len(), 3);
        assert_eq!(content[0]["type"], "input_text");
        assert_eq!(content[0]["text"], user_content(&request));
        let text = content[0]["text"].as_str().unwrap();
        assert!(text.starts_with("무엇이 보이나요") && text.contains("파일 본문"));
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        for (part, mime, bytes) in [
            (&content[1], "image/png", &png),
            (&content[2], "image/jpeg", &jpeg),
        ] {
            assert_eq!(part["type"], "input_image");
            assert_eq!(part.as_object().unwrap().len(), 2);
            let url = part["image_url"].as_str().unwrap();
            let data = url
                .strip_prefix(&format!("data:{mime};base64,"))
                .unwrap_or_else(|| panic!("{url}"));
            assert_eq!(&STANDARD.decode(data).unwrap(), bytes);
        }
        assert_eq!(body["tools"], json!([]));
        assert_eq!(body["tool_choice"], "none");
    }
    #[test]
    fn sse_handles_fragmented_utf8_and_multiple_events() {
        let bytes = "data: {\"delta\":\"가\"}\r\n\r\ndata: [DONE]\n\n".as_bytes();
        let mut parser = Sse::default();
        let mut result = vec![];
        for byte in bytes {
            result.extend(parser.push(&[*byte]).unwrap());
        }
        assert_eq!(result, vec!["{\"delta\":\"가\"}", "[DONE]"]);
    }

    #[test]
    fn agent_sse_limit_is_larger_without_relaxing_chat() {
        let maximum = format!(
            "data: {}\r\n\r\n",
            "x".repeat(contract::MAX_PROVIDER_EVENT_BYTES)
        );
        assert!(Sse::default().push(maximum.as_bytes()).is_err());
        let mut parser = Sse::default();
        let events = parser
            .push_with_limit(maximum.as_bytes(), contract::MAX_PROVIDER_EVENT_BYTES)
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].len(), contract::MAX_PROVIDER_EVENT_BYTES);
        let oversized = format!(
            "data: {}\r\n\r\n",
            "x".repeat(contract::MAX_PROVIDER_EVENT_BYTES + 1)
        );
        assert!(parser
            .push_with_limit(oversized.as_bytes(), contract::MAX_PROVIDER_EVENT_BYTES)
            .is_err());
    }

    #[test]
    fn agent_dispatch_returns_only_a_correlated_host_reply() {
        let request = ToolRequest::new(
            RunKey::new(1),
            Some("provider_call".into()),
            contract::BrowserCall::ListTabs(contract::EmptyArgs {}),
        );
        let respond = |mismatch| -> Sink {
            std::sync::Arc::new(move |event| {
                let AiEvent::AgentToolRequested {
                    provider,
                    request_id,
                    request,
                    reply,
                } = event
                else {
                    panic!("unexpected AI event")
                };
                assert_eq!(provider, PROVIDER);
                assert_eq!(request_id, 42);
                let mut response = ToolResult::ok(
                    &request,
                    Effect::None,
                    contract::BrowserResult::ListTabs(contract::ListTabsResult { tabs: vec![] }),
                );
                if mismatch {
                    response.call_id = contract::new_id();
                }
                reply.try_send(response).unwrap();
            })
        };
        let cancel = Cancel::default();
        let timing = RunTiming::new(Instant::now());
        let result =
            dispatch_agent_tool(42, request.clone(), &cancel, &timing, &respond(false)).unwrap();
        assert_eq!(result.status, ToolStatus::Ok);
        assert!(result.validate_for(&request).is_ok());
        let result =
            dispatch_agent_tool(42, request.clone(), &cancel, &timing, &respond(true)).unwrap();
        assert_eq!(result.error.unwrap().code, ErrorCode::TransportLost);
        let disconnected: Sink = std::sync::Arc::new(drop);
        let result = dispatch_agent_tool(42, request, &cancel, &timing, &disconnected).unwrap();
        assert_eq!(result.error.unwrap().code, ErrorCode::TransportLost);
    }

    #[test]
    fn pending_agent_reply_obeys_cancel_and_deadline() {
        let request = ToolRequest::new(
            RunKey::new(1),
            None,
            contract::BrowserCall::ListTabs(contract::EmptyArgs {}),
        );
        let cancel = Cancel::default();
        let timing = RunTiming::new(Instant::now());
        let (_reply, replies) = mpsc::sync_channel(1);
        let expired =
            wait_for_agent_reply(&request, &replies, &cancel, &timing, Instant::now()).unwrap();
        assert_eq!(expired.error.unwrap().code, ErrorCode::TransportLost);
        let started = Instant::now() - contract::ACTIVE_TIME_LIMIT;
        let exhausted = RunTiming::new(started);
        assert_eq!(
            wait_for_agent_reply(
                &request,
                &replies,
                &cancel,
                &exhausted,
                Instant::now() + Duration::from_secs(90),
            )
            .unwrap_err(),
            AGENT_LIMIT_ERROR
        );
        cancel.set();
        let stopped = wait_for_agent_reply(
            &request,
            &replies,
            &cancel,
            &timing,
            Instant::now() + Duration::from_secs(60),
        )
        .unwrap();
        assert_eq!(stopped.status, ToolStatus::Cancelled);
        assert_eq!(stopped.effect, Effect::None);
    }

    #[test]
    fn expired_agent_http_budget_never_polls_the_request() {
        let cancel = Cancel::default();
        let now = Instant::now();
        for (started_at, timeout) in [
            (
                now - contract::ACTIVE_TIME_LIMIT,
                contract::PROVIDER_RESPONSE_TIMEOUT,
            ),
            (now, Duration::ZERO),
        ] {
            let timing = RunTiming::new(started_at);
            let mut polls = 0;
            let result = http_run_for(&cancel, timeout, Some(&timing), async {
                polls += 1;
                Ok(())
            });
            assert_eq!(result.unwrap_err(), AGENT_LIMIT_ERROR);
            assert_eq!(polls, 0);
        }
    }
}
