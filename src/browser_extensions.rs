//! Profile-managed Manifest V3 external Chrome extension registry (`Phase 2 P2-1`).
//!
//! Security invariants:
//! - Strictly validates `manifest_version == 3`, bounded `manifest.json` (depth <= 32, <= 512 KiB),
//!   anti-reparse regular-file checks, and safe relative popup paths.
//! - Unconditionally rejects any extension targeting `naru-api.localhost`, `naru.localhost`, or
//!   colliding with the built-in shell extension ID (`gpeoaafiehpfjmacmkloaghjnndnfjok`).
//! - Never enables OS-level registry sideloading (`extensions.block_external_extensions = true` stays intact);
//!   only extensions explicitly registered by the user in `<profile>/naru/extensions.json` are loaded.

use crate::channels::{is_bidi_or_format_char, resolve_and_verify_public_https_url};
use base64::Engine as _;
use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use reqwest::tls::Version as TlsVersion;
#[cfg(windows)]
use ring::signature;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Cursor, Read, Write};
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;
use zip::{CompressionMethod, ZipArchive};

pub const EXTENSIONS_FILE: &str = "extensions.json";
pub const SCHEMA_VERSION: u8 = 1;
pub const MAX_MANAGED_EXTENSIONS: usize = 32;
pub const MAX_MANIFEST_BYTES: usize = 512 * 1024;
pub const MAX_REGISTRY_BYTES: usize = 512 * 1024;
pub const MAX_MANIFEST_JSON_DEPTH: usize = 32;
pub const MAX_REQUEST_BYTES: usize = 16 * 1024;
pub const MAX_CRX_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_CRX_HEADER_BYTES: usize = 64 * 1024;
pub const MAX_CRX_ENTRIES: usize = 2048;
pub const MAX_CRX_ENTRY_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_CRX_TOTAL_UNCOMPRESSED: u64 = 64 * 1024 * 1024;
pub const CWS_CRX_ENDPOINT_HOST: &str = "clients2.google.com";
pub const CHROME_WEB_STORE_URL: &str = "https://chromewebstore.google.com/";
pub const SHELL_EXTENSION_ID: &str = "gpeoaafiehpfjmacmkloaghjnndnfjok";
pub const UNSUPPORTED_ACTION: &str = "unsupported_action";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionSource {
    #[default]
    Unpacked,
    Cws,
    CrxFile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionCommandBinding {
    pub command_name: String,
    #[serde(default)]
    pub suggested_key: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedExtension {
    pub id: String,
    pub path: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub enabled: bool,
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub popup_path: Option<String>,
    #[serde(default)]
    pub action_title: String,
    #[serde(default)]
    pub user_shortcut: String,
    #[serde(default)]
    pub commands: Vec<ExtensionCommandBinding>,
    #[serde(default)]
    pub host_permissions: Vec<String>,
    pub added_at_ms: u64,
    #[serde(default)]
    pub source: ExtensionSource,
    #[serde(default)]
    pub last_checked_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_dir: Option<String>,
}

impl ManagedExtension {
    pub fn supports_action_shortcut(&self) -> bool {
        is_valid_extension_id(&self.id)
            && self.id != SHELL_EXTENSION_ID
            && self
                .popup_path
                .as_deref()
                .and_then(sanitize_relative_popup_path)
                .is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedToolbarExtension {
    pub id: String,
    pub name: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub popup_url: Option<String>,
    pub shortcut: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExtensionsRegistry {
    version: u8,
    #[serde(default)]
    extensions: Vec<ManagedExtension>,
}

impl Default for ExtensionsRegistry {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            extensions: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExtensionApiRequest {
    List {},
    ListPinned {},
    AddUnpacked { path: String },
    InstallCws { id_or_url: String },
    InstallCrxFile { path: String },
    UpdateCws { id: String },
    SetEnabled { id: String, enabled: bool },
    SetPinned { id: String, pinned: bool },
    SetShortcut { id: String, shortcut: String },
    Remove { id: String },
}

impl ExtensionApiRequest {
    pub fn parse(body: &[u8]) -> Result<Self, String> {
        if body.len() > MAX_REQUEST_BYTES {
            return Err("확장 프로그램 요청 본문이 너무 큽니다.".to_string());
        }
        serde_json::from_slice(body)
            .map_err(|err| format!("확장 프로그램 요청 형식이 올바르지 않습니다: {err}"))
    }
}

fn profile_lock(profile_dir: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let key = fs::canonicalize(profile_dir).unwrap_or_else(|_| profile_dir.to_path_buf());
    let map = LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(guard.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

fn sanitize_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|&c| !c.is_control() && !is_bidi_or_format_char(c))
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

fn has_reparse_flag(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT_FLAG: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT_FLAG) != 0 {
            return true;
        }
    }
    false
}

fn verify_json_depth(raw: &[u8], max_bytes: usize, max_depth: usize) -> Result<(), String> {
    if raw.is_empty() || raw.len() > max_bytes {
        return Err("매니페스트 또는 레지스트리 파일 크기가 허용 상한을 초과했습니다.".to_string());
    }
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    for &b in raw {
        if in_string {
            if escaped {
                escaped = false;
                continue;
            }
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth = depth.saturating_add(1);
                if depth > max_depth {
                    return Err("JSON 중첩 깊이가 상한을 초과했습니다.".to_string());
                }
            }
            b'}' | b']' => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| "JSON 괄호 구조가 올바르지 않습니다.".to_string())?;
            }
            _ => {}
        }
    }
    if in_string || depth != 0 {
        return Err("JSON 구조가 완결되지 않았습니다.".to_string());
    }
    Ok(())
}

fn read_regular_json_bounded(path: &Path, max_bytes: usize) -> Result<Option<Vec<u8>>, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("파일 메타데이터 확인 실패: {e}")),
    };
    if !meta.is_file() || has_reparse_flag(&meta) {
        return Err("심볼릭 링크나 비정상 파일은 확장 경로로 허용되지 않습니다.".to_string());
    }
    if meta.len() > max_bytes as u64 {
        return Err("파일 크기가 허용 상한을 초과했습니다.".to_string());
    }
    let file = open_no_reparse_readonly(path)?;
    let fmeta = file.metadata().map_err(|e| format!("열린 파일 확인 실패: {e}"))?;
    if !fmeta.is_file() || has_reparse_flag(&fmeta) || fmeta.len() > max_bytes as u64 {
        return Err("열린 확장 파일 보안 검증에 실패했습니다.".to_string());
    }
    let mut buf = Vec::new();
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("파일 읽기 실패: {e}"))?;
    if buf.len() > max_bytes {
        return Err("파일 바이트 수가 허용 상한을 초과했습니다.".to_string());
    }
    Ok(Some(buf))
}

fn open_no_reparse_readonly(path: &Path) -> Result<File, String> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT_FLAG: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT_FLAG);
    }
    opts.open(path)
        .map_err(|e| format!("확장 파일 열기에 실패했습니다: {e}"))
}

fn derive_extension_id_from_path(canonical_path: &Path) -> String {
    #[cfg(windows)]
    let raw_bytes: Vec<u8> = {
        use std::os::windows::ffi::OsStrExt;
        // Chromium on Windows computes unpacked extension IDs from UTF-16LE wide path bytes.
        let s = canonical_path.to_string_lossy();
        let cleaned = s.strip_prefix(r"\\?\").unwrap_or(&s);
        std::ffi::OsStr::new(cleaned)
            .encode_wide()
            .flat_map(|u| u.to_le_bytes())
            .collect()
    };
    #[cfg(not(windows))]
    let raw_bytes: Vec<u8> = canonical_path.to_string_lossy().as_bytes().to_vec();

    let hash = Sha256::digest(&raw_bytes);
    let mut id = String::with_capacity(32);
    for &b in hash.iter().take(16) {
        id.push(char::from(b'a' + ((b >> 4) & 0x0F)));
        id.push(char::from(b'a' + (b & 0x0F)));
    }
    id
}

/// Validates a Chromium unpacked extension id (`32` ASCII letters `'a'..='p'`).
pub fn is_valid_extension_id(raw: &str) -> bool {
    raw.len() == 32 && raw.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

fn sanitize_relative_popup_path(raw: &str) -> Option<String> {
    let trimmed = sanitize_text(raw, 200);
    if trimmed.is_empty() || trimmed.contains("://") || trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return None;
    }
    let clean = trimmed.trim_start_matches("./").replace('\\', "/");
    let mut segs = Vec::new();
    for comp in Path::new(&clean).components() {
        match comp {
            Component::Normal(s) => {
                let st = s.to_str()?;
                if st.is_empty() || st.contains('\0') {
                    return None;
                }
                segs.push(st.to_string());
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    if segs.is_empty() {
        None
    } else {
        Some(segs.join("/"))
    }
}

fn next_unique_suffix() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    format!("{}-{}", unix_ms(), SEQ.fetch_add(1, AtomicOrdering::Relaxed))
}

fn validate_local_extension_dir(dir: &Path) -> Result<PathBuf, String> {
    let raw = dir.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 260
        || trimmed.contains(',')
        || trimmed.chars().any(char::is_control)
    {
        return Err("확장 폴더 경로 형식이 올바르지 않거나 쉼표(,)가 포함되어 있습니다.".to_string());
    }
    if trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return Err("네트워크(UNC) 또는 디바이스 경로는 허용되지 않습니다.".to_string());
    }
    let path = Path::new(trimmed);
    let mut comps = path.components();
    let has_disk_prefix = matches!(
        comps.next(),
        Some(std::path::Component::Prefix(p))
            if matches!(p.kind(), std::path::Prefix::Disk(_))
    );
    let has_root_dir = matches!(comps.next(), Some(std::path::Component::RootDir));
    if !has_disk_prefix || !has_root_dir {
        return Err("로컬 드라이브 절대 경로만 확장 폴더로 지정할 수 있습니다.".to_string());
    }
    if let Some((_, rest)) = trimmed.split_once(':') {
        if rest.contains(':') {
            return Err("NTFS 대체 데이터 스트림(:) 경로는 허용되지 않습니다.".to_string());
        }
    }
    for comp in path.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return Err("상위 경로(..) 이동은 허용되지 않습니다.".to_string());
        }
    }
    Ok(path.to_path_buf())
}

fn is_numeric_or_obfuscated_ip_host(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    if host.parse::<u128>().is_ok() {
        return true;
    }
    if host.starts_with("0x") && host.len() > 2 && host[2..].bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() <= 4
        && !parts.is_empty()
        && parts.iter().all(|p| {
            !p.is_empty()
                && ((p.starts_with("0x") && p.len() > 2 && p[2..].bytes().all(|b| b.is_ascii_hexdigit()))
                    || p.bytes().all(|b| b.is_ascii_digit()))
        })
}

fn is_forbidden_host_pattern(pattern: &str) -> bool {
    let lower = pattern.trim().to_ascii_lowercase();
    if lower.is_empty()
        || lower == "<all_urls>"
        || lower.starts_with("chrome://")
        || lower.starts_with("chrome-untrusted://")
        || lower.starts_with("chrome-extension://")
        || lower.starts_with("devtools://")
        || lower.starts_with("view-source:")
        || lower.starts_with("file://")
        || lower.contains("://*/")
        || lower.contains("naru-api.localhost")
        || lower.contains("naru.localhost")
        || lower.contains(".localhost")
    {
        return true;
    }
    let Some((_, rest)) = lower.split_once("://") else {
        return false;
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority == "*" {
        return true;
    }
    let host_only = if authority.starts_with('[') {
        authority
            .split_once(']')
            .map(|(h, _)| format!("{h}]"))
            .unwrap_or_else(|| authority.to_string())
    } else {
        authority
            .split(':')
            .next()
            .unwrap_or(authority)
            .trim_end_matches('.')
            .to_string()
    };
    if host_only.is_empty()
        || host_only == "*"
        || host_only == "localhost"
        || host_only.ends_with(".localhost")
    {
        return true;
    }
    let bare_ip = host_only
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&host_only);
    if let Ok(ip) = bare_ip.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified() || v4.is_link_local(),
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.to_ipv4_mapped()
                        .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified() || v4.is_link_local())
            }
        };
    }
    is_numeric_or_obfuscated_ip_host(bare_ip)
}

fn check_match_array(arr: &[Value], out_hosts: Option<&mut Vec<String>>) -> Result<(), String> {
    let mut out = out_hosts;
    for item in arr {
        if let Some(s) = item.as_str() {
            if is_forbidden_host_pattern(s) {
                return Err(format!("보안상 금지된 내부/광역 호스트 권한 요청({s})이 차단되었습니다."));
            }
            if let Some(ref mut hosts) = out {
                if hosts.len() < 128 {
                    hosts.push(sanitize_text(s, 128));
                }
            }
        }
    }
    Ok(())
}

fn ensure_no_ancestor_reparse(path: &Path) -> Result<(), String> {
    let mut cur = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(comp.as_os_str()),
            Component::Normal(seg) => {
                cur.push(seg);
                let meta = fs::symlink_metadata(&cur)
                    .map_err(|_| "확장 프로그램 경로 또는 상위 디렉터리를 찾을 수 없습니다.".to_string())?;
                if has_reparse_flag(&meta) {
                    return Err("확장 경로에 심볼릭 링크/정션이 포함될 수 없습니다.".to_string());
                }
            }
            _ => return Err("허용되지 않는 경로 구성 요소가 포함되어 있습니다.".to_string()),
        }
    }
    Ok(())
}

