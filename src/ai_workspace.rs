use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::file_attach::MAX_IMAGE_BYTES;
use crate::page_context::{ContextKind, MAX_TEXT_CHARS};
use serde::{Deserialize, Serialize};
use uuid::{Uuid, Variant, Version};

mod store;
pub(crate) use store::read_stored;
pub use store::{load, load_disk_snapshot, save};

const LEGACY_VERSION: u32 = 1;
const VERSION: u32 = 2;
const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const WORKSPACE_RECORD_DIR: &str = "workspace-conversations";
pub const MAX_PROJECTS: usize = 100;
/// Refusal of a project save made from a stale view of the project.
pub const PROJECT_CONFLICT: &str =
    "다른 창에서 이 프로젝트가 먼저 바뀌었습니다. 최신 내용을 다시 불러온 뒤 저장하세요.";
/// The conversations that count. A conversation a run of a routine made and
/// nobody touched since does not (docs/CEF_CUTOVER.md, 2.2): however many
/// runs there were, the user can make a conversation. Which ones those are
/// is in the sessions, which this module does not read, so whoever makes a
/// conversation says how many there are
/// ([`Workspace::create_conversation_beside`]).
pub const MAX_CONVERSATIONS: usize = 500;
/// The entries a file may hold, counted or not: what keeps a broken file
/// from asking for memory without measure. Every one of the at most 50
/// routines keeps 30 conversations of its runs, 1,500 in all; this is room
/// for three times that beside the conversations that count.
pub const MAX_STORED_CONVERSATIONS: usize = 5_000;
/// The entries a run of a routine may add its conversation to: the room of
/// the conversations that count stays free, so runs never fill the file.
const MAX_ENTRIES_BEFORE_A_RUN: usize = MAX_STORED_CONVERSATIONS - MAX_CONVERSATIONS;
const RUN_CONVERSATIONS_FULL: &str =
    "대화가 너무 많아 루틴 실행의 대화를 만들 수 없습니다. 쓰지 않는 대화를 지워 주세요.";
pub const MAX_MESSAGES: usize = 200;
pub const MAX_MESSAGE_CHARS: usize = 128_000;
pub const MAX_INSTRUCTIONS_CHARS: usize = 8_000;
pub const MAX_TITLE_CHARS: usize = 120;
pub const MAX_PINNED_SUMMARY_CHARS: usize = 1_000;
pub const MAX_PROJECT_NAME_CHARS: usize = 80;
pub(crate) const MAX_MODEL_CHARS: usize = 120;
pub const MAX_MESSAGE_ATTACHMENTS: usize = 5;
const MAX_ATTACHMENT_TITLE_CHARS: usize = 200;
const MAX_ATTACHMENT_URL_BYTES: usize = 8_192;
const MAX_TOTAL_TEXT_CHARS: usize = 10_000_000;
const MAX_ROUTINE_ID_BYTES: usize = 128;
const MAX_ROUTINE_NAME_CHARS: usize = 80;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub version: u32,
    pub projects: Vec<Project>,
    pub conversations: Vec<Conversation>,
    pub active_id: Option<String>,
    #[serde(skip)]
    pub(crate) origin: store::Origin,
}

impl PartialEq for Workspace {
    fn eq(&self, other: &Self) -> bool {
        self.version == other.version
            && self.projects == other.projects
            && self.conversations == other.conversations
            && self.active_id == other.active_id
    }
}

impl Eq for Workspace {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub instructions: String,
}

/// Draft workspaces share the saved conversation bodies until one is edited.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Conversation {
    #[serde(with = "conversation_serde")]
    content: Arc<ConversationContent>,
}

#[derive(Clone, Debug)]
struct ConversationContent {
    fields: ConversationFields,
    revision: OnceLock<Uuid>,
    text_len: OnceLock<Result<usize, String>>,
    budget_len: OnceLock<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecSource {
    #[default]
    Cli,
    Mcp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecSession {
    pub source: ExecSource,
    pub visible: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_session: Option<ExecSession>,
    pub id: String,
    pub title: String,
    pub project_id: Option<String>,
    pub provider: String,
    pub model: String,
    pub messages: Vec<StoredMessage>,
    pub archived: bool,
    pub created_at: u64,
    pub updated_at: u64,
    /// When the user last read the conversation, in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<u64>,
    /// The personal summary the user pinned above the transcript
    /// ([`Workspace::set_pinned_summary`]). A note of the screen only: no
    /// provider, model context, branch or export ever gets it. Absent in every
    /// file written without it and left out then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_summary: Option<String>,
    /// The agent runtime the conversation runs on
    /// (docs/CEF_R2_AGENT_RUNTIME.md): [`RUNTIME_V1`], or absent for the
    /// structure that keeps its messages here. Absent in every file written
    /// without the new runtime and left out then, so such a conversation is
    /// stored as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    /// The name of the session folder of a `v1` conversation below
    /// `ai\sessions`: `<YYYY-MM-DD>_<conversation id>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_dir: Option<String>,
    /// The conversation this one was branched from
    /// (docs/CEF_R9_SESSIONS.md, 2). Absent in every other conversation and
    /// left out then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branched_from: Option<BranchedFrom>,
    /// The standalone routine that owns this conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routine_home: Option<String>,
    /// The routine that created this conversation for one run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routine_run: Option<String>,
    /// The project the routine was filed under when this run conversation was
    /// made. Only the task list shows it, to group the run; it is not
    /// `project_id`, which keeps its own meaning and wins when set. It is
    /// written once at creation and never inherited by a branch or a chat of
    /// the user. No prompt, permission or pruning rule reads it. Absent in
    /// every file written without it and left out then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routine_project_id: Option<String>,
    /// The parent and last run of a delegated conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) subagent: Option<SubagentMark>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) side_chat_parent_id: Option<String>,
    /// The user turned off the automatic use of the saved memory for the
    /// next turns of this conversation. Absent (false) is the normal state
    /// and follows the profile setting; true only ever removes the memory
    /// block from future prompts, it never switches the profile memory on.
    /// A branch keeps it. Left out in every file written without it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub memory_off: bool,
}

impl From<ConversationFields> for Conversation {
    fn from(fields: ConversationFields) -> Self {
        Self {
            content: Arc::new(ConversationContent {
                fields,
                revision: OnceLock::new(),
                text_len: OnceLock::new(),
                budget_len: OnceLock::new(),
            }),
        }
    }
}

impl Conversation {
    fn validate_contents(&self) -> Result<usize, String> {
        self.content
            .text_len
            .get_or_init(|| {
                let mut total = check_name(&self.title, MAX_TITLE_CHARS, "대화 제목")?;
                total += provider_model_text_len(&self.provider, &self.model)?;
                if let Some(summary) = &self.pinned_summary {
                    total += check_name(summary, MAX_PINNED_SUMMARY_CHARS, "대화 요약")?;
                }
                check_runtime(self)?;
                check_count(self.messages.len(), MAX_MESSAGES, "대화 메시지")?;
                for message in &self.messages {
                    check_message_uuid(&message.id)?;
                    total += message_text_len(message)?;
                    check_count(total, MAX_TOTAL_TEXT_CHARS, "AI 작업 공간 전체 텍스트 문자")?;
                }
                Ok(total)
            })
            .clone()
    }

    fn budget_len(&self) -> usize {
        *self.content.budget_len.get_or_init(|| {
            self.title.chars().count()
                + self.provider.len()
                + self.model.chars().count()
                + self
                    .pinned_summary
                    .as_ref()
                    .map_or(0, |summary| summary.chars().count())
                + self
                    .messages
                    .iter()
                    .map(|message| message.text.chars().count())
                    .sum::<usize>()
        })
    }
}

impl Deref for Conversation {
    type Target = ConversationFields;

    fn deref(&self) -> &Self::Target {
        &self.content.fields
    }
}

impl DerefMut for Conversation {
    fn deref_mut(&mut self) -> &mut Self::Target {
        let content = Arc::make_mut(&mut self.content);
        content.revision.take();
        content.text_len.take();
        content.budget_len.take();
        &mut content.fields
    }
}

impl PartialEq for Conversation {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.content, &other.content) || self.content.fields == other.content.fields
    }
}

impl Eq for Conversation {}

mod conversation_serde {
    use super::{Conversation, ConversationContent, ConversationFields};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub(super) fn serialize<S: Serializer>(
        content: &ConversationContent,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        content.fields.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Arc<ConversationContent>, D::Error> {
        Ok(Conversation::from(ConversationFields::deserialize(deserializer)?).content)
    }
}

impl Conversation {
    pub fn is_listed(&self) -> bool {
        self.exec_session.is_none_or(|session| session.visible)
    }

    /// An ordinary conversation of the user: no routine home or run, no
    /// subagent, no side chat. Only these have the memory choice.
    pub fn is_ordinary(&self) -> bool {
        self.routine_home.is_none()
            && self.routine_run.is_none()
            && self.subagent.is_none()
            && self.side_chat_parent_id.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SubagentMark {
    pub parent_id: String,
    pub tool_call_id: String,
    pub description: String,
    pub profile: crate::agent_rt::tools::subagent::Profile,
    pub read_only: bool,
    /// Present only for the current background run. Older children ran in the foreground.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_run_id: Option<String>,
    /// The last completion or suspension delivered to a waiter or the parent conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_event: Option<String>,
    pub started_at_ms: u64,
    pub finished_at_ms: Option<u64>,
}

/// The conversation a branch was taken from, with its title at that time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchedFrom {
    pub id: String,
    pub title: String,
}

/// The value of [`Conversation::runtime`] for the new agent runtime.
pub const RUNTIME_V1: &str = "v1";

impl Conversation {
    /// The conversation runs on the new agent runtime: its messages are
    /// the rows of its session folder, not `messages`.
    pub fn is_v1(&self) -> bool {
        self.runtime.as_deref() == Some(RUNTIME_V1)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredMessage {
    pub id: String,
    pub role: String,
    pub text: String,
    pub status: String,
    pub author: Option<MessageAuthor>,
    pub run_id: Option<String>,
    pub turn_id: Option<String>,
    /// Where the text attached to a user message came from
    /// (docs/CEF_C7_CONTEXT.md). Absent in files written before C7 and left
    /// out when empty, so a message without attachments is stored as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<MessageAttachment>,
    /// The routine that sent this user message by itself
    /// (docs/CEF_C9_ROUTINES.md). Absent in files written before C9 and for
    /// every message a person sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routine: Option<RoutineMark>,
    /// The message waited in the queue before it was sent
    /// (docs/CEF_C10_QUEUE.md). Absent in files written before C10 and for
    /// every message that was sent at once.
    #[serde(default, skip_serializing_if = "is_false")]
    pub queued: bool,
    /// The skill this user message called with `/name`
    /// (docs/CEF_C12_SKILLS.md); the text is what the user typed. Absent in
    /// files written before C12 and for every message without a skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<SkillMark>,
}

/// Which skill a message called, with its title at that time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillMark {
    pub name: String,
    pub title: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Which routine sent a message, with its name at that time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutineMark {
    pub id: String,
    pub name: String,
}

/// The source of one attachment of a sent message. What was attached (the
/// text, the bytes of an image) is never stored.
///
/// In the file an attachment has only the fields of its kind
/// (docs/CEF_C7_CONTEXT.md, docs/CEF_C11_FILES.md): a page or a selection
/// `{kind, title, url, stale, chars}`, a text file `{kind, title, chars}`
/// and an image `{kind, title, bytes, width, height}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "StoredAttachment", try_from = "StoredAttachment")]
pub struct MessageAttachment {
    pub kind: ContextKind,
    /// The title of the page, or the name of the file.
    pub title: String,
    /// The address of the page; empty for a file and an image.
    pub url: String,
    /// The tab was closed or showed another document when the message was sent.
    pub stale: bool,
    /// Characters of the attached text; 0 for an image.
    pub chars: usize,
    /// Bytes of an image; 0 for everything else.
    pub bytes: usize,
    /// The size of an image in pixels; 0 for everything else.
    pub width: u32,
    pub height: u32,
}

/// [`MessageAttachment`] as it is in the file.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredAttachment {
    kind: ContextKind,
    title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stale: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    height: Option<u32>,
}

impl From<MessageAttachment> for StoredAttachment {
    fn from(attachment: MessageAttachment) -> Self {
        let tab = attachment.kind.from_tab();
        let image = attachment.kind == ContextKind::Image;
        Self {
            kind: attachment.kind,
            title: attachment.title,
            url: tab.then_some(attachment.url),
            stale: tab.then_some(attachment.stale),
            chars: (!image).then_some(attachment.chars),
            bytes: image.then_some(attachment.bytes),
            width: image.then_some(attachment.width),
            height: image.then_some(attachment.height),
        }
    }
}

impl TryFrom<StoredAttachment> for MessageAttachment {
    type Error = String;

