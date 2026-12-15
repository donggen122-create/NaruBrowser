use super::*;

#[test]
fn a_routine_keeps_the_newest_conversations_of_its_runs_and_deletes_the_older_ones() {
    let shell = shell(Scenario::Echo);
    // A conversation of the user, shown all along.
    let mine = conversation_id(&said(&shell, "내 질문"));
    create_routine(&shell.handle, "아침 요약", daily(), json!("new"), "off").unwrap();
    let routine_id = routine(&state(&shell.handle).1, "아침 요약")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut made = Vec::new();
    for _ in 0..ROUTINE_RUNS_KEPT {
        made.push(made_by_last_run(&run_routine(&shell, &routine_id)));
    }
    // As many runs as are kept: every conversation is there.
    let (_, ai) = state(&shell.handle);
    let ids = conversations(&ai);
    assert_eq!(ids.len(), ROUTINE_RUNS_KEPT + 2);
    assert!(ids.contains(
        routine(&ai, "아침 요약")["home_conversation_id"]
            .as_str()
            .unwrap()
    ));
    assert!(made
        .iter()
        .all(|id| ids.contains(id) && has_session(&shell.profile, id)));

    // One more run: the conversation of the first one goes, with
    // its session folder, and nothing else does.
    let first = session_dir(&shell, &made[0]);
    let ai = run_routine(&shell, &routine_id);
    made.push(made_by_last_run(&ai));
    let ids = conversations(&ai);
    assert_eq!(ids.len(), ROUTINE_RUNS_KEPT + 2);
    assert!(ids.contains(
        routine(&ai, "아침 요약")["home_conversation_id"]
            .as_str()
            .unwrap()
    ));
    assert!(!ids.contains(&made[0]));
    assert!(!first.exists());
    assert!(made[1..]
        .iter()
        .all(|id| ids.contains(id) && has_session(&shell.profile, id)));
    assert!(ids.contains(&mine));
    assert_eq!(conversation_id(&ai), mine);
    assert_eq!(ai["error"], "");
    // The history is longer than the conversations kept: the newest
    // runs have theirs, the oldest has none left.
    let history = runs(&ai, "아침 요약");
    assert_eq!(history.len(), ROUTINE_RUNS_KEPT + 1);
    assert!(history.len() <= routines::MAX_HISTORY);
    assert!(history[..ROUTINE_RUNS_KEPT]
        .iter()
        .all(|run| run["status"] == "completed"
            && ids.contains(run["conversation_id"].as_str().unwrap())));
    assert!(!ids.contains(
        history[ROUTINE_RUNS_KEPT]["conversation_id"]
            .as_str()
            .unwrap()
    ));

    // After a restart no session is in memory: the files say the
    // same, and the next run takes the next conversation away.
    shell.handle.shutdown();
    let Shell { profile, .. } = shell;
    let shell = shell_in(profile, true, Some(Scenario::Echo));
    let second = session_dir(&shell, &made[1]);
    let ai = run_routine(&shell, &routine_id);
    made.push(made_by_last_run(&ai));
    let ids = conversations(&ai);
    assert_eq!(ids.len(), ROUTINE_RUNS_KEPT + 2);
    assert!(ids.contains(
        routine(&ai, "아침 요약")["home_conversation_id"]
            .as_str()
            .unwrap()
    ));
    assert!(!ids.contains(&made[1]));
    assert!(!second.exists());
    assert!(made[2..]
        .iter()
        .all(|id| ids.contains(id) && has_session(&shell.profile, id)));
    assert!(ids.contains(&mine));
    // The workspace file names what the state names.
    shell.handle.shutdown();
    let stored = ai_workspace::load(&shell.profile.0.join(DATA_DIR_NAME)).unwrap();
    let stored: HashSet<String> = stored
        .conversations
        .into_iter()
        .map(|conversation| conversation.id.clone())
        .collect();
    assert_eq!(stored, ids);
}

