//! Opt-in, profile-local counts of foreground activations.

use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::ai_workspace::replace_file;

pub mod ocr_summary;
pub mod win_ocr;

#[cfg(windows)]
mod windows;

#[cfg(windows)]
use windows::Lease;

#[cfg(not(windows))]
struct Lease;

#[cfg(not(windows))]
impl Lease {
    fn acquire(_name: &str) -> Result<Option<Self>, &'static str> {
        Err("이 운영체제에서는 활동 수집을 시작할 수 없습니다.")
    }
}

const OWNER_NAME: &str = "Global\\Naru.ContextActivity.v1";
const VERSION: u32 = 1;
const MAX_RULES_PER_KIND: usize = 32;
const MAX_OCR_SNIPPETS: usize = 32;
const MAX_APP_BYTES: usize = 255;
const MAX_BODY_BYTES: usize = 32 * 1024;
const MAX_FILE_BYTES: usize = 1024 * 1024;
const SAVE_ERROR: &str = "활동 데이터를 저장할 수 없어 이 창의 수집을 중지했습니다.";
const READ_ERROR: &str = "활동 데이터 파일을 읽을 수 없어 수집을 시작할 수 없습니다.";
const INVALID_FILE: &str = "활동 데이터 파일 형식이 올바르지 않아 수집을 시작할 수 없습니다.";
const BUSY: &str = "다른 나루 프로필이 이 Windows 세션에서 활동을 수집 중입니다.";
#[cfg(windows)]
const APP_ERROR: &str = "Windows 전경 앱 수집을 시작할 수 없습니다.";

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct OcrSnippetRecord {
    day: u64,
    captured_at_unix: u64,
    app: String,
    title: String,
    snippet: String,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    enabled: bool,
    domains: BTreeSet<String>,
    apps: BTreeSet<String>,
    retention_days: u32,
    days: Vec<Day>,
    #[serde(default)]
    ocr_enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ocr_snippets: Vec<OcrSnippetRecord>,
}

impl Default for Stored {
    fn default() -> Self {
        Self {
            version: VERSION,
            enabled: false,
            domains: BTreeSet::new(),
            apps: BTreeSet::new(),
            retention_days: 7,
            days: Vec::new(),
            ocr_enabled: false,
            ocr_snippets: Vec::new(),
        }
    }
}

impl Stored {
    fn has_rules(&self) -> bool {
        !self.domains.is_empty() || !self.apps.is_empty()
    }

    fn allows(&self, kind: Kind, name: &str) -> bool {
        match kind {
            Kind::Domain => self.domains.contains(name),
            Kind::App => self.apps.contains(name),
        }
    }

    fn prune(&mut self, today: u64) {
        let first = first_day(today, self.retention_days);
        self.days.retain(|day| (first..=today).contains(&day.day));
        self.ocr_snippets
            .retain(|rec| (first..=today).contains(&rec.day));
    }

