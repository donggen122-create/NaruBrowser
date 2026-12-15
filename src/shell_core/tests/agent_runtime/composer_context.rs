use super::*;

#[test]
fn a_folder_is_picked_in_the_window_and_a_message_attaches_it_by_the_id_it_got() {
    let profile = TestProfile::new();
    let shared = profile.0.join("자료");
    let beside = profile.0.join("자료-beside");
    for (folder, file, text) in [
        (&shared, "inside.txt", "폴더 안의 글\n둘째 줄"),
        (&beside, "outside.txt", "폴더 밖의 글"),
    ] {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join(file), text).unwrap();
    }
    let shell = shell_picking(
        profile,
        Scenario::AttachFolder,
        picker_of(vec![
            Ok(Some(shared.clone())),
            Ok(None),
            Ok(Some(shared.join("없는 폴더"))),
            Ok(Some(PathBuf::from("자료"))),
            Ok(Some(shared.join("inside.txt"))),
            Err("폴더 고르기 창을 열지 못했습니다.".into()),
        ]),
    );
    // The folder the user chose, with the id a message names it by.
    let folder = pick(&shell).unwrap();
    let id = folder["id"].as_str().unwrap().to_owned();
    assert!(id.len() == 12 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(
        folder,
        json!({"id": id, "name": "자료", "path": shared.to_string_lossy()})
    );
    // The window was closed without a choice.
    assert_eq!(pick(&shell), Ok(Value::Null));
    // What is no folder is no pick: one that is gone, a path that
    // does not say where it is, a file.
    for _ in 0..3 {
        assert_eq!(pick(&shell), Err(folder_picker::PICKED_NOT_A_FOLDER.into()));
    }
    assert_eq!(pick(&shell), Err(folder_picker::PICKER_FAILED.into()));
    // Why a pick failed is said in its answer only.
    assert_eq!(state(&shell.handle).1["error"], "");

    // Only a folder that was picked can be attached.
    for unknown in ["d1", "", "000000000000"] {
        assert_eq!(
            refused(ask_with(
                &shell,
                "봐 줘",
                false,
                json!([{"type": "directory", "id": unknown}])
            )),
            RT_FOLDER_GONE,
            "{unknown}"
        );
    }
    // A folder alone is a message.
    ask_with(&shell, "", false, json!([{"type": "directory", "id": id}])).unwrap();
    // The file in the folder is read without a question; the file
    // beside it is what a session in guard mode asks about.
    let ai = waiting(&shell);
    let conversation = conversation_id(&ai);
    let asked = ai["session"]["suspension"].clone();
    assert_eq!(
        asked["request"],
        json!({"type": "file", "op": "read",
            "path": beside.join("outside.txt").to_string_lossy()})
    );
    resolve(
        &shell,
        &conversation,
        &asked,
        json!({"verdict": "deny", "always": false}),
    )
    .unwrap();
    session_is(&shell, "idle");
    let rows = all_rows(&shell, &conversation);
    let attached = rows
        .iter()
        .find(|row| row["role"] == "user-message-metadata")
        .unwrap();
    assert_eq!(
        attached["attachments"],
        json!([{"type": "directory", "id": id, "name": "자료",
            "path": shared.to_string_lossy()}])
    );
    let done = tool_results(&shell, &conversation);
    assert_eq!(done.len(), 2, "{done:?}");
    assert_eq!(
        (done[0].1, done[0].2.as_str()),
        (false, "폴더 안의 글\n둘째 줄")
    );
    assert!(done[1].1, "{done:?}");
    assert!(last_answer(&rows).starts_with(&format!(
        "{}\n\n- folder: {}\n- inside: 폴더 안의 글\n- outside: ",
        crate::agent_rt::provider::fixture::ATTACH_FOLDER_ANSWER,
        shared.to_string_lossy()
    )));
    // The folder is one the session may read, and only read.
    let record: Value = serde_json::from_slice(
        &std::fs::read(session_dir(&shell, &conversation).join("session.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        record["permission"]["file"]["readable_roots"],
        json!([shared.to_string_lossy()])
    );
    assert_eq!(record["permission"]["file"]["writable_roots"], json!([]));
    // The same id again: the folder is still the one that was
    // picked, and a later message without it reads the folder too.
    ask_with(
        &shell,
        "다시",
        false,
        json!([{"type": "directory", "id": id}]),
    )
    .unwrap();
    let ai = waiting(&shell);
    resolve(
        &shell,
        &conversation,
        &ai["session"]["suspension"],
        json!({"verdict": "deny", "always": false}),
    )
    .unwrap();
    session_is(&shell, "idle");
    let done = tool_results(&shell, &conversation);
    assert_eq!(
        (done[2].1, done[2].2.as_str()),
        (false, "폴더 안의 글\n둘째 줄")
    );
    // A folder that is gone when its message is sent.
    std::fs::remove_file(shared.join("inside.txt")).unwrap();
    std::fs::remove_dir(&shared).unwrap();
    assert_eq!(
        refused(ask_with(
            &shell,
            "또",
            false,
            json!([{"type": "directory", "id": id}])
        )),
        RT_FOLDER_GONE
    );
}

#[test]
fn while_the_folder_window_is_open_the_core_goes_on_and_a_second_window_is_refused() {
    let profile = TestProfile::new();
    let shared = profile.0.join("자료");
    std::fs::create_dir_all(&shared).unwrap();
    // A window the user leaves open until the test closes it.
    let (close, closed) = mpsc::channel::<folder_picker::Picked>();
    let closed = Mutex::new(closed);
    let opened = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&opened);
    let picker: FolderPicker = Arc::new(move || {
        counted.fetch_add(1, Ordering::AcqRel);
        closed
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(30))
            .unwrap_or(Ok(None))
    });
    let shell = shell_picking(profile, Scenario::Attach, picker);
    let (sender, first) = mpsc::sync_channel(1);
    shell.handle.command_with_outcome(
        json!({"type": "ai_pick_folder"}).to_string().as_bytes(),
        move |result| {
            let _ = sender.send(result);
        },
    );
    let started = Instant::now();
    while opened.load(Ordering::Acquire) == 0 {
        assert!(started.elapsed() < WAIT, "the window never opened");
        std::thread::sleep(Duration::from_millis(5));
    }
    // The first command waits; everything else is answered.
    assert!(first.try_recv().is_err());
    assert_eq!(pick(&shell), Err(PICKER_OPEN.into()));
    assert_eq!(opened.load(Ordering::Acquire), 1);
    let uploaded_now = uploaded(&shell, "a.txt", "text/plain", b"A");
    ask_with(
        &shell,
        "창이 열린 동안",
        false,
        json!([{"type": "file", "id": id_of(&uploaded_now)}]),
    )
    .unwrap();
    let ai = session_is(&shell, "idle");
    assert_eq!(ai["error"], "");
    assert!(first.try_recv().is_err());
    // The user chooses: the command that waited is answered.
    close.send(Ok(Some(shared.clone()))).unwrap();
    let folder = fields(first.recv_timeout(WAIT).unwrap().unwrap())["folder"].clone();
    assert_eq!(folder["path"], json!(shared.to_string_lossy()));
    // The window is closed: the next pick opens another one.
    close.send(Ok(None)).unwrap();
    assert_eq!(pick(&shell), Ok(Value::Null));
    assert_eq!(opened.load(Ordering::Acquire), 2);
}

