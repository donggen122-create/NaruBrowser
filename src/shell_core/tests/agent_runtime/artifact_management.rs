use super::*;

#[test]
fn the_files_panel_lists_artifacts_of_that_conversation_only() {
    let shell = shell(Scenario::Tools);
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    std::fs::create_dir_all(dir.join("artifacts/pics")).unwrap();
    std::fs::create_dir_all(dir.join("artifacts/tab-previews")).unwrap();
    let root = artifacts(&shell, &id, "artifacts").unwrap();
    assert_eq!(root["path"], "artifacts");
    let shown: Vec<&str> = root["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    // The folder first, then the note the scripted run wrote; never the tab pictures.
    assert_eq!(shown.first(), Some(&"pics"));
    assert!(shown.contains(&"note.txt"), "{shown:?}");
    assert!(!shown.contains(&"tab-previews"), "{shown:?}");
    for path in [
        "tmp",
        "attachments",
        "artifacts/tab-previews",
        "artifacts/../tmp",
        "",
    ] {
        assert_eq!(
            artifacts(&shell, &id, path),
            Err(RT_FILES_UNREADABLE.to_owned()),
            "{path}"
        );
    }
    assert_eq!(
        artifacts(&shell, "no-such-conversation", "artifacts"),
        Err("대화를 찾을 수 없습니다.".to_owned())
    );
    assert_eq!(
        artifacts(&shell, "../..", "artifacts"),
        Err("대화를 찾을 수 없습니다.".to_owned())
    );
}

#[test]
fn the_files_panel_pages_on_after_the_last_entry_and_refuses_a_half_cursor() {
    let shell = shell(Scenario::Tools);
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    std::fs::create_dir_all(dir.join("artifacts")).unwrap();
    for index in 0..crate::session_artifacts::MAX_ENTRIES + 3 {
        std::fs::write(dir.join(format!("artifacts/p{index:04}.txt")), "").unwrap();
    }
    let first = artifacts(&shell, &id, "artifacts").unwrap();
    assert_eq!(first["more"], true);
    let last = first["entries"].as_array().unwrap().last().unwrap().clone();
    let command = json!({"type": "ai_session_artifacts", "conversation_id": id, "path": "artifacts",
        "after_kind": last["kind"], "after_name": last["name"]});
    let done = send_outcome(&shell.handle, command).unwrap();
    let second: Value = serde_json::from_str(&done.fields.unwrap()).unwrap();
    let second = &second["listing"];
    assert_eq!(second["more"], false);
    assert!(!second["entries"].as_array().unwrap().is_empty());
    assert!(second["entries"]
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry["kind"] == "file"
            && entry["name"].as_str().unwrap() > last["name"].as_str().unwrap()));
    for command in [
        json!({"type": "ai_session_artifacts", "conversation_id": id, "path": "artifacts", "after_name": "x"}),
        json!({"type": "ai_session_artifacts", "conversation_id": id, "path": "artifacts", "after_kind": "file"}),
        json!({"type": "ai_session_artifacts", "conversation_id": id, "path": "artifacts", "after_kind": "dir", "after_name": "x"}),
        json!({"type": "ai_session_artifacts", "conversation_id": id, "path": "artifacts", "after_kind": "file", "after_name": "../x"}),
    ] {
        match send_outcome(&shell.handle, command) {
            Err(CommandError::Rejected { message, .. }) => assert_eq!(message, RT_FILES_UNREADABLE),
            other => panic!("unexpected answer: {other:?}"),
        }
    }
}

