//! Installed-browser bookmark discovery for the Bookmark Transfer page.
//!
//! Engine independent: it only looks at a fixed set of well-known Windows
//! folders and only when the user presses "find"/"import". Discovery lists
//! names and sizes and never reads file contents; `read` returns the raw bytes
//! of exactly one bookmark file and the page's own parser (bookmark-transfer.js)
//! does all parsing, including the Firefox mozLz4 decompression.
//!
//! Folders looked at (nothing else, no user-supplied paths, no registry):
//! - `%LOCALAPPDATA%/Google/Chrome/User Data/{Default,Profile N}/Bookmarks`
//! - `%LOCALAPPDATA%/Google/Chrome Beta/User Data/{Default,Profile N}/Bookmarks`
//! - `%LOCALAPPDATA%/Google/Chrome Dev/User Data/{Default,Profile N}/Bookmarks`
//! - `%LOCALAPPDATA%/Google/Chrome SxS/User Data/{Default,Profile N}/Bookmarks` (Canary)
//! - `%LOCALAPPDATA%/Chromium/User Data/{Default,Profile N}/Bookmarks`
//! - `%LOCALAPPDATA%/Microsoft/Edge/User Data/{Default,Profile N}/Bookmarks`
//! - `%APPDATA%/Mozilla/Firefox/Profiles/<dir>/bookmarkbackups/bookmarks-<date>[...].json[lz4]`
//!   (newest five per profile)
//!
//! Debug builds only: `NARU_TEST_BOOKMARK_ROOTS=<fixture>` replaces both known
//! folder roots with `<fixture>/Local` and `<fixture>/Roaming`. When it is set,
//! the real folders are never consulted, even if the fixture folders are absent.

use crate::agent_rt::browser::{
    hold_session_directories as hold, open_session_file as open_file,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    fs::Metadata,
    io::Read,
    path::{Path, PathBuf},
};

/// Same limit as `MAX_BYTES` in bookmark-transfer.js.
const MAX_BYTES: u64 = 5 * 1024 * 1024;
const MAX_REQUEST: usize = 2048;
const MAX_ID: usize = 400;
const MAX_SCAN_ENTRIES: usize = 300; // directory entries inspected per folder
const MAX_BACKUP_ENTRIES: usize = 500;
const MAX_PROFILES: usize = 24; // per browser
const MAX_BACKUPS: usize = 5; // per Firefox profile
const MAX_SOURCES: usize = 60;
const MAX_NAME: usize = 128;

const NOT_FOUND: &str = "선택한 북마크 파일을 찾을 수 없습니다. 삭제되었거나 바뀌었을 수 있습니다. 목록을 다시 불러오세요.";
const TOO_BIG: &str = "파일이 너무 큽니다. 5MB 이하의 북마크 파일만 읽습니다.";
const READ_FAILED: &str = "북마크 파일을 읽지 못했습니다. 브라우저가 파일을 사용 중일 수 있습니다. 잠시 후 다시 시도하세요.";
const BAD_REQUEST: &str = "잘못된 요청입니다.";
const BAD_ID: &str = "알 수 없는 북마크 위치입니다. 목록을 다시 불러오세요.";

/// The two known-folder roots. `None` means "not available": nothing is listed.
#[derive(Clone, Debug, Default)]
pub(crate) struct Roots {
    pub(crate) local: Option<PathBuf>,
    pub(crate) roaming: Option<PathBuf>,
}

#[cfg(any(debug_assertions, test))]
fn sandbox_roots(fixture: &std::ffi::OsStr) -> Roots {
    if fixture.is_empty() {
        return Roots::default();
    }
    let base = PathBuf::from(fixture);
    Roots {
        local: Some(base.join("Local")),
        roaming: Some(base.join("Roaming")),
    }
}

#[cfg(debug_assertions)]
pub(crate) fn roots() -> Roots {
    if let Some(fixture) = std::env::var_os("NARU_TEST_BOOKMARK_ROOTS") {
        return sandbox_roots(&fixture);
    }
    known_roots()
}

#[cfg(not(debug_assertions))]
pub(crate) fn roots() -> Roots {
    known_roots()
}

pub(crate) fn known_roots() -> Roots {
    let get = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    Roots {
        local: get("LOCALAPPDATA"),
        roaming: get("APPDATA"),
    }
}

