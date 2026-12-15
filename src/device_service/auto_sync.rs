//! Operations for the built-in auto-receive worker. Each read uses a current native grant.

use std::path::Path;

use serde::Deserialize;
use serde_json::{json, Value};

use super::{
    bearer,
    credential::{self, Scope},
    request_input, Input, INVALID,
};

const MAX_REQUEST_BYTES: usize = 2048;

#[derive(Deserialize)]
enum Kind {
    #[serde(rename = "naru_auto_sync")]
    AutoSync,
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    List {
        #[serde(rename = "type")]
        _kind: Kind,
    },
    Changes {
        #[serde(rename = "type")]
        _kind: Kind,
        endpoint: String,
        account_id: String,
        grant_id: String,
        after: u64,
    },
    Object {
        #[serde(rename = "type")]
        _kind: Kind,
        endpoint: String,
        account_id: String,
        grant_id: String,
        object_id: String,
    },
    ShortcutChangeMetadata {
        #[serde(rename = "type")]
        _kind: Kind,
        endpoint: String,
        account_id: String,
        grant_id: String,
    },
    MerkleRoot {
        #[serde(rename = "type")]
        _kind: Kind,
        endpoint: String,
        account_id: String,
        grant_id: String,
    },
    MerkleNode {
        #[serde(rename = "type")]
        _kind: Kind,
        endpoint: String,
        account_id: String,
        grant_id: String,
        prefix: String,
    },
    MerkleLeaves {
        #[serde(rename = "type")]
        _kind: Kind,
        endpoint: String,
        account_id: String,
        grant_id: String,
        prefix: String,
    },
}