#[test]
fn the_files_panel_renames_a_file_of_the_open_conversation_without_replacing() {
    let shell = shell(Scenario::Tools);
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    std::fs::write(dir.join("artifacts/other.txt"), "o").unwrap();
    let renamed = rename_artifact(&shell, &id, "artifacts/note.txt", "memo.txt").unwrap();
    assert_eq!(
        renamed,
        json!({"path": "artifacts/memo.txt", "name": "memo.txt"})
    );
    assert!(dir.join("artifacts/memo.txt").is_file());
    assert!(!dir.join("artifacts/note.txt").exists());
    assert_eq!(
        rename_artifact(&shell, &id, "artifacts/memo.txt", "other.txt"),
        Err(RT_FILE_RENAME_EXISTS.to_owned())
    );
    assert_eq!(
        rename_artifact(&shell, &id, "artifacts/memo.txt", "..\\x.txt"),
        Err(RT_FILE_RENAME_BAD_NAME.to_owned())
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("artifacts/other.txt")).unwrap(),
        "o"
    );
    assert_eq!(
        rename_artifact(
            &shell,
            "no-such-conversation",
            "artifacts/memo.txt",
            "z.txt"
        ),
        Err("대화를 찾을 수 없습니다.".to_owned())
    );
}

#[test]
fn the_files_panel_folder_rename_requires_the_expected_kind_and_open_conversation() {
    let shell = shell(Scenario::Tools);
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    let path = "artifacts/info/old";
    std::fs::create_dir_all(dir.join(path)).unwrap();
    std::fs::write(dir.join(path).join("nested.txt"), "keep").unwrap();
    let rename_folder = |path: &str| {
        send_outcome(
            &shell.handle,
            json!({
                "type": "ai_session_artifact_rename", "conversation_id": id,
                "path": path, "name": "새 폴더", "entry_kind": "folder"
            }),
        )
    };
    assert_eq!(
        rename_artifact(&shell, &id, path, "memo.txt"),
        Err(RT_FILE_RENAME_NO_FILE.to_owned()),
    );
    let refusal = |path| rejected(rename_folder(path).map(|done| done.revision));
    assert_eq!(refusal("artifacts/note.txt"), RT_FOLDER_RENAME_NO_FOLDER);
    assert_eq!(refusal("artifacts"), RT_FOLDER_RENAME_NO_FOLDER);
    assert_eq!(
        fields(rename_folder(path).unwrap())["renamed"],
        json!({
            "path": "artifacts/info/새 폴더", "name": "새 폴더"
        })
    );
    assert!(!dir.join(path).exists());
    assert_eq!(
        std::fs::read_to_string(dir.join("artifacts/info/새 폴더/nested.txt")).unwrap(),
        "keep"
    );
    send(&shell.handle, json!({"type": "ai_new_conversation"})).unwrap();
    assert_eq!(
        refusal("artifacts/info/새 폴더"),
        RT_FOLDER_RENAME_NO_FOLDER
    );
}

#[test]
fn artifact_move_command_requires_the_expected_kind_and_open_conversation() {
    let shell = shell(Scenario::Tools);
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    let destination = "artifacts/reports";
    std::fs::create_dir(dir.join(destination)).unwrap();
    std::fs::write(dir.join(destination).join("note.txt"), "reserved").unwrap();
    let mut command = json!({
        "type": "ai_session_artifact_move", "conversation_id": id,
        "path": "artifacts/note.txt", "destination": destination
    });
    assert_eq!(
        send_outcome(&shell.handle, command.clone()),
        Err(CommandError::BadCommand)
    );
    command["entry_kind"] = json!("folder");
    assert_eq!(
        rejected(send(&shell.handle, command.clone())),
        RT_ARTIFACT_MOVE_NO_ENTRY
    );
    command["entry_kind"] = json!("file");
    assert_eq!(
        rejected(send(&shell.handle, command.clone())),
        RT_ARTIFACT_MOVE_EXISTS
    );
    assert_eq!(
        std::fs::read_to_string(dir.join(destination).join("note.txt")).unwrap(),
        "reserved"
    );
    assert!(dir.join("artifacts/note.txt").is_file());

    let nested = "artifacts/reports/deep";
    std::fs::create_dir(dir.join(nested)).unwrap();
    command["destination"] = json!(nested);
    assert_eq!(
        fields(send_outcome(&shell.handle, command.clone()).unwrap())["moved"],
        json!({
            "path": "artifacts/reports/deep/note.txt", "name": "note.txt"
        })
    );
    assert!(!dir.join("artifacts/note.txt").exists());
    assert!(dir.join(nested).join("note.txt").is_file());

    send(&shell.handle, json!({"type": "ai_new_conversation"})).unwrap();
    command["path"] = json!("artifacts/reports/deep/note.txt");
    command["destination"] = json!("artifacts");
    assert_eq!(
        rejected(send(&shell.handle, command)),
        RT_ARTIFACT_MOVE_NO_ENTRY
    );
    assert!(dir.join(nested).join("note.txt").is_file());
}