fn is_valid_manifest_version(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > 32 {
        return false;
    }
    let segs: Vec<&str> = raw.split('.').collect();
    (1..=4).contains(&segs.len())
        && segs
            .iter()
            .all(|s| !s.is_empty() && s.parse::<u16>().is_ok())
}

/// Inspects an unpacked MV3 extension folder (`dir/manifest.json`), rejecting UNC/ADS/reparse links,
/// non-MV3 manifests, `naru-api.localhost`/wildcard host permissions, or built-in shell ID conflicts.
pub fn inspect_unpacked_mv3_extension(dir: &Path) -> Result<ManagedExtension, String> {
    let validated_dir = validate_local_extension_dir(dir)?;
    ensure_no_ancestor_reparse(&validated_dir)?;
    let meta = fs::symlink_metadata(&validated_dir)
        .map_err(|_| "확장 프로그램 폴더를 찾을 수 없습니다.".to_string())?;
    if !meta.is_dir() || has_reparse_flag(&meta) {
        return Err("확장 프로그램 폴더는 일반 디렉터리여야 합니다(심볼릭 링크 차단).".to_string());
    }
    let canonical = fs::canonicalize(&validated_dir)
        .map_err(|_| "확장 프로그램 경로 정규화에 실패했습니다.".to_string())?;
    let canon_str = canonical.to_string_lossy().into_owned();
    if canon_str.starts_with(r"\\?\UNC\") || canon_str.starts_with(r"\\?\unc\") {
        return Err("네트워크(UNC) 경로로 연결된 확장 폴더는 허용되지 않습니다.".to_string());
    }
    let canon_clean = canon_str.strip_prefix(r"\\?\").unwrap_or(&canon_str).to_string();
    let _ = validate_local_extension_dir(Path::new(&canon_clean))?;

    let manifest_path = canonical.join("manifest.json");
    let raw = read_regular_json_bounded(&manifest_path, MAX_MANIFEST_BYTES)?
        .ok_or_else(|| "manifest.json 파일이 없습니다.".to_string())?;
    verify_json_depth(&raw, MAX_MANIFEST_BYTES, MAX_MANIFEST_JSON_DEPTH)?;
    let manifest: Value = serde_json::from_slice(&raw)
        .map_err(|err| format!("manifest.json 파싱 실패: {err}"))?;
    let Some(obj) = manifest.as_object() else {
        return Err("manifest.json 최상위는 JSON 객체여야 합니다.".to_string());
    };

    if obj.get("manifest_version").and_then(Value::as_u64) != Some(3) {
        return Err("Manifest V3 (`manifest_version: 3`) 확장 프로그램만 등록할 수 있습니다.".to_string());
    }

    let mut keyed_id: Option<String> = None;
    if let Some(key_b64) = obj.get("key").and_then(Value::as_str) {
        let Some(id_check) = derive_crx_id_from_base64_key(key_b64) else {
            return Err("manifest.json의 `key` 필드가 올바른 Base64 DER 공개키 형식이 아닙니다.".to_string());
        };
        if id_check == SHELL_EXTENSION_ID {
            return Err("내장 나루 셸 확장 ID와 충돌하는 key는 허용되지 않습니다.".to_string());
        }
        keyed_id = Some(id_check);
    }

    let mut host_permissions = Vec::new();
    for key_name in ["host_permissions", "optional_host_permissions", "permissions"] {
        if let Some(arr) = obj.get(key_name).and_then(Value::as_array) {
            check_match_array(
                arr,
                if key_name == "host_permissions" {
                    Some(&mut host_permissions)
                } else {
                    None
                },
            )?;
        }
    }
    if let Some(scripts) = obj.get("content_scripts").and_then(Value::as_array) {
        for entry in scripts {
            if let Some(matches_arr) = entry.get("matches").and_then(Value::as_array) {
                check_match_array(matches_arr, None)?;
            }
        }
    }
    if let Some(ec) = obj.get("externally_connectable").and_then(Value::as_object) {
        if let Some(matches_arr) = ec.get("matches").and_then(Value::as_array) {
            check_match_array(matches_arr, None)?;
        }
    }
    if let Some(war) = obj.get("web_accessible_resources").and_then(Value::as_array) {
        for entry in war {
            if let Some(matches_arr) = entry.get("matches").and_then(Value::as_array) {
                check_match_array(matches_arr, None)?;
            }
        }
    }

    let raw_name = obj
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("외부 확장 프로그램");
    let mut name = sanitize_text(raw_name, 80);
    if name.is_empty() || name.starts_with("__MSG_") {
        name = Path::new(&canon_clean)
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| sanitize_text(s, 80))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "외부 확장 프로그램".to_string());
    }

    let version = obj
        .get("version")
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 32))
        .filter(|s| is_valid_manifest_version(s))
        .ok_or_else(|| "manifest.json에 유효한 `version` 필드가 없습니다.".to_string())?;

    let description = obj
        .get("description")
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 200))
        .unwrap_or_default();

    let action_obj = obj.get("action").and_then(Value::as_object);
    let popup_path = action_obj
        .and_then(|a| a.get("default_popup"))
        .and_then(Value::as_str)
        .and_then(sanitize_relative_popup_path);
    if let Some(ref rel) = popup_path {
        let mut cursor = canonical.clone();
        for comp in Path::new(rel).components() {
            let std::path::Component::Normal(seg) = comp else {
                return Err("확장 팝업 경로 구성 요소가 올바르지 않습니다.".to_string());
            };
            cursor.push(seg);
            let cmeta = fs::symlink_metadata(&cursor)
                .map_err(|_| format!("선언된 팝업 파일({rel})을 찾을 수 없습니다."))?;
            if has_reparse_flag(&cmeta) {
                return Err("확장 팝업 경로에 심볼릭 링크/정션이 포함될 수 없습니다.".to_string());
            }
        }
        let pmeta = fs::symlink_metadata(&cursor)
            .map_err(|_| format!("선언된 팝업 파일({rel})을 찾을 수 없습니다."))?;
        let canon_popup = fs::canonicalize(&cursor)
            .map_err(|_| "확장 팝업 파일 경로 정규화에 실패했습니다.".to_string())?;
        if !pmeta.is_file() || has_reparse_flag(&pmeta) || !canon_popup.starts_with(&canonical) {
            return Err("확장 팝업 HTML 파일 검증에 실패했습니다.".to_string());
        }
    }

    let action_title = action_obj
        .and_then(|a| a.get("default_title"))
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 80))
        .filter(|s| !s.is_empty() && !s.starts_with("__MSG_"))
        .unwrap_or_else(|| name.clone());

    let mut commands = Vec::new();
    if let Some(cmds) = obj.get("commands").and_then(Value::as_object) {
        for (cmd_name, spec) in cmds.iter().take(16) {
            let clean_cmd = sanitize_text(cmd_name, 64);
            if clean_cmd.is_empty() {
                continue;
            }
            let suggested = spec
                .get("suggested_key")
                .and_then(|sk| sk.get("windows").or_else(|| sk.get("default")))
                .and_then(Value::as_str)
                .map(|s| sanitize_text(s, 48))
                .unwrap_or_default();
            let desc = spec
                .get("description")
                .and_then(Value::as_str)
                .map(|s| sanitize_text(s, 96))
                .unwrap_or_default();
            commands.push(ExtensionCommandBinding {
                command_name: clean_cmd,
                suggested_key: suggested,
                description: desc,
            });
        }
    }

    let id = keyed_id.unwrap_or_else(|| derive_extension_id_from_path(Path::new(&canon_clean)));
    if id == SHELL_EXTENSION_ID {
        return Err("생성된 확장 ID가 내장 셸과 충돌합니다.".to_string());
    }
    let user_shortcut = commands
        .iter()
        .find(|c| c.command_name == "_execute_action")
        .or_else(|| commands.first())
        .map(|c| c.suggested_key.clone())
        .unwrap_or_default();

    Ok(ManagedExtension {
        id,
        path: canon_clean,
        name,
        version,
        description,
        enabled: true,
        pinned: false,
        popup_path,
        action_title,
        user_shortcut,
        commands,
        host_permissions,
        added_at_ms: unix_ms(),
        source: ExtensionSource::Unpacked,
        last_checked_ms: 0,
        managed_dir: None,
    })
}

fn derive_crx_id_from_base64_key(b64: &str) -> Option<String> {
    let cleaned: String = b64.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if cleaned.is_empty() {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(cleaned.as_bytes())
        .ok()?;
    let hash = Sha256::digest(&decoded);
    let mut id = String::with_capacity(32);
    for &b in hash.iter().take(16) {
        id.push(char::from(b'a' + ((b >> 4) & 0x0F)));
        id.push(char::from(b'a' + (b & 0x0F)));
    }
    Some(id)
}

/// Parses and validates `<profile>/naru/extensions.json` bytes without disk writes.
pub fn parse_registry_bytes(bytes: &[u8]) -> Result<Vec<ManagedExtension>, String> {
    verify_json_depth(bytes, MAX_REGISTRY_BYTES, MAX_MANIFEST_JSON_DEPTH)?;
    let reg: ExtensionsRegistry = serde_json::from_slice(bytes)
        .map_err(|err| format!("확장 프로그램 레지스트리 파싱 실패: {err}"))?;
    if reg.version != SCHEMA_VERSION {
        return Err("지원되지 않는 확장 레지스트리 버전입니다.".to_string());
    }
    Ok(reg.extensions)
}

fn load_registry_unlocked(profile_dir: &Path) -> Result<ExtensionsRegistry, String> {
    let path = profile_dir.join("naru").join(EXTENSIONS_FILE);
    let Some(bytes) = read_regular_json_bounded(&path, MAX_REGISTRY_BYTES)? else {
        return Ok(ExtensionsRegistry::default());
    };
    let extensions = parse_registry_bytes(&bytes)?;
    Ok(ExtensionsRegistry {
        version: SCHEMA_VERSION,
        extensions,
    })
}

fn save_registry_unlocked(profile_dir: &Path, reg: &ExtensionsRegistry) -> Result<(), String> {
    let serialized = serde_json::to_vec_pretty(reg)
        .map_err(|err| format!("확장 레지스트리 직렬화 실패: {err}"))?;
    if serialized.len() > MAX_REGISTRY_BYTES {
        return Err("확장 레지스트리 크기가 상한을 초과했습니다.".to_string());
    }
    let naru_dir = profile_dir.join("naru");
    #[cfg(windows)]
    {
        let held = crate::windows_security::prepare_private_directory(
            &naru_dir,
            crate::windows_security::AclPolicy::default(),
        )
        .map_err(|e| format!("확장 저장소 디렉터리 보안 초기화 실패: {e}"))?;
        let tmp_name = format!("{EXTENSIONS_FILE}.tmp-{}", next_unique_suffix());
        let mut tmp = held
            .open_private_file(&tmp_name, true)
            .map_err(|e| format!("임시 확장 레지스트리 생성 실패: {e}"))?;
        tmp.write_all(&serialized)
            .and_then(|_| tmp.sync_all())
            .map_err(|e| format!("확장 레지스트리 기록 실패: {e}"))?;
        drop(tmp);
        let from = held.path().join(&tmp_name);
        let to = held.path().join(EXTENSIONS_FILE);
        fs::rename(&from, &to).map_err(|e| {
            let _ = fs::remove_file(&from);
            format!("확장 레지스트리 교체 실패: {e}")
        })?;
        drop(held);
    }
    #[cfg(not(windows))]
    {
        fs::create_dir_all(&naru_dir).map_err(|e| format!("확장 저장소 생성 실패: {e}"))?;
        let target = naru_dir.join(EXTENSIONS_FILE);
        let tmp_path = naru_dir.join(format!("{EXTENSIONS_FILE}.tmp-{}", next_unique_suffix()));
        let mut f = File::create(&tmp_path).map_err(|e| format!("임시 파일 생성 실패: {e}"))?;
        f.write_all(&serialized)
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("임시 파일 쓰기 실패: {e}"))?;
        fs::rename(&tmp_path, &target).map_err(|e| format!("파일 교체 실패: {e}"))?;
    }
    Ok(())
}

/// Returns enabled unpacked external extension directories that currently pass MV3 security validation.
pub fn enabled_extension_dirs(profile_dir: &Path) -> Vec<PathBuf> {
    let lock = profile_lock(profile_dir);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(reg) = load_registry_unlocked(profile_dir) else {
        return Vec::new();
    };
    reg.extensions
        .into_iter()
        .filter(|ext| ext.enabled && !ext.path.contains(','))
        .filter_map(|ext| {
            let p = PathBuf::from(&ext.path);
            match inspect_unpacked_mv3_extension(&p) {
                Ok(inspected) if inspected.id == ext.id && !inspected.path.contains(',') => {
                    Some(PathBuf::from(inspected.path))
                }
                _ => None,
            }
        })
        .collect()
}

/// Returns pinned toolbar extensions for frame UI rendering (safe read-only DTO).
pub fn pinned_toolbar_extensions(profile_dir: &Path) -> Vec<PinnedToolbarExtension> {
    toolbar_extensions(profile_dir, true)
}

