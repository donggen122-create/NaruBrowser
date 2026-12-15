//! The message queue (docs/CEF_C10_QUEUE.md): what the user sent while a
//! response was running, kept in order until its turn comes.
//!
//! This module is the store. An item is not a message of its conversation
//! yet: it holds everything the message will be sent with (the conversation,
//! the question, the provider and the model, the tool mode and a copy of the
//! attachments with their text, and with their bytes when they are images,
//! docs/CEF_C11_FILES.md). Deciding when an item is sent, and sending it, is
//! the shell core's part.
//!
//! The store lives on the shell-core owner thread and is written to
//! `<profile>\naru\ai\queue.json` with the same atomic replace as the AI
//! workspace. A file that cannot be understood is moved aside as
//! `queue.json.corrupt-<unix ms>` and the queue starts empty.
//!
//! Only the items are stored. A queue that was read from the file is paused:
//! nothing is sent by itself right after the app was started.

use crate::{
    ai_workspace::replace_file,
    file_attach::{image_info, ImageData, ImageFormat, MAX_IMAGES, MAX_IMAGE_BYTES},
    page_context::ContextKind,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

/// Most items that wait at a time.
pub const MAX_ITEMS: usize = 5;
/// Same bound as a message that is sent at once.
pub const MAX_PROMPT_CHARS: usize = 8_000;
/// Same bounds as the attachments of one message (docs/CEF_C7_CONTEXT.md).
pub const MAX_ATTACHMENTS: usize = 5;
pub const MAX_ATTACHMENT_CHARS: usize = 60_000;

const VERSION: u32 = 1;
const FILE_NAME: &str = "queue.json";
/// Room for every item with three images of the largest size as base64,
/// and for the text of everything else.
const MAX_FILE_BYTES: usize =
    MAX_ITEMS * (MAX_IMAGES * MAX_IMAGE_BYTES).div_ceil(3) * 4 + 8 * 1024 * 1024;
const MAX_ID_BYTES: usize = 128;
const MAX_MODEL_CHARS: usize = 120;
const MAX_TITLE_CHARS: usize = 200;
const MAX_URL_BYTES: usize = 8_192;

pub const FULL: &str = "대기열이 가득 찼습니다(5개).";
/// Why a queue that was read from its file does not go on by itself.
pub const RESTARTED: &str = "앱을 다시 켜서 대기열을 멈췄습니다. 이어서 보내려면 다시 시작하세요.";
/// Why the queue stops after a response that did not complete.
pub const STOPPED: &str = "앞 응답이 끝나지 못해 대기열을 멈췄습니다.";
const BAD_PROMPT: &str = "메시지는 1~8,000자여야 합니다.";
const NOT_FOUND: &str = "대기 항목을 찾을 수 없습니다. 목록을 새로 고쳐 주세요.";
const BAD_MOVE: &str = "순서는 한 칸씩 위나 아래로만 바꿀 수 있습니다.";
const BAD_ITEM: &str = "대기열에 넣을 수 없는 메시지입니다.";
const CORRUPT: &str = "대기열 파일이 손상되어 빈 대기열로 시작합니다. 원본은 따로 보존했습니다.";
const CORRUPT_KEPT: &str =
    "대기열 파일이 손상되어 빈 대기열로 시작합니다. 원본을 옮기지 못해 대기열을 저장하지 않습니다.";
const UNREADABLE: &str =
    "대기열 파일을 읽지 못해 빈 대기열로 시작합니다. 원본을 보존하며 대기열을 저장하지 않습니다.";

/// The tool mode an item was queued in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Off,
    Read,
    Navigate,
    Act,
}

/// One attachment of an item: the source and the text as they were when the
/// item was queued.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    pub kind: ContextKind,
    /// The title of the page, or the name of the file.
    pub title: String,
    /// The address of the page; empty for a file and an image.
    pub url: String,
    /// Empty for an image.
    pub text: String,
    /// The tab was closed or showed another document when the item was queued.
    pub stale: bool,
    /// Characters of `text`.
    pub chars: usize,
    /// What an `image` attachment holds, and nothing else does. Left out of
    /// the file otherwise, so an item without images is stored as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<Image>,
}

