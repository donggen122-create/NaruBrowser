use super::*;

const HOME_KEY: &str = "/v1/accounts/home/recovery-key";
const HOME_RECOVER: &str = "/v1/accounts/home/recover";
const HOME_DEVICES: &str = "/v1/accounts/home/devices";

fn status(enabled: bool, version: u64) -> Value {
    json!({"id": "home", "enabled": enabled, "version": version})
}

fn set_key(expected_version: u64, key: u8) -> Value {
    json!({"expected_version": expected_version, "recovery_secret": secret(key)})
}

fn new_admin(admin: u8) -> Value {
    json!({"admin_secret": secret(admin)})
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
fn owner_recovery_is_persistent_atomic_and_replay_safe() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    let snapshot: Value =
        serde_json::to_value(fixture.store.state()).unwrap();
    assert!(snapshot["accounts"]["home"].get("recovery").is_none());
    let mut fixture = restart(fixture);
    let admin = secret(2);
    let desk = device("desk", 3);
    let devices = fixture.call("GET", HOME_DEVICES, &admin, Value::Null, 200);
    let object_path = "/v1/accounts/home/objects/example";
    let object = fixture.call(
        "PUT",
        object_path,
        &desk,
        json!({"expected_version": 0, "value": {"name": "saved"}}),
        200,
    );
    let command_path = "/v1/accounts/home/commands/example";
    let command = fixture.call(
        "PUT",
        command_path,
        &admin,
        json!({"target": "desk", "payload": {"name": "pending"}}),
        201,
    );
    assert_eq!(
        fixture.call("GET", HOME_KEY, &admin, Value::Null, 200),
        status(false, 0)
    );
    assert_eq!(
        fixture.call("PUT", HOME_KEY, &admin, set_key(0, 4), 200),
        status(true, 1)
    );
    let mut fixture = restart(fixture);
    assert_eq!(
        fixture.call("PUT", HOME_KEY, &admin, set_key(0, 4), 200),
        status(true, 1)
    );
    assert_eq!(
        fixture.call("PUT", HOME_KEY, &admin, set_key(0, 5), 409),
        json!({"error": "version_conflict", "current_version": 1})
    );
    assert_eq!(
        fixture.call("PUT", HOME_KEY, &admin, set_key(1, 5), 200),
        status(true, 2)
    );
    fixture.call("POST", HOME_RECOVER, &secret(4), new_admin(6), 401);

    fixture.store.test_sql(c"PRAGMA query_only=ON");
    fixture.call("POST", HOME_RECOVER, &secret(5), new_admin(6), 503);
    assert_eq!(
        fixture.call("GET", HOME_KEY, &admin, Value::Null, 200),
        status(true, 2)
    );
    fixture.store.test_sql(c"PRAGMA query_only=OFF");
    let recovered = status(false, 3);
    assert_eq!(
        fixture.call("POST", HOME_RECOVER, &secret(5), new_admin(6), 200),
        recovered
    );
    let mut fixture = restart(fixture);
    assert_eq!(
        fixture.call("POST", HOME_RECOVER, &secret(5), new_admin(6), 200),
        recovered
    );
    fixture.call("POST", HOME_RECOVER, &secret(5), new_admin(7), 401);
    fixture.call("POST", HOME_RECOVER, &secret(5), json!({}), 401);
    fixture.call("GET", HOME_KEY, &admin, Value::Null, 401);
    fixture.call("GET", HOME_DEVICES, &admin, Value::Null, 401);
    fixture.call("GET", HOME_DEVICES, &secret(5), Value::Null, 401);

    let replacement = secret(6);
    assert_eq!(
        fixture.call("GET", HOME_KEY, &replacement, Value::Null, 200),
        recovered
    );
    assert_eq!(
        fixture.call("GET", HOME_DEVICES, &replacement, Value::Null, 200),
        devices
    );
    assert_eq!(
        fixture.call("GET", object_path, &desk, Value::Null, 200),
        object
    );
    assert_eq!(
        fixture.call("GET", command_path, &replacement, Value::Null, 200),
        command
    );
    let persisted = saved_text(&fixture.dir);
    for byte in 1..=6 {
        assert!(!persisted.contains(&secret(byte)));
    }

    assert_eq!(
        fixture.call("PUT", HOME_KEY, &replacement, set_key(3, 7), 200),
        status(true, 4)
    );
    fixture.call("POST", HOME_RECOVER, &secret(5), new_admin(6), 401);
    assert_eq!(
        fixture.call("POST", HOME_RECOVER, &secret(7), new_admin(2), 400)["error"],
        "credential_reused"
    );
    clean_up(fixture);
}

