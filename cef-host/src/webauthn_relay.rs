//! WebAuthn / Passkey active-tab origin & RP-ID derivation and native bridge relay.
//!
//! Strictly fail-closed for private/OTR browsers and non-HTTPS (non-loopback) origins.
//! Host derives `origin` exclusively from the verified native CEF frame (never trusting
//! client-supplied `origin`), validates registrable RP IDs, delegates to `webauthn_win`,
//! and returns sanitized non-secret WebAuthn outputs.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use naru_browser::shell_core::vault::webauthn_win::{
    get_assertion_with_bridge, make_credential_and_register_meta, validate_challenge_b64url,
    AuthenticatorAttachment, GetAssertionRequest, MakeCredentialRequest, WebAuthnBridge,
    WindowsWebAuthnBridge, MAX_CREDENTIAL_LIST_LEN, MAX_RP_NAME_CHARS, MAX_USER_DISPLAY_NAME_CHARS,
    MAX_USER_NAME_CHARS,
};
use serde_json::{json, Value};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use url::{Host, Url};

pub const MAX_RELAY_WEBAUTHN_REQUEST_BYTES: usize = 32 * 1024;

fn is_control_or_format(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{061C}'
                | '\u{180E}'
        )
}

/// Derives canonical `(origin, rp_id)` from a web tab's URL, rejecting OTR tabs and
/// insecure/opaque origins.
pub(crate) fn derive_passkey_tab_context(
    url: &str,
    is_private: bool,
) -> Result<(String, String), String> {
    if is_private {
        return Err("비공개(시크릿) 창에서는 패스키 탭 연동을 사용할 수 없습니다.".into());
    }
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed.chars().any(is_control_or_format)
    {
        return Err("유효한 활성 웹 탭 주소를 확인할 수 없습니다.".into());
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| "활성 웹 탭의 URL을 해석할 수 없습니다.".to_owned())?;
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.port() == Some(0) {
        return Err("인증 정보가 포함된 URL은 패스키 연동에 사용할 수 없습니다.".into());
    }
    let scheme = parsed.scheme().to_ascii_lowercase();
    let Some(host) = parsed.host() else {
        return Err("호스트가 없는 URL에서는 패스키를 사용할 수 없습니다.".into());
    };
    let (host_str, allowed) = match (scheme.as_str(), host.clone()) {
        ("https", Host::Domain(d)) => {
            let clean = d.trim_end_matches('.').to_ascii_lowercase();
            if !clean.is_empty() {
                (clean, true)
            } else {
                Default::default()
            }
        }
        ("https", Host::Ipv4(ip)) => (ip.to_string(), true),
        ("https", Host::Ipv6(ip)) => (format!("[{ip}]"), true),
        ("http", Host::Domain(d)) => {
            let clean = d.trim_end_matches('.').to_ascii_lowercase();
            let ok = clean == "localhost" || clean.ends_with(".localhost");
            (clean, ok)
        }
        ("http", Host::Ipv4(ip)) => (ip.to_string(), ip.is_loopback()),
        ("http", Host::Ipv6(ip)) => (format!("[{ip}]"), ip.is_loopback()),
        _ => (String::new(), false),
    };
    if !allowed || host_str.is_empty() {
        return Err("HTTPS 또는 localhost 오리진에서만 패스키를 사용할 수 있습니다.".into());
    }
    let origin = match parsed.port() {
        Some(port) => format!("{scheme}://{host_str}:{port}"),
        None => format!("{scheme}://{host_str}"),
    };
    let rp_id = match host {
        Host::Ipv4(ip) => ip.to_string(),
        Host::Ipv6(ip) => ip.to_string(),
        Host::Domain(_) => host_str,
    };
    Ok((origin, rp_id))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebAuthnOperation {
    Create,
    Get,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebAuthnBridgeRequest<'a> {
    pub tab_url: &'a str,
    pub is_private: bool,
    pub rp_id: &'a str,
    pub challenge_len: usize,
    pub operation: WebAuthnOperation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedWebAuthnBridge {
    pub origin: String,
    pub rp_id: String,
    pub operation: WebAuthnOperation,
}

const COMMON_SECOND_LEVEL_PUBLIC_SUFFIXES: &[&str] = &[
    "co.kr", "or.kr", "ac.kr", "go.kr", "ne.kr", "re.kr", "pe.kr", "co.uk", "org.uk", "ac.uk",
    "gov.uk", "com.au", "net.au", "org.au", "co.jp", "ne.jp", "or.jp", "com.cn", "net.cn",
    "org.cn", "co.nz", "com.br",
];

fn normalize_webauthn_rp_id(raw: &str) -> Result<String, String> {
    if raw.chars().any(is_control_or_format) {
        return Err("RP ID에 허용되지 않는 제어 문자가 포함되어 있습니다.".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 253
        || trimmed.chars().any(char::is_whitespace)
        || trimmed
            .chars()
            .any(|ch| matches!(ch, '@' | '/' | '\\' | ':' | '?' | '#'))
    {
        return Err("RP ID 형식이 올바르지 않습니다.".into());
    }
    let clean = trimmed.trim_end_matches('.').to_ascii_lowercase();
    if clean.is_empty() || clean.starts_with('.') || clean.contains("..") {
        return Err("RP ID 도메인 형식이 올바르지 않습니다.".into());
    }
    if clean.split('.').any(|label| label.is_empty()) {
        return Err("RP ID에 빈 도메인 레이블이 포함되어 있습니다.".into());
    }
    Ok(clean)
}

fn is_valid_registrable_rp_id_for_host(rp_clean: &str, tab_rp_id: &str) -> bool {
    if rp_clean == tab_rp_id {
        return true;
    }
    if tab_rp_id.parse::<std::net::IpAddr>().is_ok()
        || rp_clean.parse::<std::net::IpAddr>().is_ok()
    {
        return false;
    }
    if !rp_clean.contains('.') || COMMON_SECOND_LEVEL_PUBLIC_SUFFIXES.contains(&rp_clean) {
        return false;
    }
    tab_rp_id.ends_with(&format!(".{rp_clean}"))
}

pub(crate) fn validate_webauthn_bridge_request(
    req: &WebAuthnBridgeRequest<'_>,
) -> Result<ValidatedWebAuthnBridge, String> {
    let (origin, tab_rp_id) = derive_passkey_tab_context(req.tab_url, req.is_private)?;
    if !(16..=1024).contains(&req.challenge_len) {
        return Err("WebAuthn challenge 길이는 16~1024바이트여야 합니다.".into());
    }
    let rp_clean = normalize_webauthn_rp_id(req.rp_id)?;
    if !is_valid_registrable_rp_id_for_host(&rp_clean, &tab_rp_id) {
        return Err("요청한 RP ID가 활성 웹 탭 도메인과 일치하지 않습니다.".into());
    }
    Ok(ValidatedWebAuthnBridge {
        origin,
        rp_id: rp_clean,
        operation: req.operation,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RelayWebAuthnCreateRequest {
    pub rp_id: Option<String>,
    pub rp_name: Option<String>,
    pub challenge_b64url: String,
    pub user_id_b64url: String,
    pub user_name: String,
    pub user_display_name: Option<String>,
    pub exclude_credential_ids_b64url: Vec<String>,
    pub require_resident_key: bool,
    pub authenticator_attachment: AuthenticatorAttachment,
    pub timeout_ms: Option<u32>,
    pub tab_id: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RelayWebAuthnGetRequest {
    pub rp_id: Option<String>,
    pub challenge_b64url: String,
    pub allow_credential_ids_b64url: Vec<String>,
    pub authenticator_attachment: AuthenticatorAttachment,
    pub timeout_ms: Option<u32>,
    pub tab_id: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RelayWebAuthnAction {
    Create(RelayWebAuthnCreateRequest),
    Get(RelayWebAuthnGetRequest),
}

impl RelayWebAuthnAction {
    pub(crate) fn tab_id(&self) -> Option<i32> {
        match self {
            Self::Create(req) => req.tab_id,
            Self::Get(req) => req.tab_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ActiveTabWebAuthnContext {
    pub tab_url: String,
    pub is_private: bool,
    pub owner_hwnd: isize,
}

fn parse_optional_trimmed_string(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    max_chars: usize,
    label: &str,
) -> Result<Option<String>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            if raw.chars().any(is_control_or_format) {
                return Err(format!("{label}에 허용되지 않는 제어 문자가 포함되어 있습니다."));
            }
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.chars().count() > max_chars {
                return Err(format!("{label}은(는) 1~{max_chars}자로 입력해 주세요."));
            }
            Ok(Some(trimmed.to_owned()))
        }
        Some(_) => Err(format!("{label} 형식이 올바르지 않습니다.")),
    }
}

fn parse_required_trimmed_string(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    max_chars: usize,
    label: &str,
) -> Result<String, String> {
    parse_optional_trimmed_string(obj, key, max_chars, label)?
        .ok_or_else(|| format!("{label} 항목이 필요합니다."))
}

fn parse_optional_credential_list(
    obj: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Vec<String>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            if items.len() > MAX_CREDENTIAL_LIST_LEN {
                return Err(format!(
                    "자격 증명 목록은 최대 {MAX_CREDENTIAL_LIST_LEN}개까지 허용됩니다."
                ));
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err("자격 증명 ID 목록 항목은 문자열이어야 합니다.".into());
                };
                if s.chars().any(is_control_or_format) {
                    return Err("자격 증명 ID에 허용되지 않는 문자가 포함되어 있습니다.".into());
                }
                out.push(s.to_owned());
            }
            Ok(out)
        }
        Some(_) => Err("자격 증명 목록 형식이 올바르지 않습니다.".into()),
    }
}

fn parse_optional_bool(
    obj: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<bool, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(format!("{key} 항목은 불리언이어야 합니다.")),
    }
}

fn parse_optional_attachment(
    obj: &serde_json::Map<String, Value>,
) -> Result<AuthenticatorAttachment, String> {
    match obj.get("authenticator_attachment") {
        None | Some(Value::Null) => Ok(AuthenticatorAttachment::Any),
        Some(Value::String(raw)) => match raw.as_str() {
            "any" => Ok(AuthenticatorAttachment::Any),
            "platform" => Ok(AuthenticatorAttachment::Platform),
            "cross_platform" => Ok(AuthenticatorAttachment::CrossPlatform),
            _ => Err("지원하지 않는 authenticator_attachment 값입니다.".into()),
        },
        Some(_) => Err("authenticator_attachment 형식이 올바르지 않습니다.".into()),
    }
}

fn parse_optional_timeout_ms(obj: &serde_json::Map<String, Value>) -> Result<Option<u32>, String> {
    match obj.get("timeout_ms") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let Some(raw) = v.as_u64() else {
                return Err("timeout_ms 형식이 올바르지 않습니다.".into());
            };
            let ms = u32::try_from(raw)
                .map_err(|_| "timeout_ms 값이 허용 범위를 넘었습니다.".to_owned())?;
            Ok(Some(ms))
        }
    }
}

fn parse_optional_tab_id(obj: &serde_json::Map<String, Value>) -> Result<Option<i32>, String> {
    match obj.get("tab_id") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let Some(raw_id) = v.as_i64() else {
                return Err("패스키 브리지 대상 탭 ID가 올바르지 않습니다.".into());
            };
            let tid = i32::try_from(raw_id)
                .map_err(|_| "패스키 브리지 대상 탭 ID가 올바르지 않습니다.".to_owned())?;
            if tid <= 0 {
                return Err("패스키 브리지 대상 탭 ID가 올바르지 않습니다.".into());
            }
            Ok(Some(tid))
        }
    }
}

/// Strictly parses `/v1/vault` active-tab WebAuthn relay requests (`relay_tab_webauthn_create`
/// and `relay_tab_webauthn_get`). Rejects bodies > 32 KiB, client-supplied `origin`, and unknown fields.
pub(crate) fn parse_relay_webauthn_request(
    body: &[u8],
) -> Result<Option<RelayWebAuthnAction>, String> {
    if body.len() > MAX_RELAY_WEBAUTHN_REQUEST_BYTES {
        return Err("패스키 브리지 요청 크기가 허용 한도(32 KiB)를 넘었습니다.".into());
    }
    let Ok(val) = serde_json::from_slice::<Value>(body) else {
        return Ok(None);
    };
    let Some(obj) = val.as_object() else {
        return Ok(None);
    };
    let Some(action) = obj.get("action").and_then(Value::as_str) else {
        return Ok(None);
    };
    if action != "relay_tab_webauthn_create" && action != "relay_tab_webauthn_get" {
        return Ok(None);
    }

    if obj.contains_key("origin") {
        return Err(
            "패스키 브리지 요청에는 클라이언트가 지정한 origin을 포함할 수 없습니다. 활성 탭에서 호스트가 직접 검증합니다."
                .into(),
        );
    }

    if action == "relay_tab_webauthn_create" {
        for key in obj.keys() {
            if !matches!(
                key.as_str(),
                "action"
                    | "rp_id"
                    | "rp_name"
                    | "challenge_b64url"
                    | "user_id_b64url"
                    | "user_name"
                    | "user_display_name"
                    | "exclude_credential_ids_b64url"
                    | "require_resident_key"
                    | "authenticator_attachment"
                    | "timeout_ms"
                    | "tab_id"
            ) {
                return Err("패스키 등록 브리지 요청에 허용되지 않은 필드가 포함되어 있습니다.".into());
            }
        }
        let rp_id = parse_optional_trimmed_string(obj, "rp_id", 253, "RP ID")?;
        let rp_name = parse_optional_trimmed_string(obj, "rp_name", MAX_RP_NAME_CHARS, "RP 이름")?;
        let challenge_b64url =
            parse_required_trimmed_string(obj, "challenge_b64url", 256, "challenge_b64url")?;
        let user_id_b64url =
            parse_required_trimmed_string(obj, "user_id_b64url", 128, "user_id_b64url")?;
        let user_name =
            parse_required_trimmed_string(obj, "user_name", MAX_USER_NAME_CHARS, "사용자 계정명")?;
        let user_display_name = parse_optional_trimmed_string(
            obj,
            "user_display_name",
            MAX_USER_DISPLAY_NAME_CHARS,
            "사용자 표시 이름",
        )?;
        let exclude_credential_ids_b64url =
            parse_optional_credential_list(obj, "exclude_credential_ids_b64url")?;
        let require_resident_key = parse_optional_bool(obj, "require_resident_key")?;
        let authenticator_attachment = parse_optional_attachment(obj)?;
        let timeout_ms = parse_optional_timeout_ms(obj)?;
        let tab_id = parse_optional_tab_id(obj)?;

        return Ok(Some(RelayWebAuthnAction::Create(
            RelayWebAuthnCreateRequest {
                rp_id,
                rp_name,
                challenge_b64url,
                user_id_b64url,
                user_name,
                user_display_name,
                exclude_credential_ids_b64url,
                require_resident_key,
                authenticator_attachment,
                timeout_ms,
                tab_id,
            },
        )));
    }

    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "action"
                | "rp_id"
                | "challenge_b64url"
                | "allow_credential_ids_b64url"
                | "authenticator_attachment"
                | "timeout_ms"
                | "tab_id"
        ) {
            return Err("패스키 인증 브리지 요청에 허용되지 않은 필드가 포함되어 있습니다.".into());
        }
    }
    let rp_id = parse_optional_trimmed_string(obj, "rp_id", 253, "RP ID")?;
    let challenge_b64url =
        parse_required_trimmed_string(obj, "challenge_b64url", 256, "challenge_b64url")?;
    let allow_credential_ids_b64url =
        parse_optional_credential_list(obj, "allow_credential_ids_b64url")?;
    let authenticator_attachment = parse_optional_attachment(obj)?;
    let timeout_ms = parse_optional_timeout_ms(obj)?;
    let tab_id = parse_optional_tab_id(obj)?;

    Ok(Some(RelayWebAuthnAction::Get(RelayWebAuthnGetRequest {
        rp_id,
        challenge_b64url,
        allow_credential_ids_b64url,
        authenticator_attachment,
        timeout_ms,
        tab_id,
    })))
}

