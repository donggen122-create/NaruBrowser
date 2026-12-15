use super::*;
use crate::agent_rt::provider::{ModelContent, ModelMessage};
use crate::agent_rt::transcript::{AssistantContent, Transcript};

/// 2026-11-10 06:04:05 UTC.
const CREATED: u64 = 1_794_290_645_000;

fn uuid(n: u64) -> String {
    format!("00000000-0000-4000-8000-{n:012x}")
}

fn said(n: u64, role: &str, text: &str, status: &str) -> StoredMessage {
    StoredMessage {
        id: uuid(n),
        ..StoredMessage::new(role, text.into(), status, None)
    }
}

/// A question with its answer; their ids are `n` and `n + 1`.
fn pair(n: u64, question: &str, reply: &str) -> Vec<StoredMessage> {
    vec![
        said(n, "user", question, "complete"),
        said(n + 1, "assistant", reply, "complete"),
    ]
}

fn old(n: u64, title: &str, messages: Vec<StoredMessage>) -> Conversation {
    ai_workspace::ConversationFields {
        exec_session: None,
        id: uuid(n),
        title: title.into(),
        project_id: None,
        provider: "openai-codex".into(),
        model: "gpt-test".into(),
        messages,
        archived: false,
        created_at: CREATED,
        updated_at: CREATED,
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

/// A core over the profile with the new runtime attached the way
/// the owner thread attaches it. The receiver is where the worker
/// of a move reports.
fn attached(profile: &TestProfile) -> (Core, Receiver<Message>) {
    let mut core = core(profile);
    let (sender, receiver) = mpsc::channel();
    let browser = agent_rt::browser::BrowserHost::new(Default::default());
    // The new runtime is the one in charge, as it is without
    // `NARU_AGENT_LEGACY` (docs/CEF_CUTOVER.md, T7).
    let setup = RtSetup {
        enabled: true,
        ..RtSetup::default()
    };
    core.attach_runtime(setup, sender, browser);
    (core, receiver)
}

/// [`attached`] over a workspace that holds `conversations`, the
/// first of them shown.
fn moving(profile: &TestProfile, conversations: Vec<Conversation>) -> (Core, Receiver<Message>) {
    let workspace = Workspace {
        active_id: conversations.first().map(|first| first.id.clone()),
        conversations,
        ..Workspace::default()
    };
    ai_workspace::save(&profile.0, &workspace).unwrap();
    attached(profile)
}

/// The state as a screen gets it.
fn ai(core: &mut Core) -> Value {
    core.sync_state();
    serde_json::to_value(&core.state).unwrap()
}

fn retry(core: &mut Core, id: Option<&str>) -> Result<(), String> {
    core.command_inner(Command::AiMigrationRetry {
        id: id.map(str::to_owned),
    })
}

/// `ai_send` to the conversation shown.
fn a_message() -> Command {
    Command::AiSend {
        provider: Provider::OpenAiCodex,
        model: "gpt-test".into(),
        prompt: "더 물어볼 것".into(),
        expected_active_id: None,
        steer: false,
        expected_turn_id: None,
        clear_queue: false,
        permission_mode: None,
        final_confirm: None,
        attachments: Vec::new(),
    }
}

/// Hands the core what the worker reports until the move is over.
fn wait_moved(core: &mut Core, receiver: &Receiver<Message>) {
    while core.migration.is_some() {
        let message = receiver
            .recv_timeout(Duration::from_secs(60))
            .expect("the worker of the move reports");
        match message {
            Message::MigrationProgress => core.migration_progress(),
            Message::MigrationPrepared => core.migration_prepared(),
            _ => {}
        }
    }
}

fn summary(ai: &Value, n: u64) -> &serde_json::Map<String, Value> {
    ai["workspace"]["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|conversation| conversation["id"] == uuid(n).as_str())
        .unwrap()
        .as_object()
        .unwrap()
}

#[test]
fn the_command_moves_the_conversations_and_the_state_follows_it() {
    let profile = TestProfile::new();
    let (mut core, receiver) = moving(
        &profile,
        vec![
            old(1, "하나", pair(1001, "첫째 질문", "첫째 답")),
            old(2, "둘", pair(1003, "둘째 질문", "둘째 답")),
        ],
    );
    let root = ai_migrate::account_root(&profile.0);
    let file = root.join("workspace.json");
    let stored = std::fs::read(&file).unwrap();
    let portable = ai_workspace::read_stored(&profile.0).unwrap().unwrap();
    // Until the command is sent nothing speaks of a move and
    // nothing is written.
    let before = ai(&mut core);
    assert!(!before.as_object().unwrap().contains_key("migration"));
    assert_eq!(before["messages"].as_array().unwrap().len(), 2);
    assert!(!summary(&before, 1).contains_key("migrated"));
    assert!(!summary(&before, 1).contains_key("runtime"));
    assert!(!ai_migrate::migration_dir(&root).exists());
    assert_eq!(std::fs::read(&file).unwrap(), stored);

    retry(&mut core, None).unwrap();
    // The move has begun and is not committed: the workspace is
    // closed to everything else, which is what locks a composer.
    let during = ai(&mut core);
    assert_eq!(during["migration"]["status"], "running");
    assert_eq!(during["migration"]["total"], 2);
    assert_eq!(during["workspace"]["ready"], false);
    assert_eq!(during["workspace"]["error"], MIGRATING);
    assert_eq!(during["error"], "");
    assert_eq!(retry(&mut core, None).unwrap_err(), MIGRATION_RUNNING);
    assert_eq!(core.command_inner(a_message()).unwrap_err(), MIGRATING);
    let renamed =
        core.edit_workspace(|workspace| workspace.rename_conversation(&uuid(1), "새 이름"));
    assert_eq!(renamed.unwrap_err(), MIGRATING);
    // Nothing starts by itself either: no routine, no waiting
    // message.
    assert!(core.engaged());
    assert_eq!(std::fs::read(&file).unwrap(), stored);

    wait_moved(&mut core, &receiver);
    let after = ai(&mut core);
    let backup = ai_migrate::backup_path(&root);
    assert_eq!(
        after["migration"],
        json!({"status": "done", "done": 2, "total": 2, "migrated": 2, "failed": [],
            "queue_items": [], "backup": backup.to_string_lossy()})
    );
    assert_eq!(after["workspace"]["ready"], true);
    assert_eq!(after["workspace"]["error"], "");
    assert!(!core.engaged());
    for n in [1, 2] {
        assert_eq!(summary(&after, n)["runtime"], "v1");
        assert!(!summary(&after, n).contains_key("migrated"));
    }
    // The conversation shown runs on the new runtime now: its
    // messages are the rows of its session.
    assert_eq!(after["messages"], json!([]));
    assert_eq!(after["session"]["id"], uuid(1).as_str());
    assert_eq!(after["session"]["status"], "idle");
    let used = core
        .rt
        .as_ref()
        .unwrap()
        .runtime
        .session_use(&uuid(2), None)
        .unwrap();
    assert_eq!((used.messages, used.turns), (1, 1));
    // The runtime lists the folders that were made without it.
    assert_eq!(core.rt_sessions().len(), 2);
    // The file is what is in memory, and the backup is the file as
    // it was.
    let on_disk = ai_workspace::load(&profile.0).unwrap();
    assert_eq!(on_disk, core.workspace);
    assert!(on_disk
        .conversations
        .iter()
        .all(|conversation| conversation.is_v1() && conversation.messages.is_empty()));
    assert_eq!(std::fs::read(&backup).unwrap(), portable);
    // With nothing left to move the command does nothing.
    retry(&mut core, None).unwrap();
    assert!(core.migration.is_none());
}

#[test]
fn migrated_browser_history_is_read_only_profile_scoped_and_paged() {
    use crate::agent_contract::{
        new_id, AgentProvider, AgentRequest, BrowserScope, CallName, Effect, ErrorCode, RunKey,
        ToolStatus,
    };
    use crate::agent_journal::{
        journal_path, ApprovalDecision, JournalEvent, RunHeader, RunJournal, RunStatus,
        ToolSummary,
    };
    use agent_rt::transcript::{LifecycleEvent, Row, TurnLifecycleRow};

    fn journal_with_decisions(profile: &TestProfile, conversation: u64, user: u64) -> String {
        let run = RunKey::new(1);
        let request = AgentRequest {
            request_id: 1,
            conversation_id: uuid(conversation),
            user_message_id: uuid(user),
            assistant_message_id: uuid(user + 1),
            provider: AgentProvider::ClaudeCode,
            model: "model".into(),
            prompt: "not part of the journal".into(),
            instructions: None,
            history: Vec::new(),
            scope: BrowserScope::default(),
        };
        let mut journal =
            RunJournal::create(&profile.0, RunHeader::new(run.clone(), &request, CREATED)).unwrap();
        for (decision, summary) in [
            (
                ApprovalDecision::AllowOnce,
                ToolSummary {
                    status: ToolStatus::Ok,
                    effect: Effect::Applied,
                    error_code: None,
                },
            ),
            (
                ApprovalDecision::Deny,
                ToolSummary {
                    status: ToolStatus::Denied,
                    effect: Effect::None,
                    error_code: Some(ErrorCode::UserDenied),
                },
            ),
        ] {
            let call_id = new_id();
            let approval_id = new_id();
            journal
                .append(JournalEvent::ToolProposed {
                    call_id: call_id.clone(),
                    tool: CallName::Navigate,
                    args_digest: "a".repeat(64),
                    provider_call_id_digest: None,
                    fill_chars: None,
                })
                .unwrap();
            journal
                .append(JournalEvent::ApprovalRequested {
                    call_id: call_id.clone(),
                    approval_id: approval_id.clone(),
                })
                .unwrap();
            journal
                .append(JournalEvent::ApprovalDecided {
                    call_id: call_id.clone(),
                    approval_id,
                    decision,
                })
                .unwrap();
            if decision.allows() {
                journal.dispatch_started(&call_id).unwrap();
            }
            journal
                .append(JournalEvent::ToolFinished { call_id, summary })
                .unwrap();
        }
        journal
            .append(JournalEvent::RunFinished {
                status: RunStatus::Completed,
            })
            .unwrap();
        run.run_id
    }

    fn query(core: &mut Core, conversation: u64, after: Value) -> Value {
        let command = serde_json::from_value::<Command>(json!({
            "type": "ai_task_migrated_history", "conversation_id": uuid(conversation), "after": after
        })).unwrap();
        let (send, receive) = mpsc::channel();
        core.command_with_reply(command, Box::new(move |result| send.send(result).unwrap()));
        let (reply, result) = core.take_finished().pop().unwrap();
        result.unwrap();
        reply(Ok(CommandDone {
            revision: 1,
            queued: None,
            fields: None,
        }));
        fields(receive.recv().unwrap().unwrap())["history"].clone()
    }

    let profile = TestProfile::new();
    let other_profile = TestProfile::new();
    let first = journal_with_decisions(&profile, 1, 1001);
    let last = journal_with_decisions(&profile, 1, 1021);
    let foreign_conversation = journal_with_decisions(&profile, 2, 2001);
    let foreign_profile = journal_with_decisions(&other_profile, 1, 1005);
    let native = journal_with_decisions(&profile, 1, 3001);
    let corrupt = new_id();
    std::fs::write(journal_path(&profile.0, &corrupt).unwrap(), b"{}\n").unwrap();

    let mut messages = Vec::new();
    for index in 0..11 {
        let mut turn = pair(1001 + 2 * index, "개인 질문", "개인 답변");
        let run_id = match index {
            0 => Some(&first),
            1 => Some(&foreign_conversation),
            2 => Some(&foreign_profile),
            3 => Some(&corrupt),
            10 => Some(&last),
            _ => None,
        };
        for message in &mut turn {
            message.run_id = run_id.cloned();
        }
        messages.extend(turn);
    }
    let mut other = pair(2001, "다른 대화 질문", "다른 대화 답변");
    other[0].run_id = Some(foreign_conversation.clone());
    let (mut core, receiver) = moving(
        &profile,
        vec![old(1, "하나", messages), old(2, "둘", other)],
    );
    retry(&mut core, None).unwrap();
    wait_moved(&mut core, &receiver);
    let root = ai_migrate::account_root(&profile.0);
    let dir = agent_rt::session::find_dir(&root, &uuid(1))
        .unwrap()
        .unwrap();
    let path = dir.join(agent_rt::transcript::FILE_NAME);
    let mut transcript = Transcript::open(&path).unwrap().transcript;
    transcript
        .append(&Row::TurnLifecycle(TurnLifecycleRow {
            timestamp: CREATED as i64 + 500,
            event: LifecycleEvent::Start,
            turn_id: new_id(),
            run_id: native,
            status: None,
        }))
        .unwrap();

    let journal_file = journal_path(&profile.0, &first).unwrap();
    let journal_before = std::fs::read(&journal_file).unwrap();
    let transcript_before = std::fs::read(&path).unwrap();
    let page = query(&mut core, 1, Value::Null);
    assert_eq!(
        page["runs"],
        json!([{
            "run_id": first, "started_at_ms": CREATED, "status": "completed", "calls": [
                {"tool":"navigate", "approval_requested":true, "decision":"allow_once", "approval_expired":false, "effect_uncertain":false, "result":{"status":"ok", "effect":"applied", "error_code":null}},
                {"tool":"navigate", "approval_requested":true, "decision":"deny", "approval_expired":false, "effect_uncertain":false, "result":{"status":"denied", "effect":"none", "error_code":"user_denied"}}
            ]
        }])
    );
    assert!(page["next"].is_u64());
    assert_eq!(page["unreadable"], 1);
    let last_page = query(&mut core, 1, page["next"].clone());
    assert_eq!(last_page["runs"].as_array().unwrap().len(), 1);
    assert_eq!(last_page["runs"][0]["run_id"], last);
    assert!(last_page["next"].is_null());
    assert_eq!(last_page["unreadable"], 0);
    let other_page = query(&mut core, 2, Value::Null);
    assert_eq!(other_page["runs"].as_array().unwrap().len(), 1);
    assert_eq!(other_page["runs"][0]["run_id"], foreign_conversation);
    assert_eq!(core.workspace.active_id.as_deref(), Some(uuid(1).as_str()));
    assert_eq!(std::fs::read(&journal_file).unwrap(), journal_before);
    assert_eq!(std::fs::read(&path).unwrap(), transcript_before);
    assert!(!core.engaged());

    let foreign = journal_path(&other_profile.0, &foreign_profile).unwrap();
    let link = journal_path(&profile.0, &foreign_profile).unwrap();
    std::fs::hard_link(&foreign, &link).expect("test profile storage supports hard links");
    let linked_page = query(&mut core, 1, Value::Null);
    assert_eq!(linked_page["runs"], page["runs"]);
    assert_eq!(linked_page["unreadable"], 2);

    for file in [dir.join(agent_rt::session::SESSION_FILE), path] {
        let foreign = other_profile.0.join(file.file_name().unwrap());
        let original = std::fs::read(&file).unwrap();
        std::fs::rename(&file, &foreign).unwrap();
        std::fs::hard_link(&foreign, &file).unwrap();
        assert!(core.migrated_task_history(&uuid(1), None).is_err());
        std::fs::remove_file(&file).unwrap();
        std::fs::rename(&foreign, &file).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), original);
    }

    #[cfg(windows)]
    {
        let runs = root.join("runs");
        let saved = root.join("runs-original");
        let target = foreign.parent().unwrap();
        std::fs::rename(&runs, &saved).unwrap();
        let made = crate::skill_store::testing::make_junction(&runs, target);
        let refused = made && core.migrated_task_history(&uuid(1), None).is_err();
        if made {
            std::fs::remove_dir(&runs).unwrap();
        }
        std::fs::rename(&saved, &runs).unwrap();
        assert!(
            made && refused,
            "a junction to the other profile is refused"
        );
    }
}

#[test]
fn a_conversation_that_could_not_be_moved_is_read_and_not_written_to() {
    let profile = TestProfile::new();
    let (mut core, receiver) = moving(
        &profile,
        vec![
            old(1, "막힌 대화", pair(1001, "첫째 질문", "첫째 답")),
            old(2, "둘", pair(1003, "둘째 질문", "둘째 답")),
        ],
    );
    // The session folder of somebody else is in the way of the
    // first one.
    let root = ai_migrate::account_root(&profile.0);
    let foreign = agent_rt::session::sample_record(&uuid(1), &root);
    let blocker = agent_rt::session::create_dir(&root, "2026-01-02", &foreign).unwrap();

    retry(&mut core, None).unwrap();
    wait_moved(&mut core, &receiver);
    let state = ai(&mut core);
    assert_eq!(state["migration"]["status"], "done_with_errors");
    assert_eq!(state["migration"]["migrated"], 1);
    assert_eq!(
        state["migration"]["failed"],
        json!([{"id": uuid(1), "title": "막힌 대화",
            "reason": "세션 폴더가 이미 있습니다"}])
    );
    assert_eq!(summary(&state, 1)["migrated"], false);
    assert!(!summary(&state, 1).contains_key("runtime"));
    assert_eq!(summary(&state, 2)["runtime"], "v1");
    assert!(!summary(&state, 2).contains_key("migrated"));
    // It is read as before: its messages are `ai.messages`.
    let texts: Vec<&str> = state["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["첫째 질문", "첫째 답"]);
    assert!(!state.as_object().unwrap().contains_key("session"));
    // A message to it is refused and nothing is stored.
    assert_eq!(
        core.command_inner(a_message()).unwrap_err(),
        MIGRATION_READ_ONLY
    );
    assert_eq!(core.workspace.conversations[0].messages.len(), 2);

    // After a restart it is still one that could not be moved.
    drop(core);
    drop(receiver);
    let (mut core, receiver) = attached(&profile);
    let restarted = ai(&mut core);
    assert_eq!(restarted["migration"]["status"], "done_with_errors");
    assert_eq!(
        restarted["migration"]["failed"],
        state["migration"]["failed"]
    );
    assert_eq!(summary(&restarted, 1)["migrated"], false);
    assert_eq!(
        core.command_inner(a_message()).unwrap_err(),
        MIGRATION_READ_ONLY
    );

    // What was in the way is gone, and the one conversation is
    // tried again.
    std::fs::rename(blocker, profile.0.join("out-of-the-way")).unwrap();
    retry(&mut core, Some(&uuid(1))).unwrap();
    assert_eq!(ai(&mut core)["migration"]["total"], 1);
    wait_moved(&mut core, &receiver);
    let moved = ai(&mut core);
    assert_eq!(moved["migration"]["status"], "done");
    assert_eq!(moved["migration"]["migrated"], 2);
    assert_eq!(moved["migration"]["failed"], json!([]));
    assert_eq!(summary(&moved, 1)["runtime"], "v1");
    assert!(!summary(&moved, 1).contains_key("migrated"));
    assert_eq!(moved["messages"], json!([]));
    assert_eq!(moved["session"]["status"], "idle");
    // One that is moved is not moved again, and one nobody knows
    // is not found.
    assert_eq!(
        retry(&mut core, Some(&uuid(1))).unwrap_err(),
        MIGRATION_MOVED
    );
    assert_eq!(
        retry(&mut core, Some(&uuid(9))).unwrap_err(),
        "대화를 찾을 수 없습니다."
    );
}

#[test]
fn a_move_the_closing_application_cuts_short_leaves_every_conversation_whole() {
    let profile = TestProfile::new();
    let conversations: Vec<Conversation> = (1..=6)
        .map(|n| {
            old(
                n,
                &format!("대화 {n}"),
                pair(1000 + n * 2, &format!("질문 {n}"), &format!("답 {n}")),
            )
        })
        .collect();
    let before = conversations.clone();
    let (mut core, _receiver) = moving(&profile, conversations);
    retry(&mut core, None).unwrap();
    // The application closes at once: the worker ends before its
    // next conversation and what it has checked is committed.
    core.begin_shutdown();
    core.shutdown();
    assert!(core.migration.is_none());

    let root = ai_migrate::account_root(&profile.0);
    let stored = ai_workspace::load(&profile.0).unwrap();
    assert_eq!(stored, core.workspace);
    let mut moved = 0;
    for (conversation, was) in stored.conversations.iter().zip(&before) {
        let Some(folder) = &conversation.session_dir else {
            // Not moved: as it was.
            assert_eq!(conversation, was);
            continue;
        };
        // Moved: its messages are the rows of its session.
        moved += 1;
        assert!(conversation.is_v1() && conversation.messages.is_empty());
        let transcript = agent_rt::session::sessions_root(&root)
            .join(folder)
            .join("messages.jsonl");
        assert_eq!(Transcript::open(&transcript).unwrap().rows.len(), 4);
    }
    // The record says how far the move came, and that it is not
    // over unless it got to every conversation.
    let state = ai_migrate::read_state(&root).unwrap().unwrap();
    assert_eq!(state.migrated, moved);
    assert!(state.failed.is_empty());
    assert_eq!(state.status == ai_migrate::Status::Done, moved == 6);

    // At the next start a move that did not end is not one that is
    // going on: nothing is locked, and nothing is moved by itself.
    drop(core);
    let (mut core, _receiver) = attached(&profile);
    let restarted = ai(&mut core);
    let status = if moved == 6 { "done" } else { "none" };
    assert_eq!(restarted["migration"]["status"], status);
    assert_eq!(restarted["migration"]["migrated"], moved);
    assert_eq!(restarted["workspace"]["ready"], true);
    assert!(core.migration.is_none());
    assert_eq!(ai_workspace::load(&profile.0).unwrap(), stored);
}

#[test]
fn the_owner_thread_takes_the_command_and_publishes_the_move() {
    let profile = TestProfile::new();
    let workspace = Workspace {
        active_id: Some(uuid(1)),
        conversations: vec![old(1, "하나", pair(1001, "질문", "답"))],
        ..Workspace::default()
    };
    ai_workspace::save(&profile.0.join(DATA_DIR_NAME), &workspace).unwrap();
    let handle = ShellCore::start(&profile.0).unwrap();
    let (_, before) = state(&handle);
    assert!(!before.as_object().unwrap().contains_key("migration"));
    assert_eq!(before["messages"].as_array().unwrap().len(), 2);

    send(&handle, json!({"type": "ai_migration_retry"})).unwrap();
    let (_, ai) = wait_until(&handle, |ai| ai["migration"]["status"] == "done");
    assert_eq!(ai["migration"]["migrated"], 1);
    assert_eq!(ai["migration"]["failed"], json!([]));
    assert_eq!(ai["workspace"]["ready"], true);
    assert_eq!(ai["workspace"]["error"], "");
    assert_eq!(ai["workspace"]["conversations"][0]["runtime"], "v1");
    assert_eq!(ai["messages"], json!([]));
    assert_eq!(ai["session"]["status"], "idle");
    // The id is the only field the command has.
    assert_eq!(
        send(&handle, json!({"type": "ai_migration_retry", "all": true})),
        Err(CommandError::BadCommand)
    );
    assert_eq!(
        rejected(send(
            &handle,
            json!({"type": "ai_migration_retry", "id": uuid(1)})
        )),
        MIGRATION_MOVED
    );
    handle.shutdown();
}

#[test]
fn the_conversations_of_the_old_structure_are_moved_when_the_application_starts() {
    let saved = |profile: &TestProfile| {
        let workspace = Workspace {
            active_id: Some(uuid(1)),
            conversations: vec![
                old(1, "하나", pair(1001, "질문", "답")),
                old(2, "둘", pair(1003, "둘째 질문", "둘째 답")),
            ],
            ..Workspace::default()
        };
        ai_workspace::save(&profile.0.join(DATA_DIR_NAME), &workspace).unwrap();
    };
    // The new runtime is in charge: nobody sends a command.
    let profile = TestProfile::new();
    saved(&profile);
    let setup = RtSetup {
        enabled: true,
        ..RtSetup::default()
    };
    let handle = ShellCore::start_with_rt(&profile.0, setup).unwrap();
    let (_, ai) = wait_until(&handle, |ai| ai["migration"]["status"] == "done");
    assert_eq!(ai["migration"]["migrated"], 2);
    assert_eq!(ai["migration"]["failed"], json!([]));
    assert_eq!(ai["error"], "");
    assert_eq!(ai["workspace"]["ready"], true);
    assert_eq!(ai["workspace"]["conversations"][0]["runtime"], "v1");
    assert_eq!(ai["workspace"]["conversations"][1]["runtime"], "v1");
    handle.shutdown();
    // A second start finds nothing to move and says nothing new.
    let setup = RtSetup {
        enabled: true,
        ..RtSetup::default()
    };
    let handle = ShellCore::start_with_rt(&profile.0, setup).unwrap();
    let (_, again) = state(&handle);
    assert_eq!(again["migration"]["status"], "done");
    assert_eq!(again["migration"]["migrated"], 2);
    assert_eq!(again["workspace"]["ready"], true);
    handle.shutdown();

    // The old structure was asked for: nothing is moved by itself.
    let profile = TestProfile::new();
    saved(&profile);
    let handle = ShellCore::start_with_rt(&profile.0, RtSetup::default()).unwrap();
    let (_, ai) = state(&handle);
    assert!(!ai.as_object().unwrap().contains_key("migration"));
    assert!(!ai["workspace"]["conversations"][0]
        .as_object()
        .unwrap()
        .contains_key("runtime"));
    assert_eq!(ai["messages"].as_array().unwrap().len(), 2);
    handle.shutdown();
}

#[test]
fn a_moved_conversation_gives_the_model_what_the_old_structure_sent() {
    let mut messages = pair(1001, "첫 질문", "첫 답");
    messages.extend(pair(1003, "둘째 질문", "둘째 답"));
    messages.extend([
        said(1005, "user", "멈춘 질문", "complete"),
        said(1006, "assistant", "하다 만 답", "cancelled"),
        said(1007, "user", "실패한 질문", "complete"),
        said(1008, "assistant", "", "error"),
    ]);
    messages.extend(pair(1009, "끝 질문", "끝 답"));
    // What the old structure sent with the next message: the
    // turns that finished.
    let sent_before: Vec<(String, String)> = complete_history(&messages)
        .into_iter()
        .map(|message| (message.role, message.text))
        .collect();
    assert_eq!(sent_before.len(), 6);

    let profile = TestProfile::new();
    let (mut core, receiver) = moving(&profile, vec![old(1, "문맥", messages)]);
    retry(&mut core, None).unwrap();
    wait_moved(&mut core, &receiver);
    let dir = agent_rt::session::find_dir(&ai_migrate::account_root(&profile.0), &uuid(1))
        .unwrap()
        .unwrap();
    let rows = Transcript::open(&dir.join("messages.jsonl")).unwrap().rows;
    let input = agent_rt::context::to_model_messages(
        &rows,
        &agent_rt::context::ConvertOptions {
            session_dir: &dir,
            guard_tool_output: false,
        },
    );
    let sent_now: Vec<(String, String)> = input
        .iter()
        .map(|message| match message {
            ModelMessage::User { content } => (
                "user".to_owned(),
                content
                    .iter()
                    .map(|part| match part {
                        ModelContent::Text(text) => text.as_str(),
                        ModelContent::Image { .. } => "<image>",
                    })
                    .collect(),
            ),
            ModelMessage::Assistant { content, .. } => (
                "assistant".to_owned(),
                content
                    .iter()
                    .map(|part| match part {
                        AssistantContent::Text { text, .. } => text.as_str(),
                        _ => "<other>",
                    })
                    .collect(),
            ),
            ModelMessage::ToolResult { .. } => ("tool".to_owned(), String::new()),
        })
        .collect();
    // The answer that was stopped and the one that failed are left
    // out, as before. Their questions stay, as the question of
    // every stopped turn of the runtime does; the old structure
    // left those out with their answers. Everything else is what
    // the old structure sent, in its order.
    let unfinished = ["멈춘 질문", "실패한 질문"];
    let finished: Vec<(String, String)> = sent_now
        .iter()
        .filter(|(role, text)| !(role == "user" && unfinished.contains(&text.as_str())))
        .cloned()
        .collect();
    assert_eq!(finished, sent_before);
    assert_eq!(sent_now.len(), sent_before.len() + unfinished.len());
    assert!(sent_now.iter().all(|(_, text)| text != "하다 만 답"));
}