    fn purge_removed_sources(&mut self) {
        let domains = &self.domains;
        let apps = &self.apps;
        self.days.retain_mut(|day| {
            day.entries.retain(|entry| match entry.kind {
                Kind::Domain => domains.contains(&entry.name),
                Kind::App => apps.contains(&entry.name),
            });
            !day.entries.is_empty()
        });
        self.ocr_snippets.retain(|rec| apps.contains(&rec.app));
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Day {
    day: u64,
    entries: Vec<Entry>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Domain,
    App,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Entry {
    kind: Kind,
    name: String,
    count: u32,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Settings {
    View,
    Configure {
        revision: String,
        domains: Vec<String>,
        apps: Vec<String>,
        retention_days: u32,
        #[serde(default)]
        ocr_enabled: Option<bool>,
    },
    SetEnabled {
        revision: String,
        enabled: bool,
    },
    SetOcrEnabled {
        revision: String,
        enabled: bool,
    },
    Delete {
        revision: String,
        range: DeleteRange,
    },
    DeleteOcr {
        revision: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum DeleteRange {
    Today,
    #[serde(rename = "7d")]
    Week,
    All,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Worker {
    Policy,
    Observe {
        revision: String,
        domain: Option<String>,
    },
}

struct LastObservation {
    name: String,
    sample_at: Option<Instant>,
}

struct State {
    data: Stored,
    owner: Option<Lease>,
    revision: String,
    busy: bool,
    load_error: Option<&'static str>,
    error: Option<&'static str>,
    last_domain: Option<LastObservation>,
    last_app: Option<LastObservation>,
    last_ocr_at: Option<Instant>,
    #[cfg(windows)]
    sampling: bool,
}

impl State {
    fn collecting(&self) -> bool {
        self.owner.is_some()
    }

    fn rotate_revision(&mut self) {
        self.revision = Uuid::new_v4().to_string();
        self.last_domain = None;
        self.last_app = None;
    }

    fn stop_after_save_error(&mut self) -> &'static str {
        self.owner = None;
        self.rotate_revision();
        self.error = Some(SAVE_ERROR);
        SAVE_ERROR
    }

    fn commit(&mut self, path: &Path, data: Stored) -> Result<(), &'static str> {
        if self.data != data {
            save(path, &data).map_err(|_| self.stop_after_save_error())?;
            self.data = data;
            if self.error == Some(SAVE_ERROR) {
                self.error = None;
            }
        }
        Ok(())
    }

    fn acquire(&mut self, owner_name: &str) -> Result<Lease, &'static str> {
        match Lease::acquire(owner_name) {
            Ok(Some(owner)) => {
                self.busy = false;
                Ok(owner)
            }
            Ok(None) => {
                self.busy = true;
                self.error = Some(BUSY);
                Err(BUSY)
            }
            Err(error) => {
                self.busy = false;
                self.error = Some(error);
                Err(error)
            }
        }
    }

    fn prune(&mut self, path: &Path, today: u64) {
        let first = first_day(today, self.data.retention_days);
        let needs_prune = self
            .data
            .days
            .iter()
            .any(|day| !(first..=today).contains(&day.day))
            || self
                .data
                .ocr_snippets
                .iter()
                .any(|rec| !(first..=today).contains(&rec.day));
        if self.error != Some(SAVE_ERROR) && needs_prune {
            let mut data = self.data.clone();
            data.prune(today);
            let _ = self.commit(path, data);
        }
    }

    fn check_revision(&self, revision: &str) -> Result<(), &'static str> {
        if let Some(error) = self.load_error {
            return Err(error);
        }
        if self.revision != revision {
            return Err("활동 설정이 변경되었습니다. 새로고침하고 다시 시도해 주세요.");
        }
        Ok(())
    }

    fn view(&self, today: u64, ocr_available: bool) -> Value {
        let first = first_day(today, self.data.retention_days);
        let days: Vec<_> = self
            .data
            .days
            .iter()
            .filter(|day| (first..=today).contains(&day.day))
            .collect();
        let ocr_snippet_count = if self.data.ocr_enabled {
            self.data
                .ocr_snippets
                .iter()
                .filter(|rec| (first..=today).contains(&rec.day) && self.data.apps.contains(&rec.app))
                .count()
        } else {
            0
        };
        json!({
            "enabled": self.data.enabled,
            "collecting": self.collecting(),
            "busy": self.busy,
            "revision": self.revision,
            "domains": self.data.domains,
            "apps": self.data.apps,
            "retention_days": self.data.retention_days,
            "days": days,
            "error": self.load_error.or(self.error),
            "ocr_enabled": self.data.ocr_enabled,
            "ocr_available": ocr_available,
            "ocr_snippet_count": ocr_snippet_count,
        })
    }
}

pub struct Service {
    path: PathBuf,
    owner_name: String,
    state: Mutex<State>,
    #[cfg(windows)]
    weak: std::sync::Weak<Self>,
}

pub fn open(profile: &Path) -> Arc<Service> {
    open_named(profile, OWNER_NAME)
}

/// Reads persisted, opted-in host-side activity records directly from `<profile>/naru/context-activity.json`
/// without launching collection or trusting any client-supplied sample list.
pub fn read_host_activity_samples(profile: &Path) -> Vec<ocr_summary::ActivitySample> {
    let path = profile.join("naru").join("context-activity.json");
    let Ok(data) = load(&path) else {
        return Vec::new();
    };
    stored_to_activity_samples(&data, utc_day())
}

fn stored_to_activity_samples(data: &Stored, today: u64) -> Vec<ocr_summary::ActivitySample> {
    let first = first_day(today, data.retention_days);
    let mut out = Vec::new();
    for day in &data.days {
        if !(first..=today).contains(&day.day) {
            continue;
        }
        let visited_at_unix = day.day.saturating_mul(86_400);
        for entry in &day.entries {
            if entry.kind != Kind::Domain || entry.count == 0 {
                continue;
            }
            out.push(ocr_summary::ActivitySample {
                id: format!("day-{}-domain-{}", day.day, entry.name),
                origin: format!("https://{}", entry.name),
                path_hint: None,
                title: format!("{} ({}회 방문)", entry.name, entry.count),
                visited_at_unix,
                is_private_window: false,
                ocr_snippet: None,
            });
        }
    }
    if data.ocr_enabled {
        for rec in &data.ocr_snippets {
            if !(first..=today).contains(&rec.day)
                || !data.apps.contains(&rec.app)
                || rec.snippet.is_empty()
            {
                continue;
            }
            out.push(ocr_summary::ActivitySample {
                id: format!("ocr-{}-{}", rec.captured_at_unix, rec.app),
                origin: format!("app://{}", rec.app),
                path_hint: None,
                title: rec.title.clone(),
                visited_at_unix: rec.captured_at_unix,
                is_private_window: false,
                ocr_snippet: Some(rec.snippet.clone()),
            });
        }
    }
    out
}

fn open_named(profile: &Path, owner_name: &str) -> Arc<Service> {
    let path = profile.join("naru").join("context-activity.json");
    let (data, load_error) = match load(&path) {
        Ok(data) => (data, None),
        Err(error) => (Stored::default(), Some(error)),
    };
    let mut state = State {
        data,
        owner: None,
        revision: Uuid::new_v4().to_string(),
        busy: false,
        load_error,
        error: None,
        last_domain: None,
        last_app: None,
        last_ocr_at: None,
        #[cfg(windows)]
        sampling: false,
    };
    state.prune(&path, utc_day());
    if state.error.is_none() && state.data.enabled && state.data.has_rules() {
        state.owner = state.acquire(owner_name).ok();
    }
    let service = Arc::new_cyclic(|_weak| Service {
        path,
        owner_name: owner_name.into(),
        state: Mutex::new(state),
        #[cfg(windows)]
        weak: _weak.clone(),
    });
    #[cfg(windows)]
    {
        let mut guard = service.state.lock().unwrap_or_else(|e| e.into_inner());
        service.start_sampler(&mut guard);
    }
    service
}

impl Service {
    pub fn settings(&self, body: &[u8]) -> Result<Value, String> {
        let request = parse(body)?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| "활동 상태를 읽을 수 없습니다.")?;
        let today = utc_day();
        match request {
            Settings::View => state.prune(&self.path, today),
            Settings::Configure {
                revision,
                domains,
                apps,
                retention_days,
                ocr_enabled,
            } => {
                state.check_revision(&revision)?;
                let mut data = state.data.clone();
                data.domains = rules(domains, canonical_domain, "도메인")?;
                data.apps = rules(apps, allowed_app, "앱 실행 파일 이름")?;
                if !valid_retention(retention_days) {
                    return Err("보관 기간은 1일, 7일 또는 30일이어야 합니다.".into());
                }
                data.retention_days = retention_days;
                data.enabled &= data.has_rules();
                if let Some(requested_ocr) = ocr_enabled {
                    data.ocr_enabled = requested_ocr;
                }
                if !data.ocr_enabled {
                    data.ocr_snippets.clear();
                }
                data.prune(today);
                data.purge_removed_sources();
                let changed = data.domains != state.data.domains
                    || data.apps != state.data.apps
                    || data.retention_days != state.data.retention_days
                    || data.ocr_enabled != state.data.ocr_enabled
                    || data.ocr_snippets != state.data.ocr_snippets;
                state.commit(&self.path, data)?;
                if !state.data.ocr_enabled {
                    state.last_ocr_at = None;
                }
                if changed {
                    state.rotate_revision();
                }
                if !state.data.enabled {
                    state.owner = None;
                    state.busy = false;
                    state.error = None;
                }
            }
            Settings::SetEnabled { revision, enabled } => {
                state.check_revision(&revision)?;
                if enabled && !state.data.has_rules() {
                    return Err(
                        "수집을 시작하려면 도메인 또는 앱을 하나 이상 추가해 주세요.".into(),
                    );
                }
                let owner = if enabled && !state.collecting() {
                    Some(state.acquire(&self.owner_name)?)
                } else {
                    None
                };
                let changed = state.data.enabled != enabled || owner.is_some();
                let mut data = state.data.clone();
                data.enabled = enabled;
                data.prune(today);
                state.commit(&self.path, data)?;
                if !enabled {
                    state.owner = None;
                } else if owner.is_some() {
                    state.owner = owner;
                }
                state.busy = false;
                state.error = None;
                if changed {
                    state.rotate_revision();
                }
            }
            Settings::SetOcrEnabled { revision, enabled } => {
                state.check_revision(&revision)?;
                let mut data = state.data.clone();
                data.ocr_enabled = enabled;
                if !enabled {
                    data.ocr_snippets.clear();
                }
                data.prune(today);
                let changed = data != state.data;
                state.commit(&self.path, data)?;
                if !enabled {
                    state.last_ocr_at = None;
                }
                if changed {
                    state.rotate_revision();
                }
            }
            Settings::Delete { revision, range } => {
                state.check_revision(&revision)?;
                let mut data = state.data.clone();
                data.prune(today);
                match range {
                    DeleteRange::Today => {
                        data.days.retain(|day| day.day != today);
                        data.ocr_snippets.retain(|rec| rec.day != today);
                    }
                    DeleteRange::Week => {
                        let cutoff = first_day(today, 7);
                        data.days.retain(|day| day.day < cutoff);
                        data.ocr_snippets.retain(|rec| rec.day < cutoff);
                    }
                    DeleteRange::All => {
                        data.days.clear();
                        data.ocr_snippets.clear();
                        state.last_ocr_at = None;
                    }
                }
                state.commit(&self.path, data)?;
                state.rotate_revision();
            }
            Settings::DeleteOcr { revision } => {
                state.check_revision(&revision)?;
                let mut data = state.data.clone();
                data.prune(today);
                data.ocr_snippets.clear();
                state.commit(&self.path, data)?;
                state.last_ocr_at = None;
                state.rotate_revision();
            }
        }
        #[cfg(windows)]
        self.start_sampler(&mut state);
        let mut reply = state.view(today, false);
        drop(state);
        reply["ocr_available"] = json!(win_ocr::is_ocr_available());
        Ok(reply)
    }

    pub fn worker(&self, body: &[u8]) -> Result<Value, String> {
        let request = parse(body)?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| "활동 상태를 읽을 수 없습니다.")?;
        match request {
            Worker::Policy => Ok(json!({
                "collecting": state.collecting(),
                "revision": state.revision,
                "domains": state.collecting().then_some(&state.data.domains).into_iter().flatten().collect::<Vec<_>>(),
            })),
            Worker::Observe { revision, domain } => {
                let accepted = state.collecting()
                    && revision == state.revision
                    && self.record(
                        &mut state,
                        Kind::Domain,
                        domain.as_deref().and_then(canonical_domain),
                        utc_day(),
                        None,
                    )?;
                Ok(json!({ "accepted": accepted }))
            }
        }
    }

    /// Reads trusted, opted-in host-side domain activity records as `ActivitySample`s
    /// for `POST /v1/activity-digest` without ever trusting client-supplied samples.
    pub fn digest_samples(&self) -> Vec<ocr_summary::ActivitySample> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.load_error.is_some() {
            return Vec::new();
        }
        stored_to_activity_samples(&state.data, utc_day())
    }

