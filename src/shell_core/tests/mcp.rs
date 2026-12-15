use super::*;

#[test]
fn a_command_answer_carries_its_fields_next_to_ok_and_revision() {
    let done = |queued, fields: Option<&str>| CommandDone {
        revision: 7,
        queued,
        fields: fields.map(str::to_owned),
    };
    assert_eq!(done(None, None).to_json(), r#"{"ok":true,"revision":7}"#);
    assert_eq!(
        done(Some(true), None).to_json(),
        r#"{"ok":true,"revision":7,"queued":true}"#
    );
    assert_eq!(
        done(Some(false), Some("{}")).to_json(),
        r#"{"ok":true,"revision":7,"queued":false}"#
    );
    // The fields of the command's own follow; none replaces `ok`,
    // `revision` or `queued`.
    let text = done(
        None,
        Some(
            r#"{"connection":{"status":"connecting","message":null,
            "authorization_url":"https://a.example/authorize?x=\"1\"&y=한글"},
            "tools":[{"name":"echo","title":null}],"credential_error":null,
            "ok":false,"revision":1,"queued":true}"#,
        ),
    )
    .to_json();
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({"ok": true, "revision": 7,
            "connection": {"status": "connecting", "message": null,
                "authorization_url": "https://a.example/authorize?x=\"1\"&y=한글"},
            "tools": [{"name": "echo", "title": null}], "credential_error": null})
    );
    for key in ["\"ok\"", "\"revision\"", "\"queued\""] {
        assert!(text.matches(key).count() <= 1, "{key}: {text}");
    }
    // What is no object adds nothing.
    for odd in ["[1]", "\"text\"", "not json", "", "null"] {
        assert_eq!(
            done(None, Some(odd)).to_json(),
            r#"{"ok":true,"revision":7}"#,
            "{odd}"
        );
    }
}

