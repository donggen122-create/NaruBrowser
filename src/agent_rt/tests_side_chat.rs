use super::*;
use crate::agent_rt::attachments::AttachmentInput;
use crate::agent_rt::events::EventKind;
use crate::agent_rt::permission::NO_KNOWN_FOLDERS;
use crate::agent_rt::provider::scripted::{Gate, ScriptedFactory, ScriptedProvider, Step};
use crate::agent_rt::provider::{openai, ModelContent, ModelMessage};
use crate::agent_rt::runtime::{
    BranchError, BranchRequest, Command, MessageInput, NewSession, Runtime, RuntimeError,
    RuntimeOptions,
};
use crate::agent_rt::session::{ModelRef, PermissionMode, SessionStatus, SuspensionKind};
use crate::agent_rt::test_support::{FakeClock, SeqIds, TestDir};
use crate::agent_rt::tools::{self, subagent};
use crate::agent_rt::transcript::{self, ContentPart, ToolResultRow};
use crate::agent_rt::{OptionsPatch, ThinkingLevel};
use serde_json::json;
use std::fs;
use std::path::Path;
use std::sync::{mpsc, Arc};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(10);

#[test]
fn a_side_chat_snapshot_omits_unanswered_calls_without_losing_finished_siblings() {
    let call = |id: &str| AssistantContent::ToolCall {
        id: id.into(),
        name: "read_file".into(),
        arguments: json!({"file_path": "notes.txt"}),
    };
    let rows = [
        Row::Assistant(AssistantRow {
            timestamp: 1,
            content: vec![
                AssistantContent::text("I will check the files."),
                call("finished"),
                call("still-running"),
            ],
            stop_reason: StopReason::ToolUse,
            error_message: None,
            provider: "openai-codex".into(),
            model: "gpt-5.5".into(),
            usage: None,
            provider_data: Some(json!([{"type": "function_call", "call_id": "still-running"}])),
        }),
        Row::ToolResult(ToolResultRow {
            timestamp: 2,
            tool_call_id: "finished".into(),
            tool_name: "read_file".into(),
            content: vec![ContentPart::text("File data")],
            details: json!(null),
            is_error: false,
            timing: None,
        }),
    ]
    .into_iter()
    .enumerate()
    .map(|(id, row)| StoredRow { id: id as u64, row })
    .collect::<Vec<_>>();

    let snapshot = settled_history(&rows);
    assert_eq!(snapshot.len(), 2);
    let Row::Assistant(reply) = &snapshot[0].row else {
        panic!("expected an assistant message");
    };
    assert_eq!(
        reply.content,
        [
            AssistantContent::text("I will check the files."),
            call("finished")
        ]
    );
    assert!(reply.provider_data.is_none());
    assert_eq!(snapshot[1].row, rows[1].row);
}

fn model() -> ModelRef {
    ModelRef {
        provider: "scripted".into(),
        id: "gpt-5.5".into(),
    }
}

fn options(account: &Path, scripted: &Arc<ScriptedProvider>) -> RuntimeOptions {
    let mut options = RuntimeOptions::new(
        account.to_owned(),
        Arc::new(ScriptedFactory::new(Arc::clone(scripted))),
        Arc::new(|_| {}),
    );
    options.clock = Arc::new(FakeClock::new());
    options.ids = Arc::new(SeqIds::default());
    options.known_folders = NO_KNOWN_FOLDERS.clone();
    options.subagent = Some(Arc::new(|_, _, _, _| {
        panic!("no subagent may run in a side chat")
    }));
    options
}

