//! Tests of what a message carries besides its text
//! (docs/CEF_R5_CONTEXT.md, 11): the row before the user row, the files in
//! `attachments`, the tab table, the folders a session may read, and the
//! same for a message that waits in a queue.

use super::super::attachments::{
    AttachmentError, AttachmentInput, SelectionInput, SourceKind, MAX_ATTACHMENTS,
};
use super::super::runtime::{MessageInput, MAX_MESSAGE_CHARS};
use super::*;
use std::path::Path;

/// Puts an upload where a host keeps it until its message is sent.
fn stage(root: &TestDir, id: &str, name: &str, bytes: &[u8]) -> PathBuf {
    let dir = root
        .path()
        .join("profile")
        .join("naru")
        .join("ai-staging")
        .join(id);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn file(id: &str, name: &str, staged: &Path) -> AttachmentInput {
    AttachmentInput::File {
        id: id.into(),
        name: name.into(),
        mime_type: "text/plain".into(),
        staged: staged.to_owned(),
        pasted_text: None,
        claude_text_digest: None,
        claude_image_provenance: None,
    }
}

fn tab(target: &str, url: &str, current: bool) -> AttachmentInput {
    AttachmentInput::Tab {
        name: format!("탭 {target}"),
        url: url.into(),
        target_id: target.into(),
        current,
    }
}

fn selection(source: SourceKind, text: &str, comment: Option<&str>) -> AttachmentInput {
    AttachmentInput::Selection(SelectionInput {
        source_kind: source,
        text: text.into(),
        comment: comment.map(str::to_owned),
        ..SelectionInput::default()
    })
}

fn folder(path: &Path) -> AttachmentInput {
    AttachmentInput::Directory {
        id: "d1".into(),
        name: String::new(),
        path: path.to_owned(),
    }
}

fn message(text: &str, attachments: Vec<AttachmentInput>) -> MessageInput {
    MessageInput {
        text: text.into(),
        attachments,
        notes: Vec::new(),
    }
}

fn prompt(harness: &Harness, id: &str, text: &str, attachments: Vec<AttachmentInput>) {
    harness
        .send(
            id,
            Command::Prompt {
                message: message(text, attachments),
            },
        )
        .unwrap();
    harness.wait(id);
}

fn stored(dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(dir.join("session.json")).unwrap()).unwrap()
}

/// The last message of a request, when it is the text about attachments.
fn last_guidance(messages: &[ModelMessage]) -> String {
    let texts = user_texts(messages);
    let last = texts.last().unwrap();
    assert!(
        last.starts_with("user:<system_message>\n"),
        "the last message is not about attachments: {last}"
    );
    last["user:".len()..].to_owned()
}

