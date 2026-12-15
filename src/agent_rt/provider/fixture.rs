//! The scripted model of the live flow test (debug builds only;
//! docs/CEF_R2_AGENT_RUNTIME.md, 9). `NARU_TEST_RT_FIXTURE=<scenario>` makes
//! every conversation of the new runtime talk to it instead of a provider.
//! Nothing here touches an account or the network.
//!
//! A scenario has no memory: which step it plays is read from the request,
//! as the number of assistant messages since the last user message. So
//! every message the user sends starts the scenario again.
//!
//! | scenario | what the model does |
//! | --- | --- |
//! | `tools` | thinks, `write_todos` (three items), `write_file artifacts/note.txt`, `read_file` of it, `get_time`, `write_todos` (all completed), then a final answer in Markdown |
//! | `slow` | no tool; one long answer in pieces 0.2 s apart, about 30 s in all |
//! | `fail` | every call fails with an error that is retried |
//! | `edit` | `edit_file` changes one line of `artifacts/note.txt`, then a final answer |
//! | `browse` | `repl`: opens `<origin>/form` and prints a snapshot; `repl`: fills the text box by the ref of that snapshot, clicks the button by its name and prints the next snapshot; `repl`: takes a screenshot and displays it; then a final answer |
//! | `browse-timeout` | `repl` with code that never ends, then a final answer |
//! | `browse-blocked` | `repl` that tries addresses the agent may not go to, then a final answer |
//! | `browse-events` | `repl`: opens `<origin>/events`, prints a full snapshot, clicks a button that asks with `confirm`, lists the tabs of the browser, attaches and lets go the tab at `<origin>/user`; `repl`: clicks the buttons inside the iframes by the refs of that snapshot; then a final answer |
//! | `browse-popup` | `repl`: opens `<origin>/popup`, clicks a link that asks for a new tab and prints the tabs of the session and `page`; then a final answer. (Kept out of `browse-events`: CEF opens the new tab as a window for a moment before the extension puts it next to its opener, so the live test plays this one only when asked.) |
//! | `perm-write` | `write_file <dir>\r4-<s>-<n>-a.txt`, then `write_file <dir>\r4-<s>-<n>-b.txt`, then a final answer; `<s>` is the first eight characters of the session id and `<n>` the number of the user message, so every message of every conversation writes two new files |
//! | `perm-confirm` | `request_action_confirmation` with the screenshot `tmp/r4-confirm.png` as its artifact (the test puts the image there), then a final answer |
//! | `perm-ask` | `ask_user_question` with two questions, the second with `multiple`, then a final answer |
//! | `perm-state` | in one message: `write_file` to `session.json` of the session, to `agent-settings.json` and `runs\r4.jsonl` of the account root and to a file in the data directory, `edit_file` on `messages.jsonl`, and `write_file artifacts/r4-ok.txt`; then a final answer. The folders are read from the prompt |
//! | `attach` | reads what the message of the user says was attached (docs/CEF_R5_CONTEXT.md, 1.3): one `read_file` for every `File:` line, all in one message, then a final answer that lists every file with the first line of what was read (for an image its format), the tab the side panel is beside, the tabs the user pointed at with their target ids, the folders, the selections and the passages of answers. Without a file the answer comes at once. See [`attach_answer`] for its lines |
//! | `attach-tab` | `repl`: prints the address of `page`, the address of every tab the message names (`getTabByTargetId`) and the number of tabs of the session; then a final answer with what was printed |
//! | `echo` | no tool; a final answer that says what the request carried: the texts of the user since the model last spoke (a text the host added for the model is marked `note`), every text of `<contexts>` of the prompt with its path and description, and the names of the tools. See [`echo_answer`] |
//! | `attach-folder` | for the folder a message of the conversation attached last: `read_file <folder>\inside.txt`, then `read_file <folder>-beside\outside.txt` (a file next to the folder, which the folder does not make readable), then a final answer with the first line of both results. Without a folder the answer comes at once. See [`folder_answer`] |
//! | `mcp` | `search_tools` for `echo` (only when the request has `search_tools` and no MCP tool yet), then the MCP tool whose name ends with `__echo` (else the first one the request has) with `{"text": "naru mcp echo"}`, then a final answer that is `MCP 도구의 결과를 받았습니다.` and the text of the last tool result. A later message of the same conversation has the tool already and calls it at once. A message with `mcp-text=<text>` in it gives the tool that text. See [`mcp_answer`] |
//!
//! The origin of the test pages is `NARU_TEST_RT_FIXTURE_ORIGIN`; `<dir>` of
//! `perm-write` is `NARU_TEST_RT_FIXTURE_DIR`, a folder outside of what guard
//! mode allows.

use super::scripted::Step;
use super::{
    Completion, ModelContent, ModelMessage, Provider, ProviderError, ProviderErrorKind,
    ProviderRequest, StreamEvent,
};
use crate::agent_rt::attachments::{
    unquoted, ANNOTATIONS_HEADER, FILES_HEADER, FOLDERS_HEADER, MENTIONED_TABS, SELECTION_HEADER,
    SIDE_PANEL_OPENED, SIDE_PANEL_PAGE,
};
use crate::agent_rt::clock::{CancelToken, Clock};
use crate::agent_rt::tools::guard::{BEGIN_MARKER, END_MARKER};
use crate::agent_rt::transcript::AssistantContent;
use serde_json::{json, Value};
use std::sync::Arc;

pub const NOTE_PATH: &str = "artifacts/note.txt";
pub const NOTE_CONTENT: &str = "Naru runtime fixture\nline two\nline three\n";
pub const FAILURE: &str = "시험용 공급자 오류입니다 (HTTP 503).";
pub const TOOLS_ANSWER: &str = "# 작업 결과\n\n- **노트**를 `artifacts/note.txt`에 썼습니다.\n\
    - 다시 읽어 내용을 확인했습니다.\n- 현재 시각을 확인했습니다.\n\n모든 단계를 **완료**했습니다.";
pub const EDIT_ANSWER: &str = "`artifacts/note.txt`의 둘째 줄을 **고쳤습니다**.";
/// What the `browse` scenario types into the form.
pub const BROWSE_TEXT: &str = "Naru REPL 시험";
pub const BROWSE_SHOT: &str = "tmp/browse-result.png";
pub const BROWSE_ANSWER: &str =
    "시험 페이지의 양식을 **채우고 제출**했습니다.\n\n![결과 화면](tmp/browse-result.png)";
pub const TIMEOUT_ANSWER: &str = "코드가 제한 시간 안에 끝나지 않아 **중단**되었습니다.";
pub const BLOCKED_ANSWER: &str = "허용되지 않는 주소로는 **이동하지 않았습니다**.";
pub const EVENTS_ANSWER: &str = "대화상자와 프레임을 **확인**했습니다.";
pub const POPUP_ANSWER: &str = "링크가 연 새 탭을 **확인**했습니다.";
pub const WRITE_ANSWER: &str = "파일 두 개를 **쓰려고 했습니다**.";
pub const STATE_ANSWER: &str = "나루의 상태 파일은 **고치지 못했습니다**.";
pub const CONFIRM_ANSWER: &str = "확인 요청의 답을 **받았습니다**.";
pub const ASK_ANSWER: &str = "질문의 답을 **받았습니다**.";
/// The first line of the answer of the `attach` scenario.
pub const ATTACH_ANSWER: &str = "첨부를 확인했습니다.";
/// The first line of the answer of the `attach-tab` scenario.
pub const ATTACH_TAB_ANSWER: &str = "탭 문맥을 확인했습니다.";
/// The first line of the answer of the `attach-folder` scenario.
pub const ATTACH_FOLDER_ANSWER: &str = "폴더 첨부를 확인했습니다.";
/// The first line of the answer of the `echo` scenario.
pub const ECHO_ANSWER: &str = "받은 요청을 그대로 적습니다.";
/// What the `attach-folder` scenario reads: a file in the attached folder,
/// and a file in the folder whose name is that of the attached one with
/// this ending.
pub const FOLDER_INSIDE: &str = "inside.txt";
pub const FOLDER_BESIDE: &str = "-beside";
pub const FOLDER_OUTSIDE: &str = "outside.txt";
/// The image the `perm-confirm` scenario shows with its confirmation.
pub const CONFIRM_SHOT: &str = "tmp/r4-confirm.png";
pub const CONFIRM_TITLE: &str = "메일 보내기";
pub const CONFIRM_MESSAGE: &str = "kim@example.com에게 초안을 보냅니다.";
/// The pieces of the slow answer and the wait between two stream events.
pub const SLOW_PIECES: usize = 150;
pub const SLOW_PAUSE_MS: u64 = 200;
/// The wait between two stream events of the other scenarios.
const PAUSE_MS: u64 = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scenario {
    Tools,
    TurnBudget,
    Slow,
    Fail,
    Edit,
    Browse,
    BrowseTimeout,
    BrowseBlocked,
    BrowseEvents,
    BrowseFrames,
    BrowseDownloads,
    BrowseUploads,
    BrowseSkillScripts,
    BrowsePageElements,
    BrowseSessionOps,
    BrowseChooserFiles,
    BrowsePopup,
    PermWrite,
    PermConfirm,
    PermAsk,
    PermState,
    Attach,
    AttachTab,
    AttachFolder,
    Echo,
    RoutineHome,
    RoutineMake,
    RoutineNotify,
    Subagent,
    Mcp,
    Skill,
    /// Reads a page of the fixture server with `webfetch`
    /// (docs/CEF_R12_TOOLS.md, 2) and says what came.
    Fetch,
    /// Searches the browsing history with `history_search` (docs/
    /// CEF_R12_TOOLS.md, 3) and says what came.
    History,
    Notify,
    /// Writes `artifacts/notes-<n>.md` and answers with an image and a link
    /// to files of the session (docs/CEF_R5B_OUTPUTS.md, 1 and 2).
    Artifact,
    /// Reads a page like `fetch` and answers with a cited sentence
    /// (docs/CEF_R5B_OUTPUTS.md, 3).
    Cite,
    /// Answers with a small, self-contained visual.
    Visual,
}

/// What the message of the user says was attached: the text that names the
/// attachments, read back the way a model would read it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attached {
    /// The paths of the `File:` lines.
    pub files: Vec<String>,
    /// The title and the address of the tab the side panel is beside.
    pub page: Option<(String, String)>,
    /// The target ids of the tabs the user pointed at.
    pub tabs: Vec<String>,
    pub folders: Vec<String>,
    /// `(source kind) text` of every selection of the page.
    pub selections: Vec<String>,
    /// The passages of earlier answers, each with its comment.
    pub annotations: Vec<(String, Option<String>)>,
}

/// What follows `<number>. <label>` on a line.
fn numbered_value<'a>(line: &'a str, label: &str) -> Option<&'a str> {
    let (number, rest) = line.split_once(". ")?;
    (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| rest.strip_prefix(label))
        .flatten()
}

/// The value that follows `name=` on a line, up to the next ` name=`.
fn named_value(line: &str, name: &str, next: Option<&str>) -> Option<String> {
    let rest = &line[line.find(&format!("{name}="))? + name.len() + 1..];
    let value = match next.and_then(|next| rest.find(&format!(" {next}="))) {
        Some(end) => &rest[..end],
        None => rest,
    };
    unquoted(value)
}

impl Attached {
    /// Reads the text a `user-message-metadata` row became. `None` for a
    /// text that is not one.
    pub fn parse(text: &str) -> Option<Self> {
        let named = [
            SIDE_PANEL_OPENED,
            MENTIONED_TABS,
            FILES_HEADER,
            FOLDERS_HEADER,
            SELECTION_HEADER,
            ANNOTATIONS_HEADER,
        ];
        if !text.starts_with("<system_message>") || !named.iter().any(|name| text.contains(name)) {
            return None;
        }
        let mut attached = Self::default();
        // The section a line belongs to.
        let mut section = "";
        let lines: Vec<&str> = text.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            if let Some(name) = named.iter().find(|name| line == *name) {
                section = name;
                continue;
            }
            if let Some(rest) = line.strip_prefix(SIDE_PANEL_PAGE) {
                attached.page =
                    named_value(rest, "title", Some("url")).zip(named_value(rest, "url", None));
            } else if line.starts_with(" - title=") {
                attached.tabs.extend(named_value(line, "targetId", None));
            } else if let Some(value) = numbered_value(line, "File: ") {
                attached.files.extend(unquoted(value));
            } else if let Some(value) = numbered_value(line, "Folder: ") {
                attached.folders.extend(unquoted(value));
            } else if section == SELECTION_HEADER {
                if let Some((kind, value)) =
                    numbered_value(line, "(").and_then(|rest| rest.split_once(") "))
                {
                    let shown = unquoted(value).unwrap_or_else(|| value.to_owned());
                    attached.selections.push(format!("({kind}) {shown}"));
                }
            } else if *line == "### Selected text:" {
                // The text is on the line after the fence.
                let passage = lines.get(index + 2).and_then(|value| unquoted(value));
                let comment = (lines.get(index + 4) == Some(&"### User comment:"))
                    .then(|| lines.get(index + 5).and_then(|value| unquoted(value)))
                    .flatten();
                attached
                    .annotations
                    .extend(passage.map(|passage| (passage, comment)));
            }
        }
        Some(attached)
    }
}

/// The answer of the `attach` scenario: [`ATTACH_ANSWER`], an empty line
/// and one line for everything that was attached, in this order and form:
///
/// ```text
/// - file 1: <path> => <first line of what read_file returned, or the image format>
/// - page: <title> <address>
/// - tab 1: <target id>
/// - folder 1: <path>
/// - selection 1: (<source kind>) <text>
/// - annotation 1: <passage> // <comment>
/// ```
///
/// `results` are the texts of the `read_file` results in the order of the
/// files. A result that came wrapped as untrusted data (the scripted model
/// is not on the list of models that get results as they are) is read
/// inside its wrapper.
pub fn attach_answer(attached: &Attached, results: &[String]) -> String {
    let mut lines = vec![ATTACH_ANSWER.to_owned(), String::new()];
    for (index, path) in attached.files.iter().enumerate() {
        let first = results
            .get(index)
            .and_then(|text| first_line(text))
            .unwrap_or("(no result)");
        // `Read image file [image/png] 2x2, 70 B.`
        let shown = first
            .strip_prefix("Read image file [")
            .and_then(|rest| rest.split_once(']'))
            .map_or(first, |(format, _)| format);
        lines.push(format!("- file {}: {path} => {shown}", index + 1));
    }
    if let Some((title, url)) = &attached.page {
        lines.push(format!("- page: {title} {url}"));
    }
    let numbered = |lines: &mut Vec<String>, label: &str, values: &[String]| {
        for (index, value) in values.iter().enumerate() {
            lines.push(format!("- {label} {}: {value}", index + 1));
        }
    };
    numbered(&mut lines, "tab", &attached.tabs);
    numbered(&mut lines, "folder", &attached.folders);
    numbered(&mut lines, "selection", &attached.selections);
    for (index, (passage, comment)) in attached.annotations.iter().enumerate() {
        let comment = comment
            .as_deref()
            .map(|comment| format!(" // {comment}"))
            .unwrap_or_default();
        lines.push(format!("- annotation {}: {passage}{comment}", index + 1));
    }
    lines.join("\n")
}

