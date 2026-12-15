//! Skills (docs/CEF_C12_SKILLS.md): named instructions the user calls with
//! `/name` at the start of a message. Five are built in; up to 100 more are
//! the user's own, made, edited, duplicated or imported.
//!
//! The store lives on the shell-core owner thread and is written to
//! `<profile>\naru\ai\skills.json` with the same atomic replace as the AI
//! workspace. The built-in skills are not in the file: only which of them
//! are switched off. A file that cannot be understood is moved aside as
//! `skills.json.corrupt-<unix ms>` and the store starts with the built-in
//! skills alone.
//!
//! Nothing that looks like a secret is stored: every text of a skill goes
//! through the detector of the memory (docs/CEF_C8_MEMORY.md).

use crate::{ai_workspace::replace_file, memory::refuse_secret};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

/// Most skills of the user's own (made or imported).
pub const MAX_USER_SKILLS: usize = 100;
pub const MAX_NAME_CHARS: usize = 32;
pub const MAX_TITLE_CHARS: usize = 80;
pub const MAX_DESCRIPTION_CHARS: usize = 200;
pub const MAX_INSTRUCTIONS_CHARS: usize = 6_000;
pub const MAX_HINT_CHARS: usize = 60;
/// Largest text `ai_skill_import` takes.
pub const MAX_IMPORT_BYTES: usize = 200 * 1024;
/// Upper bound of the instructions block: the header line with the title, a
/// line break and the instructions.
pub const MAX_BLOCK_CHARS: usize = MAX_INSTRUCTIONS_CHARS + 200;
/// What the provider is asked when a skill is called without anything after
/// its name.
pub const DEFAULT_REQUEST: &str = "위 지시대로 해 주세요.";

const VERSION: u32 = 1;
const FILE_NAME: &str = "skills.json";
/// Far above 100 skills of 6,000 four-byte characters.
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
/// What a refused text is called in the refusal.
const STORE_NAME: &str = "스킬";
const COPY_SUFFIX: &str = "-복사";

const NAME_RULE: &str =
    "스킬 이름은 한글·영문·숫자·하이픈(-)으로 1~32자여야 하며 공백을 쓸 수 없습니다.";
const DUPLICATE: &str = "같은 이름의 스킬이 이미 있습니다.";
const BUILTIN_NAME: &str = "내장 스킬과 같은 이름은 쓸 수 없습니다.";
const BUILTIN_FIXED: &str = "내장 스킬은 고칠 수 없습니다. 복제해서 고쳐 쓰세요.";
const BUILTIN_KEPT: &str = "내장 스킬은 지울 수 없습니다. 쓰지 않으려면 끄세요.";
const NOT_FOUND: &str = "스킬을 찾을 수 없습니다. 목록을 새로 고쳐 주세요.";
const TOO_MANY: &str = "개인 스킬은 100개까지 저장할 수 있습니다.";
const NOTHING_TO_CHANGE: &str = "바꿀 내용이 없습니다.";
const TITLE_TOO_LONG: &str = "스킬 제목은 80자까지 쓸 수 있습니다.";
const DESCRIPTION_TOO_LONG: &str = "스킬 설명은 200자까지 쓸 수 있습니다.";
const HINT_TOO_LONG: &str = "인수 힌트는 60자까지 쓸 수 있습니다.";
const NO_INSTRUCTIONS: &str = "스킬 지시문을 입력하세요.";
const INSTRUCTIONS_TOO_LONG: &str = "스킬 지시문은 6,000자까지 쓸 수 있습니다.";
const BAD_CHARS: &str = "스킬에 지원하지 않는 문자가 있습니다.";
const ONE_LINE: &str = "스킬 제목·설명·인수 힌트는 한 줄로 쓰세요.";
const IMPORT_TOO_LARGE: &str = "가져올 스킬 JSON은 200KB까지 받을 수 있습니다.";
const IMPORT_NOT_JSON: &str =
    "스킬 JSON을 읽지 못했습니다. 스킬 하나(객체) 또는 스킬 배열이어야 합니다.";
const IMPORT_EMPTY: &str = "가져올 스킬이 없습니다.";
const IMPORT_BAD_SHAPE: &str = "스킬 모양이 아닙니다(name과 instructions가 필요합니다).";
const CORRUPT: &str = "스킬 파일이 손상되어 내장 스킬만으로 시작합니다. 원본은 따로 보존했습니다.";
const CORRUPT_KEPT: &str =
    "스킬 파일이 손상되어 내장 스킬만으로 시작합니다. 원본을 옮기지 못해 바꾼 내용을 저장하지 않습니다.";
const UNREADABLE: &str =
    "스킬 파일을 읽지 못해 내장 스킬만으로 시작합니다. 원본을 보존하며 바꾼 내용을 저장하지 않습니다.";

// ---------------------------------------------------------------- built in

/// A skill that ships with Naru. It cannot be edited or deleted, only
/// switched off or duplicated.
struct Builtin {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    argument_hint: &'static str,
    instructions: &'static str,
}

const BUILTINS: [Builtin; 5] = [
    Builtin {
        name: "요약",
        title: "요약",
        description: "첨부했거나 붙여 넣은 글을 핵심 위주로 요약합니다.",
        argument_hint: "[요약할 글 또는 초점]",
        instructions: "\
사용자가 첨부했거나 메시지에 붙여 넣은 글을 요약하세요.
- 먼저 한두 문장으로 전체 결론을 말하고, 이어서 핵심을 3~7개 항목으로 정리합니다.
- 숫자, 날짜, 이름, 결정 사항, 해야 할 일은 빠뜨리지 않습니다.
- 글에 없는 내용을 보태거나 추측하지 않습니다. 불분명한 부분은 불분명하다고 적습니다.
- 메시지에 초점(예: \"비용만\", \"세 줄로\")이 있으면 그에 맞춥니다.
- 요약은 글의 언어와 상관없이 사용자가 쓰는 언어로 씁니다.
- 요약할 글이 없으면 무엇을 요약할지 물어봅니다.",
    },
    Builtin {
        name: "번역",
        title: "번역",
        description: "글을 고른 언어로 번역합니다. 언어가 없으면 한국어와 영어 사이에서 옮깁니다.",
        argument_hint: "[언어] 번역할 글",
        instructions: "\
사용자의 글이나 첨부한 글을 번역하세요.
- 메시지의 첫 낱말이 언어 이름(예: 영어, 일본어, English)이면 그 언어로 번역합니다. 그 낱말은 번역할 글에 넣지 않습니다.
- 언어를 정하지 않았으면 한국어 글은 영어로, 그 밖의 글은 한국어로 번역합니다.
- 뜻과 말투(격식, 존댓말)를 지키고 자연스러운 문장으로 옮깁니다. 이름, 숫자, 코드, 주소는 바꾸지 않습니다.
- 번역문만 답합니다. 설명은 뜻이 여러 가지로 읽혀 꼭 필요할 때만 한 줄 덧붙입니다.
- 번역할 글이 없으면 무엇을 번역할지 물어봅니다.",
    },
    Builtin {
        name: "설명",
        title: "쉽게 설명",
        description: "낱말, 개념, 글, 코드를 쉬운 말로 설명합니다.",
        argument_hint: "[설명할 것]",
        instructions: "\
사용자가 묻는 것(낱말, 개념, 글, 코드, 첨부한 내용)을 쉬운 말로 설명하세요.
- 그 분야를 처음 접하는 사람이 읽는다고 생각하고, 한 문장 정의부터 시작합니다.
- 전문 용어는 풀어 쓰고, 꼭 써야 하면 바로 뜻을 붙입니다.
- 일상의 예나 비유를 하나 듭니다. 비유가 실제와 다른 점이 있으면 짚어 줍니다.
- 왜 중요한지, 어디에 쓰이는지를 짧게 덧붙입니다.
- 길어지면 단계나 항목으로 나눕니다. 확실하지 않은 내용은 그렇다고 말합니다.
- 설명할 것이 없으면 무엇을 설명할지 물어봅니다.",
    },
    Builtin {
        name: "메일",
        title: "이메일 초안",
        description: "요청에 맞는 이메일 초안을 씁니다.",
        argument_hint: "[받는 사람과 용건]",
        instructions: "\
사용자의 요청에 맞는 이메일 초안을 쓰세요.
- 제목 한 줄과 본문을 줍니다. 본문은 인사, 용건, 필요한 요청이나 다음 단계, 맺음말 순서로 씁니다.
- 용건을 첫 문단에 분명히 쓰고 전체를 짧게 유지합니다.
- 받는 사람과 상황에 맞는 말투를 씁니다. 따로 말이 없으면 정중한 업무용 말투로, 요청한 언어(없으면 사용자가 쓰는 언어)로 씁니다.
- 모르는 이름, 날짜, 금액 같은 사실은 지어내지 않고 [받는 사람 이름]처럼 대괄호로 비워 둡니다.
- 이전 메일이나 참고 글이 첨부되어 있으면 그 내용에 맞춰 답장을 씁니다.
- 보내기 전에 확인할 점이 있으면 초안 뒤에 한두 줄로 알립니다. 메일을 직접 보내지는 않습니다.",
    },
    Builtin {
        name: "검토",
        title: "검토",
        description: "글이나 코드의 문제점과 고칠 점을 찾습니다.",
        argument_hint: "[검토할 글이나 코드]",
        instructions: "\
사용자가 준 글이나 코드(첨부 포함)를 검토하세요.
- 먼저 전체 평가를 한두 문장으로 말합니다.
- 문제점을 중요한 순서로 적습니다. 항목마다 어디가(해당 부분 인용), 왜 문제인지, 어떻게 고칠지를 씁니다.
- 글은 사실 오류, 논리의 빈틈, 모호한 표현, 맞춤법과 어색한 문장을 봅니다.
- 코드는 버그, 예외 상황, 보안 문제, 읽기 어려운 부분, 빠진 시험을 봅니다.
- 추측한 것은 추측이라고 밝히고, 취향 차이는 문제점과 구분해 적습니다.
- 잘된 점이 있으면 마지막에 짧게 적습니다. 요청이 없으면 전체를 다시 쓰지 않고 고칠 부분만 보여 줍니다.
- 검토할 것이 없으면 무엇을 검토할지 물어봅니다.",
    },
];

fn builtin(key: &str) -> Option<&'static Builtin> {
    BUILTINS.iter().find(|skill| name_key(skill.name) == key)
}

