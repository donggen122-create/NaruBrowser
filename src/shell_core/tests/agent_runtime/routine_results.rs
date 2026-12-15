use super::*;

#[test]
fn a_run_keeps_the_project_its_routine_had_when_it_was_made() {
    let shell = shell(Scenario::Echo);
    for name in ["가", "나"] {
        send(
            &shell.handle,
            json!({"type": "ai_create_project", "name": name, "instructions": "비밀 지침"}),
        )
        .unwrap();
    }
    let ai = state(&shell.handle).1;
    let (one, two) = (project_named(&ai, "가"), project_named(&ai, "나"));
    send(
        &shell.handle,
        json!({"type": "ai_routine_create", "name": "분류", "prompt": "질문",
            "schedule": {"kind": "daily", "time": "09:00", "weekdays": null},
            "conversation": "new", "tool_mode": "off", "project_id": one}),
    )
    .unwrap();
    let id = routine_id_of(&shell, "분류");
    let update = |fields: Value| {
        let mut command = json!({"type": "ai_routine_update", "id": id});
        command
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        send(&shell.handle, command).unwrap();
    };

    // New under the first project, moved to the second, then cleared.
    let ai = run_routine(&shell, &id);
    let first = made_by_last_run(&ai);
    // The run is told nothing of the project and is in none.
    let prompt = prompt_of_last_run(&shell, &ai);
    assert!(!prompt.contains("비밀 지침"));
    assert!(!prompt.contains(&one));
    assert_eq!(stored_session(&shell, &first)["project_id"], Value::Null);
    update(json!({"project_id": two}));
    let second = made_by_last_run(&run_routine(&shell, &id));
    update(json!({"project_id": null}));
    let third = made_by_last_run(&run_routine(&shell, &id));
    assert!(first != second && second != third && first != third);

    let check = |ai: &Value| {
        assert_eq!(filed_under(ai, &first).as_deref(), Some(one.as_str()));
        assert_eq!(filed_under(ai, &second).as_deref(), Some(two.as_str()));
        assert_eq!(filed_under(ai, &third), None);
    };
    check(&state(&shell.handle).1);

    // The stamp is in the file and not in a project of the run.
    let workspace = ai_workspace::load(&shell.profile.0.join(DATA_DIR_NAME)).unwrap();
    let stamp = |id: &str| {
        let item = workspace
            .conversations
            .iter()
            .find(|item| item.id == id)
            .unwrap();
        assert_eq!(item.project_id, None);
        item.routine_project_id.clone()
    };
    assert_eq!(stamp(&first).as_deref(), Some(one.as_str()));
    assert_eq!(stamp(&second).as_deref(), Some(two.as_str()));
    assert_eq!(stamp(&third), None);

    // Put away: not grouped; taken back: grouped again.
    send(
        &shell.handle,
        json!({"type": "ai_archive_project", "id": two, "archived": true}),
    )
    .unwrap();
    assert_eq!(filed_under(&state(&shell.handle).1, &second), None);
    send(
        &shell.handle,
        json!({"type": "ai_archive_project", "id": two, "archived": false}),
    )
    .unwrap();

    // The same after a restart.
    let Shell {
        profile, handle, ..
    } = shell;
    handle.shutdown();
    let shell = shell_in(profile, true, Some(Scenario::Echo));
    check(&state(&shell.handle).1);
}

