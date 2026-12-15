//! Site permission rules for the agent's page actions
//! (docs/CEF_C5_SITE_PERMISSIONS.md): one level (`ask`, `allow`, `deny`) per
//! origin and tool (`click`, `fill`, `scroll`).
//!
//! A rule only stands in for the approval prompt. Everything the agent host
//! checks before and after the decision is unchanged.
//!
//! The store lives on the shell-core owner thread (inside the agent host) and
//! is written to `<profile>\naru\ai\site-permissions.json` with the same
//! atomic replace as the AI workspace. `ask` is the default and is never
//! stored: setting it deletes the rule. A file that cannot be understood is
//! moved aside as `site-permissions.json.corrupt-<unix ms>` and every rule
//! reads as `ask`.

use crate::{
    agent_contract::CallName, agent_url_policy::allowed_agent_url, ai_workspace::replace_file,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use url::Url;
use uuid::Uuid;

/// Most rules the file holds.
pub const MAX_RULES: usize = 500;
const VERSION: u32 = 1;
const FILE_NAME: &str = "site-permissions.json";
/// Far above 500 rules of the longest origin.
const MAX_FILE_BYTES: usize = 512 * 1024;
/// A DNS name is at most 253 bytes; scheme and port fit well below this.
const MAX_ORIGIN_BYTES: usize = 300;

const BAD_ORIGIN: &str = "HTTP(S) 사이트 주소만 사이트 권한에 쓸 수 있습니다.";
const FORBIDDEN_ORIGIN: &str = "이 주소에는 사이트 권한을 만들 수 없습니다.";
const TOO_MANY: &str = "사이트 권한은 500개까지 저장할 수 있습니다.";
const CORRUPT: &str =
    "사이트 권한 파일이 손상되어 모든 사이트를 '묻기'로 처리합니다. 원본은 따로 보존했습니다.";
const CORRUPT_KEPT: &str =
    "사이트 권한 파일이 손상되어 모든 사이트를 '묻기'로 처리합니다. 원본을 옮기지 못해 새 규칙을 저장하지 않습니다.";
const UNREADABLE: &str =
    "사이트 권한 파일을 읽지 못해 모든 사이트를 '묻기'로 처리합니다. 원본을 보존하며 새 규칙을 저장하지 않습니다.";

/// The tools a rule can name: the page actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionTool {
    Click,
    Fill,
    Scroll,
}