#[test]
fn a_folder_window_that_is_still_open_does_not_hold_the_shutdown() {
    let (close, closed) = mpsc::channel::<()>();
    let closed = Mutex::new(closed);
    let (opened, at_open) = mpsc::sync_channel::<()>(1);
    let picker: FolderPicker = Arc::new(move || {
        let _ = opened.try_send(());
        // Open until the test ends.
        let _ = closed.lock().unwrap().recv_timeout(Duration::from_secs(60));
        Ok(None)
    });
    let shell = shell_picking(TestProfile::new(), Scenario::Attach, picker);
    let (sender, answer) = mpsc::sync_channel(1);
    shell.handle.command_with_outcome(
        json!({"type": "ai_pick_folder"}).to_string().as_bytes(),
        move |result| {
            let _ = sender.send(result);
        },
    );
    at_open.recv_timeout(WAIT).unwrap();
    let started = Instant::now();
    shell.handle.shutdown();
    assert!(started.elapsed() < Duration::from_secs(20));
    // The command was answered by the core, not by the window.
    assert_eq!(refused(answer.recv_timeout(WAIT).unwrap()), SHUTTING_DOWN);
    // The window closes long after: its report goes nowhere.
    close.send(()).unwrap();
}

#[test]
fn a_folder_window_that_fails_is_an_answer_and_the_next_one_opens() {
    let profile = TestProfile::new();
    let shared = profile.0.join("자료");
    std::fs::create_dir_all(&shared).unwrap();
    let picks = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&picks);
    let folder = shared.clone();
    let picker: FolderPicker = Arc::new(move || {
        if counted.fetch_add(1, Ordering::AcqRel) == 0 {
            panic!("the window could not be made");
        }
        Ok(Some(folder.clone()))
    });
    let shell = shell_picking(profile, Scenario::Attach, picker);
    assert_eq!(pick(&shell), Err(folder_picker::PICKER_FAILED.into()));
    assert_eq!(pick(&shell).unwrap()["name"], "자료");
    // A drive is named by itself.
    let drive: PathBuf = shared.components().take(2).collect();
    assert!(drive.is_dir() && drive.file_name().is_none(), "{drive:?}");
}

