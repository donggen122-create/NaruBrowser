use std::{fs, io, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};

use super::*;
use crate::{
    serve,
    state::vault_sync::{
        MAX_VAULT_ENVELOPE_RAW_CIPHERTEXT_BYTES, MAX_VAULT_ENVELOPE_WIRE_BYTES,
        MAX_VAULT_SYNC_BODY_BYTES, VAULT_SYNC_MAGIC,
    },
    store::{test_data_dir, Store},
    tls::{parse_spki_sha256_hex, spki_to_hex, VerifiedPeerCert},
};

struct VsFixture {
    store: Option<Store>,
    dir: PathBuf,
}

impl VsFixture {
    fn new() -> Self {
        let dir = test_data_dir();
        let store = Store::open(&dir, Some(&secret_b64(1))).unwrap();
        Self {
            store: Some(store),
            dir,
        }
    }

    fn store_mut(&mut self) -> &mut Store {
        self.store.as_mut().expect("fixture store present")
    }

    fn take_store(&mut self) -> Store {
        self.store.take().expect("fixture store present")
    }

    fn restart(&mut self) {
        drop(self.store.take());
        self.store = Some(Store::open(&self.dir, None).unwrap());
    }

    fn account(&mut self, id: &str, secret_byte: u8) {
        self.call(
            "POST",
            "/v1/accounts",
            &secret_b64(1),
            json!({"account_id": id, "admin_secret": secret_b64(secret_byte)}),
            201,
        );
    }

    fn register(&mut self, account: &str, admin: u8, id: &str, device_byte: u8) {
        self.call(
            "PUT",
            &format!("/v1/accounts/{account}/devices/{id}"),
            &secret_b64(admin),
            json!({"label": id, "device_secret": secret_b64(device_byte)}),
            201,
        );
    }

    fn call(&mut self, method: &str, path: &str, token: &str, body: Value, status: u16) -> Value {
        call_store(
            self.store_mut(),
            (method, path),
            token,
            None,
            body,
            1_000,
            status,
        )
    }
}

impl Drop for VsFixture {
    fn drop(&mut self) {
        drop(self.store.take());
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn secret_b64(byte: u8) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([byte; 32])
}

fn device_token(id: &str, byte: u8) -> String {
    format!("{id}.{}", secret_b64(byte))
}

fn call_store(
    store: &mut Store,
    (method, path): (&str, &str),
    token: &str,
    peer_cert: Option<&VerifiedPeerCert>,
    body: Value,
    now: u64,
    expected_status: u16,
) -> Value {
    let mut headers = HeaderMap::new();
    if !token.is_empty() {
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
    }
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
        peer_cert,
        &bytes,
        now,
    )
    .unwrap_or_else(Reply::failure);
    assert_eq!(
        reply.status, expected_status,
        "{method} {path}: {:?}",
        String::from_utf8_lossy(&reply.body)
    );
    if reply.body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&reply.body).unwrap()
    }
}

fn make_envelope(account_id: &str, object_id: &str, version: u64, raw_cipher_len: usize) -> Value {
    let cipher = vec![0xA5u8; raw_cipher_len];
    json!({
        "magic_b64": STANDARD.encode(VAULT_SYNC_MAGIC),
        "account_id": account_id,
        "object_id": object_id,
        "version": version,
        "salt_b64": STANDARD.encode([0x11u8; 32]),
        "nonce_b64": STANDARD.encode([0x22u8; 12]),
        "ciphertext_b64": STANDARD.encode(cipher),
    })
}

async fn async_write_all(stream: &TcpStream, mut buf: &[u8]) {
    while !buf.is_empty() {
        stream.writable().await.unwrap();
        match stream.try_write(buf) {
            Ok(0) => panic!("write zero"),
            Ok(n) => buf = &buf[n..],
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(ref e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::BrokenPipe
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                ) =>
            {
                break;
            }
            Err(e) => panic!("write failed: {e}"),
        }
    }
}