fn session(id: &str) -> NewSession {
    NewSession {
        id: id.into(),
        project_id: Some("project".into()),
        model: model(),
        permission_mode: Some(PermissionMode::Guard),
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

#[test]
fn a_side_chat_uses_its_snapshot_and_accepts_direct_confirmation_while_parent_runs() {
    let root = TestDir::new();
    let data = root.path().join("naru");
    let account = data.join("ai");
    let staged = data.join("ai-staging/upload/notes.txt");
    fs::create_dir_all(staged.parent().unwrap()).unwrap();
    fs::write(&staged, b"old attachment").unwrap();
    let hold_parent = Gate::new();
    let scripted = ScriptedProvider::new(vec![
        Step::final_answer("completed parent reply"),
        Step::text("live parent text").gated_at_end(&hold_parent),
        Step::tool_call(
            "confirm-side",
            tools::REQUEST_ACTION_CONFIRMATION,
            json!({"title": "Confirm local edit", "message": "Change the shared notes."}),
        ),
        Step::final_answer("completed side reply"),
    ]);
    let (tx, rx) = mpsc::channel();
    let mut opts = options(&account, &scripted);
    opts.sink = Arc::new(move |event| {
        if let EventKind::SessionSuspended {
            kind,
            suspension_id,
            ..
        } = event.kind
        {
            let _ = tx.send((event.session_id, kind, suspension_id));
        }
    });
    let runtime = Runtime::new(opts);
    let parent = runtime.create_session(session("parent")).unwrap();
    let side = runtime
        .create_session(NewSession {
            model: ModelRef {
                id: "old-model".into(),
                ..model()
            },
            permission_mode: Some(PermissionMode::ReadOnly),
            final_confirm: false,
            ..session("side")
        })
        .unwrap();
    runtime
        .update_model_options(
            "parent",
            OptionsPatch {
                thinking_level: Some(Some(ThinkingLevel::Medium)),
                fast_mode: Some(Some(true)),
            },
        )
        .unwrap();

    prompt(
        &runtime,
        "parent",
        MessageInput {
            text: "Original parent request".into(),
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
    assert!(runtime.wait_idle("parent", WAIT));
    prompt(&runtime, "parent", "Parent follow-up already sent");
    hold_parent.wait_reached();
    runtime
        .command(
            "parent",
            Command::Queue {
                message: "Parent-only queued text".into(),
            },
        )
        .unwrap();
    let parent_before = fs::read(parent.dir.join(transcript::FILE_NAME)).unwrap();

    runtime.seed_side_chat("parent", "side").unwrap();
    assert!(runtime.seed_side_chat("parent", "side").is_err());
    {
        let record = runtime.session_record("side", None).unwrap();
        let origin = runtime.session_record("parent", None).unwrap();
        assert_eq!(record.side_chat_parent_id.as_deref(), Some("parent"));
        assert!(record.parent_id.is_none());
        assert_eq!(record.cwd, origin.cwd);
        assert_eq!(record.permission_mode, origin.permission_mode);
        assert_eq!(record.thinking_level, origin.thinking_level);
        assert_eq!(record.fast_mode, origin.fast_mode);
        assert!(record.queued_messages.is_empty());
    }
    let attachment = fs::read_dir(parent.dir.join("attachments"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .file_name();
    fs::write(
        parent.dir.join("attachments").join(&attachment),
        b"new parent attachment",
    )
    .unwrap();
    assert_eq!(
        fs::read(side.dir.join("attachments").join(attachment)).unwrap(),
        b"old attachment"
    );
    assert!(matches!(
        runtime.branch_session(
            "side",
            0,
            BranchRequest {
                new_id: "forbidden",
                project_id: Some("project"),
                parent_title: "Side chat",
            }
        ),
        Err(RuntimeError::Branch(BranchError::SideChat))
    ));

    prompt(&runtime, "side", "Question for the side chat");
    let (id, kind, suspension) = rx.recv_timeout(WAIT).unwrap();
    assert_eq!(id, "side");
    assert_eq!(kind, SuspensionKind::ActionConfirmation);
    assert_eq!(
        runtime.summary("parent").unwrap().status,
        SessionStatus::Running
    );
    runtime
        .resolve_suspension("side", &suspension, &json!({"verdict": "confirm"}))
        .unwrap();
    assert!(runtime.wait_idle("side", WAIT));
    let requests = scripted.requests();
    let parent_request = &requests[1];
    let side_request = &requests[2];
    let inherited = parent_request.messages.len();
    assert_eq!(
        &side_request.messages[..inherited],
        parent_request.messages.as_slice()
    );
    assert!(
        matches!(&side_request.messages[inherited], ModelMessage::User { content }
        if matches!(content.as_slice(), [ModelContent::Text(text)] if text.contains("<sidechat_directive>")))
    );
    assert_eq!(side_request.messages.len(), inherited + 2);
    assert_eq!(side_request.model, parent_request.model);
    assert_eq!(side_request.session_id, "parent");
    assert_eq!(
        side_request.options.turn_state_session_id.as_deref(),
        Some("side")
    );
    assert_eq!(
        openai::cache_session(side_request),
        openai::cache_session(parent_request)
    );
    assert!(side_request
        .system_session
        .contains(&side.dir.display().to_string()));
    let has = |name: &str| side_request.tools.iter().any(|spec| spec.name == name);
    assert!(has(tools::ASK_USER_QUESTION));
    assert!(has(tools::REQUEST_ACTION_CONFIRMATION));
    assert!(!has(subagent::NAME));
    assert!(!has(subagent::WAIT_NAME));
    assert_eq!(
        fs::read(parent.dir.join(transcript::FILE_NAME)).unwrap(),
        parent_before
    );
    assert_eq!(runtime.summary("parent").unwrap().queued.len(), 1);

    runtime.command("parent", Command::Abort).unwrap();
    assert!(runtime.wait_idle("parent", WAIT));
    drop(runtime);

    let scripted = ScriptedProvider::new(vec![Step::final_answer("later side reply")]);
    let runtime = Runtime::new(options(&account, &scripted));
    prompt(&runtime, "side", "Follow-up after restarting");
    assert!(runtime.wait_idle("side", WAIT));
    let requests = scripted.requests();
    assert_eq!(requests[0].session_id, "parent");
    assert_eq!(requests[0].system_shared, side_request.system_shared);
    assert_eq!(
        &requests[0].messages[..inherited],
        parent_request.messages.as_slice()
    );
    assert!(!requests[0]
        .tools
        .iter()
        .any(|spec| spec.name == subagent::NAME));
}
