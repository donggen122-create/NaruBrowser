//! The move of the conversations of the old structure
//! (docs/CEF_CUTOVER.md, 3 and the T6 row of 5.1). Every test works in a
//! folder of its own below the temporary directory.

use super::*;
use crate::agent_rt::context::{to_model_messages, ConvertOptions};
use crate::agent_rt::provider::{ModelContent, ModelMessage};
use crate::agent_rt::test_support::{FakeClock, SeqIds, TestDir, START_MS};
use crate::agent_rt::transcript::Transcript;
use crate::ai_workspace::{
    ConversationFields, MessageAttachment, MessageAuthor, Project, RoutineMark, SkillMark,
};
use serde_json::{json, Value};
use std::cell::Cell;

/// When the conversations of the tests were made: three days before the
/// clock of the tests starts, 2026-11-10 15:04:05 in its zone.
const CREATED: u64 = (START_MS - 3 * 86_400_000) as u64;
const DATE: &str = "2026-11-10";

fn uuid(n: u64) -> String {
    format!("00000000-0000-4000-8000-{n:012x}")
}

fn message(n: u64, role: &str, text: &str, status: &str) -> StoredMessage {
    StoredMessage {
        id: uuid(n),
        role: role.into(),
        text: text.into(),
        status: status.into(),
        author: None,
        run_id: None,
        turn_id: None,
        attachments: Vec::new(),
        routine: None,
        queued: false,
        skill: None,
    }
}

fn user(n: u64, text: &str) -> StoredMessage {
    message(n, "user", text, "complete")
}

fn answer(n: u64, text: &str, status: &str) -> StoredMessage {
    StoredMessage {
        author: Some(MessageAuthor {
            provider: "openai-codex".into(),
            model: "gpt-test".into(),
        }),
        ..message(n, "assistant", text, status)
    }
}

/// A question with its answer; their ids are `n` and `n + 1`.
fn pair(n: u64, question: &str, reply: &str) -> Vec<StoredMessage> {
    vec![user(n, question), answer(n + 1, reply, "complete")]
}

fn conversation(n: u64, title: &str, messages: Vec<StoredMessage>) -> Conversation {
    ConversationFields {
        exec_session: None,
        id: uuid(n),
        title: title.into(),
        project_id: None,
        provider: "openai-codex".into(),
        model: "gpt-test".into(),
        messages,
        archived: false,
        created_at: CREATED,
        updated_at: CREATED + 5_000,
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
}

fn workspace(conversations: Vec<Conversation>) -> Workspace {
    Workspace {
        conversations,
        ..Workspace::default()
    }
}

/// Three conversations of one turn each: 1, 2 and 3.
fn three() -> Workspace {
    workspace(vec![
        conversation(1, "하나", pair(1001, "첫째 질문", "첫째 답")),
        conversation(2, "둘", pair(1003, "둘째 질문", "둘째 답")),
        conversation(3, "셋", pair(1005, "셋째 질문", "셋째 답")),
    ])
}

struct Profile {
    dir: TestDir,
    clock: FakeClock,
    ids: SeqIds,
}

impl Profile {
    fn new() -> Self {
        Self {
            dir: TestDir::new(),
            clock: FakeClock::new(),
            ids: SeqIds::default(),
        }
    }

    /// A profile whose `workspace.json` holds `workspace`.
    fn with(workspace: &Workspace) -> Self {
        let profile = Self::new();
        profile.save(workspace);
        profile
    }

    fn data_dir(&self) -> &Path {
        self.dir.path()
    }

    fn root(&self) -> PathBuf {
        account_root(self.data_dir())
    }

    fn save(&self, workspace: &Workspace) {
        ai_workspace::save(self.data_dir(), workspace).unwrap();
    }

    fn load(&self) -> Workspace {
        ai_workspace::load(self.data_dir()).unwrap()
    }

    fn workspace_file(&self) -> PathBuf {
        self.root().join("workspace.json")
    }

    fn stored(&self) -> Vec<u8> {
        fs::read(self.workspace_file()).unwrap()
    }

    fn portable(&self) -> Vec<u8> {
        ai_workspace::read_stored(self.data_dir()).unwrap().unwrap()
    }

    fn options<'a>(&'a self, queue: &'a [QueueItem]) -> Options<'a> {
        Options {
            data_dir: self.data_dir(),
            clock: &self.clock,
            ids: &self.ids,
            permission_mode: PermissionMode::Guard,
            only: None,
            queue,
        }
    }

    fn run(&self, workspace: &mut Workspace) -> Report {
        run(&self.options(&[]), workspace)
    }

    /// Steps 2 and 3 alone: what a run has done when it dies before its
    /// commit.
    fn prepare(&self, workspace: &Workspace) -> Prepared {
        prepare(&self.options(&[]), workspace.clone(), &|_, _| {}, &|| false)
    }

    /// The session folder of conversation `n` when it was made on [`DATE`].
    fn session(&self, n: u64) -> PathBuf {
        session::sessions_root(&self.root()).join(format!("{DATE}_{}", uuid(n)))
    }

    fn state(&self) -> State {
        read_state(&self.root()).unwrap().unwrap()
    }

    /// The names in `ai\migration\replaced\`, sorted.
    fn replaced(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(replaced_dir(&self.root()))
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }
}

fn rows(dir: &Path) -> Vec<Value> {
    fs::read_to_string(dir.join("messages.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn find(workspace: &Workspace, n: u64) -> &Conversation {
    workspace
        .conversations
        .iter()
        .find(|conversation| conversation.id == uuid(n))
        .unwrap()
}

/// Every file below `root` with its bytes.
fn files(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let bytes = fs::read(&path).unwrap();
                found.push((path, bytes));
            }
        }
    }
    found.sort();
    found
}

fn failure(n: u64, title: &str, reason: &str) -> Failure {
    Failure {
        id: uuid(n),
        title: title.into(),
        reason: reason.into(),
    }
}

/// Writes one more row to a session, as a run of the runtime would after
/// the conversation was moved.
fn go_on(dir: &Path) {
    let mut loaded = Transcript::open(&dir.join("messages.jsonl")).unwrap();
    let last = loaded.rows.len() as i64;
    loaded
        .transcript
        .append(&user_row(
            START_MS + last,
            &user(999_999, "옮긴 뒤에 한 질문"),
        ))
        .unwrap();
}

