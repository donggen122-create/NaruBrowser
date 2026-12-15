//! Skills in the runtime (docs/CEF_R7_SKILLS.md, 3): the list the prompt
//! carries, the record of a `SKILL.md` the model has read, and the notice
//! that points the model at skills a message or a page calls for.
//!
//! What a skill says is somebody's text. The prompt gets only the name and
//! the description, cleaned and limited; the body reaches the model through
//! `read_file`, as the data of a tool result.

use super::paths::compare_key;
use super::prompt::SkillListing;
use super::runtime::State;
use super::session::{valid_id, PROJECTS_DIR};
use super::tools::mcp::SkillEntry;
use super::transcript::{ContentPart, MessageNote};
use crate::skill_store::{self, Root, Skill, SkillCache, SkillDraft, Source};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

/// The kind of the system message that names skills.
pub const SITE_SKILL_KIND: &str = "site_skill";

/// Most skills the prompt lists.
const MAX_LISTED: usize = 100;
/// Longest name and description in the prompt, in characters.
const MAX_NAME_CHARS: usize = 64;
const MAX_DESCRIPTION_CHARS: usize = 300;
/// A path longer than this is not listed (cutting it would break it).
const MAX_PATH_CHARS: usize = 400;
/// Most notice signatures a session remembers.
const MAX_SENT_SIGNATURES: usize = 200;
/// Skills that are not offered to this runtime (docs/CEF_R7_SKILLS.md, 2:
/// the names blocked in a secret mode; there are no such skills yet).
const EXCLUDED: [&str; 0] = [];

const NOTICE_INTRO: &str = "Skill documents that may apply to this task are listed below, as \
    `name: path`. If one fits, read it with `read_file` before you go on and follow it; if none \
    fits, ignore this note.";

/// The folders skills are read from, and the list kept for five seconds.
pub(super) struct SkillHost {
    builtin: PathBuf,
    user: PathBuf,
    /// `<account root>\projects`: a session whose working folder is directly
    /// in it is a project session.
    projects: PathBuf,
    caches: Mutex<HashMap<String, SkillCache>>,
}

impl SkillHost {
    pub fn new(account_root: &Path) -> Self {
        let skills = account_root.join("skills");
        Self {
            builtin: skills.join("builtin"),
            user: skills.join("user"),
            projects: account_root.join(PROJECTS_DIR),
            caches: Mutex::new(HashMap::new()),
        }
    }

    fn roots(&self, cwd: &Path) -> (String, Vec<Root>) {
        let mut roots = Vec::new();
        let mut key = String::new();
        let in_projects = cwd
            .parent()
            .is_some_and(|parent| compare_key(parent) == compare_key(&self.projects));
        if in_projects {
            key = compare_key(cwd);
            roots.push(Root {
                path: cwd.join(".agents").join("skills"),
                source: Source::Project,
            });
        }
        roots.push(Root {
            path: self.builtin.clone(),
            source: Source::Builtin,
        });
        roots.push(Root {
            path: self.user.clone(),
            source: Source::User,
        });
        (key, roots)
    }

    /// Every skill that loads for a session with this working folder.
    pub fn skills(&self, cwd: &Path) -> Vec<Skill> {
        let (key, roots) = self.roots(cwd);
        let mut caches = self
            .caches
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        caches
            .entry(key)
            .or_default()
            .get(Instant::now(), || {
                skill_store::scan(&roots, &HashSet::new())
            })
            .to_vec()
    }
}

impl SkillHost {
    /// Drops every kept list: after the skills of the account changed, the
    /// next prompt and the next notice read them again.
    fn changed(&self) {
        self.caches
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
    }

    fn account_roots(&self) -> [Root; 2] {
        [
            Root {
                path: self.builtin.clone(),
                source: Source::Builtin,
            },
            Root {
                path: self.user.clone(),
                source: Source::User,
            },
        ]
    }
}

const NOT_LISTED: &str = "목록에 없는 스킬입니다. 목록을 새로 고친 뒤 다시 해 주세요.";
const BUILTIN_READ_ONLY: &str = "내장 스킬은 고치거나 지울 수 없습니다. 복제해서 고치세요.";
const ONLY_BUILTIN: &str = "내장 스킬만 복제할 수 있습니다.";
const ONLY_FOLDERS: &str = "폴더 형식의 스킬만 다룰 수 있습니다.";
const NOT_DIRECTLY_BELOW: &str = "스킬 폴더 바로 아래에 있는 스킬만 다룰 수 있습니다.";
const NO_PROJECT: &str = "프로젝트를 찾을 수 없습니다.";
const READ_FAILED: &str = "스킬 파일을 읽지 못했습니다";
/// Most files `ai_skills_read` names.
const MAX_LISTED_FILES: usize = 200;

