//! Automatic Tab Sleeping / Discarding policy engine for lightweight memory footprint (`Phase 3 P3-1`).
//!
//! Tracks tab activity timestamps, playback/capture/form state, and identifies eligible
//! background tabs for automatic CEF browser eviction/discard while retaining URL/title/pin
//! metadata for seamless reload on focus.
//!
//! Safety exclusions (never auto-slept):
//! - Active window tab or split-pane tab
//! - Pinned tab
//! - Tab playing audio (`audible == true`) or capturing mic/camera/screen (`capturing == true`)
//! - Tab with unsaved form input (`form_dirty == true`)
//! - Internal / extension / Naru pages (`chrome://`, `chrome-extension://`, `about:`, `naru.localhost`)

use crate::channels::is_bidi_or_format_char;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const TAB_SLEEP_PREFS_FILE: &str = "tab-sleep.json";
pub const SCHEMA_VERSION: u8 = 1;
pub const DEFAULT_SLEEP_AFTER_SECS: u64 = 300; // 5 minutes
pub const MIN_SLEEP_AFTER_SECS: u64 = 30;
pub const MAX_SLEEP_AFTER_SECS: u64 = 86_400;
pub const DEFAULT_MAX_AWAKE_TABS: usize = 4;
pub const BUDGET_GRACE_SECS: u64 = 60;
pub const MAX_PREFS_BYTES: usize = 16 * 1024;
pub const MAX_DISCARDED_SNAPSHOTS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabSleepConfig {
    #[serde(default = "default_schema_version")]
    pub version: u8,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_sleep_after")]
    pub sleep_after_secs: u64,
    #[serde(default = "default_max_awake_tabs")]
    pub max_awake_tabs: usize,
    #[serde(default)]
    pub ultra_eco_mode: bool,
    #[serde(default)]
    pub exempt_hosts: Vec<String>,
}

const fn default_schema_version() -> u8 {
    SCHEMA_VERSION
}
const fn default_true() -> bool {
    true
}
const fn default_sleep_after() -> u64 {
    DEFAULT_SLEEP_AFTER_SECS
}
const fn default_max_awake_tabs() -> usize {
    DEFAULT_MAX_AWAKE_TABS
}

impl Default for TabSleepConfig {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            enabled: true,
            sleep_after_secs: DEFAULT_SLEEP_AFTER_SECS,
            max_awake_tabs: DEFAULT_MAX_AWAKE_TABS,
            ultra_eco_mode: false,
            exempt_hosts: Vec::new(),
        }
    }
}

impl TabSleepConfig {
    pub fn normalized(mut self) -> Self {
        self.version = SCHEMA_VERSION;
        self.sleep_after_secs = self
            .sleep_after_secs
            .clamp(MIN_SLEEP_AFTER_SECS, MAX_SLEEP_AFTER_SECS);
        self.max_awake_tabs = self.max_awake_tabs.min(64);
        let mut clean = Vec::new();
        let mut seen = BTreeSet::new();
        for h in self.exempt_hosts.into_iter().take(64) {
            let norm = normalize_host_pattern(&h);
            if !norm.is_empty() && seen.insert(norm.clone()) {
                clean.push(norm);
            }
        }
        self.exempt_hosts = clean;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabSleepCandidate {
    pub tab_id: u64,
    pub url: String,
    pub title: String,
    pub is_active: bool,
    pub is_split_secondary: bool,
    pub pinned: bool,
    pub audible: bool,
    pub capturing_media: bool,
    pub form_dirty: bool,
    pub already_sleeping: bool,
    pub last_active_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscardedTabSnapshot {
    pub tab_id: u64,
    pub url: String,
    pub title: String,
    pub slept_at_ms: u64,
}

#[derive(Debug, Default)]
pub struct TabSleepTracker {
    sleeping: BTreeMap<u64, DiscardedTabSnapshot>,
    total_slept_count: u64,
}

impl TabSleepTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_sleeping(&self, tab_id: u64) -> bool {
        self.sleeping.contains_key(&tab_id)
    }

    pub fn sleeping_count(&self) -> usize {
        self.sleeping.len()
    }

    pub fn total_slept_count(&self) -> u64 {
        self.total_slept_count
    }

    pub fn mark_sleeping(&mut self, tab_id: u64, url: String, title: String, now_ms: u64) {
        if !self.sleeping.contains_key(&tab_id) && self.sleeping.len() >= MAX_DISCARDED_SNAPSHOTS {
            if let Some(oldest_id) = self
                .sleeping
                .iter()
                .min_by_key(|(&id, snap)| (snap.slept_at_ms, id))
                .map(|(&id, _)| id)
            {
                self.sleeping.remove(&oldest_id);
            }
        }
        let clean_title: String = title
            .chars()
            .filter(|&c| !c.is_control() && !is_bidi_or_format_char(c))
            .take(160)
            .collect();
        self.sleeping.insert(
            tab_id,
            DiscardedTabSnapshot {
                tab_id,
                url,
                title: clean_title,
                slept_at_ms: now_ms,
            },
        );
        self.total_slept_count = self.total_slept_count.saturating_add(1);
    }

    pub fn wake(&mut self, tab_id: u64) -> Option<DiscardedTabSnapshot> {
        self.sleeping.remove(&tab_id)
    }

    pub fn forget(&mut self, tab_id: u64) {
        self.sleeping.remove(&tab_id);
    }

    pub fn snapshot(&self) -> Vec<DiscardedTabSnapshot> {
        self.sleeping.values().cloned().collect()
    }
}

/// Evaluates whether `url` points to a browser-internal or non-restorable scheme that should never be discarded.
pub fn is_internal_or_non_sleepable_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return true;
    }
    lower.contains("://naru-api.localhost") || lower.contains("://naru.localhost")
}