#[test]
fn mcp_commands_have_the_shape_the_settings_page_sends_and_the_state_holds_no_value() {
    const ENV_SECRET: &str = "zqx-env-value-1";
    const HEADER_SECRET: &str = "Bearer zqx-header-value";
    const CLIENT_SECRET: &str = "zqx-client-secret";
    let profile = TestProfile::new();
    let (handle, _) = mcp_shell(&profile, |_| {});
    let (revision, ai) = state(&handle);
    assert_eq!(ai["mcp"], json!({"servers": [], "error": null}));

    let stdio = json!({"transport": {"kind": "stdio", "command_line": "npx", "env": {}}});
    for malformed in [
        json!({"type": "ai_mcp_save"}),
        json!({"type": "ai_mcp_save", "name": "a"}),
        json!({"type": "ai_mcp_save", "server": stdio}),
        json!({"type": "ai_mcp_save", "name": "a", "server": stdio, "id": "mcp_1"}),
        json!({"type": "ai_mcp_save", "name": "a", "server": stdio, "client_secret": 5}),
        json!({"type": "ai_mcp_save", "name": "a", "server": stdio, "previous_name": 5}),
        json!({"type": "ai_mcp_save", "name": "a",
            "server": {"transport": {"kind": "stdio", "command": "npx"}}}),
        json!({"type": "ai_mcp_save", "name": "a", "server": {"transport":
            {"kind": "stdio", "command_line": "npx", "cwd": "C:\\"}}}),
        json!({"type": "ai_mcp_save", "name": "a", "server": {"transport":
            {"kind": "stdio", "command_line": "npx", "env": {"A": null}}}}),
        json!({"type": "ai_mcp_save", "name": "a",
            "server": {"transport": {"kind": "sse", "url": "https://a.example/"}}}),
        json!({"type": "ai_mcp_save", "name": "a", "server": {"transport":
            {"kind": "streamable-http", "url": "https://a.example/", "headers": {}}}}),
        json!({"type": "ai_mcp_save", "name": "a", "server": {"transport":
            {"kind": "streamable-http", "url": "https://a.example/",
             "auth": {"type": "basic"}}}}),
        json!({"type": "ai_mcp_save", "name": "a", "server": {"enabled": "yes",
            "transport": {"kind": "stdio", "command_line": "npx"}}}),
        json!({"type": "ai_mcp_test", "name": "a"}),
        json!({"type": "ai_mcp_test", "server": stdio}),
        json!({"type": "ai_mcp_enable", "name": "a"}),
        json!({"type": "ai_mcp_enable", "name": "a", "enabled": "yes"}),
        json!({"type": "ai_mcp_delete"}),
        json!({"type": "ai_mcp_connect", "name": "a", "force": true}),
        json!({"type": "ai_mcp_cancel", "id": "a"}),
        json!({"type": "ai_mcp_refresh", "name": 1}),
        json!({"type": "ai_mcp_tools"}),
        json!({"type": "ai_mcp_server_get", "name": "a", "values": true}),
        // The commands of the earlier store are gone.
        json!({"type": "ai_mcp_add", "name": "a",
            "transport": {"kind": "stdio", "command": "npx"}}),
        json!({"type": "ai_mcp_update", "id": "mcp_1", "name": "a"}),
        json!({"type": "ai_mcp_remove", "id": "mcp_1"}),
        json!({"type": "ai_mcp_check", "id": "mcp_1"}),
        json!({"type": "ai_mcp_import", "json": "{}"}),
    ] {
        assert_eq!(
            send(&handle, malformed.clone()),
            Err(CommandError::BadCommand),
            "{malformed}"
        );
    }
    assert_eq!(state(&handle).0, revision);

    // What is no server is refused with the reason, and nothing is
    // stored.
    let http = |url: &str, auth: Value| {
        json!({"enabled": true,
            "transport": {"kind": "streamable-http", "url": url, "auth": auth}})
    };
    assert_eq!(
        mcp_rejected(
            &handle,
            json!({"type": "ai_mcp_save", "name": "bad name!",
                "server": http("https://example.com/mcp", json!({"type": "none"}))}),
        ),
        "서버 이름은 영문자, 숫자, 밑줄(_), 붙임표(-)로 1~32자까지 쓸 수 있습니다."
    );
    assert_eq!(
        mcp_rejected(
            &handle,
            json!({"type": "ai_mcp_save", "name": "plain",
                "server": http("http://example.com/mcp", json!({"type": "none"}))}),
        ),
        "원격 MCP·OAuth 주소는 HTTPS여야 합니다."
    );
    for command in [
        json!({"type": "ai_mcp_delete", "name": "nobody"}),
        json!({"type": "ai_mcp_enable", "name": "nobody", "enabled": true}),
        json!({"type": "ai_mcp_connect", "name": "nobody"}),
        json!({"type": "ai_mcp_cancel", "name": "nobody"}),
        json!({"type": "ai_mcp_refresh", "name": "nobody"}),
        json!({"type": "ai_mcp_tools", "name": "nobody"}),
        json!({"type": "ai_mcp_server_get", "name": "nobody"}),
        json!({"type": "ai_mcp_save", "name": "a", "previous_name": "nobody",
            "server": stdio}),
    ] {
        assert_eq!(mcp_rejected(&handle, command), MCP_NOT_FOUND);
    }
    assert_eq!(
        state(&handle).1["mcp"],
        json!({"servers": [], "error": null})
    );

    // The three kinds of server, exactly as the form builds them. None
    // of them is talked to: two are switched off, and saving an OAuth
    // server asks nothing of it.
    let unconnected = |auth_status: &str| {
        json!({"status": "connect", "auth_status": auth_status, "message": null,
            "authorization_url": null})
    };
    let saved = mcp(
        &handle,
        json!({"type": "ai_mcp_save", "name": "Blender", "server": {"enabled": false,
            "transport": {"kind": "stdio", "command_line": " uvx blender-mcp ",
                "env": {"TOKEN": ENV_SECRET}}}}),
    );
    assert_eq!(
        saved,
        json!({"name": "Blender", "enabled": false, "credential_error": null,
            "connection": unconnected("not_required")})
    );
    let saved = mcp(
        &handle,
        json!({"type": "ai_mcp_save", "name": "Granola", "client_secret": CLIENT_SECRET,
            "server": http("https://mcp.granola.ai/mcp",
                json!({"type": "auto", "client_id": "my-client"}))}),
    );
    assert_eq!(
        saved,
        json!({"name": "Granola", "enabled": true, "credential_error": null,
            "connection": unconnected("required")})
    );
    let mut keyed = http(
        "https://api.example.com/mcp",
        json!({"type": "headers", "headers": {"Authorization": HEADER_SECRET}}),
    );
    keyed["enabled"] = json!(false);
    mcp(
        &handle,
        json!({"type": "ai_mcp_save", "name": "api", "server": keyed}),
    );

    // `ai.mcp` is the state of the contract: names, never values.
    let snapshot = handle.wait_state(0, WAIT).unwrap();
    let ai = serde_json::from_str::<Value>(&snapshot.json).unwrap()["ai"].clone();
    assert!(snapshot.revision > revision);
    assert_eq!(
        ai["mcp"],
        json!({"servers": [
            {"name": "Blender", "enabled": false,
             "transport": {"kind": "stdio", "command_line": "uvx blender-mcp",
                "env_names": ["TOKEN"]},
             "connection": unconnected("not_required"),
             "tools_cached": 0, "refreshed_at_ms": null},
            {"name": "Granola", "enabled": true,
             "transport": {"kind": "streamable-http", "url": "https://mcp.granola.ai/mcp",
                "auth": {"type": "auto", "client_id": "my-client",
                    "has_client_secret": true}},
             "connection": unconnected("required"),
             "tools_cached": 0, "refreshed_at_ms": null},
            {"name": "api", "enabled": false,
             "transport": {"kind": "streamable-http", "url": "https://api.example.com/mcp",
                "auth": {"type": "headers", "client_id": null,
                    "has_client_secret": false}},
             "connection": unconnected("not_required"),
             "tools_cached": 0, "refreshed_at_ms": null},
        ], "error": null})
    );
    assert_eq!(ai["error"], "");
    assert!(!snapshot.json.contains("zqx-"), "{}", snapshot.json);
    let files = bytes_below(&profile.0);
    assert!(holds(&files, "Blender") && holds(&files, "TOKEN"));
    assert!(!holds(&files, "zqx-"));

    // The edit form gets the values of the environment variables and
    // headers back, never the client secret.
    let blender = mcp(
        &handle,
        json!({"type": "ai_mcp_server_get", "name": "Blender"}),
    );
    assert_eq!(
        blender,
        json!({"server": {"enabled": false, "transport": {"kind": "stdio",
            "command_line": "uvx blender-mcp", "env": {"TOKEN": ENV_SECRET}}}})
    );
    assert_eq!(
        mcp(&handle, json!({"type": "ai_mcp_server_get", "name": "api"})),
        json!({"server": {"enabled": false, "transport": {"kind": "streamable-http",
            "url": "https://api.example.com/mcp",
            "auth": {"type": "headers", "headers": {"Authorization": HEADER_SECRET}}}}})
    );
    let granola = mcp(
        &handle,
        json!({"type": "ai_mcp_server_get", "name": "Granola"}),
    );
    assert_eq!(
        granola,
        json!({"server": {"enabled": true, "transport": {"kind": "streamable-http",
            "url": "https://mcp.granola.ai/mcp",
            "auth": {"type": "auto", "client_id": "my-client"}}}})
    );

    // What the form got is what it sends back. Unchanged, the server
    // keeps its client secret; with another name it is another server.
    let same = mcp(
        &handle,
        json!({"type": "ai_mcp_save", "name": "Granola", "previous_name": "Granola",
            "server": granola["server"]}),
    );
    assert_eq!(same["name"], "Granola");
    let ai = state(&handle).1;
    assert_eq!(
        mcp_server(&ai, "Granola")["transport"]["auth"]["has_client_secret"],
        true
    );
    let renamed = mcp(
        &handle,
        json!({"type": "ai_mcp_save", "name": "Blender3D", "previous_name": "Blender",
            "server": blender["server"]}),
    );
    assert_eq!(renamed["name"], "Blender3D");
    // A name that is taken gets a number.
    let numbered = mcp(
        &handle,
        json!({"type": "ai_mcp_save", "name": "Granola",
            "server": http("https://other.example.com/mcp", json!({"type": "auto"}))}),
    );
    assert_eq!(numbered["name"], "Granola_2");
    let ai = state(&handle).1;
    assert_eq!(mcp_names(&ai), ["Blender3D", "Granola", "api", "Granola_2"]);
    assert_eq!(
        mcp_server(&ai, "Granola_2")["transport"]["auth"],
        json!({"type": "auto", "client_id": null, "has_client_secret": false})
    );

    // The commands that need no server to answer.
    assert_eq!(
        mcp(&handle, json!({"type": "ai_mcp_tools", "name": "Granola"})),
        json!({"tools": [], "refreshed_at_ms": null})
    );
    assert_eq!(
        mcp(&handle, json!({"type": "ai_mcp_cancel", "name": "Granola"})),
        json!({"connection": unconnected("required")})
    );
    assert_eq!(
        mcp(
            &handle,
            json!({"type": "ai_mcp_enable", "name": "Granola", "enabled": false}),
        ),
        json!({"enabled": false, "connection": unconnected("required")})
    );
    assert_eq!(
        mcp(&handle, json!({"type": "ai_mcp_delete", "name": "api"})),
        json!({"credential_error": null})
    );
    handle.shutdown();

    // The next start knows the servers, and still no value is readable.
    let (handle, _) = mcp_shell(&profile, |_| {});
    let ai = state(&handle).1;
    assert_eq!(mcp_names(&ai), ["Blender3D", "Granola", "Granola_2"]);
    let granola = mcp_server(&ai, "Granola");
    assert_eq!(granola["enabled"], false);
    assert_eq!(granola["transport"]["auth"]["has_client_secret"], true);
    assert_eq!(
        mcp(
            &handle,
            json!({"type": "ai_mcp_server_get", "name": "Blender3D"}),
        )["server"]["transport"]["env"]["TOKEN"],
        ENV_SECRET
    );
    handle.shutdown();
    assert!(!holds(&bytes_below(&profile.0), "zqx-"));
}