#[test]
fn a_conversation_of_a_run_that_was_touched_goes_on_or_was_stopped_is_never_deleted() {
    const NAME: &str = "아침 요약";
    let (profile, routine_id) = profile_with_routine(NAME);
    let data = profile.0.join(DATA_DIR_NAME);
    let mut workspace = ai_workspace::load(&data).unwrap();
    // The old ones, oldest first. Two of them are as their run left
    // them, the first and the last, and the run of one failed: they
    // are the ones that go.
    let mut made_at = 1_000;
    let mut old = |workspace: &mut Workspace,
                   routine: &str,
                   title: &str,
                   edit: &dyn Fn(&mut SessionRecord, &mut Used)| {
        made_at += 1;
        left_run(&profile, workspace, routine, title, made_at, edit)
    };
    let goes_first = old(&mut workspace, &routine_id, NAME, &as_it_ended);
    // Touched by the user: these are theirs.
    let wrote = old(&mut workspace, &routine_id, NAME, &as_it_ended);
    let wrote_before = old(&mut workspace, &routine_id, NAME, &|_, used| {
        used.messages = 2;
    });
    // A run the user told to go on: no message was written for that.
    let went_on = old(&mut workspace, &routine_id, NAME, &|_, used| {
        used.turns = 2;
    });
    let queued = old(&mut workspace, &routine_id, NAME, &|record, _| {
        record.queued_messages.push(QueuedMessage {
            intake_id: String::new(),
            routine_notification: None,
            timestamp: 5,
            content: vec![ContentPart::text("끝나면")],
            attachments: Vec::new(),
            notes: Vec::new(),
        });
    });
    let steered = old(&mut workspace, &routine_id, NAME, &|record, _| {
        record.steering_messages.push(SteeringItem {
            id: "st1".into(),
            timestamp: 5,
            content: "지금".into(),
            after: None,
            attachments: Vec::new(),
            notes: Vec::new(),
        });
    });
    let renamed = old(&mut workspace, &routine_id, NAME, &as_it_ended);
    let archived = old(&mut workspace, &routine_id, NAME, &as_it_ended);
    let in_project = old(&mut workspace, &routine_id, NAME, &as_it_ended);
    let chosen = old(&mut workspace, &routine_id, NAME, &as_it_ended);
    let shown = old(&mut workspace, &routine_id, NAME, &as_it_ended);
    // A run that failed is over like one that ended.
    let failed = old(&mut workspace, &routine_id, NAME, &|record, _| {
        record.status = SessionStatus::Errored;
    });
    // Something goes on, or somebody stopped the run.
    let stopped = old(&mut workspace, &routine_id, NAME, &|record, _| {
        record.status = SessionStatus::Interrupted;
    });
    let aborted = old(&mut workspace, &routine_id, NAME, &|record, _| {
        record.status = SessionStatus::Aborted;
    });
    let died = old(&mut workspace, &routine_id, NAME, &|record, _| {
        record.status = SessionStatus::Running;
    });
    let asks = old(&mut workspace, &routine_id, NAME, &|record, _| {
        record.status = SessionStatus::Suspended;
        record.suspension = Some(Suspension {
            id: "sp1".into(),
            kind: SuspensionKind::Approval,
            tool_call_id: "c1".into(),
            request: json!({"type": "tool", "name": "track"}),
            created_at_ms: 5,
            expires_at_ms: None,
            pre_execution: false,
            assistant_row: None,
            response: None,
            resolved_at_ms: None,
            earlier: Vec::new(),
        });
    });
    // What cannot be read is not known to be untouched.
    let nothing_sent = old(&mut workspace, &routine_id, NAME, &|_, used| {
        used.messages = 0;
    });
    let no_record = old(&mut workspace, &routine_id, NAME, &as_it_ended);
    let no_folder = old(&mut workspace, &routine_id, NAME, &as_it_ended);
    for (id, whole) in [(&no_record, false), (&no_folder, true)] {
        let dir = rt_session::find_dir(&account_root(&profile), id)
            .unwrap()
            .unwrap();
        if whole {
            std::fs::remove_dir_all(dir).unwrap();
        } else {
            std::fs::remove_file(dir.join("session.json")).unwrap();
        }
    }
    // Not this routine's: the run of a routine that is gone, and a
    // conversation of the user with the same title.
    let gone_routine = format!("r_{}", "0".repeat(32));
    let of_another = old(&mut workspace, &gone_routine, NAME, &as_it_ended);
    let users_own = old(&mut workspace, &routine_id, NAME, &|record, _| {
        record.routine_id = None;
    });
    let goes_last = old(&mut workspace, &routine_id, NAME, &as_it_ended);
    // The newest ones: with the run that starts they are all a
    // routine keeps.
    let newest: Vec<String> = (0..ROUTINE_RUNS_KEPT as u64 - 1)
        .map(|n| {
            left_run(
                &profile,
                &mut workspace,
                &routine_id,
                NAME,
                2_000 + n,
                &as_it_ended,
            )
        })
        .collect();
    ai_workspace::save(&data, &workspace).unwrap();

    let shell = shell_in(profile, true, Some(Scenario::Echo));
    let command = |command: Value| send(&shell.handle, command).unwrap();
    // The user writes in one, renames one, puts one away and one
    // into a project, names one for the runs of another routine and
    // looks at one.
    command(json!({"type": "ai_select_conversation", "id": wrote}));
    said(&shell, "하나만 더 물을게");
    command(json!({"type": "ai_rename_conversation", "id": renamed,
        "title": "내가 붙인 이름"}));
    command(json!({"type": "ai_archive_conversation", "id": archived,
        "archived": true}));
    command(json!({"type": "ai_create_project", "name": "일", "instructions": ""}));
    let project = state(&shell.handle).1["workspace"]["projects"][0]["id"].clone();
    command(json!({"type": "ai_assign_project", "id": in_project,
        "project_id": project}));
    create_routine(
        &shell.handle,
        "다른 루틴",
        daily(),
        json!({"conversation_id": chosen}),
        "off",
    )
    .unwrap();
    command(json!({"type": "ai_select_conversation", "id": shown}));

    let ai = run_routine(&shell, &routine_id);
    assert_eq!(runs(&ai, NAME)[0]["status"], "completed");
    assert_eq!(ai["error"], "");
    let ids = conversations(&ai);
    // The two that were left as they ended and the one that failed
    // are gone with their folders.
    for id in [&goes_first, &failed, &goes_last] {
        assert!(!ids.contains(id));
        assert!(!has_session(&shell.profile, id));
    }
    let stays = [
        ("wrote", &wrote),
        ("wrote before", &wrote_before),
        ("went on", &went_on),
        ("queued", &queued),
        ("steered", &steered),
        ("renamed", &renamed),
        ("archived", &archived),
        ("in a project", &in_project),
        ("chosen by a routine", &chosen),
        ("shown", &shown),
        ("stopped", &stopped),
        ("aborted", &aborted),
        ("died", &died),
        ("asks", &asks),
        ("nothing sent", &nothing_sent),
        ("no record", &no_record),
        ("of another routine", &of_another),
        ("the user's own", &users_own),
    ];
    for (why, id) in stays {
        assert!(ids.contains(id), "{why}");
        assert!(has_session(&shell.profile, id), "{why}");
    }
    assert!(ids.contains(&no_folder));
    assert!(newest
        .iter()
        .all(|id| ids.contains(id) && has_session(&shell.profile, id)));
    assert_eq!(conversation_id(&ai), shown);

    // The next run: the oldest of the newest ones is one too many
    // now and goes; what goes on or was stopped still stays,
    // however old it is.
    let ai = run_routine(&shell, &routine_id);
    let ids = conversations(&ai);
    assert!(!ids.contains(&newest[0]));
    assert!(!has_session(&shell.profile, &newest[0]));
    assert!(newest[1..].iter().all(|id| ids.contains(id)));
    for (why, id) in stays {
        assert!(ids.contains(id), "{why}");
        assert!(has_session(&shell.profile, id), "{why}");
    }
}

