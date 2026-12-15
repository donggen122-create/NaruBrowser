use super::*;
use crate::state::merkle::{object_merkle_key, MERKLE_DEPTH};
use crate::tls::{
    allow_insecure_dev_fs, global_revocation_registry, parse_spki_sha256_hex,
    set_allow_insecure_dev_fs, spki_to_hex, VerifiedPeerCert,
};

fn clean_up(fixture: Fixture) {
    let Fixture { store, dir } = fixture;
    drop(store);
    let _ = fs::remove_file(dir.join("store.sqlite3"));
    let _ = fs::remove_file(dir.join("state.lock"));
    let _ = fs::remove_dir_all(dir);
}

fn request_with_spki(
    store: &mut Store,
    method: &str,
    path: &str,
    token: &str,
    spki_hex: Option<&str>,
    body: Value,
    status: u16,
) -> Value {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().unwrap(),
    );
    let peer_cert = spki_hex
        .and_then(parse_spki_sha256_hex)
        .map(|s| VerifiedPeerCert::new(s, String::new(), 200_000_000_000));
    let bytes = if body.is_null() {
        Vec::new()
    } else {
        serde_json::to_vec(&body).unwrap()
    };
    let reply = dispatch_with_peer_cert(
        store,
        &method.parse().unwrap(),
        &path.parse().unwrap(),
        &headers,
        peer_cert.as_ref(),
        &bytes,
        100,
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
fn test_merkle_node_view_root_and_depth() {
    let mut fixture = Fixture::new();
    fixture.account("acc1", 10);
    fixture.register("acc1", 10, "dev1", 11);
    let dev1 = device("dev1", 11);

    // Initial empty account root merkle node
    let root = fixture.call("GET", "/v1/accounts/acc1/merkle", &dev1, Value::Null, 200);
    assert_eq!(root["prefix"], "");
    assert_eq!(root["item_count"], 0);
    assert_eq!(root["children"].as_array().unwrap().len(), 16);

    // Add 3 objects
    for i in 1..=3 {
        let obj_id = format!("item-{i}");
        fixture.call(
            "PUT",
            &format!("/v1/accounts/acc1/objects/{obj_id}"),
            &dev1,
            json!({"expected_version": 0, "value": {"title": format!("Object {i}")}}),
            200,
        );
    }

    // After 3 objects, root item_count must be 3
    let root_after = fixture.call("GET", "/v1/accounts/acc1/merkle", &dev1, Value::Null, 200);
    assert_eq!(root_after["item_count"], 3);
    let children = root_after["children"].as_array().unwrap();
    assert_eq!(children.len(), 16);
    let sum_children: usize = children
        .iter()
        .map(|c| c["item_count"].as_u64().unwrap() as usize)
        .sum();
    assert_eq!(sum_children, 3);

    // Deterministic hash check: calling again yields identical hash
    let root_repeat = fixture.call("GET", "/v1/accounts/acc1/merkle", &dev1, Value::Null, 200);
    assert_eq!(root_after["hash_hex"], root_repeat["hash_hex"]);

    // Check invalid prefix validation
    fixture.call("GET", "/v1/accounts/acc1/merkle/invalid_hex!", &dev1, Value::Null, 400);
    fixture.call("GET", "/v1/accounts/acc1/merkle/12345", &dev1, Value::Null, 400);

    clean_up(fixture);
}

#[test]
fn test_merkle_leaf_listing_and_delta_sync() {
    let mut fixture = Fixture::new();
    fixture.account("acc2", 20);
    fixture.register("acc2", 20, "dev2", 21);
    let dev2 = device("dev2", 21);

    // Write object with a known ID and calculate its 3-char prefix
    let obj_id = "test-doc-alpha";
    let key = object_merkle_key(obj_id);
    let prefix_3 = &key[..MERKLE_DEPTH];

    fixture.call(
        "PUT",
        &format!("/v1/accounts/acc2/objects/{obj_id}"),
        &dev2,
        json!({"expected_version": 0, "value": {"content": "hello world"}}),
        200,
    );

    // Query leaf listing for that 3-char bucket
    let leaves = fixture.call(
        "GET",
        &format!("/v1/accounts/acc2/merkle/{prefix_3}"),
        &dev2,
        Value::Null,
        200,
    );
    let leaves_arr = leaves.as_array().unwrap();
    assert!(!leaves_arr.is_empty());
    let leaf = &leaves_arr[0];
    assert_eq!(leaf["id"], obj_id);
    assert_eq!(leaf["version"], 1);
    assert_eq!(leaf["deleted"], false);
    assert!(!leaf["content_sha256"].as_str().unwrap().is_empty());

    // Record root hash before modification
    let root1 = fixture.call("GET", "/v1/accounts/acc2/merkle", &dev2, Value::Null, 200);

    // Modify the object
    fixture.call(
        "PUT",
        &format!("/v1/accounts/acc2/objects/{obj_id}"),
        &dev2,
        json!({"expected_version": 1, "value": {"content": "hello modified"}}),
        200,
    );

    // Root hash must have changed
    let root2 = fixture.call("GET", "/v1/accounts/acc2/merkle", &dev2, Value::Null, 200);
    assert_ne!(root1["hash_hex"], root2["hash_hex"]);

    // Leaf version and content_sha256 must reflect the update
    let updated_leaves = fixture.call(
        "GET",
        &format!("/v1/accounts/acc2/merkle/{prefix_3}"),
        &dev2,
        Value::Null,
        200,
    );
    assert_eq!(updated_leaves[0]["version"], 2);
    assert_ne!(updated_leaves[0]["content_sha256"], leaf["content_sha256"]);

    clean_up(fixture);
}

#[test]
fn test_tls_spki_helpers_and_constant_time() {
    let dummy_spki = [42u8; 32];
    let hex_str = spki_to_hex(&dummy_spki);
    assert_eq!(hex_str.len(), 64);
    assert_eq!(parse_spki_sha256_hex(&hex_str).unwrap(), dummy_spki);

    // Invalid length or non-hex
    assert!(parse_spki_sha256_hex("abcd").is_none());
    assert!(parse_spki_sha256_hex(&format!("{}zz", &hex_str[..62])).is_none());

    let cert = VerifiedPeerCert::new(dummy_spki, "01aabb".to_string(), 1893456000);
    assert!(cert.matches_device_spki(&dummy_spki));
    assert!(!cert.matches_device_spki(&[43u8; 32]));
}

#[test]
fn test_device_spki_pinning_and_dual_binding() {
    let mut fixture = Fixture::new();
    fixture.account("acc3", 30);
    let admin_sec = secret(30);

    let dev_spki = [7u8; 32];
    let spki_hex = spki_to_hex(&dev_spki);

    // 1. Register device with SPKI
    let reg_body = json!({
        "label": "pinned_dev",
        "device_secret": secret(31),
        "cert_spki_sha256": spki_hex
    });
    request_with_spki(
        &mut fixture.store,
        "PUT",
        "/v1/accounts/acc3/devices/pdev",
        &admin_sec,
        None,
        reg_body.clone(),
        201,
    );

    // Idempotent retry with same SPKI succeeds
    request_with_spki(
        &mut fixture.store,
        "PUT",
        "/v1/accounts/acc3/devices/pdev",
        &admin_sec,
        None,
        reg_body,
        200,
    );

    // Retry with mismatched SPKI fails (409)
    let bad_spki_body = json!({
        "label": "pinned_dev",
        "device_secret": secret(31),
        "cert_spki_sha256": spki_to_hex(&[8u8; 32])
    });
    request_with_spki(
        &mut fixture.store,
        "PUT",
        "/v1/accounts/acc3/devices/pdev",
        &admin_sec,
        None,
        bad_spki_body,
        409,
    );

    // Registration with invalid hex SPKI fails (400)
    let invalid_hex_body = json!({
        "label": "pinned_dev2",
        "device_secret": secret(32),
        "cert_spki_sha256": "not-valid-hex"
    });
    request_with_spki(
        &mut fixture.store,
        "PUT",
        "/v1/accounts/acc3/devices/pdev2",
        &admin_sec,
        None,
        invalid_hex_body,
        400,
    );

    // 2. Dual-binding authentication
    let pdev_token = device("pdev", 31);

    // Valid token + matching SPKI header -> 200 OK
    request_with_spki(
        &mut fixture.store,
        "GET",
        "/v1/accounts/acc3/merkle",
        &pdev_token,
        Some(&spki_hex),
        Value::Null,
        200,
    );

    // Valid token + mismatched SPKI header -> 401 Unauthorized
    let wrong_spki_hex = spki_to_hex(&[99u8; 32]);
    request_with_spki(
        &mut fixture.store,
        "GET",
        "/v1/accounts/acc3/merkle",
        &pdev_token,
        Some(&wrong_spki_hex),
        Value::Null,
        401,
    );

    // Valid token + missing SPKI header when device requires cert -> 401 Unauthorized
    request_with_spki(
        &mut fixture.store,
        "GET",
        "/v1/accounts/acc3/merkle",
        &pdev_token,
        None,
        Value::Null,
        401,
    );

    clean_up(fixture);
}

#[test]
fn test_immediate_revocation_registry() {
    let mut fixture = Fixture::new();
    fixture.account("acc4", 40);
    let admin_sec = secret(40);

    let dev_spki = [15u8; 32];
    let spki_hex = spki_to_hex(&dev_spki);

    // Register device
    request_with_spki(
        &mut fixture.store,
        "PUT",
        "/v1/accounts/acc4/devices/revdev",
        &admin_sec,
        None,
        json!({
            "label": "to_revoke",
            "device_secret": secret(41),
            "cert_spki_sha256": spki_hex
        }),
        201,
    );

    let revdev_token = device("revdev", 41);

    // Device works before revocation
    request_with_spki(
        &mut fixture.store,
        "GET",
        "/v1/accounts/acc4/merkle",
        &revdev_token,
        Some(&spki_hex),
        Value::Null,
        200,
    );

    let initial_epoch = global_revocation_registry().epoch();
    assert!(!global_revocation_registry().is_device_revoked("acc4", "revdev"));
    assert!(!global_revocation_registry().is_spki_revoked(&dev_spki));

    // DELETE device
    let del_resp = request_with_spki(
        &mut fixture.store,
        "DELETE",
        "/v1/accounts/acc4/devices/revdev",
        &admin_sec,
        None,
        Value::Null,
        200,
    );
    assert_eq!(del_resp["revoked"], true);

    // Registry is immediately updated in memory without polling
    assert!(global_revocation_registry().is_device_revoked("acc4", "revdev"));
    assert!(global_revocation_registry().is_spki_revoked(&dev_spki));
    assert!(global_revocation_registry().epoch() > initial_epoch);

    // Subsequent request is immediately rejected with 401
    request_with_spki(
        &mut fixture.store,
        "GET",
        "/v1/accounts/acc4/merkle",
        &revdev_token,
        Some(&spki_hex),
        Value::Null,
        401,
    );

    clean_up(fixture);
}

#[test]
fn test_windows_insecure_filesystem_flag() {
    let prev = allow_insecure_dev_fs();
    set_allow_insecure_dev_fs(true);
    assert!(allow_insecure_dev_fs());
    set_allow_insecure_dev_fs(false);
    assert!(!allow_insecure_dev_fs());
    set_allow_insecure_dev_fs(prev);
}

#[test]
fn test_raw_http_header_spoofing_and_expired_cert_rejected() {
    let mut fixture = Fixture::new();
    fixture.account("acc_spki", 50);
    let admin_sec = secret(50);
    let spki = [77u8; 32];
    let spki_hex = spki_to_hex(&spki);

    // Register device with pinned SPKI
    fixture.call(
        "PUT",
        "/v1/accounts/acc_spki/devices/pdev",
        &admin_sec,
        json!({
            "label": "pinned",
            "device_secret": secret(51),
            "cert_spki_sha256": spki_hex
        }),
        201,
    );
    let dev_token = device("pdev", 51);

    // 1. Raw HTTP header spoofing: client sends header x-client-cert-spki directly without VerifiedPeerCert extension -> 401
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {dev_token}").parse().unwrap(),
    );
    headers.insert(
        HeaderName::from_static("x-client-cert-spki"),
        spki_hex.parse().unwrap(),
    );
    let reply = dispatch_with_peer_cert(
        &mut fixture.store,
        &Method::GET,
        &"/v1/accounts/acc_spki/merkle".parse().unwrap(),
        &headers,
        None, // No VerifiedPeerCert from handshake/trusted proxy!
        &[],
        100,
    )
    .unwrap_or_else(Reply::failure);
    assert_eq!(reply.status, 401, "Raw header spoofing must be rejected with 401");

    // 2. Expired client certificate (not_after_unix = 50 <= now = 100) -> 401
    let expired_cert = VerifiedPeerCert::new(spki, "01".to_string(), 50);
    let reply_expired = dispatch_with_peer_cert(
        &mut fixture.store,
        &Method::GET,
        &"/v1/accounts/acc_spki/merkle".parse().unwrap(),
        &headers,
        Some(&expired_cert),
        &[],
        100,
    )
    .unwrap_or_else(Reply::failure);
    assert_eq!(reply_expired.status, 401, "Expired cert must be rejected with 401");

    // 3. Valid non-expired certificate (not_after_unix = 200 > now = 100) -> 200
    let valid_cert = VerifiedPeerCert::new(spki, "01".to_string(), 200);
    let reply_valid = dispatch_with_peer_cert(
        &mut fixture.store,
        &Method::GET,
        &"/v1/accounts/acc_spki/merkle".parse().unwrap(),
        &headers,
        Some(&valid_cert),
        &[],
        100,
    )
    .unwrap_or_else(Reply::failure);
    assert_eq!(reply_valid.status, 200, "Valid cert must be accepted with 200");

    clean_up(fixture);
}

