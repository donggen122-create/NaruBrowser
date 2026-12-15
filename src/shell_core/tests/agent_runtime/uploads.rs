use super::*;

#[test]
fn uploads_wait_for_their_message_and_go_into_the_session_folder_with_it() {
    use crate::agent_rt::provider::fixture::ATTACH_ANSWER;
    let shell = shell(Scenario::Attach);
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["agent_settings"]["attach"], attach_settings());

    // A text file, an image and a long text that was pasted.
    let memo_text = "첫 줄\n둘째 줄\n";
    let memo = uploaded(&shell, "메모.txt", "text/plain", memo_text.as_bytes());
    let memo_id = id_of(&memo);
    assert_eq!(
        memo,
        json!({"id": memo_id, "name": "메모.txt", "mime_type": "text/plain",
            "size": memo_text.len(), "kind": "text"})
    );
    let png = samples::png(640, 480);
    let image = uploaded(&shell, "그림.png", "application/octet-stream", &png);
    let image_id = id_of(&image);
    assert_eq!(
        image,
        json!({"id": image_id, "name": "그림.png", "mime_type": "image/png",
            "size": png.len(), "kind": "image", "width": 640, "height": 480})
    );
    let pasted_text = format!("붙여 넣은   긴 글의\n첫 문단 {}\n끝 😀", "가".repeat(100));
    let pasted = fields(
        upload(
            &shell,
            "붙여넣은-글.txt",
            "text/plain",
            true,
            pasted_text.as_bytes(),
        )
        .unwrap(),
    )["attachment"]
        .clone();
    let pasted_id = id_of(&pasted);
    let preview: String = format!("붙여 넣은 긴 글의 첫 문단 {}", "가".repeat(100))
        .chars()
        .take(80)
        .collect();
    assert_eq!(
        pasted,
        json!({"id": pasted_id, "name": "붙여넣은-글.txt", "mime_type": "text/plain",
            "size": pasted_text.len(), "kind": "text",
            "pasted_text": {"character_count": pasted_text.encode_utf16().count(),
                "preview": preview}})
    );
    assert_ne!(
        pasted_text.encode_utf16().count(),
        pasted_text.chars().count()
    );
    // They are kept outside of the account root, each in a folder
    // of its own, and are no part of the state.
    let staging = staging(&shell);
    assert_eq!(
        std::fs::read(staging.join(&memo_id).join("메모.txt")).unwrap(),
        memo_text.as_bytes()
    );
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 3);
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["context"], json!([]));
    assert_eq!(ai["workspace"]["conversations"], json!([]));
    assert_eq!(ai["error"], "");
    assert!(!shell.profile.0.join("naru/ai/sessions").exists());

    // The message takes them with a tab, a selection and a passage
    // of an answer.
    let done = ask_with(
        &shell,
        "이 파일들을 봐 줘",
        false,
        json!([
            {"type": "file", "id": memo_id},
            {"type": "file", "id": image_id},
            {"type": "file", "id": pasted_id},
            // The same chip twice is one file.
            {"type": "file", "id": memo_id},
            {"type": "tab", "target_id": "T1", "name": " 시험\n탭 ",
                "url": "https://example.com/a", "current": true},
            {"type": "selection", "source_kind": "document", "text": "고른 문장"},
            {"type": "selection", "source_kind": "chat", "text": "답의 구절",
                "comment": "왜?"},
            {"type": "selection", "text": "   "},
        ]),
    )
    .unwrap();
    assert_eq!(done.queued, Some(false));
    let ai = session_is(&shell, "idle");
    let id = conversation_id(&ai);
    assert_eq!(
        ai["workspace"]["conversations"][0]["title"],
        "이 파일들을 봐 줘"
    );
    let rows = all_rows(&shell, &id);
    let at = rows
        .iter()
        .position(|row| row["role"] == "user-message-metadata")
        .unwrap();
    assert_eq!(rows[at + 1]["role"], "user");
    assert_eq!(
        rows[at + 1]["content"],
        json!([{"type": "text", "text": "이 파일들을 봐 줘"}])
    );
    let attached = rows[at]["attachments"].as_array().unwrap();
    let kinds: Vec<&str> = attached
        .iter()
        .map(|item| item["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        ["file", "file", "file", "tab", "selection", "selection"]
    );
    assert_eq!(
        attached[0],
        json!({"type": "file", "id": memo_id, "name": "메모.txt",
            "mimeType": "text/plain", "path": "./attachments/메모.txt",
            "size": memo_text.len()})
    );
    assert_eq!(attached[1]["path"], "./attachments/그림.png");
    assert_eq!(attached[1]["mimeType"], "image/png");
    assert_eq!(
        attached[2]["pastedText"],
        json!({"characterCount": pasted_text.encode_utf16().count(), "preview": preview})
    );
    assert_eq!(
        attached[3],
        json!({"type": "tab", "id": attached[3]["id"], "name": "시험 탭",
            "url": "https://example.com/a", "targetId": "T1", "current": true})
    );
    assert_eq!(attached[4]["sourceKind"], "document");
    assert_eq!(attached[5]["comment"], "왜?");

    // The files are in the session folder and nothing waits any more.
    let dir = session_dir(&shell, &id);
    for name in ["메모.txt", "그림.png", "붙여넣은-글.txt"] {
        assert!(dir.join("attachments").join(name).is_file(), "{name}");
    }
    assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
    let shown = shell
        .handle
        .session_file(&id, "attachments/그림.png")
        .unwrap();
    assert_eq!(shown.image_mime, Some("image/png"));
    assert_eq!(shown.bytes, png);
    // The scripted model read every file the text about them names.
    assert_eq!(
        last_answer(&rows),
        format!(
            "{ATTACH_ANSWER}\n\n\
             - file 1: ./attachments/메모.txt => 첫 줄\n\
             - file 2: ./attachments/그림.png => image/png\n\
             - file 3: ./attachments/붙여넣은-글.txt => 붙여 넣은   긴 글의\n\
             - page: 시험 탭 https://example.com/a\n\
             - selection 1: (document) 고른 문장\n\
             - annotation 1: 답의 구절 // 왜?"
        )
    );
    // The tab is a tab of the session, lent by the user.
    let record: Value =
        serde_json::from_slice(&std::fs::read(dir.join("session.json")).unwrap()).unwrap();
    assert_eq!(record["active_tab"], "T1");
    assert_eq!(record["tabs"][0]["ownership"], "borrowed");
    assert_eq!(record["tabs"][0]["source"], "attachment");

    // An upload is sent once: its id names nothing afterwards.
    assert_eq!(
        refused(ask_with(
            &shell,
            "다시",
            false,
            json!([{"type": "file", "id": memo_id}])
        )),
        RT_FILE_GONE
    );
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["error"], RT_FILE_GONE);
}