#[test]
fn the_files_panel_adds_a_chosen_file_to_the_open_conversation_only() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let shell = shell(Scenario::Tools);
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    let bytes = [0u8, 0xff, 0x80, b'#', 0x0a];
    let added = add_artifact(
        &shell,
        &id,
        "artifacts",
        "자료 #1.bin",
        &STANDARD.encode(bytes),
    )
    .unwrap();
    assert_eq!(
        added,
        json!({"path": "artifacts/자료 #1.bin", "name": "자료 #1.bin", "size": 5})
    );
    assert_eq!(
        std::fs::read(dir.join("artifacts/자료 #1.bin")).unwrap(),
        bytes
    );
    // The note the scripted run wrote is never replaced.
    let note = std::fs::read(dir.join("artifacts/note.txt")).unwrap();
    assert_eq!(
        add_artifact(&shell, &id, "artifacts", "note.txt", "eA=="),
        Err(RT_FILE_ADD_EXISTS.to_owned())
    );
    assert_eq!(std::fs::read(dir.join("artifacts/note.txt")).unwrap(), note);
    for (path, name, data, refused) in [
        ("tmp", "a.txt", "eA==", RT_FILE_ADD_NO_FOLDER),
        (
            "artifacts/tab-previews",
            "a.txt",
            "eA==",
            RT_FILE_ADD_NO_FOLDER,
        ),
        ("artifacts/missing", "a.txt", "eA==", RT_FILE_ADD_NO_FOLDER),
        ("artifacts/note.txt", "a.txt", "eA==", RT_FILE_ADD_NO_FOLDER),
        ("artifacts", ".naru-fs-x", "eA==", RT_FILE_RENAME_BAD_NAME),
        ("artifacts", "..\\a.txt", "eA==", RT_FILE_RENAME_BAD_NAME),
        ("artifacts", "a.txt", "@@", RT_FILE_ADD_UNREADABLE),
    ] {
        assert_eq!(
            add_artifact(&shell, &id, path, name, data),
            Err(refused.to_owned()),
            "{path} {name}"
        );
    }
    let over = STANDARD.encode(vec![1u8; crate::session_artifacts::MAX_ADD_BYTES + 1]);
    assert_eq!(
        add_artifact(&shell, &id, "artifacts", "big.bin", &over),
        Err(RT_FILE_ADD_TOO_LARGE.to_owned())
    );
    assert!(!dir.join("artifacts/a.txt").exists() && !dir.join("artifacts/big.bin").exists());
    assert_eq!(
        add_artifact(&shell, "no-such-conversation", "artifacts", "z.txt", "eA=="),
        Err("대화를 찾을 수 없습니다.".to_owned())
    );
}

#[test]
fn artifact_binary_upload_writes_and_downloads_the_exact_limit_without_replacing() {
    let shell = shell(Scenario::Tools);
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    let folder = "artifacts/자료";
    std::fs::create_dir(dir.join(folder)).unwrap();

    let size = MAX_SESSION_FILE_BYTES as usize;
    let bytes: Vec<u8> = (0..size).map(|offset| (offset % 251) as u8).collect();
    let name = "한글 #1.bin";
    let path = format!("{folder}/{name}");
    let upload = |name: &str, bytes| {
        shell
            .handle
            .add_session_artifact_bytes(id.clone(), folder.into(), name.into(), bytes)
    };
    assert_eq!(
        upload(name, bytes.clone()).unwrap(),
        json!({"ok": true, "added": {"path": path, "name": name, "size": size}})
    );
    assert_eq!(upload(name, vec![0xff]), Err(RT_FILE_ADD_EXISTS.into()));
    assert_eq!(
        upload("over.bin", vec![0; size + 1]),
        Err(RT_FILE_UPLOAD_TOO_LARGE.into())
    );
    assert_eq!(shell.handle.session_file(&id, &path).unwrap().bytes, bytes);
    let names: Vec<_> = std::fs::read_dir(dir.join(folder))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, [std::ffi::OsString::from(name)]);
    assert_eq!(state(&shell.handle).1["error"], "");
}

