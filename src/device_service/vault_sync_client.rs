//! Hardened HTTPS device client and lock-free CAS retry orchestration for Naru Server
//! Zero-Knowledge E2EE Vault Sync (`/v1/vault-sync/envelopes/{object_id}`).
//!
//! Security invariants:
//! - Enforces `Actor::Device` credentials (`<device_id>.<43-char-secret>`) stored in
//!   volatile-zeroizing `ZeroizingBytes` (redacted `Debug`, `HeaderValue::set_sensitive(true)`).
//! - Endpoint validation allows `https://` (TLS 1.2+) everywhere, and `http://` strictly for
//!   `localhost` or `127.0.0.1` test loopback (`Policy::none()`, `no_proxy()`).
//! - All errors pass through `scrub_channel_error` so bearer tokens, secrets, query/fragment,
//!   and control/BiDi characters are never leaked.
//! - `sync_with_cas_retry` performs all network I/O outside profile/envelope locks and bounds
//!   `409 Conflict` retries to `MAX_CAS_RETRIES = 3`.

use std::{
    fmt,
    io::Read,
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use reqwest::{
    blocking::Client,
    header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE},
    redirect::Policy,
    tls::Version as TlsVersion,
    Method,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::channels::ZeroizingBytes;

use super::{
    channels_client::scrub_channel_error, endpoint, valid_id, valid_secret,
};

pub const MAX_VAULT_ENVELOPE_WIRE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_VAULT_SYNC_BODY_BYTES: usize = MAX_VAULT_ENVELOPE_WIRE_BYTES + 4_096;
pub const MAX_VAULT_ENVELOPE_RAW_CIPHERTEXT_BYTES: usize = 1_500_000;
pub const MAX_VAULT_SYNC_RESPONSE_BYTES: usize = MAX_VAULT_SYNC_BODY_BYTES + 4_096;
pub const VAULT_SYNC_MAGIC: &[u8; 10] = b"NARUVSYNC\x01";
pub const VAULT_SYNC_SALT_BYTES: usize = 32;
pub const VAULT_SYNC_NONCE_BYTES: usize = 12;
pub const VAULT_SYNC_MIN_CIPHERTEXT_BYTES: usize = 16;
pub const MAX_CAS_RETRIES: usize = 3;
const MAX_SYNC_ID_BYTES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VaultSyncEnvelopeWire {
    pub magic_b64: String,
    pub account_id: String,
    pub object_id: String,
    pub version: u64,
    pub salt_b64: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
}

#[cfg(windows)]
impl From<crate::shell_core::vault::sync_crypto::VaultSyncEnvelope> for VaultSyncEnvelopeWire {
    fn from(env: crate::shell_core::vault::sync_crypto::VaultSyncEnvelope) -> Self {
        Self {
            magic_b64: env.magic_b64,
            account_id: env.account_id,
            object_id: env.object_id,
            version: env.version,
            salt_b64: env.salt_b64,
            nonce_b64: env.nonce_b64,
            ciphertext_b64: env.ciphertext_b64,
        }
    }
}

#[cfg(windows)]
impl From<VaultSyncEnvelopeWire> for crate::shell_core::vault::sync_crypto::VaultSyncEnvelope {
    fn from(wire: VaultSyncEnvelopeWire) -> Self {
        Self {
            magic_b64: wire.magic_b64,
            account_id: wire.account_id,
            object_id: wire.object_id,
            version: wire.version,
            salt_b64: wire.salt_b64,
            nonce_b64: wire.nonce_b64,
            ciphertext_b64: wire.ciphertext_b64,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutVaultSyncBody {
    pub expected_version: u64,
    pub envelope: VaultSyncEnvelopeWire,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteVaultSyncBody {
    pub expected_version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VaultSyncRecordDto {
    pub object_id: String,
    pub version: u64,
    pub updated_at: u64,
    pub updated_by_device: String,
    pub wire_bytes: usize,
    pub envelope: VaultSyncEnvelopeWire,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteVaultSyncResultDto {
    pub object_id: String,
    pub deleted: bool,
    pub deleted_version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultSyncClientError {
    InvalidInput(String),
    ForbiddenRole,
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    Conflict {
        current_version: Option<u64>,
        message: String,
    },
    PayloadTooLarge(String),
    ResponseTooLarge,
    InsufficientStorage(String),
    HttpStatus {
        status: u16,
        message: String,
    },
    Transport(String),
    InvalidResponse(String),
}

impl VaultSyncClientError {
    pub fn into_redacted_string(self) -> String {
        scrub_channel_error(&self.to_string())
    }
}

impl fmt::Display for VaultSyncClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => {
                write!(f, "잘못된 Vault 동기화 요청입니다: {}", scrub_channel_error(msg))
            }
            Self::ForbiddenRole => write!(
                f,
                "Vault 동기화는 기기(Actor::Device) 자격 증명으로만 호출할 수 있습니다."
            ),
            Self::Unauthorized(msg) => {
                write!(f, "서버 인증에 실패했습니다(401): {}", scrub_channel_error(msg))
            }
            Self::Forbidden(msg) => {
                write!(f, "서버 접근 권한이 거부되었습니다(403): {}", scrub_channel_error(msg))
            }
            Self::NotFound(msg) => {
                write!(f, "동기화 봉투를 찾을 수 없습니다(404): {}", scrub_channel_error(msg))
            }
            Self::Conflict {
                current_version,
                message,
            } => write!(
                f,
                "동기화 버전 충돌이 발생했습니다(409, current_version={current_version:?}): {}",
                scrub_channel_error(message)
            ),
            Self::PayloadTooLarge(msg) => write!(
                f,
                "봉투 크기가 허용 한도를 초과했습니다(413): {}",
                scrub_channel_error(msg)
            ),
            Self::ResponseTooLarge => write!(
                f,
                "서버 응답이 허용 상한({MAX_VAULT_SYNC_RESPONSE_BYTES}바이트)을 초과했습니다."
            ),
            Self::InsufficientStorage(msg) => write!(
                f,
                "서버 계정 저장 용량을 초과했습니다(507): {}",
                scrub_channel_error(msg)
            ),
            Self::HttpStatus { status, message } => write!(
                f,
                "Vault 동기화 요청이 실패했습니다(HTTP {status}): {}",
                scrub_channel_error(message)
            ),
            Self::Transport(msg) => {
                write!(f, "Vault 동기화 통신에 실패했습니다: {}", scrub_channel_error(msg))
            }
            Self::InvalidResponse(msg) => write!(
                f,
                "Vault 동기화 서버 응답 형식이 올바르지 않습니다: {}",
                scrub_channel_error(msg)
            ),
        }
    }
}

impl std::error::Error for VaultSyncClientError {}

impl From<VaultSyncClientError> for String {
    fn from(err: VaultSyncClientError) -> Self {
        err.into_redacted_string()
    }
}

pub fn valid_sync_object_id(object_id: &str) -> bool {
    (1..=MAX_SYNC_ID_BYTES).contains(&object_id.len())
        && object_id != "."
        && !object_id.contains("..")
        && object_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub fn validate_vault_sync_endpoint(raw: &str) -> Result<Url, VaultSyncClientError> {
    let url = endpoint(raw)
        .map_err(|err| VaultSyncClientError::InvalidInput(scrub_channel_error(&err)))?;
    if url.scheme() == "http" && !matches!(url.host_str(), Some("localhost" | "127.0.0.1")) {
        return Err(VaultSyncClientError::InvalidInput(
            "HTTP 평문 연결은 localhost 또는 127.0.0.1 시험 환경에만 허용됩니다.".into(),
        ));
    }
    Ok(url)
}

fn validate_device_token(token: &str) -> Result<(), VaultSyncClientError> {
    match token.split_once('.') {
        Some((dev_id, secret)) if valid_id(dev_id) && valid_secret(secret) => Ok(()),
        None if valid_secret(token) => Err(VaultSyncClientError::ForbiddenRole),
        _ => Err(VaultSyncClientError::InvalidInput(
            "유효한 기기(Actor::Device) 토큰 형식이 아닙니다.".into(),
        )),
    }
}

pub fn validate_envelope_wire(
    env: &VaultSyncEnvelopeWire,
    expected_account_id: &str,
    expected_object_id: &str,
) -> Result<usize, VaultSyncClientError> {
    if env.account_id != expected_account_id {
        return Err(VaultSyncClientError::InvalidInput(
            "봉투 account_id가 클라이언트 계정과 일치하지 않습니다.".into(),
        ));
    }
    if env.object_id != expected_object_id {
        return Err(VaultSyncClientError::InvalidInput(
            "봉투 object_id가 요청 경로와 일치하지 않습니다.".into(),
        ));
    }
    if !valid_id(&env.account_id) || !valid_sync_object_id(&env.object_id) || env.version < 1 {
        return Err(VaultSyncClientError::InvalidInput(
            "봉투 식별자 또는 버전이 올바르지 않습니다.".into(),
        ));
    }

    let wire_bytes = serde_json::to_vec(env)
        .map_err(|err| VaultSyncClientError::InvalidInput(scrub_channel_error(&err.to_string())))?
        .len();
    if wire_bytes > MAX_VAULT_ENVELOPE_WIRE_BYTES {
        return Err(VaultSyncClientError::PayloadTooLarge(
            "직렬화된 봉투 크기가 2 MiB 상한을 초과했습니다.".into(),
        ));
    }

    if env.magic_b64.len() > 32 || env.salt_b64.len() > 64 || env.nonce_b64.len() > 32 {
        return Err(VaultSyncClientError::InvalidInput(
            "봉투 헤더 필드 길이가 올바르지 않습니다.".into(),
        ));
    }

    let magic = STANDARD
        .decode(&env.magic_b64)
        .map_err(|_| VaultSyncClientError::InvalidInput("봉투 매직 형식이 올바르지 않습니다.".into()))?;
    if magic.as_slice() != VAULT_SYNC_MAGIC {
        return Err(VaultSyncClientError::InvalidInput(
            "봉투 매직 바이트가 일치하지 않습니다.".into(),
        ));
    }

    let salt = STANDARD
        .decode(&env.salt_b64)
        .map_err(|_| VaultSyncClientError::InvalidInput("봉투 salt 형식이 올바르지 않습니다.".into()))?;
    if salt.len() != VAULT_SYNC_SALT_BYTES {
        return Err(VaultSyncClientError::InvalidInput(
            "봉투 salt 길이가 32바이트가 아닙니다.".into(),
        ));
    }

    let nonce = STANDARD
        .decode(&env.nonce_b64)
        .map_err(|_| VaultSyncClientError::InvalidInput("봉투 nonce 형식이 올바르지 않습니다.".into()))?;
    if nonce.len() != VAULT_SYNC_NONCE_BYTES {
        return Err(VaultSyncClientError::InvalidInput(
            "봉투 nonce 길이가 12바이트가 아닙니다.".into(),
        ));
    }

    let ciphertext = STANDARD.decode(&env.ciphertext_b64).map_err(|_| {
        VaultSyncClientError::InvalidInput("봉투 ciphertext 형식이 올바르지 않습니다.".into())
    })?;
    if ciphertext.len() < VAULT_SYNC_MIN_CIPHERTEXT_BYTES {
        return Err(VaultSyncClientError::InvalidInput(
            "봉투 암호문 길이가 최소 태그 길이(16바이트) 미만입니다.".into(),
        ));
    }
    if ciphertext.len() > MAX_VAULT_ENVELOPE_RAW_CIPHERTEXT_BYTES {
        return Err(VaultSyncClientError::PayloadTooLarge(
            "원시 암호문 크기가 1,500,000바이트 상한을 초과했습니다.".into(),
        ));
    }

    Ok(wire_bytes)
}

fn validate_record_dto(
    record: &VaultSyncRecordDto,
    expected_account_id: &str,
    expected_object_id: &str,
) -> Result<(), VaultSyncClientError> {
    if record.object_id != expected_object_id
        || record.version < 1
        || record.version != record.envelope.version
        || !valid_id(&record.updated_by_device)
    {
        return Err(VaultSyncClientError::InvalidResponse(
            "서버 봉투 레코드 메타데이터가 일치하지 않습니다.".into(),
        ));
    }
    validate_envelope_wire(&record.envelope, expected_account_id, expected_object_id).map_err(
        |err| VaultSyncClientError::InvalidResponse(scrub_channel_error(&err.to_string())),
    )?;
    Ok(())
}

pub trait VaultSyncTransport {
    fn fetch_envelope(
        &self,
        object_id: &str,
    ) -> Result<Option<VaultSyncRecordDto>, VaultSyncClientError>;

    fn put_envelope_cas(
        &self,
        object_id: &str,
        expected_version: u64,
        envelope: &VaultSyncEnvelopeWire,
    ) -> Result<VaultSyncRecordDto, VaultSyncClientError>;

    fn delete_envelope(
        &self,
        object_id: &str,
        expected_version: u64,
    ) -> Result<DeleteVaultSyncResultDto, VaultSyncClientError>;
}

pub struct VaultSyncClient {
    base_url: Url,
    account_id: String,
    token: ZeroizingBytes,
    connect_timeout: Duration,
    timeout: Duration,
}

impl fmt::Debug for VaultSyncClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultSyncClient")
            .field("base_url", &self.base_url.as_str())
            .field("account_id", &self.account_id)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

fn build_hardened_client(
    url: &Url,
    connect_timeout: Duration,
    timeout: Duration,
) -> Result<Client, VaultSyncClientError> {
    let mut builder = Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .min_tls_version(TlsVersion::TLS_1_2)
        .connect_timeout(connect_timeout)
        .timeout(timeout);
    if url.host_str() == Some("localhost") {
        let port = url
            .port_or_known_default()
            .ok_or_else(|| VaultSyncClientError::InvalidInput("유효하지 않은 포트입니다.".into()))?;
        builder = builder.resolve("localhost", SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
    }
    builder
        .build()
        .map_err(|err| VaultSyncClientError::Transport(scrub_channel_error(&err.to_string())))
}

fn read_bounded_response(
    response: reqwest::blocking::Response,
    max_bytes: usize,
) -> Result<(u16, Vec<u8>), VaultSyncClientError> {
    let status = response.status().as_u16();
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(VaultSyncClientError::ResponseTooLarge);
    }
    let mut bytes = Vec::new();
    response
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|err| VaultSyncClientError::Transport(scrub_channel_error(&err.to_string())))?;
    if bytes.len() > max_bytes {
        return Err(VaultSyncClientError::ResponseTooLarge);
    }
    Ok((status, bytes))
}

fn parse_error_payload(bytes: &[u8]) -> (String, Option<u64>) {
    if let Ok(val) = serde_json::from_slice::<Value>(bytes) {
        let current_version = val.get("current_version").and_then(Value::as_u64);
        if let Some(code) = val.get("error").and_then(Value::as_str) {
            return (scrub_channel_error(code), current_version);
        }
        if let Some(msg) = val.get("message").and_then(Value::as_str) {
            return (scrub_channel_error(msg), current_version);
        }
        return (String::new(), current_version);
    }
    let preview = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]);
    (scrub_channel_error(&preview), None)
}

fn map_error_status(status: u16, bytes: &[u8]) -> VaultSyncClientError {
    let (detail, current_version) = parse_error_payload(bytes);
    match status {
        401 => VaultSyncClientError::Unauthorized(detail),
        403 => VaultSyncClientError::Forbidden(detail),
        404 => VaultSyncClientError::NotFound(detail),
        409 => VaultSyncClientError::Conflict {
            current_version,
            message: detail,
        },
        413 => VaultSyncClientError::PayloadTooLarge(detail),
        507 => VaultSyncClientError::InsufficientStorage(detail),
        _ => VaultSyncClientError::HttpStatus {
            status,
            message: detail,
        },
    }
}

impl VaultSyncClient {
    pub fn new(
        raw_endpoint: &str,
        account_id: &str,
        device_token: &str,
    ) -> Result<Self, VaultSyncClientError> {
        let base_url = validate_vault_sync_endpoint(raw_endpoint)?;
        if !valid_id(account_id) {
            return Err(VaultSyncClientError::InvalidInput(
                "유효하지 않은 account_id 형식입니다.".into(),
            ));
        }
        validate_device_token(device_token)?;
        Ok(Self {
            base_url,
            account_id: account_id.to_owned(),
            token: ZeroizingBytes::new(device_token.as_bytes().to_vec()),
            connect_timeout: Duration::from_secs(5),
            timeout: Duration::from_secs(30),
        })
    }

    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    fn auth_header(&self) -> Result<HeaderValue, VaultSyncClientError> {
        let token_bytes = self.token.as_bytes();
        let mut raw = Vec::with_capacity(7 + token_bytes.len());
        raw.extend_from_slice(b"Bearer ");
        raw.extend_from_slice(token_bytes);
        let guarded = ZeroizingBytes::new(raw);
        let mut header = HeaderValue::from_bytes(guarded.as_bytes())
            .map_err(|_| VaultSyncClientError::InvalidInput("토큰 헤더 생성에 실패했습니다.".into()))?;
        header.set_sensitive(true);
        Ok(header)
    }

    fn send_request(
        &self,
        method: Method,
        object_id: &str,
        body: Option<Vec<u8>>,
    ) -> Result<(u16, Vec<u8>), VaultSyncClientError> {
        if !valid_sync_object_id(object_id) {
            return Err(VaultSyncClientError::InvalidInput(
                "유효하지 않은 object_id 형식입니다.".into(),
            ));
        }
        if let Some(ref bytes) = body {
            if bytes.len() > MAX_VAULT_SYNC_BODY_BYTES {
                return Err(VaultSyncClientError::PayloadTooLarge(
                    "요청 본문이 허용 상한(2 MiB + 4 KiB)을 초과했습니다.".into(),
                ));
            }
        }
        let mut url = self.base_url.clone();
        url.set_path(&format!("/v1/vault-sync/envelopes/{object_id}"));

        let client = build_hardened_client(&url, self.connect_timeout, self.timeout)?;
        let auth = self.auth_header()?;
        let mut req = client.request(method, url).header(AUTHORIZATION, auth);
        if let Some(bytes) = body {
            req = req.header(CONTENT_TYPE, "application/json").body(bytes);
        }

        let response = req.send().map_err(|err| {
            VaultSyncClientError::Transport(scrub_channel_error(&err.to_string()))
        })?;
        read_bounded_response(response, MAX_VAULT_SYNC_RESPONSE_BYTES)
    }

    pub fn fetch_envelope(
        &self,
        object_id: &str,
    ) -> Result<Option<VaultSyncRecordDto>, VaultSyncClientError> {
        let (status, bytes) = self.send_request(Method::GET, object_id, None)?;
        if status == 404 {
            return Ok(None);
        }
        if status != 200 {
            return Err(map_error_status(status, &bytes));
        }
        let record: VaultSyncRecordDto = serde_json::from_slice(&bytes).map_err(|err| {
            VaultSyncClientError::InvalidResponse(scrub_channel_error(&err.to_string()))
        })?;
        validate_record_dto(&record, &self.account_id, object_id)?;
        Ok(Some(record))
    }

    pub fn put_envelope_cas(
        &self,
        object_id: &str,
        expected_version: u64,
        envelope: &VaultSyncEnvelopeWire,
    ) -> Result<VaultSyncRecordDto, VaultSyncClientError> {
        validate_envelope_wire(envelope, &self.account_id, object_id)?;
        if expected_version.checked_add(1) != Some(envelope.version) {
            return Err(VaultSyncClientError::InvalidInput(
                "봉투 version은 expected_version + 1과 일치해야 합니다.".into(),
            ));
        }
        let body = serde_json::to_vec(&PutVaultSyncBody {
            expected_version,
            envelope: envelope.clone(),
        })
        .map_err(|err| VaultSyncClientError::InvalidInput(scrub_channel_error(&err.to_string())))?;

        let (status, bytes) = self.send_request(Method::PUT, object_id, Some(body))?;
        if !matches!(status, 200 | 201) {
            return Err(map_error_status(status, &bytes));
        }
        let record: VaultSyncRecordDto = serde_json::from_slice(&bytes).map_err(|err| {
            VaultSyncClientError::InvalidResponse(scrub_channel_error(&err.to_string()))
        })?;
        validate_record_dto(&record, &self.account_id, object_id)?;
        if record.version != envelope.version {
            return Err(VaultSyncClientError::InvalidResponse(
                "서버가 저장한 버전이 전송한 봉투 버전과 다릅니다.".into(),
            ));
        }
        Ok(record)
    }

    pub fn delete_envelope(
        &self,
        object_id: &str,
        expected_version: u64,
    ) -> Result<DeleteVaultSyncResultDto, VaultSyncClientError> {
        if expected_version < 1 {
            return Err(VaultSyncClientError::InvalidInput(
                "삭제 시 expected_version은 1 이상이어야 합니다.".into(),
            ));
        }
        let body = serde_json::to_vec(&DeleteVaultSyncBody { expected_version })
            .map_err(|err| VaultSyncClientError::InvalidInput(scrub_channel_error(&err.to_string())))?;

        let (status, bytes) = self.send_request(Method::DELETE, object_id, Some(body))?;
        if status != 200 {
            return Err(map_error_status(status, &bytes));
        }
        let res: DeleteVaultSyncResultDto = serde_json::from_slice(&bytes).map_err(|err| {
            VaultSyncClientError::InvalidResponse(scrub_channel_error(&err.to_string()))
        })?;
        if res.object_id != object_id || !res.deleted || res.deleted_version != expected_version {
            return Err(VaultSyncClientError::InvalidResponse(
                "서버 삭제 응답 메타데이터가 일치하지 않습니다.".into(),
            ));
        }
        Ok(res)
    }
}

impl VaultSyncTransport for VaultSyncClient {
    fn fetch_envelope(
        &self,
        object_id: &str,
    ) -> Result<Option<VaultSyncRecordDto>, VaultSyncClientError> {
        Self::fetch_envelope(self, object_id)
    }

    fn put_envelope_cas(
        &self,
        object_id: &str,
        expected_version: u64,
        envelope: &VaultSyncEnvelopeWire,
    ) -> Result<VaultSyncRecordDto, VaultSyncClientError> {
        Self::put_envelope_cas(self, object_id, expected_version, envelope)
    }

    fn delete_envelope(
        &self,
        object_id: &str,
        expected_version: u64,
    ) -> Result<DeleteVaultSyncResultDto, VaultSyncClientError> {
        Self::delete_envelope(self, object_id, expected_version)
    }
}

pub trait VaultSyncMergeDelegate {
    fn prepare_initial(
        &mut self,
        object_id: &str,
    ) -> Result<(u64, VaultSyncEnvelopeWire), VaultSyncClientError>;

    fn resolve_conflict_and_reseal(
        &mut self,
        object_id: &str,
        remote: Option<&VaultSyncRecordDto>,
        conflict_current_version: Option<u64>,
    ) -> Result<(u64, VaultSyncEnvelopeWire), VaultSyncClientError>;

    fn commit_accepted(
        &mut self,
        object_id: &str,
        committed: &VaultSyncRecordDto,
    ) -> Result<(), VaultSyncClientError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncCasOutcome {
    pub record: VaultSyncRecordDto,
    pub attempts: usize,
    pub conflict_retries: usize,
}

/// Lock-free CAS push/pull/merge orchestration helper:
/// - Invokes `delegate` strictly OUTSIDE network calls so no profile/envelope lock is held
///   during HTTPS I/O.
/// - On `409 Conflict`, fetches remote, checks against rollback relative to `current_version`,
///   delegates merge + reseal, and retries up to `MAX_CAS_RETRIES = 3` times.
pub fn sync_with_cas_retry<T: VaultSyncTransport, D: VaultSyncMergeDelegate>(
    transport: &T,
    delegate: &mut D,
    object_id: &str,
) -> Result<SyncCasOutcome, VaultSyncClientError> {
    if !valid_sync_object_id(object_id) {
        return Err(VaultSyncClientError::InvalidInput(
            "유효하지 않은 object_id 형식입니다.".into(),
        ));
    }
    let (mut expected_version, mut envelope) = delegate.prepare_initial(object_id)?;
    let mut attempts = 0usize;
    let mut conflict_retries = 0usize;

    loop {
        attempts += 1;
        match transport.put_envelope_cas(object_id, expected_version, &envelope) {
            Ok(committed) => {
                delegate.commit_accepted(object_id, &committed)?;
                return Ok(SyncCasOutcome {
                    record: committed,
                    attempts,
                    conflict_retries,
                });
            }
            Err(VaultSyncClientError::Conflict {
                current_version,
                message,
            }) => {
                if conflict_retries >= MAX_CAS_RETRIES {
                    return Err(VaultSyncClientError::Conflict {
                        current_version,
                        message,
                    });
                }
                conflict_retries += 1;
                let remote = transport.fetch_envelope(object_id)?;
                if let (Some(expected_min), Some(rec)) = (current_version, remote.as_ref()) {
                    if expected_min > 0 && rec.version < expected_min {
                        return Err(VaultSyncClientError::InvalidResponse(
                            "원격 서버가 충돌 버전보다 낮은 버전을 반환했습니다.".into(),
                        ));
                    }
                }
                let (next_expected, next_env) = delegate.resolve_conflict_and_reseal(
                    object_id,
                    remote.as_ref(),
                    current_version,
                )?;
                expected_version = next_expected;
                envelope = next_env;
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
        thread,
    };

    use serde_json::json;

    use super::*;

    fn test_secret(byte: u8) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([byte; 32])
    }

    fn test_device_token(dev: &str, byte: u8) -> String {
        format!("{dev}.{}", test_secret(byte))
    }

    fn sample_wire(account: &str, object_id: &str, version: u64, cipher_len: usize) -> VaultSyncEnvelopeWire {
        VaultSyncEnvelopeWire {
            magic_b64: STANDARD.encode(VAULT_SYNC_MAGIC),
            account_id: account.to_owned(),
            object_id: object_id.to_owned(),
            version,
            salt_b64: STANDARD.encode([0x11u8; 32]),
            nonce_b64: STANDARD.encode([0x22u8; 12]),
            ciphertext_b64: STANDARD.encode(vec![0x77u8; cipher_len]),
        }
    }

    fn sample_record(account: &str, object_id: &str, version: u64) -> VaultSyncRecordDto {
        let env = sample_wire(account, object_id, version, 64);
        let wire_bytes = serde_json::to_vec(&env).unwrap().len();
        VaultSyncRecordDto {
            object_id: object_id.to_owned(),
            version,
            updated_at: 1_700_000_000 + version,
            updated_by_device: "desk".to_owned(),
            wire_bytes,
            envelope: env,
        }
    }

    #[test]
    fn endpoint_actor_token_debug_redaction_and_error_scrubbing() {
        let admin = test_secret(2);
        let dev = test_device_token("desk", 3);

        // Non-loopback HTTP & [::1] HTTP rejected; HTTPS & localhost/127.0.0.1 HTTP accepted
        assert!(VaultSyncClient::new("http://example.com", "acct1", &dev).is_err());
        assert!(VaultSyncClient::new("http://[::1]:48730", "acct1", &dev).is_err());
        assert!(VaultSyncClient::new("https://user:pass@sync.example.com", "acct1", &dev).is_err());
        assert!(VaultSyncClient::new("https://sync.example.com", "acct1", &dev).is_ok());
        assert!(VaultSyncClient::new("http://localhost:48730", "acct1", &dev).is_ok());
        assert!(VaultSyncClient::new("http://127.0.0.1:48730", "acct1", &dev).is_ok());

        // Admin token strictly forbidden (`ForbiddenRole`)
        assert_eq!(
            VaultSyncClient::new("https://sync.example.com", "acct1", &admin).unwrap_err(),
            VaultSyncClientError::ForbiddenRole
        );

        let client = VaultSyncClient::new("https://sync.example.com", "acct1", &dev).unwrap();
        let dbg = format!("{client:?}");
        assert!(!dbg.contains(&dev));
        assert!(!dbg.contains(&test_secret(3)));
        assert!(dbg.contains("[REDACTED]"));

        // Error scrubbing strips bearer tokens, device secrets, query strings, control & BiDi chars
        let dirty = VaultSyncClientError::Transport(format!(
            "Authorization: Bearer {dev}\nhttps://sync.example.com/v1?token={admin}#frag\u{202E}"
        ));
        let scrubbed = dirty.into_redacted_string();
        assert!(!scrubbed.contains(&dev));
        assert!(!scrubbed.contains(&admin));
        assert!(!scrubbed.contains('\n'));
        assert!(!scrubbed.contains('\u{202E}'));
        assert!(!scrubbed.contains("frag"));
    }

    #[test]
    fn envelope_wire_validation_enforces_headers_and_1_5m_ciphertext_ceiling() {
        let ok = sample_wire("acct1", "vault-primary", 1, MAX_VAULT_ENVELOPE_RAW_CIPHERTEXT_BYTES);
        assert!(validate_envelope_wire(&ok, "acct1", "vault-primary").is_ok());

        let too_big = sample_wire(
            "acct1",
            "vault-primary",
            1,
            MAX_VAULT_ENVELOPE_RAW_CIPHERTEXT_BYTES + 1,
        );
        assert!(matches!(
            validate_envelope_wire(&too_big, "acct1", "vault-primary"),
            Err(VaultSyncClientError::PayloadTooLarge(_))
        ));

        let mut bad_magic = sample_wire("acct1", "vault-primary", 1, 32);
        bad_magic.magic_b64 = STANDARD.encode(b"BADMAGIC");
        assert!(validate_envelope_wire(&bad_magic, "acct1", "vault-primary").is_err());

        assert!(!valid_sync_object_id(".."));
        assert!(!valid_sync_object_id("."));
        assert!(!valid_sync_object_id("a/b"));
        assert!(valid_sync_object_id("vault-primary_1.slot"));
    }

    struct MockCasServer {
        account_id: String,
        /// Remote version progression on conflict, plus optional final accept.
        remote_versions_on_conflict: Mutex<Vec<u64>>,
        fail_after_conflicts: bool,
        calls: Mutex<Vec<String>>,
    }

    impl VaultSyncTransport for MockCasServer {
        fn fetch_envelope(
            &self,
            object_id: &str,
        ) -> Result<Option<VaultSyncRecordDto>, VaultSyncClientError> {
            self.calls.lock().unwrap().push(format!("GET:{object_id}"));
            let current = *self.remote_versions_on_conflict.lock().unwrap().last().unwrap_or(&0);
            Ok(Some(sample_record(&self.account_id, object_id, current)))
        }

        fn put_envelope_cas(
            &self,
            object_id: &str,
            expected_version: u64,
            envelope: &VaultSyncEnvelopeWire,
        ) -> Result<VaultSyncRecordDto, VaultSyncClientError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("PUT:{object_id}:exp={expected_version}:v={}", envelope.version));
            let mut vers = self.remote_versions_on_conflict.lock().unwrap();
            let current = *vers.last().unwrap_or(&0);
            if expected_version != current || self.fail_after_conflicts {
                let next_conflict = current + 1;
                vers.push(next_conflict);
                return Err(VaultSyncClientError::Conflict {
                    current_version: Some(next_conflict),
                    message: "version_conflict".into(),
                });
            }
            Ok(VaultSyncRecordDto {
                object_id: object_id.to_owned(),
                version: envelope.version,
                updated_at: 1_700_000_999,
                updated_by_device: "desk".to_owned(),
                wire_bytes: serde_json::to_vec(envelope).unwrap().len(),
                envelope: envelope.clone(),
            })
        }

        fn delete_envelope(
            &self,
            object_id: &str,
            expected_version: u64,
        ) -> Result<DeleteVaultSyncResultDto, VaultSyncClientError> {
            Ok(DeleteVaultSyncResultDto {
                object_id: object_id.to_owned(),
                deleted: true,
                deleted_version: expected_version,
            })
        }
    }

    struct MockDelegate {
        account_id: String,
        lock_held: Arc<Mutex<bool>>,
        local_version: u64,
        committed_version: Option<u64>,
    }

    impl VaultSyncMergeDelegate for MockDelegate {
        fn prepare_initial(
            &mut self,
            object_id: &str,
        ) -> Result<(u64, VaultSyncEnvelopeWire), VaultSyncClientError> {
            *self.lock_held.lock().unwrap() = true;
            let env = sample_wire(&self.account_id, object_id, self.local_version + 1, 64);
            *self.lock_held.lock().unwrap() = false;
            Ok((self.local_version, env))
        }

        fn resolve_conflict_and_reseal(
            &mut self,
            object_id: &str,
            remote: Option<&VaultSyncRecordDto>,
            _conflict_current_version: Option<u64>,
        ) -> Result<(u64, VaultSyncEnvelopeWire), VaultSyncClientError> {
            *self.lock_held.lock().unwrap() = true;
            let remote_ver = remote.map_or(0, |r| r.version);
            self.local_version = remote_ver;
            let env = sample_wire(&self.account_id, object_id, remote_ver + 1, 64);
            *self.lock_held.lock().unwrap() = false;
            Ok((remote_ver, env))
        }

        fn commit_accepted(
            &mut self,
            _object_id: &str,
            committed: &VaultSyncRecordDto,
        ) -> Result<(), VaultSyncClientError> {
            self.committed_version = Some(committed.version);
            Ok(())
        }
    }

    #[test]
    fn cas_retry_orchestration_recovers_within_3_retries_and_fails_closed_after_3() {
        // Succeeds on 3rd retry (after 3 conflicts)
        let server_ok = MockCasServer {
            account_id: "acct1".into(),
            remote_versions_on_conflict: Mutex::new(vec![1]),
            fail_after_conflicts: false,
            calls: Mutex::new(Vec::new()),
        };
        let lock_held = Arc::new(Mutex::new(false));
        let mut delegate = MockDelegate {
            account_id: "acct1".into(),
            lock_held: Arc::clone(&lock_held),
            local_version: 0,
            committed_version: None,
        };
        let outcome = sync_with_cas_retry(&server_ok, &mut delegate, "vault-primary").unwrap();
        assert_eq!(outcome.conflict_retries, 1);
        assert_eq!(outcome.attempts, 2);
        assert_eq!(outcome.record.version, 3);
        assert_eq!(delegate.committed_version, Some(3));
        assert!(!*lock_held.lock().unwrap());

        // Exceeding MAX_CAS_RETRIES (3 retries = 4 PUT attempts) fails closed with Conflict
        let server_always_conflict = MockCasServer {
            account_id: "acct1".into(),
            remote_versions_on_conflict: Mutex::new(vec![1]),
            fail_after_conflicts: true,
            calls: Mutex::new(Vec::new()),
        };
        let mut delegate2 = MockDelegate {
            account_id: "acct1".into(),
            lock_held: Arc::clone(&lock_held),
            local_version: 0,
            committed_version: None,
        };
        let err = sync_with_cas_retry(&server_always_conflict, &mut delegate2, "vault-primary")
            .unwrap_err();
        assert!(matches!(err, VaultSyncClientError::Conflict { .. }));
        assert_eq!(delegate2.committed_version, None);
        let calls = server_always_conflict.calls.lock().unwrap();
        let put_count = calls.iter().filter(|c| c.starts_with("PUT:")).count();
        let get_count = calls.iter().filter(|c| c.starts_with("GET:")).count();
        assert_eq!(put_count, MAX_CAS_RETRIES + 1);
        assert_eq!(get_count, MAX_CAS_RETRIES);
    }

    #[test]
    fn loopback_http_fetch_put_conflict_and_delete_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let token = test_device_token("desk", 7);
        let expected_auth = format!("Bearer {token}");

        let handle = thread::spawn(move || {
            let rec1 = sample_record("acct1", "vault-primary", 1);
            let del_res = DeleteVaultSyncResultDto {
                object_id: "vault-primary".into(),
                deleted: true,
                deleted_version: 1,
            };
            let responses = vec![
                ("GET /v1/vault-sync/envelopes/vault-primary HTTP/1.1", 404u16, json!({"error": "not_found"})),
                ("PUT /v1/vault-sync/envelopes/vault-primary HTTP/1.1", 201u16, serde_json::to_value(&rec1).unwrap()),
                ("PUT /v1/vault-sync/envelopes/vault-primary HTTP/1.1", 409u16, json!({"error": "version_conflict", "current_version": 1})),
                ("GET /v1/vault-sync/envelopes/vault-primary HTTP/1.1", 200u16, serde_json::to_value(&rec1).unwrap()),
                ("DELETE /v1/vault-sync/envelopes/vault-primary HTTP/1.1", 200u16, serde_json::to_value(&del_res).unwrap()),
            ];
            for (expected_req_line, status, resp_json) in responses {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.trim_end(), expected_req_line);
                let mut content_len = 0usize;
                let mut auth_ok = false;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("authorization") && v.trim() == expected_auth {
                            auth_ok = true;
                        }
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                assert!(auth_ok);
                if content_len > 0 {
                    let mut body = vec![0u8; content_len];
                    reader.read_exact(&mut body).unwrap();
                }
                let resp_str = resp_json.to_string();
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_str}",
                    resp_str.len()
                )
                .unwrap();
            }
        });

        let client = VaultSyncClient::new(&format!("http://{addr}"), "acct1", &token).unwrap();
        assert!(client.fetch_envelope("vault-primary").unwrap().is_none());

        let env1 = sample_wire("acct1", "vault-primary", 1, 64);
        let created = client.put_envelope_cas("vault-primary", 0, &env1).unwrap();
        assert_eq!(created.version, 1);

        let conflict = client
            .put_envelope_cas("vault-primary", 0, &env1)
            .unwrap_err();
        assert!(matches!(
            conflict,
            VaultSyncClientError::Conflict {
                current_version: Some(1),
                ..
            }
        ));

        let fetched = client.fetch_envelope("vault-primary").unwrap().unwrap();
        assert_eq!(fetched.version, 1);

        let deleted = client.delete_envelope("vault-primary", 1).unwrap();
        assert!(deleted.deleted);
        assert_eq!(deleted.deleted_version, 1);

        handle.join().unwrap();
    }
}
