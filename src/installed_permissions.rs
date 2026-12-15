//! Local Windows Chromium `Preferences` site-permission importer and
//! non-bypassing (`v20` App-Bound Encryption safe-skip) encrypted-store counter.
//!
//! Security guarantees (`POL-V140-5.4` / `SPEC-V140-M3-BROWSER-IMPORT`):
//! - Zero `serde_json::Value` full-tree loading: streams `Preferences` through
//!   `DepthBoundedReader` (`<= 16 MiB`, nesting depth `<= 64`) and serde `Visitor`s,
//!   discarding `account_info`, `sync`, `signin`, `extensions`, and all non-whitelisted keys.
//! - Whitelist limited strictly to 5 non-secret site permissions
//!   (`notifications`, `media_stream_camera`, `media_stream_mic`, `geolocation`, `clipboard`).
//! - Never bypasses or decrypts Chrome/Edge `v20` App-Bound Encryption (`IElevator`,
//!   `elevation_service`, `Local State`, `os_crypt` decryption). Inspects only existing SQLite
//!   tables using D-5 read-only 4-layer hardening + `PrivateSnapshot` (`NTFS PROTECTED_DACL`).

use crate::{
    agent_rt::browser::{hold_session_directories as hold, open_session_file as open_file},
    browser_site_perms::{normalize_web_origin, BrowserPermissionKind, SitePermissionDecision},
    installed_bookmarks::{child_dirs, chromium_profile, is_link, Roots, BRANDS},
    installed_history::{
        self,
        sqlite::{count_encrypted_blobs, EncryptedStoreKind},
        verify_regular_single_link_handle, PrivateSnapshot, BAD_ID, MAX_SNAPSHOT_BYTES, NOT_FOUND,
        READ_FAILED,
    },
};
use serde::{
    de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor},
    Deserialize, Serialize,
};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fmt, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Mutex,
};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
use url::Url;

pub const MAX_PREFERENCES_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_IMPORT_PERMISSION_RULES: usize = 1024;
pub const ENCRYPTED_SKIP_POLICY_NOTICE: &str =
    "보안상 암호화된 항목은 원본 브라우저의 공식 내보내기 기능을 이용해 주세요.";

static PREVIEW: Mutex<()> = Mutex::new(());

const MAX_ID: usize = 550;
const MAX_PATTERN_BYTES: usize = 4096;
const MAX_EXPIRATION_STR_BYTES: usize = 32;
const SCAN_DB: &str = "scan.sqlite";
const SCAN_WAL: &str = "scan.sqlite-wal";
const SCAN_SHM: &str = "scan.sqlite-shm";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PermissionParseStats {
    pub skipped_invalid_origin: usize,
    pub skipped_unsupported_setting: usize,
    pub skipped_non_whitelisted_types: usize,
    pub skipped_scoped_or_expired: usize,
    pub skipped_over_limit: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct EncryptedSkipSummary {
    pub v20_count: usize,
    pub other_encrypted_count: usize,
    pub total_skipped: usize,
    pub locked_stores: usize,
    pub notice: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ImportedPermissionRule {
    pub origin: String,
    pub permission: BrowserPermissionKind,
    pub decision: SitePermissionDecision,
    pub already_exists: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PermissionsPreview {
    pub rules: Vec<ImportedPermissionRule>,
    pub stats: PermissionParseStats,
    pub truncated: bool,
    pub encrypted_skipped: EncryptedSkipSummary,
}

pub(crate) struct PermissionSource {
    pub(crate) id: String,
    pub(crate) label: String,
}

pub(crate) fn is_whitelisted_import_permission(permission: BrowserPermissionKind) -> bool {
    matches!(
        permission,
        BrowserPermissionKind::Notifications
            | BrowserPermissionKind::Camera
            | BrowserPermissionKind::Microphone
            | BrowserPermissionKind::Geolocation
            | BrowserPermissionKind::Clipboard
    )
}

fn map_chromium_exception_key(key: &str) -> Option<BrowserPermissionKind> {
    match key {
        "notifications" => Some(BrowserPermissionKind::Notifications),
        "media_stream_camera" => Some(BrowserPermissionKind::Camera),
        "media_stream_mic" => Some(BrowserPermissionKind::Microphone),
        "geolocation" => Some(BrowserPermissionKind::Geolocation),
        "clipboard" => Some(BrowserPermissionKind::Clipboard),
        _ => None,
    }
}

pub(crate) fn discover(roots: &Roots) -> (Vec<PermissionSource>, bool) {
    let mut sources = Vec::new();
    let mut truncated = false;
    let Ok(local) = installed_history::canonical(roots.local.as_deref()) else {
        return (sources, truncated);
    };
    for brand in &BRANDS {
        let profiles = brand.profiles_dir(&local);
        let Ok(_held_root) = hold(&local, &profiles) else {
            continue;
        };
        let mut names = child_dirs(&profiles, chromium_profile, &mut truncated);
        names.sort_by(|a, b| {
            (a != "Default", a.len(), a.as_str()).cmp(&(b != "Default", b.len(), b.as_str()))
        });
        for profile in names {
            let dir = profiles.join(&profile);
            if has_permission_or_encrypted_store(&local, &dir) {
                sources.push(PermissionSource {
                    id: format!("chromium/{}/{profile}", brand.key),
                    label: format!("{} · {profile}", brand.title),
                });
            }
        }
    }
    (sources, truncated)
}

fn has_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && !is_link(&meta))
}

fn has_permission_or_encrypted_store(base: &Path, dir: &Path) -> bool {
    let Ok(_held) = hold(base, dir) else {
        return false;
    };
    if has_regular_file(&dir.join("Preferences"))
        || has_regular_file(&dir.join("Login Data"))
        || has_regular_file(&dir.join("Web Data"))
        || has_regular_file(&dir.join("Cookies"))
    {
        return true;
    }
    let network = dir.join("Network");
    if fs::symlink_metadata(&network).is_ok_and(|meta| meta.is_dir() && !is_link(&meta)) {
        if let Ok(_held_net) = hold(dir, &network) {
            if has_regular_file(&network.join("Cookies")) {
                return true;
            }
        }
    }
    false
}

pub(crate) fn read_preview(roots: &Roots, profile_id: &str) -> Result<PermissionsPreview, &'static str> {
    let _preview = PREVIEW.lock().unwrap_or_else(|e| e.into_inner());
    read_preview_at(roots, profile_id)
}