/// The management of the skills of the account (docs/CEF_R7_SKILLS.md, 4):
/// what the commands `ai_skills_*` do. A skill is named by the path of its
/// `SKILL.md`, and a path counts only when a fresh scan of the two folders
/// of the account has a skill with exactly that path. After every change the
/// lists the runtime keeps are dropped.
pub struct SkillAdmin<'a> {
    host: &'a SkillHost,
}

impl<'a> SkillAdmin<'a> {
    pub(super) fn new(host: &'a SkillHost) -> Self {
        Self { host }
    }

    fn scan(&self) -> Vec<Skill> {
        let mut skills = skill_store::scan(&self.host.account_roots(), &HashSet::new());
        skills.sort_by(|a, b| {
            skill_store::name_key(&a.name)
                .cmp(&skill_store::name_key(&b.name))
                .then_with(|| skill_store::path_key(&a.path).cmp(&skill_store::path_key(&b.path)))
        });
        skills
    }

    /// The skill of a fresh scan whose `SKILL.md` is exactly at `path`.
    fn find(&self, path: &str) -> Result<Skill, String> {
        let key = skill_store::path_key(Path::new(path));
        self.scan()
            .into_iter()
            .find(|skill| skill_store::path_key(&skill.path) == key)
            .ok_or_else(|| NOT_LISTED.to_owned())
    }

    /// The folder `skill` lies in when it is a folder skill directly below
    /// the root of its source: the store names a skill by that folder's name.
    fn root_of(&self, skill: &Skill) -> Result<&Path, String> {
        let root = match skill.source {
            Source::Builtin => &self.host.builtin,
            Source::User => &self.host.user,
            Source::Project => return Err(NOT_LISTED.into()),
        };
        if skill.single_file {
            return Err(ONLY_FOLDERS.into());
        }
        let expected = root.join(&skill.folder_name);
        if skill_store::path_key(&skill.folder) != skill_store::path_key(&expected) {
            return Err(NOT_DIRECTLY_BELOW.into());
        }
        Ok(root)
    }

    fn done(&self, result: Result<Value, String>) -> Result<Value, String> {
        if result.is_ok() {
            self.host.changed();
        }
        result
    }

    /// `ai_skills_list`.
    pub fn list(&self) -> Value {
        skills_value(&self.scan(), None)
    }

    /// `ai_skills_list` of one project: only the skills of the project's own
    /// `.agents\skills`, read-only. The caller has checked that `project_id`
    /// is a registered project.
    pub fn list_project(&self, project_id: &str) -> Result<Value, String> {
        Ok(skills_value(&self.scan_project(project_id)?, Some(project_id)))
    }

    /// `ai_skills_read` of one project's skill: the path counts only when a
    /// fresh scan of that project's folder has a skill with exactly it.
    pub fn read_project(&self, project_id: &str, path: &str) -> Result<Value, String> {
        let key = skill_store::path_key(Path::new(path));
        let skill = self
            .scan_project(project_id)?
            .into_iter()
            .find(|skill| skill_store::path_key(&skill.path) == key)
            .ok_or_else(|| NOT_LISTED.to_owned())?;
        read_value(&skill)
    }

    /// The skills of `<account>\projects\<id>\.agents\skills`. The id is a
    /// folder name, and neither the project folder nor `.agents` nor `skills`
    /// may be a link: a project cannot reach outside its own folder.
    fn scan_project(&self, project_id: &str) -> Result<Vec<Skill>, String> {
        if !valid_id(project_id) {
            return Err(NO_PROJECT.into());
        }
        let folder = self.host.projects.join(project_id);
        let agents = folder.join(".agents");
        let root = agents.join("skills");
        for part in [&self.host.projects, &folder, &agents, &root] {
            match fs::symlink_metadata(part) {
                Ok(meta) if skill_store::is_link(&meta) || !meta.is_dir() => return Ok(Vec::new()),
                Ok(_) => {}
                Err(_) => return Ok(Vec::new()),
            }
        }
        let mut skills = skill_store::scan(
            &[Root {
                path: root,
                source: Source::Project,
            }],
            &HashSet::new(),
        );
        skills.sort_by(|a, b| {
            skill_store::name_key(&a.name)
                .cmp(&skill_store::name_key(&b.name))
                .then_with(|| skill_store::path_key(&a.path).cmp(&skill_store::path_key(&b.path)))
        });
        Ok(skills)
    }