/// Entry point: `{"op":"list"}` or `{"op":"read","id":"..."}`.
pub fn handle(body: &[u8]) -> Result<Value, String> {
    dispatch(&roots(), body)
}

fn dispatch(roots: &Roots, body: &[u8]) -> Result<Value, String> {
    if body.len() > MAX_REQUEST {
        return Err(BAD_REQUEST.into());
    }
    let value: Value = serde_json::from_slice(body).map_err(|_| BAD_REQUEST.to_string())?;
    let object = value.as_object().ok_or_else(|| BAD_REQUEST.to_string())?;
    match object.get("op").and_then(Value::as_str) {
        Some("list") if object.len() == 1 => Ok(list(roots)),
        Some("read") if object.len() == 2 => {
            let id = object
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| BAD_REQUEST.to_string())?;
            read(roots, id)
        }
        _ => Err(BAD_REQUEST.into()),
    }
}

// ---------------------------------------------------------------- listing

pub(crate) struct Source {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) kind: &'static str,
    bytes: u64,
}

impl Source {
    pub(crate) fn profile(&self) -> Option<(&str, String)> {
        match parse_id(&self.id)? {
            Target::Chromium(brand, profile) => Some((&self.id, format!("{} · {profile}", brand.title))),
            Target::Firefox(profile, _) => {
                let (id, _) = self.id.rsplit_once('/')?;
                Some((id, format!("Firefox · {profile}")))
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Listing {
    pub(crate) sources: Vec<Source>,
    pub(crate) truncated: bool,
}

impl Listing {
    fn push(&mut self, source: Source) -> bool {
        if self.sources.len() >= MAX_SOURCES {
            self.truncated = true;
            return false;
        }
        self.sources.push(source);
        true
    }
}

fn list(roots: &Roots) -> Value {
    let out = discover(roots);
    json!({
        "sources": out.sources.iter().map(|s| json!({
            "id": s.id, "label": s.label, "kind": s.kind, "bytes": s.bytes,
        })).collect::<Vec<_>>(),
        "truncated": out.truncated,
    })
}

pub(crate) fn discover(roots: &Roots) -> Listing {
    let mut out = Listing::default();
    if let Some(local) = &roots.local {
        for brand in &BRANDS {
            chromium_list(local, brand, &mut out);
        }
    }
    if let Some(roaming) = &roots.roaming {
        firefox_list(roaming, &mut out);
    }
    out
}

/// A Chromium-based browser. `rel` is its user-data folder under `%LOCALAPPDATA%`
/// (official Chromium `user_data_dir.md` paths for Windows).
pub(crate) struct Brand {
    pub(crate) key: &'static str,
    pub(crate) title: &'static str,
    rel: &'static [&'static str],
}

impl Brand {
    pub(crate) fn profiles_dir(&self, base: &Path) -> PathBuf {
        let mut profiles = base.to_path_buf();
        profiles.extend(self.rel);
        profiles
    }
}

pub(crate) const BRANDS: [Brand; 6] = [
    Brand {
        key: "chrome",
        title: "Chrome",
        rel: &["Google", "Chrome", "User Data"],
    },
    Brand {
        key: "edge",
        title: "Edge",
        rel: &["Microsoft", "Edge", "User Data"],
    },
    Brand {
        key: "chrome-beta",
        title: "Chrome Beta",
        rel: &["Google", "Chrome Beta", "User Data"],
    },
    Brand {
        key: "chrome-dev",
        title: "Chrome Dev",
        rel: &["Google", "Chrome Dev", "User Data"],
    },
    Brand {
        key: "chrome-canary",
        title: "Chrome Canary",
        rel: &["Google", "Chrome SxS", "User Data"],
    },
    Brand {
        key: "chromium",
        title: "Chromium",
        rel: &["Chromium", "User Data"],
    },
];

pub(crate) fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// `Default` or `Profile N` (N one to three digits), like PROFILE_DIR in the page.
pub(crate) fn chromium_profile(name: &str) -> bool {
    name == "Default"
        || name
            .strip_prefix("Profile ")
            .is_some_and(|n| (1..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
}

/// An ordinary folder name: no separators, reserved characters, control
/// characters, leading dot or trailing dot/space.
pub(crate) fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= MAX_NAME
        && !name.starts_with('.')
        && !name.ends_with(['.', ' '])
        && !name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
}

/// Names of real (non-link) child folders accepted by `accept`; bounded.
pub(crate) fn child_dirs(dir: &Path, accept: fn(&str) -> bool, truncated: &mut bool) -> Vec<String> {
    let mut names = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return names;
    };
    for (seen, entry) in entries.enumerate() {
        if seen >= MAX_SCAN_ENTRIES {
            *truncated = true;
            break;
        }
        let Ok(entry) = entry else { continue };
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !accept(&name) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_dir() || is_link(&meta) {
            continue;
        }
        if names.len() >= MAX_PROFILES {
            *truncated = true;
            break;
        }
        names.push(name);
    }
    names
}

/// Opens one bookmark file for metadata only; never reads its contents.
fn file_size(path: &Path) -> Option<u64> {
    let file = open_file(path).ok()?;
    let meta = file.metadata().ok()?;
    meta.is_file().then_some(meta.len())
}

fn chromium_list(local: &Path, brand: &Brand, out: &mut Listing) {
    let Ok(base) = local.canonicalize() else {
        return;
    };
    let user_data = brand.profiles_dir(&base);
    let mut names = {
        let Ok(_held) = hold(&base, &user_data) else {
            return;
        };
        child_dirs(&user_data, chromium_profile, &mut out.truncated)
    };
    // Default first, then Profile 1, 2, ... like findProfiles in the page.
    names.sort_by(|a, b| {
        (a != "Default", a.len(), a.as_str()).cmp(&(b != "Default", b.len(), b.as_str()))
    });
    for name in names {
        let dir = user_data.join(&name);
        let Ok(_held) = hold(&base, &dir) else {
            continue;
        };
        let Some(bytes) = file_size(&dir.join("Bookmarks")) else {
            continue;
        };
        let source = Source {
            id: format!("chromium/{}/{}", brand.key, name),
            label: chromium_label(brand.title, &name),
            kind: "chromium",
            bytes,
        };
        if !out.push(source) {
            return;
        }
    }
}

fn chromium_label(title: &str, profile: &str) -> String {
    format!("{title} 북마크 · {profile}")
}

fn firefox_label(profile: &str, date: (u16, u8, u8)) -> String {
    format!(
        "Firefox 북마크 백업 · {profile} · {:04}-{:02}-{:02}",
        date.0, date.1, date.2
    )
}

pub(crate) fn firefox_profiles_dir(base: &Path) -> PathBuf {
    base.join("Mozilla").join("Firefox").join("Profiles")
}

fn firefox_list(roaming: &Path, out: &mut Listing) {
    let Ok(base) = roaming.canonicalize() else {
        return;
    };
    let profiles = firefox_profiles_dir(&base);
    let mut names = {
        let Ok(_held) = hold(&base, &profiles) else {
            return;
        };
        child_dirs(&profiles, plain_name, &mut out.truncated)
    };
    names.sort();
    for name in names {
        let dir = profiles.join(&name).join("bookmarkbackups");
        let Ok(_held) = hold(&base, &dir) else {
            continue;
        };
        for (file, date) in newest_backups(&dir, &mut out.truncated) {
            let Some(bytes) = file_size(&dir.join(&file)) else {
                continue;
            };
            let source = Source {
                id: format!("firefox/{name}/{file}"),
                label: firefox_label(&name, date),
                kind: "firefox",
                bytes,
            };
            if !out.push(source) {
                return;
            }
        }
    }
}

/// Regular, strictly named backup files of `dir`, newest first, at most five.
/// Only names and file types are looked at.
fn newest_backups(dir: &Path, truncated: &mut bool) -> Vec<(String, (u16, u8, u8))> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for (seen, entry) in entries.enumerate() {
        if seen >= MAX_BACKUP_ENTRIES {
            *truncated = true;
            break;
        }
        let Ok(entry) = entry else { continue };
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(date) = backup_date(&name) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_file() && !is_link(&meta) {
            found.push((name, date));
        }
    }
    let count = |name: &str| {
        let first = name.get(20..)?.strip_prefix('_')?.split(['_', '.']).next()?;
        if first.len() > 9 || !first.bytes().all(|b| b.is_ascii_digit()) { return None }
        first.parse::<u32>().ok()
    };
    found.sort_by(|a, b| (b.1, count(&b.0), &b.0).cmp(&(a.1, count(&a.0), &a.0)));
    found.truncate(MAX_BACKUPS);
    found
}

/// `bookmarks-YYYY-MM-DD.json|jsonlz4` or Firefox's
/// `bookmarks-YYYY-MM-DD_<count>_<hash>.json|jsonlz4`; the date must exist.
fn backup_date(name: &str) -> Option<(u16, u8, u8)> {
    let folded = name.to_ascii_lowercase();
    let stem = folded.strip_prefix("bookmarks-")?;
    let stem = stem
        .strip_suffix(".jsonlz4")
        .or_else(|| stem.strip_suffix(".json"))?;
    let date = stem.as_bytes().get(..10)?;
    let digits = |s: &[u8]| s.iter().all(u8::is_ascii_digit);
    if !(digits(&date[0..4]) && date[4] == b'-' && digits(&date[5..7]) && date[7] == b'-' && digits(&date[8..10])) {
        return None;
    }
    let num = |s: &[u8]| s.iter().fold(0u32, |n, b| n * 10 + u32::from(b - b'0'));
    let (year, month, day) = (num(&date[0..4]), num(&date[5..7]), num(&date[8..10]));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let last = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 28 + u32::from(leap),
        _ => return None,
    };
    if year < 1990 || day == 0 || day > last {
        return None;
    }
    let rest = &stem[10..];
    if !rest.is_empty() {
        let token = rest.strip_prefix('_')?;
        let valid_hash = |text: &str| {
            (1..=64).contains(&text.len())
                && text.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'_' | b'=' | b'-'))
        };
        let count_hash = token.split_once('_').is_some_and(|(count, hash)| {
            (1..=9).contains(&count.len()) && count.bytes().all(|b| b.is_ascii_digit()) && valid_hash(hash)
        });
        if !valid_hash(token) && !count_hash {
            return None;
        }
    }
    Some((year as u16, month as u8, day as u8))
}