    /// Builds a privacy-redacted `ActivityDigest` directly from trusted host-side
    /// `context_activity` state.
    pub fn build_digest(
        &self,
        include_ocr: bool,
        max_items: usize,
        excluded_origins: &[String],
    ) -> ocr_summary::ActivityDigest {
        let samples = self.digest_samples();
        ocr_summary::ActivityDigestBuilder::new()
            .include_ocr(include_ocr)
            .max_items(max_items)
            .exclude_origins(excluded_origins)
            .build_now(&samples)
    }

    fn record(
        &self,
        state: &mut State,
        kind: Kind,
        name: Option<String>,
        today: u64,
        sample_at: Option<Instant>,
    ) -> Result<bool, &'static str> {
        let allowed = name.filter(|name| state.data.allows(kind, name));
        let last = match kind {
            Kind::Domain => &mut state.last_domain,
            Kind::App => &mut state.last_app,
        };
        let Some(name) = allowed else {
            *last = None;
            return Ok(false);
        };
        let duplicate = last.as_ref().is_some_and(|previous| {
            previous.name == name
                && match (previous.sample_at, sample_at) {
                    (Some(previous), Some(now)) => {
                        now.duration_since(previous) <= Duration::from_secs(15)
                    }
                    _ => true,
                }
        });
        *last = Some(LastObservation {
            name: name.clone(),
            sample_at,
        });
        if duplicate {
            return Ok(false);
        }