#[test]
fn the_plan_names_the_conversations_that_are_still_in_the_old_shape() {
    let mut workspace = three();
    workspace.conversations[1].messages.clear();
    workspace.conversations[1].runtime = Some("v1".into());
    workspace.conversations[1].session_dir = Some(format!("{DATE}_{}", uuid(2)));
    let all = plan(&workspace, None);
    assert_eq!(all.moved_already, 1);
    assert_eq!(
        all.conversations,
        vec![
            Planned {
                id: uuid(1),
                title: "하나".into(),
                messages: 2
            },
            Planned {
                id: uuid(3),
                title: "셋".into(),
                messages: 2
            },
        ]
    );
    assert_eq!(plan(&workspace, Some(&uuid(3))).conversations.len(), 1);
    // One that was moved, or one nobody knows, is nothing to move.
    assert!(plan(&workspace, Some(&uuid(2))).conversations.is_empty());
    assert!(plan(&workspace, Some(&uuid(9))).conversations.is_empty());
}

#[test]
fn every_kind_of_message_becomes_the_rows_of_the_contract() {
    let attached = |kind, title: &str, url: &str| MessageAttachment {
        kind,
        title: title.into(),
        url: url.into(),
        chars: 10,
        ..MessageAttachment::default()
    };
    let run_id = uuid(9001);
    let messages = vec![
        // A question with one attachment of every kind, which waited in
        // the queue and called a skill.
        StoredMessage {
            attachments: vec![
                attached(ContextKind::Page, "문서\n제목", "https://example.com/a"),
                attached(ContextKind::Selection, "고른 글", "https://example.com/b"),
                attached(ContextKind::File, "메모.txt", ""),
                MessageAttachment {
                    kind: ContextKind::Image,
                    title: "그림.png".into(),
                    bytes: 100,
                    width: 640,
                    height: 480,
                    ..MessageAttachment::default()
                },
            ],
            queued: true,
            skill: Some(SkillMark {
                name: "요약".into(),
                title: "요약하기".into(),
            }),
            ..user(1001, "/요약 첫 질문")
        },
        answer(1002, "첫 답", "complete"),
        // A run of the browser tools: both messages name its run and turn.
        StoredMessage {
            run_id: Some(run_id.clone()),
            turn_id: Some(uuid(1003)),
            ..user(1003, "둘째 질문")
        },
        StoredMessage {
            run_id: Some(run_id.clone()),
            turn_id: Some(uuid(1003)),
            ..answer(1004, "하다 만", "cancelled")
        },
        // A routine sent it; the answer failed, without text, and was
        // written by the other provider.
        StoredMessage {
            routine: Some(RoutineMark {
                id: "routine-1".into(),
                name: "아침 요약".into(),
            }),
            ..user(1005, "셋째 질문")
        },
        StoredMessage {
            author: Some(MessageAuthor {
                provider: "claude-code".into(),
                model: "sonnet".into(),
            }),
            ..message(1006, "assistant", "", "error")
        },
        // The answer was being written when the file was saved, and names
        // no author.
        user(1007, "넷째 질문"),
        message(1008, "assistant", "쓰는 중", "streaming"),
    ];
    let project = uuid(500);
    let mut in_project = conversation(2, "프로젝트의 대화", pair(2001, "질문", "답"));
    in_project.project_id = Some(project.clone());
    in_project.archived = true;
    // 2026-11-09 20:00:00 UTC, which is the 10th where the clock is.
    in_project.created_at = (START_MS - 295_445_000) as u64;
    in_project.updated_at = in_project.created_at;
    let mut before = workspace(vec![conversation(1, "모든 종류", messages), in_project]);
    before.projects.push(Project {
        id: project.clone(),
        name: "프로젝트".into(),
        instructions: "지침".into(),
    });
    before.active_id = Some(uuid(1));
    let profile = Profile::with(&before);
    let mut workspace = profile.load();

    let report = profile.run(&mut workspace);
    assert_eq!(report.moved, vec![uuid(1), uuid(2)]);
    assert_eq!(report.state.status, Status::Done);
    assert_eq!(report.state.odd_messages, 0);

    let dir = profile.session(1);
    let created = CREATED as i64;
    let lifecycle = |offset: i64, event: &str, turn: &str, run: &str, status: Option<&str>| {
        let mut row = json!({"role": "turn-lifecycle", "timestamp": created + offset,
            "event": event, "turnId": turn, "runId": run});
        if let Some(status) = status {
            row["status"] = json!(status);
        }
        row
    };
    let codex = |mut row: Value| {
        row["provider"] = json!("openai-codex");
        row["model"] = json!("gpt-test");
        row
    };
    assert_eq!(
        rows(&dir),
        vec![
            lifecycle(0, "start", &uuid(1001), "id1", None),
            json!({"role": "user", "timestamp": created + 1, "content": [
                {"type": "text", "text": "/요약 첫 질문"},
                {"type": "text", "text": "[Attached then, content not kept: \
                    page \"문서 제목\" https://example.com/a; \
                    selection \"고른 글\" https://example.com/b; \
                    file \"메모.txt\"; image \"그림.png\" 640x480]"}]}),
            codex(json!({"role": "assistant", "timestamp": created + 2,
                "content": [{"type": "text", "text": "첫 답"}], "stopReason": "stop"})),
            lifecycle(3, "end", &uuid(1001), "id1", Some("idle")),
            // The ids of the old run are kept.
            lifecycle(4, "start", &uuid(1003), &run_id, None),
            json!({"role": "user", "timestamp": created + 5,
                "content": [{"type": "text", "text": "둘째 질문"}]}),
            codex(json!({"role": "assistant", "timestamp": created + 6,
                "content": [{"type": "text", "text": "하다 만"}], "stopReason": "aborted",
                "errorMessage": "Request was aborted"})),
            lifecycle(7, "end", &uuid(1003), &run_id, Some("interrupted")),
            lifecycle(8, "start", &uuid(1005), "id2", None),
            json!({"role": "user", "timestamp": created + 9, "content": [
                {"type": "text", "text": "셋째 질문"},
                {"type": "text", "text": "[Sent by routine \"아침 요약\"]"}]}),
            json!({"role": "assistant", "timestamp": created + 10, "content": [],
                "stopReason": "error", "errorMessage": "이전 구조에서 오류로 끝난 답입니다.",
                "provider": "claude-code", "model": "sonnet"}),
            lifecycle(11, "end", &uuid(1005), "id2", Some("errored")),
            lifecycle(12, "start", &uuid(1007), "id3", None),
            json!({"role": "user", "timestamp": created + 13,
                "content": [{"type": "text", "text": "넷째 질문"}]}),
            // What was still being written is an answer that was stopped,
            // by what the conversation names.
            codex(json!({"role": "assistant", "timestamp": created + 14,
                "content": [{"type": "text", "text": "쓰는 중"}], "stopReason": "aborted",
                "errorMessage": "Request was aborted"})),
            lifecycle(15, "end", &uuid(1007), "id3", Some("interrupted")),
        ]
    );
    // The runtime reads the folder as a session of its own.
    for name in ["attachments", "artifacts", "tmp"] {
        assert!(dir.join(name).is_dir());
    }
    let record = session::load(&dir).unwrap();
    let length = fs::metadata(dir.join("messages.jsonl")).unwrap().len();
    assert_eq!(record.id, uuid(1));
    assert_eq!(record.status, SessionStatus::Idle);
    assert_eq!(record.permission_mode, PermissionMode::Guard);
    assert_eq!(PathBuf::from(&record.cwd), profile.root().join("home"));
    assert_eq!(record.model.provider, "openai-codex");
    assert_eq!(record.model.id, "gpt-test");
    assert_eq!(record.routine_id, None);
    assert_eq!(record.created_at_ms, created);
    assert_eq!(record.updated_at_ms, created + 5_000);
    let stored: Value =
        serde_json::from_slice(&fs::read(dir.join("session.json")).unwrap()).unwrap();
    assert_eq!(
        stored["imported"],
        json!({"from": "workspace-v2", "at_ms": START_MS, "turns": 4, "bytes": length})
    );
    let loaded = Transcript::open(&dir.join("messages.jsonl")).unwrap();
    assert_eq!((loaded.rows.len(), loaded.skipped), (16, 0));

    // The folder of the other one is named by the local date, and its
    // working directory is the folder of its project.
    let other = session::sessions_root(&profile.root()).join(format!("{DATE}_{}", uuid(2)));
    assert_eq!(
        PathBuf::from(session::load(&other).unwrap().cwd),
        profile.root().join("projects").join(&project)
    );

    // In the workspace everything but the messages is as it was.
    let mut expected = before.clone();
    for (conversation, n) in expected.conversations.iter_mut().zip([1, 2]) {
        conversation.messages.clear();
        conversation.runtime = Some("v1".into());
        conversation.session_dir = Some(format!("{DATE}_{}", uuid(n)));
    }
    assert_eq!(workspace, expected);
    assert_eq!(profile.load(), expected);
    assert_eq!(report.backup, Some(backup_path(&profile.root())));
}