impl PermissionTool {
    /// `None` for the tools rules do not cover (reads, `open_tab`, `navigate`).
    pub fn of(call: CallName) -> Option<Self> {
        match call {
            CallName::Click => Some(Self::Click),
            CallName::Fill => Some(Self::Fill),
            CallName::Scroll => Some(Self::Scroll),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// The default: every call is approved by the user. Never stored.
    Ask,
    Allow,
    Deny,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub origin: String,
    pub tool: PermissionTool,
    pub level: Level,
    pub updated_at_ms: u64,
}

/// `ai.permissions` of the published state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PermissionsUi {
    /// Sorted by origin, then tool.
    pub rules: Vec<Rule>,
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredFile {
    version: u32,
    rules: Vec<Rule>,
}

type Rules = BTreeMap<(String, PermissionTool), (Level, u64)>;

/// The origin (`scheme://host[:port]`) of an HTTP(S) URL or origin the agent
/// may act on: lower-case host, no default port, no path. Naru's own pages,
/// other schemes and the local addresses the agent policy refuses have none.
pub fn normalize_origin(input: &str) -> Result<String, String> {
    let input = input.trim();
    if input.is_empty() || input.len() > 4 * MAX_ORIGIN_BYTES {
        return Err(BAD_ORIGIN.into());
    }
    let url = Url::parse(input).map_err(|_| BAD_ORIGIN.to_owned())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(BAD_ORIGIN.into());
    }
    let origin = url.origin();
    if !origin.is_tuple() {
        return Err(BAD_ORIGIN.into());
    }
    let origin = origin.ascii_serialization();
    if origin.len() > MAX_ORIGIN_BYTES {
        return Err(BAD_ORIGIN.into());
    }
    // Both the address as given and the bare origin must pass the policy.
    if !allowed_agent_url(input) || !allowed_agent_url(&format!("{origin}/")) {
        return Err(FORBIDDEN_ORIGIN.into());
    }
    Ok(origin)
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub struct SitePermissions {
    directory: PathBuf,
    rules: Rules,
    error: Option<String>,
    /// The original file could not be read or moved aside: it is never
    /// replaced, so nothing is saved until the next start.
    blocked: bool,
}

enum ReadFault {
    Io,
    Corrupt,
}

impl SitePermissions {
    /// Loads the rules below `data_dir` (`<profile>\naru`). A missing file is
    /// an empty store.
    pub fn load(data_dir: &Path) -> Self {
        let directory = data_dir.join("ai");
        let path = directory.join(FILE_NAME);
        let mut store = Self {
            directory,
            rules: Rules::new(),
            error: None,
            blocked: false,
        };
        match read(&path) {
            Ok(Some(rules)) => store.rules = rules,
            Ok(None) => {}
            Err(ReadFault::Io) => {
                store.error = Some(UNREADABLE.into());
                store.blocked = true;
            }
            Err(ReadFault::Corrupt) => {
                let aside = path.with_file_name(format!("{FILE_NAME}.corrupt-{}", unix_millis()));
                // An earlier preserved file of the same name is never replaced.
                if !aside.exists() && fs::rename(&path, &aside).is_ok() {
                    store.error = Some(CORRUPT.into());
                } else {
                    store.error = Some(CORRUPT_KEPT.into());
                    store.blocked = true;
                }
            }
        }
        store
    }

    /// The level for a normalized origin and a tool.
    pub fn level(&self, origin: &str, tool: PermissionTool) -> Level {
        self.rules
            .get(&(origin.to_owned(), tool))
            .map_or(Level::Ask, |(level, _)| *level)
    }

    pub fn view(&self) -> PermissionsUi {
        PermissionsUi {
            rules: rule_list(&self.rules),
            error: self.error.clone(),
        }
    }

    /// Sets the rule for an origin (normalized here) and a tool; `Ask`
    /// deletes it. The file is written before the rule counts: on a failure
    /// nothing changes and the message is also left in the view.
    pub fn set(
        &mut self,
        origin: &str,
        tool: PermissionTool,
        level: Level,
        now_ms: u64,
    ) -> Result<(), String> {
        let origin = normalize_origin(origin)?;
        let key = (origin, tool);
        let mut rules = self.rules.clone();
        if level == Level::Ask {
            if rules.remove(&key).is_none() {
                return Ok(());
            }
        } else {
            if !rules.contains_key(&key) && rules.len() >= MAX_RULES {
                return Err(TOO_MANY.into());
            }
            rules.insert(key, (level, now_ms));
        }
        self.commit(rules)
    }

    /// Deletes every rule.
    pub fn clear(&mut self) -> Result<(), String> {
        if self.rules.is_empty() && self.error.is_none() {
            return Ok(());
        }
        self.commit(Rules::new())
    }

    fn commit(&mut self, rules: Rules) -> Result<(), String> {
        let result = if self.blocked {
            Err(self.error.clone().unwrap_or_else(|| UNREADABLE.to_owned()))
        } else {
            self.write(&rules)
        };
        match result {
            Ok(()) => {
                self.rules = rules;
                self.error = None;
                Ok(())
            }
            Err(error) => {
                self.error = Some(error.clone());
                Err(error)
            }
        }
    }

    fn write(&self, rules: &Rules) -> Result<(), String> {
        let bytes = serde_json::to_vec(&StoredFile {
            version: VERSION,
            rules: rule_list(rules),
        })
        .map_err(|_| "사이트 권한을 직렬화하지 못했습니다.".to_owned())?;
        let failed = |error: io::Error| {
            format!("사이트 권한을 저장하지 못했습니다. 이전 파일을 보존합니다: {error}")
        };
        fs::create_dir_all(&self.directory).map_err(failed)?;
        let target = self.directory.join(FILE_NAME);
        let temporary = self
            .directory
            .join(format!("{FILE_NAME}.tmp-{}", Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(failed)?;
        let written = file.write_all(&bytes).and_then(|()| file.sync_all());
        drop(file);
        if let Err(error) = written.and_then(|()| replace_file(&temporary, &target)) {
            let _ = fs::remove_file(&temporary);
            return Err(failed(error));
        }
        Ok(())
    }
}

fn rule_list(rules: &Rules) -> Vec<Rule> {
    rules
        .iter()
        .map(|((origin, tool), (level, updated_at_ms))| Rule {
            origin: origin.clone(),
            tool: *tool,
            level: *level,
            updated_at_ms: *updated_at_ms,
        })
        .collect()
}

fn read(path: &Path) -> Result<Option<Rules>, ReadFault> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ReadFault::Io),
    };
    if !metadata.is_file() {
        // Not something this module wrote; it is left where it is.
        return Err(ReadFault::Io);
    }
    if metadata.len() > MAX_FILE_BYTES as u64 {
        return Err(ReadFault::Corrupt);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|_| ReadFault::Io)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(ReadFault::Corrupt);
    }
    parse(&bytes).map(Some).ok_or(ReadFault::Corrupt)
}

