//! Native Windows WebAuthn (`webauthn.dll`) FFI bridge for Naru Vault passkeys.
//!
//! Security invariants:
//! - Loads `webauthn.dll` exclusively from `%SystemRoot%\System32` via
//!   `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)` (never CWD/PATH fallback).
//! - Enforces `WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED` (`1`) on both
//!   `MakeCredential` and `GetAssertion`.
//! - Validates strict `https://` origin matching `rp_id` (`canonicalize_passkey_origin`),
//!   16..=128-byte base64url challenge (`[A-Za-z0-9_-]`), and constructs fixed-key-order
//!   `clientDataJSON` hashed with `"SHA-256"`.
//! - RAII output guards (`WebAuthnAttestationGuard`, `WebAuthnAssertionGuard`) invoke
//!   `WebAuthNFreeCredentialAttestation` / `WebAuthNFreeAssertion` in `Drop` BEFORE the
//!   `_lib: SystemLibrary` field drops and calls `FreeLibrary`.
//! - Never stores or extracts private keys or COSE key material; registers only the
//!   public `credential_id_b64url` via `super::passkey::register_passkey_meta`.

use super::{
    health::is_bidi_or_format_char,
    passkey::{
        canonicalize_passkey_origin, canonicalize_rp_id, register_passkey_meta,
        validate_credential_id_b64url, PasskeyMetadata, MAX_PASSKEY_ENTRIES,
    },
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use std::{ffi::c_void, fmt, path::Path, ptr};

pub const WEBAUTHN_API_VERSION_1: u32 = 1;
pub const WEBAUTHN_API_VERSION_2: u32 = 2;
pub const WEBAUTHN_API_VERSION_3: u32 = 3;
pub const WEBAUTHN_API_VERSION_4: u32 = 4;
pub const WEBAUTHN_API_VERSION_5: u32 = 5;
pub const WEBAUTHN_API_VERSION_6: u32 = 6;
pub const WEBAUTHN_API_VERSION_7: u32 = 7;
pub const WEBAUTHN_API_VERSION_8: u32 = 8;
pub const WEBAUTHN_API_VERSION_9: u32 = 9;

pub const WEBAUTHN_RP_ENTITY_INFORMATION_VERSION_1: u32 = 1;
pub const WEBAUTHN_USER_ENTITY_INFORMATION_VERSION_1: u32 = 1;
pub const WEBAUTHN_CLIENT_DATA_CURRENT_VERSION: u32 = 1;
pub const WEBAUTHN_COSE_CREDENTIAL_PARAMETER_CURRENT_VERSION: u32 = 1;
pub const WEBAUTHN_CREDENTIAL_CURRENT_VERSION: u32 = 1;
pub const WEBAUTHN_CREDENTIAL_EX_CURRENT_VERSION: u32 = 1;

pub const WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_3: u32 = 3;
pub const WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_4: u32 = 4;
pub const WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_5: u32 = 5;
pub const WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_4: u32 = 4;
pub const WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_5: u32 = 5;
pub const WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_6: u32 = 6;

pub const WEBAUTHN_AUTHENTICATOR_ATTACHMENT_ANY: u32 = 0;
pub const WEBAUTHN_AUTHENTICATOR_ATTACHMENT_PLATFORM: u32 = 1;
pub const WEBAUTHN_AUTHENTICATOR_ATTACHMENT_CROSS_PLATFORM: u32 = 2;

pub const WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED: u32 = 1;
pub const WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_NONE: u32 = 1;

pub const WEBAUTHN_COSE_ALGORITHM_ECDSA_P256_WITH_SHA256: i32 = -7;
pub const WEBAUTHN_COSE_ALGORITHM_RSASSA_PKCS1_V1_5_WITH_SHA256: i32 = -257;

pub const WEBAUTHN_HASH_ALGORITHM_SHA_256: &str = "SHA-256";
pub const WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY: &str = "public-key";

pub const WEBAUTHN_MAX_USER_ID_LENGTH: usize = 64;
pub const MIN_CHALLENGE_B64URL_BYTES: usize = 16;
pub const MAX_CHALLENGE_B64URL_BYTES: usize = 128;
pub const MAX_RP_NAME_CHARS: usize = 120;
pub const MAX_USER_NAME_CHARS: usize = 120;
pub const MAX_USER_DISPLAY_NAME_CHARS: usize = 80;
pub const MAX_CREDENTIAL_LIST_LEN: usize = 64;
pub const DEFAULT_WEBAUTHN_TIMEOUT_MS: u32 = 60_000;
pub const MIN_WEBAUTHN_TIMEOUT_MS: u32 = 10_000;
pub const MAX_WEBAUTHN_TIMEOUT_MS: u32 = 300_000;
const MAX_WEBAUTHN_OUTPUT_BLOB_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthenticatorAttachment {
    #[default]
    Any,
    Platform,
    CrossPlatform,
}

impl AuthenticatorAttachment {
    pub const fn to_win32(self) -> u32 {
        match self {
            Self::Any => WEBAUTHN_AUTHENTICATOR_ATTACHMENT_ANY,
            Self::Platform => WEBAUTHN_AUTHENTICATOR_ATTACHMENT_PLATFORM,
            Self::CrossPlatform => WEBAUTHN_AUTHENTICATOR_ATTACHMENT_CROSS_PLATFORM,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebAuthnError {
    InvalidInput(String),
    OffTheRecordForbidden,
    Unavailable,
    InvalidOwnerWindow,
    Cancelled,
    InvalidState,
    NotSupported,
    PlatformError { hresult: i32, name: Option<String> },
    Storage(String),
}

impl fmt::Display for WebAuthnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => f.write_str(msg),
            Self::OffTheRecordForbidden => {
                f.write_str("시크릿 창에서는 패스키 작업을 실행할 수 없습니다.")
            }
            Self::Unavailable => f.write_str("이 시스템에서 Windows WebAuthn(패스키)을 사용할 수 없습니다."),
            Self::InvalidOwnerWindow => f.write_str("패스키 인증 창 소유자 윈도우가 올바르지 않습니다."),
            Self::Cancelled => f.write_str("사용자가 패스키 인증을 취소했습니다."),
            Self::InvalidState => f.write_str("이미 등록된 패스키이거나 현재 상태에서 처리할 수 없습니다."),
            Self::NotSupported => f.write_str("요청한 패스키 인증 방식을 지원하지 않습니다."),
            Self::PlatformError { hresult, name } => match name {
                Some(name) => write!(f, "Windows WebAuthn 오류가 발생했습니다 ({name}, 0x{hresult:08X})."),
                None => write!(f, "Windows WebAuthn 오류가 발생했습니다 (0x{hresult:08X})."),
            },
            Self::Storage(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for WebAuthnError {}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MakeCredentialRequest {
    pub rp_id: String,
    pub rp_name: String,
    pub origin: String,
    pub challenge_b64url: String,
    pub user_id_b64url: String,
    pub user_name: String,
    pub user_display_name: String,
    #[serde(default)]
    pub exclude_credential_ids_b64url: Vec<String>,
    #[serde(default)]
    pub require_resident_key: bool,
    #[serde(default)]
    pub authenticator_attachment: AuthenticatorAttachment,
    #[serde(default)]
    pub timeout_ms: Option<u32>,
    #[serde(default)]
    pub is_off_the_record: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetAssertionRequest {
    pub rp_id: String,
    pub origin: String,
    pub challenge_b64url: String,
    #[serde(default)]
    pub allow_credential_ids_b64url: Vec<String>,
    #[serde(default)]
    pub authenticator_attachment: AuthenticatorAttachment,
    #[serde(default)]
    pub timeout_ms: Option<u32>,
    #[serde(default)]
    pub is_off_the_record: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedMakeCredential {
    pub rp_id: String,
    pub rp_name: String,
    pub origin: String,
    pub challenge_b64url: String,
    pub client_data_json: Vec<u8>,
    pub hash_alg_id: &'static str,
    pub user_id: Vec<u8>,
    pub user_name: String,
    pub user_display_name: String,
    pub exclude_credential_ids: Vec<Vec<u8>>,
    pub require_resident_key: bool,
    pub authenticator_attachment: AuthenticatorAttachment,
    pub user_verification_requirement: u32,
    pub timeout_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedGetAssertion {
    pub rp_id: String,
    pub origin: String,
    pub challenge_b64url: String,
    pub client_data_json: Vec<u8>,
    pub hash_alg_id: &'static str,
    pub allow_credential_ids: Vec<Vec<u8>>,
    pub authenticator_attachment: AuthenticatorAttachment,
    pub user_verification_requirement: u32,
    pub timeout_ms: u32,
}

/// Public registration response. Never contains private key or COSE key material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct MakeCredentialResult {
    pub rp_id: String,
    pub origin: String,
    pub credential_id_b64url: String,
    pub client_data_json_b64url: String,
    pub attestation_object_b64url: String,
    pub authenticator_data_b64url: String,
    pub format_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resident_key: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_transport: Option<u32>,
}

/// Public assertion response. Never contains private key material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct GetAssertionResult {
    pub rp_id: String,
    pub origin: String,
    pub credential_id_b64url: String,
    pub client_data_json_b64url: String,
    pub authenticator_data_b64url: String,
    pub signature_b64url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_handle_b64url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_transport: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientDataType {
    Create,
    Get,
}

impl ClientDataType {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Create => "webauthn.create",
            Self::Get => "webauthn.get",
        }
    }
}

pub trait WebAuthnBridge: Send + Sync {
    fn is_available(&self) -> bool;
    fn api_version(&self) -> u32;
    fn make_credential(
        &self,
        owner_hwnd: isize,
        input: &PreparedMakeCredential,
    ) -> Result<MakeCredentialResult, WebAuthnError>;
    fn get_assertion(
        &self,
        owner_hwnd: isize,
        input: &PreparedGetAssertion,
    ) -> Result<GetAssertionResult, WebAuthnError>;
}

pub struct WindowsWebAuthnBridge;

impl WebAuthnBridge for WindowsWebAuthnBridge {
    fn is_available(&self) -> bool {
        #[cfg(windows)]
        {
            win32::is_platform_authenticator_available()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    fn api_version(&self) -> u32 {
        #[cfg(windows)]
        {
            win32::query_api_version()
        }
        #[cfg(not(windows))]
        {
            0
        }
    }

    fn make_credential(
        &self,
        owner_hwnd: isize,
        input: &PreparedMakeCredential,
    ) -> Result<MakeCredentialResult, WebAuthnError> {
        #[cfg(windows)]
        {
            win32::authenticator_make_credential(owner_hwnd, input)
        }
        #[cfg(not(windows))]
        {
            let _ = (owner_hwnd, input);
            Err(WebAuthnError::Unavailable)
        }
    }

    fn get_assertion(
        &self,
        owner_hwnd: isize,
        input: &PreparedGetAssertion,
    ) -> Result<GetAssertionResult, WebAuthnError> {
        #[cfg(windows)]
        {
            win32::authenticator_get_assertion(owner_hwnd, input)
        }
        #[cfg(not(windows))]
        {
            let _ = (owner_hwnd, input);
            Err(WebAuthnError::Unavailable)
        }
    }
}

pub fn validate_challenge_b64url(raw: &str) -> Result<String, WebAuthnError> {
    if raw.len() < MIN_CHALLENGE_B64URL_BYTES || raw.len() > MAX_CHALLENGE_B64URL_BYTES {
        return Err(WebAuthnError::InvalidInput(
            "WebAuthn challenge 길이는 16~128바이트여야 합니다.".into(),
        ));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(WebAuthnError::InvalidInput(
            "WebAuthn challenge는 base64url([A-Za-z0-9_-]) 문자만 허용됩니다.".into(),
        ));
    }
    Ok(raw.to_owned())
}

fn sanitize_bounded_label(
    raw: &str,
    max_chars: usize,
    field_label: &str,
) -> Result<String, WebAuthnError> {
    if raw
        .chars()
        .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return Err(WebAuthnError::InvalidInput(format!(
            "{field_label}에 허용되지 않은 제어 문자나 서식 문자가 있습니다."
        )));
    }
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    if count == 0 || count > max_chars {
        return Err(WebAuthnError::InvalidInput(format!(
            "{field_label}은(는) 1~{max_chars}자로 입력해 주세요."
        )));
    }
    Ok(trimmed.to_owned())
}

fn decode_credential_id_list(raw_ids: &[String]) -> Result<Vec<Vec<u8>>, WebAuthnError> {
    if raw_ids.len() > MAX_CREDENTIAL_LIST_LEN {
        return Err(WebAuthnError::InvalidInput(format!(
            "자격 증명 목록은 최대 {MAX_CREDENTIAL_LIST_LEN}개까지 허용됩니다."
        )));
    }
    let mut out = Vec::with_capacity(raw_ids.len());
    for raw in raw_ids {
        let clean = validate_credential_id_b64url(raw).map_err(WebAuthnError::InvalidInput)?;
        let bytes = URL_SAFE_NO_PAD.decode(&clean).map_err(|_| {
            WebAuthnError::InvalidInput("자격 증명 ID가 올바른 base64url 형식이 아닙니다.".into())
        })?;
        if bytes.is_empty() {
            return Err(WebAuthnError::InvalidInput(
                "자격 증명 ID 디코드 결과가 비어 있습니다.".into(),
            ));
        }
        out.push(bytes);
    }
    Ok(out)
}

fn decode_user_id_b64url(raw: &str) -> Result<Vec<u8>, WebAuthnError> {
    if raw.is_empty()
        || raw.len() > 128
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(WebAuthnError::InvalidInput(
            "user_id_b64url은 비어 있지 않은 base64url([A-Za-z0-9_-]) 문자열이어야 합니다."
                .into(),
        ));
    }
    let bytes = URL_SAFE_NO_PAD.decode(raw).map_err(|_| {
        WebAuthnError::InvalidInput("user_id_b64url 디코드에 실패했습니다.".into())
    })?;
    if bytes.is_empty() || bytes.len() > WEBAUTHN_MAX_USER_ID_LENGTH {
        return Err(WebAuthnError::InvalidInput(
            "WebAuthn 사용자 ID 길이는 1~64바이트여야 합니다.".into(),
        ));
    }
    Ok(bytes)
}

fn clamp_timeout_ms(raw: Option<u32>) -> u32 {
    raw.unwrap_or(DEFAULT_WEBAUTHN_TIMEOUT_MS)
        .clamp(MIN_WEBAUTHN_TIMEOUT_MS, MAX_WEBAUTHN_TIMEOUT_MS)
}

/// Builds canonical WebAuthn `clientDataJSON` with deterministic key ordering:
/// `{"type":"webauthn.create"|"webauthn.get","challenge":"...","origin":"...","crossOrigin":false}`.
pub fn build_client_data_json(
    kind: ClientDataType,
    canonical_origin: &str,
    challenge_b64url: &str,
) -> Result<String, WebAuthnError> {
    if canonical_origin
        .chars()
        .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
        || !canonical_origin.starts_with("https://")
    {
        return Err(WebAuthnError::InvalidInput(
            "clientDataJSON 오리진이 올바른 HTTPS 형식이 아닙니다.".into(),
        ));
    }
    let challenge = validate_challenge_b64url(challenge_b64url)?;
    let origin_json = serde_json::to_string(canonical_origin).map_err(|_| {
        WebAuthnError::InvalidInput("clientDataJSON 오리진 직렬화에 실패했습니다.".into())
    })?;
    Ok(format!(
        r#"{{"type":"{}","challenge":"{}","origin":{},"crossOrigin":false}}"#,
        kind.as_str(),
        challenge,
        origin_json
    ))
}

pub fn prepare_make_credential(
    req: &MakeCredentialRequest,
) -> Result<PreparedMakeCredential, WebAuthnError> {
    if req.is_off_the_record {
        return Err(WebAuthnError::OffTheRecordForbidden);
    }
    let rp_id = canonicalize_rp_id(&req.rp_id).map_err(WebAuthnError::InvalidInput)?;
    let origin =
        canonicalize_passkey_origin(&req.origin, &rp_id).map_err(WebAuthnError::InvalidInput)?;
    let rp_name = sanitize_bounded_label(&req.rp_name, MAX_RP_NAME_CHARS, "RP 이름")?;
    let challenge_b64url = validate_challenge_b64url(&req.challenge_b64url)?;
    let user_id = decode_user_id_b64url(&req.user_id_b64url)?;
    let user_name = sanitize_bounded_label(&req.user_name, MAX_USER_NAME_CHARS, "사용자 계정명")?;
    let user_display_name = sanitize_bounded_label(
        &req.user_display_name,
        MAX_USER_DISPLAY_NAME_CHARS,
        "사용자 표시 이름",
    )?;
    let exclude_credential_ids = decode_credential_id_list(&req.exclude_credential_ids_b64url)?;
    let client_data_json =
        build_client_data_json(ClientDataType::Create, &origin, &challenge_b64url)?.into_bytes();

    Ok(PreparedMakeCredential {
        rp_id,
        rp_name,
        origin,
        challenge_b64url,
        client_data_json,
        hash_alg_id: WEBAUTHN_HASH_ALGORITHM_SHA_256,
        user_id,
        user_name,
        user_display_name,
        exclude_credential_ids,
        require_resident_key: req.require_resident_key,
        authenticator_attachment: req.authenticator_attachment,
        user_verification_requirement: WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED,
        timeout_ms: clamp_timeout_ms(req.timeout_ms),
    })
}

pub fn prepare_get_assertion(
    req: &GetAssertionRequest,
) -> Result<PreparedGetAssertion, WebAuthnError> {
    if req.is_off_the_record {
        return Err(WebAuthnError::OffTheRecordForbidden);
    }
    let rp_id = canonicalize_rp_id(&req.rp_id).map_err(WebAuthnError::InvalidInput)?;
    let origin =
        canonicalize_passkey_origin(&req.origin, &rp_id).map_err(WebAuthnError::InvalidInput)?;
    let challenge_b64url = validate_challenge_b64url(&req.challenge_b64url)?;
    let allow_credential_ids = decode_credential_id_list(&req.allow_credential_ids_b64url)?;
    let client_data_json =
        build_client_data_json(ClientDataType::Get, &origin, &challenge_b64url)?.into_bytes();

    Ok(PreparedGetAssertion {
        rp_id,
        origin,
        challenge_b64url,
        client_data_json,
        hash_alg_id: WEBAUTHN_HASH_ALGORITHM_SHA_256,
        allow_credential_ids,
        authenticator_attachment: req.authenticator_attachment,
        user_verification_requirement: WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED,
        timeout_ms: clamp_timeout_ms(req.timeout_ms),
    })
}

pub fn make_credential_with_bridge(
    bridge: &dyn WebAuthnBridge,
    owner_hwnd: isize,
    req: &MakeCredentialRequest,
) -> Result<MakeCredentialResult, WebAuthnError> {
    let prepared = prepare_make_credential(req)?;
    bridge.make_credential(owner_hwnd, &prepared)
}

pub fn get_assertion_with_bridge(
    bridge: &dyn WebAuthnBridge,
    owner_hwnd: isize,
    req: &GetAssertionRequest,
) -> Result<GetAssertionResult, WebAuthnError> {
    let prepared = prepare_get_assertion(req)?;
    bridge.get_assertion(owner_hwnd, &prepared)
}

/// Validates and executes `MakeCredential` through `bridge`, then persists ONLY the non-secret
/// `credential_id_b64url` metadata into `<profile_dir>/naru/vault_passkeys.json` via
/// `passkey::register_passkey_meta`.
pub fn make_credential_and_register_meta(
    profile_dir: &Path,
    owner_hwnd: isize,
    bridge: &dyn WebAuthnBridge,
    req: &MakeCredentialRequest,
    now_unix: u64,
) -> Result<(MakeCredentialResult, PasskeyMetadata), WebAuthnError> {
    let prepared = prepare_make_credential(req)?;
    let existing = super::passkey::load_passkeys(profile_dir).map_err(WebAuthnError::Storage)?;
    if existing.entries.len() >= MAX_PASSKEY_ENTRIES {
        return Err(WebAuthnError::Storage(
            "패스키 메타데이터 최대 저장 개수(256개)에 도달했습니다.".into(),
        ));
    }

    let result = bridge.make_credential(owner_hwnd, &prepared)?;
    let _ = validate_credential_id_b64url(&result.credential_id_b64url)
        .map_err(WebAuthnError::InvalidInput)?;

    let (meta, _) = register_passkey_meta(
        profile_dir,
        &prepared.rp_id,
        &prepared.origin,
        &result.credential_id_b64url,
        &prepared.user_display_name,
        now_unix,
    )
    .map_err(WebAuthnError::Storage)?;
    Ok((result, meta))
}

/// C ABI layouts matching Windows SDK `webauthn.h` (verified against 10.0.26100.0).
#[allow(dead_code)]
pub(crate) mod abi {
    use super::*;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Guid {
        pub data1: u32,
        pub data2: u16,
        pub data3: u16,
        pub data4: [u8; 8],
    }

    #[repr(C)]
    pub struct WebAuthnRpEntityInformation {
        pub dw_version: u32,
        pub pwsz_id: *const u16,
        pub pwsz_name: *const u16,
        pub pwsz_icon: *const u16,
    }

    #[repr(C)]
    pub struct WebAuthnUserEntityInformation {
        pub dw_version: u32,
        pub cb_id: u32,
        pub pb_id: *mut u8,
        pub pwsz_name: *const u16,
        pub pwsz_icon: *const u16,
        pub pwsz_display_name: *const u16,
    }

    #[repr(C)]
    pub struct WebAuthnClientData {
        pub dw_version: u32,
        pub cb_client_data_json: u32,
        pub pb_client_data_json: *mut u8,
        pub pwsz_hash_alg_id: *const u16,
    }

    #[repr(C)]
    pub struct WebAuthnCoseCredentialParameter {
        pub dw_version: u32,
        pub pwsz_credential_type: *const u16,
        pub l_alg: i32,
    }

    #[repr(C)]
    pub struct WebAuthnCoseCredentialParameters {
        pub c_credential_parameters: u32,
        pub p_credential_parameters: *mut WebAuthnCoseCredentialParameter,
    }

    #[repr(C)]
    pub struct WebAuthnCredential {
        pub dw_version: u32,
        pub cb_id: u32,
        pub pb_id: *mut u8,
        pub pwsz_credential_type: *const u16,
    }

    #[repr(C)]
    pub struct WebAuthnCredentials {
        pub c_credentials: u32,
        pub p_credentials: *mut WebAuthnCredential,
    }

    #[repr(C)]
    pub struct WebAuthnCredentialEx {
        pub dw_version: u32,
        pub cb_id: u32,
        pub pb_id: *mut u8,
        pub pwsz_credential_type: *const u16,
        pub dw_transports: u32,
    }

    #[repr(C)]
    pub struct WebAuthnCredentialList {
        pub c_credentials: u32,
        pub pp_credentials: *mut *mut WebAuthnCredentialEx,
    }

    #[repr(C)]
    pub struct WebAuthnExtension {
        pub pwsz_extension_identifier: *const u16,
        pub cb_extension: u32,
        pub pv_extension: *mut c_void,
    }

    #[repr(C)]
    pub struct WebAuthnExtensions {
        pub c_extensions: u32,
        pub p_extensions: *mut WebAuthnExtension,
    }

    #[repr(C)]
    pub struct WebAuthnAuthenticatorMakeCredentialOptions {
        pub dw_version: u32,
        pub dw_timeout_milliseconds: u32,
        pub credential_list: WebAuthnCredentials,
        pub extensions: WebAuthnExtensions,
        pub dw_authenticator_attachment: u32,
        pub b_require_resident_key: i32,
        pub dw_user_verification_requirement: u32,
        pub dw_attestation_conveyance_preference: u32,
        pub dw_flags: u32,
        // v2
        pub p_cancellation_id: *mut Guid,
        // v3
        pub p_exclude_credential_list: *mut WebAuthnCredentialList,
        // v4
        pub dw_enterprise_attestation: u32,
        pub dw_large_blob_support: u32,
        pub b_prefer_resident_key: i32,
        // v5
        pub b_browser_in_private_mode: i32,
        // v6
        pub b_enable_prf: i32,
        // v7
        pub p_linked_device: *const c_void,
        pub cb_json_ext: u32,
        pub pb_json_ext: *mut u8,
        // v8
        pub p_prf_global_eval: *mut c_void,
        pub c_credential_hints: u32,
        pub ppwsz_credential_hints: *mut *const u16,
        pub b_third_party_payment: i32,
        // v9
        pub pwsz_remote_web_origin: *const u16,
        pub cb_public_key_credential_creation_options_json: u32,
        pub pb_public_key_credential_creation_options_json: *mut u8,
        pub cb_authenticator_id: u32,
        pub pb_authenticator_id: *mut u8,
    }

    #[repr(C)]
    pub struct WebAuthnAuthenticatorGetAssertionOptions {
        pub dw_version: u32,
        pub dw_timeout_milliseconds: u32,
        pub credential_list: WebAuthnCredentials,
        pub extensions: WebAuthnExtensions,
        pub dw_authenticator_attachment: u32,
        pub dw_user_verification_requirement: u32,
        pub dw_flags: u32,
        // v2
        pub pwsz_u2f_app_id: *const u16,
        pub pb_u2f_app_id: *mut i32,
        // v3
        pub p_cancellation_id: *mut Guid,
        // v4
        pub p_allow_credential_list: *mut WebAuthnCredentialList,
        // v5
        pub dw_cred_large_blob_operation: u32,
        pub cb_cred_large_blob: u32,
        pub pb_cred_large_blob: *mut u8,
        // v6
        pub p_hmac_secret_salt_values: *mut c_void,
        pub b_browser_in_private_mode: i32,
        // v7
        pub p_linked_device: *const c_void,
        pub b_auto_fill: i32,
        pub cb_json_ext: u32,
        pub pb_json_ext: *mut u8,
        // v8
        pub c_credential_hints: u32,
        pub ppwsz_credential_hints: *mut *const u16,
        // v9
        pub pwsz_remote_web_origin: *const u16,
        pub cb_public_key_credential_request_options_json: u32,
        pub pb_public_key_credential_request_options_json: *mut u8,
        pub cb_authenticator_id: u32,
        pub pb_authenticator_id: *mut u8,
    }

    #[repr(C)]
    pub struct WebAuthnCredentialAttestation {
        pub dw_version: u32,
        pub pwsz_format_type: *const u16,
        pub cb_authenticator_data: u32,
        pub pb_authenticator_data: *mut u8,
        pub cb_attestation: u32,
        pub pb_attestation: *mut u8,
        pub dw_attestation_decode_type: u32,
        pub pv_attestation_decode: *mut c_void,
        pub cb_attestation_object: u32,
        pub pb_attestation_object: *mut u8,
        pub cb_credential_id: u32,
        pub pb_credential_id: *mut u8,
        // v2
        pub extensions: WebAuthnExtensions,
        // v3
        pub dw_used_transport: u32,
        // v4
        pub b_ep_att: i32,
        pub b_large_blob_supported: i32,
        pub b_resident_key: i32,
        // v5
        pub b_prf_enabled: i32,
        // v6
        pub cb_unsigned_extension_outputs: u32,
        pub pb_unsigned_extension_outputs: *mut u8,
        // v7
        pub p_hmac_secret: *mut c_void,
        pub b_third_party_payment: i32,
        // v8
        pub dw_transports: u32,
        pub cb_client_data_json: u32,
        pub pb_client_data_json: *mut u8,
        pub cb_registration_response_json: u32,
        pub pb_registration_response_json: *mut u8,
    }

    #[repr(C)]
    pub struct WebAuthnAssertion {
        pub dw_version: u32,
        pub cb_authenticator_data: u32,
        pub pb_authenticator_data: *mut u8,
        pub cb_signature: u32,
        pub pb_signature: *mut u8,
        pub credential: WebAuthnCredential,
        pub cb_user_id: u32,
        pub pb_user_id: *mut u8,
        // v2
        pub extensions: WebAuthnExtensions,
        pub cb_cred_large_blob: u32,
        pub pb_cred_large_blob: *mut u8,
        pub dw_cred_large_blob_status: u32,
        // v3
        pub p_hmac_secret: *mut c_void,
        // v4
        pub dw_used_transport: u32,
        // v5
        pub cb_unsigned_extension_outputs: u32,
        pub pb_unsigned_extension_outputs: *mut u8,
        // v6
        pub cb_client_data_json: u32,
        pub pb_client_data_json: *mut u8,
        pub cb_authentication_response_json: u32,
        pub pb_authentication_response_json: *mut u8,
    }
}

#[cfg(windows)]
mod win32 {
    use super::abi::*;
    use super::*;
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow},
    };

    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
    const S_OK: i32 = 0;
    const HR_ERROR_CANCELLED: i32 = 0x8007_04C7u32 as i32;
    const HR_ERROR_NOT_SUPPORTED: i32 = 0x8007_0032u32 as i32;
    const HR_ERROR_TIMEOUT: i32 = 0x8007_05B4u32 as i32;
    const NTE_EXISTS: i32 = 0x8009_000Fu32 as i32;
    const NTE_NOT_SUPPORTED: i32 = 0x8009_0029u32 as i32;
    const NTE_DEVICE_NOT_FOUND: i32 = 0x8009_0035u32 as i32;
    const NTE_USER_CANCELLED: i32 = 0x8009_0036u32 as i32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(
            lp_lib_file_name: *const u16,
            h_file: *mut c_void,
            dw_flags: u32,
        ) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
        fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
    }

    struct SystemLibrary(*mut c_void);

    impl SystemLibrary {
        fn load_system32(dll_name: &str) -> Option<Self> {
            let wide: Vec<u16> = dll_name.encode_utf16().chain(Some(0)).collect();
            let handle =
                unsafe { LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
            if handle.is_null() {
                None
            } else {
                Some(Self(handle))
            }
        }

        fn proc_addr(&self, name_nul_terminated: &'static [u8]) -> Option<*mut c_void> {
            let ptr = unsafe { GetProcAddress(self.0, name_nul_terminated.as_ptr()) };
            if ptr.is_null() {
                None
            } else {
                Some(ptr)
            }
        }
    }

    impl Drop for SystemLibrary {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = FreeLibrary(self.0);
                }
                self.0 = ptr::null_mut();
            }
        }
    }

    /// FFI lifetime invariant: `free_fn(ptr)` runs inside `Drop::drop` BEFORE `_lib` drops
    /// and invokes `FreeLibrary`.
    struct WebAuthnAttestationGuard {
        ptr: *mut WebAuthnCredentialAttestation,
        free_fn: unsafe extern "system" fn(*mut WebAuthnCredentialAttestation),
        _lib: SystemLibrary,
    }

    impl Drop for WebAuthnAttestationGuard {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                unsafe { (self.free_fn)(self.ptr) };
                self.ptr = ptr::null_mut();
            }
        }
    }

    /// FFI lifetime invariant: `free_fn(ptr)` runs inside `Drop::drop` BEFORE `_lib` drops
    /// and invokes `FreeLibrary`.
    struct WebAuthnAssertionGuard {
        ptr: *mut WebAuthnAssertion,
        free_fn: unsafe extern "system" fn(*mut WebAuthnAssertion),
        _lib: SystemLibrary,
    }

    impl Drop for WebAuthnAssertionGuard {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                unsafe { (self.free_fn)(self.ptr) };
                self.ptr = ptr::null_mut();
            }
        }
    }

    fn wide_nul(text: &str) -> Vec<u16> {
        text.encode_utf16()
            .filter(|&u| u != 0)
            .chain(Some(0))
            .collect()
    }

    fn validate_owner_hwnd(owner_hwnd: isize) -> Result<*mut c_void, WebAuthnError> {
        if owner_hwnd == 0 {
            return Err(WebAuthnError::InvalidOwnerWindow);
        }
        let hwnd = HWND(owner_hwnd as *mut c_void);
        let mut pid: u32 = 0;
        let is_valid = unsafe { IsWindow(Some(hwnd)).as_bool() }
            && unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) } != 0
            && pid == std::process::id();
        if !is_valid {
            return Err(WebAuthnError::InvalidOwnerWindow);
        }
        Ok(hwnd.0)
    }

    unsafe fn copy_bounded_slice(
        ptr_bytes: *const u8,
        len: u32,
        min_len: usize,
        max_len: usize,
    ) -> Result<Vec<u8>, WebAuthnError> {
        let count = len as usize;
        if count < min_len || count > max_len {
            return Err(WebAuthnError::PlatformError {
                hresult: -1,
                name: Some("InvalidOutputLength".into()),
            });
        }
        if count > 0 && ptr_bytes.is_null() {
            return Err(WebAuthnError::PlatformError {
                hresult: -1,
                name: Some("NullOutputBuffer".into()),
            });
        }
        if count == 0 {
            return Ok(Vec::new());
        }
        Ok(unsafe { std::slice::from_raw_parts(ptr_bytes, count) }.to_vec())
    }

    unsafe fn read_wide_string_bounded(ptr_w: *const u16, max_units: usize) -> String {
        if ptr_w.is_null() {
            return String::new();
        }
        let mut units = Vec::new();
        for idx in 0..max_units {
            let unit = unsafe { *ptr_w.add(idx) };
            if unit == 0 {
                break;
            }
            units.push(unit);
        }
        String::from_utf16_lossy(&units)
    }

    fn api_version_from_lib(lib: &SystemLibrary) -> u32 {
        let Some(sym) = lib.proc_addr(b"WebAuthNGetApiVersionNumber\0") else {
            return WEBAUTHN_API_VERSION_1;
        };
        type VersionFn = unsafe extern "system" fn() -> u32;
        let version_fn: VersionFn = unsafe { std::mem::transmute(sym) };
        unsafe { version_fn() }.max(WEBAUTHN_API_VERSION_1)
    }

    fn map_hresult_error(lib: &SystemLibrary, hr: i32) -> WebAuthnError {
        if hr == HR_ERROR_CANCELLED || hr == NTE_USER_CANCELLED || hr == HR_ERROR_TIMEOUT {
            return WebAuthnError::Cancelled;
        }
        if hr == NTE_EXISTS {
            return WebAuthnError::InvalidState;
        }
        if hr == HR_ERROR_NOT_SUPPORTED || hr == NTE_NOT_SUPPORTED || hr == NTE_DEVICE_NOT_FOUND {
            return WebAuthnError::NotSupported;
        }
        let name = lib
            .proc_addr(b"WebAuthNGetErrorName\0")
            .map(|sym| {
                type ErrNameFn = unsafe extern "system" fn(i32) -> *const u16;
                let err_fn: ErrNameFn = unsafe { std::mem::transmute(sym) };
                let p = unsafe { err_fn(hr) };
                unsafe { read_wide_string_bounded(p, 128) }
            })
            .filter(|s| !s.is_empty());
        WebAuthnError::PlatformError { hresult: hr, name }
    }

    pub(super) fn query_api_version() -> u32 {
        let Some(lib) = SystemLibrary::load_system32("webauthn.dll") else {
            return 0;
        };
        api_version_from_lib(&lib)
    }

    pub(super) fn is_platform_authenticator_available() -> bool {
        let Some(lib) = SystemLibrary::load_system32("webauthn.dll") else {
            return false;
        };
        let Some(sym) = lib.proc_addr(b"WebAuthNIsUserVerifyingPlatformAuthenticatorAvailable\0")
        else {
            return false;
        };
        type CheckFn = unsafe extern "system" fn(*mut i32) -> i32;
        let check: CheckFn = unsafe { std::mem::transmute(sym) };
        let mut available: i32 = 0;
        let hr = unsafe { check(&mut available) };
        hr == S_OK && available != 0
    }

    pub(super) fn authenticator_make_credential(
        owner_hwnd: isize,
        input: &PreparedMakeCredential,
    ) -> Result<MakeCredentialResult, WebAuthnError> {
        let hwnd = validate_owner_hwnd(owner_hwnd)?;
        let lib = SystemLibrary::load_system32("webauthn.dll").ok_or(WebAuthnError::Unavailable)?;
        let make_sym = lib
            .proc_addr(b"WebAuthNAuthenticatorMakeCredential\0")
            .ok_or(WebAuthnError::Unavailable)?;
        let free_sym = lib
            .proc_addr(b"WebAuthNFreeCredentialAttestation\0")
            .ok_or(WebAuthnError::Unavailable)?;

        type MakeFn = unsafe extern "system" fn(
            *mut c_void,
            *const WebAuthnRpEntityInformation,
            *const WebAuthnUserEntityInformation,
            *const WebAuthnCoseCredentialParameters,
            *const WebAuthnClientData,
            *const WebAuthnAuthenticatorMakeCredentialOptions,
            *mut *mut WebAuthnCredentialAttestation,
        ) -> i32;
        type FreeFn = unsafe extern "system" fn(*mut WebAuthnCredentialAttestation);

        let make_fn: MakeFn = unsafe { std::mem::transmute(make_sym) };
        let free_fn: FreeFn = unsafe { std::mem::transmute(free_sym) };
        let api_ver = api_version_from_lib(&lib);

        let rp_id_w = wide_nul(&input.rp_id);
        let rp_name_w = wide_nul(&input.rp_name);
        let rp_info = WebAuthnRpEntityInformation {
            dw_version: WEBAUTHN_RP_ENTITY_INFORMATION_VERSION_1,
            pwsz_id: rp_id_w.as_ptr(),
            pwsz_name: rp_name_w.as_ptr(),
            pwsz_icon: ptr::null(),
        };

        let mut user_id = input.user_id.clone();
        let user_name_w = wide_nul(&input.user_name);
        let user_display_w = wide_nul(&input.user_display_name);
        let user_info = WebAuthnUserEntityInformation {
            dw_version: WEBAUTHN_USER_ENTITY_INFORMATION_VERSION_1,
            cb_id: u32::try_from(user_id.len())
                .map_err(|_| WebAuthnError::InvalidInput("user_id 크기 오류".into()))?,
            pb_id: user_id.as_mut_ptr(),
            pwsz_name: user_name_w.as_ptr(),
            pwsz_icon: ptr::null(),
            pwsz_display_name: user_display_w.as_ptr(),
        };

        let cred_type_w = wide_nul(WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY);
        let mut cose_params_arr = [
            WebAuthnCoseCredentialParameter {
                dw_version: WEBAUTHN_COSE_CREDENTIAL_PARAMETER_CURRENT_VERSION,
                pwsz_credential_type: cred_type_w.as_ptr(),
                l_alg: WEBAUTHN_COSE_ALGORITHM_ECDSA_P256_WITH_SHA256,
            },
            WebAuthnCoseCredentialParameter {
                dw_version: WEBAUTHN_COSE_CREDENTIAL_PARAMETER_CURRENT_VERSION,
                pwsz_credential_type: cred_type_w.as_ptr(),
                l_alg: WEBAUTHN_COSE_ALGORITHM_RSASSA_PKCS1_V1_5_WITH_SHA256,
            },
        ];
        let cose_params = WebAuthnCoseCredentialParameters {
            c_credential_parameters: cose_params_arr.len() as u32,
            p_credential_parameters: cose_params_arr.as_mut_ptr(),
        };

        let mut client_data_bytes = input.client_data_json.clone();
        let hash_alg_w = wide_nul(input.hash_alg_id);
        let client_data = WebAuthnClientData {
            dw_version: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
            cb_client_data_json: u32::try_from(client_data_bytes.len())
                .map_err(|_| WebAuthnError::InvalidInput("clientDataJSON 크기 오류".into()))?,
            pb_client_data_json: client_data_bytes.as_mut_ptr(),
            pwsz_hash_alg_id: hash_alg_w.as_ptr(),
        };

        let mut excl_bytes = input.exclude_credential_ids.clone();
        let mut excl_structs: Vec<WebAuthnCredentialEx> = excl_bytes
            .iter_mut()
            .map(|id| WebAuthnCredentialEx {
                dw_version: WEBAUTHN_CREDENTIAL_EX_CURRENT_VERSION,
                cb_id: id.len() as u32,
                pb_id: id.as_mut_ptr(),
                pwsz_credential_type: cred_type_w.as_ptr(),
                dw_transports: 0,
            })
            .collect();
        let mut excl_ptrs: Vec<*mut WebAuthnCredentialEx> = excl_structs
            .iter_mut()
            .map(|item| item as *mut WebAuthnCredentialEx)
            .collect();
        let mut excl_list = WebAuthnCredentialList {
            c_credentials: excl_ptrs.len() as u32,
            pp_credentials: if excl_ptrs.is_empty() {
                ptr::null_mut()
            } else {
                excl_ptrs.as_mut_ptr()
            },
        };

        let options_version = if api_ver >= WEBAUTHN_API_VERSION_4 {
            WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_5
        } else if api_ver >= WEBAUTHN_API_VERSION_3 {
            WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_4
        } else {
            WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_3
        };
        let options = WebAuthnAuthenticatorMakeCredentialOptions {
            dw_version: options_version,
            dw_timeout_milliseconds: input.timeout_ms,
            credential_list: WebAuthnCredentials {
                c_credentials: 0,
                p_credentials: ptr::null_mut(),
            },
            extensions: WebAuthnExtensions {
                c_extensions: 0,
                p_extensions: ptr::null_mut(),
            },
            dw_authenticator_attachment: input.authenticator_attachment.to_win32(),
            b_require_resident_key: i32::from(input.require_resident_key),
            dw_user_verification_requirement: WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED,
            dw_attestation_conveyance_preference: WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_NONE,
            dw_flags: 0,
            p_cancellation_id: ptr::null_mut(),
            p_exclude_credential_list: if excl_ptrs.is_empty() {
                ptr::null_mut()
            } else {
                &mut excl_list
            },
            dw_enterprise_attestation: 0,
            dw_large_blob_support: 0,
            b_prefer_resident_key: i32::from(input.require_resident_key),
            b_browser_in_private_mode: 0,
            b_enable_prf: 0,
            p_linked_device: ptr::null(),
            cb_json_ext: 0,
            pb_json_ext: ptr::null_mut(),
            p_prf_global_eval: ptr::null_mut(),
            c_credential_hints: 0,
            ppwsz_credential_hints: ptr::null_mut(),
            b_third_party_payment: 0,
            pwsz_remote_web_origin: ptr::null(),
            cb_public_key_credential_creation_options_json: 0,
            pb_public_key_credential_creation_options_json: ptr::null_mut(),
            cb_authenticator_id: 0,
            pb_authenticator_id: ptr::null_mut(),
        };

        let mut attestation_ptr: *mut WebAuthnCredentialAttestation = ptr::null_mut();
        let hr = unsafe {
            make_fn(
                hwnd,
                &rp_info,
                &user_info,
                &cose_params,
                &client_data,
                &options,
                &mut attestation_ptr,
            )
        };
        let guard = WebAuthnAttestationGuard {
            ptr: attestation_ptr,
            free_fn,
            _lib: lib,
        };
        if hr != S_OK {
            return Err(map_hresult_error(&guard._lib, hr));
        }
        if guard.ptr.is_null() {
            return Err(WebAuthnError::PlatformError {
                hresult: hr,
                name: Some("NullAttestation".into()),
            });
        }

        // Read version before accessing version-gated output fields to avoid OOB reads on older Windows builds.
        let out_ver = unsafe { ptr::addr_of!((*guard.ptr).dw_version).read() };
        let cred_id = unsafe {
            copy_bounded_slice(
                ptr::addr_of!((*guard.ptr).pb_credential_id).read(),
                ptr::addr_of!((*guard.ptr).cb_credential_id).read(),
                1,
                1024,
            )?
        };
        let auth_data = unsafe {
            copy_bounded_slice(
                ptr::addr_of!((*guard.ptr).pb_authenticator_data).read(),
                ptr::addr_of!((*guard.ptr).cb_authenticator_data).read(),
                1,
                MAX_WEBAUTHN_OUTPUT_BLOB_BYTES,
            )?
        };
        let att_obj = unsafe {
            copy_bounded_slice(
                ptr::addr_of!((*guard.ptr).pb_attestation_object).read(),
                ptr::addr_of!((*guard.ptr).cb_attestation_object).read(),
                1,
                MAX_WEBAUTHN_OUTPUT_BLOB_BYTES,
            )?
        };
        let format_type = unsafe {
            let p_fmt = ptr::addr_of!((*guard.ptr).pwsz_format_type).read();
            read_wide_string_bounded(p_fmt, 64)
        };
        let used_transport = if out_ver >= 3 {
            Some(unsafe { ptr::addr_of!((*guard.ptr).dw_used_transport).read() })
        } else {
            None
        };
        let resident_key = if out_ver >= 4 {
            Some(unsafe { ptr::addr_of!((*guard.ptr).b_resident_key).read() != 0 })
        } else {
            None
        };
        drop(guard);

        Ok(MakeCredentialResult {
            rp_id: input.rp_id.clone(),
            origin: input.origin.clone(),
            credential_id_b64url: URL_SAFE_NO_PAD.encode(&cred_id),
            client_data_json_b64url: URL_SAFE_NO_PAD.encode(&input.client_data_json),
            attestation_object_b64url: URL_SAFE_NO_PAD.encode(&att_obj),
            authenticator_data_b64url: URL_SAFE_NO_PAD.encode(&auth_data),
            format_type,
            resident_key,
            used_transport,
        })
    }

    pub(super) fn authenticator_get_assertion(
        owner_hwnd: isize,
        input: &PreparedGetAssertion,
    ) -> Result<GetAssertionResult, WebAuthnError> {
        let hwnd = validate_owner_hwnd(owner_hwnd)?;
        let lib = SystemLibrary::load_system32("webauthn.dll").ok_or(WebAuthnError::Unavailable)?;
        let get_sym = lib
            .proc_addr(b"WebAuthNAuthenticatorGetAssertion\0")
            .ok_or(WebAuthnError::Unavailable)?;
        let free_sym = lib
            .proc_addr(b"WebAuthNFreeAssertion\0")
            .ok_or(WebAuthnError::Unavailable)?;

        type GetFn = unsafe extern "system" fn(
            *mut c_void,
            *const u16,
            *const WebAuthnClientData,
            *const WebAuthnAuthenticatorGetAssertionOptions,
            *mut *mut WebAuthnAssertion,
        ) -> i32;
        type FreeFn = unsafe extern "system" fn(*mut WebAuthnAssertion);

        let get_fn: GetFn = unsafe { std::mem::transmute(get_sym) };
        let free_fn: FreeFn = unsafe { std::mem::transmute(free_sym) };
        let api_ver = api_version_from_lib(&lib);

        let rp_id_w = wide_nul(&input.rp_id);
        let mut client_data_bytes = input.client_data_json.clone();
        let hash_alg_w = wide_nul(input.hash_alg_id);
        let client_data = WebAuthnClientData {
            dw_version: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
            cb_client_data_json: u32::try_from(client_data_bytes.len())
                .map_err(|_| WebAuthnError::InvalidInput("clientDataJSON 크기 오류".into()))?,
            pb_client_data_json: client_data_bytes.as_mut_ptr(),
            pwsz_hash_alg_id: hash_alg_w.as_ptr(),
        };

        let cred_type_w = wide_nul(WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY);
        let mut allow_bytes = input.allow_credential_ids.clone();
        let mut allow_structs: Vec<WebAuthnCredentialEx> = allow_bytes
            .iter_mut()
            .map(|id| WebAuthnCredentialEx {
                dw_version: WEBAUTHN_CREDENTIAL_EX_CURRENT_VERSION,
                cb_id: id.len() as u32,
                pb_id: id.as_mut_ptr(),
                pwsz_credential_type: cred_type_w.as_ptr(),
                dw_transports: 0,
            })
            .collect();
        let mut allow_ptrs: Vec<*mut WebAuthnCredentialEx> = allow_structs
            .iter_mut()
            .map(|item| item as *mut WebAuthnCredentialEx)
            .collect();
        let mut allow_list = WebAuthnCredentialList {
            c_credentials: allow_ptrs.len() as u32,
            pp_credentials: if allow_ptrs.is_empty() {
                ptr::null_mut()
            } else {
                allow_ptrs.as_mut_ptr()
            },
        };

        let options_version = if api_ver >= WEBAUTHN_API_VERSION_4 {
            WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_6
        } else if api_ver >= WEBAUTHN_API_VERSION_3 {
            WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_5
        } else {
            WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_4
        };
        let options = WebAuthnAuthenticatorGetAssertionOptions {
            dw_version: options_version,
            dw_timeout_milliseconds: input.timeout_ms,
            credential_list: WebAuthnCredentials {
                c_credentials: 0,
                p_credentials: ptr::null_mut(),
            },
            extensions: WebAuthnExtensions {
                c_extensions: 0,
                p_extensions: ptr::null_mut(),
            },
            dw_authenticator_attachment: input.authenticator_attachment.to_win32(),
            dw_user_verification_requirement: WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED,
            dw_flags: 0,
            pwsz_u2f_app_id: ptr::null(),
            pb_u2f_app_id: ptr::null_mut(),
            p_cancellation_id: ptr::null_mut(),
            p_allow_credential_list: if allow_ptrs.is_empty() {
                ptr::null_mut()
            } else {
                &mut allow_list
            },
            dw_cred_large_blob_operation: 0,
            cb_cred_large_blob: 0,
            pb_cred_large_blob: ptr::null_mut(),
            p_hmac_secret_salt_values: ptr::null_mut(),
            b_browser_in_private_mode: 0,
            p_linked_device: ptr::null(),
            b_auto_fill: 0,
            cb_json_ext: 0,
            pb_json_ext: ptr::null_mut(),
            c_credential_hints: 0,
            ppwsz_credential_hints: ptr::null_mut(),
            pwsz_remote_web_origin: ptr::null(),
            cb_public_key_credential_request_options_json: 0,
            pb_public_key_credential_request_options_json: ptr::null_mut(),
            cb_authenticator_id: 0,
            pb_authenticator_id: ptr::null_mut(),
        };

        let mut assertion_ptr: *mut WebAuthnAssertion = ptr::null_mut();
        let hr = unsafe {
            get_fn(
                hwnd,
                rp_id_w.as_ptr(),
                &client_data,
                &options,
                &mut assertion_ptr,
            )
        };
        let guard = WebAuthnAssertionGuard {
            ptr: assertion_ptr,
            free_fn,
            _lib: lib,
        };
        if hr != S_OK {
            return Err(map_hresult_error(&guard._lib, hr));
        }
        if guard.ptr.is_null() {
            return Err(WebAuthnError::PlatformError {
                hresult: hr,
                name: Some("NullAssertion".into()),
            });
        }

        let out_ver = unsafe { ptr::addr_of!((*guard.ptr).dw_version).read() };
        let auth_data = unsafe {
            copy_bounded_slice(
                ptr::addr_of!((*guard.ptr).pb_authenticator_data).read(),
                ptr::addr_of!((*guard.ptr).cb_authenticator_data).read(),
                1,
                MAX_WEBAUTHN_OUTPUT_BLOB_BYTES,
            )?
        };
        let signature = unsafe {
            copy_bounded_slice(
                ptr::addr_of!((*guard.ptr).pb_signature).read(),
                ptr::addr_of!((*guard.ptr).cb_signature).read(),
                1,
                MAX_WEBAUTHN_OUTPUT_BLOB_BYTES,
            )?
        };
        let cred_id = unsafe {
            let cred = ptr::addr_of!((*guard.ptr).credential).read();
            copy_bounded_slice(cred.pb_id, cred.cb_id, 1, 1024)?
        };
        let user_handle_len = unsafe { ptr::addr_of!((*guard.ptr).cb_user_id).read() };
        let user_handle = if user_handle_len > 0 {
            let bytes = unsafe {
                copy_bounded_slice(
                    ptr::addr_of!((*guard.ptr).pb_user_id).read(),
                    user_handle_len,
                    1,
                    WEBAUTHN_MAX_USER_ID_LENGTH,
                )?
            };
            Some(URL_SAFE_NO_PAD.encode(&bytes))
        } else {
            None
        };
        let used_transport = if out_ver >= 4 {
            Some(unsafe { ptr::addr_of!((*guard.ptr).dw_used_transport).read() })
        } else {
            None
        };
        drop(guard);

        Ok(GetAssertionResult {
            rp_id: input.rp_id.clone(),
            origin: input.origin.clone(),
            credential_id_b64url: URL_SAFE_NO_PAD.encode(&cred_id),
            client_data_json_b64url: URL_SAFE_NO_PAD.encode(&input.client_data_json),
            authenticator_data_b64url: URL_SAFE_NO_PAD.encode(&auth_data),
            signature_b64url: URL_SAFE_NO_PAD.encode(&signature),
            user_handle_b64url: user_handle,
            used_transport,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;
    use std::sync::{Arc, Mutex};

    struct MockBridge {
        available: bool,
        api_ver: u32,
        seen_make: Mutex<Vec<PreparedMakeCredential>>,
        seen_get: Mutex<Vec<PreparedGetAssertion>>,
        make_cred_id: Vec<u8>,
    }

    impl MockBridge {
        fn new() -> Self {
            Self {
                available: true,
                api_ver: WEBAUTHN_API_VERSION_6,
                seen_make: Mutex::new(Vec::new()),
                seen_get: Mutex::new(Vec::new()),
                make_cred_id: vec![0x42u8; 32],
            }
        }
    }

    impl WebAuthnBridge for MockBridge {
        fn is_available(&self) -> bool {
            self.available
        }

        fn api_version(&self) -> u32 {
            self.api_ver
        }

        fn make_credential(
            &self,
            _owner_hwnd: isize,
            input: &PreparedMakeCredential,
        ) -> Result<MakeCredentialResult, WebAuthnError> {
            self.seen_make
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(input.clone());
            Ok(MakeCredentialResult {
                rp_id: input.rp_id.clone(),
                origin: input.origin.clone(),
                credential_id_b64url: URL_SAFE_NO_PAD.encode(&self.make_cred_id),
                client_data_json_b64url: URL_SAFE_NO_PAD.encode(&input.client_data_json),
                attestation_object_b64url: URL_SAFE_NO_PAD.encode(b"mock-attestation-obj"),
                authenticator_data_b64url: URL_SAFE_NO_PAD.encode(b"mock-auth-data"),
                format_type: "packed".into(),
                resident_key: Some(input.require_resident_key),
                used_transport: Some(0x10),
            })
        }

        fn get_assertion(
            &self,
            _owner_hwnd: isize,
            input: &PreparedGetAssertion,
        ) -> Result<GetAssertionResult, WebAuthnError> {
            self.seen_get
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(input.clone());
            let cred = input
                .allow_credential_ids
                .first()
                .cloned()
                .unwrap_or_else(|| self.make_cred_id.clone());
            Ok(GetAssertionResult {
                rp_id: input.rp_id.clone(),
                origin: input.origin.clone(),
                credential_id_b64url: URL_SAFE_NO_PAD.encode(&cred),
                client_data_json_b64url: URL_SAFE_NO_PAD.encode(&input.client_data_json),
                authenticator_data_b64url: URL_SAFE_NO_PAD.encode(b"mock-assert-auth"),
                signature_b64url: URL_SAFE_NO_PAD.encode(b"mock-signature"),
                user_handle_b64url: Some(URL_SAFE_NO_PAD.encode(b"user-1")),
                used_transport: Some(0x10),
            })
        }
    }

    fn sample_make_req() -> MakeCredentialRequest {
        MakeCredentialRequest {
            rp_id: "Example.COM".into(),
            rp_name: "Example Corp".into(),
            origin: "https://Login.Example.COM:443".into(),
            challenge_b64url: "AbCdEfGhIjKlMnOpQrStUv".into(),
            user_id_b64url: URL_SAFE_NO_PAD.encode(b"uid-1234"),
            user_name: "alice@example.com".into(),
            user_display_name: "Alice Kim".into(),
            exclude_credential_ids_b64url: vec![],
            require_resident_key: true,
            authenticator_attachment: AuthenticatorAttachment::Platform,
            timeout_ms: Some(45_000),
            is_off_the_record: false,
        }
    }

    #[test]
    fn rejects_bad_origin_rp_mismatch_userinfo_port0_bidi_and_bad_challenge() {
        let bridge = MockBridge::new();

        for bad_origin in [
            "http://example.com",
            "http://localhost:8080",
            "https://evil.com",
            "https://notexample.com",
            "https://user:pass@example.com",
            "https://example.com:0",
            "https://example.com\u{202E}",
            "https://example.com/path",
        ] {
            let mut req = sample_make_req();
            req.origin = bad_origin.into();
            assert!(
                make_credential_with_bridge(&bridge, 1, &req).is_err(),
                "origin {bad_origin} must be rejected"
            );
        }

        for bad_challenge in [
            "too_short_15chr",
            "invalid+char/padding=",
            "has spaces in challenge",
            &"a".repeat(129),
        ] {
            let mut req = sample_make_req();
            req.challenge_b64url = bad_challenge.into();
            assert!(
                make_credential_with_bridge(&bridge, 1, &req).is_err(),
                "challenge {bad_challenge} must be rejected"
            );
        }

        let mut otr_req = sample_make_req();
        otr_req.is_off_the_record = true;
        assert_eq!(
            make_credential_with_bridge(&bridge, 1, &otr_req).unwrap_err(),
            WebAuthnError::OffTheRecordForbidden
        );

        assert!(bridge.seen_make.lock().unwrap().is_empty());
    }

    #[test]
    fn builds_canonical_client_data_json_requires_uv_and_registers_non_secret_meta() {
        let profile = TestDir::new();
        let bridge = Arc::new(MockBridge::new());
        let req = sample_make_req();

        let (res, meta) = make_credential_and_register_meta(
            profile.path(),
            1,
            bridge.as_ref(),
            &req,
            1_795_400_000,
        )
        .unwrap();

        let seen = bridge.seen_make.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let prepared = &seen[0];
        assert_eq!(prepared.rp_id, "example.com");
        assert_eq!(prepared.origin, "https://login.example.com");
        assert_eq!(prepared.hash_alg_id, "SHA-256");
        assert_eq!(
            prepared.user_verification_requirement,
            WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED
        );
        assert_eq!(WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED, 1);

        let expected_client_data = r#"{"type":"webauthn.create","challenge":"AbCdEfGhIjKlMnOpQrStUv","origin":"https://login.example.com","crossOrigin":false}"#;
        assert_eq!(
            std::str::from_utf8(&prepared.client_data_json).unwrap(),
            expected_client_data
        );
        assert_eq!(
            res.client_data_json_b64url,
            URL_SAFE_NO_PAD.encode(expected_client_data.as_bytes())
        );

        // Registered metadata contains credential_id_b64url and zero private key fields.
        assert_eq!(meta.rp_id, "example.com");
        assert_eq!(meta.origin, "https://login.example.com");
        assert_eq!(meta.credential_id_b64url, res.credential_id_b64url);
        let loaded = super::super::passkey::load_passkeys(profile.path()).unwrap();
        assert_eq!(loaded.entries, vec![meta]);

        // GetAssertion canonical clientDataJSON & UV == REQUIRED
        let get_req = GetAssertionRequest {
            rp_id: "example.com".into(),
            origin: "https://login.example.com".into(),
            challenge_b64url: "ZyXwVuTsRqPoNmLkJiHgFe".into(),
            allow_credential_ids_b64url: vec![res.credential_id_b64url.clone()],
            authenticator_attachment: AuthenticatorAttachment::Platform,
            timeout_ms: None,
            is_off_the_record: false,
        };
        let assertion = get_assertion_with_bridge(bridge.as_ref(), 1, &get_req).unwrap();
        let seen_get = bridge.seen_get.lock().unwrap();
        assert_eq!(seen_get.len(), 1);
        assert_eq!(
            seen_get[0].user_verification_requirement,
            WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED
        );
        let expected_get_json = r#"{"type":"webauthn.get","challenge":"ZyXwVuTsRqPoNmLkJiHgFe","origin":"https://login.example.com","crossOrigin":false}"#;
        assert_eq!(
            std::str::from_utf8(&seen_get[0].client_data_json).unwrap(),
            expected_get_json
        );
        assert_eq!(assertion.credential_id_b64url, res.credential_id_b64url);
    }

    #[test]
    fn c_abi_struct_sizes_and_offsets_match_windows_sdk_x64() {
        use abi::*;
        use std::mem::{offset_of, size_of};

        if cfg!(target_pointer_width = "64") {
            assert_eq!(size_of::<WebAuthnRpEntityInformation>(), 32);
            assert_eq!(size_of::<WebAuthnUserEntityInformation>(), 40);
            assert_eq!(size_of::<WebAuthnClientData>(), 24);
            assert_eq!(size_of::<WebAuthnCoseCredentialParameter>(), 24);
            assert_eq!(size_of::<WebAuthnCoseCredentialParameters>(), 16);
            assert_eq!(size_of::<WebAuthnCredential>(), 24);
            assert_eq!(size_of::<WebAuthnCredentialEx>(), 32);
            assert_eq!(size_of::<WebAuthnCredentialList>(), 16);
            assert_eq!(size_of::<WebAuthnExtension>(), 24);
            assert_eq!(size_of::<WebAuthnExtensions>(), 16);

            assert_eq!(
                offset_of!(
                    WebAuthnAuthenticatorMakeCredentialOptions,
                    p_exclude_credential_list
                ),
                72
            );
            assert_eq!(
                offset_of!(
                    WebAuthnAuthenticatorMakeCredentialOptions,
                    b_browser_in_private_mode
                ),
                92
            );
            assert_eq!(size_of::<WebAuthnAuthenticatorMakeCredentialOptions>(), 200);

            assert_eq!(
                offset_of!(
                    WebAuthnAuthenticatorGetAssertionOptions,
                    p_allow_credential_list
                ),
                80
            );
            assert_eq!(
                offset_of!(
                    WebAuthnAuthenticatorGetAssertionOptions,
                    b_browser_in_private_mode
                ),
                112
            );
            assert_eq!(size_of::<WebAuthnAuthenticatorGetAssertionOptions>(), 200);

            assert_eq!(offset_of!(WebAuthnCredentialAttestation, pb_credential_id), 88);
            assert_eq!(offset_of!(WebAuthnCredentialAttestation, dw_used_transport), 112);
            assert_eq!(offset_of!(WebAuthnCredentialAttestation, b_resident_key), 124);
            assert_eq!(size_of::<WebAuthnCredentialAttestation>(), 192);

            assert_eq!(offset_of!(WebAuthnAssertion, credential), 32);
            assert_eq!(offset_of!(WebAuthnAssertion, dw_used_transport), 120);
            assert_eq!(size_of::<WebAuthnAssertion>(), 168);
        }

        // Verify source invariant: SystemLibrary::load_system32("webauthn.dll") & USER_VERIFICATION_REQUIRED
        let src = include_str!("webauthn_win.rs");
        assert!(src.contains("LOAD_LIBRARY_SEARCH_SYSTEM32"));
        assert!(src.contains("SystemLibrary::load_system32(\"webauthn.dll\")"));
    }
}
