//! Profile-local browser settings (search engine) and search URL building.

use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::{
    de::{value::MapAccessDeserializer, MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use uuid::Uuid;

pub const SETTINGS_FILE: &str = "browser-settings.json";
const VERSION: u32 = 1;
pub const MAX_SETTINGS_BYTES: usize = 16 * 1024;

/// Id of the engine used when nothing else is configured.
pub const DEFAULT_ENGINE: &str = "duckduckgo";

/// One selectable search engine. `template` holds `{query}` where the
/// percent-encoded search text goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SearchEngine {
    pub id: &'static str,
    pub name: &'static str,
    #[serde(skip)]
    pub template: &'static str,
}

const ENGINES: [SearchEngine; 5] = [
    SearchEngine {
        id: "duckduckgo",
        name: "DuckDuckGo",
        template: "https://duckduckgo.com/?q={query}",
    },
    SearchEngine {
        id: "google",
        name: "Google",
        template: "https://www.google.com/search?q={query}",
    },
    SearchEngine {
        id: "bing",
        name: "Bing",
        template: "https://www.bing.com/search?q={query}",
    },
    SearchEngine {
        id: "naver",
        name: "네이버",
        template: "https://search.naver.com/search.naver?query={query}",
    },
    SearchEngine {
        id: "brave",
        name: "Brave",
        template: "https://search.brave.com/search?q={query}",
    },
];

/// All engines in display order (default first).
pub fn engines() -> &'static [SearchEngine] {
    &ENGINES
}

pub fn engine_by_id(id: &str) -> Option<&'static SearchEngine> {
    ENGINES.iter().find(|engine| engine.id == id)
}

pub const MAX_CUSTOM_ENGINES: usize = 12;
const MAX_CUSTOM_KEYWORD_CHARS: usize = 24;
const MAX_CUSTOM_NAME_CHARS: usize = 48;
const MAX_CUSTOM_TEMPLATE_CHARS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomSearchEngine {
    pub keyword: String,
    pub name: String,
    pub url_template: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BangSearchMatch {
    pub keyword: String,
    pub engine_name: String,
    pub query: String,
    pub url: String,
}

/// Canonical built-in `!bang` catalog entry exported as Single Source of Truth for API and UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct BuiltinBangEntry {
    pub keyword: &'static str,
    pub name: &'static str,
    pub is_alias: bool,
}

struct BuiltinBang {
    keyword: &'static str,
    engine_name: &'static str,
    is_alias: bool,
    engine_id: Option<&'static str>,
    template: Option<&'static str>,
}

const BUILTIN_BANGS: [BuiltinBang; 13] = [
    BuiltinBang { keyword: "g", engine_name: "Google", is_alias: false, engine_id: Some("google"), template: None },
    BuiltinBang { keyword: "google", engine_name: "Google", is_alias: true, engine_id: Some("google"), template: None },
    BuiltinBang { keyword: "n", engine_name: "네이버", is_alias: false, engine_id: Some("naver"), template: None },
    BuiltinBang { keyword: "naver", engine_name: "네이버", is_alias: true, engine_id: Some("naver"), template: None },
    BuiltinBang { keyword: "ddg", engine_name: "DuckDuckGo", is_alias: false, engine_id: Some("duckduckgo"), template: None },
    BuiltinBang { keyword: "b", engine_name: "Bing", is_alias: false, engine_id: Some("bing"), template: None },
    BuiltinBang { keyword: "bing", engine_name: "Bing", is_alias: true, engine_id: Some("bing"), template: None },
    BuiltinBang { keyword: "br", engine_name: "Brave", is_alias: false, engine_id: Some("brave"), template: None },
    BuiltinBang { keyword: "brave", engine_name: "Brave", is_alias: true, engine_id: Some("brave"), template: None },
    BuiltinBang { keyword: "yt", engine_name: "YouTube", is_alias: false, engine_id: None, template: Some("https://www.youtube.com/results?search_query={query}") },
    BuiltinBang { keyword: "gh", engine_name: "GitHub", is_alias: false, engine_id: None, template: Some("https://github.com/search?q={query}") },
    BuiltinBang { keyword: "w", engine_name: "Wikipedia", is_alias: false, engine_id: None, template: Some("https://en.wikipedia.org/wiki/Special:Search?search={query}") },
    BuiltinBang { keyword: "wiki", engine_name: "Wikipedia", is_alias: true, engine_id: None, template: Some("https://en.wikipedia.org/wiki/Special:Search?search={query}") },
];

