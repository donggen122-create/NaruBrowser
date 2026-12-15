use super::*;

fn start_for_state_tests(profile: &TestProfile) -> ShellHandle {
    ShellCore::start_configured(
        &profile.0,
        AiManager::new,
        Arc::new(Instant::now),
        None,
        mcp_client::Config::default(),
        RtSetup::for_state_test(),
    )
    .unwrap()
}

#[test]
fn a_file_and_a_folder_of_a_message_are_what_the_core_has_under_their_id() {
    use agent_rt::AttachmentInput;
    let profile = TestProfile::new();
    let mut core = core(&profile);
    let shared = profile.0.join("자료");
    std::fs::create_dir_all(&shared).unwrap();
    // A folder is one a message may carry once it was picked.
    let folder = || vec![SendAttachment::Directory { id: "d1".into() }];
    assert_eq!(
        core.rt_attachments(folder(), None).unwrap_err(),
        RT_FOLDER_GONE
    );
    core.picked_folders.insert("d1".into(), shared.clone());
    assert_eq!(
        core.rt_attachments(folder(), None).unwrap(),
        (
            vec![AttachmentInput::Directory {
                id: "d1".into(),
                name: "자료".into(),
                path: shared.clone(),
            }],
            Vec::new()
        )
    );
    std::fs::remove_dir(&shared).unwrap();
    assert_eq!(
        core.rt_attachments(folder(), None).unwrap_err(),
        RT_FOLDER_GONE
    );

    // An upload is named by its id alone; the path is the core's own.
    let staged = core
        .stage_file("%EB%A9%94%EB%AA%A8.txt", "text/plain", false, b"x".to_vec())
        .unwrap();
    let id = staged["id"].as_str().unwrap().to_owned();
    let path = profile.0.join("ai-staging").join(&id).join("메모.txt");
    assert_eq!(std::fs::read(&path).unwrap(), b"x");
    let file = || SendAttachment::File { id: id.clone() };
    assert_eq!(
        core.rt_attachments(vec![file(), file()], None).unwrap(),
        (
            vec![AttachmentInput::File {
                id: id.clone(),
                name: "메모.txt".into(),
                mime_type: "text/plain".into(),
                staged: path.clone(),
                pasted_text: None,
                claude_text_digest: None,
                claude_image_provenance: None,
            }],
            vec![id.clone()]
        )
    );
    core.discard_staged(&id);
    assert!(!path.parent().unwrap().exists());
    assert_eq!(
        core.rt_attachments(vec![file()], None).unwrap_err(),
        RT_FILE_GONE
    );
    // Emptying the folder takes what is in it and leaves the folder.
    let again = core
        .stage_file("a.txt", "text/plain", false, b"y".to_vec())
        .unwrap();
    let staging = profile.0.join("ai-staging");
    assert!(staging.join(again["id"].as_str().unwrap()).is_dir());
    empty_staging(&profile.0);
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
    // A folder that is not there is nothing to empty.
    empty_staging(&profile.0.join("missing"));
}