#[test]
fn a_message_without_a_partner_is_one_row_of_its_role_and_is_counted() {
    let messages = vec![
        answer(1001, "질문 없는 답", "complete"),
        user(1002, "답 없는 질문"),
        user(1003, "질문"),
        answer(1004, "답", "complete"),
        answer(1005, "답이 하나 더", "error"),
        user(1006, "끝의 질문"),
    ];
    let profile = Profile::with(&workspace(vec![conversation(1, "깨진 쌍", messages)]));
    let mut workspace = profile.load();
    let report = profile.run(&mut workspace);
    assert_eq!(report.moved, vec![uuid(1)]);
    assert_eq!(report.state.odd_messages, 4);

    let rows = rows(&profile.session(1));
    let shape: Vec<(&str, &str)> = rows
        .iter()
        .map(|row| {
            let detail = match row["role"].as_str().unwrap() {
                "turn-lifecycle" => row["event"].as_str().unwrap(),
                "user" => row["content"][0]["text"].as_str().unwrap(),
                _ => row["stopReason"].as_str().unwrap(),
            };
            (row["role"].as_str().unwrap(), detail)
        })
        .collect();
    assert_eq!(
        shape,
        vec![
            ("assistant", "stop"),
            ("user", "답 없는 질문"),
            ("turn-lifecycle", "start"),
            ("user", "질문"),
            ("assistant", "stop"),
            ("turn-lifecycle", "end"),
            ("assistant", "error"),
            ("user", "끝의 질문"),
        ]
    );
    // The times still go up by one from the time the conversation was made.
    for (index, row) in rows.iter().enumerate() {
        assert_eq!(row["timestamp"], CREATED as i64 + index as i64);
    }
    assert_eq!(
        session::load(&profile.session(1))
            .unwrap()
            .imported
            .unwrap()
            .turns,
        1
    );
}

#[test]
fn a_conversation_that_came_up_from_a_version_1_file_is_moved() {
    let legacy = format!(
        r#"{{"version":1,"projects":[],"conversations":[{{"id":"{id}","title":"옛 대화",
        "project_id":null,"provider":"claude-code","model":"sonnet","messages":[
        {{"role":"user","text":"옛 질문","status":"complete"}},
        {{"role":"assistant","text":"옛 답","status":"complete"}},
        {{"role":"assistant","text":"쓰다 만 답","status":"streaming"}}],
        "archived":false,"created_at":{CREATED},"updated_at":{CREATED}}}],"active_id":"{id}"}}"#,
        id = uuid(1)
    );
    let profile = Profile::new();
    fs::create_dir_all(profile.root()).unwrap();
    fs::write(profile.workspace_file(), &legacy).unwrap();
    // The file is still the version 1 one: nothing has saved it since.
    let mut workspace = profile.load();
    let question = workspace.conversations[0].messages[0].id.clone();

    let report = profile.run(&mut workspace);
    assert_eq!(report.moved, vec![uuid(1)]);
    assert_eq!(report.state.odd_messages, 1);
    // The backup is the file as it was, and the save made the backup of
    // version 1 it always makes.
    assert_eq!(
        fs::read(backup_path(&profile.root())).unwrap(),
        legacy.as_bytes()
    );
    assert_eq!(
        fs::read(profile.root().join("workspace.v1-backup.json")).unwrap(),
        legacy.as_bytes()
    );
    let rows = rows(&profile.session(1));
    assert_eq!(rows.len(), 5);
    // A message of version 1 has no turn id and names no author.
    assert_eq!(rows[0]["turnId"], question.as_str());
    assert_eq!(rows[0]["runId"], "id1");
    assert_eq!(rows[2]["provider"], "claude-code");
    assert_eq!(rows[2]["model"], "sonnet");
    assert_eq!(rows[4]["stopReason"], "aborted");
    assert_eq!(rows[4]["content"][0]["text"], "쓰다 만 답");
    assert!(profile.load().conversations[0].is_v1());
}