#[test]
fn a_run_the_user_tells_to_go_on_keeps_its_conversation_and_the_new_run_starts() {
    let (profile, routine_id) = profile_with_routine("오래");
    let data = profile.0.join(DATA_DIR_NAME);
    let mut workspace = ai_workspace::load(&data).unwrap();
    // The two old ones were made when the clock was ahead of what it
    // said later: the list still tells which ones are older.
    let left_alone = left_run(
        &profile,
        &mut workspace,
        &routine_id,
        "오래",
        9_001,
        &as_it_ended,
    );
    let resumed = left_run(
        &profile,
        &mut workspace,
        &routine_id,
        "오래",
        9_002,
        &|record, _| record.status = SessionStatus::Interrupted,
    );
    let newest: Vec<String> = (0..ROUTINE_RUNS_KEPT as u64 - 1)
        .map(|n| {
            left_run(
                &profile,
                &mut workspace,
                &routine_id,
                "오래",
                2_000 + n,
                &as_it_ended,
            )
        })
        .collect();
    ai_workspace::save(&data, &workspace).unwrap();

    let shell = shell_in(profile, true, Some(Scenario::Slow));
    shell.clock.hold_sleeps();
    // The user lets the run that was stopped go on. No message is
    // written for that; it runs, and it is the user's run now.
    send(
        &shell.handle,
        json!({"type": "ai_session_continue", "conversation_id": resumed}),
    )
    .unwrap();
    shell.clock.wait_sleeping();
    send(
        &shell.handle,
        json!({"type": "ai_routine_run_now", "id": routine_id}),
    )
    .unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["routines"]["running"]["conversation_id"].is_string()
    });
    let running = ai["routines"]["running"]["conversation_id"]
        .as_str()
        .unwrap();
    let ids = conversations(&ai);
    // The run has started and its conversation is there; the one
    // nobody touched went, the one that runs again did not.
    assert!(ids.contains(running));
    assert!(!ids.contains(&left_alone));
    assert!(!has_session(&shell.profile, &left_alone));
    assert!(ids.contains(&resumed));
    assert!(has_session(&shell.profile, &resumed));
    assert!(newest.iter().all(|id| ids.contains(id)));
    let status = |id: &str| {
        ai["tasks"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["conversation_id"] == id)
            .map(|item| item["status"].clone())
    };
    assert_eq!(status(&resumed), Some(json!("running")));
    assert_eq!(status(running), Some(json!("running")));
}