const fn build_builtin_bang_catalog() -> [BuiltinBangEntry; 13] {
    let mut out = [BuiltinBangEntry {
        keyword: "",
        name: "",
        is_alias: false,
    }; 13];
    let mut i = 0;
    while i < 13 {
        out[i] = BuiltinBangEntry {
            keyword: BUILTIN_BANGS[i].keyword,
            name: BUILTIN_BANGS[i].engine_name,
            is_alias: BUILTIN_BANGS[i].is_alias,
        };
        i += 1;
    }
    out
}

const BUILTIN_BANG_CATALOG: [BuiltinBangEntry; 13] = build_builtin_bang_catalog();

/// Single Source of Truth for built-in `!bang` shortcuts (primary triggers and aliases).
pub fn builtin_bangs_catalog() -> &'static [BuiltinBangEntry] {
    &BUILTIN_BANG_CATALOG
}

pub fn normalize_custom_keyword(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_start_matches('!').trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > MAX_CUSTOM_KEYWORD_CHARS {
        return Err("검색 키워드는 1~24자의 영문/숫자/-/_여야 합니다.".into());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("검색 키워드는 영문 소문자, 숫자, '-', '_'만 사용할 수 있습니다.".into());
    }
    Ok(trimmed)
}

pub fn validate_custom_engine(engine: &CustomSearchEngine) -> Result<CustomSearchEngine, String> {
    let keyword = normalize_custom_keyword(&engine.keyword)?;
    let name = engine.name.trim();
    if name.is_empty() || name.chars().count() > MAX_CUSTOM_NAME_CHARS {
        return Err("검색 엔진 이름은 1~48자여야 합니다.".into());
    }
    if name
        .chars()
        .any(|c| c.is_control() || crate::channels::is_bidi_or_format_char(c))
    {
        return Err("검색 엔진 이름에 제어 문자 또는 방향 제어 문자를 사용할 수 없습니다.".into());
    }
    let template = engine.url_template.trim();
    if template.is_empty() || template.len() > MAX_CUSTOM_TEMPLATE_CHARS {
        return Err("검색 URL 템플릿은 1~256자여야 합니다.".into());
    }
    if template.matches("{query}").count() != 1 {
        return Err("검색 URL 템플릿에는 {query} 자리 표시자가 정확히 한 번 포함되어야 합니다.".into());
    }
    let after_scheme = template
        .get(..8)
        .filter(|s| s.eq_ignore_ascii_case("https://"))
        .map(|_| &template[8..])
        .ok_or_else(|| "검색 URL 템플릿은 https://로 시작해야 합니다.".to_string())?;
    let Some(authority_end) = after_scheme.find(['/', '?']) else {
        return Err("검색 URL 템플릿의 {query}는 호스트가 아닌 경로 또는 쿼리에 있어야 합니다.".into());
    };
    let Some(q_idx) = after_scheme.find("{query}") else {
        return Err("검색 URL 템플릿에는 {query} 자리 표시자가 포함되어야 합니다.".into());
    };
    if q_idx <= authority_end {
        return Err("검색 URL 템플릿의 {query}는 호스트 부분이 아니라 경로 또는 쿼리에 있어야 합니다.".into());
    }
    let probe = template.replace("{query}", "test");
    crate::channels::validate_public_https_url(&probe)?;
    Ok(CustomSearchEngine {
        keyword,
        name: name.to_string(),
        url_template: template.to_string(),
    })
}

fn validate_custom_engines(raw: &[CustomSearchEngine]) -> Result<Vec<CustomSearchEngine>, String> {
    if raw.len() > MAX_CUSTOM_ENGINES {
        return Err("사용자 지정 검색 엔진은 최대 12개까지 등록할 수 있습니다.".into());
    }
    let mut normalized = Vec::with_capacity(raw.len());
    let mut seen = std::collections::HashSet::new();
    for entry in raw {
        let valid = validate_custom_engine(entry)?;
        if !seen.insert(valid.keyword.clone()) {
            return Err("중복된 검색 키워드가 있습니다.".into());
        }
        normalized.push(valid);
    }
    Ok(normalized)
}

fn build_search_url_from_template(template: &str, query: &str) -> Result<String, String> {
    let query = query.trim();
    if query.is_empty() {
        return Err("검색어를 입력해 주세요.".into());
    }
    if query
        .chars()
        .any(|c| c.is_control() || crate::channels::is_bidi_or_format_char(c))
    {
        return Err("검색어에 허용되지 않은 제어 문자 또는 방향 제어 문자가 있습니다.".into());
    }
    let encoded = utf8_percent_encode(query, NON_ALPHANUMERIC).to_string();
    let url = template.replace("{query}", &encoded);
    crate::model::normalize_input(&url)
        .map_err(|_| "검색어가 너무 길어 검색 주소를 만들 수 없습니다.".to_string())
}

