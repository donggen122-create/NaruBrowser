//! The tools of the user's MCP servers as tools of a session, and
//! `search_tools`, which finds them (docs/CEF_R6_MCP_TOOLS.md).
//!
//! The runtime does not know the MCP client. It sees it through
//! [`McpHost`], which the host implements; everything a server sends (names,
//! descriptions, schemas, results) is untrusted and is cleaned and limited
//! here before a model or a file name gets it.

use super::{
    format_size, prefix_at_boundary, ExecutionMode, Tool, ToolContext, ToolOutput, EMPTY_FAILURE,
    OPERATION_ABORTED,
};
use crate::agent_rt::clock::{short_id, CancelToken};
use crate::agent_rt::permission::MCP_TOOL_PREFIX;
use crate::agent_rt::session::TMP_DIR;
use crate::agent_rt::transcript::ContentPart;
use crate::file_attach::{image_info, MAX_IMAGE_BYTES};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

pub const SEARCH_TOOLS: &str = "search_tools";

/// The longest name a provider takes for a tool.
pub const MAX_NAME_CHARS: usize = 64;
/// What a description may be before it is cut, in characters.
const MAX_DESCRIPTION_CHARS: usize = 2_000;
const MAX_TITLE_CHARS: usize = 200;
/// A tool whose schema is larger is not given to the model.
const MAX_SCHEMA_BYTES: usize = 32 * 1024;
/// The text of one result, in bytes; the rest is cut.
pub const MAX_RESULT_TEXT_BYTES: usize = 2 * 1024 * 1024;
/// What a hit of `search_tools` shows of a description, in characters.
const SEARCH_DESCRIPTION_CHARS: usize = 300;
const MAX_QUERY_CHARS: usize = 500;
const DEFAULT_LIMIT: u64 = 8;
const MAX_LIMIT: u64 = 20;
/// What of the output of a server that did not start the model is told.
const MAX_STDERR_CHARS: usize = 2_000;

pub const CUT_NOTE: &str = "(줄임)";
pub const TRUNCATED_NOTE: &str = "(잘림)";
pub const NO_MATCH: &str = "일치하는 도구가 없습니다.";
pub const AUDIO_OMITTED: &str = "[오디오 항목은 전달하지 않았습니다]";
pub const EMPTY_RESULT: &str = "[빈 결과]";
pub const ARGUMENTS_NOT_AN_OBJECT: &str = "MCP 도구의 인수는 JSON 객체여야 합니다.";

// ---------------------------------------------------------------- the host

/// The tools of the servers the user switched on, as the client has them
/// stored. Nothing is connected to for this.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct McpCatalog {
    /// In the order the servers were added.
    pub servers: Vec<McpServer>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct McpServer {
    pub name: String,
    /// Renewed whenever the settings of the server change; a call names the
    /// epoch it was planned with.
    pub epoch: u64,
    /// In the order the server listed them.
    pub tools: Vec<McpToolInfo>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct McpToolInfo {
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub input_schema: Value,
}

/// One call of a tool.
pub struct McpCall<'a> {
    /// The conversation (session) the call belongs to: the connection to
    /// the server is the conversation's.
    pub conversation_id: &'a str,
    pub server: &'a str,
    /// The epoch of the server in the catalog the run works from.
    pub epoch: u64,
    /// The name of the tool as the server listed it.
    pub tool: &'a str,
    pub arguments: &'a Map<String, Value>,
    /// `None` is the limit of the host (60 seconds).
    pub timeout: Option<Duration>,
    /// The host gives the call up when this is cancelled.
    pub cancel: &'a CancelToken,
}

/// One item of a result as the server sent it. Which fields are set goes
/// with `kind`; nothing is decoded or cut.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpItem {
    /// `text`, `image`, `audio`, `resource_link` or `resource`, or what the
    /// server wrote.
    pub kind: String,
    pub text: Option<String>,
    /// Base64: an image, a sound or the blob of a resource.
    pub data: Option<String>,
    pub mime_type: Option<String>,
    pub uri: Option<String>,
    pub name: Option<String>,
    pub title: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct McpCallResult {
    pub items: Vec<McpItem>,
    pub structured_content: Option<Value>,
    /// The tool says that it failed; the items say why.
    pub is_error: bool,
}

/// Why a call has no result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpCallError {
    /// The server wants an authorization.
    Auth,
    /// The server was not reached or the connection broke. `reason` is a
    /// short text without addresses or secrets.
    Unreachable { reason: String },
    /// The command of a stdio server did not start. `stderr` is the end of
    /// what it wrote.
    Start { reason: String, stderr: String },
    /// The server did not answer within the limit of the call.
    Timeout,
    /// The call was given up.
    Cancelled,
    /// The server was switched off, deleted or changed since the catalog.
    Gone,
    /// The server answered with an error of the protocol.
    Protocol(String),
}

/// The runtime's view of the MCP client.
pub trait McpHost: Send + Sync {
    /// The enabled servers and their stored tools. Does not connect.
    fn catalog(&self) -> McpCatalog;
    /// One call. Blocks the calling thread (within the limit of the call)
    /// and watches `request.cancel`.
    fn call(&self, request: &McpCall<'_>) -> Result<McpCallResult, McpCallError>;
    /// The conversation ended: closes all its connections to servers.
    fn close_conversation(&self, conversation_id: &str);
}

// ---------------------------------------------------------------- names

/// `[A-Za-z0-9_-]` stays, every other character becomes `_`; nothing left
/// is `fallback`.
fn sanitize_part(text: &str, fallback: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        fallback.to_owned()
    } else {
        cleaned
    }
}

/// The name of a tool for the model: `mcp__<server>__<tool>`. A name that
/// is taken gets `_2`, `_3`; one over 64 characters is its first 55
/// characters, `_` and the first 8 hex digits of the SHA-256 of the name as
/// it was before cleaning (docs/CEF_R6_MCP_TOOLS.md, 1.1).
fn assign_name(taken: &mut HashSet<String>, server: &str, tool: &str) -> String {
    let raw = format!("{MCP_TOOL_PREFIX}{server}__{tool}");
    let base = format!(
        "{MCP_TOOL_PREFIX}{}__{}",
        sanitize_part(server, "server"),
        sanitize_part(tool, "tool")
    );
    let mut attempt = 1u32;
    loop {
        let (cleaned, hashed_input) = if attempt == 1 {
            (base.clone(), raw.clone())
        } else {
            (format!("{base}_{attempt}"), format!("{raw}_{attempt}"))
        };
        let name = if cleaned.len() > MAX_NAME_CHARS {
            let digest = Sha256::digest(hashed_input.as_bytes());
            let hash: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
            format!("{}_{hash}", &cleaned[..MAX_NAME_CHARS - 9])
        } else {
            cleaned
        };
        if taken.insert(name.clone()) {
            return name;
        }
        attempt += 1;
    }
}

// ---------------------------------------------------------------- cleaning

fn is_invisible(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

/// Text a server wrote for the model to read: no control characters and no
/// characters that hide or reorder text.
fn clean_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .chars()
        .filter(|c| !is_invisible(*c) && (!c.is_control() || *c == '\n' || *c == '\t'))
        .collect::<String>()
        .trim()
        .to_owned()
}

