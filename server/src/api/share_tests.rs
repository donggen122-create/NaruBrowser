use super::*;

// Injective, and always contains hex letters so the uppercase variant differs.
fn link(byte: u8) -> String {
    format!("{:02x}", byte.wrapping_add(0xa0)).repeat(32)
}

fn body(id: &str, link_byte: u8, ttl: u64) -> Value {
    json!({
        "share_secret": link(link_byte),
        "id": id,
        "ttl_seconds": ttl,
        "title": "Trip plan",
        "messages": [
            {"role": "user", "text": "Where should we go? <b>x</b>"},
            {"role": "assistant", "text": "Somewhere warm."}
        ]
    })
}

fn public(account: &str, id: &str, generation: u64) -> String {
    format!("/v1/public/shares/{account}/{id}/{generation}")
}

fn call(store: &mut Store, method: &str, path: &str, token: &str, body: Value, now: u64, status: u16) -> Value {
    request(store, method, path, token, body, now, status)
}

#[test]
fn share_snapshot_expiry_revocation_and_restart() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.register("home", 2, "desk", 3);
    let saved = saved_text(&fixture.dir);
    assert!(!saved.contains("shares"), "legacy shape is unchanged");

    let desk = device("desk", 3);
    let create = |store: &mut Store, now, status| {
        call(store, "POST", "/v1/accounts/home/shares", &desk, body("s1", 7, 100), now, status)
    };
    let created = create(&mut fixture.store, 1000, 201);
    assert_eq!(created["status"], "active");
    assert_eq!(created["expires_at"], 1100);
    assert_eq!(created["message_count"], 2);
    let text = created.to_string();
    assert!(!text.contains(&link(7)) && !text.contains("warm") && created.get("messages").is_none());

    assert_eq!(created["generation"], 1);
    let read = |store: &mut Store, token: &str, now, status| {
        call(store, "GET", &public("home", "s1", 1), token, Value::Null, now, status)
    };
    let shared = read(&mut fixture.store, &link(7), 1050, 200);
    assert_eq!(shared["messages"][1]["text"], "Somewhere warm.");
    assert_eq!(shared["title"], "Trip plan");
    // Identical retry is a no-op.
    assert_eq!(create(&mut fixture.store, 1060, 200)["created_at"], 1000);

    let saved = saved_text(&fixture.dir);
    assert!(!saved.contains(&link(7)));

    // Restart keeps the share; the exact boundary is expired.
    drop(fixture.store);
    let mut store = Store::open(&fixture.dir, None).unwrap();
    read(&mut store, &link(7), 1099, 200);
    let gone = read(&mut store, &link(7), 1100, 404);
    // Every rejection looks the same.
    assert_eq!(read(&mut store, &link(8), 1050, 404), gone);
    assert_eq!(read(&mut store, &secret(3), 1050, 404), gone);
    assert_eq!(read(&mut store, &link(7).to_uppercase(), 1050, 404), gone);
    let other = call(&mut store, "GET", &public("work", "s1", 1), &link(7), Value::Null, 1050, 404);
    assert_eq!(other, gone);
    call(&mut store, "GET", &public("home", "s2", 1), &link(7), Value::Null, 1050, 404);
    call(&mut store, "GET", &public("home", "s1", 2), &link(7), Value::Null, 1050, 404);

    // Revocation: reader fails, retry does not resurrect, text is dropped from storage.
    let revoked = call(&mut store, "DELETE", "/v1/accounts/home/shares/s1", &desk, Value::Null, 1070, 200);
    assert_eq!(revoked["status"], "revoked");
    call(&mut store, "DELETE", "/v1/accounts/home/shares/s1", &desk, Value::Null, 1080, 200);
    read(&mut store, &link(7), 1071, 404);
    let retry = create(&mut store, 1072, 200);
    assert_eq!(retry["status"], "revoked");
    read(&mut store, &link(7), 1073, 404);
    drop(store);
    let saved = saved_text(&fixture.dir);
    assert!(!saved.contains("Somewhere warm"));
    let mut store = Store::open(&fixture.dir, None).unwrap();
    read(&mut store, &link(7), 1074, 404);
    let listed = call(&mut store, "GET", "/v1/accounts/home/shares", &secret(2), Value::Null, 1074, 200);
    assert_eq!(listed["shares"][0]["status"], "revoked");
}