#[test]
fn test_trusted_proxy_attestation_hmac_and_untrusted_ip_rejected() {
    let mut fixture = Fixture::new();
    let proxy_ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    let untrusted_ip: std::net::IpAddr = "192.168.1.100".parse().unwrap();
    let proxy_secret = b"super-proxy-secret-key-0123456789abcdef".to_vec();

    let proxy_config = crate::tls::TrustedMtlsProxyConfig::new(vec![proxy_ip], Some(proxy_secret.clone()));

    // Create account & register device
    let admin_sec = secret(60);
    let spki = [88u8; 32];
    let spki_hex = spki_to_hex(&spki);
    fixture.account("acc_pxy", 60);
    fixture.call(
        "PUT",
        "/v1/accounts/acc_pxy/devices/dev_pxy",
        &admin_sec,
        json!({
            "label": "pxy",
            "device_secret": secret(61),
            "cert_spki_sha256": spki_hex
        }),
        201,
    );
    let dev_token = device("dev_pxy", 61);

    let not_after = 200_000_000_000u64;
    let payload = crate::tls::proxy_attestation_payload(&spki_hex, "serial01", not_after);
    let sig = crate::tls::hmac_sha256(&proxy_secret, &payload);
    let sig_hex = spki_to_hex(&sig);

    // 1. Valid attestation from trusted proxy IP -> 200
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {dev_token}").parse().unwrap(),
    );
    headers.insert(
        HeaderName::from_static("x-client-cert-spki"),
        spki_hex.parse().unwrap(),
    );
    headers.insert(
        HeaderName::from_static("x-client-cert-serial"),
        "serial01".parse().unwrap(),
    );
    headers.insert(
        HeaderName::from_static("x-client-cert-not-after"),
        not_after.to_string().parse().unwrap(),
    );
    headers.insert(
        HeaderName::from_static("x-naru-proxy-sig"),
        sig_hex.parse().unwrap(),
    );

    let cert_opt = handle_proxy_attestation(
        &proxy_config,
        &mut headers,
        Some(std::net::SocketAddr::new(proxy_ip, 45000)),
        100,
    );
    assert!(cert_opt.is_some(), "Trusted proxy with valid HMAC must produce VerifiedPeerCert");
    assert!(!headers.contains_key("x-client-cert-spki"), "Headers must be stripped");

    let reply = dispatch_with_peer_cert(
        &mut fixture.store,
        &Method::GET,
        &"/v1/accounts/acc_pxy/merkle".parse().unwrap(),
        &headers,
        cert_opt.as_ref(),
        &[],
        100,
    )
    .unwrap_or_else(Reply::failure);
    assert_eq!(reply.status, 200, "Valid attestation from trusted proxy IP must return 200");

    // 2. Tampered signature from trusted proxy IP -> 401
    let mut bad_sig_hex = sig_hex.clone();
    bad_sig_hex.replace_range(0..2, "00");
    let mut headers_tampered = HeaderMap::new();
    headers_tampered.insert(
        header::AUTHORIZATION,
        format!("Bearer {dev_token}").parse().unwrap(),
    );
    headers_tampered.insert(
        HeaderName::from_static("x-client-cert-spki"),
        spki_hex.parse().unwrap(),
    );
    headers_tampered.insert(
        HeaderName::from_static("x-client-cert-serial"),
        "serial01".parse().unwrap(),
    );
    headers_tampered.insert(
        HeaderName::from_static("x-client-cert-not-after"),
        not_after.to_string().parse().unwrap(),
    );
    headers_tampered.insert(
        HeaderName::from_static("x-naru-proxy-sig"),
        bad_sig_hex.parse().unwrap(),
    );

    let cert_tampered = handle_proxy_attestation(
        &proxy_config,
        &mut headers_tampered,
        Some(std::net::SocketAddr::new(proxy_ip, 45000)),
        100,
    );
    assert!(cert_tampered.is_none(), "Tampered signature must not produce VerifiedPeerCert");

    let reply_tampered = dispatch_with_peer_cert(
        &mut fixture.store,
        &Method::GET,
        &"/v1/accounts/acc_pxy/merkle".parse().unwrap(),
        &headers_tampered,
        cert_tampered.as_ref(),
        &[],
        100,
    )
    .unwrap_or_else(Reply::failure);
    assert_eq!(reply_tampered.status, 401, "Tampered signature must return 401");

    // 3. Request from untrusted IP attempting to send headers -> 401
    let mut headers_untrusted = HeaderMap::new();
    headers_untrusted.insert(
        header::AUTHORIZATION,
        format!("Bearer {dev_token}").parse().unwrap(),
    );
    headers_untrusted.insert(
        HeaderName::from_static("x-client-cert-spki"),
        spki_hex.parse().unwrap(),
    );
    headers_untrusted.insert(
        HeaderName::from_static("x-client-cert-serial"),
        "serial01".parse().unwrap(),
    );
    headers_untrusted.insert(
        HeaderName::from_static("x-client-cert-not-after"),
        not_after.to_string().parse().unwrap(),
    );
    headers_untrusted.insert(
        HeaderName::from_static("x-naru-proxy-sig"),
        sig_hex.parse().unwrap(),
    );

    let cert_untrusted = handle_proxy_attestation(
        &proxy_config,
        &mut headers_untrusted,
        Some(std::net::SocketAddr::new(untrusted_ip, 45000)),
        100,
    );
    assert!(cert_untrusted.is_none(), "Untrusted IP must not produce VerifiedPeerCert");

    let reply_untrusted = dispatch_with_peer_cert(
        &mut fixture.store,
        &Method::GET,
        &"/v1/accounts/acc_pxy/merkle".parse().unwrap(),
        &headers_untrusted,
        cert_untrusted.as_ref(),
        &[],
        100,
    )
    .unwrap_or_else(Reply::failure);
    assert_eq!(reply_untrusted.status, 401, "Untrusted IP must return 401");

    // 4. Short (< 32 bytes) proxy secret must be ignored (fail-closed -> None / 401)
    let short_secret = vec![b'x'; crate::tls::MIN_PROXY_SECRET_BYTES - 1];
    let short_cfg = crate::tls::TrustedMtlsProxyConfig::new(vec![proxy_ip], Some(short_secret.clone()));
    assert!(short_cfg.proxy_secret.is_none());
    let short_sig = spki_to_hex(&crate::tls::hmac_sha256(&short_secret, &payload));
    let mut headers_short = HeaderMap::new();
    headers_short.insert(
        header::AUTHORIZATION,
        format!("Bearer {dev_token}").parse().unwrap(),
    );
    headers_short.insert(HeaderName::from_static("x-client-cert-spki"), spki_hex.parse().unwrap());
    headers_short.insert(HeaderName::from_static("x-client-cert-serial"), "serial01".parse().unwrap());
    headers_short.insert(HeaderName::from_static("x-client-cert-not-after"), not_after.to_string().parse().unwrap());
    headers_short.insert(HeaderName::from_static("x-naru-proxy-sig"), short_sig.parse().unwrap());
    assert!(
        handle_proxy_attestation(
            &short_cfg,
            &mut headers_short,
            Some(std::net::SocketAddr::new(proxy_ip, 45000)),
            100,
        )
        .is_none(),
        "Short (< 32-byte) proxy secret must fail closed"
    );

    clean_up(fixture);
}