/// One line: for a title or a value in a sentence.
fn clean_line(text: &str, max_chars: usize) -> String {
    let single = clean_text(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    limit_chars(&single, max_chars)
}

fn limit_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max_chars).collect();
    format!("{kept}{CUT_NOTE}")
}

/// The schema as it goes to the model, or `None` for one too large.
fn clean_schema(schema: &Value) -> Option<Value> {
    let mut schema = match schema {
        Value::Object(fields) => match fields.get("type") {
            Some(Value::String(kind)) if kind == "object" => schema.clone(),
            None => {
                let mut fields = fields.clone();
                fields.insert("type".into(), json!("object"));
                Value::Object(fields)
            }
            Some(_) => json!({"type": "object", "properties": {}}),
        },
        _ => json!({"type": "object", "properties": {}}),
    };
    // Servers escape the underscore in a pattern for a markdown reader.
    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
        for property in properties.values_mut() {
            if let Some(Value::String(pattern)) = property.get_mut("pattern") {
                *pattern = pattern.replace("\\_", "_");
            }
        }
    }
    (schema.to_string().len() <= MAX_SCHEMA_BYTES).then_some(schema)
}

// ---------------------------------------------------------------- the tools

/// One tool of a server as the model gets it.
struct McpEntry {
    name: String,
    server: String,
    epoch: u64,
    /// The name the server gave the tool.
    tool: String,
    /// `server: title`, for the user and for `search_tools`.
    display: String,
    description: String,
    schema: Value,
}

pub struct McpTool {
    entry: Arc<McpEntry>,
    host: Arc<dyn McpHost>,
}

impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.entry.name
    }

    fn description(&self) -> &str {
        &self.entry.description
    }

    fn parameters(&self) -> Value {
        self.entry.schema.clone()
    }

    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Sequential
    }

    fn title(&self, _arguments: &Value) -> Option<String> {
        Some(self.entry.display.clone())
    }

    /// The server checks the arguments.
    fn validates_arguments(&self) -> bool {
        false
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let empty = Map::new();
        let arguments = match arguments {
            Value::Object(fields) => fields,
            Value::Null => &empty,
            _ => return Err(ARGUMENTS_NOT_AN_OBJECT.into()),
        };
        if context.cancel.is_cancelled() {
            return Err(OPERATION_ABORTED.into());
        }
        let request = McpCall {
            conversation_id: context.session_id,
            server: &self.entry.server,
            epoch: self.entry.epoch,
            tool: &self.entry.tool,
            arguments,
            timeout: None,
            cancel: context.cancel,
        };
        match self.host.call(&request) {
            Ok(result) => Ok(convert_result(result, context)),
            Err(error) => failure(&self.entry.server, error),
        }
    }
}

/// The tools of the servers for one run: fixed when the run begins (docs/
/// CEF_R6_MCP_TOOLS.md, 1.2), and the names `search_tools` has loaded.
pub struct McpToolSet {
    host: Arc<dyn McpHost>,
    entries: Vec<Arc<McpEntry>>,
    /// In the order they were loaded.
    loaded: Mutex<Vec<String>>,
}

impl McpToolSet {
    /// The snapshot of the catalog. `stored` are the names the session
    /// loaded before; those the snapshot does not have are dropped. `None`
    /// when no server has a tool the model may be given.
    pub fn new(host: Arc<dyn McpHost>, stored: &[String]) -> Option<Arc<Self>> {
        let catalog = host.catalog();
        let mut taken = HashSet::new();
        let mut entries = Vec::new();
        for server in &catalog.servers {
            for tool in &server.tools {
                // The name is given before anything is left out, so it does
                // not depend on which other tools are too large.
                let name = assign_name(&mut taken, &server.name, &tool.name);
                let Some(schema) = clean_schema(&tool.input_schema) else {
                    continue;
                };
                let label = tool
                    .title
                    .as_deref()
                    .map(|title| clean_line(title, MAX_TITLE_CHARS))
                    .filter(|title| !title.is_empty())
                    .unwrap_or_else(|| clean_line(&tool.name, MAX_TITLE_CHARS));
                let description = tool
                    .description
                    .as_deref()
                    .map(clean_text)
                    .filter(|text| !text.is_empty())
                    .map(|text| limit_chars(&text, MAX_DESCRIPTION_CHARS))
                    .unwrap_or_else(|| {
                        format!(
                            "서버 '{}'의 도구 '{}'",
                            clean_line(&server.name, 64),
                            clean_line(&tool.name, 64)
                        )
                    });
                entries.push(Arc::new(McpEntry {
                    name,
                    server: server.name.clone(),
                    epoch: server.epoch,
                    tool: tool.name.clone(),
                    display: format!("{}: {label}", clean_line(&server.name, 64)),
                    description,
                    schema,
                }));
            }
        }
        if entries.is_empty() {
            return None;
        }
        let mut loaded: Vec<String> = Vec::new();
        for name in stored {
            if entries.iter().any(|entry| &entry.name == name) && !loaded.contains(name) {
                loaded.push(name.clone());
            }
        }
        Some(Arc::new(Self {
            host,
            entries,
            loaded: Mutex::new(loaded),
        }))
    }

    fn loaded_guard(&self) -> MutexGuard<'_, Vec<String>> {
        self.loaded.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The names that are loaded, in the order they were loaded.
    pub fn loaded(&self) -> Vec<String> {
        self.loaded_guard().clone()
    }

    /// Whether a tool is left that `search_tools` could load.
    pub fn has_candidates(&self) -> bool {
        let loaded = self.loaded_guard();
        self.entries
            .iter()
            .any(|entry| !loaded.contains(&entry.name))
    }

    /// The tools of the next model call: `search_tools` while there is
    /// something to find, then the loaded tools.
    pub fn tools(self: &Arc<Self>) -> Vec<Arc<dyn Tool>> {
        let mut tools: Vec<Arc<dyn Tool>> = Vec::new();
        if self.has_candidates() {
            tools.push(Arc::new(SearchTools {
                set: Some(Arc::clone(self)),
                skills: Vec::new(),
            }));
        }
        let loaded = self.loaded();
        for name in loaded {
            if let Some(entry) = self.entries.iter().find(|entry| entry.name == name) {
                tools.push(Arc::new(McpTool {
                    entry: Arc::clone(entry),
                    host: Arc::clone(&self.host),
                }));
            }
        }
        tools
    }
}

// ---------------------------------------------------------------- search

/// The words of a text: lower case, runs of letters and digits.
fn words(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for word in text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        if !found.iter().any(|seen| seen == word) {
            found.push(word.to_owned());
        }
    }
    found
}

/// Two points for a query word in the name or the title, one for it in
/// the description or the names of the properties (for a skill: the
/// description or the keywords).
fn weigh(name: &str, other: &str, query: &[String]) -> u32 {
    query
        .iter()
        .map(|word| {
            u32::from(name.contains(word.as_str())) * 2 + u32::from(other.contains(word.as_str()))
        })
        .sum()
}

fn score(entry: &McpEntry, query: &[String]) -> u32 {
    let name = format!("{} {}", entry.name, entry.display).to_lowercase();
    let mut other = entry.description.to_lowercase();
    if let Some(Value::Object(properties)) = entry.schema.get("properties") {
        for key in properties.keys() {
            other.push(' ');
            other.push_str(&key.to_lowercase());
        }
    }
    weigh(&name, &other, query)
}