#[test]
fn two_files_of_one_name_are_kept_apart_and_a_file_alone_is_a_message() {
    use crate::agent_rt::provider::fixture::ATTACH_ANSWER;
    let shell = shell(Scenario::Attach);
    let first = id_of(&uploaded(
        &shell,
        "이름.txt",
        "text/plain",
        "하나".as_bytes(),
    ));
    let second = id_of(&uploaded(&shell, "이름.txt", "text/plain", "둘".as_bytes()));
    ask_with(
        &shell,
        "  ",
        false,
        json!([{"type": "file", "id": first}, {"type": "file", "id": second}]),
    )
    .unwrap();
    let ai = session_is(&shell, "idle");
    let id = conversation_id(&ai);
    // A message without text names no conversation.
    assert_eq!(ai["workspace"]["conversations"][0]["title"], "새 대화");
    let rows = all_rows(&shell, &id);
    let at = rows
        .iter()
        .position(|row| row["role"] == "user-message-metadata")
        .unwrap();
    assert_eq!(
        rows[at + 1]["content"],
        json!([{"type": "text", "text": ""}])
    );
    assert_eq!(
        last_answer(&rows),
        format!(
            "{ATTACH_ANSWER}\n\n- file 1: ./attachments/이름.txt => 하나\n\
             - file 2: ./attachments/이름-{second}.txt => 둘"
        )
    );
    let dir = session_dir(&shell, &id);
    assert_eq!(
        std::fs::read_to_string(dir.join("attachments").join("이름.txt")).unwrap(),
        "하나"
    );
}

