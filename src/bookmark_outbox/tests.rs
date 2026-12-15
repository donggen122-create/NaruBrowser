use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
};

use super::*;
use delivery::{attempt, Reply};
use wire::SHORTCUTS_ID;

const DEVICE: &str = "desk.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const BOOKMARK_KIND: &str = "naru_bookmark_v1";
const GROUP_ID: &str = "naru-tabgroup-reading-list";

fn bookmark() -> Value {
    json!({"kind": BOOKMARK_KIND, "title": "선택한 북마크", "url": "https://example.org/private"})
}

fn tab_group() -> Value {
    json!({
        "kind": "naru_saved_tab_group_v1",
        "name": "읽기 목록",
        "title": "",
        "color": "blue",
        "tabs": [{"url": "https://example.org/group-page"}]
    })
}

fn shortcuts() -> Value {
    json!({
        "kind": "naru_newtab_shortcuts_v1",
        "links": [
            {"title": "문서", "url": "https://example.org/"},
            {"title": "검색", "url": "https://example.org/search"}
        ]
    })
}

fn shortcuts_job(endpoint: String) -> Job {
    let mut job = job(endpoint);
    job.scope = Scope::Shortcuts;
    job.target.object_id = SHORTCUTS_ID.into();
    let value = shortcuts();
    job.title = job.scope.title(&value).map(str::to_owned);
    job.value_hash = value_hash(Some(&value));
    job.value = Some(value);
    job
}

fn shortcut_record(version: u64, deleted: bool, value: Value) -> Reply {
    Reply {
        status: 200,
        body: json!({"id": SHORTCUTS_ID, "version": version, "deleted": deleted, "value": value}),
    }
}

fn job(endpoint: String) -> Job {
    let value = bookmark();
    Job {
        job_id: uuid::Uuid::new_v4().to_string(),
        target: Target {
            endpoint,
            account_id: "home".into(),
            object_id: "saved".into(),
        },
        token: Some(DEVICE.into()),
        token_hash: token_hash(DEVICE),
        action: Action::Upload,
        scope: Scope::Bookmark,
        expected_version: 0,
        title: value["title"].as_str().map(str::to_owned),
        value_hash: value_hash(Some(&value)),
        value: Some(value),
        state: State::Pending,
    }
}

fn record(version: u64, value: Option<Value>) -> Reply {
    record_for("saved", version, value)
}

fn record_for(id: &str, version: u64, value: Option<Value>) -> Reply {
    let mut body = json!({"id": id, "version": version, "deleted": value.is_none()});
    if let Some(value) = value {
        body["value"] = value;
    }
    Reply { status: 200, body }
}

#[test]
fn bookmark_outbox_reconciles_ambiguous_writes_and_tombstones_by_readback() {
    let mut job = job("https://example.org".into());
    let mut operations = Vec::new();
    let outcome = attempt(&job, |operation, body| {
        operations.push(operation.to_owned());
        if operation == "object_get" {
            Some(Reply {
                status: 404,
                body: Value::Null,
            })
        } else {
            assert_eq!(
                body,
                Some(json!({"expected_version": 0, "value": bookmark()}))
            );
            None
        }
    });
    assert!(matches!(outcome, Attempt::Retry));
    assert_eq!(operations, ["object_get", "object_put"]);
    let outcome = attempt(&job, |operation, _| {
        assert_eq!(operation, "object_get");
        Some(record(1, Some(bookmark())))
    });
    assert!(matches!(outcome, Attempt::Complete(State::Sent)));

    job.action = Action::Delete;
    job.expected_version = 3;
    job.title = None;
    job.value_hash = value_hash(None);
    job.value = None;
    let mut replies = [
        record(3, Some(bookmark())),
        Reply {
            status: 409,
            body: Value::Null,
        },
        record(4, None),
    ]
    .into_iter();
    let outcome = attempt(&job, |operation, body| {
        if operation == "object_delete" {
            assert_eq!(body, Some(json!({"expected_version": 3})));
        }
        replies.next()
    });
    assert!(matches!(outcome, Attempt::Complete(State::Sent)));
    assert!(replies.next().is_none());
}