#[test]
fn artifact_binary_upload_refuses_stale_archived_and_read_only_targets() {
    let shell = shell(Scenario::Tools);
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    let upload = || {
        shell.handle.add_session_artifact_bytes(
            id.clone(),
            "artifacts".into(),
            "refused.bin".into(),
            vec![0xff],
        )
    };
    send(
        &shell.handle,
        json!({"type": "ai_session_set", "conversation_id": id,
        "permission_mode": "read-only"}),
    )
    .unwrap();
    assert_eq!(upload(), Err(RT_FILE_UPLOAD_READ_ONLY.into()));
    send(
        &shell.handle,
        json!({"type": "ai_session_set", "conversation_id": id,
        "permission_mode": "guard"}),
    )
    .unwrap();

    send(&shell.handle, json!({"type": "ai_new_conversation"})).unwrap();
    let other = conversation_id(&state(&shell.handle).1);
    assert_ne!(other, id);
    assert_eq!(upload(), Err(RT_FILE_ADD_NO_FOLDER.into()));
    assert!(!session_dir(&shell, &other)
        .join("artifacts/refused.bin")
        .exists());
    send(
        &shell.handle,
        json!({"type": "ai_archive_conversation", "id": id,
        "archived": true}),
    )
    .unwrap();
    assert_eq!(upload(), Err(RT_FILE_ADD_NO_FOLDER.into()));
    assert!(!dir.join("artifacts/refused.bin").exists());
}

#[test]
fn the_files_panel_makes_one_folder_in_the_open_conversation_without_replacing() {
    let shell = shell(Scenario::Tools);
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    let make = |id: &str, path: &str, name: &str| {
        trash_command(
            &shell,
            json!({"type": "ai_session_artifact_create_folder", "conversation_id": id, "path": path, "name": name}),
            "created",
        )
    };
    assert_eq!(
        make(&id, "artifacts", "새 폴더 #1"),
        Ok(json!({"path": "artifacts/새 폴더 #1", "name": "새 폴더 #1"}))
    );
    assert!(dir.join("artifacts/새 폴더 #1").is_dir());
    // The name of a file or of a folder is taken: both stay as they are.
    assert_eq!(
        make(&id, "artifacts", "note.txt"),
        Err(RT_FOLDER_NEW_EXISTS.to_owned())
    );
    assert_eq!(
        make(&id, "artifacts", "새 폴더 #1"),
        Err(RT_FOLDER_NEW_EXISTS.to_owned())
    );
    assert!(dir.join("artifacts/note.txt").is_file());
    for (path, name, refused) in [
        ("artifacts/missing", "a", RT_FOLDER_NEW_NO_FOLDER),
        ("artifacts/note.txt", "a", RT_FOLDER_NEW_NO_FOLDER),
        ("tmp", "a", RT_FOLDER_NEW_NO_FOLDER),
        ("artifacts", "..\\a", RT_FILE_RENAME_BAD_NAME),
        ("artifacts", "a/b", RT_FILE_RENAME_BAD_NAME),
    ] {
        assert_eq!(
            make(&id, path, name),
            Err(refused.to_owned()),
            "{path} {name}"
        );
    }
    assert!(!dir.join("artifacts/a").exists() && !dir.join("tmp/a").exists());
    assert_eq!(
        make("no-such-conversation", "artifacts", "z"),
        Err("대화를 찾을 수 없습니다.".to_owned())
    );
    assert!(!dir.join("artifacts/z").exists());
}