#[test]
fn what_is_attached_is_a_row_right_before_the_user_row_and_a_message_of_its_own() {
    let root = TestDir::new();
    let content = "첫 줄\n둘째 줄\n";
    let staged = stage(&root, "a3f09c12e7b4", "메모.txt", content.as_bytes());
    let harness = Harness::at(
        root,
        vec![
            Step::tool_call("c1", "read_file", json!({"path": "./attachments/메모.txt"})),
            Step::text("읽었습니다"),
            Step::text("둘째 답"),
        ],
        |_| {},
    );
    let dir = harness.session("s1");
    prompt(
        &harness,
        "s1",
        "이걸 봐 줘",
        vec![
            file("a3f09c12e7b4", "메모.txt", &staged),
            tab("T1", "https://example.com/a?utm_source=x", true),
            selection(SourceKind::Document, "고른 글", None),
        ],
    );
    let rows = harness.rows("s1");
    assert_eq!(
        shape(&rows),
        [
            "turn-lifecycle:start",
            "user-message-metadata",
            "user",
            "assistant",
            "toolResult",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
    assert_eq!(
        rows[1],
        json!({"role": "user-message-metadata", "id": rows[1]["id"],
        "timestamp": rows[1]["timestamp"], "attachments": [
            {"type": "file", "id": "a3f09c12e7b4", "name": "메모.txt",
                "mimeType": "text/plain", "path": "./attachments/메모.txt",
                "size": content.len()},
            {"type": "tab", "id": "id1", "name": "탭 T1",
                "url": "https://example.com/a?utm_source=x", "targetId": "T1",
                "current": true},
            {"type": "selection", "id": "id2", "selectionKind": "text",
                "sourceKind": "document", "text": "고른 글"},
        ]})
    );
    // The stamp of the row is the earlier one, and the user row carries
    // nothing of what was attached.
    assert!(rows[1]["timestamp"].as_i64() < rows[2]["timestamp"].as_i64());
    assert_eq!(
        rows[2]["content"],
        json!([{"type": "text", "text": "이걸 봐 줘"}])
    );
    assert!(rows[2].get("attachments").is_none());

    // The upload is in the session folder now, and the path of the row is
    // one `read_file` reads.
    assert!(!staged.exists());
    assert_eq!(
        fs::read_to_string(dir.join("attachments").join("메모.txt")).unwrap(),
        content
    );
    assert_eq!(
        results(&rows),
        [("c1".to_owned(), false, "첫 줄\n둘째 줄".to_owned())]
    );
    assert_eq!(
        harness
            .runtime
            .session_file("s1", "attachments/메모.txt")
            .unwrap(),
        std::fs::canonicalize(dir.join("attachments").join("메모.txt")).unwrap()
    );

    // The model got the text about the attachments, then the message.
    let requests = harness.provider.requests();
    let first = user_texts(&requests[0].messages);
    assert_eq!(first.len(), 2);
    assert!(first[0]
        .starts_with("user:<system_message>\nThis conversation was opened in the side panel"));
    assert!(
        first[0].contains("`page` is that tab: title=\"탭 T1\" url=\"https://example.com/a\"\n")
    );
    assert!(first[0].contains("\n1. File: \"./attachments/메모.txt\"\n"));
    assert!(first[0].contains("\n1. (document) \"고른 글\"\n"));
    assert_eq!(first[1], "user:이걸 봐 줘");

    // The tab is one of the session now: a tab of the user, and `page`.
    let record = stored(&dir);
    assert_eq!(record["active_tab"], "T1");
    assert_eq!(record["tabs"].as_array().unwrap().len(), 1);
    assert_eq!(record["tabs"][0]["target_id"], "T1");
    assert_eq!(record["tabs"][0]["title"], "탭 T1");
    assert_eq!(
        record["tabs"][0]["url"],
        "https://example.com/a?utm_source=x"
    );
    assert_eq!(record["tabs"][0]["ownership"], "borrowed");
    assert_eq!(record["tabs"][0]["source"], "attachment");
    // A file is copied, so no folder becomes readable for it.
    assert_eq!(record.get("permission"), None);

    // A later message: its tabs join the table, `page` stays, and a tab
    // that is in the table already stays as it is.
    prompt(
        &harness,
        "s1",
        "이 탭들도",
        vec![
            tab("T2", "https://example.org/b", true),
            tab("T1", "https://example.com/changed", false),
        ],
    );
    let record = stored(&dir);
    assert_eq!(record["active_tab"], "T1");
    let tabs: Vec<&str> = record["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tab| tab["target_id"].as_str().unwrap())
        .collect();
    assert_eq!(tabs, ["T1", "T2"]);
    assert_eq!(
        record["tabs"][0]["url"],
        "https://example.com/a?utm_source=x"
    );
    // Not the first message: no tab is the one the panel was opened beside.
    let requests = harness.provider.requests();
    let texts = user_texts(&requests[2].messages);
    let about = &texts[texts.len() - 2];
    assert!(
        about.starts_with("user:<system_message>\nTabs the user pointed at:\n - title=\"탭 T2\"")
    );
    assert!(about
        .contains("\n - title=\"탭 T1\" url=\"https://example.com/changed\" targetId=\"T1\"\n"));
    assert_eq!(texts.last().unwrap(), "user:이 탭들도");

    // After a restart the rows are what they were.
    let before = harness.rows("s1");
    let harness = harness.restart(Vec::new());
    assert_eq!(harness.rows("s1"), before);
    assert_eq!(
        shape(&before)[7..],
        [
            "turn-lifecycle:start",
            "user-message-metadata",
            "user",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
}

#[test]
fn a_message_without_text_needs_more_than_a_tab() {
    let root = TestDir::new();
    let staged = stage(&root, "aaaaaaaaaaaa", "a.txt", b"A");
    let harness = Harness::at(root, vec![Step::text("받았습니다")], |_| {});
    harness.session("s1");
    let send = |text: &str, attachments: Vec<AttachmentInput>| {
        harness.send(
            "s1",
            Command::Prompt {
                message: message(text, attachments),
            },
        )
    };
    // Nothing, blanks, and a tab alone: the side panel names its tab with
    // every message.
    for attachments in [
        Vec::new(),
        vec![tab("T1", "https://example.com/", true)],
        vec![
            tab("T1", "https://example.com/", true),
            tab("T2", "https://example.org/", false),
        ],
    ] {
        assert!(matches!(
            send(" \n ", attachments),
            Err(RuntimeError::Invalid(_))
        ));
    }
    assert!(harness.rows("s1").is_empty());
    // The same for a message that would wait.
    for command in [
        Command::Queue {
            message: message("", vec![tab("T1", "https://example.com/", true)]),
        },
        Command::Steer {
            message: message("", Vec::new()),
            expected_turn_id: None,
        },
    ] {
        assert!(matches!(
            harness.send("s1", command),
            Err(RuntimeError::Invalid(_))
        ));
    }

    // A file is a message by itself.
    send("  ", vec![file("aaaaaaaaaaaa", "a.txt", &staged)]).unwrap();
    harness.wait("s1");
    let rows = harness.rows("s1");
    assert_eq!(
        shape(&rows),
        [
            "turn-lifecycle:start",
            "user-message-metadata",
            "user",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
    assert_eq!(rows[2]["content"], json!([{"type": "text", "text": ""}]));
    // The model gets the text about the file and no empty message.
    let requests = harness.provider.requests();
    assert_eq!(requests[0].messages.len(), 1);
    assert!(last_guidance(&requests[0].messages).starts_with(
        "<system_message>\nFiles attached to this message:\n1. File: \"./attachments/a.txt\""
    ));
}

#[test]
fn a_message_that_cannot_be_taken_moves_nothing_and_writes_nothing() {
    let root = TestDir::new();
    let kept = stage(&root, "aaaaaaaaaaaa", "a.txt", b"A");
    let gone = root
        .path()
        .join("profile")
        .join("naru")
        .join("ai-staging")
        .join("x.txt");
    let missing_folder = root.path().join("elsewhere").join("없는 폴더");
    let harness = Harness::at(root, vec![Step::text("답")], |_| {});
    let dir = harness.session("s1");
    let send = |attachments: Vec<AttachmentInput>| {
        harness.send(
            "s1",
            Command::Prompt {
                message: message("보냄", attachments),
            },
        )
    };
    let refused = |error| Err(RuntimeError::Attachment(error));
    // An upload nobody has: the file before it stays where it is.
    assert_eq!(
        send(vec![
            file("aaaaaaaaaaaa", "a.txt", &kept),
            file("bbbbbbbbbbbb", "b.txt", &gone),
        ]),
        refused(AttachmentError::FileMissing)
    );
    // A page of Naru or of the browser is no tab of a message.
    for url in [
        "chrome://settings/",
        "https://naru-api.localhost/v1/state",
        "chrome-extension://abcdefgh/conversation.html",
        "file:///C:/secret.txt",
        "about:blank",
        "http://127.0.0.1:1455/auth/callback?code=1",
        "",
    ] {
        assert_eq!(
            send(vec![
                file("aaaaaaaaaaaa", "a.txt", &kept),
                tab("T1", url, true)
            ]),
            refused(AttachmentError::TabForbidden),
            "{url}"
        );
    }
    assert_eq!(
        send(vec![tab(" ", "https://example.com/", false)]),
        refused(AttachmentError::TabForbidden)
    );
    // A folder that is not there, and one that is not named in full.
    for path in [missing_folder.as_path(), Path::new("relative\\folder")] {
        assert_eq!(
            send(vec![file("aaaaaaaaaaaa", "a.txt", &kept), folder(path)]),
            refused(AttachmentError::FolderMissing)
        );
    }
    // Thirty-two attachments at most, whatever they are.
    let many = |count: usize| -> Vec<AttachmentInput> {
        (0..count)
            .map(|number| selection(SourceKind::Document, &format!("글 {number}"), None))
            .collect()
    };
    assert_eq!(
        send(many(MAX_ATTACHMENTS + 1)),
        refused(AttachmentError::TooMany)
    );
    assert_eq!(
        RuntimeError::Attachment(AttachmentError::TooMany).to_string(),
        "A message takes at most 32 attachments."
    );
    // A text of 256,000 characters at most.
    assert!(matches!(
        harness.send(
            "s1",
            Command::Prompt {
                message: message(&"가".repeat(MAX_MESSAGE_CHARS + 1), many(1)),
            },
        ),
        Err(RuntimeError::Invalid(_))
    ));

    // Nothing of all that left a trace.
    assert!(harness.rows("s1").is_empty());
    assert!(kept.exists());
    assert_eq!(fs::read_dir(dir.join("attachments")).unwrap().count(), 0);
    let record = stored(&dir);
    assert_eq!(record["tabs"], json!([]));
    assert_eq!(record["status"], "idle");
    assert_eq!(record.get("permission"), None);

    // The limits themselves are taken.
    harness
        .send(
            "s1",
            Command::Prompt {
                message: message(&"가".repeat(MAX_MESSAGE_CHARS), many(MAX_ATTACHMENTS)),
            },
        )
        .unwrap();
    harness.wait("s1");
    let rows = harness.rows("s1");
    assert_eq!(rows[1]["attachments"].as_array().unwrap().len(), 32);
    assert_eq!(text_of(&rows[2]).chars().count(), MAX_MESSAGE_CHARS);
}

#[test]
fn an_upload_that_was_moved_for_a_message_that_failed_is_used_when_it_comes_again() {
    let root = TestDir::new();
    let first = stage(&root, "aaaaaaaaaaaa", "이름.txt", "하나".as_bytes());
    let second = stage(&root, "bbbbbbbbbbbb", "이름.txt", "둘".as_bytes());
    let gate = Gate::new();
    let harness = Harness::at(
        root,
        vec![
            Step::text("다른 대화의 답").gated(&gate),
            Step::text("받았습니다"),
        ],
        // One run at a time: the second session cannot start one.
        |options| options.max_concurrent_runs = 1,
    );
    harness.session("busy");
    let dir = harness.session("s1");
    harness.prompt("busy", "먼저");
    gate.wait_reached();
    let both = || {
        vec![
            file("aaaaaaaaaaaa", "이름.txt", &first),
            file("bbbbbbbbbbbb", "이름.txt", &second),
        ]
    };
    assert_eq!(
        harness.send(
            "s1",
            Command::Prompt {
                message: message("두 파일", both()),
            },
        ),
        Err(RuntimeError::RunLimit)
    );
    // The message was not taken, but its files were moved before that was
    // known: two files of one name, the second with its id.
    assert!(harness.rows("s1").is_empty());
    assert!(!first.exists() && !second.exists());
    let names = || {
        let mut names: Vec<String> = fs::read_dir(dir.join("attachments"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(), ["이름-bbbbbbbbbbbb.txt", "이름.txt"]);

    gate.release();
    harness.wait("busy");
    // The same ids again: the files that are there are the files.
    prompt(&harness, "s1", "두 파일", both());
    assert_eq!(names(), ["이름-bbbbbbbbbbbb.txt", "이름.txt"]);
    let rows = harness.rows("s1");
    let attached = rows[1]["attachments"].as_array().unwrap();
    assert_eq!(attached[0]["path"], "./attachments/이름.txt");
    assert_eq!(attached[0]["size"], 6);
    assert_eq!(attached[1]["path"], "./attachments/이름-bbbbbbbbbbbb.txt");
    assert_eq!(attached[1]["size"], 3);
    assert_eq!(
        fs::read_to_string(dir.join("attachments").join("이름.txt")).unwrap(),
        "하나"
    );
    // An id this runtime never moved, with nothing where its upload was.
    assert_eq!(
        harness.send(
            "s1",
            Command::Prompt {
                message: message("", vec![file("cccccccccccc", "이름.txt", &first)]),
            },
        ),
        Err(RuntimeError::Attachment(AttachmentError::FileMissing))
    );
}

#[test]
fn the_folder_uploads_wait_in_is_closed_to_the_file_tools_in_every_mode() {
    let root = TestDir::new();
    let waiting = stage(&root, "aaaaaaaaaaaa", "secret.txt", b"not sent yet");
    let beside = waiting.with_file_name("new.txt");
    let calls = |turn: &str| {
        Step::tool_calls(vec![
            (
                &format!("{turn}-read"),
                "read_file",
                json!({"path": waiting.to_string_lossy()}),
            ),
            (
                &format!("{turn}-write"),
                "write_file",
                json!({"file_path": beside.to_string_lossy(), "content": "x"}),
            ),
            (
                &format!("{turn}-edit"),
                "edit_file",
                json!({"path": waiting.to_string_lossy(),
                    "edits": [{"old_text": "not", "new_text": "now"}]}),
            ),
        ])
    };
    let harness = Harness::at(
        root,
        vec![
            calls("full"),
            Step::text("못 읽었습니다"),
            calls("guard"),
            Step::text("못 읽었습니다"),
            calls("read"),
            Step::text("못 읽었습니다"),
        ],
        |_| {},
    );
    for (id, mode) in [
        ("full", PermissionMode::FullAccess),
        ("guard", PermissionMode::Guard),
        ("read", PermissionMode::ReadOnly),
    ] {
        harness.session_with(id, mode, None);
        harness.run(id, "보관 폴더를 읽어 봐");
        // Refused at once: nobody is asked about it.
        assert_eq!(harness.status(id), SessionStatus::Idle);
        let done = results(&harness.rows(id));
        assert_eq!(done.len(), 3);
        for (call, is_error, text) in &done {
            assert!(*is_error, "{call}: {text}");
            // A session that only reads has no tool that writes at all.
            let no_tool = mode == PermissionMode::ReadOnly && !call.ends_with("-read");
            assert!(
                no_tool || text.contains("is blocked by policy"),
                "{call}: {text}"
            );
        }
    }
    assert_eq!(fs::read(&waiting).unwrap(), b"not sent yet");
    assert!(!beside.exists());
}

#[test]
fn a_message_that_waits_keeps_what_is_attached_to_it() {
    let root = TestDir::new();
    let a = stage(&root, "aaaaaaaaaaaa", "a.txt", b"A");
    let b = stage(&root, "bbbbbbbbbbbb", "b.txt", b"B");
    let gate = Gate::new();
    let harness = Harness::at(
        root,
        vec![
            Step::text("첫 답").gated_at_end(&gate),
            Step::text("방향을 반영했습니다"),
            Step::text("파일을 봤습니다"),
            Step::text("둘째 파일도 봤습니다"),
        ],
        |_| {},
    );
    let dir = harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    // A steer with a passage of an answer and no text; two follow-ups, the
    // second one for its file alone.
    let Accepted::Steered { id: steered } = harness
        .send(
            "s1",
            Command::Steer {
                message: message(
                    "",
                    vec![selection(SourceKind::Chat, "답의 구절", Some("왜?"))],
                ),
                expected_turn_id: None,
            },
        )
        .unwrap()
    else {
        panic!("a steer while running waits for the end of the turn");
    };
    assert_eq!(
        harness.send(
            "s1",
            Command::Queue {
                message: message(
                    "이 파일도",
                    vec![
                        file("aaaaaaaaaaaa", "a.txt", &a),
                        tab("T1", "https://example.com/a", true)
                    ]
                ),
            },
        ),
        Ok(Accepted::Queued)
    );
    harness
        .send(
            "s1",
            Command::Queue {
                message: message("", vec![file("bbbbbbbbbbbb", "b.txt", &b)]),
            },
        )
        .unwrap();

    // The preparation was done when the messages were taken: the files are
    // in the session folder and the tab is in the table.
    assert!(!a.exists() && !b.exists());
    assert!(dir.join("attachments").join("a.txt").is_file());
    assert!(dir.join("attachments").join("b.txt").is_file());
    let record = stored(&dir);
    assert_eq!(record["tabs"][0]["target_id"], "T1");
    assert_eq!(record["active_tab"], "T1");
    assert_eq!(
        record["queued_messages"][0]["attachments"][0]["path"],
        "./attachments/a.txt"
    );
    assert_eq!(
        record["queued_messages"][0]["attachments"][1]["targetId"],
        "T1"
    );
    assert_eq!(
        record["queued_messages"][1]["content"],
        json!([{"type": "text", "text": ""}])
    );
    assert_eq!(
        record["steering_messages"][0]["attachments"][0]["comment"],
        "왜?"
    );
    // A screen is told the kind and the name of each.
    let summary = serde_json::to_value(harness.runtime.summary("s1").unwrap()).unwrap();
    assert_eq!(summary["steering"][0]["text"], "");
    assert_eq!(
        summary["steering"][0]["attachments"],
        json!([{"type": "selection", "name": "답의 구절"}])
    );
    assert_eq!(summary["queued"][0]["text"], "이 파일도");
    assert_eq!(
        summary["queued"][0]["attachments"],
        json!([{"type": "file", "name": "a.txt"}, {"type": "tab", "name": "탭 T1"}])
    );
    assert_eq!(summary["queued"][1]["text"], "");
    assert_eq!(
        summary["queued"][1]["attachments"],
        json!([{"type": "file", "name": "b.txt"}])
    );

    gate.release();
    harness.wait("s1");
    let rows = harness.rows("s1");
    assert_eq!(
        shape(&rows),
        [
            "turn-lifecycle:start",
            "user",
            "assistant",
            // The steering message: the row of its bubble, what was
            // attached, and the message for the model.
            "steering",
            "user-message-metadata",
            "user",
            "assistant",
            "user-message-metadata",
            "user",
            "assistant",
            "user-message-metadata",
            "user",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
    assert_eq!(rows[3]["steeringId"], steered.as_str());
    assert_eq!(rows[3]["content"], "");
    assert_eq!(rows[3]["attachments"], rows[4]["attachments"]);
    assert_eq!(rows[3]["attachments"][0]["sourceKind"], "chat");
    assert_eq!(
        rows[5]["metadata"],
        json!({"steer": true, "steeringMessageId": steered})
    );
    assert_eq!(rows[7]["attachments"].as_array().unwrap().len(), 2);
    assert_eq!(text_of(&rows[8]), "이 파일도");
    assert_eq!(rows[10]["attachments"][0]["name"], "b.txt");
    assert_eq!(text_of(&rows[11]), "");
    // A user row never has such a field.
    assert!(rows[1].get("attachments").is_none());

    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 4);
    // The steer had no text: the passage is all the model gets of it.
    let steer = last_guidance(&requests[1].messages);
    assert!(
        steer.starts_with("<system_message>\n# Response annotations:\n<response-annotations>\n")
    );
    assert!(steer.contains("\"답의 구절\"") && steer.contains("### User comment:\n\"왜?\""));
    let texts = user_texts(&requests[2].messages);
    let about = &texts[texts.len() - 2];
    // Not the first message of the conversation: the tab is one the user
    // pointed at.
    assert!(
        about.starts_with("user:<system_message>\nTabs the user pointed at:\n - title=\"탭 T1\"")
    );
    assert!(about.contains("\n1. File: \"./attachments/a.txt\"\n"));
    assert_eq!(texts.last().unwrap(), "user:이 파일도");
    assert!(last_guidance(&requests[3].messages).contains("1. File: \"./attachments/b.txt\""));

    let summary = harness.runtime.summary("s1").unwrap();
    assert!(summary.steering.is_empty() && summary.queued.is_empty());
}

#[test]
fn after_a_stop_every_waiting_message_goes_out_with_its_attachments_and_its_tabs_again() {
    let root = TestDir::new();
    let a = stage(&root, "aaaaaaaaaaaa", "a.txt", b"A");
    let gate = Gate::new();
    let harness = Harness::at(
        root,
        vec![Step::text("끊길 답").gated_at_end(&gate)],
        |_| {},
    );
    let dir = harness.session("s1");
    harness.prompt("s1", "시작");
    gate.wait_reached();
    harness
        .send(
            "s1",
            Command::Queue {
                message: message("대기 하나", vec![file("aaaaaaaaaaaa", "a.txt", &a)]),
            },
        )
        .unwrap();
    harness
        .send(
            "s1",
            Command::Steer {
                message: message("방향", vec![tab("T1", "https://example.com/a", true)]),
                expected_turn_id: None,
            },
        )
        .unwrap();
    harness
        .send(
            "s1",
            Command::Queue {
                message: message(
                    "",
                    vec![
                        selection(SourceKind::Input, "입력란의 글", None),
                        tab("T2", "https://example.org/b", false),
                    ],
                ),
            },
        )
        .unwrap();
    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");
    let record = stored(&dir);
    assert_eq!(record["status"], "interrupted");
    assert_eq!(record["queued_messages"].as_array().unwrap().len(), 2);
    assert_eq!(record["steering_messages"].as_array().unwrap().len(), 1);
    assert_eq!(record["tabs"].as_array().unwrap().len(), 2);

    // The application is closed; meanwhile both tabs left the table.
    let Harness { root, runtime, .. } = harness;
    drop(runtime);
    let mut record = stored(&dir);
    record["tabs"] = json!([]);
    record["active_tab"] = Value::Null;
    fs::write(dir.join("session.json"), record.to_string()).unwrap();
    let harness = Harness::at(root, vec![Step::text("모두 받았습니다")], |_| {});

    // A file of before this stage would have no attachments; these have.
    let summary = serde_json::to_value(harness.runtime.summary("s1").unwrap()).unwrap();
    assert_eq!(
        summary["queued"][0]["attachments"],
        json!([{"type": "file", "name": "a.txt"}])
    );
    assert_eq!(
        summary["steering"][0]["attachments"],
        json!([{"type": "tab", "name": "탭 T1"}])
    );

    harness.send("s1", Command::Continue).unwrap();
    harness.wait("s1");
    let rows = harness.rows("s1");
    assert_eq!(
        shape(&rows[4..]),
        [
            "turn-lifecycle:start",
            "steering",
            "user-message-metadata",
            "user",
            "user-message-metadata",
            "user",
            "user-message-metadata",
            "user",
            "assistant",
            "turn-lifecycle:end"
        ]
    );
    assert_eq!(rows[5]["attachments"][0]["targetId"], "T1");
    assert_eq!(rows[6]["attachments"][0]["targetId"], "T1");
    assert_eq!(text_of(&rows[7]), "방향");
    assert_eq!(rows[8]["attachments"][0]["path"], "./attachments/a.txt");
    assert_eq!(text_of(&rows[9]), "대기 하나");
    assert_eq!(rows[10]["attachments"][0]["sourceKind"], "input");
    assert_eq!(text_of(&rows[11]), "");
    // One request with all of them, steering first, each after the text
    // about what is attached to it.
    let requests = harness.provider.requests();
    assert_eq!(requests.len(), 1);
    let texts: Vec<String> = user_texts(&requests[0].messages)
        .into_iter()
        .map(|text| {
            if text.starts_with("user:<system_message>") {
                let about = [
                    "Tabs the user pointed at",
                    "Files attached",
                    "Content the user selected",
                ]
                .into_iter()
                .filter(|name| text.contains(name))
                .collect::<Vec<_>>()
                .join("+");
                format!("about:{about}")
            } else {
                text
            }
        })
        .collect();
    assert_eq!(
        texts,
        [
            "user:시작",
            "about:Tabs the user pointed at",
            "user:방향",
            "about:Files attached",
            "user:대기 하나",
            "about:Tabs the user pointed at+Content the user selected",
        ]
    );
    // The tabs of the messages are in the table again, the first as `page`.
    let record = stored(&dir);
    let tabs: Vec<&str> = record["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tab| tab["target_id"].as_str().unwrap())
        .collect();
    assert_eq!(tabs, ["T1", "T2"]);
    assert_eq!(record["active_tab"], "T1");
    assert_eq!(record["queued_messages"], json!([]));
    assert_eq!(record["steering_messages"], json!([]));
}

#[test]
fn tab_scope_uses_the_last_request_when_the_waiting_queue_goes_out_together() {
    use crate::agent_rt::browser::fake::Action;

    let gate = Gate::new();
    let (harness, engine, _) = browsing(vec![
        Step::text("interrupted answer").gated_at_end(&gate),
        Step::tool_call(
            "list-tabs",
            "repl",
            json!({"title": "List tabs", "code": "await listBrowserTabs()"}),
        ),
        Step::text("finished"),
    ]);
    harness.session("s1");
    harness.prompt("s1", "first question");
    gate.wait_reached();
    for (id, url) in [
        ("T1", "https://earlier.example/"),
        ("T2", "https://latest.example/"),
    ] {
        engine.add_tab(id, url, id, false);
        harness
            .send(
                "s1",
                Command::Queue {
                    message: message("Read this tab", vec![tab(id, url, false)]),
                },
            )
            .unwrap();
    }
    harness.send("s1", Command::Interrupt).unwrap();
    harness.wait("s1");

    engine.script(vec![Action::Call("tabs.list", json!({}))]);
    harness.send("s1", Command::Continue).unwrap();
    harness.wait("s1");
    let begins = engine.begins();
    let tabs = begins[0]["tabs"].as_array().unwrap();
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0]["targetId"], "T2");
    let results = engine.results();
    let listed = results[0]["v"].as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["targetId"], "T2");
}

#[test]
fn an_attached_folder_is_one_the_session_may_read_and_nothing_more() {
    let root = TestDir::new();
    let shared = root.path().join("elsewhere").join("자료");
    fs::create_dir_all(&shared).unwrap();
    fs::write(shared.join("a.txt"), "폴더의 글").unwrap();
    fs::write(shared.join("key.dpapi"), "sealed").unwrap();
    let read = |id: &str, name: &str| {
        (
            id.to_owned(),
            "read_file",
            json!({"path": shared.join(name).to_string_lossy()}),
        )
    };
    let one = |call: (String, &'static str, Value)| Step::tool_call(&call.0, call.1, call.2);
    let harness = Harness::at(
        root,
        vec![
            one(read("before", "a.txt")),
            Step::text("못 읽었습니다"),
            Step::tool_calls(vec![
                ("inside", "read_file", read("", "a.txt").2),
                (
                    "write",
                    "write_file",
                    json!({"file_path": shared.join("new.txt").to_string_lossy(), "content": "x"}),
                ),
                ("sealed", "read_file", read("", "key.dpapi").2),
            ]),
            Step::text("읽었습니다"),
            Step::text("또 받았습니다"),
        ],
        |_| {},
    );
    // A session that only reads: without the folder nothing of it is read.
    let dir = harness.session_with("s1", PermissionMode::ReadOnly, None);
    harness.run("s1", "폴더를 읽어 봐");
    let done = results(&harness.rows("s1"));
    assert!(
        done[0].1 && done[0].2.contains("is blocked by mode"),
        "{done:?}"
    );

    prompt(&harness, "s1", "이 폴더를 봐 줘", vec![folder(&shared)]);
    let rows = harness.rows("s1");
    let attached = rows
        .iter()
        .find(|row| row["role"] == "user-message-metadata")
        .unwrap();
    assert_eq!(
        attached["attachments"],
        json!([{"type": "directory", "id": "d1", "name": "자료",
            "path": shared.to_string_lossy()}])
    );
    let done = results(&rows);
    // Read without a question, in a mode that reads only.
    assert_eq!(
        done[1],
        ("inside".to_owned(), false, "폴더의 글".to_owned())
    );
    // Reading only: nothing is written there (a session that only reads
    // has no tool for it; what a guard session does is in the next test).
    assert!(done[2].1, "{done:?}");
    assert!(!shared.join("new.txt").exists());
    // What no mode reads stays closed in a folder that was attached.
    assert!(
        done[3].1 && done[3].2.contains("is blocked by policy"),
        "{done:?}"
    );
    assert_eq!(harness.status("s1"), SessionStatus::Idle);
    let requests = harness.provider.requests();
    assert!(user_texts(&requests[2].messages)
        .iter()
        .any(|text| text.contains(&format!(
            "Folders attached to this message:\n1. Folder: {}",
            serde_json::to_string(&shared.to_string_lossy()).unwrap()
        ))));
    let record = stored(&dir);
    assert_eq!(
        record["permission"]["file"]["readable_roots"],
        json!([shared.to_string_lossy()])
    );
    assert_eq!(record["permission"]["file"]["writable_roots"], json!([]));

    // The same folder again, written another way: one entry.
    let spelled = PathBuf::from(shared.to_string_lossy().to_uppercase());
    prompt(&harness, "s1", "한 번 더", vec![folder(&spelled)]);
    assert_eq!(
        stored(&dir)["permission"]["file"]["readable_roots"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // The rule is the session's: it is there after a restart.
    let harness = harness.restart(vec![
        Step::tool_call("later", "read_file", read("", "a.txt").2),
        Step::text("다시 읽었습니다"),
    ]);
    harness.run("s1", "다시 읽어 줘");
    let done = results(&harness.rows("s1"));
    assert_eq!(
        done.last().unwrap(),
        &("later".to_owned(), false, "폴더의 글".to_owned())
    );
}

#[test]
fn a_folder_that_is_attached_while_a_run_goes_on_is_read_by_the_next_tool_call() {
    let root = TestDir::new();
    let shared = root.path().join("elsewhere").join("shared");
    fs::create_dir_all(&shared).unwrap();
    fs::write(shared.join("a.txt"), "늦게 붙인 폴더").unwrap();
    let gate = Gate::new();
    let harness = Harness::at(
        root,
        vec![
            Step::tool_call(
                "c1",
                "read_file",
                json!({"path": shared.join("a.txt").to_string_lossy()}),
            )
            .gated(&gate),
            Step::text("읽었습니다"),
            Step::tool_call(
                "c2",
                "write_file",
                json!({"file_path": shared.join("new.txt").to_string_lossy(), "content": "x"}),
            ),
            Step::text("쓰지 못했습니다"),
        ],
        |_| {},
    );
    // Guard mode: a file outside of the folders would be asked about.
    harness.session("s1");
    harness.prompt("s1", "읽어 줘");
    gate.wait_reached();
    harness
        .send(
            "s1",
            Command::Steer {
                message: message("이 폴더에 있어", vec![folder(&shared)]),
                expected_turn_id: None,
            },
        )
        .unwrap();
    gate.release();
    harness.wait("s1");
    // Nobody was asked, and the call read the file.
    assert!(!harness.event_names().contains(&"session_suspended"));
    assert_eq!(
        results(&harness.rows("s1")),
        [("c1".to_owned(), false, "늦게 붙인 폴더".to_owned())]
    );
    assert_eq!(harness.status("s1"), SessionStatus::Idle);

    // The folder may be read, not written: a write there is asked about
    // like a write anywhere outside.
    harness.prompt("s1", "거기에 써 줘");
    eventually(|| harness.runtime.summary("s1").unwrap().suspension.is_some());
    let asked = harness.runtime.summary("s1").unwrap().suspension.unwrap();
    assert_eq!(asked["kind"], "approval");
    assert_eq!(asked["request"]["op"], "write");
    harness
        .runtime
        .resolve_suspension(
            "s1",
            asked["id"].as_str().unwrap(),
            &json!({"verdict": "deny", "always": false}),
        )
        .unwrap();
    harness.wait("s1");
    assert!(!shared.join("new.txt").exists());
    let done = results(&harness.rows("s1"));
    assert!(
        done[1].1 && done[1].2.contains("is blocked by user"),
        "{done:?}"
    );
}
