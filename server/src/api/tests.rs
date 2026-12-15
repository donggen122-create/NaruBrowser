use std::{fs, path::PathBuf};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

use super::*;
use crate::{state::LEASE_SECONDS, store::test_data_dir};

#[path = "memory_copy_tests.rs"]
mod memory_copy_tests;
#[path = "recovery_tests.rs"]
mod recovery_tests;
#[path = "share_tests.rs"]
mod share_tests;
#[path = "storage_tests.rs"]
mod storage_tests;
#[path = "shortcut_tests.rs"]
mod shortcut_tests;
#[path = "b2_bench_tests.rs"]
mod b2_bench_tests;
#[path = "s8_security_tests.rs"]
mod s8_security_tests;

struct Fixture {
    store: Store,
    dir: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = test_data_dir();
        let store = Store::open(&dir, Some(&secret(1))).unwrap();
        Self { store, dir }
    }

    fn account(&mut self, id: &str, secret_byte: u8) {
        self.call(
            "POST",
            "/v1/accounts",
            &secret(1),
            json!({"account_id": id, "admin_secret": secret(secret_byte)}),
            201,
        );
    }

    fn register(&mut self, account: &str, admin: u8, id: &str, device: u8) {
        self.call(
            "PUT",
            &format!("/v1/accounts/{account}/devices/{id}"),
            &secret(admin),
            json!({"label": id, "device_secret": secret(device)}),
            201,
        );
    }

    fn call(&mut self, method: &str, path: &str, token: &str, body: Value, status: u16) -> Value {
        request(&mut self.store, method, path, token, body, 100, status)
    }
}

fn saved_text(dir: &std::path::Path) -> String {
    let mut content = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if matches!(
            path.file_name().and_then(|v| v.to_str()),
            Some("store.sqlite3" | "store.sqlite3-wal" | "state.json")
        ) {
            content.extend(fs::read(path).unwrap());
        }
    }
    String::from_utf8_lossy(&content).into_owned()
}

fn secret(byte: u8) -> String {
    URL_SAFE_NO_PAD.encode([byte; 32])
}

fn device(id: &str, byte: u8) -> String {
    format!("{id}.{}", secret(byte))
}

fn request(
    store: &mut Store,
    method: &str,
    path: &str,
    token: &str,
    body: Value,
    now: u64,
    status: u16,
) -> Value {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().unwrap(),
    );
    let bytes = if body.is_null() {
        Vec::new()
    } else {
        serde_json::to_vec(&body).unwrap()
    };
    let reply = dispatch(
        store,
        &method.parse().unwrap(),
        &path.parse().unwrap(),
        &headers,
        &bytes,
        now,
    )
    .unwrap_or_else(Reply::failure);
    assert_eq!(reply.status, status, "{method} {path}: {:?}", reply.body);
    if reply.body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&reply.body).unwrap()
    }
}

#[test]
fn credentials_are_scoped_idempotent_and_never_persisted_in_plaintext() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.account("work", 3);
    fixture.register("home", 2, "desk", 4);
    fixture.register("work", 3, "desk", 5);
    fixture.call(
        "POST",
        "/v1/accounts",
        &secret(1),
        json!({"account_id": "home", "admin_secret": secret(2)}),
        200,
    );
    fixture.call(
        "PUT",
        "/v1/accounts/home/devices/desk",
        &secret(2),
        json!({"label": "desk", "device_secret": secret(4)}),
        200,
    );
    fixture.call(
        "PUT",
        "/v1/accounts/work/devices/laptop",
        &secret(3),
        json!({"label": "laptop", "device_secret": secret(4)}),
        400,
    );
    fixture.call(
        "GET",
        "/v1/accounts/work/changes",
        &device("desk", 4),
        Value::Null,
        401,
    );
    fixture.call(
        "GET",
        "/v1/accounts/home/devices",
        &device("desk", 4),
        Value::Null,
        403,
    );
    assert!(Store::open(&fixture.dir, None).is_err());
    let saved = saved_text(&fixture.dir);
    for byte in 1..=5 {
        assert!(!saved.contains(&secret(byte)));
    }
    drop(fixture.store);
    let mut restored = Store::open(&fixture.dir, None).unwrap();
    request(
        &mut restored,
        "GET",
        "/v1/accounts/home/changes",
        &device("desk", 4),
        Value::Null,
        100,
        200,
    );
    drop(restored);
    assert!(Store::open(&fixture.dir, Some(&secret(9))).is_err());
}