// ---------------------------------------------------------------- items

/// Where a skill came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Ships with Naru; never in the file.
    Builtin,
    /// Made or duplicated by the user.
    User,
    /// Came in with `ai_skill_import`.
    Import,
}

/// A skill of the user's own, as it is stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Skill {
    pub name: String,
    pub title: String,
    pub description: String,
    pub instructions: String,
    pub argument_hint: String,
    pub enabled: bool,
    pub origin: Origin,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Data {
    version: u32,
    /// The built-in skills that are switched off, by name.
    disabled_builtins: Vec<String>,
    items: Vec<Skill>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    records: HashMap<String, SkillRecord>,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            version: VERSION,
            disabled_builtins: Vec::new(),
            items: Vec::new(),
            records: HashMap::new(),
        }
    }
}

/// The texts of a new skill, as typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewSkill {
    pub name: String,
    /// Empty: the name is shown.
    pub title: String,
    pub description: String,
    pub instructions: String,
    pub argument_hint: String,
}

/// What `ai_skill_update` changes; `None` keeps a field.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Patch {
    pub new_name: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub instructions: Option<String>,
    pub argument_hint: Option<String>,
}

/// Returns `true` if `child` is strictly within `parent` (or identical) along normalized
/// directory component boundaries, without directory traversal (`..`) or empty strings.
pub fn is_safe_subpath(parent: &str, child: &str) -> bool {
    let p_trim = parent.trim();
    let c_trim = child.trim();
    if p_trim.is_empty() || c_trim.is_empty() {
        return false;
    }
    if p_trim.contains("..") || c_trim.contains("..") {
        return false;
    }
    let p_norm = p_trim.replace('\\', "/");
    let c_norm = c_trim.replace('\\', "/");
    let p_path = std::path::Path::new(&p_norm);
    let c_path = std::path::Path::new(&c_norm);

    for comp in p_path.components().chain(c_path.components()) {
        if matches!(comp, std::path::Component::ParentDir | std::path::Component::CurDir) {
            return false;
        }
    }

    let p_comps: Vec<_> = p_path.components().collect();
    let c_comps: Vec<_> = c_path.components().collect();
    if p_comps.is_empty() || c_comps.len() < p_comps.len() {
        return false;
    }

    p_comps
        .iter()
        .zip(c_comps.iter())
        .all(|(p, c)| p.as_os_str().to_string_lossy().eq_ignore_ascii_case(&c.as_os_str().to_string_lossy()))
}

/// Tool and filesystem permissions granted to a skill.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillPermissionGrant {
    pub allowed_tools: HashSet<String>,
    pub allowed_paths: Vec<String>,
}

impl SkillPermissionGrant {
    pub fn new(allowed_tools: HashSet<String>, allowed_paths: Vec<String>) -> Self {
        Self {
            allowed_tools,
            allowed_paths,
        }
    }

    /// Returns `true` if `next` requests privileges that exceed `self`
    /// (e.g. additional tools or paths), constituting privilege escalation.
    pub fn requires_reapproval(&self, next: &SkillPermissionGrant) -> bool {
        let tool_escalation = next
            .allowed_tools
            .iter()
            .any(|t| !self.allowed_tools.contains(t));
        if tool_escalation {
            return true;
        }
        let path_escalation = next.allowed_paths.iter().any(|next_p| {
            !self.allowed_paths.iter().any(|self_p| {
                is_safe_subpath(self_p, next_p)
            })
        });
        path_escalation
    }
}

/// A versioned skill record tracking permissions and re-approval requirements.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRecord {
    pub name: String,
    pub version: u32,
    pub grant: Option<SkillPermissionGrant>,
    #[serde(default)]
    pub pending_grant: Option<SkillPermissionGrant>,
    pub enabled: bool,
    pub requires_reapproval: bool,
}

impl SkillRecord {
    pub fn new(
        name: impl Into<String>,
        version: u32,
        grant: Option<SkillPermissionGrant>,
        enabled: bool,
    ) -> Self {
        Self {
            name: name.into(),
            version,
            grant,
            pending_grant: None,
            enabled,
            requires_reapproval: false,
        }
    }

    /// Updates version and evaluates permission non-amplification.
    /// If `new_grant` introduces privilege escalation (requires re-approval),
    /// the record is demoted to `enabled = false` and `requires_reapproval = true`,
    /// preserving the baseline grant and holding the unapproved grant in `pending_grant`.
    /// If non-amplifying, existing grant is updated and `enabled` status is preserved.
    pub fn update_version(&mut self, new_version: u32, new_grant: Option<SkillPermissionGrant>) {
        self.version = new_version;
        match (&self.grant, new_grant) {
            (Some(current), Some(next)) => {
                if current.requires_reapproval(&next) {
                    self.pending_grant = Some(next);
                    self.enabled = false;
                    self.requires_reapproval = true;
                } else {
                    self.grant = Some(next);
                    self.pending_grant = None;
                    self.requires_reapproval = false;
                }
            }
            (None, Some(next)) => {
                let has_perms = !next.allowed_tools.is_empty() || !next.allowed_paths.is_empty();
                if has_perms {
                    self.pending_grant = Some(next);
                    self.enabled = false;
                    self.requires_reapproval = true;
                } else {
                    self.grant = Some(next);
                    self.pending_grant = None;
                    self.requires_reapproval = false;
                }
            }
            (Some(_), None) => {
                self.grant = None;
                self.pending_grant = None;
                self.requires_reapproval = false;
            }
            (None, None) => {
                self.pending_grant = None;
                self.requires_reapproval = false;
            }
        }
    }

    /// Promotes `pending_grant` to `grant` upon explicit user re-approval.
    pub fn approve_pending(&mut self) {
        if let Some(pending) = self.pending_grant.take() {
            self.grant = Some(pending);
            self.requires_reapproval = false;
            self.enabled = true;
        }
    }
}

/// Updates skill version while enforcing permission non-amplification.
pub fn update_skill(
    record: &mut SkillRecord,
    new_version: u32,
    new_grant: Option<SkillPermissionGrant>,
) {
    record.update_version(new_version, new_grant);
}

/// What an import did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ImportReport {
    pub imported: usize,
    /// Left out: a skill of that name exists, or the limit of 100.
    pub skipped: usize,
    /// One reason for every entry that was refused. An entry is named by
    /// its place; its texts are never repeated.
    pub refused: Vec<String>,
}

impl ImportReport {
    /// `None` when every entry was imported.
    pub fn problem(&self) -> Option<String> {
        if self.skipped == 0 && self.refused.is_empty() {
            return None;
        }
        let mut message = format!("스킬 {}개를 가져왔습니다.", self.imported);
        if self.skipped > 0 {
            message.push_str(&format!(
                " {}개는 건너뛰었습니다(같은 이름이 있거나 100개 한도).",
                self.skipped
            ));
        }
        if !self.refused.is_empty() {
            message.push_str(&format!(" {}개는 거절했습니다.", self.refused.len()));
            for reason in self.refused.iter().take(3) {
                message.push(' ');
                message.push_str(reason);
            }
        }
        Some(message)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SkillUi {
    pub name: String,
    pub title: String,
    pub description: String,
    pub instructions: String,
    pub argument_hint: String,
    pub enabled: bool,
    pub origin: Origin,
    /// 0 for a built-in skill.
    pub updated_at_ms: u64,
}

/// `ai.skills` of the published state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SkillsUi {
    /// The built-in skills, then the user's own by name.
    pub items: Vec<SkillUi>,
    /// The last import, until another skill command.
    pub import: Option<ImportReport>,
    pub error: Option<String>,
}

// ---------------------------------------------------------------- calling

/// How a message reads (docs/CEF_C12_SKILLS.md, "부르기").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invocation<'a> {
    /// An ordinary message.
    Plain(&'a str),
    /// It began with `//`: the text without the first `/`, never a skill.
    Escaped(&'a str),
    /// `/name` or `/name arguments`.
    Skill { name: &'a str, arguments: &'a str },
}

/// Reads the start of a trimmed message. Only something that can be a
/// skill's name makes a call: `/usr/bin` or a lone `/` is an ordinary
/// message.
pub fn parse(message: &str) -> Invocation<'_> {
    let Some(rest) = message.strip_prefix('/') else {
        return Invocation::Plain(message);
    };
    if rest.starts_with('/') {
        return Invocation::Escaped(rest);
    }
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let name = &rest[..end];
    if valid_name(name) {
        Invocation::Skill {
            name,
            arguments: rest[end..].trim(),
        }
    } else {
        Invocation::Plain(message)
    }
}

/// The skill a message called: the mark the message keeps, and the block
/// for the request's instructions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Used {
    pub name: String,
    pub title: String,
    pub block: String,
}

/// What a message becomes when it is sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// What the provider is asked.
    pub prompt: String,
    pub skill: Option<Used>,
}

/// The refusal for a name that is not a skill that can be used now. A skill
/// that is switched off is refused in the same words.
pub fn unknown(name: &str) -> String {
    format!("「/{name}」 스킬이 없습니다.")
}

/// The instructions block of a skill. The instructions are the user's own
/// choice, so no "untrusted data" header goes with them.
pub fn block(title: &str, instructions: &str) -> String {
    format!("사용자가 고른 스킬 「{title}」의 지시입니다:\n{instructions}")
}

// ---------------------------------------------------------------- texts

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Hangul syllables and the single consonants and vowels typed on the way.
fn hangul(c: char) -> bool {
    matches!(c, '가'..='힣' | 'ㄱ'..='ㅣ')
}

/// 1 to 32 Hangul characters, ASCII letters, digits and hyphens.
pub fn valid_name(name: &str) -> bool {
    (1..=MAX_NAME_CHARS).contains(&name.chars().count())
        && name
            .chars()
            .all(|c| hangul(c) || c.is_ascii_alphanumeric() || c == '-')
}

/// Two names are the same skill when this is equal.
fn name_key(name: &str) -> String {
    name.to_lowercase()
}

fn clean_name(input: &str) -> Result<String, String> {
    let name = input.trim();
    if valid_name(name) {
        Ok(name.to_owned())
    } else {
        Err(NAME_RULE.into())
    }
}