pub fn auto_sync(profile: &Path, bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(INVALID.into());
    }
    let request: Request = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    let (endpoint, account_id, grant_id, operation, object_id, body) = match request {
        Request::List { .. } => return credential::auto_accounts(profile),
        Request::Changes {
            endpoint,
            account_id,
            grant_id,
            after,
            ..
        } => (
            endpoint,
            account_id,
            grant_id,
            "object_changes",
            None,
            Some(json!({"after": after})),
        ),
        Request::Object {
            endpoint,
            account_id,
            grant_id,
            object_id,
            ..
        } => (
            endpoint,
            account_id,
            grant_id,
            "object_get",
            Some(Some(object_id)),
            None,
        ),
        Request::ShortcutChangeMetadata {
            endpoint,
            account_id,
            grant_id,
            ..
        } => (
            endpoint,
            account_id,
            grant_id,
            "shortcut_change_metadata",
            None,
            None,
        ),
        Request::MerkleRoot {
            endpoint,
            account_id,
            grant_id,
            ..
        } => (endpoint, account_id, grant_id, "merkle_root", None, None),
        Request::MerkleNode {
            endpoint,
            account_id,
            grant_id,
            prefix,
            ..
        } => {
            if !super::merkle::valid_node_prefix(&prefix) {
                return Err(INVALID.into());
            }
            (
                endpoint,
                account_id,
                grant_id,
                "merkle_node",
                Some(Some(prefix)),
                None,
            )
        }
        Request::MerkleLeaves {
            endpoint,
            account_id,
            grant_id,
            prefix,
            ..
        } => {
            if !super::merkle::valid_leaf_prefix(&prefix) {
                return Err(INVALID.into());
            }
            (
                endpoint,
                account_id,
                grant_id,
                "merkle_leaves",
                Some(Some(prefix)),
                None,
            )
        }
    };
    let scope = Scope::parse(&endpoint, &account_id)?;
    let input = Input {
        kind: "naru_device_request".into(),
        endpoint: scope.endpoint.clone(),
        account_id: scope.account_id.clone(),
        token: String::new(),
        operation: operation.into(),
        object_id,
        command_id: None,
        body,
    };
    let reply = request_input(&input, "cloud-sync", |_, actor| {
        let token = credential::auto_token(profile, &scope, &grant_id)?;
        bearer(&token, actor)
    })?;
    // The user can stop or replace an authorization while the blocking GET runs.
    credential::check_auto_grant(profile, &scope, &grant_id)?;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, ErrorKind, Write},
        net::TcpListener,
        thread,
        time::{Duration, Instant},
    };

    use super::*;
    use crate::{agent_rt::test_support::TestDir, device_service::changes::PAGE_LIMIT};

    const TOKEN: &str = "desk.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const UNKNOWN: &str = "00000000-0000-4000-8000-000000000000";
    const STALE: &str = "자동 받기 설정이 바뀌었습니다. 상태를 다시 확인하세요.";

    fn manage(profile: &Path, endpoint: &str, operation: &str, fields: &[(&str, Value)]) -> Value {
        let mut command = json!({
            "type": "naru_sync_credential", "operation": operation,
            "endpoint": endpoint, "account_id": "home",
        });
        for (key, value) in fields {
            command[*key] = value.clone();
        }
        credential::manage(profile, &serde_json::to_vec(&command).unwrap()).unwrap()
    }

    fn command(operation: &str, endpoint: &str, grant_id: &str) -> Value {
        json!({
            "type": "naru_auto_sync", "operation": operation,
            "endpoint": endpoint, "account_id": "home", "grant_id": grant_id,
        })
    }

    fn run(profile: &Path, command: &Value) -> Result<Value, String> {
        auto_sync(profile, &serde_json::to_vec(command).unwrap())
    }

    fn send_once(listener: &TcpListener, expected_line: &str, body: Value, on_read: impl FnOnce()) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("no auto-sync read reached the fixture: {error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).unwrap();
        assert_eq!(line.trim_end(), expected_line);
        let mut authorized = false;
        loop {
            line.clear();
            assert_ne!(stream.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((key, value)) = line.split_once(':') {
                if key.eq_ignore_ascii_case("authorization") {
                    authorized = value.trim() == format!("Bearer {TOKEN}");
                }
            }
        }
        assert!(authorized);
        on_read();
        let body = body.to_string();
        write!(
            stream.get_mut(),
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        )
        .unwrap();
    }

    #[test]
    fn auto_receive_worker_uses_only_opted_in_grants_and_fixed_projected_gets() {
        let profile = TestDir::new();
        let path = profile.path();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let saved = manage(
            path,
            &endpoint,
            "save",
            &[("token", json!(TOKEN)), ("expected_ref", Value::Null)],
        );
        let saved_ref = saved["reference"].clone();
        let list = json!({"type": "naru_auto_sync", "operation": "list"});
        assert_eq!(
            run(path, &list).unwrap(),
            json!({"ok": true, "accounts": []})
        );
        let mut changes = command("changes", &endpoint, UNKNOWN);
        changes["after"] = json!(0);
        assert_eq!(run(path, &changes).unwrap_err(), STALE);
        assert_eq!(
            run(
                path,
                &command("shortcut_change_metadata", &endpoint, UNKNOWN)
            )
            .unwrap_err(),
            STALE
        );
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        let enabled = manage(
            path,
            &endpoint,
            "auto_enable",
            &[("expected_ref", saved_ref.clone())],
        );
        let grant = enabled["grant_id"].as_str().unwrap();
        assert_eq!(
            run(path, &list).unwrap(),
            json!({"ok": true, "accounts": [{"endpoint": endpoint, "account_id": "home", "grant_id": grant}]}),
        );
        changes["grant_id"] = json!(grant);
        for (key, value) in [
            ("token", json!(TOKEN)),
            ("object_id", json!("bookmark")),
            ("method", json!("DELETE")),
            ("path", json!("/v1/accounts/home/devices")),
        ] {
            let mut invalid = changes.clone();
            invalid[key] = value;
            assert_eq!(run(path, &invalid).unwrap_err(), INVALID);
        }
        assert_eq!(
            run(path, &command("object_delete", &endpoint, grant)).unwrap_err(),
            INVALID
        );
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);

        let bookmark = json!({
            "id": "bookmark", "cursor": 1, "version": 1, "deleted": false,
            "value": {"kind": "naru_bookmark_v1", "title": "Bookmark", "url": "https://example.org/private"},
        });
        let reply = thread::scope(|scope| {
            let response = scope.spawn(|| run(path, &changes));
            send_once(
                &listener,
                &format!("GET /v1/accounts/home/changes?after=0&limit={PAGE_LIMIT} HTTP/1.1"),
                json!({"next_cursor": 1, "has_more": false, "objects": [bookmark]}),
                || {},
            );
            response.join().unwrap().unwrap()
        });
        assert_eq!(
            reply,
            json!({"ok": true, "status": 200, "body": {"next_cursor": 1, "has_more": false, "changes": [
                {"id": "bookmark", "cursor": 1, "version": 1, "kind": "bookmark", "title": "Bookmark"}
            ]}})
        );

        let shortcuts = command("shortcut_change_metadata", &endpoint, grant);
        let mut invalid = shortcuts.clone();
        invalid["object_id"] = json!("naru-newtab-shortcuts-v1");
        assert_eq!(run(path, &invalid).unwrap_err(), INVALID);
        let reply = thread::scope(|scope| {
            let response = scope.spawn(|| run(path, &shortcuts));
            send_once(
                &listener,
                "GET /v1/accounts/home/newtab-shortcuts HTTP/1.1",
                json!({
                    "id": "naru-newtab-shortcuts-v1", "version": 42, "deleted": false,
                    "value": {"kind": "naru_newtab_shortcuts_v1", "links": [
                        {"title": "Private shortcut", "url": "https://example.org/private"},
                    ]},
                }),
                || {},
            );
            response.join().unwrap().unwrap()
        });
        assert_eq!(
            reply,
            json!({"ok": true, "status": 200, "body": {
                "id": "naru-newtab-shortcuts-v1", "version": 42, "deleted": false,
            }})
        );

        let mut object = command("object", &endpoint, grant);
        object["object_id"] = json!("bookmark");
        let reply = thread::scope(|scope| {
            let response = scope.spawn(|| run(path, &object));
            send_once(
                &listener,
                "GET /v1/accounts/home/objects/bookmark HTTP/1.1",
                bookmark,
                || {
                    let stopped = manage(
                        path,
                        &endpoint,
                        "auto_disable",
                        &[("expected_ref", saved_ref)],
                    );
                    assert_eq!(stopped["enabled"], false);
                },
            );
            response.join().unwrap()
        });
        assert_eq!(reply.unwrap_err(), STALE);
        assert_eq!(run(path, &object).unwrap_err(), STALE);
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }

    #[test]
    fn auto_receive_worker_validates_and_projects_merkle_operations() {
        let profile = TestDir::new();
        let path = profile.path();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let saved = manage(
            path,
            &endpoint,
            "save",
            &[("token", json!(TOKEN)), ("expected_ref", Value::Null)],
        );
        let enabled = manage(
            path,
            &endpoint,
            "auto_enable",
            &[("expected_ref", saved["reference"].clone())],
        );
        let grant = enabled["grant_id"].as_str().unwrap();

        // Cross-field guard: `prefix` must be rejected on `merkle_root` and `changes`.
        let mut bad_root = command("merkle_root", &endpoint, grant);
        bad_root["prefix"] = json!("a");
        assert_eq!(run(path, &bad_root).unwrap_err(), INVALID);

        let mut bad_changes = command("changes", &endpoint, grant);
        bad_changes["after"] = json!(0);
        bad_changes["prefix"] = json!("a");
        assert_eq!(run(path, &bad_changes).unwrap_err(), INVALID);

        let mut bad_node = command("merkle_node", &endpoint, grant);
        for invalid in ["", "abc", "../", "A"] {
            bad_node["prefix"] = json!(invalid);
            assert_eq!(run(path, &bad_node).unwrap_err(), INVALID);
        }

        let mut bad_leaves = command("merkle_leaves", &endpoint, grant);
        for invalid in ["", "ab", "abcd", "ABC"] {
            bad_leaves["prefix"] = json!(invalid);
            assert_eq!(run(path, &bad_leaves).unwrap_err(), INVALID);
        }

        let hash = "c".repeat(64);
        let child_hash = "d".repeat(64);
        let merkle_root_cmd = command("merkle_root", &endpoint, grant);
        let reply = thread::scope(|scope| {
            let response = scope.spawn(|| run(path, &merkle_root_cmd));
            send_once(
                &listener,
                "GET /v1/accounts/home/merkle HTTP/1.1",
                json!({
                    "prefix": "",
                    "hash_hex": hash,
                    "item_count": 2,
                    "children": [{"prefix": "0", "hash_hex": child_hash, "item_count": 2}],
                }),
                || {},
            );
            response.join().unwrap().unwrap()
        });
        assert_eq!(reply["status"], 200);
        assert_eq!(reply["body"]["hash_hex"], hash);

        let mut node_cmd = command("merkle_node", &endpoint, grant);
        node_cmd["prefix"] = json!("0");
        let reply = thread::scope(|scope| {
            let response = scope.spawn(|| run(path, &node_cmd));
            send_once(
                &listener,
                "GET /v1/accounts/home/merkle/0 HTTP/1.1",
                json!({
                    "prefix": "0",
                    "hash_hex": child_hash,
                    "item_count": 2,
                    "children": [{"prefix": "01", "hash_hex": hash, "item_count": 2}],
                }),
                || {},
            );
            response.join().unwrap().unwrap()
        });
        assert_eq!(reply["body"]["prefix"], "0");

        let obj_id = "auto-bookmark-1";
        let bucket = super::super::merkle::object_merkle_key(obj_id)[..super::super::merkle::MERKLE_DEPTH].to_owned();
        let mut leaves_cmd = command("merkle_leaves", &endpoint, grant);
        leaves_cmd["prefix"] = json!(bucket);
        let expected_line = format!("GET /v1/accounts/home/merkle/{bucket} HTTP/1.1");
        let reply = thread::scope(|scope| {
            let response = scope.spawn(|| run(path, &leaves_cmd));
            send_once(
                &listener,
                &expected_line,
                json!([{
                    "id": obj_id,
                    "version": 4,
                    "cursor": 10,
                    "deleted": false,
                    "content_sha256": hash,
                }]),
                || {},
            );
            response.join().unwrap().unwrap()
        });
        assert_eq!(reply["body"]["prefix"], bucket);
        assert_eq!(reply["body"]["leaves"][0]["id"], obj_id);
    }
}