/// Selects tabs eligible to sleep right now according to strict safety invariants, idle threshold, and awake-tab budget.
pub fn select_tabs_to_sleep(
    config: &TabSleepConfig,
    candidates: &[TabSleepCandidate],
    now_ms: u64,
) -> Vec<u64> {
    if !config.enabled {
        return Vec::new();
    }
    let threshold_ms = config
        .sleep_after_secs
        .clamp(MIN_SLEEP_AFTER_SECS, MAX_SLEEP_AFTER_SECS)
        .saturating_mul(1000);

    let mut chosen: Vec<u64> = candidates
        .iter()
        .filter(|c| is_eligible_for_sleep(c, &config.exempt_hosts, threshold_ms, now_ms))
        .map(|c| c.tab_id)
        .collect();

    if config.max_awake_tabs > 0 {
        let mut awake_count = candidates
            .iter()
            .filter(|c| {
                !c.already_sleeping
                    && !chosen.contains(&c.tab_id)
                    && !is_internal_or_non_sleepable_url(&c.url)
            })
            .count();
        if awake_count > config.max_awake_tabs {
            let grace_ms = BUDGET_GRACE_SECS.saturating_mul(1000);
            let mut overflow: Vec<&TabSleepCandidate> = candidates
                .iter()
                .filter(|c| {
                    !chosen.contains(&c.tab_id)
                        && is_eligible_for_sleep(c, &config.exempt_hosts, grace_ms, now_ms)
                })
                .collect();
            overflow.sort_by_key(|c| (c.last_active_ms, c.tab_id));
            for c in overflow {
                if awake_count <= config.max_awake_tabs {
                    break;
                }
                chosen.push(c.tab_id);
                awake_count -= 1;
            }
        }
    }

    chosen
}

pub fn is_eligible_for_sleep(
    c: &TabSleepCandidate,
    exempt_hosts: &[String],
    threshold_ms: u64,
    now_ms: u64,
) -> bool {
    if c.is_active
        || c.is_split_secondary
        || c.pinned
        || c.audible
        || c.capturing_media
        || c.form_dirty
        || c.already_sleeping
    {
        return false;
    }
    if is_internal_or_non_sleepable_url(&c.url) {
        return false;
    }
    if let Some(host) = extract_url_host(&c.url) {
        if exempt_hosts
            .iter()
            .any(|ex| host == *ex || host.ends_with(&format!(".{ex}")))
        {
            return false;
        }
    }
    now_ms.saturating_sub(c.last_active_ms) >= threshold_ms
}

