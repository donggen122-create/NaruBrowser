use super::*;

use agent_rt::clock::Clock;

struct BackgroundTestClock {
    clock: Arc<FakeClock>,
    child_delay: u64,
    released: std::sync::atomic::AtomicBool,
}

impl BackgroundTestClock {
    fn release_children(&self) {
        self.released.store(true, Ordering::Release);
    }
}

impl Clock for BackgroundTestClock {
    fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    fn sleep(&self, ms: u64, cancel: &agent_rt::clock::CancelToken) -> bool {
        // The parent can finish and accept commands while the child waits.
        if ms == self.child_delay {
            while !self.released.load(Ordering::Acquire) {
                if cancel.wait_timeout(Duration::from_millis(10)) {
                    return false;
                }
            }
        }
        self.clock.sleep(ms, cancel)
    }

    fn zone(&self, utc_ms: i64) -> agent_rt::clock::Zone {
        self.clock.zone(utc_ms)
    }
}

fn shell_with_held_background_children(child_delay: u64) -> (Shell, Arc<BackgroundTestClock>) {
    let profile = TestProfile::new();
    let outside = profile.0.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let clock = Arc::new(FakeClock::new());
    let held = Arc::new(BackgroundTestClock {
        clock: clock.clone(),
        child_delay,
        released: Default::default(),
    });
    let handle = ShellCore::start_with_rt(
        &profile.0,
        RtSetup {
            fixture_clock: Some(held.clone()),
            fixture_dir: outside.to_string_lossy().into_owned(),
            ..setup(true, Some(Scenario::Subagent), &clock)
        },
    )
    .unwrap();
    connected(&handle);
    (
        Shell {
            profile,
            handle,
            clock,
        },
        held,
    )
}

fn started_background_child(shell: &Shell, prompt: &str) -> (String, String) {
    let ai = said(shell, prompt);
    let parent = conversation_id(&ai);
    let rows = subagent_rows(shell, &parent);
    let started = &rows.last().unwrap()["details"];
    let child = started["task_id"].as_str().unwrap().to_owned();
    assert_eq!(started["background"], true);
    assert_eq!(started["status"], "running");
    let summary = ai["session"]["subagents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == child)
        .unwrap();
    assert_eq!(summary["status"], "running");
    assert_eq!(summary["background"], true);
    (parent, child)
}

fn background_notice_rows(shell: &Shell, parent: &str) -> Vec<Value> {
    all_rows(shell, parent)
        .into_iter()
        .filter(|row| row["role"] == "system-message" && row["kind"] == "subagent_done")
        .collect()
}

#[test]
fn subagent_background_wait_rejects_a_foreign_id_and_claims_only_accepted_results() {
    let (shell, held) = shell_with_held_background_children(9_000);
    let (parent, unclaimed) = started_background_child(&shell, "background-notify");
    let (_, first) = started_background_child(&shell, "background-notify");
    let (_, second) = started_background_child(&shell, "background-notify");
    send(&shell.handle, json!({"type":"ai_new_conversation"})).unwrap();
    let (other_parent, foreign) = started_background_child(&shell, "background-notify");
    assert_ne!(parent, other_parent);

    let refused = subagent_task(
        &shell,
        &parent,
        subagent::Action::Wait {
            task_ids: vec![unclaimed.clone(), foreign],
        },
    );
    assert_eq!(
        refused.recv_timeout(WAIT).unwrap().unwrap_err(),
        "No subagent with this task id belongs to this conversation."
    );
    let waited = subagent_task(
        &shell,
        &parent,
        subagent::Action::Wait {
            task_ids: vec![second.clone(), first.clone()],
        },
    );
    send(
        &shell.handle,
        json!({"type":"ai_select_conversation", "id":parent}),
    )
    .unwrap();
    assert!(matches!(waited.try_recv(), Err(mpsc::TryRecvError::Empty)));
    held.release_children();

    let result = waited.recv_timeout(WAIT).unwrap().unwrap();
    let details = result.details["results"].as_array().unwrap();
    assert_eq!(details.len(), 2);
    for (item, id) in details.iter().zip([&second, &first]) {
        assert_eq!(item["task_id"].as_str(), Some(id.as_str()));
        assert_eq!(item["status"], "completed");
    }
    let body = agent_rt::transcript::joined_text(&result.content);
    let second_start = format!("<subagent_result task_id=\"{second}\"");
    let first_start = format!("<subagent_result task_id=\"{first}\"");
    assert!(body.starts_with(&second_start));
    assert!(body.contains(&format!("</subagent_result>\n{first_start}")));

    wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle"
            && ai["session"]["subagents"].as_array().is_some_and(|items| {
                items.len() == 3 && items.iter().all(|item| item["finished_at_ms"].is_number())
            })
    });
    let notices = background_notice_rows(&shell, &parent);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0]["subagent_done"]["task_id"], unclaimed);
    assert_eq!(notices[0]["subagent_done"]["status"], "completed");
}