#[test]
fn the_conversations_of_old_runs_are_looked_at_again_when_a_run_has_ended() {
    const NAME: &str = "오래";
    let (profile, routine_id) = profile_with_routine(NAME);
    let data = profile.0.join(DATA_DIR_NAME);
    let mut workspace = ai_workspace::load(&data).unwrap();
    // Two old ones the user had put away, and as many newer ones
    // as a routine keeps.
    let away: Vec<String> = (0..2)
        .map(|n| {
            let id = left_run(
                &profile,
                &mut workspace,
                &routine_id,
                NAME,
                1_000 + n,
                &as_it_ended,
            );
            workspace.set_archived(&id, true).unwrap();
            id
        })
        .collect();
    let newest: Vec<String> = (0..ROUTINE_RUNS_KEPT as u64)
        .map(|n| {
            left_run(
                &profile,
                &mut workspace,
                &routine_id,
                NAME,
                2_000 + n,
                &as_it_ended,
            )
        })
        .collect();
    ai_workspace::save(&data, &workspace).unwrap();

    let shell = shell_in(profile, true, Some(Scenario::Slow));
    shell.clock.hold_sleeps();
    send(
        &shell.handle,
        json!({"type": "ai_routine_run_now", "id": routine_id}),
    )
    .unwrap();
    shell.clock.wait_sleeping();
    let (_, ai) = state(&shell.handle);
    let run = ai["routines"]["running"]["conversation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // When the run started, the oldest one nobody had touched went.
    let ids = conversations(&ai);
    assert!(!ids.contains(&newest[0]));
    assert!(away.iter().all(|id| ids.contains(id)));

    // While it runs the user takes the two out again, and then puts
    // the conversation of the run away, which stops the run.
    let archive = |id: &str, archived: bool| {
        send(
            &shell.handle,
            json!({"type": "ai_archive_conversation", "id": id, "archived": archived}),
        )
        .unwrap();
    };
    archive(&away[0], false);
    archive(&away[1], false);
    archive(&run, true);
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["routines"]["running"].is_null()
            && ai["routines"]["last_finished"]["conversation_id"] == run.as_str()
    });
    assert_eq!(runs(&ai, NAME)[0]["status"], "cancelled");
    // When it ended there was one too many again: the older of the
    // two went, with its folder.
    let ids = conversations(&ai);
    assert!(!ids.contains(&away[0]));
    assert!(!has_session(&shell.profile, &away[0]));
    assert!(ids.contains(&away[1]) && ids.contains(&run));
    assert!(newest[1..].iter().all(|id| ids.contains(id)));
}