    /// Exactly the fields of the kind, no others.
    fn try_from(stored: StoredAttachment) -> Result<Self, String> {
        let tab = stored.kind.from_tab();
        let image = stored.kind == ContextKind::Image;
        if stored.url.is_some() != tab
            || stored.stale.is_some() != tab
            || stored.chars.is_some() == image
            || stored.bytes.is_some() != image
            || stored.width.is_some() != image
            || stored.height.is_some() != image
        {
            return Err("메시지 첨부의 항목이 종류와 맞지 않습니다.".into());
        }
        Ok(Self {
            kind: stored.kind,
            title: stored.title,
            url: stored.url.unwrap_or_default(),
            stale: stored.stale.unwrap_or_default(),
            chars: stored.chars.unwrap_or_default(),
            bytes: stored.bytes.unwrap_or_default(),
            width: stored.width.unwrap_or_default(),
            height: stored.height.unwrap_or_default(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageAuthor {
    pub provider: String,
    pub model: String,
}

impl StoredMessage {
    pub fn new(role: &str, text: String, status: &str, author: Option<MessageAuthor>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            role: role.into(),
            text,
            status: status.into(),
            author,
            run_id: None,
            turn_id: None,
            attachments: Vec::new(),
            routine: None,
            queued: false,
            skill: None,
        }
    }
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            version: VERSION,
            projects: Vec::new(),
            conversations: Vec::new(),
            active_id: None,
            origin: store::Origin::default(),
        }
    }
}

impl Workspace {
    /// An answer interrupted by a browser restart can no longer stream.
    pub fn cancel_interrupted(&mut self) {
        for conversation in &mut self.conversations {
            if !conversation
                .messages
                .iter()
                .any(|message| message.status == "streaming")
            {
                continue;
            }
            for message in &mut conversation.messages {
                if message.status == "streaming" {
                    message.status = "cancelled".into();
                }
            }
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.version != VERSION {
            return Err(format!(
                "지원하지 않는 AI 작업 공간 버전입니다 ({})",
                self.version
            ));
        }
        check_count(self.projects.len(), MAX_PROJECTS, "프로젝트")?;
        // How many of them count is looked at when one is made: a file is
        // held to what it may hold in all.
        check_count(
            self.conversations.len(),
            MAX_STORED_CONVERSATIONS,
            "저장된 대화",
        )?;

        let mut ids = HashSet::new();
        let mut project_ids = HashSet::new();
        let mut message_ids = HashSet::new();
        let mut total = 0;
        for project in &self.projects {
            check_id(&project.id, &mut ids)?;
            project_ids.insert(project.id.as_str());
            total += project_text_len(&project.name, &project.instructions)?;
        }

        let mut has_active = self.active_id.is_none();
        for conversation in &self.conversations {
            check_id(&conversation.id, &mut ids)?;
            if conversation
                .project_id
                .as_deref()
                .is_some_and(|id| !project_ids.contains(id))
            {
                return Err("대화에 연결된 프로젝트를 찾을 수 없습니다.".into());
            }
            if self.active_id.as_deref() == Some(conversation.id.as_str()) {
                has_active = true;
            }
            total += conversation.validate_contents()?;
            for message in &conversation.messages {
                if !message_ids.insert(message.id.as_str()) {
                    return Err("AI 작업 공간에 중복된 ID가 있습니다.".into());
                }
            }
            check_count(total, MAX_TOTAL_TEXT_CHARS, "AI 작업 공간 전체 텍스트 문자")?;
        }
        if !has_active {
            return Err("활성 대화를 찾을 수 없습니다.".into());
        }
        check_count(total, MAX_TOTAL_TEXT_CHARS, "AI 작업 공간 전체 텍스트 문자")
    }

    pub fn create_project(&mut self, name: &str, instructions: &str) -> Result<String, String> {
        check_count(self.projects.len() + 1, MAX_PROJECTS, "프로젝트")?;
        let name = name.trim();
        let new_len = project_text_len(name, instructions)?;
        self.check_text_budget(0, new_len)?;
        let id = self.new_id();
        self.projects.push(Project {
            id: id.clone(),
            name: name.into(),
            instructions: instructions.into(),
        });
        Ok(id)
    }

    pub fn update_project(
        &mut self,
        id: &str,
        name: &str,
        instructions: &str,
    ) -> Result<(), String> {
        let index = self.project_index(id)?;
        let name = name.trim();
        let new_len = project_text_len(name, instructions)?;
        let old = &self.projects[index];
        let old_len = old.name.chars().count() + old.instructions.chars().count();
        self.check_text_budget(old_len, new_len)?;
        let project = &mut self.projects[index];
        project.name = name.into();
        project.instructions = instructions.into();
        Ok(())
    }

    /// [`Self::update_project`] that first compares the stored name and
    /// instructions with what the screen showed when editing began. Another
    /// window's different save is refused with [`PROJECT_CONFLICT`] and left
    /// untouched; a save that would only write what is already stored is fine.
    pub fn update_project_expecting(
        &mut self,
        id: &str,
        name: &str,
        instructions: &str,
        expected_name: Option<&str>,
        expected_instructions: Option<&str>,
    ) -> Result<(), String> {
        let index = self.project_index(id)?;
        let old = &self.projects[index];
        let same = old.name == name.trim() && old.instructions == instructions;
        let stale = expected_name.is_some_and(|value| value != old.name)
            || expected_instructions.is_some_and(|value| value != old.instructions);
        if stale && !same {
            return Err(PROJECT_CONFLICT.into());
        }
        self.update_project(id, name, instructions)
    }

    pub fn delete_project(&mut self, id: &str) -> Result<(), String> {
        let index = self.project_index(id)?;
        self.projects.remove(index);
        for conversation in &mut self.conversations {
            if conversation.project_id.as_deref() == Some(id) {
                conversation.project_id = None;
                touch(conversation);
            }
        }
        Ok(())
    }

    pub fn create_conversation(
        &mut self,
        project_id: Option<&str>,
        provider: &str,
        model: &str,
    ) -> Result<String, String> {
        self.create_conversation_beside(0, project_id, provider, model)
    }

    /// [`Self::create_conversation`] where `uncounted` of the conversations
    /// there are do not count toward [`MAX_CONVERSATIONS`].
    pub fn create_conversation_beside(
        &mut self,
        uncounted: usize,
        project_id: Option<&str>,
        provider: &str,
        model: &str,
    ) -> Result<String, String> {
        let counted = self.conversations.len().saturating_sub(uncounted);
        check_count(counted + 1, MAX_CONVERSATIONS, "대화")?;
        self.add_conversation(project_id, provider, model)
    }

    /// The conversation of a run of a routine, made like any other. It does
    /// not count toward [`MAX_CONVERSATIONS`], so that limit does not hold
    /// it back; it is refused once the file has no room left beside the
    /// conversations that count.
    pub fn create_run_conversation(
        &mut self,
        provider: &str,
        model: &str,
    ) -> Result<String, String> {
        self.create_hidden_conversation(None, provider, model)
    }

    pub(crate) fn create_hidden_conversation(
        &mut self,
        project_id: Option<&str>,
        provider: &str,
        model: &str,
    ) -> Result<String, String> {
        if self.conversations.len() >= MAX_ENTRIES_BEFORE_A_RUN {
            return Err(RUN_CONVERSATIONS_FULL.into());
        }
        self.add_conversation(project_id, provider, model)
    }

    fn add_conversation(
        &mut self,
        project_id: Option<&str>,
        provider: &str,
        model: &str,
    ) -> Result<String, String> {
        const DEFAULT_TITLE: &str = "새 대화";
        check_count(
            self.conversations.len() + 1,
            MAX_STORED_CONVERSATIONS,
            "저장된 대화",
        )?;
        if let Some(id) = project_id {
            self.project_index(id)?;
        }
        let new_len = provider_model_text_len(provider, model)? + DEFAULT_TITLE.chars().count();
        self.check_text_budget(0, new_len)?;
        let id = self.new_id();
        let now = timestamp();
        self.conversations.push(
            ConversationFields {
                exec_session: None,
                id: id.clone(),
                title: DEFAULT_TITLE.into(),
                project_id: project_id.map(str::to_owned),
                provider: provider.into(),
                model: model.into(),
                messages: Vec::new(),
                archived: false,
                created_at: now,
                updated_at: now,
                read_at: None,
                pinned_summary: None,
                runtime: None,
                session_dir: None,
                branched_from: None,
                routine_home: None,
                routine_run: None,
                routine_project_id: None,
                subagent: None,
                side_chat_parent_id: None,
                memory_off: false,
            }
            .into(),
        );
        self.active_id = Some(id.clone());
        Ok(id)
    }

    /// Adds the conversation a branch of `source_id` is: the title, the
    /// project, the provider and the model of the source, unchanged, and
    /// `branched_from`. It is the conversation shown. The limit of the
    /// conversations holds as for a new one, with `uncounted` beside it.
    pub fn branch_conversation(
        &mut self,
        uncounted: usize,
        source_id: &str,
    ) -> Result<String, String> {
        let source = &self.conversations[self.conversation_index(source_id)?];
        let (title, project_id, provider, model, memory_off) = (
            source.title.clone(),
            source.project_id.clone(),
            source.provider.clone(),
            source.model.clone(),
            source.memory_off,
        );
        let counted = self.conversations.len().saturating_sub(uncounted);
        check_count(counted + 1, MAX_CONVERSATIONS, "대화")?;
        check_count(
            self.conversations.len() + 1,
            MAX_STORED_CONVERSATIONS,
            "저장된 대화",
        )?;
        if let Some(id) = &project_id {
            self.project_index(id)?;
        }
        let new_len = provider_model_text_len(&provider, &model)? + title.chars().count();
        self.check_text_budget(0, new_len)?;
        let id = self.new_id();
        let now = timestamp();
        self.conversations.push(
            ConversationFields {
                exec_session: None,
                id: id.clone(),
                routine_home: None,
                routine_run: None,
                routine_project_id: None,
                subagent: None,
                side_chat_parent_id: None,
                memory_off,
                branched_from: Some(BranchedFrom {
                    id: source_id.to_owned(),
                    title: title.clone(),
                }),
                title,
                project_id,
                provider,
                model,
                messages: Vec::new(),
                archived: false,
                created_at: now,
                updated_at: now,
                read_at: None,
                pinned_summary: None,
                runtime: None,
                session_dir: None,
            }
            .into(),
        );
        self.active_id = Some(id.clone());
        Ok(id)
    }

    /// Makes a conversation without messages one of the new agent runtime
    /// whose session folder is `session_dir`.
    pub fn mark_v1(&mut self, id: &str, session_dir: &str) -> Result<(), String> {
        let index = self.conversation_index(id)?;
        let conversation = &mut self.conversations[index];
        let previous = (
            conversation.runtime.replace(RUNTIME_V1.into()),
            conversation.session_dir.replace(session_dir.into()),
        );
        let checked = check_runtime(conversation);
        if checked.is_err() {
            (conversation.runtime, conversation.session_dir) = previous;
        }
        checked
    }

    pub fn rename_conversation(&mut self, id: &str, title: &str) -> Result<(), String> {
        let index = self.conversation_index(id)?;
        let title = title.trim();
        let new_len = check_name(title, MAX_TITLE_CHARS, "대화 제목")?;
        self.check_text_budget(self.conversations[index].title.chars().count(), new_len)?;
        let conversation = &mut self.conversations[index];
        conversation.title = title.into();
        touch(conversation);
        Ok(())
    }

    /// Pins `summary` (plain text, line breaks kept, trimmed) above the
    /// transcript of the conversation, or unpins with `None`. It is a note of
    /// the screen only, so the conversation is not touched: its place in the
    /// list stays.
    pub fn set_pinned_summary(&mut self, id: &str, summary: Option<&str>) -> Result<(), String> {
        let index = self.conversation_index(id)?;
        let next = match summary {
            None => None,
            Some(text) => {
                let text = text.replace("\r\n", "\n").replace('\r', "\n");
                let text = text.trim();
                let new_len = check_name(text, MAX_PINNED_SUMMARY_CHARS, "대화 요약")?;
                let old_len = self.conversations[index]
                    .pinned_summary
                    .as_ref()
                    .map_or(0, |old| old.chars().count());
                self.check_text_budget(old_len, new_len)?;
                Some(text.to_owned())
            }
        };
        self.conversations[index].pinned_summary = next;
        Ok(())
    }

    /// Turns the automatic use of the memory off or on again for the next
    /// turns of one ordinary conversation. Nothing else of it changes: the
    /// messages and its place in the list stay.
    pub fn set_memory_off(&mut self, id: &str, off: bool) -> Result<(), String> {
        let index = self.conversation_index(id)?;
        if !self.conversations[index].is_ordinary() {
            return Err("일반 대화에서만 기억 반영을 바꿀 수 있습니다.".into());
        }
        self.conversations[index].memory_off = off;
        Ok(())
    }

    pub fn set_archived(&mut self, id: &str, archived: bool) -> Result<(), String> {
        let index = self.conversation_index(id)?;
        let conversation = &mut self.conversations[index];
        if conversation.archived != archived {
            conversation.archived = archived;
            touch(conversation);
        }
        if archived && self.active_id.as_deref() == Some(id) {
            self.active_id = None;
        }
        Ok(())
    }

    pub fn delete_conversation(&mut self, id: &str) -> Result<(), String> {
        let index = self.conversation_index(id)?;
        self.conversations.remove(index);
        if self.active_id.as_deref() == Some(id) {
            self.active_id = None;
        }
        Ok(())
    }

    pub fn select_conversation(&mut self, id: &str) -> Result<(), String> {
        self.conversation_index(id)?;
        self.active_id = Some(id.into());
        Ok(())
    }

    pub(crate) fn conversation(&self, id: &str) -> Result<&Conversation, String> {
        self.conversation_index(id)
            .map(|index| &self.conversations[index])
    }

    pub(crate) fn set_read_at(&mut self, id: &str, now: u64) -> Result<(), String> {
        let index = self.conversation_index(id)?;
        let read_at = &mut self.conversations[index].read_at;
        *read_at = Some(read_at.unwrap_or_default().max(now));
        Ok(())
    }

    pub fn active(&self) -> Option<&Conversation> {
        let active_id = self.active_id.as_deref()?;
        self.conversations
            .iter()
            .find(|conversation| conversation.id == active_id)
    }

    pub fn active_mut(&mut self) -> Option<&mut Conversation> {
        let active_id = self.active_id.as_deref()?;
        self.conversations
            .iter_mut()
            .find(|conversation| conversation.id == active_id)
    }

    pub fn push_message(&mut self, id: &str, message: StoredMessage) -> Result<(), String> {
        let index = self.conversation_index(id)?;
        check_count(
            self.conversations[index].messages.len() + 1,
            MAX_MESSAGES,
            "대화 메시지",
        )?;
        self.check_text_budget(0, message_text_len(&message)?)?;
        check_message_uuid(&message.id)?;
        if self
            .conversations
            .iter()
            .flat_map(|conversation| &conversation.messages)
            .any(|existing| existing.id == message.id)
        {
            return Err("AI 작업 공간에 중복된 ID가 있습니다.".into());
        }
        let conversation = &mut self.conversations[index];
        conversation.messages.push(message);
        touch(conversation);
        Ok(())
    }

    pub fn update_message(
        &mut self,
        id: &str,
        message_index: usize,
        message: StoredMessage,
    ) -> Result<(), String> {
        let index = self.conversation_index(id)?;
        let old = self.conversations[index]
            .messages
            .get(message_index)
            .ok_or("대화에서 메시지를 찾을 수 없습니다.")?;
        if old.id != message.id || old.role != message.role || old.author != message.author {
            return Err("저장된 메시지의 ID, 역할 또는 작성자를 변경할 수 없습니다.".into());
        }
        self.check_text_budget(old.text.chars().count(), message_text_len(&message)?)?;
        let conversation = &mut self.conversations[index];
        conversation.messages[message_index] = message;
        touch(conversation);
        Ok(())
    }

    fn project_index(&self, id: &str) -> Result<usize, String> {
        self.projects
            .iter()
            .position(|project| project.id == id)
            .ok_or_else(|| "프로젝트를 찾을 수 없습니다.".into())
    }

    fn conversation_index(&self, id: &str) -> Result<usize, String> {
        self.conversations
            .iter()
            .position(|conversation| conversation.id == id)
            .ok_or_else(|| "대화를 찾을 수 없습니다.".into())
    }

    fn new_id(&self) -> String {
        loop {
            let id = Uuid::new_v4().to_string();
            if !self.projects.iter().any(|project| project.id == id)
                && !self
                    .conversations
                    .iter()
                    .any(|conversation| conversation.id == id)
            {
                return id;
            }
        }
    }

    fn check_text_budget(&self, old_len: usize, new_len: usize) -> Result<(), String> {
        if new_len <= old_len {
            return Ok(());
        }
        let project_chars: usize = self
            .projects
            .iter()
            .map(|project| project.name.chars().count() + project.instructions.chars().count())
            .sum();
        let conversation_chars: usize = self
            .conversations
            .iter()
            .map(Conversation::budget_len)
            .sum();
        check_count(
            project_chars + conversation_chars + (new_len - old_len),
            MAX_TOTAL_TEXT_CHARS,
            "AI 작업 공간 전체 텍스트 문자",
        )
    }
}

/// A conversation of the new runtime names the session folder of its own id
/// and keeps no messages here; any other conversation names no runtime.
fn check_runtime(conversation: &Conversation) -> Result<(), String> {
    const INVALID: &str = "대화의 실행 구조 정보가 올바르지 않습니다.";
    match (&conversation.runtime, &conversation.session_dir) {
        (None, None) => Ok(()),
        (Some(runtime), Some(folder))
            if runtime == RUNTIME_V1
                && conversation.messages.is_empty()
                && crate::agent_rt::session::id_of_folder(folder)
                    == Some(conversation.id.as_str()) =>
        {
            Ok(())
        }
        _ => Err(INVALID.into()),
    }
}

fn check_count(actual: usize, limit: usize, field: &str) -> Result<(), String> {
    if actual > limit {
        return Err(format!("{field} 상한({limit})을 넘었습니다."));
    }
    Ok(())
}

fn check_name(value: &str, limit: usize, field: &str) -> Result<usize, String> {
    if value.trim().is_empty() {
        return Err(format!("{field}을 입력하세요."));
    }
    let len = value.chars().count();
    check_count(len, limit, field)?;
    Ok(len)
}

fn check_id<'a>(id: &'a str, ids: &mut HashSet<&'a str>) -> Result<(), String> {
    canonical_random_uuid(id)?;
    if !ids.insert(id) {
        return Err("AI 작업 공간에 중복된 ID가 있습니다.".into());
    }
    Ok(())
}

fn canonical_random_uuid(id: &str) -> Result<Uuid, String> {
    let uuid = Uuid::parse_str(id).map_err(|_| "AI 작업 공간 ID 형식이 잘못되었습니다.")?;
    if uuid.get_version() != Some(Version::Random) || uuid.hyphenated().to_string() != id {
        return Err("AI 작업 공간 ID 형식이 잘못되었습니다.".into());
    }
    Ok(uuid)
}

fn check_message_uuid(id: &str) -> Result<(), String> {
    if canonical_random_uuid(id)?.get_variant() != Variant::RFC4122 {
        return Err("AI 작업 공간 ID 형식이 잘못되었습니다.".into());
    }
    Ok(())
}

fn project_text_len(name: &str, instructions: &str) -> Result<usize, String> {
    let name_len = check_name(name, MAX_PROJECT_NAME_CHARS, "프로젝트 이름")?;
    let instructions_len = instructions.chars().count();
    check_count(
        instructions_len,
        MAX_INSTRUCTIONS_CHARS,
        "프로젝트 지침 문자",
    )?;
    Ok(name_len + instructions_len)
}

fn provider_model_text_len(provider: &str, model: &str) -> Result<usize, String> {
    if crate::ai::Provider::from_key(provider).is_none() {
        return Err("지원하지 않는 AI 제공자입니다.".into());
    }
    let model_len = model.chars().count();
    check_count(model_len, MAX_MODEL_CHARS, "AI 모델 이름 문자")?;
    Ok(provider.len() + model_len)
}

fn message_text_len(message: &StoredMessage) -> Result<usize, String> {
    if !matches!(message.role.as_str(), "user" | "assistant") {
        return Err("대화 메시지 역할이 잘못되었습니다.".into());
    }
    if !matches!(
        message.status.as_str(),
        "complete" | "cancelled" | "error" | "streaming"
    ) {
        return Err("대화 메시지 상태가 잘못되었습니다.".into());
    }
    if let Some(author) = &message.author {
        if message.role != "assistant" {
            return Err("AI 작성자 정보는 답변 메시지에만 저장할 수 있습니다.".into());
        }
        provider_model_text_len(&author.provider, &author.model)?;
    }
    for id in [message.run_id.as_deref(), message.turn_id.as_deref()]
        .into_iter()
        .flatten()
    {
        check_message_uuid(id)?;
    }
    if !message.attachments.is_empty() && message.role != "user" {
        return Err("첨부 출처는 사용자 메시지에만 저장할 수 있습니다.".into());
    }
    check_count(
        message.attachments.len(),
        MAX_MESSAGE_ATTACHMENTS,
        "메시지 첨부",
    )?;
    let mut len = message.text.chars().count();
    check_count(len, MAX_MESSAGE_CHARS, "대화 메시지 문자")?;
    if message.queued && message.role != "user" {
        return Err("대기열 표시는 사용자 메시지에만 저장할 수 있습니다.".into());
    }
    if let Some(routine) = &message.routine {
        if message.role != "user" {
            return Err("루틴 표시는 사용자 메시지에만 저장할 수 있습니다.".into());
        }
        if routine.id.is_empty() || routine.id.len() > MAX_ROUTINE_ID_BYTES {
            return Err("루틴 표시의 ID가 잘못되었습니다.".into());
        }
        let name = routine.name.chars().count();
        check_count(name, MAX_ROUTINE_NAME_CHARS, "루틴 이름 문자")?;
        len += routine.id.len() + name;
    }
    if let Some(skill) = &message.skill {
        if message.role != "user" {
            return Err("스킬 표시는 사용자 메시지에만 저장할 수 있습니다.".into());
        }
        if !crate::skills::valid_name(&skill.name) {
            return Err("스킬 표시의 이름이 잘못되었습니다.".into());
        }
        let title = skill.title.chars().count();
        check_count(title, crate::skills::MAX_TITLE_CHARS, "스킬 제목 문자")?;
        len += skill.name.chars().count() + title;
    }
    for attachment in &message.attachments {
        let title = attachment.title.chars().count();
        check_count(title, MAX_ATTACHMENT_TITLE_CHARS, "첨부 제목 문자")?;
        check_count(
            attachment.url.len(),
            MAX_ATTACHMENT_URL_BYTES,
            "첨부 주소 바이트",
        )?;
        check_count(attachment.chars, MAX_TEXT_CHARS, "첨부 본문 문자")?;
        check_count(attachment.bytes, MAX_IMAGE_BYTES, "첨부 이미지 바이트")?;
        len += title + attachment.url.chars().count();
    }
    Ok(len)
}

fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn touch(conversation: &mut Conversation) {
    conversation.updated_at = conversation.updated_at.max(timestamp());
}

#[cfg(test)]
fn workspace_path(profile: &Path) -> PathBuf {
    profile.join("ai").join("workspace.json")
}

#[derive(Deserialize)]
struct WorkspaceVersion {
    version: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyWorkspace {
    #[serde(rename = "version")]
    _version: u32,
    projects: Vec<Project>,
    conversations: Vec<LegacyConversation>,
    active_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyConversation {
    id: String,
    title: String,
    project_id: Option<String>,
    provider: String,
    model: String,
    messages: Vec<LegacyMessage>,
    archived: bool,
    created_at: u64,
    updated_at: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyMessage {
    role: String,
    text: String,
    status: String,
}

impl From<LegacyWorkspace> for Workspace {
    fn from(legacy: LegacyWorkspace) -> Self {
        Self {
            version: VERSION,
            projects: legacy.projects,
            conversations: legacy
                .conversations
                .into_iter()
                .map(|conversation| {
                    ConversationFields {
                        exec_session: None,
                        id: conversation.id,
                        title: conversation.title,
                        project_id: conversation.project_id,
                        provider: conversation.provider,
                        model: conversation.model,
                        messages: conversation
                            .messages
                            .into_iter()
                            .map(|message| {
                                StoredMessage::new(
                                    &message.role,
                                    message.text,
                                    &message.status,
                                    None,
                                )
                            })
                            .collect(),
                        archived: conversation.archived,
                        created_at: conversation.created_at,
                        updated_at: conversation.updated_at,
                        read_at: None,
                        pinned_summary: None,
                        runtime: None,
                        session_dir: None,
                        branched_from: None,
                        routine_home: None,
                        routine_run: None,
                        routine_project_id: None,
                        subagent: None,
                        side_chat_parent_id: None,
                        memory_off: false,
                    }
                    .into()
                })
                .collect(),
            active_id: legacy.active_id,
            origin: store::Origin::default(),
        }
    }
}

fn read_workspace_bytes(file: &File, path: &Path) -> Result<Vec<u8>, String> {
    let metadata = file
        .metadata()
        .map_err(|error| format!("AI 작업 공간 파일 정보를 읽지 못했습니다: {error}"))?;
    if metadata.len() > MAX_FILE_BYTES as u64 {
        return Err("AI 작업 공간 파일의 32 MiB 상한을 넘었습니다. 원본을 보존합니다.".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            format!(
                "AI 작업 공간을 읽지 못했습니다 ({}): {error}",
                path.display()
            )
        })?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err("AI 작업 공간 파일의 32 MiB 상한을 넘었습니다. 원본을 보존합니다.".into());
    }
    Ok(bytes)
}

fn decode_workspace(bytes: &[u8], path: &Path) -> Result<(Workspace, u32), String> {
    let invalid_json = |error: serde_json::Error| {
        format!(
            "AI 작업 공간 파일이 손상되었습니다. 원본을 보존합니다 ({}): {error}",
            path.display()
        )
    };
    let invalid_workspace = |error: String| {
        format!(
            "AI 작업 공간 파일을 불러올 수 없습니다. 원본을 보존합니다 ({}): {error}",
            path.display()
        )
    };
    let version = serde_json::from_slice::<WorkspaceVersion>(bytes)
        .map_err(invalid_json)?
        .version;
    let workspace = match version {
        LEGACY_VERSION => {
            Workspace::from(serde_json::from_slice::<LegacyWorkspace>(bytes).map_err(invalid_json)?)
        }
        VERSION => serde_json::from_slice(bytes).map_err(invalid_json)?,
        version => {
            return Err(invalid_workspace(format!(
                "지원하지 않는 AI 작업 공간 버전입니다 ({version})"
            )));
        }
    };
    workspace.validate().map_err(invalid_workspace)?;
    Ok((workspace, version))
}

/// Reads a flat v1 or v2 workspace snapshot as [`load`] returns it:
/// an answer that was being written when the file was saved is one that was
/// stopped. `path` names the file in an error.
pub fn parse(bytes: &[u8], path: &Path) -> Result<Workspace, String> {
    let (mut workspace, _) = decode_workspace(bytes, path)?;
    workspace.cancel_interrupted();
    Ok(workspace)
}

/// The projects the user put away (docs/PARITY_MATRIX.md, ai.projects), in
/// `ai\project-archive.json` beside `workspace.json`:
///
/// ```json
/// {"version": 1, "archived": {"<project id>": <unix ms when put away>}}
/// ```
///
/// Not a field of [`Project`]: every build reads `workspace.json` with
/// `deny_unknown_fields`, so a new field there would make an older build
/// refuse the whole workspace. An older build does not know this file and
/// shows every project; nothing of a project is lost either way. The file is
/// directly in the account root, which no agent session may write.
///
/// A put-away project keeps its name, its instructions and its
/// conversations, which open and run as before; it is only no longer offered
/// as the project of a new conversation. Fields this build does not know are
/// ignored. A file that cannot be read is never replaced: until the next
/// start every project shows as not put away and a change is refused.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectArchive {
    archived: BTreeMap<String, u64>,
    error: Option<String>,
}

pub const PROJECT_ARCHIVE_FILE: &str = "project-archive.json";
const PROJECT_ARCHIVE_VERSION: u32 = 1;
const MAX_PROJECT_ARCHIVE_BYTES: u64 = 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct StoredProjectArchive {
    version: u32,
    #[serde(default)]
    archived: BTreeMap<String, u64>,
}

impl ProjectArchive {
    /// Reads the file of a profile; a missing file puts nothing away.
    pub fn load(profile: &Path) -> Self {
        let path = profile.join("ai").join(PROJECT_ARCHIVE_FILE);
        let unreadable = |detail: String| Self {
            archived: BTreeMap::new(),
            error: Some(format!(
                "보관한 프로젝트 목록을 읽지 못했습니다. 파일을 보존합니다 ({}): {detail}",
                path.display()
            )),
        };
        let bytes = match fs::metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(error) => return unreadable(error.to_string()),
            Ok(metadata) if !metadata.is_file() => return unreadable("파일이 아닙니다.".into()),
            Ok(metadata) if metadata.len() > MAX_PROJECT_ARCHIVE_BYTES => {
                return unreadable("파일이 너무 큽니다.".into())
            }
            Ok(_) => match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) => return unreadable(error.to_string()),
            },
        };
        match serde_json::from_slice::<StoredProjectArchive>(&bytes) {
            Ok(stored) if stored.version == PROJECT_ARCHIVE_VERSION => Self {
                archived: stored.archived,
                error: None,
            },
            Ok(stored) => unreadable(format!("지원하지 않는 버전입니다 ({})", stored.version)),
            Err(error) => unreadable(error.to_string()),
        }
    }