/// Moves `count` conversations of one turn each in one run, and runs once
/// more to see that nothing is left to do.
fn move_many(count: u64) {
    let conversations: Vec<Conversation> = (0..count)
        .map(|index| {
            conversation(
                index + 1,
                &format!("대화 {index}"),
                pair(
                    10_000 + index * 2,
                    &format!("질문 {index}"),
                    &format!("답 {index}"),
                ),
            )
        })
        .collect();
    let profile = Profile::with(&workspace(conversations));
    let mut workspace = profile.load();
    let total = count as usize;
    let seen = Cell::new((0, 0));
    let mut prepared = prepare(
        &profile.options(&[]),
        workspace.clone(),
        &|done, total| seen.set((done, total)),
        &|| false,
    );
    assert_eq!(prepared.total(), total);
    assert_eq!(seen.get(), (total, total));
    // One save for all of them.
    let stored = profile.stored();
    assert_eq!(profile.load().conversations.len(), total);
    assert_eq!(
        commit(profile.data_dir(), &mut workspace, &mut prepared),
        Ok(true)
    );
    assert_ne!(profile.stored(), stored);
    let report = finish(&profile.clock, &workspace, prepared);
    assert_eq!(report.moved.len(), total);
    assert_eq!(report.state.status, Status::Done);
    assert_eq!(report.state.migrated, total);
    assert!(report.state.failed.is_empty());
    assert!(workspace
        .conversations
        .iter()
        .all(|conversation| conversation.is_v1() && conversation.messages.is_empty()));
    assert_eq!(profile.load(), workspace);
    assert_eq!(
        fs::read_dir(session::sessions_root(&profile.root()))
            .unwrap()
            .count(),
        total
    );
    assert_eq!(
        rows(&profile.session(count))[1]["content"][0]["text"],
        format!("질문 {}", count - 1).as_str()
    );

    // Again: every conversation is passed over and nothing is written.
    let before = files(&profile.root());
    let again = profile.run(&mut workspace);
    assert_eq!((again.total, again.moved.len()), (0, 0));
    assert_eq!(again.state, report.state);
    assert_eq!(files(&profile.root()), before);
}

#[test]
fn many_conversations_are_moved_and_a_second_run_finds_nothing_to_do() {
    move_many(30);
}

/// The most conversations a workspace of the old structure holds. Their
/// two thousand folders take minutes on a slow drive and hold up every
/// test that runs beside this one.
#[test]
#[ignore = "makes two thousand folders: run it alone"]
fn five_hundred_conversations_are_moved_and_a_second_run_finds_nothing_to_do() {
    move_many(500);
}

#[test]
fn a_conversation_that_fails_its_check_is_left_and_a_second_run_moves_it() {
    let before = three();
    let profile = Profile::with(&before);
    let mut workspace = profile.load();
    // The second conversation is written wrongly: one text differs, in
    // the same number of bytes.
    let spoil = |id: &str, dir: &Path| {
        if id == uuid(2) {
            let path = dir.join("messages.jsonl");
            let text = fs::read_to_string(&path).unwrap();
            assert!(text.contains("둘째 답"));
            fs::write(&path, text.replace("둘째 답", "바뀐 답")).unwrap();
        }
    };
    let hooks = Hooks {
        after_write: Some(&spoil),
    };
    let mut prepared = prepare_with(
        &profile.options(&[]),
        workspace.clone(),
        &|_, _| {},
        &|| false,
        &hooks,
    );
    assert_eq!(
        commit(profile.data_dir(), &mut workspace, &mut prepared),
        Ok(true)
    );
    let report = finish(&profile.clock, &workspace, prepared);

    assert_eq!(report.moved, vec![uuid(1), uuid(3)]);
    assert_eq!(report.state.status, Status::DoneWithErrors);
    assert_eq!(report.state.migrated, 2);
    assert_eq!(report.state.failed, vec![failure(2, "둘", NOT_VERIFIED)]);
    // The one that failed is as it was, in memory and in the file, and
    // its folder was moved away, not removed.
    assert_eq!(find(&workspace, 2), find(&before, 2));
    assert_eq!(find(&profile.load(), 2), find(&before, 2));
    assert!(!profile.session(2).exists());
    let name = format!("{DATE}_{}", uuid(2));
    assert_eq!(profile.replaced(), vec![name.clone()]);
    assert_eq!(
        report.replaced,
        vec![replaced_dir(&profile.root()).join(&name)]
    );
    assert!(fs::read_to_string(
        replaced_dir(&profile.root())
            .join(&name)
            .join("messages.jsonl")
    )
    .unwrap()
    .contains("바뀐 답"));
    assert_eq!(unmoved(&report.state, &workspace), report.state.failed);

    // The second run moves what is left and passes over the rest.
    let first = fs::read(profile.session(1).join("session.json")).unwrap();
    let again = profile.run(&mut workspace);
    assert_eq!((again.total, again.moved.clone()), (1, vec![uuid(2)]));
    assert_eq!(again.state.status, Status::Done);
    assert_eq!(again.state.migrated, 3);
    assert!(again.state.failed.is_empty());
    assert!(profile.load().conversations.iter().all(Conversation::is_v1));
    assert_eq!(
        rows(&profile.session(2))[2]["content"][0]["text"],
        "둘째 답"
    );
    assert_eq!(
        fs::read(profile.session(1).join("session.json")).unwrap(),
        first
    );
    assert_eq!(profile.replaced(), vec![name]);
}

