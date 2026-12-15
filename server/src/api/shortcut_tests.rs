use super::*;

const COPY: &str = "/v1/accounts/home/newtab-shortcuts";
const LEGACY_OBJECT: &str = "/v1/accounts/home/objects/naru-newtab-shortcuts-v1";
const CHANGES: &str = "/v1/accounts/home/changes";

fn shortcut_value(links: Value) -> Value {
    json!({"kind": "naru_newtab_shortcuts_v1", "links": links})
}

fn write(version: u64, value: Value) -> Value {
    json!({"expected_version": version, "value": value})
}

fn copy(version: u64, deleted: bool, value: Value) -> Value {
    json!({"id": "naru-newtab-shortcuts-v1", "version": version, "deleted": deleted, "value": value})
}

fn restart(fixture: Fixture) -> Fixture {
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
fn newtab_shortcuts_survive_restart_without_touching_legacy_objects_or_feeds() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    fixture.register("home", 2, "laptop", 4);
    let desk = device("desk", 3);
    let laptop = device("laptop", 4);
    let legacy = fixture.call(
        "PUT",
        LEGACY_OBJECT,
        &desk,
        write(
            0,
            json!({"kind": "naru_bookmark_v1", "title": "예전 북마크"}),
        ),
        200,
    );
    let snapshot: Value =
        serde_json::to_value(fixture.store.state()).unwrap();
    assert!(snapshot["accounts"]["home"]
        .get("newtab_shortcuts")
        .is_none());
    let mut fixture = restart(fixture);
    assert_eq!(
        fixture.call("GET", COPY, &desk, Value::Null, 200),
        copy(0, false, Value::Null)
    );

    let value = shortcut_value(json!([
        {"title": "나루 👋", "url": "https://Example.com:443/path?filter=x#info"},
        {"title": "두 번째", "url": "http://example.org/"}
    ]));
    let created = copy(1, false, value.clone());
    assert_eq!(
        fixture.call("PUT", COPY, &desk, write(0, value.clone()), 200),
        created
    );
    let mut fixture = restart(fixture);
    assert_eq!(
        fixture.call("GET", COPY, &laptop, Value::Null, 200),
        created
    );
    assert_eq!(
        fixture.call("GET", LEGACY_OBJECT, &laptop, Value::Null, 200),
        legacy
    );
    assert_eq!(
        fixture.call("GET", CHANGES, &laptop, Value::Null, 200),
        json!({"next_cursor": 1, "has_more": false, "objects": [legacy]})
    );
    assert_eq!(
        fixture.call(
            "GET",
            "/v1/accounts/home/bookmark-copies",
            &laptop,
            Value::Null,
            200
        ),
        json!({"copies": [{
            "id": "naru-newtab-shortcuts-v1", "version": 1, "kind": "bookmark", "title": "예전 북마크"
        }]})
    );
    assert_eq!(
        fixture.call(
            "GET",
            "/v1/accounts/home/tab-group-copies",
            &laptop,
            Value::Null,
            200
        ),
        json!({"copies": []})
    );
    assert_eq!(
        fixture.call("PUT", COPY, &laptop, write(0, value.clone()), 409),
        json!({"error": "version_conflict", "current_version": 1})
    );
    assert_eq!(
        fixture.call("DELETE", COPY, &laptop, json!({"expected_version": 2}), 409),
        json!({"error": "version_conflict", "current_version": 1})
    );
    let tombstone = copy(2, true, Value::Null);
    assert_eq!(
        fixture.call("DELETE", COPY, &laptop, json!({"expected_version": 1}), 200),
        tombstone
    );
    let mut fixture = restart(fixture);
    assert_eq!(
        fixture.call("GET", COPY, &desk, Value::Null, 200),
        tombstone
    );
    assert_eq!(
        fixture.call("DELETE", COPY, &desk, json!({"expected_version": 2}), 200),
        tombstone
    );
    assert_eq!(
        fixture.call("PUT", COPY, &desk, write(1, value.clone()), 409),
        json!({"error": "version_conflict", "current_version": 2})
    );
    let recreated = copy(3, false, value.clone());
    assert_eq!(
        fixture.call("PUT", COPY, &laptop, write(2, value), 200),
        recreated
    );
    assert_eq!(
        fixture.call(
            "GET",
            "/v1/accounts/home/changes?after=1",
            &desk,
            Value::Null,
            200
        ),
        json!({"next_cursor": 1, "has_more": false, "objects": []})
    );
    clean_up(fixture);
}