    /// When the project was put away; `None` while it is not.
    pub fn archived_at(&self, id: &str) -> Option<u64> {
        self.archived.get(id).copied()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn allow_new_assignment(&self, project_id: Option<&str>) -> Result<(), String> {
        if project_id.is_some_and(|id| self.archived.contains_key(id)) {
            return Err("보관한 프로젝트입니다. 설정에서 다시 꺼낸 뒤 선택하세요.".into());
        }
        Ok(())
    }

    /// Puts a project of `workspace` away or takes it back out, and writes
    /// the file before the change counts. Asking for the state the project
    /// is in already writes nothing, so a command sent twice does no harm.
    /// Entries of projects that are gone are dropped on the way.
    pub fn set(
        &mut self,
        profile: &Path,
        workspace: &Workspace,
        id: &str,
        archived: bool,
        now_ms: u64,
    ) -> Result<(), String> {
        workspace.project_index(id)?;
        let mut next = self.kept(workspace);
        if archived {
            next.entry(id.to_owned()).or_insert(now_ms);
        } else {
            next.remove(id);
        }
        self.write(profile, next)
    }

    /// Drops the entries of projects `workspace` no longer has, as after a
    /// project was deleted. Nothing is written when there are none.
    pub fn forget_missing(&mut self, profile: &Path, workspace: &Workspace) -> Result<(), String> {
        let next = self.kept(workspace);
        self.write(profile, next)
    }

    fn kept(&self, workspace: &Workspace) -> BTreeMap<String, u64> {
        self.archived
            .iter()
            .filter(|(id, _)| workspace.projects.iter().any(|project| &project.id == *id))
            .map(|(id, at)| (id.clone(), *at))
            .collect()
    }

    fn write(&mut self, profile: &Path, next: BTreeMap<String, u64>) -> Result<(), String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        if next == self.archived {
            return Ok(());
        }
        let bytes = serde_json::to_vec(&StoredProjectArchive {
            version: PROJECT_ARCHIVE_VERSION,
            archived: next.clone(),
        })
        .map_err(|error| format!("보관한 프로젝트 목록을 직렬화하지 못했습니다: {error}"))?;
        let directory = profile.join("ai");
        let failed = |error: io::Error| {
            format!("보관한 프로젝트 목록을 저장하지 못했습니다. 이전 상태를 유지합니다: {error}")
        };
        fs::create_dir_all(&directory).map_err(failed)?;
        let temporary = directory.join(format!("{PROJECT_ARCHIVE_FILE}.tmp-{}", Uuid::new_v4()));
        let written = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .and_then(|mut file| file.write_all(&bytes).and_then(|()| file.sync_all()))
            .and_then(|()| replace_file(&temporary, &directory.join(PROJECT_ARCHIVE_FILE)));
        if let Err(error) = written {
            let _ = fs::remove_file(&temporary);
            return Err(failed(error));
        }
        self.archived = next;
        Ok(())
    }
}

/// The icon and colour the user picked for a project (docs/PARITY_MATRIX.md,
/// ai.projects), in `ai\project-appearance.json` beside `workspace.json`:
///
/// ```json
/// {"version": 1, "projects": {"<project id>": {"icon": "folder", "color": "blue"}}}
/// ```
///
/// Its own file, not a field of [`Project`] (older builds refuse unknown
/// fields of `workspace.json`) and not part of `project-archive.json` (an
/// older build rewrites that file from what it knows and would drop the
/// styling). Both values are keys of a small allowlist; no asset is loaded.
/// A project without an entry has the default look. Values of a file written
/// by something else that are not on the allowlist show as the default and
/// stay in the file until the user changes that project; fields this build
/// does not know, and the entries of other projects, are kept. A file that
/// cannot be read is never replaced: every project shows the default look and
/// a change is refused until the next start.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectAppearance {
    projects: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
    extra: serde_json::Map<String, serde_json::Value>,
    error: Option<String>,
}

pub const PROJECT_APPEARANCE_FILE: &str = "project-appearance.json";
const PROJECT_APPEARANCE_VERSION: u32 = 1;
const MAX_PROJECT_APPEARANCE_BYTES: u64 = 1024 * 1024;
/// Icons of `ui-icons.js` that suit a project.
pub const PROJECT_ICONS: [&str; 10] = [
    "project", "folder", "file", "globe", "terminal", "clock", "sparkle", "shield", "list",
    "branch",
];
pub const PROJECT_COLORS: [&str; 7] = ["blue", "green", "amber", "red", "violet", "teal", "slate"];

#[derive(Serialize, Deserialize)]
struct StoredProjectAppearance {
    version: u32,
    #[serde(default)]
    projects: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

impl ProjectAppearance {
    /// Reads the file of a profile; a missing file gives every project the
    /// default look.
    pub fn load(profile: &Path) -> Self {
        let path = profile.join("ai").join(PROJECT_APPEARANCE_FILE);
        let unreadable = |detail: String| Self {
            error: Some(format!(
                "프로젝트 모양 설정을 읽지 못했습니다. 파일을 보존합니다 ({}): {detail}",
                path.display()
            )),
            ..Self::default()
        };
        let bytes = match fs::metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(error) => return unreadable(error.to_string()),
            Ok(metadata) if !metadata.is_file() => return unreadable("파일이 아닙니다.".into()),
            Ok(metadata) if metadata.len() > MAX_PROJECT_APPEARANCE_BYTES => {
                return unreadable("파일이 너무 큽니다.".into())
            }
            Ok(_) => match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) => return unreadable(error.to_string()),
            },
        };
        match serde_json::from_slice::<StoredProjectAppearance>(&bytes) {
            Ok(stored) if stored.version == PROJECT_APPEARANCE_VERSION => Self {
                projects: stored.projects,
                extra: stored.extra,
                error: None,
            },
            Ok(stored) => unreadable(format!("지원하지 않는 버전입니다 ({})", stored.version)),
            Err(error) => unreadable(error.to_string()),
        }
    }