#[test]
fn a_session_folder_that_is_there_already_is_handled_by_what_it_is() {
    let mut before = three();
    before.conversations.extend([
        conversation(4, "넷", pair(1007, "넷째 질문", "넷째 답")),
        conversation(5, "다섯", pair(1009, "다섯째 질문", "다섯째 답")),
        conversation(6, "여섯", pair(1011, "여섯째 질문", "여섯째 답")),
    ]);
    let profile = Profile::with(&before);
    let root = profile.root();
    // A run that died before its commit left a whole folder for 1 and 2
    // and for 4; 2 and 4 are changed below.
    let died = prepare(
        &Options {
            only: None,
            ..profile.options(&[])
        },
        workspace(vec![
            find(&before, 1).clone(),
            find(&before, 2).clone(),
            find(&before, 4).clone(),
        ]),
        &|_, _| {},
        &|| false,
    );
    drop(died);
    // 2: a folder whose `session.json` was never written.
    fs::rename(
        profile.session(2).join("session.json"),
        profile.dir.path().join("taken-away.json"),
    )
    .unwrap();
    // 3: the session of somebody else: nothing says it was moved here.
    let foreign = session::sample_record(&uuid(3), &root);
    session::create_dir(&root, "2026-01-02", &foreign).unwrap();
    let foreign_dir = session::sessions_root(&root).join(format!("2026-01-02_{}", uuid(3)));
    fs::write(foreign_dir.join("artifacts").join("note.txt"), b"mine").unwrap();
    // 4: moved, and a run went on in it since.
    go_on(&profile.session(4));
    // 5: a folder whose `session.json` cannot be read.
    let broken_dir = session::sessions_root(&root).join(format!("2026-01-03_{}", uuid(5)));
    fs::create_dir_all(&broken_dir).unwrap();
    fs::write(broken_dir.join("session.json"), b"{not json").unwrap();
    // 6: moved and gone on, like 4, but the conversation went on in the
    // old structure too.
    let ahead = prepare(
        &profile.options(&[]),
        workspace(vec![find(&before, 6).clone()]),
        &|_, _| {},
        &|| false,
    );
    drop(ahead);
    go_on(&profile.session(6));
    let mut workspace = profile.load();
    workspace
        .conversations
        .iter_mut()
        .find(|conversation| conversation.id == uuid(6))
        .unwrap()
        .messages
        .extend(pair(1013, "옛 구조에서 더 한 질문", "그 답"));
    profile.save(&workspace);
    let before = workspace.clone();
    let kept = files(&session::sessions_root(&root));
    let kept_of = |dir: &Path| -> Vec<(PathBuf, Vec<u8>)> {
        kept.iter()
            .filter(|(path, _)| path.starts_with(dir))
            .cloned()
            .collect()
    };

    let report = profile.run(&mut workspace);

    assert_eq!(report.moved, vec![uuid(1), uuid(2), uuid(4)]);
    assert_eq!(report.adopted, vec![uuid(4)]);
    assert_eq!(
        report.state.failed,
        vec![
            failure(3, "셋", FOLDER_EXISTS),
            Failure {
                reason: report.state.failed[1].reason.clone(),
                ..failure(5, "다섯", "")
            },
            failure(6, "여섯", FOLDER_DIVERGED),
        ]
    );
    assert!(report.state.failed[1].reason.starts_with(FOLDER_UNREADABLE));
    assert_eq!(report.state.status, Status::DoneWithErrors);
    // (가) What a run without a commit left was moved away, whole, and
    // made again.
    let (one, two) = (format!("{DATE}_{}", uuid(1)), format!("{DATE}_{}", uuid(2)));
    assert_eq!(profile.replaced(), vec![one.clone(), two.clone()]);
    for (name, n) in [(&one, 1), (&two, 2)] {
        let moved = replaced_dir(&root).join(name);
        let was: Vec<Vec<u8>> = kept_of(&profile.session(n))
            .into_iter()
            .map(|(_, bytes)| bytes)
            .collect();
        let is: Vec<Vec<u8>> = files(&moved).into_iter().map(|(_, bytes)| bytes).collect();
        assert_eq!(is, was);
        assert!(session::load(&profile.session(n))
            .unwrap()
            .imported
            .is_some());
        assert!(find(&workspace, n).is_v1());
    }
    // (나) The folder that went on is the session of the conversation, as
    // it is.
    assert_eq!(files(&profile.session(4)), kept_of(&profile.session(4)));
    let four = find(&workspace, 4);
    assert_eq!(four.session_dir, Some(format!("{DATE}_{}", uuid(4))));
    assert!(four.messages.is_empty());
    assert_eq!(rows(&profile.session(4)).len(), 5);
    // (다) and what cannot be told: nothing is touched, on either side.
    for dir in [&foreign_dir, &broken_dir, &profile.session(6)] {
        assert_eq!(files(dir), kept_of(dir));
    }
    for n in [3, 5, 6] {
        assert_eq!(find(&workspace, n), find(&before, n));
        assert_eq!(find(&profile.load(), n), find(&before, n));
    }
}

#[test]
fn after_the_backup_was_put_back_a_session_that_went_on_is_taken_as_it_is() {
    let before = three();
    let profile = Profile::with(&before);
    let original = profile.portable();
    let mut workspace = profile.load();
    assert_eq!(profile.run(&mut workspace).moved.len(), 3);
    // The second conversation is used on the new runtime.
    go_on(&profile.session(2));
    let went_on = files(&profile.session(2));
    // The way back: the backup is written over `workspace.json`.
    let backup = fs::read(backup_path(&profile.root())).unwrap();
    assert_eq!(backup, original);
    fs::write(profile.workspace_file(), &backup).unwrap();
    let mut workspace = profile.load();
    assert_eq!(workspace, before);

    // The new runtime is switched on again.
    let report = profile.run(&mut workspace);
    assert_eq!(report.moved, vec![uuid(1), uuid(2), uuid(3)]);
    assert_eq!(report.adopted, vec![uuid(2)]);
    assert_eq!(report.state.status, Status::Done);
    // What was said after the move is still there.
    assert_eq!(files(&profile.session(2)), went_on);
    assert_eq!(
        rows(&profile.session(2))[4]["content"][0]["text"],
        "옮긴 뒤에 한 질문"
    );
    // The two that did not go on were made again; the old folders are kept.
    assert_eq!(
        profile.replaced(),
        vec![format!("{DATE}_{}", uuid(1)), format!("{DATE}_{}", uuid(3))]
    );
    assert_eq!(fs::read(backup_path(&profile.root())).unwrap(), original);
    // Once more the same way: a name in `replaced\` is never used again,
    // and the record counts what is there, not what was done.
    fs::write(profile.workspace_file(), &backup).unwrap();
    let mut workspace = profile.load();
    let third = profile.run(&mut workspace);
    assert_eq!(third.adopted, vec![uuid(2)]);
    assert_eq!(third.state.migrated, 3);
    assert_eq!(
        profile.replaced(),
        vec![
            format!("{DATE}_{}", uuid(1)),
            format!("{DATE}_{}.2", uuid(1)),
            format!("{DATE}_{}", uuid(3)),
            format!("{DATE}_{}.2", uuid(3)),
        ]
    );
}

