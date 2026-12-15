//! The agent settings of the account: `<account root>\agent-settings.json`
//! (docs/CEF_R4_PERMISSIONS.md, 1, 2 and 8).
//!
//! ```json
//! {"version": 1, "default_permission_mode": "guard", "follow_up_behavior": "queue",
//!  "permission": {"rules": {"deny": [], "approved": [], "ask": [], "allow": []},
//!                 "file": {"readable_roots": [], "writable_roots": []}}}
//! ```
//!
//! `default_permission_mode` is the mode a new session gets when nothing
//! else says one. `permission` is the account layer of the permission
//! settings: it lies between what a mode brings and what a session
//! remembers. The file is written beside the old one and put in its place
//! in one step. A file that cannot be understood is moved aside as
//! `agent-settings.json.corrupt-<unix ms>` and the defaults are used.
//!
//! Only the user changes these settings: the file is one of the state
//! files no session may write.

use super::model_options::ThinkingLevel;
use super::permission::{same_folder, PermissionConfig, Rule};
use super::session::PermissionMode;
use crate::ai_workspace::replace_file;
use crate::model::{DefaultModel, ModelChoice};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "agent-settings.json";
const VERSION: u32 = 1;
/// Far above any real settings file.
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// The most folders of one list and the most tool rules the settings
/// screen stores.
pub const MAX_FOLDERS: usize = 100;
pub const MAX_TOOL_RULES: usize = 200;
/// The most characters of the name or glob of a tool rule.
pub const MAX_PATTERN_CHARS: usize = 200;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSettings {
    #[serde(skip_serializing_if = "is_auto")]
    pub default_model: DefaultModel,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_model: Option<ModelChoice>,
    pub default_permission_mode: PermissionMode,
    /// What a message sent while a run is going on does when the screen
    /// does not say (docs/CEF_R9_SESSIONS.md, 3).
    pub follow_up_behavior: FollowUpBehavior,
    /// The level of thinking a new conversation starts with; absent when
    /// the user chose none (docs/CEF_R9_SESSIONS.md, 4).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_thinking_level: Option<ThinkingLevel>,
    /// The faster tier for a new conversation; absent when not chosen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_fast_mode: Option<bool>,
    /// Provider-reported total tokens allowed before another model request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_token_budget: Option<NonZeroU32>,
    /// The Windows key of the routine time zone. Absent follows Windows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routine_timezone: Option<String>,
    /// A run that was going on when the application closed goes on at the
    /// next start (docs/CEF_R9_SESSIONS.md, 5). On by default, so the file
    /// has the field only when the user turned it off.
    #[serde(skip_serializing_if = "is_on")]
    pub resume_after_restart: bool,
    #[serde(skip_serializing_if = "is_on")]
    pub notify_needs_attention: bool,
    #[serde(skip_serializing_if = "is_on")]
    pub notify_task_completions: bool,
    #[serde(skip_serializing_if = "is_on")]
    pub notify_routine_completions: bool,
    #[serde(skip_serializing_if = "is_on")]
    pub completion_sound: bool,
    pub permission: PermissionConfig,
}

/// Keep the original settings file format when the model is chosen automatically.
fn is_auto(value: &DefaultModel) -> bool {
    matches!(value, DefaultModel::Auto)
}

fn is_on(value: &bool) -> bool {
    *value
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            default_model: DefaultModel::Auto,
            last_used_model: None,
            default_permission_mode: PermissionMode::default(),
            follow_up_behavior: FollowUpBehavior::default(),
            default_thinking_level: None,
            default_fast_mode: None,
            turn_token_budget: None,
            routine_timezone: None,
            resume_after_restart: true,
            notify_needs_attention: true,
            notify_task_completions: true,
            notify_routine_completions: true,
            completion_sound: true,
            permission: PermissionConfig::default(),
        }
    }
}

/// The setting "follow-up behavior": a message sent while a response is
/// being written waits for the end of the run (`queue`, the default) or
/// goes in at the end of the turn (`steer`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FollowUpBehavior {
    #[default]
    Queue,
    Steer,
}

#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    #[serde(flatten)]
    settings: AgentSettings,
}