    /// The icon and colour keys of a project; `None` is the default look.
    /// A value that is not on the allowlist counts as none.
    pub fn get(&self, id: &str) -> (Option<&'static str>, Option<&'static str>) {
        let Some(entry) = self.projects.get(id) else {
            return (None, None);
        };
        let pick = |key: &str, allowed: &[&'static str]| {
            entry
                .get(key)
                .and_then(serde_json::Value::as_str)
                .and_then(|value| allowed.iter().copied().find(|item| *item == value))
        };
        (pick("icon", &PROJECT_ICONS), pick("color", &PROJECT_COLORS))
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// An omitted part keeps its current value. An empty string resets that part,
    /// and omitting both resets the whole look. A value off the allowlist is refused
    /// before anything is written, as is a change while the file is
    /// unreadable. Asking for the look it has already writes nothing.
    pub fn set(
        &mut self,
        profile: &Path,
        workspace: &Workspace,
        id: &str,
        icon: Option<&str>,
        color: Option<&str>,
    ) -> Result<(), String> {
        workspace.project_index(id)?;
        let reset = icon.is_none() && color.is_none();
        let mut next = self.kept(workspace);
        let mut entry = next.remove(id).unwrap_or_default();
        for (key, value, allowed) in [
            ("icon", icon, PROJECT_ICONS.as_slice()),
            ("color", color, PROJECT_COLORS.as_slice()),
        ] {
            match value {
                Some("") => {
                    entry.remove(key);
                }
                Some(value) if allowed.contains(&value) => {
                    entry.insert(key.into(), serde_json::Value::String(value.to_owned()));
                }
                Some(_) => return Err("지원하지 않는 프로젝트 모양입니다.".into()),
                None if reset => {
                    entry.remove(key);
                }
                None => {}
            }
        }
        if !entry.is_empty() {
            next.insert(id.to_owned(), entry);
        }
        self.write(profile, next)
    }

    /// Drops the entries of projects `workspace` no longer has, as after a
    /// project was deleted. Nothing is written when there are none.
    pub fn forget_missing(&mut self, profile: &Path, workspace: &Workspace) -> Result<(), String> {
        let next = self.kept(workspace);
        self.write(profile, next)
    }

    fn kept(
        &self,
        workspace: &Workspace,
    ) -> BTreeMap<String, serde_json::Map<String, serde_json::Value>> {
        self.projects
            .iter()
            .filter(|(id, _)| workspace.projects.iter().any(|project| &project.id == *id))
            .map(|(id, entry)| (id.clone(), entry.clone()))
            .collect()
    }

    fn write(
        &mut self,
        profile: &Path,
        next: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
    ) -> Result<(), String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        if next == self.projects {
            return Ok(());
        }
        let bytes = serde_json::to_vec(&StoredProjectAppearance {
            version: PROJECT_APPEARANCE_VERSION,
            projects: next.clone(),
            extra: self.extra.clone(),
        })
        .map_err(|error| format!("프로젝트 모양 설정을 직렬화하지 못했습니다: {error}"))?;
        if bytes.len() as u64 > MAX_PROJECT_APPEARANCE_BYTES {
            return Err("프로젝트 모양 설정 파일이 너무 큽니다.".into());
        }
        let directory = profile.join("ai");
        let failed = |error: io::Error| {
            format!("프로젝트 모양 설정을 저장하지 못했습니다. 이전 상태를 유지합니다: {error}")
        };
        fs::create_dir_all(&directory).map_err(failed)?;
        let temporary = directory.join(format!("{PROJECT_APPEARANCE_FILE}.tmp-{}", Uuid::new_v4()));
        let written = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .and_then(|mut file| file.write_all(&bytes).and_then(|()| file.sync_all()))
            .and_then(|()| replace_file(&temporary, &directory.join(PROJECT_APPEARANCE_FILE)));
        if let Err(error) = written {
            let _ = fs::remove_file(&temporary);
            return Err(failed(error));
        }
        self.projects = next;
        Ok(())
    }
}

/// The most files linked to one project, the most bytes of one file and of
/// all of a project. The text is sent with every question of the project, so
/// it stays beside the 8,000-character instructions in size; a command
/// carrying one is far below `MAX_COMMAND_BYTES`.
pub const MAX_PROJECT_FILES: usize = 4;
pub const MAX_PROJECT_FILE_BYTES: usize = 8 * 1024;
pub const MAX_PROJECT_FILES_TOTAL_BYTES: usize = 16 * 1024;
pub const MAX_PROJECT_FILE_NAME_CHARS: usize = 80;
pub const PROJECT_FILES_FILE: &str = "project-files.json";
const PROJECT_FILES_VERSION: u32 = 1;
/// 100 projects of 16 KiB with every line break written as `\n`.
const MAX_PROJECT_FILES_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// A copy of a text file the user linked to a project. Only this copy is
/// kept: no path, no handle to the original.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectFile {
    pub id: String,
    pub name: String,
    pub text: String,
}

/// What the screens learn of a linked file: never its text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProjectFileMeta {
    pub id: String,
    pub name: String,
    pub bytes: usize,
}

/// The text files linked to projects (docs/PARITY_MATRIX.md, ai.projects),
/// in `ai\project-files.json` beside `workspace.json`:
///
/// ```json
/// {"version": 1, "projects": {"<project id>": [{"id": "<uuid>", "name": "a.md", "text": "..."}]}}
/// ```
///
/// Its own file for the reasons of [`ProjectArchive`]: a field of [`Project`]
/// would make an older build refuse `workspace.json`, and `workspace.json`
/// is part of the whole state every screen gets, which must not carry the
/// texts. A profile without the file has no linked file. A file that cannot
/// be read, or holds a project beyond the limits, is never replaced: no text
/// goes to a model, every project shows no file and a change is refused until
/// the next start. Fields this build does not know are kept.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectFiles {
    projects: BTreeMap<String, Vec<ProjectFile>>,
    extra: serde_json::Map<String, serde_json::Value>,
    error: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct StoredProjectFiles {
    version: u32,
    #[serde(default)]
    projects: BTreeMap<String, Vec<ProjectFile>>,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

/// The name and text of a file as they are stored, or why they are refused.
/// The name loses any folder part and must end in `.txt` or `.md`; the text
/// loses a leading byte order mark, has its line breaks made `\n`, and may
/// hold no other control character, no bidirectional override and no
/// separator that is not a line break. It must be neither empty nor larger
/// than [`MAX_PROJECT_FILE_BYTES`].
pub fn clean_project_file(name: &str, text: &str) -> Result<(String, String), String> {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default().trim();
    let name_chars = name.chars().count();
    if name.is_empty() || name == "." || name == ".." {
        return Err("파일 이름을 확인할 수 없습니다.".into());
    }
    if name_chars > MAX_PROJECT_FILE_NAME_CHARS {
        return Err(format!(
            "파일 이름은 {MAX_PROJECT_FILE_NAME_CHARS}자까지 쓸 수 있습니다."
        ));
    }
    if name
        .chars()
        .any(|c| c.is_control() || "<>:\"|?*".contains(c) || is_hidden_format(c))
    {
        return Err("파일 이름에 쓸 수 없는 문자가 있습니다.".into());
    }
    let lower = name.to_lowercase();
    let stem = lower
        .strip_suffix(".txt")
        .or_else(|| lower.strip_suffix(".md"));
    if stem.is_none_or(|stem| stem.trim().is_empty()) {
        return Err("연결할 수 있는 파일은 .txt와 .md입니다.".into());
    }
    if text.len() > 3 * MAX_PROJECT_FILE_BYTES {
        return Err(too_big_file());
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    if text.trim().is_empty() {
        return Err("비어 있는 파일은 연결할 수 없습니다.".into());
    }
    if text
        .chars()
        .any(|c| (c.is_control() && c != '\n' && c != '\t') || is_hidden_format(c))
    {
        return Err("제어 문자가 들어 있는 파일은 연결할 수 없습니다.".into());
    }
    if text.len() > MAX_PROJECT_FILE_BYTES {
        return Err(too_big_file());
    }
    Ok((name.to_owned(), text))
}

fn too_big_file() -> String {
    format!(
        "파일은 {} KiB까지 연결할 수 있습니다.",
        MAX_PROJECT_FILE_BYTES / 1024
    )
}

/// Characters that change how a text reads without being seen.
fn is_hidden_format(c: char) -> bool {
    matches!(
        c,
        '\u{feff}' | '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

fn check_project_files(files: &[ProjectFile]) -> Result<(), String> {
    check_count(files.len(), MAX_PROJECT_FILES, "프로젝트 파일")?;
    let mut total = 0;
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    for file in files {
        canonical_random_uuid(&file.id)?;
        let (name, text) = clean_project_file(&file.name, &file.text)?;
        if name != file.name || text != file.text {
            return Err("프로젝트 파일 형식이 올바르지 않습니다.".into());
        }
        if !ids.insert(file.id.as_str()) || !names.insert(file.name.to_lowercase()) {
            return Err("프로젝트 파일이 겹칩니다.".into());
        }
        total += file.text.len();
    }
    check_count(
        total,
        MAX_PROJECT_FILES_TOTAL_BYTES,
        "프로젝트 파일 전체 바이트",
    )
}

impl ProjectFiles {
    /// Reads the file of a profile; a missing file links nothing.
    pub fn load(profile: &Path) -> Self {
        let path = profile.join("ai").join(PROJECT_FILES_FILE);
        let unreadable = |detail: String| Self {
            error: Some(format!(
                "프로젝트 파일 목록을 읽지 못했습니다. 파일을 보존합니다 ({}): {detail}",
                path.display()
            )),
            ..Self::default()
        };
        let bytes = match fs::metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(error) => return unreadable(error.to_string()),
            Ok(metadata) if !metadata.is_file() => return unreadable("파일이 아닙니다.".into()),
            Ok(metadata) if metadata.len() > MAX_PROJECT_FILES_FILE_BYTES => {
                return unreadable("파일이 너무 큽니다.".into())
            }
            Ok(_) => match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) => return unreadable(error.to_string()),
            },
        };
        match serde_json::from_slice::<StoredProjectFiles>(&bytes) {
            Ok(stored) if stored.version == PROJECT_FILES_VERSION => {
                match stored
                    .projects
                    .values()
                    .try_for_each(|files| check_project_files(files))
                {
                    Ok(()) => Self {
                        projects: stored.projects,
                        extra: stored.extra,
                        error: None,
                    },
                    Err(error) => unreadable(error),
                }
            }
            Ok(stored) => unreadable(format!("지원하지 않는 버전입니다 ({})", stored.version)),
            Err(error) => unreadable(error.to_string()),
        }
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The files of a project with their text, for the prompt of a turn.
    pub fn files(&self, project_id: &str) -> &[ProjectFile] {
        self.projects.get(project_id).map_or(&[], Vec::as_slice)
    }

    /// The files of a project as the screens get them.
    pub fn metas(&self, project_id: &str) -> Vec<ProjectFileMeta> {
        self.files(project_id)
            .iter()
            .map(|file| ProjectFileMeta {
                id: file.id.clone(),
                name: file.name.clone(),
                bytes: file.text.len(),
            })
            .collect()
    }

    /// Links a copy of a file to a project of `workspace` and returns its id.
    /// `known` are the ids the screen showed: when the project holds other
    /// files by now, another window changed it and nothing is written. The
    /// caller refuses a put-away project.
    pub fn add(
        &mut self,
        profile: &Path,
        workspace: &Workspace,
        project_id: &str,
        known: &[String],
        name: &str,
        text: &str,
    ) -> Result<String, String> {
        self.put(profile, workspace, project_id, known, None, name, text)
    }

    /// Replaces the copy `file_id` by a new one with a new id, in the same
    /// place of the list; the other files stay as they are. The old id is
    /// gone, so a stale screen can neither replace nor unlink the new copy.
    /// The new name may be the name of the file it replaces.
    #[allow(clippy::too_many_arguments)]
    pub fn replace(
        &mut self,
        profile: &Path,
        workspace: &Workspace,
        project_id: &str,
        known: &[String],
        file_id: &str,
        name: &str,
        text: &str,
    ) -> Result<String, String> {
        self.put(
            profile,
            workspace,
            project_id,
            known,
            Some(file_id),
            name,
            text,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn put(
        &mut self,
        profile: &Path,
        workspace: &Workspace,
        project_id: &str,
        known: &[String],
        replacing: Option<&str>,
        name: &str,
        text: &str,
    ) -> Result<String, String> {
        workspace.project_index(project_id)?;
        let mut next = self.kept(workspace);
        let files = next.entry(project_id.to_owned()).or_default();
        if !files.iter().map(|file| &file.id).eq(known.iter()) {
            return Err("다른 창에서 연결된 파일을 바꿨습니다. 화면을 새로 확인하세요.".into());
        }
        let slot = match replacing {
            None => None,
            Some(file_id) => Some(
                files
                    .iter()
                    .position(|file| file.id == file_id)
                    .ok_or("이미 연결이 해제되었거나 교체된 파일입니다.")?,
            ),
        };
        let (name, text) = clean_project_file(name, text)?;
        if files.iter().enumerate().any(|(index, file)| {
            Some(index) != slot && file.name.to_lowercase() == name.to_lowercase()
        }) {
            return Err("같은 이름의 파일이 이미 연결되어 있습니다.".into());
        }
        let id = Uuid::new_v4().to_string();
        let file = ProjectFile {
            id: id.clone(),
            name,
            text,
        };
        match slot {
            Some(index) => files[index] = file,
            None => files.push(file),
        }
        check_project_files(files)?;
        self.write(profile, next)?;
        Ok(id)
    }

    /// The stored copy of one file, for the screen that asked to read it.
    pub fn file(&self, project_id: &str, file_id: &str) -> Option<&ProjectFile> {
        self.files(project_id)
            .iter()
            .find(|file| file.id == file_id)
    }

    /// Unlinks one file by its id. A file that is gone already changes
    /// nothing else and is refused, so a stale screen never removes another.
    pub fn remove(
        &mut self,
        profile: &Path,
        workspace: &Workspace,
        project_id: &str,
        file_id: &str,
    ) -> Result<(), String> {
        workspace.project_index(project_id)?;
        let mut next = self.kept(workspace);
        let files = next.entry(project_id.to_owned()).or_default();
        let before = files.len();
        files.retain(|file| file.id != file_id);
        if files.len() == before {
            return Err("이미 연결이 해제된 파일입니다.".into());
        }
        self.write(profile, next)
    }

    /// Drops the files of projects `workspace` no longer has, as after a
    /// project was deleted. Nothing is written when there are none.
    pub fn forget_missing(&mut self, profile: &Path, workspace: &Workspace) -> Result<(), String> {
        let next = self.kept(workspace);
        self.write(profile, next)
    }

    fn kept(&self, workspace: &Workspace) -> BTreeMap<String, Vec<ProjectFile>> {
        self.projects
            .iter()
            .filter(|(id, files)| {
                !files.is_empty() && workspace.projects.iter().any(|project| &project.id == *id)
            })
            .map(|(id, files)| (id.clone(), files.clone()))
            .collect()
    }

    fn write(
        &mut self,
        profile: &Path,
        mut next: BTreeMap<String, Vec<ProjectFile>>,
    ) -> Result<(), String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        next.retain(|_, files| !files.is_empty());
        let current: BTreeMap<_, _> = self
            .projects
            .iter()
            .filter(|(_, files)| !files.is_empty())
            .collect();
        if next
            .iter()
            .eq(current.iter().map(|(id, files)| (*id, *files)))
        {
            return Ok(());
        }
        let bytes = serde_json::to_vec(&StoredProjectFiles {
            version: PROJECT_FILES_VERSION,
            projects: next.clone(),
            extra: self.extra.clone(),
        })
        .map_err(|error| format!("프로젝트 파일 목록을 직렬화하지 못했습니다: {error}"))?;
        if bytes.len() as u64 > MAX_PROJECT_FILES_FILE_BYTES {
            return Err("프로젝트 파일 목록이 너무 큽니다.".into());
        }
        let directory = profile.join("ai");
        let failed = |error: io::Error| {
            format!("프로젝트 파일 목록을 저장하지 못했습니다. 이전 상태를 유지합니다: {error}")
        };
        fs::create_dir_all(&directory).map_err(failed)?;
        let temporary = directory.join(format!("{PROJECT_FILES_FILE}.tmp-{}", Uuid::new_v4()));
        let written = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .and_then(|mut file| file.write_all(&bytes).and_then(|()| file.sync_all()))
            .and_then(|()| replace_file(&temporary, &directory.join(PROJECT_FILES_FILE)));
        if let Err(error) = written {
            let _ = fs::remove_file(&temporary);
            return Err(failed(error));
        }
        self.projects = next;
        Ok(())
    }
}

struct BoundedBuffer(Vec<u8>);

impl Write for BoundedBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_FILE_BYTES - self.0.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "AI 작업 공간 파일의 32 MiB 상한을 넘었습니다.",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(windows)]
fn move_file(source: &Path, target: &Path, replace: bool) -> io::Result<()> {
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
            "파일 경로에 NUL 문자가 있습니다.",
        ));
    }
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    let flags = if replace {
        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH
    } else {
        MOVEFILE_WRITE_THROUGH
    };
    // Both NUL-terminated paths remain valid for the call and are on one volume.
    let result = unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), flags) };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(windows)]