#[test]
fn newtab_shortcuts_require_active_devices_in_the_requested_account() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    fixture.account("away", 4);
    fixture.register("away", 4, "desk", 5);
    let desk = device("desk", 3);
    let away = device("desk", 5);
    let admin = secret(2);
    let value = shortcut_value(json!([{"title": "홈", "url": "https://example.com/"}]));
    fixture.call("PUT", COPY, &desk, write(0, value.clone()), 200);
    for (method, body) in [
        ("GET", Value::Null),
        ("PUT", write(1, value)),
        ("DELETE", json!({"expected_version": 1})),
    ] {
        assert_eq!(
            fixture.call(method, COPY, &admin, body.clone(), 403)["error"],
            "device_required"
        );
        assert_eq!(
            fixture.call(method, COPY, &away, body, 401)["error"],
            "unauthorized"
        );
    }
    assert_eq!(
        fixture.call(
            "GET",
            "/v1/accounts/away/newtab-shortcuts",
            &away,
            Value::Null,
            200
        ),
        copy(0, false, Value::Null)
    );
    fixture.call(
        "DELETE",
        "/v1/accounts/home/devices/desk",
        &admin,
        Value::Null,
        200,
    );
    fixture.call("GET", COPY, &desk, Value::Null, 401);
    clean_up(fixture);
}

#[test]
fn newtab_shortcuts_validate_links_and_require_a_positive_delete_version() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    let desk = device("desk", 3);
    let link = json!({"title": "홈", "url": "https://example.com/"});
    let expected = json!({"expected_version": 0});
    assert_eq!(
        fixture.call("DELETE", COPY, &desk, expected, 400)["error"],
        "invalid_version"
    );
    assert_eq!(
        fixture.call("DELETE", COPY, &desk, json!({"expected_version": 1}), 409),
        json!({"error": "version_conflict", "current_version": 0})
    );
    for invalid in [
        json!([]),
        json!([link, {"title": "중복", "url": "https://EXAMPLE.COM:443"}]),
        json!([{"title": "", "url": "https://example.com/"}]),
        json!([{"title": "   ", "url": "https://example.com/"}]),
        json!([{"title": " 홈", "url": "https://example.com/"}]),
        json!([{"title": "홈\u{feff}", "url": "https://example.com/"}]),
        json!([{"title": "👋".repeat(41), "url": "https://example.com/"}]),
        json!([{"title": "홈", "url": "javascript:alert(1)"}]),
        json!([{"title": "홈", "url": "file:///private"}]),
        json!([{"title": "홈", "url": "/relative"}]),
        json!([{"title": "홈", "url": "https://user:secret@example.com/"}]),
        json!([{"title": "홈", "url": "https://user@example.com/"}]),
        json!([{"title": "홈", "url": format!("https://example.com/{}", "a".repeat(2029))}]),
        json!([{"title": "홈", "url": format!("https://example.com/{}", "한".repeat(226))}]),
        json!((0..13)
            .map(|i| json!({"title": "홈", "url": format!("https://example.com/{i}")}))
            .collect::<Vec<_>>()),
    ] {
        assert_eq!(
            fixture.call("PUT", COPY, &desk, write(0, shortcut_value(invalid)), 400)["error"],
            "invalid_shortcuts"
        );
    }
    assert_eq!(
        fixture.call(
            "PUT",
            COPY,
            &desk,
            write(0, json!({"kind": "wrong", "links": [link]})),
            400
        )["error"],
        "invalid_shortcuts"
    );
    for invalid in [
        Value::Null,
        shortcut_value(json!([{"id": "local-id", "title": "홈", "url": "https://example.com/"}])),
        shortcut_value(json!([{"title": 42, "url": "https://example.com/"}])),
    ] {
        assert_eq!(
            fixture.call("PUT", COPY, &desk, write(0, invalid), 400)["error"],
            "invalid_json"
        );
    }
    assert_eq!(
        fixture.call("GET", COPY, &desk, Value::Null, 200),
        copy(0, false, Value::Null)
    );
    let limit = shortcut_value(json!([
        {"title": "👋".repeat(40), "url": format!("https://example.com/{}", "a".repeat(2028))}
    ]));
    assert_eq!(
        fixture.call("PUT", COPY, &desk, write(0, limit.clone()), 200),
        copy(1, false, limit)
    );
    clean_up(fixture);
}