/// Resolves leading `!keyword <query>` bang shortcuts. Returns:
/// - `None` when the input is not a recognized bang shortcut (or lacks query text)
/// - `Some(Ok(match))` on valid bang resolution (custom engines override built-ins)
/// - `Some(Err(reason))` when the keyword WAS recognized but query/URL validation failed
///   (callers must fail closed instead of leaking the query to the default search engine).
pub fn try_resolve_bang_search(
    raw: &str,
    custom_engines: &[CustomSearchEngine],
) -> Option<Result<BangSearchMatch, String>> {
    let trimmed = raw.trim();
    let after_bang = trimmed.strip_prefix('!')?;
    let (kw_raw, query_raw) = after_bang.split_once(char::is_whitespace)?;
    if kw_raw.starts_with('!') {
        return None;
    }
    let kw = normalize_custom_keyword(kw_raw).ok()?;
    let query = query_raw.trim();
    if query.is_empty() {
        return None;
    }

    if let Some(custom) = custom_engines
        .iter()
        .find(|e| e.keyword.eq_ignore_ascii_case(&kw))
    {
        let valid = match validate_custom_engine(custom) {
            Ok(v) => v,
            Err(err) => return Some(Err(err)),
        };
        return Some(
            build_search_url_from_template(&valid.url_template, query).map(|url| {
                BangSearchMatch {
                    keyword: valid.keyword,
                    engine_name: valid.name,
                    query: query.to_string(),
                    url,
                }
            }),
        );
    }

    let builtin = BUILTIN_BANGS.iter().find(|b| b.keyword == kw)?;
    let url_res = if query
        .chars()
        .any(|c| c.is_control() || crate::channels::is_bidi_or_format_char(c))
    {
        Err("검색어에 허용되지 않은 제어 문자 또는 방향 제어 문자가 있습니다.".to_string())
    } else if let Some(engine_id) = builtin.engine_id {
        search_url(engine_id, query)
    } else {
        let template = builtin.template?;
        build_search_url_from_template(template, query)
    };

    Some(url_res.map(|url| BangSearchMatch {
        keyword: builtin.keyword.to_string(),
        engine_name: builtin.engine_name.to_string(),
        query: query.to_string(),
        url,
    }))
}

pub fn resolve_bang_search(
    raw: &str,
    custom_engines: &[CustomSearchEngine],
) -> Option<BangSearchMatch> {
    try_resolve_bang_search(raw, custom_engines).and_then(Result::ok)
}