#[test]
fn a_region_has_its_shape() {
    let shell = shell(Scenario::Attach);
    // A region of a page, as a screen will send it one day.
    ask_with(
        &shell,
        "이 영역은?",
        false,
        json!([{"type": "selection", "selection_kind": "region", "text": "",
            "element_summary": "button", "preview_image": "tmp/region.png",
            "elements": [{"selector": "#buy", "tag_name": "BUTTON", "text": "구매"},
                {"tagName": "A", "href": "https://example.com/"}]}]),
    )
    .unwrap();
    let ai = session_is(&shell, "idle");
    let rows = all_rows(&shell, &conversation_id(&ai));
    let attached = rows
        .iter()
        .find(|row| row["role"] == "user-message-metadata")
        .unwrap();
    assert_eq!(
        attached["attachments"][0],
        json!({"type": "selection", "id": attached["attachments"][0]["id"],
            "selectionKind": "region", "sourceKind": "region", "text": "",
            "elementSummary": "button", "previewImage": "tmp/region.png",
            "elements": [{"selector": "#buy", "tagName": "BUTTON", "text": "구매"},
                {"tagName": "A", "href": "https://example.com/"}]})
    );
}

#[test]
fn an_upload_that_is_discarded_or_never_sent_does_not_stay() {
    let profile = TestProfile::new();
    // What an earlier run left behind.
    let left = profile.0.join("naru").join("ai-staging");
    std::fs::create_dir_all(left.join("0123456789ab")).unwrap();
    std::fs::write(left.join("0123456789ab").join("left.txt"), b"x").unwrap();
    std::fs::write(left.join("stray.bin"), b"y").unwrap();
    let shell = shell_in(profile, true, Some(Scenario::Attach));
    let staging = staging(&shell);
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);

    let first = id_of(&uploaded(&shell, "a.txt", "text/plain", b"A"));
    let second = id_of(&uploaded(&shell, "b.txt", "text/plain", b"B"));
    // A chip is closed: its file goes. An id nobody knows is passed
    // over, whatever it looks like.
    send(
        &shell.handle,
        json!({"type": "ai_attachment_discard",
            "ids": [first, "ffffffffffff", "..", "", "..\\..\\ai"]}),
    )
    .unwrap();
    assert!(!staging.join(&first).exists());
    assert!(staging.join(&second).join("b.txt").is_file());
    assert!(shell.profile.0.join("naru").join("ai").is_dir());
    assert_eq!(
        refused(ask_with(
            &shell,
            "봐 줘",
            false,
            json!([{"type": "file", "id": first}])
        )),
        RT_FILE_GONE
    );
    send(
        &shell.handle,
        json!({"type": "ai_attachment_discard", "ids": []}),
    )
    .unwrap();

    // The application closes with one upload still waiting.
    shell.handle.shutdown();
    assert!(staging.join(&second).is_dir());
    let Shell { profile, .. } = shell;
    let shell = shell_in(profile, true, Some(Scenario::Attach));
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
    assert_eq!(
        refused(ask_with(
            &shell,
            "봐 줘",
            false,
            json!([{"type": "file", "id": second}])
        )),
        RT_FILE_GONE
    );
}

