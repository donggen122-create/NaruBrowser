//! Browser site permission store (`<profile>/naru/site-permissions.json`).
//!
//! Persists per-origin decisions for ordinary web sites (notifications, camera,
//! microphone, geolocation, popups, autoplay, clipboard) using strict origin
//! normalization, Windows NTFS `PROTECTED_DACL` (`windows_security`),
//! anti-reparse/anti-hardlink checks, and atomic file replacement.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[cfg(windows)]
use std::fs::File;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
use url::{Host, Url};

#[cfg(windows)]
use crate::windows_security::prepare_private_directory;
use crate::windows_security::AclPolicy;

const VERSION: u32 = 1;
const FILE_NAME: &str = "site-permissions.json";
const MAX_ORIGIN_BYTES: usize = 2048;
const MAX_RULES: usize = 4096;
const MAX_FILE_BYTES: usize = 1024 * 1024;
const UNREADABLE_MSG: &str = "사이트 권한 파일을 읽지 못해 안전을 위해 기존 파일을 보존합니다.";
const CORRUPT_MSG: &str = "손상된 사이트 권한 파일을 백업하고 새로 초기화했습니다.";
const CORRUPT_KEPT_MSG: &str =
    "손상된 사이트 권한 파일을 이동할 수 없어 기존 파일을 그대로 보존합니다.";
const TOO_MANY_MSG: &str = "저장할 수 있는 사이트 권한 규칙 수를 초과했습니다.";

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserPermissionKind {
    Notifications,
    Camera,
    Microphone,
    Geolocation,
    Popups,
    Autoplay,
    Clipboard,
}