fn parse(bytes: &[u8]) -> Option<Rules> {
    let stored: StoredFile = serde_json::from_slice(bytes).ok()?;
    if stored.version != VERSION || stored.rules.len() > MAX_RULES {
        return None;
    }
    let mut rules = Rules::new();
    for rule in stored.rules {
        // Only what `set` writes is accepted: a normalized allowed origin,
        // no `ask`, no duplicates.
        if rule.level == Level::Ask
            || normalize_origin(&rule.origin).as_deref() != Ok(rule.origin.as_str())
            || rules
                .insert((rule.origin, rule.tool), (rule.level, rule.updated_at_ms))
                .is_some()
        {
            return None;
        }
    }
    Some(rules)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join(".tools")
                .join("temp")
                .join(format!("site-permissions-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn file(&self) -> PathBuf {
            self.0.join("ai").join(FILE_NAME)
        }

        fn write(&self, text: &str) {
            fs::create_dir_all(self.0.join("ai")).unwrap();
            fs::write(self.file(), text).unwrap();
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(self.0.join("ai"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn origins_are_normalized_to_scheme_host_and_non_default_port() {
        for (input, origin) in [
            ("https://example.com", "https://example.com"),
            ("HTTPS://Example.COM:443/a/b?c=d#e", "https://example.com"),
            ("http://EXAMPLE.com:80/", "http://example.com"),
            ("http://example.com:8080/path", "http://example.com:8080"),
            ("https://example.com:80", "https://example.com:80"),
            ("  https://sub.Example.com/x  ", "https://sub.example.com"),
            (
                "http://127.0.0.1:47811/fixture/start",
                "http://127.0.0.1:47811",
            ),
            ("http://localhost:3000/", "http://localhost:3000"),
        ] {
            assert_eq!(normalize_origin(input).as_deref(), Ok(origin), "{input}");
        }
        // An international name is stored in its ASCII form.
        let idn = normalize_origin("https://한글.example/").unwrap();
        assert!(
            idn.starts_with("https://xn--") && idn.ends_with(".example"),
            "{idn}"
        );
        assert_eq!(normalize_origin(&idn).as_deref(), Ok(idn.as_str()));
    }

    #[test]
    fn other_schemes_and_forbidden_addresses_have_no_origin() {
        for input in [
            "",
            "example.com",
            "//example.com",
            "ftp://example.com/",
            "file:///C:/Windows/win.ini",
            "about:blank",
            "javascript:alert(1)",
            "data:text/html,x",
            "chrome://settings/",
            "chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/newtab.html",
            "blob:https://example.com/5b3c",
            "https://",
        ] {
            assert_eq!(normalize_origin(input), Err(BAD_ORIGIN.into()), "{input}");
        }
        for input in [
            "https://naru-api.localhost/v1/state",
            "https://NARU-API.localhost./",
            "https://naru.localhost/shell.html",
            "http://127.0.0.1:48730/",
            "http://localhost:48730",
            "http://127.0.0.1:47811/auth/callback",
        ] {
            assert_eq!(
                normalize_origin(input),
                Err(FORBIDDEN_ORIGIN.into()),
                "{input}"
            );
        }
    }

    #[test]
    fn rules_are_saved_sorted_and_ask_deletes() {
        let dir = TestDir::new();
        let mut store = SitePermissions::load(&dir.0);
        assert_eq!(store.view(), PermissionsUi::default());
        assert!(!dir.0.join("ai").exists());
        store
            .set(
                "https://b.example/x",
                PermissionTool::Scroll,
                Level::Deny,
                3,
            )
            .unwrap();
        store
            .set("https://b.example", PermissionTool::Click, Level::Allow, 2)
            .unwrap();
        store
            .set(
                "HTTPS://A.example:443",
                PermissionTool::Fill,
                Level::Allow,
                1,
            )
            .unwrap();
        assert_eq!(
            serde_json::to_value(store.view()).unwrap(),
            json!({"rules": [
                {"origin": "https://a.example", "tool": "fill", "level": "allow", "updated_at_ms": 1},
                {"origin": "https://b.example", "tool": "click", "level": "allow", "updated_at_ms": 2},
                {"origin": "https://b.example", "tool": "scroll", "level": "deny", "updated_at_ms": 3},
            ], "error": null})
        );
        assert_eq!(
            store.level("https://b.example", PermissionTool::Click),
            Level::Allow
        );
        assert_eq!(
            store.level("https://b.example", PermissionTool::Fill),
            Level::Ask
        );
        assert_eq!(
            store.level("http://b.example", PermissionTool::Click),
            Level::Ask
        );
        // The file has the documented shape and no temporary file is left.
        let stored: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.file()).unwrap()).unwrap();
        assert_eq!(stored["version"], 1);
        assert_eq!(
            stored["rules"],
            serde_json::to_value(store.view().rules).unwrap()
        );
        assert_eq!(dir.names(), [FILE_NAME]);

        // A change replaces the rule; `ask` removes it and is not stored.
        store
            .set("https://b.example", PermissionTool::Click, Level::Deny, 9)
            .unwrap();
        store
            .set("https://a.example", PermissionTool::Fill, Level::Ask, 10)
            .unwrap();
        store
            .set(
                "https://never.example",
                PermissionTool::Fill,
                Level::Ask,
                10,
            )
            .unwrap();
        let reloaded = SitePermissions::load(&dir.0);
        assert_eq!(reloaded.view(), store.view());
        assert_eq!(
            reloaded
                .view()
                .rules
                .iter()
                .map(|rule| (
                    rule.origin.as_str(),
                    rule.tool,
                    rule.level,
                    rule.updated_at_ms
                ))
                .collect::<Vec<_>>(),
            [
                ("https://b.example", PermissionTool::Click, Level::Deny, 9),
                ("https://b.example", PermissionTool::Scroll, Level::Deny, 3),
            ]
        );
        assert!(!fs::read_to_string(dir.file()).unwrap().contains("ask"));

        store.clear().unwrap();
        assert!(store.view().rules.is_empty());
        assert!(SitePermissions::load(&dir.0).view().rules.is_empty());
    }

    #[test]
    fn forbidden_origins_get_no_rule() {
        let dir = TestDir::new();
        let mut store = SitePermissions::load(&dir.0);
        for origin in [
            "https://naru-api.localhost",
            "chrome://settings",
            "chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok",
            "http://127.0.0.1:48730",
            "example.com",
        ] {
            assert!(
                store
                    .set(origin, PermissionTool::Click, Level::Allow, 1)
                    .is_err(),
                "{origin}"
            );
        }
        // A refused origin is not a storage problem.
        assert_eq!(store.view(), PermissionsUi::default());
        assert!(!dir.0.join("ai").exists());
    }

    #[test]
    fn the_five_hundred_rule_limit_refuses_only_new_rules() {
        let dir = TestDir::new();
        let mut store = SitePermissions::load(&dir.0);
        // Filled in memory: 500 synced writes would only test the disk.
        for index in 0..MAX_RULES {
            store.rules.insert(
                (
                    format!("https://site{index}.example"),
                    PermissionTool::Click,
                ),
                (Level::Allow, 1),
            );
        }
        assert_eq!(
            store.set(
                "https://new.example",
                PermissionTool::Click,
                Level::Allow,
                2
            ),
            Err(TOO_MANY.into())
        );
        assert_eq!(
            store.set(
                "https://site0.example",
                PermissionTool::Fill,
                Level::Deny,
                2
            ),
            Err(TOO_MANY.into())
        );
        assert_eq!(store.view().rules.len(), MAX_RULES);
        // The limit is not a storage problem either.
        assert_eq!(store.view().error, None);
        // An existing rule still changes, and deleting makes room.
        store
            .set(
                "https://site0.example",
                PermissionTool::Click,
                Level::Deny,
                2,
            )
            .unwrap();
        store
            .set(
                "https://site1.example",
                PermissionTool::Click,
                Level::Ask,
                2,
            )
            .unwrap();
        store
            .set(
                "https://new.example",
                PermissionTool::Click,
                Level::Allow,
                2,
            )
            .unwrap();
        let reloaded = SitePermissions::load(&dir.0);
        assert_eq!(reloaded.view().rules.len(), MAX_RULES);
        assert_eq!(reloaded.view().error, None);

        // A file with more rules than the limit is not one this module wrote.
        let mut rules = serde_json::to_value(reloaded.view().rules).unwrap();
        rules.as_array_mut().unwrap().push(json!({
            "origin": "https://zz.example", "tool": "click", "level": "allow", "updated_at_ms": 1
        }));
        dir.write(&json!({"version": 1, "rules": rules}).to_string());
        let over = SitePermissions::load(&dir.0);
        assert!(over.view().rules.is_empty());
        assert_eq!(over.view().error.as_deref(), Some(CORRUPT));
    }

    #[test]
    fn a_corrupt_file_is_moved_aside_and_every_rule_reads_as_ask() {
        type Change = fn(&mut serde_json::Value);
        let valid = json!({"version": 1, "rules": [
            {"origin": "https://example.com", "tool": "click", "level": "allow", "updated_at_ms": 1}
        ]});
        let changed = |change: Change| {
            let mut file = valid.clone();
            change(&mut file);
            file.to_string()
        };
        for (what, text) in [
            ("not json", "{\"version\": 1, \"rules\": [".to_owned()),
            ("empty", String::new()),
            ("version", changed(|file| file["version"] = json!(2))),
            ("unknown field", changed(|file| file["extra"] = json!(1))),
            (
                "ask",
                changed(|file| file["rules"][0]["level"] = json!("ask")),
            ),
            (
                "level",
                changed(|file| file["rules"][0]["level"] = json!("always")),
            ),
            (
                "tool",
                changed(|file| file["rules"][0]["tool"] = json!("navigate")),
            ),
            (
                "not normalized",
                changed(|file| file["rules"][0]["origin"] = json!("https://Example.com/")),
            ),
            (
                "forbidden",
                changed(|file| file["rules"][0]["origin"] = json!("https://naru-api.localhost")),
            ),
            (
                "duplicate",
                changed(|file| {
                    let again = file["rules"][0].clone();
                    file["rules"].as_array_mut().unwrap().push(again);
                }),
            ),
        ] {
            let dir = TestDir::new();
            dir.write(&text);
            let mut store = SitePermissions::load(&dir.0);
            assert!(store.view().rules.is_empty(), "{what}");
            assert_eq!(store.view().error.as_deref(), Some(CORRUPT), "{what}");
            assert_eq!(
                store.level("https://example.com", PermissionTool::Click),
                Level::Ask,
                "{what}"
            );
            // The original is kept under another name, byte for byte.
            let names = dir.names();
            assert_eq!(names.len(), 1, "{what}: {names:?}");
            assert!(
                names[0].starts_with("site-permissions.json.corrupt-"),
                "{what}: {names:?}"
            );
            assert_eq!(
                fs::read_to_string(dir.0.join("ai").join(&names[0])).unwrap(),
                text,
                "{what}"
            );
            // A new rule starts a new file and ends the error.
            store
                .set("https://example.com", PermissionTool::Fill, Level::Deny, 5)
                .unwrap();
            assert_eq!(store.view().error, None, "{what}");
            assert_eq!(dir.names().len(), 2, "{what}");
            let reloaded = SitePermissions::load(&dir.0);
            assert_eq!(reloaded.view(), store.view(), "{what}");
        }

        // The valid file itself loads.
        let dir = TestDir::new();
        dir.write(&valid.to_string());
        let store = SitePermissions::load(&dir.0);
        assert_eq!(store.view().error, None);
        assert_eq!(
            store.level("https://example.com", PermissionTool::Click),
            Level::Allow
        );
        assert_eq!(dir.names(), [FILE_NAME]);
    }

    #[test]
    fn a_failed_save_changes_nothing_and_is_reported() {
        let dir = TestDir::new();
        let mut store = SitePermissions::load(&dir.0);
        store
            .set(
                "https://example.com",
                PermissionTool::Click,
                Level::Allow,
                1,
            )
            .unwrap();
        let before = fs::read(dir.file()).unwrap();
        // A folder in the way of the file: it cannot be replaced.
        fs::remove_file(dir.file()).unwrap();
        fs::create_dir(dir.file()).unwrap();
        let error = store
            .set("https://example.com", PermissionTool::Fill, Level::Allow, 2)
            .unwrap_err();
        assert!(
            error.starts_with("사이트 권한을 저장하지 못했습니다."),
            "{error}"
        );
        assert_eq!(store.view().error.as_deref(), Some(error.as_str()));
        assert_eq!(store.view().rules.len(), 1);
        assert_eq!(
            store.level("https://example.com", PermissionTool::Fill),
            Level::Ask
        );
        assert!(store.clear().is_err());
        assert_eq!(store.view().rules.len(), 1);
        // No temporary file stays behind.
        assert_eq!(dir.names(), [FILE_NAME]);

        // Once the way is free the next change is saved and the error ends.
        fs::remove_dir(dir.file()).unwrap();
        fs::write(dir.file(), before).unwrap();
        store
            .set("https://example.com", PermissionTool::Fill, Level::Allow, 3)
            .unwrap();
        assert_eq!(store.view().error, None);
        assert_eq!(SitePermissions::load(&dir.0).view().rules.len(), 2);

        // A store that found something unreadable in place of its file never
        // writes over it.
        fs::remove_file(dir.file()).unwrap();
        fs::create_dir(dir.file()).unwrap();
        let mut blocked = SitePermissions::load(&dir.0);
        assert_eq!(blocked.view().error.as_deref(), Some(UNREADABLE));
        assert_eq!(
            blocked.set(
                "https://example.com",
                PermissionTool::Click,
                Level::Allow,
                4
            ),
            Err(UNREADABLE.into())
        );
        assert!(dir.file().is_dir());
    }
}