#[test]
fn a_run_is_told_the_results_of_the_three_runs_before_it_newest_first() {
    let shell = shell(Scenario::Echo);
    create_routine(&shell.handle, "아침 요약", daily(), json!("new"), "off").unwrap();
    let id = routine_id_of(&shell, "아침 요약");
    // The first run has nothing before it: the block says so.
    let ai = run_routine(&shell, &id);
    let first = prompt_of_last_run(&shell, &ai);
    assert!(first.contains("<routine_instructions>\n"));
    assert!(first.contains("\n- Routine: 아침 요약\n"));
    assert!(first.contains(&format!("\n- Id: {id}\n")));
    assert!(first.contains("\n- Schedule: every day at 09:00 ("));
    assert!(first.contains("\nRRULE:FREQ=DAILY;BYHOUR=9;BYMINUTE=0\n"));
    assert!(first.contains("Earlier runs of this routine, newest first: none is on record.\n"));
    // What the model of that run was handed is what the echo says.
    let answer = last_answer(&all_rows(&shell, &made_by_last_run(&ai)));
    assert!(answer.contains("\n- routine: 아침 요약, earlier results: 0, memory: yes\n"));

    // The second run is told the answer of the first: its last
    // assistant message, whole.
    let ai = run_routine(&shell, &id);
    let second = prompt_of_last_run(&shell, &ai);
    assert!(second.contains(&format!(
        "\n1. Completed. Its last answer:\n<last_answer>\n{}\n</last_answer>\n",
        answer.trim()
    )));
    assert!(!second.contains("\n2. "));
    let answer = last_answer(&all_rows(&shell, &made_by_last_run(&ai)));
    assert!(answer.contains("\n- routine: 아침 요약, earlier results: 1, memory: yes\n"));

    // Two more: the fifth run is told three, the newest first, and
    // not the first run.
    for _ in 0..2 {
        run_routine(&shell, &id);
    }
    let ai = run_routine(&shell, &id);
    let fifth = prompt_of_last_run(&shell, &ai);
    let position = |count: u32| {
        fifth
            .find(&format!(
                "- routine: 아침 요약, earlier results: {count}, memory: yes"
            ))
            .unwrap_or(usize::MAX)
    };
    // Each answer says how many runs its own run was told about:
    // the fourth run three, the third two, the second one.
    let (fourth, third, second) = (position(3), position(2), position(1));
    assert!(
        fourth < third && third < second && second < usize::MAX,
        "{fifth}"
    );
    assert_eq!(position(0), usize::MAX);
    assert_eq!(fifth.matches("<last_answer>").count(), 3);
    assert!(fifth.contains("\n3. Completed."));
    assert!(!fifth.contains("\n4. "));
    let answer = last_answer(&all_rows(&shell, &made_by_last_run(&ai)));
    assert!(answer.contains("\n- routine: 아침 요약, earlier results: 3, memory: yes\n"));
    // The block is the end of the part of the session.
    assert!(fifth.ends_with("</routine_instructions>"));
    assert!(
        fifth.find("# Working directory").unwrap() < fifth.find("<routine_instructions>").unwrap()
    );
}

#[test]
fn a_run_that_failed_is_one_line_for_the_next_run() {
    let shell = shell(Scenario::Fail);
    create_routine(&shell.handle, "실패", daily(), json!("new"), "off").unwrap();
    let id = routine_id_of(&shell, "실패");
    for _ in 0..2 {
        let (before, _) = (runs(&state(&shell.handle).1, "실패").len(), ());
        send(
            &shell.handle,
            json!({"type": "ai_routine_run_now", "id": id}),
        )
        .unwrap();
        wait_until(&shell.handle, |ai| {
            ai["routines"]["running"].is_null() && runs(ai, "실패").len() == before + 1
        });
    }
    let ai = state(&shell.handle).1;
    assert_eq!(runs(&ai, "실패").len(), 2);
    assert!(runs(&ai, "실패")
        .iter()
        .all(|run| run["status"] == "failed"));
    let second = prompt_of_last_run(&shell, &ai);
    assert!(second.contains("\n1. Failed.\n"), "{second}");
    assert!(!second.contains("<last_answer>"));
    assert!(!second.contains("\n2. "));
}