#[test]
fn subagent_background_is_stopped_when_the_user_cancels_an_idle_parent() {
    let (shell, _held) = shell_with_held_background_children(9_000);
    let (parent, id) = started_background_child(&shell, "background-notify");
    let (_, before) = state(&shell.handle);
    assert_eq!(before["session"]["status"], "idle");

    send(&shell.handle, json!({"type":"ai_cancel"})).unwrap();
    let (_, stopped) = wait_until(&shell.handle, |ai| {
        ai["session"]["subagents"][0]["status"] == "stopped"
            && ai["session"]["subagents"][0]["finished_at_ms"].is_number()
    });
    assert_eq!(stopped["session"]["status"], "idle");
    assert_eq!(
        stopped["session"]["last_row_id"],
        before["session"]["last_row_id"]
    );
    assert_eq!(stored_session(&shell, &id)["status"], "interrupted");
    assert!(background_notice_rows(&shell, &parent).is_empty());
}

#[test]
fn subagent_background_approval_matches_the_child_request_and_is_delivered_once() {
    let (shell, held) = shell_with_held_background_children(5_000);
    let (parent, task) = started_background_child(&shell, "background-approval");
    held.release_children();
    let ai = waiting(&shell);
    assert_eq!(conversation_id(&ai), parent);
    let approval = &ai["session"]["suspension"];
    let id = approval["request"]["subagent"]["task_id"].as_str().unwrap();
    assert_eq!(id, task);
    let child = stored_session(&shell, id);
    let child_request = &child["suspension"];
    let file = shell
        .profile
        .0
        .join("outside")
        .join("subagent-background-note.txt");

    assert_eq!(ai["session"]["subagents"][0]["background"], true);
    assert_eq!(ai["session"]["subagents"][0]["status"], "waiting_approval");
    assert_eq!(
        ai["tasks"]["attention"]["session"]["conversation_id"],
        parent
    );
    assert_eq!(
        approval["request"]["path"],
        child_request["request"]["path"]
    );
    assert_eq!(approval["request"]["type"], "file");
    assert_eq!(approval["can_remember"], false);
    assert!(!file.exists());
    let direct = resolve(&shell, id, child_request, json!({"verdict":"allow"}));
    assert!(
        matches!(direct, Err(CommandError::Rejected { message, .. }) if message == SUBAGENT_PAGE_WRITE)
    );

    let wrong_request = subagent_task(
        &shell,
        &parent,
        subagent::Action::RequestApproval {
            task_id: id.to_owned(),
            request_id: approval["id"].as_str().unwrap().to_owned(),
        },
    );
    assert_eq!(
        wrong_request.recv_timeout(WAIT).unwrap().unwrap_err(),
        "No pending approval with this request id."
    );
    let waited = subagent_task(
        &shell,
        &parent,
        subagent::Action::Wait {
            task_ids: vec![id.to_owned()],
        },
    );
    let result = waited.recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(result.details["results"][0]["status"], "waiting_approval");
    assert_eq!(
        result.details["results"][0]["pending_approval"]["request_id"],
        child_request["id"]
    );

    resolve(
        &shell,
        &parent,
        approval,
        json!({"verdict":"allow","always":true}),
    )
    .unwrap();
    wait_until(&shell.handle, |ai| {
        ai["session"]["status"] == "idle"
            && ai["session"]["subagents"][0]["status"] == "completed"
            && ai["session"]["subagents"][0]["finished_at_ms"].is_number()
    });
    assert_eq!(std::fs::read_to_string(file).unwrap(), "하위 메모");
    let rows = subagent_rows(&shell, &parent);
    let delivered = &rows.last().unwrap()["details"];
    assert_eq!(delivered["action"], "request_approval");
    assert_eq!(delivered["status"], "completed");
    let notices = background_notice_rows(&shell, &parent);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0]["subagent_done"]["task_id"], id);
    assert_eq!(notices[0]["subagent_done"]["status"], "waiting_approval");
    assert!(stored_session(&shell, &parent)["permission"].is_null());
    assert!(stored_session(&shell, id)["permission"].is_null());
}