/// What a tool rule of the settings screen does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolAction {
    /// Run without confirmation.
    Allow,
    /// Ask before running.
    Ask,
    /// Never run.
    Deny,
}

/// One line of the tool rules of the settings screen: a tool name or glob
/// and what happens to a call of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolRule {
    pub pattern: String,
    pub action: ToolAction,
}

/// The settings as the settings screen shows and changes them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SettingsView {
    pub default_permission_mode: PermissionMode,
    pub follow_up_behavior: FollowUpBehavior,
    pub default_thinking_level: Option<ThinkingLevel>,
    pub default_fast_mode: Option<bool>,
    pub turn_token_budget: Option<NonZeroU32>,
    pub routine_timezone: Option<String>,
    pub resume_after_restart: bool,
    pub notify_needs_attention: bool,
    pub notify_task_completions: bool,
    pub notify_routine_completions: bool,
    pub completion_sound: bool,
    pub readable_roots: Vec<String>,
    pub writable_roots: Vec<String>,
    pub tool_rules: Vec<ToolRule>,
}

/// A change of the settings screen: every field that is given replaces
/// what it names as a whole.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsPatch {
    pub default_model: Option<DefaultModel>,
    pub last_used_model: Option<ModelChoice>,
    pub default_permission_mode: Option<PermissionMode>,
    pub follow_up_behavior: Option<FollowUpBehavior>,
    /// `Some(None)` takes the default back to "not chosen".
    pub default_thinking_level: Option<Option<ThinkingLevel>>,
    pub default_fast_mode: Option<Option<bool>>,
    pub turn_token_budget: Option<Option<NonZeroU32>>,
    pub routine_timezone: Option<Option<String>>,
    pub resume_after_restart: Option<bool>,
    pub notify_needs_attention: Option<bool>,
    pub notify_task_completions: Option<bool>,
    pub notify_routine_completions: Option<bool>,
    pub completion_sound: Option<bool>,
    pub readable_roots: Option<Vec<String>>,
    pub writable_roots: Option<Vec<String>>,
    pub tool_rules: Option<Vec<ToolRule>>,
}

/// Why a change of the settings is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsError {
    /// A folder that is not an absolute path.
    FolderNotAbsolute(String),
    /// A folder that does not exist, or is not a folder.
    FolderMissing(String),
    TooManyFolders,
    PatternEmpty,
    PatternTooLong,
    TooManyRules,
    #[cfg(windows)]
    RoutineTimezoneUnknown(String),
    /// The file could not be written; the settings are what they were.
    Save(String),
}

/// A tool rule without argument matchers: what the settings screen makes.
fn plain_tool(rule: &Rule) -> Option<&str> {
    match rule {
        Rule::Tool { name, args } if args.is_empty() => Some(name),
        _ => None,
    }
}

impl AgentSettings {
    /// The settings for the settings screen. The tool rules are those
    /// without argument matchers, in the order of their patterns; a
    /// pattern that is in more than one list shows with the list that
    /// answers first.
    pub fn view(&self) -> SettingsView {
        let rules = &self.permission.rules;
        let mut tool_rules: Vec<ToolRule> = Vec::new();
        for (list, action) in [
            (&rules.deny, ToolAction::Deny),
            (&rules.ask, ToolAction::Ask),
            (&rules.allow, ToolAction::Allow),
        ] {
            for pattern in list.iter().filter_map(plain_tool) {
                if !tool_rules.iter().any(|known| known.pattern == pattern) {
                    tool_rules.push(ToolRule {
                        pattern: pattern.to_owned(),
                        action,
                    });
                }
            }
        }
        tool_rules.sort_by(|left, right| {
            left.pattern
                .to_lowercase()
                .cmp(&right.pattern.to_lowercase())
                .then_with(|| left.pattern.cmp(&right.pattern))
        });
        SettingsView {
            default_permission_mode: self.default_permission_mode,
            follow_up_behavior: self.follow_up_behavior,
            default_thinking_level: self.default_thinking_level,
            default_fast_mode: self.default_fast_mode,
            turn_token_budget: self.turn_token_budget,
            routine_timezone: self.routine_timezone.clone(),
            resume_after_restart: self.resume_after_restart,
            notify_needs_attention: self.notify_needs_attention,
            notify_task_completions: self.notify_task_completions,
            notify_routine_completions: self.notify_routine_completions,
            completion_sound: self.completion_sound,
            readable_roots: self.permission.file.readable_roots.clone(),
            writable_roots: self.permission.file.writable_roots.clone(),
            tool_rules,
        }
    }