#[test]
fn an_mcp_server_is_talked_to_off_the_owner_thread_and_its_command_answers_when_done() {
    let profile = TestProfile::new();
    // The server that never answers is not given up before the test
    // has ended it.
    let (handle, _) = mcp_shell(&profile, |limits| {
        limits.startup = Duration::from_secs(120);
    });
    let save = |name: &str, transport: Value| {
        json!({"type": "ai_mcp_save", "name": name,
            "server": {"enabled": true, "transport": transport}})
    };
    let later = |command: Value| {
        let (sender, receiver) = mpsc::sync_channel(1);
        handle.command_with_outcome(command.to_string().as_bytes(), move |result| {
            let _ = sender.send(result);
        });
        receiver
    };
    let connected = json!({"status": "connected", "auth_status": "not_required",
        "message": null, "authorization_url": null});

    // A server that never answers: it is saved at once, switched off,
    // and its command waits. The owner thread does not.
    let hanging = later(save("hang", fake_stdio(FakeMode::HangWithChild)));
    let (_, ai) = wait_until(&handle, |ai| mcp_names(ai) == ["hang"]);
    assert_eq!(mcp_server(&ai, "hang")["enabled"], false);
    assert!(hanging.try_recv().is_err());

    // Meanwhile another server is saved, run and switched on.
    let saved = mcp(&handle, save("good", fake_stdio(FakeMode::Ok)));
    assert_eq!(
        saved,
        json!({"name": "good", "enabled": true, "credential_error": null,
            "connection": connected})
    );
    let ai = state(&handle).1;
    let good = mcp_server(&ai, "good");
    assert_eq!(good["enabled"], true);
    assert_eq!(good["connection"], connected);
    assert_eq!(good["tools_cached"], 3);
    assert!(good["refreshed_at_ms"].as_u64().unwrap() > 0);
    assert_eq!(good["transport"]["env_names"], json!([]));
    // Its tools, without their input schemas.
    assert_eq!(
        mcp(&handle, json!({"type": "ai_mcp_tools", "name": "good"})),
        json!({"tools": [
            {"name": "echo", "title": "Echo", "description": "Echoes the text."},
            {"name": "add", "title": null, "description": "Adds two numbers."},
            {"name": "now", "title": null, "description": null},
        ], "refreshed_at_ms": good["refreshed_at_ms"]})
    );
    assert_eq!(
        mcp(&handle, json!({"type": "ai_mcp_refresh", "name": "good"})),
        json!({"connection": connected})
    );
    // With cached tools a server is switched without being asked.
    for enabled in [false, true] {
        assert_eq!(
            mcp(
                &handle,
                json!({"type": "ai_mcp_enable", "name": "good", "enabled": enabled}),
            ),
            json!({"enabled": enabled, "connection": connected})
        );
    }

    // A test connects with the settings of the command and stores
    // nothing; why it failed is the refusal.
    let before = state(&handle).1["mcp"].clone();
    assert_eq!(
        mcp(
            &handle,
            json!({"type": "ai_mcp_test", "name": "new",
                "server": {"transport": fake_stdio(FakeMode::ListFails)}}),
        ),
        json!({"status": "connected"})
    );
    let failed = mcp_rejected(
        &handle,
        json!({"type": "ai_mcp_test", "name": "good",
            "server": {"transport": fake_stdio(FakeMode::Exit3)}}),
    );
    assert!(
        failed.starts_with("MCP 서버가 응답을 마치기 전에 종료되었습니다(종료 코드 3)."),
        "{failed}"
    );
    assert_eq!(state(&handle).1["mcp"], before);

    // A command that cannot run: saved, switched off, with the reason.
    let broken = mcp(
        &handle,
        save(
            "broken",
            json!({"kind": "stdio", "env": {},
                "command_line": r"C:\naru-no-such-folder\no-such-mcp.exe"}),
        ),
    );
    assert_eq!(broken["enabled"], false);
    assert_eq!(broken["connection"]["status"], "invalid_server");
    let ai = state(&handle).1;
    let shown = mcp_server(&ai, "broken");
    assert_eq!(shown["enabled"], false);
    assert_eq!(shown["connection"], broken["connection"]);
    assert!(shown["connection"]["message"]
        .as_str()
        .unwrap()
        .starts_with("명령을 실행하지 못했습니다: "));

    // The first command still waits. Deleting its server ends the
    // process, and the command is answered.
    assert!(hanging.try_recv().is_err());
    assert_eq!(
        mcp(&handle, json!({"type": "ai_mcp_delete", "name": "hang"})),
        json!({"credential_error": null})
    );
    let answered = mcp_fields(&hanging.recv_timeout(WAIT).unwrap().unwrap());
    assert_eq!(answered["name"], "hang");
    assert_eq!(answered["enabled"], false);
    assert_eq!(mcp_names(&state(&handle).1), ["good", "broken"]);

    // Shutdown does not wait for a server either: the command that
    // waited is refused.
    let hanging = later(save("hang", fake_stdio(FakeMode::HangWithChild)));
    wait_until(&handle, |ai| mcp_names(ai).contains(&"hang".to_owned()));
    let began = Instant::now();
    handle.shutdown();
    assert!(began.elapsed() < Duration::from_secs(8));
    match hanging.recv_timeout(WAIT).unwrap() {
        Err(CommandError::Rejected { message, .. }) => assert_eq!(message, SHUTTING_DOWN),
        other => panic!("the waiting command was not refused: {other:?}"),
    }

    // The next start shows the servers as they were left, connected by
    // their cached tools, and runs nothing.
    let (handle, _) = mcp_shell(&profile, |_| {});
    let ai = state(&handle).1;
    assert_eq!(mcp_names(&ai), ["good", "broken", "hang"]);
    let good = mcp_server(&ai, "good");
    assert_eq!(
        (good["enabled"].clone(), good["tools_cached"].clone()),
        (json!(true), json!(3))
    );
    assert_eq!(good["connection"], connected);
    for name in ["broken", "hang"] {
        let server = mcp_server(&ai, name);
        assert_eq!(server["enabled"], false);
        assert_eq!(server["connection"]["status"], "connect");
    }
    handle.shutdown();
}