#[test]
fn two_devices_sync_conflicts_tombstones_and_json_null_across_restart() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    fixture.register("home", 2, "laptop", 4);
    let desk = device("desk", 3);
    let laptop = device("laptop", 4);
    let first = "/v1/accounts/home/objects/first";
    let second = "/v1/accounts/home/objects/second";
    let created = fixture.call(
        "PUT",
        first,
        &desk,
        json!({"expected_version": 0, "value": {"a": 1}}),
        200,
    );
    assert_eq!(created["version"], 1);
    let conflict = fixture.call(
        "PUT",
        first,
        &laptop,
        json!({"expected_version": 0, "value": {"a": 2}}),
        409,
    );
    assert_eq!(
        conflict,
        json!({"error": "version_conflict", "current_version": 1})
    );
    fixture.call(
        "PUT",
        second,
        &laptop,
        json!({"expected_version": 0, "value": null}),
        200,
    );
    let deleted = fixture.call("DELETE", first, &desk, json!({"expected_version": 1}), 200);
    assert_eq!(
        deleted,
        json!({"id": "first", "version": 2, "cursor": 3, "deleted": true})
    );
    fixture.call(
        "PUT",
        first,
        &laptop,
        json!({"expected_version": 1, "value": {"a": 3}}),
        409,
    );
    drop(fixture.store);

    let mut store = Store::open(&fixture.dir, None).unwrap();
    let first_page = request(
        &mut store,
        "GET",
        "/v1/accounts/home/changes?after=0&limit=1",
        &laptop,
        Value::Null,
        101,
        200,
    );
    assert_eq!(first_page["next_cursor"], 2);
    assert_eq!(first_page["has_more"], true);
    let object = &first_page["objects"][0];
    assert_eq!(object["id"], "second");
    assert_eq!(object["deleted"], false);
    assert_eq!(object.get("value"), Some(&Value::Null));
    let second_page = request(
        &mut store,
        "GET",
        "/v1/accounts/home/changes?after=2&limit=1",
        &laptop,
        Value::Null,
        101,
        200,
    );
    assert_eq!(
        second_page,
        json!({"next_cursor": 3, "has_more": false, "objects": [deleted]})
    );
    let ahead = request(
        &mut store,
        "GET",
        "/v1/accounts/home/changes?after=4",
        &laptop,
        Value::Null,
        101,
        400,
    );
    assert_eq!(ahead["current_cursor"], 3);
}