#[test]
fn bookmark_outbox_conflicts_preserve_intervening_versions_and_other_object_kinds() {
    let mut job = job("https://example.org".into());
    job.expected_version = 4;
    let different = json!({"kind": BOOKMARK_KIND, "title": "수정한 이름", "url": "https://example.org/private"});
    for current in [
        record(5, Some(different.clone())),
        record(6, Some(bookmark())),
        record(4, Some(json!({"kind": "unrelated"}))),
    ] {
        let mut current = Some(current);
        let outcome = attempt(&job, |operation, _| {
            assert_eq!(operation, "object_get");
            current.take()
        });
        assert!(matches!(outcome, Attempt::Complete(State::Conflict)));
    }
    for status in [401, 403] {
        let outcome = attempt(&job, |_, _| {
            Some(Reply {
                status,
                body: Value::Null,
            })
        });
        assert!(matches!(outcome, Attempt::Complete(State::Unauthorized)));
    }
    for status in [429, 500, 503] {
        let outcome = attempt(&job, |_, _| {
            Some(Reply {
                status,
                body: Value::Null,
            })
        });
        assert!(matches!(outcome, Attempt::Retry));
    }
}

struct Profile(PathBuf);

impl Profile {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("naru-bookmark-outbox-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let dir = self.0.join("naru");
        let _ = fs::remove_file(dir.join(FILE));
        let _ = fs::remove_file(dir.join("bookmark-outbox.lock"));
        let _ = fs::remove_dir(dir);
        let _ = fs::remove_dir(&self.0);
    }
}

#[test]
fn a_poisoned_runtime_leaves_the_durable_pending_job_for_the_next_open() {
    let profile = Profile::new();
    let queue = Arc::new(Outbox::open(&profile.0).unwrap());
    let job = job("http://127.0.0.1:1".into());
    queue
        .enqueue(&mut queue.runtime.lock().unwrap(), job.clone())
        .unwrap();
    let sealed = fs::read(&queue.path).unwrap();
    let _ = std::panic::catch_unwind(|| {
        let mut runtime = queue.runtime.lock().unwrap();
        runtime.snapshot.jobs[0].state = State::Sent;
        panic!("interrupt before committing the result");
    });
    assert!(queue.runtime.is_poisoned());
    Arc::clone(&queue).run(&job.job_id);
    assert_eq!(fs::read(&queue.path).unwrap(), sealed);
    drop(queue);

    let reopened = Outbox::open(&profile.0).unwrap();
    let runtime = reopened.runtime.lock().unwrap();
    assert_eq!(runtime.snapshot.jobs.len(), 1);
    assert_eq!(runtime.snapshot.jobs[0].job_id, job.job_id);
    assert!(runtime.snapshot.jobs[0].state == State::Pending);
}