pub(crate) fn read_preferences_only(
    roots: &Roots,
    profile_id: &str,
) -> Result<Vec<ImportedPermissionRule>, &'static str> {
    let (base, dir) = resolve_chromium_profile_dir(roots, profile_id)?;
    let _held = hold(&base, &dir).map_err(|_| NOT_FOUND)?;
    if !has_permission_or_encrypted_store(&base, &dir) {
        return Err(NOT_FOUND);
    }
    let parsed = read_preferences_file(&dir.join("Preferences"))?;
    Ok(parsed
        .rules
        .into_iter()
        .map(|((origin, permission), decision)| ImportedPermissionRule {
            origin,
            permission,
            decision,
            already_exists: false,
        })
        .collect())
}

fn resolve_chromium_profile_dir(roots: &Roots, id: &str) -> Result<(PathBuf, PathBuf), &'static str> {
    if id.len() > MAX_ID {
        return Err(BAD_ID);
    }
    let mut parts = id.split('/');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("chromium"), Some(key), Some(profile), None) if chromium_profile(profile) => {
            let brand = BRANDS.iter().find(|brand| brand.key == key).ok_or(BAD_ID)?;
            let base = installed_history::canonical(roots.local.as_deref())?;
            let dir = brand.profiles_dir(&base).join(profile);
            Ok((base, dir))
        }
        _ => Err(BAD_ID),
    }
}

fn read_preferences_file(pref_path: &Path) -> Result<ParsedPreferences, &'static str> {
    match fs::symlink_metadata(pref_path) {
        Ok(meta) if meta.is_file() && !is_link(&meta) => {
            let file = open_file(pref_path).map_err(|_| READ_FAILED)?;
            verify_regular_single_link_handle(&file)?;
            let file_len = file.metadata().map_err(|_| READ_FAILED)?.len();
            if file_len > MAX_PREFERENCES_BYTES {
                return Err(READ_FAILED);
            }
            parse_preferences_reader(file)
        }
        Ok(_) => Err(READ_FAILED),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(ParsedPreferences::default()),
        Err(_) => Err(READ_FAILED),
    }
}

fn read_preview_at(roots: &Roots, profile_id: &str) -> Result<PermissionsPreview, &'static str> {
    let (base, dir) = resolve_chromium_profile_dir(roots, profile_id)?;
    let _held = hold(&base, &dir).map_err(|_| NOT_FOUND)?;
    if !has_permission_or_encrypted_store(&base, &dir) {
        return Err(NOT_FOUND);
    }

    let parsed = read_preferences_file(&dir.join("Preferences"))?;

    let mut encrypted_skipped = EncryptedSkipSummary::default();
    inspect_encrypted_stores(&base, &dir, &mut encrypted_skipped);
    encrypted_skipped.total_skipped = encrypted_skipped
        .v20_count
        .saturating_add(encrypted_skipped.other_encrypted_count);
    encrypted_skipped.notice =
        (encrypted_skipped.total_skipped > 0 || encrypted_skipped.locked_stores > 0)
            .then_some(ENCRYPTED_SKIP_POLICY_NOTICE);

    let rules = parsed
        .rules
        .into_iter()
        .map(|((origin, permission), decision)| ImportedPermissionRule {
            origin,
            permission,
            decision,
            already_exists: false,
        })
        .collect();

    Ok(PermissionsPreview {
        rules,
        stats: parsed.stats,
        truncated: parsed.truncated,
        encrypted_skipped,
    })
}