#[test]
fn tab_group_copy_pages_list_only_valid_live_groups_of_this_account_without_addresses() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.account("other", 5);
    fixture.register("home", 2, "desk", 3);
    fixture.register("home", 2, "laptop", 4);
    fixture.register("other", 5, "stranger", 6);
    let desk = device("desk", 3);
    let laptop = device("laptop", 4);
    let stranger = device("stranger", 6);
    let admin = secret(2);
    let object = |id: &str| format!("/v1/accounts/home/objects/{id}");
    let group = |name: &str| {
        json!({
            "kind": "naru_saved_tab_group_v1", "name": name, "title": "읽기", "color": "blue",
            "tabs": [{"url": "https://leak.test/private?token=abc"}, {"url": "http://b.test/"}]
        })
    };
    let put = |fixture: &mut Fixture, id: &str, value: Value| {
        fixture.call(
            "PUT",
            &object(id),
            &desk,
            json!({"expected_version": 0, "value": value}),
            200,
        );
    };
    for index in 0..55 {
        put(&mut fixture, &format!("naru-tabgroup-g{index:02}"), group(&format!("그룹 {index}")));
    }
    put(&mut fixture, "naru-tabgroup-zz-last", group("마지막"));
    let valid = group("x");
    let mut cases: Vec<(&str, Value)> = vec![
        // Unrelated: outside the namespace, another kind, a bookmark in the namespace.
        ("naru-tabgroup", group("prefix only")),
        ("naru-tabgroup-ab", group("too short id")),
        ("naru-tabgroup--bad", group("dash start")),
        ("naru-tabgroup-Upper", group("uppercase id")),
        ("naru-tabgroup-notgroup", json!({"kind": "naru_bookmark_v1", "title": "t", "url": "https://leak.test/"})),
        ("naru-tabgroup-nullv", Value::Null),
        ("other-g00", group("outside namespace")),
        ("zzz-after", group("outside namespace 2")),
    ];
    // Invalid groups, each broken in exactly one way.
    let broken = |field: &str, value: Value| {
        let mut copy = valid.clone();
        copy[field] = value;
        copy
    };
    cases.extend([
        ("naru-tabgroup-bad-color", broken("color", json!("teal"))),
        ("naru-tabgroup-bad-name", broken("name", json!(" padded "))),
        ("naru-tabgroup-empty-name", broken("name", json!(""))),
        ("naru-tabgroup-long-name", broken("name", json!("n".repeat(81)))),
        ("naru-tabgroup-long-title", broken("title", json!("t".repeat(201)))),
        ("naru-tabgroup-no-tabs", broken("tabs", json!([]))),
        ("naru-tabgroup-tabs-text", broken("tabs", json!("x"))),
        ("naru-tabgroup-file-url", broken("tabs", json!([{"url": "file:///c:/x"}]))),
        ("naru-tabgroup-js-url", broken("tabs", json!([{"url": "javascript:alert(1)"}]))),
        ("naru-tabgroup-cred-url", broken("tabs", json!([{"url": "https://u:p@a.test/"}]))),
        ("naru-tabgroup-invalid-host", broken("tabs", json!([{"url": "https://bad host/x"}]))),
        ("naru-tabgroup-noncanonical", broken("tabs", json!([{"url": "https://A.TEST:443/"}]))),
        ("naru-tabgroup-extra-tab-key", broken("tabs", json!([{"url": "https://a.test/", "x": 1}]))),
        ("naru-tabgroup-null-tab", broken("tabs", json!([null]))),
        ("naru-tabgroup-too-many", broken("tabs", Value::Array((0..101).map(|i| json!({"url": format!("https://a.test/{i}")})).collect()))),
        ("naru-tabgroup-too-big", broken("tabs", Value::Array((0..8).map(|i| json!({"url": format!("https://a.test/{}{i}", "p".repeat(5000))})).collect()))),
        ("naru-tabgroup-extra-key", {
            let mut copy = valid.clone();
            copy["extra"] = json!(1);
            copy
        }),
    ]);
    for (id, value) in cases {
        put(&mut fixture, id, value);
    }
    put(&mut fixture, "naru-tabgroup-gone", group("삭제 예정"));
    fixture.call("DELETE", &object("naru-tabgroup-gone"), &desk, json!({"expected_version": 1}), 200);
    // Another account's groups never leak, and this account's list stays empty for them.
    fixture.call(
        "PUT",
        "/v1/accounts/other/objects/naru-tabgroup-foreign",
        &stranger,
        json!({"expected_version": 0, "value": group("남의 그룹")}),
        200,
    );

    let list = "/v1/accounts/home/tab-group-copies";
    let ids = |page: &Value| -> Vec<String> {
        page["copies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|copy| copy["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let first = fixture.call("GET", list, &laptop, Value::Null, 200);
    let first_ids = ids(&first);
    assert_eq!(first_ids.len(), 50);
    assert_eq!(first_ids[0], "g00");
    assert!(first_ids.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(first["next_after"], "g49");
    assert_eq!(
        first["copies"][0],
        json!({"id": "g00", "version": 1, "title": "그룹 0", "color": "blue", "tab_count": 2})
    );
    let second = fixture.call("GET", &format!("{list}/after/g49"), &laptop, Value::Null, 200);
    assert_eq!(ids(&second), ["g50", "g51", "g52", "g53", "g54", "zz-last"]);
    assert!(second.get("next_after").is_none());
    let text = format!("{first}{second}");
    for forbidden in [
        "leak.test", "https://", "url", "tabs\"", "token", "secret", "남의", "foreign", "삭제 예정",
        "prefix only", "outside namespace", "naru-tabgroup", "kind", "bookmark",
    ] {
        assert!(!text.contains(forbidden), "{forbidden}");
    }
    for copy in first["copies"].as_array().unwrap().iter().chain(second["copies"].as_array().unwrap()) {
        let mut keys: Vec<_> = copy.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["color", "id", "tab_count", "title", "version"]);
    }

    // Exactly 50 valid groups after `g05`: no next page; one more and the cursor appears.
    let exact = fixture.call("GET", &format!("{list}/after/g05"), &laptop, Value::Null, 200);
    assert_eq!(ids(&exact).len(), 50);
    assert!(exact.get("next_after").is_none());
    let one_more = fixture.call("GET", &format!("{list}/after/g04"), &laptop, Value::Null, 200);
    assert_eq!(ids(&one_more).len(), 50);
    assert_eq!(one_more["next_after"], "g54");
    // An `after` that names no object (before, between, or beyond the namespace) still pages by key.
    assert_eq!(fixture.call("GET", &format!("{list}/after/zzz"), &laptop, Value::Null, 200), json!({"copies": []}));
    fixture.call("GET", &format!("{list}/after/AAA"), &laptop, Value::Null, 400);
    assert_eq!(fixture.call("GET", &format!("{list}/after/g54"), &laptop, Value::Null, 200)["copies"][0]["id"], "zz-last");

    // A version bump is reported; a deleted group disappears and a restored one comes back.
    fixture.call(
        "PUT",
        &object("naru-tabgroup-g00"),
        &desk,
        json!({"expected_version": 1, "value": group("새 이름")}),
        200,
    );
    let changed = fixture.call("GET", list, &desk, Value::Null, 200);
    assert_eq!(changed["copies"][0]["title"], "새 이름");
    assert_eq!(changed["copies"][0]["version"], 2);
    fixture.call("DELETE", &object("naru-tabgroup-g00"), &desk, json!({"expected_version": 2}), 200);
    assert_eq!(fixture.call("GET", list, &desk, Value::Null, 200)["copies"][0]["id"], "g01");

    // The other account sees only its own group, and cannot reach this account's list.
    let foreign = fixture.call("GET", "/v1/accounts/other/tab-group-copies", &stranger, Value::Null, 200);
    assert_eq!(ids(&foreign), ["foreign"]);
    fixture.call("GET", list, &stranger, Value::Null, 401);

    // Device-only, same validation as other account routes; bookmark listing is unaffected.
    fixture.call("GET", list, &admin, Value::Null, 403);
    fixture.call("GET", list, &device("desk", 9), Value::Null, 401);
    fixture.call("GET", &format!("{list}/after/bad.id"), &laptop, Value::Null, 400);
    fixture.call("GET", &format!("{list}?after=g01"), &laptop, Value::Null, 400);
    fixture.call("POST", list, &laptop, json!({}), 404);
    fixture.call("GET", list, &laptop, json!({}), 400);
    assert_eq!(
        ids(&fixture.call("GET", "/v1/accounts/home/bookmark-copies", &laptop, Value::Null, 200)),
        ["naru-tabgroup-notgroup"]
    );
}

#[test]
fn bookmark_copy_pages_are_bounded_metadata_and_deletes_keep_version_checks() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    fixture.register("home", 2, "laptop", 4);
    let desk = device("desk", 3);
    let laptop = device("laptop", 4);
    let admin = secret(2);
    let object = |id: &str| format!("/v1/accounts/home/objects/{id}");
    let bookmark = |title: &str| {
        json!({"kind": "naru_bookmark_v1", "title": title, "url": "https://leak.test/private"})
    };
    for index in 0..55 {
        let id = format!("b{index:02}");
        fixture.call(
            "PUT",
            &object(&id),
            &desk,
            json!({"expected_version": 0, "value": bookmark(&format!("제목 {index}"))}),
            200,
        );
    }
    fixture.call(
        "PUT",
        &object("f1"),
        &desk,
        json!({"expected_version": 0, "value": {
            "kind": "naru_bookmark_folder_v1", "title": "폴더",
            "children": [{"type": "bookmark", "title": "x", "url": "https://leak.test/folder"}]
        }}),
        200,
    );
    // Unrelated, null, and deleted objects never appear.
    for (id, value) in [
        ("note", json!({"kind": "other", "title": "secret-note"})),
        ("plain", json!({"title": "no kind"})),
        ("nullv", Value::Null),
        ("gone", bookmark("삭제 예정")),
    ] {
        fixture.call(
            "PUT",
            &object(id),
            &desk,
            json!({"expected_version": 0, "value": value}),
            200,
        );
    }
    fixture.call("DELETE", &object("gone"), &desk, json!({"expected_version": 1}), 200);
    fixture.call(
        "PUT",
        &object("longtitle"),
        &desk,
        json!({"expected_version": 0, "value": bookmark(&"가".repeat(600))}),
        200,
    );

    let list = "/v1/accounts/home/bookmark-copies";
    let first = fixture.call("GET", list, &laptop, Value::Null, 200);
    let ids = |page: &Value| -> Vec<String> {
        page["copies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|copy| copy["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let first_ids = ids(&first);
    assert_eq!(first_ids.len(), 50);
    assert_eq!(first_ids[0], "b00");
    assert!(first_ids.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(first["next_after"], "b49");
    assert_eq!(
        first["copies"][0],
        json!({"id": "b00", "version": 1, "kind": "bookmark", "title": "제목 0"})
    );

    let second = fixture.call("GET", &format!("{list}/after/b49"), &laptop, Value::Null, 200);
    assert_eq!(ids(&second), ["b50", "b51", "b52", "b53", "b54", "f1", "longtitle"]);
    assert!(second.get("next_after").is_none());
    assert_eq!(second["copies"][5]["kind"], "folder");
    assert_eq!(second["copies"][6]["title"].as_str().unwrap().chars().count(), 512);
    let text = format!("{first}{second}");
    for forbidden in ["leak.test", "url", "children", "secret-note", "no kind", "삭제 예정", "nullv", "gone", "note", "token", "secret"] {
        assert!(!text.contains(forbidden), "{forbidden}");
    }

    // Exactly 50 remaining copies: no next page is advertised.
    let exact = fixture.call("GET", &format!("{list}/after/b06"), &laptop, Value::Null, 200);
    assert_eq!(ids(&exact).len(), 50);
    assert!(exact.get("next_after").is_none());
    let one_more = fixture.call("GET", &format!("{list}/after/b05"), &laptop, Value::Null, 200);
    assert_eq!(ids(&one_more).len(), 50);
    assert_eq!(one_more["next_after"], "f1");
    // An `after` that names no object still pages by key.
    let unknown = fixture.call("GET", &format!("{list}/after/zzz"), &laptop, Value::Null, 200);
    assert_eq!(unknown, json!({"copies": []}));

    // Device-only, same validation as other account routes.
    fixture.call("GET", list, &admin, Value::Null, 403);
    fixture.call("GET", list, &device("desk", 9), Value::Null, 401);
    fixture.call("GET", &format!("{list}/after/bad.id"), &laptop, Value::Null, 400);
    fixture.call("GET", &format!("{list}?after=b01"), &laptop, Value::Null, 400);
    fixture.call("POST", list, &laptop, json!({}), 404);

    // Conditional delete: the stale device conflicts and nothing changes for it.
    fixture.call(
        "PUT",
        &object("b10"),
        &laptop,
        json!({"expected_version": 1, "value": bookmark("새 제목")}),
        200,
    );
    let stale = fixture.call("DELETE", &object("b10"), &desk, json!({"expected_version": 1}), 409);
    assert_eq!(stale, json!({"error": "version_conflict", "current_version": 2}));
    let refreshed = fixture.call("GET", list, &desk, Value::Null, 200);
    assert_eq!(refreshed["copies"][10], json!({"id": "b10", "version": 2, "kind": "bookmark", "title": "새 제목"}));
    let missing = fixture.call("DELETE", &object("never"), &desk, json!({"expected_version": 1}), 409);
    assert_eq!(missing["current_version"], 0);
    let deleted = fixture.call("DELETE", &object("b10"), &desk, json!({"expected_version": 2}), 200);
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["version"], 3);
    // An identical retry returns the same tombstone; a stale one still conflicts.
    assert_eq!(
        fixture.call("DELETE", &object("b10"), &desk, json!({"expected_version": 3}), 200),
        deleted
    );
    fixture.call("DELETE", &object("b10"), &desk, json!({"expected_version": 2}), 409);
    let after_delete = fixture.call("GET", list, &desk, Value::Null, 200);
    assert!(!ids(&after_delete).contains(&"b10".to_owned()));
    assert_eq!(fixture.call("GET", &object("b11"), &desk, Value::Null, 200)["version"], 1);
}

#[test]
fn target_only_fifo_claim_and_idempotent_result_survive_restart() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    fixture.register("home", 2, "laptop", 4);
    let admin = secret(2);
    let desk = device("desk", 3);
    let laptop = device("laptop", 4);
    let first = "/v1/accounts/home/commands/z-first";
    let second = "/v1/accounts/home/commands/a-second";
    let claim = "/v1/accounts/home/commands/claim";
    let payload = json!({"target": "desk", "payload": {"kind": "example"}});
    fixture.call("PUT", first, &admin, payload.clone(), 201);
    fixture.call("PUT", first, &admin, payload.clone(), 200);
    fixture.call(
        "PUT",
        first,
        &admin,
        json!({"target": "desk", "payload": "different"}),
        409,
    );
    fixture.call("PUT", second, &admin, payload, 201);
    fixture.call("POST", claim, &laptop, json!({"claim_id": "one"}), 204);
    fixture.call("GET", first, &laptop, Value::Null, 404);
    fixture.call("POST", claim, &admin, json!({"claim_id": "one"}), 403);
    let claimed = fixture.call("POST", claim, &desk, json!({"claim_id": "one"}), 200);
    assert_eq!(claimed["id"], "z-first");
    assert_eq!(claimed["lease"]["expires_at"], 100 + LEASE_SECONDS);
    drop(fixture.store);

    let mut store = Store::open(&fixture.dir, None).unwrap();
    let result_path = "/v1/accounts/home/commands/z-first/result";
    let done = json!({"claim_id": "one", "result": {"success": true}});
    assert_eq!(
        request(
            &mut store,
            "POST",
            claim,
            &desk,
            json!({"claim_id": "one"}),
            101,
            200
        ),
        claimed
    );
    request(
        &mut store,
        "POST",
        result_path,
        &laptop,
        done.clone(),
        101,
        404,
    );
    request(
        &mut store,
        "POST",
        result_path,
        &desk,
        json!({"claim_id": "wrong", "result": null}),
        101,
        409,
    );
    let completed = request(
        &mut store,
        "POST",
        result_path,
        &desk,
        done.clone(),
        101,
        200,
    );
    assert_eq!(completed["status"], "completed");
    assert_eq!(
        request(&mut store, "POST", result_path, &desk, done, 300, 200),
        completed
    );
    assert_eq!(
        request(
            &mut store,
            "POST",
            claim,
            &desk,
            json!({"claim_id": "one"}),
            300,
            200
        ),
        completed
    );
    let next = request(
        &mut store,
        "POST",
        claim,
        &desk,
        json!({"claim_id": "two"}),
        300,
        200,
    );
    assert_eq!(next["id"], "a-second");
}

#[test]
fn expired_commands_are_not_reassigned_and_revocation_cancels_active_work() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    let admin = secret(2);
    let desk = device("desk", 3);
    let first = "/v1/accounts/home/commands/first";
    let second = "/v1/accounts/home/commands/second";
    let claim = "/v1/accounts/home/commands/claim";
    let payload = json!({"target": "desk", "payload": null});
    fixture.call("PUT", first, &admin, payload.clone(), 201);
    fixture.call("POST", claim, &desk, json!({"claim_id": "one"}), 200);
    let end = 100 + LEASE_SECONDS;
    let store = &mut fixture.store;
    request(
        store,
        "POST",
        claim,
        &desk,
        json!({"claim_id": "two"}),
        end,
        204,
    );
    let expired = request(
        store,
        "POST",
        claim,
        &desk,
        json!({"claim_id": "one"}),
        end,
        200,
    );
    assert_eq!(expired["status"], "expired");
    let result = request(
        store,
        "POST",
        "/v1/accounts/home/commands/first/result",
        &desk,
        json!({"claim_id": "one", "result": null}),
        end,
        409,
    );
    assert_eq!(result["error"], "lease_expired");
    request(
        store,
        "POST",
        "/v1/accounts/home/commands/first/cancel",
        &admin,
        Value::Null,
        end,
        200,
    );
    request(store, "PUT", second, &admin, payload, end, 201);
    request(
        store,
        "DELETE",
        "/v1/accounts/home/devices/desk",
        &admin,
        Value::Null,
        end,
        200,
    );
    request(
        store,
        "POST",
        claim,
        &desk,
        json!({"claim_id": "two"}),
        end,
        401,
    );
    let cancelled = request(store, "GET", second, &admin, Value::Null, end, 200);
    assert_eq!(cancelled["status"], "cancelled");
    request(
        store,
        "PUT",
        "/v1/accounts/home/devices/desk",
        &admin,
        json!({"label": "desk", "device_secret": secret(4)}),
        end,
        409,
    );
}