#[test]
fn bookmark_outbox_persists_encrypted_snapshots_and_restarts_pending_work() {
    let profile = Profile::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let job = job(endpoint);
    let queue = Outbox::open(&profile.0).unwrap();
    {
        let mut runtime = queue.runtime.lock().unwrap();
        queue.enqueue(&mut runtime, job.clone()).unwrap();
        queue.enqueue(&mut runtime, job.clone()).unwrap();
        let mut duplicate = job.clone();
        duplicate.job_id = uuid::Uuid::new_v4().to_string();
        assert_eq!(
            queue.enqueue(&mut runtime, duplicate).unwrap_err(),
            DUPLICATE
        );
        assert_eq!(runtime.snapshot.jobs.len(), 1);
        let view = runtime.view().to_string();
        assert!(!view.contains(DEVICE) && !view.contains("https://example.org/private"));
    }
    let sealed = fs::read(&queue.path).unwrap();
    assert!(!sealed
        .windows(DEVICE.len())
        .any(|part| part == DEVICE.as_bytes()));
    assert!(serde_json::from_slice::<Value>(&sealed).is_err());
    drop(queue);

    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(8);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("loopback server accept failed: {error}"),
            }
        };
        // Windows can inherit the listener's nonblocking mode on accept.
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, "GET /v1/accounts/home/objects/saved HTTP/1.1\r\n");
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
        }
        let body = record(1, Some(bookmark())).body.to_string();
        write!(
            reader.get_mut(),
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });

    let queue = Arc::new(Outbox::open(&profile.0).unwrap());
    queue.start_workers(&mut queue.runtime.lock().unwrap());
    server.join().unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let runtime = queue.runtime.lock().unwrap();
        if runtime.snapshot.jobs[0].state == State::Sent {
            assert!(runtime.snapshot.jobs[0].token.is_none());
            break;
        }
        assert!(Instant::now() < deadline);
        drop(runtime);
        thread::sleep(Duration::from_millis(10));
    }
    let snapshot = load(&queue.path).unwrap();
    assert!(snapshot.jobs[0].token.is_none());
    assert!(snapshot.jobs[0].value.is_none());
    assert_eq!(snapshot.jobs[0].title.as_deref(), Some("선택한 북마크"));
    let mut runtime = queue.runtime.lock().unwrap();
    queue.enqueue(&mut runtime, job.clone()).unwrap();
    let mut changed = job.clone();
    let value = changed.value.as_mut().unwrap();
    value["url"] = json!("https://example.org/updated");
    changed.value_hash = value_hash(Some(value));
    assert_eq!(queue.enqueue(&mut runtime, changed).unwrap_err(), INVALID);
    queue.remove(&mut runtime, &job.job_id).unwrap();
    queue.enqueue(&mut runtime, job).unwrap();
    assert!(runtime.snapshot.jobs.is_empty());
}