#[test]
fn replayed_link_stays_dead_after_retention_and_generation_is_required() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    let (admin, shares) = (secret(2), "/v1/accounts/home/shares");
    let make = |store: &mut Store, now, status| {
        call(store, "POST", shares, &admin, body("s1", 7, 100), now, status)
    };
    assert_eq!(make(&mut fixture.store, 1000, 201)["generation"], 1);
    // A retry while the record is retained keeps its generation.
    assert_eq!(make(&mut fixture.store, 1010, 200)["generation"], 1);

    // After expiry plus retention the record is gone; the same id and secret is a new share.
    let later = 1000 + 100 + 8 * 24 * 3600;
    let again = make(&mut fixture.store, later, 201);
    assert_eq!(again["generation"], 2);
    let get = |store: &mut Store, path: &str, status| {
        call(store, "GET", path, &link(7), Value::Null, later + 1, status)
    };
    get(&mut fixture.store, &public("home", "s1", 1), 404);
    assert_eq!(get(&mut fixture.store, &public("home", "s1", 2), 200)["generation"], 2);
    // No generation-less or non-canonical form is accepted.
    get(&mut fixture.store, "/v1/public/shares/home/s1", 404);
    get(&mut fixture.store, "/v1/public/shares/home/s1/02", 404);
    get(&mut fixture.store, "/v1/public/shares/home/s1/2/x", 404);

    // The counter is persisted, so it keeps rising across restarts and for other ids.
    drop(fixture.store);
    let mut store = Store::open(&fixture.dir, None).unwrap();
    assert_eq!(get(&mut store, &public("home", "s1", 2), 200)["title"], "Trip plan");
    let next = call(&mut store, "POST", shares, &secret(2), body("s2", 8, 100), later + 2, 201);
    assert_eq!(next["generation"], 3);
}

#[test]
fn browser_read_is_limited_to_reader_files_and_public_read() {
    let hosts = ["localhost:48730".to_owned()];
    let check = |method: &Method, path: &str, extra: &[(&'static str, &'static str)]| {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("localhost:48730"));
        for (name, value) in extra {
            headers.insert(HeaderName::from_static(name), HeaderValue::from_static(value));
        }
        check_boundary(&hosts, method, &path.parse().unwrap(), &headers).map_err(|f| f.status)
    };
    let get = Method::GET;
    let (same, cross, none) = (
        ("sec-fetch-site", "same-origin"),
        ("sec-fetch-site", "cross-site"),
        ("sec-fetch-site", "none"),
    );
    // Reader files: ordinary navigation and subresource loads from any site, never with Origin.
    for path in ["/share", "/share/reader.css", "/share/reader.js"] {
        for site in [same, cross, none] {
            assert_eq!(check(&get, path, &[site]), Ok(()), "{path}");
        }
        assert_eq!(check(&get, path, &[("origin", "https://example.invalid")]), Err(403));
        assert_eq!(check(&Method::OPTIONS, path, &[]), Err(403));
        assert_eq!(check(&Method::POST, path, &[same]), Err(403));
    }
    assert_eq!(check(&get, "/share/other", &[same]), Err(403));

    // The public read: only the reader's own same-origin fetch (or a non-browser client).
    let read = public("home", "s1", 1);
    assert_eq!(check(&get, &read, &[]), Ok(()));
    assert_eq!(check(&get, &read, &[same, ("sec-fetch-dest", "empty")]), Ok(()));
    for site in [cross, none, ("sec-fetch-site", "same-site")] {
        assert_eq!(check(&get, &read, &[site]), Err(403));
    }
    assert_eq!(check(&get, &read, &[same, ("sec-fetch-dest", "document")]), Err(403));
    assert_eq!(check(&get, &read, &[same, ("origin", "https://example.invalid")]), Err(403));
    assert_eq!(check(&Method::OPTIONS, &read, &[same]), Err(403));
    assert_eq!(
        check(&get, &read, &[("access-control-request-method", "GET")]),
        Err(403)
    );

    // Administrative and every other route keep the blanket browser rejection.
    for path in [
        "/healthz",
        "/v1/accounts/home/shares",
        "/v1/accounts/home/devices",
        "/v1/public/shares/home/s1",
        "/v1/public/shares/home/s1/1/x",
    ] {
        assert_eq!(check(&get, path, &[]), Ok(()), "{path}");
        assert_eq!(check(&get, path, &[same]), Err(403), "{path}");
        assert_eq!(check(&get, path, &[("origin", "http://localhost:48730")]), Err(403));
    }
    assert_eq!(check(&Method::DELETE, &read, &[same]), Err(403));
    assert_eq!(check(&Method::POST, "/v1/accounts/home/shares", &[same]), Err(403));

    // Host validation is unchanged, including for the reader.
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static("untrusted.example"));
    let uri: Uri = "/share".parse().unwrap();
    assert_eq!(check_boundary(&hosts, &get, &uri, &headers).unwrap_err().status, 400);
}

