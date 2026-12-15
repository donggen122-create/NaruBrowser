use super::*;
use crate::agent_rt::attachments::{AttachmentInput, FileAttachment, StoredAttachment};
use crate::agent_rt::permission::NO_KNOWN_FOLDERS;
use crate::agent_rt::prompt::ContextFile;
use crate::agent_rt::provider::scripted::{ScriptedFactory, ScriptedProvider, Step};
use crate::agent_rt::provider::{openai, ModelContent, ModelMessage};
use crate::agent_rt::runtime::{
    Command, MessageInput, NewSession, Runtime, RuntimeOptions, SessionSettings,
};
use crate::agent_rt::session::PermissionMode;
use crate::agent_rt::test_support::{FakeClock, SeqIds, TestDir};
use crate::agent_rt::tools::{Tool, ToolContext, ToolOutput};
use crate::agent_rt::transcript::{self, UserMessageMetadataRow};
use serde_json::{json, Value};
use std::sync::{mpsc, Arc};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(10);

fn model() -> ModelRef {
    ModelRef {
        provider: "scripted".into(),
        id: "gpt-5.5".into(),
    }
}

fn options(account: &Path, provider: &Arc<ScriptedProvider>) -> RuntimeOptions {
    let mut options = RuntimeOptions::new(
        account.to_owned(),
        Arc::new(ScriptedFactory::new(Arc::clone(provider))),
        Arc::new(|_| {}),
    );
    options.clock = Arc::new(FakeClock::new());
    options.ids = Arc::new(SeqIds::default());
    options.known_folders = NO_KNOWN_FOLDERS.clone();
    options
}

fn new_session(id: &str, mode: PermissionMode) -> NewSession {
    NewSession {
        id: id.into(),
        project_id: None,
        model: model(),
        permission_mode: Some(mode),
        final_confirm: true,
        routine_id: None,
        permission: Default::default(),
    }
}

fn prompt(runtime: &Runtime, id: &str, message: impl Into<MessageInput>) {
    runtime
        .command(
            id,
            Command::Prompt {
                message: message.into(),
            },
        )
        .unwrap();
}

