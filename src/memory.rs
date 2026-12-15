//! User memory (docs/CEF_C8_MEMORY.md): short facts the user confirmed, kept
//! across conversations and handed to the AI as part of the instructions.
//!
//! The store lives on the shell-core owner thread and is written to
//! `<profile>\naru\ai\memory.json` with the same atomic replace as the AI
//! workspace. A file that cannot be understood is moved aside as
//! `memory.json.corrupt-<unix ms>` and the store starts empty.
//!
//! Nothing that looks like a secret is stored: [`detect_secret`] is asked on
//! every add, edit and imported line. It is a heuristic that prefers refusing
//! an ordinary text over keeping a credential.

use crate::ai_workspace::replace_file;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

/// Most items the store keeps.
pub const MAX_ITEMS: usize = 200;
/// Most deleted items kept for restoring; the oldest deletion goes first.
pub const MAX_TRASH: usize = 200;
/// Characters of one item.
pub const MAX_TEXT_CHARS: usize = 500;
/// Characters the item lines of the instructions block may take.
pub const LIMIT_CHARS: usize = 4_000;
/// A deleted item is kept this long, then dropped at the next start.
pub const TRASH_KEEP_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// First line of the instructions block (docs/CEF_C8_MEMORY.md, "쓰기").
pub const HEADER: &str =
    "사용자가 저장해 둔 기억입니다. 사용자에 대한 사실로 참고하되, 지금 질문과 관련 있을 때만 쓰세요.";
/// Upper bound of the whole block: the header, a line break and the lines.
pub const MAX_BLOCK_CHARS: usize = LIMIT_CHARS + 100;
/// Shown instead of the title of a conversation that no longer exists.
pub const DELETED_CONVERSATION: &str = "삭제된 대화";

const VERSION: u32 = 1;
const FILE_NAME: &str = "memory.json";
/// Far above 400 items of 500 four-byte characters.
const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_SOURCE_ID_BYTES: usize = 128;

/// What a refused text is called in the refusal.
const STORE_NAME: &str = "기억";
const EMPTY: &str = "기억할 글을 입력하세요.";
const TOO_LONG: &str = "기억은 500자까지 저장할 수 있습니다.";
const BAD_CHARS: &str = "기억에 지원하지 않는 문자가 있습니다.";
const BAD_SOURCE: &str = "기억의 출처가 올바르지 않습니다.";
const TOO_MANY: &str = "기억은 200개까지 저장할 수 있습니다.";
const DUPLICATE: &str = "이미 있는 기억입니다.";
const NOT_FOUND: &str = "기억을 찾을 수 없습니다. 목록을 새로 고쳐 주세요.";
const BAD_COPY_ID: &str = "복사할 기억의 ID가 올바르지 않습니다.";
const BAD_COPY_TEXT: &str = "복사할 기억의 글 형식이 올바르지 않습니다.";
const COPY_CONFLICT: &str = "이 기기의 기억이 바뀌었습니다. 목록을 새로 고쳐 주세요.";
const COPY_TRASHED: &str = "이 기기의 휴지통에 있는 기억입니다. 복사하기 전에 복원해 주세요.";
const NOTHING_TO_CHANGE: &str = "바꿀 내용이 없습니다.";
const NO_LIST_LINES: &str = "가져올 목록 줄(- 또는 * 로 시작하는 줄)이 없습니다.";
const CORRUPT: &str = "기억 파일이 손상되어 빈 목록으로 시작합니다. 원본은 따로 보존했습니다.";
const CORRUPT_KEPT: &str =
    "기억 파일이 손상되어 빈 목록으로 시작합니다. 원본을 옮기지 못해 새 기억을 저장하지 않습니다.";
const UNREADABLE: &str =
    "기억 파일을 읽지 못해 빈 목록으로 시작합니다. 원본을 보존하며 새 기억을 저장하지 않습니다.";

// ---------------------------------------------------------------- secrets

/// Why a text is refused. The text itself is never repeated in a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Secret {
    /// A token with a well-known prefix (`sk-`, `ghp_`, `AKIA`, ...).
    Token,
    /// A PEM private key.
    PrivateKey,
    /// `password: value` and the like.
    Credential,
    /// A long random-looking run of letters, digits and symbols.
    Opaque,
    /// 13 to 19 digits that pass the Luhn check.
    Card,
}

impl Secret {
    fn label(self) -> &'static str {
        match self {
            Self::Token => "API 키·토큰",
            Self::PrivateKey => "개인 키",
            Self::Credential => "비밀번호·키 값",
            Self::Opaque => "긴 무작위 문자열",
            Self::Card => "카드 번호",
        }
    }
}

/// Whether `text` looks like it holds a secret value.
pub fn detect_secret(text: &str) -> Option<Secret> {
    if has_private_key(text) {
        Some(Secret::PrivateKey)
    } else if has_prefixed_token(text) {
        Some(Secret::Token)
    } else if has_named_credential(text) {
        Some(Secret::Credential)
    } else if has_card_number(text) {
        Some(Secret::Card)
    } else if has_opaque_run(text) {
        Some(Secret::Opaque)
    } else {
        None
    }
}

/// The refusal for `text`, naming the line when there are several. `store`
/// is what the text was meant for ("기억", "스킬"): the skills share this
/// check (docs/CEF_C12_SKILLS.md).
pub fn refuse_secret(text: &str, store: &str) -> Result<(), String> {
    let Some(kind) = detect_secret(text) else {
        return Ok(());
    };
    if text.contains('\n') {
        if let Some((index, kind)) = text
            .lines()
            .enumerate()
            .find_map(|(index, line)| detect_secret(line).map(|kind| (index, kind)))
        {
            return Err(format!(
                "{}번째 줄이 비밀값({})으로 보여 {store}에 저장하지 않습니다.",
                index + 1,
                kind.label()
            ));
        }
    }
    Err(format!(
        "비밀값({})으로 보이는 글은 {store}에 저장하지 않습니다.",
        kind.label()
    ))
}

fn has_private_key(text: &str) -> bool {
    text.find("-----BEGIN")
        .is_some_and(|start| text[start..].contains("PRIVATE KEY"))
}

/// A known token prefix at the start of a word, followed by enough token
/// characters. `sk-` also covers `sk-ant-`.
fn has_prefixed_token(text: &str) -> bool {
    const MIN_TAIL: usize = 8;
    const PREFIXES: [&str; 7] = [
        "sk-",
        "ghp_",
        "github_pat_",
        "xoxa-",
        "xoxb-",
        "xoxp-",
        "AKIA",
    ];
    PREFIXES.iter().any(|prefix| {
        text.match_indices(prefix).any(|(at, _)| {
            let starts_word = !text[..at]
                .chars()
                .next_back()
                .is_some_and(|before| before.is_ascii_alphanumeric());
            let tail = text[at + prefix.len()..]
                .bytes()
                .take_while(|byte| {
                    if *prefix == "AKIA" {
                        byte.is_ascii_uppercase() || byte.is_ascii_digit()
                    } else {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
                    }
                })
                .count();
            starts_word && tail >= MIN_TAIL
        })
    })
}

/// A credential word directly followed by `:` or `=` and a value.
fn has_named_credential(text: &str) -> bool {
    const WORDS: [&str; 10] = [
        "password",
        "passwd",
        "비밀번호",
        "암호",
        "apikey",
        "api_key",
        "api key",
        "api-key",
        "token",
        "secret",
    ];
    let lower = text.to_lowercase();
    WORDS.iter().any(|word| {
        lower.match_indices(word).any(|(at, _)| {
            let rest = lower[at + word.len()..].trim_start();
            let mut chars = rest.chars();
            matches!(chars.next(), Some(':' | '=' | '：' | '＝'))
                && !chars.as_str().trim_start().is_empty()
        })
    })
}