        let mut data = state.data.clone();
        data.prune(today);
        if data.days.first().is_none_or(|day| day.day != today) {
            data.days.insert(
                0,
                Day {
                    day: today,
                    entries: Vec::new(),
                },
            );
        }
        let entries = &mut data.days[0].entries;
        match entries
            .binary_search_by(|entry| (entry.kind, entry.name.as_str()).cmp(&(kind, &name)))
        {
            Ok(index) => {
                let Some(count) = entries[index].count.checked_add(1) else {
                    return Ok(false);
                };
                entries[index].count = count;
            }
            Err(index) => entries.insert(
                index,
                Entry {
                    kind,
                    name,
                    count: 1,
                },
            ),
        }
        state.commit(&self.path, data)?;
        Ok(true)
    }

    #[cfg(windows)]
    fn start_sampler(&self, state: &mut State) {
        if state.data.apps.is_empty() && state.error == Some(APP_ERROR) {
            state.error = None;
        }
        if state.sampling || !state.collecting() || state.data.apps.is_empty() {
            return;
        }
        let service = self.weak.clone();
        let started = std::thread::Builder::new()
            .name("naru-context-activity".into())
            .spawn(move || {
                while let Some(service) = service.upgrade() {
                    if !service.sample_app() {
                        break;
                    }
                    drop(service);
                    std::thread::sleep(Duration::from_secs(5));
                }
            });
        if started.is_ok() {
            state.sampling = true;
            if state.error == Some(APP_ERROR) {
                state.error = None;
            }
        } else {
            state.error = Some(APP_ERROR);
            if state.data.domains.is_empty() {
                state.owner = None;
                state.rotate_revision();
            }
        }
    }

    fn store_ocr_capture(
        &self,
        state: &mut State,
        capture: win_ocr::ScrubbedOcrCapture,
        expected_revision: &str,
        today: u64,
    ) -> Result<bool, &'static str> {
        if !state.collecting()
            || !state.data.ocr_enabled
            || state.revision != expected_revision
            || !state.data.apps.contains(&capture.app_name)
        {
            return Ok(false);
        }
        state.last_ocr_at = Some(Instant::now());
        let scrubbed_snippet = ocr_summary::scrub_ocr_snippet(&capture.snippet);
        if scrubbed_snippet.is_empty() {
            return Ok(false);
        }
        let mut data = state.data.clone();
        data.prune(today);
        let first = first_day(today, data.retention_days);
        let rec_day = capture.captured_at_unix / 86_400;
        let day = if (first..=today).contains(&rec_day) {
            rec_day
        } else {
            today
        };
        data.ocr_snippets.insert(
            0,
            OcrSnippetRecord {
                day,
                captured_at_unix: capture.captured_at_unix,
                app: capture.app_name,
                title: ocr_summary::scrub_title(&capture.window_title),
                snippet: scrubbed_snippet,
            },
        );
        if data.ocr_snippets.len() > MAX_OCR_SNIPPETS {
            data.ocr_snippets.truncate(MAX_OCR_SNIPPETS);
        }
        state.commit(&self.path, data)?;
        Ok(true)
    }

    #[cfg(windows)]
    fn sample_app(&self) -> bool {
        let ocr_plan = {
            let Ok(mut state) = self.state.lock() else {
                return false;
            };
            if !state.collecting() || state.data.apps.is_empty() {
                state.sampling = false;
                return false;
            }
            // Keep consent, ownership, and app queries in a single critical section.
            let app = windows::foreground_app();
            let result = self.record(&mut state, Kind::App, app, utc_day(), Some(Instant::now()));
            if result.is_err() {
                state.sampling = false;
                return false;
            }
            let now = Instant::now();
            let can_ocr = state.collecting()
                && state.data.ocr_enabled
                && !state.data.apps.is_empty()
                && state
                    .last_ocr_at
                    .is_none_or(|prev| now.duration_since(prev) >= win_ocr::MIN_OCR_COOLDOWN);
            can_ocr.then(|| {
                (
                    state.data.apps.clone(),
                    state.last_ocr_at,
                    now,
                    state.revision.clone(),
                )
            })
        };

        let Some((allowed_apps, last_ocr_at, now, expected_revision)) = ocr_plan else {
            return true;
        };

        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let capture = win_ocr::capture_foreground_ocr(&allowed_apps, last_ocr_at, now, now_unix);

        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        match capture {
            Ok(captured) => {
                let stored =
                    self.store_ocr_capture(&mut state, captured, &expected_revision, utc_day());
                if stored.is_err() {
                    state.sampling = false;
                    return false;
                }
                true
            }
            Err(win_ocr::OcrSkipReason::EngineUnavailable) => {
                if state.revision == expected_revision {
                    state.last_ocr_at = Some(Instant::now());
                }
                true
            }
            Err(_) => true,
        }
    }
}

fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, String> {
    if body.len() > MAX_BODY_BYTES {
        return Err("활동 요청이 너무 큽니다.".into());
    }
    serde_json::from_slice(body).map_err(|_| "활동 요청 형식이 올바르지 않습니다.".into())
}

fn rules(
    names: Vec<String>,
    canonicalize: fn(&str) -> Option<String>,
    label: &str,
) -> Result<BTreeSet<String>, String> {
    if names.len() > MAX_RULES_PER_KIND {
        return Err(format!(
            "{label}은 최대 {MAX_RULES_PER_KIND}개까지 추가할 수 있습니다."
        ));
    }
    names
        .iter()
        .map(|name| {
            canonicalize(name).ok_or_else(|| format!("허용할 {label} 형식이 올바르지 않습니다."))
        })
        .collect()
}

fn canonical_domain(name: &str) -> Option<String> {
    let name = name.trim();
    let name = name.strip_suffix('.').unwrap_or(name);
    if name.is_empty() || name.len() > 253 || !name.is_ascii() {
        return None;
    }
    if let Ok(address) = name.parse::<Ipv4Addr>() {
        return Some(address.to_string());
    }
    let mut labels = name.rsplit('.');
    let last = labels.next()?;
    // Reject non-canonical numeric address spellings that a browser URL parser
    // would otherwise interpret as IPv4.
    if last.bytes().all(|byte| byte.is_ascii_digit())
        || last
            .to_ascii_lowercase()
            .strip_prefix("0x")
            .is_some_and(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return None;
    }
    if !std::iter::once(last).chain(labels).all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    }) {
        return None;
    }
    Some(name.to_ascii_lowercase())
}