#[test]
fn the_files_panel_trashes_and_restores_a_file_of_the_open_conversation_without_replacing() {
    let shell = shell(Scenario::Tools);
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    let note = std::fs::read(dir.join("artifacts/note.txt")).unwrap();
    let trash = |path: &str| {
        trash_command(
            &shell,
            json!({"type": "ai_session_artifact_trash", "conversation_id": id, "path": path}),
            "trashed",
        )
    };
    let items = || {
        trash_command(
            &shell,
            json!({"type": "ai_session_artifact_trash_list", "conversation_id": id}),
            "trash",
        )
        .unwrap()["items"]
            .clone()
    };
    let restore = |item: &str| {
        trash_command(
            &shell,
            json!({"type": "ai_session_artifact_restore", "conversation_id": id, "id": item}),
            "restored",
        )
    };
    assert_eq!(items(), json!([]));
    let trashed = trash("artifacts/note.txt").unwrap();
    assert_eq!(trashed["path"], "artifacts/note.txt");
    let item = trashed["id"].as_str().unwrap().to_owned();
    // Out of the panel's listing, kept whole in the private trash of this session.
    let listed = artifacts(&shell, &id, "artifacts").unwrap().to_string();
    assert!(
        !listed.contains("note.txt") && !listed.contains(".internal"),
        "{listed}"
    );
    assert_eq!(
        std::fs::read(dir.join(".internal/trash").join(&item).join("content")).unwrap(),
        note
    );
    assert_eq!(items()[0]["id"], item.as_str());
    assert_eq!(
        trash("artifacts/note.txt"),
        Err(RT_FILE_TRASH_NO_FILE.to_owned())
    );
    assert_eq!(trash("tmp/x.txt"), Err(RT_FILE_TRASH_NO_FILE.to_owned()));
    // A new file has the name: the restore refuses and replaces nothing.
    std::fs::write(dir.join("artifacts/note.txt"), "new").unwrap();
    assert_eq!(restore(&item), Err(RT_RESTORE_EXISTS.to_owned()));
    assert_eq!(
        std::fs::read_to_string(dir.join("artifacts/note.txt")).unwrap(),
        "new"
    );
    std::fs::remove_file(dir.join("artifacts/note.txt")).unwrap();
    assert_eq!(
        restore(&item).unwrap(),
        json!({"path": "artifacts/note.txt", "name": "note.txt"})
    );
    assert_eq!(std::fs::read(dir.join("artifacts/note.txt")).unwrap(), note);
    assert_eq!(items(), json!([]));
    assert_eq!(restore(&item), Err(RT_RESTORE_NO_ITEM.to_owned()));
    assert_eq!(
        trash_command(
            &shell,
            json!({"type": "ai_session_artifact_trash_list", "conversation_id": "no-such-conversation"}),
            "trash"
        ),
        Err("대화를 찾을 수 없습니다.".to_owned())
    );
}

#[test]
fn artifact_purge_command_requires_the_open_conversation_and_uses_the_item_id() {
    let shell = shell(Scenario::Tools);
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    let path = "artifacts/note.txt";
    let trashed = trash_command(
        &shell,
        json!({"type": "ai_session_artifact_trash", "conversation_id": id, "path": path}),
        "trashed",
    )
    .unwrap();
    let item = trashed["id"].as_str().unwrap();
    let purge = |conversation: &str, item: &str| {
        trash_command(
            &shell,
            json!({"type": "ai_session_artifact_purge", "conversation_id": conversation, "id": item}),
            "purged",
        )
    };
    std::fs::write(dir.join(path), "replacement").unwrap();
    let content = dir.join(".internal/trash").join(item).join("content");
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    let other = conversation_id(&session_is(&shell, "idle"));
    assert_ne!(other, id);
    assert_eq!(purge(&id, item), Err(RT_PURGE_NO_ITEM.to_owned()));
    assert_eq!(purge(&other, item), Err(RT_PURGE_NO_ITEM.to_owned()));
    assert!(content.is_file());

    select_conversation(&shell.handle, &json!(id));
    assert_eq!(purge(&id, "../x"), Err(RT_PURGE_NO_ITEM.to_owned()));
    assert_eq!(
        purge(&id, item).unwrap(),
        json!({"id": item, "path": path, "name": "note.txt"})
    );
    assert!(!content.exists());
    assert_eq!(std::fs::read(dir.join(path)).unwrap(), b"replacement");
    assert_eq!(purge(&id, item), Err(RT_PURGE_NO_ITEM.to_owned()));
}

//      (docs/CEF_R4_PERMISSIONS.md, 8)