#[test]
fn failed_commits_leave_the_previous_state_and_corrupt_files_are_preserved() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    let before = serde_json::to_vec(fixture.store.state()).unwrap();
    // The header is the first changed row. Fail the second INSERT inside the transaction.
    fixture.store.test_sql(c"CREATE TEMP TRIGGER fail_object BEFORE INSERT ON records WHEN NEW.k=CAST('home/objects/object' AS BLOB) BEGIN SELECT RAISE(ABORT, 'fixture'); END");
    fixture.call(
        "PUT",
        "/v1/accounts/home/objects/object",
        &device("desk", 3),
        json!({"expected_version":0,"value":true}),
        503,
    );
    fixture.call(
        "GET",
        "/v1/accounts/home/objects/object",
        &device("desk", 3),
        Value::Null,
        404,
    );
    drop(fixture.store);
    let restored = Store::open(&fixture.dir, None).unwrap();
    assert_eq!(serde_json::to_vec(restored.state()).unwrap(), before);
    drop(restored);
    let db = fixture.dir.join("store.sqlite3");
    let persisted = fs::read(&db).unwrap();
    fs::write(&db, b"{truncated").unwrap();
    assert_eq!(
        Store::open(&fixture.dir, None).err().unwrap().kind(),
        std::io::ErrorKind::InvalidData
    );
    assert_eq!(fs::read(&db).unwrap(), b"{truncated");
    fs::write(&db, persisted).unwrap();
    let _recovered = Store::open(&fixture.dir, None).unwrap();
}