#[test]
fn what_runs_left_untouched_does_not_count_toward_the_limit_of_the_conversations() {
    const NAME: &str = "아침 요약";
    let (profile, routine_id) = profile_with_routine(NAME);
    let data = profile.0.join(DATA_DIR_NAME);
    let mut workspace = ai_workspace::load(&data).unwrap();
    // One conversation short of the limit, all the user's own. They
    // are conversations of the new runtime already (what is still in
    // the old shape is moved when the application starts, and moving
    // 499 of them is not what this test is about); none has a session
    // folder, so none is known to be what a run left behind.
    for _ in 0..ai_workspace::MAX_CONVERSATIONS - 1 {
        let id = workspace
            .create_conversation_beside(1, None, "openai-codex", "fixture-echo")
            .unwrap();
        let conversation = workspace.conversations.last_mut().unwrap();
        conversation.runtime = Some("v1".into());
        conversation.session_dir = Some(format!("2026-01-01_{id}"));
    }
    workspace.active_id = None;
    // ...and what runs left behind: of the routine, and of one that
    // was deleted since.
    let gone_routine = format!("r_{}", "0".repeat(32));
    let left: Vec<String> = (0..5)
        .map(|n| {
            let routine = if n < 2 { &routine_id } else { &gone_routine };
            left_run(
                &profile,
                &mut workspace,
                routine,
                NAME,
                1_000 + n,
                &as_it_ended,
            )
        })
        .collect();
    let total = workspace.conversations.len();
    assert_eq!(total, ai_workspace::MAX_CONVERSATIONS + 5);
    ai_workspace::save(&data, &workspace).unwrap();

    // More entries than count: the file loads.
    let shell = shell_in(profile, true, Some(Scenario::Echo));
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["workspace"]["ready"], true);
    assert_eq!(conversations(&ai).len(), total);
    let new = |shell: &Shell| {
        send(
            &shell.handle,
            json!({"type": "ai_new_conversation", "project_id": null}),
        )
    };
    let count = |shell: &Shell| conversations(&state(&shell.handle).1).len();
    // The user makes the one conversation there is room for, and
    // the one after it is refused as it always was.
    new(&shell).unwrap();
    let mine = conversation_id(&state(&shell.handle).1);
    assert_eq!(rejected(new(&shell)), LIMIT_REACHED);
    assert_eq!(count(&shell), total + 1);
    // A routine starts its run all the same, and that takes no
    // room from the user either.
    let ai = run_routine(&shell, &routine_id);
    assert_eq!(runs(&ai, NAME)[0]["status"], "completed");
    assert_eq!(conversations(&ai).len(), total + 2);
    assert_eq!(rejected(new(&shell)), LIMIT_REACHED);

    // One of the user's own gone: there would be room for one. A
    // conversation of a run the user put away is theirs, though,
    // and counts.
    send(
        &shell.handle,
        json!({"type": "ai_delete_conversation", "id": mine}),
    )
    .unwrap();
    let archive = |archived: bool| {
        send(
            &shell.handle,
            json!({"type": "ai_archive_conversation", "id": left[0],
                "archived": archived}),
        )
        .unwrap();
    };
    archive(true);
    assert_eq!(rejected(new(&shell)), LIMIT_REACHED);
    // A message that would open a conversation is held to the same
    // count, and nothing is left behind of it.
    assert_eq!(refused(ask(&shell, "새 질문", false)), LIMIT_REACHED);
    assert_eq!(count(&shell), total + 1);
    archive(false);
    let ai = said(&shell, "새 질문");
    let asked = conversation_id(&ai);
    assert_eq!(rejected(new(&shell)), LIMIT_REACHED);
    assert_eq!(count(&shell), total + 2);

    // With the switch off a conversation of the old structure is
    // held to the same count, whichever way it is made.
    shell.handle.shutdown();
    let Shell { profile, .. } = shell;
    let shell = shell_in(profile, false, Some(Scenario::Echo));
    assert_eq!(conversation_id(&state(&shell.handle).1), asked);
    assert_eq!(rejected(new(&shell)), LIMIT_REACHED);
    send(
        &shell.handle,
        json!({"type": "ai_delete_conversation", "id": asked}),
    )
    .unwrap();
    // Nothing is shown: a message opens a conversation for itself.
    ask(&shell, "옛 구조의 질문", false).unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["running"] == false && ai["messages"].as_array().is_some_and(|m| m.len() == 2)
    });
    let made = conversation_id(&ai);
    let summary = ai["workspace"]["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == made.as_str())
        .unwrap();
    assert!(summary.get("runtime").is_none());
    assert_eq!(rejected(new(&shell)), LIMIT_REACHED);
    assert_eq!(count(&shell), total + 2);
    // One of the user's own gone, and a new conversation is made.
    send(
        &shell.handle,
        json!({"type": "ai_delete_conversation", "id": made}),
    )
    .unwrap();
    new(&shell).unwrap();
    assert_eq!(rejected(new(&shell)), LIMIT_REACHED);
}

