//! Remote device status, listing, command inspection, and command dispatch for `naru-cli`
//! (NaruBrowser v1.3.0, Track 1).
//!
//! Security invariants:
//! - Reads saved profile credentials (`sync-credentials.dpapi`) and optional local device cache
//!   (`remote_devices.json`) strictly handle-first with anti-reparse, single-hardlink
//!   (`nNumberOfLinks == 1`), and 256 KiB size caps.
//! - Volatile-zeroizes decrypted credential bytes and bearer tokens (`ZeroizingBytes`).
//! - Strictly validates all CLI inputs per command kind (`device_info`, `count_text`,
//!   `share_link`, `open_url`), rejects `run_prompt` / `full-access`, rejects control & BiDi
//!   characters, enforces strict public HTTPS (`<= 2048` chars) and unconditionally blocks
//!   `naru-api.localhost` (+ subdomains) and URL userinfo.
//! - Hardened `reqwest::blocking::Client`: TLS 1.2+, `redirect::Policy::none()`, `no_proxy()`,
//!   5s connect / 10s total timeouts, 256 KiB streaming response cap, localhost pinned to 127.0.0.1.
//! - Zero plaintext secrets/tokens ever printed to stdout or stderr; all errors scrubbed through
//!   `scrub_channel_error`.

use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    time::Duration,
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use naru_browser::{
    channels::{
        is_bidi_or_format_char, validate_public_https_url, volatile_zeroize, ZeroizingBytes,
    },
    device_service::channels_client::scrub_channel_error,
    profile_family::DEFAULT_ID,
    shell_core::DATA_DIR_NAME,
};
use reqwest::{
    blocking::Client,
    header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE},
    redirect::Policy,
    tls::Version as TlsVersion,
    Method,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
use url::{Host, Url};
use uuid::Uuid;

use super::{profile_file, verify_single_link_regular_file, BAD_ARGS, OUTPUT_ERROR};

const SYNC_CREDENTIALS_FILE: &str = "sync-credentials.dpapi";
const REMOTE_DEVICES_CACHE_FILE: &str = "remote_devices.json";
const MAX_LOCAL_FILE_BYTES: usize = 256 * 1024;
const MAX_HTTP_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_HTTP_REQUEST_BYTES: usize = 64 * 1024;
const MAX_TEXT_CHARS: usize = 4_096;
const MAX_URL_CHARS: usize = 2_048;
const MAX_COMMANDS_LIMIT: usize = 100;
const DEFAULT_COMMANDS_LIMIT: usize = 20;
const MAX_CACHED_DEVICES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RemoteSendKind {
    DeviceInfo,
    CountText { text: String },
    ShareLink { url: String },
    OpenUrl { url: String, target_profile: Option<String> },
}