#[test]
fn the_memory_file_is_made_with_the_name_read_for_the_next_run_and_kept_with_the_routine() {
    let shell = shell(Scenario::Echo);
    create_routine(&shell.handle, "아침 요약", daily(), json!("new"), "off").unwrap();
    let id = routine_id_of(&shell, "아침 요약");
    let file = routine_memory_file(&shell, &id);
    assert!(!file.exists());

    // A run makes it, with the name of the routine as its one line,
    // and is told so.
    let ai = run_routine(&shell, &id);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "# 아침 요약\n");
    let first = prompt_of_last_run(&shell, &ai);
    assert!(first.contains(&format!(
        "The memory file of this routine is `{}`. Its content now:\n<routine_memory>\n# 아침 요약\n</routine_memory>\n",
        file.display()
    )));
    assert!(first.contains(&format!(
        "The folder `{}` is the only place you can write in this run.",
        file.parent().unwrap().display()
    )));

    // What a run wrote there reaches the next one, and an existing
    // file is not made again.
    std::fs::write(&file, "# 아침 요약\n- 어제: 비\n- 본 기사: 3건\n").unwrap();
    let ai = run_routine(&shell, &id);
    let second = prompt_of_last_run(&shell, &ai);
    assert!(second.contains(
        "<routine_memory>\n# 아침 요약\n- 어제: 비\n- 본 기사: 3건\n</routine_memory>\n"
    ));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "# 아침 요약\n- 어제: 비\n- 본 기사: 3건\n"
    );

    // A memory over the limit is cut from the front, and says so.
    let long = format!("# 아침 요약\n{}끝\n", "가".repeat(40_000));
    std::fs::write(&file, &long).unwrap();
    let ai = run_routine(&shell, &id);
    let third = prompt_of_last_run(&shell, &ai);
    assert_eq!(
        third.matches('가').count(),
        40_000 - "# 아침 요약\n".chars().count()
    );
    assert!(!third.contains('끝'));
    assert!(
        third.contains("(The file was cut after 40000 characters; the rest is not shown here.)\n")
    );

    // Another routine has a folder of its own, and deleting a
    // routine leaves its folder where it is.
    create_routine(&shell.handle, "저녁", daily(), json!("new"), "off").unwrap();
    let other = routine_id_of(&shell, "저녁");
    run_routine(&shell, &other);
    let other_file = routine_memory_file(&shell, &other);
    assert_eq!(std::fs::read_to_string(&other_file).unwrap(), "# 저녁\n");
    send(
        &shell.handle,
        json!({"type": "ai_routine_delete", "id": id}),
    )
    .unwrap();
    assert!(state(&shell.handle).1["routines"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["name"] != "아침 요약"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), long);
}

#[test]
fn a_conversation_of_the_user_has_no_routine_block_and_a_routine_run_does_not_change_it() {
    let shell = shell(Scenario::Echo);
    let ai = said(&shell, "내 질문");
    let mine = conversation_id(&ai);
    let before = stored_session(&shell, &mine);
    assert!(!before["system_prompt"]
        .as_str()
        .unwrap()
        .contains("routine"));
    assert!(!answer_of(&shell, &mine).contains("- routine:"));
    create_routine(&shell.handle, "아침 요약", daily(), json!("new"), "off").unwrap();
    let id = routine_id_of(&shell, "아침 요약");
    run_routine(&shell, &id);
    // The routine did not touch the prompt or the memory of the
    // conversation, and the next message there has no block.
    said(&shell, "또 질문");
    let after = stored_session(&shell, &mine);
    assert!(!after["system_prompt"].as_str().unwrap().contains("routine"));
    assert!(!answer_of(&shell, &mine).contains("- routine:"));
}

#[test]
fn a_routine_run_has_the_context_of_its_own_routine_only() {
    let shell = shell(Scenario::Echo);
    create_routine(&shell.handle, "아침 요약", daily(), json!("new"), "off").unwrap();
    create_routine(&shell.handle, "저녁 요약", daily(), json!("new"), "off").unwrap();
    let (morning, evening) = (
        routine_id_of(&shell, "아침 요약"),
        routine_id_of(&shell, "저녁 요약"),
    );
    run_routine(&shell, &morning);
    let ai = run_routine(&shell, &evening);
    // The first run of another routine has no earlier run, though a
    // run of the first routine ended before it.
    let prompt = prompt_of_last_run(&shell, &ai);
    assert!(prompt.contains("\n- Routine: 저녁 요약\n"));
    assert!(prompt.contains("none is on record."));
    assert!(prompt.contains(&routine_memory_file(&shell, &evening).display().to_string()));
    assert!(!prompt.contains(&routine_memory_file(&shell, &morning).display().to_string()));
}