const fn operation_label(op: WebAuthnOperation) -> &'static str {
    match op {
        WebAuthnOperation::Create => "create",
        WebAuthnOperation::Get => "get",
    }
}

fn validate_and_derive_bridge(
    ctx: &ActiveTabWebAuthnContext,
    requested_rp_id: Option<&str>,
    raw_challenge_b64url: &str,
    operation: WebAuthnOperation,
) -> Result<(ValidatedWebAuthnBridge, String), String> {
    if ctx.owner_hwnd == 0 {
        return Err("패스키 인증 창 소유자 윈도우가 올바르지 않습니다.".into());
    }
    let challenge_b64url =
        validate_challenge_b64url(raw_challenge_b64url).map_err(|e| e.to_string())?;
    let decoded_challenge = URL_SAFE_NO_PAD
        .decode(&challenge_b64url)
        .map_err(|_| "WebAuthn challenge가 올바른 base64url 형식이 아닙니다.".to_owned())?;
    let (_, default_rp_id) = derive_passkey_tab_context(&ctx.tab_url, ctx.is_private)?;
    let effective_rp_id = requested_rp_id.unwrap_or(default_rp_id.as_str());
    let validated = validate_webauthn_bridge_request(&WebAuthnBridgeRequest {
        tab_url: &ctx.tab_url,
        is_private: ctx.is_private,
        rp_id: effective_rp_id,
        challenge_len: decoded_challenge.len(),
        operation,
    })?;
    Ok((validated, challenge_b64url))
}