/// Build the validated search URL for `query` with the engine `engine_id`.
/// The text is trimmed; an empty query, an unknown engine or a URL that fails
/// the address validation (length, shape) is an error.
pub fn search_url(engine_id: &str, query: &str) -> Result<String, String> {
    let engine =
        engine_by_id(engine_id).ok_or_else(|| "알 수 없는 검색 엔진입니다.".to_string())?;
    let query = query.trim();
    if query.is_empty() {
        return Err("검색어를 입력해 주세요.".into());
    }
    let encoded = utf8_percent_encode(query, NON_ALPHANUMERIC).to_string();
    let url = engine.template.replace("{query}", &encoded);
    // The built string is an https URL, so this runs the shared URL validation.
    crate::model::normalize_input(&url)
        .map_err(|_| "검색어가 너무 길어 검색 주소를 만들 수 없습니다.".to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserSettings {
    pub search_engine: String,
    pub custom_engines: Vec<CustomSearchEngine>,
}

impl Default for BrowserSettings {
    fn default() -> Self {
        Self {
            search_engine: DEFAULT_ENGINE.to_string(),
            custom_engines: Vec::new(),
        }
    }
}

impl BrowserSettings {
    pub fn apply_set_search_engine(&mut self, id: &str) -> Result<(), String> {
        if engine_by_id(id).is_none() {
            return Err("알 수 없는 검색 엔진입니다.".into());
        }
        self.search_engine = id.to_string();
        Ok(())
    }

    pub fn apply_upsert_custom_engine(
        &mut self,
        engine: CustomSearchEngine,
    ) -> Result<CustomSearchEngine, String> {
        let valid = validate_custom_engine(&engine)?;
        if let Some(existing) = self
            .custom_engines
            .iter_mut()
            .find(|e| e.keyword == valid.keyword)
        {
            *existing = valid.clone();
        } else {
            if self.custom_engines.len() >= MAX_CUSTOM_ENGINES {
                return Err("사용자 지정 검색 엔진은 최대 12개까지 등록할 수 있습니다.".into());
            }
            self.custom_engines.push(valid.clone());
        }
        Ok(valid)
    }

    pub fn apply_delete_custom_engine(&mut self, keyword: &str) -> Result<bool, String> {
        let kw = normalize_custom_keyword(keyword)?;
        let before = self.custom_engines.len();
        self.custom_engines.retain(|e| e.keyword != kw);
        Ok(self.custom_engines.len() != before)
    }

    /// Persist the new engine first and change the in-memory value only when
    /// the save succeeded. Unknown ids and save failures keep the old value.
    pub fn set_search_engine(&mut self, profile: &Path, id: &str) -> Result<(), String> {
        let mut next = self.clone();
        next.apply_set_search_engine(id)?;
        save(profile, &next)?;
        *self = next;
        Ok(())
    }

    pub fn upsert_custom_engine(
        &mut self,
        profile: &Path,
        engine: CustomSearchEngine,
    ) -> Result<CustomSearchEngine, String> {
        let mut next = self.clone();
        let valid = next.apply_upsert_custom_engine(engine)?;
        save(profile, &next)?;
        *self = next;
        Ok(valid)
    }

    pub fn delete_custom_engine(&mut self, profile: &Path, keyword: &str) -> Result<bool, String> {
        let mut next = self.clone();
        let removed = next.apply_delete_custom_engine(keyword)?;
        if removed {
            save(profile, &next)?;
            *self = next;
        }
        Ok(removed)
    }
}

static PROFILE_SETTINGS_LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> =
    OnceLock::new();

fn settings_lock_key(profile: &Path) -> PathBuf {
    let abs = fs::canonicalize(profile)
        .or_else(|_| std::path::absolute(profile))
        .unwrap_or_else(|_| profile.to_path_buf());
    #[cfg(windows)]
    {
        let mut raw = abs.to_string_lossy().replace('/', "\\");
        if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
            raw = format!(r"\\{stripped}");
        } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            raw = stripped.to_owned();
        }
        PathBuf::from(raw.to_ascii_lowercase())
    }
    #[cfg(not(windows))]
    {
        abs
    }
}

fn profile_settings_lock(profile: &Path) -> Arc<Mutex<()>> {
    let key = settings_lock_key(profile);
    let map = PROFILE_SETTINGS_LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = map.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(guard.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
}

/// Atomically loads, mutates, and persists `browser-settings.json` under the per-profile lock
/// so concurrent settings updates never lose changes. Refuses mutation if the existing file is corrupted.
pub fn mutate_profile_settings<T>(
    profile: &Path,
    f: impl FnOnce(&mut BrowserSettings) -> Result<T, String>,
) -> Result<(BrowserSettings, T), String> {
    let lock = profile_settings_lock(profile);
    let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut settings = read(profile)?.unwrap_or_default();
    let output = f(&mut settings)?;
    save_unlocked(profile, &settings)?;
    Ok((settings, output))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    version: u32,
    search_engine: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    custom_engines: Vec<CustomSearchEngine>,
}

/// Load the settings under the per-profile lock. A missing file gives the defaults without an error.
/// Any other problem gives the defaults plus an error string and leaves the
/// file untouched.
pub fn load(profile: &Path) -> (BrowserSettings, Option<String>) {
    let lock = profile_settings_lock(profile);
    let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    match read(profile) {
        Ok(Some(settings)) => (settings, None),
        Ok(None) => (BrowserSettings::default(), None),
        Err(error) => (BrowserSettings::default(), Some(error)),
    }
}

fn read(profile: &Path) -> Result<Option<BrowserSettings>, String> {
    let path = profile.join(SETTINGS_FILE);
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000);
    }
    let file = match opts.open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("브라우저 설정을 열지 못했습니다: {error}")),
    };
    let metadata = file
        .metadata()
        .map_err(|error| format!("브라우저 설정을 확인하지 못했습니다: {error}"))?;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut is_reparse = metadata.file_type().is_symlink();
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (metadata.file_attributes() & 0x0400) != 0 {
            is_reparse = true;
        }
    }
    if is_reparse || !metadata.is_file() {
        return Err("브라우저 설정이 일반 파일이 아닙니다. 원본을 보존합니다.".into());
    }
    if metadata.len() > MAX_SETTINGS_BYTES as u64 {
        return Err(settings_too_large());
    }
    let mut bytes = Vec::new();
    file.take(MAX_SETTINGS_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("브라우저 설정을 읽지 못했습니다: {error}"))?;
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(settings_too_large());
    }
    parse(&bytes).map(Some)
}