async fn read_http_response(stream: &TcpStream) -> (u16, Value) {
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        timeout(Duration::from_secs(5), stream.readable())
            .await
            .expect("timed out waiting for server response")
            .unwrap();
        let n = match stream.try_read(&mut buf) {
            Ok(n) => n,
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(ref e)
                if !raw.is_empty()
                    && matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                    ) =>
            {
                break;
            }
            Err(e) => panic!("read failed: {e}"),
        };
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers_str = std::str::from_utf8(&raw[..pos]).unwrap();
            let content_len = headers_str
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    if k.eq_ignore_ascii_case("content-length") {
                        v.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            if raw.len() >= pos + 4 + content_len {
                break;
            }
        }
    }
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("missing HTTP headers");
    let header_str = std::str::from_utf8(&raw[..header_end]).unwrap();
    let status: u16 = header_str
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let body_slice = &raw[header_end + 4..];
    let body_json = if body_slice.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(body_slice).unwrap()
    };
    (status, body_json)
}

async fn send_raw_request(addr: SocketAddr, req_bytes: &[u8]) -> (u16, Value) {
    let stream = TcpStream::connect(addr).await.unwrap();
    async_write_all(&stream, req_bytes).await;
    read_http_response(&stream).await
}

async fn start_test_server(
    store: Store,
) -> (
    SocketAddr,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Arc::new(App::new(store, addr, None));
    let (tx, rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        let _ = serve(listener, app, Some(rx)).await;
    });
    (addr, tx, handle)
}

