use super::*;

#[test]
fn legacy_import_is_atomic_and_committed_data_never_falls_back_to_json() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    fixture.call(
        "PUT",
        "/v1/accounts/home/commands/job",
        &secret(2),
        json!({"target":"desk","payload":true}),
        201,
    );
    let lease = fixture.call(
        "POST",
        "/v1/accounts/home/commands/claim",
        &device("desk", 3),
        json!({"claim_id":"one"}),
        200,
    );
    let bytes = serde_json::to_vec(fixture.store.state()).unwrap();
    let dir = test_data_dir();
    let legacy = dir.join("state.json");
    let pending = dir.join("state.pending");
    crate::store::test_write_private_file(&dir, "state.json", b"{bad").unwrap();
    crate::store::test_write_private_file(&dir, "state.pending", b"not committed").unwrap();
    assert!(Store::open(&dir, None).is_err());
    assert!(!dir.join("store.sqlite3").exists());
    assert_eq!(fs::read(&pending).unwrap(), b"not committed");
    crate::store::test_write_private_file(&dir, "state.json", &bytes).unwrap();
    assert!(Store::open(&dir, Some(&secret(8))).is_err());
    let mut imported = Store::open(&dir, None).unwrap();
    assert_eq!(serde_json::to_vec(imported.state()).unwrap(), bytes);
    assert_eq!(
        request(
            &mut imported,
            "POST",
            "/v1/accounts/home/commands/claim",
            &device("desk", 3),
            json!({"claim_id":"one"}),
            101,
            200
        ),
        lease
    );
    assert!(!pending.exists());
    drop(imported);
    fs::remove_file(dir.join("store.sqlite3")).unwrap();
    assert!(Store::open(&dir, Some(&secret(1))).is_err());
    assert_eq!(fs::read(legacy).unwrap(), bytes);
}

#[test]
fn a_small_change_preserves_reader_snapshots_and_writes_only_its_rows() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    fixture.call(
        "PUT",
        "/v1/accounts/home/objects/large",
        &device("desk", 3),
        json!({"expected_version":0,"value":"x".repeat(45*1024)}),
        200,
    );
    let published = fixture.store.state().snapshot();
    fixture.call(
        "PUT",
        "/v1/accounts/home/objects/small",
        &device("desk", 3),
        json!({"expected_version":0,"value":1}),
        200,
    );
    let delta = fixture
        .store
        .state()
        .changes_since(Some(&published))
        .unwrap();
    assert_eq!(
        delta
            .rows
            .iter()
            .map(|r| r.key.as_str())
            .collect::<Vec<_>>(),
        ["home", "home/objects/small"]
    );
    assert!(
        delta
            .rows
            .iter()
            .filter_map(|r| r.value.as_ref())
            .map(Vec::len)
            .sum::<usize>()
            < 512
    );
    assert!(published.accounts["home"].object("small").is_err());
    assert!(published.accounts["home"].object("large").is_ok());
}

#[test]
fn near_limit_legacy_state_can_shrink_after_a_rejected_transaction() {
    const TEXT: usize = 48_000;
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    let mut legacy: Value = serde_json::to_value(fixture.store.state()).unwrap();
    let account = &mut legacy["accounts"]["home"];
    let mut bytes = 0;
    let mut count = 0;
    while bytes + TEXT + 16_384 < crate::state::MAX_STATE_BYTES {
        count += 1;
        let id = format!("row-{count}");
        let object =
            json!({"id":id,"version":1,"cursor":count,"deleted":false,"value":"x".repeat(TEXT)});
        bytes += id.len() + 4 + serde_json::to_vec(&object).unwrap().len();
        account["objects"][&id] = object;
    }
    account["cursor"] = count.into();
    let dir = test_data_dir();
    let mut encoded = serde_json::to_vec(&legacy).unwrap();
    // Approach the 16 MiB limit using one or two smaller records.
    while encoded.len() + 256 < crate::state::MAX_STATE_BYTES {
        let size = (crate::state::MAX_STATE_BYTES - encoded.len() - 128).min(TEXT);
        count += 1;
        let id = format!("row-{count}");
        legacy["accounts"]["home"]["objects"][&id] =
            json!({"id":id,"version":1,"cursor":count,"deleted":false,"value":"y".repeat(size)});
        legacy["accounts"]["home"]["cursor"] = count.into();
        encoded = serde_json::to_vec(&legacy).unwrap();
    }
    crate::store::test_write_private_file(&dir, "state.json", &encoded).unwrap();
    drop(legacy);
    let mut store = Store::open(&dir, None).unwrap();
    let token = device("desk", 3);
    let rejected = request(
        &mut store,
        "PUT",
        "/v1/accounts/home/objects/extra",
        &token,
        json!({"expected_version":0,"value":"x".repeat(1024)}),
        101,
        507,
    );
    assert_eq!(rejected["error"], "state_capacity");
    request(
        &mut store,
        "DELETE",
        "/v1/accounts/home/objects/row-1",
        &token,
        json!({"expected_version":1}),
        101,
        200,
    );
    request(
        &mut store,
        "PUT",
        "/v1/accounts/home/objects/extra",
        &token,
        json!({"expected_version":0,"value":"x".repeat(1024)}),
        101,
        200,
    );
}

#[cfg(windows)]
#[test]
fn windows_wal_and_shm_sidecars_have_user_owner_and_protected_dacl_while_active() {
    let dir = test_data_dir();
    {
        let mut store = Store::open(&dir, Some(&secret(9))).unwrap();
        let _ = request(
            &mut store,
            "POST",
            "/v1/accounts",
            &secret(9),
            json!({"account_id":"wal_check","admin_secret":secret(10)}),
            100,
            201,
        );
        for name in [
            "state.lock",
            "store.sqlite3",
            "store.sqlite3-wal",
            "store.sqlite3-shm",
        ] {
            let path = dir.join(name);
            assert!(path.exists(), "expected active server file {name}");
            crate::store::test_verify_private_file(&path)
                .unwrap_or_else(|e| panic!("{name} failed strict owner/DACL check: {e}"));
        }
    }
    // Reopen cleanly after close as well.
    let reopened = Store::open(&dir, None).unwrap();
    assert!(reopened.state().accounts.contains_key("wal_check"));
    drop(reopened);
    let _ = fs::remove_dir_all(&dir);
}