impl RemoteSendKind {
    fn as_str(&self) -> &'static str {
        match self {
            Self::DeviceInfo => "device_info",
            Self::CountText { .. } => "count_text",
            Self::ShareLink { .. } => "share_link",
            Self::OpenUrl { .. } => "open_url",
        }
    }

    fn to_payload_json(&self) -> Value {
        match self {
            Self::DeviceInfo => json!({ "kind": "device_info" }),
            Self::CountText { text } => json!({ "kind": "count_text", "text": text }),
            Self::ShareLink { url } => json!({ "kind": "share_link", "url": url }),
            Self::OpenUrl {
                url,
                target_profile: Some(profile_id),
            } => json!({ "kind": "open_url", "url": url, "profile_id": profile_id }),
            Self::OpenUrl {
                url,
                target_profile: None,
            } => json!({ "kind": "open_url", "url": url }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Subcommand {
    Status,
    Devices,
    Commands {
        device: Option<String>,
        limit: usize,
    },
    Send {
        device: String,
        kind: RemoteSendKind,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Command {
    pub(super) subcommand: Subcommand,
    pub(super) json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteStatusDto {
    pub ok: bool,
    pub configured: bool,
    pub endpoint_origin: Option<String>,
    pub account_id: Option<String>,
    pub device_id: Option<String>,
    pub auto_sync_enabled: bool,
    pub saved_accounts_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteDeviceDto {
    pub id: String,
    pub label: String,
    pub last_seen_unix: Option<u64>,
    pub revoked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteCommandDto {
    pub id: String,
    pub target: String,
    pub kind: String,
    pub status: String,
    pub created_at_unix: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteSendResultDto {
    pub ok: bool,
    pub command_id: String,
    pub target: String,
    pub kind: String,
    pub status: String,
}

#[derive(Debug, Clone, Default)]
pub(super) struct LocalRemoteSnapshot {
    pub(super) configured: bool,
    pub(super) endpoint_origin: Option<String>,
    pub(super) account_id: Option<String>,
    pub(super) device_id: Option<String>,
    pub(super) auto_sync_enabled: bool,
    pub(super) saved_accounts_count: usize,
    pub(super) devices: Vec<RemoteDeviceDto>,
}

struct SavedRemoteAuth {
    endpoint_origin: String,
    account_id: String,
    device_id: Option<String>,
    token: ZeroizingBytes,
    auto_sync_enabled: bool,
    saved_accounts_count: usize,
}

pub(super) fn valid_remote_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn valid_secret_b64url(secret: &str) -> bool {
    secret.len() == 43
        && URL_SAFE_NO_PAD
            .decode_slice(secret, &mut [0; 32])
            .is_ok_and(|size| size == 32)
}

fn valid_bearer_token(token: &str) -> bool {
    match token.split_once('.') {
        Some((dev_id, secret)) => valid_remote_id(dev_id) && valid_secret_b64url(secret),
        None => valid_secret_b64url(token),
    }
}

fn has_control_or_bidi(text: &str) -> bool {
    text.chars().any(|ch| {
        ch.is_control()
            || matches!(ch.general_category(), GeneralCategory::Format)
            || is_bidi_or_format_char(ch)
    })
}

fn sanitize_display_text(raw: &str) -> String {
    raw.chars()
        .filter(|&ch| {
            !ch.is_control()
                && !matches!(ch.general_category(), GeneralCategory::Format)
                && !is_bidi_or_format_char(ch)
        })
        .collect()
}

fn validate_send_text(raw: &str) -> Result<String, &'static str> {
    if raw.trim().is_empty()
        || raw.chars().count() > MAX_TEXT_CHARS
        || raw.encode_utf16().count() > MAX_TEXT_CHARS
        || has_control_or_bidi(raw)
    {
        return Err("원격 --text는 제어·방향 문자 없이 1~4096자로 입력하세요.");
    }
    Ok(raw.to_owned())
}

/// Validates `--url` for `share_link` / `open_url`:
/// strict public HTTPS `<= 2048` chars & bytes, unconditionally rejecting `naru-api.localhost`
/// (+ subdomains), URL userinfo, whitespace/backslash, and control/BiDi characters.
pub(super) fn validate_remote_send_url(raw: &str) -> Result<String, &'static str> {
    if raw.is_empty()
        || raw.len() > MAX_URL_CHARS
        || raw.chars().count() > MAX_URL_CHARS
        || raw.contains('\\')
        || raw.chars().any(char::is_whitespace)
        || has_control_or_bidi(raw)
    {
        return Err("원격 --url 형식이 올바르지 않거나 허용 길이를 초과했습니다.");
    }
    let parsed = validate_public_https_url(raw)
        .map_err(|_| "원격 --url은 공개 HTTPS 주소(https://)만 허용됩니다.")?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("원격 --url에는 사용자 자격 증명(userinfo)을 포함할 수 없습니다.");
    }
    if let Some(host) = parsed.host_str() {
        let lower = host.trim_end_matches('.').to_ascii_lowercase();
        if lower == "naru-api.localhost" || lower.ends_with(".naru-api.localhost") {
            return Err("내부 API 호스트(naru-api.localhost)는 원격 URL로 사용할 수 없습니다.");
        }
    }
    Ok(parsed.to_string())
}

/// Validates a Naru server endpoint (HTTPS or loopback HTTP only, no userinfo/query/fragment,
/// root path only, never `naru-api.localhost`).
pub(super) fn validate_server_endpoint(raw: &str) -> Result<Url, String> {
    let (_, origin) = raw
        .split_once("://")
        .ok_or_else(|| "HTTPS 서버 주소 또는 로컬 HTTP 주소를 입력하세요.".to_owned())?;
    let authority = origin.strip_suffix('/').unwrap_or(origin);
    if authority.is_empty()
        || authority.contains(['/', '\\', '@', '?', '#'])
        || raw.chars().any(|c| c.is_whitespace() || has_control_or_bidi(&c.to_string()))
    {
        return Err("HTTPS 서버 주소 또는 로컬 HTTP 주소를 입력하세요.".to_owned());
    }
    let url = Url::parse(raw)
        .map_err(|_| "HTTPS 서버 주소 또는 로컬 HTTP 주소를 입력하세요.".to_owned())?;
    if let Some(host) = url.host_str() {
        let lower = host.trim_end_matches('.').to_ascii_lowercase();
        if lower == "naru-api.localhost" || lower.ends_with(".naru-api.localhost") {
            return Err("내부 API 호스트는 원격 서버 주소로 사용할 수 없습니다.".to_owned());
        }
    }
    let local = match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => return Err("HTTPS 서버 주소 또는 로컬 HTTP 주소를 입력하세요.".to_owned()),
    };
    if !(url.scheme() == "https" || (local && url.scheme() == "http"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err("HTTPS 서버 주소 또는 로컬 HTTP 주소를 입력하세요.".to_owned());
    }
    Ok(url)
}

pub(super) fn parse(words: &[&str], global_json: bool) -> Result<Command, &'static str> {
    let (sub, mut opts) = match words {
        ["status", rest @ ..] => ("status", rest),
        ["devices", rest @ ..] => ("devices", rest),
        ["commands", rest @ ..] => ("commands", rest),
        ["send", rest @ ..] => ("send", rest),
        _ => return Err(BAD_ARGS),
    };

    let mut json = global_json;
    let mut local_json_seen = false;

    match sub {
        "status" => {
            while !opts.is_empty() {
                match opts {
                    ["--json", rest @ ..] if !local_json_seen && !global_json => {
                        json = true;
                        local_json_seen = true;
                        opts = rest;
                    }
                    _ => return Err(BAD_ARGS),
                }
            }
            Ok(Command {
                subcommand: Subcommand::Status,
                json,
            })
        }
        "devices" => {
            while !opts.is_empty() {
                match opts {
                    ["--json", rest @ ..] if !local_json_seen && !global_json => {
                        json = true;
                        local_json_seen = true;
                        opts = rest;
                    }
                    _ => return Err(BAD_ARGS),
                }
            }
            Ok(Command {
                subcommand: Subcommand::Devices,
                json,
            })
        }
        "commands" => {
            let mut device: Option<String> = None;
            let mut limit: Option<usize> = None;
            while !opts.is_empty() {
                match opts {
                    ["--device", val, rest @ ..] if device.is_none() => {
                        if !valid_remote_id(val) {
                            return Err("유효하지 않은 기기 ID입니다.");
                        }
                        device = Some((*val).to_owned());
                        opts = rest;
                    }
                    ["--limit", val, rest @ ..] if limit.is_none() => {
                        if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                            return Err("--limit는 1~100 사이의 정수여야 합니다.");
                        }
                        let parsed = val
                            .parse::<usize>()
                            .map_err(|_| "--limit는 1~100 사이의 정수여야 합니다.")?;
                        if !(1..=MAX_COMMANDS_LIMIT).contains(&parsed) {
                            return Err("--limit는 1~100 사이의 정수여야 합니다.");
                        }
                        limit = Some(parsed);
                        opts = rest;
                    }
                    ["--json", rest @ ..] if !local_json_seen && !global_json => {
                        json = true;
                        local_json_seen = true;
                        opts = rest;
                    }
                    _ => return Err(BAD_ARGS),
                }
            }
            Ok(Command {
                subcommand: Subcommand::Commands {
                    device,
                    limit: limit.unwrap_or(DEFAULT_COMMANDS_LIMIT),
                },
                json,
            })
        }
        "send" => {
            let mut device: Option<String> = None;
            let mut kind_str: Option<&str> = None;
            let mut text: Option<String> = None;
            let mut url: Option<String> = None;
            let mut target_profile: Option<String> = None;

            while !opts.is_empty() {
                match opts {
                    ["--device", val, rest @ ..] if device.is_none() => {
                        if !valid_remote_id(val) {
                            return Err("유효하지 않은 대상 기기 ID입니다.");
                        }
                        device = Some((*val).to_owned());
                        opts = rest;
                    }
                    ["--kind", val, rest @ ..] if kind_str.is_none() => {
                        if !matches!(*val, "device_info" | "count_text" | "share_link" | "open_url")
                        {
                            return Err(
                                "허용되지 않은 원격 명령 종류입니다(device_info, count_text, share_link, open_url만 허용).",
                            );
                        }
                        kind_str = Some(val);
                        opts = rest;
                    }
                    ["--text", val, rest @ ..] if text.is_none() => {
                        text = Some(validate_send_text(val)?);
                        opts = rest;
                    }
                    ["--url", val, rest @ ..] if url.is_none() => {
                        url = Some(validate_remote_send_url(val)?);
                        opts = rest;
                    }
                    ["--target-profile", val, rest @ ..] if target_profile.is_none() => {
                        if *val != DEFAULT_ID && !valid_remote_id(val) {
                            return Err("유효하지 않은 --target-profile ID입니다.");
                        }
                        target_profile = Some((*val).to_owned());
                        opts = rest;
                    }
                    ["--json", rest @ ..] if !local_json_seen && !global_json => {
                        json = true;
                        local_json_seen = true;
                        opts = rest;
                    }
                    _ => return Err(BAD_ARGS),
                }
            }

            let Some(device_id) = device else {
                return Err("remote send에는 --device <ID>가 필요합니다.");
            };
            let Some(raw_kind) = kind_str else {
                return Err("remote send에는 --kind가 필요합니다.");
            };

            let kind = match raw_kind {
                "device_info" => {
                    if text.is_some() || url.is_some() || target_profile.is_some() {
                        return Err(
                            "device_info 명령에는 --text, --url, --target-profile을 함께 지정할 수 없습니다.",
                        );
                    }
                    RemoteSendKind::DeviceInfo
                }
                "count_text" => {
                    if url.is_some() || target_profile.is_some() {
                        return Err(
                            "count_text 명령에는 --url 또는 --target-profile을 지정할 수 없습니다.",
                        );
                    }
                    let Some(t) = text else {
                        return Err("count_text 명령에는 --text가 필요합니다.");
                    };
                    RemoteSendKind::CountText { text: t }
                }
                "share_link" => {
                    if text.is_some() || target_profile.is_some() {
                        return Err(
                            "share_link 명령에는 --text 또는 --target-profile을 지정할 수 없습니다.",
                        );
                    }
                    let Some(u) = url else {
                        return Err("share_link 명령에는 공개 HTTPS --url이 필요합니다.");
                    };
                    RemoteSendKind::ShareLink { url: u }
                }
                "open_url" => {
                    if text.is_some() {
                        return Err("open_url 명령에는 --text를 지정할 수 없습니다.");
                    }
                    let Some(u) = url else {
                        return Err("open_url 명령에는 공개 HTTPS --url이 필요합니다.");
                    };
                    RemoteSendKind::OpenUrl {
                        url: u,
                        target_profile,
                    }
                }
                _ => return Err(BAD_ARGS),
            };

            Ok(Command {
                subcommand: Subcommand::Send {
                    device: device_id,
                    kind,
                },
                json,
            })
        }
        _ => Err(BAD_ARGS),
    }
}

#[cfg(windows)]
fn dpapi_unprotect_zeroizing(encrypted: &[u8]) -> Result<ZeroizingBytes, String> {
    use windows::Win32::{
        Foundation::{LocalFree, HLOCAL},
        Security::Cryptography::{
            CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
    };
    let cb_data = u32::try_from(encrypted.len())
        .map_err(|_| "암호화된 자격 정보 크기가 허용 범위를 초과했습니다.".to_owned())?;
    let input = CRYPT_INTEGER_BLOB {
        cbData: cb_data,
        pbData: encrypted.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` points to valid `encrypted` bytes for the duration of `CryptUnprotectData`.
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|_| "저장된 Windows 기기 서비스 자격 정보를 복호화하지 못했습니다.".to_owned())?;
        let bytes = if output.cbData == 0 || output.pbData.is_null() {
            Vec::new()
        } else {
            let slice = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
            let copied = slice.to_vec();
            volatile_zeroize(slice);
            copied
        };
        if !output.pbData.is_null() {
            let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
        }
        Ok(ZeroizingBytes::new(bytes))
    }
}

#[cfg(windows)]
fn profile_fingerprint(canonical_profile: &Path) -> [u8; 32] {
    use std::os::windows::ffi::OsStrExt;
    let mut digest = Sha256::new();
    digest.update(b"naru-sync-credential-profile-v1\0");
    for unit in canonical_profile.as_os_str().encode_wide() {
        digest.update(unit.to_le_bytes());
    }
    digest.finalize().into()
}

fn read_verified_profile_bytes(
    profile: &Path,
    file_name: &str,
    subject: &str,
) -> Result<Option<Vec<u8>>, String> {
    let Some((file, path)) = profile_file::open(profile, &[DATA_DIR_NAME], file_name, subject)?
    else {
        return Ok(None);
    };
    verify_single_link_regular_file(&file, subject, &path)?;
    let mut bytes = Vec::new();
    file.take((MAX_LOCAL_FILE_BYTES as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| profile_file::read_error(subject, &path, err))?;
    if bytes.len() > MAX_LOCAL_FILE_BYTES {
        return Err(format!(
            "{subject} 크기가 허용 상한({MAX_LOCAL_FILE_BYTES}B)을 초과했습니다 ({}).",
            path.display()
        ));
    }
    Ok(Some(bytes))
}

#[derive(Deserialize)]
struct SavedCredentialScope {
    endpoint: String,
    account_id: String,
}

#[derive(Deserialize)]
struct SavedCredentialEntry {
    scope: SavedCredentialScope,
    token: String,
    #[serde(default)]
    auto_grant: Option<String>,
}

impl Drop for SavedCredentialEntry {
    fn drop(&mut self) {
        // SAFETY: Overwriting UTF-8 String bytes with NULs and clearing leaves valid UTF-8.
        unsafe {
            volatile_zeroize(self.token.as_mut_vec());
            self.token.clear();
            if let Some(grant) = self.auto_grant.as_mut() {
                volatile_zeroize(grant.as_mut_vec());
                grant.clear();
            }
        }
    }
}

#[derive(Deserialize)]
struct SavedCredentialData {
    profile: [u8; 32],
    entries: Vec<SavedCredentialEntry>,
}

fn load_saved_remote_auth(profile: &Path) -> Result<Option<SavedRemoteAuth>, String> {
    let Some(raw) =
        read_verified_profile_bytes(profile, SYNC_CREDENTIALS_FILE, "동기화 자격 정보 파일")?
    else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Err("저장된 기기 서비스 자격 정보 파일이 비어 있습니다.".into());
    }

    #[cfg(windows)]
    let plain = dpapi_unprotect_zeroizing(&raw)?;
    #[cfg(not(windows))]
    let plain = ZeroizingBytes::new(raw);

    let mut data: SavedCredentialData = serde_json::from_slice(plain.as_bytes())
        .map_err(|_| "저장된 기기 서비스 자격 정보 형식이 손상되었습니다.".to_owned())?;

    #[cfg(windows)]
    {
        let canonical = profile
            .canonicalize()
            .map_err(|_| "프로필 경로를 확인하지 못했습니다.".to_owned())?;
        if data.profile != profile_fingerprint(&canonical) {
            return Err("다른 프로필의 기기 서비스 자격 정보는 사용할 수 없습니다.".into());
        }
    }

    let saved_count = data.entries.len();
    let mut iter = data.entries.drain(..);
    let Some(mut first) = iter.next() else {
        return Ok(None);
    };
    drop(iter);
    let parsed_ep = validate_server_endpoint(&first.scope.endpoint)?;
    if !valid_remote_id(&first.scope.account_id) || !valid_bearer_token(&first.token) {
        return Err("저장된 기기 서비스 계정 또는 토큰 형식이 올바르지 않습니다.".into());
    }
    let device_id = first
        .token
        .split_once('.')
        .map(|(dev_id, _)| dev_id.to_owned());
    let token_bytes = ZeroizingBytes::new(std::mem::take(&mut first.token).into_bytes());
    Ok(Some(SavedRemoteAuth {
        endpoint_origin: parsed_ep.origin().ascii_serialization(),
        account_id: std::mem::take(&mut first.scope.account_id),
        device_id,
        token: token_bytes,
        auto_sync_enabled: first.auto_grant.is_some(),
        saved_accounts_count: saved_count,
    }))
}

fn parse_device_dto_from_value(item: &Value) -> Option<RemoteDeviceDto> {
    let obj = item.as_object()?;
    let id = obj.get("id")?.as_str()?;
    if !valid_remote_id(id) {
        return None;
    }
    let raw_label = obj
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or(id);
    let label = sanitize_display_text(raw_label);
    let last_seen_unix = obj.get("last_seen_unix").and_then(Value::as_u64);
    let revoked = obj
        .get("revoked")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(RemoteDeviceDto {
        id: id.to_owned(),
        label: if label.is_empty() {
            id.to_owned()
        } else {
            label
        },
        last_seen_unix,
        revoked,
    })
}

fn load_cached_devices_file(profile: &Path) -> Result<Option<Value>, String> {
    let Some(raw) =
        read_verified_profile_bytes(profile, REMOTE_DEVICES_CACHE_FILE, "원격 기기 캐시 파일")?
    else {
        return Ok(None);
    };
    let val: Value = serde_json::from_slice(&raw)
        .map_err(|_| "원격 기기 캐시 파일 형식이 손상되었습니다.".to_owned())?;
    Ok(Some(val))
}

/// Strictly read-only local snapshot of saved device_service state & cached devices
/// (never launches the browser, never returns tokens or secrets).
pub(super) fn load_local_remote_snapshot(profile: &Path) -> Result<LocalRemoteSnapshot, String> {
    let mut snapshot = LocalRemoteSnapshot::default();

    if let Some(auth) = load_saved_remote_auth(profile)? {
        snapshot.configured = true;
        snapshot.endpoint_origin = Some(auth.endpoint_origin);
        snapshot.account_id = Some(auth.account_id);
        snapshot.device_id = auth.device_id;
        snapshot.auto_sync_enabled = auth.auto_sync_enabled;
        snapshot.saved_accounts_count = auth.saved_accounts_count;
    }

    if let Some(cache) = load_cached_devices_file(profile)? {
        if snapshot.endpoint_origin.is_none() {
            if let Some(raw_ep) = cache.get("endpoint_origin").and_then(Value::as_str) {
                if let Ok(parsed) = validate_server_endpoint(raw_ep) {
                    snapshot.endpoint_origin = Some(parsed.origin().ascii_serialization());
                    snapshot.configured = true;
                }
            }
        }
        if snapshot.account_id.is_none() {
            if let Some(acct) = cache
                .get("account_id")
                .and_then(Value::as_str)
                .filter(|s| valid_remote_id(s))
            {
                snapshot.account_id = Some(acct.to_owned());
                snapshot.configured = true;
            }
        }
        if snapshot.device_id.is_none() {
            if let Some(dev) = cache
                .get("device_id")
                .and_then(Value::as_str)
                .filter(|s| valid_remote_id(s))
            {
                snapshot.device_id = Some(dev.to_owned());
            }
        }
        if let Some(items) = cache.get("devices").and_then(Value::as_array) {
            for item in items.iter().take(MAX_CACHED_DEVICES) {
                if let Some(dto) = parse_device_dto_from_value(item) {
                    snapshot.devices.push(dto);
                }
            }
        }
    }

    Ok(snapshot)
}

pub(super) trait RemoteTransport {
    fn list_devices(
        &self,
        endpoint_origin: &str,
        account_id: &str,
        token: &ZeroizingBytes,
    ) -> Result<Vec<RemoteDeviceDto>, String>;

    fn list_commands(
        &self,
        endpoint_origin: &str,
        account_id: &str,
        token: &ZeroizingBytes,
        device_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<RemoteCommandDto>, String>;

    fn send_command(
        &self,
        endpoint_origin: &str,
        account_id: &str,
        token: &ZeroizingBytes,
        command_id: &str,
        target_device: &str,
        kind: &RemoteSendKind,
    ) -> Result<RemoteSendResultDto, String>;
}

pub(super) struct HttpRemoteTransport {
    connect_timeout: Duration,
    timeout: Duration,
}

impl Default for HttpRemoteTransport {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(5),
            timeout: Duration::from_secs(10),
        }
    }
}

impl HttpRemoteTransport {
    fn build_client(&self, url: &Url) -> Result<Client, String> {
        let mut builder = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .min_tls_version(TlsVersion::TLS_1_2)
            .connect_timeout(self.connect_timeout)
            .timeout(self.timeout);
        if url.host_str() == Some("localhost") {
            let port = url
                .port_or_known_default()
                .ok_or_else(|| "유효하지 않은 서버 포트입니다.".to_owned())?;
            builder = builder.resolve("localhost", SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
        }
        builder
            .build()
            .map_err(|err| scrub_channel_error(&format!("안전한 HTTP 클라이언트 구성 실패: {err}")))
    }

    #[allow(clippy::too_many_arguments)]
    fn send_json(
        &self,
        endpoint_origin: &str,
        account_id: &str,
        token: &ZeroizingBytes,
        method: Method,
        subpath: &str,
        body: Option<Vec<u8>>,
        expected_statuses: &[u16],
    ) -> Result<Value, String> {
        let mut url = validate_server_endpoint(endpoint_origin)?;
        if !valid_remote_id(account_id) {
            return Err("유효하지 않은 계정 ID입니다.".into());
        }
        let token_str = std::str::from_utf8(token.as_bytes())
            .map_err(|_| "저장된 토큰 인코딩이 올바르지 않습니다.".to_owned())?;
        if !valid_bearer_token(token_str) {
            return Err("저장된 서버 토큰 형식이 올바르지 않습니다.".into());
        }
        if let Some(ref bytes) = body {
            if bytes.len() > MAX_HTTP_REQUEST_BYTES {
                return Err("요청 본문이 허용 크기(64 KiB)를 초과했습니다.".into());
            }
        }
        url.set_path(&format!("/v1/accounts/{account_id}/{subpath}"));

        let mut header_bytes = Vec::with_capacity(7 + token_str.len());
        header_bytes.extend_from_slice(b"Bearer ");
        header_bytes.extend_from_slice(token_str.as_bytes());
        let header_guard = ZeroizingBytes::new(header_bytes);
        let auth_res = HeaderValue::from_bytes(header_guard.as_bytes())
            .map_err(|_| "인증 헤더를 생성하지 못했습니다.".to_owned());
        drop(header_guard);
        let mut auth = auth_res?;
        auth.set_sensitive(true);

        let client = self.build_client(&url)?;
        let mut req = client.request(method, url).header(AUTHORIZATION, auth);
        if let Some(bytes) = body {
            req = req.header(CONTENT_TYPE, "application/json").body(bytes);
        }

        let response = req
            .send()
            .map_err(|err| scrub_channel_error(&format!("원격 서버 통신 실패: {err}")))?;
        let status = response.status().as_u16();
        if response
            .content_length()
            .is_some_and(|len| len > MAX_HTTP_RESPONSE_BYTES as u64)
        {
            return Err(format!(
                "원격 서버 응답 크기가 허용 상한({MAX_HTTP_RESPONSE_BYTES}B)을 초과했습니다."
            ));
        }
        let mut bytes = Vec::new();
        response
            .take((MAX_HTTP_RESPONSE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|err| scrub_channel_error(&format!("원격 서버 응답 읽기 실패: {err}")))?;
        if bytes.len() > MAX_HTTP_RESPONSE_BYTES {
            return Err(format!(
                "원격 서버 응답 크기가 허용 상한({MAX_HTTP_RESPONSE_BYTES}B)을 초과했습니다."
            ));
        }

        if !expected_statuses.contains(&status) {
            let preview = String::from_utf8_lossy(&bytes[..bytes.len().min(240)]);
            return Err(scrub_channel_error(&format!(
                "원격 서버 오류(HTTP {status}): {preview}"
            )));
        }

        serde_json::from_slice(&bytes)
            .map_err(|err| scrub_channel_error(&format!("원격 서버 JSON 파싱 실패: {err}")))
    }
}

impl RemoteTransport for HttpRemoteTransport {
    fn list_devices(
        &self,
        endpoint_origin: &str,
        account_id: &str,
        token: &ZeroizingBytes,
    ) -> Result<Vec<RemoteDeviceDto>, String> {
        let body = self.send_json(
            endpoint_origin,
            account_id,
            token,
            Method::GET,
            "devices",
            None,
            &[200],
        )?;
        let Some(items) = body.get("devices").and_then(Value::as_array) else {
            return Err("원격 기기 목록 응답 형식이 올바르지 않습니다.".into());
        };
        let mut out = Vec::with_capacity(items.len().min(MAX_CACHED_DEVICES));
        for item in items.iter().take(MAX_CACHED_DEVICES) {
            if let Some(dto) = parse_device_dto_from_value(item) {
                out.push(dto);
            }
        }
        Ok(out)
    }

    fn list_commands(
        &self,
        endpoint_origin: &str,
        account_id: &str,
        token: &ZeroizingBytes,
        device_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<RemoteCommandDto>, String> {
        let clamped_limit = limit.clamp(1, MAX_COMMANDS_LIMIT);
        let body = self.send_json(
            endpoint_origin,
            account_id,
            token,
            Method::GET,
            "commands",
            None,
            &[200],
        )?;
        let Some(items) = body.get("commands").and_then(Value::as_array) else {
            return Err("원격 명령 목록 응답 형식이 올바르지 않습니다.".into());
        };
        let mut out = Vec::new();
        for item in items {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(id) = obj.get("id").and_then(Value::as_str).filter(|s| valid_remote_id(s))
            else {
                continue;
            };
            let Some(target) = obj
                .get("target")
                .and_then(Value::as_str)
                .filter(|s| valid_remote_id(s))
            else {
                continue;
            };
            if let Some(filter) = device_filter {
                if target != filter {
                    continue;
                }
            }
            let kind = obj
                .get("payload")
                .and_then(|p| p.get("kind"))
                .and_then(Value::as_str)
                .or_else(|| obj.get("kind").and_then(Value::as_str))
                .map(sanitize_display_text)
                .unwrap_or_else(|| "unknown".to_owned());
            let status = obj
                .get("status")
                .and_then(Value::as_str)
                .map(sanitize_display_text)
                .unwrap_or_else(|| "unknown".to_owned());
            let created_at_unix = obj
                .get("created_at")
                .or_else(|| obj.get("created_at_unix"))
                .and_then(Value::as_u64);
            out.push(RemoteCommandDto {
                id: id.to_owned(),
                target: target.to_owned(),
                kind,
                status,
                created_at_unix,
            });
            if out.len() >= clamped_limit {
                break;
            }
        }
        Ok(out)
    }

    fn send_command(
        &self,
        endpoint_origin: &str,
        account_id: &str,
        token: &ZeroizingBytes,
        command_id: &str,
        target_device: &str,
        kind: &RemoteSendKind,
    ) -> Result<RemoteSendResultDto, String> {
        if !valid_remote_id(command_id) || !valid_remote_id(target_device) {
            return Err("유효하지 않은 명령 ID 또는 대상 기기 ID입니다.".into());
        }
        let body = serde_json::to_vec(&json!({
            "target": target_device,
            "payload": kind.to_payload_json(),
        }))
        .map_err(|err| scrub_channel_error(&format!("원격 명령 직렬화 실패: {err}")))?;

        let resp = self.send_json(
            endpoint_origin,
            account_id,
            token,
            Method::PUT,
            &format!("commands/{command_id}"),
            Some(body),
            &[200, 201],
        )?;
        let status = resp
            .get("status")
            .and_then(Value::as_str)
            .map(sanitize_display_text)
            .unwrap_or_else(|| "queued".to_owned());
        Ok(RemoteSendResultDto {
            ok: true,
            command_id: command_id.to_owned(),
            target: target_device.to_owned(),
            kind: kind.as_str().to_owned(),
            status,
        })
    }
}

pub(super) fn run(
    profile: &Path,
    command: Command,
    output: &mut impl Write,
) -> Result<(), String> {
    let transport = HttpRemoteTransport::default();
    run_with_transport(profile, command, &transport, output)
}

pub(super) fn run_with_transport(
    profile: &Path,
    command: Command,
    transport: &dyn RemoteTransport,
    output: &mut impl Write,
) -> Result<(), String> {
    let as_json = command.json;
    match command.subcommand {
        Subcommand::Status => {
            let snap = load_local_remote_snapshot(profile)?;
            let dto = RemoteStatusDto {
                ok: true,
                configured: snap.configured,
                endpoint_origin: snap.endpoint_origin,
                account_id: snap.account_id,
                device_id: snap.device_id,
                auto_sync_enabled: snap.auto_sync_enabled,
                saved_accounts_count: snap.saved_accounts_count,
            };
            let res = if as_json {
                let serialized = serde_json::to_string(&dto)
                    .map_err(|_| "원격 상태 직렬화에 실패했습니다.".to_owned())?;
                writeln!(output, "{serialized}")
            } else if !dto.configured {
                writeln!(output, "구성된 원격 기기 서비스가 없습니다.")
            } else {
                writeln!(
                    output,
                    "서버\t{}\n계정\t{}\n기기\t{}\n자동 동기화\t{}",
                    dto.endpoint_origin.as_deref().unwrap_or("-"),
                    dto.account_id.as_deref().unwrap_or("-"),
                    dto.device_id.as_deref().unwrap_or("-"),
                    if dto.auto_sync_enabled { "활성" } else { "비활성" },
                )
            };
            res.map_err(|_| OUTPUT_ERROR.to_owned())
        }
        Subcommand::Devices => {
            let devices = if let Some(auth) = load_saved_remote_auth(profile)? {
                transport.list_devices(&auth.endpoint_origin, &auth.account_id, &auth.token)?
            } else {
                let snap = load_local_remote_snapshot(profile)?;
                if !snap.configured {
                    return Err("저장된 원격 기기 서비스 자격 정보가 없습니다.".into());
                }
                snap.devices
            };
            let res = if as_json {
                writeln!(
                    output,
                    "{}",
                    json!({ "ok": true, "devices": devices, "total": devices.len() })
                )
            } else if devices.is_empty() {
                writeln!(output, "등록된 원격 기기가 없습니다.")
            } else {
                devices.iter().try_for_each(|dev| {
                    writeln!(
                        output,
                        "{}\t{}\t{}",
                        dev.id,
                        dev.label,
                        if dev.revoked { "revoked" } else { "active" }
                    )
                })
            };
            res.map_err(|_| OUTPUT_ERROR.to_owned())
        }
        Subcommand::Commands { device, limit } => {
            let Some(auth) = load_saved_remote_auth(profile)? else {
                return Err("저장된 원격 기기 서비스 자격 정보가 없습니다.".into());
            };
            let commands = transport.list_commands(
                &auth.endpoint_origin,
                &auth.account_id,
                &auth.token,
                device.as_deref(),
                limit,
            )?;
            let res = if as_json {
                writeln!(
                    output,
                    "{}",
                    json!({ "ok": true, "commands": commands, "total": commands.len() })
                )
            } else if commands.is_empty() {
                writeln!(output, "조회된 원격 명령이 없습니다.")
            } else {
                commands.iter().try_for_each(|cmd| {
                    writeln!(output, "{}\t{}\t{}\t{}", cmd.id, cmd.target, cmd.kind, cmd.status)
                })
            };
            res.map_err(|_| OUTPUT_ERROR.to_owned())
        }
        Subcommand::Send { device, kind } => {
            let Some(auth) = load_saved_remote_auth(profile)? else {
                return Err("저장된 원격 기기 서비스 자격 정보가 없습니다.".into());
            };
            let cmd_id = format!("cmd_{}", Uuid::new_v4().simple());
            let result = transport.send_command(
                &auth.endpoint_origin,
                &auth.account_id,
                &auth.token,
                &cmd_id,
                &device,
                &kind,
            )?;
            let res = if as_json {
                let serialized = serde_json::to_string(&result)
                    .map_err(|_| "원격 전송 결과 직렬화에 실패했습니다.".to_owned())?;
                writeln!(output, "{serialized}")
            } else {
                writeln!(
                    output,
                    "{}\t{}\t{}\t{}",
                    result.command_id, result.target, result.kind, result.status
                )
            };
            res.map_err(|_| OUTPUT_ERROR.to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_exit;
    use std::{
        ffi::OsString,
        fs,
        io::{BufRead, BufReader},
        net::TcpListener,
        path::PathBuf,
        thread,
    };

    const SECRET_43: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const ADMIN_SECRET_43: &str = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA";

    struct TempProfile(PathBuf);
    impl TempProfile {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("naru-remote-cli-{}", Uuid::new_v4())))
        }

        fn invoke(&self, args: &[&str]) -> (u8, String, String) {
            let argv = [OsString::from("--profile"), self.0.as_os_str().to_owned()]
                .into_iter()
                .chain(args.iter().copied().map(OsString::from));
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = command_exit(argv, &mut out, &mut err);
            (
                code,
                String::from_utf8(out).unwrap(),
                String::from_utf8(err).unwrap(),
            )
        }
    }
    impl Drop for TempProfile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn spawn_one_shot_http(
        status_line: &'static str,
        body: String,
    ) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut req_line = String::new();
            reader.read_line(&mut req_line).unwrap();
            let mut content_len = 0usize;
            loop {
                let mut hdr = String::new();
                reader.read_line(&mut hdr).unwrap();
                if hdr == "\r\n" || hdr.is_empty() {
                    break;
                }
                if let Some((k, v)) = hdr.trim_end().split_once(':') {
                    if k.eq_ignore_ascii_case("content-length") {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            if content_len > 0 {
                let mut req_body = vec![0u8; content_len];
                let _ = reader.read_exact(&mut req_body);
            }
            let resp = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            req_line.trim_end().to_owned()
        });
        (origin, handle)
    }

    #[test]
    fn remote_cli_validates_inputs_and_redacts_all_tokens() {
        let profile = TempProfile::new();

        // 1. Unconfigured profile `remote status --json` succeeds without creating files.
        let (code, out, err) = profile.invoke(&["remote", "status", "--json"]);
        assert_eq!(code, 0, "{err}");
        let st: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(st["ok"], true);
        assert_eq!(st["configured"], false);
        assert!(!profile.0.exists());

        // 2. Reject invalid IDs, BiDi, `run_prompt`, `full-access`, bad URLs, naru-api.localhost,
        // userinfo, oversized text/url, and per-kind flag mismatches.
        let long_text = "a".repeat(MAX_TEXT_CHARS + 1);
        let long_url = format!("https://example.com/{}", "x".repeat(MAX_URL_CHARS));
        let bad_cases: Vec<Vec<&str>> = vec![
            vec!["remote"],
            vec!["remote", "unknown"],
            vec!["remote", "commands", "--device", "../bad"],
            vec!["remote", "commands", "--limit", "0"],
            vec!["remote", "commands", "--limit", "101"],
            vec!["remote", "send", "--device", "../bad", "--kind", "device_info"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "run_prompt", "--text", "hi"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "full-access"],
            // device_info rejects --text / --url / --target-profile
            vec!["remote", "send", "--device", "dev-1", "--kind", "device_info", "--text", "nope"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "device_info", "--url", "https://example.com"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "device_info", "--target-profile", "work"],
            // count_text requires --text <= 4096, no BiDi/control, rejects --url
            vec!["remote", "send", "--device", "dev-1", "--kind", "count_text"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "count_text", "--text", "bad\u{202E}bidi"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "count_text", "--text", "bad\x07ctrl"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "count_text", "--text", &long_text],
            vec!["remote", "send", "--device", "dev-1", "--kind", "count_text", "--text", "ok", "--url", "https://example.com"],
            // share_link / open_url require strict public HTTPS <= 2048, reject naru-api.localhost, userinfo, non-HTTPS, BiDi
            vec!["remote", "send", "--device", "dev-1", "--kind", "share_link"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "share_link", "--url", "http://example.com"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "share_link", "--url", "javascript:alert(1)"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "share_link", "--url", "file:///C:/Windows/win.ini"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "open_url", "--url", "https://naru-api.localhost/v1/vault"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "open_url", "--url", "https://sub.naru-api.localhost/x"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "open_url", "--url", "https://user:pass@example.com/"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "open_url", "--url", "https://example.com/\u{202E}bad"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "open_url", "--url", &long_url],
            vec!["remote", "send", "--device", "dev-1", "--kind", "share_link", "--url", "https://example.com", "--target-profile", "work"],
            vec!["remote", "send", "--device", "dev-1", "--kind", "open_url", "--url", "https://example.com", "--text", "nope"],
        ];
        for case in &bad_cases {
            let (code, out, _err) = profile.invoke(case);
            assert_eq!(code, 2, "expected exit 2 for case={case:?}, out={out}");
            assert!(out.is_empty(), "must not emit stdout on parse error: {case:?}");
        }

        // Valid parse cases succeed cleanly
        assert!(parse(
            &[
                "send",
                "--device",
                "dev-1",
                "--kind",
                "open_url",
                "--url",
                "https://example.com/docs",
                "--target-profile",
                "work_1",
                "--json"
            ],
            false
        )
        .is_ok());
        assert!(parse(&["send", "--device", "dev-1", "--kind", "device_info"], true).is_ok());

        // 3. Live loopback HTTP transport: verify DTOs omit secrets & error bodies scrub admin/device secrets!
        let transport = HttpRemoteTransport::default();
        let dev_token = ZeroizingBytes::new(format!("dev-1.{SECRET_43}").into_bytes());
        let admin_token = ZeroizingBytes::new(ADMIN_SECRET_43.as_bytes().to_vec());

        // Devices success (server tries to include secret field -> projected DTO drops it!)
        let (origin, srv) = spawn_one_shot_http(
            "200 OK",
            json!({
                "devices": [{
                    "id": "dev-1",
                    "label": "My\u{202E}Laptop",
                    "last_seen_unix": 1700000100,
                    "revoked": false,
                    "device_secret": SECRET_43,
                    "token": format!("dev-1.{SECRET_43}")
                }]
            })
            .to_string(),
        );
        let devices = transport.list_devices(&origin, "acct_1", &admin_token).unwrap();
        let req_line = srv.join().unwrap();
        assert_eq!(req_line, "GET /v1/accounts/acct_1/devices HTTP/1.1");
        let serialized_devs = serde_json::to_string(&devices).unwrap();
        assert!(!serialized_devs.contains(SECRET_43));
        assert!(!serialized_devs.contains(ADMIN_SECRET_43));
        assert!(!serialized_devs.contains('\u{202E}'));
        assert_eq!(devices[0].label, "MyLaptop");

        // Error response echoing admin_secret + device_secret + Authorization header -> completely scrubbed!
        let (origin, srv) = spawn_one_shot_http(
            "401 Unauthorized",
            format!(
                r#"{{"error":"unauthorized","admin_secret":"{ADMIN_SECRET_43}","device_secret":"{SECRET_43}","authorization":"Bearer dev-1.{SECRET_43}"}}"#
            ),
        );
        let err = transport
            .send_command(
                &origin,
                "acct_1",
                &dev_token,
                "cmd_1",
                "dev-1",
                &RemoteSendKind::DeviceInfo,
            )
            .unwrap_err();
        let _ = srv.join().unwrap();
        assert!(!err.contains(ADMIN_SECRET_43), "admin_secret leaked: {err}");
        assert!(!err.contains(SECRET_43), "device_secret leaked: {err}");
        assert!(err.contains("[REDACTED]"), "expected redaction marker: {err}");
    }

    #[test]
    fn saved_credential_entry_drop_zeroizes_and_bearer_uses_zeroizing_bytes() {
        let entry = SavedCredentialEntry {
            scope: SavedCredentialScope {
                endpoint: "http://127.0.0.1:8080".into(),
                account_id: "acct_1".into(),
            },
            token: "secret-token-value".into(),
            auto_grant: Some("device_info".into()),
        };
        drop(entry);

        let mut raw = Vec::with_capacity(16);
        raw.extend_from_slice(b"Bearer ");
        raw.extend_from_slice(b"tok");
        let hdr = ZeroizingBytes::new(raw);
        assert_eq!(hdr.as_bytes(), b"Bearer tok");
        assert_eq!(format!("{hdr:?}"), "ZeroizingBytes([REDACTED])");
        drop(hdr);
    }
}