#[test]
fn the_backup_is_made_once_and_never_written_again() {
    let before = three();
    let profile = Profile::with(&before);
    let original = profile.stored();
    let backup = profile.portable();
    let root = profile.root();
    // The third conversation cannot be moved yet.
    let foreign = session::sample_record(&uuid(3), &root);
    let foreign_dir = session::create_dir(&root, DATE, &foreign).unwrap();
    let mut workspace = profile.load();
    let first = profile.run(&mut workspace);
    assert_eq!(first.moved, vec![uuid(1), uuid(2)]);
    assert_eq!(fs::read(backup_path(&root)).unwrap(), backup);
    assert_ne!(profile.stored(), original);

    // The second run has something to move and a workspace that differs
    // from the backup: the backup stays the first one.
    fs::rename(foreign_dir, profile.dir.path().join("out-of-the-way")).unwrap();
    let second = profile.run(&mut workspace);
    assert_eq!(second.moved, vec![uuid(3)]);
    assert_eq!(second.backup, Some(backup_path(&root)));
    assert_eq!(fs::read(backup_path(&root)).unwrap(), backup);
    let in_migration: Vec<String> = fs::read_dir(migration_dir(&root))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        in_migration.iter().all(|name| !name.contains(".tmp-")),
        "{in_migration:?}"
    );
}

#[test]
fn nothing_is_moved_when_the_backup_that_is_there_cannot_be_read() {
    let before = three();
    let profile = Profile::with(&before);
    let original = profile.stored();
    fs::create_dir_all(migration_dir(&profile.root())).unwrap();
    fs::write(backup_path(&profile.root()), b"half a file").unwrap();
    let mut workspace = profile.load();

    let report = profile.run(&mut workspace);
    assert!(report.moved.is_empty());
    assert_eq!(report.state.status, Status::DoneWithErrors);
    assert_eq!(report.state.failed.len(), 3);
    assert!(report
        .state
        .failed
        .iter()
        .all(|failure| failure.reason.starts_with(BACKUP_UNREADABLE)));
    // Neither the file that is in the way nor the workspace was touched,
    // and no session folder was made.
    assert_eq!(
        fs::read(backup_path(&profile.root())).unwrap(),
        b"half a file"
    );
    assert_eq!(profile.stored(), original);
    assert_eq!(workspace, before);
    assert!(!session::sessions_root(&profile.root()).exists());
}

#[test]
fn nothing_is_moved_when_the_file_does_not_hold_what_is_in_memory() {
    let before = three();
    let profile = Profile::with(&before);
    let original = profile.stored();
    // A message that was not saved yet.
    let mut workspace = profile.load();
    workspace.conversations[0]
        .messages
        .extend(pair(1101, "저장 안 된 질문", "저장 안 된 답"));
    let unsaved = workspace.clone();

    let report = profile.run(&mut workspace);
    assert!(report.moved.is_empty());
    assert!(report
        .state
        .failed
        .iter()
        .all(|failure| failure.reason == STORED_DIFFERS));
    assert_eq!(workspace, unsaved);
    assert_eq!(profile.stored(), original);
    assert!(!backup_path(&profile.root()).exists());
}

#[test]
fn a_death_before_the_commit_leaves_every_conversation_in_the_old_shape() {
    let before = three();
    let profile = Profile::with(&before);
    let original = profile.stored();
    let backup = profile.portable();
    // Steps 2 and 3, and then nothing: the commit never came.
    drop(profile.prepare(&profile.load()));
    assert_eq!(profile.stored(), original);
    assert_eq!(profile.state().status, Status::Running);
    assert_eq!(fs::read(backup_path(&profile.root())).unwrap(), backup);
    let left = files(&session::sessions_root(&profile.root()));
    assert_eq!(left.len(), 6);

    // The next start: the conversations are what they were.
    let mut workspace = profile.load();
    assert_eq!(workspace, before);
    let report = profile.run(&mut workspace);
    assert_eq!(report.moved, vec![uuid(1), uuid(2), uuid(3)]);
    assert_eq!(report.state.status, Status::Done);
    assert_eq!(report.state.migrated, 3);
    // What the dead run left is kept beside the folders that were made
    // again.
    assert_eq!(report.replaced.len(), 3);
    let kept: Vec<Vec<u8>> = files(&replaced_dir(&profile.root()))
        .into_iter()
        .map(|(_, bytes)| bytes)
        .collect();
    assert_eq!(
        kept,
        left.into_iter().map(|(_, bytes)| bytes).collect::<Vec<_>>()
    );
    assert_eq!(fs::read(backup_path(&profile.root())).unwrap(), backup);
    assert_eq!(profile.load(), workspace);
}

#[test]
fn a_death_after_the_commit_is_a_move_that_is_done() {
    let profile = Profile::with(&three());
    let mut workspace = profile.load();
    let mut prepared = profile.prepare(&workspace);
    assert_eq!(
        commit(profile.data_dir(), &mut workspace, &mut prepared),
        Ok(true)
    );
    // The record of the end was never written.
    drop(prepared);
    assert_eq!(profile.state().status, Status::Running);
    assert_eq!(profile.state().migrated, 0);
    let sessions = files(&session::sessions_root(&profile.root()));

    // The next start: every conversation is on the new runtime already.
    let mut workspace = profile.load();
    assert!(workspace
        .conversations
        .iter()
        .all(|conversation| conversation.is_v1() && conversation.messages.is_empty()));
    let stored = profile.stored();
    let report = profile.run(&mut workspace);
    assert_eq!((report.total, report.moved.len()), (0, 0));
    // The record is put right: the folders say what was moved.
    assert_eq!(report.state.status, Status::Done);
    assert_eq!(report.state.migrated, 3);
    assert_eq!(profile.state(), report.state);
    assert_eq!(files(&session::sessions_root(&profile.root())), sessions);
    assert_eq!(profile.stored(), stored);
    assert!(profile.replaced().is_empty());
}