#[test]
fn docx_upload_is_staged_as_extracted_text_and_read_like_a_text_file() {
    use crate::agent_rt::provider::fixture::ATTACH_ANSWER;
    use crate::docx_text::{samples, DOCX_DAMAGED, DOCX_EMPTY};
    use zip::CompressionMethod;
    let shell = shell(Scenario::Attach);
    let memo = id_of(&uploaded(
        &shell,
        "메모.txt",
        "text/plain",
        "메모 글".as_bytes(),
    ));
    let body = format!(
        "{}{}",
        samples::paragraph("첫 문단"),
        samples::paragraph("&lt;b&gt;둘째&lt;/b&gt; 문단")
    );
    let package = samples::docx(&body, CompressionMethod::Deflated);
    // Markup in the text stays text.
    let text = "첫 문단\n<b>둘째</b> 문단";
    let docx = uploaded(
        &shell,
        "보고서.docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        &package,
    );
    let docx_id = id_of(&docx);
    assert_eq!(
        docx,
        json!({"id": docx_id, "name": "보고서.docx.txt", "mime_type": "text/plain",
            "size": text.len(), "kind": "text",
            "extracted_text": {"source_kind": "docx", "source_name": "보고서.docx",
                "character_count": text.encode_utf16().count(),
                "preview": "첫 문단 <b>둘째</b> 문단"}})
    );
    // Only the extracted text is staged: no package, no part of it.
    let dir = staging(&shell).join(&docx_id);
    let kept: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(kept, ["보고서.docx.txt"]);
    assert_eq!(
        std::fs::read(dir.join("보고서.docx.txt")).unwrap(),
        text.as_bytes()
    );

    // A damaged, empty or macro-enabled document, a pasted text under
    // a .docx name and an old Word file stage nothing and leave the
    // other uploads as they are.
    let before = std::fs::read_dir(staging(&shell)).unwrap().count();
    let empty = samples::docx("", CompressionMethod::Stored);
    for (name, pasted, bytes, reason) in [
        ("깨진.docx", false, &b"PK\x03\x04broken"[..], DOCX_DAMAGED),
        ("빈.docx", false, &empty[..], DOCX_EMPTY),
        (
            "반쪽.docx",
            false,
            &package[..package.len() / 2],
            DOCX_DAMAGED,
        ),
        (
            "매크로.docm",
            false,
            &package[..],
            file_attach::OFFICE_NOT_YET,
        ),
        (
            "옛.doc",
            false,
            &b"\xd0\xcf\x11\xe0"[..],
            file_attach::OFFICE_NOT_YET,
        ),
        ("붙인.docx", true, &package[..], file_attach::OFFICE_NOT_YET),
    ] {
        assert_eq!(
            refused(upload(&shell, name, "", pasted, bytes)),
            reason,
            "{name}"
        );
    }
    assert_eq!(std::fs::read_dir(staging(&shell)).unwrap().count(), before);
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["error"], "");

    // The message carries it as a file; the model reads the text.
    ask_with(
        &shell,
        "문서 봐 줘",
        false,
        json!([{"type": "file", "id": memo}, {"type": "file", "id": docx_id}]),
    )
    .unwrap();
    let ai = session_is(&shell, "idle");
    let id = conversation_id(&ai);
    let rows = all_rows(&shell, &id);
    assert_eq!(
        last_answer(&rows),
        format!(
            "{ATTACH_ANSWER}\n\n- file 1: ./attachments/메모.txt => 메모 글\n\
             - file 2: ./attachments/보고서.docx.txt => 첫 문단"
        )
    );
    let attachments = session_dir(&shell, &id).join("attachments");
    let names: Vec<_> = std::fs::read_dir(&attachments)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names.iter().all(|name| !name.ends_with(".docx")),
        "{names:?}"
    );
    assert_eq!(std::fs::read_dir(staging(&shell)).unwrap().count(), 0);
}