fn inspect_encrypted_stores(base: &Path, dir: &Path, summary: &mut EncryptedSkipSummary) {
    let Ok(_held_profile) = hold(base, dir) else {
        summary.locked_stores = summary.locked_stores.saturating_add(1);
        return;
    };

    inspect_one_store(&dir.join("Login Data"), EncryptedStoreKind::Logins, summary);

    let network_dir = dir.join("Network");
    match fs::symlink_metadata(&network_dir) {
        Ok(meta) if meta.is_dir() && !is_link(&meta) => {
            if let Ok(_held_network) = hold(dir, &network_dir) {
                let net_cookies = network_dir.join("Cookies");
                match fs::symlink_metadata(&net_cookies) {
                    Ok(_) => inspect_one_store(&net_cookies, EncryptedStoreKind::Cookies, summary),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        inspect_one_store(&dir.join("Cookies"), EncryptedStoreKind::Cookies, summary);
                    }
                    Err(_) => summary.locked_stores = summary.locked_stores.saturating_add(1),
                }
            } else {
                summary.locked_stores = summary.locked_stores.saturating_add(1);
            }
        }
        Ok(_) => {
            summary.locked_stores = summary.locked_stores.saturating_add(1);
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            inspect_one_store(&dir.join("Cookies"), EncryptedStoreKind::Cookies, summary);
        }
        Err(_) => {
            summary.locked_stores = summary.locked_stores.saturating_add(1);
        }
    }

    inspect_one_store(&dir.join("Web Data"), EncryptedStoreKind::CreditCards, summary);
}

fn companion_path(base: &Path, suffix: &str) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn inspect_one_store(path: &Path, kind: EncryptedStoreKind, summary: &mut EncryptedSkipSummary) {
    let mut db = match installed_history::source_file(path) {
        Ok(Some(file)) => file,
        Ok(None) => return,
        Err(_) => {
            summary.locked_stores = summary.locked_stores.saturating_add(1);
            return;
        }
    };
    let mut header = [0u8; 100];
    if db.read_exact(&mut header).is_err()
        || !header.starts_with(b"SQLite format 3\0")
        || io::Seek::rewind(&mut db).is_err()
    {
        summary.locked_stores = summary.locked_stores.saturating_add(1);
        return;
    }

    match installed_history::source_file(&companion_path(path, "-journal")) {
        Ok(Some(mut journal)) => {
            let mut jhdr = [0u8; 28];
            let Ok(meta) = journal.metadata() else {
                summary.locked_stores = summary.locked_stores.saturating_add(1);
                return;
            };
            let len = meta.len().min(28) as usize;
            if journal.read_exact(&mut jhdr[..len]).is_err() || jhdr.iter().any(|&b| b != 0) {
                summary.locked_stores = summary.locked_stores.saturating_add(1);
                return;
            }
        }
        Ok(None) => {}
        Err(_) => {
            summary.locked_stores = summary.locked_stores.saturating_add(1);
            return;
        }
    }

    let wal = match installed_history::source_file(&companion_path(path, "-wal")) {
        Ok(w) => w,
        Err(_) => {
            summary.locked_stores = summary.locked_stores.saturating_add(1);
            return;
        }
    };
    let wal_len = match wal.as_ref().map(|f| f.metadata().map(|m| m.len())).transpose() {
        Ok(len) => len.unwrap_or(0),
        Err(_) => {
            summary.locked_stores = summary.locked_stores.saturating_add(1);
            return;
        }
    };

    let scan = if matches!(header[18..20], [1, 1] | [2, 2]) && wal_len == 0 {
        match Url::from_file_path(path) {
            Ok(mut uri) => {
                uri.set_query(Some("immutable=1"));
                count_encrypted_blobs(OsStr::new(uri.as_str()), true, kind)
            }
            Err(()) => Err(READ_FAILED),
        }
    } else {
        let Ok(db_len) = db.metadata().map(|m| m.len()) else {
            summary.locked_stores = summary.locked_stores.saturating_add(1);
            return;
        };
        if db_len.saturating_add(wal_len) > MAX_SNAPSHOT_BYTES {
            summary.locked_stores = summary.locked_stores.saturating_add(1);
            return;
        }
        let Ok(snapshot) = PrivateSnapshot::new("naru-enc-scan", &[SCAN_SHM, SCAN_WAL, SCAN_DB])
        else {
            summary.locked_stores = summary.locked_stores.saturating_add(1);
            return;
        };
        if snapshot.copy(db, db_len, SCAN_DB).is_err() {
            summary.locked_stores = summary.locked_stores.saturating_add(1);
            return;
        }
        if let Some(wal_file) = wal.filter(|_| wal_len != 0) {
            if snapshot.copy(wal_file, wal_len, SCAN_WAL).is_err() {
                summary.locked_stores = summary.locked_stores.saturating_add(1);
                return;
            }
        }
        count_encrypted_blobs(snapshot.file_path(SCAN_DB).as_os_str(), false, kind)
    };

    match scan {
        Ok((v20, other)) => {
            summary.v20_count = summary.v20_count.saturating_add(v20);
            summary.other_encrypted_count = summary.other_encrypted_count.saturating_add(other);
        }
        Err(_) => {
            summary.locked_stores = summary.locked_stores.saturating_add(1);
        }
    }
}