    /// These settings with a change of the settings screen applied. A
    /// folder must be the absolute path of a folder that exists. Rules the
    /// screen does not show (for the browser, the network, or with
    /// argument matchers) stay as they are.
    pub fn with(&self, patch: SettingsPatch) -> Result<Self, SettingsError> {
        let mut next = self.clone();
        if let Some(choice) = patch.default_model {
            next.default_model = choice;
        }
        if let Some(used) = patch.last_used_model {
            next.last_used_model = Some(used);
        }
        if let Some(mode) = patch.default_permission_mode {
            next.default_permission_mode = mode;
        }
        if let Some(behavior) = patch.follow_up_behavior {
            next.follow_up_behavior = behavior;
        }
        if let Some(level) = patch.default_thinking_level {
            next.default_thinking_level = level;
        }
        if let Some(fast) = patch.default_fast_mode {
            next.default_fast_mode = fast;
        }
        if let Some(budget) = patch.turn_token_budget {
            next.turn_token_budget = budget;
        }
        if let Some(zone) = patch.routine_timezone {
            let zone = zone.filter(|key| !key.is_empty());
            #[cfg(windows)]
            if let Some(key) = zone
                .as_ref()
                .filter(|key| crate::local_time::SystemZone::named(key).is_none())
            {
                return Err(SettingsError::RoutineTimezoneUnknown(key.clone()));
            }
            next.routine_timezone = zone;
        }
        if let Some(on) = patch.resume_after_restart {
            next.resume_after_restart = on;
        }
        if let Some(on) = patch.notify_needs_attention {
            next.notify_needs_attention = on;
        }
        if let Some(on) = patch.notify_task_completions {
            next.notify_task_completions = on;
        }
        if let Some(on) = patch.notify_routine_completions {
            next.notify_routine_completions = on;
        }
        if let Some(on) = patch.completion_sound {
            next.completion_sound = on;
        }
        if let Some(folders) = patch.readable_roots {
            next.permission.file.readable_roots = checked_folders(folders)?;
        }
        if let Some(folders) = patch.writable_roots {
            next.permission.file.writable_roots = checked_folders(folders)?;
        }
        if let Some(tool_rules) = patch.tool_rules {
            if tool_rules.len() > MAX_TOOL_RULES {
                return Err(SettingsError::TooManyRules);
            }
            let rules = &mut next.permission.rules;
            for list in [&mut rules.deny, &mut rules.ask, &mut rules.allow] {
                list.retain(|rule| plain_tool(rule).is_none());
            }
            let mut seen: Vec<String> = Vec::new();
            for rule in tool_rules {
                let pattern = rule.pattern.trim().to_owned();
                if pattern.is_empty() {
                    return Err(SettingsError::PatternEmpty);
                }
                if pattern.chars().count() > MAX_PATTERN_CHARS {
                    return Err(SettingsError::PatternTooLong);
                }
                // The last line of a pattern counts.
                if let Some(position) = seen.iter().position(|known| *known == pattern) {
                    seen.remove(position);
                    for list in [&mut rules.deny, &mut rules.ask, &mut rules.allow] {
                        list.retain(|known| plain_tool(known) != Some(pattern.as_str()));
                    }
                }
                seen.push(pattern.clone());
                match rule.action {
                    ToolAction::Deny => rules.deny.push(Rule::tool(pattern)),
                    ToolAction::Ask => rules.ask.push(Rule::tool(pattern)),
                    ToolAction::Allow => rules.allow.push(Rule::tool(pattern)),
                }
            }
        }
        Ok(next)
    }
}