#[test]
fn vault_sync_cas_rollback_cross_tenant_quotas_delete_and_restart_recovery() {
    let mut fixture = VsFixture::new();
    fixture.account("acct_a", 2);
    fixture.account("acct_b", 3);
    fixture.register("acct_a", 2, "desk_a", 4);
    fixture.register("acct_a", 2, "phone_a", 5);
    fixture.register("acct_b", 3, "desk_b", 6);

    let dev_a1 = device_token("desk_a", 4);
    let dev_a2 = device_token("phone_a", 5);
    let dev_b = device_token("desk_b", 6);
    let admin_a = secret_b64(2);

    // 1. Missing envelope -> 404
    fixture.call(
        "GET",
        "/v1/vault-sync/envelopes/vault-primary",
        &dev_a1,
        Value::Null,
        404,
    );

    // 2. Admin token forbidden (403 device_required)
    let admin_resp = fixture.call(
        "GET",
        "/v1/vault-sync/envelopes/vault-primary",
        &admin_a,
        Value::Null,
        403,
    );
    assert_eq!(admin_resp["error"], "device_required");

    // 3. PUT create v1 succeeds with 201 and does not pollute JSON State snapshot
    let env1 = make_envelope("acct_a", "vault-primary", 1, 256);
    let put1 = fixture.call(
        "PUT",
        "/v1/vault-sync/envelopes/vault-primary",
        &dev_a1,
        json!({"expected_version": 0, "envelope": env1}),
        201,
    );
    assert_eq!(put1["object_id"], "vault-primary");
    assert_eq!(put1["version"], 1);
    assert_eq!(put1["updated_by_device"], "desk_a");
    let state_json = serde_json::to_string(fixture.store_mut().state()).unwrap();
    assert!(!state_json.contains("vault-primary"));
    assert!(!state_json.contains("NARUVSYNC"));

    // 4. GET from second device on same account returns v1
    let got1 = fixture.call(
        "GET",
        "/v1/vault-sync/envelopes/vault-primary",
        &dev_a2,
        Value::Null,
        200,
    );
    assert_eq!(got1, put1);

    // 5. Cross-account isolation: acct_b cannot read acct_a's envelope or write with acct_a id
    fixture.call(
        "GET",
        "/v1/vault-sync/envelopes/vault-primary",
        &dev_b,
        Value::Null,
        404,
    );
    let cross_put = fixture.call(
        "PUT",
        "/v1/vault-sync/envelopes/vault-primary",
        &dev_b,
        json!({"expected_version": 0, "envelope": make_envelope("acct_a", "vault-primary", 1, 64)}),
        403,
    );
    assert_eq!(cross_put["error"], "account_mismatch");

    // 6. object_id mismatch -> 400
    let obj_mismatch = fixture.call(
        "PUT",
        "/v1/vault-sync/envelopes/vault-primary",
        &dev_a1,
        json!({"expected_version": 1, "envelope": make_envelope("acct_a", "other-obj", 2, 64)}),
        400,
    );
    assert_eq!(obj_mismatch["error"], "object_id_mismatch");

    // 7. Strict CAS conflict (409 + current_version) and rollback block (400 invalid_version)
    let cas_conflict = fixture.call(
        "PUT",
        "/v1/vault-sync/envelopes/vault-primary",
        &dev_a2,
        json!({"expected_version": 0, "envelope": make_envelope("acct_a", "vault-primary", 1, 64)}),
        409,
    );
    assert_eq!(
        cas_conflict,
        json!({"error": "version_conflict", "current_version": 1})
    );
    let rollback = fixture.call(
        "PUT",
        "/v1/vault-sync/envelopes/vault-primary",
        &dev_a2,
        json!({"expected_version": 1, "envelope": make_envelope("acct_a", "vault-primary", 1, 64)}),
        400,
    );
    assert_eq!(rollback["error"], "invalid_version");
    let skipped_ver = fixture.call(
        "PUT",
        "/v1/vault-sync/envelopes/vault-primary",
        &dev_a2,
        json!({"expected_version": 1, "envelope": make_envelope("acct_a", "vault-primary", 3, 64)}),
        400,
    );
    assert_eq!(skipped_ver["error"], "invalid_version");

    // 8. Update v1 -> v2 succeeds with 200
    let put2 = fixture.call(
        "PUT",
        "/v1/vault-sync/envelopes/vault-primary",
        &dev_a2,
        json!({"expected_version": 1, "envelope": make_envelope("acct_a", "vault-primary", 2, 512)}),
        200,
    );
    assert_eq!(put2["version"], 2);
    assert_eq!(put2["updated_by_device"], "phone_a");

    // 9. Opaque validation rejects bad magic, salt, nonce, short ciphertext, unknown fields
    for bad_env in [
        json!({
            "magic_b64": STANDARD.encode(b"WRONGMAGIC"),
            "account_id": "acct_a", "object_id": "vault-primary", "version": 3,
            "salt_b64": STANDARD.encode([1u8; 32]), "nonce_b64": STANDARD.encode([2u8; 12]),
            "ciphertext_b64": STANDARD.encode([3u8; 32]),
        }),
        json!({
            "magic_b64": STANDARD.encode(VAULT_SYNC_MAGIC),
            "account_id": "acct_a", "object_id": "vault-primary", "version": 3,
            "salt_b64": STANDARD.encode([1u8; 31]), "nonce_b64": STANDARD.encode([2u8; 12]),
            "ciphertext_b64": STANDARD.encode([3u8; 32]),
        }),
        json!({
            "magic_b64": STANDARD.encode(VAULT_SYNC_MAGIC),
            "account_id": "acct_a", "object_id": "vault-primary", "version": 3,
            "salt_b64": STANDARD.encode([1u8; 32]), "nonce_b64": STANDARD.encode([2u8; 11]),
            "ciphertext_b64": STANDARD.encode([3u8; 32]),
        }),
        json!({
            "magic_b64": STANDARD.encode(VAULT_SYNC_MAGIC),
            "account_id": "acct_a", "object_id": "vault-primary", "version": 3,
            "salt_b64": STANDARD.encode([1u8; 32]), "nonce_b64": STANDARD.encode([2u8; 12]),
            "ciphertext_b64": STANDARD.encode([3u8; 15]),
        }),
    ] {
        let res = fixture.call(
            "PUT",
            "/v1/vault-sync/envelopes/vault-primary",
            &dev_a2,
            json!({"expected_version": 2, "envelope": bad_env}),
            400,
        );
        assert_eq!(res["error"], "invalid_envelope");
    }

    // 10. Account slot cap (<= 2 slots -> 3rd fails with 507)
    fixture.call(
        "PUT",
        "/v1/vault-sync/envelopes/vault-secondary",
        &dev_a1,
        json!({"expected_version": 0, "envelope": make_envelope("acct_a", "vault-secondary", 1, 128)}),
        201,
    );
    let third = fixture.call(
        "PUT",
        "/v1/vault-sync/envelopes/vault-third",
        &dev_a1,
        json!({"expected_version": 0, "envelope": make_envelope("acct_a", "vault-third", 1, 128)}),
        507,
    );
    assert_eq!(third["error"], "vault_sync_capacity");

    // 11. Restart persistence via SQLite `vs:` rows (`Database::load()`)
    fixture.restart();

    let reloaded = fixture.call(
        "GET",
        "/v1/vault-sync/envelopes/vault-primary",
        &dev_a1,
        Value::Null,
        200,
    );
    assert_eq!(reloaded, put2);

    // 12. DELETE CAS checks and slot reclamation across restart
    let del_zero = fixture.call(
        "DELETE",
        "/v1/vault-sync/envelopes/vault-secondary",
        &dev_a1,
        json!({"expected_version": 0}),
        400,
    );
    assert_eq!(del_zero["error"], "invalid_version");

    let del_conflict = fixture.call(
        "DELETE",
        "/v1/vault-sync/envelopes/vault-secondary",
        &dev_a1,
        json!({"expected_version": 99}),
        409,
    );
    assert_eq!(
        del_conflict,
        json!({"error": "version_conflict", "current_version": 1})
    );

    let del_ok = fixture.call(
        "DELETE",
        "/v1/vault-sync/envelopes/vault-secondary",
        &dev_a1,
        json!({"expected_version": 1}),
        200,
    );
    assert_eq!(
        del_ok,
        json!({"object_id": "vault-secondary", "deleted": true, "deleted_version": 1})
    );
    fixture.call(
        "GET",
        "/v1/vault-sync/envelopes/vault-secondary",
        &dev_a1,
        Value::Null,
        404,
    );
    let del_again = fixture.call(
        "DELETE",
        "/v1/vault-sync/envelopes/vault-secondary",
        &dev_a1,
        json!({"expected_version": 1}),
        409,
    );
    assert_eq!(
        del_again,
        json!({"error": "version_conflict", "current_version": 0})
    );

    // Reopen after delete: deleted slot remains gone and 2nd slot can now hold vault-third
    fixture.restart();

    fixture.call(
        "GET",
        "/v1/vault-sync/envelopes/vault-secondary",
        &dev_a1,
        Value::Null,
        404,
    );
    fixture.call(
        "PUT",
        "/v1/vault-sync/envelopes/vault-third",
        &dev_a1,
        json!({"expected_version": 0, "envelope": make_envelope("acct_a", "vault-third", 1, 64)}),
        201,
    );
}