// ---------------------------------------------------------------- reading

enum Target<'a> {
    Chromium(&'static Brand, &'a str),
    Firefox(&'a str, &'a str),
}

fn parse_id(id: &str) -> Option<Target<'_>> {
    if id.len() > MAX_ID {
        return None;
    }
    let mut parts = id.split('/');
    let target = match parts.next()? {
        "chromium" => {
            let key = parts.next()?;
            let profile = parts.next()?;
            let brand = BRANDS.iter().find(|b| b.key == key)?;
            chromium_profile(profile).then_some(())?;
            Target::Chromium(brand, profile)
        }
        "firefox" => {
            let profile = parts.next()?;
            let file = parts.next()?;
            (plain_name(profile) && backup_date(file).is_some()).then_some(())?;
            Target::Firefox(profile, file)
        }
        _ => return None,
    };
    parts.next().is_none().then_some(target)
}

pub(crate) fn read(roots: &Roots, id: &str) -> Result<Value, String> {
    let target = parse_id(id).ok_or_else(|| BAD_ID.to_string())?;
    let (kind, label, bytes) = match target {
        Target::Chromium(brand, profile) => {
            let base = canonical(roots.local.as_deref())?;
            let mut dir = base.clone();
            brand.rel.iter().for_each(|part| dir.push(part));
            dir.push(profile);
            let bytes = read_held(&base, &dir, "Bookmarks", false)?;
            ("chromium", chromium_label(brand.title, profile), bytes)
        }
        Target::Firefox(profile, file) => {
            let base = canonical(roots.roaming.as_deref())?;
            let dir = firefox_profiles_dir(&base)
                .join(profile)
                .join("bookmarkbackups");
            let bytes = read_held(&base, &dir, file, true)?;
            let date = backup_date(file).ok_or_else(|| BAD_ID.to_string())?;
            ("firefox", firefox_label(profile, date), bytes)
        }
    };
    Ok(json!({ "kind": kind, "label": label, "base64": STANDARD.encode(bytes) }))
}