impl BrowserPermissionKind {
    pub const ALL: [Self; 7] = [
        Self::Notifications,
        Self::Camera,
        Self::Microphone,
        Self::Geolocation,
        Self::Popups,
        Self::Autoplay,
        Self::Clipboard,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Notifications => "notifications",
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::Geolocation => "geolocation",
            Self::Popups => "popups",
            Self::Autoplay => "autoplay",
            Self::Clipboard => "clipboard",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "notifications" | "notification" => Some(Self::Notifications),
            "camera" | "video" | "video_capture" => Some(Self::Camera),
            "microphone" | "mic" | "audio" | "audio_capture" => Some(Self::Microphone),
            "geolocation" | "location" => Some(Self::Geolocation),
            "popups" | "popup" => Some(Self::Popups),
            "autoplay" => Some(Self::Autoplay),
            "clipboard" | "clipboard_read" | "clipboard_write" => Some(Self::Clipboard),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SitePermissionDecision {
    Allow,
    Block,
    Ask,
}

impl SitePermissionDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Block => "block",
            Self::Ask => "ask",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allow" | "allowed" | "grant" => Some(Self::Allow),
            "block" | "deny" | "denied" => Some(Self::Block),
            "ask" | "reset" | "default" => Some(Self::Ask),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SitePermissionRule {
    pub origin: String,
    pub permission: BrowserPermissionKind,
    pub decision: SitePermissionDecision,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredFile {
    version: u32,
    rules: Vec<SitePermissionRule>,
}

type RuleKey = (String, BrowserPermissionKind);
type RulesMap = BTreeMap<RuleKey, (SitePermissionDecision, u64)>;

enum ReadFault {
    Io,
    Corrupt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionBatchOutcome {
    pub added: usize,
    pub skipped_existing: usize,
}

pub struct SitePermissionStore {
    profile_dir: PathBuf,
    naru_dir: PathBuf,
    policy: AclPolicy,
    rules: RulesMap,
    error: Option<String>,
    blocked: bool,
}

impl SitePermissionStore {
    /// Loads `<profile_dir>/naru/site-permissions.json`. Missing files yield an empty store.
    pub fn load(profile_dir: &Path) -> Self {
        Self::load_with_policy(profile_dir, AclPolicy::default())
    }

    pub fn load_with_policy(profile_dir: &Path, policy: AclPolicy) -> Self {
        let naru_dir = profile_dir.join("naru");
        let path = naru_dir.join(FILE_NAME);
        let mut store = Self {
            profile_dir: profile_dir.to_path_buf(),
            naru_dir,
            policy,
            rules: RulesMap::new(),
            error: None,
            blocked: false,
        };
        if let Err(err) = check_dir_ancestors_no_reparse(profile_dir, &store.naru_dir) {
            store.error = Some(err);
            store.blocked = true;
            return store;
        }
        match read_rules_file(&path) {
            Ok(Some(rules)) => store.rules = rules,
            Ok(None) => {}
            Err(ReadFault::Io) => {
                store.error = Some(UNREADABLE_MSG.to_string());
                store.blocked = true;
            }
            Err(ReadFault::Corrupt) => {
                let aside = path.with_file_name(format!("{FILE_NAME}.corrupt-{}", unix_millis()));
                if !aside.exists()
                    && check_no_reparse_point(&path).is_ok()
                    && fs::rename(&path, &aside).is_ok()
                {
                    store.error = Some(CORRUPT_MSG.to_string());
                } else {
                    store.error = Some(CORRUPT_KEPT_MSG.to_string());
                    store.blocked = true;
                }
            }
        }
        store
    }

    pub fn decision(&self, origin: &str, permission: BrowserPermissionKind) -> SitePermissionDecision {
        let Ok(norm) = normalize_web_origin(origin) else {
            return SitePermissionDecision::Ask;
        };
        self.rules
            .get(&(norm, permission))
            .map_or(SitePermissionDecision::Ask, |(d, _)| *d)
    }

    fn profile_lock(profile_dir: &Path) -> Arc<Mutex<()>> {
        static PROFILE_LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> =
            OnceLock::new();
        let key = fs::canonicalize(profile_dir).unwrap_or_else(|_| profile_dir.to_path_buf());
        let map = PROFILE_LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
        let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(guard.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
    }

    fn reload_if_clean(&mut self) {
        if self.blocked || self.error.is_some() {
            return;
        }
        let path = self.naru_dir.join(FILE_NAME);
        match read_rules_file(&path) {
            Ok(Some(rules)) => self.rules = rules,
            Ok(None) => self.rules.clear(),
            Err(ReadFault::Io) => {
                self.error = Some(UNREADABLE_MSG.to_string());
                self.blocked = true;
            }
            Err(ReadFault::Corrupt) => {
                self.error = Some(CORRUPT_KEPT_MSG.to_string());
                self.blocked = true;
            }
        }
    }

    fn import_batch_inner(
        &mut self,
        incoming: &[(String, BrowserPermissionKind, SitePermissionDecision)],
        now_ms: u64,
    ) -> Result<PermissionBatchOutcome, String> {
        if self.blocked {
            return Err(self
                .error
                .clone()
                .unwrap_or_else(|| UNREADABLE_MSG.to_string()));
        }
        let mut next = self.rules.clone();
        let mut added = 0usize;
        let mut skipped_existing = 0usize;
        for (origin, permission, decision) in incoming {
            if *decision == SitePermissionDecision::Ask {
                return Err("사이트 권한 일괄 가져오기는 허용 또는 차단 규칙만 적용할 수 있습니다.".to_string());
            }
            let norm = normalize_web_origin(origin)?;
            let key = (norm, *permission);
            if next.contains_key(&key) {
                skipped_existing += 1;
                continue;
            }
            if next.len() >= MAX_RULES {
                return Err(TOO_MANY_MSG.to_string());
            }
            next.insert(key, (*decision, now_ms));
            added += 1;
        }
        if added > 0 {
            self.commit(next)?;
        }
        Ok(PermissionBatchOutcome {
            added,
            skipped_existing,
        })
    }

    pub fn import_batch_atomic(
        profile_dir: &Path,
        incoming: &[(String, BrowserPermissionKind, SitePermissionDecision)],
        now_ms: u64,
    ) -> Result<PermissionBatchOutcome, String> {
        let lock = Self::profile_lock(profile_dir);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut store = Self::load(profile_dir);
        store.import_batch_inner(incoming, now_ms)
    }

    pub fn set(
        &mut self,
        origin: &str,
        permission: BrowserPermissionKind,
        decision: SitePermissionDecision,
        now_ms: u64,
    ) -> Result<(), String> {
        let lock = Self::profile_lock(&self.profile_dir);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let norm = normalize_web_origin(origin)?;
        let key = (norm, permission);
        self.reload_if_clean();
        let mut next = self.rules.clone();
        if decision == SitePermissionDecision::Ask {
            if next.remove(&key).is_none() {
                return Ok(());
            }
        } else {
            if !next.contains_key(&key) && next.len() >= MAX_RULES {
                return Err(TOO_MANY_MSG.to_string());
            }
            next.insert(key, (decision, now_ms));
        }
        self.commit(next)
    }

    pub fn import_batch(
        &mut self,
        incoming: &[(String, BrowserPermissionKind, SitePermissionDecision)],
        now_ms: u64,
    ) -> Result<PermissionBatchOutcome, String> {
        let lock = Self::profile_lock(&self.profile_dir);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.reload_if_clean();
        self.import_batch_inner(incoming, now_ms)
    }

    pub fn clear_origin(&mut self, origin: &str) -> Result<bool, String> {
        let lock = Self::profile_lock(&self.profile_dir);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let norm = normalize_web_origin(origin)?;
        self.reload_if_clean();
        let mut next = self.rules.clone();
        let before = next.len();
        next.retain(|(o, _), _| o != &norm);
        if next.len() == before {
            return Ok(false);
        }
        self.commit(next)?;
        Ok(true)
    }

    pub fn clear(&mut self) -> Result<(), String> {
        let lock = Self::profile_lock(&self.profile_dir);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.reload_if_clean();
        if self.rules.is_empty() && self.error.is_none() {
            return Ok(());
        }
        self.commit(RulesMap::new())
    }

    pub fn rules(&self) -> Vec<SitePermissionRule> {
        rule_list(&self.rules)
    }

    pub fn rules_for_origin(&self, origin: &str) -> Vec<SitePermissionRule> {
        let Ok(norm) = normalize_web_origin(origin) else {
            return Vec::new();
        };
        self.rules
            .iter()
            .filter(|((o, _), _)| o == &norm)
            .map(|((o, permission), (decision, updated_at_ms))| SitePermissionRule {
                origin: o.clone(),
                permission: *permission,
                decision: *decision,
                updated_at_ms: *updated_at_ms,
            })
            .collect()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn is_blocked(&self) -> bool {
        self.blocked
    }

    fn commit(&mut self, next: RulesMap) -> Result<(), String> {
        let result = if self.blocked {
            Err(self
                .error
                .clone()
                .unwrap_or_else(|| UNREADABLE_MSG.to_string()))
        } else {
            self.write_rules(&next)
        };
        match result {
            Ok(()) => {
                self.rules = next;
                self.error = None;
                Ok(())
            }
            Err(err) => {
                self.error = Some(err.clone());
                Err(err)
            }
        }
    }

    fn write_rules(&self, rules: &RulesMap) -> Result<(), String> {
        let stored = StoredFile {
            version: VERSION,
            rules: rule_list(rules),
        };
        let bytes = serde_json::to_vec_pretty(&stored)
            .map_err(|_| "사이트 권한 데이터를 직렬화하지 못했습니다.".to_string())?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err("사이트 권한 파일 크기가 허용 상한을 초과했습니다.".to_string());
        }

        check_dir_ancestors_no_reparse(&self.profile_dir, &self.naru_dir)?;

        #[cfg(windows)]
        {
            let abs_dir = std::path::absolute(&self.naru_dir)
                .map_err(|err| format!("사이트 권한 경로 정규화에 실패했습니다: {err}"))?;
            let held = prepare_private_directory(&abs_dir, self.policy)
                .map_err(|err| format!("사이트 권한 폴더 보안 경계 준비에 실패했습니다: {err}"))?;
            let target = held.path().join(FILE_NAME);
            if fs::symlink_metadata(&target).is_ok() {
                check_regular_non_reparse_file(&target)?;
            }

            let mut created: Option<(PathBuf, File)> = None;
            let stamp = unix_millis();
            for _ in 0..16 {
                let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
                let temp_name = format!("{FILE_NAME}.tmp-{}-{stamp}-{seq}", std::process::id());
                match held.open_private_file(&temp_name, false) {
                    Ok(file) => {
                        created = Some((held.path().join(temp_name), file));
                        break;
                    }
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(err) => {
                        return Err(format!("임시 사이트 권한 파일 생성에 실패했습니다: {err}"));
                    }
                }
            }
            let Some((temp_path, mut temp_file)) = created else {
                return Err("고유한 임시 사이트 권한 파일 이름을 만들지 못했습니다.".to_string());
            };
            let write_res = temp_file
                .write_all(&bytes)
                .and_then(|()| temp_file.sync_all());
            drop(temp_file);
            if let Err(err) = write_res {
                let _ = fs::remove_file(&temp_path);
                return Err(format!("사이트 권한 기록에 실패했습니다: {err}"));
            }
            if let Err(err) = replace_file(&temp_path, &target) {
                let _ = fs::remove_file(&temp_path);
                return Err(format!("사이트 권한 파일 교체에 실패했습니다: {err}"));
            }
            drop(held);
            Ok(())
        }

        #[cfg(not(windows))]
        {
            fs::create_dir_all(&self.naru_dir)
                .map_err(|err| format!("사이트 권한 폴더 생성에 실패했습니다: {err}"))?;
            let target = self.naru_dir.join(FILE_NAME);
            if target.exists() {
                check_regular_non_reparse_file(&target)?;
            }
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let temp_path = self
                .naru_dir
                .join(format!("{FILE_NAME}.tmp-{}-{seq}", std::process::id()));
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
                .map_err(|err| format!("임시 사이트 권한 파일 생성에 실패했습니다: {err}"))?;
            let res = file
                .write_all(&bytes)
                .and_then(|()| file.sync_all())
                .and_then(|()| {
                    drop(file);
                    replace_file(&temp_path, &target)
                });
            if let Err(err) = res {
                let _ = fs::remove_file(&temp_path);
                return Err(format!("사이트 권한 저장에 실패했습니다: {err}"));
            }
            Ok(())
        }
    }
}

/// Validates and normalizes an ordinary public web origin (`http://` or `https://`).
///
/// Rejects wildcards (`*`), internal schemes (`file://`, `chrome://`, `chrome-extension://`,
/// `javascript:`, `data:`, `about:`), Naru internal hosts (`naru-api.localhost`, `naru.localhost`),
/// loopback / `*.localhost` / private IP addresses, credentials (`user:pass@`), and
/// ASCII control / Unicode format (BiDi) characters.
pub fn normalize_web_origin(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ORIGIN_BYTES {
        return Err("허용되지 않는 사이트 출처 길이입니다.".to_string());
    }
    if trimmed.contains('*') || trimmed.contains('\\') || has_forbidden_chars(trimmed) {
        return Err("사이트 출처에 허용되지 않는 문자 또는 와일드카드가 포함되어 있습니다.".to_string());
    }
    let Some((scheme, after_scheme)) = trimmed.split_once("://") else {
        return Err("http 또는 https 출처만 허용됩니다.".to_string());
    };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return Err("내부 스킴이나 특수 스킴에는 사이트 권한을 저장할 수 없습니다.".to_string());
    }
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err("인증 정보가 포함된 URL에는 사이트 권한을 저장할 수 없습니다.".to_string());
    }
    let parsed = Url::parse(trimmed).map_err(|_| "유효하지 않은 URL 형식입니다.".to_string())?;
    if !parsed.has_host() || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("유효한 호스트가 있는 http/https 출처만 허용됩니다.".to_string());
    }
    match parsed.host() {
        Some(Host::Domain(domain)) => {
            let clean = domain.trim_end_matches('.').to_ascii_lowercase();
            if clean.is_empty()
                || clean == "localhost"
                || clean.ends_with(".localhost")
                || clean == "naru-api.localhost"
                || clean == "naru.localhost"
                || clean == "local"
                || clean.ends_with(".local")
                || clean.ends_with(".internal")
                || clean.contains('*')
            {
                return Err("내부 또는 로컬 도메인에는 사이트 권한을 저장할 수 없습니다.".to_string());
            }
            if domain.ends_with('.') {
                return Err("후행 점이 있는 호스트는 허용되지 않습니다.".to_string());
            }
        }
        Some(Host::Ipv4(ip)) => {
            if is_forbidden_ip(IpAddr::V4(ip)) {
                return Err("사설 IP 또는 루프백 IP에는 사이트 권한을 저장할 수 없습니다.".to_string());
            }
        }
        Some(Host::Ipv6(ip)) => {
            if is_forbidden_ip(IpAddr::V6(ip)) {
                return Err("사설 IP 또는 루프백 IPv6에는 사이트 권한을 저장할 수 없습니다.".to_string());
            }
        }
        None => {
            return Err("유효한 호스트가 없습니다.".to_string());
        }
    }
    let origin = parsed.origin().ascii_serialization();
    if origin == "null" || origin.len() > MAX_ORIGIN_BYTES || has_forbidden_chars(&origin) {
        return Err("정규화할 수 없는 출처입니다.".to_string());
    }
    Ok(origin)
}

fn has_forbidden_chars(value: &str) -> bool {
    value.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(c, '\u{2028}' | '\u{2029}')
            || matches!(c.general_category(), GeneralCategory::Format)
    })
}