#[test]
fn a_conversation_of_the_old_structure_takes_uploads_the_way_it_did() {
    // Made while the switch was off.
    let shell = shell_in(TestProfile::new(), false, Some(Scenario::Attach));
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let old_upload = |shell: &Shell| {
        let answer = fields(upload(shell, "memo.txt", "text/plain", true, b"old text").unwrap());
        // The answer of the old structure: nothing about the file.
        assert_eq!(answer, json!({"ok": true, "revision": answer["revision"]}));
        let (_, ai) = state(&shell.handle);
        assert_eq!(ai["context"].as_array().unwrap().len(), 1);
        assert_eq!(ai["context"][0]["kind"], "file");
        assert!(
            !staging(shell).exists() || std::fs::read_dir(staging(shell)).unwrap().count() == 0
        );
    };
    old_upload(&shell);
    assert!(!state(&shell.handle)
        .1
        .as_object()
        .unwrap()
        .contains_key("agent_settings"));
    // Its limits are the old ones.
    assert_eq!(
        refused(upload(
            &shell,
            "big.txt",
            "text/plain",
            false,
            &vec![b'a'; file_attach::MAX_UPLOAD_BYTES + 1]
        )),
        file_attach::UPLOAD_TOO_LARGE
    );
    assert_eq!(
        refused(upload(
            &shell,
            "report.pdf",
            "application/pdf",
            false,
            b"%PDF"
        )),
        "지원하지 않는 파일 형식입니다. 글 파일과 PNG·JPEG·WebP·GIF 이미지만 첨부할 수 있습니다."
    );
    // What a composer of the new runtime holds is not for it.
    assert_eq!(
        refused(ask_with(
            &shell,
            "봐 줘",
            false,
            json!([{"type": "selection", "text": "글"}])
        )),
        OLD_NO_ATTACHMENTS
    );
    // Without attachments the command is what it was.
    assert!(!ask_with(&shell, "봐 줘", false, json!([]))
        .unwrap()
        .queued
        .unwrap());
    wait_until(&shell.handle, |ai| {
        ai["running"] == false && ai["messages"].as_array().is_some_and(|m| m.len() == 2)
    });

    // The switch is on now; the conversation shown is still one of
    // the old structure.
    shell.handle.shutdown();
    let Shell { profile, .. } = shell;
    let shell = shell_in(profile, true, Some(Scenario::Attach));
    let (_, ai) = state(&shell.handle);
    assert!(ai["workspace"]["active_id"].is_string());
    assert!(!ai.as_object().unwrap().contains_key("session"));
    old_upload(&shell);
    assert_eq!(
        refused(ask_with(
            &shell,
            "봐 줘",
            false,
            json!([{"type": "selection", "text": "글"}])
        )),
        OLD_NO_ATTACHMENTS
    );
}