#[test]
fn browser_origins_duplicate_hosts_and_absolute_form_are_rejected() {
    let uri: Uri = "/healthz".parse().unwrap();
    let hosts = ["127.0.0.1:48730".to_owned()];
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:48730"));
    assert!(check_boundary(&hosts, &Method::GET, &uri, &headers).is_ok());
    assert_eq!(
        check_boundary(&hosts, &Method::OPTIONS, &uri, &headers)
            .unwrap_err()
            .status,
        403
    );
    headers.insert(header::ORIGIN, HeaderValue::from_static("null"));
    assert_eq!(
        check_boundary(&hosts, &Method::GET, &uri, &headers)
            .unwrap_err()
            .status,
        403
    );
    headers.remove(header::ORIGIN);
    headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
    assert_eq!(
        check_boundary(&hosts, &Method::GET, &uri, &headers)
            .unwrap_err()
            .status,
        403
    );
    headers.remove("sec-fetch-site");
    let absolute_uri = "http://127.0.0.1:48730/healthz".parse().unwrap();
    assert_eq!(
        check_boundary(&hosts, &Method::GET, &absolute_uri, &headers)
            .unwrap_err()
            .status,
        400
    );
    headers.append(header::HOST, HeaderValue::from_static("untrusted.example"));
    assert_eq!(
        check_boundary(&hosts, &Method::GET, &uri, &headers)
            .unwrap_err()
            .status,
        400
    );
}

#[test]
fn sync_value_and_query_limits_return_explicit_errors() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    let token = device("desk", 3);
    let oversized = fixture.call(
        "PUT",
        "/v1/accounts/home/objects/large",
        &token,
        json!({"expected_version": 0, "value": "x".repeat(49 * 1024)}),
        413,
    );
    assert_eq!(oversized["error"], "value_too_large");
    fixture.call(
        "GET",
        "/v1/accounts/home/changes?after=0&limit=129",
        &token,
        Value::Null,
        400,
    );
    fixture.call(
        "GET",
        "/v1/accounts/home/changes?after=0&after=1",
        &token,
        Value::Null,
        400,
    );
}