fn is_forbidden_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0xC0) == 64;
    let is_benchmark = octets[0] == 198 && matches!(octets[1], 18 | 19);
    let is_doc = (octets[0] == 192 && octets[1] == 0 && octets[2] == 2)
        || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
        || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113);
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || is_cgnat
        || is_benchmark
        || is_doc
        || octets[0] == 0
}

fn is_forbidden_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_forbidden_ipv4(mapped);
    }
    let segs = ip.segments();
    let is_ula = (segs[0] & 0xfe00) == 0xfc00;
    let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
    let is_site_local = (segs[0] & 0xffc0) == 0xfec0;
    let is_doc = segs[0] == 0x2001 && segs[1] == 0x0db8;
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || is_ula
        || is_link_local
        || is_site_local
        || is_doc
}

fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_ipv4(v4),
        IpAddr::V6(v6) => is_forbidden_ipv6(v6),
    }
}

fn rule_list(rules: &RulesMap) -> Vec<SitePermissionRule> {
    rules
        .iter()
        .map(
            |((origin, permission), (decision, updated_at_ms))| SitePermissionRule {
                origin: origin.clone(),
                permission: *permission,
                decision: *decision,
                updated_at_ms: *updated_at_ms,
            },
        )
        .collect()
}

fn read_rules_file(path: &Path) -> Result<Option<RulesMap>, ReadFault> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ReadFault::Io),
    };
    if is_reparse_metadata(&meta) || !meta.is_file() {
        return Err(ReadFault::Io);
    }
    if meta.len() > MAX_FILE_BYTES as u64 {
        return Err(ReadFault::Corrupt);
    }
    let mut bytes = Vec::new();
    let mut open = OpenOptions::new();
    open.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        open.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let f = open.open(path).map_err(|_| ReadFault::Io)?;
    let file_meta = f.metadata().map_err(|_| ReadFault::Io)?;
    if is_reparse_metadata(&file_meta) || !file_meta.is_file() {
        return Err(ReadFault::Io);
    }
    if file_meta.len() > MAX_FILE_BYTES as u64 {
        return Err(ReadFault::Corrupt);
    }
    f.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ReadFault::Io)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(ReadFault::Corrupt);
    }
    parse_rules_bytes(&bytes)
        .map(Some)
        .ok_or(ReadFault::Corrupt)
}