#[test]
fn owner_recovery_requires_the_exact_account_key_and_fresh_canonical_secrets() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    fixture.account("away", 4);
    fixture.register("away", 4, "laptop", 5);
    let admin = secret(2);
    let desk = device("desk", 3);
    let away = "/v1/accounts/away/recovery-key";

    fixture.call("GET", HOME_KEY, &desk, Value::Null, 403);
    fixture.call("PUT", HOME_KEY, &desk, set_key(0, 6), 403);
    fixture.call("PUT", HOME_KEY, &secret(1), set_key(0, 6), 401);
    fixture.call("PUT", HOME_KEY, &secret(4), set_key(0, 6), 401);
    for reused in 1..=5 {
        assert_eq!(
            fixture.call("PUT", HOME_KEY, &admin, set_key(0, reused), 400)["error"],
            "credential_reused"
        );
    }
    let noncanonical = format!("{}B", "A".repeat(42));
    assert_eq!(
        fixture.call(
            "PUT",
            HOME_KEY,
            &admin,
            json!({"expected_version": 0, "recovery_secret": noncanonical}),
            400
        )["error"],
        "invalid_secret"
    );
    fixture.call("PUT", HOME_KEY, &admin, set_key(0, 6), 200);
    assert_eq!(
        fixture.call("PUT", away, &secret(4), set_key(0, 6), 400)["error"],
        "credential_reused"
    );
    fixture.call("PUT", away, &secret(4), set_key(0, 7), 200);
    for token in ["".to_owned(), secret(1), admin.clone(), desk, secret(7)] {
        fixture.call("POST", HOME_RECOVER, &token, new_admin(8), 401);
    }
    fixture.call(
        "POST",
        "/v1/accounts/away/recover",
        &secret(6),
        new_admin(8),
        401,
    );
    for reused in 1..=7 {
        assert_eq!(
            fixture.call("POST", HOME_RECOVER, &secret(6), new_admin(reused), 400)["error"],
            "credential_reused"
        );
    }
    assert_eq!(
        fixture.call(
            "POST",
            HOME_RECOVER,
            &secret(6),
            json!({"admin_secret": noncanonical}),
            400
        )["error"],
        "invalid_secret"
    );
    fixture.call("POST", HOME_RECOVER, &secret(6), new_admin(8), 200);
    assert_eq!(
        fixture.call("PUT", HOME_KEY, &secret(8), set_key(2, 6), 400)["error"],
        "credential_reused"
    );
    fixture.call("PUT", HOME_KEY, &secret(8), set_key(2, 9), 200);
    let mut fixture = restart(fixture);
    assert_eq!(
        fixture.call("PUT", HOME_KEY, &secret(8), set_key(3, 6), 400)["error"],
        "credential_reused"
    );
    assert_eq!(
        fixture.call(
            "POST",
            "/v1/accounts",
            &secret(1),
            json!({"account_id": "elsewhere", "admin_secret": secret(6)}),
            400
        )["error"],
        "credential_reused"
    );
    assert_eq!(
        fixture.call(
            "PUT",
            "/v1/accounts/away/devices/other",
            &secret(4),
            json!({"label": "other", "device_secret": secret(6)}),
            400
        )["error"],
        "credential_reused"
    );
    clean_up(fixture);
}