/// A skill `search_tools` can find: what the model is told of it is
/// already cleaned (see `skills::search_entries`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub keywords: Vec<String>,
    /// The absolute path of its `SKILL.md`.
    pub path: String,
}

fn skill_score(skill: &SkillEntry, query: &[String]) -> u32 {
    let other = format!("{} {}", skill.description, skill.keywords.join(" ")).to_lowercase();
    weigh(&skill.name.to_lowercase(), &other, query)
}

/// What a result with skills in it says about them.
pub const READ_SKILL_FIRST: &str =
    "Read a skill's SKILL.md with `read_file` before you use it, and follow it.";

/// `search_tools` is there when a server has a tool to find or a skill
/// loads (docs/CEF_R12_TOOLS.md, 1).
pub fn search_tool(set: Option<&Arc<McpToolSet>>, skills: &[SkillEntry]) -> Option<Arc<dyn Tool>> {
    let tools_left = set.is_some_and(|set| set.has_candidates());
    (tools_left || !skills.is_empty()).then(|| {
        Arc::new(SearchTools {
            set: set.cloned(),
            skills: skills.to_vec(),
        }) as Arc<dyn Tool>
    })
}

struct SearchTools {
    set: Option<Arc<McpToolSet>>,
    skills: Vec<SkillEntry>,
}

impl Tool for SearchTools {
    fn name(&self) -> &str {
        SEARCH_TOOLS
    }

    fn description(&self) -> &str {
        "Find tools of external servers the user has connected and prepared skills, by name or by \
         what they do. Every tool found is available to you from your next call on. A skill \
         found is a SKILL.md file: read it with `read_file` and follow it. Searching neither \
         runs a tool nor grants any permission to use it."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string", "minLength": 1, "maxLength": MAX_QUERY_CHARS,
                    "description": "Words of the name of the tool or skill or of what it does."
                },
                "limit": {
                    "type": "integer", "minimum": 1, "maximum": MAX_LIMIT,
                    "description": "The most tools and skills to return; 8 when left out."
                }
            },
            "required": ["query"],
            "additionalProperties": false
        })
    }

    fn execute(&self, arguments: &Value, _context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let query = arguments["query"].as_str().unwrap_or_default().trim();
        if query.is_empty() || query.chars().count() > MAX_QUERY_CHARS {
            return Err(format!(
                "query must be 1 to {MAX_QUERY_CHARS} characters of text."
            ));
        }
        let limit = match arguments.get("limit") {
            None | Some(Value::Null) => DEFAULT_LIMIT,
            Some(value) => match value.as_u64() {
                Some(limit) if (1..=MAX_LIMIT).contains(&limit) => limit,
                _ => {
                    return Err(format!(
                        "limit must be a whole number from 1 to {MAX_LIMIT}."
                    ))
                }
            },
        } as usize;
        let query_words = words(query);
        let mut guard = self.set.as_ref().map(|set| set.loaded_guard());
        // (score, 0 for a tool and 1 for a skill, index): a tool comes
        // first among equal scores, and the order of the catalog stays.
        let mut ranked: Vec<(u32, u8, usize)> = Vec::new();
        if let (Some(set), Some(loaded)) = (&self.set, guard.as_ref()) {
            for (index, entry) in set.entries.iter().enumerate() {
                if !loaded.contains(&entry.name) {
                    let score = score(entry, &query_words);
                    if score > 0 {
                        ranked.push((score, 0, index));
                    }
                }
            }
        }
        for (index, skill) in self.skills.iter().enumerate() {
            let score = skill_score(skill, &query_words);
            if score > 0 {
                ranked.push((score, 1, index));
            }
        }
        ranked.sort_by_key(|&(score, kind, index)| (std::cmp::Reverse(score), kind, index));
        ranked.truncate(limit);
        if ranked.is_empty() {
            return Ok(ToolOutput::text(NO_MATCH));
        }
        let mut found = Vec::new();
        let mut skill_lines = Vec::new();
        let mut skill_names = Vec::new();
        for &(_, kind, index) in &ranked {
            if kind == 0 {
                if let (Some(set), Some(loaded)) = (&self.set, guard.as_mut()) {
                    let entry = &set.entries[index];
                    loaded.push(entry.name.clone());
                    found.push(json!({
                        "name": entry.name,
                        "server": entry.server,
                        "title": entry.display,
                        "description": limit_chars(&entry.description, SEARCH_DESCRIPTION_CHARS),
                    }));
                }
            } else {
                let skill = &self.skills[index];
                skill_lines.push(format!(
                    "skill {}: {} (path: {})",
                    skill.name, skill.description, skill.path
                ));
                skill_names.push(skill.name.clone());
            }
        }
        let mut parts = Vec::new();
        if !found.is_empty() {
            parts.push(serde_json::to_string_pretty(&found).unwrap_or_default());
        }
        if !skill_lines.is_empty() {
            parts.push(format!("{}\n{READ_SKILL_FIRST}", skill_lines.join("\n")));
        }
        let loaded = guard.as_ref().map(|loaded| loaded.to_vec());
        let mut details = json!({"loaded": loaded.unwrap_or_default()});
        if !skill_names.is_empty() {
            details["skills"] = json!(skill_names);
        }
        Ok(ToolOutput::text(parts.join("\n\n")).with_details(details))
    }
}

// ---------------------------------------------------------------- failures

/// What a call that has no result tells the model (docs/CEF_R6_MCP_TOOLS.md,
/// 1.4). `Err` is a call that was given up.
fn failure(server: &str, error: McpCallError) -> Result<ToolOutput, String> {
    let open_settings =
        |reason: &str| json!({"open_settings": true, "server": server, "reason": reason});
    Ok(match error {
        McpCallError::Cancelled => return Err(OPERATION_ABORTED.into()),
        McpCallError::Auth => ToolOutput::error(format!(
            "MCP 서버 '{server}'이 인증을 요구합니다. 사용자가 설정의 MCP에서 이 서버를 연결해야 \
             합니다. 같은 호출을 되풀이하지 마세요."
        ))
        .with_details(open_settings("auth")),
        McpCallError::Unreachable { reason } => ToolOutput::error(format!(
            "MCP 서버 '{server}'에 닿지 못했습니다({}). 서버가 꺼져 있을 수 있습니다.",
            clean_line(&reason, 300)
        ))
        .with_details(open_settings("unreachable")),
        McpCallError::Start { reason, stderr } => {
            let mut text = format!(
                "MCP 서버 '{server}'에 닿지 못했습니다({}). 서버가 꺼져 있을 수 있습니다.",
                clean_line(&reason, 300)
            );
            let tail = limit_tail(&clean_text(&stderr), MAX_STDERR_CHARS);
            if !tail.is_empty() {
                text.push_str("\n서버가 마지막으로 쓴 글:\n");
                text.push_str(&tail);
            }
            ToolOutput::error(text).with_details(open_settings("start"))
        }
        McpCallError::Timeout => ToolOutput::error(
            "서버가 60초 안에 답하지 않았습니다. 서버에서 이미 실행됐을 수 있으니 같은 쓰기 호출을 \
             되풀이하기 전에 상태를 확인하세요.",
        ),
        McpCallError::Gone => ToolOutput::error(format!(
            "MCP 서버 '{server}'의 설정이 바뀌어 이 실행에서는 쓸 수 없습니다."
        )),
        McpCallError::Protocol(text) => ToolOutput::error(cap_text(&text).0),
    })
}