#[test]
fn bookmark_outbox_rejects_non_bookmark_values_credentials_and_unknown_fields() {
    assert!(!Scope::Bookmark
        .valid_value(&json!({"kind": "naru_saved_tab_group_v1", "title": "다른 종류"})));
    assert!(!Scope::Bookmark.valid_value(&json!({
        "kind": BOOKMARK_KIND, "title": "주소 자격", "url": "https://user:pass@example.org/"
    })));
    assert!(!Scope::Bookmark.valid_value(&json!({
        "kind": "naru_bookmark_folder_v1", "title": "빈 폴더", "children": []
    })));
    assert!(Scope::Bookmark.valid_value(&json!({
        "kind": "naru_bookmark_folder_v1", "title": "폴더", "children": [
            {"type": "bookmark", "title": "저장", "url": "https://example.org/"}
        ]
    })));
    assert!(Input::parse(br#"{"type":"naru_bookmark_outbox","operation":"list"}"#).is_ok());
    assert!(
        Input::parse(br#"{"type":"naru_bookmark_outbox","operation":"list","token":"extra"}"#)
            .is_err()
    );
    let mut job = job("https://example.org".into());
    job.token = Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into());
    job.token_hash = token_hash(job.token.as_ref().unwrap());
    assert!(!job.valid());
}

#[test]
fn saved_tab_group_outbox_validates_transfer_ids_and_exact_bounded_wire_values() {
    let scope = Scope::TabGroup;
    assert!(scope.valid_object_id("naru-tabgroup-a-1"));
    assert!(scope.valid_object_id(&format!("naru-tabgroup-{}", "a".repeat(40))));
    for id in [
        "example",
        "naru-tabgroup-ab",
        "naru-tabgroup-Abc",
        "naru-tabgroup--abc",
        "naru-tabgroup-abc-",
        "naru-tabgroup-a_bc",
        &format!("naru-tabgroup-{}", "a".repeat(41)),
    ] {
        assert!(!scope.valid_object_id(id), "{id}");
    }

    let mut value = tab_group();
    assert!(scope.valid_value(&value));
    let mut extra = value.clone();
    extra["savedAt"] = json!(123);
    assert!(!scope.valid_value(&extra));
    for (field, invalid) in [
        ("kind", json!(BOOKMARK_KIND)),
        ("name", json!("")),
        ("name", json!(" trim")),
        ("name", json!("\u{feff}trim")),
        ("name", json!("🚀".repeat(41))),
        ("title", json!(null)),
        ("title", json!("🚀".repeat(101))),
        ("color", json!("transparent")),
        ("tabs", json!([])),
        ("tabs", json!(vec![value["tabs"][0].clone(); 101])),
        (
            "tabs",
            json!([{"url": "https://example.org/", "title": "Extra"}]),
        ),
        ("tabs", json!([{"url": "https://user:pass@example.org/"}])),
        ("tabs", json!([{"url": "https://example.org"}])),
        ("tabs", json!([{"url": "file:///private"}])),
    ] {
        let mut changed = value.clone();
        changed[field] = invalid;
        assert!(!scope.valid_value(&changed), "{field}");
    }

    value["name"] = json!("🚀".repeat(40));
    value["title"] = json!("🚀".repeat(100));
    value["tabs"] = json!(vec![value["tabs"][0].clone(); 100]);
    assert!(scope.valid_value(&value));

    let url_prefix = "https://example.org/";
    let max_url = format!("{url_prefix}{}", "a".repeat(8192 - url_prefix.len()));
    value["tabs"] = json!([{"url": max_url}]);
    assert!(scope.valid_value(&value));
    value["tabs"][0]["url"] = json!(format!("{max_url}x"));
    assert!(!scope.valid_value(&value));

    value["tabs"] = json!([
        {"url": max_url}, {"url": max_url}, {"url": max_url}, {"url": max_url}, {"url": url_prefix}
    ]);
    let remaining = MAX_VALUE_BYTES - value.to_string().len();
    value["tabs"][4]["url"] = json!(format!("{url_prefix}{}", "a".repeat(remaining)));
    assert_eq!(value.to_string().len(), MAX_VALUE_BYTES);
    assert!(scope.valid_value(&value));
    value["tabs"][4]["url"] = json!(format!("{url_prefix}{}", "a".repeat(remaining + 1)));
    assert!(!scope.valid_value(&value));
}

#[test]
fn saved_tab_group_outbox_preserves_legacy_jobs_and_serializes_group_scope_and_name() {
    let mut bookmark_job = job("https://example.org".into());
    bookmark_job.target.object_id = GROUP_ID.into();
    let legacy = json!({"jobs": [&bookmark_job]});
    assert!(legacy["jobs"][0].get("scope").is_none());
    let parsed: Snapshot = serde_json::from_value(legacy).unwrap();
    assert!(parsed.valid());
    assert!(parsed.jobs[0].scope.is_bookmark());
    assert!(parsed.jobs[0].view(false).get("scope").is_none());

    let mut group_job = bookmark_job.clone();
    group_job.scope = Scope::TabGroup;
    let value = tab_group();
    group_job.title = group_job.scope.title(&value).map(str::to_owned);
    group_job.value_hash = value_hash(Some(&value));
    group_job.value = Some(value.clone());
    assert!(group_job.valid());
    let view = group_job.view(false);
    assert_eq!(view["scope"], "tab_group");
    assert_eq!(view["title"], "읽기 목록");
    assert!(view.get("value").is_none());
    assert!(view.get("token").is_none());
    let request = json!({
        "type": "naru_bookmark_outbox", "operation": "enqueue",
        "job_id": group_job.job_id, "endpoint": group_job.target.endpoint, "account_id": "home",
        "object_id": GROUP_ID, "token": DEVICE, "action": "upload", "expected_version": 0,
        "value": value, "scope": "tab_group"
    });
    let parse = |value: &Value| Input::parse(value.to_string().as_bytes());
    assert!(matches!(
        parse(&request),
        Ok(Input::Enqueue {
            scope: Scope::TabGroup,
            ..
        })
    ));
    let mut unscoped = request.clone();
    unscoped.as_object_mut().unwrap().remove("scope");
    assert!(matches!(
        parse(&unscoped),
        Ok(Input::Enqueue {
            scope: Scope::Bookmark,
            ..
        })
    ));
    for scope in [json!("bookmark"), json!(null), json!("other")] {
        let mut malformed = request.clone();
        malformed["scope"] = scope;
        assert!(parse(&malformed).is_err());
    }
    let parsed: Job = serde_json::from_value(json!(&group_job)).unwrap();
    assert!(parsed.valid() && parsed.same_request(&group_job));

    let mut scrubbed = group_job.clone();
    scrubbed.state = State::Sent;
    scrubbed.token = None;
    scrubbed.value = None;
    let parsed: Job = serde_json::from_value(json!(&scrubbed)).unwrap();
    assert!(parsed.valid() && parsed.same_request(&group_job));
    assert_eq!(parsed.view(false)["title"], "읽기 목록");
}

#[test]
fn saved_tab_group_outbox_guards_writes_by_live_type_at_the_expected_version() {
    let mut job = job("https://example.org".into());
    job.target.object_id = GROUP_ID.into();
    job.expected_version = 4;
    for (scope, ours, other) in [
        (Scope::Bookmark, bookmark(), tab_group()),
        (Scope::TabGroup, tab_group(), bookmark()),
    ] {
        job.scope = scope;
        for action in [Action::Upload, Action::Delete] {
            job.action = action;
            job.value = (action == Action::Upload).then(|| ours.clone());
            job.title = job
                .value
                .as_ref()
                .and_then(|value| scope.title(value))
                .map(str::to_owned);
            job.value_hash = value_hash(job.value.as_ref());
            assert!(job.valid());
            for version in [4, 5] {
                let outcome = attempt(&job, |operation, _| {
                    assert_eq!(operation, "object_get");
                    Some(record_for(GROUP_ID, version, Some(other.clone())))
                });
                assert!(matches!(outcome, Attempt::Complete(State::Conflict)));
            }
        }

        let mut replies = [
            ("object_get", record_for(GROUP_ID, 4, Some(ours))),
            (
                "object_delete",
                Reply {
                    status: 409,
                    body: Value::Null,
                },
            ),
            ("object_get", record_for(GROUP_ID, 5, None)),
        ]
        .into_iter();
        let outcome = attempt(&job, |operation, body| {
            let (expected, reply) = replies.next().unwrap();
            assert_eq!(operation, expected);
            if operation == "object_delete" {
                assert_eq!(body, Some(json!({"expected_version": 4})));
            }
            Some(reply)
        });
        assert!(matches!(outcome, Attempt::Complete(State::Sent)));
        assert!(replies.next().is_none());

        let mut different_scope = job.clone();
        different_scope.scope = if scope.is_bookmark() {
            Scope::TabGroup
        } else {
            Scope::Bookmark
        };
        assert!(!job.same_request(&different_scope));
    }
}

#[test]
fn shortcuts_outbox_validates_wire_payload_and_isolates_dedicated_account_jobs() {
    let profile = Profile::new();
    let queue = Outbox::open(&profile.0).unwrap();
    let mut runtime = queue.runtime.lock().unwrap();
    let shortcut = shortcuts_job("https://example.org".into());
    assert!(shortcut.valid());
    assert_eq!(shortcut.view(false)["title"], "새 탭 바로가기");
    assert_eq!(shortcut.view(false)["scope"], "shortcuts");
    let input = json!({
        "type": "naru_bookmark_outbox", "operation": "enqueue", "scope": "shortcuts",
        "job_id": shortcut.job_id, "endpoint": shortcut.target.endpoint, "account_id": "home",
        "object_id": SHORTCUTS_ID, "token": DEVICE, "action": "upload", "expected_version": 0,
        "value": shortcut.value
    });
    assert!(matches!(
        Input::parse(input.to_string().as_bytes()),
        Ok(Input::Enqueue {
            scope: Scope::Shortcuts,
            ..
        })
    ));

    let mut wrong_id = shortcut.clone();
    wrong_id.target.object_id = "shortcut".into();
    assert!(!wrong_id.valid());
    let mut legacy = job("https://example.org".into());
    legacy.target.object_id = SHORTCUTS_ID.into();
    assert!(legacy.valid());
    queue.enqueue(&mut runtime, legacy.clone()).unwrap();
    queue.enqueue(&mut runtime, shortcut.clone()).unwrap();
    queue.enqueue(&mut runtime, shortcut.clone()).unwrap();
    assert!(runtime.snapshot.valid());
    assert_eq!(runtime.snapshot.jobs.len(), 2);
    let mut duplicate = shortcut.clone();
    duplicate.job_id = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        queue.enqueue(&mut runtime, duplicate).unwrap_err(),
        DUPLICATE
    );
    let mut reused = shortcut.clone();
    reused.job_id = legacy.job_id;
    assert_eq!(queue.enqueue(&mut runtime, reused).unwrap_err(), INVALID);
    assert!(load(&queue.path).unwrap().valid());

    let scope = Scope::Shortcuts;
    let mut value = shortcuts();
    for (field, invalid) in [
        ("title", json!("")),
        ("title", json!(" 문서")),
        ("title", json!("한".repeat(81))),
        ("title", json!("🚀".repeat(41))),
        ("url", json!("https://user:secret@example.org/")),
        ("url", json!("file:///private")),
        ("url", json!("https://example.org/search")),
        ("id", json!("local-only")),
    ] {
        let mut invalid_value = value.clone();
        invalid_value["links"][0][field] = invalid;
        assert!(!scope.valid_value(&invalid_value), "{field}");
    }
    value["links"][0]["url"] = json!("HTTPS://EXAMPLE.ORG:443");
    assert!(!scope.valid_value(&value));
    assert!(scope.valid_remote_value(&value));
    value["links"][1]["url"] = json!("https://example.org/");
    assert!(!scope.valid_remote_value(&value));
    value["links"] = json!([]);
    assert!(!scope.valid_value(&value));

    let links: Vec<_> = (0..12)
        .map(|index| {
            let url = format!("https://example.org/{index}/");
            let url = format!("{url}{}", "a".repeat(2048 - url.len()));
            json!({"title": format!("a{}", "\0".repeat(79)), "url": url})
        })
        .collect();
    value["links"] = json!(links);
    assert!(scope.valid_value(&value));
    value["links"]
        .as_array_mut()
        .unwrap()
        .push(json!({"title": "extra", "url": "https://example.net/"}));
    assert!(!scope.valid_value(&value));
    value["links"].as_array_mut().unwrap().pop();
    value["links"][0]["url"] = json!(format!("{}a", value["links"][0]["url"].as_str().unwrap()));
    assert!(!scope.valid_value(&value));
}

#[test]
fn shortcuts_outbox_uploads_and_reconciles_on_the_dedicated_device_route() {
    let job = shortcuts_job("https://example.org".into());
    let mut calls = [
        (
            "shortcuts_get",
            Some(shortcut_record(0, false, Value::Null)),
        ),
        (
            "shortcuts_put",
            Some(Reply {
                status: 409,
                body: Value::Null,
            }),
        ),
        (
            "shortcuts_get",
            Some(shortcut_record(1, false, shortcuts())),
        ),
    ]
    .into_iter();
    let outcome = attempt(&job, |operation, body| {
        let (expected, reply) = calls.next().unwrap();
        assert_eq!(operation, expected);
        let request = delivery::request_payload(&job, DEVICE, operation, body);
        assert_eq!(request["operation"], expected);
        assert!(request.get("object_id").is_none());
        if operation == "shortcuts_put" {
            assert_eq!(
                request["body"],
                json!({"expected_version": 0, "value": shortcuts()})
            );
        } else {
            assert!(request.get("body").is_none());
        }
        reply
    });
    assert!(matches!(outcome, Attempt::Complete(State::Sent)));
    assert!(calls.next().is_none());

    let mut reversed = shortcuts();
    reversed["links"].as_array_mut().unwrap().reverse();
    let outcome = attempt(&job, |operation, _| {
        assert_eq!(operation, "shortcuts_get");
        Some(shortcut_record(1, false, reversed.clone()))
    });
    assert!(matches!(outcome, Attempt::Complete(State::Conflict)));

    let mut legacy = job.clone();
    legacy.scope = Scope::Bookmark;
    let request = delivery::request_payload(&legacy, DEVICE, "object_get", None);
    assert_eq!(request["object_id"], SHORTCUTS_ID);
    assert_eq!(request["operation"], "object_get");
}

#[test]
fn shortcuts_outbox_stops_for_unsupported_servers_and_only_deletes_checked_live_versions() {
    let mut job = shortcuts_job("https://example.org".into());
    let outcome = attempt(&job, |operation, _| {
        assert_eq!(operation, "shortcuts_get");
        Some(Reply {
            status: 404,
            body: Value::Null,
        })
    });
    assert!(matches!(outcome, Attempt::Complete(State::Failed)));
    let malformed = [
        shortcut_record(0, true, Value::Null),
        shortcut_record(0, false, shortcuts()),
        record(0, None),
        record_for(SHORTCUTS_ID, 0, None),
        shortcut_record(1, false, Value::Null),
    ];
    for reply in malformed {
        let mut reply = Some(reply);
        let outcome = attempt(&job, |operation, _| {
            assert_eq!(operation, "shortcuts_get");
            reply.take()
        });
        assert!(matches!(outcome, Attempt::Complete(State::Failed)));
    }

    job.action = Action::Delete;
    job.expected_version = 4;
    job.title = None;
    job.value = None;
    job.value_hash = value_hash(None);
    assert!(job.valid());
    assert_eq!(job.view(false)["title"], "새 탭 바로가기");

    let mut unsafe_value = shortcuts();
    unsafe_value["links"][0]["url"] = json!("https://user:secret@example.org/");
    for reply in [
        shortcut_record(5, false, shortcuts()),
        shortcut_record(4, false, bookmark()),
        shortcut_record(4, false, unsafe_value),
        shortcut_record(4, true, Value::Null),
    ] {
        let mut reply = Some(reply);
        let outcome = attempt(&job, |operation, _| {
            assert_eq!(operation, "shortcuts_get");
            reply.take()
        });
        assert!(matches!(outcome, Attempt::Complete(State::Conflict)));
    }

    let mut remote = shortcuts();
    remote["links"][0]["url"] = json!("HTTPS://EXAMPLE.ORG:443");
    let mut replies = [
        ("shortcuts_get", shortcut_record(4, false, remote)),
        (
            "shortcuts_delete",
            Reply {
                status: 409,
                body: Value::Null,
            },
        ),
        ("shortcuts_get", shortcut_record(5, true, Value::Null)),
    ]
    .into_iter();
    let outcome = attempt(&job, |operation, body| {
        let (expected, reply) = replies.next().unwrap();
        assert_eq!(operation, expected);
        if operation == "shortcuts_delete" {
            let request = delivery::request_payload(&job, DEVICE, operation, body);
            assert!(request.get("object_id").is_none());
            assert_eq!(request["body"], json!({"expected_version": 4}));
        }
        Some(reply)
    });
    assert!(matches!(outcome, Attempt::Complete(State::Sent)));
    assert!(replies.next().is_none());
}