#[test]
fn what_cannot_be_attached_is_refused_with_its_reason() {
    let shell = shell(Scenario::Attach);
    let png = samples::png(2, 2);
    let refused_upload = |name: &str, mime: &str, pasted: bool, bytes: &[u8]| {
        refused(upload(&shell, name, mime, pasted, bytes))
    };
    for (name, mime, bytes, reason) in [
        (
            "보고서.pdf",
            "application/pdf",
            &b"not a pdf"[..],
            file_attach::NOT_A_PDF,
        ),
        (
            "표.xlsx",
            "application/zip",
            &b"PK\x03\x04"[..],
            crate::xlsx_text::XLSX_DAMAGED,
        ),
        (
            "문서.DOC",
            "",
            &b"\xd0\xcf\x11\xe0"[..],
            file_attach::OFFICE_NOT_YET,
        ),
        (
            "영상.mp4",
            "video/mp4",
            &b"\x00\x00\x00\x18ftyp"[..],
            file_attach::VIDEO_NOT_YET,
        ),
        (
            "묶음.zip",
            "application/zip",
            &b"PK\x03\x04"[..],
            file_attach::STAGED_UNSUPPORTED,
        ),
        (
            "README",
            "text/plain",
            &b"no extension"[..],
            file_attach::STAGED_UNSUPPORTED,
        ),
        (
            "빈.txt",
            "text/plain",
            &b""[..],
            "빈 파일은 첨부할 수 없습니다.",
        ),
        (
            "가짜.png",
            "image/png",
            &b"not an image"[..],
            "이미지 파일의 내용이 이미지 형식이 아닙니다.",
        ),
        (
            "이진.txt",
            "text/plain",
            &b"a\x00b"[..],
            "UTF-8로 읽히는 글 파일만 첨부할 수 있습니다.",
        ),
        (
            "깨짐.md",
            "text/markdown",
            &b"\xff\xfe\xfd"[..],
            "UTF-8로 읽히는 글 파일만 첨부할 수 있습니다.",
        ),
    ] {
        assert_eq!(refused_upload(name, mime, false, bytes), reason, "{name}");
    }
    // What was pasted as a text is a text.
    assert_eq!(
        refused_upload("붙여넣은-글.txt", "text/plain", true, &png),
        file_attach::STAGED_UNSUPPORTED
    );
    // A name header that is no name.
    let (sender, receiver) = mpsc::sync_channel(1);
    shell.handle.attach_file_with(
        "%zz.txt",
        "text/plain",
        false,
        b"x".to_vec(),
        move |result| {
            let _ = sender.send(result);
        },
    );
    assert_eq!(
        refused(receiver.recv_timeout(WAIT).unwrap()),
        "파일 이름이 올바르지 않습니다."
    );
    // Thirty-two mebibytes, and not a byte more.
    let mut big = vec![b'a'; file_attach::MAX_STAGED_BYTES + 1];
    assert_eq!(
        refused_upload("큰 파일.txt", "text/plain", false, &big),
        file_attach::STAGED_TOO_LARGE
    );
    big.pop();
    let taken = uploaded(&shell, "큰 파일.txt", "text/plain", &big);
    assert_eq!(taken["size"], file_attach::MAX_STAGED_BYTES);
    drop(big);
    // An image is an image under any name, and a source file is a
    // text whatever the browser calls it.
    assert_eq!(
        uploaded(&shell, "사진.txt", "text/plain", &png)["kind"],
        "image"
    );
    let source = uploaded(&shell, "main.ts", "video/mp2t", b"export {};\n");
    assert_eq!(source["kind"], "text");
    assert_eq!(source["mime_type"], "text/plain");
    assert_eq!(
        uploaded(&shell, "자료.csv", "text/csv; charset=utf-8", b"a,b\n")["mime_type"],
        "text/csv"
    );
    // Why an upload was refused is in its answer, not in `ai.error`.
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["error"], "");
    assert_eq!(std::fs::read_dir(staging(&shell)).unwrap().count(), 4);

    // Messages.
    let file = id_of(&uploaded(&shell, "a.txt", "text/plain", b"A"));
    let tab = |url: &str| json!({"type": "tab", "target_id": "T1", "name": "탭", "url": url});
    let count_before = std::fs::read_dir(staging(&shell)).unwrap().count();
    for (prompt, attachments, reason) in [
        (
            "봐 줘",
            json!([{"type": "file", "id": "0123456789ab"}]),
            RT_FILE_GONE,
        ),
        (
            "봐 줘",
            json!([{"type": "file", "id": file}, {"type": "directory", "id": "d1"}]),
            RT_FOLDER_GONE,
        ),
        (
            "봐 줘",
            json!([tab("chrome://settings/")]),
            RT_TAB_FORBIDDEN,
        ),
        (
            "봐 줘",
            json!([tab("https://naru-api.localhost/v1/state")]),
            RT_TAB_FORBIDDEN,
        ),
        (
            "봐 줘",
            json!([{"type": "tab", "target_id": " ", "url": "https://example.com/"}]),
            RT_TAB_FORBIDDEN,
        ),
        ("", json!([]), RT_EMPTY_MESSAGE),
        ("  ", json!([tab("https://example.com/")]), RT_EMPTY_MESSAGE),
        (
            "",
            json!([{"type": "selection", "text": " "}]),
            RT_EMPTY_MESSAGE,
        ),
        (
            "봐 줘",
            Value::Array(vec![json!({"type": "selection", "text": "글"}); 33]),
            RT_TOO_MANY_ATTACHMENTS,
        ),
    ] {
        assert_eq!(
            refused(ask_with(&shell, prompt, false, attachments.clone())),
            reason,
            "{prompt:?} {attachments}"
        );
    }
    // A refused message keeps its upload for the next try, and
    // makes no conversation.
    assert_eq!(
        std::fs::read_dir(staging(&shell)).unwrap().count(),
        count_before
    );
    let (_, ai) = state(&shell.handle);
    assert_eq!(ai["workspace"]["conversations"], json!([]));
    // A shape the contract does not have is no command.
    for attachments in [
        json!([{"type": "file", "id": file, "name": "a.txt"}]),
        json!([{"type": "file"}]),
        json!([{"type": "tab", "targetId": "T1", "url": "https://example.com/"}]),
        json!([{"type": "selection", "source_kind": "page", "text": "글"}]),
        json!([{"type": "note", "text": "글"}]),
        json!({"type": "file", "id": file}),
    ] {
        assert_eq!(
            ask_with(&shell, "봐 줘", false, attachments.clone()),
            Err(CommandError::BadCommand),
            "{attachments}"
        );
    }

    // A message of 256,000 characters is taken, one more is not.
    let long = "가".repeat(256_000);
    assert_eq!(
        refused(ask_with(&shell, &format!("{long}가"), false, json!([]))),
        RT_MESSAGE_TOO_LONG
    );
    ask_with(&shell, &long, false, json!([{"type": "file", "id": file}])).unwrap();
    let ai = session_is(&shell, "idle");
    let rows = all_rows(&shell, &conversation_id(&ai));
    let user = rows.iter().find(|row| row["role"] == "user").unwrap();
    assert_eq!(
        user["content"][0]["text"].as_str().unwrap().chars().count(),
        256_000
    );
    // A command body is two mebibytes at most.
    let body = json!({"type": "ai_send", "provider": "openai-codex",
        "model": "fixture-echo", "prompt": "a".repeat(MAX_COMMAND_BYTES)});
    assert_eq!(
        send_outcome(&shell.handle, body),
        Err(CommandError::BadCommand)
    );
    assert_eq!(MAX_COMMAND_BYTES, 2 * 1024 * 1024);
}