fn canonical(root: Option<&Path>) -> Result<PathBuf, String> {
    root.and_then(|r| r.canonicalize().ok())
        .ok_or_else(|| NOT_FOUND.to_string())
}

/// Reads `dir/file` while every folder from `base` down to `dir` is held
/// (no rename, removal or link swap). With `newest_only` the file must still be
/// one of the newest backups, i.e. one that listing would have offered.
fn read_held(base: &Path, dir: &Path, file: &str, newest_only: bool) -> Result<Vec<u8>, String> {
    let _held = hold(base, dir).map_err(|_| NOT_FOUND.to_string())?;
    if newest_only {
        let mut ignored = false;
        if !newest_backups(dir, &mut ignored).iter().any(|(n, _)| n == file) {
            return Err(NOT_FOUND.into());
        }
    }
    let mut handle = open_file(&dir.join(file)).map_err(|_| NOT_FOUND.to_string())?;
    let meta = handle.metadata().map_err(|_| READ_FAILED.to_string())?;
    if !meta.is_file() {
        return Err(NOT_FOUND.into());
    }
    if meta.len() > MAX_BYTES {
        return Err(TOO_BIG.into());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    (&mut handle)
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| READ_FAILED.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(TOO_BIG.into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;
    use std::fs;

    struct Fixture {
        _dir: TestDir,
        roots: Roots,
        local: PathBuf,
        roaming: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = TestDir::new();
        let local = dir.path().join("Local");
        let roaming = dir.path().join("Roaming");
        fs::create_dir_all(&local).unwrap();
        fs::create_dir_all(&roaming).unwrap();
        Fixture {
            roots: Roots {
                local: Some(local.clone()),
                roaming: Some(roaming.clone()),
            },
            _dir: dir,
            local,
            roaming,
        }
    }

    fn chrome_dir(f: &Fixture, profile: &str) -> PathBuf {
        let dir = f.local.join("Google/Chrome/User Data").join(profile);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn backups_dir(f: &Fixture, profile: &str) -> PathBuf {
        let dir = f
            .roaming
            .join("Mozilla/Firefox/Profiles")
            .join(profile)
            .join("bookmarkbackups");
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ids(value: &Value) -> Vec<String> {
        value["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn absent_folders_list_empty() {
        let f = fixture();
        let value = list(&f.roots);
        assert_eq!(value, json!({"sources": [], "truncated": false}));
        assert_eq!(list(&Roots::default()), value);
    }

    #[test]
    fn sandbox_roots_replace_both_and_never_fall_back() {
        let roots = sandbox_roots(std::ffi::OsStr::new("X:/fixture"));
        assert_eq!(roots.local, Some(PathBuf::from("X:/fixture").join("Local")));
        assert_eq!(roots.roaming, Some(PathBuf::from("X:/fixture").join("Roaming")));
        // Absent fixture directories simply list nothing.
        assert_eq!(list(&roots), json!({"sources": [], "truncated": false}));
        let empty = sandbox_roots(std::ffi::OsStr::new(""));
        assert!(empty.local.is_none() && empty.roaming.is_none());
    }

    #[test]
    fn chromium_profiles_listed_in_order_with_sizes_without_parsing() {
        let f = fixture();
        fs::write(chrome_dir(&f, "Profile 10").join("Bookmarks"), b"not json at all").unwrap();
        let sample = b"\x00\xff garbage";
        fs::write(chrome_dir(&f, "Default").join("Bookmarks"), sample).unwrap();
        fs::write(chrome_dir(&f, "Profile 2").join("Bookmarks"), b"{}").unwrap();
        fs::write(chrome_dir(&f, "Profile x").join("Bookmarks"), b"{}").unwrap();
        fs::write(chrome_dir(&f, "Guest Profile").join("Bookmarks"), b"{}").unwrap();
        fs::write(chrome_dir(&f, "Profile 3").join("Login Data"), b"secret").unwrap();
        fs::create_dir_all(chrome_dir(&f, "Profile 4").join("Bookmarks")).unwrap(); // a folder
        let edge = f.local.join("Microsoft/Edge/User Data/Default");
        fs::create_dir_all(&edge).unwrap();
        fs::write(edge.join("Bookmarks"), b"12345").unwrap();

        let value = list(&f.roots);
        assert_eq!(
            ids(&value),
            [
                "chromium/chrome/Default",
                "chromium/chrome/Profile 2",
                "chromium/chrome/Profile 10",
                "chromium/edge/Default",
            ]
        );
        let first = &value["sources"][0];
        assert_eq!(first["kind"], "chromium");
        assert_eq!(first["bytes"], sample.len());
        assert_eq!(value["sources"][3]["bytes"], 5);
        assert_eq!(value["truncated"], false);
        // Metadata only: no absolute path anywhere in the answer.
        let text = value.to_string();
        assert!(!text.contains("User Data") && !text.contains("Local") && !text.contains('\\'));
    }

    #[test]
    fn firefox_backup_names_match_the_folder_picker() {
        for file in ["BOOKMARKS-2024-02-29.JSON", "bookmarks-2024-02-29_42.json",
            "bookmarks-2024-02-29_42_-a+b==.jsonlz4", "bookmarks-2024-02-29_hash=.json"] {
            assert_eq!(backup_date(file), Some((2024, 2, 29)));
        }
    }

    #[test]
    fn firefox_dated_files_newest_five_strict_names() {
        let f = fixture();
        let dir = backups_dir(&f, "abc123.default-release");
        for name in [
            "bookmarks-2026-11-01.json",
            "bookmarks-2026-11-02_5_AbC-_x9.jsonlz4",
            "bookmarks-2026-11-03.jsonlz4",
            "bookmarks-2026-11-04.json",
            "bookmarks-2026-11-05.json",
            "bookmarks-2026-11-06.jsonlz4",
            "bookmarks-2024-02-29.json",
            // strictly rejected names
            "bookmarks-2026-13-01.json",
            "bookmarks-2026-02-30.json",
            "bookmarks-2025-02-29.json",
            "bookmarks-2026-1-1.json",
            "bookmarks-latest.json",
            "bookmarks-2026-11-07.json.bak",
            "bookmarks-2026-11-07_.json",
            "bookmarks-2026-11-07_x~hash.json",
            "bookmarks-2026-11-07_3_#hash.json",
            "bookmarks-2026-11-07 copy.json",
            "BookmarksX-2026-11-07.json",
            "places.sqlite",
        ] {
            fs::write(dir.join(name), b"x").unwrap();
        }
        fs::create_dir_all(dir.join("bookmarks-2026-12-01.json")).unwrap(); // not a file
        let value = list(&f.roots);
        let p = "firefox/abc123.default-release/";
        assert_eq!(
            ids(&value),
            [
                format!("{p}bookmarks-2026-11-06.jsonlz4"),
                format!("{p}bookmarks-2026-11-05.json"),
                format!("{p}bookmarks-2026-11-04.json"),
                format!("{p}bookmarks-2026-11-03.jsonlz4"),
                format!("{p}bookmarks-2026-11-02_5_AbC-_x9.jsonlz4"),
            ]
        );
        assert_eq!(value["sources"][0]["kind"], "firefox");
        assert!(value["sources"][0]["label"].as_str().unwrap().contains("2026-11-06"));
        // Same-day files: later name first.
        assert!(backup_date("bookmarks-2026-11-06.json").is_some());
        assert_eq!(backup_date("bookmarks-2024-02-29.json"), Some((2024, 2, 29)));
        assert_eq!(backup_date("bookmarks-2025-02-29.json"), None);
    }

    #[test]
    fn unicode_profile_and_exact_bytes_roundtrip() {
        let f = fixture();
        let dir = backups_dir(&f, "프로필.기본값 ☆");
        let bytes: Vec<u8> = (0..=255u8).chain([0, 0, 255]).collect();
        fs::write(dir.join("bookmarks-2026-11-20_7_Hash-_.jsonlz4"), &bytes).unwrap();
        let chrome: Vec<u8> = "\u{feff}{\"roots\":{\"한글\":1}}\r\n".into();
        fs::write(chrome_dir(&f, "Default").join("Bookmarks"), &chrome).unwrap();

        let value = list(&f.roots);
        let all = ids(&value);
        assert_eq!(all.len(), 2);
        for id in all {
            let got = read(&f.roots, &id).unwrap();
            let decoded = STANDARD.decode(got["base64"].as_str().unwrap()).unwrap();
            if id.starts_with("firefox/") {
                assert_eq!(got["kind"], "firefox");
                assert_eq!(decoded, bytes);
                assert!(got["label"].as_str().unwrap().contains("프로필.기본값 ☆"));
            } else {
                assert_eq!(got["kind"], "chromium");
                assert_eq!(decoded, chrome);
            }
        }
    }

    #[test]
    fn invalid_ids_are_rejected() {
        let f = fixture();
        fs::write(chrome_dir(&f, "Default").join("Bookmarks"), b"{}").unwrap();
        fs::write(f.local.join("Google/Chrome/User Data/Local State"), b"{}").unwrap();
        let dir = backups_dir(&f, "p1");
        fs::write(dir.join("bookmarks-2026-11-01.json"), b"{}").unwrap();
        for id in [
            "",
            "chromium",
            "chromium/chrome",
            "chromium/chrome/Default/",
            "chromium/chrome/Default/Bookmarks",
            "chromium/chrome/../Default",
            "chromium/chrome/Local State",
            "chromium/chrome/Profile x",
            "chromium/opera/Default",
            "chromium\\chrome\\Default",
            "firefox/p1",
            "firefox/../bookmarks-2026-11-01.json",
            "firefox/./bookmarks-2026-11-01.json",
            "firefox/p1/../bookmarks-2026-11-01.json",
            "firefox/p1/places.sqlite",
            "firefox/p1/bookmarks-2026-13-01.json",
            "firefox/p1/bookmarks-2026-11-01.json/",
            "firefox/p:1/bookmarks-2026-11-01.json",
            "C:/Windows/win.ini",
            "/etc/passwd",
        ] {
            assert!(read(&f.roots, id).is_err(), "accepted {id:?}");
        }
        assert!(read(&f.roots, &"a".repeat(MAX_ID + 1)).is_err());
        // Well-formed but absent targets are "not found", not a panic.
        assert_eq!(read(&f.roots, "chromium/edge/Default").unwrap_err(), NOT_FOUND);
        assert_eq!(read(&f.roots, "firefox/p2/bookmarks-2026-11-01.json").unwrap_err(), NOT_FOUND);
        assert!(read(&f.roots, "chromium/chrome/Default").is_ok());
        assert!(read(&f.roots, "firefox/p1/bookmarks-2026-11-01.json").is_ok());
    }

    #[test]
    fn firefox_backup_outside_newest_five_is_not_readable() {
        let f = fixture();
        let dir = backups_dir(&f, "p1");
        for day in 1..=6 {
            fs::write(dir.join(format!("bookmarks-2026-11-0{day}.json")), b"{}").unwrap();
        }
        assert_eq!(ids(&list(&f.roots)).len(), 5);
        assert_eq!(
            read(&f.roots, "firefox/p1/bookmarks-2026-11-01.json").unwrap_err(),
            NOT_FOUND
        );
        assert!(read(&f.roots, "firefox/p1/bookmarks-2026-11-02.json").is_ok());
    }

    #[test]
    fn oversize_file_is_rejected_with_message() {
        let f = fixture();
        let big = vec![b'a'; MAX_BYTES as usize + 1];
        let path = chrome_dir(&f, "Default").join("Bookmarks");
        fs::write(&path, &big).unwrap();
        assert_eq!(read(&f.roots, "chromium/chrome/Default").unwrap_err(), TOO_BIG);
        fs::write(&path, &big[..MAX_BYTES as usize]).unwrap();
        let got = read(&f.roots, "chromium/chrome/Default").unwrap();
        assert_eq!(STANDARD.decode(got["base64"].as_str().unwrap()).unwrap().len(), MAX_BYTES as usize);
    }

    #[test]
    fn profile_and_source_caps_set_truncated() {
        let f = fixture();
        for n in 1..=(MAX_PROFILES + 3) {
            fs::write(chrome_dir(&f, &format!("Profile {n}")).join("Bookmarks"), b"{}").unwrap();
        }
        let value = list(&f.roots);
        assert_eq!(value["truncated"], true);
        assert!(ids(&value).len() <= MAX_PROFILES);
    }

    #[test]
    fn dispatch_is_strict() {
        let f = fixture();
        let ok = dispatch(&f.roots, br#"{"op":"list"}"#).unwrap();
        assert_eq!(ok, json!({"sources": [], "truncated": false}));
        for body in [
            &b""[..],
            b"[]",
            b"null",
            b"{}",
            b"not json",
            br#"{"op":"List"}"#,
            br#"{"op":"list","id":"x"}"#,
            br#"{"op":"list","extra":1}"#,
            br#"{"op":"read"}"#,
            br#"{"op":"read","id":7}"#,
            br#"{"op":"read","id":"chromium/chrome/Default","path":"C:/x"}"#,
            br#"{"op":"read","path":"C:/Users/x/Bookmarks"}"#,
            br#"{"op":"scan"}"#,
            br#"{"op":["list"]}"#,
        ] {
            assert!(dispatch(&f.roots, body).is_err(), "accepted {:?}", String::from_utf8_lossy(body));
        }
        assert!(dispatch(&f.roots, &vec![b' '; MAX_REQUEST + 1]).is_err());
        assert_eq!(
            dispatch(&f.roots, br#"{"op":"read","id":"chromium/chrome/Default"}"#).unwrap_err(),
            NOT_FOUND
        );
    }

    #[test]
    fn channel_profiles_stay_separate_and_read_their_own_file() {
        let f = fixture();
        let put = |rel: &str, body: &[u8]| {
            let dir = f.local.join(rel);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("Bookmarks"), body).unwrap();
        };
        // Same "Profile 1" name under every channel; each must keep its own source.
        put("Google/Chrome/User Data/Profile 1", b"stable-p1");
        put("Google/Chrome Beta/User Data/Default", b"beta-default");
        put("Google/Chrome Beta/User Data/Profile 1", b"beta-p1");
        put("Google/Chrome Dev/User Data/Profile 1", b"dev-p1");
        put("Google/Chrome SxS/User Data/Profile 1", b"canary-p1");
        put("Chromium/User Data/Profile 1", b"chromium-p1");

        let value = list(&f.roots);
        assert_eq!(
            ids(&value),
            [
                "chromium/chrome/Profile 1",
                "chromium/chrome-beta/Default",
                "chromium/chrome-beta/Profile 1",
                "chromium/chrome-dev/Profile 1",
                "chromium/chrome-canary/Profile 1",
                "chromium/chromium/Profile 1",
            ]
        );
        let labels: Vec<&str> = value["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["label"].as_str().unwrap())
            .collect();
        assert_eq!(
            labels,
            [
                "Chrome 북마크 · Profile 1",
                "Chrome Beta 북마크 · Default",
                "Chrome Beta 북마크 · Profile 1",
                "Chrome Dev 북마크 · Profile 1",
                "Chrome Canary 북마크 · Profile 1",
                "Chromium 북마크 · Profile 1",
            ]
        );
        for (id, body) in [
            ("chromium/chrome-beta/Profile 1", &b"beta-p1"[..]),
            ("chromium/chrome-dev/Profile 1", &b"dev-p1"[..]),
            ("chromium/chrome-canary/Profile 1", &b"canary-p1"[..]),
            ("chromium/chromium/Profile 1", &b"chromium-p1"[..]),
        ] {
            let got = read(&f.roots, id).unwrap();
            assert_eq!(got["kind"], "chromium");
            assert_eq!(STANDARD.decode(got["base64"].as_str().unwrap()).unwrap(), body, "{id}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn links_are_never_followed() {
        use std::os::windows::fs::{symlink_dir, symlink_file};
        let f = fixture();
        let outside = f.local.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("Bookmarks"), b"{\"roots\":{}}").unwrap();

        // Profile folder that is a link.
        let user_data = f.local.join("Google/Chrome/User Data");
        fs::create_dir_all(&user_data).unwrap();
        // Bookmarks file that is a link.
        let linked = chrome_dir(&f, "Profile 2");
        // Creating links may need privileges; skip quietly when unavailable.
        if symlink_dir(&outside, user_data.join("Default")).is_err()
            || symlink_file(outside.join("Bookmarks"), linked.join("Bookmarks")).is_err()
        {
            return;
        }
        assert!(ids(&list(&f.roots)).is_empty());
        assert!(read(&f.roots, "chromium/chrome/Default").is_err());
        assert!(read(&f.roots, "chromium/chrome/Profile 2").is_err());

        // A linked backup file is neither listed nor readable.
        let dir = backups_dir(&f, "p1");
        if symlink_file(outside.join("Bookmarks"), dir.join("bookmarks-2026-11-01.json")).is_err() {
            return;
        }
        assert!(ids(&list(&f.roots)).is_empty());
        assert!(read(&f.roots, "firefox/p1/bookmarks-2026-11-01.json").is_err());
    }
}