/// Streaming reader bounding total bytes read (`<= MAX_PREFERENCES_BYTES`) and
/// raw JSON structural nesting depth (`<= MAX_JSON_DEPTH`), including inside
/// discarded `IgnoredAny` subtrees.
struct DepthBoundedReader<R> {
    inner: R,
    bytes_read: u64,
    depth: usize,
    in_string: bool,
    escape: bool,
}

impl<R: Read> DepthBoundedReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            bytes_read: 0,
            depth: 0,
            in_string: false,
            escape: false,
        }
    }
}

impl<R: Read> Read for DepthBoundedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.bytes_read = self.bytes_read.saturating_add(n as u64);
        if self.bytes_read > MAX_PREFERENCES_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Preferences exceeds size limit",
            ));
        }
        for &byte in &buf[..n] {
            if self.in_string {
                if self.escape {
                    self.escape = false;
                } else if byte == b'\\' {
                    self.escape = true;
                } else if byte == b'"' {
                    self.in_string = false;
                }
            } else {
                match byte {
                    b'"' => self.in_string = true,
                    b'{' | b'[' => {
                        self.depth += 1;
                        if self.depth > MAX_JSON_DEPTH {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "Preferences exceeds nesting depth limit",
                            ));
                        }
                    }
                    b'}' | b']' => {
                        if self.depth == 0 {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "Unbalanced JSON closing token",
                            ));
                        }
                        self.depth -= 1;
                    }
                    _ => {}
                }
            }
        }
        Ok(n)
    }
}

#[derive(Default)]
struct ParsedPreferences {
    rules: BTreeMap<(String, BrowserPermissionKind), SitePermissionDecision>,
    stats: PermissionParseStats,
    truncated: bool,
}

enum BoundedKey {
    Text(String),
    TooLong,
}

impl<'de> Deserialize<'de> for BoundedKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl<'de> Visitor<'de> for KeyVisitor {
            type Value = BoundedKey;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a bounded JSON key string")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                if v.len() > MAX_PATTERN_BYTES {
                    Ok(BoundedKey::TooLong)
                } else {
                    Ok(BoundedKey::Text(v.to_owned()))
                }
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                if v.len() > MAX_PATTERN_BYTES {
                    Ok(BoundedKey::TooLong)
                } else {
                    Ok(BoundedKey::Text(v))
                }
            }
        }
        deserializer.deserialize_string(KeyVisitor)
    }
}

#[derive(Clone, Copy)]
enum SettingParsed {
    Valid(SitePermissionDecision),
    Unsupported,
}

impl<'de> Deserialize<'de> for SettingParsed {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SettingVisitor;
        impl<'de> Visitor<'de> for SettingVisitor {
            type Value = SettingParsed;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("Chromium content setting value")
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                match v {
                    1 => Ok(SettingParsed::Valid(SitePermissionDecision::Allow)),
                    2 => Ok(SettingParsed::Valid(SitePermissionDecision::Block)),
                    _ => Ok(SettingParsed::Unsupported),
                }
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                match v {
                    1 => Ok(SettingParsed::Valid(SitePermissionDecision::Allow)),
                    2 => Ok(SettingParsed::Valid(SitePermissionDecision::Block)),
                    _ => Ok(SettingParsed::Unsupported),
                }
            }

            fn visit_f64<E: de::Error>(self, _v: f64) -> Result<Self::Value, E> {
                Ok(SettingParsed::Unsupported)
            }

            fn visit_bool<E: de::Error>(self, _v: bool) -> Result<Self::Value, E> {
                Ok(SettingParsed::Unsupported)
            }

            fn visit_str<E: de::Error>(self, _v: &str) -> Result<Self::Value, E> {
                Ok(SettingParsed::Unsupported)
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(SettingParsed::Unsupported)
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(SettingParsed::Unsupported)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(SettingParsed::Unsupported)
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(SettingParsed::Unsupported)
            }
        }
        deserializer.deserialize_any(SettingVisitor)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExpirationParsed {
    Persistent,
    ScopedOrExpired,
}

impl<'de> Deserialize<'de> for ExpirationParsed {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ExpVisitor;
        impl<'de> Visitor<'de> for ExpVisitor {
            type Value = ExpirationParsed;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("Chromium persistent expiration 0")
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(if v == 0 {
                    ExpirationParsed::Persistent
                } else {
                    ExpirationParsed::ScopedOrExpired
                })
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(if v == 0 {
                    ExpirationParsed::Persistent
                } else {
                    ExpirationParsed::ScopedOrExpired
                })
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                if v.len() <= MAX_EXPIRATION_STR_BYTES && v == "0" {
                    Ok(ExpirationParsed::Persistent)
                } else {
                    Ok(ExpirationParsed::ScopedOrExpired)
                }
            }