/// Pure read-only parser and validator shared by the browser host and CLI diagnostics.
pub fn parse_and_validate_settings_bytes(bytes: &[u8]) -> Result<BrowserSettings, String> {
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(settings_too_large());
    }
    parse(bytes)
}

fn parse(bytes: &[u8]) -> Result<BrowserSettings, String> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    // Enter through deserialize_map so the positional array form is rejected.
    let settings = deserializer
        .deserialize_map(SettingsObject)
        .map_err(parse_error)?;
    deserializer.end().map_err(parse_error)?;
    if settings.version != VERSION {
        return Err("지원하지 않는 브라우저 설정 버전입니다. 원본을 보존합니다.".into());
    }
    if engine_by_id(&settings.search_engine).is_none() {
        return Err("브라우저 설정의 검색 엔진을 알 수 없습니다. 원본을 보존합니다.".into());
    }
    let custom_engines = validate_custom_engines(&settings.custom_engines)?;
    Ok(BrowserSettings {
        search_engine: settings.search_engine,
        custom_engines,
    })
}

struct SettingsObject;

impl<'de> Visitor<'de> for SettingsObject {
    type Value = Settings;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a browser settings object")
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        Settings::deserialize(MapAccessDeserializer::new(map))
    }
}

fn parse_error(error: serde_json::Error) -> String {
    format!(
        "브라우저 설정 형식이 손상되었습니다 ({}:{}). 원본을 보존합니다.",
        error.line(),
        error.column()
    )
}

fn settings_too_large() -> String {
    "브라우저 설정 파일이 16 KiB 상한을 넘습니다. 원본을 보존합니다.".into()
}

/// Atomically write the settings: temp file in the same directory, write,
/// sync, replace. On failure the previous file stays as it was.
pub fn save(profile: &Path, settings: &BrowserSettings) -> Result<(), String> {
    let lock = profile_settings_lock(profile);
    let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    save_unlocked(profile, settings)
}

fn save_unlocked(profile: &Path, settings: &BrowserSettings) -> Result<(), String> {
    if engine_by_id(&settings.search_engine).is_none() {
        return Err("알 수 없는 검색 엔진입니다.".into());
    }
    let custom_engines = validate_custom_engines(&settings.custom_engines)?;
    let bytes = serde_json::to_vec(&Settings {
        version: VERSION,
        search_engine: settings.search_engine.clone(),
        custom_engines,
    })
    .map_err(|_| "브라우저 설정을 직렬화하지 못했습니다.".to_string())?;
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(settings_too_large());
    }

    write_atomic(profile, SETTINGS_FILE, &bytes)
}