/// One line without blank edges, at most `max` characters.
fn clean_line(input: &str, max: usize, too_long: &str) -> Result<String, String> {
    let text = input.trim();
    if text.chars().any(|c| matches!(c, '\n' | '\r')) {
        return Err(ONE_LINE.into());
    }
    if text.chars().any(char::is_control) {
        return Err(BAD_CHARS.into());
    }
    if text.chars().count() > max {
        return Err(too_long.into());
    }
    Ok(text.to_owned())
}

/// The instructions as they are stored: line breaks as `\n`, no blank
/// edges, 1 to 6,000 characters, no control characters but line breaks and
/// tabs.
fn clean_instructions(input: &str) -> Result<String, String> {
    let text = input.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim();
    if text.is_empty() {
        return Err(NO_INSTRUCTIONS.into());
    }
    if text.chars().count() > MAX_INSTRUCTIONS_CHARS {
        return Err(INSTRUCTIONS_TOO_LONG.into());
    }
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err(BAD_CHARS.into());
    }
    Ok(text.to_owned())
}

fn clean_title(input: &str) -> Result<String, String> {
    let title = clean_line(input, MAX_TITLE_CHARS, TITLE_TOO_LONG)?;
    refuse_secret(&title, STORE_NAME)?;
    Ok(title)
}

fn clean_description(input: &str) -> Result<String, String> {
    let description = clean_line(input, MAX_DESCRIPTION_CHARS, DESCRIPTION_TOO_LONG)?;
    refuse_secret(&description, STORE_NAME)?;
    Ok(description)
}

fn clean_hint(input: &str) -> Result<String, String> {
    let hint = clean_line(input, MAX_HINT_CHARS, HINT_TOO_LONG)?;
    refuse_secret(&hint, STORE_NAME)?;
    Ok(hint)
}

fn checked_instructions(input: &str) -> Result<String, String> {
    let instructions = clean_instructions(input)?;
    refuse_secret(&instructions, STORE_NAME)?;
    Ok(instructions)
}

/// The cleaned texts of a skill, each checked for its form and for secrets.
struct Texts {
    title: String,
    description: String,
    instructions: String,
    argument_hint: String,
}

/// `name` is already clean: an empty title becomes the name.
fn clean_texts(name: &str, new: &NewSkill) -> Result<Texts, String> {
    let title = clean_title(&new.title)?;
    Ok(Texts {
        title: if title.is_empty() {
            name.to_owned()
        } else {
            title
        },
        description: clean_description(&new.description)?,
        instructions: checked_instructions(&new.instructions)?,
        argument_hint: clean_hint(&new.argument_hint)?,
    })
}

/// An entry of an imported file. What an export adds (`enabled`, `origin`,
/// the times) is not looked at: an imported skill starts switched off.
#[derive(Deserialize)]
struct Incoming {
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
    instructions: String,
    #[serde(default)]
    argument_hint: String,
}

// ---------------------------------------------------------------- store

pub struct Skills {
    directory: PathBuf,
    data: Data,
    records: HashMap<String, SkillRecord>,
    last_import: Option<ImportReport>,
    error: Option<String>,
    /// The original file could not be read or moved aside: it is never
    /// replaced, so nothing is saved until the next start.
    blocked: bool,
}

enum ReadFault {
    Io,
    Corrupt,
}