fn allowed_app(name: &str) -> Option<String> {
    let name = name.trim();
    if name.len() > MAX_APP_BYTES
        || name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
    {
        return None;
    }
    let name = name.to_lowercase();
    let stem = name.strip_suffix(".exe")?;
    if stem.is_empty() || name.len() > MAX_APP_BYTES || blocked_app(&name) {
        return None;
    }
    Some(name)
}

fn blocked_app(name: &str) -> bool {
    matches!(
        name,
        "naru.exe"
            | "naru-cef.exe"
            | "naru-browser.exe"
            | "naru-open.exe"
            | "chrome.exe"
            | "chrome_proxy.exe"
            | "chromium.exe"
            | "msedge.exe"
            | "msedge_proxy.exe"
            | "msedgewebview2.exe"
            | "firefox.exe"
            | "waterfox.exe"
            | "librewolf.exe"
            | "floorp.exe"
            | "opera.exe"
            | "opera_gx.exe"
            | "brave.exe"
            | "vivaldi.exe"
            | "arc.exe"
            | "dia.exe"
            | "zen.exe"
            | "thorium.exe"
            | "iexplore.exe"
            | "safari.exe"
            | "whale.exe"
            | "yandex.exe"
            | "browser.exe"
            | "duckduckgo.exe"
            | "palemoon.exe"
            | "seamonkey.exe"
            | "maxthon.exe"
            | "avastbrowser.exe"
            | "avg_browser.exe"
            | "torbrowser.exe"
            | "coccoc.exe"
            | "supermium.exe"
            | "ungoogled-chromium.exe"
            | "epic.exe"
            | "slimjet.exe"
            | "sidekick.exe"
            | "wavebrowser.exe"
    )
}

fn valid_retention(days: u32) -> bool {
    matches!(days, 1 | 7 | 30)
}

fn utc_day() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / 86_400
}

fn first_day(today: u64, days: u32) -> u64 {
    today.saturating_sub(u64::from(days - 1))
}