fn parse_rules_bytes(bytes: &[u8]) -> Option<RulesMap> {
    let stored: StoredFile = serde_json::from_slice(bytes).ok()?;
    if stored.version != VERSION || stored.rules.len() > MAX_RULES {
        return None;
    }
    let mut out = RulesMap::new();
    for rule in stored.rules {
        if rule.decision == SitePermissionDecision::Ask {
            return None;
        }
        let norm = normalize_web_origin(&rule.origin).ok()?;
        if norm != rule.origin {
            return None;
        }
        if out
            .insert((norm, rule.permission), (rule.decision, rule.updated_at_ms))
            .is_some()
        {
            return None;
        }
    }
    Some(out)
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn is_reparse_metadata(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    false
}

fn check_no_reparse_point(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_reparse_metadata(&meta) {
                Err("심볼릭 링크 또는 리파스 포인트 경로는 허용되지 않습니다.".to_string())
            } else {
                Ok(())
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("경로 메타데이터 확인에 실패했습니다: {err}")),
    }
}

fn check_dir_ancestors_no_reparse(profile_dir: &Path, naru_dir: &Path) -> Result<(), String> {
    check_no_reparse_point(profile_dir)?;
    check_no_reparse_point(naru_dir)?;
    Ok(())
}

fn check_regular_non_reparse_file(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|err| format!("파일 메타데이터 확인에 실패했습니다: {err}"))?;
    if is_reparse_metadata(&meta) || !meta.is_file() {
        return Err("일반 파일이 아닌 대상에는 사이트 권한을 저장할 수 없습니다.".to_string());
    }
    Ok(())
}