#[test]
fn subagent_background_restart_delivers_a_finished_child_exactly_once() {
    for notice_committed in [false, true] {
        let (shell, held) = shell_with_held_background_children(9_000);
        send(
            &shell.handle,
            json!({"type":"ai_permission_settings_set", "resume_after_restart":true}),
        )
        .unwrap();
        let (parent, child) = started_background_child(&shell, "background-notify");
        let before = state(&shell.handle).1["session"]["last_row_id"].clone();
        let dir = session_dir(&shell, &parent);
        let paths = [
            dir.join("session.json"),
            dir.join(agent_rt::transcript::FILE_NAME),
        ];
        let before_delivery = paths.each_ref().map(|path| std::fs::read(path).unwrap());

        held.release_children();
        wait_until(&shell.handle, |ai| {
            ai["session"]["status"] == "idle"
                && ai["session"]["last_row_id"] != before
                && ai["session"]["subagents"][0]["finished_at_ms"].is_number()
        });
        let delivered_rows = all_rows(&shell, &parent);
        let delivered = background_notice_rows(&shell, &parent);
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0]["subagent_done"]["task_id"], child);
        assert_eq!(delivered[0]["subagent_done"]["status"], "completed");
        let child_rows = all_rows(&shell, &child);
        assert_eq!(stored_session(&shell, &child)["status"], "idle");

        shell.handle.shutdown();
        let mut workspace = workspace_of(&shell);
        let mark = workspace
            .conversations
            .iter_mut()
            .find(|entry| entry.id == child)
            .and_then(|entry| entry.subagent.as_mut())
            .unwrap();
        let run = mark.background_run_id.clone().unwrap();
        assert_eq!(mark.reported_event.take().as_deref(), Some(run.as_str()));
        // The child has saved its result, but the workspace receipt has
        // not been saved. At this point the parent may already have run.
        if !notice_committed {
            for (path, snapshot) in paths.iter().zip(before_delivery) {
                std::fs::write(path, snapshot).unwrap();
            }
        }
        ai_workspace::save(&shell.profile.0.join(DATA_DIR_NAME), &workspace).unwrap();

        let Shell { profile, .. } = shell;
        let shell = shell_in(profile, true, Some(Scenario::Subagent));
        wait_until(&shell.handle, |ai| {
            ai["session"]["status"] == "idle"
                && workspace_of(&shell)
                    .conversation(&child)
                    .unwrap()
                    .subagent
                    .as_ref()
                    .unwrap()
                    .reported_event
                    .as_deref()
                    == Some(run.as_str())
        });
        let notices = background_notice_rows(&shell, &parent);
        assert_eq!(
            notices.len(),
            1,
            "committed={notice_committed}: {notices:?}"
        );
        assert_eq!(notices[0]["subagent_done"], delivered[0]["subagent_done"]);
        assert_eq!(all_rows(&shell, &child), child_rows);
        if notice_committed {
            assert_eq!(all_rows(&shell, &parent), delivered_rows);
        } else {
            assert!(answer_of(&shell, &parent).contains("<subagent_done task_id="));
        }
    }
}