fn extract_url_host(raw: &str) -> Option<String> {
    let after = raw.trim().split_once("://")?.1;
    let auth = after.split(['/', '?', '#']).next()?;
    let host_port = auth.rsplit_once('@').map(|(_, hp)| hp).unwrap_or(auth);
    let host = if host_port.starts_with('[') {
        host_port.split(']').next()?.trim_start_matches('[')
    } else {
        host_port.split(':').next()?
    };
    let clean = host.trim().trim_end_matches('.').to_ascii_lowercase();
    (!clean.is_empty()).then_some(clean)
}

fn normalize_host_pattern(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    if let Some((_, rest)) = s.split_once("://") {
        s = rest.to_string();
    }
    let auth = s.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = auth.rsplit_once('@').map(|(_, hp)| hp).unwrap_or(auth);
    let host_only = if host_port.starts_with('[') {
        host_port.split(']').next().unwrap_or("").trim_start_matches('[')
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let trimmed = host_only
        .trim()
        .trim_start_matches("*.")
        .trim_end_matches('.')
        .to_string();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || is_bidi_or_format_char(c))
    {
        return String::new();
    }
    trimmed
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum TabSleepRequest {
    #[serde(alias = "status")]
    Get {},
    Update {
        #[serde(default)]
        enabled: Option<bool>,
        #[serde(default)]
        sleep_after_secs: Option<u64>,
        #[serde(default)]
        max_awake_tabs: Option<usize>,
        #[serde(default)]
        ultra_eco_mode: Option<bool>,
        #[serde(default)]
        exempt_hosts: Option<Vec<String>>,
    },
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

fn has_reparse_flag(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (meta.file_attributes() & 0x0400) != 0 {
            return true;
        }
    }
    false
}

pub fn load_config(profile_dir: &Path) -> Result<TabSleepConfig, String> {
    let lock = profile_lock(profile_dir);
    let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
    load_unlocked(profile_dir)
}

fn load_unlocked(profile_dir: &Path) -> Result<TabSleepConfig, String> {
    let path = profile_dir.join("naru").join(TAB_SLEEP_PREFS_FILE);
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(TabSleepConfig::default()),
        Err(e) => return Err(format!("탭 절전 설정 조회 실패: {e}")),
    };
    if !meta.is_file() || has_reparse_flag(&meta) || meta.len() > MAX_PREFS_BYTES as u64 {
        return Err("탭 절전 설정 파일 보안 검증에 실패했습니다.".to_string());
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000);
    }
    let file = opts.open(&path).map_err(|e| format!("열기 실패: {e}"))?;
    let mut buf = Vec::new();
    file.take((MAX_PREFS_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("읽기 실패: {e}"))?;
    let json_bytes = buf.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&buf);
    let cfg: TabSleepConfig =
        serde_json::from_slice(json_bytes).map_err(|e| format!("탭 절전 JSON 파싱 실패: {e}"))?;
    Ok(cfg.normalized())
}

fn save_unlocked(profile_dir: &Path, cfg: &TabSleepConfig) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(cfg).map_err(|e| format!("직렬화 실패: {e}"))?;
    let naru_dir = profile_dir.join("naru");
    #[cfg(windows)]
    {
        let held = crate::windows_security::prepare_private_directory(
            &naru_dir,
            crate::windows_security::AclPolicy::default(),
        )
        .map_err(|e| format!("보안 디렉터리 초기화 실패: {e}"))?;
        let tmp_name = format!("{TAB_SLEEP_PREFS_FILE}.tmp-{}", unix_ms());
        let mut f = held
            .open_private_file(&tmp_name, true)
            .map_err(|e| format!("임시 파일 생성 실패: {e}"))?;
        f.write_all(&bytes)
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("기록 실패: {e}"))?;
        drop(f);
        let from = held.path().join(&tmp_name);
        let to = held.path().join(TAB_SLEEP_PREFS_FILE);
        fs::rename(&from, &to).map_err(|e| {
            let _ = fs::remove_file(&from);
            format!("교체 실패: {e}")
        })?;
        drop(held);
    }
    #[cfg(not(windows))]
    {
        fs::create_dir_all(&naru_dir).map_err(|e| format!("디렉터리 생성 실패: {e}"))?;
        let tmp_path = naru_dir.join(format!("{TAB_SLEEP_PREFS_FILE}.tmp-{}", unix_ms()));
        let mut f = fs::File::create(&tmp_path).map_err(|e| format!("임시 파일 생성 실패: {e}"))?;
        f.write_all(&bytes)
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("쓰기 실패: {e}"))?;
        fs::rename(&tmp_path, naru_dir.join(TAB_SLEEP_PREFS_FILE))
            .map_err(|e| format!("교체 실패: {e}"))?;
    }
    Ok(())
}