    /// `ai_skills_read`.
    pub fn read(&self, path: &str) -> Result<Value, String> {
        read_value(&self.find(path)?)
    }

    /// `ai_skills_create`: the skill is switched on.
    pub fn create(&self, draft: SkillDraft) -> Result<Value, String> {
        let draft = SkillDraft {
            enabled: true,
            ..draft
        };
        let saved = skill_store::create_user_skill(&self.host.user, &draft);
        self.done(saved.map(|saved| json!({"path": saved.path.to_string_lossy()})))
    }

    /// `ai_skills_update`: a skill of the user's; whether it is switched on
    /// stays as it is.
    pub fn update(&self, path: &str, draft: SkillDraft) -> Result<Value, String> {
        let skill = self.find(path)?;
        if skill.source != Source::User {
            return Err(BUILTIN_READ_ONLY.into());
        }
        self.root_of(&skill)?;
        let draft = SkillDraft {
            enabled: skill.enabled,
            ..draft
        };
        let saved = skill_store::edit_user_skill(&self.host.user, &skill.folder_name, &draft);
        self.done(saved.map(|saved| json!({"path": saved.path.to_string_lossy()})))
    }

    /// `ai_skills_duplicate`: a built-in skill, into a skill of the user's.
    pub fn duplicate(&self, path: &str) -> Result<Value, String> {
        let skill = self.find(path)?;
        if skill.source != Source::Builtin {
            return Err(ONLY_BUILTIN.into());
        }
        self.root_of(&skill)?;
        let saved =
            skill_store::duplicate_builtin(&self.host.builtin, &self.host.user, &skill.folder_name);
        self.done(saved.map(|saved| json!({"path": saved.path.to_string_lossy()})))
    }

    /// `ai_skills_import`: the caller has made sure the folder is one the
    /// user picked.
    pub fn import(&self, folder: &Path) -> Result<Value, String> {
        let saved = skill_store::import_folder(folder, &self.host.user);
        self.done(saved.map(|saved| json!({"path": saved.path.to_string_lossy()})))
    }

    /// `ai_skills_delete`: a skill of the user's.
    pub fn delete(&self, path: &str) -> Result<Value, String> {
        let skill = self.find(path)?;
        if skill.source != Source::User {
            return Err(BUILTIN_READ_ONLY.into());
        }
        self.root_of(&skill)?;
        let deleted = skill_store::delete_user_skill(&self.host.user, &skill.folder_name);
        self.done(deleted.map(|()| json!({})))
    }

    /// `ai_skills_enable`: a skill of the user's or a built-in one.
    pub fn enable(&self, path: &str, enabled: bool) -> Result<Value, String> {
        let skill = self.find(path)?;
        let root = self.root_of(&skill)?;
        let changed = skill_store::set_enabled(root, &skill.folder_name, enabled);
        self.done(changed.map(|_| json!({})))
    }
}

fn skills_value(skills: &[Skill], project_id: Option<&str>) -> Value {
    let skills: Vec<Value> = skills
        .iter()
        .map(|skill| {
            let mut row = json!({
                "name": skill.name,
                "description": skill.description,
                "icon": skill.icon,
                "enabled": skill.enabled,
                "source": match skill.source { Source::Builtin => "builtin", Source::User => "user", Source::Project => "project" },
                "internal": skill.internal,
                "site_specific": skill.site_specific,
                "single_file": skill.single_file,
                "overrides": (skill.overrides == Some(Source::Builtin)).then_some("builtin"),
                "keywords": skill.keywords,
                "websites": skill.urls,
                "path": skill.path.to_string_lossy(),
                "folder": skill.folder.to_string_lossy(),
                "changed_ms": skill_store::changed_ms(skill).unwrap_or(0),
            });
            if let Some(id) = project_id {
                row["project_id"] = json!(id);
            }
            row
        })
        .collect();
    json!({ "skills": skills })
}

fn read_value(skill: &Skill) -> Result<Value, String> {
    let text = read_skill_file(&skill.path)?;
    let body = skill_store::parse_skill_md(&text).map_or_else(|| text.clone(), |p| p.body);
    let (files, truncated) = if skill.single_file {
        (Vec::new(), false)
    } else {
        files_beside(&skill.folder)
    };
    let files: Vec<Value> = files
        .into_iter()
        .map(|(path, bytes)| json!({"path": path, "bytes": bytes}))
        .collect();
    Ok(json!({"text": text, "body": body, "files": files, "files_truncated": truncated}))
}