#[test]
fn vault_sync_spki_pinning_checks_apply_consistently() {
    let mut fixture = VsFixture::new();
    fixture.account("acct_tls", 10);
    let spki = [0x44u8; 32];
    let spki_hex = spki_to_hex(&spki);
    fixture.call(
        "PUT",
        "/v1/accounts/acct_tls/devices/pdev",
        &secret_b64(10),
        json!({
            "label": "pinned",
            "device_secret": secret_b64(11),
            "cert_spki_sha256": spki_hex,
        }),
        201,
    );
    let token = device_token("pdev", 11);
    let valid_cert = VerifiedPeerCert::new(
        parse_spki_sha256_hex(&spki_hex).unwrap(),
        "01".to_owned(),
        2_000,
    );
    let wrong_cert = VerifiedPeerCert::new([0x55u8; 32], "02".to_owned(), 2_000);
    let expired_cert = VerifiedPeerCert::new(spki, "03".to_owned(), 500);

    // Without cert, wrong cert, or expired cert -> 401
    for cert in [None, Some(&wrong_cert), Some(&expired_cert)] {
        call_store(
            fixture.store_mut(),
            ("PUT", "/v1/vault-sync/envelopes/vault-primary"),
            &token,
            cert,
            json!({"expected_version": 0, "envelope": make_envelope("acct_tls", "vault-primary", 1, 64)}),
            1_000,
            401,
        );
    }

    // Valid pinned cert -> 201
    call_store(
        fixture.store_mut(),
        ("PUT", "/v1/vault-sync/envelopes/vault-primary"),
        &token,
        Some(&valid_cert),
        json!({"expected_version": 0, "envelope": make_envelope("acct_tls", "vault-primary", 1, 64)}),
        1_000,
        201,
    );
}