/// Returns enabled external actions regardless of their toolbar pin state.
pub fn enabled_extensions(profile_dir: &Path) -> Vec<PinnedToolbarExtension> {
    toolbar_extensions(profile_dir, false)
}

fn toolbar_extensions(profile_dir: &Path, pinned_only: bool) -> Vec<PinnedToolbarExtension> {
    let lock = profile_lock(profile_dir);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(reg) = load_registry_unlocked(profile_dir) else {
        return Vec::new();
    };
    reg.extensions
        .into_iter()
        .filter(|ext| {
            ext.enabled
                && (!pinned_only || ext.pinned)
                && is_valid_extension_id(&ext.id)
                && ext.id != SHELL_EXTENSION_ID
        })
        .map(|ext| {
            let popup_url = ext
                .popup_path
                .as_deref()
                .and_then(sanitize_relative_popup_path)
                .map(|rel| format!("chrome-extension://{}/{}", ext.id, rel));
            PinnedToolbarExtension {
                id: ext.id,
                name: ext.name,
                title: ext.action_title,
                popup_url,
                shortcut: ext.user_shortcut,
            }
        })
        .collect()
}

/// Returns reserved shortcut chords `(extension_id, command_name, chord_str)` for enabled external extensions.
pub fn enabled_extension_shortcuts(profile_dir: &Path) -> Vec<(String, String, String)> {
    let lock = profile_lock(profile_dir);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(reg) = load_registry_unlocked(profile_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for ext in reg.extensions.into_iter().filter(|ext| {
        ext.enabled && is_valid_extension_id(&ext.id) && ext.id != SHELL_EXTENSION_ID
    }) {
        if ext.supports_action_shortcut() && !ext.user_shortcut.trim().is_empty() {
            out.push((
                ext.id.clone(),
                "_execute_action".to_string(),
                ext.user_shortcut.trim().to_string(),
            ));
        }
        for cmd in ext.commands {
            if cmd.command_name == "_execute_action" {
                continue;
            }
            if !cmd.suggested_key.trim().is_empty() {
                out.push((
                    ext.id.clone(),
                    cmd.command_name,
                    cmd.suggested_key.trim().to_string(),
                ));
            }
        }
    }
    out
}

fn compare_extension_versions(a: &str, b: &str) -> Ordering {
    let parse_parts = |s: &str| -> Vec<u64> {
        s.split('.')
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect()
    };
    let pa = parse_parts(a);
    let pb = parse_parts(b);
    let len = pa.len().max(pb.len());
    for i in 0..len {
        let va = pa.get(i).copied().unwrap_or(0);
        let vb = pb.get(i).copied().unwrap_or(0);
        match va.cmp(&vb) {
            Ordering::Equal => continue,
            non_eq => return non_eq,
        }
    }
    Ordering::Equal
}

fn crx_bytes_to_id(bytes_16: &[u8]) -> Option<String> {
    if bytes_16.len() != 16 {
        return None;
    }
    let mut id = String::with_capacity(32);
    for &b in bytes_16 {
        id.push(char::from(b'a' + ((b >> 4) & 0x0F)));
        id.push(char::from(b'a' + (b & 0x0F)));
    }
    Some(id)
}

/// Parses a Chrome Web Store extension ID (`[a-p]{32}`) or official CWS `https://` detail URL.
pub fn parse_cws_extension_id(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.chars().any(|c| c.is_control() || is_bidi_or_format_char(c))
    {
        return Err("올바른 Chrome 웹 스토어 확장 ID 또는 URL 형식이 아닙니다.".to_string());
    }
    if is_valid_extension_id(trimmed) {
        if trimmed == SHELL_EXTENSION_ID {
            return Err("내장 나루 셸 확장 ID는 설치할 수 없습니다.".to_string());
        }
        return Ok(trimmed.to_string());
    }
    if !trimmed.contains("://") {
        return Err("유효한 32자 확장 ID(a~p) 또는 Chrome 웹 스토어 https:// URL을 입력해 주세요.".to_string());
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| "Chrome 웹 스토어 URL 형식이 올바르지 않습니다.".to_string())?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Chrome 웹 스토어는 안전한 https:// URL만 허용됩니다.".to_string());
    }
    if !matches!(parsed.port(), None | Some(443)) {
        return Err("허용되지 않은 포트가 포함된 Chrome 웹 스토어 URL입니다.".to_string());
    }
    let Some(host) = parsed.host_str().map(|h| h.trim_end_matches('.').to_ascii_lowercase()) else {
        return Err("Chrome 웹 스토어 URL에 호스트가 없습니다.".to_string());
    };
    let segs: Vec<&str> = parsed
        .path_segments()
        .map(|it| it.filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    let valid_prefix = match host.as_str() {
        "chromewebstore.google.com" => segs.first() == Some(&"detail"),
        "chrome.google.com" => segs.len() >= 3 && segs[0] == "webstore" && segs[1] == "detail",
        _ => false,
    };
    if !valid_prefix {
        return Err("공식 Chrome 웹 스토어 확장 페이지 URL만 허용됩니다.".to_string());
    }
    let ext_id = segs
        .iter()
        .rev()
        .find(|s| is_valid_extension_id(s))
        .copied()
        .ok_or_else(|| "Chrome 웹 스토어 URL에서 유효한 확장 ID를 찾지 못했습니다.".to_string())?;
    if ext_id == SHELL_EXTENSION_ID {
        return Err("내장 나루 셸 확장 ID는 설치할 수 없습니다.".to_string());
    }
    Ok(ext_id.to_string())
}

fn is_allowed_cws_download_url(url: &Url) -> bool {
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    if !matches!(url.port(), None | Some(443)) {
        return false;
    }
    if url.as_str().chars().any(|c| c.is_control() || is_bidi_or_format_char(c)) {
        return false;
    }
    let Some(url::Host::Domain(dom)) = url.host() else {
        return false;
    };
    let h = dom.trim_end_matches('.').to_ascii_lowercase();
    h == CWS_CRX_ENDPOINT_HOST
        || h == "clients2.googleusercontent.com"
        || h.ends_with(".gvt1.com")
}

fn download_cws_crx(ext_id: &str) -> Result<Vec<u8>, String> {
    if !is_valid_extension_id(ext_id) || ext_id == SHELL_EXTENSION_ID {
        return Err("다운로드할 확장 ID가 올바르지 않습니다.".to_string());
    }
    let initial = format!(
        "https://{CWS_CRX_ENDPOINT_HOST}/service/update2/crx?response=redirect&prodversion=134.0.0.0&acceptformat=crx3&x=id%3D{ext_id}%26installsource%3Dondemand%26uc"
    );
    let mut current = Url::parse(&initial).map_err(|_| "CWS 요청 URL 구성에 실패했습니다.".to_string())?;

    for _hop in 0..=5 {
        if !is_allowed_cws_download_url(&current) {
            return Err("허용되지 않은 Chrome 웹 스토어 다운로드 리다이렉트 대상입니다.".to_string());
        }
        let (verified_url, addrs) = resolve_and_verify_public_https_url(current.as_str())?;
        let host = verified_url
            .host_str()
            .ok_or_else(|| "CWS 호스트 확인에 실패했습니다.".to_string())?
            .to_string();
        let client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .min_tls_version(TlsVersion::TLS_1_2)
            .resolve_to_addrs(&host, &addrs)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/134.0.0.0 Safari/537.36")
            .build()
            .map_err(|e| format!("CWS HTTP 클라이언트 초기화 실패: {e}"))?;

        let response = client
            .get(verified_url.clone())
            .send()
            .map_err(|e| format!("Chrome 웹 스토어 연결 실패: {e}"))?;
        let status = response.status();
        if status.is_redirection() {
            let loc = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "CWS 리다이렉트 응답에 Location 헤더가 없습니다.".to_string())?;
            current = verified_url
                .join(loc)
                .map_err(|_| "CWS 리다이렉트 대상 URL 파싱에 실패했습니다.".to_string())?;
            continue;
        }
        if status == reqwest::StatusCode::NO_CONTENT {
            return Err("Chrome 웹 스토어에서 해당 확장의 CRX3 패키지를 제공하지 않습니다(비공개/삭제/MV2 확장일 수 있음).".to_string());
        }
        if status != reqwest::StatusCode::OK {
            return Err(format!("Chrome 웹 스토어 다운로드 실패 (HTTP {}).", status.as_u16()));
        }
        if let Some(len) = response.content_length() {
            if len > MAX_CRX_BYTES as u64 {
                return Err("CRX3 패키지 크기가 허용 상한(32 MiB)을 초과했습니다.".to_string());
            }
        }
        let mut buf = Vec::new();
        response
            .take((MAX_CRX_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|e| format!("CRX3 패키지 본문 수신 실패: {e}"))?;
        if buf.len() > MAX_CRX_BYTES {
            return Err("CRX3 패키지 크기가 허용 상한(32 MiB)을 초과했습니다.".to_string());
        }
        return Ok(buf);
    }

    Err("Chrome 웹 스토어 다운로드 리다이렉트 횟수 상한(5회)을 초과했습니다.".to_string())
}

fn parse_varint(data: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut result: u64 = 0;
    let mut shift = 0u32;
    for _ in 0..10 {
        let b = *data
            .get(*pos)
            .ok_or_else(|| "CRX3 Protobuf varint가 잘렸습니다.".to_string())?;
        *pos += 1;
        let low = u64::from(b & 0x7F);
        if shift == 63 && low > 1 {
            return Err("CRX3 Protobuf varint 오버플로입니다.".to_string());
        }
        result |= low << shift;
        if (b & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err("CRX3 Protobuf varint 길이가 10바이트를 초과했습니다.".to_string())
}

fn read_proto_len_delimited<'a>(data: &'a [u8], pos: &mut usize) -> Result<&'a [u8], String> {
    let len_u64 = parse_varint(data, pos)?;
    let len = usize::try_from(len_u64)
        .map_err(|_| "CRX3 Protobuf 필드 길이가 허용 범위를 초과했습니다.".to_string())?;
    let end = pos
        .checked_add(len)
        .filter(|&e| e <= data.len())
        .ok_or_else(|| "CRX3 Protobuf 길이 구분 필드가 범위를 벗어났습니다.".to_string())?;
    let slice = &data[*pos..end];
    *pos = end;
    Ok(slice)
}

fn skip_proto_field(data: &[u8], pos: &mut usize, wire_type: u64) -> Result<(), String> {
    match wire_type {
        0 => {
            let _ = parse_varint(data, pos)?;
            Ok(())
        }
        1 => {
            let end = pos
                .checked_add(8)
                .filter(|&e| e <= data.len())
                .ok_or_else(|| "CRX3 Protobuf 64비트 필드가 잘렸습니다.".to_string())?;
            *pos = end;
            Ok(())
        }
        2 => {
            let _ = read_proto_len_delimited(data, pos)?;
            Ok(())
        }
        5 => {
            let end = pos
                .checked_add(4)
                .filter(|&e| e <= data.len())
                .ok_or_else(|| "CRX3 Protobuf 32비트 필드가 잘렸습니다.".to_string())?;
            *pos = end;
            Ok(())
        }
        _ => Err("지원되지 않는 CRX3 Protobuf wire type입니다.".to_string()),
    }
}

struct ProtoKeyProof<'a> {
    public_key: &'a [u8],
    signature: &'a [u8],
}

fn parse_key_proof<'a>(data: &'a [u8]) -> Result<ProtoKeyProof<'a>, String> {
    let mut pos = 0usize;
    let mut public_key: Option<&'a [u8]> = None;
    let mut sig: Option<&'a [u8]> = None;
    while pos < data.len() {
        let tag = parse_varint(data, &mut pos)?;
        let field = tag >> 3;
        let wire_type = tag & 0x07;
        match (field, wire_type) {
            (1, 2) => public_key = Some(read_proto_len_delimited(data, &mut pos)?),
            (2, 2) => sig = Some(read_proto_len_delimited(data, &mut pos)?),
            _ => skip_proto_field(data, &mut pos, wire_type)?,
        }
    }
    Ok(ProtoKeyProof {
        public_key: public_key.ok_or_else(|| "CRX3 서명 증명에 공개키가 없습니다.".to_string())?,
        signature: sig.ok_or_else(|| "CRX3 서명 증명에 서명이 없습니다.".to_string())?,
    })
}

fn parse_signed_data_crx_id<'a>(data: &'a [u8]) -> Result<&'a [u8], String> {
    let mut pos = 0usize;
    let mut crx_id: Option<&'a [u8]> = None;
    while pos < data.len() {
        let tag = parse_varint(data, &mut pos)?;
        let field = tag >> 3;
        let wire_type = tag & 0x07;
        match (field, wire_type) {
            (1, 2) => crx_id = Some(read_proto_len_delimited(data, &mut pos)?),
            _ => skip_proto_field(data, &mut pos, wire_type)?,
        }
    }
    let id = crx_id.ok_or_else(|| "CRX3 SignedData에 crx_id가 없습니다.".to_string())?;
    if id.len() != 16 {
        return Err("CRX3 crx_id 길이가 16바이트가 아닙니다.".to_string());
    }
    Ok(id)
}

#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpkiKeyKind {
    Rsa,
    EcdsaP256,
}