pub(crate) fn execute_relay_webauthn_create_with_bridge<B: WebAuthnBridge>(
    profile_dir: &Path,
    ctx: &ActiveTabWebAuthnContext,
    req: &RelayWebAuthnCreateRequest,
    bridge: &B,
) -> Result<Value, String> {
    let (validated, challenge_b64url) = validate_and_derive_bridge(
        ctx,
        req.rp_id.as_deref(),
        &req.challenge_b64url,
        WebAuthnOperation::Create,
    )?;
    let rp_name = req
        .rp_name
        .clone()
        .unwrap_or_else(|| validated.rp_id.clone());
    let user_display_name = req
        .user_display_name
        .clone()
        .unwrap_or_else(|| req.user_name.clone());
    let make_req = MakeCredentialRequest {
        rp_id: validated.rp_id.clone(),
        rp_name,
        origin: validated.origin.clone(),
        challenge_b64url,
        user_id_b64url: req.user_id_b64url.clone(),
        user_name: req.user_name.clone(),
        user_display_name,
        exclude_credential_ids_b64url: req.exclude_credential_ids_b64url.clone(),
        require_resident_key: req.require_resident_key,
        authenticator_attachment: req.authenticator_attachment,
        timeout_ms: req.timeout_ms,
        is_off_the_record: ctx.is_private,
    };
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "시스템 시각을 확인할 수 없습니다.".to_owned())?
        .as_secs();
    let (result, meta) =
        make_credential_and_register_meta(profile_dir, ctx.owner_hwnd, bridge, &make_req, now_unix)
            .map_err(|e| e.to_string())?;
    let passkey_json = serde_json::to_value(&meta)
        .map_err(|_| "패스키 메타데이터 직렬화에 실패했습니다.".to_owned())?;
    Ok(json!({
        "ok": true,
        "operation": operation_label(validated.operation),
        "verified_origin": validated.origin,
        "verified_rp_id": validated.rp_id,
        "credential_id_b64url": result.credential_id_b64url,
        "client_data_json_b64url": result.client_data_json_b64url,
        "attestation_object_b64url": result.attestation_object_b64url,
        "authenticator_data_b64url": result.authenticator_data_b64url,
        "format_type": result.format_type,
        "resident_key": result.resident_key,
        "used_transport": result.used_transport,
        "passkey": passkey_json,
    }))
}