pub(crate) fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    move_file(source, target, true)
}

#[cfg(not(windows))]
pub(crate) fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)
}

/// Gives a file or a folder a name nothing has yet, on the same volume.
/// When something has the name already the call fails and both stay as
/// they are: nothing is ever replaced by this.
#[cfg(windows)]
pub(crate) fn move_new(source: &Path, target: &Path) -> io::Result<()> {
    move_file(source, target, false)
}

/// See the Windows one. Here the name is looked at first, which is as good
/// while one process works in the folder.
#[cfg(not(windows))]
pub(crate) fn move_new(source: &Path, target: &Path) -> io::Result<()> {
    if fs::symlink_metadata(target).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "the target exists already",
        ));
    }
    fs::rename(source, target)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY_WORKSPACE: &str = r#"{
  "version": 1,
  "projects": [{"id":"00000000-0000-4000-8000-000000000001","name":"프로젝트","instructions":"지침"}],
  "conversations": [{
    "id":"00000000-0000-4000-8000-000000000002", "title":"기존 대화",
    "project_id":"00000000-0000-4000-8000-000000000001", "provider":"claude-code", "model":"sonnet",
    "messages":[
      {"role":"user","text":"질문","status":"complete"},
      {"role":"assistant","text":"이전 답변","status":"complete"},
      {"role":"assistant","text":"작성 중","status":"streaming"}
    ],
    "archived":false, "created_at":20, "updated_at":50
  }],
  "active_id":"00000000-0000-4000-8000-000000000002"
}
"#;

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("naru-ai-workspace-test-{}", Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            // The directory was created with a fresh UUID beneath the test TEMP.
            let ai = self.0.join("ai");
            let records = ai.join(WORKSPACE_RECORD_DIR);
            for directory in [&records, &ai] {
                if let Ok(entries) = fs::read_dir(directory) {
                    for entry in entries.flatten() {
                        let _ = fs::remove_file(entry.path());
                    }
                }
                let _ = fs::remove_dir(directory);
            }
            let _ = fs::remove_dir(&self.0);
        }
    }

    fn message(text: String, status: &str) -> StoredMessage {
        StoredMessage::new("assistant", text, status, None)
    }

    #[test]
    fn saves_replaces_and_restores_interrupted_messages_without_rewriting() {
        let directory = TestDirectory::new();
        let mut workspace = load(&directory.0).unwrap();
        assert_eq!(workspace, Workspace::default());
        let project = workspace
            .create_project("첫 프로젝트", "한국어로 답합니다.")
            .unwrap();
        let id = workspace
            .create_conversation(Some(&project), "openai-codex", "")
            .unwrap();
        save(&directory.0, &workspace).unwrap();
        workspace.rename_conversation(&id, "한글 대화").unwrap();
        let mut reply = message("작성 중".into(), "streaming");
        reply.author = Some(MessageAuthor {
            provider: "openai-codex".into(),
            model: "original-model".into(),
        });
        workspace.push_message(&id, reply).unwrap();
        let conversation = workspace.active_mut().unwrap();
        conversation.provider = "claude-code".into();
        conversation.model = "sonnet".into();
        save(&directory.0, &workspace).unwrap();
        let path = workspace_path(&directory.0);
        let original = fs::read(&path).unwrap();
        let restored = load(&directory.0).unwrap();
        workspace.active_mut().unwrap().messages[0].status = "cancelled".into();
        assert_eq!(restored, workspace);
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn invalid_data_is_reported_and_preserved() {
        let directory = TestDirectory::new();
        let path = workspace_path(&directory.0);
        fs::create_dir(path.parent().unwrap()).unwrap();
        for original in [
            "{broken",
            r#"{"version":3,"projects":[],"conversations":[],"active_id":null}"#,
        ] {
            fs::write(&path, original).unwrap();
            assert!(load(&directory.0).is_err());
            assert!(save(&directory.0, &Workspace::default()).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
        }
    }

    #[test]
    fn migrates_v1_in_memory_and_backs_up_original_on_first_save() {
        let directory = TestDirectory::new();
        let path = workspace_path(&directory.0);
        let backup = path.with_file_name("workspace.v1-backup.json");
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(&path, LEGACY_WORKSPACE).unwrap();

        let workspace = load(&directory.0).unwrap();
        let conversation = workspace.active().unwrap();
        assert_eq!(workspace.version, VERSION);
        assert_eq!(
            conversation.project_id.as_deref(),
            Some(workspace.projects[0].id.as_str())
        );
        assert_eq!((conversation.created_at, conversation.updated_at), (20, 50));
        assert_eq!(conversation.messages[1].text, "이전 답변");
        assert_eq!(conversation.messages[1].status, "complete");
        assert_eq!(conversation.messages[2].text, "작성 중");
        assert_eq!(conversation.messages[2].status, "cancelled");
        for message in &conversation.messages {
            check_message_uuid(&message.id).unwrap();
            assert_eq!(message.author, None);
            assert_eq!(message.run_id, None);
            assert_eq!(message.turn_id, None);
        }
        assert_eq!(fs::read(&path).unwrap(), LEGACY_WORKSPACE.as_bytes());
        assert!(!backup.exists());

        save(&directory.0, &workspace).unwrap();
        assert_eq!(fs::read(&backup).unwrap(), LEGACY_WORKSPACE.as_bytes());
        assert_eq!(load(&directory.0).unwrap(), workspace);
        save(&directory.0, &workspace).unwrap();
        assert_eq!(fs::read(&backup).unwrap(), LEGACY_WORKSPACE.as_bytes());
    }

    #[test]
    fn migration_rejects_invalid_or_different_backups_and_accepts_a_matching_backup() {
        let directory = TestDirectory::new();
        let path = workspace_path(&directory.0);
        let backup = path.with_file_name("workspace.v1-backup.json");
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(&path, LEGACY_WORKSPACE).unwrap();
        let workspace = load(&directory.0).unwrap();
        for bytes in [
            "{invalid".to_owned(),
            LEGACY_WORKSPACE.replace("질문", "다른 질문"),
        ] {
            fs::write(&backup, &bytes).unwrap();
            assert!(save(&directory.0, &workspace).is_err());
            assert_eq!(fs::read(&path).unwrap(), LEGACY_WORKSPACE.as_bytes());
            assert_eq!(fs::read(&backup).unwrap(), bytes.as_bytes());
        }
        fs::write(&backup, LEGACY_WORKSPACE).unwrap();
        save(&directory.0, &workspace).unwrap();
        assert_eq!(fs::read(&backup).unwrap(), LEGACY_WORKSPACE.as_bytes());
        assert_eq!(load(&directory.0).unwrap(), workspace);
    }

    #[test]
    fn legacy_messages_still_use_the_strict_v1_schema() {
        let directory = TestDirectory::new();
        let path = workspace_path(&directory.0);
        let backup = path.with_file_name("workspace.v1-backup.json");
        fs::create_dir(path.parent().unwrap()).unwrap();
        let corrupt =
            LEGACY_WORKSPACE.replace(r#""text":"질문""#, r#""text":"질문","author":null"#);
        fs::write(&path, &corrupt).unwrap();
        assert!(load(&directory.0).is_err());
        assert!(save(&directory.0, &Workspace::default()).is_err());
        assert_eq!(fs::read(&path).unwrap(), corrupt.as_bytes());
        assert!(!backup.exists());
    }

    #[test]
    fn rejects_invalid_v2_message_identifiers_and_providers() {
        let directory = TestDirectory::new();
        let path = workspace_path(&directory.0);
        fs::create_dir(path.parent().unwrap()).unwrap();
        let (workspace, _) = decode_workspace(LEGACY_WORKSPACE.as_bytes(), &path).unwrap();
        for (field, value) in [
            ("id", serde_json::json!("not-a-uuid")),
            (
                "id",
                serde_json::json!("00000000-0000-4000-0000-000000000009"),
            ),
            (
                "id",
                serde_json::json!(workspace.active().unwrap().messages[0].id),
            ),
            ("run_id", serde_json::json!("not-a-uuid")),
            ("turn_id", serde_json::json!("not-a-uuid")),
            (
                "author",
                serde_json::json!({"provider":"other","model":"model"}),
            ),
        ] {
            let mut corrupt = serde_json::to_value(&workspace).unwrap();
            corrupt["conversations"][0]["messages"][1][field] = value;
            let bytes = serde_json::to_vec(&corrupt).unwrap();
            fs::write(&path, &bytes).unwrap();
            assert!(load(&directory.0).is_err(), "{field}");
            assert!(save(&directory.0, &workspace).is_err(), "{field}");
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn the_queued_mark_is_stored_only_when_set_and_only_on_user_messages() {
        let directory = TestDirectory::new();
        let mut workspace = load(&directory.0).unwrap();
        let id = workspace
            .create_conversation(None, "openai-codex", "model")
            .unwrap();
        let mut user = StoredMessage::new("user", "질문".into(), "complete", None);
        user.queued = true;
        workspace.push_message(&id, user).unwrap();
        workspace
            .push_message(&id, message("답".into(), "complete"))
            .unwrap();
        save(&directory.0, &workspace).unwrap();
        assert_eq!(load(&directory.0).unwrap(), workspace);

        // Only a message that waited has the field in the file, and a file
        // from before the field existed loads without it.
        let stored: serde_json::Value =
            serde_json::from_slice(&read_stored(&directory.0).unwrap().unwrap()).unwrap();
        let messages = &stored["conversations"][0]["messages"];
        assert_eq!(messages[0]["queued"], true);
        assert!(messages[1].get("queued").is_none());
        let mut old = stored.clone();
        old["conversations"][0]["messages"][0]
            .as_object_mut()
            .unwrap()
            .remove("queued");
        fs::write(
            workspace_path(&directory.0),
            serde_json::to_vec(&old).unwrap(),
        )
        .unwrap();
        let loaded = load(&directory.0).unwrap();
        assert!(!loaded.active().unwrap().messages[0].queued);
        assert_eq!(serde_json::to_value(&loaded).unwrap(), old);

        // Not on an answer, and nothing but a truth value.
        let mut on_answer = stored.clone();
        on_answer["conversations"][0]["messages"][1]["queued"] = serde_json::json!(true);
        let mut not_bool = stored.clone();
        not_bool["conversations"][0]["messages"][0]["queued"] = serde_json::json!("yes");
        for corrupt in [on_answer, not_bool] {
            fs::write(
                workspace_path(&directory.0),
                serde_json::to_vec(&corrupt).unwrap(),
            )
            .unwrap();
            assert!(load(&directory.0).is_err(), "{corrupt}");
        }
    }

    #[test]
    fn the_routine_mark_is_optional_bounded_and_only_on_user_messages() {
        let directory = TestDirectory::new();
        let mut workspace = load(&directory.0).unwrap();
        let id = workspace
            .create_conversation(None, "openai-codex", "model")
            .unwrap();
        let mark = RoutineMark {
            id: "r_0123456789abcdef0123456789abcdef".into(),
            name: "아침 뉴스".into(),
        };
        let mut user = StoredMessage::new("user", "질문".into(), "complete", None);
        user.routine = Some(mark.clone());
        workspace.push_message(&id, user).unwrap();
        workspace
            .push_message(&id, message("답".into(), "complete"))
            .unwrap();
        save(&directory.0, &workspace).unwrap();
        assert_eq!(load(&directory.0).unwrap(), workspace);

        // Only a message a routine sent has the field in the file, and a
        // file from before the field existed loads without it.
        let stored: serde_json::Value =
            serde_json::from_slice(&read_stored(&directory.0).unwrap().unwrap()).unwrap();
        let messages = &stored["conversations"][0]["messages"];
        assert_eq!(
            messages[0]["routine"],
            serde_json::json!({"id": "r_0123456789abcdef0123456789abcdef", "name": "아침 뉴스"})
        );
        assert!(messages[1].get("routine").is_none());
        let mut old = stored.clone();
        old["conversations"][0]["messages"][0]
            .as_object_mut()
            .unwrap()
            .remove("routine");
        fs::write(
            workspace_path(&directory.0),
            serde_json::to_vec(&old).unwrap(),
        )
        .unwrap();
        let loaded = load(&directory.0).unwrap();
        assert_eq!(loaded.active().unwrap().messages[0].routine, None);
        assert_eq!(serde_json::to_value(&loaded).unwrap(), old);

        // Not on an answer, no unknown field, a bounded name, an id.
        let mut on_answer = stored.clone();
        on_answer["conversations"][0]["messages"][1]["routine"] = messages[0]["routine"].clone();
        let mut unknown = stored.clone();
        unknown["conversations"][0]["messages"][0]["routine"]["prompt"] = serde_json::json!("x");
        let mut long_name = stored.clone();
        long_name["conversations"][0]["messages"][0]["routine"]["name"] =
            serde_json::json!("가".repeat(MAX_ROUTINE_NAME_CHARS + 1));
        let mut no_id = stored.clone();
        no_id["conversations"][0]["messages"][0]["routine"]["id"] = serde_json::json!("");
        for corrupt in [on_answer, unknown, long_name, no_id] {
            fs::write(
                workspace_path(&directory.0),
                serde_json::to_vec(&corrupt).unwrap(),
            )
            .unwrap();
            assert!(load(&directory.0).is_err(), "{corrupt}");
        }
    }

    #[test]
    fn the_skill_mark_is_optional_bounded_and_only_on_user_messages() {
        let directory = TestDirectory::new();
        let mut workspace = load(&directory.0).unwrap();
        let id = workspace
            .create_conversation(None, "openai-codex", "model")
            .unwrap();
        let mut user = StoredMessage::new("user", "/번역 영어 안녕".into(), "complete", None);
        user.skill = Some(SkillMark {
            name: "번역".into(),
            title: "번역".into(),
        });
        workspace.push_message(&id, user).unwrap();
        workspace
            .push_message(&id, message("답".into(), "complete"))
            .unwrap();
        save(&directory.0, &workspace).unwrap();
        assert_eq!(load(&directory.0).unwrap(), workspace);

        // Only a message that called a skill has the field in the file, and
        // a file from before the field existed loads without it.
        let stored: serde_json::Value =
            serde_json::from_slice(&read_stored(&directory.0).unwrap().unwrap()).unwrap();
        let messages = &stored["conversations"][0]["messages"];
        assert_eq!(messages[0]["text"], "/번역 영어 안녕");
        assert_eq!(
            messages[0]["skill"],
            serde_json::json!({"name": "번역", "title": "번역"})
        );
        assert!(messages[1].get("skill").is_none());
        let mut old = stored.clone();
        old["conversations"][0]["messages"][0]
            .as_object_mut()
            .unwrap()
            .remove("skill");
        fs::write(
            workspace_path(&directory.0),
            serde_json::to_vec(&old).unwrap(),
        )
        .unwrap();
        let loaded = load(&directory.0).unwrap();
        assert_eq!(loaded.active().unwrap().messages[0].skill, None);
        assert_eq!(serde_json::to_value(&loaded).unwrap(), old);

        // Not on an answer, no unknown field, a bounded title, a name.
        let mut on_answer = stored.clone();
        on_answer["conversations"][0]["messages"][1]["skill"] = messages[0]["skill"].clone();
        let mut unknown = stored.clone();
        unknown["conversations"][0]["messages"][0]["skill"]["instructions"] =
            serde_json::json!("x");
        let mut long_title = stored.clone();
        long_title["conversations"][0]["messages"][0]["skill"]["title"] =
            serde_json::json!("가".repeat(crate::skills::MAX_TITLE_CHARS + 1));
        let mut bad_name = stored.clone();
        bad_name["conversations"][0]["messages"][0]["skill"]["name"] = serde_json::json!("두 낱말");
        for corrupt in [on_answer, unknown, long_title, bad_name] {
            fs::write(
                workspace_path(&directory.0),
                serde_json::to_vec(&corrupt).unwrap(),
            )
            .unwrap();
            assert!(load(&directory.0).is_err(), "{corrupt}");
        }
    }

    #[test]
    fn attachment_sources_are_optional_bounded_and_only_on_user_messages() {
        let directory = TestDirectory::new();
        let mut workspace = load(&directory.0).unwrap();
        let id = workspace
            .create_conversation(None, "openai-codex", "model")
            .unwrap();
        let attachment = MessageAttachment {
            kind: ContextKind::Selection,
            title: "제목".into(),
            url: "https://example.com/a".into(),
            stale: true,
            chars: 12,
            ..Default::default()
        };
        let mut user = StoredMessage::new("user", "질문".into(), "complete", None);
        user.attachments = vec![attachment.clone()];
        workspace.push_message(&id, user).unwrap();
        workspace
            .push_message(&id, message("답".into(), "complete"))
            .unwrap();
        save(&directory.0, &workspace).unwrap();
        assert_eq!(load(&directory.0).unwrap(), workspace);

        // Only a message with attachments has the field in the file, and a
        // file from before the field existed loads with none.
        let stored: serde_json::Value =
            serde_json::from_slice(&read_stored(&directory.0).unwrap().unwrap()).unwrap();
        let messages = &stored["conversations"][0]["messages"];
        assert_eq!(
            messages[0]["attachments"],
            serde_json::json!([{"kind": "selection", "title": "제목",
                "url": "https://example.com/a", "stale": true, "chars": 12}])
        );
        assert!(messages[1].get("attachments").is_none());
        let mut old = stored.clone();
        old["conversations"][0]["messages"][0]
            .as_object_mut()
            .unwrap()
            .remove("attachments");
        fs::write(
            workspace_path(&directory.0),
            serde_json::to_vec(&old).unwrap(),
        )
        .unwrap();
        let loaded = load(&directory.0).unwrap();
        assert!(loaded.active().unwrap().messages[0].attachments.is_empty());
        assert_eq!(serde_json::to_value(&loaded).unwrap(), old);

        // No text, no unknown field, no attachment on an answer, five at most.
        let mut with_text = stored.clone();
        with_text["conversations"][0]["messages"][0]["attachments"][0]["text"] =
            serde_json::json!("본문");
        let mut on_answer = stored.clone();
        on_answer["conversations"][0]["messages"][1]["attachments"] =
            messages[0]["attachments"].clone();
        let mut too_many = stored.clone();
        too_many["conversations"][0]["messages"][0]["attachments"] =
            serde_json::json!(vec![attachment; MAX_MESSAGE_ATTACHMENTS + 1]);
        let mut too_long = stored.clone();
        too_long["conversations"][0]["messages"][0]["attachments"][0]["chars"] =
            serde_json::json!(MAX_TEXT_CHARS + 1);
        for corrupt in [with_text, on_answer, too_many, too_long] {
            fs::write(
                workspace_path(&directory.0),
                serde_json::to_vec(&corrupt).unwrap(),
            )
            .unwrap();
            assert!(load(&directory.0).is_err(), "{corrupt}");
        }
    }

    #[test]
    fn file_and_image_sources_are_stored_with_the_fields_of_their_kind_only() {
        let directory = TestDirectory::new();
        let mut workspace = load(&directory.0).unwrap();
        let id = workspace
            .create_conversation(None, "openai-codex", "model")
            .unwrap();
        let mut user = StoredMessage::new("user", "질문".into(), "complete", None);
        user.attachments = vec![
            MessageAttachment {
                kind: ContextKind::Page,
                title: "쪽".into(),
                url: "https://example.com/a".into(),
                chars: 7,
                ..Default::default()
            },
            MessageAttachment {
                kind: ContextKind::File,
                title: "메모.md".into(),
                chars: 24_000,
                ..Default::default()
            },
            MessageAttachment {
                kind: ContextKind::Image,
                title: "화면.png".into(),
                bytes: MAX_IMAGE_BYTES,
                width: 1_920,
                height: 1_080,
                ..Default::default()
            },
        ];
        workspace.push_message(&id, user).unwrap();
        save(&directory.0, &workspace).unwrap();
        assert_eq!(load(&directory.0).unwrap(), workspace);

        let stored: serde_json::Value =
            serde_json::from_slice(&read_stored(&directory.0).unwrap().unwrap()).unwrap();
        let attachments = &stored["conversations"][0]["messages"][0]["attachments"];
        assert_eq!(
            *attachments,
            serde_json::json!([
                {"kind": "page", "title": "쪽", "url": "https://example.com/a",
                    "stale": false, "chars": 7},
                {"kind": "file", "title": "메모.md", "chars": 24_000},
                {"kind": "image", "title": "화면.png", "bytes": MAX_IMAGE_BYTES,
                    "width": 1_920, "height": 1_080},
            ])
        );

        // A field of another kind, a missing one, the content, too many bytes.
        let with = |index: usize, field: &str, value: serde_json::Value| {
            let mut changed = stored.clone();
            let item = changed["conversations"][0]["messages"][0]["attachments"][index]
                .as_object_mut()
                .unwrap();
            if value.is_null() {
                item.remove(field).unwrap();
            } else {
                item.insert(field.into(), value);
            }
            changed
        };
        let null = serde_json::Value::Null;
        for corrupt in [
            with(0, "url", null.clone()),
            with(0, "stale", null.clone()),
            with(0, "bytes", serde_json::json!(1)),
            with(1, "url", serde_json::json!("https://example.com/")),
            with(1, "stale", serde_json::json!(false)),
            with(1, "chars", null.clone()),
            with(1, "text", serde_json::json!("본문")),
            with(1, "chars", serde_json::json!(MAX_TEXT_CHARS + 1)),
            with(2, "chars", serde_json::json!(0)),
            with(2, "width", null.clone()),
            with(2, "bytes", null),
            with(2, "data", serde_json::json!("aGVsbG8=")),
            with(2, "mime", serde_json::json!("image/png")),
            with(2, "bytes", serde_json::json!(MAX_IMAGE_BYTES + 1)),
        ] {
            fs::write(
                workspace_path(&directory.0),
                serde_json::to_vec(&corrupt).unwrap(),
            )
            .unwrap();
            assert!(load(&directory.0).is_err(), "{corrupt}");
        }
    }

    #[test]
    fn conversation_read_at_round_trips_and_is_optional_for_old_files() {
        let directory = TestDirectory::new();
        let mut workspace = Workspace::default();
        let id = workspace
            .create_conversation(None, "openai-codex", "m")
            .unwrap();
        save(&directory.0, &workspace).unwrap();
        let stored = || {
            serde_json::from_slice::<serde_json::Value>(
                &read_stored(&directory.0).unwrap().unwrap(),
            )
            .unwrap()
        };
        assert!(stored()["conversations"][0].get("read_at").is_none());
        assert_eq!(
            load(&directory.0)
                .unwrap()
                .conversation(&id)
                .unwrap()
                .read_at,
            None
        );

        let now = 1_800_000_000_000_u64;
        workspace.set_read_at(&id, now).unwrap();
        save(&directory.0, &workspace).unwrap();
        assert_eq!(stored()["conversations"][0]["read_at"], now);
        assert_eq!(
            load(&directory.0)
                .unwrap()
                .conversation(&id)
                .unwrap()
                .read_at,
            Some(now)
        );
    }

    #[test]
    fn the_pinned_summary_is_optional_bounded_trimmed_and_leaves_the_order_alone() {
        let directory = TestDirectory::new();
        let mut workspace = Workspace::default();
        let id = workspace
            .create_conversation(None, "openai-codex", "m")
            .unwrap();
        let other = workspace
            .create_conversation(None, "openai-codex", "m")
            .unwrap();
        save(&directory.0, &workspace).unwrap();
        let stored = || {
            serde_json::from_slice::<serde_json::Value>(
                &read_stored(&directory.0).unwrap().unwrap(),
            )
            .unwrap()
        };
        assert!(stored()["conversations"][0].get("pinned_summary").is_none());
        let updated = workspace.conversation(&id).unwrap().updated_at;

        workspace
            .set_pinned_summary(&id, Some("  첫 줄\r\n둘째 줄  "))
            .unwrap();
        let pinned = |workspace: &Workspace, id: &str| {
            workspace.conversation(id).unwrap().pinned_summary.clone()
        };
        assert_eq!(pinned(&workspace, &id).as_deref(), Some("첫 줄\n둘째 줄"));
        assert_eq!(pinned(&workspace, &other), None);
        assert_eq!(workspace.conversation(&id).unwrap().updated_at, updated);
        save(&directory.0, &workspace).unwrap();
        assert_eq!(
            stored()["conversations"][0]["pinned_summary"],
            "첫 줄\n둘째 줄"
        );
        let loaded = load(&directory.0).unwrap();
        assert_eq!(pinned(&loaded, &id).as_deref(), Some("첫 줄\n둘째 줄"));

        let before = workspace.clone();
        assert!(workspace.set_pinned_summary(&id, Some(" \n ")).is_err());
        assert!(workspace
            .set_pinned_summary(&id, Some(&"가".repeat(MAX_PINNED_SUMMARY_CHARS + 1)))
            .is_err());
        assert!(workspace.set_pinned_summary("none", Some("x")).is_err());
        assert_eq!(workspace, before);
        workspace
            .set_pinned_summary(&id, Some(&"가".repeat(MAX_PINNED_SUMMARY_CHARS)))
            .unwrap();

        workspace.set_pinned_summary(&id, None).unwrap();
        assert_eq!(pinned(&workspace, &id), None);
        save(&directory.0, &workspace).unwrap();
        assert!(stored()["conversations"][0].get("pinned_summary").is_none());

        workspace
            .set_pinned_summary(&id, Some("지울 때 함께 사라짐"))
            .unwrap();
        let branch = workspace.branch_conversation(0, &id).unwrap();
        assert_eq!(pinned(&workspace, &branch), None);
        workspace.delete_conversation(&id).unwrap();
        assert!(workspace.conversation(&id).is_err());
    }

    #[test]
    fn the_runtime_of_a_conversation_is_stored_only_for_the_new_one() {
        let directory = TestDirectory::new();
        let mut workspace = Workspace::default();
        let old = workspace
            .create_conversation(None, "openai-codex", "m")
            .unwrap();
        let new = workspace
            .create_conversation(None, "openai-codex", "m")
            .unwrap();
        let folder = format!("2026-11-13_{new}");
        workspace.mark_v1(&new, &folder).unwrap();
        assert!(workspace.conversations[1].is_v1());
        assert!(!workspace.conversations[0].is_v1());
        save(&directory.0, &workspace).unwrap();

        // A conversation of the old structure is written exactly as before.
        let stored: serde_json::Value =
            serde_json::from_slice(&read_stored(&directory.0).unwrap().unwrap()).unwrap();
        let old_fields = stored["conversations"][0].as_object().unwrap();
        assert!(!old_fields.contains_key("runtime") && !old_fields.contains_key("session_dir"));
        assert_eq!(stored["conversations"][1]["runtime"], "v1");
        assert_eq!(stored["conversations"][1]["session_dir"], folder.as_str());
        assert_eq!(load(&directory.0).unwrap(), workspace);

        // The folder is the one of the conversation's own id, the runtime is
        // a known one, and a `v1` conversation keeps no messages here.
        let invalid = |edit: &dyn Fn(&mut Conversation)| {
            let mut changed = workspace.clone();
            edit(&mut changed.conversations[1]);
            changed.validate().unwrap_err()
        };
        let expected = "대화의 실행 구조 정보가 올바르지 않습니다.";
        assert_eq!(
            invalid(&|c| c.session_dir = Some(format!("2026-11-13_{old}"))),
            expected
        );
        assert_eq!(invalid(&|c| c.session_dir = Some("..".into())), expected);
        assert_eq!(invalid(&|c| c.session_dir = None), expected);
        assert_eq!(invalid(&|c| c.runtime = Some("v2".into())), expected);
        assert_eq!(invalid(&|c| c.runtime = None), expected);
        assert_eq!(
            invalid(&|c| c.messages.push(message("답".into(), "complete"))),
            expected
        );
        // A folder of another conversation is refused and changes nothing.
        assert!(workspace.mark_v1(&old, &folder).is_err());
        assert!(!workspace.conversations[0].is_v1());
        workspace.validate().unwrap();
        // Deleting works as for any conversation.
        workspace.delete_conversation(&new).unwrap();
        workspace.validate().unwrap();
    }

    #[test]
    fn archive_and_project_deletion_preserve_the_conversation() {
        let mut workspace = Workspace::default();
        let project = workspace.create_project("작업", "").unwrap();
        let id = workspace
            .create_conversation(Some(&project), "claude-code", "")
            .unwrap();
        workspace
            .push_message(&id, message("보관할 답변".into(), "complete"))
            .unwrap();
        workspace.set_archived(&id, true).unwrap();
        assert!(workspace.active().is_none());
        workspace.select_conversation(&id).unwrap();
        let opened = workspace.active().unwrap();
        assert!(opened.archived);
        assert_eq!(opened.messages[0].text, "보관할 답변");
        workspace.validate().unwrap();
        workspace.delete_project(&project).unwrap();
        assert!(workspace.conversations[0].project_id.is_none());
        workspace.set_archived(&id, false).unwrap();
        assert!(!workspace.active().unwrap().archived);
        workspace.select_conversation(&id).unwrap();
        assert_eq!(workspace.active().unwrap().messages[0].text, "보관할 답변");
        workspace.validate().unwrap();
        workspace.delete_conversation(&id).unwrap();
        assert!(workspace.active_id.is_none());
    }

    #[test]
    fn selecting_archived_conversation_keeps_archived_flag_and_restores_messages() {
        let directory = TestDirectory::new();
        let mut workspace = Workspace::default();
        let active = workspace
            .create_conversation(None, "openai-codex", "gpt-5.4")
            .unwrap();
        let archived = workspace
            .create_conversation(None, "claude-code", "sonnet")
            .unwrap();
        workspace
            .push_message(&archived, StoredMessage::new("user", "질문".into(), "complete", None))
            .unwrap();
        workspace
            .push_message(&archived, message("보관된 답변".into(), "complete"))
            .unwrap();
        workspace.set_archived(&archived, true).unwrap();
        workspace.select_conversation(&active).unwrap();

        workspace.select_conversation(&archived).unwrap();
        assert_eq!(workspace.active_id.as_deref(), Some(archived.as_str()));
        let selected = workspace.active().unwrap();
        assert!(selected.archived);
        assert_eq!(selected.messages.len(), 2);
        assert_eq!(selected.messages[1].text, "보관된 답변");
        assert!(workspace.active_mut().unwrap().archived);

        save(&directory.0, &workspace).unwrap();
        let reloaded = load(&directory.0).unwrap();
        assert_eq!(reloaded.active_id.as_deref(), Some(archived.as_str()));
        assert!(reloaded.active().unwrap().archived);
        assert_eq!(reloaded.active().unwrap().messages[1].text, "보관된 답변");
    }

    #[test]
    fn project_archive_is_stored_beside_the_workspace() {
        let directory = TestDirectory::new();
        let file = directory.0.join("ai").join(PROJECT_ARCHIVE_FILE);
        let mut workspace = Workspace::default();
        let project = workspace.create_project("작업", "지침").unwrap();
        let other = workspace.create_project("다른 일", "").unwrap();
        save(&directory.0, &workspace).unwrap();
        let before = fs::read(workspace_path(&directory.0)).unwrap();

        // A missing file puts nothing away; asking for that writes nothing.
        let mut archive = ProjectArchive::load(&directory.0);
        assert_eq!(archive, ProjectArchive::default());
        archive
            .set(&directory.0, &workspace, &project, false, 1)
            .unwrap();
        assert!(!file.exists());
        assert_eq!(
            archive.set(&directory.0, &workspace, "none", true, 1),
            Err("프로젝트를 찾을 수 없습니다.".into())
        );

        archive
            .set(&directory.0, &workspace, &project, true, 10)
            .unwrap();
        // Again: the first time stays.
        archive
            .set(&directory.0, &workspace, &project, true, 20)
            .unwrap();
        assert_eq!(archive.archived_at(&project), Some(10));
        assert_eq!(archive.archived_at(&other), None);
        assert_eq!(fs::read(workspace_path(&directory.0)).unwrap(), before);
        assert_eq!(load(&directory.0).unwrap(), workspace);
        assert_eq!(ProjectArchive::load(&directory.0), archive);

        // Fields a later build adds are read past.
        fs::write(
            &file,
            format!(r#"{{"version":1,"archived":{{"{project}":10}},"later":true}}"#),
        )
        .unwrap();
        let mut archive = ProjectArchive::load(&directory.0);
        assert_eq!(archive.error(), None);
        assert_eq!(archive.archived_at(&project), Some(10));

        // A deleted project's mark goes with the next change.
        workspace.delete_project(&project).unwrap();
        archive.forget_missing(&directory.0, &workspace).unwrap();
        assert_eq!(archive.archived_at(&project), None);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&file).unwrap()).unwrap(),
            serde_json::json!({"version": 1, "archived": {}})
        );

        // A file that is not understood is kept as it is and nothing is put away.
        for content in ["{ broken", r#"{"version":2,"archived":{}}"#] {
            fs::write(&file, content).unwrap();
            let mut archive = ProjectArchive::load(&directory.0);
            assert!(archive.error().is_some(), "{content}");
            assert_eq!(archive.archived_at(&other), None);
            assert!(archive
                .set(&directory.0, &workspace, &other, true, 30)
                .is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), content);
        }
    }

    #[test]
    fn project_folder_survives_restart_and_rejects_a_stale_or_missing_choice() {
        use crate::project_folders::ProjectFolders;
        let directory = TestDirectory::new();
        let local = directory.0.join("자료");
        fs::create_dir_all(&local).unwrap();
        let mut workspace = Workspace::default();
        let id = workspace.create_project("작업", "").unwrap();
        let mut folders = ProjectFolders::load(&directory.0);
        folders
            .set(&directory.0, &workspace, &id, None, Some(&local))
            .unwrap();
        let mut restored = ProjectFolders::load(&directory.0);
        let saved = restored.meta(&id).unwrap();
        assert_eq!(saved.name.as_deref(), Some("자료"));
        assert_eq!(
            restored.selected(&id, &saved.revision).unwrap().file_name(),
            local.file_name()
        );
        assert!(restored
            .set(&directory.0, &workspace, &id, None, None)
            .is_err());
        fs::remove_dir(&local).unwrap();
        assert!(restored.selected(&id, &saved.revision).is_err());
        restored
            .set(&directory.0, &workspace, &id, Some(&saved.revision), None)
            .unwrap();
        let cleared = restored.meta(&id).unwrap();
        assert!(cleared.name.is_none());
        assert_ne!(saved.revision, cleared.revision);
        assert!(restored
            .set(&directory.0, &workspace, &id, None, None)
            .is_err());
    }

    #[test]
    fn project_appearance_round_trips_beside_archive_and_workspace() {
        let directory = TestDirectory::new();
        let file = directory.0.join("ai").join(PROJECT_APPEARANCE_FILE);
        let archive_file = directory.0.join("ai").join(PROJECT_ARCHIVE_FILE);
        let mut workspace = Workspace::default();
        let project = workspace.create_project("작업", "지침").unwrap();
        let other = workspace.create_project("다른 일", "").unwrap();
        save(&directory.0, &workspace).unwrap();
        let before = fs::read(workspace_path(&directory.0)).unwrap();

        // Default look: nothing is written for it.
        let mut look = ProjectAppearance::load(&directory.0);
        assert_eq!(look.get(&project), (None, None));
        look.set(&directory.0, &workspace, &project, None, Some(""))
            .unwrap();
        assert!(!file.exists());

        // Off the allowlist or for a missing project: refused, nothing written.
        assert!(look
            .set(&directory.0, &workspace, &project, Some("<script>"), None)
            .is_err());
        assert!(look
            .set(&directory.0, &workspace, &project, None, Some("#ff0000"))
            .is_err());
        assert_eq!(
            look.set(&directory.0, &workspace, "none", Some("folder"), None),
            Err("프로젝트를 찾을 수 없습니다.".into())
        );
        assert!(!file.exists());

        look.set(
            &directory.0,
            &workspace,
            &project,
            Some("folder"),
            Some("blue"),
        )
        .unwrap();
        assert_eq!(look.get(&project), (Some("folder"), Some("blue")));
        assert_eq!(look.get(&other), (None, None));
        // Restart: the same look; the workspace file is untouched.
        assert_eq!(ProjectAppearance::load(&directory.0), look);
        assert_eq!(fs::read(workspace_path(&directory.0)).unwrap(), before);

        // An older build rewriting its archive file does not touch the look.
        fs::write(&archive_file, r#"{"version":1,"archived":{}}"#).unwrap();
        assert_eq!(
            ProjectAppearance::load(&directory.0).get(&project),
            (Some("folder"), Some("blue"))
        );

        // Unknown fields and other projects' entries survive a change.
        fs::write(
            &file,
            format!(
                r#"{{"version":1,"later":1,"projects":{{"{project}":{{"icon":"folder","color":"blue","x":2}},"{other}":{{"icon":"bogus","color":"red"}}}}}}"#
            ),
        )
        .unwrap();
        let mut look = ProjectAppearance::load(&directory.0);
        assert_eq!(look.get(&other), (None, Some("red")));
        look.set(&directory.0, &workspace, &project, Some("globe"), None)
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&file).unwrap()).unwrap(),
            serde_json::json!({"version": 1, "later": 1, "projects": {
                project.as_str(): {"icon": "globe", "color": "blue", "x": 2},
                other.as_str(): {"icon": "bogus", "color": "red"},
            }})
        );

        // Reset to the default drops the entry.
        look.set(&directory.0, &workspace, &other, None, None)
            .unwrap();
        assert_eq!(look.get(&other), (None, None));

        // A deleted project's entry goes with the next change.
        workspace.delete_project(&project).unwrap();
        look.forget_missing(&directory.0, &workspace).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&file).unwrap()).unwrap(),
            serde_json::json!({"version": 1, "later": 1, "projects": {}})
        );

        // A file that is not understood is kept as it is.
        for content in ["{ broken", r#"{"version":2,"projects":{}}"#] {
            fs::write(&file, content).unwrap();
            let mut look = ProjectAppearance::load(&directory.0);
            assert!(look.error().is_some(), "{content}");
            assert_eq!(look.get(&other), (None, None));
            assert!(look
                .set(&directory.0, &workspace, &other, Some("folder"), None)
                .is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), content);
        }
    }

    #[test]
    fn limit_errors_leave_existing_state_and_file_intact() {
        let directory = TestDirectory::new();
        let mut workspace = Workspace::default();
        let id = workspace
            .create_conversation(None, "openai-codex", "")
            .unwrap();
        let before = workspace.clone();
        assert!(workspace
            .create_project("작업", &"가".repeat(MAX_INSTRUCTIONS_CHARS + 1))
            .is_err());
        assert!(workspace
            .push_message(&id, message("가".repeat(MAX_MESSAGE_CHARS + 1), "complete"))
            .is_err());
        assert_eq!(workspace, before);

        save(&directory.0, &workspace).unwrap();
        let path = workspace_path(&directory.0);
        let original = fs::read(&path).unwrap();
        workspace.active_mut().unwrap().messages =
            vec![message(String::new(), "complete"); MAX_MESSAGES + 1];
        assert!(save(&directory.0, &workspace).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    /// `count` conversations as a file holds them, made without the checks
    /// of one that is created.
    fn entries(count: usize) -> Vec<Conversation> {
        (0..count)
            .map(|_| {
                ConversationFields {
                    exec_session: None,
                    id: Uuid::new_v4().to_string(),
                    title: "실행".into(),
                    project_id: None,
                    provider: "openai-codex".into(),
                    model: "m".into(),
                    messages: Vec::new(),
                    archived: false,
                    created_at: 1,
                    updated_at: 1,
                    read_at: None,
                    pinned_summary: None,
                    runtime: None,
                    session_dir: None,
                    branched_from: None,
                    routine_home: None,
                    routine_run: None,
                    routine_project_id: None,
                    subagent: None,
                    side_chat_parent_id: None,
                    memory_off: false,
                }
                .into()
            })
            .collect()
    }

    #[test]
    fn conversations_that_do_not_count_leave_the_limit_to_the_others() {
        const LIMIT: &str = "대화 상한(500)을 넘었습니다.";
        let create = |workspace: &mut Workspace, uncounted| {
            workspace.create_conversation_beside(uncounted, None, "openai-codex", "m")
        };
        let mut workspace = Workspace::default();
        for _ in 0..MAX_CONVERSATIONS {
            workspace
                .create_conversation(None, "openai-codex", "m")
                .unwrap();
        }
        // The one after the last is refused, as it always was.
        let full = workspace.clone();
        assert_eq!(
            workspace
                .create_conversation(None, "openai-codex", "m")
                .unwrap_err(),
            LIMIT
        );
        assert_eq!(workspace, full);

        // Runs of routines add theirs all the same, and that does not make
        // room for one more of the others.
        for _ in 0..40 {
            workspace
                .create_run_conversation("openai-codex", "m")
                .unwrap();
        }
        assert_eq!(workspace.conversations.len(), MAX_CONVERSATIONS + 40);
        let with_runs = workspace.clone();
        assert_eq!(create(&mut workspace, 40).unwrap_err(), LIMIT);
        assert_eq!(workspace, with_runs);

        // One of the others gone: there is room for exactly one, however
        // many there are that do not count.
        let gone = workspace.conversations[0].id.clone();
        workspace.delete_conversation(&gone).unwrap();
        let made = create(&mut workspace, 40).unwrap();
        assert_eq!(workspace.active_id.as_deref(), Some(made.as_str()));
        assert_eq!(create(&mut workspace, 40).unwrap_err(), LIMIT);
        // Whoever knows of none that do not count is held to all of them.
        workspace.delete_conversation(&made).unwrap();
        assert_eq!(
            workspace
                .create_conversation(None, "openai-codex", "m")
                .unwrap_err(),
            LIMIT
        );
        // A number beyond the conversations there are counts none of them.
        create(&mut workspace, usize::MAX).unwrap();
        workspace.validate().unwrap();
    }

    #[test]
    fn a_file_holds_more_entries_than_count_and_runs_leave_room_for_the_ones_that_do() {
        let directory = TestDirectory::new();
        let mut workspace = Workspace {
            conversations: entries(MAX_CONVERSATIONS + 40),
            ..Workspace::default()
        };
        // More entries than count: the file is written and read all the same.
        save(&directory.0, &workspace).unwrap();
        assert_eq!(load(&directory.0).unwrap(), workspace);

        // Runs stop where the room of the conversations that count begins.
        workspace.conversations = entries(MAX_ENTRIES_BEFORE_A_RUN - 1);
        workspace
            .create_run_conversation("openai-codex", "m")
            .unwrap();
        let no_room = workspace.clone();
        assert_eq!(
            workspace
                .create_run_conversation("openai-codex", "m")
                .unwrap_err(),
            RUN_CONVERSATIONS_FULL
        );
        assert_eq!(workspace, no_room);
        // That room is still all there: every conversation that counts fits.
        for _ in 0..MAX_CONVERSATIONS {
            workspace
                .create_conversation_beside(MAX_ENTRIES_BEFORE_A_RUN, None, "openai-codex", "m")
                .unwrap();
        }
        assert_eq!(workspace.conversations.len(), MAX_STORED_CONVERSATIONS);
        assert_eq!(
            workspace
                .create_conversation_beside(MAX_ENTRIES_BEFORE_A_RUN, None, "openai-codex", "m")
                .unwrap_err(),
            "대화 상한(500)을 넘었습니다."
        );
        save(&directory.0, &workspace).unwrap();
        assert_eq!(load(&directory.0).unwrap(), workspace);

        // One entry more than a file holds is not written, not read and not
        // made, whatever is said of the ones that count.
        let path = workspace_path(&directory.0);
        let stored = fs::read(&path).unwrap();
        let mut beyond = workspace.clone();
        beyond.conversations.extend(entries(1));
        const BEYOND: &str = "저장된 대화 상한(5000)을 넘었습니다.";
        assert_eq!(beyond.validate().unwrap_err(), BEYOND);
        assert_eq!(save(&directory.0, &beyond).unwrap_err(), BEYOND);
        assert_eq!(fs::read(&path).unwrap(), stored);
        let written = serde_json::to_vec(&beyond).unwrap();
        fs::write(&path, &written).unwrap();
        assert!(load(&directory.0).unwrap_err().contains(BEYOND));
        assert_eq!(fs::read(&path).unwrap(), written);
        assert_eq!(
            workspace
                .create_conversation_beside(usize::MAX, None, "openai-codex", "m")
                .unwrap_err(),
            BEYOND
        );
    }

    #[test]
    fn project_files_are_cleaned_bounded_and_refused_before_anything_is_written() {
        assert_eq!(
            clean_project_file("C:\\문서\\메모.MD", "\u{feff}첫 줄\r\n둘째\r끝\t탭").unwrap(),
            ("메모.MD".into(), "첫 줄\n둘째\n끝\t탭".into())
        );
        for (name, text) in [
            ("메모.pdf", "글"),
            (".md", "글"),
            ("..", "글"),
            ("a<b>.txt", "글"),
            ("메모.txt", "  \n "),
            ("메모.txt", "글\u{0}"),
            ("메모.txt", "글\u{1b}[31m"),
            ("메모.txt", "글\u{202e}"),
            ("메모.txt", "글\u{2028}글"),
        ] {
            assert!(clean_project_file(name, text).is_err(), "{name:?} {text:?}");
        }
        let long = "가".repeat(MAX_PROJECT_FILE_NAME_CHARS);
        assert!(clean_project_file(&format!("{long}.md"), "글").is_err());
        let edge = "a".repeat(MAX_PROJECT_FILE_BYTES);
        assert!(clean_project_file("a.txt", &edge).is_ok());
        assert!(clean_project_file("a.txt", &format!("{edge}b")).is_err());
        assert!(clean_project_file("a.txt", &"가".repeat(MAX_PROJECT_FILE_BYTES / 3 + 1)).is_err());
    }

    #[test]
    fn project_files_are_linked_beside_the_workspace_and_unlinked_by_id() {
        let directory = TestDirectory::new();
        let file = directory.0.join("ai").join(PROJECT_FILES_FILE);
        let mut workspace = Workspace::default();
        let project = workspace.create_project("작업", "지침").unwrap();
        let other = workspace.create_project("다른 일", "").unwrap();
        save(&directory.0, &workspace).unwrap();
        let before = fs::read(workspace_path(&directory.0)).unwrap();

        // An old profile has no file: nothing is linked and nothing is written.
        let mut files = ProjectFiles::load(&directory.0);
        assert_eq!(files, ProjectFiles::default());
        assert!(files.metas(&project).is_empty() && !file.exists());
        assert_eq!(
            files.add(&directory.0, &workspace, "none", &[], "a.md", "글"),
            Err("프로젝트를 찾을 수 없습니다.".into())
        );

        let a = files
            .add(&directory.0, &workspace, &project, &[], "a.md", "가나다")
            .unwrap();
        // The screen showed no file: another window linked one meanwhile.
        assert!(files
            .add(&directory.0, &workspace, &project, &[], "b.md", "글")
            .unwrap_err()
            .contains("다른 창"));
        assert!(files
            .add(
                &directory.0,
                &workspace,
                &project,
                std::slice::from_ref(&a),
                "A.MD",
                "글"
            )
            .unwrap_err()
            .contains("같은 이름"));
        let b = files
            .add(
                &directory.0,
                &workspace,
                &project,
                std::slice::from_ref(&a),
                "b.txt",
                "글",
            )
            .unwrap();
        assert_eq!(
            files
                .metas(&project)
                .iter()
                .map(|m| m.bytes)
                .collect::<Vec<_>>(),
            [9, 3]
        );
        assert!(files.metas(&other).is_empty(), "another project gets none");
        // The workspace file is untouched, and the file holds the copy only.
        assert_eq!(fs::read(workspace_path(&directory.0)).unwrap(), before);
        let stored = fs::read_to_string(&file).unwrap();
        assert!(stored.contains("가나다") && !stored.contains(":\\"));

        let reloaded = ProjectFiles::load(&directory.0);
        assert_eq!(reloaded, files);
        assert_eq!(reloaded.files(&project)[0].text, "가나다");

        // Limits: four files, 16 KiB in all.
        let mut known = vec![a.clone(), b.clone()];
        for (index, name) in ["c.md", "d.md"].into_iter().enumerate() {
            let id = files
                .add(&directory.0, &workspace, &project, &known, name, "글")
                .unwrap();
            known.push(id);
            assert_eq!(files.metas(&project).len(), 3 + index);
        }
        assert!(files
            .add(&directory.0, &workspace, &project, &known, "e.md", "글")
            .is_err());

        // A stale unlink names a file by id and touches no other.
        files
            .remove(&directory.0, &workspace, &project, &a)
            .unwrap();
        let now = fs::read(&file).unwrap();
        assert!(files
            .remove(&directory.0, &workspace, &project, &a)
            .unwrap_err()
            .contains("이미"));
        assert!(files.remove(&directory.0, &workspace, &other, &b).is_err());
        assert_eq!(files.metas(&project).len(), 3);
        assert_eq!(fs::read(&file).unwrap(), now);

        // A project that is gone takes its files with it.
        workspace.delete_project(&project).unwrap();
        files.forget_missing(&directory.0, &workspace).unwrap();
        assert!(files.files(&project).is_empty());
        assert_eq!(ProjectFiles::load(&directory.0), files);
    }

    #[test]
    fn a_project_file_copy_is_replaced_in_place_with_a_new_id_or_not_at_all() {
        let directory = TestDirectory::new();
        let mut workspace = Workspace::default();
        let project = workspace.create_project("작업", "").unwrap();
        let mut files = ProjectFiles::load(&directory.0);
        let mut known = Vec::new();
        for name in ["a.md", "b.md", "c.md", "d.md"] {
            let id = files
                .add(&directory.0, &workspace, &project, &known, name, name)
                .unwrap();
            known.push(id);
        }
        // Four files: one is still replaceable, in its place, under its own name.
        let new = files
            .replace(
                &directory.0,
                &workspace,
                &project,
                &known,
                &known[1],
                "B.md",
                "새 글",
            )
            .unwrap();
        assert!(!known.contains(&new));
        let now = files.files(&project);
        assert_eq!(
            now.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            ["a.md", "B.md", "c.md", "d.md"]
        );
        assert_eq!(
            (now[0].id.as_str(), now[2].id.as_str()),
            (known[0].as_str(), known[2].as_str())
        );
        assert_eq!(
            (now[1].id.as_str(), now[1].text.as_str()),
            (new.as_str(), "새 글")
        );
        assert_eq!(files.file(&project, &new).unwrap().text, "새 글");
        assert_eq!(ProjectFiles::load(&directory.0), files);

        // Stale, colliding or invalid: nothing changes, not even the file on disk.
        let known: Vec<String> = files.files(&project).iter().map(|f| f.id.clone()).collect();
        let stored = fs::read(directory.0.join("ai").join(PROJECT_FILES_FILE)).unwrap();
        let old = known[1].clone();
        let stale = [known[0].clone()];
        for (known, id, name, text) in [
            (&known, "no-such-id", "x.md", "글"),
            (&known, known[0].as_str(), "C.md", "글"),
            (&known, known[0].as_str(), "x.pdf", "글"),
            (&known, known[0].as_str(), "x.md", " "),
            (&stale.to_vec(), known[0].as_str(), "x.md", "글"),
        ] {
            assert!(files
                .replace(&directory.0, &workspace, &project, known, id, name, text)
                .is_err());
        }
        // The id the old window still holds is gone: it replaces nothing more.
        files
            .replace(
                &directory.0,
                &workspace,
                &project,
                &known,
                &known[1],
                "b2.md",
                "다시",
            )
            .unwrap();
        let after = fs::read(directory.0.join("ai").join(PROJECT_FILES_FILE)).unwrap();
        assert_ne!(after, stored);
        let latest: Vec<String> = files.files(&project).iter().map(|f| f.id.clone()).collect();
        assert!(files
            .replace(
                &directory.0,
                &workspace,
                &project,
                &latest,
                &old,
                "z.md",
                "글"
            )
            .is_err());
        assert!(files
            .remove(&directory.0, &workspace, &project, &old)
            .is_err());
        assert_eq!(files.files(&project).len(), 4);
    }

    #[test]
    fn an_unreadable_or_oversized_project_files_file_is_kept_and_blocks_changes() {
        let directory = TestDirectory::new();
        let mut workspace = Workspace::default();
        let project = workspace.create_project("작업", "").unwrap();
        let file = directory.0.join("ai").join(PROJECT_FILES_FILE);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let id = Uuid::new_v4().to_string();
        let too_big = "가".repeat(MAX_PROJECT_FILE_BYTES);
        let bad = [
            "{ broken".to_owned(),
            r#"{"version":2,"projects":{}}"#.to_owned(),
            format!(
                r#"{{"version":1,"projects":{{"{project}":[{{"id":"{id}","name":"a.md","text":"{too_big}"}}]}}}}"#
            ),
            format!(
                r#"{{"version":1,"projects":{{"{project}":[{{"id":"{id}","name":"a.md","text":"a","path":"C:\\x"}}]}}}}"#
            ),
        ];
        for content in bad {
            fs::write(&file, &content).unwrap();
            let mut files = ProjectFiles::load(&directory.0);
            assert!(files.error().is_some(), "{content}");
            assert!(files.files(&project).is_empty(), "no text goes to a model");
            assert!(files
                .add(&directory.0, &workspace, &project, &[], "b.md", "글")
                .is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), content);
        }
        // Fields this build does not know are kept when it writes.
        fs::write(&file, r#"{"version":1,"projects":{},"later":true}"#).unwrap();
        let mut files = ProjectFiles::load(&directory.0);
        files
            .add(&directory.0, &workspace, &project, &[], "b.md", "글")
            .unwrap();
        assert!(fs::read_to_string(&file)
            .unwrap()
            .contains(r#""later":true"#));
    }
}