impl Skills {
    /// Loads the skills below `data_dir` (`<profile>\naru`). A missing file
    /// is the built-in skills, all switched on.
    pub fn load(data_dir: &Path) -> Self {
        let directory = data_dir.join("ai");
        let path = directory.join(FILE_NAME);
        let mut store = Self {
            directory,
            data: Data::default(),
            records: HashMap::new(),
            last_import: None,
            error: None,
            blocked: false,
        };
        match read(&path) {
            Ok(Some(data)) => store.data = data,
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
        store.records = Self::rebuild_records(&store.data);
        store
    }

    fn rebuild_records(data: &Data) -> HashMap<String, SkillRecord> {
        let mut records = HashMap::new();
        for item in &data.items {
            let key = name_key(&item.name);
            let rec = data.records.get(&key).cloned().unwrap_or_else(|| {
                SkillRecord::new(&item.name, 1, None, item.enabled)
            });
            records.insert(key, rec);
        }
        for b in BUILTINS {
            let key = name_key(b.name);
            let enabled = !data.disabled_builtins.iter().any(|d| d == b.name);
            let mut rec = data.records.get(&key).cloned().unwrap_or_else(|| {
                SkillRecord::new(b.name, 1, None, enabled)
            });
            rec.enabled = enabled;
            records.insert(key, rec);
        }
        records
    }

    /// The user's own skills, in the order they were stored.
    pub fn items(&self) -> &[Skill] {
        &self.data.items
    }

    fn position(data: &Data, key: &str) -> Option<usize> {
        data.items
            .iter()
            .position(|skill| name_key(&skill.name) == key)
    }

    /// Whether a new skill may have this (clean) name.
    fn free_name(data: &Data, name: &str) -> Result<(), String> {
        let key = name_key(name);
        if builtin(&key).is_some() {
            Err(BUILTIN_NAME.into())
        } else if Self::position(data, &key).is_some() {
            Err(DUPLICATE.into())
        } else {
            Ok(())
        }
    }

    /// Stores a new skill of the user's own, switched on.
    pub fn create(&mut self, new: &NewSkill, now_ms: u64) -> Result<(), String> {
        self.last_import = None;
        let name = clean_name(&new.name)?;
        let texts = clean_texts(&name, new)?;
        Self::free_name(&self.data, &name)?;
        if self.data.items.len() >= MAX_USER_SKILLS {
            return Err(TOO_MANY.into());
        }
        let mut data = self.data.clone();
        data.items.push(Skill {
            name: name.clone(),
            title: texts.title,
            description: texts.description,
            instructions: texts.instructions,
            argument_hint: texts.argument_hint,
            enabled: true,
            origin: Origin::User,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        });
        data.records.insert(
            name_key(&name),
            SkillRecord::new(&name, 1, None, true),
        );
        self.commit(data)
    }

    /// Changes the named fields of one of the user's own skills. The switch
    /// and the origin stay as they are.
    pub fn update(&mut self, name: &str, patch: &Patch, now_ms: u64) -> Result<(), String> {
        self.last_import = None;
        let key = name_key(name.trim());
        if builtin(&key).is_some() {
            return Err(BUILTIN_FIXED.into());
        }
        let mut data = self.data.clone();
        let index = Self::position(&data, &key).ok_or(NOT_FOUND)?;
        if *patch == Patch::default() {
            return Err(NOTHING_TO_CHANGE.into());
        }
        if let Some(new_name) = &patch.new_name {
            let new_name = clean_name(new_name)?;
            // Another spelling of its own name (the case) is a rename too.
            if name_key(&new_name) != key {
                Self::free_name(&data, &new_name)?;
            }
            data.items[index].name = new_name;
        }
        if let Some(title) = &patch.title {
            let title = clean_title(title)?;
            data.items[index].title = if title.is_empty() {
                data.items[index].name.clone()
            } else {
                title
            };
        }
        if let Some(description) = &patch.description {
            data.items[index].description = clean_description(description)?;
        }
        if let Some(instructions) = &patch.instructions {
            data.items[index].instructions = checked_instructions(instructions)?;
        }
        if let Some(hint) = &patch.argument_hint {
            data.items[index].argument_hint = clean_hint(hint)?;
        }
        if let Some(new_name) = &patch.new_name {
            let new_key = name_key(new_name);
            let mut record = data
                .records
                .remove(&key)
                .or_else(|| self.records.get(&key).cloned())
                .unwrap_or_else(|| {
                    SkillRecord::new(new_name, 1, None, data.items[index].enabled)
                });
            record.name = new_name.clone();
            data.records.insert(new_key, record);
        }
        if data == self.data {
            return Ok(());
        }
        let skill = &mut data.items[index];
        skill.updated_at_ms = skill.updated_at_ms.max(now_ms);
        self.commit(data)
    }

    /// Copies a skill (a built-in one too) into one of the user's own and
    /// returns the new name: `<name>-복사`, with a number when that is taken.
    pub fn duplicate(&mut self, name: &str, now_ms: u64) -> Result<String, String> {
        self.last_import = None;
        let key = name_key(name.trim());
        let mut copy = match builtin(&key) {
            Some(skill) => Skill {
                name: skill.name.to_owned(),
                title: skill.title.to_owned(),
                description: skill.description.to_owned(),
                instructions: skill.instructions.to_owned(),
                argument_hint: skill.argument_hint.to_owned(),
                enabled: true,
                origin: Origin::User,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            },
            None => {
                let index = Self::position(&self.data, &key).ok_or(NOT_FOUND)?;
                let skill = &self.data.items[index];
                Skill {
                    // An imported skill the user has not switched on yet
                    // does not come into use through its copy.
                    enabled: skill.origin != Origin::Import || skill.enabled,
                    origin: Origin::User,
                    created_at_ms: now_ms,
                    updated_at_ms: now_ms,
                    ..skill.clone()
                }
            }
        };
        if self.data.items.len() >= MAX_USER_SKILLS {
            return Err(TOO_MANY.into());
        }
        copy.name = (1..)
            .map(|number| {
                let suffix = if number == 1 {
                    COPY_SUFFIX.to_owned()
                } else {
                    format!("{COPY_SUFFIX}{number}")
                };
                let keep = MAX_NAME_CHARS - suffix.chars().count();
                let base: String = copy.name.chars().take(keep).collect();
                format!("{base}{suffix}")
            })
            .find(|candidate| Self::free_name(&self.data, candidate).is_ok())
            .ok_or_else(|| "새 스킬 이름을 정하지 못했습니다.".to_string())?;
        let name = copy.name.clone();
        let enabled = copy.enabled;
        let mut data = self.data.clone();
        data.items.push(copy);
        data.records.insert(
            name_key(&name),
            SkillRecord::new(&name, 1, None, enabled),
        );
        self.commit(data)?;
        Ok(name)
    }

    /// Deletes one of the user's own skills.
    pub fn delete(&mut self, name: &str) -> Result<(), String> {
        self.last_import = None;
        let key = name_key(name.trim());
        if builtin(&key).is_some() {
            return Err(BUILTIN_KEPT.into());
        }
        let mut data = self.data.clone();
        let index = Self::position(&data, &key).ok_or(NOT_FOUND)?;
        data.items.remove(index);
        data.records.remove(&key);
        self.commit(data)
    }

    /// Switches a skill, built in or not. It is not an edit: the time of
    /// the last edit stays.
    pub fn set_enabled(&mut self, name: &str, enabled: bool) -> Result<(), String> {
        self.last_import = None;
        let key = name_key(name.trim());
        if enabled {
            if let Some(record) = self.records.get(&key) {
                if record.requires_reapproval {
                    return Err("재승인이 필요한 스킬은 바로 활성화할 수 없습니다.".into());
                }
            }
        }
        let mut data = self.data.clone();
        if let Some(skill) = builtin(&key) {
            data.disabled_builtins
                .retain(|disabled| disabled != skill.name);
            if !enabled {
                data.disabled_builtins.push(skill.name.to_owned());
            }
            if let Some(record) = data.records.get_mut(&key) {
                record.enabled = enabled;
            }
        } else {
            let index = Self::position(&data, &key).ok_or(NOT_FOUND)?;
            data.items[index].enabled = enabled;
            let mut record = data
                .records
                .remove(&key)
                .or_else(|| self.records.get(&key).cloned())
                .unwrap_or_else(|| {
                    SkillRecord::new(&data.items[index].name, 1, None, enabled)
                });
            record.enabled = enabled;
            data.records.insert(key, record);
        }
        if data == self.data {
            return Ok(());
        }
        self.commit(data)
    }

    /// Imports one skill (a JSON object) or several (an array). Every skill
    /// that comes in is marked as imported and switched off, for the user to
    /// read first. `Err` when the text is not such JSON, is too large, or
    /// the skills could not be saved; what was left out is in the report.
    pub fn import(&mut self, json: &str, now_ms: u64) -> Result<ImportReport, String> {
        self.last_import = None;
        if json.len() > MAX_IMPORT_BYTES {
            return Err(IMPORT_TOO_LARGE.into());
        }
        let entries = match serde_json::from_str::<serde_json::Value>(json) {
            Ok(serde_json::Value::Array(entries)) => entries,
            Ok(entry @ serde_json::Value::Object(_)) => vec![entry],
            _ => return Err(IMPORT_NOT_JSON.into()),
        };
        if entries.is_empty() {
            return Err(IMPORT_EMPTY.into());
        }
        let mut data = self.data.clone();
        let mut report = ImportReport::default();
        for (index, entry) in entries.into_iter().enumerate() {
            let place = format!("{}번째 스킬", index + 1);
            let Ok(incoming) = serde_json::from_value::<Incoming>(entry) else {
                report.refused.push(format!("{place}: {IMPORT_BAD_SHAPE}"));
                continue;
            };
            let name = match clean_name(&incoming.name) {
                Ok(name) => name,
                Err(reason) => {
                    report.refused.push(format!("{place}: {reason}"));
                    continue;
                }
            };
            let new = NewSkill {
                name: name.clone(),
                title: incoming.title,
                description: incoming.description,
                instructions: incoming.instructions,
                argument_hint: incoming.argument_hint,
            };
            let texts = match clean_texts(&name, &new) {
                Ok(texts) => texts,
                Err(reason) => {
                    report.refused.push(format!("{place}(/{name}): {reason}"));
                    continue;
                }
            };
            if Self::free_name(&data, &name).is_err() || data.items.len() >= MAX_USER_SKILLS {
                report.skipped += 1;
                continue;
            }
            let record_name = name.clone();
            data.items.push(Skill {
                name,
                title: texts.title,
                description: texts.description,
                instructions: texts.instructions,
                argument_hint: texts.argument_hint,
                enabled: false,
                origin: Origin::Import,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            });
            data.records.insert(
                name_key(&record_name),
                SkillRecord::new(&record_name, 1, None, false),
            );
            report.imported += 1;
        }
        if report.imported > 0 {
            self.commit(data)?;
        }
        self.last_import = Some(report.clone());
        Ok(report)
    }

    /// Accesses the versioned permission record of a skill by name.
    pub fn record(&self, name: &str) -> Option<&SkillRecord> {
        self.records.get(&name_key(name.trim()))
    }

    /// Alias for [`Self::record`].
    pub fn skill_record(&self, name: &str) -> Option<&SkillRecord> {
        self.record(name)
    }

    /// Updates version and evaluates permission non-amplification for a skill.
    pub fn update_skill_record(
        &mut self,
        name: &str,
        new_version: u32,
        new_grant: Option<SkillPermissionGrant>,
    ) -> Result<(), String> {
        let key = name_key(name.trim());
        let mut data = self.data.clone();
        let mut record = self.records.get(&key).cloned().ok_or(NOT_FOUND)?;
        update_skill(&mut record, new_version, new_grant);
        let requires_reapproval = record.requires_reapproval;
        if requires_reapproval {
            if let Some(skill) = builtin(&key) {
                if !data.disabled_builtins.iter().any(|d| d == skill.name) {
                    data.disabled_builtins.push(skill.name.to_owned());
                }
            } else if let Some(index) = Self::position(&data, &key) {
                data.items[index].enabled = false;
            }
        }
        data.records.insert(key, record);
        self.commit(data)
    }

    /// Re-approves a pending permission escalation for a skill.
    pub fn approve_skill_record(&mut self, name: &str) -> Result<(), String> {
        let key = name_key(name.trim());
        let mut data = self.data.clone();
        let mut record = self.records.get(&key).cloned().ok_or(NOT_FOUND)?;
        if record.pending_grant.is_none() {
            return Err("승인 대기 중인 권한이 없습니다.".into());
        }
        record.approve_pending();
        if let Some(skill) = builtin(&key) {
            data.disabled_builtins.retain(|d| d != skill.name);
        } else if let Some(index) = Self::position(&data, &key) {
            data.items[index].enabled = true;
        }
        data.records.insert(key, record);
        self.commit(data)
    }

    fn builtin_enabled(&self, skill: &Builtin) -> bool {
        !self
            .data
            .disabled_builtins
            .iter()
            .any(|disabled| disabled == skill.name)
    }

    /// The name, the title and the instructions of the skill that is
    /// switched on under this name.
    fn usable(&self, name: &str) -> Option<(&str, &str, &str)> {
        let key = name_key(name);
        if let Some(skill) = builtin(&key) {
            return self.builtin_enabled(skill).then_some((
                skill.name,
                skill.title,
                skill.instructions,
            ));
        }
        self.data
            .items
            .iter()
            .find(|skill| skill.enabled && name_key(&skill.name) == key)
            .map(|skill| {
                (
                    skill.name.as_str(),
                    skill.title.as_str(),
                    skill.instructions.as_str(),
                )
            })
    }

    /// What a (trimmed) message is sent as. A call of a skill that does not
    /// exist or is switched off is refused: nothing is sent.
    pub fn resolve(&self, message: &str) -> Result<Resolved, String> {
        match parse(message) {
            Invocation::Plain(text) | Invocation::Escaped(text) => Ok(Resolved {
                prompt: text.to_owned(),
                skill: None,
            }),
            Invocation::Skill { name, arguments } => {
                let (name, title, instructions) = self.usable(name).ok_or_else(|| unknown(name))?;
                Ok(Resolved {
                    prompt: if arguments.is_empty() {
                        DEFAULT_REQUEST.to_owned()
                    } else {
                        arguments.to_owned()
                    },
                    skill: Some(Used {
                        name: name.to_owned(),
                        title: title.to_owned(),
                        block: block(title, instructions),
                    }),
                })
            }
        }
    }

    /// The view for the state.
    pub fn view(&self) -> SkillsUi {
        let mut items: Vec<SkillUi> = BUILTINS
            .iter()
            .map(|skill| SkillUi {
                name: skill.name.to_owned(),
                title: skill.title.to_owned(),
                description: skill.description.to_owned(),
                instructions: skill.instructions.to_owned(),
                argument_hint: skill.argument_hint.to_owned(),
                enabled: self.builtin_enabled(skill),
                origin: Origin::Builtin,
                updated_at_ms: 0,
            })
            .collect();
        let mut own: Vec<&Skill> = self.data.items.iter().collect();
        own.sort_by_key(|skill| name_key(&skill.name));
        items.extend(own.into_iter().map(|skill| SkillUi {
            name: skill.name.clone(),
            title: skill.title.clone(),
            description: skill.description.clone(),
            instructions: skill.instructions.clone(),
            argument_hint: skill.argument_hint.clone(),
            enabled: skill.enabled,
            origin: skill.origin,
            updated_at_ms: skill.updated_at_ms,
        }));
        SkillsUi {
            items,
            import: self.last_import.clone(),
            error: self.error.clone(),
        }
    }

    /// The file is written before the change counts: on a failure nothing
    /// changes and the message is also left in the view.
    fn commit(&mut self, data: Data) -> Result<(), String> {
        match self.write(&data) {
            Ok(()) => {
                self.records = Self::rebuild_records(&data);
                self.data = data;
                self.error = None;
                Ok(())
            }
            Err(error) => {
                self.error = Some(error.clone());
                Err(error)
            }
        }
    }

    fn write(&self, data: &Data) -> Result<(), String> {
        if self.blocked {
            return Err(self.error.clone().unwrap_or_else(|| UNREADABLE.to_owned()));
        }
        let bytes =
            serde_json::to_vec(data).map_err(|_| "스킬을 직렬화하지 못했습니다.".to_owned())?;
        let failed = |error: io::Error| {
            format!("스킬을 저장하지 못했습니다. 이전 파일을 보존합니다: {error}")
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

fn read(path: &Path) -> Result<Option<Data>, ReadFault> {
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
    parse_file(&bytes).map(Some).ok_or(ReadFault::Corrupt)
}

/// Only what this module writes is accepted. Stored texts are not checked
/// for secrets again: a stricter rule must not make the file unreadable.
fn parse_file(bytes: &[u8]) -> Option<Data> {
    let data: Data = serde_json::from_slice(bytes).ok()?;
    if data.version != VERSION || data.items.len() > MAX_USER_SKILLS {
        return None;
    }
    let mut disabled = HashSet::new();
    for name in &data.disabled_builtins {
        // The exact name of a built-in skill, once.
        if !BUILTINS.iter().any(|skill| skill.name == name) || !disabled.insert(name.as_str()) {
            return None;
        }
    }
    let mut keys = HashSet::new();
    for skill in &data.items {
        let one_line = |text: &str, max| clean_line(text, max, "").as_deref() == Ok(text);
        if !valid_name(&skill.name)
            || builtin(&name_key(&skill.name)).is_some()
            || !keys.insert(name_key(&skill.name))
            || skill.title.is_empty()
            || !one_line(&skill.title, MAX_TITLE_CHARS)
            || !one_line(&skill.description, MAX_DESCRIPTION_CHARS)
            || !one_line(&skill.argument_hint, MAX_HINT_CHARS)
            || clean_instructions(&skill.instructions).as_deref() != Ok(skill.instructions.as_str())
            || skill.origin == Origin::Builtin
        {
            return None;
        }
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::detect_secret;
    use serde_json::{json, Value};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join(".tools")
                .join("temp")
                .join(format!("skills-{}", Uuid::new_v4()));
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

        fn stored(&self) -> Value {
            serde_json::from_slice(&fs::read(self.file()).unwrap()).unwrap()
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(self.0.join("ai"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }

        fn load(&self) -> Skills {
            Skills::load(&self.0)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn new(name: &str, instructions: &str) -> NewSkill {
        NewSkill {
            name: name.into(),
            instructions: instructions.into(),
            ..NewSkill::default()
        }
    }

    fn names(skills: &Skills) -> Vec<String> {
        skills
            .view()
            .items
            .into_iter()
            .map(|skill| skill.name)
            .collect()
    }

    fn item(skills: &Skills, name: &str) -> SkillUi {
        skills
            .view()
            .items
            .into_iter()
            .find(|skill| skill.name == name)
            .unwrap_or_else(|| panic!("no skill {name}"))
    }

    const BUILTIN_NAMES: [&str; 5] = ["요약", "번역", "설명", "메일", "검토"];

    #[test]
    fn the_five_built_in_skills_are_listed_first_and_can_only_be_switched() {
        let dir = TestDir::new();
        let mut skills = dir.load();
        let view = skills.view();
        assert_eq!(names(&skills), BUILTIN_NAMES);
        assert_eq!((view.import, view.error), (None, None));
        for skill in &view.items {
            assert!(skill.enabled && skill.origin == Origin::Builtin);
            assert_eq!(skill.updated_at_ms, 0);
            assert!(valid_name(&skill.name));
            // What a duplicate of it has to pass as one of the user's own.
            assert_eq!(clean_title(&skill.title).as_ref(), Ok(&skill.title));
            assert_eq!(
                clean_description(&skill.description).as_ref(),
                Ok(&skill.description)
            );
            assert_eq!(
                clean_hint(&skill.argument_hint).as_ref(),
                Ok(&skill.argument_hint)
            );
            assert_eq!(
                checked_instructions(&skill.instructions).as_ref(),
                Ok(&skill.instructions)
            );
            assert_eq!(detect_secret(&skill.instructions), None);
            assert!(!skill.description.is_empty() && !skill.argument_hint.is_empty());
        }
        // Nothing is written for the built-in skills alone.
        assert!(!dir.0.join("ai").exists());

        assert_eq!(
            skills.update(
                "요약",
                &Patch {
                    title: Some("내 요약".into()),
                    ..Patch::default()
                },
                1
            ),
            Err(BUILTIN_FIXED.into())
        );
        assert_eq!(skills.delete("번역"), Err(BUILTIN_KEPT.into()));

        // Switched off: only the switch is stored, and the call is refused
        // in the words of a skill that does not exist.
        assert!(skills.resolve("/번역 영어 안녕").is_ok());
        skills.set_enabled("번역", false).unwrap();
        skills.set_enabled("번역", false).unwrap();
        assert!(!item(&skills, "번역").enabled);
        assert_eq!(
            dir.stored(),
            json!({"version": 1, "disabled_builtins": ["번역"], "items": []})
        );
        assert_eq!(
            skills.resolve("/번역 영어 안녕"),
            Err("「/번역」 스킬이 없습니다.".into())
        );
        let again = dir.load();
        assert!(!item(&again, "번역").enabled && item(&again, "요약").enabled);
        skills.set_enabled("번역", true).unwrap();
        assert_eq!(dir.stored()["disabled_builtins"], json!([]));
        assert!(skills.resolve("/번역").is_ok());
    }

    #[test]
    fn the_block_fits_its_bound_with_the_longest_title_and_instructions() {
        let longest = block(
            &"가".repeat(MAX_TITLE_CHARS),
            &"나".repeat(MAX_INSTRUCTIONS_CHARS),
        );
        assert!(longest.chars().count() <= MAX_BLOCK_CHARS);
    }

    #[test]
    fn skills_are_made_edited_renamed_duplicated_deleted_and_kept_across_a_restart() {
        let dir = TestDir::new();
        let mut skills = dir.load();
        skills
            .create(
                &NewSkill {
                    name: " 회의록 ".into(),
                    title: " 회의록 정리 ".into(),
                    description: "회의 메모를 정리합니다.".into(),
                    instructions: "  결정 사항과\r\n할 일을 나눠 적는다.  ".into(),
                    argument_hint: "[메모]".into(),
                },
                10,
            )
            .unwrap();
        // Without a title the name is shown.
        skills
            .create(&new("Daily-2", "하루를 정리한다."), 20)
            .unwrap();
        assert_eq!(
            item(&skills, "회의록"),
            SkillUi {
                name: "회의록".into(),
                title: "회의록 정리".into(),
                description: "회의 메모를 정리합니다.".into(),
                instructions: "결정 사항과\n할 일을 나눠 적는다.".into(),
                argument_hint: "[메모]".into(),
                enabled: true,
                origin: Origin::User,
                updated_at_ms: 10,
            }
        );
        assert_eq!(item(&skills, "Daily-2").title, "Daily-2");
        // The built-in skills first, then the user's own by name.
        assert_eq!(names(&skills)[5..], ["Daily-2", "회의록"]);
        assert_eq!(
            dir.stored()["items"][0],
            json!({"name": "회의록", "title": "회의록 정리",
                "description": "회의 메모를 정리합니다.",
                "instructions": "결정 사항과\n할 일을 나눠 적는다.",
                "argument_hint": "[메모]", "enabled": true, "origin": "user",
                "created_at_ms": 10, "updated_at_ms": 10})
        );

        // An edit names its skill without regard to case.
        skills
            .update(
                "daily-2",
                &Patch {
                    new_name: Some("하루".into()),
                    instructions: Some("오늘 한 일을 세 줄로 정리한다.".into()),
                    ..Patch::default()
                },
                30,
            )
            .unwrap();
        let day = item(&skills, "하루");
        assert_eq!(day.instructions, "오늘 한 일을 세 줄로 정리한다.");
        // The title it had stays.
        assert_eq!((day.title.as_str(), day.updated_at_ms), ("Daily-2", 30));
        assert_eq!(skills.resolve("/Daily-2"), Err(unknown("Daily-2")));
        // The same texts again: nothing is written, the time stays.
        skills
            .update(
                "하루",
                &Patch {
                    title: Some("Daily-2".into()),
                    ..Patch::default()
                },
                40,
            )
            .unwrap();
        assert_eq!(item(&skills, "하루").updated_at_ms, 30);
        // An emptied title falls back to the name; switching is no edit.
        skills
            .update(
                "하루",
                &Patch {
                    title: Some(" ".into()),
                    ..Patch::default()
                },
                50,
            )
            .unwrap();
        skills.set_enabled("하루", false).unwrap();
        let day = item(&skills, "하루");
        assert_eq!(
            (day.title.as_str(), day.enabled, day.updated_at_ms),
            ("하루", false, 50)
        );
        assert_eq!(
            skills.update("하루", &Patch::default(), 60),
            Err(NOTHING_TO_CHANGE.into())
        );
        assert_eq!(
            skills.update("없음", &Patch::default(), 60),
            Err(NOT_FOUND.into())
        );
        assert_eq!(skills.set_enabled("없음", true), Err(NOT_FOUND.into()));
        assert_eq!(skills.delete("없음"), Err(NOT_FOUND.into()));
        assert_eq!(skills.duplicate("없음", 60), Err(NOT_FOUND.into()));

        // A copy is the user's own and switched on, whatever it was made of.
        assert_eq!(skills.duplicate("요약", 70), Ok("요약-복사".into()));
        assert_eq!(skills.duplicate("요약", 71), Ok("요약-복사2".into()));
        assert_eq!(skills.duplicate("하루", 72), Ok("하루-복사".into()));
        let copy = item(&skills, "요약-복사");
        let original = item(&skills, "요약");
        assert_eq!(copy.origin, Origin::User);
        assert_eq!(copy.instructions, original.instructions);
        assert_eq!((copy.enabled, copy.updated_at_ms), (true, 70));
        assert!(item(&skills, "하루-복사").enabled);
        // The copy can be edited.
        skills
            .update(
                "요약-복사",
                &Patch {
                    instructions: Some("세 줄로만 요약한다.".into()),
                    ..Patch::default()
                },
                80,
            )
            .unwrap();
        assert_ne!(item(&skills, "요약").instructions, "세 줄로만 요약한다.");
        // A long name keeps its length.
        let long = "가".repeat(MAX_NAME_CHARS);
        skills.create(&new(&long, "긴 이름"), 90).unwrap();
        let copy = skills.duplicate(&long, 91).unwrap();
        assert_eq!(copy, format!("{}-복사", "가".repeat(MAX_NAME_CHARS - 3)));

        skills.delete("요약-복사2").unwrap();
        let before = skills.view();
        let again = dir.load();
        assert_eq!(again.view(), before);
        assert_eq!(again.items().len(), 6);
    }

    #[test]
    fn names_follow_the_rule_and_are_unique_without_regard_to_case() {
        let dir = TestDir::new();
        let mut skills = dir.load();
        for bad in [
            "",
            " ",
            "두 낱말",
            "이름!",
            "a_b",
            "a/b",
            "/요약",
            "日本語",
            "é",
            &"a".repeat(MAX_NAME_CHARS + 1),
        ] {
            assert_eq!(
                skills.create(&new(bad, "지시"), 1),
                Err(NAME_RULE.into()),
                "{bad:?}"
            );
        }
        for good in ["a", "A-1", "ㅋㅋ", "회의록-2", &"a".repeat(MAX_NAME_CHARS)] {
            skills.create(&new(good, "지시"), 1).unwrap();
        }
        assert_eq!(
            skills.create(&new("회의록-2", "지시"), 2),
            Err(DUPLICATE.into())
        );
        assert_eq!(skills.create(&new("a-1", "지시"), 2), Err(DUPLICATE.into()));
        for taken in BUILTIN_NAMES {
            assert_eq!(
                skills.create(&new(taken, "지시"), 2),
                Err(BUILTIN_NAME.into())
            );
        }
        let rename = |skills: &mut Skills, to: &str| {
            skills.update(
                "a",
                &Patch {
                    new_name: Some(to.into()),
                    ..Patch::default()
                },
                3,
            )
        };
        assert_eq!(rename(&mut skills, "A-1"), Err(DUPLICATE.into()));
        assert_eq!(rename(&mut skills, "요약"), Err(BUILTIN_NAME.into()));
        assert_eq!(rename(&mut skills, "두 낱말"), Err(NAME_RULE.into()));
        // Its own name in another case is a rename.
        rename(&mut skills, "A").unwrap();
        assert!(names(&skills).contains(&"A".to_owned()));

        // The other texts have their limits too.
        let with = |change: fn(&mut NewSkill)| {
            let mut skill = new("새-스킬", "지시");
            change(&mut skill);
            skill
        };
        let cases: [(NewSkill, &str); 9] = [
            (with(|s| s.title = "가".repeat(81)), TITLE_TOO_LONG),
            (
                with(|s| s.description = "가".repeat(201)),
                DESCRIPTION_TOO_LONG,
            ),
            (with(|s| s.argument_hint = "가".repeat(61)), HINT_TOO_LONG),
            (
                with(|s| s.instructions = "가".repeat(6_001)),
                INSTRUCTIONS_TOO_LONG,
            ),
            (with(|s| s.instructions = " \n ".into()), NO_INSTRUCTIONS),
            (with(|s| s.instructions = "가\u{0}나".into()), BAD_CHARS),
            (with(|s| s.title = "두\n줄".into()), ONE_LINE),
            (with(|s| s.description = "탭\t문자".into()), BAD_CHARS),
            (with(|s| s.argument_hint = "두\r줄".into()), ONE_LINE),
        ];
        for (skill, reason) in cases {
            assert_eq!(skills.create(&skill, 4), Err(reason.to_owned()));
        }
        let longest = NewSkill {
            name: "새-스킬".into(),
            title: "가".repeat(80),
            description: "가".repeat(200),
            instructions: "가".repeat(6_000),
            argument_hint: "가".repeat(60),
        };
        skills.create(&longest, 5).unwrap();
    }

    #[test]
    fn a_text_that_looks_like_a_secret_is_refused_everywhere() {
        let dir = TestDir::new();
        let mut skills = dir.load();
        skills.create(&new("안전", "평범한 지시"), 1).unwrap();
        let stored = dir.stored();
        let secret = "내 키는 sk-abc123def456ghi789 이다";
        let with = |change: fn(&mut NewSkill, &str)| {
            let mut skill = new("비밀", "지시");
            change(&mut skill, secret);
            skill
        };
        for skill in [
            with(|s, secret| s.title = secret.into()),
            with(|s, secret| s.description = secret.into()),
            with(|s, secret| s.argument_hint = secret.into()),
            with(|s, secret| s.instructions = secret.into()),
        ] {
            assert_eq!(
                skills.create(&skill, 2),
                Err("비밀값(API 키·토큰)으로 보이는 글은 스킬에 저장하지 않습니다.".into())
            );
        }
        // The line is named, the text is not repeated.
        assert_eq!(
            skills.create(&new("비밀", "첫 줄\n와이파이 비밀번호: hunter2"), 2),
            Err("2번째 줄이 비밀값(비밀번호·키 값)으로 보여 스킬에 저장하지 않습니다.".into())
        );
        assert_eq!(
            skills.update(
                "안전",
                &Patch {
                    instructions: Some("카드 4111 1111 1111 1111 로 결제".into()),
                    ..Patch::default()
                },
                3
            ),
            Err("비밀값(카드 번호)으로 보이는 글은 스킬에 저장하지 않습니다.".into())
        );
        assert_eq!(dir.stored(), stored);
        assert_eq!(item(&skills, "안전").instructions, "평범한 지시");
    }

    #[test]
    fn at_most_a_hundred_skills_of_the_users_own_are_kept() {
        let dir = TestDir::new();
        let mut skills = dir.load();
        for number in 0..MAX_USER_SKILLS {
            skills
                .create(&new(&format!("s{number}"), "지시"), 1)
                .unwrap();
        }
        assert_eq!(
            skills.create(&new("하나-더", "지시"), 2),
            Err(TOO_MANY.into())
        );
        assert_eq!(skills.duplicate("요약", 2), Err(TOO_MANY.into()));
        let report = skills
            .import(r#"{"name": "가져온", "instructions": "지시"}"#, 2)
            .unwrap();
        assert_eq!((report.imported, report.skipped), (0, 1));
        assert_eq!(skills.view().items.len(), 5 + MAX_USER_SKILLS);
        skills.delete("s0").unwrap();
        skills.create(&new("하나-더", "지시"), 3).unwrap();
        assert_eq!(dir.load().items().len(), MAX_USER_SKILLS);
    }

    #[test]
    fn imported_skills_come_in_switched_off_and_what_is_left_out_is_reported() {
        let dir = TestDir::new();
        let mut skills = dir.load();

        // One skill: what an export adds is not looked at.
        let one = json!({"name": "회의록", "title": "회의록 정리", "description": "설명",
            "instructions": "결정과 할 일을 나눈다.", "argument_hint": "[메모]",
            "enabled": true, "origin": "builtin", "updated_at_ms": 5});
        let report = skills.import(&one.to_string(), 10).unwrap();
        assert_eq!(
            report,
            ImportReport {
                imported: 1,
                skipped: 0,
                refused: Vec::new()
            }
        );
        assert_eq!(report.problem(), None);
        assert_eq!(skills.view().import, Some(report));
        assert_eq!(
            item(&skills, "회의록"),
            SkillUi {
                name: "회의록".into(),
                title: "회의록 정리".into(),
                description: "설명".into(),
                instructions: "결정과 할 일을 나눈다.".into(),
                argument_hint: "[메모]".into(),
                enabled: false,
                origin: Origin::Import,
                updated_at_ms: 10,
            }
        );
        assert_eq!(dir.stored()["items"][0]["origin"], "import");
        // Switched off, it cannot be called until the user switches it on.
        assert_eq!(skills.resolve("/회의록 메모"), Err(unknown("회의록")));
        // Its copy does not bring it into use either.
        assert_eq!(skills.duplicate("회의록", 11), Ok("회의록-복사".into()));
        assert!(!item(&skills, "회의록-복사").enabled);
        assert_eq!(skills.view().import, None);
        skills.set_enabled("회의록", true).unwrap();
        assert!(skills.resolve("/회의록 메모").is_ok());
        // Editing keeps where it came from.
        skills
            .update(
                "회의록",
                &Patch {
                    description: Some("고친 설명".into()),
                    ..Patch::default()
                },
                12,
            )
            .unwrap();
        assert_eq!(item(&skills, "회의록").origin, Origin::Import);

        // An array: every entry is judged by itself.
        let many = json!([
            {"name": "하루", "instructions": "하루를 정리한다."},
            {"name": "회의록", "instructions": "이미 있는 이름"},
            {"name": "요약", "instructions": "내장 이름"},
            {"name": "두 낱말", "instructions": "이름 규칙"},
            {"name": "비밀", "instructions": "키는 sk-abc123def456ghi789"},
            {"name": "모양", "instructions": 3},
            "스킬이 아님",
            {"name": "하루", "instructions": "같은 파일의 같은 이름"},
            {"name": "긴-지시", "instructions": "가".repeat(6_001)},
            {"name": "주간", "title": "주간 보고", "instructions": "한 주를 정리한다."},
        ]);
        let report = skills.import(&many.to_string(), 20).unwrap();
        assert_eq!((report.imported, report.skipped), (2, 3));
        assert_eq!(
            report.refused,
            [
                format!("4번째 스킬: {NAME_RULE}"),
                "5번째 스킬(/비밀): 비밀값(API 키·토큰)으로 보이는 글은 스킬에 저장하지 않습니다."
                    .to_owned(),
                format!("6번째 스킬: {IMPORT_BAD_SHAPE}"),
                format!("7번째 스킬: {IMPORT_BAD_SHAPE}"),
                format!("9번째 스킬(/긴-지시): {INSTRUCTIONS_TOO_LONG}"),
            ]
        );
        let problem = report.problem().unwrap();
        assert!(problem.starts_with(
            "스킬 2개를 가져왔습니다. 3개는 건너뛰었습니다(같은 이름이 있거나 100개 한도). 5개는 거절했습니다."
        ));
        assert!(!problem.contains("sk-abc"));
        for name in ["하루", "주간"] {
            let skill = item(&skills, name);
            assert_eq!((skill.enabled, skill.origin), (false, Origin::Import));
        }
        assert_eq!(item(&skills, "주간").title, "주간 보고");
        assert_eq!(
            item(&skills, "회의록").instructions,
            "결정과 할 일을 나눈다."
        );
        assert!(!fs::read_to_string(dir.file()).unwrap().contains("sk-abc"));

        // Not such JSON, nothing in it, too large: nothing changes.
        let before = dir.stored();
        for bad in ["", "{", "3", "\"글\"", "null", "[1, 2"] {
            assert_eq!(skills.import(bad, 30), Err(IMPORT_NOT_JSON.into()), "{bad}");
            assert_eq!(skills.view().import, None);
        }
        assert_eq!(skills.import("[]", 30), Err(IMPORT_EMPTY.into()));
        let large = json!({"name": "큰-파일", "instructions": "지시",
            "description": "a ".repeat(MAX_IMPORT_BYTES / 2)});
        assert_eq!(
            skills.import(&large.to_string(), 30),
            Err(IMPORT_TOO_LARGE.into())
        );
        assert_eq!(dir.stored(), before);
        // Nothing came in: the report says so and nothing is written.
        let report = skills
            .import(r#"[{"name": "하루", "instructions": "또"}]"#, 40)
            .unwrap();
        assert_eq!((report.imported, report.skipped), (0, 1));
        assert_eq!(dir.stored(), before);
    }

    #[test]
    fn a_message_calls_a_skill_only_with_a_name_right_after_one_slash() {
        assert_eq!(
            parse("/번역 영어 안녕하세요"),
            Invocation::Skill {
                name: "번역",
                arguments: "영어 안녕하세요"
            }
        );
        assert_eq!(
            parse("/요약"),
            Invocation::Skill {
                name: "요약",
                arguments: ""
            }
        );
        assert_eq!(
            parse("/요약\n\n긴 글 \n둘째 줄"),
            Invocation::Skill {
                name: "요약",
                arguments: "긴 글 \n둘째 줄"
            }
        );
        assert_eq!(
            parse("/my-skill\tx"),
            Invocation::Skill {
                name: "my-skill",
                arguments: "x"
            }
        );
        assert_eq!(parse("//요약 그대로"), Invocation::Escaped("/요약 그대로"));
        assert_eq!(parse("//"), Invocation::Escaped("/"));
        assert_eq!(parse("///셋"), Invocation::Escaped("//셋"));
        for plain in [
            "요약해 줘",
            "글 안의 /요약 은 아님",
            "/",
            "/ 요약",
            "/usr/bin/ls 가 뭐야?",
            "/요약: 이 글",
            "/a_b 인수",
        ] {
            assert_eq!(parse(plain), Invocation::Plain(plain), "{plain}");
        }
        let long = format!("/{} 인수", "a".repeat(MAX_NAME_CHARS + 1));
        assert_eq!(parse(&long), Invocation::Plain(&long));
    }

    #[test]
    fn a_call_becomes_the_arguments_and_the_block_and_an_unknown_name_is_refused() {
        let dir = TestDir::new();
        let mut skills = dir.load();
        let translate = item(&skills, "번역");
        assert_eq!(
            skills.resolve("/번역 영어 안녕하세요"),
            Ok(Resolved {
                prompt: "영어 안녕하세요".into(),
                skill: Some(Used {
                    name: "번역".into(),
                    title: "번역".into(),
                    block: format!(
                        "사용자가 고른 스킬 「번역」의 지시입니다:\n{}",
                        translate.instructions
                    ),
                }),
            })
        );
        // Without anything after the name the skill's default request.
        let alone = skills.resolve("/요약").unwrap();
        assert_eq!(alone.prompt, "위 지시대로 해 주세요.");
        assert_eq!(alone.skill.unwrap().name, "요약");

        // One of the user's own, called in another case: the mark has the
        // stored name and the title.
        skills
            .create(
                &NewSkill {
                    name: "Meeting".into(),
                    title: "회의록 정리".into(),
                    instructions: "결정과 할 일을 나눈다.".into(),
                    ..NewSkill::default()
                },
                1,
            )
            .unwrap();
        let used = skills.resolve("/meeting 오늘 메모").unwrap();
        assert_eq!(used.prompt, "오늘 메모");
        assert_eq!(
            used.skill,
            Some(Used {
                name: "Meeting".into(),
                title: "회의록 정리".into(),
                block: "사용자가 고른 스킬 「회의록 정리」의 지시입니다:\n결정과 할 일을 나눈다."
                    .into(),
            })
        );

        // Unknown and switched off read the same; nothing is sent.
        assert_eq!(
            skills.resolve("/없는스킬 인수"),
            Err("「/없는스킬」 스킬이 없습니다.".into())
        );
        skills.set_enabled("meeting", false).unwrap();
        assert_eq!(
            skills.resolve("/Meeting 메모"),
            Err("「/Meeting」 스킬이 없습니다.".into())
        );

        // `//` is never a skill: the text goes out without the first slash.
        for (message, sent) in [
            ("//요약 이건 그대로", "/요약 이건 그대로"),
            ("//없는스킬", "/없는스킬"),
            ("평범한 질문", "평범한 질문"),
            ("/usr/bin 이 뭐야", "/usr/bin 이 뭐야"),
        ] {
            assert_eq!(
                skills.resolve(message),
                Ok(Resolved {
                    prompt: sent.into(),
                    skill: None
                })
            );
        }
    }

    #[test]
    fn a_corrupt_file_is_preserved_and_only_the_built_in_skills_remain() {
        let valid = json!({"name": "회의록", "title": "회의록", "description": "",
            "instructions": "지시", "argument_hint": "", "enabled": true, "origin": "user",
            "created_at_ms": 1, "updated_at_ms": 1});
        let file = |disabled: Value, items: Value| {
            json!({"version": 1, "disabled_builtins": disabled, "items": items}).to_string()
        };
        let with = |field: &str, value: Value| {
            let mut skill = valid.clone();
            skill[field] = value;
            file(json!([]), json!([skill]))
        };
        let mut unknown_field = valid.clone();
        unknown_field["extra"] = json!(1);
        let corrupt = [
            "{".to_owned(),
            "[]".to_owned(),
            json!({"version": 2, "disabled_builtins": [], "items": []}).to_string(),
            json!({"version": 1, "items": []}).to_string(),
            file(json!(["없는-내장"]), json!([])),
            file(json!(["요약", "요약"]), json!([])),
            file(json!([]), json!([valid.clone(), valid.clone()])),
            file(json!([]), json!([unknown_field])),
            with("name", json!("두 낱말")),
            with("name", json!("요약")),
            with("title", json!("")),
            with("title", json!("가".repeat(81))),
            with("description", json!("두\n줄")),
            with("instructions", json!("")),
            with("instructions", json!(" 앞 공백")),
            with("instructions", json!("가".repeat(6_001))),
            with("argument_hint", json!("가".repeat(61))),
            with("origin", json!("builtin")),
            with("enabled", json!("yes")),
        ];
        for text in corrupt {
            let dir = TestDir::new();
            dir.write(&text);
            let mut skills = dir.load();
            assert_eq!(names(&skills), BUILTIN_NAMES, "{text}");
            assert_eq!(skills.view().error.as_deref(), Some(CORRUPT), "{text}");
            let kept = dir.names();
            assert_eq!(kept.len(), 1, "{text}");
            assert!(kept[0].starts_with("skills.json.corrupt-"));
            assert_eq!(
                fs::read_to_string(dir.0.join("ai").join(&kept[0])).unwrap(),
                text
            );
            // The next change starts a new file and the notice goes.
            skills.create(&new("새-스킬", "지시"), 1).unwrap();
            assert_eq!(skills.view().error, None);
            assert_eq!(dir.names().len(), 2);
        }

        // What this module writes is read back.
        let dir = TestDir::new();
        dir.write(&file(json!(["검토"]), json!([valid])));
        let skills = dir.load();
        assert_eq!(skills.view().error, None);
        assert_eq!(names(&skills)[5..], ["회의록"]);
        assert!(!item(&skills, "검토").enabled);

        // Something that is not a file is left alone and nothing is saved.
        let dir = TestDir::new();
        fs::create_dir_all(dir.file()).unwrap();
        let mut skills = dir.load();
        assert_eq!(skills.view().error.as_deref(), Some(UNREADABLE));
        assert_eq!(
            skills.create(&new("새-스킬", "지시"), 1),
            Err(UNREADABLE.into())
        );
        assert_eq!(names(&skills), BUILTIN_NAMES);
        assert!(dir.file().is_dir());
    }

    #[test]
    fn skill_permission_grant_non_amplification_preserves_enabled() {
        let tools: HashSet<String> = ["read_file".to_string(), "list_dir".to_string()].into();
        let paths = vec!["D:/safe/path".to_string()];
        let grant1 = SkillPermissionGrant::new(tools.clone(), paths.clone());

        let mut record = SkillRecord::new("my-tool", 1, Some(grant1), true);
        assert!(record.enabled);
        assert!(!record.requires_reapproval);

        // Version update with identical grant -> preserves enabled = true
        let grant2 = SkillPermissionGrant::new(tools.clone(), paths.clone());
        update_skill(&mut record, 2, Some(grant2));
        assert_eq!(record.version, 2);
        assert!(record.enabled);
        assert!(!record.requires_reapproval);

        // Version update with reduced grant (privilege reduction) -> preserves enabled = true
        let reduced_tools: HashSet<String> = ["read_file".to_string()].into();
        let grant3 = SkillPermissionGrant::new(reduced_tools, paths);
        update_skill(&mut record, 3, Some(grant3));
        assert_eq!(record.version, 3);
        assert!(record.enabled);
        assert!(!record.requires_reapproval);
    }

    #[test]
    fn skill_permission_grant_escalation_demotes_and_requires_reapproval() {
        let tools: HashSet<String> = ["read_file".to_string()].into();
        let paths = vec!["D:/safe/path".to_string()];
        let grant1 = SkillPermissionGrant::new(tools, paths.clone());

        let mut record = SkillRecord::new("my-tool", 1, Some(grant1), true);
        assert!(record.enabled);

        // Escalation: adding new tool "execute_command" -> demotes to enabled = false, requires_reapproval = true
        let mut escalated_tools: HashSet<String> = ["read_file".to_string()].into();
        escalated_tools.insert("execute_command".to_string());
        let grant2 = SkillPermissionGrant::new(escalated_tools, paths.clone());

        update_skill(&mut record, 2, Some(grant2));
        assert_eq!(record.version, 2);
        assert!(!record.enabled);
        assert!(record.requires_reapproval);

        // Escalation on path: adding new unauthorized path
        let mut record_path = SkillRecord::new(
            "path-tool",
            1,
            Some(SkillPermissionGrant::new(HashSet::new(), vec!["D:/safe".to_string()])),
            true,
        );
        let grant_path_esc = SkillPermissionGrant::new(
            HashSet::new(),
            vec!["D:/safe".to_string(), "C:/Windows".to_string()],
        );
        update_skill(&mut record_path, 2, Some(grant_path_esc));
        assert!(!record_path.enabled);
        assert!(record_path.requires_reapproval);

        // Path boundary attack tests: "D:/safe_evil", traversal "..", empty paths
        let base_grant = SkillPermissionGrant::new(HashSet::new(), vec!["D:/safe".to_string()]);
        let evil_boundary = SkillPermissionGrant::new(HashSet::new(), vec!["D:/safe_evil".to_string()]);
        assert!(base_grant.requires_reapproval(&evil_boundary), "Boundary attack D:/safe_evil must require reapproval");

        let traversal = SkillPermissionGrant::new(HashSet::new(), vec!["D:/safe/../../Windows".to_string()]);
        assert!(base_grant.requires_reapproval(&traversal), "Traversal attack must require reapproval");

        let empty_path = SkillPermissionGrant::new(HashSet::new(), vec!["".to_string()]);
        assert!(base_grant.requires_reapproval(&empty_path), "Empty path must require reapproval");

        // Subpath within boundary is allowed
        let safe_sub = SkillPermissionGrant::new(HashSet::new(), vec!["D:/safe/nested/file.txt".to_string()]);
        assert!(!base_grant.requires_reapproval(&safe_sub), "Safe subpath must not require reapproval");
    }

    #[test]
    fn skill_record_state_machine_prevents_unapproved_escalation_reset() {
        let tools1: HashSet<String> = ["read_file".to_string()].into();
        let grant1 = SkillPermissionGrant::new(tools1, vec!["D:/safe".to_string()]);
        let mut record = SkillRecord::new("audit-tool", 1, Some(grant1.clone()), true);
        assert!(record.enabled);

        // Update 1 -> 2: requests escalation (add "write_file")
        let mut tools2: HashSet<String> = ["read_file".to_string()].into();
        tools2.insert("write_file".to_string());
        let grant2 = SkillPermissionGrant::new(tools2.clone(), vec!["D:/safe".to_string()]);
        update_skill(&mut record, 2, Some(grant2.clone()));
        assert_eq!(record.version, 2);
        assert!(!record.enabled);
        assert!(record.requires_reapproval);
        // Baseline grant MUST remain grant1
        assert_eq!(record.grant.as_ref(), Some(&grant1));
        assert_eq!(record.pending_grant.as_ref(), Some(&grant2));

        // Update 2 -> 3 with the same grant2 WITHOUT user approval:
        // Must STILL require reapproval because baseline grant is still grant1!
        update_skill(&mut record, 3, Some(grant2.clone()));
        assert_eq!(record.version, 3);
        assert!(!record.enabled);
        assert!(record.requires_reapproval);
        assert_eq!(record.grant.as_ref(), Some(&grant1));

        // Explicit user approval promotes pending_grant to grant
        record.approve_pending();
        assert!(record.enabled);
        assert!(!record.requires_reapproval);
        assert_eq!(record.grant.as_ref(), Some(&grant2));
        assert!(record.pending_grant.is_none());
    }

    #[test]
    fn skills_store_manages_skill_records_and_syncs_status() {
        let dir = TestDir::new();
        let mut skills = dir.load();

        // Built-ins have initial records
        assert!(skills.record("요약").is_some());
        assert!(skills.record("요약").unwrap().enabled);

        // Import creates record with enabled = false
        let json = r#"[{"name": "감사-도구", "instructions": "보안 감사"}]"#;
        skills.import(json, 1000).unwrap();
        let rec = skills.record("감사-도구").expect("imported record exists");
        assert_eq!(rec.version, 1);
        assert!(!rec.enabled);

        // Update record with escalation
        let escalated = SkillPermissionGrant::new(
            ["write_file".to_string()].into(),
            vec!["D:/root".to_string()],
        );
        skills.update_skill_record("감사-도구", 2, Some(escalated)).unwrap();
        let rec = skills.record("감사-도구").unwrap();
        assert_eq!(rec.version, 2);
        assert!(rec.requires_reapproval);
        assert!(!rec.enabled);

        // Approve record promotes and enables
        skills.approve_skill_record("감사-도구").unwrap();
        let rec = skills.record("감사-도구").unwrap();
        assert!(!rec.requires_reapproval);
        assert!(rec.enabled);
    }

    #[test]
    fn skills_reapproval_blocks_set_enabled_and_persists_across_reload() {
        let dir = TestDir::new();
        let mut skills = dir.load();

        let json = r#"[{"name": "보안-검증", "instructions": "보안 검증 도구"}]"#;
        skills.import(json, 1000).unwrap();
        assert!(!skills.record("보안-검증").unwrap().enabled);

        // Update record with privilege escalation
        let escalated = SkillPermissionGrant::new(
            ["write_file".to_string(), "execute_command".to_string()].into(),
            vec!["D:/root".to_string()],
        );
        skills.update_skill_record("보안-검증", 2, Some(escalated.clone())).unwrap();
        let rec = skills.record("보안-검증").unwrap();
        assert_eq!(rec.version, 2);
        assert!(rec.requires_reapproval);
        assert!(!rec.enabled);

        // set_enabled(true) MUST be blocked while requires_reapproval is true!
        let err = skills.set_enabled("보안-검증", true);
        assert!(err.is_err(), "set_enabled(true) must be blocked when re-approval is required");

        // Reload skills from disk (simulating restart)
        let mut reloaded = dir.load();
        let rec = reloaded.record("보안-검증").expect("record persisted across restart");
        assert_eq!(rec.version, 2);
        assert!(rec.requires_reapproval, "requires_reapproval must persist across restart");
        assert_eq!(rec.pending_grant.as_ref(), Some(&escalated));
        assert!(!rec.enabled);

        // Still blocked on reloaded instance
        assert!(reloaded.set_enabled("보안-검증", true).is_err());

        // Approval clears reapproval requirement and enables skill
        reloaded.approve_skill_record("보안-검증").unwrap();
        let rec = reloaded.record("보안-검증").unwrap();
        assert!(!rec.requires_reapproval);
        assert!(rec.enabled);
        assert_eq!(rec.grant.as_ref(), Some(&escalated));
        assert!(rec.pending_grant.is_none());

        // Subsequent approve without pending grant must be refused
        assert!(reloaded.approve_skill_record("보안-검증").is_err());

        // Reload again and verify approved state is preserved
        let reloaded2 = dir.load();
        let rec2 = reloaded2.record("보안-검증").unwrap();
        assert!(!rec2.requires_reapproval);
        assert!(rec2.enabled);
        assert_eq!(rec2.grant.as_ref(), Some(&escalated));
    }

    #[test]
    fn skill_imported_defaults_to_disabled() {
        let dir = TestDir::new();
        let mut skills = dir.load();
        let json = r#"[{"name": "새-가져오기", "instructions": "가져온 지시문"}]"#;
        let report = skills.import(json, 1000).unwrap();
        assert_eq!(report.imported, 1);
        let imported = item(&skills, "새-가져오기");
        assert_eq!(imported.origin, Origin::Import);
        assert!(!imported.enabled, "Imported skills must default to enabled = false");
    }

    #[test]
    fn delete_removes_skill_record_without_ghost_entry() {
        let dir = TestDir::new();
        let mut skills = dir.load();
        skills
            .create(&new("임시-스킬", "지침"), 1000)
            .unwrap();
        assert!(skills.skill_record("임시-스킬").is_some());
        skills.delete("임시-스킬").unwrap();
        assert!(skills.skill_record("임시-스킬").is_none());

        let reloaded = dir.load();
        assert!(reloaded.skill_record("임시-스킬").is_none());
    }

    #[test]
    fn legacy_skill_rename_seeds_record_and_migrates_key() {
        let dir = TestDir::new();
        let legacy_json = serde_json::json!({
            "version": 1,
            "items": [{
                "name": "구형-이름",
                "title": "구형 제목",
                "description": "설명",
                "instructions": "지침",
                "argument_hint": "",
                "enabled": true,
                "origin": "user",
                "created_at_ms": 1000,
                "updated_at_ms": 1000
            }],
            "disabled_builtins": []
        });
        dir.write(&legacy_json.to_string());

        let mut skills = dir.load();
        assert!(skills.skill_record("구형-이름").is_some());

        // Update with rename
        skills
            .update(
                "구형-이름",
                &Patch {
                    new_name: Some("신규-이름".into()),
                    ..Default::default()
                },
                2000,
            )
            .unwrap();

        // Old record must be gone, new record must exist
        assert!(skills.skill_record("구형-이름").is_none());
        assert!(skills.skill_record("신규-이름").is_some());

        // Updating skill record for new name must succeed
        let grant = SkillPermissionGrant::new(
            ["read_file".to_string()].into(),
            vec!["D:/safe".to_string()],
        );
        skills
            .update_skill_record("신규-이름", 2, Some(grant))
            .unwrap();
        assert_eq!(skills.skill_record("신규-이름").unwrap().version, 2);

        // Reload and verify persistence
        let reloaded = dir.load();
        assert!(reloaded.skill_record("구형-이름").is_none());
        assert_eq!(reloaded.skill_record("신규-이름").unwrap().version, 2);
    }

    #[test]
    fn set_enabled_seeds_and_persists_builtin_and_legacy_skills() {
        let dir = TestDir::new();
        let legacy_json = serde_json::json!({
            "version": 1,
            "items": [{
                "name": "레거시-스킬",
                "title": "레거시 제목",
                "description": "설명",
                "instructions": "지침",
                "argument_hint": "",
                "enabled": true,
                "origin": "user",
                "created_at_ms": 1000,
                "updated_at_ms": 1000
            }],
            "disabled_builtins": []
        });
        dir.write(&legacy_json.to_string());

        let mut skills = dir.load();

        // 1. Legacy skill disabled
        skills.set_enabled("레거시-스킬", false).unwrap();
        assert!(!skills.skill_record("레거시-스킬").unwrap().enabled);

        // 2. Builtin skill disabled (e.g. web-search)
        let builtin_name = BUILTINS[0].name;
        skills.set_enabled(builtin_name, false).unwrap();
        assert!(!skills.skill_record(builtin_name).unwrap().enabled);

        // 3. Reload and verify persistence
        let reloaded = dir.load();
        assert!(!reloaded.skill_record("레거시-스킬").unwrap().enabled);
        assert!(!reloaded.skill_record(builtin_name).unwrap().enabled);
    }
}