#[test]
fn a_conversation_that_changed_after_it_was_prepared_is_not_committed() {
    let profile = Profile::with(&three());
    let mut workspace = profile.load();
    let mut prepared = profile.prepare(&workspace);
    // The first one got a message since, the third one was deleted.
    workspace.conversations[0]
        .messages
        .extend(pair(1101, "그사이 질문", "그사이 답"));
    workspace.conversations.remove(2);
    let changed = workspace.conversations[0].clone();

    assert_eq!(
        commit(profile.data_dir(), &mut workspace, &mut prepared),
        Ok(true)
    );
    assert_eq!(workspace.conversations[0], changed);
    assert!(workspace.conversations[1].is_v1());
    let report = finish(&profile.clock, &workspace, prepared);
    assert_eq!(report.moved, vec![uuid(2)]);
    // The one that is gone is not one that could not be moved.
    assert_eq!(report.state.failed, vec![failure(1, "하나", CHANGED)]);
    assert_eq!(profile.load(), workspace);
}

#[test]
fn a_save_that_fails_changes_nothing() {
    let before = three();
    let profile = Profile::with(&before);
    let mut workspace = profile.load();
    let mut prepared = profile.prepare(&workspace);
    // The file cannot be read any more, so it is not saved over.
    fs::write(profile.workspace_file(), b"{broken").unwrap();

    assert!(commit(profile.data_dir(), &mut workspace, &mut prepared).is_err());
    assert_eq!(workspace, before);
    assert_eq!(profile.stored(), b"{broken");
    let report = finish(&profile.clock, &workspace, prepared);
    assert!(report.moved.is_empty());
    assert_eq!(report.state.status, Status::DoneWithErrors);
    assert_eq!(report.state.failed.len(), 3);
    assert!(report.state.failed[0]
        .reason
        .starts_with("작업 공간을 저장하지 못했습니다"));
    // The folders wait for the next run, which sets them aside.
    assert_eq!(
        fs::read_dir(session::sessions_root(&profile.root()))
            .unwrap()
            .count(),
        3
    );
}

#[test]
fn a_run_that_is_told_to_stop_commits_what_it_has_and_is_not_done() {
    let profile = Profile::with(&three());
    let mut workspace = profile.load();
    let seen = Cell::new(0);
    let mut prepared = prepare(
        &profile.options(&[]),
        workspace.clone(),
        &|done, _| seen.set(done),
        &|| seen.get() == 2,
    );
    assert_eq!(
        commit(profile.data_dir(), &mut workspace, &mut prepared),
        Ok(true)
    );
    let report = finish(&profile.clock, &workspace, prepared);
    assert!(report.stopped);
    assert_eq!((report.total, report.done), (3, 2));
    assert_eq!(report.moved, vec![uuid(1), uuid(2)]);
    // The third one was not tried: it did not fail.
    assert!(report.state.failed.is_empty());
    assert_eq!(report.state.status, Status::Running);
    assert_eq!(report.state.finished_at_ms, None);
    assert!(!profile.session(3).exists());

    let rest = profile.run(&mut workspace);
    assert_eq!(rest.moved, vec![uuid(3)]);
    assert_eq!(rest.state.status, Status::Done);
    assert_eq!(rest.state.migrated, 3);
}

#[test]
fn one_conversation_is_moved_alone_when_it_is_named() {
    let before = three();
    let profile = Profile::with(&before);
    let mut workspace = profile.load();
    let second = uuid(2);
    let report = run(
        &Options {
            only: Some(&second),
            ..profile.options(&[])
        },
        &mut workspace,
    );
    assert_eq!((report.total, report.moved), (1, vec![uuid(2)]));
    assert!(find(&workspace, 2).is_v1());
    for n in [1, 3] {
        assert_eq!(find(&workspace, n), find(&before, n));
        assert!(!profile.session(n).exists());
    }
    // One that is moved already is nothing to do.
    let again = run(
        &Options {
            only: Some(&second),
            ..profile.options(&[])
        },
        &mut workspace,
    );
    assert_eq!((again.total, again.moved.len()), (0, 0));
    assert_eq!(again.state, report.state);
}

#[test]
fn the_record_names_what_was_moved_what_failed_and_what_waited_in_the_queue() {
    let before = three();
    let profile = Profile::with(&before);
    let root = profile.root();
    assert_eq!(read_state(&root), Ok(None));
    let foreign = session::sample_record(&uuid(3), &root);
    let foreign_dir = session::create_dir(&root, DATE, &foreign).unwrap();
    let queue = [QueueItem {
        conversation_id: uuid(1),
        title: "하나".into(),
        prompt: "기다리던 글".into(),
    }];
    let mut workspace = profile.load();
    profile.clock.advance(1_000);
    let report = run(&profile.options(&queue), &mut workspace);

    let stored = fs::read_to_string(state_path(&root)).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&stored).unwrap(),
        json!({
            "version": 1, "status": "done_with_errors",
            "started_at_ms": START_MS + 1_000, "finished_at_ms": START_MS + 1_000,
            "migrated": 2,
            "failed": [{"id": uuid(3), "title": "셋", "reason": "세션 폴더가 이미 있습니다"}],
            "odd_messages": 0,
            "queue_items": [{"conversation_id": uuid(1), "title": "하나",
                "prompt": "기다리던 글"}],
        })
    );
    assert_eq!(profile.state(), report.state);
    // No text of a conversation is in it.
    assert!(!stored.contains("질문") && !stored.contains("답"));

    // A later run keeps what waited then, once, and the record follows
    // what it did.
    fs::rename(foreign_dir, profile.dir.path().join("out-of-the-way")).unwrap();
    profile.clock.advance(1_000);
    let later = run(&profile.options(&queue), &mut workspace);
    assert_eq!(later.state.status, Status::Done);
    assert_eq!(later.state.migrated, 3);
    assert!(later.state.failed.is_empty());
    assert_eq!(later.state.queue_items, queue.to_vec());
    assert_eq!(later.state.finished_at_ms, Some(START_MS + 2_000));
}