#[test]
fn malformed_commands_are_format_errors_and_never_reach_the_state() {
    let profile = TestProfile::new();
    let handle = start_for_state_tests(&profile);
    let (revision, _) = state(&handle);
    for body in [
        &b"not json"[..],
        br#"{"type":"unknown"}"#,
        br#"{"type":"ai_status","extra":1}"#,
        br#"{"type":"ai_select","provider":"other","model":""}"#,
        br#"{"type":"ai_send","provider":"openai-codex","model":"m"}"#,
        br#"{"type":"ai_read_page","tab":1}"#,
        br#"{"type":"ai_clear_context","extra":1}"#,
        br#"{"type":"ai_agent_mode"}"#,
        br#"{"type":"ai_agent_mode","enabled":true,"mode":"write"}"#,
        br#"{"type":"ai_agent_mode","enabled":true,"mode":"Act"}"#,
        br#"{"type":"ai_agent_mode","enabled":true,"mode":"read","extra":1}"#,
        br#"{"type":"ai_agent_approval","run_id":"r","call_id":"c","approval_id":"a"}"#,
        br#"{"type":"ai_agent_approval","run_id":"r","call_id":"c","approval_id":"a","allow":true,"url":"https://example.com/"}"#,
        br#"[]"#,
        b"",
    ] {
        assert_eq!(
            handle.command(body),
            Err(CommandError::BadCommand),
            "{}",
            String::from_utf8_lossy(body)
        );
    }
    let mut large = br#"{"type":"ai_search_conversations","query":""#.to_vec();
    large.resize(MAX_COMMAND_BYTES - 1, b'a');
    large.extend_from_slice(br#""}"#);
    assert_eq!(large.len(), MAX_COMMAND_BYTES + 1);
    assert_eq!(handle.command(&large), Err(CommandError::BadCommand));
    assert_eq!(state(&handle).0, revision);
    handle.shutdown();
    assert_eq!(
        handle.command(br#"{"type":"ai_cancel_login"}"#),
        Err(CommandError::Closed)
    );
    assert!(handle.wait_state(0, WAIT).is_none());
}

#[test]
fn revision_starts_at_one_and_rises_only_when_the_state_changes() {
    let profile = TestProfile::new();
    let handle = start_for_state_tests(&profile);
    let (revision, ai) = state(&handle);
    assert_eq!(revision, 1);
    // No engine is attached: the agent is unavailable, nothing is attached.
    assert_eq!(ai["agent"]["available"], false);
    assert_eq!(ai["agent"]["approval"], Value::Null);
    assert_eq!(ai.get("context"), Some(&json!([])));
    assert_eq!(ai["workspace"]["ready"], true);
    assert_eq!(ai["provider"], "openai-codex");

    let search = json!({"type": "ai_search_conversations", "query": "나루"});
    assert_eq!(send(&handle, search.clone()), Ok(2));
    assert_eq!(send(&handle, search), Ok(2));
    assert_eq!(state(&handle).1["workspace"]["query"], "나루");

    // A rejected command reports the text that is also in the state.
    let long = json!({"type": "ai_search_conversations", "query": "가".repeat(201)});
    let Err(CommandError::Rejected { message, revision }) = send(&handle, long) else {
        panic!("an over-long query must be rejected");
    };
    assert_eq!(message, "대화 검색어는 200자까지 입력할 수 있습니다.");
    assert_eq!(revision, 3);
    let (current, ai) = state(&handle);
    assert_eq!(current, 3);
    assert_eq!(ai["error"], message);
}

#[test]
fn waiting_returns_at_once_for_another_revision_and_times_out_otherwise() {
    let profile = TestProfile::new();
    let handle = Arc::new(start_for_state_tests(&profile));
    let (revision, _) = state(&handle);

    let started = Instant::now();
    let same = handle
        .wait_state(revision, Duration::from_millis(200))
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert_eq!(same.revision, revision);

    // A revision from before a restart is answered without waiting.
    let started = Instant::now();
    assert_eq!(
        handle.wait_state(revision + 40, WAIT).unwrap().revision,
        revision
    );
    assert!(started.elapsed() < Duration::from_secs(5));

    let waiter = {
        let handle = handle.clone();
        std::thread::spawn(move || handle.wait_state(revision, WAIT).unwrap().revision)
    };
    std::thread::sleep(Duration::from_millis(100));
    let changed = send(
        &handle,
        json!({"type": "ai_search_conversations", "query": "x"}),
    )
    .unwrap();
    assert_eq!(waiter.join().unwrap(), changed);
    assert!(changed > revision);
}

#[test]
fn cancelled_waits_are_dropped_and_shutdown_answers_the_rest() {
    let profile = TestProfile::new();
    let handle = start_for_state_tests(&profile);
    let (revision, _) = state(&handle);

    struct Flag(Arc<Mutex<Vec<&'static str>>>, &'static str);
    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.lock().unwrap().push(self.1);
        }
    }
    let log = Arc::new(Mutex::new(Vec::new()));
    let dropped = Flag(log.clone(), "cancelled wait dropped");
    let calls = log.clone();
    let cancelled = handle
        .wait_state_with(revision, WAIT, move |_| {
            let _keep = &dropped;
            calls.lock().unwrap().push("cancelled wait called");
        })
        .unwrap();
    let calls = log.clone();
    handle
        .wait_state_with(revision, WAIT, move |snapshot| {
            assert_eq!(snapshot.revision, revision);
            calls.lock().unwrap().push("kept wait called");
        })
        .unwrap();
    handle.cancel_wait(cancelled);
    // The owner thread handles messages in order.
    state(&handle);
    assert_eq!(*log.lock().unwrap(), ["cancelled wait dropped"]);
    handle.shutdown();
    assert_eq!(
        *log.lock().unwrap(),
        ["cancelled wait dropped", "kept wait called"]
    );
    handle.shutdown();
}
