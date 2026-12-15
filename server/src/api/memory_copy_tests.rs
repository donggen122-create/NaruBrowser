use super::*;

const LIST: &str = "/v1/accounts/home/memory-copies";
const ID: &str = "m_00000000000000000000000000000001";

fn item_path(id: &str) -> String {
    format!("{LIST}/{id}")
}

fn copy(id: &str, version: u64, deleted: bool, text: Option<&str>) -> Value {
    json!({"id": id, "version": version, "deleted": deleted, "text": text})
}

fn write(expected_version: u64, text: &str) -> Value {
    json!({"expected_version": expected_version, "text": text})
}

fn delete(expected_version: u64) -> Value {
    json!({"expected_version": expected_version})
}

fn fixture() -> Fixture {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    fixture
}

fn reopen(fixture: Fixture) -> Fixture {
    let Fixture { store, dir } = fixture;
    drop(store);
    let store = Store::open(&dir, None).unwrap();
    Fixture { store, dir }
}

fn clean_up(fixture: Fixture) {
    let Fixture { store, dir } = fixture;
    drop(store);
    fs::remove_file(dir.join("store.sqlite3")).unwrap();
    fs::remove_file(dir.join("state.lock")).unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn memory_copies_persist_and_use_versions_across_devices() {
    let mut fixture = fixture();
    fixture.register("home", 2, "laptop", 4);
    let desk = device("desk", 3);
    let laptop = device("laptop", 4);
    let item = item_path(ID);
    let object = format!("/v1/accounts/home/objects/{ID}");
    let value = json!({"kind": "naru_bookmark_v1", "title": "북마크"});
    let original = fixture.call(
        "PUT",
        &object,
        &desk,
        json!({"expected_version": 0, "value": value}),
        200,
    );
    // Existing accounts without the optional map can still be loaded and updated.
    let before: Value =
        serde_json::to_value(fixture.store.state()).unwrap();
    assert!(before["accounts"]["home"].get("memory_copies").is_none());
    let mut fixture = reopen(fixture);
    assert_eq!(
        fixture.call("GET", LIST, &desk, Value::Null, 200),
        json!({"items": [], "next_after": null})
    );
    assert_eq!(
        fixture.call("GET", &item, &desk, Value::Null, 200),
        copy(ID, 0, false, None)
    );
    assert_eq!(
        fixture.call("DELETE", &item, &desk, delete(1), 409),
        json!({"error": "version_conflict", "current_version": 0})
    );
    let first = copy(ID, 1, false, Some("메모리"));
    assert_eq!(
        fixture.call("PUT", &item, &desk, write(0, "  메모리\t\n"), 200),
        first
    );
    let mut fixture = reopen(fixture);
    assert_eq!(fixture.call("GET", &item, &laptop, Value::Null, 200), first);
    let second = copy(ID, 2, false, Some("수정"));
    assert_eq!(
        fixture.call("PUT", &item, &laptop, write(1, "수정"), 200),
        second
    );
    assert_eq!(
        fixture.call("PUT", &item, &desk, write(1, "이전 수정"), 409),
        json!({"error": "version_conflict", "current_version": 2})
    );
    let tombstone = copy(ID, 3, true, None);
    assert_eq!(
        fixture.call("DELETE", &item, &laptop, delete(2), 200),
        tombstone
    );
    let mut fixture = reopen(fixture);
    assert_eq!(
        fixture.call("GET", LIST, &desk, Value::Null, 200),
        json!({"items": [tombstone], "next_after": null})
    );
    assert_eq!(
        fixture.call("DELETE", &item, &desk, delete(3), 200),
        tombstone
    );
    assert_eq!(
        fixture.call("PUT", &item, &desk, write(2, "오래된 수정"), 409),
        json!({"error": "version_conflict", "current_version": 3})
    );
    assert_eq!(
        fixture.call("PUT", &item, &desk, write(3, "다시 저장"), 200),
        copy(ID, 4, false, Some("다시 저장"))
    );
    assert_eq!(
        fixture.call("GET", &object, &desk, Value::Null, 200),
        original
    );
    assert_eq!(
        fixture.call("GET", "/v1/accounts/home/changes", &desk, Value::Null, 200),
        json!({"next_cursor": 1, "has_more": false, "objects": [original]})
    );
    clean_up(fixture);
}

#[test]
fn memory_copies_require_active_devices_in_the_requested_account() {
    let mut fixture = fixture();
    fixture.account("away", 4);
    fixture.register("away", 4, "desk", 5);
    let desk = device("desk", 3);
    let away = device("desk", 5);
    let admin = secret(2);
    let item = item_path(ID);
    let after = format!("{LIST}/after/{ID}");
    fixture.call("PUT", &item, &desk, write(0, "메모리"), 200);
    for (method, path, body) in [
        ("GET", LIST, Value::Null),
        ("GET", &after, Value::Null),
        ("GET", &item, Value::Null),
        ("PUT", &item, write(1, "수정")),
        ("DELETE", &item, delete(1)),
    ] {
        assert_eq!(
            fixture.call(method, path, &admin, body.clone(), 403)["error"],
            "device_required"
        );
        assert_eq!(
            fixture.call(method, path, &away, body, 401)["error"],
            "unauthorized"
        );
    }
    assert_eq!(
        fixture.call(
            "GET",
            "/v1/accounts/away/memory-copies",
            &away,
            Value::Null,
            200
        ),
        json!({"items": [], "next_after": null})
    );
    fixture.call(
        "DELETE",
        "/v1/accounts/home/devices/desk",
        &admin,
        Value::Null,
        200,
    );
    fixture.call("GET", LIST, &desk, Value::Null, 401);
    clean_up(fixture);
}

#[test]
fn memory_copies_reject_invalid_inputs_without_changing_versions() {
    let mut fixture = fixture();
    let desk = device("desk", 3);
    let item = item_path(ID);
    for invalid in [
        "a",
        "m_F00d0000000000000000000000000000",
        "m_g0000000000000000000000000000000",
        "m_000000000000000000000000000000010",
    ] {
        for path in [item_path(invalid), format!("{LIST}/after/{invalid}")] {
            assert_eq!(
                fixture.call("GET", &path, &desk, Value::Null, 400)["error"],
                "invalid_id"
            );
        }
    }
    assert_eq!(
        fixture.call(
            "GET",
            &format!("{LIST}?after={ID}"),
            &desk,
            Value::Null,
            400
        )["error"],
        "invalid_query"
    );
    assert_eq!(
        fixture.call("GET", LIST, &desk, json!({}), 400)["error"],
        "unexpected_body"
    );
    assert_eq!(
        fixture.call("DELETE", &item, &desk, delete(0), 400)["error"],
        "invalid_version"
    );
    for invalid in [
        json!({"expected_version": 0}),
        json!({"expected_version": -1, "text": "메모리"}),
        json!({"expected_version": 0, "text": null}),
        json!({"expected_version": 0, "text": 3}),
        json!({"expected_version": 0, "text": "메모리", "label": "개인"}),
    ] {
        assert_eq!(
            fixture.call("PUT", &item, &desk, invalid, 400)["error"],
            "invalid_json"
        );
    }
    for invalid in [
        " \t\n ".to_owned(),
        "a\r끝".to_owned(),
        "\u{0085}a".to_owned(),
        "👋".repeat(501),
    ] {
        assert_eq!(
            fixture.call("PUT", &item, &desk, write(0, &invalid), 400)["error"],
            "invalid_memory_text"
        );
    }
    let valid = format!("\t{}\n\t끝 ", "👋".repeat(497));
    assert_eq!(
        fixture.call("PUT", &item, &desk, write(0, &valid), 200),
        copy(ID, 1, false, Some(valid.trim()))
    );
    clean_up(fixture);
}

#[test]
fn memory_copies_paginate_by_id_and_include_tombstones() {
    let mut fixture = fixture();
    let desk = device("desk", 3);
    let mut items: Vec<_> = (1..=52)
        .map(|i| copy(&format!("m_{i:032x}"), 1, false, Some("메모리")))
        .collect();
    for copy in items.iter().rev() {
        let path = item_path(copy["id"].as_str().unwrap());
        fixture.call("PUT", &path, &desk, write(0, "메모리"), 200);
    }
    for copy in &mut items[49..51] {
        let path = item_path(copy["id"].as_str().unwrap());
        *copy = fixture.call("DELETE", &path, &desk, delete(1), 200);
    }
    let cursor = items[49]["id"].as_str().unwrap();
    assert_eq!(
        fixture.call("GET", LIST, &desk, Value::Null, 200),
        json!({"items": items[..50], "next_after": cursor})
    );
    assert_eq!(
        fixture.call(
            "GET",
            &format!("{LIST}/after/{cursor}"),
            &desk,
            Value::Null,
            200
        ),
        json!({"items": items[50..], "next_after": null})
    );
    clean_up(fixture);
}