pub(crate) fn execute_relay_webauthn_get_with_bridge<B: WebAuthnBridge>(
    _profile_dir: &Path,
    ctx: &ActiveTabWebAuthnContext,
    req: &RelayWebAuthnGetRequest,
    bridge: &B,
) -> Result<Value, String> {
    let (validated, challenge_b64url) = validate_and_derive_bridge(
        ctx,
        req.rp_id.as_deref(),
        &req.challenge_b64url,
        WebAuthnOperation::Get,
    )?;
    let get_req = GetAssertionRequest {
        rp_id: validated.rp_id.clone(),
        origin: validated.origin.clone(),
        challenge_b64url,
        allow_credential_ids_b64url: req.allow_credential_ids_b64url.clone(),
        authenticator_attachment: req.authenticator_attachment,
        timeout_ms: req.timeout_ms,
        is_off_the_record: ctx.is_private,
    };
    let result = get_assertion_with_bridge(bridge, ctx.owner_hwnd, &get_req)
        .map_err(|e| e.to_string())?;
    Ok(json!({
        "ok": true,
        "operation": operation_label(validated.operation),
        "verified_origin": validated.origin,
        "verified_rp_id": validated.rp_id,
        "credential_id_b64url": result.credential_id_b64url,
        "client_data_json_b64url": result.client_data_json_b64url,
        "authenticator_data_b64url": result.authenticator_data_b64url,
        "signature_b64url": result.signature_b64url,
        "user_handle_b64url": result.user_handle_b64url,
        "used_transport": result.used_transport,
    }))
}