fn tool_text(request: &ProviderRequest, id: &str) -> (String, bool) {
    request
        .messages
        .iter()
        .find_map(|message| match message {
            ModelMessage::ToolResult {
                tool_call_id,
                content,
                is_error,
                ..
            } if tool_call_id == id => Some((
                content
                    .iter()
                    .filter_map(|part| match part {
                        ModelContent::Text(text) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                *is_error,
            )),
            _ => None,
        })
        .expect("tool result")
}

struct LaterTool;

impl Tool for LaterTool {
    fn name(&self) -> &str {
        "added_after_fork"
    }

    fn description(&self) -> &str {
        "A newly registered tool."
    }

    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }

    fn execute(&self, _: &Value, _: &ToolContext<'_>) -> Result<ToolOutput, String> {
        Ok(ToolOutput::text("ran the newly registered tool"))
    }
}

#[test]
fn a_fork_replays_parent_input_and_keeps_its_tools_and_session_local_after_restart() {
    let root = TestDir::new();
    let data = root.path().join("naru");
    let account = data.join("ai");
    let staged = data.join("ai-staging").join("upload").join("notes.txt");
    fs::create_dir_all(staged.parent().unwrap()).unwrap();
    fs::write(&staged, b"original file").unwrap();

    let scripted = ScriptedProvider::new(vec![
        Step::tool_call("earlier", "get_time", json!({})),
        Step::tool_call(
            "spawn-call",
            subagent::NAME,
            json!({
                "action": "spawn",
                "subagent_profile": "fork_self",
                "description": "Inspect fork snapshot",
                "prompt": "inspect inherited data"
            }),
        ),
    ]);
    let (tx, rx) = mpsc::channel();
    let mut opts = options(&account, &scripted);
    opts.subagent = Some(Arc::new(move |session_id, call_id, action, cancel| {
        let subagent::Action::Spawn { profile, .. } = action else {
            panic!("expected only the parent's spawn");
        };
        tx.send((session_id.to_owned(), call_id.to_owned(), profile))
            .unwrap();
        cancel.wait();
        Err("stopped test parent".into())
    }));
    let runtime = Runtime::new(opts);
    let parent = runtime
        .create_session(new_session("parent", PermissionMode::FullAccess))
        .unwrap();
    let parent_record = runtime.session_record("parent", None).unwrap();
    let child = runtime
        .create_session_with_parent(
            new_session("child", PermissionMode::FullAccess),
            Some(("parent".into(), parent_record.cwd.clone())),
        )
        .unwrap();
    let shared_file = PathBuf::from(&parent_record.cwd).join("shared.txt");
    let explorer = runtime
        .create_session_with_parent(
            new_session("explorer", PermissionMode::Guard),
            Some(("parent".into(), parent_record.cwd)),
        )
        .unwrap();

    prompt(
        &runtime,
        "parent",
        MessageInput {
            text: "Please keep the notes.".into(),
            attachments: vec![AttachmentInput::File {
                id: "upload".into(),
                name: "notes.txt".into(),
                mime_type: "text/plain".into(),
                staged,
                pasted_text: None,
                claude_text_digest: None,
                claude_image_provenance: None,
            }],
            notes: Vec::new(),
        },
    );
    assert_eq!(
        rx.recv_timeout(WAIT).unwrap(),
        (
            "parent".into(),
            "spawn-call".into(),
            subagent::Profile::ForkSelf
        )
    );
    assert!(runtime
        .seed_subagent_fork("parent", "child", "other-call")
        .is_err());
    let attachment = fs::read_dir(parent.dir.join("attachments"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .file_name();
    fs::write(
        parent.dir.join("attachments/after-cut.txt"),
        b"unreferenced",
    )
    .unwrap();
    runtime
        .seed_subagent_fork("parent", "child", "spawn-call")
        .unwrap();
    assert!(runtime
        .seed_subagent_fork("parent", "child", "spawn-call")
        .is_err());
    let parent_transcript = parent.dir.join(transcript::FILE_NAME);
    let bytes_before_child = fs::read(&parent_transcript).unwrap();
    fs::write(
        parent.dir.join("attachments").join(&attachment),
        b"changed by parent",
    )
    .unwrap();
    assert_eq!(
        fs::read(child.dir.join("attachments").join(&attachment)).unwrap(),
        b"original file"
    );
    assert!(!child.dir.join("attachments/after-cut.txt").exists());

    let parent_write = parent.dir.join("artifacts/must-stay-absent.txt");
    scripted.push(Step::tool_calls(vec![
        ("ask", tools::ASK_USER_QUESTION, json!({})),
        ("nested", subagent::NAME, json!({})),
        ("wait", subagent::WAIT_NAME, json!({})),
        ("confirm", tools::REQUEST_ACTION_CONFIRMATION, json!({})),
        (
            "parent-write",
            "write_file",
            json!({"file_path": parent_write, "content": "denied"}),
        ),
        (
            "child-write",
            "write_file",
            json!({"file_path": "./artifacts/own.txt", "content": "owned"}),
        ),
        (
            "shared-write",
            "write_file",
            json!({"file_path": "shared.txt", "content": "shared work"}),
        ),
    ]));
    scripted.push(Step::final_answer("child done"));
    prompt(&runtime, "child", "inspect inherited data");
    assert!(runtime.wait_idle("child", WAIT));
    let requests = scripted.requests();
    let parent_request = &requests[1];
    let child_request = &requests[2];
    assert_eq!(child_request.session_id, "parent");
    assert_eq!(
        child_request.options.turn_state_session_id.as_deref(),
        Some("child")
    );
    assert_eq!(child_request.model, parent_request.model);
    assert_eq!(child_request.system_shared, parent_request.system_shared);
    assert_eq!(child_request.system_session, parent_request.system_session);
    assert_eq!(child_request.tools, parent_request.tools);
    assert_eq!(
        openai::cache_session(child_request),
        openai::cache_session(parent_request)
    );
    let prefix = parent_request.messages.len();
    assert_eq!(
        &child_request.messages[..prefix],
        parent_request.messages.as_slice()
    );
    assert_eq!(child_request.messages.len(), prefix + 2);
    let ModelMessage::User { content } = &child_request.messages[prefix] else {
        panic!("expected the directive after the inherited history");
    };
    assert!(matches!(&content[..], [ModelContent::Text(text)] if
        text.starts_with("<system_message>\nAn agent in another conversation")));
    assert!(
        matches!(&child_request.messages[prefix + 1], ModelMessage::User { content }
        if content == &[ModelContent::Text("inspect inherited data".into())])
    );

    let child_follow_up = &requests[3];
    for (id, name) in [
        ("ask", tools::ASK_USER_QUESTION),
        ("nested", subagent::NAME),
        ("wait", subagent::WAIT_NAME),
        ("confirm", tools::REQUEST_ACTION_CONFIRMATION),
    ] {
        assert_eq!(
            tool_text(child_follow_up, id),
            (format!("Subagents cannot use {name}."), true)
        );
    }
    assert!(tool_text(child_follow_up, "parent-write").1);
    assert!(!tool_text(child_follow_up, "child-write").1);
    assert!(!tool_text(child_follow_up, "shared-write").1);
    assert_eq!(fs::read(shared_file).unwrap(), b"shared work");
    assert!(!parent_write.exists());
    assert_eq!(
        fs::read(child.dir.join("artifacts/own.txt")).unwrap(),
        b"owned"
    );
    assert_eq!(fs::read(&parent_transcript).unwrap(), bytes_before_child);

    scripted.push(Step::final_answer("explorer done"));
    prompt(&runtime, "explorer", "independent request");
    assert!(runtime.wait_idle("explorer", WAIT));
    let requests = scripted.requests();
    let explorer_request = requests.last().unwrap();
    assert_eq!(explorer_request.session_id, "explorer");
    assert_eq!(explorer_request.messages.len(), 1);
    assert!(explorer_request
        .system_session
        .contains("<subagent_instructions>"));
    assert!(!explorer.dir.join("attachments").join(&attachment).exists());

    runtime.command("parent", Command::Abort).unwrap();
    assert!(runtime.wait_idle("parent", WAIT));
    drop(runtime);

    let scripted = ScriptedProvider::new(vec![
        Step::tool_calls(vec![
            ("again", subagent::NAME, json!({})),
            ("new", "added_after_fork", json!({})),
            (
                "parent-write-again",
                "write_file",
                json!({"file_path": parent_write, "content": "denied"}),
            ),
        ]),
        Step::final_answer("child resumed"),
    ]);
    let mut opts = options(&account, &scripted);
    opts.extra_tools.push(Arc::new(LaterTool));
    let runtime = Runtime::new(opts);
    runtime
        .configure(
            "child",
            ModelRef {
                id: "different".into(),
                ..model()
            },
            SessionSettings {
                contexts: vec![ContextFile {
                    path: "changed.md".into(),
                    description: "changed context".into(),
                    text: "new instructions".into(),
                }],
                ..SessionSettings::default()
            },
        )
        .unwrap();
    prompt(&runtime, "child", "continue after reopening");
    assert!(runtime.wait_idle("child", WAIT));
    let requests = scripted.requests();
    let reopened = &requests[0];
    assert_eq!(reopened.session_id, "parent");
    assert_eq!(
        reopened.options.turn_state_session_id.as_deref(),
        Some("child")
    );
    assert_eq!(reopened.model, parent_request.model);
    assert_eq!(reopened.system_shared, parent_request.system_shared);
    assert_eq!(reopened.system_session, parent_request.system_session);
    assert_eq!(reopened.tools, parent_request.tools);
    assert_eq!(
        &reopened.messages[..prefix],
        parent_request.messages.as_slice()
    );
    assert_eq!(
        tool_text(&requests[1], "again"),
        ("Subagents cannot use subagent.".into(), true)
    );
    assert_eq!(
        tool_text(&requests[1], "new"),
        ("Tool added_after_fork not found".into(), true)
    );
    assert!(tool_text(&requests[1], "parent-write-again").1);
    assert!(!parent_write.exists());
}

#[test]
fn only_eligible_session_files_referenced_by_the_history_are_copied() {
    let root = TestDir::new();
    let parent = root.path().join("parent");
    let child = root.path().join("child");
    for folder in [&parent, &child] {
        fs::create_dir_all(folder.join("attachments")).unwrap();
    }
    for (name, text) in [
        ("note.txt", "attachment"),
        ("extra.txt", "unused"),
        ("secret.dpapi", "protected"),
    ] {
        fs::write(parent.join("attachments").join(name), text).unwrap();
    }

    let metadata = |path: &str| {
        StoredAttachment::Known(Attachment::File(FileAttachment {
            id: path.into(),
            name: path.into(),
            mime_type: "text/plain".into(),
            path: path.into(),
            size: 0,
            pasted_text: None,
            claude_text_digest: None,
            claude_image_provenance: None,
        }))
    };
    let rows = [StoredRow {
        id: 0,
        row: Row::UserMessageMetadata(UserMessageMetadataRow {
            timestamp: 1,
            attachments: vec![
                metadata("./attachments/note.txt"),
                metadata("attachments/secret.dpapi"),
                metadata("attachments/../../outside.txt"),
            ],
        }),
    }];
    let HistorySnapshot { bytes, files } =
        history(&rows, 2, INSTRUCTIONS_KIND, INSTRUCTIONS).unwrap();
    assert_eq!(
        files,
        [PathBuf::from("attachments").join("note.txt")]
            .into_iter()
            .collect()
    );
    assert!(!String::from_utf8(bytes).unwrap().contains("secret.dpapi"));

    let copied = CopiedFiles::from_history(&parent, &child, &files).unwrap();
    assert_eq!(
        fs::read(child.join("attachments/note.txt")).unwrap(),
        b"attachment"
    );
    assert!(!child.join("attachments/extra.txt").exists());
    assert!(!child.join("attachments/secret.dpapi").exists());
    drop(copied);
    assert!(!child.join("attachments/note.txt").exists());
}