#[test]
fn reader_replies_are_private_hardened_and_self_contained() {
    for path in ["/share", "/share/reader.css", "/share/reader.js"] {
        let (content, kind) = asset(path).unwrap();
        let response = Reply::asset(content, kind).into_http();
        let header = |name: &str| response.headers().get(name).map(|v| v.to_str().unwrap().to_owned());
        assert_eq!(response.status(), 200);
        assert_eq!(header("cache-control").as_deref(), Some("private, no-store"));
        assert_eq!(header("x-content-type-options").as_deref(), Some("nosniff"));
        assert_eq!(header("referrer-policy").as_deref(), Some("no-referrer"));
        assert_eq!(header("x-robots-tag").as_deref(), Some("noindex, nofollow"));
        assert_eq!(header("content-type").as_deref(), Some(kind));
        assert_eq!(header("access-control-allow-origin"), None);
        let html = path == "/share";
        assert_eq!(header("x-frame-options").as_deref(), html.then_some("DENY"));
        let csp = header("content-security-policy");
        assert_eq!(csp.is_some(), html);
        if let Some(csp) = csp {
            for part in ["default-src 'none'", "script-src 'self'", "frame-ancestors 'none'", "form-action 'none'"] {
                assert!(csp.contains(part), "{part}");
            }
            assert!(!csp.contains("unsafe"));
        }
    }
    // Static guards: no external assets, inline code, stores, clipboard or HTML sinks.
    let (html, _) = asset("/share").unwrap();
    let (script, _) = asset("/share/reader.js").unwrap();
    let (css, _) = asset("/share/reader.css").unwrap();
    assert!(!html.contains("http:") && !html.contains("https:") && !html.contains("<style"));
    assert!(!html.contains("onclick") && !html.contains("<input") && !html.contains("<form"));
    assert!(!css.contains("url(") && !css.contains("@import"));
    for banned in ["innerHTML", "insertAdjacentHTML", "document.write", "localStorage", "sessionStorage", "clipboard", "eval(", "console."] {
        assert!(!script.contains(banned), "{banned}");
    }
    assert!(script.contains("credentials: \"omit\"") && script.contains("redirect: \"error\""));
}