fn load(path: &Path) -> Result<Stored, &'static str> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Stored::default()),
        Err(_) => return Err(READ_ERROR),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| READ_ERROR)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(INVALID_FILE);
    }
    let data: Stored = serde_json::from_slice(&bytes).map_err(|_| INVALID_FILE)?;
    if data.version != VERSION
        || !valid_retention(data.retention_days)
        || (data.enabled && !data.has_rules())
        || data.domains.len() > MAX_RULES_PER_KIND
        || data.apps.len() > MAX_RULES_PER_KIND
        || data.days.len() > 30
        || !data
            .domains
            .iter()
            .all(|name| canonical_domain(name).as_ref() == Some(name))
        || !data
            .apps
            .iter()
            .all(|name| allowed_app(name).as_ref() == Some(name))
        || !data.days.windows(2).all(|days| days[0].day > days[1].day)
    {
        return Err(INVALID_FILE);
    }
    for day in &data.days {
        if day.entries.is_empty()
            || day.entries.len() > MAX_RULES_PER_KIND * 2
            || !day
                .entries
                .iter()
                .all(|entry| entry.count > 0 && data.allows(entry.kind, &entry.name))
            || !day
                .entries
                .windows(2)
                .all(|pair| (pair[0].kind, &pair[0].name) < (pair[1].kind, &pair[1].name))
        {
            return Err(INVALID_FILE);
        }
    }
    if data.ocr_snippets.len() > MAX_OCR_SNIPPETS {
        return Err(INVALID_FILE);
    }
    for rec in &data.ocr_snippets {
        if allowed_app(&rec.app).as_ref() != Some(&rec.app)
            || !data.apps.contains(&rec.app)
            || rec.snippet.is_empty()
            || rec.title.chars().count() > ocr_summary::MAX_TITLE_CHARS
            || rec.snippet.chars().count() > ocr_summary::MAX_OCR_SNIPPET_CHARS
            || ocr_summary::contains_unsafe_text_chars(&rec.title, false)
            || ocr_summary::contains_unsafe_text_chars(&rec.snippet, true)
        {
            return Err(INVALID_FILE);
        }
    }
    Ok(data)
}