pub(crate) fn execute_relay_webauthn_create(
    profile_dir: &Path,
    ctx: &ActiveTabWebAuthnContext,
    req: &RelayWebAuthnCreateRequest,
) -> Result<Value, String> {
    execute_relay_webauthn_create_with_bridge(profile_dir, ctx, req, &WindowsWebAuthnBridge)
}

pub(crate) fn execute_relay_webauthn_get(
    profile_dir: &Path,
    ctx: &ActiveTabWebAuthnContext,
    req: &RelayWebAuthnGetRequest,
) -> Result<Value, String> {
    execute_relay_webauthn_get_with_bridge(profile_dir, ctx, req, &WindowsWebAuthnBridge)
}

/// Checks whether a stored passkey `rp_id` is valid for the target `origin`
/// (exact host match or registrable parent suffix, rejecting bare TLD labels).
#[cfg(test)]
pub(crate) fn rp_id_matches_origin(rp_id: &str, origin: &str) -> bool {
    let rp = rp_id.trim().trim_end_matches('.').to_ascii_lowercase();
    if rp.is_empty() || rp.contains("..") || !rp.contains('.') && rp != "localhost" {
        return false;
    }
    let Ok(parsed) = Url::parse(origin.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_clean = host.trim_end_matches('.').to_ascii_lowercase();
    if host_clean == rp {
        return true;
    }
    // IP literals require exact equality only.
    if host_clean.parse::<std::net::IpAddr>().is_ok()
        || rp.parse::<std::net::IpAddr>().is_ok()
    {
        return false;
    }
    host_clean.ends_with(&format!(".{rp}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passkey_tab_context_derives_origin_and_blocks_private_and_insecure_urls() {
        assert_eq!(
            derive_passkey_tab_context("https://Login.Example.COM:8443/signin?next=/", false)
                .unwrap(),
            (
                "https://login.example.com:8443".to_owned(),
                "login.example.com".to_owned()
            )
        );
        assert_eq!(
            derive_passkey_tab_context("http://localhost:3000/auth", false).unwrap(),
            ("http://localhost:3000".to_owned(), "localhost".to_owned())
        );

        assert!(derive_passkey_tab_context("https://example.com/", true).is_err());
        assert!(derive_passkey_tab_context("http://example.com/", false).is_err());
        assert!(derive_passkey_tab_context("https://user@example.com/", false).is_err());
        assert!(derive_passkey_tab_context("chrome-extension://abcdef/vault.html", false).is_err());
    }

    #[test]
    fn rp_id_matches_exact_host_or_parent_domain_only() {
        assert!(rp_id_matches_origin("github.com", "https://github.com"));
        assert!(rp_id_matches_origin("example.com", "https://accounts.example.com:443"));
        assert!(rp_id_matches_origin("localhost", "http://localhost:5173"));

        assert!(!rp_id_matches_origin("com", "https://example.com"));
        assert!(!rp_id_matches_origin("evil.com", "https://not-evil.com"));
        assert!(!rp_id_matches_origin("1.2.3.4", "https://sub.1.2.3.4.example.com"));
    }

    #[test]
    fn validate_webauthn_bridge_request_enforces_otr_scheme_challenge_and_registrable_rp_id() {
        // Happy paths: exact match and valid parent registrable domain
        let exact = validate_webauthn_bridge_request(&WebAuthnBridgeRequest {
            tab_url: "https://login.example.co.kr:8443/auth",
            is_private: false,
            rp_id: "Login.Example.co.kr.",
            challenge_len: 32,
            operation: WebAuthnOperation::Create,
        })
        .unwrap();
        assert_eq!(exact.origin, "https://login.example.co.kr:8443");
        assert_eq!(exact.rp_id, "login.example.co.kr");
        assert_eq!(exact.operation, WebAuthnOperation::Create);

        let parent = validate_webauthn_bridge_request(&WebAuthnBridgeRequest {
            tab_url: "https://accounts.example.co.kr/signin",
            is_private: false,
            rp_id: "example.co.kr",
            challenge_len: 16,
            operation: WebAuthnOperation::Get,
        })
        .unwrap();
        assert_eq!(parent.rp_id, "example.co.kr");
        assert_eq!(parent.operation, WebAuthnOperation::Get);

        // Localhost HTTP permitted for WebAuthn development
        let local = validate_webauthn_bridge_request(&WebAuthnBridgeRequest {
            tab_url: "http://localhost:5173/passkey",
            is_private: false,
            rp_id: "localhost",
            challenge_len: 64,
            operation: WebAuthnOperation::Get,
        })
        .unwrap();
        assert_eq!(local.origin, "http://localhost:5173");
        assert_eq!(local.rp_id, "localhost");

        // Reject OTR private windows
        assert!(validate_webauthn_bridge_request(&WebAuthnBridgeRequest {
            tab_url: "https://example.com/",
            is_private: true,
            rp_id: "example.com",
            challenge_len: 32,
            operation: WebAuthnOperation::Get,
        })
        .is_err());

        // Reject non-HTTPS non-loopback
        assert!(validate_webauthn_bridge_request(&WebAuthnBridgeRequest {
            tab_url: "http://example.com/",
            is_private: false,
            rp_id: "example.com",
            challenge_len: 32,
            operation: WebAuthnOperation::Get,
        })
        .is_err());

        // Reject challenge lengths outside 16..=1024
        for bad_len in [0, 15, 1025] {
            assert!(validate_webauthn_bridge_request(&WebAuthnBridgeRequest {
                tab_url: "https://example.com/",
                is_private: false,
                rp_id: "example.com",
                challenge_len: bad_len,
                operation: WebAuthnOperation::Create,
            })
            .is_err());
        }

        // Reject bare TLDs and common 2nd-level public suffixes
        for (url, bad_rp) in [
            ("https://example.com/", "com"),
            ("https://example.org/", "org"),
            ("https://shop.co.kr/", "co.kr"),
            ("https://civic.or.kr/", "or.kr"),
            ("https://univ.ac.kr/", "ac.kr"),
            ("https://ministry.go.kr/", "go.kr"),
            ("https://isp.ne.kr/", "ne.kr"),
            ("https://bank.co.uk/", "co.uk"),
            ("https://store.com.au/", "com.au"),
            ("https://not-evil.com/", "evil.com"),
            ("https://sub.1.2.3.4.example.com/", "1.2.3.4"),
            ("https://127.0.0.1:8443/", "127.0.0.2"),
            ("https://example.com/", "example.com/path"),
            ("https://example.com/", "example.com\u{202E}"),
        ] {
            assert!(
                validate_webauthn_bridge_request(&WebAuthnBridgeRequest {
                    tab_url: url,
                    is_private: false,
                    rp_id: bad_rp,
                    challenge_len: 32,
                    operation: WebAuthnOperation::Get,
                })
                .is_err(),
                "expected rejection for url={url} rp_id={bad_rp}"
            );
        }
    }

    struct RelayTestDir(std::path::PathBuf);

    impl RelayTestDir {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static SEQ: AtomicU64 = AtomicU64::new(1);
            let dir = std::env::temp_dir().join(format!(
                "naru-webauthn-relay-test-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for RelayTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct MockRelayBridge {
        seen_make: std::sync::Mutex<Vec<naru_browser::shell_core::vault::webauthn_win::PreparedMakeCredential>>,
        seen_get: std::sync::Mutex<Vec<naru_browser::shell_core::vault::webauthn_win::PreparedGetAssertion>>,
    }

    impl MockRelayBridge {
        fn new() -> Self {
            Self {
                seen_make: std::sync::Mutex::new(Vec::new()),
                seen_get: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl WebAuthnBridge for MockRelayBridge {
        fn is_available(&self) -> bool {
            true
        }

        fn api_version(&self) -> u32 {
            6
        }

        fn make_credential(
            &self,
            _owner_hwnd: isize,
            input: &naru_browser::shell_core::vault::webauthn_win::PreparedMakeCredential,
        ) -> Result<
            naru_browser::shell_core::vault::webauthn_win::MakeCredentialResult,
            naru_browser::shell_core::vault::webauthn_win::WebAuthnError,
        > {
            self.seen_make.lock().unwrap().push(input.clone());
            Ok(
                naru_browser::shell_core::vault::webauthn_win::MakeCredentialResult {
                    rp_id: input.rp_id.clone(),
                    origin: input.origin.clone(),
                    credential_id_b64url: URL_SAFE_NO_PAD.encode([0x55u8; 24]),
                    client_data_json_b64url: URL_SAFE_NO_PAD.encode(&input.client_data_json),
                    attestation_object_b64url: URL_SAFE_NO_PAD.encode(b"mock-attestation"),
                    authenticator_data_b64url: URL_SAFE_NO_PAD.encode(b"mock-auth-data"),
                    format_type: "packed".into(),
                    resident_key: Some(input.require_resident_key),
                    used_transport: Some(0x10),
                },
            )
        }

        fn get_assertion(
            &self,
            _owner_hwnd: isize,
            input: &naru_browser::shell_core::vault::webauthn_win::PreparedGetAssertion,
        ) -> Result<
            naru_browser::shell_core::vault::webauthn_win::GetAssertionResult,
            naru_browser::shell_core::vault::webauthn_win::WebAuthnError,
        > {
            self.seen_get.lock().unwrap().push(input.clone());
            let cred = input
                .allow_credential_ids
                .first()
                .cloned()
                .unwrap_or_else(|| vec![0x55u8; 24]);
            Ok(
                naru_browser::shell_core::vault::webauthn_win::GetAssertionResult {
                    rp_id: input.rp_id.clone(),
                    origin: input.origin.clone(),
                    credential_id_b64url: URL_SAFE_NO_PAD.encode(&cred),
                    client_data_json_b64url: URL_SAFE_NO_PAD.encode(&input.client_data_json),
                    authenticator_data_b64url: URL_SAFE_NO_PAD.encode(b"mock-get-auth"),
                    signature_b64url: URL_SAFE_NO_PAD.encode(b"mock-signature"),
                    user_handle_b64url: Some(URL_SAFE_NO_PAD.encode(b"user-1")),
                    used_transport: Some(0x10),
                },
            )
        }
    }

    #[test]
    fn parse_relay_webauthn_request_rejects_client_origin_unknown_fields_and_oversized_body() {
        let valid_create = serde_json::json!({
            "action": "relay_tab_webauthn_create",
            "challenge_b64url": URL_SAFE_NO_PAD.encode([0x11u8; 32]),
            "user_id_b64url": URL_SAFE_NO_PAD.encode(b"user-123"),
            "user_name": "alice@example.com",
            "user_display_name": "Alice"
        })
        .to_string();
        assert!(matches!(
            parse_relay_webauthn_request(valid_create.as_bytes()).unwrap(),
            Some(RelayWebAuthnAction::Create(_))
        ));

        let valid_get = serde_json::json!({
            "action": "relay_tab_webauthn_get",
            "rp_id": "example.co.kr",
            "challenge_b64url": URL_SAFE_NO_PAD.encode([0x22u8; 32]),
            "allow_credential_ids_b64url": [URL_SAFE_NO_PAD.encode([0x55u8; 24])],
        })
        .to_string();
        assert!(matches!(
            parse_relay_webauthn_request(valid_get.as_bytes()).unwrap(),
            Some(RelayWebAuthnAction::Get(_))
        ));

        // Unrelated action returns Ok(None)
        assert!(parse_relay_webauthn_request(br#"{"action":"inspect_tab_passkey_context"}"#)
            .unwrap()
            .is_none());

        // Client-supplied origin MUST be rejected
        let spoofed_create = serde_json::json!({
            "action": "relay_tab_webauthn_create",
            "origin": "https://evil.example",
            "challenge_b64url": URL_SAFE_NO_PAD.encode([0x11u8; 32]),
            "user_id_b64url": URL_SAFE_NO_PAD.encode(b"user-123"),
            "user_name": "alice@example.com",
        })
        .to_string();
        assert!(parse_relay_webauthn_request(spoofed_create.as_bytes()).is_err());

        let spoofed_get = serde_json::json!({
            "action": "relay_tab_webauthn_get",
            "origin": "https://evil.example",
            "challenge_b64url": URL_SAFE_NO_PAD.encode([0x22u8; 32]),
        })
        .to_string();
        assert!(parse_relay_webauthn_request(spoofed_get.as_bytes()).is_err());

        // Unknown fields rejected
        let unknown_field = serde_json::json!({
            "action": "relay_tab_webauthn_get",
            "challenge_b64url": URL_SAFE_NO_PAD.encode([0x22u8; 32]),
            "is_off_the_record": false,
        })
        .to_string();
        assert!(parse_relay_webauthn_request(unknown_field.as_bytes()).is_err());

        // Oversized body > 32 KiB rejected
        let oversized = vec![b' '; MAX_RELAY_WEBAUTHN_REQUEST_BYTES + 1];
        assert!(parse_relay_webauthn_request(&oversized).is_err());
    }

    #[test]
    fn execute_relay_webauthn_create_and_get_enforce_host_origin_and_sanitized_output() {
        let profile = RelayTestDir::new();
        let bridge = MockRelayBridge::new();
        let ctx = ActiveTabWebAuthnContext {
            tab_url: "https://accounts.example.co.kr:8443/login".into(),
            is_private: false,
            owner_hwnd: 1,
        };

        // Omitted rp_id defaults to active tab host; parent registrable RP ID also succeeds
        let create_req = RelayWebAuthnCreateRequest {
            rp_id: Some("example.co.kr".into()),
            rp_name: None,
            challenge_b64url: URL_SAFE_NO_PAD.encode([0xABu8; 32]),
            user_id_b64url: URL_SAFE_NO_PAD.encode(b"uid-relay-1"),
            user_name: "alice@example.co.kr".into(),
            user_display_name: Some("Alice".into()),
            exclude_credential_ids_b64url: vec![],
            require_resident_key: true,
            authenticator_attachment: AuthenticatorAttachment::Platform,
            timeout_ms: Some(30_000),
            tab_id: None,
        };
        let created =
            execute_relay_webauthn_create_with_bridge(profile.path(), &ctx, &create_req, &bridge)
                .unwrap();

        assert_eq!(created["ok"], true);
        assert_eq!(created["operation"], "create");
        assert_eq!(
            created["verified_origin"],
            "https://accounts.example.co.kr:8443"
        );
        assert_eq!(created["verified_rp_id"], "example.co.kr");
        let cred_id = created["credential_id_b64url"].as_str().unwrap().to_owned();
        assert!(!cred_id.is_empty());
        assert!(created["client_data_json_b64url"].as_str().is_some());
        let obj = created.as_object().unwrap();
        assert!(!obj.contains_key("private_key"));
        assert!(!obj.contains_key("cose_key"));
        assert!(!obj.contains_key("secret"));

        // Verify metadata persisted
        let loaded = naru_browser::shell_core::vault::passkey::load_passkeys(profile.path()).unwrap();
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].rp_id, "example.co.kr");
        assert_eq!(
            loaded.entries[0].origin,
            "https://accounts.example.co.kr:8443"
        );

        // Verify Get with omitted rp_id defaults to active tab host
        let get_req = RelayWebAuthnGetRequest {
            rp_id: None,
            challenge_b64url: URL_SAFE_NO_PAD.encode([0xCDu8; 32]),
            allow_credential_ids_b64url: vec![cred_id.clone()],
            authenticator_attachment: AuthenticatorAttachment::Any,
            timeout_ms: None,
            tab_id: None,
        };
        let got = execute_relay_webauthn_get_with_bridge(profile.path(), &ctx, &get_req, &bridge)
            .unwrap();
        assert_eq!(got["ok"], true);
        assert_eq!(got["operation"], "get");
        assert_eq!(got["verified_origin"], "https://accounts.example.co.kr:8443");
        assert_eq!(got["verified_rp_id"], "accounts.example.co.kr");
        assert_eq!(got["credential_id_b64url"], cred_id);
        assert!(got["signature_b64url"].as_str().is_some());
        let got_obj = got.as_object().unwrap();
        assert!(!got_obj.contains_key("private_key"));
        assert!(!got_obj.contains_key("cose_key"));
    }

    #[test]
    fn execute_relay_webauthn_rejects_otr_http_spoofed_rp_public_suffix_and_bad_challenge() {
        let profile = RelayTestDir::new();
        let bridge = MockRelayBridge::new();

        let valid_challenge = URL_SAFE_NO_PAD.encode([0x33u8; 32]);
        let make_base = || RelayWebAuthnCreateRequest {
            rp_id: None,
            rp_name: None,
            challenge_b64url: valid_challenge.clone(),
            user_id_b64url: URL_SAFE_NO_PAD.encode(b"uid-1"),
            user_name: "alice".into(),
            user_display_name: None,
            exclude_credential_ids_b64url: vec![],
            require_resident_key: false,
            authenticator_attachment: AuthenticatorAttachment::Any,
            timeout_ms: None,
            tab_id: None,
        };

        // OTR rejection
        let otr_ctx = ActiveTabWebAuthnContext {
            tab_url: "https://example.com/auth".into(),
            is_private: true,
            owner_hwnd: 1,
        };
        assert!(
            execute_relay_webauthn_create_with_bridge(profile.path(), &otr_ctx, &make_base(), &bridge)
                .is_err()
        );

        // HTTP rejection
        let http_ctx = ActiveTabWebAuthnContext {
            tab_url: "http://example.com/auth".into(),
            is_private: false,
            owner_hwnd: 1,
        };
        assert!(
            execute_relay_webauthn_create_with_bridge(profile.path(), &http_ctx, &make_base(), &bridge)
                .is_err()
        );

        // Cross-domain spoofed rp_id rejection
        let normal_ctx = ActiveTabWebAuthnContext {
            tab_url: "https://shop.co.kr/login".into(),
            is_private: false,
            owner_hwnd: 1,
        };
        let mut spoofed_rp = make_base();
        spoofed_rp.rp_id = Some("evil.com".into());
        assert!(
            execute_relay_webauthn_create_with_bridge(profile.path(), &normal_ctx, &spoofed_rp, &bridge)
                .is_err()
        );

        // Public suffix `co.kr` rejection
        let mut suffix_rp = make_base();
        suffix_rp.rp_id = Some("co.kr".into());
        assert!(
            execute_relay_webauthn_create_with_bridge(profile.path(), &normal_ctx, &suffix_rp, &bridge)
                .is_err()
        );
        let suffix_get = RelayWebAuthnGetRequest {
            rp_id: Some("co.kr".into()),
            challenge_b64url: valid_challenge.clone(),
            allow_credential_ids_b64url: vec![],
            authenticator_attachment: AuthenticatorAttachment::Any,
            timeout_ms: None,
            tab_id: None,
        };
        assert!(
            execute_relay_webauthn_get_with_bridge(profile.path(), &normal_ctx, &suffix_get, &bridge)
                .is_err()
        );

        // Invalid challenge (too short decoded < 16 bytes, or invalid chars)
        let mut short_challenge = make_base();
        short_challenge.challenge_b64url = URL_SAFE_NO_PAD.encode([0x44u8; 12]); // 16 b64url chars, 12 bytes
        assert!(
            execute_relay_webauthn_create_with_bridge(
                profile.path(),
                &normal_ctx,
                &short_challenge,
                &bridge
            )
            .is_err()
        );
        let bad_char_get = RelayWebAuthnGetRequest {
            rp_id: None,
            challenge_b64url: "invalid+chars/pad===".into(),
            allow_credential_ids_b64url: vec![],
            authenticator_attachment: AuthenticatorAttachment::Any,
            timeout_ms: None,
            tab_id: None,
        };
        assert!(
            execute_relay_webauthn_get_with_bridge(
                profile.path(),
                &normal_ctx,
                &bad_char_get,
                &bridge
            )
            .is_err()
        );

        assert!(bridge.seen_make.lock().unwrap().is_empty());
        assert!(bridge.seen_get.lock().unwrap().is_empty());
    }
}