#[test]
fn a_routine_whose_run_fails_or_is_stopped_is_recorded_that_way() {
    // The model fails for good.
    let shell = shell(Scenario::Fail);
    create_routine(
        &shell.handle,
        "실패",
        json!({"kind": "daily", "time": "09:00", "weekdays": null}),
        json!("new"),
        "read",
    )
    .unwrap();
    let id = routine(&state(&shell.handle).1, "실패")["id"].clone();
    send(
        &shell.handle,
        json!({"type": "ai_routine_run_now", "id": id}),
    )
    .unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["routines"]["running"].is_null() && runs(ai, "실패").len() == 1
    });
    let run = &runs(&ai, "실패")[0];
    assert_eq!(run["status"], "failed");
    assert_eq!(run["reason"], FAILURE);
    assert!(run["conversation_id"].is_string());
    assert_eq!(ai["routines"]["last_finished"]["status"], "failed");
    assert_eq!(ai["routines"]["last_finished"]["delivered"], false);
    let home = routine(&ai, "실패")["home_conversation_id"]
        .as_str()
        .unwrap();
    assert!(all_rows(&shell, home).is_empty());
    // The error of a routine is not the user's.
    assert_eq!(ai["error"], "");
    assert_eq!(ai["tasks"]["last_finished"], Value::Null);

    // With restart disabled, closing stops the run and records it
    // as cancelled.
    let shell = shell_in(TestProfile::new(), true, Some(Scenario::Slow));
    send(
        &shell.handle,
        json!({"type": "ai_permission_settings_set", "resume_after_restart": false}),
    )
    .unwrap();
    shell.clock.hold_sleeps();
    create_routine(
        &shell.handle,
        "오래",
        json!({"kind": "daily", "time": "09:00", "weekdays": null}),
        json!("new"),
        "off",
    )
    .unwrap();
    let id = routine(&state(&shell.handle).1, "오래")["id"].clone();
    send(
        &shell.handle,
        json!({"type": "ai_routine_run_now", "id": id}),
    )
    .unwrap();
    shell.clock.wait_sleeping();
    let (_, ai) = state(&shell.handle);
    let running = &ai["routines"]["running"];
    assert_eq!(running["name"], "오래");
    let made = running["conversation_id"].as_str().unwrap().to_owned();
    // The user is not held up by it: no conversation of theirs is
    // shown as running, and another routine waits for its turn.
    assert_eq!(ai["running"], false);
    assert!(ai["tasks"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["conversation_id"] == made.as_str() && item["status"] == "running"));
    shell.handle.shutdown();
    let stored: Value = serde_json::from_slice(
        &std::fs::read(shell.profile.0.join("naru/ai/routines.json")).unwrap(),
    )
    .unwrap();
    let history = &stored["routines"][0]["history"];
    assert_eq!(history.as_array().unwrap().len(), 1);
    assert_eq!(history[0]["status"], "cancelled");
    assert_eq!(history[0]["conversation_id"], made.as_str());
}

#[test]
fn routine_notification_commands_set_the_switch_and_the_completion_value() {
    let shell = shell(Scenario::Echo);
    send(
        &shell.handle,
        json!({"type": "ai_routine_create", "name": "알림", "prompt": "질문",
            "schedule": {"kind": "interval", "minutes": 60}, "conversation": "new",
            "tool_mode": "off", "notifications": false}),
    )
    .unwrap();
    let (_, ai) = state(&shell.handle);
    let item = routine(&ai, "알림");
    let id = item["id"].clone();
    assert_eq!(item["notifications"], false);
    send(
        &shell.handle,
        json!({"type": "ai_routine_run_now", "id": id}),
    )
    .unwrap();
    let ai = routine_ran(&shell.handle, "알림", 1);
    assert_eq!(ai["routines"]["last_finished"]["status"], "completed");
    assert_eq!(ai["routines"]["last_finished"]["notifications"], false);
    send(
        &shell.handle,
        json!({"type": "ai_routine_update", "id": id, "notifications": true}),
    )
    .unwrap();
    send(
        &shell.handle,
        json!({"type": "ai_routine_run_now", "id": id}),
    )
    .unwrap();
    let ai = routine_ran(&shell.handle, "알림", 2);
    assert_eq!(routine(&ai, "알림")["notifications"], true);
    assert_eq!(ai["routines"]["last_finished"]["notifications"], true);
}