/// The last `max_chars` characters.
fn limit_tail(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    text.chars().skip(count - max_chars).collect()
}

/// The text cut to the size one result may have. `true` when it was cut.
fn cap_text(text: &str) -> (String, bool) {
    if text.len() <= MAX_RESULT_TEXT_BYTES {
        return (text.to_owned(), false);
    }
    (
        format!(
            "{}\n{TRUNCATED_NOTE}",
            prefix_at_boundary(text, MAX_RESULT_TEXT_BYTES)
        ),
        true,
    )
}

// ---------------------------------------------------------------- results

/// What the parts of one result are collected into.
struct Parts<'a> {
    context: &'a ToolContext<'a>,
    call: String,
    parts: Vec<ContentPart>,
    text_bytes: usize,
    images: usize,
    cut: bool,
}

impl Parts<'_> {
    fn text(&mut self, text: &str) {
        if self.cut {
            return;
        }
        let room = MAX_RESULT_TEXT_BYTES - self.text_bytes;
        if text.len() > room {
            let kept = prefix_at_boundary(text, room);
            self.parts
                .push(ContentPart::text(format!("{kept}\n{TRUNCATED_NOTE}")));
            self.text_bytes = MAX_RESULT_TEXT_BYTES;
            self.cut = true;
        } else {
            self.text_bytes += text.len();
            self.parts.push(ContentPart::text(text));
        }
    }

    /// An image goes to a file in `tmp` of the session; the part names it.
    fn image(&mut self, data: &str) {
        match self.save_image(data) {
            Ok(part) => self.parts.push(part),
            Err(reason) => self.text(&format!("[이미지 생략: {reason}]")),
        }
    }

    fn save_image(&mut self, data: &str) -> Result<ContentPart, String> {
        let limit = MAX_IMAGE_BYTES;
        let packed: String = data.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        if packed.len() > limit / 3 * 4 + 8 {
            return Err(format!("{}를 넘습니다", format_size(limit as u64)));
        }
        let bytes = STANDARD
            .decode(packed.as_bytes())
            .map_err(|_| "base64로 읽을 수 없습니다".to_owned())?;
        if bytes.len() > limit {
            return Err(format!("{}를 넘습니다", format_size(limit as u64)));
        }
        let Some((format, ..)) = image_info(&bytes) else {
            return Err("png, jpeg, gif, webp 형식이 아닙니다".into());
        };
        let extension = match format.mime() {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/gif" => "gif",
            _ => "webp",
        };
        self.images += 1;
        let relative = format!("{TMP_DIR}/mcp-{}-{}.{extension}", self.call, self.images);
        let session_dir = self.context.session_dir;
        fs::create_dir_all(session_dir.join(TMP_DIR))
            .and_then(|()| fs::write(session_dir.join(&relative), &bytes))
            .map_err(|_| "파일로 저장하지 못했습니다".to_owned())?;
        Ok(ContentPart::Image {
            path: relative,
            mime_type: format.mime().to_owned(),
        })
    }
}

/// The bytes a base64 text stands for, without decoding it.
fn decoded_len(data: &str) -> usize {
    let packed = data.chars().filter(|c| !c.is_ascii_whitespace()).count();
    let padding = data.chars().rev().take_while(|c| *c == '=').count();
    (packed / 4 * 3).saturating_sub(padding.min(2))
}