#[test]
fn an_oauth_mcp_server_is_authorized_through_the_callback_and_the_state_follows() {
    let remote = Remote::start(0, RemoteOptions::default()).unwrap();
    let profile = TestProfile::new();
    let (handle, port) = mcp_shell(&profile, |_| {});
    let server = |url: String| {
        json!({"enabled": true, "transport": {"kind": "streamable-http", "url": url,
            "auth": {"type": "auto"}}})
    };
    let saved = mcp(
        &handle,
        json!({"type": "ai_mcp_save", "name": "Granola", "server": server(remote.mcp_url())}),
    );
    assert_eq!(
        saved,
        json!({"name": "Granola", "enabled": true, "credential_error": null,
            "connection": {"status": "connect", "auth_status": "required",
                "message": null, "authorization_url": null}})
    );
    // Saving asks nothing of the server.
    assert!(remote.lock().requests.is_empty());

    // Connecting answers with the address the user has to visit, and
    // the state shows the same while the user is away.
    let connection = mcp(
        &handle,
        json!({"type": "ai_mcp_connect", "name": "Granola"}),
    )["connection"]
        .clone();
    assert_eq!(connection["status"], "connecting");
    assert_eq!(connection["auth_status"], "required");
    let address = connection["authorization_url"].as_str().unwrap().to_owned();
    assert!(address.starts_with(&format!("{}/authorize?", remote.origin())));
    assert!(
        address.contains(&format!(
            "redirect_uri=http%3A%2F%2F127.0.0.1%3A{port}%2Fmcp%2Foauth%2Fcallback"
        )),
        "{address}"
    );
    let (revision, ai) = state(&handle);
    assert_eq!(mcp_server(&ai, "Granola")["connection"], connection);

    // The user approves in a browser window. Nobody sends a command:
    // the state changes by itself.
    let (status, location) = browser_get(&address);
    assert_eq!(status, 302);
    assert_eq!(browser_get(&location.unwrap()).0, 200);
    let (after, ai) = wait_until(&handle, |ai| {
        mcp_server(ai, "Granola")["connection"]["status"] == "connected"
    });
    assert!(after > revision);
    let shown = mcp_server(&ai, "Granola");
    assert_eq!(
        shown["connection"],
        json!({"status": "connected", "auth_status": "authorized",
            "message": null, "authorization_url": null})
    );
    assert_eq!(shown["tools_cached"], 2);
    assert!(shown["refreshed_at_ms"].as_u64().unwrap() > 0);
    assert_eq!(
        shown["transport"]["auth"],
        json!({"type": "auto", "client_id": null, "has_client_secret": false})
    );
    assert_eq!(
        mcp(&handle, json!({"type": "ai_mcp_tools", "name": "Granola"}))["tools"],
        json!([
            {"name": "echo", "title": "Echo", "description": "Echoes the text."},
            {"name": "add", "title": null, "description": "Adds two numbers."},
        ])
    );
    // The window closes afterwards: that cancels nothing.
    assert_eq!(
        mcp(&handle, json!({"type": "ai_mcp_cancel", "name": "Granola"}))["connection"],
        shown["connection"]
    );

    // An access token that ran out is renewed once and the request is
    // sent again.
    remote.lock().expire_access_tokens();
    assert_eq!(
        mcp(
            &handle,
            json!({"type": "ai_mcp_refresh", "name": "Granola"})
        )["connection"],
        shown["connection"]
    );
    let grants: Vec<String> = remote
        .lock()
        .token_requests
        .iter()
        .map(|(form, _)| form["grant_type"].clone())
        .collect();
    assert_eq!(grants, ["authorization_code", "refresh_token"]);
    assert_eq!(remote.lock().authorizations.len(), 1);

    // No token and no code is in the state or readable in a file.
    let text = handle.wait_state(0, WAIT).unwrap().json;
    let files = bytes_below(&profile.0);
    for secret in ["fake-access", "fake-refresh", "fake-code"] {
        assert!(!text.contains(secret), "{secret}: {text}");
        assert!(!holds(&files, secret), "{secret}");
    }

    assert_eq!(
        mcp(&handle, json!({"type": "ai_mcp_delete", "name": "Granola"})),
        json!({"credential_error": null})
    );
    assert_eq!(
        state(&handle).1["mcp"],
        json!({"servers": [], "error": null})
    );
    handle.shutdown();

    // An authorization nobody finishes runs out, and the state says so
    // without a command.
    let profile = TestProfile::new();
    let (handle, _) = mcp_shell(&profile, |limits| {
        limits.flow_ttl = Duration::from_millis(300);
    });
    mcp(
        &handle,
        json!({"type": "ai_mcp_save", "name": "slow", "server": server(remote.mcp_url())}),
    );
    let connection =
        mcp(&handle, json!({"type": "ai_mcp_connect", "name": "slow"}))["connection"].clone();
    assert_eq!(connection["status"], "connecting");
    let (_, ai) = wait_until(&handle, |ai| {
        mcp_server(ai, "slow")["connection"]["status"] == "connect"
    });
    assert_eq!(
        mcp_server(&ai, "slow")["connection"],
        json!({"status": "connect", "auth_status": "required",
            "message": "인증 시간이 지났습니다. 다시 연결해 보세요.",
            "authorization_url": null})
    );
    handle.shutdown();
}