            fn visit_f64<E: de::Error>(self, _v: f64) -> Result<Self::Value, E> {
                Ok(ExpirationParsed::ScopedOrExpired)
            }

            fn visit_bool<E: de::Error>(self, _v: bool) -> Result<Self::Value, E> {
                Ok(ExpirationParsed::ScopedOrExpired)
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(ExpirationParsed::ScopedOrExpired)
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(ExpirationParsed::ScopedOrExpired)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(ExpirationParsed::ScopedOrExpired)
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(ExpirationParsed::ScopedOrExpired)
            }
        }
        deserializer.deserialize_any(ExpVisitor)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModelParsed {
    Durable,
    ScopedOrOneTime,
}

impl<'de> Deserialize<'de> for ModelParsed {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ModelVisitor;
        impl<'de> Visitor<'de> for ModelVisitor {
            type Value = ModelParsed;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("Chromium permission model integer 0")
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(if v == 0 {
                    ModelParsed::Durable
                } else {
                    ModelParsed::ScopedOrOneTime
                })
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(if v == 0 {
                    ModelParsed::Durable
                } else {
                    ModelParsed::ScopedOrOneTime
                })
            }

            fn visit_f64<E: de::Error>(self, _v: f64) -> Result<Self::Value, E> {
                Ok(ModelParsed::ScopedOrOneTime)
            }

            fn visit_bool<E: de::Error>(self, _v: bool) -> Result<Self::Value, E> {
                Ok(ModelParsed::ScopedOrOneTime)
            }

            fn visit_str<E: de::Error>(self, _v: &str) -> Result<Self::Value, E> {
                Ok(ModelParsed::ScopedOrOneTime)
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(ModelParsed::ScopedOrOneTime)
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(ModelParsed::ScopedOrOneTime)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(ModelParsed::ScopedOrOneTime)
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(ModelParsed::ScopedOrOneTime)
            }
        }
        deserializer.deserialize_any(ModelVisitor)
    }
}

enum EntryOutcome {
    Accept(SitePermissionDecision),
    UnsupportedSetting,
    Expired,
}

struct EntrySeed;

impl<'de> DeserializeSeed<'de> for EntrySeed {
    type Value = EntryOutcome;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for EntrySeed {
    type Value = EntryOutcome;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Chromium exception entry object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut setting: Option<SettingParsed> = None;
        let mut expiration: Option<ExpirationParsed> = None;
        let mut model: Option<ModelParsed> = None;
        while let Some(key) = map.next_key::<BoundedKey>()? {
            match key {
                BoundedKey::Text(ref k) if k == "setting" => {
                    setting = Some(map.next_value::<SettingParsed>()?);
                }
                BoundedKey::Text(ref k) if k == "expiration" => {
                    expiration = Some(map.next_value::<ExpirationParsed>()?);
                }
                BoundedKey::Text(ref k) if k == "model" => {
                    model = Some(map.next_value::<ModelParsed>()?);
                }
                BoundedKey::Text(_) | BoundedKey::TooLong => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }
        let Some(SettingParsed::Valid(decision)) = setting else {
            return Ok(EntryOutcome::UnsupportedSetting);
        };
        if matches!(expiration, Some(ExpirationParsed::ScopedOrExpired))
            || matches!(model, Some(ModelParsed::ScopedOrOneTime))
        {
            return Ok(EntryOutcome::Expired);
        }
        Ok(EntryOutcome::Accept(decision))
    }

    fn visit_bool<E: de::Error>(self, _v: bool) -> Result<Self::Value, E> {
        Ok(EntryOutcome::UnsupportedSetting)
    }

    fn visit_i64<E: de::Error>(self, _v: i64) -> Result<Self::Value, E> {
        Ok(EntryOutcome::UnsupportedSetting)
    }

    fn visit_u64<E: de::Error>(self, _v: u64) -> Result<Self::Value, E> {
        Ok(EntryOutcome::UnsupportedSetting)
    }

    fn visit_f64<E: de::Error>(self, _v: f64) -> Result<Self::Value, E> {
        Ok(EntryOutcome::UnsupportedSetting)
    }

    fn visit_str<E: de::Error>(self, _v: &str) -> Result<Self::Value, E> {
        Ok(EntryOutcome::UnsupportedSetting)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(EntryOutcome::UnsupportedSetting)
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(EntryOutcome::UnsupportedSetting)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(EntryOutcome::UnsupportedSetting)
    }
}

enum PatternReject {
    InvalidOrigin,
    CrossOriginScoped,
}

fn parse_chromium_pattern(raw: &str) -> Result<String, PatternReject> {
    if raw.len() > MAX_PATTERN_BYTES
        || raw
            .chars()
            .any(|c| c.is_control() || matches!(c.general_category(), GeneralCategory::Format))
    {
        return Err(PatternReject::InvalidOrigin);
    }
    let mut parts = raw.split(',');
    let Some(primary) = parts.next() else {
        return Err(PatternReject::InvalidOrigin);
    };
    let secondary = parts.next();
    if parts.next().is_some() {
        return Err(PatternReject::InvalidOrigin);
    }
    let norm_primary =
        normalize_web_origin(primary.trim()).map_err(|_| PatternReject::InvalidOrigin)?;
    if let Some(sec) = secondary {
        let sec_trimmed = sec.trim();
        if sec_trimmed != "*" {
            let norm_secondary = normalize_web_origin(sec_trimmed)
                .map_err(|_| PatternReject::CrossOriginScoped)?;
            if norm_secondary != norm_primary {
                return Err(PatternReject::CrossOriginScoped);
            }
        }
    }
    Ok(norm_primary)
}

struct PatternMapSeed<'a> {
    kind: BrowserPermissionKind,
    out: &'a mut ParsedPreferences,
}