/// A result of the server as the content of a tool result (docs/
/// CEF_R6_MCP_TOOLS.md, 1.7).
fn convert_result(result: McpCallResult, context: &ToolContext<'_>) -> ToolOutput {
    let mut parts = Parts {
        context,
        call: short_id(context.ids),
        parts: Vec::new(),
        text_bytes: 0,
        images: 0,
        cut: false,
    };
    for item in &result.items {
        if parts.cut {
            break;
        }
        let shown = |value: &Option<String>| {
            value
                .as_deref()
                .map(|text| clean_line(text, 300))
                .filter(|text| !text.is_empty())
        };
        match item.kind.as_str() {
            "text" => {
                if let Some(text) = &item.text {
                    parts.text(text);
                }
            }
            "image" => match &item.data {
                Some(data) => parts.image(data),
                None => parts.text("[이미지 생략: 데이터가 없습니다]"),
            },
            "audio" => parts.text(AUDIO_OMITTED),
            "resource_link" => {
                let uri = shown(&item.uri).unwrap_or_default();
                let name = shown(&item.name)
                    .or_else(|| shown(&item.title))
                    .unwrap_or_else(|| uri.clone());
                parts.text(&format!("{name}: {uri}"));
            }
            "resource" => {
                let mime = shown(&item.mime_type).unwrap_or_default();
                match (&item.text, &item.data) {
                    (Some(text), _) => parts.text(text),
                    (None, Some(data)) if mime.starts_with("image/") => parts.image(data),
                    (None, Some(data)) => parts.text(&format!(
                        "[바이너리 리소스 생략: 주소 {}, 형식 {}, {}바이트]",
                        shown(&item.uri).unwrap_or_default(),
                        if mime.is_empty() {
                            "알 수 없음"
                        } else {
                            &mime
                        },
                        decoded_len(data)
                    )),
                    (None, None) => parts.text(&format!(
                        "[빈 리소스: {}]",
                        shown(&item.uri).unwrap_or_default()
                    )),
                }
            }
            other => parts.text(&format!("[알 수 없는 항목 {}]", clean_line(other, 64))),
        }
    }
    // `structuredContent` stands in for content that is not there.
    if parts.parts.is_empty() {
        if let Some(structured) = &result.structured_content {
            let text = serde_json::to_string_pretty(structured).unwrap_or_default();
            parts.text(&text);
        }
    }
    let mut content = parts.parts;
    if content.is_empty() {
        content.push(ContentPart::text(if result.is_error {
            EMPTY_FAILURE
        } else {
            EMPTY_RESULT
        }));
    }
    ToolOutput {
        content,
        details: Value::Null,
        // What the server says stays as it is, so the model reads it.
        is_error: result.is_error,
        terminate: false,
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::collections::HashMap;

    /// `(conversation, server, epoch, tool, arguments)`.
    pub(crate) type RecordedCall = (String, String, u64, String, Value);

    /// A host that answers from a table and remembers what it was asked.
    #[derive(Default)]
    pub(crate) struct FakeMcp {
        pub catalog: Mutex<McpCatalog>,
        /// The answer to a call, by the name of the tool; a tool without
        /// one answers with an empty result.
        pub answers: Mutex<HashMap<String, Result<McpCallResult, McpCallError>>>,
        /// `(conversation, server, epoch, tool, arguments)` of every call.
        pub calls: Mutex<Vec<RecordedCall>>,
        pub closed: Mutex<Vec<String>>,
        /// A call waits until it is cancelled.
        pub hold: std::sync::atomic::AtomicBool,
        pub catalog_reads: std::sync::atomic::AtomicUsize,
    }

    impl FakeMcp {
        pub(crate) fn with(servers: Vec<McpServer>) -> Arc<Self> {
            let host = Self::default();
            host.catalog.lock().unwrap().servers = servers;
            Arc::new(host)
        }

        pub(crate) fn answer(&self, tool: &str, answer: Result<McpCallResult, McpCallError>) {
            self.answers.lock().unwrap().insert(tool.to_owned(), answer);
        }
    }

    impl McpHost for FakeMcp {
        fn catalog(&self) -> McpCatalog {
            self.catalog_reads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.catalog.lock().unwrap().clone()
        }

        fn call(&self, request: &McpCall<'_>) -> Result<McpCallResult, McpCallError> {
            self.calls.lock().unwrap().push((
                request.conversation_id.to_owned(),
                request.server.to_owned(),
                request.epoch,
                request.tool.to_owned(),
                Value::Object(request.arguments.clone()),
            ));
            if self.hold.load(std::sync::atomic::Ordering::SeqCst) {
                let started = std::time::Instant::now();
                while !request.cancel.is_cancelled() && started.elapsed() < Duration::from_secs(10)
                {
                    std::thread::sleep(Duration::from_millis(2));
                }
                return Err(McpCallError::Cancelled);
            }
            self.answers
                .lock()
                .unwrap()
                .get(request.tool)
                .cloned()
                .unwrap_or_else(|| Ok(McpCallResult::default()))
        }

        fn close_conversation(&self, conversation_id: &str) {
            self.closed.lock().unwrap().push(conversation_id.to_owned());
        }
    }

    pub(crate) fn tool(name: &str, description: &str, schema: Value) -> McpToolInfo {
        McpToolInfo {
            name: name.into(),
            title: None,
            description: Some(description.into()),
            input_schema: schema,
        }
    }

    pub(crate) fn server(name: &str, epoch: u64, tools: Vec<McpToolInfo>) -> McpServer {
        McpServer {
            name: name.into(),
            epoch,
            tools,
        }
    }

    pub(crate) fn text_item(text: &str) -> McpItem {
        McpItem {
            kind: "text".into(),
            text: Some(text.into()),
            ..McpItem::default()
        }
    }

    pub(crate) fn ok(items: Vec<McpItem>) -> Result<McpCallResult, McpCallError> {
        Ok(McpCallResult {
            items,
            ..McpCallResult::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::fake::*;
    use super::*;
    use crate::agent_rt::tools::testing::Bench;
    use crate::agent_rt::tools::BatchBudget;
    use std::sync::atomic::Ordering;

    const PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x03, 0x08, 0x06, 0x00, 0x00, 0x00,
    ];

    fn object() -> Value {
        json!({"type": "object", "properties": {"text": {"type": "string"}}})
    }

    fn set_of(host: &Arc<FakeMcp>, stored: &[&str]) -> Arc<McpToolSet> {
        let stored: Vec<String> = stored.iter().map(|name| (*name).to_owned()).collect();
        McpToolSet::new(Arc::clone(host) as Arc<dyn McpHost>, &stored).unwrap()
    }

    fn names(tools: &[Arc<dyn Tool>]) -> Vec<String> {
        tools.iter().map(|tool| tool.name().to_owned()).collect()
    }

    /// A one-tool server `docs` whose tool is loaded, and the tool.
    fn loaded_tool(host: &Arc<FakeMcp>, tool: &str) -> Arc<dyn Tool> {
        let name = format!("mcp__docs__{tool}");
        let set = set_of(host, &[&name]);
        set.tools().into_iter().find(|t| t.name() == name).unwrap()
    }

    fn docs(tool_names: &[&str]) -> Arc<FakeMcp> {
        FakeMcp::with(vec![server(
            "docs",
            7,
            tool_names
                .iter()
                .map(|name| tool(name, "a tool", object()))
                .collect(),
        )])
    }

    fn run(tool: &Arc<dyn Tool>, arguments: Value, bench: &Bench) -> ToolOutput {
        tool.execute(&arguments, &bench.context())
            .unwrap_or_else(ToolOutput::error)
    }

    fn text(output: &ToolOutput) -> String {
        crate::agent_rt::transcript::joined_text(&output.content)
    }

    #[test]
    fn names_follow_the_rule() {
        let mut taken = HashSet::new();
        assert_eq!(
            assign_name(&mut taken, "docs", "search"),
            "mcp__docs__search"
        );
        // Characters outside the set become `_`, nothing left is `tool`.
        assert_eq!(
            assign_name(&mut taken, "docs", "읽기 도구.v2"),
            format!("mcp__docs__{}v2", "_".repeat(6))
        );
        assert_eq!(assign_name(&mut taken, "docs", "한글"), "mcp__docs____");
        assert_eq!(assign_name(&mut taken, "docs", ""), "mcp__docs__tool");
        // A name that is taken gets a number.
        assert_eq!(
            assign_name(&mut taken, "docs", "search"),
            "mcp__docs__search_2"
        );
        assert_eq!(
            assign_name(&mut taken, "docs", "search"),
            "mcp__docs__search_3"
        );
        // "a b" and "a.b" both become "a_b".
        assert_eq!(assign_name(&mut taken, "s", "a b"), "mcp__s__a_b");
        assert_eq!(assign_name(&mut taken, "s", "a.b"), "mcp__s__a_b_2");
    }

    #[test]
    fn a_name_over_64_characters_ends_in_the_hash_of_the_original() {
        let mut taken = HashSet::new();
        let long = "x".repeat(70);
        let name = assign_name(&mut taken, "docs", &long);
        assert_eq!(name.len(), 64);
        assert!(name.starts_with("mcp__docs__xxx"));
        let raw = format!("mcp__docs__{long}");
        let digest = Sha256::digest(raw.as_bytes());
        let hash: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
        assert_eq!(&name[55..], format!("_{hash}"));
        // The same tool listed twice gets two names, both of 64 characters.
        let again = assign_name(&mut taken, "docs", &long);
        assert_ne!(again, name);
        assert_eq!(again.len(), 64);
        // Two long names that differ after the 55th character differ.
        let other = assign_name(&mut taken, "docs", &format!("{}y", "x".repeat(69)));
        assert_eq!(other.len(), 64);
        assert!(!taken.is_empty() && taken.len() == 3);
    }

    #[test]
    fn descriptions_and_schemas_are_cleaned_and_limited() {
        let long = "가".repeat(2_500);
        let host = FakeMcp::with(vec![server(
            "docs",
            1,
            vec![
                McpToolInfo {
                    name: "a".into(),
                    title: Some("Line one\nline\u{202E} two".into()),
                    description: Some(format!("hello\u{0}\u{200B} world\r\n{long}")),
                    input_schema: json!({"type": "object", "properties": {
                        "p": {"type": "string", "pattern": "^a\\_b$"}}}),
                },
                McpToolInfo {
                    name: "b".into(),
                    title: None,
                    description: None,
                    input_schema: json!("not a schema"),
                },
                McpToolInfo {
                    name: "c".into(),
                    title: None,
                    description: Some(String::new()),
                    input_schema: json!({"properties": {"q": {"type": "string"}}}),
                },
                McpToolInfo {
                    name: "huge".into(),
                    title: None,
                    description: Some("too large".into()),
                    input_schema: json!({"type": "object", "properties": {
                        "p": {"type": "string", "description": "x".repeat(40_000)}}}),
                },
            ],
        )]);
        let all: Vec<String> = ["a", "b", "c", "huge"]
            .iter()
            .map(|t| format!("mcp__docs__{t}"))
            .collect();
        let set = McpToolSet::new(host, &all).unwrap();
        let tools = set.tools();
        // `huge` is left out; nothing is left to find, so no `search_tools`.
        assert_eq!(
            names(&tools),
            ["mcp__docs__a", "mcp__docs__b", "mcp__docs__c"]
        );
        let a = &tools[0];
        assert_eq!(a.title(&Value::Null).unwrap(), "docs: Line one line two");
        let description = a.description();
        assert!(description.starts_with("hello world\n가"));
        assert!(description.ends_with(CUT_NOTE));
        assert_eq!(
            description.chars().count(),
            2_000 + CUT_NOTE.chars().count()
        );
        assert_eq!(a.parameters()["properties"]["p"]["pattern"], "^a_b$");
        // No description: ours. No object schema: an empty one.
        assert_eq!(tools[1].description(), "서버 'docs'의 도구 'b'");
        assert_eq!(
            tools[1].parameters(),
            json!({"type": "object", "properties": {}})
        );
        assert_eq!(tools[2].description(), "서버 'docs'의 도구 'c'");
        assert_eq!(tools[2].parameters()["type"], "object");
        assert_eq!(tools[2].parameters()["properties"]["q"]["type"], "string");
        assert_eq!(tools[1].title(&Value::Null).unwrap(), "docs: b");
        assert_eq!(a.execution_mode(), ExecutionMode::Sequential);
        assert!(!a.validates_arguments());
    }

    #[test]
    fn the_set_is_none_without_tools_and_drops_names_the_snapshot_lacks() {
        let empty = FakeMcp::with(vec![server("docs", 1, vec![])]);
        assert!(McpToolSet::new(empty as Arc<dyn McpHost>, &[]).is_none());
        let host = docs(&["a", "b"]);
        let set = set_of(&host, &["mcp__docs__b", "mcp__gone__x", "mcp__docs__b"]);
        assert_eq!(set.loaded(), ["mcp__docs__b"]);
        assert_eq!(names(&set.tools()), ["search_tools", "mcp__docs__b"]);
    }

    #[test]
    fn search_ranks_by_score_limits_and_loads() {
        let host = FakeMcp::with(vec![
            server(
                "mail",
                1,
                vec![
                    tool("send", "Send a message to a person", object()),
                    tool("search_mail", "Find messages", object()),
                ],
            ),
            server(
                "docs",
                2,
                vec![
                    tool("find", "Search documents and mail attachments", object()),
                    tool("create", "Create a page", object()),
                ],
            ),
        ]);
        let set = set_of(&host, &[]);
        let bench = Bench::new();
        let search = set.tools().remove(0);
        assert_eq!(search.name(), "search_tools");
        // `mail` is in the name of two tools (2) and in a description (1).
        let found = run(&search, json!({"query": "MAIL"}), &bench);
        assert!(!found.is_error);
        let hits: Vec<Value> = serde_json::from_str(&text(&found)).unwrap();
        let hit_names: Vec<&str> = hits.iter().map(|h| h["name"].as_str().unwrap()).collect();
        assert_eq!(
            hit_names,
            [
                "mcp__mail__send",
                "mcp__mail__search_mail",
                "mcp__docs__find"
            ]
        );
        assert_eq!(hits[0]["server"], "mail");
        assert_eq!(hits[0]["title"], "mail: send");
        assert_eq!(hits[0]["description"], "Send a message to a person");
        assert_eq!(set.loaded().len(), 3);
        // Loaded tools are not found again; `create` is the one left.
        let again = run(&search, json!({"query": "mail"}), &bench);
        assert_eq!(text(&again), NO_MATCH);
        assert!(!again.is_error);
        assert_eq!(
            names(&set.tools()),
            [
                "search_tools",
                "mcp__mail__send",
                "mcp__mail__search_mail",
                "mcp__docs__find"
            ]
        );
        let last = run(&search, json!({"query": "page create", "limit": 1}), &bench);
        let hits: Vec<Value> = serde_json::from_str(&text(&last)).unwrap();
        assert_eq!(hits.len(), 1);
        // Nothing is left to find: the tool goes away.
        assert!(!set.has_candidates());
        assert!(!names(&set.tools()).contains(&"search_tools".to_owned()));
    }

    fn skill(name: &str, description: &str, keywords: &[&str]) -> SkillEntry {
        SkillEntry {
            name: name.into(),
            description: description.into(),
            keywords: keywords.iter().map(|k| (*k).to_owned()).collect(),
            path: format!("C:\\skills\\{name}\\SKILL.md"),
        }
    }

    #[test]
    fn search_tool_is_there_for_a_tool_to_find_or_a_skill_to_find() {
        let host = docs(&["a"]);
        let set = set_of(&host, &[]);
        let some_skill = [skill("s", "d", &[])];
        assert!(search_tool(None, &[]).is_none());
        assert!(search_tool(None, &some_skill).is_some());
        assert!(search_tool(Some(&set), &[]).is_some());
        // Everything loaded: nothing of the servers is left to find, a skill
        // keeps the tool.
        let loaded = set_of(&host, &["mcp__docs__a"]);
        assert!(search_tool(Some(&loaded), &[]).is_none());
        assert!(search_tool(Some(&loaded), &some_skill).is_some());
    }

    #[test]
    fn search_ranks_skills_and_tools_together_and_a_tool_goes_first_on_a_tie() {
        let host = FakeMcp::with(vec![server(
            "mail",
            1,
            vec![
                tool("send", "Send a message", object()),
                tool("draft", "Write a report draft", object()),
            ],
        )]);
        let set = set_of(&host, &[]);
        let skills = [
            // `report` in the name: 2 points.
            skill("report-writer", "Weekly summaries", &[]),
            // `report` in the description: 1 point, as the draft tool has.
            skill("summary", "Make a report", &[]),
            // `report` only in a keyword: 1 point.
            skill("kpi", "Numbers", &["report", "metrics"]),
            skill("unrelated", "Nothing", &["x"]),
        ];
        let search = search_tool(Some(&set), &skills).unwrap();
        let bench = Bench::new();
        let found = run(&search, json!({"query": "REPORT"}), &bench);
        assert!(!found.is_error);
        let body = text(&found);
        let (tools_part, skills_part) = body.split_once("\n\n").unwrap();
        let hits: Vec<Value> = serde_json::from_str(tools_part).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["name"], "mcp__mail__draft");
        assert_eq!(
            skills_part,
            format!(
                "skill report-writer: Weekly summaries (path: C:\\skills\\report-writer\\SKILL.md)\n\
                 skill summary: Make a report (path: C:\\skills\\summary\\SKILL.md)\n\
                 skill kpi: Numbers (path: C:\\skills\\kpi\\SKILL.md)\n{READ_SKILL_FIRST}"
            )
        );
        // Only the tool was loaded; a skill is not.
        assert_eq!(set.loaded(), ["mcp__mail__draft"]);
        assert_eq!(
            found.details["skills"],
            json!(["report-writer", "summary", "kpi"])
        );
        // The same limit counts both: the best two are the name hit (2) and
        // the tool, which wins the tie with the description hit.
        let fresh = set_of(&host, &[]);
        let search = search_tool(Some(&fresh), &skills).unwrap();
        let two = run(&search, json!({"query": "report", "limit": 2}), &bench);
        let body = text(&two);
        assert!(body.contains("mcp__mail__draft"));
        assert!(body.contains("report-writer"));
        assert!(!body.contains("skill summary") && !body.contains("skill kpi"));
        // A loaded tool is not found again, a skill is found every time.
        let again = run(&search, json!({"query": "report", "limit": 1}), &bench);
        assert!(text(&again).starts_with("skill report-writer:"));
        assert_eq!(text(&again).matches("skill ").count(), 1);
    }

    #[test]
    fn a_skill_alone_is_found_without_any_server() {
        let skills = [skill("deploy-notes", "How to deploy", &["release"])];
        let search = search_tool(None, &skills).unwrap();
        let bench = Bench::new();
        let found = run(&search, json!({"query": "release"}), &bench);
        assert_eq!(
            text(&found),
            format!(
                "skill deploy-notes: How to deploy (path: C:\\skills\\deploy-notes\\SKILL.md)\n\
                 {READ_SKILL_FIRST}"
            )
        );
        assert_eq!(found.details["loaded"], json!([]));
        assert_eq!(
            text(&run(&search, json!({"query": "zzz"}), &bench)),
            NO_MATCH
        );
    }

    #[test]
    fn search_limits_the_hits_and_checks_its_arguments() {
        let host = docs(&["a1", "a2", "a3", "a4"]);
        let set = set_of(&host, &[]);
        let bench = Bench::new();
        let search = set.tools().remove(0);
        // Equal scores keep the order of the catalog.
        let two = run(&search, json!({"query": "docs", "limit": 2}), &bench);
        let hits: Vec<Value> = serde_json::from_str(&text(&two)).unwrap();
        assert_eq!(hits[0]["name"], "mcp__docs__a1");
        assert_eq!(hits[1]["name"], "mcp__docs__a2");
        assert_eq!(hits.len(), 2);
        for bad in [
            json!({"query": "  "}),
            json!({"query": "x".repeat(501)}),
            json!({"query": "docs", "limit": 0}),
            json!({"query": "docs", "limit": 21}),
            json!({"query": "docs", "limit": "3"}),
        ] {
            assert!(run(&search, bad, &bench).is_error);
        }
        // A bad call loaded nothing.
        assert_eq!(set.loaded().len(), 2);
        // The words of the search are letters and digits: punctuation
        // alone matches nothing.
        assert_eq!(
            text(&run(&search, json!({"query": "!!!"}), &bench)),
            NO_MATCH
        );
    }

    #[test]
    fn a_call_goes_to_the_host_by_the_original_name() {
        let host = FakeMcp::with(vec![server(
            "docs",
            7,
            vec![tool("read page.md", "reads", object())],
        )]);
        host.answer("read page.md", ok(vec![text_item("page text")]));
        let name = "mcp__docs__read_page_md";
        let set = set_of(&host, &[name]);
        let tool = set.tools().into_iter().find(|t| t.name() == name).unwrap();
        let bench = Bench::new();
        let output = run(&tool, json!({"text": "x"}), &bench);
        assert_eq!(text(&output), "page text");
        assert!(!output.is_error);
        assert_eq!(
            host.calls.lock().unwrap().clone(),
            [(
                "s".to_owned(),
                "docs".to_owned(),
                7,
                "read page.md".to_owned(),
                json!({"text": "x"})
            )]
        );
        // No arguments is no arguments; anything but an object is refused
        // before the host is asked.
        assert!(!run(&tool, Value::Null, &bench).is_error);
        for bad in [json!([1]), json!("x"), json!(3)] {
            let refused = run(&tool, bad, &bench);
            assert!(refused.is_error);
            assert_eq!(text(&refused), ARGUMENTS_NOT_AN_OBJECT);
        }
        assert_eq!(host.calls.lock().unwrap().len(), 2);
    }

    #[test]
    fn every_kind_of_item_becomes_what_the_table_says() {
        let host = docs(&["t"]);
        let tool = loaded_tool(&host, "t");
        let bench = Bench::new();
        let png = STANDARD.encode(PNG);
        host.answer(
            "t",
            ok(vec![
                text_item("one"),
                McpItem {
                    kind: "image".into(),
                    data: Some(png.clone()),
                    mime_type: Some("image/jpeg".into()),
                    ..McpItem::default()
                },
                McpItem {
                    kind: "audio".into(),
                    data: Some("AAAA".into()),
                    ..McpItem::default()
                },
                McpItem {
                    kind: "resource_link".into(),
                    uri: Some("file:///a.txt".into()),
                    name: Some("a.txt".into()),
                    ..McpItem::default()
                },
                McpItem {
                    kind: "resource_link".into(),
                    uri: Some("https://x.example/b".into()),
                    title: Some("B".into()),
                    ..McpItem::default()
                },
                McpItem {
                    kind: "resource".into(),
                    uri: Some("file:///t.txt".into()),
                    text: Some("resource text".into()),
                    ..McpItem::default()
                },
                McpItem {
                    kind: "resource".into(),
                    uri: Some("file:///i.png".into()),
                    mime_type: Some("image/png".into()),
                    data: Some(png),
                    ..McpItem::default()
                },
                McpItem {
                    kind: "resource".into(),
                    uri: Some("file:///b.bin".into()),
                    mime_type: Some("application/octet-stream".into()),
                    data: Some(STANDARD.encode([1u8; 10])),
                    ..McpItem::default()
                },
                McpItem {
                    kind: "hologram".into(),
                    ..McpItem::default()
                },
            ]),
        );
        let output = run(&tool, json!({}), &bench);
        assert!(!output.is_error);
        let texts: Vec<String> = output
            .content
            .iter()
            .filter_map(|part| match part {
                ContentPart::Text { text } => Some(text.clone()),
                ContentPart::Image { .. } => None,
            })
            .collect();
        assert_eq!(
            texts,
            [
                "one",
                AUDIO_OMITTED,
                "a.txt: file:///a.txt",
                "B: https://x.example/b",
                "resource text",
                "[바이너리 리소스 생략: 주소 file:///b.bin, 형식 application/octet-stream, 10바이트]",
                "[알 수 없는 항목 hologram]",
            ]
        );
        let images: Vec<&ContentPart> = output
            .content
            .iter()
            .filter(|part| matches!(part, ContentPart::Image { .. }))
            .collect();
        assert_eq!(images.len(), 2);
        for (index, part) in images.iter().enumerate() {
            let ContentPart::Image { path, mime_type } = part else {
                unreachable!()
            };
            // The file type is the one the bytes have, not the one the
            // server wrote.
            assert_eq!(mime_type, "image/png");
            assert!(path.starts_with("tmp/mcp-") && path.ends_with(&format!("-{}.png", index + 1)));
            assert_eq!(fs::read(bench.session.join(path)).unwrap(), PNG);
        }
    }

    #[test]
    fn images_that_cannot_be_given_are_left_out_with_a_reason() {
        let host = docs(&["t"]);
        let tool = loaded_tool(&host, "t");
        let bench = Bench::new();
        let item = |data: &str| McpItem {
            kind: "image".into(),
            data: Some(data.into()),
            ..McpItem::default()
        };
        let mut big = PNG.to_vec();
        big.resize(MAX_IMAGE_BYTES + 1, 0);
        host.answer(
            "t",
            ok(vec![
                item(&STANDARD.encode(b"<svg/>")),
                item("%%%not base64%%%"),
                item(&STANDARD.encode(&big)),
                McpItem {
                    kind: "image".into(),
                    ..McpItem::default()
                },
            ]),
        );
        let output = run(&tool, json!({}), &bench);
        let reasons: Vec<String> = output
            .content
            .iter()
            .map(|part| match part {
                ContentPart::Text { text } => text.clone(),
                ContentPart::Image { .. } => panic!("an image was given"),
            })
            .collect();
        assert_eq!(
            reasons,
            [
                "[이미지 생략: png, jpeg, gif, webp 형식이 아닙니다]",
                "[이미지 생략: base64로 읽을 수 없습니다]",
                "[이미지 생략: 5.0 MiB를 넘습니다]",
                "[이미지 생략: 데이터가 없습니다]",
            ]
        );
        assert!(fs::read_dir(bench.session.join("tmp"))
            .unwrap()
            .next()
            .is_none());
    }

    #[test]
    fn structured_content_stands_in_for_missing_content_only() {
        let host = docs(&["t"]);
        let tool = loaded_tool(&host, "t");
        let bench = Bench::new();
        let structured = Some(json!({"sum": 3}));
        host.answer(
            "t",
            Ok(McpCallResult {
                items: vec![],
                structured_content: structured.clone(),
                is_error: false,
            }),
        );
        assert_eq!(text(&run(&tool, json!({}), &bench)), "{\n  \"sum\": 3\n}");
        host.answer(
            "t",
            Ok(McpCallResult {
                items: vec![text_item("content")],
                structured_content: structured,
                is_error: false,
            }),
        );
        assert_eq!(text(&run(&tool, json!({}), &bench)), "content");
        host.answer("t", ok(vec![]));
        assert_eq!(text(&run(&tool, json!({}), &bench)), EMPTY_RESULT);
    }

    #[test]
    fn an_error_of_the_tool_keeps_its_content() {
        let host = docs(&["t"]);
        let tool = loaded_tool(&host, "t");
        let bench = Bench::new();
        host.answer(
            "t",
            Ok(McpCallResult {
                items: vec![text_item("page not found")],
                structured_content: None,
                is_error: true,
            }),
        );
        let output = run(&tool, json!({}), &bench);
        assert!(output.is_error);
        assert_eq!(text(&output), "page not found");
        assert_eq!(output.details, Value::Null);
        host.answer(
            "t",
            Ok(McpCallResult {
                is_error: true,
                ..McpCallResult::default()
            }),
        );
        assert_eq!(text(&run(&tool, json!({}), &bench)), EMPTY_FAILURE);
    }

    #[test]
    fn a_text_over_2_mib_is_cut_and_then_goes_through_the_batch_budget() {
        let host = docs(&["t"]);
        let tool = loaded_tool(&host, "t");
        let bench = Bench::new();
        let big = "가나다라".repeat(MAX_RESULT_TEXT_BYTES / 8 + 1000);
        host.answer("t", ok(vec![text_item(&big), text_item("never")]));
        let mut output = run(&tool, json!({}), &bench);
        assert!(!output.is_error);
        let full = text(&output);
        assert!(full.ends_with(TRUNCATED_NOTE));
        assert!(full.len() <= MAX_RESULT_TEXT_BYTES + 16);
        assert!(!full.contains("never"));
        let mut budget = BatchBudget::default();
        budget.apply("mcp__docs__t", &mut output, &bench.session, &bench.ids);
        let shown = text(&output);
        assert!(shown.starts_with("[Output too large"));
        assert!(shown.len() < 6_000);
        let saved = output.details["truncation"]["fullOutputPath"]
            .as_str()
            .unwrap();
        assert_eq!(
            fs::read_to_string(bench.session.join(saved)).unwrap().len(),
            full.len()
        );
        // A small text of two items is not cut.
        host.answer("t", ok(vec![text_item("a"), text_item("b")]));
        assert_eq!(text(&run(&tool, json!({}), &bench)), "a\nb");
    }

    #[test]
    fn the_four_kinds_of_failure_tell_the_model_what_to_do() {
        let host = docs(&["t"]);
        let tool = loaded_tool(&host, "t");
        let bench = Bench::new();
        let fail = |error| {
            host.answer("t", Err(error));
            run(&tool, json!({}), &bench)
        };
        let auth = fail(McpCallError::Auth);
        assert!(auth.is_error);
        assert_eq!(
            text(&auth),
            "MCP 서버 'docs'이 인증을 요구합니다. 사용자가 설정의 MCP에서 이 서버를 연결해야 \
             합니다. 같은 호출을 되풀이하지 마세요."
        );
        assert_eq!(
            auth.details,
            json!({"open_settings": true, "server": "docs", "reason": "auth"})
        );
        let down = fail(McpCallError::Unreachable {
            reason: "연결이 거부되었습니다".into(),
        });
        assert_eq!(
            text(&down),
            "MCP 서버 'docs'에 닿지 못했습니다(연결이 거부되었습니다). 서버가 꺼져 있을 수 있습니다."
        );
        assert_eq!(down.details["reason"], "unreachable");
        assert_eq!(down.details["open_settings"], true);
        let start = fail(McpCallError::Start {
            reason: "실행 파일이 없습니다".into(),
            stderr: "boom: not found\u{7}".into(),
        });
        assert!(
            text(&start).starts_with("MCP 서버 'docs'에 닿지 못했습니다(실행 파일이 없습니다).")
        );
        assert!(text(&start).ends_with("boom: not found"));
        assert_eq!(start.details["reason"], "start");
        let bare = fail(McpCallError::Start {
            reason: "x".into(),
            stderr: String::new(),
        });
        assert!(!text(&bare).contains("마지막으로"));
        // The server's own error: its text, no link to the settings.
        let protocol = fail(McpCallError::Protocol("Unknown tool: t".into()));
        assert_eq!(text(&protocol), "Unknown tool: t");
        assert_eq!(protocol.details, Value::Null);
        let timeout = fail(McpCallError::Timeout);
        assert!(
            timeout.is_error && text(&timeout).starts_with("서버가 60초 안에 답하지 않았습니다.")
        );
        assert_eq!(timeout.details, Value::Null);
        let gone = fail(McpCallError::Gone);
        assert_eq!(
            text(&gone),
            "MCP 서버 'docs'의 설정이 바뀌어 이 실행에서는 쓸 수 없습니다."
        );
        let cancelled = fail(McpCallError::Cancelled);
        assert_eq!(text(&cancelled), OPERATION_ABORTED);
    }

    #[test]
    fn a_cancelled_call_ends_as_aborted_and_a_cancelled_run_never_calls() {
        let host = docs(&["t"]);
        let tool = loaded_tool(&host, "t");
        let bench = Bench::new();
        host.hold.store(true, Ordering::SeqCst);
        let cancel = bench.cancel.clone();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            cancel.cancel(crate::agent_rt::clock::CancelReason::Abort);
        });
        let output = run(&tool, json!({}), &bench);
        stopper.join().unwrap();
        assert!(output.is_error);
        assert_eq!(text(&output), OPERATION_ABORTED);
        assert_eq!(host.calls.lock().unwrap().len(), 1);
        // Already cancelled: the host is not asked.
        assert_eq!(text(&run(&tool, json!({}), &bench)), OPERATION_ABORTED);
        assert_eq!(host.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_catalog_is_read_once_per_set() {
        let host = docs(&["a"]);
        let set = set_of(&host, &[]);
        let _ = set.tools();
        let _ = set.tools();
        assert_eq!(host.catalog_reads.load(Ordering::SeqCst), 1);
    }
}