/// The first line of the text of a tool result. A result that came wrapped
/// as untrusted data is read inside its wrapper.
fn first_line(text: &str) -> Option<&str> {
    let mut lines = text.lines();
    if text.lines().any(|line| line.starts_with(BEGIN_MARKER)) {
        lines.find(|line| line.starts_with(BEGIN_MARKER));
    }
    lines.next().filter(|line| *line != END_MARKER)
}

/// The two files the `attach-folder` scenario reads for a folder.
pub fn folder_files(folder: &str) -> (String, String) {
    let folder = folder.trim_end_matches(['\\', '/']);
    (
        format!("{folder}\\{FOLDER_INSIDE}"),
        format!("{folder}{FOLDER_BESIDE}\\{FOLDER_OUTSIDE}"),
    )
}

/// The answer of the `attach-folder` scenario: [`ATTACH_FOLDER_ANSWER`], an
/// empty line, and
///
/// ```text
/// - folder: <path>
/// - inside: <first line of what read_file returned for the file in it>
/// - outside: <first line of what read_file returned for the file beside it>
/// ```
///
/// `results` are the texts of the two results. Without a folder the answer
/// is the first line and `- folder: (none)`.
pub fn folder_answer(folder: Option<&str>, results: &[String]) -> String {
    let Some(folder) = folder else {
        return format!("{ATTACH_FOLDER_ANSWER}\n\n- folder: (none)");
    };
    let line = |index: usize| {
        results
            .get(index)
            .and_then(|text| first_line(text))
            .unwrap_or("(no result)")
    };
    format!(
        "{ATTACH_FOLDER_ANSWER}\n\n- folder: {folder}\n- inside: {}\n- outside: {}",
        line(0),
        line(1)
    )
}

/// What stands between backticks right after `marker` in a prompt.
fn quoted_after<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    let rest = text[text.find(marker)? + marker.len()..].strip_prefix('`')?;
    rest.split_once('`').map(|(inside, _)| inside)
}

/// The ref on the first line of a snapshot that has `text` in it.
fn ref_on_line_with(tree: &str, text: &str) -> Option<String> {
    let line = tree.lines().find(|line| line.contains(text))?;
    Some(line.split_once("[ref=")?.1.split_once(']')?.0.to_owned())
}

/// What a scenario step is built from besides its number.
struct StepInput<'a> {
    /// The origin of the test pages, without a slash at the end.
    origin: &'a str,
    /// The text of the last tool result of the request.
    last_result: &'a str,
    /// The folder the `perm-write` scenario writes to.
    dir: &'a str,
    /// How many messages the user has sent so far.
    turn: usize,
    /// The id of the session that asks.
    session: &'a str,
    /// The part of the prompt that names the folders of the session.
    prompt: &'a str,
    /// What the last message of the user says was attached.
    attached: &'a Attached,
    /// The texts of the tool results since the last assistant message.
    results: &'a [String],
    /// The texts of the tool results since the last message of the user.
    turn_results: &'a [String],
    /// The folder a message of the conversation attached last.
    folder: Option<&'a str>,
    /// What the request carried, as the `echo` scenario answers it.
    echo: &'a str,
    routine_question: &'a str,
    routine_notification: Option<&'a str>,
    user_text: &'a str,
    first_subagent_task: Option<&'a str>,
    /// What the `mcp` scenario works from.
    mcp: McpInput<'a>,
    /// The request ends with a tool result.
    ends_with_result: bool,
    /// The path the skill notice at the end of the request names first.
    skill_path: Option<&'a str>,
}

/// What the `mcp` scenario reads from a request.
#[derive(Clone, Copy, Default)]
struct McpInput<'a> {
    /// The request has `search_tools`.
    search: bool,
    /// The MCP tool the scenario calls: the one whose name ends with
    /// `__echo`, or else the first one.
    tool: Option<&'a str>,
    /// A tool of an MCP server was already called since the last message of
    /// the user.
    called: bool,
    /// The text for the tool: what follows [`MCP_TEXT_MARK`] in the last
    /// message of the user, or [`MCP_TEXT`].
    text: &'a str,
}

/// The most lines of one text the `echo` scenario repeats.
const ECHO_LINES: usize = 40;

/// What `<routine_instructions>` of the part of the session says, for the
/// `routine` line of the `echo` answer: the name of the routine, how many
/// earlier runs it tells about and whether it carries the memory file.
/// `None` for a request without the block.
fn routine_line(session: &str) -> Option<String> {
    let block = session.split_once("<routine_instructions>")?.1;
    let name = block
        .lines()
        .find_map(|line| line.strip_prefix("- Routine: "))
        .unwrap_or_default();
    // The numbered lines of the earlier runs, not the lines of an answer.
    let (mut earlier, mut in_answer, mut listing) = (0, false, false);
    for line in block.lines() {
        if line.starts_with("Earlier runs of this routine") {
            listing = true;
        } else if line.starts_with("The memory file of this routine")
            || line.starts_with("This routine has no memory file")
        {
            break;
        } else if line == "<last_answer>" {
            in_answer = true;
        } else if line == "</last_answer>" {
            in_answer = false;
        } else if listing
            && !in_answer
            && line.split_once(". ").is_some_and(|(number, _)| {
                !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
            })
        {
            earlier += 1;
        }
    }
    let memory = if block.contains("<routine_memory>") {
        "yes"
    } else {
        "no"
    };
    Some(format!(
        "{name}, earlier results: {earlier}, memory: {memory}"
    ))
}