#[test]
fn a_record_that_cannot_be_read_is_set_aside_and_counted_again() {
    let profile = Profile::with(&three());
    let mut workspace = profile.load();
    let second = uuid(2);
    let first = run(
        &Options {
            only: Some(&second),
            ..profile.options(&[])
        },
        &mut workspace,
    );
    assert_eq!(first.state.migrated, 1);
    fs::write(state_path(&profile.root()), "기다리던 글이 든 깨진 기록").unwrap();
    assert!(read_state(&profile.root()).is_err());

    let report = profile.run(&mut workspace);
    assert_eq!(report.moved, vec![uuid(1), uuid(3)]);
    assert_eq!(report.state_error, None);
    // The count comes from the session folders.
    assert_eq!(report.state.migrated, 3);
    assert_eq!(profile.state(), report.state);
    assert_eq!(profile.replaced(), vec!["state.json".to_owned()]);
    assert_eq!(
        fs::read_to_string(replaced_dir(&profile.root()).join("state.json")).unwrap(),
        "기다리던 글이 든 깨진 기록"
    );
}

#[test]
fn other_files_stay_exact_and_moved_conversations_remain_in_the_backup() {
    let profile = Profile::with(&three());
    let root = profile.root();
    // What the old structure keeps beside the workspace.
    fs::create_dir_all(root.join("runs")).unwrap();
    fs::write(
        root.join("runs").join(format!("{}.jsonl", uuid(9001))),
        b"{\"run\":1}\n",
    )
    .unwrap();
    fs::write(root.join("queue.json"), b"{\"version\":1,\"items\":[]}").unwrap();
    fs::write(root.join("site-permissions.json"), b"{\"version\":1}").unwrap();
    // A run that died, a folder in the way, and a record nobody can read.
    drop(profile.prepare(&profile.load()));
    fs::write(state_path(&root), b"broken").unwrap();
    let foreign = session::sample_record(&uuid(3), &root);
    session::create_dir(&root, "2026-01-02", &foreign).unwrap();
    let before = files(&root);
    let backup = profile.portable();

    let mut workspace = profile.load();
    let report = profile.run(&mut workspace);
    assert_eq!(report.moved, vec![uuid(1), uuid(2)]);

    let after = files(&root);
    let workspace_file = profile.workspace_file();
    let records = root.join(crate::ai_workspace::WORKSPACE_RECORD_DIR);
    let mut retired = 0;
    for (path, bytes) in &before {
        if *path == workspace_file {
            continue;
        }
        let old_revision = path.parent() == Some(records.as_path())
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    report
                        .moved
                        .iter()
                        .any(|id| name.starts_with(&format!("{id}-")))
                });
        if old_revision {
            assert!(!path.exists());
            retired += 1;
            continue;
        }
        let still_there = after.iter().any(|(now, _)| now == path);
        let moved_whole = after
            .iter()
            .any(|(now, kept)| now.starts_with(replaced_dir(&root)) && kept == bytes);
        assert!(
            (still_there && fs::read(path).unwrap() == *bytes) || moved_whole,
            "{} is gone or changed",
            path.display()
        );
    }
    assert_eq!(retired, report.moved.len());
    assert_eq!(fs::read(backup_path(&root)).unwrap(), backup);
    for name in ["queue.json", "site-permissions.json"] {
        assert!(before
            .iter()
            .any(|(path, bytes)| *path == root.join(name) && fs::read(path).unwrap() == *bytes));
    }
    assert!(after.len() > before.len());
}

/// The text of a message of the model input.
fn said(message: &ModelMessage) -> (&'static str, Vec<String>) {
    match message {
        ModelMessage::User { content } => (
            "user",
            content
                .iter()
                .map(|part| match part {
                    ModelContent::Text(text) => text.clone(),
                    ModelContent::Image { .. } => "<image>".into(),
                })
                .collect(),
        ),
        ModelMessage::Assistant { content, .. } => (
            "assistant",
            content
                .iter()
                .map(|part| match part {
                    AssistantContent::Text { text, .. } => text.clone(),
                    _ => "<other>".into(),
                })
                .collect(),
        ),
        ModelMessage::ToolResult { .. } => ("tool", Vec::new()),
    }
}

#[test]
fn a_moved_conversation_gives_the_model_its_finished_turns() {
    let mut messages = pair(1001, "첫 질문", "첫 답");
    messages[0].attachments.push(MessageAttachment {
        kind: ContextKind::File,
        title: "메모.txt".into(),
        chars: 3,
        ..MessageAttachment::default()
    });
    messages.extend([
        user(1003, "멈춘 질문"),
        answer(1004, "하다 만 답", "cancelled"),
        user(1005, "실패한 질문"),
        answer(1006, "오류 전의 글", "error"),
    ]);
    messages.extend(pair(1007, "끝 질문", "끝 답"));
    let profile = Profile::with(&workspace(vec![conversation(1, "문맥", messages)]));
    let mut workspace = profile.load();
    profile.run(&mut workspace);

    let dir = profile.session(1);
    let loaded = Transcript::open(&dir.join("messages.jsonl")).unwrap();
    let input = to_model_messages(
        &loaded.rows,
        &ConvertOptions {
            session_dir: &dir,
            guard_tool_output: false,
        },
    );
    let input: Vec<(&str, Vec<String>)> = input.iter().map(said).collect();
    let text = |role: &'static str, parts: &[&str]| {
        (role, parts.iter().map(|part| (*part).to_owned()).collect())
    };
    assert_eq!(
        input,
        vec![
            // What was attached then is named after the question.
            text(
                "user",
                &[
                    "첫 질문",
                    "[Attached then, content not kept: file \"메모.txt\"]"
                ]
            ),
            text("assistant", &["첫 답"]),
            // The answer that was stopped and the one that failed are left
            // out, as the old structure left them out. Their questions
            // stay, as they do for every stopped turn of the runtime.
            text("user", &["멈춘 질문"]),
            text("user", &["실패한 질문"]),
            text("user", &["끝 질문"]),
            text("assistant", &["끝 답"]),
        ]
    );
    // The answers are the model's own: nothing of another provider is
    // handed back with them.
    assert!(to_model_messages(
        &loaded.rows,
        &ConvertOptions {
            session_dir: &dir,
            guard_tool_output: false,
        },
    )
    .iter()
    .all(|message| !matches!(
        message,
        ModelMessage::Assistant {
            provider_data: Some(_),
            ..
        }
    )));
}