#[cfg(windows)]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, replacement: *const u16, flags: u32) -> i32;
    }
    let source_w: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let target_w: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if source_w[..source_w.len() - 1].contains(&0)
        || target_w[..target_w.len() - 1].contains(&0)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "파일 경로에 NUL 문자가 포함되어 있습니다.",
        ));
    }
    let ok = unsafe { MoveFileExW(source_w.as_ptr(), target_w.as_ptr(), 0x1 | 0x8) };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    struct NtfsTempDir(PathBuf);

    impl NtfsTempDir {
        fn new(tag: &str) -> Self {
            let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            // `std::env::temp_dir()` sits on the NTFS system drive on Windows so
            // `AclPolicy::default()` (`FILE_PERSISTENT_ACLS`) is genuinely exercised.
            let dir = std::env::temp_dir().join(format!(
                "naru-browser-site-perms-{tag}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }
    }

    impl Drop for NtfsTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn normalizes_public_origins_and_blocks_internal_private_wildcard_or_bidi() {
        assert_eq!(
            normalize_web_origin("HTTPS://Example.COM:443/docs?a=1#h").unwrap(),
            "https://example.com"
        );
        assert_eq!(
            normalize_web_origin("http://Sub.Example.org:8080/path").unwrap(),
            "http://sub.example.org:8080"
        );
        assert_eq!(
            normalize_web_origin("https://1.1.1.1/dns-query").unwrap(),
            "https://1.1.1.1"
        );

        let rejected = [
            "",
            "*",
            "https://*",
            "https://*.example.com",
            "file:///C:/Windows/win.ini",
            "chrome://settings",
            "chrome-extension://abcdefabcdefabcdefabcdefabcdefab/page.html",
            "javascript:alert(1)",
            "data:text/html,hi",
            "about:blank",
            "https://naru-api.localhost/v1/state",
            "https://naru-api.localhost./v1/state",
            "https://naru.localhost/shell.html",
            "http://sub.localhost:3000",
            "http://localhost:8080",
            "http://127.0.0.1:8080",
            "http://10.0.0.1",
            "http://192.168.1.50",
            "http://172.16.0.10",
            "http://169.254.169.254",
            "http://100.64.0.1",
            "http://[::1]:8080",
            "http://[fc00::1]",
            "http://[fe80::1]",
            "http://[::ffff:127.0.0.1]",
            "http://[::ffff:192.168.1.1]",
            "https://user:pass@example.com",
            "https://example.com\u{202E}evil",
            "https://example.com\u{0007}",
            "https://example.com.",
        ];
        for bad in rejected {
            assert!(
                normalize_web_origin(bad).is_err(),
                "expected origin rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn persists_rules_atomically_with_ntfs_acl_and_removes_ask_rules() {
        let temp = NtfsTempDir::new("persist");
        let mut store = SitePermissionStore::load(&temp.0);
        assert_eq!(
            store.decision("https://example.com", BrowserPermissionKind::Notifications),
            SitePermissionDecision::Ask
        );

        store
            .set(
                "https://Example.COM/app",
                BrowserPermissionKind::Camera,
                SitePermissionDecision::Allow,
                1001,
            )
            .expect("save allow");
        store
            .set(
                "https://example.com",
                BrowserPermissionKind::Geolocation,
                SitePermissionDecision::Block,
                1002,
            )
            .expect("save block");

        let reloaded = SitePermissionStore::load(&temp.0);
        assert_eq!(
            reloaded.decision("https://example.com", BrowserPermissionKind::Camera),
            SitePermissionDecision::Allow
        );
        assert_eq!(
            reloaded.decision("https://example.com", BrowserPermissionKind::Geolocation),
            SitePermissionDecision::Block
        );

        #[cfg(windows)]
        {
            let report = crate::windows_security::audit_path(&temp.0.join("naru"))
                .expect("audit naru directory");
            assert!(report.dacl_protected);
        }

        let mut mutable = reloaded;
        mutable
            .set(
                "https://example.com",
                BrowserPermissionKind::Camera,
                SitePermissionDecision::Ask,
                1003,
            )
            .expect("reset camera to ask");
        assert_eq!(mutable.rules_for_origin("https://example.com").len(), 1);
        assert!(mutable.clear_origin("https://example.com").expect("clear origin"));
        assert!(mutable.rules().is_empty());
    }

    #[test]
    fn preserves_corrupt_file_instead_of_silently_overwriting() {
        let temp = NtfsTempDir::new("corrupt");
        let naru_dir = temp.0.join("naru");
        fs::create_dir_all(&naru_dir).expect("mkdir");
        let file = naru_dir.join(FILE_NAME);
        fs::write(&file, b"{corrupt json").expect("write corrupt");

        let store = SitePermissionStore::load(&temp.0);
        assert!(store.error().is_some());
        assert!(!store.is_blocked());
        assert!(!file.exists());
        let backup_exists = fs::read_dir(&naru_dir)
            .expect("read_dir")
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("site-permissions.json.corrupt-")
            });
        assert!(backup_exists, "corrupt file backup should be preserved");
    }

    #[test]
    fn rejects_stored_file_with_unknown_fields_or_unnormalized_origin() {
        let temp = NtfsTempDir::new("schema");
        let naru_dir = temp.0.join("naru");
        fs::create_dir_all(&naru_dir).expect("mkdir");
        let file = naru_dir.join(FILE_NAME);
        fs::write(
            &file,
            br#"{"version":1,"rules":[{"origin":"HTTPS://EXAMPLE.COM","permission":"camera","decision":"allow","updated_at_ms":1}]}"#,
        )
        .expect("write unnormalized");

        let store = SitePermissionStore::load(&temp.0);
        assert!(store.error().is_some());
        assert!(store.rules().is_empty());
    }

    #[test]
    fn import_batch_is_atomic_preserves_existing_and_enforces_max_rules() {
        let temp = NtfsTempDir::new("batch");
        let mut store = SitePermissionStore::load(&temp.0);
        store
            .set(
                "https://keep-me.example",
                BrowserPermissionKind::Notifications,
                SitePermissionDecision::Block,
                100,
            )
            .unwrap();

        let incoming = vec![
            (
                "https://keep-me.example/sub".to_string(),
                BrowserPermissionKind::Notifications,
                SitePermissionDecision::Allow,
            ),
            (
                "https://new-site.example:443/app".to_string(),
                BrowserPermissionKind::Camera,
                SitePermissionDecision::Allow,
            ),
            (
                "http://plain.example:8080".to_string(),
                BrowserPermissionKind::Geolocation,
                SitePermissionDecision::Block,
            ),
        ];
        let outcome = store.import_batch(&incoming, 500).unwrap();
        assert_eq!(
            outcome,
            PermissionBatchOutcome {
                added: 2,
                skipped_existing: 1,
            }
        );
        // Existing user rule must not be overwritten by batch import.
        assert_eq!(
            store.decision("https://keep-me.example", BrowserPermissionKind::Notifications),
            SitePermissionDecision::Block
        );
        assert_eq!(
            store.decision("https://new-site.example", BrowserPermissionKind::Camera),
            SitePermissionDecision::Allow
        );

        // Ask decision inside batch must fail closed before writing anything.
        let bad = vec![
            (
                "https://atomic-check.example".to_string(),
                BrowserPermissionKind::Clipboard,
                SitePermissionDecision::Allow,
            ),
            (
                "https://ask-not-allowed.example".to_string(),
                BrowserPermissionKind::Microphone,
                SitePermissionDecision::Ask,
            ),
        ];
        assert!(store.import_batch(&bad, 600).is_err());
        assert_eq!(
            store.decision("https://atomic-check.example", BrowserPermissionKind::Clipboard),
            SitePermissionDecision::Ask
        );

        // Overflowing MAX_RULES writes 0 new entries (atomic rollback).
        let mut overflow = Vec::with_capacity(MAX_RULES);
        for i in 0..MAX_RULES {
            overflow.push((
                format!("https://overflow-{i}.example"),
                BrowserPermissionKind::Notifications,
                SitePermissionDecision::Allow,
            ));
        }
        assert!(store.import_batch(&overflow, 700).is_err());
        let reloaded = SitePermissionStore::load(&temp.0);
        assert_eq!(reloaded.rules().len(), 3);

        // Concurrent/stale store set() reloads latest atomic import rather than clobbering it.
        let mut stale_handle = SitePermissionStore::load(&temp.0);
        let atomic_res = SitePermissionStore::import_batch_atomic(
            &temp.0,
            &[(
                "https://concurrent-import.example".to_string(),
                BrowserPermissionKind::Clipboard,
                SitePermissionDecision::Allow,
            )],
            800,
        )
        .unwrap();
        assert_eq!(atomic_res.added, 1);
        stale_handle
            .set(
                "https://concurrent-set.example",
                BrowserPermissionKind::Camera,
                SitePermissionDecision::Allow,
                900,
            )
            .unwrap();
        let after_both = SitePermissionStore::load(&temp.0);
        assert_eq!(
            after_both.decision(
                "https://concurrent-import.example",
                BrowserPermissionKind::Clipboard
            ),
            SitePermissionDecision::Allow
        );
        assert_eq!(
            after_both.decision("https://concurrent-set.example", BrowserPermissionKind::Camera),
            SitePermissionDecision::Allow
        );
    }
}