#[test]
fn share_scope_validation_conflicts_and_capacity() {
    let mut fixture = Fixture::new();
    fixture.account("home", 2);
    fixture.account("work", 3);
    fixture.register("home", 2, "desk", 4);
    fixture.register("home", 2, "laptop", 5);
    let (admin, desk, laptop) = (secret(2), device("desk", 4), device("laptop", 5));
    let shares = "/v1/accounts/home/shares";

    fixture.call("POST", shares, &desk, body("mine", 7, 600), 201);
    fixture.call("POST", shares, &admin, body("admins", 8, 600), 201);
    // Conflicts: other device, different content, different secret; none reassign.
    fixture.call("POST", shares, &laptop, body("mine", 7, 600), 409);
    fixture.call("POST", shares, &desk, body("mine", 7, 601), 409);
    fixture.call("POST", shares, &desk, body("mine", 9, 600), 409);
    fixture.call("GET", &public("home", "mine", 1), &link(9), Value::Null, 404);
    fixture.call("GET", &public("home", "mine", 1), &link(7), Value::Null, 200);

    // Device scope: sees and revokes only its own; admin sees the whole account; other account none.
    let own = fixture.call("GET", shares, &desk, Value::Null, 200);
    assert_eq!(own["shares"].as_array().unwrap().len(), 1);
    assert_eq!(fixture.call("GET", shares, &laptop, Value::Null, 200)["shares"], json!([]));
    fixture.call("DELETE", &format!("{shares}/mine"), &laptop, Value::Null, 404);
    fixture.call("DELETE", &format!("{shares}/admins"), &desk, Value::Null, 404);
    assert_eq!(fixture.call("GET", shares, &admin, Value::Null, 200)["shares"].as_array().unwrap().len(), 2);
    fixture.call("GET", shares, &secret(3), Value::Null, 401);
    fixture.call("DELETE", &format!("{shares}/admins"), &secret(3), Value::Null, 401);
    fixture.call("DELETE", &format!("{shares}/admins"), &admin, Value::Null, 200);
    fixture.call("DELETE", &format!("{shares}/nope"), &admin, Value::Null, 404);

    // Validation.
    for (mutate, status) in [
        (json!({"ttl_seconds": 59}), 400),
        (json!({"ttl_seconds": 2_592_001}), 400),
        (json!({"share_secret": secret(1)}), 400),
        (json!({"title": "  "}), 400),
        (json!({"messages": []}), 400),
        (json!({"messages": [{"role": "system", "text": "x"}]}), 400),
        (json!({"messages": [{"role": "tool", "text": "x"}]}), 400),
        (json!({"messages": [{"role": "user", "text": "x", "attachments": []}]}), 400),
        (json!({"messages": [{"role": "user", "text": "a\u{0}b"}]}), 400),
        (json!({"extra": 1}), 400),
        (json!({"messages": [{"role": "user", "text": "x".repeat(8 * 1024 + 1)}]}), 413),
        (json!({"messages": vec![json!({"role": "user", "text": "y".repeat(7000)}); 5]}), 413),
        (json!({"messages": vec![json!({"role": "user", "text": "y"}); 101]}), 413),
    ] {
        let mut request = body("bad", 6, 600);
        for (key, value) in mutate.as_object().unwrap() {
            request[key] = value.clone();
        }
        fixture.call("POST", shares, &admin, request, status);
    }
    fixture.call("GET", &public("home", "bad", 1), &link(6), Value::Null, 404);

    // Live capacity is 32; expired and revoked ones stop counting.
    for index in 0..30 {
        let id = format!("c{index}");
        fixture.call("POST", shares, &admin, body(&id, 20 + index as u8, 600), 201);
    }
    // "mine" is live (31 total); one more fits, then the cap.
    fixture.call("POST", shares, &admin, body("last", 60, 600), 201);
    let full = fixture.call("POST", shares, &admin, body("over", 61, 600), 507);
    assert_eq!(full["error"], "share_capacity");
    fixture.call("DELETE", &format!("{shares}/c0"), &admin, Value::Null, 200);
    fixture.call("POST", shares, &admin, body("over", 61, 600), 201);
    // Past expiry (created at 100, ttl 600) capacity frees without any explicit cleanup.
    let created = request(&mut fixture.store, "POST", shares, &admin, body("fresh", 62, 600), 700, 201);
    assert_eq!(created["created_at"], 700);
    // Past retention the old records are removed entirely.
    request(&mut fixture.store, "POST", shares, &admin, body("later", 63, 600), 700 + 8 * 24 * 3600, 201);
    let all = request(&mut fixture.store, "GET", shares, &admin, Value::Null, 700 + 8 * 24 * 3600, 200);
    assert_eq!(all["shares"].as_array().unwrap().len(), 1);
}