fn checked_folders(folders: Vec<String>) -> Result<Vec<String>, SettingsError> {
    let mut checked: Vec<String> = Vec::new();
    for folder in folders {
        let folder = folder.trim().to_owned();
        let path = Path::new(&folder);
        if folder.is_empty() || folder.contains('\0') || !path.is_absolute() {
            return Err(SettingsError::FolderNotAbsolute(folder));
        }
        if !path.is_dir() {
            return Err(SettingsError::FolderMissing(folder));
        }
        if !checked.iter().any(|known| same_folder(known, &folder)) {
            checked.push(folder);
        }
    }
    if checked.len() > MAX_FOLDERS {
        return Err(SettingsError::TooManyFolders);
    }
    Ok(checked)
}

enum ReadFault {
    Io(io::Error),
    Corrupt,
}

fn read(path: &Path) -> Result<Option<AgentSettings>, ReadFault> {
    let size = match fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ReadFault::Io(error)),
    };
    if size > MAX_FILE_BYTES {
        return Err(ReadFault::Corrupt);
    }
    let bytes = fs::read(path).map_err(ReadFault::Io)?;
    match serde_json::from_slice::<StoredFile>(&bytes) {
        Ok(stored) if stored.version == VERSION => Ok(Some(stored.settings)),
        _ => Err(ReadFault::Corrupt),
    }
}

/// The settings in memory with the file they are kept in.
pub struct SettingsStore {
    directory: PathBuf,
    settings: AgentSettings,
    /// What went wrong with the file, for a log.
    error: Option<String>,
    /// The file could not be read or moved aside: it is never replaced, so
    /// nothing is saved until the next start.
    blocked: bool,
}

impl SettingsStore {
    /// Reads the settings of an account root. A missing file is the
    /// defaults.
    pub fn load(account_root: &Path, now_ms: i64) -> Self {
        let path = account_root.join(FILE_NAME);
        let mut store = Self {
            directory: account_root.to_owned(),
            settings: AgentSettings::default(),
            error: None,
            blocked: false,
        };
        match read(&path) {
            Ok(Some(settings)) => store.settings = settings,
            Ok(None) => {}
            Err(ReadFault::Io(error)) => {
                store.error = Some(format!("{FILE_NAME} could not be read: {error}"));
                store.blocked = true;
            }
            Err(ReadFault::Corrupt) => {
                let aside = path.with_file_name(format!("{FILE_NAME}.corrupt-{now_ms}"));
                // An earlier preserved file of the same name is never
                // replaced.
                if !aside.exists() && fs::rename(&path, &aside).is_ok() {
                    store.error = Some(format!("{FILE_NAME} was not understood and set aside"));
                } else {
                    store.error = Some(format!(
                        "{FILE_NAME} was not understood and could not be moved"
                    ));
                    store.blocked = true;
                }
            }
        }
        store
    }