#[cfg(windows)]
fn read_der_tlv(data: &[u8], expected_tag: u8) -> Result<(&[u8], &[u8]), String> {
    let &tag = data.first().ok_or_else(|| "DER 데이터가 비어 있습니다.".to_string())?;
    if tag != expected_tag {
        return Err("SPKI DER 태그가 예상 형식과 다릅니다.".to_string());
    }
    let &len_byte = data.get(1).ok_or_else(|| "DER 길이가 잘렸습니다.".to_string())?;
    let (len, header_len) = if (len_byte & 0x80) == 0 {
        (usize::from(len_byte), 2usize)
    } else {
        let octets = usize::from(len_byte & 0x7F);
        if octets == 0 || octets > 3 {
            return Err("지원되지 않거나 비정상적인 DER 길이 인코딩입니다.".to_string());
        }
        let len_slice = data
            .get(2..2 + octets)
            .ok_or_else(|| "DER 다중 바이트 길이가 잘렸습니다.".to_string())?;
        if len_slice[0] == 0 {
            return Err("비최소 DER 길이 인코딩은 허용되지 않습니다.".to_string());
        }
        let mut val = 0usize;
        for &b in len_slice {
            val = (val << 8) | usize::from(b);
        }
        if val < 128 {
            return Err("비최소 DER 단축 길이가 잘못 인코딩되었습니다.".to_string());
        }
        (val, 2 + octets)
    };
    let end = header_len
        .checked_add(len)
        .filter(|&e| e <= data.len())
        .ok_or_else(|| "DER 길이 필드가 버퍼를 벗어났습니다.".to_string())?;
    Ok((&data[header_len..end], &data[end..]))
}

#[cfg(windows)]
fn extract_spki_key_bytes(spki_der: &[u8]) -> Result<(SpkiKeyKind, &[u8]), String> {
    const OID_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
    const OID_EC_PUB: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
    const OID_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];

    let (outer, rest) = read_der_tlv(spki_der, 0x30)?;
    if !rest.is_empty() {
        return Err("SPKI DER 외부 시퀀스 뒤에 잔여 바이트가 있습니다.".to_string());
    }
    let (alg_seq, rem) = read_der_tlv(outer, 0x30)?;
    let (bit_str, rem2) = read_der_tlv(rem, 0x03)?;
    if !rem2.is_empty() {
        return Err("SPKI DER BIT STRING 뒤에 잔여 바이트가 있습니다.".to_string());
    }
    let (alg_oid, alg_params) = read_der_tlv(alg_seq, 0x06)?;
    let kind = if alg_oid == OID_RSA {
        if !alg_params.is_empty() {
            let (null_body, after_null) = read_der_tlv(alg_params, 0x05)?;
            if !null_body.is_empty() || !after_null.is_empty() {
                return Err("RSA SPKI AlgorithmIdentifier 매개변수가 잘못되었습니다.".to_string());
            }
        }
        SpkiKeyKind::Rsa
    } else if alg_oid == OID_EC_PUB {
        let (curve_oid, after_curve) = read_der_tlv(alg_params, 0x06)?;
        if !after_curve.is_empty() || curve_oid != OID_P256 {
            return Err("지원되지 않는 ECDSA 공개키 곡선입니다(P-256만 지원).".to_string());
        }
        SpkiKeyKind::EcdsaP256
    } else {
        return Err("지원되지 않는 CRX3 공개키 알고리즘입니다.".to_string());
    };

    if bit_str.len() < 2 || bit_str[0] != 0x00 {
        return Err("SPKI BIT STRING 미사용 비트 헤더가 올바르지 않습니다.".to_string());
    }
    Ok((kind, &bit_str[1..]))
}

#[derive(Debug)]
pub struct VerifiedCrx3<'a> {
    pub id: String,
    pub public_key_der: &'a [u8],
    pub zip_payload: &'a [u8],
}

/// Parses and cryptographically verifies a CRX3 package (`Cr24`, v3, `SignedData`, and `ring::signature`).
pub fn verify_crx3_package<'a>(
    bytes: &'a [u8],
    expected_id: Option<&str>,
) -> Result<VerifiedCrx3<'a>, String> {
    if bytes.len() < 12 || bytes.len() > MAX_CRX_BYTES {
        return Err("CRX3 패키지 크기가 허용 범위를 벗어났습니다.".to_string());
    }
    if &bytes[0..4] != b"Cr24" {
        return Err("CRX 매직 헤더(`Cr24`)가 일치하지 않습니다.".to_string());
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if version != 3 {
        return Err(format!("CRX3(v3)만 지원됩니다(감지된 버전: v{version})."));
    }
    let header_len_u32 = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let header_len = usize::try_from(header_len_u32)
        .map_err(|_| "CRX3 헤더 길이가 너무 큽니다.".to_string())?;
    if header_len == 0 || header_len > MAX_CRX_HEADER_BYTES {
        return Err("CRX3 헤더 크기가 허용 상한(64 KiB)을 벗어났습니다.".to_string());
    }
    let zip_start = 12usize
        .checked_add(header_len)
        .filter(|&end| end < bytes.len())
        .ok_or_else(|| "CRX3 헤더 길이가 전체 파일 크기를 초과했습니다.".to_string())?;

    let header_bytes = &bytes[12..zip_start];
    let zip_payload = &bytes[zip_start..];

    let mut pos = 0usize;
    let mut rsa_proofs: Vec<ProtoKeyProof<'a>> = Vec::new();
    let mut ecdsa_proofs: Vec<ProtoKeyProof<'a>> = Vec::new();
    let mut signed_header_data: Option<&'a [u8]> = None;
    while pos < header_bytes.len() {
        let tag = parse_varint(header_bytes, &mut pos)?;
        let field = tag >> 3;
        let wire_type = tag & 0x07;
        match (field, wire_type) {
            (2, 2) => {
                if rsa_proofs.len() >= 16 {
                    return Err("CRX3 RSA 증명 수가 상한을 초과했습니다.".to_string());
                }
                rsa_proofs.push(parse_key_proof(read_proto_len_delimited(header_bytes, &mut pos)?)?);
            }
            (3, 2) => {
                if ecdsa_proofs.len() >= 16 {
                    return Err("CRX3 ECDSA 증명 수가 상한을 초과했습니다.".to_string());
                }
                ecdsa_proofs.push(parse_key_proof(read_proto_len_delimited(header_bytes, &mut pos)?)?);
            }
            (10000, 2) => {
                signed_header_data = Some(read_proto_len_delimited(header_bytes, &mut pos)?);
            }
            _ => skip_proto_field(header_bytes, &mut pos, wire_type)?,
        }
    }

    let signed_data = signed_header_data
        .ok_or_else(|| "CRX3 헤더에 signed_header_data가 없습니다.".to_string())?;
    let crx_id_bytes = parse_signed_data_crx_id(signed_data)?;
    let ext_id = crx_bytes_to_id(crx_id_bytes)
        .ok_or_else(|| "CRX3 crx_id 변환에 실패했습니다.".to_string())?;
    if ext_id == SHELL_EXTENSION_ID {
        return Err("내장 나루 셸 확장 ID와 충돌하는 CRX3 패키지는 거부됩니다.".to_string());
    }
    if let Some(exp) = expected_id {
        if ext_id != exp {
            return Err("다운로드한 CRX3 패키지의 ID가 요청한 확장 ID와 일치하지 않습니다.".to_string());
        }
    }

    let signed_len_u32 = u32::try_from(signed_data.len())
        .map_err(|_| "CRX3 signed_header_data 길이가 4바이트 정수를 초과했습니다.".to_string())?;
    let mut signed_msg = Vec::with_capacity(16 + 4 + signed_data.len() + zip_payload.len());
    signed_msg.extend_from_slice(b"CRX3 SignedData\0");
    signed_msg.extend_from_slice(&signed_len_u32.to_le_bytes());
    signed_msg.extend_from_slice(signed_data);
    signed_msg.extend_from_slice(zip_payload);

    #[cfg(not(windows))]
    {
        let _ = (rsa_proofs, ecdsa_proofs, crx_id_bytes, signed_msg);
        Err("CRX3 암호학적 서명 검증은 현재 Windows 빌드에서만 지원됩니다.".to_string())
    }

    #[cfg(windows)]
    {
        let mut matched_key_der: Option<&'a [u8]> = None;
        for proof in rsa_proofs {
            let h = Sha256::digest(proof.public_key);
            if &h[..16] != crx_id_bytes {
                continue;
            }
            if let Ok((SpkiKeyKind::Rsa, raw_key)) = extract_spki_key_bytes(proof.public_key) {
                let verifier = signature::UnparsedPublicKey::new(
                    &signature::RSA_PKCS1_2048_8192_SHA256,
                    raw_key,
                );
                if verifier.verify(&signed_msg, proof.signature).is_ok() {
                    matched_key_der = Some(proof.public_key);
                    break;
                }
            }
        }
        if matched_key_der.is_none() {
            for proof in ecdsa_proofs {
                let h = Sha256::digest(proof.public_key);
                if &h[..16] != crx_id_bytes {
                    continue;
                }
                if let Ok((SpkiKeyKind::EcdsaP256, raw_key)) =
                    extract_spki_key_bytes(proof.public_key)
                {
                    let verifier = signature::UnparsedPublicKey::new(
                        &signature::ECDSA_P256_SHA256_ASN1,
                        raw_key,
                    );
                    if verifier.verify(&signed_msg, proof.signature).is_ok() {
                        matched_key_der = Some(proof.public_key);
                        break;
                    }
                }
            }
        }

        let public_key_der = matched_key_der.ok_or_else(|| {
            "CRX3 패키지의 발행자 공개키 및 암호학적 서명 검증에 실패했습니다.".to_string()
        })?;

        Ok(VerifiedCrx3 {
            id: ext_id,
            public_key_der,
            zip_payload,
        })
    }
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn validate_crx_zip_entry_path(raw_name: &str, is_dir_entry: bool) -> Result<Vec<String>, String> {
    if raw_name.is_empty()
        || raw_name.len() > 240
        || raw_name.starts_with('/')
        || raw_name.contains('\\')
        || raw_name.contains(':')
        || raw_name.chars().any(|c| c.is_control() || is_bidi_or_format_char(c))
    {
        return Err("CRX 내부 파일 경로에 허용되지 않는 문자나 접두사가 포함되어 있습니다.".to_string());
    }
    let trimmed = if is_dir_entry {
        raw_name.trim_end_matches('/')
    } else {
        if raw_name.ends_with('/') {
            return Err("CRX 파일 항목 경로가 '/'로 끝날 수 없습니다.".to_string());
        }
        raw_name
    };
    if trimmed.is_empty() {
        return Err("CRX 내부 파일 경로가 비어 있습니다.".to_string());
    }
    let mut segs = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.ends_with(' ')
            || seg.ends_with('.')
            || is_windows_reserved_name(seg)
        {
            return Err("CRX 내부 경로에 상위 이동(..) 또는 예약된 Windows 이름이 포함되어 있습니다.".to_string());
        }
        segs.push(seg.to_string());
    }
    if segs.len() > 16 {
        return Err("CRX 내부 디렉터리 중첩 깊이가 상한(16)을 초과했습니다.".to_string());
    }
    Ok(segs)
}

struct StagingCleanupGuard {
    path: Option<PathBuf>,
}