impl<'de> DeserializeSeed<'de> for PatternMapSeed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for PatternMapSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Chromium exception pattern map")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(pattern_key) = map.next_key::<BoundedKey>()? {
            let pattern = match pattern_key {
                BoundedKey::Text(s) => s,
                BoundedKey::TooLong => {
                    let _ = map.next_value::<IgnoredAny>()?;
                    self.out.stats.skipped_invalid_origin += 1;
                    continue;
                }
            };
            let entry = map.next_value_seed(EntrySeed)?;
            let decision = match entry {
                EntryOutcome::Accept(d) => d,
                EntryOutcome::UnsupportedSetting => {
                    self.out.stats.skipped_unsupported_setting += 1;
                    continue;
                }
                EntryOutcome::Expired => {
                    self.out.stats.skipped_scoped_or_expired += 1;
                    continue;
                }
            };
            let norm_origin = match parse_chromium_pattern(&pattern) {
                Ok(o) => o,
                Err(PatternReject::InvalidOrigin) => {
                    self.out.stats.skipped_invalid_origin += 1;
                    continue;
                }
                Err(PatternReject::CrossOriginScoped) => {
                    self.out.stats.skipped_scoped_or_expired += 1;
                    continue;
                }
            };
            let key = (norm_origin, self.kind);
            if let Some(existing) = self.out.rules.get_mut(&key) {
                if decision == SitePermissionDecision::Block {
                    *existing = SitePermissionDecision::Block;
                }
            } else if self.out.rules.len() >= MAX_IMPORT_PERMISSION_RULES {
                self.out.stats.skipped_over_limit += 1;
                self.out.truncated = true;
            } else {
                self.out.rules.insert(key, decision);
            }
        }
        Ok(())
    }

    fn visit_bool<E: de::Error>(self, _v: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E: de::Error>(self, _v: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E: de::Error>(self, _v: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E: de::Error>(self, _v: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E: de::Error>(self, _v: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(())
    }
}

struct ExceptionsSeed<'a> {
    out: &'a mut ParsedPreferences,
}

impl<'de> DeserializeSeed<'de> for ExceptionsSeed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ExceptionsSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Chromium content_settings.exceptions object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<BoundedKey>()? {
            match key {
                BoundedKey::Text(ref k) => {
                    if let Some(kind) = map_chromium_exception_key(k) {
                        map.next_value_seed(PatternMapSeed {
                            kind,
                            out: self.out,
                        })?;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                        self.out.stats.skipped_non_whitelisted_types += 1;
                    }
                }
                BoundedKey::TooLong => {
                    let _ = map.next_value::<IgnoredAny>()?;
                    self.out.stats.skipped_non_whitelisted_types += 1;
                }
            }
        }
        Ok(())
    }

    fn visit_bool<E: de::Error>(self, _v: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E: de::Error>(self, _v: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E: de::Error>(self, _v: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E: de::Error>(self, _v: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E: de::Error>(self, _v: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(())
    }
}

struct ContentSettingsSeed<'a> {
    out: &'a mut ParsedPreferences,
}

impl<'de> DeserializeSeed<'de> for ContentSettingsSeed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ContentSettingsSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Chromium profile.content_settings object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<BoundedKey>()? {
            match key {
                BoundedKey::Text(ref k) if k == "exceptions" => {
                    map.next_value_seed(ExceptionsSeed { out: self.out })?;
                }
                _ => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }

    fn visit_bool<E: de::Error>(self, _v: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E: de::Error>(self, _v: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E: de::Error>(self, _v: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E: de::Error>(self, _v: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E: de::Error>(self, _v: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(())
    }
}

struct ProfileSeed<'a> {
    out: &'a mut ParsedPreferences,
}

impl<'de> DeserializeSeed<'de> for ProfileSeed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ProfileSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Chromium Preferences profile object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<BoundedKey>()? {
            match key {
                BoundedKey::Text(ref k) if k == "content_settings" => {
                    map.next_value_seed(ContentSettingsSeed { out: self.out })?;
                }
                _ => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }

    fn visit_bool<E: de::Error>(self, _v: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E: de::Error>(self, _v: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E: de::Error>(self, _v: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E: de::Error>(self, _v: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E: de::Error>(self, _v: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(())
    }
}

struct PreferencesRootSeed<'a> {
    out: &'a mut ParsedPreferences,
}

impl<'de> DeserializeSeed<'de> for PreferencesRootSeed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for PreferencesRootSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Chromium Preferences root JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<BoundedKey>()? {
            match key {
                BoundedKey::Text(ref k) if k == "profile" => {
                    map.next_value_seed(ProfileSeed { out: self.out })?;
                }
                _ => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

fn parse_preferences_reader<R: Read>(reader: R) -> Result<ParsedPreferences, &'static str> {
    let mut parsed = ParsedPreferences::default();
    let bounded = DepthBoundedReader::new(io::BufReader::new(reader));
    let mut de = serde_json::Deserializer::from_reader(bounded);
    PreferencesRootSeed { out: &mut parsed }
        .deserialize(&mut de)
        .map_err(|_| READ_FAILED)?;
    de.end().map_err(|_| READ_FAILED)?;
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;
    use crate::installed_history::sqlite::fixture::FixtureDb;
    use std::io::Cursor;

    fn make_roots(dir: &TestDir) -> Roots {
        Roots {
            local: Some(dir.path().join("Local")),
            roaming: Some(dir.path().join("Roaming")),
        }
    }

    fn profile_dir(roots: &Roots, rel: &str) -> PathBuf {
        let dir = roots.local.as_ref().unwrap().join(rel);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn streams_preferences_whitelist_strips_secrets_and_blocks_sensitive_origins() {
        let prefs = r#"{
                "account_info": [{"email": "secret@example.com", "gaia": "123"}],
                "sync": {"requested": true},
                "signin": {"allowed": true},
                "extensions": {"settings": {"abcdef": {"token": "secret"}}},
                "profile": {
                    "name": "Person 1",
                    "content_settings": {
                        "exceptions": {
                            "notifications": {
                                "https://example.com:443,*": {"setting": 1, "expiration": "0", "model": 0},
                                "https://example.com,*": {"setting": 2},
                                "https://naru-api.localhost,*": {"setting": 1},
                                "https://localhost:8443,*": {"setting": 1},
                                "https://[*.]example.org,*": {"setting": 1},
                                "file:///C:/secret,*": {"setting": 1},
                                "https://ex\u202Eample.net,*": {"setting": 1},
                                "https://10.0.0.1,*": {"setting": 1},
                                "https://172.16.0.1,*": {"setting": 1},
                                "https://192.168.1.1,*": {"setting": 1},
                                "https://169.254.1.1,*": {"setting": 1},
                                "https://[::1]:8443,*": {"setting": 1},
                                "https://[fc00::1],*": {"setting": 1},
                                "chrome-extension://abcdefghijklmnop,*": {"setting": 1},
                                "https://embed.example,https://top.example": {"setting": 1},
                                "https://timed.example,*": {"setting": 1, "expiration": "13400000000000000"},
                                "https://one-time.example,*": {"setting": 1, "model": 3},
                                "https://session-model.example,*": {"setting": 1, "model": 1},
                                "https://session-only.example,*": {"setting": 4},
                                "https://ask-only.example,*": {"setting": 3}
                            },
                            "media_stream_camera": {
                                "http://127.0.0.1:8080,*": {"setting": 1},
                                "https://cam.example,https://cam.example:443": {"setting": 1}
                            },
                            "media_stream_mic": {
                                "https://mic.example": {"setting": 2}
                            },
                            "geolocation": {
                                "https://geo.example": {"setting": 1}
                            },
                            "clipboard": {
                                "https://clip.example": {"setting": 1}
                            },
                            "popups": {
                                "https://ads.example,*": {"setting": 1}
                            },
                            "autoplay": {
                                "https://video.example,*": {"setting": 1}
                            },
                            "cookies": {
                                "https://track.example,*": {"setting": 1}
                            }
                        }
                    }
                }
            }"#;

        let parsed = parse_preferences_reader(Cursor::new(prefs.as_bytes())).unwrap();
        assert_eq!(
            parsed.rules.get(&("https://example.com".to_string(), BrowserPermissionKind::Notifications)),
            Some(&SitePermissionDecision::Block),
            "Block must win on normalized key conflicts"
        );
        assert_eq!(
            parsed.rules.get(&("https://cam.example".to_string(), BrowserPermissionKind::Camera)),
            Some(&SitePermissionDecision::Allow)
        );
        assert_eq!(
            parsed.rules.get(&("https://mic.example".to_string(), BrowserPermissionKind::Microphone)),
            Some(&SitePermissionDecision::Block)
        );
        assert_eq!(
            parsed.rules.get(&("https://geo.example".to_string(), BrowserPermissionKind::Geolocation)),
            Some(&SitePermissionDecision::Allow)
        );
        assert_eq!(
            parsed.rules.get(&("https://clip.example".to_string(), BrowserPermissionKind::Clipboard)),
            Some(&SitePermissionDecision::Allow)
        );
        assert_eq!(parsed.rules.len(), 5);
        assert_eq!(parsed.stats.skipped_non_whitelisted_types, 3);
        assert_eq!(parsed.stats.skipped_unsupported_setting, 2);
        assert_eq!(parsed.stats.skipped_scoped_or_expired, 4);
        assert_eq!(parsed.stats.skipped_invalid_origin, 13);
        assert!(!parsed.truncated);
    }

    #[test]
    fn depth_bounded_reader_rejects_deep_json_and_oversized_streams() {
        let mut deep = String::from(r#"{"ignored":"#);
        for _ in 0..=MAX_JSON_DEPTH {
            deep.push('[');
        }
        deep.push('0');
        for _ in 0..=MAX_JSON_DEPTH {
            deep.push(']');
        }
        deep.push('}');
        assert_eq!(
            parse_preferences_reader(Cursor::new(deep.as_bytes())).err(),
            Some(READ_FAILED)
        );

        let too_big = io::repeat(b' ').take(MAX_PREFERENCES_BYTES + 1);
        assert_eq!(
            parse_preferences_reader(too_big).err(),
            Some(READ_FAILED)
        );
    }

    #[test]
    fn read_preview_skips_v20_safely_and_handles_locked_or_missing_preferences() {
        let dir = TestDir::new();
        let roots = make_roots(&dir);
        let pdir = profile_dir(&roots, "Google/Chrome/User Data/Default");

        // No Preferences file at all, yet Login Data + Network/Cookies + Web Data exist.
        let logins = FixtureDb::create(&pdir.join("Login Data"));
        logins.exec(c"
            CREATE TABLE logins(id INTEGER PRIMARY KEY, password_value BLOB);
            INSERT INTO logins VALUES (1, X'7632300102'), (2, X'7631300102');
        ");
        drop(logins);

        let net_dir = pdir.join("Network");
        fs::create_dir_all(&net_dir).unwrap();
        let cookies = FixtureDb::create(&net_dir.join("Cookies"));
        cookies.exec(c"
            CREATE TABLE cookies(id INTEGER PRIMARY KEY, encrypted_value BLOB);
            INSERT INTO cookies VALUES (1, X'763230aaaa'), (2, X'763230bbbb');
        ");
        drop(cookies);

        // Keep Web Data open/locked to verify locked_stores counter without failing ReadPermissions.
        let web_data_path = pdir.join("Web Data");
        let locked_web_data = FixtureDb::create(&web_data_path);
        locked_web_data.exec(c"CREATE TABLE credit_cards(card_number_encrypted BLOB);");

        let (sources, truncated) = discover(&roots);
        assert!(!truncated);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].id, "chromium/chrome/Default");

        let preview = read_preview(&roots, "chromium/chrome/Default").unwrap();
        assert!(preview.rules.is_empty());
        assert_eq!(preview.encrypted_skipped.v20_count, 3);
        assert_eq!(preview.encrypted_skipped.other_encrypted_count, 1);
        assert_eq!(preview.encrypted_skipped.total_skipped, 4);
        assert_eq!(preview.encrypted_skipped.locked_stores, 1);
        assert_eq!(
            preview.encrypted_skipped.notice,
            Some(ENCRYPTED_SKIP_POLICY_NOTICE)
        );

        drop(locked_web_data);
    }

    #[test]
    fn wal_encrypted_store_uses_protected_snapshot_and_leaves_zero_residue() {
        let dir = TestDir::new();
        let roots = make_roots(&dir);
        let pdir = profile_dir(&roots, "Microsoft/Edge/User Data/Profile 1");
        let writer_path = dir.path().join("edge-writer.db");
        let writer = FixtureDb::create(&writer_path);
        writer.exec(c"
            PRAGMA journal_mode=WAL;
            PRAGMA wal_autocheckpoint=0;
            CREATE TABLE logins(password_value BLOB);
            INSERT INTO logins VALUES (X'763230ffffff');
        ");
        fs::copy(&writer_path, pdir.join("Login Data")).unwrap();
        fs::copy(
            writer_path.with_file_name("edge-writer.db-wal"),
            pdir.join("Login Data-wal"),
        )
        .unwrap();
        drop(writer);

        let before_temp: Vec<_> = fs::read_dir(installed_history::canonical_ntfs_temp_dir().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("naru-enc-scan-"))
            .collect();

        let preview = read_preview(&roots, "chromium/edge/Profile 1").unwrap();
        assert_eq!(preview.encrypted_skipped.v20_count, 1);
        assert_eq!(preview.encrypted_skipped.locked_stores, 0);
        assert_eq!(
            preview.encrypted_skipped.notice,
            Some(ENCRYPTED_SKIP_POLICY_NOTICE)
        );

        let after_temp: Vec<_> = fs::read_dir(installed_history::canonical_ntfs_temp_dir().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("naru-enc-scan-"))
            .collect();
        assert_eq!(before_temp.len(), after_temp.len());
    }
}