#[tokio::test]
async fn pre_auth_dos_protection_and_1_5_mib_success_and_64_kib_other_routes() {
    let mut fixture = VsFixture::new();
    fixture.account("home", 20);
    fixture.register("home", 20, "desk", 21);
    let dev = device_token("desk", 21);
    let admin = secret_b64(20);

    let dir = fixture.dir.clone();
    let store = fixture.take_store();
    let (addr, shutdown_tx, server_handle) = start_test_server(store).await;

    // 1. Pre-Auth 0-byte body rejections: headers declare 2.1 MB Content-Length, ZERO body bytes sent!
    let preauth_cases = vec![
        (
            format!(
                "PUT /v1/vault-sync/envelopes/vault-primary HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: 2100000\r\nConnection: close\r\n\r\n"
            ),
            401,
            "unauthorized",
        ),
        (
            format!(
                "PUT /v1/vault-sync/envelopes/vault-primary HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer desk.{}\r\nContent-Type: application/json\r\nContent-Length: 2100000\r\nConnection: close\r\n\r\n",
                secret_b64(99)
            ),
            401,
            "unauthorized",
        ),
        (
            format!(
                "PUT /v1/vault-sync/envelopes/vault-primary HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {admin}\r\nContent-Type: application/json\r\nContent-Length: 2100000\r\nConnection: close\r\n\r\n"
            ),
            403,
            "device_required",
        ),
        (
            format!(
                "PUT /v1/vault-sync/envelopes/vault-primary HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {dev}\r\nContent-Type: text/plain\r\nContent-Length: 2100000\r\nConnection: close\r\n\r\n"
            ),
            415,
            "json_required",
        ),
        (
            format!(
                "PUT /v1/vault-sync/envelopes/vault-primary HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {dev}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MAX_VAULT_SYNC_BODY_BYTES + 1
            ),
            413,
            "body_too_large",
        ),
    ];

    for (raw_headers, expected_status, expected_err) in preauth_cases {
        let stream = TcpStream::connect(addr).await.unwrap();
        async_write_all(&stream, raw_headers.as_bytes()).await;
        // Deliberately send ZERO body bytes; server must reject in header phase without waiting!
        let (status, body) = read_http_response(&stream).await;
        assert_eq!(status, expected_status, "preauth {expected_err}");
        assert_eq!(body["error"], expected_err);
    }

    // 2. Percent-encoded path and trailing slash must NOT receive the 2 MiB body limit
    let oversized_64k = "x".repeat(64 * 1024 + 1);
    for bad_path in [
        "/v1/vault-sync/envelopes/vault%2dprimary",
        "/v1/vault-sync/envelopes/vault-primary/",
        "/v1/accounts/home/objects/other",
    ] {
        let req = format!(
            "PUT {bad_path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {dev}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{oversized_64k}",
            oversized_64k.len()
        );
        let (status, body) = send_raw_request(addr, req.as_bytes()).await;
        assert_eq!(status, 413, "route {bad_path} must keep 64 KiB cap");
        assert_eq!(body["error"], "body_too_large");
    }

    // 3. 1.5 MiB (~1_500_000 raw ciphertext / ~2,000,250 wire bytes <= 2 MiB) succeeds with 201!
    let large_body = serde_json::to_vec(&json!({
        "expected_version": 0,
        "envelope": make_envelope("home", "vault-primary", 1, MAX_VAULT_ENVELOPE_RAW_CIPHERTEXT_BYTES),
    }))
    .unwrap();
    assert!(large_body.len() > 1_500_000 && large_body.len() <= MAX_VAULT_SYNC_BODY_BYTES);
    let mut put_large_req = format!(
        "PUT /v1/vault-sync/envelopes/vault-primary HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {dev}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        large_body.len()
    )
    .into_bytes();
    put_large_req.extend_from_slice(&large_body);
    let (status, put_resp) = send_raw_request(addr, &put_large_req).await;
    assert_eq!(status, 201, "1.5 MiB raw ciphertext envelope must succeed");
    assert_eq!(put_resp["version"], 1);

    // 4. Wire envelope > 2 MiB inside body <= 2 MiB + 4096 B -> 413 envelope_too_large
    let over_wire_env = make_envelope("home", "vault-primary", 2, 1_573_000);
    let over_wire_req_body = serde_json::to_vec(&json!({
        "expected_version": 1,
        "envelope": over_wire_env,
    }))
    .unwrap();
    assert!(over_wire_req_body.len() > MAX_VAULT_ENVELOPE_WIRE_BYTES);
    if over_wire_req_body.len() <= MAX_VAULT_SYNC_BODY_BYTES {
        let mut req = format!(
            "PUT /v1/vault-sync/envelopes/vault-primary HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {dev}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            over_wire_req_body.len()
        )
        .into_bytes();
        req.extend_from_slice(&over_wire_req_body);
        let (status, err_resp) = send_raw_request(addr, &req).await;
        assert_eq!(status, 413);
        assert_eq!(err_resp["error"], "envelope_too_large");
    }

    // 5. GET retrieves the 1.5 MiB envelope intact
    let get_req = format!(
        "GET /v1/vault-sync/envelopes/vault-primary HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {dev}\r\nConnection: close\r\n\r\n"
    );
    let (get_status, get_resp) = send_raw_request(addr, get_req.as_bytes()).await;
    assert_eq!(get_status, 200);
    assert_eq!(get_resp, put_resp);

    // 6. Chunked body exceeding MAX_VAULT_SYNC_BODY_BYTES without Content-Length -> 413 body_too_large
    let chunk = "A".repeat(256 * 1024);
    let mut chunked_req = format!(
        "PUT /v1/vault-sync/envelopes/vault-primary HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {dev}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    for _ in 0..9 {
        chunked_req.extend_from_slice(format!("{:x}\r\n{}\r\n", chunk.len(), chunk).as_bytes());
    }
    chunked_req.extend_from_slice(b"0\r\n\r\n");
    let (chunked_status, chunked_err) = send_raw_request(addr, &chunked_req).await;
    assert_eq!(chunked_status, 413);
    assert_eq!(chunked_err["error"], "body_too_large");

    let _ = shutdown_tx.send(());
    let _ = server_handle.await;

    // Reopen persisted SQLite store and verify the 1.5 MiB envelope survived shutdown!
    let reopened = Store::open(&dir, None).unwrap();
    let rec = reopened.state().accounts["home"]
        .vault_sync_envelope("vault-primary")
        .unwrap();
    assert_eq!(rec.version, 1);
    assert_eq!(
        STANDARD
            .decode(&rec.envelope.ciphertext_b64)
            .unwrap()
            .len(),
        MAX_VAULT_ENVELOPE_RAW_CIPHERTEXT_BYTES
    );
}