/// The text of a `SKILL.md`: a regular file, not a link, within the limit.
fn read_skill_file(path: &Path) -> Result<String, String> {
    let fail = |error: &dyn std::fmt::Display| format!("{READ_FAILED}: {error}");
    let meta = fs::symlink_metadata(path).map_err(|error| fail(&error))?;
    if !meta.is_file() || skill_store::is_link(&meta) {
        return Err(fail(&"일반 파일이 아닙니다."));
    }
    let max = skill_store::MAX_SKILL_FILE_BYTES;
    if meta.len() > max {
        return Err(fail(&"파일이 너무 큽니다."));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(max + 1).read_to_end(&mut bytes))
        .map_err(|error| fail(&error))?;
    if bytes.len() as u64 > max {
        return Err(fail(&"파일이 너무 큽니다."));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The files of a skill folder, as `(path with "/" below the folder, bytes)`
/// sorted by path, at most [`MAX_LISTED_FILES`]; and whether there were more.
/// Links are not followed and not listed.
fn files_beside(folder: &Path) -> (Vec<(String, u64)>, bool) {
    let mut files: Vec<(String, u64)> = Vec::new();
    let mut stack = vec![(folder.to_path_buf(), String::new(), 0usize)];
    let mut seen = 0usize;
    let mut cut = false;
    while let Some((dir, prefix, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > skill_store::MAX_WALK_ENTRIES {
                cut = true;
                break;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            let shown = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if kind.is_dir() {
                if depth < skill_store::MAX_SCAN_DEPTH {
                    stack.push((entry.path(), format!("{shown}/"), depth + 1));
                }
            } else if kind.is_file() {
                let bytes = entry.metadata().map_or(0, |meta| meta.len());
                files.push((shown, bytes));
            }
        }
        if cut {
            break;
        }
    }
    files.sort_by_key(|(path, _)| path.to_lowercase());
    let truncated = cut || files.len() > MAX_LISTED_FILES;
    files.truncate(MAX_LISTED_FILES);
    (files, truncated)
}

/// A text for the prompt: control characters and runs of white space become
/// one space, `<` is written `&lt;` (so a text cannot close the block), and
/// it is cut to `max` characters.
fn clean(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    let mut pending_space = false;
    for c in text.chars() {
        if c.is_whitespace() || c.is_control() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= max {
            out.push('…');
            return out;
        }
        if c == '<' {
            out.push_str("&lt;");
        } else {
            out.push(c);
        }
        count += 1;
    }
    out
}

/// The skills of the prompt list: switched on, not for one site, not
/// internal. The path is kept as it is or the skill is left out.
pub(super) fn listing(skills: &[Skill]) -> Vec<SkillListing> {
    skill_store::catalog(skills, &EXCLUDED)
        .into_iter()
        .filter_map(|entry| {
            let path = entry.path.to_string_lossy().into_owned();
            let usable = path.chars().count() <= MAX_PATH_CHARS
                && !path.chars().any(|c| c.is_control() || c == '<');
            usable.then(|| SkillListing {
                name: clean(&entry.name, MAX_NAME_CHARS),
                description: clean(&entry.description, MAX_DESCRIPTION_CHARS),
                path,
                builtin: entry.source == Source::Builtin,
            })
        })
        .filter(|skill| !skill.name.is_empty())
        .take(MAX_LISTED)
        .collect()
}

/// Most skills `search_tools` looks through, and most keywords of one.
const MAX_SEARCHED: usize = 500;
const MAX_KEYWORDS: usize = 20;
const MAX_KEYWORD_CHARS: usize = 40;

/// The skills `search_tools` finds (docs/CEF_R12_TOOLS.md, 1): switched on,
/// not internal and not excluded; a skill for one site is in, unlike in the
/// prompt list. The texts are cleaned like those of the list; the path is
/// kept as it is or the skill is left out.
pub(super) fn search_entries(skills: &[Skill]) -> Vec<SkillEntry> {
    skills
        .iter()
        .filter(|skill| skill.enabled && !skill.internal)
        .filter(|skill| {
            !EXCLUDED
                .iter()
                .any(|name| skill_store::name_key(name) == skill_store::name_key(&skill.name))
        })
        .filter_map(|skill| {
            let path = skill.path.to_string_lossy().into_owned();
            let usable = path.chars().count() <= MAX_PATH_CHARS
                && !path.chars().any(|c| c.is_control() || c == '<');
            let name = clean(&skill.name, MAX_NAME_CHARS);
            (usable && !name.is_empty()).then(|| SkillEntry {
                name,
                description: clean(&skill.description, MAX_DESCRIPTION_CHARS),
                keywords: skill
                    .keywords
                    .iter()
                    .map(|keyword| clean(keyword, MAX_KEYWORD_CHARS))
                    .filter(|keyword| !keyword.is_empty())
                    .take(MAX_KEYWORDS)
                    .collect(),
                path,
            })
        })
        .take(MAX_SEARCHED)
        .collect()
}

/// The skill whose `SKILL.md` a `read_file` result is about, from the path
/// it shows.
pub(super) fn skill_read<'a>(skills: &'a [Skill], details: &Value) -> Option<&'a Skill> {
    let shown = details.get("path")?.as_str()?;
    let key = skill_store::path_key(Path::new(shown));
    skills
        .iter()
        .find(|skill| skill_store::path_key(&skill.path) == key)
}

/// Resolve against the same precedence, enablement and read record used by the session.
pub(super) fn allows_page_script(
    catalog: &[Skill],
    read: &[String],
    name: &str,
    script: &str,
    page_url: &str,
) -> bool {
    catalog.iter().any(|skill| {
        skill.enabled
            && skill.name == name
            && skill.page_scripts.iter().any(|declared| declared == script)
            && read.contains(&skill_store::path_key(&skill.path))
            && (!skill.site_specific
                || url::Url::parse(page_url).is_ok_and(|url| {
                    skill
                        .urls
                        .iter()
                        .any(|pattern| skill_store::url_score(pattern, &url).is_some())
                }))
    })
}

/// Puts a skill that was read into the session. `true` when it was not
/// there yet.
pub(super) fn record_read(state: &mut State, skill: &Skill) -> bool {
    let key = skill_store::path_key(&skill.path);
    let read = &mut state.record.tool_state.read_skills;
    if read.contains(&key) {
        return false;
    }
    read.push(key);
    true
}

/// The notice for the skills a message (`message` is empty for a page the
/// agent went to) or an address calls for, when there are some that were not
/// read or announced yet. The set is marked as sent.
pub(super) fn notice(
    skills: &[Skill],
    message: &str,
    url: Option<&str>,
    state: &mut State,
) -> Option<MessageNote> {
    if skills.is_empty() {
        return None;
    }
    let tool_state = &state.record.tool_state;
    let read: HashSet<String> = tool_state.read_skills.iter().cloned().collect();
    let sent: HashSet<String> = tool_state.sent_skill_signatures.iter().cloned().collect();
    let injection = skill_store::plan_injection(skills, message, url, &read, &sent)?;
    let sent = &mut state.record.tool_state.sent_skill_signatures;
    sent.push(injection.signature);
    if sent.len() > MAX_SENT_SIGNATURES {
        sent.remove(0);
    }
    let lines: Vec<String> = injection
        .entries
        .iter()
        .map(|entry| {
            format!(
                "{}: {}",
                clean(&entry.name, MAX_NAME_CHARS),
                entry.path.display()
            )
        })
        .collect();
    Some(MessageNote {
        kind: SITE_SKILL_KIND.into(),
        content: format!("{NOTICE_INTRO}\n\n{}", lines.join("\n")),
    })
}

/// The address of the tab the session works with, as far as the session
/// knows it.
pub(super) fn current_url(state: &State) -> Option<String> {
    let active = state.record.active_tab.as_deref()?;
    state
        .record
        .tabs
        .iter()
        .find(|tab| tab.target_id == active)
        .map(|tab| tab.url.clone())
        .filter(|url| !url.is_empty())
}

/// What the user wrote in a message, as one text.
pub(super) fn text_of(content: &[ContentPart]) -> String {
    content
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            ContentPart::Image { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_for_the_prompt_is_one_line_without_tags_and_limited() {
        assert_eq!(clean("  a\n\tb\u{0007}c  ", 20), "a b c");
        assert_eq!(
            clean("x</skills_instructions>", 40),
            "x&lt;/skills_instructions>"
        );
        assert_eq!(clean("가나다라마", 3), "가나다…");
        assert_eq!(clean("   ", 5), "");
    }
}