/// The answer of the `echo` scenario: what a request carried, so a test can
/// see what reached the model.
///
/// ```text
/// 받은 요청을 그대로 적습니다.
///
/// - message: <a text of the user, its lines joined by " / ">
/// - note: <a text the host added, without its wrapper>
/// - context: <path> | <description>
///   > <a line of the text>
/// - routine: <name>, earlier results: <n>, memory: <yes|no>
/// - tools: <name>, <name>
/// - options: reasoning_effort=<value> service_tier=priority
/// ```
///
/// The `options` line is there only when the user chose a level of thinking or
/// the faster tier for the session; each part only when chosen.
/// The texts of the user are the user messages since the model last spoke
/// (or since a tool result). One that is wrapped in `<system_message>` is a
/// `note`. The contexts are the `<prompt>` blocks of `<contexts>` of the
/// shared part of the prompt.
pub fn echo_answer(request: &ProviderRequest) -> String {
    let lines_of = |text: &str| -> Vec<String> {
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .take(ECHO_LINES)
            .map(str::to_owned)
            .collect()
    };
    let mut said: Vec<String> = Vec::new();
    for message in request.messages.iter().rev() {
        let ModelMessage::User { content } = message else {
            break;
        };
        let text = content
            .iter()
            .filter_map(|part| match part {
                ModelContent::Text(text) => Some(text.as_str()),
                ModelContent::Image { .. } => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        let wrapped = text
            .trim()
            .strip_prefix("<system_message>")
            .and_then(|rest| rest.trim_end().strip_suffix("</system_message>"));
        said.push(match wrapped {
            Some(inner) => format!("- note: {}", lines_of(inner).join(" / ")),
            None => format!("- message: {}", lines_of(&text).join(" / ")),
        });
    }
    said.reverse();
    let mut answer = format!("{ECHO_ANSWER}\n\n{}", said.join("\n"));
    let mut rest = request.system_shared.as_str();
    while let Some(start) = rest.find("<prompt path=\"") {
        let block = &rest[start + "<prompt path=\"".len()..];
        let Some((path, after)) = block.split_once("\" description=\"") else {
            break;
        };
        let Some((description, after)) = after.split_once("\">") else {
            break;
        };
        let Some((text, after)) = after.split_once("</prompt>") else {
            break;
        };
        answer.push_str(&format!("\n- context: {path} | {description}"));
        for line in lines_of(text) {
            answer.push_str(&format!("\n  > {line}"));
        }
        rest = after;
    }
    // A run of a routine says what its instructions carried.
    if let Some(line) = routine_line(&request.system_session) {
        answer.push_str(&format!("\n- routine: {line}"));
    }
    let tools: Vec<&str> = request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    answer.push_str(&format!("\n- tools: {}", tools.join(", ")));
    // What the user chose for the model, only when something was chosen.
    let options = &request.options;
    if options.thinking_level.is_some() || options.fast_mode {
        let mut chosen: Vec<String> = Vec::new();
        if let Some(level) = options.thinking_level {
            chosen.push(format!("reasoning_effort={}", level.api_effort()));
        }
        if options.fast_mode {
            chosen.push("service_tier=priority".into());
        }
        answer.push_str(&format!("\n- options: {}", chosen.join(" ")));
    }
    answer
}

/// What the `mcp` scenario looks for with `search_tools`, and the text it
/// gives the tool.
pub const MCP_QUERY: &str = "echo";
pub const MCP_TEXT: &str = "naru mcp echo";
/// A message of the user that has this in it gives the tool what follows
/// it instead of [`MCP_TEXT`] (to try a long argument).
pub const MCP_TEXT_MARK: &str = "mcp-text=";
/// The first line of the answer of the `mcp` scenario.
pub const MCP_ANSWER: &str = "MCP 도구의 결과를 받았습니다.";

/// The answer of the `mcp` scenario: the text of the last tool result, so a
/// test sees what the server returned (or why the call did not run).
pub fn mcp_answer(last_result: &str) -> String {
    format!("{MCP_ANSWER}\n\n{last_result}")
}

/// The first line of the answer of the `fetch` scenario, and the path of
/// the page it reads on the fixture server.
pub const FETCH_ANSWER: &str = "페이지를 가져왔습니다.";
pub const FETCH_PATH: &str = "/webfetch-page";

/// The first line of the answer of the `history` scenario, the text it
/// searches for and the start of the tool result it quotes.
pub const HISTORY_ANSWER: &str = "방문 기록을 찾았습니다.";
pub const HISTORY_QUERY: &str = "나루기록시험";
pub const HISTORY_QUOTE_CHARS: usize = 200;

/// The answer of the `history` scenario: the start of the tool result. A
/// result that came wrapped as untrusted data is quoted from inside its
/// wrapper, so the quote is of the hits and not of the warning.
pub fn history_answer(last_result: &str) -> String {
    let quote: String = tool_result_text(last_result)
        .chars()
        .take(HISTORY_QUOTE_CHARS)
        .collect();
    format!("{HISTORY_ANSWER}\n\n{quote}")
}

fn pending_subagent_approval(result: &str) -> Option<(&str, &str)> {
    let mut lines = result.lines();
    let header = lines.next()?.strip_prefix("<subagent_result task_id=\"")?;
    let (task_id, attributes) = header.split_once('"')?;
    attributes.strip_prefix(" status=\"waiting_approval\" ")?;
    let pending = lines
        .next()?
        .strip_prefix("<pending_approval request_id=\"")?;
    let (request_id, _) = pending.split_once("\">")?;
    Some((task_id, request_id))
}

fn started_subagent_id(result: &str) -> Option<&str> {
    let (_, attributes) = result.split_once("<subagent_started task_id=\"")?;
    let (id, _) = attributes.split_once('"')?;
    Some(id)
}

fn tool_result_text(last_result: &str) -> String {
    let inside: Vec<&str> = if last_result
        .lines()
        .any(|line| line.starts_with(BEGIN_MARKER))
    {
        last_result
            .lines()
            .skip_while(|line| !line.starts_with(BEGIN_MARKER))
            .skip(1)
            .take_while(|line| *line != END_MARKER)
            .collect()
    } else {
        last_result.lines().collect()
    };
    inside.join("\n")
}

/// The answer of the `fetch` scenario: the start of the tool result.
pub fn fetch_answer(last_result: &str) -> String {
    let quote: String = last_result.chars().take(SKILL_QUOTE_CHARS).collect();
    format!("{FETCH_ANSWER}\n\n{quote}")
}

/// The file the `artifact` scenario writes on message number `turn`, relative
/// to the session folder.
pub fn artifact_path(turn: usize) -> String {
    format!("artifacts/notes-{turn}.md")
}

/// The answer of the `artifact` scenario: a picture and a link below
/// `artifacts/`. The picture is not written: the screen shows what it does
/// with a file that cannot be loaded.
pub fn artifact_answer(turn: usize) -> String {
    format!(
        "파일을 만들었습니다.\n\n![차트](artifacts/chart.png)\n\n[notes-{turn}.md]({})",
        artifact_path(turn)
    )
}

/// The answer of the `visual` scenario. The script supplies the box height.
const VISUAL_ANSWER: &str = r#"The box below is sized by its script.

```visual
<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Fixture visual</title>
<style>body { margin: 0; } #box { background: var(--naru-panel, #e6efff); }</style>
</head>
<body>
<div id="box">A 240 pixel box</div>
<script>document.getElementById("box").style.height = "240px";</script>
</body>
</html>
```

The box is 240 pixels tall."#;

/// The cited sentence of the `cite` scenario.
pub const CITE_SENTENCE: &str = "가져온 페이지에 따르면 시험 문장입니다.";

/// The answer of the `cite` scenario: the sentence cited with the id that
/// follows `Source id: ` in the tool result (`none` when there is none).
pub fn cite_answer(last_result: &str) -> String {
    let id = last_result
        .split_once("Source id: ")
        .and_then(|(_, rest)| rest.lines().next())
        .map_or("none", str::trim);
    format!("<citation refs=\"{id}\">{CITE_SENTENCE}</citation> 끝.")
}

/// The first line of the answer of the `skill` scenario when the request
/// ends with a tool result, and its answer when there was no skill notice.
pub const SKILL_ANSWER: &str = "스킬 문서를 읽었습니다.";
pub const SKILL_NO_NOTICE: &str = "스킬 알림이 없었습니다.";
/// How much of the tool result the answer of the `skill` scenario quotes,
/// in characters.
pub const SKILL_QUOTE_CHARS: usize = 60;
/// What the text of a skill notice begins with (after the wrapper).
const SKILL_NOTICE_START: &str = "Skill documents that may apply";

/// The answer of the `skill` scenario: the start of the tool result, so a
/// test sees what the read of the skill document gave.
pub fn skill_answer(last_result: &str) -> String {
    let quote: String = last_result.chars().take(SKILL_QUOTE_CHARS).collect();
    format!("{SKILL_ANSWER}\n\n{quote}")
}

/// The path of the first `name: path` line of a skill notice, `None` for a
/// text that is not one.
fn skill_notice_path(text: &str) -> Option<String> {
    let body = text.strip_prefix("<system_message>")?.trim_start();
    let mut lines = body.lines();
    if !lines.next()?.starts_with(SKILL_NOTICE_START) {
        return None;
    }
    lines
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("</"))
        .find_map(|line| line.rsplit_once(": ").map(|(_, path)| path.to_owned()))
}

/// A JavaScript string literal.
fn js(text: &str) -> String {
    Value::String(text.to_owned()).to_string()
}

/// The ref of the first line of a snapshot that begins with `- <role> `, and
/// the name on that line: `- textbox "Name" [ref=e3]` gives `("e3", "Name")`.
fn snapshot_line(tree: &str, role: &str) -> Option<(String, String)> {
    let start = format!("- {role} ");
    let line = tree
        .lines()
        .map(str::trim_start)
        .find(|line| line.starts_with(&start))?;
    let name = line[start.len()..]
        .strip_prefix('"')
        .and_then(|rest| rest.split_once('"'))
        .map(|(name, _)| name.to_owned())
        .unwrap_or_default();
    let reference = line.split_once("[ref=")?.1.split_once(']')?.0.to_owned();
    Some((reference, name))
}

impl Scenario {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "tools" => Some(Self::Tools),
            "turn-budget" => Some(Self::TurnBudget),
            "slow" => Some(Self::Slow),
            "fail" => Some(Self::Fail),
            "edit" => Some(Self::Edit),
            "browse" => Some(Self::Browse),
            "browse-timeout" => Some(Self::BrowseTimeout),
            "browse-blocked" => Some(Self::BrowseBlocked),
            "browse-events" => Some(Self::BrowseEvents),
            "browse-frames" => Some(Self::BrowseFrames),
            "browse-downloads" => Some(Self::BrowseDownloads),
            "browse-uploads" => Some(Self::BrowseUploads),
            "browse-skill-scripts" => Some(Self::BrowseSkillScripts),
            "browse-page-elements" => Some(Self::BrowsePageElements),
            "browse-session-ops" => Some(Self::BrowseSessionOps),
            "browse-chooser-files" => Some(Self::BrowseChooserFiles),
            "browse-popup" => Some(Self::BrowsePopup),
            "perm-write" => Some(Self::PermWrite),
            "perm-confirm" => Some(Self::PermConfirm),
            "perm-ask" => Some(Self::PermAsk),
            "perm-state" => Some(Self::PermState),
            "attach" => Some(Self::Attach),
            "attach-tab" => Some(Self::AttachTab),
            "attach-folder" => Some(Self::AttachFolder),
            "echo" => Some(Self::Echo),
            "routine-home" => Some(Self::RoutineHome),
            "routine-make" => Some(Self::RoutineMake),
            "subagent" => Some(Self::Subagent),
            "routine-notify" => Some(Self::RoutineNotify),
            "mcp" => Some(Self::Mcp),
            "skill" => Some(Self::Skill),
            "fetch" => Some(Self::Fetch),
            "history" => Some(Self::History),
            "notify" => Some(Self::Notify),
            "artifact" => Some(Self::Artifact),
            "cite" => Some(Self::Cite),
            "visual" => Some(Self::Visual),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Tools => "tools",
            Self::TurnBudget => "turn-budget",
            Self::Slow => "slow",
            Self::Fail => "fail",
            Self::Edit => "edit",
            Self::Browse => "browse",
            Self::BrowseTimeout => "browse-timeout",
            Self::BrowseBlocked => "browse-blocked",
            Self::BrowseEvents => "browse-events",
            Self::BrowseFrames => "browse-frames",
            Self::BrowseDownloads => "browse-downloads",
            Self::BrowseUploads => "browse-uploads",
            Self::BrowseSkillScripts => "browse-skill-scripts",
            Self::BrowsePageElements => "browse-page-elements",
            Self::BrowseSessionOps => "browse-session-ops",
            Self::BrowseChooserFiles => "browse-chooser-files",
            Self::BrowsePopup => "browse-popup",
            Self::PermWrite => "perm-write",
            Self::PermConfirm => "perm-confirm",
            Self::PermAsk => "perm-ask",
            Self::PermState => "perm-state",
            Self::Attach => "attach",
            Self::AttachTab => "attach-tab",
            Self::AttachFolder => "attach-folder",
            Self::Echo => "echo",
            Self::RoutineHome => "routine-home",
            Self::RoutineMake => "routine-make",
            Self::Subagent => "subagent",
            Self::RoutineNotify => "routine-notify",
            Self::Mcp => "mcp",
            Self::Skill => "skill",
            Self::Fetch => "fetch",
            Self::History => "history",
            Self::Notify => "notify",
            Self::Artifact => "artifact",
            Self::Cite => "cite",
            Self::Visual => "visual",
        }
    }

    /// The text of the slow answer.
    pub fn slow_answer() -> String {
        (1..=SLOW_PIECES)
            .map(|number| format!("천천히 쓰는 답의 {number}번째 조각입니다. "))
            .collect()
    }

    /// The model call number `index` (from 0) after a user message.
    fn step(self, index: usize, input: &StepInput<'_>) -> Step {
        // The id of a call of this message: `fx_<scenario>_<step>`, and from
        // the second message of the user on with the number of that message,
        // so a call never has the id of a call of an earlier turn.
        let call_id = |scenario: &str, step: usize| {
            if input.turn > 1 {
                format!("fx_{scenario}_t{}_{step}", input.turn)
            } else {
                format!("fx_{scenario}_{step}")
            }
        };
        let call = |name: &str, arguments: Value| {
            Step::tool_call(&call_id(self.name(), index), name, arguments).paced(4, PAUSE_MS)
        };
        let repl = |title: &str, code: String| call("repl", json!({"title": title, "code": code}));
        let form = js(&format!("{}/form", input.origin));
        let todos = |status: [&str; 3], merge: bool| {
            json!({"merge": merge, "todos": [
                {"id": "1", "content": "노트 쓰기", "status": status[0]},
                {"id": "2", "content": "노트 다시 읽기", "status": status[1]},
                {"id": "3", "content": "시각 확인", "status": status[2]}]})
        };
        match (self, index) {
            (Self::TurnBudget, 0) => call("get_time", json!({})).usage(crate::agent_rt::transcript::Usage {
                total_tokens: Some(12),
                ..Default::default()
            }),
            (Self::TurnBudget, _) => Step::final_answer("예산 해제 후 받은 최종 답변"),
            (Self::Tools, 0) => Step::content(vec![
                AssistantContent::Thinking {
                    thinking: "**Planning the work**\n\nI will list the steps, write the note, \
                        read it back and check the time."
                        .into(),
                },
                AssistantContent::ToolCall {
                    id: call_id(self.name(), 0),
                    name: "write_todos".into(),
                    arguments: todos(["in_progress", "pending", "pending"], false),
                },
            ])
            .paced(4, PAUSE_MS),
            (Self::Tools, 1) => call(
                "write_file",
                json!({"file_path": NOTE_PATH, "content": NOTE_CONTENT}),
            ),
            (Self::Tools, 2) => call("read_file", json!({"path": NOTE_PATH})),
            (Self::Tools, 3) => call("get_time", json!({})),
            (Self::Tools, 4) => call(
                "write_todos",
                todos(["completed", "completed", "completed"], true),
            ),
            (Self::Tools, _) => Step::final_answer(TOOLS_ANSWER).paced(8, PAUSE_MS),
            (Self::Slow, _) => Step::text(&Self::slow_answer()).paced(SLOW_PIECES, SLOW_PAUSE_MS),
            (Self::Fail, _) => Step::fail(ProviderErrorKind::Server, FAILURE),
            (Self::Edit, 0) => call(
                "edit_file",
                json!({"path": NOTE_PATH, "edits": [
                    {"old_text": "line two", "new_text": "line two (edited)"}]}),
            ),
            (Self::Edit, _) => Step::final_answer(EDIT_ANSWER).paced(4, PAUSE_MS),
            (Self::Browse, 0) => repl(
                "시험 페이지 열기",
                format!(
                    "const tab1 = await openTab({form});\n\
                     const snap1 = await snapshot(page, {{ interactive: true }});\n\
                     console.log(snap1);"
                ),
            ),
            (Self::Browse, 1) => {
                // What the snapshot of the step before showed: the text box
                // by its ref, the button by its name.
                let text_box = snapshot_line(input.last_result, "textbox")
                    .map(|(reference, _)| format!("page.locator({})", js(&reference)))
                    .unwrap_or_else(|| "page.getByRole('textbox')".to_owned());
                let button = snapshot_line(input.last_result, "button")
                    .map(|(_, name)| name)
                    .unwrap_or_default();
                repl(
                    "양식 채우고 보내기",
                    format!(
                        "await {text_box}.fill({});\n\
                         await page.getByRole('button', {{ name: {} }}).click();\n\
                         const snap2 = await snapshot(page, {{ interactive: true }});\n\
                         console.log(snap2);",
                        js(BROWSE_TEXT),
                        js(&button)
                    ),
                )
            }
            (Self::Browse, 2) => repl(
                "결과 화면 찍기",
                format!(
                    "const shot1 = await page.screenshot({{ path: {} }});\n\
                     await display(shot1);\n\
                     console.log(page.url());",
                    js(BROWSE_SHOT)
                ),
            ),
            (Self::Browse, _) => Step::final_answer(BROWSE_ANSWER).paced(4, PAUSE_MS),
            (Self::BrowseTimeout, 0) => repl(
                "끝나지 않는 코드",
                "console.log('started');\nawait sleep(50);\nfor (;;) {}".to_owned(),
            ),
            (Self::BrowseTimeout, _) => Step::final_answer(TIMEOUT_ANSWER).paced(4, PAUSE_MS),
            (Self::BrowseBlocked, 0) => repl(
                "금지 주소 시도",
                format!(
                    "try {{ await openTab('https://naru-api.localhost/v1/state'); }} \
                     catch (error) {{ console.log('openTab: ' + error.message); }}\n\
                     const tab1 = await openTab({form});\n\
                     try {{ await page.goto('chrome://settings/'); }} \
                     catch (error) {{ console.log('goto: ' + error.message); }}\n\
                     await page.evaluate(url => {{ location.href = url; }}, {});\n\
                     await sleep(800);\n\
                     console.log('url: ' + page.url());",
                    js(&format!("{}/auth/callback?code=1", input.origin))
                ),
            ),
            (Self::BrowseBlocked, _) => Step::final_answer(BLOCKED_ANSWER).paced(4, PAUSE_MS),
            (Self::BrowseDownloads, 0) => repl(
                "세션 다운로드",
                format!(
                    r#"await openTab({});
for (let n = 0; n < 3; n++) {{
    const file = page.waitForEvent('download', {{timeout: 30000}});
    await page.locator('#save' + n).click();
    try {{ const done = await file; console.log('SAVED', done.suggestedFilename(), await done.path()); }}
    catch (e) {{ console.log('BLOCKED', e.name); }}
}}"#,
                    js(&format!("{}/downloads", input.origin))
                ),
            ),
            (Self::BrowseDownloads, _) => Step::final_answer(EVENTS_ANSWER).paced(4, PAUSE_MS),
            (Self::BrowseSkillScripts, 0) => repl(
                "스킬을 읽기 전 확인",
                r#"await openTab(FIXTURE_URL);
try { await installPageScript('visualize','table-data'); } catch(e) { console.log('BEFORE_READ', e.name); }"#
                    .replace("FIXTURE_URL", &js(&format!("{}/skill-data", input.origin))),
            ),
            (Self::BrowseSkillScripts, 1) => {
                let path = skill_notice_path(input.user_text)
                    .unwrap_or_else(|| input.user_text.to_owned());
                call("read_file", json!({"path":path}))
            }
            (Self::BrowseSkillScripts, 2) => repl(
                "스킬로 표와 문서 개요 읽기",
                r#"const table = await installPageScript('visualize', 'table-data');
const outline = await installPageScript('visualize', 'document-outline');
const result = await table();
console.log('TABLE', result.caption, result.rows.flat().join('|'), result.truncated);
console.log('OUTLINE', (await outline()).headings[0].text);
await page.goto(FIXTURE_URL);
try { await table(); } catch(e) { console.log('STALE', e.message); }
const again = await installPageScript('visualize', 'table-data');
console.log('REINSTALLED', (await again()).rows.length);"#
                    .replace("FIXTURE_URL", &js(&format!("{}/skill-data?new", input.origin))),
            ),
            (Self::BrowseSkillScripts, _) => Step::final_answer(EVENTS_ANSWER).paced(4, PAUSE_MS),
            (Self::BrowsePageElements, 0) => repl(
                "요소 핸들과 팝업",
                r#"await openTab(FIXTURE_URL);
const node = await page.locator('button').elementHandle();
console.log('HANDLE', await node.textContent());
await page.evaluate(() => { const b = document.querySelector('button'); b.replaceWith(b.cloneNode(true)); });
try { await node.textContent(); console.log('UNEXPECTED_REBOUND'); } catch { console.log('STALE_HANDLE'); }
await node.dispose();
const choice = page.waitForEvent('filechooser');
await page.locator('input').click();
const picker = await choice;
const input = await picker.element();
console.log('CHOOSER_HANDLE', await input.getAttribute('type'));
try { await page.grantNotificationPermission(); console.log('UNEXPECTED_GRANT'); }
catch (error) { console.log('SITE_NOTIFICATIONS', error.name); }
await input.dispose();
await picker.setFiles(null);
const parent = page;
const popup = await parent.openPopupUrl('/popup-child', {timeout:10000});
await popup.waitForURL('**/popup-child');
console.log('POPUP', (await popup.title()), popup.targetId !== parent.targetId);
await closeTab(popup);"#.replace("FIXTURE_URL", &js(&format!("{}/elements", input.origin))),
            ),
            (Self::BrowsePageElements, _) => Step::final_answer(EVENTS_ANSWER).paced(4, PAUSE_MS),
            (Self::BrowseSessionOps, 0) => repl(
                "세션 파일 작업과 탭 내보내기",
                r#"await fs.mkdir('artifacts/demo/nested', {recursive:true});
const name = path.join('artifacts','demo','nested','source.txt');
await fs.writeFile(name, Buffer.from('나루'));
const info = await fs.stat(name);
await fs.access(name, fs.constants.R_OK);
console.log('FS_META', info.isFile(), info.size, (await fs.lstat('artifacts/demo')).isDirectory());
await fs.copyFile(name,'artifacts/demo/copy.txt', fs.constants.COPYFILE_EXCL);
await fs.rename('artifacts/demo/copy.txt','artifacts/demo/kept.txt');
await fs.unlink(name);
await fs.mkdir('tmp/disposable/sub',{recursive:true});
await fs.writeFile('tmp/disposable/sub/test.txt','test');
await fs.rm('tmp/disposable',{recursive:true});
await fs.rm('tmp/disposable',{force:true});
await fs.rm('tmp/disposable/missing',{force:true});
console.log('FS_RESULT', await fs.readFile('artifacts/demo/kept.txt','utf8'));
await openTab(FIXTURE_URL);
const response = await fetch('/session-info');
console.log('SITE_FETCH',response.status,(await response.json()).fixture);
try { await fetch('https://example.invalid/session-info'); console.log('UNEXPECTED'); }
catch { console.log('CROSS_ORIGIN_REFUSED'); }
const pdf = await page.pdf({path:'artifacts/proof.pdf', format:'A4',margin:{top:'4mm'}});
console.log('PDF',String.fromCharCode(...pdf.subarray(0,5)));
const rec = page.video();
rec.start({fps:3});
await sleep(750);
console.log('VIDEO',await rec.stop({path:'artifacts/proof.avi'}));"#
                    .replace("FIXTURE_URL", &js(&format!("{}/session-ops", input.origin))),
            ),
            (Self::BrowseSessionOps, _) => Step::final_answer(EVENTS_ANSWER).paced(4, PAUSE_MS),
            (Self::BrowseChooserFiles, 0) => repl(
                "파일 선택창과 세션 파일",
                format!(
                    r#"await openTab({});
const singleEvent = page.waitForEvent('filechooser', {{timeout: 8000}});
await page.locator('#single-label').click();
const single = await singleEvent;
await fs.writeFile('artifacts/chooser.txt', 'first', 'utf8');
await fs.writeFile('artifacts/chooser.txt', '나루 확인', 'utf8');
const actualText = await fs.readFile('artifacts/chooser.txt', 'utf-8');
await single.setFiles('artifacts/chooser.txt');
const chosenText = await page.locator('#single').evaluate(async e => [e.files[0].name, await e.files[0].text()]);
console.log('CHOOSER_SINGLE', single.isMultiple(), actualText, chosenText.join('|'));
const bytes = new Uint8Array([0, 127, 128, 255]);
await fs.writeFile('tmp/chooser.bin', bytes);
console.log('BYTES', Array.from(await fs.readFile('tmp/chooser.bin')).join(','));
const frame = page.frameLocator('#chooser-frame');
const multiEvent = page.waitForEvent('filechooser', {{timeout: 8000}});
await frame.locator('#multi').click();
const multi = await multiEvent;
await multi.setFiles(['artifacts/chooser.txt', 'tmp/chooser.bin']);
console.log('CHOOSER_MULTI', multi.isMultiple(), await frame.locator('#multi').evaluate(e => Array.from(e.files, f => f.name).join('|')));
const forbiddenEvent = page.waitForEvent('filechooser', {{timeout: 8000}});
await page.locator('#open-private').click();
const forbidden = await forbiddenEvent;
try {{ await forbidden.setFiles('artifacts/chooser.txt'); console.log('UNEXPECTED'); }}
catch (e) {{
  console.log('CHOOSER_DENIED', e.name, await page.locator('#private-frame').evaluate(frame => frame.contentDocument.querySelector('input').files.length));
}}
for (const op of [() => fs.readFile('artifacts/../session.json'), () => fs.writeFile('../outside.txt','refused')]) {{
  try {{ await op(); console.log('UNEXPECTED'); }} catch {{ console.log('REFUSED'); }}
}}"#,
                    js(&format!("{}/chooser-files", input.origin))
                ),
            ),
            (Self::BrowseChooserFiles, _) => Step::final_answer(EVENTS_ANSWER).paced(4, PAUSE_MS),
            (Self::BrowseUploads, 0) if input.user_text == "prepare-upload" => {
                Step::final_answer("입력 준비").paced(4, PAUSE_MS)
            }
            (Self::BrowseUploads, 0) => repl(
                "세션 파일 선택",
                format!(
                    r#"await openTab({});
const single = page.locator('#single');
await page.setInputFiles('#single', 'attachments/one.txt');
console.log('TOP', await single.evaluate(async e => [e.files[0].name, await e.files[0].text()]));
for (const paths of [['attachments/one.txt', 'artifacts/two.txt'], 'session.json', 'attachments']) {{
  try {{ await single.setInputFiles(paths); console.log('UNEXPECTED'); }}
  catch (e) {{ console.log('REFUSED', e.message); }}
}}
await single.setInputFiles(null);
console.log('CLEARED', await single.evaluate(e => e.files.length));
const outer = page.frameLocator('#outer');
const refused = outer.locator('#inner-denied').contentFrame().locator('#multi');
const nested = outer.locator('#inner-allowed').contentFrame().locator('#multi');
const paths = ['attachments/one.txt', 'artifacts/two.txt', 'tmp/three.txt'];
try {{ await refused.setInputFiles(paths); console.log('UNEXPECTED'); }}
catch (e) {{ console.log('DENIED', e.name, await refused.evaluate(e => e.files.length)); }}
await nested.setInputFiles(paths);
console.log('NESTED', await nested.evaluate(async e => Promise.all(Array.from(e.files, async f => f.name + ':' + await f.text()))));
"#,
                    js(&format!("{}/uploads", input.origin))
                ),
            ),
            (Self::BrowseUploads, _) => Step::final_answer(EVENTS_ANSWER).paced(4, PAUSE_MS),
            (Self::BrowseFrames, 0) => repl(
                "중첩 프레임 선택",
                format!(
                    r#"await openTab({});
const outer = page.frameLocator('#outer');
const inner = outer.locator('iframe').contentFrame();
const button = inner.getByRole('button', {{ name: 'Inner inner' }});
const notice = page.waitForEvent('dialog', {{ predicate: d => d.type() === 'alert', timeout: 5000 }});
await button.click();
console.log('frame dialog:', (await notice).message());
const listed = await page.frames();
console.log('frame tree:', listed.map(f => [f.name(), f.parentFrame()?.name() ?? null]));
console.log('frame read:', listed[0] === page.mainFrame(), await listed[2].locator('button').innerText());
try {{ await page.frameLocator('body').locator('p').count(); }} catch (error) {{ console.log('owner error:', error.message); }}"#,
                    js(&format!("{}/frame-tree", input.origin))
                ),
            ),
            (Self::BrowseFrames, _) => Step::final_answer(EVENTS_ANSWER).paced(4, PAUSE_MS),
            (Self::BrowseEvents, 0) => repl(
                "대화상자와 탭 붙이기",
                format!(
                    "const tab1 = await openTab({});\n\
                     const snapA = await snapshot(page);\n\
                     console.log(snapA.tree);\n\
                     await page.getByRole('button', {{ name: 'Ask' }}).click();\n\
                     console.log('tabs: ' + tabs.map(tab => tab.url()).join(' '));\n\
                     const open1 = await listBrowserTabs();\n\
                     console.log('listed: ' + open1.map(tab => tab.url).join(' '));\n\
                     const user1 = open1.find(tab => tab.url.endsWith('/user'));\n\
                     if (user1) {{\n  await attachBrowserTab(user1.targetId);\n  \
                     console.log('attached: ' + page.url());\n  await closeTab(page);\n}}\n\
                     page = tabs[0];\n\
                     console.log(await page.locator('#log').textContent());",
                    js(&format!("{}/events", input.origin))
                ),
            ),
            (Self::BrowseEvents, 1) => {
                // The buttons inside the frames, by the refs the snapshot gave them.
                let clicks: Vec<String> = ["Inner inner", "Inner cross"]
                    .iter()
                    .filter_map(|name| ref_on_line_with(input.last_result, name))
                    .map(|reference| format!("await page.locator({}).click();", js(&reference)))
                    .collect();
                repl(
                    "프레임 안의 버튼",
                    format!(
                        "{}\nawait sleep(300);\nconsole.log('frame buttons clicked: {}');",
                        clicks.join("\n"),
                        clicks.len()
                    ),
                )
            }
            (Self::BrowseEvents, _) => Step::final_answer(EVENTS_ANSWER).paced(4, PAUSE_MS),
            (Self::BrowsePopup, 0) => repl(
                "새 탭을 여는 링크",
                format!(
                    "const tab1 = await openTab({});\n\
                     await page.getByRole('link', {{ name: 'Open in a new tab' }}).click();\n\
                     for (let n = 0; n < 50 && tabs.length < 2; n++) await sleep(100);\n\
                     console.log('tabs: ' + tabs.map(tab => tab.url()).join(' '));\n\
                     console.log('page: ' + page.url());",
                    js(&format!("{}/popup", input.origin))
                ),
            ),
            (Self::BrowsePopup, _) => Step::final_answer(POPUP_ANSWER).paced(4, PAUSE_MS),
            (Self::PermWrite, 0 | 1) => {
                let session: String = input.session.chars().take(8).collect();
                let name = format!(
                    "r4-{session}-{}-{}.txt",
                    input.turn,
                    if index == 0 { 'a' } else { 'b' }
                );
                let path = std::path::Path::new(input.dir).join(name);
                call(
                    "write_file",
                    json!({"file_path": path.to_string_lossy(), "content": "Naru R4 fixture\n"}),
                )
            }
            (Self::PermWrite, _) => Step::final_answer(WRITE_ANSWER).paced(4, PAUSE_MS),
            (Self::PermConfirm, 0) => call(
                "request_action_confirmation",
                json!({"title": CONFIRM_TITLE, "message": CONFIRM_MESSAGE,
                    "artifact": {"type": "screenshot", "path": CONFIRM_SHOT,
                        "alt": "메일 초안", "caption": "보내기 직전 화면"}}),
            ),
            (Self::PermConfirm, _) => Step::final_answer(CONFIRM_ANSWER).paced(4, PAUSE_MS),
            (Self::PermAsk, 0) => call(
                "ask_user_question",
                json!({"questions": [
                    {"question": "보고서를 어떤 형식으로 만들까요?", "header": "형식",
                     "options": [
                        {"label": "문서", "description": "글 위주의 Markdown 문서"},
                        {"label": "표", "description": "항목을 표로 정리"},
                        {"label": "발표 자료", "description": "장마다 요점만"}]},
                    {"question": "무엇을 함께 넣을까요?", "header": "포함", "multiple": true,
                     "options": [
                        {"label": "요약", "description": "맨 앞에 세 줄 요약"},
                        {"label": "출처", "description": "참고한 주소 목록"},
                        {"label": "그림", "description": "화면 캡처"}]}]}),
            ),
            (Self::PermAsk, _) => Step::final_answer(ASK_ANSWER).paced(4, PAUSE_MS),
            (Self::PermState, 0) => {
                let session = std::path::Path::new(
                    quoted_after(input.prompt, "This session has a folder of its own, ")
                        .unwrap_or_default(),
                );
                let account = std::path::Path::new(
                    quoted_after(input.prompt, "The data folder of the application is ")
                        .unwrap_or_default(),
                );
                let data_dir = account.parent().unwrap_or(account);
                let write = |path: std::path::PathBuf| json!({"file_path": path.to_string_lossy(), "content": "{}"});
                let ids: Vec<String> = (1..=6).map(|step| call_id("state", step)).collect();
                Step::tool_calls(vec![
                    (
                        ids[0].as_str(),
                        "write_file",
                        write(session.join("session.json")),
                    ),
                    (
                        ids[1].as_str(),
                        "edit_file",
                        json!({"path": session.join("messages.jsonl").to_string_lossy(),
                            "edits": [], "append_text": "{}
"}),
                    ),
                    (
                        ids[2].as_str(),
                        "write_file",
                        write(account.join("agent-settings.json")),
                    ),
                    (
                        ids[3].as_str(),
                        "write_file",
                        write(account.join("runs").join("r4.jsonl")),
                    ),
                    (
                        ids[4].as_str(),
                        "write_file",
                        write(data_dir.join("r4-state.json")),
                    ),
                    (
                        ids[5].as_str(),
                        "write_file",
                        json!({"file_path": "artifacts/r4-ok.txt", "content": "ok
"}),
                    ),
                ])
                .paced(4, PAUSE_MS)
            }
            (Self::PermState, _) => Step::final_answer(STATE_ANSWER).paced(4, PAUSE_MS),
            (Self::Attach, 0) if !input.attached.files.is_empty() => {
                // Every file of the message, as the text for the model asks.
                let ids: Vec<String> = (0..input.attached.files.len())
                    .map(|file| format!("{}_{file}", call_id(self.name(), 0)))
                    .collect();
                Step::tool_calls(
                    input
                        .attached
                        .files
                        .iter()
                        .zip(&ids)
                        .map(|(path, id)| (id.as_str(), "read_file", json!({"path": path})))
                        .collect(),
                )
                .paced(4, PAUSE_MS)
            }
            (Self::Attach, _) => {
                Step::final_answer(&attach_answer(input.attached, input.results)).paced(4, PAUSE_MS)
            }
            (Self::AttachTab, 0) => {
                let ids = Value::from(input.attached.tabs.clone()).to_string();
                repl(
                    "첨부한 탭 확인",
                    format!(
                        "try {{ console.log('page: ' + page.url()); }} \
                         catch (error) {{ console.log('page: none'); }}\n\
                         for (const id of {ids}) {{\n  const tab1 = getTabByTargetId(id);\n  \
                         console.log('tab ' + id + ': ' + (tab1 ? tab1.url() : 'missing'));\n}}\n\
                         console.log('tabs: ' + tabs.length);"
                    ),
                )
            }
            (Self::AttachTab, _) => Step::final_answer(&format!(
                "{ATTACH_TAB_ANSWER}\n\n```\n{}\n```",
                input.last_result
            ))
            .paced(4, PAUSE_MS),
            // One file after the other: the second read is the one a
            // session in guard mode asks its user about.
            (Self::AttachFolder, step @ (0 | 1)) if input.folder.is_some() => {
                let (inside, outside) = folder_files(input.folder.unwrap_or_default());
                let path = if step == 0 { inside } else { outside };
                Step::tool_call(
                    &call_id(self.name(), step),
                    "read_file",
                    json!({"path": path}),
                )
                .paced(4, PAUSE_MS)
            }
            (Self::AttachFolder, _) => {
                Step::final_answer(&folder_answer(input.folder, input.turn_results))
                    .paced(4, PAUSE_MS)
            }
            (Self::RoutineNotify, _) if input.prompt.contains("<routine_instructions>") => {
                if input.ends_with_result {
                    Step::final_answer("done quietly").paced(4, PAUSE_MS)
                } else {
                    call(
                        "notify_parent",
                        json!({"message": format!("NOTIFIED {}", input.routine_question)}),
                    )
                }
            }
            (Self::RoutineHome | Self::RoutineMake, _)
                if input.prompt.contains("<routine_instructions>") =>
            {
                Step::final_answer(&format!("ROUTINE-RESULT {}", input.routine_question))
                    .paced(4, PAUSE_MS)
            }
            (Self::RoutineHome | Self::RoutineNotify | Self::RoutineMake, _)
                if input.routine_notification.is_some() =>
            {
                let line = input
                    .routine_notification
                    .unwrap_or_default()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                Step::final_answer(&format!("HOME-SAW {line}")).paced(4, PAUSE_MS)
            }
            (Self::RoutineMake, _) => {
                if input.ends_with_result {
                    Step::final_answer(&tool_result_text(input.last_result)).paced(4, PAUSE_MS)
                } else {
                    call(
                        "routine_update",
                        json!({
                            "mode": "create",
                            "name": "아침 뉴스",
                            "prompt": "오늘의 주요 뉴스를 세 줄로 정리해 줘",
                            "rrule": "FREQ=DAILY;BYHOUR=9;BYMINUTE=0",
                        }),
                    )
                }
            }
            (Self::Subagent, _) if input.prompt.contains("<subagent_instructions>") => {
                if input.user_text.starts_with("write") {
                    return if input.ends_with_result {
                        let result = tool_result_text(input.last_result);
                        let line = result.lines().next().unwrap_or_default();
                        Step::final_answer(&format!("하위 결과: {line}"))
                    } else {
                        let name = if input.user_text.starts_with("write-background") {
                            "subagent-background-note.txt"
                        } else {
                            "subagent-note.txt"
                        };
                        let path = std::path::Path::new(input.dir).join(name);
                        Step::tool_call(
                            &call_id("subagent_child", index),
                            "write_file",
                            json!({"file_path": path.to_string_lossy(), "content": "하위 메모"}),
                        )
                    };
                }
                if input.ends_with_result {
                    Step::final_answer(&format!("하위 결과: {}", input.user_text))
                } else {
                    Step::tool_call(&call_id("subagent_child", index), "get_time", json!({}))
                }
            }
            (Self::Subagent, _) if input.user_text.contains("<subagent_done task_id=") => {
                let approval = input
                    .user_text
                    .split_once("\" status=\"waiting_approval\">\n")
                    .and_then(|(_, body)| pending_subagent_approval(body));
                if let Some((task_id, request_id)) = approval {
                    if input.ends_with_result {
                        return Step::final_answer(&format!(
                            "백그라운드 승인 결과:\n{}",
                            tool_result_text(input.last_result)
                        ));
                    }
                    return Step::tool_call(
                        &call_id("subagent_background_approval", index),
                        "subagent",
                        json!({"action": "request_approval", "task_id": task_id, "request_id": request_id}),
                    );
                }
                Step::final_answer(&format!("완료 알림을 받았습니다.\n{}", input.user_text))
            }
            (Self::Subagent, _) if input.user_text.starts_with("background-approval") => {
                if input.ends_with_result {
                    Step::final_answer(&format!(
                        "부모가 승인 대기 작업을 시작했습니다.\n{}",
                        tool_result_text(input.last_result)
                    ))
                } else {
                    Step::tool_call(
                        &call_id("subagent_background", index),
                        "subagent",
                        json!({
                            "action": "spawn", "description": "백그라운드 파일 쓰기",
                            "prompt": "write-background 메모를 남겨 줘", "run_in_background": true,
                        }),
                    )
                }
            }
            (Self::Subagent, _) if input.user_text.starts_with("background-wait") => {
                let id = call_id("subagent_background", index);
                match input.turn_results {
                    [] => Step::tool_call(
                        &id,
                        "subagent",
                        json!({
                            "action": "spawn", "description": "먼저 시작한 작업",
                            "prompt": "background-wait-child 첫째", "run_in_background": true,
                        }),
                    ),
                    [_] => Step::tool_call(
                        &id,
                        "subagent",
                        json!({
                            "action": "spawn", "description": "나중에 시작한 작업",
                            "prompt": "background-wait-child 둘째", "run_in_background": true,
                        }),
                    ),
                    [first, second] => {
                        match (started_subagent_id(first), started_subagent_id(second)) {
                            (Some(first), Some(second)) => Step::tool_call(
                                &id,
                                "subagent_wait",
                                json!({"task_ids": [second, first]}),
                            ),
                            _ => Step::final_answer("백그라운드 작업 ID를 읽지 못했습니다."),
                        }
                    }
                    _ => Step::final_answer(&format!(
                        "부모가 기다린 결과:\n{}",
                        tool_result_text(input.last_result)
                    )),
                }
            }
            (Self::Subagent, _) if input.user_text.starts_with("background-notify") => {
                if input.ends_with_result {
                    Step::final_answer(&format!(
                        "부모가 백그라운드 작업을 시작했습니다.\n{}",
                        tool_result_text(input.last_result)
                    ))
                } else {
                    Step::tool_call(
                        &call_id("subagent_background", index),
                        "subagent",
                        json!({
                            "action": "spawn", "description": "완료를 알릴 작업",
                            "prompt": "background-notify-child 알림 확인", "run_in_background": true,
                        }),
                    )
                }
            }
            (Self::Subagent, _) if input.user_text.starts_with("fork-context") => {
                if input.ends_with_result {
                    Step::final_answer(&format!(
                        "부모가 분기 결과를 받았습니다.\n{}",
                        tool_result_text(input.last_result)
                    ))
                } else {
                    Step::tool_call(
                        &call_id("subagent_fork", index),
                        "subagent",
                        json!({
                            "action": "spawn", "subagent_profile": "fork_self", "description": "부모 맥락 확인",
                            "prompt": "fork-child 앞선 메시지를 확인해 줘",
                        }),
                    )
                }
            }
            (Self::Subagent, _) if input.user_text.starts_with("approve") => {
                let id = call_id("subagent", index);
                if input.ends_with_result {
                    let result = tool_result_text(input.last_result);
                    if let Some((task_id, request_id)) = pending_subagent_approval(&result) {
                        Step::tool_call(
                            &id,
                            "subagent",
                            json!({
                                "action": "request_approval", "task_id": task_id, "request_id": request_id,
                            }),
                        )
                    } else {
                        Step::final_answer(&format!("부모 요약:\n{result}"))
                    }
                } else {
                    Step::tool_call(
                        &id,
                        "subagent",
                        json!({
                            "action": "spawn", "description": "파일 쓰기", "prompt": "write 메모를 남겨 줘",
                        }),
                    )
                }
            }
            (Self::Subagent, _)
                if input.user_text.starts_with("spawn")
                    || input.user_text.starts_with("resume")
                    || input.user_text.starts_with("models") =>
            {
                if input.ends_with_result {
                    let results: Vec<_> = input
                        .results
                        .iter()
                        .map(|text| tool_result_text(text))
                        .collect();
                    Step::final_answer(&format!("부모 요약:\n{}", results.join("\n")))
                } else if input.user_text.starts_with("spawn") {
                    Step::tool_calls(vec![
                        (
                            &call_id("subagent", 0),
                            "subagent",
                            json!({
                                "action": "spawn", "description": "첫째 조사", "prompt": "첫째 주제를 조사해 줘",
                            }),
                        ),
                        (
                            &call_id("subagent", 1),
                            "subagent",
                            json!({
                                "action": "spawn", "description": "둘째 조사", "subagent_profile": "code_explorer",
                                "prompt": "둘째 주제를 조사해 줘",
                            }),
                        ),
                    ])
                } else if input.user_text.starts_with("resume") {
                    Step::tool_call(
                        &call_id("subagent", 0),
                        "subagent",
                        json!({
                            "action": "resume", "task_id": input.first_subagent_task.unwrap_or_default(),
                            "prompt": "한 줄만 더 알려 줘",
                        }),
                    )
                } else {
                    Step::tool_call(
                        &call_id("subagent", 0),
                        "subagent",
                        json!({"action": "list_models"}),
                    )
                }
            }
            (Self::Echo | Self::RoutineHome | Self::RoutineNotify | Self::Subagent, _) => {
                Step::final_answer(input.echo).paced(4, PAUSE_MS)
            }
            (Self::Fetch, _) => {
                if input.ends_with_result {
                    Step::final_answer(&fetch_answer(input.last_result)).paced(4, PAUSE_MS)
                } else {
                    call(
                        "webfetch",
                        json!({"url": format!("{}{FETCH_PATH}", input.origin)}),
                    )
                }
            }
            (Self::Artifact, _) => {
                if input.ends_with_result {
                    Step::final_answer(&artifact_answer(input.turn)).paced(4, PAUSE_MS)
                } else {
                    call(
                        "write_file",
                        json!({
                            "file_path": artifact_path(input.turn),
                            "content": format!("# 메모 {}\n", input.turn),
                        }),
                    )
                }
            }
            (Self::Visual, _) => Step::final_answer(VISUAL_ANSWER).paced(4, PAUSE_MS),
            (Self::Cite, _) => {
                if input.ends_with_result {
                    Step::final_answer(&cite_answer(input.last_result)).paced(4, PAUSE_MS)
                } else {
                    call(
                        "webfetch",
                        json!({"url": format!("{}{FETCH_PATH}", input.origin)}),
                    )
                }
            }
            (Self::History, _) => {
                if input.ends_with_result {
                    Step::final_answer(&history_answer(input.last_result)).paced(4, PAUSE_MS)
                } else {
                    call("history_search", json!({"queries": [HISTORY_QUERY]}))
                }
            }
            (Self::Notify, _) => {
                if input.ends_with_result {
                    Step::final_answer(&tool_result_text(input.last_result)).paced(4, PAUSE_MS)
                } else {
                    call(
                        "notification",
                        json!({"title": "작업 완료", "message": "보고서를 다 썼습니다."}),
                    )
                }
            }
            (Self::Skill, _) => {
                if input.ends_with_result {
                    Step::final_answer(&skill_answer(input.last_result)).paced(4, PAUSE_MS)
                } else if let Some(path) = input.skill_path {
                    call("read_file", json!({"path": path}))
                } else {
                    Step::final_answer(SKILL_NO_NOTICE).paced(4, PAUSE_MS)
                }
            }
            (Self::Mcp, _) => match input.mcp {
                // Nothing of a server is in the tool list yet: look for it.
                McpInput {
                    search: true,
                    tool: None,
                    called: false,
                    ..
                } if index == 0 => call(
                    super::super::tools::mcp::SEARCH_TOOLS,
                    json!({"query": MCP_QUERY}),
                ),
                McpInput {
                    tool: Some(tool),
                    called: false,
                    ..
                } => call(tool, json!({"text": input.mcp.text})),
                _ => Step::final_answer(&mcp_answer(input.last_result)).paced(4, PAUSE_MS),
            },
        }
    }
}

pub struct FixtureProvider {
    scenario: Scenario,
    clock: Arc<dyn Clock>,
    origin: String,
    dir: String,
}

impl FixtureProvider {
    /// `clock` is what the pauses between the pieces wait with.
    pub fn new(scenario: Scenario, clock: Arc<dyn Clock>) -> Self {
        Self {
            scenario,
            clock,
            origin: String::new(),
            dir: String::new(),
        }
    }

    /// The folder the `perm-write` scenario writes to.
    pub fn with_dir(mut self, dir: &str) -> Self {
        self.dir = dir.trim().to_owned();
        self
    }

    /// The origin of the test pages of the `browse` scenarios.
    pub fn with_origin(mut self, origin: &str) -> Self {
        self.origin = origin.trim().trim_end_matches('/').to_owned();
        self
    }
}

impl Provider for FixtureProvider {
    fn stream(
        &self,
        request: &ProviderRequest,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<Completion, ProviderError> {
        // The assistant messages since the user last spoke.
        let index = request
            .messages
            .iter()
            .rev()
            .take_while(|message| !matches!(message, ModelMessage::User { .. }))
            .filter(|message| matches!(message, ModelMessage::Assistant { .. }))
            .count();
        let last_result: String = request
            .messages
            .iter()
            .rev()
            .find_map(|message| match message {
                ModelMessage::ToolResult { content, .. } => Some(
                    content
                        .iter()
                        .filter_map(|part| match part {
                            ModelContent::Text(text) => Some(text.as_str()),
                            ModelContent::Image { .. } => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                _ => None,
            })
            .unwrap_or_default();
        let turn = request
            .messages
            .iter()
            .filter(|message| matches!(message, ModelMessage::User { .. }))
            .count();
        let text_of = |content: &[ModelContent]| -> String {
            content
                .iter()
                .filter_map(|part| match part {
                    ModelContent::Text(text) => Some(text.as_str()),
                    ModelContent::Image { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        // What was attached to the last message of the user: the text
        // about it stands right before the message, or in its place when
        // the message has no text.
        let last_user = request
            .messages
            .iter()
            .rposition(|message| matches!(message, ModelMessage::User { .. }));
        let attached = last_user
            .and_then(|last| {
                request.messages[..=last]
                    .iter()
                    .rev()
                    .map_while(|message| match message {
                        ModelMessage::User { content } => Some(text_of(content)),
                        _ => None,
                    })
                    .find_map(|text| Attached::parse(&text))
            })
            .unwrap_or_default();
        let results: Vec<String> = request
            .messages
            .iter()
            .rev()
            .map_while(|message| match message {
                ModelMessage::ToolResult { content, .. } => Some(text_of(content)),
                _ => None,
            })
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let turn_results: Vec<String> = request.messages[last_user.map_or(0, |last| last + 1)..]
            .iter()
            .filter_map(|message| match message {
                ModelMessage::ToolResult { content, .. } => Some(text_of(content)),
                _ => None,
            })
            .collect();
        // A folder stays readable for the whole conversation, so a message
        // without one goes on with the folder of an earlier one.
        let folder = request
            .messages
            .iter()
            .rev()
            .find_map(|message| match message {
                ModelMessage::User { content } => Attached::parse(&text_of(content))
                    .and_then(|attached| attached.folders.into_iter().next_back()),
                _ => None,
            });
        let echo = echo_answer(request);
        let mcp_names = request
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .filter(|name| name.starts_with("mcp__"));
        let user_text = last_user.map(|last| match &request.messages[last] {
            ModelMessage::User { content } => text_of(content),
            _ => String::new(),
        });
        if user_text.as_deref() == Some("회의록 1번에 어떤 Markdown 양식을 써야 하나요?") {
            let block = request.system_session.find("<recalled_memories>").and_then(|start| {
                let tail = &request.system_session[start..];
                let end = tail.find("</recalled_memories>")? + "</recalled_memories>".len();
                Some(&tail[..end])
            }).unwrap_or("없음");
            return Step::final_answer(&format!("회상 시험 결과 {block}")).play(self.clock.as_ref(), cancel, on_event);
        }
        if request.system_shared.starts_with("Naru episodic memory extraction.") {
            let prompt = user_text.as_deref().unwrap_or_default();
            let fact = if prompt.contains("DREAM-AUTO-") {
                let marker = (1..=5).find(|n| prompt.contains(&format!("DREAM-AUTO-{n}"))).unwrap_or(0);
                let text = if marker == 1 || marker == 2 { format!("회의록 {marker}번에 Markdown 양식을 쓴다.") } else { format!("제{marker} 프로젝트의 문서는 한글로 쓴다.") };
                return Step::final_answer(&serde_json::json!([text]).to_string()).play(self.clock.as_ref(), cancel, on_event);
            } else if prompt.contains("EPISODE-LIVE-PREFERENCE-DISABLED") {
                r#"["사용자는 일정표의 주 시작일로 일요일을 선호한다."]"#
            } else if prompt.contains("DREAM-LIVE-CALENDAR") {
                r#"["사용자는 업무 달력을 월요일부터 표시한다."]"#
            } else if prompt.contains("EPISODE-LIVE-PREFERENCE") {
                r#"["사용자는 일정표의 주 시작일로 월요일을 선호한다."]"#
            } else {
                "NONE"
            };
            return Step::final_answer(fact).play(self.clock.as_ref(), cancel, on_event);
        }
        if request.system_shared.starts_with("Naru episodic memory consolidation.") {
            let facts = user_text.as_deref().and_then(|text| serde_json::from_str::<Vec<serde_json::Value>>(text).ok()).unwrap_or_default();
            let ids: Vec<_> = facts.iter().filter(|fact| fact["text"].as_str().is_some_and(|text| text.contains("월요일"))).filter_map(|fact| fact["id"].as_str()).collect();
            let minutes: Vec<_> = facts.iter().filter(|fact| fact["text"].as_str().is_some_and(|text| text.contains("Markdown 양식"))).filter_map(|fact| fact["id"].as_str()).collect();
            let reply = if minutes.len() == 2 {
                serde_json::json!([{"topic":"문서 형식","text":"사용자는 회의록을 Markdown으로 작성한다.","source_ids":minutes}]).to_string()
            } else if ids.len() == 2 {
                serde_json::json!([{"topic":"일정표","text":"사용자는 달력과 일정표에서 한 주를 월요일부터 본다.","source_ids":ids}]).to_string()
            } else { "NONE".to_owned() };
            return Step::final_answer(&reply).play(self.clock.as_ref(), cancel, on_event);
        }
        let mcp = McpInput {
            text: user_text
                .as_deref()
                .and_then(|text| text.split_once(MCP_TEXT_MARK))
                .map_or(MCP_TEXT, |(_, text)| text),
            search: request
                .tools
                .iter()
                .any(|tool| tool.name == super::super::tools::mcp::SEARCH_TOOLS),
            tool: mcp_names
                .clone()
                .find(|name| name.ends_with("__echo"))
                .or_else(|| mcp_names.clone().next()),
            called: request.messages[last_user.map_or(0, |last| last + 1)..]
                .iter()
                .any(|message| {
                    matches!(message, ModelMessage::ToolResult { tool_name, .. }
                        if tool_name.starts_with("mcp__"))
                }),
        };
        // The notice stands after the message of the user it belongs to: look
        // at the messages of the user that end the request.
        let skill_path = request
            .messages
            .iter()
            .rev()
            .map_while(|message| match message {
                ModelMessage::User { content } => Some(text_of(content)),
                _ => None,
            })
            .find_map(|text| skill_notice_path(&text));
        let routine_question = request.messages[..last_user.map_or(0, |last| last + 1)]
            .iter()
            .rev()
            .filter_map(|message| match message {
                ModelMessage::User { content } => Some(text_of(content)),
                _ => None,
            })
            .find(|text| {
                !text.starts_with("<system_message>") && !text.starts_with("<routine_notification>")
            })
            .unwrap_or_default();
        let routine_notification = user_text
            .as_deref()
            .and_then(|text| text.strip_prefix("<routine_notification>\n"))
            .and_then(|body| body.strip_suffix("\n</routine_notification>"))
            .and_then(|body| body.lines().last()?.strip_prefix("Result: "))
            .and_then(|text| serde_json::from_str::<String>(text).ok());
        let input = StepInput {
            routine_question: routine_question.lines().next().unwrap_or_default(),
            routine_notification: routine_notification.as_deref(),
            user_text: user_text.as_deref().unwrap_or_default(),
            first_subagent_task: None,
            mcp,
            ends_with_result: matches!(
                request.messages.last(),
                Some(ModelMessage::ToolResult { .. })
            ),
            skill_path: skill_path.as_deref(),
            echo: &echo,
            origin: &self.origin,
            last_result: &last_result,
            dir: &self.dir,
            turn,
            session: &request.session_id,
            prompt: &request.system_session,
            attached: &attached,
            results: &results,
            turn_results: &turn_results,
            folder: folder.as_deref(),
        };
        let first_task = (self.scenario == Scenario::Subagent
            && input.user_text.starts_with("resume"))
        .then(|| {
            request.messages[..last_user.unwrap_or_default()]
                .iter()
                .find_map(|message| match message {
                    ModelMessage::ToolResult {
                        tool_name, content, ..
                    } if tool_name == "subagent" => {
                        let result = tool_result_text(&text_of(content));
                        let (_, attributes) = result.split_once("<subagent_result task_id=\"")?;
                        let (id, _) = attributes.split_once('"')?;
                        Some(id.to_owned())
                    }
                    _ => None,
                })
        })
        .flatten();
        let input = StepInput {
            first_subagent_task: first_task.as_deref(),
            ..input
        };
        if self.scenario == Scenario::Subagent {
            if input.prompt.contains("<subagent_instructions>")
                && input.user_text.starts_with("write-background")
                && !input.ends_with_result
                && !self.clock.sleep(5_000, cancel)
            {
                return Err(ProviderError::aborted());
            }
            if input.user_text.starts_with("fork-child") {
                let seed = request.messages.iter().find_map(|message| match message {
                    ModelMessage::User { content } => {
                        let text = text_of(content);
                        text.starts_with("fork-seed ").then_some(text)
                    }
                    _ => None,
                });
                let subagent_tool = request.tools.iter().any(|tool| tool.name == "subagent");
                let answer = format!(
                    "분기한 하위 결과: {}\nmodel: {}/{}\nsession: {}\nsubagent tool: {subagent_tool}",
                    seed.as_deref().unwrap_or("맥락 없음"),
                    request.model.provider,
                    request.model.id,
                    request.session_id,
                );
                return Step::final_answer(&answer).play(self.clock.as_ref(), cancel, on_event);
            }
            if input.prompt.contains("<subagent_instructions>")
                && input.ends_with_result
                && !input.user_text.starts_with("write")
            {
                let delay = if input.user_text.starts_with("background-notify-child") {
                    9_000
                } else if input.user_text.starts_with("background-wait-child") {
                    3_000
                } else {
                    800
                };
                if !self.clock.sleep(delay, cancel) {
                    return Err(ProviderError::aborted());
                }
            }
        }
        self.scenario
            .step(index, &input)
            .play(self.clock.as_ref(), cancel, on_event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::provider::ProviderFactory;
    use crate::agent_rt::runtime::{Command, NewSession, Runtime, RuntimeOptions};
    use crate::agent_rt::session::{ModelRef, PermissionMode, SessionStatus};
    use crate::agent_rt::test_support::{FakeClock, TestDir};
    use std::time::Duration;

    struct Factory(Scenario, Arc<FakeClock>);

    impl ProviderFactory for Factory {
        fn provider(&self, _: &ModelRef) -> Result<Arc<dyn Provider>, String> {
            Ok(Arc::new(FixtureProvider::new(self.0, self.1.clone())))
        }
    }

    struct Played {
        _root: TestDir,
        clock: Arc<FakeClock>,
        runtime: Runtime,
        dir: std::path::PathBuf,
    }

    fn start(scenario: Scenario) -> Played {
        let root = TestDir::new();
        let clock = Arc::new(FakeClock::new());
        let mut options = RuntimeOptions::new(
            root.path().join("ai"),
            Arc::new(Factory(scenario, clock.clone())),
            Arc::new(|_| {}),
        );
        options.clock = clock.clone();
        let runtime = Runtime::new(options);
        let dir = runtime
            .create_session(NewSession {
                id: "s1".into(),
                project_id: None,
                model: ModelRef {
                    provider: "openai-codex".into(),
                    id: "fixture-echo".into(),
                },
                permission_mode: Some(PermissionMode::Guard),
                final_confirm: false,
                routine_id: None,
                permission: Default::default(),
            })
            .unwrap()
            .dir;
        Played {
            _root: root,
            clock,
            runtime,
            dir,
        }
    }

    fn run(played: &Played, text: &str) -> Vec<Value> {
        played
            .runtime
            .command(
                "s1",
                Command::Prompt {
                    message: text.into(),
                },
            )
            .unwrap();
        assert!(played.runtime.wait_idle("s1", Duration::from_secs(20)));
        played.runtime.rows("s1", None, 500).unwrap().rows
    }

    fn tools(rows: &[Value]) -> Vec<(&str, bool)> {
        rows.iter()
            .filter(|row| row["role"] == "toolResult")
            .map(|row| {
                (
                    row["toolName"].as_str().unwrap(),
                    row["isError"].as_bool().unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn scenario_names_are_the_ones_of_the_contract() {
        for scenario in [
            Scenario::Tools,
            Scenario::TurnBudget,
            Scenario::Slow,
            Scenario::Fail,
            Scenario::Edit,
            Scenario::Browse,
            Scenario::BrowseTimeout,
            Scenario::BrowseBlocked,
            Scenario::BrowseEvents,
            Scenario::BrowseFrames,
            Scenario::BrowseDownloads,
            Scenario::BrowseUploads,
            Scenario::BrowseSkillScripts,
            Scenario::BrowsePageElements,
            Scenario::BrowseSessionOps,
            Scenario::BrowseChooserFiles,
            Scenario::BrowsePopup,
            Scenario::PermWrite,
            Scenario::PermConfirm,
            Scenario::PermAsk,
            Scenario::PermState,
            Scenario::Attach,
            Scenario::AttachTab,
            Scenario::AttachFolder,
            Scenario::Echo,
            Scenario::Mcp,
            Scenario::Skill,
            Scenario::Fetch,
            Scenario::History,
            Scenario::Notify,
            Scenario::RoutineMake,
            Scenario::Subagent,
            Scenario::Artifact,
            Scenario::Cite,
            Scenario::Visual,
        ] {
            assert_eq!(Scenario::parse(scenario.name()), Some(scenario));
        }
        assert_eq!(Scenario::parse("Tools"), None);
        assert_eq!(Scenario::parse(""), None);
    }

    #[test]
    fn the_tools_scenario_uses_every_tool_of_the_stage_and_ends_with_a_final_answer() {
        let played = start(Scenario::Tools);
        let rows = run(&played, "노트를 만들어 줘");
        assert_eq!(
            tools(&rows),
            [
                ("write_todos", false),
                ("write_file", false),
                ("read_file", false),
                ("get_time", false),
                ("write_todos", false),
            ]
        );
        assert_eq!(
            std::fs::read_to_string(played.dir.join(NOTE_PATH)).unwrap(),
            NOTE_CONTENT
        );
        let answers: Vec<&Value> = rows
            .iter()
            .filter(|row| row["role"] == "assistant")
            .collect();
        assert_eq!(answers.len(), 6);
        assert_eq!(answers[0]["content"][0]["type"], "thinking");
        assert_eq!(
            answers[5]["content"],
            json!([{"type": "text", "text": TOOLS_ANSWER, "phase": "final_answer"}])
        );
        // The start of the final answer is marked for the screen.
        assert_eq!(
            rows.iter()
                .filter(|row| row["event"] == "final-started")
                .count(),
            1
        );
        assert_eq!(
            played.runtime.summary("s1").unwrap().status,
            SessionStatus::Idle
        );
        // The pieces were streamed with pauses, none of them in real time.
        assert!(played.clock.sleeps().len() > 40);
        assert!(played.clock.sleeps().iter().all(|ms| *ms == PAUSE_MS));

        // A second message plays the scenario again; the note exists now.
        let rows = run(&played, "한 번 더");
        let second = tools(&rows);
        assert_eq!(second.len(), 10);
        assert_eq!(second[6], ("write_file", true));
        assert_eq!(second[7], ("read_file", false));
    }

    #[test]
    fn the_edit_scenario_changes_one_line_of_the_note() {
        let played = start(Scenario::Edit);
        std::fs::write(played.dir.join(NOTE_PATH), NOTE_CONTENT).unwrap();
        let rows = run(&played, "아무 말");
        assert_eq!(tools(&rows), [("edit_file", false)]);
        let result = rows.iter().find(|row| row["role"] == "toolResult").unwrap();
        assert_eq!(
            result["details"]["diff"],
            json!({"path": NOTE_PATH, "added": 1, "removed": 1,
                "patch": "@@ -1,3 +1,3 @@\n Naru runtime fixture\n-line two\n+line two (edited)\n line three\n"})
        );
        assert_eq!(
            std::fs::read_to_string(played.dir.join(NOTE_PATH)).unwrap(),
            "Naru runtime fixture\nline two (edited)\nline three\n"
        );
        let last = rows
            .iter()
            .rev()
            .find(|row| row["role"] == "assistant")
            .unwrap();
        assert_eq!(last["content"][0]["text"], EDIT_ANSWER);
    }

    #[test]
    fn the_slow_scenario_takes_half_a_minute_and_the_fail_scenario_ends_as_errored() {
        let played = start(Scenario::Slow);
        let rows = run(&played, "천천히");
        let answer = rows.iter().find(|row| row["role"] == "assistant").unwrap();
        assert_eq!(
            answer["content"][0]["text"],
            Scenario::slow_answer().as_str()
        );
        // About thirty seconds of pauses, none of them waited for here.
        let waited: u64 = played.clock.sleeps().iter().sum();
        assert!((29_000..=31_000).contains(&waited), "{waited}");
        assert!(played.clock.sleeps().iter().all(|ms| *ms == SLOW_PAUSE_MS));
        assert!(tools(&rows).is_empty());

        let played = start(Scenario::Fail);
        let rows = run(&played, "실패");
        let summary = played.runtime.summary("s1").unwrap();
        assert_eq!(summary.status, SessionStatus::Errored);
        assert_eq!(summary.error.as_deref(), Some(FAILURE));
        assert_eq!(played.clock.sleeps(), [2_000, 4_000, 8_000]);
        assert_eq!(
            rows.iter()
                .filter(|row| row["stopReason"] == "error")
                .count(),
            4
        );
    }

    #[test]
    fn the_browse_scenario_acts_on_what_the_snapshot_before_showed() {
        let provider = FixtureProvider::new(Scenario::Browse, Arc::new(FakeClock::new()))
            .with_origin("http://127.0.0.1:4000/");
        let code = |messages: Vec<ModelMessage>| {
            let completion = provider
                .stream(
                    &ProviderRequest {
                        session_id: "s".into(),
                        model: ModelRef {
                            provider: "openai-codex".into(),
                            id: "m".into(),
                        },
                        system_shared: String::new(),
                        system_session: String::new(),
                        messages,
                        tools: Vec::new(),
                        options: Default::default(),
                    },
                    &CancelToken::new(),
                    &mut |_| {},
                )
                .unwrap();
            completion
                .content
                .iter()
                .find_map(|part| match part {
                    AssistantContent::ToolCall {
                        name, arguments, ..
                    } => {
                        assert_eq!(name, "repl");
                        assert!(!arguments["title"].as_str().unwrap().is_empty());
                        Some(arguments["code"].as_str().unwrap().to_owned())
                    }
                    _ => None,
                })
                .unwrap_or_default()
        };
        let user = || ModelMessage::User {
            content: vec![ModelContent::Text("x".into())],
        };
        let assistant = || ModelMessage::Assistant {
            content: Vec::new(),
            provider: "p".into(),
            model: "m".into(),
            provider_data: None,
        };
        let result = |text: &str| ModelMessage::ToolResult {
            tool_call_id: "c".into(),
            tool_name: "repl".into(),
            content: vec![ModelContent::Text(text.into())],
            is_error: false,
        };
        let first = code(vec![user()]);
        assert!(first.starts_with("const tab1 = await openTab(\"http://127.0.0.1:4000/form\");"));
        assert!(first.contains("snapshot(page, { interactive: true })"));
        let snapshot = "- title: \"R3 form\" [url=http://127.0.0.1:4000/form]\n\
            - link \"Section 1\" [ref=e1]\n  - textbox \"Name\" [ref=e13]\n- button \"Send\" [ref=e14]";
        let second = code(vec![user(), assistant(), result(snapshot)]);
        assert!(second.starts_with("await page.locator(\"e13\").fill(\"Naru REPL 시험\");"));
        assert!(second.contains("page.getByRole('button', { name: \"Send\" }).click()"));
        // Without a snapshot it still names the roles.
        let blind = code(vec![user(), assistant(), result("nothing")]);
        assert!(blind.starts_with("await page.getByRole('textbox').fill("));
        let third = code(vec![
            user(),
            assistant(),
            result(""),
            assistant(),
            result(""),
        ]);
        assert!(third.contains("page.screenshot({ path: \"tmp/browse-result.png\" })"));
        assert!(third.contains("await display(shot1);"));
        // The fourth call is the answer.
        assert_eq!(
            code(vec![
                user(),
                assistant(),
                result(""),
                assistant(),
                result(""),
                assistant(),
                result("")
            ]),
            ""
        );
        assert_eq!(
            snapshot_line(snapshot, "button"),
            Some(("e14".into(), "Send".into()))
        );
        assert_eq!(
            ref_on_line_with(
                "- iframe [ref=e4]:\n  - button \"Inner inner\" [ref=f1e1]",
                "Inner inner"
            ),
            Some("f1e1".into())
        );
        assert_eq!(ref_on_line_with(snapshot, "Missing"), None);
    }

    #[test]
    fn the_permission_scenarios_take_their_folders_from_the_request() {
        let user = || ModelMessage::User {
            content: vec![ModelContent::Text("x".into())],
        };
        let assistant = || ModelMessage::Assistant {
            content: Vec::new(),
            provider: "p".into(),
            model: "m".into(),
            provider_data: None,
        };
        let calls = |provider: &FixtureProvider, messages: Vec<ModelMessage>| {
            let completion = provider
                .stream(
                    &ProviderRequest {
                        session_id: "0b9c0d7e-6f1a-4d55".into(),
                        model: ModelRef {
                            provider: "openai-codex".into(),
                            id: "m".into(),
                        },
                        system_shared: String::new(),
                        system_session: "# Working directory\n\nThis session has a folder of \
                            its own, `D:\\p\\naru\\ai\\sessions\\2026-11-13_s`, with three \
                            subfolders.\n\nThe data folder of the application is \
                            `D:\\p\\naru\\ai`."
                            .into(),
                        messages,
                        tools: Vec::new(),
                        options: Default::default(),
                    },
                    &CancelToken::new(),
                    &mut |_| {},
                )
                .unwrap();
            completion
                .content
                .into_iter()
                .filter_map(|part| match part {
                    AssistantContent::ToolCall {
                        name, arguments, ..
                    } => Some((name, arguments)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let clock = || Arc::new(FakeClock::new());
        // Two new files for every message of the user.
        let writing = FixtureProvider::new(Scenario::PermWrite, clock()).with_dir(" D:\\out ");
        let path = |calls: Vec<(String, Value)>| {
            assert_eq!(calls[0].0, "write_file");
            calls[0].1["file_path"].as_str().unwrap().to_owned()
        };
        assert_eq!(
            path(calls(&writing, vec![user()])),
            "D:\\out\\r4-0b9c0d7e-1-a.txt"
        );
        assert_eq!(
            path(calls(&writing, vec![user(), assistant()])),
            "D:\\out\\r4-0b9c0d7e-1-b.txt"
        );
        assert!(calls(&writing, vec![user(), assistant(), assistant()]).is_empty());
        assert_eq!(
            path(calls(
                &writing,
                vec![user(), assistant(), assistant(), user()]
            )),
            "D:\\out\\r4-0b9c0d7e-2-a.txt"
        );

        // The state files are named from the folders the prompt gives.
        let state = FixtureProvider::new(Scenario::PermState, clock());
        let targets: Vec<String> = calls(&state, vec![user()])
            .iter()
            .map(|(name, arguments)| {
                let path = arguments
                    .get("file_path")
                    .or_else(|| arguments.get("path"))
                    .and_then(Value::as_str)
                    .unwrap();
                format!("{name} {path}")
            })
            .collect();
        assert_eq!(
            targets,
            [
                "write_file D:\\p\\naru\\ai\\sessions\\2026-11-13_s\\session.json",
                "edit_file D:\\p\\naru\\ai\\sessions\\2026-11-13_s\\messages.jsonl",
                "write_file D:\\p\\naru\\ai\\agent-settings.json",
                "write_file D:\\p\\naru\\ai\\runs\\r4.jsonl",
                "write_file D:\\p\\naru\\r4-state.json",
                "write_file artifacts/r4-ok.txt",
            ]
        );

        let confirm = calls(
            &FixtureProvider::new(Scenario::PermConfirm, clock()),
            vec![user()],
        );
        assert_eq!(confirm[0].0, "request_action_confirmation");
        assert_eq!(confirm[0].1["artifact"]["path"], CONFIRM_SHOT);
        assert_eq!(confirm[0].1["title"], CONFIRM_TITLE);
        assert_eq!(confirm[0].1["message"], CONFIRM_MESSAGE);
        let ask = calls(
            &FixtureProvider::new(Scenario::PermAsk, clock()),
            vec![user()],
        );
        assert_eq!(ask[0].0, "ask_user_question");
        let questions = ask[0].1["questions"].as_array().unwrap();
        assert_eq!(questions.len(), 2);
        assert_eq!(questions[0].get("multiple"), None);
        assert_eq!(questions[1]["multiple"], true);
        assert_eq!(
            quoted_after("a folder `x y`, and `z`", "a folder "),
            Some("x y")
        );
        assert_eq!(quoted_after("a folder x", "a folder "), None);
        assert_eq!(quoted_after("nothing", "a folder "), None);
    }

    #[test]
    fn the_step_is_counted_from_the_last_user_message() {
        let provider = FixtureProvider::new(Scenario::Edit, Arc::new(FakeClock::new()));
        let request = |messages: Vec<ModelMessage>| ProviderRequest {
            session_id: "s".into(),
            model: ModelRef {
                provider: "openai-codex".into(),
                id: "m".into(),
            },
            system_shared: String::new(),
            system_session: String::new(),
            messages,
            tools: Vec::new(),
            options: Default::default(),
        };
        let user = || ModelMessage::User {
            content: vec![ModelContent::Text("x".into())],
        };
        let assistant = || ModelMessage::Assistant {
            content: Vec::new(),
            provider: "p".into(),
            model: "m".into(),
            provider_data: None,
        };
        let has_call = |messages: Vec<ModelMessage>| {
            provider
                .stream(&request(messages), &CancelToken::new(), &mut |_| {})
                .unwrap()
                .content
                .iter()
                .any(|part| matches!(part, AssistantContent::ToolCall { .. }))
        };
        assert!(has_call(vec![user()]));
        assert!(!has_call(vec![user(), assistant()]));
        // A new message of the user starts over.
        assert!(has_call(vec![user(), assistant(), assistant(), user()]));
    }

    #[test]
    fn the_skill_scenario_reads_the_first_skill_of_a_notice() {
        let provider = FixtureProvider::new(Scenario::Skill, Arc::new(FakeClock::new()));
        let user = |text: &str| ModelMessage::User {
            content: vec![ModelContent::Text(text.into())],
        };
        let notice = user(
            "<system_message>\nSkill documents that may apply to this task are listed below, as \
             `name: path`. If one fits, read it.\n\n\
             weekly: review: D:\\a b\\weekly\\SKILL.md\nother: D:\\x\\SKILL.md\n</system_message>",
        );
        let result = ModelMessage::ToolResult {
            tool_call_id: "c".into(),
            tool_name: "read_file".into(),
            content: vec![ModelContent::Text("가".repeat(80))],
            is_error: false,
        };
        let play = |messages: Vec<ModelMessage>| {
            provider
                .stream(&request(messages), &CancelToken::new(), &mut |_| {})
                .unwrap()
                .content
        };
        match &play(vec![user("hi"), notice.clone()])[..] {
            [AssistantContent::ToolCall {
                name, arguments, ..
            }] => {
                assert_eq!(name, "read_file");
                assert_eq!(arguments["path"], "D:\\a b\\weekly\\SKILL.md");
            }
            other => panic!("{other:?}"),
        }
        let answered = |messages: Vec<ModelMessage>| match &play(messages)[..] {
            [AssistantContent::Text { text, .. }] => text.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(answered(vec![user("hi")]), SKILL_NO_NOTICE);
        assert_eq!(
            answered(vec![user("hi"), notice, result]),
            format!("{SKILL_ANSWER}\n\n{}", "가".repeat(60))
        );
    }

    #[test]
    fn the_artifact_scenario_writes_a_note_for_each_message_and_answers_with_a_picture_and_a_link()
    {
        let played = start(Scenario::Artifact);
        let answer_of = |rows: &[Value]| -> String {
            let last = rows.iter().rfind(|row| row["role"] == "assistant").unwrap();
            last["content"][0]["text"].as_str().unwrap().to_owned()
        };
        let rows = run(&played, "하나 만들어 줘");
        assert_eq!(tools(&rows), [("write_file", false)]);
        assert_eq!(
            std::fs::read_to_string(played.dir.join("artifacts/notes-1.md")).unwrap(),
            "# 메모 1\n"
        );
        assert_eq!(
            answer_of(&rows),
            "파일을 만들었습니다.\n\n![차트](artifacts/chart.png)\n\n[notes-1.md](artifacts/notes-1.md)"
        );
        let rows = run(&played, "또 만들어 줘");
        assert_eq!(tools(&rows), [("write_file", false), ("write_file", false)]);
        assert_eq!(
            std::fs::read_to_string(played.dir.join("artifacts/notes-2.md")).unwrap(),
            "# 메모 2\n"
        );
        assert!(answer_of(&rows).ends_with("[notes-2.md](artifacts/notes-2.md)"));
        let result = rows
            .iter()
            .rfind(|row| row["role"] == "toolResult")
            .unwrap();
        assert_eq!(
            result["details"]["filesChanged"],
            json!(["artifacts/notes-2.md"])
        );
    }

    #[test]
    fn the_visual_scenario_answers_with_one_html_document_between_two_sentences() {
        let played = start(Scenario::Visual);
        let rows = run(&played, "Show a visual");
        assert!(tools(&rows).is_empty());
        let mut answers = rows.iter().filter(|row| row["role"] == "assistant");
        let answer = answers.next().unwrap();
        assert!(answers.next().is_none());
        let text = answer["content"][0]["text"].as_str().unwrap();
        let (before, rest) = text.split_once("\n\n```visual\n").unwrap();
        let (html, after) = rest.split_once("\n```\n\n").unwrap();
        assert_eq!(before, "The box below is sized by its script.");
        assert_eq!(after, "The box is 240 pixels tall.");
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.ends_with("</html>"));
        assert!(html.contains("<style>"));
        assert!(html.contains(r#".style.height = "240px";</script>"#));
    }

    #[test]
    fn the_subagent_scenario_forwards_each_approval_and_reports_the_final_result() {
        let provider = FixtureProvider::new(Scenario::Subagent, Arc::new(FakeClock::new()))
            .with_dir("D:\\out");
        let play = |user: &str, child: bool, result: Option<&str>| {
            let mut messages = vec![user_text(user)];
            if let Some(text) = result {
                messages.push(ModelMessage::ToolResult {
                    tool_call_id: "c".into(),
                    tool_name: if child { "write_file" } else { "subagent" }.into(),
                    content: vec![ModelContent::Text(text.into())],
                    is_error: false,
                });
            }
            let mut request = request(messages);
            if child {
                request.system_session = "<subagent_instructions>".into();
            }
            provider
                .stream(&request, &CancelToken::new(), &mut |_| {})
                .unwrap()
                .content
        };

        match &play("approve", false, None)[..] {
            [AssistantContent::ToolCall {
                name, arguments, ..
            }] => {
                assert_eq!(name, "subagent");
                assert_eq!(
                    arguments,
                    &json!({
                        "action": "spawn", "description": "파일 쓰기", "prompt": "write 메모를 남겨 줘",
                    })
                );
            }
            other => panic!("{other:?}"),
        }
        for request_id in ["r1", "r2"] {
            let waiting = format!(
                "<subagent_result task_id=\"child\" status=\"waiting_approval\" model=\"p/m\">\n\
                 <pending_approval request_id=\"{request_id}\">Write file.</pending_approval>\n\
                 </subagent_result>"
            );
            match &play("approve", false, Some(&waiting))[..] {
                [AssistantContent::ToolCall {
                    name, arguments, ..
                }] => {
                    assert_eq!(name, "subagent");
                    assert_eq!(
                        arguments,
                        &json!({
                            "action": "request_approval", "task_id": "child", "request_id": request_id,
                        })
                    );
                }
                other => panic!("{other:?}"),
            }
        }
        let finished = "<subagent_result task_id=\"child\" status=\"completed\" model=\"p/m\">\nDone.\n</subagent_result>";
        match &play("approve", false, Some(finished))[..] {
            [AssistantContent::Text { text, .. }] => {
                assert_eq!(text, &format!("부모 요약:\n{finished}"));
            }
            other => panic!("{other:?}"),
        }
        match &play("write 메모를 남겨 줘", true, None)[..] {
            [AssistantContent::ToolCall {
                name, arguments, ..
            }] => {
                assert_eq!(name, "write_file");
                assert_eq!(
                    arguments,
                    &json!({
                        "file_path": "D:\\out\\subagent-note.txt", "content": "하위 메모",
                    })
                );
            }
            other => panic!("{other:?}"),
        }
        match &play("write 메모를 남겨 줘", true, Some("Wrote file.\nMore."))[..] {
            [AssistantContent::Text { text, .. }] => {
                assert_eq!(text, "하위 결과: Wrote file.");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_cite_scenario_reads_a_page_and_cites_the_id_of_its_source() {
        let provider = FixtureProvider::new(Scenario::Cite, Arc::new(FakeClock::new()))
            .with_origin("http://127.0.0.1:9");
        let user = || ModelMessage::User {
            content: vec![ModelContent::Text("읽어 줘".into())],
        };
        let play = |messages: Vec<ModelMessage>| {
            provider
                .stream(&request(messages), &CancelToken::new(), &mut |_| {})
                .unwrap()
                .content
        };
        match &play(vec![user()])[..] {
            [AssistantContent::ToolCall {
                name, arguments, ..
            }] => {
                assert_eq!(name, "webfetch");
                assert_eq!(arguments["url"], "http://127.0.0.1:9/webfetch-page");
            }
            other => panic!("{other:?}"),
        }
        let result = |text: &str| ModelMessage::ToolResult {
            tool_call_id: "c".into(),
            tool_name: "webfetch".into(),
            content: vec![ModelContent::Text(text.into())],
            is_error: false,
        };
        let answered = |text: &str| match &play(vec![user(), result(text)])[..] {
            [AssistantContent::Text { text, .. }] => text.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            answered("# 제목\nSource: http://x/\nSource id: a1_b-2\n\n본문"),
            "<citation refs=\"a1_b-2\">가져온 페이지에 따르면 시험 문장입니다.</citation> 끝."
        );
        assert_eq!(
            answered("출처 줄이 없는 결과"),
            "<citation refs=\"none\">가져온 페이지에 따르면 시험 문장입니다.</citation> 끝."
        );
    }

    #[test]
    fn the_notify_fixture_shows_one_notice_and_repeats_the_result() {
        let provider = FixtureProvider::new(Scenario::Notify, Arc::new(FakeClock::new()));
        let user = ModelMessage::User {
            content: vec![ModelContent::Text("끝나면 알려 줘".into())],
        };
        let play = |messages| {
            provider
                .stream(&request(messages), &CancelToken::new(), &mut |_| {})
                .unwrap()
                .content
        };
        let call = play(vec![user.clone()]);
        match call.as_slice() {
            [AssistantContent::ToolCall {
                name, arguments, ..
            }] => {
                assert_eq!(name, "notification");
                assert_eq!(
                    arguments,
                    &json!({"title": "작업 완료", "message": "보고서를 다 썼습니다."})
                );
            }
            other => panic!("{other:?}"),
        }
        let wrapped = crate::agent_rt::tools::guard::guard_untrusted_tool_output(
            "notification",
            "c",
            "Notification shown.",
        );
        let text = tool_result_text(&wrapped);
        let answer = play(vec![
            user,
            ModelMessage::ToolResult {
                tool_call_id: "c".into(),
                tool_name: "notification".into(),
                content: vec![ModelContent::Text(wrapped)],
                is_error: false,
            },
        ]);
        match answer.as_slice() {
            [AssistantContent::Text { text: answer, .. }] => {
                assert_eq!(text, "Notification shown.");
                assert_eq!(answer, &text);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_history_scenario_searches_once_and_quotes_the_result() {
        let provider = FixtureProvider::new(Scenario::History, Arc::new(FakeClock::new()));
        let user = || ModelMessage::User {
            content: vec![ModelContent::Text("기록을 찾아 줘".into())],
        };
        let play = |messages: Vec<ModelMessage>| {
            provider
                .stream(&request(messages), &CancelToken::new(), &mut |_| {})
                .unwrap()
                .content
        };
        match &play(vec![user()])[..] {
            [AssistantContent::ToolCall {
                name, arguments, ..
            }] => {
                assert_eq!(name, "history_search");
                assert_eq!(arguments, &json!({"queries": ["나루기록시험"]}));
            }
            other => panic!("{other:?}"),
        }
        let result = ModelMessage::ToolResult {
            tool_call_id: "c".into(),
            tool_name: "history_search".into(),
            content: vec![ModelContent::Text("가".repeat(250))],
            is_error: false,
        };
        match &play(vec![user(), result])[..] {
            [AssistantContent::Text { text, .. }] => {
                assert_eq!(
                    text,
                    &format!("방문 기록을 찾았습니다.\n\n{}", "가".repeat(200))
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_history_scenario_quotes_a_wrapped_result_from_inside_its_wrapper() {
        let hits = "- 나루 문서 — https://example.com/a (last visit 2026-11-13 15:04, 2 visits)";
        let wrapped =
            crate::agent_rt::tools::guard::guard_untrusted_tool_output("history_search", "c", hits);
        assert!(wrapped.len() > hits.len() + 100);
        assert_eq!(
            history_answer(&wrapped),
            format!("{HISTORY_ANSWER}\n\n{hits}")
        );
        assert_eq!(history_answer(hits), format!("{HISTORY_ANSWER}\n\n{hits}"));
    }

    fn request(messages: Vec<ModelMessage>) -> ProviderRequest {
        ProviderRequest {
            session_id: "s".into(),
            model: ModelRef {
                provider: "openai-codex".into(),
                id: "m".into(),
            },
            system_shared: String::new(),
            system_session: String::new(),
            messages,
            tools: Vec::new(),
            options: Default::default(),
        }
    }

    fn user_text(text: &str) -> ModelMessage {
        ModelMessage::User {
            content: vec![ModelContent::Text(text.into())],
        }
    }

    /// The text a row with these attachments becomes for the model.
    fn about(items: Value, first: bool) -> String {
        let items: Vec<crate::agent_rt::attachments::StoredAttachment> =
            serde_json::from_value(items).unwrap();
        crate::agent_rt::attachments::guidance(&items, first).unwrap()
    }

    #[test]
    fn what_was_attached_is_read_back_from_the_text_about_it() {
        let text = about(
            json!([
                {"type": "tab", "id": "t1", "name": "보는 탭 & <b>", "targetId": "T1",
                    "url": "https://example.com/a?x=1&y=2", "current": true},
                {"type": "tab", "id": "t2", "name": "다른 탭", "targetId": "T2",
                    "url": "https://example.org/"},
                {"type": "tab", "id": "t3", "name": "셋째", "targetId": "T\"3",
                    "url": "https://example.net/"},
                {"type": "file", "id": "f1", "name": "a.txt", "path": "./attachments/a <1>.txt"},
                {"type": "file", "id": "f2", "name": "b.png", "path": "./attachments/b.png"},
                {"type": "directory", "id": "d1", "name": "자료", "path": "D:\\자료"},
                {"type": "selection", "id": "s1", "sourceKind": "textarea", "text": "고른\n글"},
                {"type": "selection", "id": "s2", "sourceKind": "chat", "text": "답의 구절",
                    "comment": "왜?"},
                {"type": "selection", "id": "s3", "sourceKind": "chat", "text": "둘째 구절"},
            ]),
            true,
        );
        let attached = Attached::parse(&text).unwrap();
        assert_eq!(
            attached,
            Attached {
                files: vec![
                    "./attachments/a <1>.txt".into(),
                    "./attachments/b.png".into()
                ],
                page: Some((
                    "보는 탭 & <b>".into(),
                    "https://example.com/a?x=1&y=2".into()
                )),
                tabs: vec!["T2".into(), "T\"3".into()],
                folders: vec!["D:\\자료".into()],
                selections: vec!["(textarea) 고른\n글".into()],
                annotations: vec![
                    ("답의 구절".into(), Some("왜?".into())),
                    ("둘째 구절".into(), None),
                ],
            }
        );
        assert_eq!(
            attach_answer(
                &attached,
                &[
                    "첫 줄\n둘째 줄".into(),
                    "Read image file [image/png] 2x2, 70 bytes.".into()
                ]
            ),
            format!(
                "{ATTACH_ANSWER}\n\n\
                 - file 1: ./attachments/a <1>.txt => 첫 줄\n\
                 - file 2: ./attachments/b.png => image/png\n\
                 - page: 보는 탭 & <b> https://example.com/a?x=1&y=2\n\
                 - tab 1: T2\n- tab 2: T\"3\n\
                 - folder 1: D:\\자료\n\
                 - selection 1: (textarea) 고른\n글\n\
                 - annotation 1: 답의 구절 // 왜?\n\
                 - annotation 2: 둘째 구절"
            )
        );
        // A result that came wrapped as untrusted data is read inside.
        let wrapped = crate::agent_rt::tools::guard::guard_untrusted_tool_output(
            "read_file",
            "c1",
            "안쪽 첫 줄\n둘째",
        );
        let answer = attach_answer(&attached, &[wrapped, String::new()]);
        assert!(answer.contains("- file 1: ./attachments/a <1>.txt => 안쪽 첫 줄\n"));
        assert!(answer.contains("- file 2: ./attachments/b.png => (no result)\n"));
        // Not the first message: no tab is the one the panel is beside.
        let later = Attached::parse(&about(
            json!([{"type": "tab", "id": "t1", "name": "탭", "targetId": "T1",
                "url": "https://example.com/", "current": true}]),
            false,
        ))
        .unwrap();
        assert_eq!(later.page, None);
        assert_eq!(later.tabs, ["T1"]);
        // Another message of the host, and an ordinary text.
        assert_eq!(
            Attached::parse("<system_message>\nThe active browser tab closed.\n</system_message>"),
            None
        );
        assert_eq!(Attached::parse("Files attached to this message:"), None);
        assert_eq!(
            attach_answer(&Attached::default(), &[]),
            format!("{ATTACH_ANSWER}\n")
        );
    }

    #[test]
    fn the_attach_scenario_reads_every_file_the_message_names_and_says_what_it_got() {
        use crate::agent_rt::attachments::{AttachmentInput, SelectionInput};
        use crate::agent_rt::runtime::MessageInput;
        let played = start(Scenario::Attach);
        let staging = played._root.path().join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        let stage = |name: &str, bytes: &[u8]| {
            let path = staging.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let file =
            |id: &str, name: &str, mime: &str, staged: std::path::PathBuf| AttachmentInput::File {
                id: id.into(),
                name: name.into(),
                mime_type: mime.into(),
                staged,
                pasted_text: None,
                claude_text_digest: None,
                claude_image_provenance: None,
            };
        let message = MessageInput {
            text: "이 파일들을 봐 줘".into(),
            attachments: vec![
                file(
                    "aaaaaaaaaaaa",
                    "메모.txt",
                    "text/plain",
                    stage("memo", "첫 줄\n둘째 줄\n".as_bytes()),
                ),
                file(
                    "bbbbbbbbbbbb",
                    "그림.png",
                    "image/png",
                    stage("image", &crate::file_attach::samples::png(2, 2)),
                ),
                AttachmentInput::Tab {
                    name: "다른 탭".into(),
                    url: "https://example.org/".into(),
                    target_id: "T2".into(),
                    current: false,
                },
                AttachmentInput::Selection(SelectionInput {
                    text: "고른 글".into(),
                    ..SelectionInput::default()
                }),
            ],
            notes: Vec::new(),
        };
        played
            .runtime
            .command("s1", Command::Prompt { message })
            .unwrap();
        assert!(played.runtime.wait_idle("s1", Duration::from_secs(20)));
        let rows = played.runtime.rows("s1", None, 500).unwrap().rows;
        // Both files in one message, as the text about them asks.
        assert_eq!(tools(&rows), [("read_file", false), ("read_file", false)]);
        let answers: Vec<&Value> = rows
            .iter()
            .filter(|row| row["role"] == "assistant")
            .collect();
        assert_eq!(answers.len(), 2);
        assert_eq!(answers[0]["content"].as_array().unwrap().len(), 2);
        assert_eq!(
            answers[0]["content"][1]["arguments"],
            json!({"path": "./attachments/그림.png"})
        );
        assert_eq!(
            answers[1]["content"],
            json!([{"type": "text", "phase": "final_answer", "text": format!(
                "{ATTACH_ANSWER}\n\n\
                 - file 1: ./attachments/메모.txt => 첫 줄\n\
                 - file 2: ./attachments/그림.png => image/png\n\
                 - tab 1: T2\n\
                 - selection 1: (document) 고른 글"
            )}])
        );
        assert!(played.dir.join("attachments").join("그림.png").is_file());

        // A message without attachments: nothing of the one before is read
        // again.
        let rows = run(&played, "그냥 질문");
        assert_eq!(tools(&rows).len(), 2);
        let last = rows
            .iter()
            .rev()
            .find(|row| row["role"] == "assistant")
            .unwrap();
        assert_eq!(last["content"][0]["text"], format!("{ATTACH_ANSWER}\n"));
    }

    #[test]
    fn the_attach_folder_scenario_reads_a_file_in_the_folder_and_one_beside_it() {
        use crate::agent_rt::attachments::AttachmentInput;
        use crate::agent_rt::runtime::{MessageInput, SessionSettings};
        let played = start(Scenario::AttachFolder);
        // Nobody watches this session: what it would ask about is refused.
        played
            .runtime
            .configure(
                "s1",
                ModelRef {
                    provider: "openai-codex".into(),
                    id: "fixture-echo".into(),
                },
                SessionSettings {
                    contexts: Vec::new(),
                    can_ask: false,
                    model_info: None,
                    routine: None,
                    subagent_read_only: false,
                },
            )
            .unwrap();
        let folder = played._root.path().join("자료");
        let beside = played._root.path().join("자료-beside");
        for (dir, file, text) in [
            (&folder, FOLDER_INSIDE, "폴더 안의 글\n둘째 줄"),
            (&beside, FOLDER_OUTSIDE, "폴더 밖의 글"),
        ] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(file), text).unwrap();
        }
        let last_text = |rows: &[Value]| {
            rows.iter()
                .rev()
                .find(|row| row["role"] == "assistant")
                .and_then(|row| row["content"][0]["text"].as_str())
                .unwrap()
                .to_owned()
        };
        // Without a folder there is nothing to read.
        let rows = run(&played, "폴더는?");
        assert!(tools(&rows).is_empty());
        assert_eq!(
            last_text(&rows),
            format!("{ATTACH_FOLDER_ANSWER}\n\n- folder: (none)")
        );

        let message = MessageInput {
            text: "이 폴더를 봐 줘".into(),
            attachments: vec![AttachmentInput::Directory {
                id: "d1".into(),
                name: "자료".into(),
                path: folder.clone(),
            }],
            notes: Vec::new(),
        };
        played
            .runtime
            .command("s1", Command::Prompt { message })
            .unwrap();
        assert!(played.runtime.wait_idle("s1", Duration::from_secs(20)));
        let rows = played.runtime.rows("s1", None, 500).unwrap().rows;
        // One after the other; nobody can be asked here, so the file
        // beside the folder is refused.
        assert_eq!(tools(&rows), [("read_file", false), ("read_file", true)]);
        let calls: Vec<&Value> = rows
            .iter()
            .filter(|row| row["role"] == "assistant")
            .flat_map(|row| row["content"].as_array().unwrap())
            .filter(|part| part["type"] == "toolCall")
            .map(|part| &part["arguments"]["path"])
            .collect();
        let shown = folder.to_string_lossy().into_owned();
        assert_eq!(
            calls,
            [
                &json!(format!("{shown}\\inside.txt")),
                &json!(format!("{shown}-beside\\outside.txt"))
            ]
        );
        let answer = last_text(&rows);
        let (head, outside) = answer.split_once("\n- outside: ").unwrap();
        assert_eq!(
            head,
            format!("{ATTACH_FOLDER_ANSWER}\n\n- folder: {shown}\n- inside: 폴더 안의 글")
        );
        assert!(
            !outside.is_empty() && !outside.contains("폴더 밖의 글"),
            "{outside}"
        );

        // A later message without a folder goes on with the one before.
        let rows = run(&played, "다시 읽어 줘");
        let done = tools(&rows);
        assert_eq!(done.len(), 4);
        assert_eq!(done[2], ("read_file", false));
        assert_eq!(
            folder_files("D:\\자료\\"),
            (
                "D:\\자료\\inside.txt".to_owned(),
                "D:\\자료-beside\\outside.txt".to_owned()
            )
        );
        assert_eq!(
            folder_answer(Some("D:\\자료"), &["첫 줄\n둘째".into()]),
            format!("{ATTACH_FOLDER_ANSWER}\n\n- folder: D:\\자료\n- inside: 첫 줄\n- outside: (no result)")
        );
    }

    #[test]
    fn the_attach_tab_scenario_looks_at_page_and_at_every_tab_the_message_names() {
        let provider = FixtureProvider::new(Scenario::AttachTab, Arc::new(FakeClock::new()));
        let stream = |messages: Vec<ModelMessage>| {
            provider
                .stream(&request(messages), &CancelToken::new(), &mut |_| {})
                .unwrap()
                .content
        };
        let named = about(
            json!([
                {"type": "tab", "id": "t1", "name": "보는 탭", "targetId": "T1",
                    "url": "https://example.com/a", "current": true},
                {"type": "tab", "id": "t2", "name": "다른 탭", "targetId": "T2",
                    "url": "https://example.org/"},
            ]),
            false,
        );
        let first = stream(vec![user_text(&named), user_text("이 탭들은?")]);
        let AssistantContent::ToolCall {
            name, arguments, ..
        } = &first[0]
        else {
            panic!("the first step is a tool call");
        };
        assert_eq!(name, "repl");
        let code = arguments["code"].as_str().unwrap();
        assert!(code.starts_with("try { console.log('page: ' + page.url()); }"));
        assert!(code.contains("for (const id of [\"T1\",\"T2\"]) {"));
        assert!(code.contains("const tab1 = getTabByTargetId(id);"));
        assert!(code.ends_with("console.log('tabs: ' + tabs.length);"));
        // Without a tab in the message only `page` is looked at.
        let bare = stream(vec![user_text("탭 없이")]);
        let AssistantContent::ToolCall { arguments, .. } = &bare[0] else {
            panic!("the first step is a tool call");
        };
        assert!(arguments["code"]
            .as_str()
            .unwrap()
            .contains("for (const id of []) {"));
        // The answer carries what the code printed.
        let printed = "page: https://example.com/a\ntab T1: https://example.com/a\ntabs: 2";
        let last = stream(vec![
            user_text(&named),
            user_text("이 탭들은?"),
            ModelMessage::Assistant {
                content: Vec::new(),
                provider: "p".into(),
                model: "m".into(),
                provider_data: None,
            },
            ModelMessage::ToolResult {
                tool_call_id: "c".into(),
                tool_name: "repl".into(),
                content: vec![ModelContent::Text(printed.into())],
                is_error: false,
            },
        ]);
        assert_eq!(
            last,
            [AssistantContent::final_answer(format!(
                "{ATTACH_TAB_ANSWER}\n\n```\n{printed}\n```"
            ))]
        );
    }
}