impl StagingCleanupGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }
    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for StagingCleanupGuard {
    fn drop(&mut self) {
        if let Some(ref dir) = self.path {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

fn ensure_private_extensions_root(profile_dir: &Path) -> Result<PathBuf, String> {
    let naru_dir = profile_dir.join("naru");
    #[cfg(windows)]
    {
        let held_naru = crate::windows_security::prepare_private_directory(
            &naru_dir,
            crate::windows_security::AclPolicy::default(),
        )
        .map_err(|e| format!("확장 루트 보안 초기화 실패: {e}"))?;
        let ext_root = held_naru.path().join("extensions");
        let held_ext = crate::windows_security::prepare_private_directory(
            &ext_root,
            crate::windows_security::AclPolicy::default(),
        )
        .map_err(|e| format!("확장 저장 디렉터리 보안 초기화 실패: {e}"))?;
        let p = held_ext.path().to_path_buf();
        drop(held_ext);
        drop(held_naru);
        Ok(p)
    }
    #[cfg(not(windows))]
    {
        let ext_root = naru_dir.join("extensions");
        fs::create_dir_all(&ext_root).map_err(|e| format!("확장 저장 디렉터리 생성 실패: {e}"))?;
        Ok(ext_root)
    }
}

fn verify_and_create_staging_subdir(root: &Path, segs: &[String]) -> Result<PathBuf, String> {
    let mut cur = root.to_path_buf();
    for seg in segs {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if !meta.is_dir() || has_reparse_flag(&meta) {
                    return Err("CRX 압축 해제 대상 중간 경로에 심볼릭 링크/파일 충돌이 있습니다.".to_string());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&cur).map_err(|err| format!("확장 하위 폴더 생성 실패: {err}"))?;
            }
            Err(e) => return Err(format!("확장 하위 폴더 확인 실패: {e}")),
        }
    }
    Ok(cur)
}

fn cleanup_managed_dir_if_owned(profile_dir: &Path, ext_id: &str, managed_dir: Option<&str>) {
    let Some(raw) = managed_dir else {
        return;
    };
    if !is_valid_extension_id(ext_id) {
        return;
    }
    let ext_root = profile_dir.join("naru").join("extensions").join(ext_id);
    let Ok(root_meta) = fs::symlink_metadata(&ext_root) else {
        return;
    };
    if !root_meta.is_dir() || has_reparse_flag(&root_meta) {
        return;
    }
    let Ok(canon_ext_root) = fs::canonicalize(&ext_root) else {
        return;
    };
    let candidate = Path::new(raw);
    let Ok(cand_meta) = fs::symlink_metadata(candidate) else {
        return;
    };
    if !cand_meta.is_dir() || has_reparse_flag(&cand_meta) {
        return;
    }
    let Ok(canon_target) = fs::canonicalize(candidate) else {
        return;
    };
    if canon_target != canon_ext_root && canon_target.starts_with(&canon_ext_root) {
        let _ = fs::remove_dir_all(&canon_target);
        if let Ok(mut entries) = fs::read_dir(&canon_ext_root) {
            if entries.next().is_none() {
                let _ = fs::remove_dir(&canon_ext_root);
            }
        }
    }
}

fn peek_crx3_manifest_version(verified: &VerifiedCrx3<'_>) -> Result<String, String> {
    let mut archive = ZipArchive::new(Cursor::new(verified.zip_payload))
        .map_err(|e| format!("CRX3 내부 ZIP 아카이브를 열 수 없습니다: {e}"))?;
    if archive.is_empty() || archive.len() > MAX_CRX_ENTRIES {
        return Err("CRX3 아카이브 항목 수가 비어 있거나 상한(2048)을 초과했습니다.".to_string());
    }
    let entry = archive
        .by_name("manifest.json")
        .map_err(|_| "CRX3 패키지에 manifest.json이 없습니다.".to_string())?;
    if entry.encrypted()
        || !matches!(entry.compression(), CompressionMethod::Stored | CompressionMethod::Deflated)
        || entry.size() > MAX_MANIFEST_BYTES as u64
    {
        return Err("CRX3 manifest.json 항목 검증에 실패했습니다.".to_string());
    }
    let mut raw = Vec::new();
    entry
        .take((MAX_MANIFEST_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(|e| format!("CRX3 manifest.json 읽기 실패: {e}"))?;
    verify_json_depth(&raw, MAX_MANIFEST_BYTES, MAX_MANIFEST_JSON_DEPTH)?;
    let val: Value = serde_json::from_slice(&raw)
        .map_err(|e| format!("CRX3 manifest.json 파싱 실패: {e}"))?;
    if val.get("manifest_version").and_then(Value::as_u64) != Some(3) {
        return Err("Manifest V3 (`manifest_version: 3`) 확장 프로그램만 지원됩니다.".to_string());
    }
    val.get("version")
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 32))
        .filter(|s| is_valid_manifest_version(s))
        .ok_or_else(|| "manifest.json에 유효한 `version` 필드가 없습니다.".to_string())
}

#[cfg_attr(not(test), allow(dead_code))]
fn install_verified_crx3_bytes(
    profile_dir: &Path,
    crx_bytes: &[u8],
    expected_id: Option<&str>,
    source: ExtensionSource,
) -> Result<ManagedExtension, String> {
    let verified = verify_crx3_package(crx_bytes, expected_id)?;
    install_verified_crx3_package(profile_dir, &verified, source)
}

fn install_verified_crx3_package(
    profile_dir: &Path,
    verified: &VerifiedCrx3<'_>,
    source: ExtensionSource,
) -> Result<ManagedExtension, String> {
    let mut archive = ZipArchive::new(Cursor::new(verified.zip_payload))
        .map_err(|e| format!("CRX3 내부 ZIP 아카이브를 열 수 없습니다: {e}"))?;
    if archive.is_empty() || archive.len() > MAX_CRX_ENTRIES {
        return Err("CRX3 아카이브 항목 수가 비어 있거나 상한(2048)을 초과했습니다.".to_string());
    }
    if archive.has_duplicate_names() {
        return Err("CRX3 아카이브에 중복 파일 경로가 포함되어 거부되었습니다.".to_string());
    }

    let ext_root_raw = ensure_private_extensions_root(profile_dir)?;
    let ext_root_str = ext_root_raw.to_string_lossy();
    let ext_root = PathBuf::from(ext_root_str.strip_prefix(r"\\?\").unwrap_or(&ext_root_str));
    if ext_root.to_string_lossy().contains(',') {
        return Err("프로필 확장 저장 경로에 쉼표(,)가 포함되어 설치할 수 없습니다.".to_string());
    }
    let now_ms = unix_ms();
    let uniq = next_unique_suffix();
    let staging_dir = ext_root.join(format!(".staging-{}-{}", verified.id, uniq));
    if fs::symlink_metadata(&staging_dir).is_ok() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    fs::create_dir(&staging_dir).map_err(|e| format!("CRX3 스테이징 디렉터리 생성 실패: {e}"))?;
    let mut staging_guard = StagingCleanupGuard::new(staging_dir.clone());

    let mut total_uncompressed: u64 = 0;
    for idx in 0..archive.len() {
        let entry = archive
            .by_index(idx)
            .map_err(|e| format!("CRX3 ZIP 항목 읽기 실패: {e}"))?;
        if entry.encrypted() {
            return Err("암호화된 CRX3 내부 항목은 허용되지 않습니다.".to_string());
        }
        if let Some(mode) = entry.unix_mode() {
            if (mode & 0o170000) == 0o120000 {
                return Err("CRX3 아카이브 내부 심볼릭 링크는 허용되지 않습니다.".to_string());
            }
        }
        let is_dir = entry.is_dir();
        let raw_name = entry
            .name()
            .map_err(|e| format!("CRX3 항목 파일명 형식이 올바르지 않습니다: {e}"))?;
        let segs = validate_crx_zip_entry_path(raw_name.as_ref(), is_dir)?;
        if is_dir {
            let _ = verify_and_create_staging_subdir(&staging_dir, &segs)?;
            continue;
        }
        if !matches!(entry.compression(), CompressionMethod::Stored | CompressionMethod::Deflated) {
            return Err("지원되지 않는 CRX3 압축 방식입니다.".to_string());
        }
        if entry.size() > MAX_CRX_ENTRY_BYTES as u64 {
            return Err("CRX3 내부 개별 파일 크기가 16 MiB 상한을 초과했습니다.".to_string());
        }
        let parent_dir = if segs.len() > 1 {
            verify_and_create_staging_subdir(&staging_dir, &segs[..segs.len() - 1])?
        } else {
            staging_dir.clone()
        };
        let file_name = &segs[segs.len() - 1];
        let dest = parent_dir.join(file_name);

        let mut data = Vec::new();
        entry
            .take((MAX_CRX_ENTRY_BYTES + 1) as u64)
            .read_to_end(&mut data)
            .map_err(|e| format!("CRX3 항목 압축 해제 실패: {e}"))?;
        if data.len() > MAX_CRX_ENTRY_BYTES {
            return Err("CRX3 항목 실제 압축 해제 크기가 16 MiB 상한을 초과했습니다.".to_string());
        }
        total_uncompressed = total_uncompressed.saturating_add(data.len() as u64);
        if total_uncompressed > MAX_CRX_TOTAL_UNCOMPRESSED {
            return Err("CRX3 전체 압축 해제 크기가 64 MiB 상한을 초과했습니다.".to_string());
        }

        let mut out_opts = OpenOptions::new();
        out_opts.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            out_opts.custom_flags(0x0020_0000);
        }
        let mut out = out_opts
            .open(&dest)
            .map_err(|e| format!("CRX3 파일 생성 실패: {e}"))?;
        out.write_all(&data)
            .map_err(|e| format!("CRX3 파일 기록 실패: {e}"))?;
    }

    // Ensure manifest.json embeds the verified CRX3 publisher key so Chromium derives identical ID.
    let manifest_path = staging_dir.join("manifest.json");
    let raw_manifest = read_regular_json_bounded(&manifest_path, MAX_MANIFEST_BYTES)?
        .ok_or_else(|| "CRX3 패키지에 manifest.json이 없습니다.".to_string())?;
    verify_json_depth(&raw_manifest, MAX_MANIFEST_BYTES, MAX_MANIFEST_JSON_DEPTH)?;
    let mut manifest_val: Value = serde_json::from_slice(&raw_manifest)
        .map_err(|e| format!("CRX3 manifest.json 파싱 실패: {e}"))?;
    let Some(manifest_obj) = manifest_val.as_object_mut() else {
        return Err("CRX3 manifest.json 최상위가 객체가 아닙니다.".to_string());
    };
    let pub_b64 = base64::engine::general_purpose::STANDARD.encode(verified.public_key_der);
    match manifest_obj.get("key") {
        Some(Value::String(existing_key)) => {
            if derive_crx_id_from_base64_key(existing_key).as_deref() != Some(verified.id.as_str()) {
                return Err("CRX3 manifest.json의 key가 패키지 ID와 일치하지 않습니다.".to_string());
            }
        }
        Some(_) => {
            return Err("CRX3 manifest.json의 key 필드 형식이 올바르지 않습니다.".to_string());
        }
        None => {
            manifest_obj.insert("key".to_string(), Value::String(pub_b64));
            let updated = serde_json::to_vec_pretty(&manifest_val)
                .map_err(|e| format!("manifest.json 직렬화 실패: {e}"))?;
            if updated.len() > MAX_MANIFEST_BYTES {
                return Err("manifest.json 크기가 허용 상한을 초과했습니다.".to_string());
            }
            let tmp_m = staging_dir.join(".manifest.json.tmp");
            fs::write(&tmp_m, &updated).map_err(|e| format!("manifest.json 기록 실패: {e}"))?;
            fs::rename(&tmp_m, &manifest_path)
                .map_err(|e| format!("manifest.json 교체 실패: {e}"))?;
        }
    }

    let mut inspected = inspect_unpacked_mv3_extension(&staging_dir)?;
    if inspected.id != verified.id {
        return Err("추출된 확장의 ID가 CRX3 서명 ID와 일치하지 않습니다.".to_string());
    }

    let id_dir = ext_root.join(&verified.id);
    if fs::symlink_metadata(&id_dir).is_err() {
        fs::create_dir(&id_dir).map_err(|e| format!("확장 ID 디렉터리 생성 실패: {e}"))?;
    } else {
        let imeta = fs::symlink_metadata(&id_dir)
            .map_err(|e| format!("확장 ID 디렉터리 확인 실패: {e}"))?;
        if !imeta.is_dir() || has_reparse_flag(&imeta) {
            return Err("확장 ID 디렉터리 보안 검증에 실패했습니다.".to_string());
        }
    }

    let version_folder = format!("v-{}-{}", inspected.version, uniq);
    let final_dir = id_dir.join(version_folder);
    fs::rename(&staging_dir, &final_dir).map_err(|e| format!("확장 최종 경로 이동 실패: {e}"))?;
    staging_guard.disarm();

    let canon_final = fs::canonicalize(&final_dir).unwrap_or(final_dir);
    let final_str = canon_final.to_string_lossy().into_owned();
    let final_clean = final_str.strip_prefix(r"\\?\").unwrap_or(&final_str).to_string();

    inspected.path = final_clean.clone();
    inspected.managed_dir = Some(final_clean);
    inspected.source = source;
    inspected.last_checked_ms = now_ms;
    Ok(inspected)
}

fn read_local_crx_file(raw_path: &Path) -> Result<Vec<u8>, String> {
    let validated = validate_local_extension_dir(raw_path)?;
    ensure_no_ancestor_reparse(&validated)?;
    let meta = fs::symlink_metadata(&validated)
        .map_err(|_| "지정한 .crx 파일을 찾을 수 없습니다.".to_string())?;
    if !meta.is_file() || has_reparse_flag(&meta) {
        return Err("심볼릭 링크나 비정상 파일은 CRX 패키지로 허용되지 않습니다.".to_string());
    }
    let canonical = fs::canonicalize(&validated)
        .map_err(|_| "CRX 파일 경로 정규화에 실패했습니다.".to_string())?;
    let canon_str = canonical.to_string_lossy();
    if canon_str.starts_with(r"\\?\UNC\") || canon_str.starts_with(r"\\?\unc\") {
        return Err("네트워크(UNC) 경로로 연결된 CRX 파일은 허용되지 않습니다.".to_string());
    }
    let canon_clean = canon_str.strip_prefix(r"\\?\").unwrap_or(&canon_str);
    let _ = validate_local_extension_dir(Path::new(canon_clean))?;
    if meta.len() > MAX_CRX_BYTES as u64 {
        return Err("CRX 파일 크기가 허용 상한(32 MiB)을 초과했습니다.".to_string());
    }
    let file = open_no_reparse_readonly(&validated)?;
    let fmeta = file.metadata().map_err(|e| format!("열린 CRX 파일 확인 실패: {e}"))?;
    if !fmeta.is_file() || has_reparse_flag(&fmeta) || fmeta.len() > MAX_CRX_BYTES as u64 {
        return Err("열린 CRX 파일 보안 검증에 실패했습니다.".to_string());
    }
    let mut buf = Vec::new();
    file.take((MAX_CRX_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("CRX 파일 읽기 실패: {e}"))?;
    if buf.len() > MAX_CRX_BYTES {
        return Err("CRX 파일 크기가 허용 상한(32 MiB)을 초과했습니다.".to_string());
    }
    Ok(buf)
}

pub fn handle_request(profile_dir: &Path, body: &[u8]) -> Result<Value, String> {
    handle_parsed_request(profile_dir, ExtensionApiRequest::parse(body)?, |_, _, _| Ok(()))
}

/// The host can validate a candidate against the registry while the write lock is held.
pub fn handle_parsed_request(
    profile_dir: &Path,
    req: ExtensionApiRequest,
    validate_shortcut: impl FnOnce(&str, &str, &[ManagedExtension]) -> Result<(), String>,
) -> Result<Value, String> {
    // Perform remote CWS HTTP fetch outside profile_lock so slow network I/O never stalls other tabs/calls.
    let prefetched_cws: Option<(String, Vec<u8>)> = match &req {
        ExtensionApiRequest::InstallCws { id_or_url } => {
            let ext_id = parse_cws_extension_id(id_or_url)?;
            let bytes = download_cws_crx(&ext_id)?;
            Some((ext_id, bytes))
        }
        ExtensionApiRequest::UpdateCws { id } => {
            if !is_valid_extension_id(id) || id == SHELL_EXTENSION_ID {
                return Err("올바르지 않은 확장 ID 형식입니다.".to_string());
            }
            {
                let lock = profile_lock(profile_dir);
                let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let reg = load_registry_unlocked(profile_dir)?;
                let existing = reg
                    .extensions
                    .iter()
                    .find(|e| e.id == *id)
                    .ok_or_else(|| "등록된 확장 프로그램을 찾을 수 없습니다.".to_string())?;
                if existing.source != ExtensionSource::Cws {
                    return Err("Chrome 웹 스토어에서 설치한 확장 프로그램만 원격 업데이트할 수 있습니다.".to_string());
                }
            }
            let bytes = download_cws_crx(id)?;
            Some((id.clone(), bytes))
        }
        _ => None,
    };

    let lock = profile_lock(profile_dir);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut reg = load_registry_unlocked(profile_dir)?;
    let mut up_to_date = false;
    let mut note_override: Option<String> = None;

    match req {
        ExtensionApiRequest::List {} => {}
        ExtensionApiRequest::ListPinned {} => {
            let pinned: Vec<PinnedToolbarExtension> = reg
                .extensions
                .iter()
                .filter(|ext| {
                    ext.enabled
                        && ext.pinned
                        && is_valid_extension_id(&ext.id)
                        && ext.id != SHELL_EXTENSION_ID
                })
                .map(|ext| PinnedToolbarExtension {
                    id: ext.id.clone(),
                    name: ext.name.clone(),
                    title: ext.action_title.clone(),
                    popup_url: ext
                        .popup_path
                        .as_deref()
                        .and_then(sanitize_relative_popup_path)
                        .map(|rel| format!("chrome-extension://{}/{}", ext.id, rel)),
                    shortcut: ext.user_shortcut.clone(),
                })
                .collect();
            return Ok(json!({ "ok": true, "pinned": pinned }));
        }
        ExtensionApiRequest::AddUnpacked { path } => {
            let clean = path.trim();
            if clean.is_empty() || clean.contains('\0') {
                return Err("확장 폴더 경로가 비어 있습니다.".to_string());
            }
            let inspected = inspect_unpacked_mv3_extension(Path::new(clean))?;
            let mut old_managed: Option<(String, Option<String>)> = None;
            if let Some(existing) = reg.extensions.iter_mut().find(|e| e.id == inspected.id) {
                let was_pinned = existing.pinned;
                let was_enabled = existing.enabled;
                let prev_shortcut = existing.user_shortcut.clone();
                if existing.managed_dir.is_some() {
                    old_managed = Some((existing.id.clone(), existing.managed_dir.clone()));
                }
                *existing = inspected;
                existing.pinned = was_pinned;
                existing.enabled = was_enabled;
                if !prev_shortcut.is_empty() {
                    existing.user_shortcut = prev_shortcut;
                }
            } else {
                if reg.extensions.len() >= MAX_MANAGED_EXTENSIONS {
                    return Err("등록 가능한 외부 확장 프로그램 최대 개수(32개)에 도달했습니다.".to_string());
                }
                reg.extensions.push(inspected);
            }
            save_registry_unlocked(profile_dir, &reg)?;
            if let Some((eid, mdir)) = old_managed {
                cleanup_managed_dir_if_owned(profile_dir, &eid, mdir.as_deref());
            }
        }
        ExtensionApiRequest::InstallCws { .. } => {
            let (ext_id, bytes) = prefetched_cws
                .ok_or_else(|| "CWS 패키지 데이터가 비어 있습니다.".to_string())?;
            let verified = verify_crx3_package(&bytes, Some(&ext_id))?;
            let exists = reg.extensions.iter().any(|e| e.id == ext_id);
            if !exists && reg.extensions.len() >= MAX_MANAGED_EXTENSIONS {
                return Err("등록 가능한 외부 확장 프로그램 최대 개수(32개)에 도달했습니다.".to_string());
            }
            let installed = install_verified_crx3_package(
                profile_dir,
                &verified,
                ExtensionSource::Cws,
            )?;
            let mut old_managed: Option<String> = None;
            if let Some(existing) = reg.extensions.iter_mut().find(|e| e.id == installed.id) {
                let was_pinned = existing.pinned;
                let was_enabled = existing.enabled;
                let prev_shortcut = existing.user_shortcut.clone();
                if existing.managed_dir.as_deref() != installed.managed_dir.as_deref() {
                    old_managed = existing.managed_dir.clone();
                }
                *existing = installed;
                existing.pinned = was_pinned;
                existing.enabled = was_enabled;
                if !prev_shortcut.is_empty() {
                    existing.user_shortcut = prev_shortcut;
                }
            } else {
                reg.extensions.push(installed);
            }
            if let Err(e) = save_registry_unlocked(profile_dir, &reg) {
                if let Some(new_ext) = reg.extensions.iter().find(|e| e.id == ext_id) {
                    cleanup_managed_dir_if_owned(profile_dir, &ext_id, new_ext.managed_dir.as_deref());
                }
                return Err(e);
            }
            cleanup_managed_dir_if_owned(profile_dir, &ext_id, old_managed.as_deref());
        }
        ExtensionApiRequest::InstallCrxFile { path } => {
            let clean = path.trim();
            if clean.is_empty() || clean.contains('\0') {
                return Err("설치할 .crx 파일 경로가 비어 있습니다.".to_string());
            }
            let bytes = read_local_crx_file(Path::new(clean))?;
            let verified = verify_crx3_package(&bytes, None)?;
            let exists = reg.extensions.iter().any(|e| e.id == verified.id);
            if !exists && reg.extensions.len() >= MAX_MANAGED_EXTENSIONS {
                return Err("등록 가능한 외부 확장 프로그램 최대 개수(32개)에 도달했습니다.".to_string());
            }
            let installed = install_verified_crx3_package(
                profile_dir,
                &verified,
                ExtensionSource::CrxFile,
            )?;
            let ext_id = installed.id.clone();
            let mut old_managed: Option<String> = None;
            if let Some(existing) = reg.extensions.iter_mut().find(|e| e.id == ext_id) {
                let was_pinned = existing.pinned;
                let was_enabled = existing.enabled;
                let prev_shortcut = existing.user_shortcut.clone();
                if existing.managed_dir.as_deref() != installed.managed_dir.as_deref() {
                    old_managed = existing.managed_dir.clone();
                }
                *existing = installed;
                existing.pinned = was_pinned;
                existing.enabled = was_enabled;
                if !prev_shortcut.is_empty() {
                    existing.user_shortcut = prev_shortcut;
                }
            } else {
                reg.extensions.push(installed);
            }
            if let Err(e) = save_registry_unlocked(profile_dir, &reg) {
                if let Some(new_ext) = reg.extensions.iter().find(|e| e.id == ext_id) {
                    cleanup_managed_dir_if_owned(profile_dir, &ext_id, new_ext.managed_dir.as_deref());
                }
                return Err(e);
            }
            cleanup_managed_dir_if_owned(profile_dir, &ext_id, old_managed.as_deref());
        }
        ExtensionApiRequest::UpdateCws { .. } => {
            let (ext_id, bytes) = prefetched_cws
                .ok_or_else(|| "CWS 업데이트 패키지 데이터가 비어 있습니다.".to_string())?;
            let now_ms = unix_ms();
            let verified = verify_crx3_package(&bytes, Some(&ext_id))?;
            let candidate_ver = peek_crx3_manifest_version(&verified)?;
            let current_ver = {
                let existing = reg
                    .extensions
                    .iter()
                    .find(|e| e.id == ext_id)
                    .ok_or_else(|| "등록된 확장 프로그램을 찾을 수 없습니다.".to_string())?;
                if existing.source != ExtensionSource::Cws {
                    return Err("Chrome 웹 스토어에서 설치한 확장 프로그램만 원격 업데이트할 수 있습니다.".to_string());
                }
                existing.version.clone()
            };
            if compare_extension_versions(&candidate_ver, &current_ver) == Ordering::Greater {
                let candidate = install_verified_crx3_package(
                    profile_dir,
                    &verified,
                    ExtensionSource::Cws,
                )?;
                let mut old_managed: Option<String> = None;
                let new_ver = candidate.version.clone();
                if let Some(existing) = reg.extensions.iter_mut().find(|e| e.id == ext_id) {
                    let was_pinned = existing.pinned;
                    let was_enabled = existing.enabled;
                    let prev_shortcut = existing.user_shortcut.clone();
                    if existing.managed_dir.as_deref() != candidate.managed_dir.as_deref() {
                        old_managed = existing.managed_dir.clone();
                    }
                    *existing = candidate;
                    existing.pinned = was_pinned;
                    existing.enabled = was_enabled;
                    existing.last_checked_ms = now_ms;
                    if !prev_shortcut.is_empty() {
                        existing.user_shortcut = prev_shortcut;
                    }
                }
                if let Err(e) = save_registry_unlocked(profile_dir, &reg) {
                    if let Some(new_ext) = reg.extensions.iter().find(|e| e.id == ext_id) {
                        cleanup_managed_dir_if_owned(profile_dir, &ext_id, new_ext.managed_dir.as_deref());
                    }
                    return Err(e);
                }
                cleanup_managed_dir_if_owned(profile_dir, &ext_id, old_managed.as_deref());
                note_override = Some(format!(
                    "버전 {new_ver}로 업데이트되었습니다. 브라우저 재시작 시 적용됩니다."
                ));
            } else {
                if let Some(existing) = reg.extensions.iter_mut().find(|e| e.id == ext_id) {
                    existing.last_checked_ms = now_ms;
                }
                save_registry_unlocked(profile_dir, &reg)?;
                up_to_date = true;
                note_override = Some("이미 최신 버전입니다.".to_string());
            }
        }
        ExtensionApiRequest::SetEnabled { id, enabled } => {
            if !is_valid_extension_id(&id) || id == SHELL_EXTENSION_ID {
                return Err("올바르지 않은 확장 ID 형식입니다.".to_string());
            }
            let index = reg
                .extensions
                .iter()
                .position(|e| e.id == id)
                .ok_or_else(|| "등록된 확장 프로그램을 찾을 수 없습니다.".to_string())?;
            let item = &reg.extensions[index];
            if enabled
                && !item.enabled
                && item.supports_action_shortcut()
                && !item.user_shortcut.is_empty()
            {
                validate_shortcut(&id, &item.user_shortcut, &reg.extensions)?;
            }
            reg.extensions[index].enabled = enabled;
            save_registry_unlocked(profile_dir, &reg)?;
        }
        ExtensionApiRequest::SetPinned { id, pinned } => {
            if !is_valid_extension_id(&id) {
                return Err("올바르지 않은 확장 ID 형식입니다.".to_string());
            }
            let item = reg
                .extensions
                .iter_mut()
                .find(|e| e.id == id)
                .ok_or_else(|| "등록된 확장 프로그램을 찾을 수 없습니다.".to_string())?;
            item.pinned = pinned;
            save_registry_unlocked(profile_dir, &reg)?;
        }
        ExtensionApiRequest::SetShortcut { id, shortcut } => {
            if !is_valid_extension_id(&id) || id == SHELL_EXTENSION_ID {
                return Err("올바르지 않은 확장 ID 형식입니다.".to_string());
            }
            let index = reg
                .extensions
                .iter()
                .position(|e| e.id == id)
                .ok_or_else(|| "등록된 확장 프로그램을 찾을 수 없습니다.".to_string())?;
            if !reg.extensions[index].supports_action_shortcut() {
                return Err(UNSUPPORTED_ACTION.to_owned());
            }
            let clean = shortcut.trim();
            if sanitize_text(&shortcut, 48) != clean {
                return Err("허용되지 않은 단축키 형식입니다.".to_string());
            }
            if !clean.is_empty() {
                validate_shortcut(&id, clean, &reg.extensions)?;
            }
            reg.extensions[index].user_shortcut = clean.to_owned();
            save_registry_unlocked(profile_dir, &reg)?;
        }
        ExtensionApiRequest::Remove { id } => {
            if !is_valid_extension_id(&id) {
                return Err("올바르지 않은 확장 ID 형식입니다.".to_string());
            }
            let removed_dirs: Vec<String> = reg
                .extensions
                .iter()
                .filter(|e| e.id == id)
                .filter_map(|e| e.managed_dir.clone())
                .collect();
            let before = reg.extensions.len();
            reg.extensions.retain(|e| e.id != id);
            if reg.extensions.len() == before {
                return Err("삭제할 확장 프로그램을 찾을 수 없습니다.".to_string());
            }
            save_registry_unlocked(profile_dir, &reg)?;
            for mdir in removed_dirs {
                cleanup_managed_dir_if_owned(profile_dir, &id, Some(&mdir));
            }
        }
    }

    let extensions: Vec<_> = reg
        .extensions
        .iter()
        .map(|ext| {
            let mut item = json!(ext);
            item["supports_action_shortcut"] = json!(ext.supports_action_shortcut());
            item
        })
        .collect();
    Ok(json!({
        "ok": true,
        "cws_url": CHROME_WEB_STORE_URL,
        "up_to_date": up_to_date,
        "restart_required_note": note_override.unwrap_or_else(|| "외부 확장 프로그램 활성/비활성 변경은 브라우저 재시작 시 반영됩니다.".to_string()),
        "extensions": extensions,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::var_os("LOCALAPPDATA")
            .map(|p| PathBuf::from(p).join("Temp"))
            .filter(|p| p.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join(format!("naru-ext-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_mv3_ext(dir: &Path, manifest_json: &str, with_popup: bool) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("manifest.json"), manifest_json).unwrap();
        if with_popup {
            fs::write(dir.join("popup.html"), "<!doctype html><title>Popup</title>").unwrap();
        }
    }

    #[test]
    fn rejects_mv2_and_forbidden_internal_hosts() {
        let root = temp_dir("validate");
        let mv2 = root.join("mv2");
        write_mv3_ext(
            &mv2,
            r#"{"manifest_version":2,"name":"Old","version":"1.0"}"#,
            false,
        );
        assert!(inspect_unpacked_mv3_extension(&mv2).is_err());

        let evil_api = root.join("evil-api");
        write_mv3_ext(
            &evil_api,
            r#"{"manifest_version":3,"name":"Evil","version":"1.0","host_permissions":["https://naru-api.localhost/*"]}"#,
            false,
        );
        assert!(inspect_unpacked_mv3_extension(&evil_api).is_err());

        let traversal_popup = root.join("bad-popup");
        write_mv3_ext(
            &traversal_popup,
            r#"{"manifest_version":3,"name":"BadPopup","version":"1.0","action":{"default_popup":"../secret.html"}}"#,
            false,
        );
        assert!(inspect_unpacked_mv3_extension(&traversal_popup)
            .unwrap()
            .popup_path
            .is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn registry_crud_and_enabled_dirs_roundtrip() {
        let root = temp_dir("crud");
        let profile = root.join("profile");
        fs::create_dir_all(&profile).unwrap();
        let ext_dir = root.join("sample-mv3");
        write_mv3_ext(
            &ext_dir,
            r#"{
              "manifest_version": 3,
              "name": "Sample Reader",
              "version": "1.2.3",
              "description": "Helper",
              "action": { "default_popup": "popup.html", "default_title": "Open Sample" },
              "commands": { "_execute_action": { "suggested_key": { "windows": "Alt+Shift+E" } } },
              "host_permissions": ["https://example.com/*"]
            }"#,
            true,
        );

        let add_body = serde_json::to_vec(&json!({
            "action": "add_unpacked",
            "path": ext_dir.to_string_lossy()
        }))
        .unwrap();
        let res = handle_request(&profile, &add_body).unwrap();
        assert_eq!(res["ok"], true);
        let id = res["extensions"][0]["id"].as_str().unwrap().to_string();
        assert!(is_valid_extension_id(&id));
        assert_ne!(id, SHELL_EXTENSION_ID);
        assert_eq!(res["extensions"][0]["popup_path"], "popup.html");
        assert_eq!(res["extensions"][0]["supports_action_shortcut"], true);
        assert_eq!(enabled_extension_dirs(&profile).len(), 1);

        // Pin + shortcut
        handle_request(
            &profile,
            &serde_json::to_vec(&json!({"action":"set_pinned","id":id,"pinned":true})).unwrap(),
        )
        .unwrap();
        handle_request(
            &profile,
            &serde_json::to_vec(&json!({"action":"set_shortcut","id":id,"shortcut":"Ctrl+Shift+U"})).unwrap(),
        )
        .unwrap();
        let pinned = pinned_toolbar_extensions(&profile);
        assert_eq!(pinned.len(), 1);
        assert_eq!(pinned[0].shortcut, "Ctrl+Shift+U");
        assert_eq!(
            pinned[0].popup_url.as_deref(),
            Some(format!("chrome-extension://{id}/popup.html").as_str())
        );

        // Disable removes from enabled_extension_dirs and pinned toolbar
        handle_request(
            &profile,
            &serde_json::to_vec(&json!({"action":"set_enabled","id":id,"enabled":false})).unwrap(),
        )
        .unwrap();
        assert!(enabled_extension_dirs(&profile).is_empty());
        assert!(pinned_toolbar_extensions(&profile).is_empty());

        // Remove
        handle_request(
            &profile,
            &serde_json::to_vec(&json!({"action":"remove","id":id})).unwrap(),
        )
        .unwrap();
        let listed = handle_request(&profile, br#"{"action":"list"}"#).unwrap();
        assert_eq!(listed["extensions"].as_array().unwrap().len(), 0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn key_id_and_wildcard_internal_host_blocking_and_shortcuts() {
        let root = temp_dir("sec");
        let profile = root.join("profile");
        fs::create_dir_all(&profile).unwrap();

        // 1. manifest.json "key" must determine extension ID (not overwritten by path hash).
        let keyed_dir = root.join("keyed-ext");
        fs::create_dir_all(&keyed_dir).unwrap();
        let pub_key_b64 = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAu1SU1LfVLPHCozMxH2Mo4lgO";
        fs::write(
            keyed_dir.join("manifest.json"),
            format!(
                r#"{{
                  "manifest_version": 3,
                  "name": "Keyed Helper",
                  "version": "1.0.0",
                  "key": "{pub_key_b64}",
                  "action": {{ "default_popup": "popup.html" }},
                  "commands": {{ "run-task": {{ "suggested_key": {{ "windows": "Ctrl+Shift+Y" }} }} }},
                  "host_permissions": ["https://example.org/*"]
                }}"#
            ),
        )
        .unwrap();
        fs::write(keyed_dir.join("popup.html"), "<!doctype html><html></html>").unwrap();

        let expected_key_id = derive_crx_id_from_base64_key(pub_key_b64).unwrap();
        let expected_path_id = derive_extension_id_from_path(&keyed_dir);
        assert_ne!(expected_key_id, expected_path_id);

        let add_ok = handle_request(
            &profile,
            &serde_json::to_vec(&json!({"action": "add_unpacked", "path": keyed_dir.to_string_lossy()})).unwrap(),
        )
        .unwrap();
        assert_eq!(add_ok["extensions"][0]["id"], expected_key_id);
        let shortcuts = enabled_extension_shortcuts(&profile);
        assert!(shortcuts.iter().any(|(id, cmd, ch)| id == &expected_key_id && cmd == "run-task" && ch == "Ctrl+Shift+Y"));

        // 2. Wildcards with arbitrary paths, content_scripts, >64th entries, and UNC/ADS/relative paths must be blocked.
        let mut big_perms = vec!["\"https://example.com/*\"".to_string(); 65];
        big_perms.push("\"https://naru-api.localhost/*\"".to_string());
        for (idx, bad_manifest) in [
            r#"{"manifest_version":3,"name":"Bad1","version":"1.0","host_permissions":["<all_urls>"]}"#.to_string(),
            r#"{"manifest_version":3,"name":"Bad2","version":"1.0","host_permissions":["*://*/*"]}"#.to_string(),
            r#"{"manifest_version":3,"name":"Bad2b","version":"1.0","host_permissions":["https://*/v1/*"]}"#.to_string(),
            r#"{"manifest_version":3,"name":"Bad2c","version":"1.0","host_permissions":["*://*/v1/*"]}"#.to_string(),
            r#"{"manifest_version":3,"name":"Bad2d","version":"1.0","host_permissions":["https://*/"]}"#.to_string(),
            r#"{"manifest_version":3,"name":"Bad3","version":"1.0","host_permissions":["*://*.localhost/*"]}"#.to_string(),
            r#"{"manifest_version":3,"name":"Bad4","version":"1.0","content_scripts":[{"matches":["http://naru.localhost/*"],"js":["c.js"]}]}"#.to_string(),
            format!(r#"{{"manifest_version":3,"name":"Bad5","version":"1.0","host_permissions":[{}]}}"#, big_perms.join(",")),
        ]
        .into_iter()
        .enumerate()
        {
            let bad_dir = root.join(format!("bad-{idx}"));
            fs::create_dir_all(&bad_dir).unwrap();
            fs::write(bad_dir.join("manifest.json"), bad_manifest).unwrap();
            assert!(
                inspect_unpacked_mv3_extension(&bad_dir).is_err(),
                "expected bad-{idx} to be rejected"
            );
        }

        for bad_path in [
            r"\\attacker-smb\share\ext",
            r"\\?\C:\ext",
            r"relative\ext",
            r"C:relative_ext",
            r"C:\ext:ads",
        ] {
            assert!(
                inspect_unpacked_mv3_extension(Path::new(bad_path)).is_err(),
                "expected UNC/ADS/relative path rejected: {bad_path}"
            );
        }

        // 3. Updating _execute_action shortcut uses user_shortcut as SoT without stale duplicate
        let exec_dir = root.join("exec-action-ext");
        write_mv3_ext(
            &exec_dir,
            r#"{"manifest_version":3,"name":"Exec","version":"1.0","action":{"default_popup":"popup.html"},"commands":{"_execute_action":{"suggested_key":{"windows":"Alt+Shift+Q"}}}}"#,
            true,
        );
        let added = handle_request(
            &profile,
            &serde_json::to_vec(&json!({"action":"add_unpacked","path":exec_dir.to_string_lossy()})).unwrap(),
        )
        .unwrap();
        let eid = added["extensions"].as_array().unwrap().iter().find(|x| x["name"] == "Exec").unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            enabled_extension_shortcuts(&profile).iter().filter(|(id, cmd, _)| id == &eid && cmd == "_execute_action").count(),
            1
        );
        handle_request(
            &profile,
            &serde_json::to_vec(&json!({"action":"set_shortcut","id":eid,"shortcut":"Ctrl+Shift+M"})).unwrap(),
        )
        .unwrap();
        let sc_after: Vec<_> = enabled_extension_shortcuts(&profile)
            .into_iter()
            .filter(|(id, cmd, _)| id == &eid && cmd == "_execute_action")
            .collect();
        assert_eq!(sc_after.len(), 1);
        assert_eq!(sc_after[0].2, "Ctrl+Shift+M");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn action_shortcut_requires_a_valid_managed_popup() {
        let root = temp_dir("action-support");
        let path = root.join("popup");
        write_mv3_ext(
            &path,
            r#"{"manifest_version":3,"name":"Popup","version":"1.0","action":{"default_popup":"popup.html"}}"#,
            true,
        );
        let popup = inspect_unpacked_mv3_extension(&path).unwrap();
        assert!(popup.supports_action_shortcut());
        for popup_path in [None, Some("../popup.html".to_owned())] {
            let extension = ManagedExtension { popup_path, ..popup.clone() };
            assert!(!extension.supports_action_shortcut());
        }
        for id in [SHELL_EXTENSION_ID, "invalid-id"] {
            let extension = ManagedExtension { id: id.to_owned(), ..popup.clone() };
            assert!(!extension.supports_action_shortcut());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn popup_less_legacy_shortcut_is_preserved_without_reserving_the_chord() {
        let root = temp_dir("legacy-action");
        let profile = root.join("profile");
        fs::create_dir(&profile).unwrap();
        let legacy_dir = root.join("legacy");
        let popup_dir = root.join("popup");
        write_mv3_ext(
            &legacy_dir,
            r#"{"manifest_version":3,"name":"Legacy","version":"1.0","commands":{"_execute_action":{"suggested_key":{"windows":"Alt+Shift+Q"}},"run-task":{"suggested_key":{"windows":"Alt+Shift+P"}}}}"#,
            false,
        );
        write_mv3_ext(
            &popup_dir,
            r#"{"manifest_version":3,"name":"Popup","version":"1.0","action":{"default_popup":"popup.html"}}"#,
            true,
        );
        let mut legacy = inspect_unpacked_mv3_extension(&legacy_dir).unwrap();
        let popup = inspect_unpacked_mv3_extension(&popup_dir).unwrap();
        legacy.enabled = false;
        assert_eq!(legacy.user_shortcut, "Alt+Shift+Q");
        save_registry_unlocked(
            &profile,
            &ExtensionsRegistry {
                version: SCHEMA_VERSION,
                extensions: vec![legacy.clone(), popup.clone()],
            },
        )
        .unwrap();

        for shortcut in ["Alt+Shift+R", ""] {
            let result = handle_parsed_request(
                &profile,
                ExtensionApiRequest::SetShortcut {
                    id: legacy.id.clone(),
                    shortcut: shortcut.to_owned(),
                },
                |_, _, _| panic!("popup-less extensions skip action shortcut validation"),
            );
            assert_eq!(result, Err(UNSUPPORTED_ACTION.to_owned()));
            assert_eq!(load_registry_unlocked(&profile).unwrap().extensions[0], legacy);
        }
        let enabled = handle_parsed_request(
            &profile,
            ExtensionApiRequest::SetEnabled { id: legacy.id.clone(), enabled: true },
            |_, _, _| panic!("a legacy action chord cannot block enabling a popup-less extension"),
        )
        .unwrap();
        assert_eq!(enabled["extensions"][0]["enabled"], true);
        assert_eq!(enabled["extensions"][0]["supports_action_shortcut"], false);
        assert_eq!(enabled["extensions"][0]["user_shortcut"], "Alt+Shift+Q");
        let named = (legacy.id, "run-task".to_owned(), "Alt+Shift+P".to_owned());
        assert_eq!(enabled_extension_shortcuts(&profile), vec![named.clone()]);

        handle_request(
            &profile,
            &serde_json::to_vec(&json!({
                "action": "set_shortcut", "id": popup.id, "shortcut": "Alt+Shift+Q",
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            enabled_extension_shortcuts(&profile),
            vec![named, (popup.id, "_execute_action".to_owned(), "Alt+Shift+Q".to_owned())],
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    fn build_p256_spki_and_keypair() -> (signature::EcdsaKeyPair, Vec<u8>) {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = signature::EcdsaKeyPair::generate_pkcs8(
            &signature::ECDSA_P256_SHA256_ASN1_SIGNING,
            &rng,
        )
        .unwrap();
        let kp = signature::EcdsaKeyPair::from_pkcs8(
            &signature::ECDSA_P256_SHA256_ASN1_SIGNING,
            pkcs8.as_ref(),
            &rng,
        )
        .unwrap();
        let pub_raw = signature::KeyPair::public_key(&kp).as_ref();
        assert_eq!(pub_raw.len(), 65);
        // DER SPKI for ECDSA P-256 (91 bytes)
        let mut spki = vec![
            0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06,
            0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
        ];
        spki.extend_from_slice(pub_raw);
        (kp, spki)
    }

    #[cfg(windows)]
    fn encode_proto_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut b = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    #[cfg(windows)]
    fn encode_proto_bytes(field: u64, data: &[u8], out: &mut Vec<u8>) {
        encode_proto_varint((field << 3) | 2, out);
        encode_proto_varint(data.len() as u64, out);
        out.extend_from_slice(data);
    }

    #[cfg(windows)]
    fn build_zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, content) in entries {
                zw.start_file(*name, opts).unwrap();
                zw.write_all(content).unwrap();
            }
            zw.finish().unwrap();
        }
        buf.into_inner()
    }

    #[cfg(windows)]
    fn build_signed_crx3(
        kp: &signature::EcdsaKeyPair,
        spki: &[u8],
        zip_bytes: &[u8],
        crx_id_override: Option<&[u8]>,
    ) -> (String, Vec<u8>) {
        let h = Sha256::digest(spki);
        let crx_id = crx_id_override.unwrap_or(&h[..16]);
        let mut signed_data = Vec::new();
        encode_proto_bytes(1, crx_id, &mut signed_data);

        let mut msg = Vec::new();
        msg.extend_from_slice(b"CRX3 SignedData\0");
        msg.extend_from_slice(&(signed_data.len() as u32).to_le_bytes());
        msg.extend_from_slice(&signed_data);
        msg.extend_from_slice(zip_bytes);

        let rng = ring::rand::SystemRandom::new();
        let sig = kp.sign(&rng, &msg).unwrap();

        let mut proof = Vec::new();
        encode_proto_bytes(1, spki, &mut proof);
        encode_proto_bytes(2, sig.as_ref(), &mut proof);

        let mut header = Vec::new();
        encode_proto_bytes(3, &proof, &mut header);
        encode_proto_bytes(10000, &signed_data, &mut header);

        let mut crx = Vec::new();
        crx.extend_from_slice(b"Cr24");
        crx.extend_from_slice(&3u32.to_le_bytes());
        crx.extend_from_slice(&(header.len() as u32).to_le_bytes());
        crx.extend_from_slice(&header);
        crx.extend_from_slice(zip_bytes);
        (crx_bytes_to_id(crx_id).unwrap(), crx)
    }

    #[test]
    fn parses_cws_urls_and_blocks_invalid_or_shell_ids() {
        let sample_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert_eq!(parse_cws_extension_id(sample_id).unwrap(), sample_id);
        assert_eq!(
            parse_cws_extension_id(&format!(
                "https://chromewebstore.google.com/detail/sample-ext/{sample_id}?hl=ko"
            ))
            .unwrap(),
            sample_id
        );
        assert_eq!(
            parse_cws_extension_id(&format!(
                "https://chrome.google.com/webstore/detail/sample/{sample_id}"
            ))
            .unwrap(),
            sample_id
        );
        assert!(parse_cws_extension_id(SHELL_EXTENSION_ID).is_err());
        assert!(parse_cws_extension_id(&format!("http://chromewebstore.google.com/detail/x/{sample_id}")).is_err());
        assert!(parse_cws_extension_id(&format!("https://evil.example/detail/x/{sample_id}")).is_err());
        assert!(parse_cws_extension_id("not-an-id").is_err());

        assert!(is_allowed_cws_download_url(
            &Url::parse("https://clients2.google.com/service/update2/crx").unwrap()
        ));
        assert!(is_allowed_cws_download_url(
            &Url::parse("https://redirector.gvt1.com/edgedl/release2/crx/ext.crx").unwrap()
        ));
        assert!(!is_allowed_cws_download_url(
            &Url::parse("https://127.0.0.1/ext.crx").unwrap()
        ));
        assert!(!is_allowed_cws_download_url(
            &Url::parse("https://evil.example/ext.crx").unwrap()
        ));
    }

    #[cfg(windows)]
    #[test]
    fn crx3_signature_verification_extract_upgrade_and_security_rejections() {
        let root = temp_dir("crx3");
        let profile = root.join("profile");
        fs::create_dir_all(&profile).unwrap();

        let (kp, spki) = build_p256_spki_and_keypair();
        let zip_v1 = build_zip_bytes(&[
            (
                "manifest.json",
                br#"{"manifest_version":3,"name":"CRX Sample","version":"1.0.0","action":{"default_popup":"popup.html"},"host_permissions":["https://example.org/*"]}"#,
            ),
            ("popup.html", b"<!doctype html><title>V1</title>"),
        ]);
        let (ext_id, mut crx_v1) = build_signed_crx3(&kp, &spki, &zip_v1, None);

        // 1. Valid local .crx install succeeds, injects key matching CRX ID, and sets CrxFile source.
        let crx_path = root.join("sample_v1.crx");
        fs::write(&crx_path, &crx_v1).unwrap();
        let res = handle_request(
            &profile,
            &serde_json::to_vec(&json!({"action":"install_crx_file","path":crx_path.to_string_lossy()})).unwrap(),
        )
        .unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["extensions"][0]["id"], ext_id);
        assert_eq!(res["extensions"][0]["version"], "1.0.0");
        assert_eq!(res["extensions"][0]["source"], "crx_file");
        let v1_dir = PathBuf::from(res["extensions"][0]["managed_dir"].as_str().unwrap());
        assert!(v1_dir.join("manifest.json").is_file());
        assert_eq!(enabled_extension_dirs(&profile), vec![v1_dir.clone()]);

        // Pin & custom shortcut before upgrade.
        handle_request(
            &profile,
            &serde_json::to_vec(&json!({"action":"set_pinned","id":ext_id,"pinned":true})).unwrap(),
        )
        .unwrap();
        handle_request(
            &profile,
            &serde_json::to_vec(&json!({"action":"set_shortcut","id":ext_id,"shortcut":"Alt+Shift+R"})).unwrap(),
        )
        .unwrap();

        // 2. Tampering ZIP payload byte must fail cryptographic signature verification.
        let last_idx = crx_v1.len() - 1;
        crx_v1[last_idx] ^= 0xFF;
        assert!(verify_crx3_package(&crx_v1, Some(&ext_id)).is_err());

        // 3. Mismatched expected_id or wrong crx_id must fail closed.
        let (_, crx_bad_id) = build_signed_crx3(&kp, &spki, &zip_v1, Some(&[0x11; 16]));
        assert!(verify_crx3_package(&crx_bad_id, None).is_err());
        let (_, crx_good) = build_signed_crx3(&kp, &spki, &zip_v1, None);
        assert!(verify_crx3_package(&crx_good, Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")).is_err());

        // 4. Zip Slip (`../evil.js`) inside validly signed CRX3 must still be rejected during extraction.
        let zip_slip = build_zip_bytes(&[
            ("manifest.json", br#"{"manifest_version":3,"name":"Slip","version":"1.0"}"#),
            ("../evil.js", b"alert(1)"),
        ]);
        let (slip_id, crx_slip) = build_signed_crx3(&kp, &spki, &zip_slip, None);
        assert!(install_verified_crx3_bytes(&profile, &crx_slip, Some(&slip_id), ExtensionSource::CrxFile).is_err());

        // 5. Internal host permission (`naru-api.localhost`) inside signed CRX3 must be rejected.
        let zip_evil_perm = build_zip_bytes(&[(
            "manifest.json",
            br#"{"manifest_version":3,"name":"EvilHost","version":"1.0","host_permissions":["https://naru-api.localhost/*"]}"#,
        )]);
        let (evil_id, crx_evil) = build_signed_crx3(&kp, &spki, &zip_evil_perm, None);
        assert!(install_verified_crx3_bytes(&profile, &crx_evil, Some(&evil_id), ExtensionSource::CrxFile).is_err());

        // 6. Upgrade v1.0.0 -> v1.2.0 preserves pin/shortcut and cleans up old managed dir.
        let zip_v2 = build_zip_bytes(&[
            (
                "manifest.json",
                br#"{"manifest_version":3,"name":"CRX Sample","version":"1.2.0","action":{"default_popup":"popup.html"}}"#,
            ),
            ("popup.html", b"<!doctype html><title>V2</title>"),
        ]);
        let (_, crx_v2) = build_signed_crx3(&kp, &spki, &zip_v2, None);
        let crx_v2_path = root.join("sample_v2.crx");
        fs::write(&crx_v2_path, &crx_v2).unwrap();
        let up_res = handle_request(
            &profile,
            &serde_json::to_vec(&json!({"action":"install_crx_file","path":crx_v2_path.to_string_lossy()})).unwrap(),
        )
        .unwrap();
        assert_eq!(up_res["extensions"][0]["version"], "1.2.0");
        assert_eq!(up_res["extensions"][0]["pinned"], true);
        assert_eq!(up_res["extensions"][0]["user_shortcut"], "Alt+Shift+R");
        let v2_dir = PathBuf::from(up_res["extensions"][0]["managed_dir"].as_str().unwrap());
        assert_ne!(v1_dir, v2_dir);
        assert!(!v1_dir.exists(), "old managed version dir should be cleaned up");
        assert!(v2_dir.join("popup.html").is_file());

        // 7. Version comparator + Remove cleans managed_dir.
        assert_eq!(compare_extension_versions("1.2.0", "1.10.0"), Ordering::Less);
        assert_eq!(compare_extension_versions("2.0", "2.0.0"), Ordering::Equal);
        handle_request(
            &profile,
            &serde_json::to_vec(&json!({"action":"remove","id":ext_id})).unwrap(),
        )
        .unwrap();
        assert!(!v2_dir.exists(), "removed extension managed_dir should be deleted");

        // 8. Regression checks from Neon High audit:
        //    comma in path rejected, non-canonical loopback IPs rejected, CON .txt rejected, malformed b64 rejected.
        assert!(validate_local_extension_dir(Path::new(r"C:\dir\a,b")).is_err());
        assert!(is_forbidden_host_pattern("https://127.0.0.2/*"));
        assert!(is_forbidden_host_pattern("https://127.1/*"));
        assert!(is_forbidden_host_pattern("https://0.0/*"));
        assert!(is_forbidden_host_pattern("https://[0:0:0:0:0:0:0:1]/*"));
        assert!(is_forbidden_host_pattern("https://[::ffff:127.0.0.1]/*"));
        assert!(is_forbidden_host_pattern("https://[::]/*"));
        assert!(is_forbidden_host_pattern("https://0x7f000001/*"));
        assert!(is_forbidden_host_pattern("https://2130706433/*"));
        assert!(is_forbidden_host_pattern("chrome-untrusted://terminal/*"));
        assert!(is_forbidden_host_pattern("view-source:https://example.com/*"));
        assert!(is_windows_reserved_name("CON .txt"));
        assert!(derive_crx_id_from_base64_key("AA=A").is_none());
        assert!(is_valid_manifest_version("1.2.3"));
        assert!(!is_valid_manifest_version("1..2"));
        assert!(!is_valid_manifest_version(".."));

        let _ = fs::remove_dir_all(&root);
    }
}