#[test]
fn vault_sync_rejects_raw_ciphertext_over_1_5_mib_even_below_2_mib_wire_cap() {
    let mut fixture = VsFixture::new();
    fixture.account("home", 25);
    fixture.register("home", 25, "desk", 26);
    let dev = device_token("desk", 26);

    // 1_500_001 raw bytes base64-encodes to ~2_000_004 wire bytes (< 2 MiB MAX_VAULT_ENVELOPE_WIRE_BYTES),
    // so only the raw ciphertext limit rejects it with 413 envelope_too_large.
    let err = call_store(
        fixture.store_mut(),
        ("PUT", "/v1/vault-sync/envelopes/vault-primary"),
        &dev,
        None,
        json!({
            "expected_version": 0,
            "envelope": make_envelope("home", "vault-primary", 1, MAX_VAULT_ENVELOPE_RAW_CIPHERTEXT_BYTES + 1),
        }),
        1_000,
        413,
    );
    assert_eq!(err["error"], "envelope_too_large");
}

#[test]
fn vault_sync_delete_and_recreate_enforces_monotonic_version_floor() {
    let mut fixture = VsFixture::new();
    fixture.account("home", 25);
    fixture.register("home", 25, "desk", 26);
    let dev = device_token("desk", 26);

    call_store(
        fixture.store_mut(),
        ("PUT", "/v1/vault-sync/envelopes/vault-primary"),
        &dev,
        None,
        json!({ "expected_version": 0, "envelope": make_envelope("home", "vault-primary", 1, 128) }),
        1_000,
        201,
    );
    call_store(
        fixture.store_mut(),
        ("PUT", "/v1/vault-sync/envelopes/vault-primary"),
        &dev,
        None,
        json!({ "expected_version": 1, "envelope": make_envelope("home", "vault-primary", 2, 128) }),
        1_010,
        200,
    );
    call_store(
        fixture.store_mut(),
        ("DELETE", "/v1/vault-sync/envelopes/vault-primary"),
        &dev,
        None,
        json!({ "expected_version": 2 }),
        1_020,
        200,
    );

    let downgraded = call_store(
        fixture.store_mut(),
        ("PUT", "/v1/vault-sync/envelopes/vault-primary"),
        &dev,
        None,
        json!({ "expected_version": 0, "envelope": make_envelope("home", "vault-primary", 1, 128) }),
        1_030,
        400,
    );
    assert_eq!(downgraded["error"], "invalid_version");

    let recreated = call_store(
        fixture.store_mut(),
        ("PUT", "/v1/vault-sync/envelopes/vault-primary"),
        &dev,
        None,
        json!({ "expected_version": 0, "envelope": make_envelope("home", "vault-primary", 3, 128) }),
        1_040,
        201,
    );
    assert_eq!(recreated["version"], 3);
}