    pub fn get(&self) -> &AgentSettings {
        &self.settings
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Replaces the settings. The file is written before the new settings
    /// count: on a failure nothing changes.
    pub fn replace(&mut self, settings: AgentSettings) -> Result<(), SettingsError> {
        if settings == self.settings {
            return Ok(());
        }
        if self.blocked {
            return Err(SettingsError::Save(
                self.error.clone().unwrap_or_else(|| "blocked".into()),
            ));
        }
        self.write(&settings)
            .map_err(|error| SettingsError::Save(error.to_string()))?;
        self.settings = settings;
        self.error = None;
        Ok(())
    }

    fn write(&self, settings: &AgentSettings) -> io::Result<()> {
        let bytes = serde_json::to_vec(&StoredFile {
            version: VERSION,
            settings: settings.clone(),
        })
        .map_err(io::Error::other)?;
        fs::create_dir_all(&self.directory)?;
        let target = self.directory.join(FILE_NAME);
        let unique = uuid::Uuid::new_v4().simple().to_string();
        let temporary = self.directory.join(format!("{FILE_NAME}.tmp-{unique}"));
        let written = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .and_then(|mut file| file.write_all(&bytes).and_then(|()| file.sync_all()))
            .and_then(|()| replace_file(&temporary, &target));
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::permission::{ArgMatch, FileSettings, Outside, PermissionRules};
    use crate::agent_rt::test_support::TestDir;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn rule(pattern: &str, action: ToolAction) -> ToolRule {
        ToolRule {
            pattern: pattern.into(),
            action,
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_routine_timezone_setting_round_trips_and_clears() {
        let root = TestDir::new();
        let mut store = SettingsStore::load(root.path(), 1);
        let stored = || {
            serde_json::from_slice::<serde_json::Value>(
                &fs::read(root.path().join(FILE_NAME)).unwrap(),
            )
            .unwrap()
        };
        let set = |routine_timezone| SettingsPatch {
            routine_timezone,
            ..SettingsPatch::default()
        };
        assert_eq!(store.get().view().routine_timezone, None);
        assert!(serde_json::to_value(store.get())
            .unwrap()
            .get("routine_timezone")
            .is_none());
        let chosen = store
            .get()
            .with(set(Some(Some("Korea Standard Time".into()))))
            .unwrap();
        store.replace(chosen.clone()).unwrap();
        assert_eq!(stored()["routine_timezone"], "Korea Standard Time");
        store = SettingsStore::load(root.path(), 2);
        assert_eq!(store.get(), &chosen);
        assert_eq!(
            store.get().view().routine_timezone.as_deref(),
            Some("Korea Standard Time")
        );
        assert_eq!(store.get().with(set(None)).unwrap(), chosen);

        for cleared in [None, Some(String::new())] {
            let next = chosen.with(set(Some(cleared))).unwrap();
            store.replace(next).unwrap();
            assert!(stored().get("routine_timezone").is_none());
            assert_eq!(
                SettingsStore::load(root.path(), 3)
                    .get()
                    .view()
                    .routine_timezone,
                None
            );
            store.replace(chosen.clone()).unwrap();
        }
    }

    #[test]
    fn a_missing_file_is_the_defaults_and_a_saved_one_is_read_back() {
        let root = TestDir::new();
        let account = root.path().join("ai");
        let mut store = SettingsStore::load(&account, 1);
        assert_eq!(store.get(), &AgentSettings::default());
        assert_eq!(store.get().default_permission_mode, PermissionMode::Guard);
        assert_eq!(store.error(), None);
        // Nothing is written for settings that did not change.
        store.replace(AgentSettings::default()).unwrap();
        assert!(!account.exists());

        let folder = root.path().join("shared");
        fs::create_dir_all(&folder).unwrap();
        let next = store
            .get()
            .with(SettingsPatch {
                default_permission_mode: Some(PermissionMode::ReadOnly),
                follow_up_behavior: Some(FollowUpBehavior::Steer),
                readable_roots: Some(vec![folder.to_string_lossy().into_owned()]),
                writable_roots: None,
                tool_rules: Some(vec![rule("mcp__*", ToolAction::Ask)]),
                ..SettingsPatch::default()
            })
            .unwrap();
        store.replace(next.clone()).unwrap();
        assert_eq!(names(&account), [FILE_NAME]);
        let stored: serde_json::Value =
            serde_json::from_slice(&fs::read(account.join(FILE_NAME)).unwrap()).unwrap();
        assert_eq!(
            stored,
            json!({"version": 1, "default_permission_mode": "read-only", "follow_up_behavior": "steer",
                "permission": {
                    "rules": {"deny": [], "approved": [], "allow": [],
                        "ask": [{"type": "tool", "name": "mcp__*"}]},
                    "file": {"readable_roots": [folder.to_string_lossy()],
                        "writable_roots": []}}})
        );
        let again = SettingsStore::load(&account, 2);
        assert_eq!(again.get(), &next);
        assert_eq!(again.error(), None);
    }

    #[test]
    fn default_and_last_used_models_round_trip_independently() {
        let root = TestDir::new();
        let file = root.path().join(FILE_NAME);
        for input in [
            json!({"version": 1}),
            json!({"version": 1, "default_model": "auto"}),
        ] {
            fs::write(&file, input.to_string()).unwrap();
            let store = SettingsStore::load(root.path(), 1);
            assert_eq!(store.error(), None);
            assert_eq!(store.get().default_model, DefaultModel::Auto);
        }

        let fixed = DefaultModel::Fixed(ModelChoice {
            provider: crate::ai::Provider::OpenAiApi,
            model: "fixed-model".into(),
        });
        let last = ModelChoice {
            provider: crate::ai::Provider::OpenAiCodex,
            model: "last-model".into(),
        };
        let mut store = SettingsStore::load(root.path(), 1);
        for (default_model, last_used_model) in [
            (fixed.clone(), None),
            (fixed, Some(last.clone())),
            (DefaultModel::Auto, Some(last)),
        ] {
            let next = AgentSettings {
                default_model,
                last_used_model,
                ..AgentSettings::default()
            };
            store.replace(next.clone()).unwrap();
            let stored: serde_json::Value =
                serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            assert_eq!(
                stored.get("default_model").is_some(),
                matches!(next.default_model, DefaultModel::Fixed(_))
            );
            assert_eq!(
                stored.get("last_used_model").is_some(),
                next.last_used_model.is_some()
            );
            store = SettingsStore::load(root.path(), 2);
            assert_eq!(store.error(), None);
            assert_eq!(store.get(), &next);
        }
    }

    #[test]
    fn a_file_that_is_not_understood_is_set_aside_and_the_defaults_are_used() {
        for content in [
            "{ broken".to_owned(),
            json!({"version": 2, "default_permission_mode": "guard"}).to_string(),
            json!({"version": 1, "default_permission_mode": "everything"}).to_string(),
            json!({"version": 1, "permission": {"rules": {"deny": [{"type": "computer"}]}}})
                .to_string(),
        ] {
            let root = TestDir::new();
            fs::write(root.path().join(FILE_NAME), &content).unwrap();
            let mut store = SettingsStore::load(root.path(), 77);
            assert_eq!(store.get(), &AgentSettings::default(), "{content}");
            assert!(store.error().is_some());
            assert_eq!(
                names(root.path()),
                [format!("{FILE_NAME}.corrupt-77")],
                "{content}"
            );
            // The store works from here on.
            let next = AgentSettings {
                default_permission_mode: PermissionMode::FullAccess,
                ..AgentSettings::default()
            };
            store.replace(next.clone()).unwrap();
            assert_eq!(SettingsStore::load(root.path(), 78).get(), &next);
        }
        // A kept copy of the same name is never replaced: nothing is saved.
        let root = TestDir::new();
        fs::write(root.path().join(FILE_NAME), "{ broken").unwrap();
        fs::write(root.path().join(format!("{FILE_NAME}.corrupt-5")), "kept").unwrap();
        let mut store = SettingsStore::load(root.path(), 5);
        let next = AgentSettings {
            default_permission_mode: PermissionMode::FullAccess,
            ..AgentSettings::default()
        };
        assert!(matches!(store.replace(next), Err(SettingsError::Save(_))));
        assert_eq!(store.get(), &AgentSettings::default());
        assert_eq!(
            fs::read_to_string(root.path().join(FILE_NAME)).unwrap(),
            "{ broken"
        );
        // A file without the newer fields is read with the defaults.
        let root = TestDir::new();
        fs::write(root.path().join(FILE_NAME), "{\"version\":1}").unwrap();
        let store = SettingsStore::load(root.path(), 1);
        assert_eq!(store.get(), &AgentSettings::default());
        assert_eq!(store.error(), None);
    }

    #[test]
    fn notification_settings_round_trip_and_only_off_values_are_stored() {
        let root = TestDir::new();
        let file = root.path().join(FILE_NAME);
        fs::write(&file, r#"{"version":1}"#).unwrap();
        let mut store = SettingsStore::load(root.path(), 1);
        let defaults = store.get().view();
        assert!(defaults.notify_needs_attention);
        assert!(defaults.notify_task_completions);
        assert!(defaults.notify_routine_completions);
        assert!(defaults.completion_sound);

        let off = store
            .get()
            .with(SettingsPatch {
                notify_needs_attention: Some(false),
                notify_task_completions: Some(false),
                notify_routine_completions: Some(false),
                completion_sound: Some(false),
                ..SettingsPatch::default()
            })
            .unwrap();
        store.replace(off.clone()).unwrap();
        let mut store = SettingsStore::load(root.path(), 2);
        assert_eq!(store.get(), &off);
        let on = store
            .get()
            .with(SettingsPatch {
                notify_task_completions: Some(true),
                ..SettingsPatch::default()
            })
            .unwrap();
        store.replace(on.clone()).unwrap();
        let stored: serde_json::Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        assert!(stored.get("notify_task_completions").is_none());
        for key in [
            "notify_needs_attention",
            "notify_routine_completions",
            "completion_sound",
        ] {
            assert_eq!(stored[key], false, "{key}");
        }
        assert_eq!(SettingsStore::load(root.path(), 3).get(), &on);
    }

    #[test]
    fn the_settings_screen_changes_only_the_fields_it_gives() {
        let root = TestDir::new();
        let one = root.path().join("one");
        let two = root.path().join("two");
        fs::create_dir_all(&one).unwrap();
        fs::create_dir_all(&two).unwrap();
        fs::write(root.path().join("file.txt"), b"x").unwrap();
        let text = |path: &Path| path.to_string_lossy().into_owned();
        // What a hand-written file holds besides the rules of the screen.
        let base = AgentSettings {
            default_permission_mode: PermissionMode::Guard,
            follow_up_behavior: FollowUpBehavior::Queue,
            default_thinking_level: None,
            default_fast_mode: None,
            resume_after_restart: true,
            permission: PermissionConfig {
                rules: PermissionRules {
                    deny: vec![
                        Rule::Network {
                            url: "*.internal".into(),
                        },
                        Rule::tool("bash"),
                    ],
                    approved: vec![Rule::tool("kept")],
                    ask: vec![Rule::Tool {
                        name: "bash".into(),
                        args: BTreeMap::from([("command".into(), ArgMatch::Eq(json!("ls")))]),
                    }],
                    allow: vec![Rule::tool("read_file"), Rule::tool("bash")],
                    default: None,
                },
                file: FileSettings {
                    readable_roots: vec![text(&one)],
                    writable_roots: Vec::new(),
                    outside_read: Some(Outside::Deny),
                    outside_write: None,
                },
            },
            ..AgentSettings::default()
        };
        // `bash` is in two lists: the one that answers first shows.
        assert_eq!(
            base.view(),
            SettingsView {
                default_permission_mode: PermissionMode::Guard,
                follow_up_behavior: FollowUpBehavior::Queue,
                default_thinking_level: None,
                default_fast_mode: None,
                turn_token_budget: None,
                routine_timezone: None,
                resume_after_restart: true,
                notify_needs_attention: true,
                notify_task_completions: true,
                notify_routine_completions: true,
                completion_sound: true,
                readable_roots: vec![text(&one)],
                writable_roots: Vec::new(),
                tool_rules: vec![
                    rule("bash", ToolAction::Deny),
                    rule("read_file", ToolAction::Allow)
                ],
            }
        );
        assert_eq!(
            serde_json::to_value(base.view()).unwrap(),
            json!({"default_permission_mode": "guard", "follow_up_behavior": "queue",
                "default_thinking_level": null, "default_fast_mode": null, "turn_token_budget": null, "routine_timezone": null,
                "resume_after_restart": true,
                "notify_needs_attention": true, "notify_task_completions": true,
                "notify_routine_completions": true, "completion_sound": true,
                "readable_roots": [text(&one)],
                "writable_roots": [],
                "tool_rules": [{"pattern": "bash", "action": "deny"},
                    {"pattern": "read_file", "action": "allow"}]})
        );

        // Nothing given: nothing changes.
        assert_eq!(base.with(SettingsPatch::default()).unwrap(), base);
        // The mode alone.
        let moded = base
            .with(SettingsPatch {
                default_permission_mode: Some(PermissionMode::FullAccess),
                ..SettingsPatch::default()
            })
            .unwrap();
        assert_eq!(moded.default_permission_mode, PermissionMode::FullAccess);
        assert_eq!(moded.permission, base.permission);

        // The tool rules as a whole; everything the screen does not show
        // stays.
        let ruled = base
            .with(SettingsPatch {
                tool_rules: Some(vec![
                    rule(" write_file ", ToolAction::Ask),
                    rule("mcp__*", ToolAction::Deny),
                    rule("Get_time", ToolAction::Allow),
                    // The same pattern again: the last line counts.
                    rule("write_file", ToolAction::Allow),
                ]),
                ..SettingsPatch::default()
            })
            .unwrap();
        assert_eq!(
            ruled.view().tool_rules,
            [
                rule("Get_time", ToolAction::Allow),
                rule("mcp__*", ToolAction::Deny),
                rule("write_file", ToolAction::Allow)
            ]
        );
        let rules = &ruled.permission.rules;
        assert_eq!(
            rules.deny,
            [
                Rule::Network {
                    url: "*.internal".into()
                },
                Rule::tool("mcp__*")
            ]
        );
        assert_eq!(rules.approved, [Rule::tool("kept")]);
        assert_eq!(rules.ask, base.permission.rules.ask);
        assert_eq!(
            rules.allow,
            [Rule::tool("Get_time"), Rule::tool("write_file")]
        );
        assert_eq!(ruled.permission.file, base.permission.file);
        assert_eq!(
            base.with(SettingsPatch {
                tool_rules: Some(Vec::new()),
                ..SettingsPatch::default()
            })
            .unwrap()
            .view()
            .tool_rules,
            []
        );

        // The folders: absolute paths of folders that exist, once each.
        let foldered = base
            .with(SettingsPatch {
                readable_roots: Some(Vec::new()),
                writable_roots: Some(vec![
                    format!("  {}  ", text(&two)),
                    text(&one),
                    text(&two).to_uppercase(),
                ]),
                ..SettingsPatch::default()
            })
            .unwrap();
        assert!(foldered.permission.file.readable_roots.is_empty());
        assert_eq!(
            foldered.permission.file.writable_roots.len(),
            if cfg!(windows) { 2 } else { 3 }
        );
        assert_eq!(foldered.permission.file.writable_roots[0], text(&two));
        assert_eq!(foldered.permission.file.outside_read, Some(Outside::Deny));
        let folders = |folders: Vec<String>| {
            base.with(SettingsPatch {
                readable_roots: Some(folders),
                ..SettingsPatch::default()
            })
        };
        assert_eq!(
            folders(vec!["relative\\path".into()]),
            Err(SettingsError::FolderNotAbsolute("relative\\path".into()))
        );
        assert_eq!(
            folders(vec![" ".into()]),
            Err(SettingsError::FolderNotAbsolute(String::new()))
        );
        let missing = text(&root.path().join("missing"));
        assert_eq!(
            folders(vec![text(&one), missing.clone()]),
            Err(SettingsError::FolderMissing(missing))
        );
        let a_file = text(&root.path().join("file.txt"));
        assert_eq!(
            folders(vec![a_file.clone()]),
            Err(SettingsError::FolderMissing(a_file))
        );

        // Rules that cannot be stored.
        let rules = |rules: Vec<ToolRule>| {
            base.with(SettingsPatch {
                tool_rules: Some(rules),
                ..SettingsPatch::default()
            })
        };
        assert_eq!(
            rules(vec![rule("  ", ToolAction::Ask)]),
            Err(SettingsError::PatternEmpty)
        );
        assert_eq!(
            rules(vec![rule(
                &"x".repeat(MAX_PATTERN_CHARS + 1),
                ToolAction::Ask
            )]),
            Err(SettingsError::PatternTooLong)
        );
        assert_eq!(
            rules(
                (0..=MAX_TOOL_RULES)
                    .map(|n| rule(&format!("t{n}"), ToolAction::Ask))
                    .collect()
            ),
            Err(SettingsError::TooManyRules)
        );
        // What the screen sends is read with these names only.
        assert_eq!(
            serde_json::from_value::<ToolRule>(json!({"pattern": "a", "action": "ask"})).unwrap(),
            rule("a", ToolAction::Ask)
        );
        assert!(
            serde_json::from_value::<ToolRule>(json!({"pattern": "a", "action": "run"})).is_err()
        );
        assert!(serde_json::from_value::<ToolRule>(
            json!({"pattern": "a", "action": "ask", "args": {}})
        )
        .is_err());
    }
}