#[test]
fn test_revocation_registry_restored_on_server_restart() {
    let dir = test_data_dir();
    let dev_spki = [99u8; 32];

    {
        let mut store = Store::open(&dir, Some(&secret(69))).unwrap();
        store
            .update(|s| {
                s.create_account("acc_rst", SecretHash::parse(&secret(70)).unwrap())?;
                account_mut(s, "acc_rst").register_device(
                    "dev_rst",
                    SecretHash::parse(&secret(71)).unwrap(),
                    "rst".into(),
                    Some(dev_spki),
                )?;
                account_mut(s, "acc_rst").revoke_device("dev_rst", 100)?;
                Reply::changed(200, json!({}), true)
            })
            .unwrap();
    }

    // A fresh registry (simulating restart) starts empty
    let registry = crate::tls::PeerRevocationRegistry::new();
    assert!(!registry.is_device_revoked("acc_rst", "dev_rst"));
    assert!(!registry.is_spki_revoked(&dev_spki));

    // Reopen store: State::populate_revocation_registry restores revoked devices & SPKIs into registry!
    let store_reopened = Store::open(&dir, None).unwrap();
    store_reopened
        .state()
        .populate_revocation_registry(&registry);

    assert!(registry.is_device_revoked("acc_rst", "dev_rst"));
    assert!(registry.is_spki_revoked(&dev_spki));

    let _ = fs::remove_dir_all(dir);
}