#[test]
fn a_message_sent_during_a_run_waits_with_what_is_attached_to_it() {
    let shell = shell(Scenario::Slow);
    shell.clock.hold_sleeps();
    ask(&shell, "천천히 답해 줘", false).unwrap();
    shell.clock.wait_sleeping();
    let ai = session_is(&shell, "running");
    let id = conversation_id(&ai);
    // A file is taken while the run goes on.
    let file = id_of(&uploaded(&shell, "나중.txt", "text/plain", b"later"));
    assert_eq!(
        ask_with(&shell, "", false, json!([{"type": "file", "id": file}]))
            .unwrap()
            .queued,
        Some(true)
    );
    assert_eq!(
        ask_with(
            &shell,
            "방향을 바꿔 줘",
            true,
            json!([{"type": "tab", "target_id": "T1", "name": "탭",
                    "url": "https://example.com/"},
                {"type": "selection", "source_kind": "textarea", "text": "입력란의 글"}]),
        )
        .unwrap()
        .queued,
        Some(true)
    );
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["session"]["steering"]
            .as_array()
            .is_some_and(|s| s.len() == 1)
    });
    let session = &ai["session"];
    assert_eq!(session["queued"][0]["text"], "");
    assert_eq!(
        session["queued"][0]["attachments"],
        json!([{"type": "file", "name": "나중.txt"}])
    );
    assert_eq!(
        session["steering"][0]["attachments"],
        json!([{"type": "tab", "name": "탭"}, {"type": "selection", "name": "입력란의 글"}])
    );
    // The file is in the session folder already.
    let dir = session_dir(&shell, &id);
    assert!(dir.join("attachments").join("나중.txt").is_file());
    assert_eq!(std::fs::read_dir(staging(&shell)).unwrap().count(), 0);
    // A message without attachments has an empty list.
    ask(&shell, "이것도", false).unwrap();
    let (_, ai) = wait_until(&shell.handle, |ai| {
        ai["session"]["queued"]
            .as_array()
            .is_some_and(|q| q.len() == 2)
    });
    assert_eq!(ai["session"]["queued"][1]["attachments"], json!([]));
    shell.handle.shutdown();
}

#[test]
fn a_composer_asks_the_browser_for_the_tabs_and_for_the_selection_of_a_tab() {
    use crate::agent_rt::browser::fake::FakeEngine;
    let shell = shell(Scenario::Attach);
    let tabs = || fields(send_outcome(&shell.handle, json!({"type": "ai_context_tabs"})).unwrap());
    let selection = |target: &str| {
        fields(
            send_outcome(
                &shell.handle,
                json!({"type": "ai_context_selection", "target_id": target}),
            )
            .unwrap(),
        )
    };
    // Before the browser has reported in there is nothing to name.
    assert_eq!(tabs()["tabs"], json!([]));
    let none = selection("T1");
    assert_eq!(none["ok"], true);
    assert!(none.as_object().unwrap().contains_key("selection"));
    assert_eq!(none["selection"], Value::Null);

    let engine = FakeEngine::new();
    engine.add_tab("T1", "https://example.com/a", " 첫\n탭 ", false);
    engine.add_tab("T2", "chrome://settings/", "설정", false);
    engine.add_tab(
        "T3",
        "chrome-extension://abcdefgh/conversation.html",
        "대화",
        false,
    );
    engine.add_tab("T4", "http://127.0.0.1:4000/form", "시험", true);
    engine.on_tab(|target, _, method, _| {
        if method != "Runtime.evaluate" {
            return None;
        }
        let report = match target {
            "T1" => {
                json!({"text": "  선택한 문장 ", "sourceKind": "textarea", "long": false})
            }
            _ => json!({"text": "", "sourceKind": "input", "long": false}),
        };
        Some(Ok(
            json!({"result": {"type": "string", "value": report.to_string()}}),
        ))
    });
    shell
        .handle
        .attach_browser_engine(Arc::new(Arc::clone(&engine)));
    assert_eq!(
        tabs()["tabs"],
        json!([
            {"target_id": "T1", "title": "첫 탭", "url": "https://example.com/a",
                "active": false},
            {"target_id": "T4", "title": "시험", "url": "http://127.0.0.1:4000/form",
                "active": true},
        ])
    );
    assert_eq!(
        selection("T1")["selection"],
        json!({"text": "선택한 문장", "source_kind": "textarea", "chars": 6,
            "truncated": false})
    );
    // Nothing selected (or a password field), a page of the
    // browser, and a tab that is gone.
    assert_eq!(selection("T4")["selection"], Value::Null);
    assert_eq!(selection("T2")["selection"], Value::Null);
    assert_eq!(engine.tab_methods("T2"), ["Page.getFrameTree"]);
    assert_eq!(selection("T9")["selection"], Value::Null);
    assert_eq!(
        refused(send_outcome(
            &shell.handle,
            json!({"type": "ai_context_selection", "target_id": " "}),
        )),
        RT_TAB_FORBIDDEN
    );
    // Asking changes nothing: the lists are no part of the state.
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["workspace"]["conversations"], json!([]));
    assert!(!ai.as_object().unwrap().contains_key("session"));
    shell.handle.shutdown();
}