/// An attached image: what its head says and its bytes (base64 in the file).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Image {
    pub mime: ImageFormat,
    pub width: u32,
    pub height: u32,
    pub data: ImageData,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub id: String,
    pub conversation_id: String,
    pub prompt: String,
    pub provider: String,
    pub model: String,
    pub mode: Mode,
    pub attachments: Vec<Attachment>,
    pub queued_at_ms: u64,
}

/// What `push` is given; the store adds the id.
pub struct NewItem {
    pub conversation_id: String,
    pub prompt: String,
    pub provider: String,
    pub model: String,
    pub mode: Mode,
    pub attachments: Vec<Attachment>,
    pub queued_at_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Data {
    version: u32,
    items: Vec<Item>,
}

/// One item of `ai.queue.items`: the item without the attached text.
#[derive(Clone, Debug, Serialize)]
pub struct ItemUi {
    pub id: String,
    pub conversation_id: String,
    /// The title of the conversation the item goes to.
    pub title: String,
    pub prompt: String,
    pub provider: String,
    pub model: String,
    pub mode: Mode,
    /// How many attachments go with it.
    pub attachments: usize,
    pub queued_at_ms: u64,
}

/// `ai.queue`.
#[derive(Clone, Debug, Default, Serialize)]
pub struct QueueUi {
    pub items: Vec<ItemUi>,
    pub paused: bool,
    /// Why the queue is paused.
    pub reason: Option<String>,
    /// What happened to the queue without a command asking for it: items
    /// removed with their conversation, a file that could not be read or
    /// written.
    pub notice: Option<String>,
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn new_id() -> String {
    format!("q_{}", Uuid::new_v4().simple())
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix("q_").is_some_and(|hex| {
        hex.len() == 32
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// A question as it is sent: without blank edges, 1 to 8,000 characters.
pub fn clean_prompt(input: &str) -> Result<String, String> {
    let prompt = input.trim();
    if prompt.is_empty() || prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(BAD_PROMPT.into());
    }
    Ok(prompt.to_owned())
}

/// Whether an attachment has what its kind has, and nothing else.
fn valid_attachment(attachment: &Attachment) -> bool {
    let uploaded = attachment.url.is_empty() && !attachment.stale;
    attachment.chars == attachment.text.chars().count()
        && attachment.title.chars().count() <= MAX_TITLE_CHARS
        && attachment.url.len() <= MAX_URL_BYTES
        && match (attachment.kind, &attachment.image) {
            (ContextKind::Page | ContextKind::Selection, None) => true,
            (ContextKind::File, None) => uploaded,
            (ContextKind::Image, Some(image)) => {
                uploaded
                    && attachment.text.is_empty()
                    && image.data.len() <= MAX_IMAGE_BYTES
                    // The bytes are the image they are said to be.
                    && image_info(image.data.bytes())
                        == Some((image.mime, image.width, image.height))
            }
            _ => false,
        }
}

/// Whether an item is one this module would have stored.
fn valid_item(item: &Item) -> bool {
    let images = item
        .attachments
        .iter()
        .filter(|attachment| attachment.image.is_some())
        .count();
    clean_prompt(&item.prompt).as_deref() == Ok(item.prompt.as_str())
        && !item.conversation_id.is_empty()
        && item.conversation_id.len() <= MAX_ID_BYTES
        && matches!(item.provider.as_str(), "openai-codex" | "claude-code")
        && !item.model.is_empty()
        && item.model.chars().count() <= MAX_MODEL_CHARS
        && item.attachments.len() <= MAX_ATTACHMENTS
        // A tool run reads the pages itself: it takes no attachment.
        && (item.mode == Mode::Off || item.attachments.is_empty())
        && item.attachments.iter().map(|a| a.chars).sum::<usize>() <= MAX_ATTACHMENT_CHARS
        && images <= MAX_IMAGES
        // The Claude CLI is given plain text: it takes no image.
        && (images == 0 || item.provider == "openai-codex")
        && item.attachments.iter().all(valid_attachment)
}

pub struct SendQueue {
    directory: PathBuf,
    items: Vec<Item>,
    /// Why nothing is sent although items wait.
    paused: Option<String>,
    notice: Option<String>,
    /// The original file could not be read or moved aside: it is never
    /// replaced, so nothing is saved until the next start.
    blocked: bool,
}

enum ReadFault {
    Io,
    Corrupt,
}

impl SendQueue {
    /// Loads the queue below `data_dir` (`<profile>\naru`). A missing file
    /// is an empty queue; items that were read wait until the user resumes.
    pub fn load(data_dir: &Path) -> Self {
        let directory = data_dir.join("ai");
        let path = directory.join(FILE_NAME);
        let mut queue = Self {
            directory,
            items: Vec::new(),
            paused: None,
            notice: None,
            blocked: false,
        };
        match read(&path) {
            Ok(Some(data)) => {
                queue.items = data.items;
                if !queue.items.is_empty() {
                    queue.paused = Some(RESTARTED.into());
                }
            }
            Ok(None) => {}
            Err(ReadFault::Io) => {
                queue.notice = Some(UNREADABLE.into());
                queue.blocked = true;
            }
            Err(ReadFault::Corrupt) => {
                let aside = path.with_file_name(format!("{FILE_NAME}.corrupt-{}", unix_millis()));
                // An earlier preserved file of the same name is never replaced.
                if !aside.exists() && fs::rename(&path, &aside).is_ok() {
                    queue.notice = Some(CORRUPT.into());
                } else {
                    queue.notice = Some(CORRUPT_KEPT.into());
                    queue.blocked = true;
                }
            }
        }
        queue
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn get(&self, id: &str) -> Option<&Item> {
        self.items.iter().find(|item| item.id == id)
    }

    pub fn first(&self) -> Option<&Item> {
        self.items.first()
    }

    pub fn is_full(&self) -> bool {
        self.items.len() >= MAX_ITEMS
    }

    pub fn paused(&self) -> bool {
        self.paused.is_some()
    }

    /// Items wait and nothing holds them back: the first one is sent as soon
    /// as nothing else is running.
    pub fn waiting(&self) -> bool {
        !self.items.is_empty() && self.paused.is_none()
    }

    fn index(&self, id: &str) -> Result<usize, String> {
        self.items
            .iter()
            .position(|item| item.id == id)
            .ok_or_else(|| NOT_FOUND.to_owned())
    }

    /// Adds an item at the end and returns its id.
    pub fn push(&mut self, new: NewItem) -> Result<String, String> {
        if self.is_full() {
            return Err(FULL.into());
        }
        let item = Item {
            id: new_id(),
            conversation_id: new.conversation_id,
            prompt: clean_prompt(&new.prompt)?,
            provider: new.provider,
            model: new.model,
            mode: new.mode,
            attachments: new.attachments,
            queued_at_ms: new.queued_at_ms,
        };
        if !valid_item(&item) {
            return Err(BAD_ITEM.into());
        }
        let id = item.id.clone();
        let mut items = self.items.clone();
        items.push(item);
        self.commit(items)?;
        Ok(id)
    }

    /// Replaces the question of an item.
    pub fn update(&mut self, id: &str, prompt: &str) -> Result<(), String> {
        let index = self.index(id)?;
        let mut items = self.items.clone();
        items[index].prompt = clean_prompt(prompt)?;
        self.commit(items)
    }

    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        let index = self.index(id)?;
        let mut items = self.items.clone();
        items.remove(index);
        self.commit(items)
    }

    /// Moves an item one place up (`-1`) or down (`1`). At the end of the
    /// list it stays where it is.
    pub fn move_by(&mut self, id: &str, delta: i64) -> Result<(), String> {
        let index = self.index(id)?;
        let target = match delta {
            -1 => index.checked_sub(1),
            1 => Some(index + 1).filter(|target| *target < self.items.len()),
            _ => return Err(BAD_MOVE.into()),
        };
        let Some(target) = target else {
            return Ok(());
        };
        let mut items = self.items.clone();
        items.swap(index, target);
        self.commit(items)
    }

    pub fn clear(&mut self) -> Result<(), String> {
        if self.items.is_empty() {
            self.notice = None;
            return Ok(());
        }
        self.commit(Vec::new())
    }

    /// Stops sending until [`Self::resume`]. An empty queue is never paused.
    pub fn pause(&mut self, reason: &str) {
        if !self.items.is_empty() {
            self.paused = Some(reason.to_owned());
        }
    }

    pub fn resume(&mut self) {
        self.paused = None;
        self.notice = None;
    }

    /// The item became a message: it leaves the queue. This counts for this
    /// run of the app even when the file cannot be written, so that a
    /// message is never sent twice.
    pub fn sent(&mut self, id: &str) {
        if let Ok(index) = self.index(id) {
            let mut items = self.items.clone();
            items.remove(index);
            self.keep(items);
        }
    }

    /// Drops the items whose conversation no longer exists and returns how
    /// many there were.
    pub fn keep_conversations(&mut self, exists: impl Fn(&str) -> bool) -> usize {
        let items: Vec<Item> = self
            .items
            .iter()
            .filter(|item| exists(&item.conversation_id))
            .cloned()
            .collect();
        let removed = self.items.len() - items.len();
        if removed > 0 {
            self.keep(items);
            // A failed save keeps its own notice.
            self.notice.get_or_insert_with(|| {
                format!("대화를 지워 그 대화로 보낼 대기 항목 {removed}개도 지웠습니다.")
            });
        }
        removed
    }

    /// `title` names the conversation of an item.
    pub fn view(&self, title: impl Fn(&str) -> Option<String>) -> QueueUi {
        QueueUi {
            items: self
                .items
                .iter()
                .map(|item| ItemUi {
                    id: item.id.clone(),
                    conversation_id: item.conversation_id.clone(),
                    title: title(&item.conversation_id).unwrap_or_default(),
                    prompt: item.prompt.clone(),
                    provider: item.provider.clone(),
                    model: item.model.clone(),
                    mode: item.mode,
                    attachments: item.attachments.len(),
                    queued_at_ms: item.queued_at_ms,
                })
                .collect(),
            paused: self.paused.is_some(),
            reason: self.paused.clone(),
            notice: self.notice.clone(),
        }
    }

    fn set(&mut self, items: Vec<Item>) {
        self.items = items;
        if self.items.is_empty() {
            self.paused = None;
        }
    }

    /// A command: the file is written before the change counts. On a
    /// failure nothing changes.
    fn commit(&mut self, items: Vec<Item>) -> Result<(), String> {
        self.write(&items)?;
        self.set(items);
        self.notice = None;
        Ok(())
    }

    /// What happened counts even when the file cannot be written; the
    /// failure stays in the view.
    fn keep(&mut self, items: Vec<Item>) {
        match self.write(&items) {
            Ok(()) => self.notice = None,
            Err(error) => self.notice = Some(error),
        }
        self.set(items);
    }

    fn write(&self, items: &[Item]) -> Result<(), String> {
        if self.blocked {
            return Err(self.notice.clone().unwrap_or_else(|| UNREADABLE.to_owned()));
        }
        let data = Data {
            version: VERSION,
            items: items.to_vec(),
        };
        let bytes =
            serde_json::to_vec(&data).map_err(|_| "대기열을 직렬화하지 못했습니다.".to_owned())?;
        let failed = |error: io::Error| {
            format!("대기열을 저장하지 못했습니다. 이전 파일을 보존합니다: {error}")
        };
        if bytes.len() > MAX_FILE_BYTES {
            return Err(failed(io::Error::new(
                io::ErrorKind::InvalidData,
                "대기열 파일의 크기 상한을 넘습니다.",
            )));
        }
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
    parse(&bytes).map(Some).ok_or(ReadFault::Corrupt)
}

/// Only what this module writes is accepted.
fn parse(bytes: &[u8]) -> Option<Data> {
    let data: Data = serde_json::from_slice(bytes).ok()?;
    if data.version != VERSION || data.items.len() > MAX_ITEMS {
        return None;
    }
    let mut ids = HashSet::new();
    data.items
        .iter()
        .all(|item| valid_id(&item.id) && ids.insert(item.id.as_str()) && valid_item(item))
        .then_some(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join(".tools")
                .join("temp")
                .join(format!("queue-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn file(&self) -> PathBuf {
            self.0.join("ai").join(FILE_NAME)
        }

        fn stored(&self) -> Value {
            serde_json::from_slice(&fs::read(self.file()).unwrap()).unwrap()
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const CONVERSATION: &str = "5f0c7a52-6f0b-4d0e-9a53-0f5f8f1f2a10";

    fn new_item(prompt: &str) -> NewItem {
        NewItem {
            conversation_id: CONVERSATION.into(),
            prompt: prompt.into(),
            provider: "openai-codex".into(),
            model: "m".into(),
            mode: Mode::Off,
            attachments: Vec::new(),
            queued_at_ms: 7,
        }
    }

    fn attachment(text: &str) -> Attachment {
        Attachment {
            kind: ContextKind::Page,
            title: "제목".into(),
            url: "https://a.test/".into(),
            text: text.into(),
            stale: false,
            chars: text.chars().count(),
            image: None,
        }
    }

    fn file(name: &str, text: &str) -> Attachment {
        Attachment {
            kind: ContextKind::File,
            title: name.into(),
            url: String::new(),
            ..attachment(text)
        }
    }

    fn image(name: &str, bytes: Vec<u8>) -> Attachment {
        let (mime, width, height) = image_info(&bytes).unwrap();
        Attachment {
            kind: ContextKind::Image,
            title: name.into(),
            url: String::new(),
            image: Some(Image {
                mime,
                width,
                height,
                data: ImageData::new(bytes),
            }),
            ..attachment("")
        }
    }

    fn prompts(queue: &SendQueue) -> Vec<&str> {
        queue
            .items()
            .iter()
            .map(|item| item.prompt.as_str())
            .collect()
    }

    #[test]
    fn items_are_added_in_order_up_to_five_and_cleaned() {
        let dir = TestDir::new();
        let mut queue = SendQueue::load(&dir.0);
        assert!(!queue.waiting() && !queue.paused());
        assert!(!dir.file().exists());
        for bad in ["", "  \n ", &"가".repeat(MAX_PROMPT_CHARS + 1)] {
            assert_eq!(queue.push(new_item(bad)).unwrap_err(), BAD_PROMPT);
        }
        let mut with_tools = new_item("도구");
        with_tools.mode = Mode::Act;
        with_tools.attachments = vec![attachment("본문")];
        assert_eq!(queue.push(with_tools).unwrap_err(), BAD_ITEM);
        let mut miscounted = new_item("첨부");
        miscounted.attachments = vec![Attachment {
            chars: 1,
            ..attachment("본문")
        }];
        assert_eq!(queue.push(miscounted).unwrap_err(), BAD_ITEM);
        assert!(queue.items().is_empty());

        let first = queue.push(new_item("  하나  ")).unwrap();
        assert!(valid_id(&first));
        for prompt in ["둘", "셋", "넷", "다섯"] {
            queue.push(new_item(prompt)).unwrap();
        }
        assert_eq!(prompts(&queue), ["하나", "둘", "셋", "넷", "다섯"]);
        assert!(queue.is_full() && queue.waiting());
        assert_eq!(queue.push(new_item("여섯")).unwrap_err(), FULL);
        assert_eq!(queue.items().len(), MAX_ITEMS);
        assert_eq!(dir.stored()["version"], 1);
        assert_eq!(dir.stored()["items"].as_array().unwrap().len(), 5);
        assert_eq!(dir.stored()["items"][0]["prompt"], "하나");
        // Only the queue file is left in its folder.
        assert_eq!(fs::read_dir(dir.0.join("ai")).unwrap().count(), 1);
    }

    #[test]
    fn items_are_edited_removed_moved_and_cleared() {
        let dir = TestDir::new();
        let mut queue = SendQueue::load(&dir.0);
        let ids: Vec<String> = ["하나", "둘", "셋"]
            .into_iter()
            .map(|prompt| queue.push(new_item(prompt)).unwrap())
            .collect();

        queue.update(&ids[1], " 둘 고침 ").unwrap();
        assert_eq!(queue.update(&ids[1], " ").unwrap_err(), BAD_PROMPT);
        assert_eq!(queue.update("q_none", "x").unwrap_err(), NOT_FOUND);
        assert_eq!(prompts(&queue), ["하나", "둘 고침", "셋"]);

        queue.move_by(&ids[2], -1).unwrap();
        assert_eq!(prompts(&queue), ["하나", "셋", "둘 고침"]);
        queue.move_by(&ids[0], 1).unwrap();
        assert_eq!(prompts(&queue), ["셋", "하나", "둘 고침"]);
        // At either end an item stays; other steps are refused.
        queue.move_by(&ids[2], -1).unwrap();
        queue.move_by(&ids[2], -1).unwrap();
        assert_eq!(prompts(&queue), ["셋", "하나", "둘 고침"]);
        queue.move_by(&ids[1], 1).unwrap();
        queue.move_by(&ids[1], 1).unwrap();
        assert_eq!(prompts(&queue), ["셋", "하나", "둘 고침"]);
        for delta in [0, 2, -2] {
            assert_eq!(queue.move_by(&ids[0], delta).unwrap_err(), BAD_MOVE);
        }
        assert_eq!(queue.move_by("q_none", 1).unwrap_err(), NOT_FOUND);

        queue.remove(&ids[2]).unwrap();
        assert_eq!(queue.remove(&ids[2]).unwrap_err(), NOT_FOUND);
        assert_eq!(prompts(&queue), ["하나", "둘 고침"]);
        assert_eq!(dir.stored()["items"][0]["id"], ids[0].as_str());
        assert_eq!(dir.stored()["items"][1]["id"], ids[1].as_str());

        // A paused queue is one that has items.
        queue.pause(STOPPED);
        assert!(queue.paused() && !queue.waiting());
        let view = queue.view(|_| Some("대화".into()));
        assert_eq!(view.reason.as_deref(), Some(STOPPED));
        assert_eq!(view.items[0].title, "대화");
        queue.clear().unwrap();
        assert!(!queue.paused() && queue.items().is_empty());
        assert_eq!(dir.stored()["items"], json!([]));
        queue.pause(STOPPED);
        assert!(!queue.paused());
        queue.clear().unwrap();
    }

    #[test]
    fn a_stored_queue_comes_back_paused_with_its_attachments() {
        let dir = TestDir::new();
        let mut queue = SendQueue::load(&dir.0);
        let mut with_text = new_item("첨부와 함께");
        with_text.attachments = vec![attachment("본문 가"), attachment("본문 나")];
        let first = queue.push(with_text).unwrap();
        let mut tools = new_item("도구로");
        tools.mode = Mode::Navigate;
        queue.push(tools).unwrap();
        drop(queue);

        let mut queue = SendQueue::load(&dir.0);
        assert!(queue.paused() && !queue.waiting());
        let view = queue.view(|_| None);
        assert!(view.paused);
        assert_eq!(view.reason.as_deref(), Some(RESTARTED));
        assert_eq!(view.notice, None);
        assert_eq!(
            serde_json::to_value(&view.items[0]).unwrap(),
            json!({"id": first, "conversation_id": CONVERSATION, "title": "",
                "prompt": "첨부와 함께", "provider": "openai-codex", "model": "m",
                "mode": "off", "attachments": 2, "queued_at_ms": 7})
        );
        assert_eq!(view.items[1].mode, Mode::Navigate);
        // The text came back with the item.
        assert_eq!(queue.first().unwrap().attachments[1].text, "본문 나");
        assert_eq!(queue.get(&first).unwrap().attachments[0].chars, 4);

        queue.resume();
        assert!(queue.waiting());
        queue.sent(&first);
        assert_eq!(prompts(&queue), ["도구로"]);
        // The last item leaving ends a pause too.
        queue.pause(STOPPED);
        let last = queue.first().unwrap().id.clone();
        queue.sent(&last);
        assert!(!queue.paused() && !queue.waiting());
        drop(queue);
        let queue = SendQueue::load(&dir.0);
        assert!(queue.items().is_empty() && !queue.paused());
    }

    #[test]
    fn files_and_images_are_stored_with_their_content_and_come_back() {
        use crate::file_attach::samples;
        let dir = TestDir::new();
        let mut queue = SendQueue::load(&dir.0);
        let png = samples::png(640, 480);
        let jpeg = samples::jpeg(32, 16);
        let mut with_files = new_item("파일과 함께");
        with_files.attachments = vec![
            attachment("쪽 본문"),
            file("메모.md", "파일 본문"),
            image("화면.png", png.clone()),
            image("사진.jpg", jpeg.clone()),
        ];
        let id = queue.push(with_files).unwrap();
        assert_eq!(queue.view(|_| None).items[0].attachments, 4);

        // The file has the text and the bytes (as base64), and an
        // attachment that is not an image is stored as it was before.
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let stored = dir.stored();
        let attachments = &stored["items"][0]["attachments"];
        assert_eq!(
            attachments[0],
            json!({"kind": "page", "title": "제목", "url": "https://a.test/",
                "text": "쪽 본문", "stale": false, "chars": 4})
        );
        assert_eq!(
            attachments[1],
            json!({"kind": "file", "title": "메모.md", "url": "",
                "text": "파일 본문", "stale": false, "chars": 5})
        );
        assert_eq!(
            attachments[2],
            json!({"kind": "image", "title": "화면.png", "url": "", "text": "",
                "stale": false, "chars": 0, "image": {"mime": "image/png",
                "width": 640, "height": 480, "data": STANDARD.encode(&png)}})
        );
        assert_eq!(attachments[3]["image"]["mime"], "image/jpeg");
        drop(queue);

        let queue = SendQueue::load(&dir.0);
        assert_eq!(queue.view(|_| None).notice, None);
        let item = queue.get(&id).unwrap();
        assert_eq!(item.attachments[1].text, "파일 본문");
        let back = item.attachments[2].image.as_ref().unwrap();
        assert_eq!(
            (back.mime, back.width, back.height, back.data.bytes()),
            (ImageFormat::Png, 640, 480, png.as_slice())
        );
        assert_eq!(
            item.attachments[3].image.as_ref().unwrap().data.bytes(),
            jpeg.as_slice()
        );
    }

    #[test]
    fn only_well_formed_files_and_images_are_queued() {
        use crate::file_attach::samples;
        let dir = TestDir::new();
        let mut queue = SendQueue::load(&dir.0);
        let picture = || image("a.png", samples::png(2, 2));
        let refused = |queue: &mut SendQueue, change: &dyn Fn(&mut NewItem)| {
            let mut item = new_item("질문");
            change(&mut item);
            assert_eq!(queue.push(item).unwrap_err(), BAD_ITEM);
        };
        // Three images at most; none for Claude or with the tools.
        refused(&mut queue, &|item| item.attachments = vec![picture(); 4]);
        refused(&mut queue, &|item| {
            item.provider = "claude-code".into();
            item.attachments = vec![picture()];
        });
        refused(&mut queue, &|item| {
            item.mode = Mode::Read;
            item.attachments = vec![picture()];
        });
        // An image has bytes that are the image it is said to be, no text
        // and no address; nothing else has an image.
        refused(&mut queue, &|item| {
            item.attachments = vec![Attachment {
                image: None,
                ..picture()
            }];
        });
        refused(&mut queue, &|item| {
            item.attachments = vec![Attachment {
                image: picture().image,
                ..file("a.txt", "본문")
            }];
        });
        refused(&mut queue, &|item| {
            let mut wrong = picture();
            wrong.image.as_mut().unwrap().width = 3;
            item.attachments = vec![wrong];
        });
        refused(&mut queue, &|item| {
            let mut wrong = picture();
            wrong.image.as_mut().unwrap().mime = ImageFormat::Gif;
            item.attachments = vec![wrong];
        });
        refused(&mut queue, &|item| {
            let mut wrong = picture();
            wrong.image.as_mut().unwrap().data = ImageData::new(b"MZ not an image".to_vec());
            item.attachments = vec![wrong];
        });
        refused(&mut queue, &|item| {
            item.attachments = vec![Attachment {
                text: "글".into(),
                chars: 1,
                ..picture()
            }];
        });
        refused(&mut queue, &|item| {
            item.attachments = vec![Attachment {
                url: "https://a.test/".into(),
                ..file("a.txt", "본문")
            }];
        });
        refused(&mut queue, &|item| {
            item.attachments = vec![Attachment {
                stale: true,
                ..picture()
            }];
        });
        let mut large = samples::png(2, 2);
        large.resize(MAX_IMAGE_BYTES + 1, 0);
        refused(&mut queue, &|item| {
            item.attachments = vec![image("a.png", large.clone())];
        });
        assert!(queue.items().is_empty());

        // Claude takes a text file, and three images and two files fit.
        let mut claude = new_item("파일");
        claude.provider = "claude-code".into();
        claude.attachments = vec![file("a.txt", "본문")];
        queue.push(claude).unwrap();
        let mut full = new_item("가득");
        full.attachments = vec![
            picture(),
            picture(),
            picture(),
            file("a.txt", "본문"),
            file("b.txt", "본문"),
        ];
        queue.push(full).unwrap();
        assert_eq!(queue.items().len(), 2);
    }

    #[test]
    fn items_of_a_deleted_conversation_are_dropped_with_a_notice() {
        let dir = TestDir::new();
        let mut queue = SendQueue::load(&dir.0);
        let other = "0b0f5f0e-1c6c-4f43-8a52-6c8c8f3d2b11";
        queue.push(new_item("하나")).unwrap();
        let mut elsewhere = new_item("둘");
        elsewhere.conversation_id = other.into();
        queue.push(elsewhere).unwrap();
        queue.push(new_item("셋")).unwrap();

        assert_eq!(queue.keep_conversations(|_| true), 0);
        assert_eq!(queue.view(|_| None).notice, None);
        assert_eq!(queue.keep_conversations(|id| id == other), 2);
        assert_eq!(prompts(&queue), ["둘"]);
        assert_eq!(
            queue.view(|_| None).notice.as_deref(),
            Some("대화를 지워 그 대화로 보낼 대기 항목 2개도 지웠습니다.")
        );
        assert_eq!(dir.stored()["items"].as_array().unwrap().len(), 1);
        // The next command clears the notice.
        queue.push(new_item("넷")).unwrap();
        assert_eq!(queue.view(|_| None).notice, None);
    }

    #[test]
    fn a_file_that_is_not_a_queue_is_preserved_and_the_queue_starts_empty() {
        let item = json!({"id": format!("q_{}", "a".repeat(32)), "conversation_id": CONVERSATION,
            "prompt": "질문", "provider": "openai-codex", "model": "m", "mode": "off",
            "attachments": [], "queued_at_ms": 1});
        let with = |field: &str, value: Value| {
            let mut changed = item.clone();
            changed[field] = value;
            json!({"version": 1, "items": [changed]})
        };
        let good = json!({"version": 1, "items": [item]});
        assert!(parse(&serde_json::to_vec(&good).unwrap()).is_some());
        let six: Vec<Value> = (0..6)
            .map(|n| {
                let mut one = item.clone();
                one["id"] = json!(format!("q_{}", n.to_string().repeat(32)));
                one
            })
            .collect();
        assert!(
            parse(&serde_json::to_vec(&json!({"version": 1, "items": six[..5]})).unwrap())
                .is_some()
        );
        let cases = [
            json!("not a queue"),
            json!({"version": 2, "items": []}),
            json!({"version": 1, "items": [item, item]}),
            json!({"version": 1, "items": six}),
            with("id", json!("q_short")),
            with("prompt", json!(" 질문")),
            with("prompt", json!("")),
            with("provider", json!("other")),
            with("model", json!("")),
            with("mode", json!("write")),
            with("conversation_id", json!("")),
            with("extra", json!(1)),
            with(
                "attachments",
                json!([{"kind": "page", "title": "t", "url": "https://a.test/",
                    "text": "본문", "stale": false, "chars": 3}]),
            ),
        ];
        for corrupt in cases {
            let dir = TestDir::new();
            fs::create_dir_all(dir.0.join("ai")).unwrap();
            let bytes = serde_json::to_vec(&corrupt).unwrap();
            fs::write(dir.file(), &bytes).unwrap();
            let mut queue = SendQueue::load(&dir.0);
            assert!(queue.items().is_empty() && !queue.paused(), "{corrupt}");
            assert_eq!(queue.view(|_| None).notice.as_deref(), Some(CORRUPT));
            assert!(!dir.file().exists());
            let kept: Vec<_> = fs::read_dir(dir.0.join("ai"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            assert_eq!(kept.len(), 1);
            assert!(kept[0]
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("queue.json.corrupt-"));
            assert_eq!(fs::read(&kept[0]).unwrap(), bytes);
            // The queue works again and writes a new file.
            queue.push(new_item("새로")).unwrap();
            assert_eq!(dir.stored()["items"][0]["prompt"], "새로");
            assert_eq!(fs::read(&kept[0]).unwrap(), bytes);
        }

        // Something that is not a file is left alone, and nothing is saved.
        let dir = TestDir::new();
        fs::create_dir_all(dir.file()).unwrap();
        let mut queue = SendQueue::load(&dir.0);
        assert_eq!(queue.view(|_| None).notice.as_deref(), Some(UNREADABLE));
        assert_eq!(queue.push(new_item("질문")).unwrap_err(), UNREADABLE);
        assert!(queue.items().is_empty());
        assert!(dir.file().is_dir());
    }
}