#[test]
fn the_conversations_of_a_routine_that_was_deleted_stay_as_they_are() {
    const NAME: &str = "아침 요약";
    let (profile, deleted) = profile_with_routine(NAME);
    let data = profile.0.join(DATA_DIR_NAME);
    let mut workspace = ai_workspace::load(&data).unwrap();
    let left: Vec<String> = (0..ROUTINE_RUNS_KEPT as u64 + 3)
        .map(|n| {
            left_run(
                &profile,
                &mut workspace,
                &deleted,
                NAME,
                1_000 + n,
                &as_it_ended,
            )
        })
        .collect();
    ai_workspace::save(&data, &workspace).unwrap();

    let shell = shell_in(profile, true, Some(Scenario::Echo));
    send(
        &shell.handle,
        json!({"type": "ai_routine_delete", "id": deleted}),
    )
    .unwrap();
    // Another routine of the same name runs, twice: what the first
    // one left behind is not its own.
    create_routine(&shell.handle, NAME, daily(), json!("new"), "off").unwrap();
    let routine_id = routine(&state(&shell.handle).1, NAME)["id"]
        .as_str()
        .unwrap()
        .to_owned();
    run_routine(&shell, &routine_id);
    let ai = run_routine(&shell, &routine_id);
    let ids = conversations(&ai);
    assert_eq!(ids.len(), left.len() + 4);
    assert!(left
        .iter()
        .all(|id| ids.contains(id) && has_session(&shell.profile, id)));
}

#[cfg(windows)]
#[test]
fn a_session_folder_that_cannot_be_deleted_fails_no_run_and_keeps_no_conversation() {
    use std::os::windows::fs::OpenOptionsExt;
    const NAME: &str = "아침 요약";
    let (profile, routine_id) = profile_with_routine(NAME);
    let data = profile.0.join(DATA_DIR_NAME);
    let mut workspace = ai_workspace::load(&data).unwrap();
    let held = left_run(
        &profile,
        &mut workspace,
        &routine_id,
        NAME,
        1_001,
        &as_it_ended,
    );
    let free = left_run(
        &profile,
        &mut workspace,
        &routine_id,
        NAME,
        1_002,
        &as_it_ended,
    );
    let newest: Vec<String> = (0..ROUTINE_RUNS_KEPT as u64 - 1)
        .map(|n| {
            left_run(
                &profile,
                &mut workspace,
                &routine_id,
                NAME,
                2_000 + n,
                &as_it_ended,
            )
        })
        .collect();
    ai_workspace::save(&data, &workspace).unwrap();
    // Another program has a file of the oldest session open and
    // shares it with nobody: the folder cannot be deleted.
    let held_dir = rt_session::find_dir(&account_root(&profile), &held)
        .unwrap()
        .unwrap();
    let file = held_dir.join("artifacts").join("report.txt");
    std::fs::write(&file, "x").unwrap();
    let open = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&file)
        .unwrap();

    let shell = shell_in(profile, true, Some(Scenario::Echo));
    let ai = run_routine(&shell, &routine_id);
    // The run is a run like any other, and the user is told nothing.
    let run = &runs(&ai, NAME)[0];
    assert_eq!(run["status"], "completed");
    assert_eq!(run["reason"], "");
    assert_eq!(ai["error"], "");
    assert_eq!(ai["workspace"]["error"], "");
    // Both old conversations are gone. The folder that could not be
    // deleted is left without a conversation; the other one went.
    let ids = conversations(&ai);
    assert!(!ids.contains(&held) && !ids.contains(&free));
    assert!(file.exists());
    assert!(!has_session(&shell.profile, &free));
    assert!(newest.iter().all(|id| ids.contains(id)));

    // The folder is nobody's: the next run goes on as if it were
    // not there, and so does the next start.
    let ai = run_routine(&shell, &routine_id);
    assert_eq!(runs(&ai, NAME)[0]["status"], "completed");
    let ids = conversations(&ai);
    assert!(!ids.contains(&newest[0]));
    assert_eq!(ids.len(), ROUTINE_RUNS_KEPT + 1);
    drop(open);
    shell.handle.shutdown();
    let Shell { profile, .. } = shell;
    let stored = ai_workspace::load(&profile.0.join(DATA_DIR_NAME)).unwrap();
    assert!(stored
        .conversations
        .iter()
        .all(|conversation| conversation.id != held));
    let shell = shell_in(profile, true, Some(Scenario::Echo));
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["workspace"]["ready"], true);
    assert_eq!(conversations(&ai), ids);
    assert!(held_dir.exists());
}