pub(crate) fn write_atomic(profile: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    let target = profile.join(name);
    let temporary = profile.join(format!("{name}.tmp-{}", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| format!("임시 브라우저 설정을 만들지 못했습니다: {error}"))?;
    let written = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    if let Err(error) = written.and_then(|_| replace_file(&temporary, &target)) {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "브라우저 설정을 저장하지 못했습니다. 이전 파일을 보존합니다: {error}"
        ));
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

    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if source[..source.len() - 1].contains(&0) || target[..target.len() - 1].contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "browser settings path contains NUL",
        ));
    }
    // MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH.
    if unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), 0x1 | 0x8) } == 0 {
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
    use std::path::PathBuf;

    struct TestProfile(PathBuf);

    impl TestProfile {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("naru-browser-settings-test-{}", Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestProfile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn engine(id: &str) -> BrowserSettings {
        BrowserSettings {
            search_engine: id.into(),
            custom_engines: Vec::new(),
        }
    }

    #[test]
    fn registry_lists_five_engines_with_default_first() {
        let ids: Vec<_> = engines().iter().map(|engine| engine.id).collect();
        assert_eq!(ids, ["duckduckgo", "google", "bing", "naver", "brave"]);
        assert_eq!(DEFAULT_ENGINE, ids[0]);
        assert_eq!(BrowserSettings::default().search_engine, "duckduckgo");
        for engine in engines() {
            assert!(engine.template.contains("{query}"));
            assert!(!engine.name.is_empty());
        }
        let json = serde_json::to_value(engines()[3]).unwrap();
        assert_eq!(json, serde_json::json!({"id": "naver", "name": "네이버"}));
    }

    #[test]
    fn urls_are_built_per_engine() {
        for (id, expected) in [
            ("duckduckgo", "https://duckduckgo.com/?q=rust%20book"),
            ("google", "https://www.google.com/search?q=rust%20book"),
            ("bing", "https://www.bing.com/search?q=rust%20book"),
            (
                "naver",
                "https://search.naver.com/search.naver?query=rust%20book",
            ),
            ("brave", "https://search.brave.com/search?q=rust%20book"),
        ] {
            assert_eq!(search_url(id, "  rust book ").unwrap(), expected, "{id}");
        }
    }

    #[test]
    fn korean_and_special_characters_are_percent_encoded() {
        assert_eq!(
            search_url("naver", "나루 브라우저").unwrap(),
            "https://search.naver.com/search.naver?query=%EB%82%98%EB%A3%A8%20%EB%B8%8C%EB%9D%BC%EC%9A%B0%EC%A0%80"
        );
        let url = search_url("google", "a&b=c#d+e/f?g%h\"i<j>").unwrap();
        assert_eq!(
            url,
            "https://www.google.com/search?q=a%26b%3Dc%23d%2Be%2Ff%3Fg%25h%22i%3Cj%3E"
        );
        assert!(search_url("bing", "😀")
            .unwrap()
            .ends_with("q=%F0%9F%98%80"));
    }

    #[test]
    fn bad_queries_and_engines_are_errors() {
        assert!(search_url("google", "").is_err());
        assert!(search_url("google", "   ").is_err());
        assert!(search_url("yahoo", "rust").is_err());
        // Fits as input but percent encoding pushes the URL past 8,192 bytes.
        assert!(search_url("duckduckgo", &"가".repeat(1000)).is_err());
        assert!(search_url("duckduckgo", &"a".repeat(9000)).is_err());
        // The longest ASCII query still fits.
        let fits = search_url("duckduckgo", &"a".repeat(8000)).unwrap();
        assert!(fits.len() <= 8192);
    }

    #[test]
    fn missing_file_gives_defaults_without_error() {
        let profile = TestProfile::new();
        assert_eq!(load(&profile.0), (BrowserSettings::default(), None));
    }

    #[test]
    fn save_and_load_round_trip_without_leftovers() {
        let profile = TestProfile::new();
        save(&profile.0, &engine("google")).unwrap();
        assert_eq!(load(&profile.0), (engine("google"), None));
        save(&profile.0, &engine("brave")).unwrap();
        assert_eq!(load(&profile.0), (engine("brave"), None));
        let bytes = fs::read(profile.0.join(SETTINGS_FILE)).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"version": 1, "search_engine": "brave"})
        );
        assert_eq!(fs::read_dir(&profile.0).unwrap().count(), 1);
    }

    #[test]
    fn malformed_unknown_and_oversized_files_stay_intact() {
        let profile = TestProfile::new();
        let path = profile.0.join(SETTINGS_FILE);
        let oversized = vec![b' '; MAX_SETTINGS_BYTES + 1];
        for original in [
            br#"["google"]"#.as_slice(),
            br#"{"version":1,"search_engine":"google","search_engine":"bing"}"#,
            br#"{"version":1,"search_engine":"google","extra":true}"#,
            br#"{"version":1}"#,
            br#"{"search_engine":"google"}"#,
            br#"{"version":"1","search_engine":"google"}"#,
            br#"{"version":1,"search_engine":null}"#,
            br#"{"version":2,"search_engine":"google"}"#,
            br#"{"version":1,"search_engine":"yahoo"}"#,
            br#"{"version":1,"search_engine":"Google"}"#,
            br#"{"version":1,"search_engine":"google"} {}"#,
            b"",
            &[0xff],
            oversized.as_slice(),
        ] {
            fs::write(&path, original).unwrap();
            let (settings, error) = load(&profile.0);
            assert_eq!(settings, BrowserSettings::default());
            assert!(error.is_some(), "{:?}", String::from_utf8_lossy(original));
            assert_eq!(fs::read(&path).unwrap(), original);
        }
        assert_eq!(fs::read_dir(&profile.0).unwrap().count(), 1);
    }

    #[test]
    fn directory_in_place_of_the_file_is_an_error() {
        let profile = TestProfile::new();
        let path = profile.0.join(SETTINGS_FILE);
        fs::create_dir(&path).unwrap();
        let (settings, error) = load(&profile.0);
        assert_eq!(settings, BrowserSettings::default());
        assert!(error.is_some());
        assert!(path.is_dir());
    }

    #[test]
    fn unknown_engine_keeps_the_previous_value_and_file() {
        let profile = TestProfile::new();
        let mut current = BrowserSettings::default();
        current.set_search_engine(&profile.0, "bing").unwrap();
        assert_eq!(current, engine("bing"));
        let original = fs::read(profile.0.join(SETTINGS_FILE)).unwrap();
        assert!(current.set_search_engine(&profile.0, "yahoo").is_err());
        assert!(current.set_search_engine(&profile.0, "").is_err());
        assert_eq!(current, engine("bing"));
        assert_eq!(fs::read(profile.0.join(SETTINGS_FILE)).unwrap(), original);
        assert!(save(&profile.0, &engine("yahoo")).is_err());
        assert_eq!(fs::read(profile.0.join(SETTINGS_FILE)).unwrap(), original);
    }

    #[test]
    fn failed_replacement_preserves_destination_temp_and_memory() {
        let profile = TestProfile::new();
        let path = profile.0.join(SETTINGS_FILE);
        fs::create_dir(&path).unwrap();
        let marker = path.join("marker");
        fs::write(&marker, b"original").unwrap();
        let mut current = BrowserSettings::default();
        assert!(current.set_search_engine(&profile.0, "google").is_err());
        assert_eq!(current, BrowserSettings::default());
        assert_eq!(fs::read(marker).unwrap(), b"original");
        assert_eq!(fs::read_dir(&profile.0).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn read_only_setting_survives_replacement_failure() {
        let profile = TestProfile::new();
        let path = profile.0.join(SETTINGS_FILE);
        save(&profile.0, &engine("google")).unwrap();
        let original = fs::read(&path).unwrap();
        let permissions = fs::metadata(&path).unwrap().permissions();
        let mut read_only = permissions.clone();
        read_only.set_readonly(true);
        fs::set_permissions(&path, read_only).unwrap();

        let mut current = engine("google");
        let result = current.set_search_engine(&profile.0, "brave");

        fs::set_permissions(&path, permissions).unwrap();
        assert!(result.is_err());
        assert_eq!(current, engine("google"));
        assert_eq!(fs::read(path).unwrap(), original);
        assert_eq!(fs::read_dir(&profile.0).unwrap().count(), 1);
    }

    #[test]
    fn custom_engines_and_bang_shortcuts_validate_persist_and_override() {
        let profile = TestProfile::new();
        let mut settings = BrowserSettings::default();
        let inserted = settings
            .upsert_custom_engine(
                &profile.0,
                CustomSearchEngine {
                    keyword: "!Crates".into(),
                    name: "Crates.io".into(),
                    url_template: "https://crates.io/search?q={query}".into(),
                },
            )
            .unwrap();
        assert_eq!(inserted.keyword, "crates");

        // Override built-in !g with custom search engine
        settings
            .upsert_custom_engine(
                &profile.0,
                CustomSearchEngine {
                    keyword: "g".into(),
                    name: "Custom G".into(),
                    url_template: "https://custom.example.org/q={query}".into(),
                },
            )
            .unwrap();

        let (reloaded, problem) = load(&profile.0);
        assert_eq!(problem, None);
        assert_eq!(reloaded.custom_engines.len(), 2);

        let custom_bang = resolve_bang_search("!g hello world", &reloaded.custom_engines).unwrap();
        assert_eq!(custom_bang.engine_name, "Custom G");
        assert_eq!(custom_bang.url, "https://custom.example.org/q=hello%20world");

        let builtin_yt = resolve_bang_search("!yt rust lang", &reloaded.custom_engines).unwrap();
        assert_eq!(builtin_yt.engine_name, "YouTube");
        assert_eq!(
            builtin_yt.url,
            "https://www.youtube.com/results?search_query=rust%20lang"
        );

        // Reject unsafe schemes, missing {query}, or private hosts
        assert!(validate_custom_engine(&CustomSearchEngine {
            keyword: "bad".into(),
            name: "Bad".into(),
            url_template: "http://127.0.0.1/search?q={query}".into(),
        })
        .is_err());
        assert!(validate_custom_engine(&CustomSearchEngine {
            keyword: "noq".into(),
            name: "NoQ".into(),
            url_template: "https://example.org/search".into(),
        })
        .is_err());
        assert!(validate_custom_engine(&CustomSearchEngine {
            keyword: "hostq".into(),
            name: "HostQ".into(),
            url_template: "https://{query}.example.org/search".into(),
        })
        .is_err());
        assert!(validate_custom_engine(&CustomSearchEngine {
            keyword: "dupq".into(),
            name: "DupQ".into(),
            url_template: "https://example.org/search?q={query}&x={query}".into(),
        })
        .is_err());
        assert!(resolve_bang_search("!!g rust", &settings.custom_engines).is_none());

        assert!(settings.delete_custom_engine(&profile.0, "g").unwrap());
        assert!(!settings.delete_custom_engine(&profile.0, "g").unwrap());
        let after_del = resolve_bang_search("!g hello", &settings.custom_engines).unwrap();
        assert_eq!(after_del.engine_name, "Google");

        // `?q={query}` without a trailing slash after domain is accepted; BiDi in name/query is rejected.
        let root_q = validate_custom_engine(&CustomSearchEngine {
            keyword: "rq".into(),
            name: "RootQuery".into(),
            url_template: "https://example.org?q={query}".into(),
        })
        .unwrap();
        assert_eq!(root_q.url_template, "https://example.org?q={query}");
        assert!(validate_custom_engine(&CustomSearchEngine {
            keyword: "bidi".into(),
            name: "Bad\u{202E}Name".into(),
            url_template: "https://example.org/search?q={query}".into(),
        })
        .is_err());

        // Recognized bang with BiDi/control query returns Some(Err) rather than falling back cleanly.
        assert!(matches!(
            try_resolve_bang_search("!yt hello\u{202E}world", &settings.custom_engines),
            Some(Err(_))
        ));
        // Long Korean template query (~300 chars, ~2700 encoded bytes > 2 KiB, <= 8 KiB) succeeds!
        let long_kr = "검색".repeat(150);
        let long_res = try_resolve_bang_search(&format!("!yt {long_kr}"), &settings.custom_engines)
            .expect("should recognize !yt")
            .expect("300-char Korean query fits 8 KiB template limit");
        assert!(long_res.url.len() <= 8192);

        // Twelve max-length Korean custom engines fit inside the 16 KiB MAX_SETTINGS_BYTES budget.
        let cap_profile = TestProfile::new();
        let mut max_settings = BrowserSettings::default();
        for i in 0..MAX_CUSTOM_ENGINES {
            let max_name = "가".repeat(MAX_CUSTOM_NAME_CHARS);
            let tpl = format!(
                "https://search{i}.example.org/{}?q={{query}}",
                "a".repeat(200)
            );
            max_settings
                .upsert_custom_engine(
                    &cap_profile.0,
                    CustomSearchEngine {
                        keyword: format!("kw_{i:02}_abcdefghijkl"),
                        name: max_name,
                        url_template: tpl,
                    },
                )
                .unwrap();
        }
        let (reloaded_cap, cap_err) = load(&cap_profile.0);
        assert_eq!(cap_err, None);
        assert_eq!(reloaded_cap.custom_engines.len(), MAX_CUSTOM_ENGINES);
    }

    #[test]
    fn phase7_builtin_bangs_catalog_and_concurrent_mutate_profile_settings() {
        let cat = builtin_bangs_catalog();
        assert_eq!(cat.len(), 13);
        let primaries: Vec<&str> = cat.iter().filter(|e| !e.is_alias).map(|e| e.keyword).collect();
        assert_eq!(primaries, ["g", "n", "ddg", "b", "br", "yt", "gh", "w"]);
        for entry in cat {
            let resolved = resolve_bang_search(&format!("!{} test query", entry.keyword), &[])
                .expect("every catalog keyword must resolve in try_resolve_bang_search");
            assert_eq!(resolved.engine_name, entry.name);
        }

        let profile = TestProfile::new();
        let dir = Arc::new(profile.0.clone());
        let mut handles = Vec::new();
        for i in 0..10 {
            let p = Arc::clone(&dir);
            handles.push(std::thread::spawn(move || {
                mutate_profile_settings(&p, |s| {
                    s.apply_upsert_custom_engine(CustomSearchEngine {
                        keyword: format!("k{i}"),
                        name: format!("Engine {i}"),
                        url_template: format!("https://example{i}.org/s?q={{query}}"),
                    })
                    .map(|_| ())
                })
                .unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let (final_settings, load_err) = load(&profile.0);
        assert_eq!(load_err, None);
        assert_eq!(final_settings.custom_engines.len(), 10);
    }
}