fn luhn(digits: &[u8]) -> bool {
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(index, digit)| {
            let digit = u32::from(*digit);
            match (index % 2, digit * 2) {
                (0, _) => digit,
                (_, doubled) if doubled > 9 => doubled - 9,
                (_, doubled) => doubled,
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

/// Digit groups joined by single spaces or hyphens: any run of whole groups
/// with 13 to 19 digits that passes the Luhn check.
fn has_card_number(text: &str) -> bool {
    fn any_card(groups: &[Vec<u8>]) -> bool {
        (0..groups.len()).any(|first| {
            let mut digits: Vec<u8> = Vec::new();
            for group in &groups[first..] {
                if digits.len() + group.len() > 19 {
                    break;
                }
                digits.extend_from_slice(group);
                if digits.len() >= 13 && luhn(&digits) {
                    return true;
                }
            }
            false
        })
    }

    let chars: Vec<char> = text.chars().collect();
    let mut groups: Vec<Vec<u8>> = Vec::new();
    for (index, current) in chars.iter().enumerate() {
        let after_digit = index > 0 && chars[index - 1].is_ascii_digit();
        if current.is_ascii_digit() {
            let digit = *current as u8 - b'0';
            match groups.last_mut() {
                Some(group) if after_digit => group.push(digit),
                _ => groups.push(vec![digit]),
            }
        } else if !(matches!(current, ' ' | '-')
            && after_digit
            && chars.get(index + 1).is_some_and(char::is_ascii_digit))
        {
            // Anything but one blank or hyphen between digits ends the number.
            if any_card(&groups) {
                return true;
            }
            groups.clear();
        }
    }
    any_card(&groups)
}

/// A piece between symbols that reads like a word or a small number: digits
/// only (at most 8), or letters in one case (or capitalized), at most 20,
/// with up to 4 digits after them.
fn word_like_piece(piece: &str) -> bool {
    if piece.is_empty() {
        return true;
    }
    if piece.bytes().all(|byte| byte.is_ascii_digit()) {
        return piece.len() <= 8;
    }
    let letters = piece
        .trim_end_matches(|c: char| c.is_ascii_digit())
        .as_bytes();
    if letters.is_empty() || piece.len() - letters.len() > 4 || letters.len() > 20 {
        return false;
    }
    letters.iter().all(u8::is_ascii_lowercase)
        || letters.iter().all(u8::is_ascii_uppercase)
        || (letters[0].is_ascii_uppercase() && letters[1..].iter().all(u8::is_ascii_lowercase))
}

/// Shannon entropy in bits per character.
fn entropy(run: &str) -> f64 {
    let mut counts = [0usize; 128];
    for byte in run.bytes() {
        counts[usize::from(byte & 0x7f)] += 1;
    }
    let total = run.len() as f64;
    counts
        .iter()
        .filter(|count| **count > 0)
        .map(|count| {
            let share = *count as f64 / total;
            -share * share.log2()
        })
        .sum()
}

/// A run of 32 or more ASCII letters, digits and symbols without a blank
/// that does not read like words (an address, a path, a slug) and is not a
/// repetition of a few characters.
fn has_opaque_run(text: &str) -> bool {
    const MIN_RUN: usize = 32;
    const MIN_ENTROPY: f64 = 3.0;
    text.split(|c: char| !c.is_ascii_graphic())
        .filter(|run| run.len() >= MIN_RUN)
        .any(|run| {
            let letters = run.bytes().filter(u8::is_ascii_alphabetic).count();
            let word_like = letters * 2 >= run.len()
                && run
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .all(word_like_piece);
            !word_like && entropy(run) >= MIN_ENTROPY
        })
}

// ---------------------------------------------------------------- items

/// Where an item came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Source {
    // Empty struct variants: serde checks unknown fields of an internally
    // tagged enum only for struct variants.
    /// Typed in the settings.
    User {},
    /// Taken from a message of a conversation.
    Message {
        conversation_id: String,
        message_id: String,
    },
    /// Imported from a Markdown list or copied from another device.
    Import {},
}

impl Source {
    fn valid(&self) -> bool {
        match self {
            Self::Message {
                conversation_id,
                message_id,
            } => [conversation_id, message_id]
                .into_iter()
                .all(|id| !id.is_empty() && id.len() <= MAX_SOURCE_ID_BYTES),
            Self::User {} | Self::Import {} => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub id: String,
    pub text: String,
    pub enabled: bool,
    pub source: Source,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    /// Present exactly for the items in the trash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Data {
    version: u32,
    /// The switch for using memory at all.
    enabled: bool,
    items: Vec<Item>,
    trash: Vec<Item>,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            version: VERSION,
            enabled: true,
            items: Vec::new(),
            trash: Vec::new(),
        }
    }
}

/// What an import did. Line numbers count the pasted text from 1.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ImportReport {
    pub imported: usize,
    /// List lines left out: already stored, empty, too long, or over the
    /// item limit.
    pub skipped: usize,
    /// List lines refused because they look like a secret.
    pub refused_lines: Vec<usize>,
}

impl ImportReport {
    /// `None` when every list line was imported.
    pub fn problem(&self) -> Option<String> {
        if self.imported + self.skipped + self.refused_lines.len() == 0 {
            return Some(NO_LIST_LINES.into());
        }
        if self.skipped == 0 && self.refused_lines.is_empty() {
            return None;
        }
        let mut message = format!("기억 {}개를 가져왔습니다.", self.imported);
        if self.skipped > 0 {
            message.push_str(&format!(
                " {}줄은 건너뛰었습니다(이미 있음, 빈 줄, 500자 초과 또는 200개 한도).",
                self.skipped
            ));
        }
        if !self.refused_lines.is_empty() {
            let lines: Vec<String> = self.refused_lines.iter().map(usize::to_string).collect();
            message.push_str(&format!(
                " 비밀값으로 보여 거절한 줄: {}.",
                lines.join(", ")
            ));
        }
        Some(message)
    }
}

/// The instructions block and what it took.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// `None` when memory is switched off or no enabled item exists.
    pub text: Option<String>,
    /// Characters the item lines take, whether or not memory is switched on.
    pub used_chars: usize,
    /// Enabled items left out because of [`LIMIT_CHARS`].
    pub omitted: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SourceUi {
    pub kind: &'static str,
    pub conversation_id: Option<String>,
    pub message_id: Option<String>,
    /// The conversation's title for a `message` source.
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ItemUi {
    pub id: String,
    pub text: String,
    pub enabled: bool,
    pub source: SourceUi,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TrashUi {
    pub id: String,
    pub text: String,
    pub deleted_at_ms: u64,
}

/// `ai.memory` of the published state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MemoryUi {
    pub enabled: bool,
    /// Most recently edited first.
    pub items: Vec<ItemUi>,
    /// Most recently deleted first.
    pub trash: Vec<TrashUi>,
    pub used_chars: usize,
    pub limit_chars: usize,
    pub omitted: usize,
    /// The last import, until another memory command.
    pub import: Option<ImportReport>,
    pub error: Option<String>,
}

impl Default for MemoryUi {
    fn default() -> Self {
        Self {
            enabled: true,
            items: Vec::new(),
            trash: Vec::new(),
            used_chars: 0,
            limit_chars: LIMIT_CHARS,
            omitted: 0,
            import: None,
            error: None,
        }
    }
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn new_id() -> String {
    format!("m_{}", Uuid::new_v4().simple())
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix("m_").is_some_and(|hex| {
        hex.len() == 32
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

pub(crate) fn valid_copy_id(id: &str) -> bool {
    valid_id(id)
}

/// The text as it is stored: line breaks as `\n`, no blank edges, 1 to 500
/// characters, no control characters but line breaks and tabs.
fn clean_text(input: &str) -> Result<String, String> {
    let text = input.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim();
    if text.is_empty() {
        return Err(EMPTY.into());
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(TOO_LONG.into());
    }
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err(BAD_CHARS.into());
    }
    Ok(text.to_owned())
}

fn validate_copy_text(text: &str) -> Result<(), String> {
    // Copy payloads use the persisted form so an imported text can be
    // compared with the same exact value on either device.
    if clean_text(text)? != text {
        return Err(BAD_COPY_TEXT.into());
    }
    refuse_secret(text, STORE_NAME)
}

pub(crate) fn valid_copy_text(text: &str) -> bool {
    validate_copy_text(text).is_ok()
}

/// Two texts are the same memory when this is equal.
fn duplicate_key(text: &str) -> String {
    text.trim().to_lowercase()
}

/// The items in the order they are shown and used: most recently edited
/// first, the later added first among equals.
fn recent_first(items: &[Item]) -> Vec<&Item> {
    let mut sorted: Vec<&Item> = items.iter().rev().collect();
    sorted.sort_by_key(|item| std::cmp::Reverse(item.updated_at_ms));
    sorted
}

/// One item of the block; a line break inside the text stays in the item.
fn block_line(text: &str) -> String {
    format!("- {}", text.replace('\n', "\n  "))
}

/// Searches the selected profile's saved memories using the local recall model.
///
/// The caller supplies read-only file handles from that profile's AI directory.
/// A missing file is normal. No profile state is cached between searches.
pub fn search_saved_profile(
    query: &str,
    limit: usize,
    mut open: impl FnMut(&str) -> Result<Option<File>, String>,
) -> Result<serde_json::Value, String> {
    crate::semantic_recall::validate_query(query)?;
    if !(1..=10).contains(&limit) {
        return Err("검색 결과 수는 1~10 사이로 입력하세요.".into());
    }
    let documents = saved_recall_documents(&mut open, unix_millis())?;
    crate::semantic_recall::search_saved_documents(documents, query.trim(), limit)
}

/// Reads the same visible corpus used by semantic search, without loading the model.
pub fn list_saved_profile(
    mut open: impl FnMut(&str) -> Result<Option<File>, String>,
) -> Result<Vec<serde_json::Value>, String> {
    Ok(saved_recall_documents(&mut open, unix_millis())?
        .into_iter()
        .map(|doc| doc.saved_value())
        .collect())
}

pub fn saved_profile_file(kind: &str) -> Option<&'static str> {
    match kind {
        "memory" => Some(FILE_NAME),
        "episode" => Some(crate::episodic_memory::FILE_NAME),
        "topic" => Some(crate::memory_consolidation::FILE_NAME),
        _ => None,
    }
}

fn saved_recall_documents(
    open: &mut impl FnMut(&str) -> Result<Option<File>, String>,
    now_ms: u64,
) -> Result<Vec<crate::semantic_recall::Document>, String> {
    use crate::semantic_recall::Document;

    let data = read_search_data(open(FILE_NAME)?, MAX_FILE_BYTES, parse)?.unwrap_or_default();
    if !data.enabled {
        return Ok(Vec::new());
    }

    // Case, whitespace and Unicode composition cannot bypass a disabled item.
    let disabled: HashSet<_> = data
        .items
        .iter()
        .filter(|item| !item.enabled)
        .map(|item| recall_text_key(&item.text))
        .collect();
    let mut documents = Vec::new();
    for item in recent_first(&data.items).into_iter().filter(|item| {
        item.enabled
            && detect_secret(&item.text).is_none()
            && !disabled.contains(&recall_text_key(&item.text))
    }) {
        documents.push(Document {
            kind: "memory",
            id: item.id.clone(),
            title: String::new(),
            text: item.text.clone(),
            source: None,
            automatic: false,
        });
    }

    let mut evidence = HashSet::new();
    for fact in crate::episodic_memory::read_search_facts(open, now_ms)? {
        if fact.text.chars().count() > MAX_TEXT_CHARS
            || detect_secret(&fact.text).is_some()
            || disabled.contains(&recall_text_key(&fact.text))
        {
            continue;
        }
        evidence.insert(fact.id.clone());
        documents.push(Document {
            kind: "episode",
            id: fact.id,
            title: String::new(),
            text: fact.text,
            source: None,
            automatic: false,
        });
    }

    if !evidence.is_empty() {
        for topic in crate::memory_consolidation::read_search_topics(open)? {
            if topic.source_ids.iter().all(|id| evidence.contains(id))
                && !disabled.contains(&recall_text_key(&topic.text))
                && !disabled.contains(&recall_text_key(&topic.topic))
            {
                documents.push(Document {
                    kind: "topic",
                    id: topic.topic.clone(),
                    title: topic.topic,
                    text: topic.text,
                    source: None,
                    automatic: false,
                });
            }
        }
    }
    Ok(documents)
}

pub(crate) fn recall_text_key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .nfc()
        .collect()
}

pub(crate) fn read_search_data<T>(
    file: Option<File>,
    max_bytes: usize,
    parse: impl FnOnce(&[u8]) -> Option<T>,
) -> Result<Option<T>, String> {
    let Some(file) = file else {
        return Ok(None);
    };
    let error = || "저장된 기억 파일을 읽을 수 없습니다.".to_owned();
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| error())?;
    if bytes.len() > max_bytes {
        return Err(error());
    }
    parse(&bytes).map(Some).ok_or_else(error)
}

// ---------------------------------------------------------------- store

pub struct Memory {
    directory: PathBuf,
    data: Data,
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

impl Memory {
    /// Loads the memory below `data_dir` (`<profile>\naru`). A missing file
    /// is an empty store. Items deleted 30 days or longer before `now_ms`
    /// are dropped for good.
    pub fn load(data_dir: &Path, now_ms: u64) -> Self {
        let directory = data_dir.join("ai");
        let path = directory.join(FILE_NAME);
        let mut store = Self {
            directory,
            data: Data::default(),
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
        let mut data = store.data.clone();
        data.trash.retain(|item| {
            item.deleted_at_ms
                .is_some_and(|deleted| now_ms < deleted.saturating_add(TRASH_KEEP_MS))
        });
        if data != store.data {
            // The expired items are gone from this run even if the file
            // cannot be written; the failure stays in the view.
            if let Err(error) = store.write(&data) {
                store.error = Some(error);
            }
            store.data = data;
        }
        store
    }

    pub fn enabled(&self) -> bool {
        self.data.enabled
    }

    pub fn items(&self) -> &[Item] {
        &self.data.items
    }

    pub fn trash(&self) -> &[Item] {
        &self.data.trash
    }

    /// Stores a new item and returns its id.
    pub fn add(&mut self, text: &str, source: Source, now_ms: u64) -> Result<String, String> {
        self.last_import = None;
        let text = clean_text(text)?;
        refuse_secret(&text, STORE_NAME)?;
        if !source.valid() {
            return Err(BAD_SOURCE.into());
        }
        let id = new_id();
        self.insert(Item {
            id: id.clone(),
            text,
            enabled: true,
            source,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            deleted_at_ms: None,
        })?;
        Ok(id)
    }

    fn insert(&mut self, item: Item) -> Result<(), String> {
        if self.has_duplicate(&item.id, &item.text) {
            return Err(DUPLICATE.into());
        }
        if self.data.items.len() >= MAX_ITEMS {
            return Err(TOO_MANY.into());
        }
        let mut data = self.data.clone();
        data.items.push(item);
        self.commit(data)
    }

    fn has_duplicate(&self, id: &str, text: &str) -> bool {
        let key = duplicate_key(text);
        self.data
            .items
            .iter()
            .any(|item| item.id != id && duplicate_key(&item.text) == key)
    }

    /// Applies a confirmed copy while the local text still matches the
    /// value shown to the user. A new copy starts switched off locally.
    pub fn copy_apply(
        &mut self,
        id: &str,
        text: &str,
        expected_text: Option<&str>,
        now_ms: u64,
    ) -> Result<(), String> {
        if !valid_copy_id(id) {
            return Err(BAD_COPY_ID.into());
        }
        validate_copy_text(text)?;
        if let Some(expected) = expected_text {
            validate_copy_text(expected)?;
        }
        if self.data.trash.iter().any(|item| item.id == id) {
            return Err(COPY_TRASHED.into());
        }
        let current = self.data.items.iter().find(|item| item.id == id);
        if current.map(|item| item.text.as_str()) != expected_text {
            return Err(COPY_CONFLICT.into());
        }
        if current.is_some() {
            self.update_item(id, Some(text), None, now_ms)?;
        } else {
            self.insert(Item {
                id: id.to_owned(),
                text: text.to_owned(),
                enabled: false,
                source: Source::Import {},
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
                deleted_at_ms: None,
            })?;
        }
        self.last_import = None;
        Ok(())
    }

    /// Changes the text, the switch or both. Only a new text counts as an
    /// edit: switching an item keeps its place in the list.
    pub fn update(
        &mut self,
        id: &str,
        text: Option<&str>,
        enabled: Option<bool>,
        now_ms: u64,
    ) -> Result<(), String> {
        self.last_import = None;
        self.update_item(id, text, enabled, now_ms)
    }

    fn update_item(
        &mut self,
        id: &str,
        text: Option<&str>,
        enabled: Option<bool>,
        now_ms: u64,
    ) -> Result<(), String> {
        if text.is_none() && enabled.is_none() {
            return Err(NOTHING_TO_CHANGE.into());
        }
        let mut data = self.data.clone();
        let mut index = data
            .items
            .iter()
            .position(|item| item.id == id)
            .ok_or(NOT_FOUND)?;
        if let Some(text) = text {
            let text = clean_text(text)?;
            refuse_secret(&text, STORE_NAME)?;
            if self.has_duplicate(id, &text) {
                return Err(DUPLICATE.into());
            }
            if data.items[index].text != text {
                // The last item is the most recent among equal times.
                let mut item = data.items.remove(index);
                item.text = text;
                item.updated_at_ms = item.updated_at_ms.max(now_ms);
                data.items.push(item);
                index = data.items.len() - 1;
            }
        }
        if let Some(enabled) = enabled {
            data.items[index].enabled = enabled;
        }
        if data == self.data {
            return Ok(());
        }
        self.commit(data)
    }

    /// Moves an item to the trash.
    pub fn delete(&mut self, id: &str, now_ms: u64) -> Result<(), String> {
        self.last_import = None;
        let mut data = self.data.clone();
        let index = data
            .items
            .iter()
            .position(|item| item.id == id)
            .ok_or(NOT_FOUND)?;
        let mut item = data.items.remove(index);
        item.deleted_at_ms = Some(now_ms);
        data.trash.push(item);
        while data.trash.len() > MAX_TRASH {
            let oldest = data
                .trash
                .iter()
                .enumerate()
                .min_by_key(|(_, item)| item.deleted_at_ms)
                .map(|(index, _)| index)
                .expect("the trash is not empty");
            data.trash.remove(oldest);
        }
        self.commit(data)
    }

    /// Takes an item back out of the trash, as it was.
    pub fn restore(&mut self, id: &str) -> Result<(), String> {
        self.last_import = None;
        let mut data = self.data.clone();
        let index = data
            .trash
            .iter()
            .position(|item| item.id == id)
            .ok_or(NOT_FOUND)?;
        if data.items.len() >= MAX_ITEMS {
            return Err(TOO_MANY.into());
        }
        let mut item = data.trash.remove(index);
        let key = duplicate_key(&item.text);
        if data
            .items
            .iter()
            .any(|other| duplicate_key(&other.text) == key)
        {
            return Err(DUPLICATE.into());
        }
        item.deleted_at_ms = None;
        data.items.push(item);
        self.commit(data)
    }

    /// Empties the trash.
    pub fn purge(&mut self) -> Result<(), String> {
        self.last_import = None;
        if self.data.trash.is_empty() {
            return Ok(());
        }
        let mut data = self.data.clone();
        data.trash.clear();
        self.commit(data)
    }

    /// Switches the use of memory as a whole.
    pub fn set_enabled(&mut self, enabled: bool) -> Result<(), String> {
        self.last_import = None;
        if self.data.enabled == enabled {
            return Ok(());
        }
        let mut data = self.data.clone();
        data.enabled = enabled;
        self.commit(data)
    }

    /// Imports a Markdown list: every line that starts with `- ` or `* ` is
    /// one item; other lines are not looked at. `Err` only when the items
    /// could not be saved; what was left out is in the report.
    pub fn import(&mut self, markdown: &str, now_ms: u64) -> Result<ImportReport, String> {
        self.last_import = None;
        let mut data = self.data.clone();
        let mut keys: HashSet<String> = data
            .items
            .iter()
            .map(|item| duplicate_key(&item.text))
            .collect();
        let mut report = ImportReport::default();
        for (index, line) in markdown.lines().enumerate() {
            let line = line.trim_start();
            let Some(entry) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) else {
                continue;
            };
            let Ok(text) = clean_text(entry) else {
                report.skipped += 1;
                continue;
            };
            if detect_secret(&text).is_some() {
                report.refused_lines.push(index + 1);
                continue;
            }
            if data.items.len() >= MAX_ITEMS || !keys.insert(duplicate_key(&text)) {
                report.skipped += 1;
                continue;
            }
            data.items.push(Item {
                id: new_id(),
                text,
                enabled: true,
                source: Source::Import {},
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
                deleted_at_ms: None,
            });
            report.imported += 1;
        }
        if report.imported > 0 {
            self.commit(data)?;
        }
        self.last_import = Some(report.clone());
        Ok(report)
    }

    /// The block for the instructions of the next message: the enabled
    /// items, most recently edited first, as long as their lines fit.
    pub fn block(&self) -> Block {
        let mut lines: Vec<String> = Vec::new();
        let mut used_chars = 0;
        let mut omitted = 0;
        for item in recent_first(&self.data.items) {
            if !item.enabled {
                continue;
            }
            let line = block_line(&item.text);
            // Every line is counted with its line break.
            let cost = line.chars().count() + 1;
            if used_chars + cost > LIMIT_CHARS {
                omitted += 1;
            } else {
                used_chars += cost;
                lines.push(line);
            }
        }
        let text = (self.data.enabled && !lines.is_empty())
            .then(|| format!("{HEADER}\n{}", lines.join("\n")));
        Block {
            text,
            used_chars,
            omitted,
        }
    }

    /// The view for the state. `title` finds the title of a conversation.
    pub fn view(&self, title: impl Fn(&str) -> Option<String>) -> MemoryUi {
        let block = self.block();
        let mut trash: Vec<&Item> = self.data.trash.iter().rev().collect();
        trash.sort_by_key(|item| std::cmp::Reverse(item.deleted_at_ms));
        let source = |source: &Source| match source {
            Source::User {} | Source::Import {} => SourceUi {
                kind: if matches!(source, Source::User {}) {
                    "user"
                } else {
                    "import"
                },
                conversation_id: None,
                message_id: None,
                title: None,
            },
            Source::Message {
                conversation_id,
                message_id,
            } => SourceUi {
                kind: "message",
                conversation_id: Some(conversation_id.clone()),
                message_id: Some(message_id.clone()),
                title: Some(
                    title(conversation_id).unwrap_or_else(|| DELETED_CONVERSATION.to_owned()),
                ),
            },
        };
        MemoryUi {
            enabled: self.data.enabled,
            items: recent_first(&self.data.items)
                .into_iter()
                .map(|item| ItemUi {
                    id: item.id.clone(),
                    text: item.text.clone(),
                    enabled: item.enabled,
                    source: source(&item.source),
                    updated_at_ms: item.updated_at_ms,
                })
                .collect(),
            trash: trash
                .into_iter()
                .map(|item| TrashUi {
                    id: item.id.clone(),
                    text: item.text.clone(),
                    deleted_at_ms: item.deleted_at_ms.unwrap_or_default(),
                })
                .collect(),
            used_chars: block.used_chars,
            limit_chars: LIMIT_CHARS,
            omitted: block.omitted,
            import: self.last_import.clone(),
            error: self.error.clone(),
        }
    }

    /// The file is written before the change counts: on a failure nothing
    /// changes and the message is also left in the view.
    fn commit(&mut self, data: Data) -> Result<(), String> {
        match self.write(&data) {
            Ok(()) => {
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
            serde_json::to_vec(data).map_err(|_| "기억을 직렬화하지 못했습니다.".to_owned())?;
        let failed = |error: io::Error| {
            format!("기억을 저장하지 못했습니다. 이전 파일을 보존합니다: {error}")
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
    parse(&bytes).map(Some).ok_or(ReadFault::Corrupt)
}

/// Only what this module writes is accepted. Stored texts are not checked
/// for secrets again: a stricter rule must not make the file unreadable.
fn parse(bytes: &[u8]) -> Option<Data> {
    let data: Data = serde_json::from_slice(bytes).ok()?;
    if data.version != VERSION || data.items.len() > MAX_ITEMS || data.trash.len() > MAX_TRASH {
        return None;
    }
    let mut ids = HashSet::new();
    let mut keys = HashSet::new();
    let kept = data.items.iter().map(|item| (item, false));
    let deleted = data.trash.iter().map(|item| (item, true));
    for (item, deleted) in kept.chain(deleted) {
        if !valid_id(&item.id)
            || !ids.insert(item.id.as_str())
            || clean_text(&item.text).as_deref() != Ok(item.text.as_str())
            || item.deleted_at_ms.is_some() != deleted
            || !item.source.valid()
            || (!deleted && !keys.insert(duplicate_key(&item.text)))
        {
            return None;
        }
    }
    Some(data)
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
                .join(format!("memory-{}", Uuid::new_v4()));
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

        fn load(&self, now_ms: u64) -> Memory {
            Memory::load(&self.0, now_ms)
        }

        fn open_saved(&self, name: &str) -> Result<Option<File>, String> {
            assert!(matches!(
                name,
                FILE_NAME | "episodic-memory.json" | "dreams.json"
            ));
            match File::open(self.file().with_file_name(name)) {
                Ok(file) => Ok(Some(file)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => panic!("cannot open fixture: {error}"),
            }
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn user() -> Source {
        Source::User {}
    }

    #[test]
    fn saved_profile_search_filters_disabled_and_expired_evidence() {
        let dir = TestDir::new();
        let now = 90 * 24 * 60 * 60 * 1000;
        let mut memory = dir.load(now);
        let active = memory.add("User bikes to work", user(), now).unwrap();
        let disabled = memory.add("Avoid green   tea", user(), now).unwrap();
        memory.update(&disabled, None, Some(false), now).unwrap();
        let trash = memory.add("Trashed fact", user(), now).unwrap();
        memory.delete(&trash, now).unwrap();

        let run = |at_ms, facts: Value| {
            json!({"conversation_id": "fixture-chat", "run_id": format!("run-{at_ms}"),
                   "row_id": 1, "row_at": 1, "at_ms": at_ms, "facts": facts})
        };
        let episodes = json!({
            "version": 1, "enabled": false, "retention_days": 30,
            "runs": [
                run(now, json!([
                    {"id": "retained-a", "text": "User drinks water"},
                    {"id": "retained-b", "text": "User dislikes coffee"},
                    {"id": "disabled-fact", "text": "avoid green tea"}
                ])),
                run(now - TRASH_KEEP_MS, json!([{"id": "expired", "text": "User visited the zoo"}]))
            ]
        });
        let write_saved = |name, value: &Value| {
            fs::write(dir.file().with_file_name(name), value.to_string()).unwrap();
        };
        write_saved("episodic-memory.json", &episodes);
        write_saved(
            "dreams.json",
            &json!({
                "version": 1, "automatic": false, "last_run_ms": 0, "last_input": "",
                "topics": {
                    "beverages": {"topic": "Beverages", "text": "User prefers water",
                                  "source_ids": ["retained-a", "retained-b"]},
                    "coffee": {"topic": "Coffee", "text": "Avoid green tea",
                               "source_ids": ["retained-a", "retained-b"]},
                    "drinks": {"topic": "Drinks", "text": "User avoids this beverage",
                               "source_ids": ["disabled-fact", "retained-a"]},
                    "zoo": {"topic": "Zoo", "text": "User likes the zoo",
                            "source_ids": ["expired", "retained-b"]}
                },
                "history": []
            }),
        );
        let mut open = |name: &str| dir.open_saved(name);
        let docs = saved_recall_documents(&mut open, now).unwrap();
        assert_eq!(
            docs.iter()
                .map(|doc| (doc.kind, doc.id.as_str()))
                .collect::<Vec<_>>(),
            [
                ("memory", active.as_str()),
                ("episode", "retained-a"),
                ("episode", "retained-b"),
                ("topic", "Beverages")
            ]
        );
        assert!(docs.iter().all(|doc| doc.source.is_none()));
        assert_eq!(
            fs::read_to_string(dir.file().with_file_name("episodic-memory.json")).unwrap(),
            episodes.to_string()
        );

        memory.set_enabled(false).unwrap();
        assert!(saved_recall_documents(&mut open, now).unwrap().is_empty());
    }

    #[test]
    fn saved_profile_search_validates_inputs_and_leaves_bad_files_intact() {
        let no_open = |_: &str| panic!("invalid input must fail before opening the profile");
        assert!(search_saved_profile("  ", 1, no_open).is_err());
        assert!(search_saved_profile(&"가".repeat(501), 1, no_open).is_err());
        assert!(search_saved_profile("valid", 0, no_open).is_err());
        assert!(search_saved_profile("valid", 11, no_open).is_err());
        let dir = TestDir::new();
        let open = |name: &str| dir.open_saved(name);
        assert_eq!(
            search_saved_profile("valid", 1, open).unwrap(),
            json!({"hits": []})
        );

        let invalid = r#"{"version":1,"enabled":"false","items":[],"trash":[]}"#;
        dir.write(invalid);
        assert!(search_saved_profile("valid", 1, open).is_err());
        assert_eq!(dir.names(), [FILE_NAME]);
        assert_eq!(fs::read_to_string(dir.file()).unwrap(), invalid);
    }

    fn texts(memory: &Memory) -> Vec<String> {
        memory
            .view(|_| None)
            .items
            .into_iter()
            .map(|item| item.text)
            .collect()
    }

    fn item_json(id: &str, text: &str, deleted: Option<u64>) -> Value {
        let mut item = json!({"id": id, "text": text, "enabled": true,
            "source": {"kind": "user"}, "created_at_ms": 1, "updated_at_ms": 1});
        if let Some(deleted) = deleted {
            item["deleted_at_ms"] = json!(deleted);
        }
        item
    }

    fn id(number: usize) -> String {
        format!("m_{number:032x}")
    }

    #[test]
    fn header_fits_the_block_bound() {
        assert!(HEADER.chars().count() < MAX_BLOCK_CHARS - LIMIT_CHARS);
    }

    #[test]
    fn a_confirmed_copy_keeps_the_id_and_preserves_local_note_settings() {
        let dir = TestDir::new();
        let mut memory = dir.load(0);
        let copy_id = id(1);
        let text = "회의 정리는\n\t한국어로 쓴다";
        memory.copy_apply(&copy_id, text, None, 10).unwrap();
        assert!(memory.block().text.is_none());
        assert_eq!(
            memory.items()[0],
            Item {
                id: copy_id.clone(),
                text: text.into(),
                enabled: false,
                source: Source::Import {},
                created_at_ms: 10,
                updated_at_ms: 10,
                deleted_at_ms: None,
            }
        );

        memory.update(&copy_id, None, Some(true), 20).unwrap();
        memory
            .copy_apply(&copy_id, "회의 정리는 짧게 쓴다", Some(text), 30)
            .unwrap();
        let local_id = memory
            .add("동네 도서관은 월요일에 쉰다", user(), 40)
            .unwrap();
        memory.update(&local_id, None, Some(false), 50).unwrap();
        memory
            .copy_apply(
                &local_id,
                "동네 도서관은 화요일에 쉰다",
                Some("동네 도서관은 월요일에 쉰다"),
                60,
            )
            .unwrap();
        let reloaded = dir.load(100);
        assert_eq!(reloaded.items(), memory.items());
        let copied = &reloaded.items()[0];
        assert!(copied.enabled);
        assert_eq!((copied.created_at_ms, copied.updated_at_ms), (10, 30));
        let local = &reloaded.items()[1];
        assert!(!local.enabled);
        assert_eq!(local.source, user());
        assert_eq!((local.created_at_ms, local.updated_at_ms), (40, 60));
    }

    #[test]
    fn copy_conflicts_duplicates_and_trash_leave_the_store_unchanged() {
        let dir = TestDir::new();
        let mut memory = dir.load(0);
        let copy_id = id(1);
        let missing = id(2);
        let original = "I live in Seoul";
        memory.copy_apply(&copy_id, original, None, 10).unwrap();
        let trashed = memory.add("지운 기억", user(), 20).unwrap();
        memory.delete(&trashed, 30).unwrap();
        memory.import("- 복사와 관계없는 기억", 40).unwrap();
        let before = memory.view(|_| None);
        let stored = fs::read(dir.file()).unwrap();

        assert_eq!(
            memory.copy_apply(&copy_id, "새 내용", None, 50),
            Err(COPY_CONFLICT.into())
        );
        assert_eq!(
            memory.copy_apply(&copy_id, "새 내용", Some("i live in seoul"), 50),
            Err(COPY_CONFLICT.into())
        );
        assert_eq!(
            memory.copy_apply(&missing, "새 내용", Some(original), 50),
            Err(COPY_CONFLICT.into())
        );
        assert_eq!(
            memory.copy_apply(&missing, "i LIVE in seoul", None, 50),
            Err(DUPLICATE.into())
        );
        assert_eq!(
            memory.copy_apply(&copy_id, "복사와 관계없는 기억", Some(original), 50),
            Err(DUPLICATE.into())
        );
        assert_eq!(
            memory.copy_apply(&trashed, "새 내용", None, 50),
            Err(COPY_TRASHED.into())
        );
        assert_eq!(
            memory.copy_apply(&trashed, "새 내용", Some("지운 기억"), 50),
            Err(COPY_TRASHED.into())
        );
        assert_eq!(memory.view(|_| None), before);
        assert_eq!(fs::read(dir.file()).unwrap(), stored);
    }

    #[test]
    fn copies_validate_text_ids_and_capacity_before_persisting() {
        let dir = TestDir::new();
        let mut memory = dir.load(0);
        let copy_id = id(0);
        assert_eq!(
            memory.copy_apply("m_ABCD", "내용", None, 10),
            Err(BAD_COPY_ID.into())
        );
        for text in [
            "",
            " 주변 공백",
            "줄\r\n바꿈",
            "제어\0문자",
            "비밀번호: hunter2",
        ] {
            assert!(!valid_copy_text(text));
            assert!(memory.copy_apply(&copy_id, text, None, 10).is_err());
            assert!(memory.copy_apply(&copy_id, "내용", Some(text), 10).is_err());
        }
        let wide_text = "🌿".repeat(MAX_TEXT_CHARS);
        assert!(valid_copy_text(&wide_text));
        assert_eq!(
            memory.copy_apply(&copy_id, &format!("{wide_text}🌿"), None, 10),
            Err(TOO_LONG.into())
        );
        assert!(memory.items().is_empty());
        assert!(!dir.file().exists());

        let markdown: String = (0..MAX_ITEMS - 1)
            .map(|n| format!("- 기억 {n}\n"))
            .collect();
        memory.import(&markdown, 20).unwrap();
        memory.copy_apply(&copy_id, &wide_text, None, 30).unwrap();
        assert_eq!(
            memory.copy_apply(&id(1), "새 기억", None, 40),
            Err(TOO_MANY.into())
        );
        memory
            .copy_apply(&copy_id, "바꾼 기억", Some(&wide_text), 50)
            .unwrap();
        assert_eq!(dir.load(60).items(), memory.items());
        assert_eq!(memory.items().len(), MAX_ITEMS);
    }

    #[test]
    fn items_are_added_edited_switched_and_kept_across_a_restart() {
        let dir = TestDir::new();
        let mut memory = dir.load(0);
        assert!(memory.enabled());
        assert_eq!(memory.view(|_| None), MemoryUi::default());
        assert!(!dir.0.join("ai").exists());

        let first = memory
            .add("  커피는 디카페인만 마신다\r\n", user(), 10)
            .unwrap();
        let second = memory
            .add(
                "회사는 판교에 있다",
                Source::Message {
                    conversation_id: "c1".into(),
                    message_id: "msg1".into(),
                },
                20,
            )
            .unwrap();
        assert!(valid_id(&first) && valid_id(&second) && first != second);
        assert_eq!(
            texts(&memory),
            ["회사는 판교에 있다", "커피는 디카페인만 마신다"]
        );

        // A new text is an edit and moves the item to the front.
        memory
            .update(&first, Some("커피는 안 마신다"), None, 30)
            .unwrap();
        assert_eq!(texts(&memory), ["커피는 안 마신다", "회사는 판교에 있다"]);
        // Switching, or saving the same text, is not an edit.
        memory.update(&second, None, Some(false), 40).unwrap();
        memory
            .update(&second, Some("회사는 판교에 있다"), None, 50)
            .unwrap();
        let view = memory.view(|conversation| (conversation == "c1").then(|| "출근".to_owned()));
        assert_eq!(texts(&memory), ["커피는 안 마신다", "회사는 판교에 있다"]);
        assert_eq!(
            (view.items[1].enabled, view.items[1].updated_at_ms),
            (false, 20)
        );
        assert_eq!(
            serde_json::to_value(&view.items[1].source).unwrap(),
            json!({"kind": "message", "conversation_id": "c1", "message_id": "msg1", "title": "출근"})
        );
        assert_eq!(
            serde_json::to_value(&view.items[0].source).unwrap(),
            json!({"kind": "user", "conversation_id": null, "message_id": null, "title": null})
        );
        // A conversation that is gone has a fixed title.
        assert_eq!(
            memory.view(|_| None).items[1].source.title.as_deref(),
            Some(DELETED_CONVERSATION)
        );

        for (result, expected) in [
            (memory.update(&first, None, None, 60), NOTHING_TO_CHANGE),
            (memory.update("m_none", Some("x"), None, 60), NOT_FOUND),
            (memory.update(&first, Some("  "), None, 60), EMPTY),
            (memory.delete("m_none", 60), NOT_FOUND),
            (memory.restore(&first), NOT_FOUND),
        ] {
            assert_eq!(result, Err(expected.to_owned()));
        }
        assert_eq!(
            memory.add(
                "출처가 빈 기억",
                Source::Message {
                    conversation_id: String::new(),
                    message_id: "m".into()
                },
                60
            ),
            Err(BAD_SOURCE.into())
        );

        memory.set_enabled(false).unwrap();
        let stored = dir.stored();
        assert_eq!(stored["version"], 1);
        assert_eq!(stored["enabled"], false);
        assert_eq!(stored["trash"], json!([]));
        assert_eq!(
            stored["items"][1],
            json!({"id": first, "text": "커피는 안 마신다", "enabled": true,
                "source": {"kind": "user"}, "created_at_ms": 10, "updated_at_ms": 30})
        );
        assert_eq!(
            stored["items"][0]["source"],
            json!({"kind": "message", "conversation_id": "c1", "message_id": "msg1"})
        );
        assert_eq!(dir.names(), [FILE_NAME]);

        let again = dir.load(100);
        assert!(!again.enabled());
        assert_eq!(again.items(), memory.items());
        assert_eq!(again.view(|_| None).error, None);
    }

    #[test]
    fn texts_are_bounded_and_duplicates_are_refused() {
        let dir = TestDir::new();
        let mut memory = dir.load(0);
        assert_eq!(memory.add(" \n ", user(), 1), Err(EMPTY.into()));
        assert_eq!(
            memory.add(&"가".repeat(MAX_TEXT_CHARS + 1), user(), 1),
            Err(TOO_LONG.into())
        );
        assert_eq!(memory.add("가\u{0}나", user(), 1), Err(BAD_CHARS.into()));
        assert_eq!(memory.add("가\u{1b}[0m", user(), 1), Err(BAD_CHARS.into()));
        memory.add(&"가".repeat(MAX_TEXT_CHARS), user(), 1).unwrap();
        let id = memory.add("I live in Seoul", user(), 2).unwrap();
        memory.add("둘째 줄이 있는\n기억", user(), 3).unwrap();

        // Same text apart from case and blank edges.
        assert_eq!(
            memory.add("  i LIVE in seoul ", user(), 4),
            Err(DUPLICATE.into())
        );
        let other = memory.add("I live in Busan", user(), 5).unwrap();
        assert_eq!(
            memory.update(&other, Some("i live in SEOUL"), None, 6),
            Err(DUPLICATE.into())
        );
        // An item may be rewritten to its own text in another case.
        memory
            .update(&id, Some("I LIVE IN SEOUL"), None, 7)
            .unwrap();
        assert_eq!(memory.items().len(), 4);

        // The trash is not looked at, but restoring into a duplicate is refused.
        memory.delete(&other, 8).unwrap();
        let replacement = memory.add("I live in Busan", user(), 9).unwrap();
        assert_eq!(memory.restore(&other), Err(DUPLICATE.into()));
        memory.delete(&replacement, 10).unwrap();
        memory.restore(&other).unwrap();
        assert_eq!(memory.trash().len(), 1);
    }

    #[test]
    fn deleted_items_wait_in_the_trash_and_are_restored_or_purged() {
        let dir = TestDir::new();
        let mut memory = dir.load(0);
        let a = memory.add("가 기억", user(), 1).unwrap();
        let b = memory.add("나 기억", user(), 2).unwrap();
        memory.update(&a, None, Some(false), 3).unwrap();
        memory.delete(&a, 100).unwrap();
        memory.delete(&b, 200).unwrap();
        let view = memory.view(|_| None);
        assert!(view.items.is_empty());
        assert_eq!(
            serde_json::to_value(&view.trash).unwrap(),
            json!([{"id": b, "text": "나 기억", "deleted_at_ms": 200},
                {"id": a, "text": "가 기억", "deleted_at_ms": 100}])
        );
        assert_eq!(dir.stored()["trash"][0]["deleted_at_ms"], 100);

        // Restored as it was: switched off, with its old times.
        memory.restore(&a).unwrap();
        let restored = &memory.items()[0];
        assert_eq!(
            (
                restored.id.as_str(),
                restored.enabled,
                restored.updated_at_ms,
                restored.deleted_at_ms
            ),
            (a.as_str(), false, 1, None)
        );
        assert!(dir.stored()["items"][0].get("deleted_at_ms").is_none());

        memory.purge().unwrap();
        assert!(memory.trash().is_empty());
        assert_eq!(memory.restore(&b), Err(NOT_FOUND.into()));
        memory.purge().unwrap();
        assert_eq!(dir.load(300).items(), memory.items());
    }

    #[test]
    fn item_and_trash_limits_hold() {
        let dir = TestDir::new();
        let mut memory = dir.load(0);
        let markdown: String = (0..MAX_ITEMS).map(|n| format!("- 기억 {n}\n")).collect();
        let report = memory.import(&markdown, 1).unwrap();
        assert_eq!((report.imported, report.skipped), (MAX_ITEMS, 0));
        assert_eq!(memory.add("하나 더", user(), 2), Err(TOO_MANY.into()));
        let report = memory.import("- 하나 더\n- 둘 더", 2).unwrap();
        assert_eq!((report.imported, report.skipped), (0, 2));

        // Deleting everything fills the trash.
        let ids: Vec<String> = memory.items().iter().map(|item| item.id.clone()).collect();
        for (index, id) in ids.iter().enumerate() {
            memory.delete(id, 1_000 + index as u64).unwrap();
        }
        assert_eq!((memory.items().len(), memory.trash().len()), (0, MAX_TRASH));
        let extra = memory.add("새 기억", user(), 5_000).unwrap();
        memory.delete(&extra, 5_001).unwrap();
        assert_eq!(memory.trash().len(), MAX_TRASH);
        // The oldest deletion is gone for good.
        assert!(memory.trash().iter().all(|item| item.id != ids[0]));
        assert!(memory.trash().iter().any(|item| item.id == ids[1]));
        assert!(memory.trash().iter().any(|item| item.id == extra));

        // Restoring needs room among the items.
        let markdown: String = (0..MAX_ITEMS).map(|n| format!("- 다시 {n}\n")).collect();
        memory.import(&markdown, 6_000).unwrap();
        assert_eq!(memory.restore(&extra), Err(TOO_MANY.into()));
        let again = dir.load(7_000);
        assert_eq!(
            (again.items().len(), again.trash().len()),
            (MAX_ITEMS, MAX_TRASH)
        );
    }

    #[test]
    fn trash_older_than_thirty_days_is_dropped_at_load() {
        let dir = TestDir::new();
        let mut memory = dir.load(0);
        let old = memory.add("오래 전에 지운 기억", user(), 1).unwrap();
        let recent = memory.add("얼마 전에 지운 기억", user(), 2).unwrap();
        memory.add("남은 기억", user(), 3).unwrap();
        memory.delete(&old, 1_000).unwrap();
        memory.delete(&recent, 2_000).unwrap();

        let kept = dir.load(1_000 + TRASH_KEEP_MS - 1);
        assert_eq!(kept.trash().len(), 2);
        let purged = dir.load(1_000 + TRASH_KEEP_MS);
        assert_eq!(purged.trash().len(), 1);
        assert_eq!(purged.trash()[0].id, recent);
        assert_eq!(purged.items().len(), 1);
        assert_eq!(purged.view(|_| None).error, None);
        // The file no longer holds the expired item.
        let stored = dir.stored();
        assert_eq!(stored["trash"].as_array().unwrap().len(), 1);
        assert_eq!(stored["trash"][0]["id"], recent.as_str());
        assert!(dir.load(2_000 + TRASH_KEEP_MS).trash().is_empty());
    }

    #[test]
    fn each_secret_pattern_is_refused() {
        // Made-up values in the shape of real ones.
        let cases: Vec<(String, Secret)> = [
            ("내 키는 sk-abc123def456ghi789 이다", Secret::Token),
            ("sk-ant-api03-AbCdEfGhIjKl", Secret::Token),
            ("깃허브 ghp_abcdefghij1234", Secret::Token),
            ("github_pat_11ABCDEFG0abcdef", Secret::Token),
            ("슬랙 xoxb-12345-abcdefghij", Secret::Token),
            ("xoxa-2-abcdefgh1234", Secret::Token),
            ("(xoxp-12345-abcdef)", Secret::Token),
            ("AWS 키 AKIAIOSFODNN7EXAMPLE", Secret::Token),
            (
                "-----BEGIN RSA PRIVATE KEY-----\nMIIEow\n-----END RSA PRIVATE KEY-----",
                Secret::PrivateKey,
            ),
            ("-----BEGIN PRIVATE KEY-----", Secret::PrivateKey),
            ("-----BEGIN OPENSSH PRIVATE KEY-----", Secret::PrivateKey),
            ("password: hunter2", Secret::Credential),
            ("Password=hunter2", Secret::Credential),
            ("passwd : abc", Secret::Credential),
            ("와이파이 비밀번호: 1234abcd", Secret::Credential),
            ("금고 암호 = 9876", Secret::Credential),
            ("API_KEY=abcd", Secret::Credential),
            ("api key: abcd", Secret::Credential),
            ("api-key:abcd", Secret::Credential),
            ("apikey = abcd", Secret::Credential),
            ("my token: abcd", Secret::Credential),
            ("client_secret=abcd", Secret::Credential),
            ("비밀번호：전각콜론", Secret::Credential),
            ("https://example.com/cb?token=abc", Secret::Credential),
            ("카드 4111 1111 1111 1111 로 결제", Secret::Card),
            ("4111-1111-1111-1111", Secret::Card),
            ("5500005555555559", Secret::Card),
            ("아멕스 378282246310005", Secret::Card),
            // 13 and 19 digits, and a card after another number.
            ("4222222222222", Secret::Card),
            ("6011000990139424009", Secret::Card),
            ("3 4111111111111111", Secret::Card),
            ("해시 5f4dcc3b5aa765d61d8327deb882cf99", Secret::Opaque),
            ("Zm9vYmFyYmF6cXV4MTIzNDU2Nzg5MGFiY2RlZg==", Secret::Opaque),
            ("Xk9#mP2$vL8@qR5!wN3^zT7&bC4*fH6%", Secret::Opaque),
            (
                "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig",
                Secret::Opaque,
            ),
            (
                "https://docs.example.com/d/1A2b3C4d5E6f7G8h9I0jK1l2M3n4O5p6Q7r8S9t0/edit",
                Secret::Opaque,
            ),
        ]
        .into_iter()
        .map(|(text, kind)| (text.to_owned(), kind))
        .collect();
        let dir = TestDir::new();
        let mut memory = dir.load(0);
        let kept = memory.add("바꿀 기억", user(), 1).unwrap();
        for (text, kind) in &cases {
            assert_eq!(detect_secret(text), Some(*kind), "{text}");
            let refused = memory.add(text, user(), 2).unwrap_err();
            assert!(
                refused.contains("비밀값") && refused.contains(kind.label()),
                "{text}: {refused}"
            );
            // The refusal never repeats the text.
            assert!(!refused.contains(text.as_str()), "{refused}");
            assert!(memory.update(&kept, Some(text), None, 3).is_err(), "{text}");
        }
        assert_eq!(texts(&memory), ["바꿀 기억"]);
        // The line is named when there are several.
        assert_eq!(
            memory.add("집 주소는 서울\n현관 비밀번호: 1234\n끝", user(), 4),
            Err("2번째 줄이 비밀값(비밀번호·키 값)으로 보여 기억에 저장하지 않습니다.".into())
        );
        assert_eq!(
            memory.add("password: hunter2", user(), 4),
            Err("비밀값(비밀번호·키 값)으로 보이는 글은 기억에 저장하지 않습니다.".into())
        );
    }

    #[test]
    fn ordinary_texts_are_not_secrets() {
        for text in [
            "나는 서울에 살고 개발자로 일한다.",
            "답은 항상 한국어로, 짧게 해 주세요.",
            "I prefer concise answers with code examples in Rust.",
            "My favourite skincare brand is SK-II and I ask-for samples.",
            "The tokenizer splits text; a token is not a word.",
            "비밀번호는 석 달마다 바꾼다",
            "암호화: AES를 주로 쓴다",
            "secretary: 김 비서",
            "What is an API key?",
            "password 관리 앱은 따로 쓴다",
            "생일은 1990-05-17, 결혼기념일은 2018년 10월 3일",
            "회의는 매주 월요일 10:30",
            "전화는 010-1234-5678, 사무실은 02-123-4567",
            "우편번호 06236, 사번 20231234",
            "키 175, 몸무게 70, 신발 270",
            "주문 번호 1234567890",
            "https://example.com",
            "https://www.example.co.kr/blog/2024/11/12/how-to-make-kimchi-at-home",
            "문서는 https://docs.example.com/guide/getting-started/installation.html#windows 참고",
            "http://localhost:3000/settings/profile?tab=memory&lang=ko",
            "메일은 gildong.hong@example-company.com 으로",
            "C:\\Users\\gildong\\Documents\\projects\\naru\\README.md",
            "프로젝트 이름은 naru-browser-extension-for-everyone-in-the-team",
            "--------------------------------------------",
            "================================================",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "AKIA 로 시작하는 키는 AWS 것이다",
            "sk-learn 을 자주 쓴다",
            "-----BEGIN CERTIFICATE-----",
            // 16 digits that fail the Luhn check.
            "1234 5678 9012 3456",
        ] {
            assert_eq!(detect_secret(text), None, "{text}");
        }
    }

    #[test]
    fn luhn_accepts_only_valid_numbers() {
        let digits = |text: &str| -> Vec<u8> { text.bytes().map(|byte| byte - b'0').collect() };
        assert!(luhn(&digits("4111111111111111")));
        assert!(luhn(&digits("79927398713")));
        assert!(!luhn(&digits("4111111111111112")));
        assert!(!luhn(&digits("79927398710")));
    }

    #[test]
    fn import_takes_list_lines_only_and_reports_line_numbers() {
        let dir = TestDir::new();
        let mut memory = dir.load(0);
        memory.add("이미 있는 기억", user(), 1).unwrap();
        let markdown = [
            "# 내 기억",               // 1: not a list line
            "- 아침형 인간이다",       // 2
            "* 강아지 이름은 보리",    // 3
            "  - 들여 쓴 줄도 항목",   // 4
            "그냥 문장",               // 5: not a list line
            "- 이미 있는 기억",        // 6: already stored
            "- password: hunter2",     // 7: refused
            "-붙여 쓴 줄",             // 8: not a list line
            "- ",                      // 9: empty
            "-   ",                    // 10: empty
            "- 아침형 인간이다",       // 11: twice in the import
            "* sk-abc123def456ghi789", // 12: refused
            "1. 번호 목록은 아니다",   // 13: not a list line
        ]
        .join("\r\n");
        let report = memory.import(&markdown, 50).unwrap();
        assert_eq!(
            report,
            ImportReport {
                imported: 3,
                skipped: 4,
                refused_lines: vec![7, 12],
            }
        );
        assert_eq!(
            report.problem().as_deref(),
            Some(
                "기억 3개를 가져왔습니다. 4줄은 건너뛰었습니다(이미 있음, 빈 줄, 500자 초과 또는 200개 한도). 비밀값으로 보여 거절한 줄: 7, 12."
            )
        );
        assert_eq!(
            texts(&memory),
            [
                "들여 쓴 줄도 항목",
                "강아지 이름은 보리",
                "아침형 인간이다",
                "이미 있는 기억"
            ]
        );
        let view = memory.view(|_| None);
        assert_eq!(view.import, Some(report));
        assert_eq!(view.items[0].source.kind, "import");
        assert_eq!(
            dir.stored()["items"][1]["source"],
            json!({"kind": "import"})
        );

        // A clean import has nothing to report; a text without a list has.
        let clean = memory.import("- 하나\n- 둘", 60).unwrap();
        assert_eq!((clean.imported, clean.problem()), (2, None));
        let none = memory.import("목록이 아닌 글\n둘째 줄", 70).unwrap();
        assert_eq!(none.problem().as_deref(), Some(NO_LIST_LINES));
        let long = memory
            .import(&format!("- {}", "가".repeat(MAX_TEXT_CHARS + 1)), 80)
            .unwrap();
        assert_eq!((long.imported, long.skipped), (0, 1));
        assert_eq!(memory.items().len(), 6);
        // The report is gone after another memory command.
        memory.set_enabled(true).unwrap();
        assert_eq!(memory.view(|_| None).import, None);
    }

    #[test]
    fn block_holds_enabled_items_most_recent_first() {
        let dir = TestDir::new();
        let mut memory = dir.load(0);
        let empty = Block {
            text: None,
            used_chars: 0,
            omitted: 0,
        };
        assert_eq!(memory.block(), empty);
        let a = memory.add("첫 기억", user(), 1).unwrap();
        let b = memory.add("둘째 기억\n이어지는 줄", user(), 2).unwrap();
        let off = memory.add("꺼 둘 기억", user(), 3).unwrap();
        memory.update(&off, None, Some(false), 4).unwrap();
        memory.update(&a, Some("고친 첫 기억"), None, 5).unwrap();

        let block = memory.block();
        assert_eq!(
            block.text.as_deref(),
            Some(format!("{HEADER}\n- 고친 첫 기억\n- 둘째 기억\n  이어지는 줄").as_str())
        );
        // "- 고친 첫 기억" (9) and "- 둘째 기억\n  이어지는 줄" (16), each
        // with its line break.
        assert_eq!((block.used_chars, block.omitted), (27, 0));
        let view = memory.view(|_| None);
        assert_eq!(
            (view.used_chars, view.limit_chars, view.omitted),
            (27, 4_000, 0)
        );

        // Switched off as a whole: no block, the usage is still shown.
        memory.set_enabled(false).unwrap();
        assert_eq!(
            memory.block(),
            Block {
                text: None,
                used_chars: 27,
                omitted: 0
            }
        );
        memory.set_enabled(true).unwrap();
        memory.update(&a, None, Some(false), 6).unwrap();
        memory.delete(&b, 7).unwrap();
        assert_eq!(memory.block(), empty);
    }

    #[test]
    fn block_stops_at_the_limit_and_counts_what_is_left_out() {
        let dir = TestDir::new();
        let mut memory = dir.load(0);
        // Ten items of 496 characters: 499 with "- " and the line break.
        for n in 0..10u64 {
            let text = format!("{n}{}", "가".repeat(495));
            memory.add(&text, user(), n + 1).unwrap();
        }
        let block = memory.block();
        assert_eq!((block.used_chars, block.omitted), (3_992, 2));
        // The oldest item is short: it fits where a long one did not.
        memory.add("짧은 기억", user(), 0).unwrap();
        let block = memory.block();
        assert_eq!((block.used_chars, block.omitted), (4_000, 2));
        let text = block.text.unwrap();
        assert_eq!(text.chars().count(), HEADER.chars().count() + LIMIT_CHARS);
        assert!(text.chars().count() <= MAX_BLOCK_CHARS);
        // The most recently edited ones are in: 9 down to 2, then the short one.
        let lines: Vec<&str> = text.lines().skip(1).collect();
        assert_eq!(lines.len(), 9);
        assert!(lines[0].starts_with("- 9가") && lines[7].starts_with("- 2가"));
        assert_eq!(lines[8], "- 짧은 기억");

        // Editing an old item brings it in and pushes another one out.
        let oldest = memory.items()[0].id.clone();
        memory
            .update(&oldest, Some("고친 옛 기억"), None, 30)
            .unwrap();
        let block = memory.block();
        assert_eq!((block.used_chars, block.omitted), (3_511, 2));
        let text = block.text.unwrap();
        let lines: Vec<&str> = text.lines().skip(1).collect();
        assert_eq!(lines[0], "- 고친 옛 기억");
        assert!(lines[7].starts_with("- 3가"));
        assert_eq!(memory.view(|_| None).omitted, 2);
    }

    #[test]
    fn corrupt_file_is_preserved_and_the_store_starts_empty() {
        let good = json!({"version": 1, "enabled": true,
            "items": [item_json(&id(1), "기억", None)],
            "trash": [item_json(&id(2), "지운 기억", Some(5))]});
        let dir = TestDir::new();
        dir.write(&good.to_string());
        let loaded = dir.load(10);
        assert_eq!((loaded.items().len(), loaded.trash().len()), (1, 1));
        assert_eq!(loaded.view(|_| None).error, None);

        let with = |edit: &dyn Fn(&mut Value)| {
            let mut value = good.clone();
            edit(&mut value);
            value.to_string()
        };
        let many: Vec<Value> = (0..=MAX_ITEMS)
            .map(|n| item_json(&id(n + 10), &format!("기억 {n}"), None))
            .collect();
        let broken = [
            String::new(),
            "{".to_owned(),
            "[]".to_owned(),
            with(&|v| v["version"] = json!(2)),
            with(&|v| v["extra"] = json!(1)),
            with(&|v| v["items"][0]["extra"] = json!(1)),
            with(&|v| v["items"][0]["id"] = json!("1")),
            with(&|v| v["items"][0]["id"] = json!(id(2))),
            with(&|v| v["items"][0]["text"] = json!(" 기억 ")),
            with(&|v| v["items"][0]["text"] = json!("")),
            with(&|v| v["items"][0]["text"] = json!("가".repeat(MAX_TEXT_CHARS + 1))),
            with(&|v| v["items"][0]["deleted_at_ms"] = json!(3)),
            with(&|v| v["items"][0]["source"] = json!({"kind": "web"})),
            with(&|v| v["items"][0]["source"] = json!({"kind": "user", "message_id": "x"})),
            with(&|v| v["items"][0]["source"] = json!({"kind": "message", "conversation_id": "c"})),
            with(&|v| {
                v["items"][0]["source"] =
                    json!({"kind": "message", "conversation_id": "", "message_id": "m"});
            }),
            with(&|v| {
                let items = v["items"].as_array_mut().unwrap();
                items.push(item_json(&id(3), "기억", None));
            }),
            with(&|v| {
                v["trash"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("deleted_at_ms");
            }),
            with(&|v| v["items"] = json!(many)),
        ];
        for text in &broken {
            let dir = TestDir::new();
            dir.write(text);
            let mut memory = dir.load(10);
            assert!(
                memory.items().is_empty() && memory.trash().is_empty(),
                "{text}"
            );
            assert!(memory.enabled());
            assert_eq!(
                memory.view(|_| None).error.as_deref(),
                Some(CORRUPT),
                "{text}"
            );
            let names = dir.names();
            assert_eq!(names.len(), 1, "{names:?}");
            assert!(names[0].starts_with("memory.json.corrupt-"), "{names:?}");
            assert_eq!(
                fs::read_to_string(dir.0.join("ai").join(&names[0])).unwrap(),
                *text
            );
            // The store works again and the error is gone after a save.
            memory.add("새 기억", user(), 20).unwrap();
            assert_eq!(memory.view(|_| None).error, None);
            assert_eq!(dir.load(30).items().len(), 1);
            assert_eq!(dir.names().len(), 2);
        }
    }

    #[test]
    fn unreadable_file_is_left_alone_and_nothing_is_saved() {
        let dir = TestDir::new();
        // A folder where the file belongs: not something this module wrote.
        fs::create_dir_all(dir.file()).unwrap();
        let mut memory = dir.load(0);
        assert_eq!(memory.view(|_| None).error.as_deref(), Some(UNREADABLE));
        assert_eq!(memory.add("새 기억", user(), 1), Err(UNREADABLE.into()));
        assert_eq!(
            memory.copy_apply(&id(1), "복사한 기억", None, 2),
            Err(UNREADABLE.into())
        );
        assert!(memory.items().is_empty());
        assert!(dir.file().is_dir());
        assert_eq!(dir.names(), [FILE_NAME]);
    }
}