fn save(path: &Path, data: &Stored) -> io::Result<()> {
    let bytes = serde_json::to_vec(data)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(directory)?;
    let temporary = path.with_extension(format!("json.tmp-{}", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    let written = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| replace_file(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod ocr_tests {
    use super::*;

    fn test_root(tag: &str) -> PathBuf {
        let short_id = &Uuid::new_v4().simple().to_string()[..12];
        let root = std::env::temp_dir().join(format!("naru-ca-{tag}-{short_id}"));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn v1_json_without_ocr_fields_loads_cleanly_and_defaults_ocr_off() {
        let root = test_root("v1-compat");
        let path = root.join("naru").join("context-activity.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let v1_json = br#"{"version":1,"enabled":false,"domains":["example.com"],"apps":["notepad.exe"],"retention_days":7,"days":[]}"#;
        fs::write(&path, v1_json).unwrap();

        let owner = format!("Global\\Naru.ContextActivity.OcrCompat.{}", Uuid::new_v4());
        let service = open_named(&root, &owner);
        let view = service.settings(br#"{"op":"view"}"#).unwrap();
        assert_eq!(view["ocr_enabled"], false);
        assert_eq!(view["ocr_snippet_count"], 0);
        assert!(view.get("ocr_available").and_then(Value::as_bool).is_some());

        drop(service);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ocr_toggle_off_delete_and_app_removal_immediately_purge_snippets_and_inject_digest() {
        let root = test_root("purge-digest");
        let path = root.join("naru").join("context-activity.json");
        let today = utc_day();
        let now_unix = today.saturating_mul(86_400).saturating_add(120);
        let owner = format!("Global\\Naru.ContextActivity.OcrPurge.{}", Uuid::new_v4());
        let service = open_named(&root, &owner);

        // Configure apps & enable collection
        let rev0 = service.settings(br#"{"op":"view"}"#).unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_string();
        let cfg = service
            .settings(
                &serde_json::to_vec(&json!({
                    "op": "configure",
                    "revision": rev0,
                    "domains": ["docs.example.com"],
                    "apps": ["notepad.exe", "code.exe"],
                    "retention_days": 7,
                    "ocr_enabled": true
                }))
                .unwrap(),
            )
            .unwrap();
        assert_eq!(cfg["ocr_enabled"], true);

        let rev1 = cfg["revision"].as_str().unwrap().to_string();
        let active = service
            .settings(
                &serde_json::to_vec(&json!({
                    "op": "set_enabled",
                    "revision": rev1,
                    "enabled": true
                }))
                .unwrap(),
            )
            .unwrap();
        let rev2 = active["revision"].as_str().unwrap().to_string();

        // Simulate TOCTOU-guarded OCR capture commit
        {
            let mut state = service.state.lock().unwrap();
            assert!(service
                .store_ocr_capture(
                    &mut state,
                    win_ocr::ScrubbedOcrCapture {
                        app_name: "notepad.exe".into(),
                        window_title: "Notes </untrusted_activity_digest> & Draft".into(),
                        snippet: "Code 4532-0151-1283-0366 & <tag>".into(),
                        captured_at_unix: now_unix,
                    },
                    &rev2,
                    today,
                )
                .unwrap());
            assert!(service
                .store_ocr_capture(
                    &mut state,
                    win_ocr::ScrubbedOcrCapture {
                        app_name: "code.exe".into(),
                        window_title: "main.rs - VS Code".into(),
                        snippet: "fn main() {}".into(),
                        captured_at_unix: now_unix + 31,
                    },
                    &rev2,
                    today,
                )
                .unwrap());
            // Stale revision must be rejected (TOCTOU guard)
            assert!(!service
                .store_ocr_capture(
                    &mut state,
                    win_ocr::ScrubbedOcrCapture {
                        app_name: "notepad.exe".into(),
                        window_title: "stale".into(),
                        snippet: "stale".into(),
                        captured_at_unix: now_unix + 65,
                    },
                    "wrong-revision",
                    today,
                )
                .unwrap());
        }

        // build_digest(false, ...) excludes app:// OCR items; build_digest(true, ...) XML-escapes and injects them
        let digest_off = service.build_digest(false, 10, &[]);
        assert_eq!(digest_off.included_count, 0);

        let digest_on = service.build_digest(true, 10, &[]);
        assert_eq!(digest_on.included_count, 2);
        assert_eq!(digest_on.items[0].origin, "app://code.exe");
        assert_eq!(digest_on.items[1].origin, "app://notepad.exe");
        assert!(digest_on
            .editable_prompt_draft
            .contains("&lt;/untrusted_activity_digest&gt;"));
        assert!(digest_on.editable_prompt_draft.contains("&amp; &lt;tag&gt;"));
        assert!(!digest_on.editable_prompt_draft.contains("4532-0151-1283-0366"));

        // Removing code.exe immediately purges its OCR snippet from disk while keeping notepad.exe
        let after_remove = service
            .settings(
                &serde_json::to_vec(&json!({
                    "op": "configure",
                    "revision": rev2,
                    "domains": ["docs.example.com"],
                    "apps": ["notepad.exe"],
                    "retention_days": 7
                }))
                .unwrap(),
            )
            .unwrap();
        assert_eq!(after_remove["ocr_snippet_count"], 1);
        assert_eq!(load(&path).unwrap().ocr_snippets.len(), 1);
        assert_eq!(load(&path).unwrap().ocr_snippets[0].app, "notepad.exe");

        // Toggling ocr_enabled off immediately purges all remaining OCR snippets from disk
        let rev3 = after_remove["revision"].as_str().unwrap().to_string();
        let turned_off = service
            .settings(
                &serde_json::to_vec(&json!({
                    "op": "set_ocr_enabled",
                    "revision": rev3,
                    "enabled": false
                }))
                .unwrap(),
            )
            .unwrap();
        assert_eq!(turned_off["ocr_enabled"], false);
        assert_eq!(turned_off["ocr_snippet_count"], 0);
        assert!(load(&path).unwrap().ocr_snippets.is_empty());

        // Re-enable OCR, store a snippet, and verify Delete(All) purges immediately
        let rev4 = turned_off["revision"].as_str().unwrap().to_string();
        let re_enabled = service
            .settings(
                &serde_json::to_vec(&json!({
                    "op": "set_ocr_enabled",
                    "revision": rev4,
                    "enabled": true
                }))
                .unwrap(),
            )
            .unwrap();
        let rev5 = re_enabled["revision"].as_str().unwrap().to_string();
        {
            let mut state = service.state.lock().unwrap();
            assert!(service
                .store_ocr_capture(
                    &mut state,
                    win_ocr::ScrubbedOcrCapture {
                        app_name: "notepad.exe".into(),
                        window_title: "note".into(),
                        snippet: "hello ocr".into(),
                        captured_at_unix: now_unix + 90,
                    },
                    &rev5,
                    today,
                )
                .unwrap());
        }
        assert_eq!(load(&path).unwrap().ocr_snippets.len(), 1);
        let deleted = service
            .settings(
                &serde_json::to_vec(&json!({
                    "op": "delete",
                    "revision": rev5,
                    "range": "all"
                }))
                .unwrap(),
            )
            .unwrap();
        assert_eq!(deleted["ocr_snippet_count"], 0);
        assert!(load(&path).unwrap().ocr_snippets.is_empty());

        drop(service);
        let _ = fs::remove_dir_all(&root);
    }
}