pub fn handle_request(profile_dir: &Path, body: &[u8]) -> Result<Value, String> {
    if body.len() > 8 * 1024 {
        return Err("요청 본문이 너무 큽니다.".to_string());
    }
    let req: TabSleepRequest =
        serde_json::from_slice(body).map_err(|e| format!("탭 절전 요청 오류: {e}"))?;
    let lock = profile_lock(profile_dir);
    let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = load_unlocked(profile_dir)?;
    if let TabSleepRequest::Update {
        enabled,
        sleep_after_secs,
        max_awake_tabs,
        ultra_eco_mode,
        exempt_hosts,
    } = req
    {
        if let Some(v) = enabled {
            cfg.enabled = v;
        }
        if let Some(s) = sleep_after_secs {
            cfg.sleep_after_secs = s;
        }
        if let Some(m) = max_awake_tabs {
            cfg.max_awake_tabs = m;
        }
        if let Some(u) = ultra_eco_mode {
            cfg.ultra_eco_mode = u;
        }
        if let Some(list) = exempt_hosts {
            cfg.exempt_hosts = list;
        }
        cfg = cfg.normalized();
        save_unlocked(profile_dir, &cfg)?;
    }
    Ok(json!({ "ok": true, "config": cfg }))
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
        let dir = base.join(format!("naru-sleep-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn exempts_active_pinned_audible_dirty_capturing_internal_and_whitelisted() {
        let cfg = TabSleepConfig {
            enabled: true,
            sleep_after_secs: 600,
            exempt_hosts: vec!["docs.google.com".to_string()],
            ..Default::default()
        };
        let now = 2_000_000u64;
        let old = now - 700_000;
        let base = TabSleepCandidate {
            tab_id: 1,
            url: "https://example.org/article".to_string(),
            title: "Example".to_string(),
            is_active: false,
            is_split_secondary: false,
            pinned: false,
            audible: false,
            capturing_media: false,
            form_dirty: false,
            already_sleeping: false,
            last_active_ms: old,
        };

        let candidates = vec![
            TabSleepCandidate { tab_id: 1, ..base.clone() },
            TabSleepCandidate { tab_id: 2, is_active: true, ..base.clone() },
            TabSleepCandidate { tab_id: 3, is_split_secondary: true, ..base.clone() },
            TabSleepCandidate { tab_id: 4, pinned: true, ..base.clone() },
            TabSleepCandidate { tab_id: 5, audible: true, ..base.clone() },
            TabSleepCandidate { tab_id: 6, capturing_media: true, ..base.clone() },
            TabSleepCandidate { tab_id: 7, form_dirty: true, ..base.clone() },
            TabSleepCandidate {
                tab_id: 8,
                url: "chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/vault.html".to_string(),
                ..base.clone()
            },
            TabSleepCandidate {
                tab_id: 9,
                url: "https://docs.google.com/document/d/1".to_string(),
                ..base.clone()
            },
            TabSleepCandidate {
                tab_id: 10,
                last_active_ms: now - 10_000,
                ..base.clone()
            },
        ];

        assert_eq!(select_tabs_to_sleep(&cfg, &candidates, now), vec![1]);

        let mut tracker = TabSleepTracker::new();
        tracker.mark_sleeping(1, base.url.clone(), "Example".to_string(), now);
        assert!(tracker.is_sleeping(1));
        assert_eq!(tracker.sleeping_count(), 1);
        let woken = tracker.wake(1).unwrap();
        assert_eq!(woken.url, base.url);
        assert!(!tracker.is_sleeping(1));

        assert!(is_internal_or_non_sleepable_url("blob:https://example.com/1"));
        assert!(is_internal_or_non_sleepable_url("data:text/html,ok"));
        assert!(is_internal_or_non_sleepable_url("about:srcdoc"));
        assert!(is_internal_or_non_sleepable_url("file:///C:/Users/test/a.html"));

        // Active-tab budget sleeps oldest eligible background tabs even before idle timeout
        let budget_cfg = TabSleepConfig {
            enabled: true,
            sleep_after_secs: 600,
            max_awake_tabs: 2,
            ..TabSleepConfig::default()
        };
        let budget_tabs = vec![
            TabSleepCandidate { tab_id: 1, is_active: true, last_active_ms: now, ..base.clone() },
            TabSleepCandidate { tab_id: 2, last_active_ms: now - 30_000, ..base.clone() },
            TabSleepCandidate { tab_id: 3, last_active_ms: now - 80_000, ..base.clone() },
            TabSleepCandidate { tab_id: 4, last_active_ms: now - 70_000, ..base.clone() },
        ];
        assert_eq!(select_tabs_to_sleep(&budget_cfg, &budget_tabs, now), vec![3, 4]);

        // Eviction by oldest slept_at_ms (not lowest tab_id) and URL normalization
        let mut t2 = TabSleepTracker::new();
        t2.mark_sleeping(500, "https://oldest.example".to_string(), "oldest".to_string(), 10);
        for id in 1..=(MAX_DISCARDED_SNAPSHOTS as u64 - 1) {
            t2.mark_sleeping(id, format!("https://t{id}.example"), format!("t{id}"), 1000 + id);
        }
        t2.mark_sleeping(999, "https://newest.example".to_string(), "newest".to_string(), 9999);
        assert!(!t2.is_sleeping(500));
        assert!(t2.is_sleeping(1));
        assert!(t2.is_sleeping(999));

        let norm_cfg = TabSleepConfig {
            exempt_hosts: vec![
                "https://Example.COM:8443/path?x=1".to_string(),
                "*.Docs.Example.com.".to_string(),
            ],
            ..TabSleepConfig::default()
        }
        .normalized();
        assert_eq!(
            norm_cfg.exempt_hosts,
            vec!["example.com".to_string(), "docs.example.com".to_string()]
        );
    }

    #[test]
    fn config_persistence_roundtrip() {
        let root = temp_dir("cfg");
        let res = handle_request(
            &root,
            br#"{"action":"update","enabled":true,"sleep_after_secs":120,"max_awake_tabs":4,"ultra_eco_mode":true,"exempt_hosts":["*.example.com","https://ignored"]}"#,
        )
        .unwrap();
        assert_eq!(res["ok"], true);
        let loaded = load_config(&root).unwrap();
        assert_eq!(loaded.sleep_after_secs, 120);
        assert_eq!(loaded.max_awake_tabs, 4);
        assert!(loaded.ultra_eco_mode);
        assert!(loaded.exempt_hosts.contains(&"example.com".to_string()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bench_tab_sleep_selection() {
        let cfg = TabSleepConfig {
            enabled: true,
            sleep_after_secs: 300,
            exempt_hosts: vec!["important.example".to_string()],
            ..Default::default()
        };
        let now = 5_000_000u64;
        let candidates: Vec<TabSleepCandidate> = (1..=200)
            .map(|id| TabSleepCandidate {
                tab_id: id,
                url: format!("https://site{}.example/page", id),
                title: format!("Site {id}"),
                is_active: id == 1,
                is_split_secondary: id == 2,
                pinned: id % 10 == 0,
                audible: false,
                capturing_media: false,
                form_dirty: false,
                already_sleeping: false,
                last_active_ms: now - 600_000,
            })
            .collect();
        let t0 = std::time::Instant::now();
        let selected = select_tabs_to_sleep(&cfg, &candidates, now);
        assert!(!selected.contains(&1));
        assert!(!selected.contains(&2));
        assert!(!selected.contains(&10));
        assert!(selected.len() >= 170);
        assert!(t0.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn loads_config_with_utf8_bom_prefix() {
        let root = temp_dir("bom");
        let naru_dir = root.join("naru");
        fs::create_dir_all(&naru_dir).unwrap();
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(
            br#"{"version":1,"enabled":true,"sleep_after_secs":60,"max_awake_tabs":1,"ultra_eco_mode":true,"exempt_hosts":[]}"#,
        );
        fs::write(naru_dir.join(TAB_SLEEP_PREFS_FILE), bytes).unwrap();
        let loaded = load_config(&root).expect("BOM config should parse cleanly");
        assert_eq!(loaded.max_awake_tabs, 1);
        assert!(loaded.ultra_eco_mode);
        let _ = fs::remove_dir_all(&root);
    }
}
