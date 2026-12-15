use super::*;

#[test]
fn only_files_of_the_session_folders_are_read_for_the_file_route() {
    let shell = shell(Scenario::Tools);
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    // An image is named as one; the content decides, not the name.
    std::fs::write(
        dir.join("tmp/shot.bin"),
        crate::file_attach::samples::png(2, 2),
    )
    .unwrap();
    let image = shell.handle.session_file(&id, "tmp/shot.bin").unwrap();
    assert_eq!(image.image_mime, Some("image/png"));
    std::fs::write(dir.join("artifacts/page.html"), "<script>1</script>").unwrap();
    let page = shell
        .handle
        .session_file(&id, "artifacts/page.html")
        .unwrap();
    assert_eq!(page.image_mime, None);
    assert_eq!(page.name, "page.html");
    assert_eq!(
        shell
            .handle
            .session_text_preview(&id, "artifacts/page.html"),
        Err(SessionFileError::NotFound)
    );
    let log = std::fs::File::create(dir.join("artifacts/large.MD")).unwrap();
    log.set_len(MAX_SESSION_FILE_BYTES + 1).unwrap();
    drop(log);
    let prefix = shell
        .handle
        .session_text_preview(&id, "artifacts/large.MD")
        .unwrap();
    assert_eq!(prefix.bytes.len() as u64, TEXT_PREVIEW_BYTES + 1);
    assert_eq!(prefix.image_mime, None);
    assert_eq!(
        shell.handle.session_text_preview(&id, "session.json"),
        Err(SessionFileError::NotFound)
    );
    // A file over the limit is not read in full.
    let large = std::fs::File::create(dir.join("artifacts/large.bin")).unwrap();
    large.set_len(MAX_SESSION_FILE_BYTES + 1).unwrap();
    drop(large);
    assert_eq!(
        shell.handle.session_file(&id, "artifacts/large.bin"),
        Err(SessionFileError::TooLarge)
    );
    for path in [
        "session.json",
        "messages.jsonl",
        "artifacts/../session.json",
        "../../workspace.json",
        "artifacts/missing.txt",
        "artifacts",
        "",
    ] {
        assert_eq!(
            shell.handle.session_file(&id, path),
            Err(SessionFileError::NotFound),
            "{path}"
        );
    }
    assert_eq!(
        shell.handle.session_file("no-such-conversation", NOTE_PATH),
        Err(SessionFileError::NotFound)
    );
    assert_eq!(
        shell.handle.session_file("../..", NOTE_PATH),
        Err(SessionFileError::NotFound)
    );
}

#[test]
fn the_pdf_preview_reads_only_artifact_pdfs_of_the_shown_conversation() {
    let shell = shell(Scenario::Tools);
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    let temp = shell.handle.data_dir.join(pdf_preview::TEMP_DIR);
    let temp_is_empty =
        || std::fs::read_dir(&temp).map_or(true, |mut entries| entries.next().is_none());
    // Named .pdf but not one: refused before any parser runs.
    std::fs::write(dir.join("artifacts/fake.pdf"), "<html>no pdf</html>").unwrap();
    assert_eq!(
        shell.handle.session_pdf_preview(&id, "artifacts/fake.pdf"),
        Err(PdfPreviewError::NotPdf)
    );
    std::fs::write(dir.join("tmp/a.pdf"), "%PDF-1.4").unwrap();
    std::fs::write(dir.join("artifacts/a.txt"), "%PDF-1.4").unwrap();
    for path in [
        "tmp/a.pdf",
        "artifacts/a.txt",
        "artifacts/missing.pdf",
        "artifacts/../tmp/a.pdf",
        "session.json",
        "",
    ] {
        assert_eq!(
            shell.handle.session_pdf_preview(&id, path),
            Err(PdfPreviewError::NotFound),
            "{path}"
        );
    }
    assert_eq!(
        shell
            .handle
            .session_pdf_preview("no-such-conversation", "artifacts/fake.pdf"),
        Err(PdfPreviewError::NotFound)
    );
    // Once another conversation is on the screen the file is out of reach.
    send(&shell.handle, json!({"type":"ai_new_conversation"})).unwrap();
    assert_eq!(
        shell.handle.session_pdf_preview(&id, "artifacts/fake.pdf"),
        Err(PdfPreviewError::NotFound)
    );
    assert!(temp_is_empty());
}

#[test]
fn document_preview_extracts_bounded_korean_text_from_the_shown_artifacts() {
    use crate::{docx_text, hwpx_text};
    use zip::CompressionMethod;

    let shell = shell(Scenario::Tools);
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);

    let word = docx_text::samples::docx(
        &docx_text::samples::paragraph("한글 본문"),
        CompressionMethod::Deflated,
    );
    let word_path = "artifacts/문서 #1.DOCX";
    std::fs::write(dir.join(word_path), &word).unwrap();
    assert_eq!(
        shell.handle.session_document_preview(&id, word_path),
        Ok(DocumentPreview {
            text: "한글 본문".into(),
            cut: false
        })
    );
    assert_eq!(
        shell.handle.session_file(&id, word_path).unwrap().bytes,
        word
    );

    let body = "a".repeat(TEXT_PREVIEW_BYTES as usize - 1) + "한글";
    let section = hwpx_text::samples::paragraph(&body);
    let hwp = hwpx_text::samples::hwpx(&[("section0", &section)], CompressionMethod::Deflated);
    std::fs::write(dir.join("artifacts/한글.hwpx"), hwp).unwrap();
    assert_eq!(
        shell
            .handle
            .session_document_preview(&id, "artifacts/한글.hwpx"),
        Ok(DocumentPreview {
            text: "a".repeat(TEXT_PREVIEW_BYTES as usize - 1),
            cut: true
        })
    );

    std::fs::write(dir.join("artifacts/broken.xlsx"), "invalid").unwrap();
    assert_eq!(
        shell
            .handle
            .session_document_preview(&id, "artifacts/broken.xlsx"),
        Err(DocumentPreviewError::Invalid)
    );
    let empty = docx_text::samples::docx("", CompressionMethod::Stored);
    std::fs::write(dir.join("artifacts/empty.docx"), empty).unwrap();
    assert_eq!(
        shell
            .handle
            .session_document_preview(&id, "artifacts/empty.docx"),
        Err(DocumentPreviewError::Empty)
    );
    let large = std::fs::File::create(dir.join("artifacts/large.pptx")).unwrap();
    large.set_len(MAX_SESSION_FILE_BYTES + 1).unwrap();
    drop(large);
    assert_eq!(
        shell
            .handle
            .session_document_preview(&id, "artifacts/large.pptx"),
        Err(DocumentPreviewError::TooLarge)
    );

    std::fs::create_dir_all(dir.join("artifacts/tab-previews")).unwrap();
    std::fs::create_dir_all(dir.join("attachments")).unwrap();
    for path in [
        "tmp/other.docx",
        "attachments/other.docx",
        "artifacts/tab-previews/other.docx",
        "artifacts/other.hwp",
    ] {
        std::fs::write(dir.join(path), &word).unwrap();
    }
    for path in [
        "tmp/other.docx",
        "attachments/other.docx",
        "artifacts/tab-previews/other.docx",
        "artifacts/other.hwp",
        "artifacts/../tmp/other.docx",
        "session.json",
    ] {
        assert_eq!(
            shell.handle.session_document_preview(&id, path),
            Err(DocumentPreviewError::NotFound),
            "{path}"
        );
    }
    assert!(std::fs::read_dir(staging(&shell)).map_or(true, |mut files| files.next().is_none()));
    send(&shell.handle, json!({"type": "ai_new_conversation"})).unwrap();
    assert_eq!(
        shell.handle.session_document_preview(&id, word_path),
        Err(DocumentPreviewError::NotFound)
    );
}

#[test]
fn the_folder_of_a_file_of_the_session_is_opened_only_for_a_file_the_file_route_serves() {
    let opened = Arc::new(Mutex::new(Vec::new()));
    let shell = shell_opening(opener_of(&opened, Ok(())));
    ask(&shell, PROMPT, false).unwrap();
    let first = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &first);
    std::fs::create_dir_all(dir.join("artifacts/pics")).unwrap();
    std::fs::write(dir.join("artifacts/pics/a.txt"), "a").unwrap();
    std::fs::write(dir.join("artifacts/only-first.txt"), "a").unwrap();
    // The file itself is handed over to be selected, once.
    assert_eq!(reveal(&shell, &first, "artifacts/pics/a.txt"), Ok(()));
    assert_eq!(
        *opened.lock().unwrap(),
        [std::fs::canonicalize(dir.join("artifacts/pics/a.txt")).unwrap()]
    );
    // What the file route does not serve, or what is not there, opens nothing.
    for path in [
        "session.json",
        "messages.jsonl",
        "artifacts/../session.json",
        "../../workspace.json",
        "artifacts/missing.txt",
        "artifacts/pics",
        "artifacts",
        "C:\\Windows\\win.ini",
        "/etc/passwd",
        "",
    ] {
        assert_eq!(
            reveal(&shell, &first, path),
            Err(RT_REVEAL_NO_FILE.to_owned()),
            "{path}"
        );
    }
    assert_eq!(
        reveal(&shell, "no-such-conversation", "artifacts/pics/a.txt"),
        Err("대화를 찾을 수 없습니다.".to_owned())
    );
    // A file of another conversation is not one of this one.
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    ask(&shell, PROMPT, false).unwrap();
    let second = wait_until(&shell.handle, |ai| {
        ai["workspace"]["active_id"] != json!(first) && ai["session"]["status"] == "idle"
    })
    .1;
    let second = conversation_id(&second);
    assert_eq!(
        reveal(&shell, &second, "artifacts/only-first.txt"),
        Err(RT_REVEAL_NO_FILE.to_owned())
    );
    assert_eq!(opened.lock().unwrap().len(), 1);
    assert_eq!(reveal(&shell, &first, "artifacts/only-first.txt"), Ok(()));
    assert_eq!(opened.lock().unwrap().len(), 2);
}

#[test]
fn a_folder_that_cannot_be_opened_is_told_to_the_user() {
    let opened = Arc::new(Mutex::new(Vec::new()));
    let shell = shell_opening(opener_of(&opened, Err("no explorer".into())));
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    assert_eq!(
        reveal(&shell, &id, NOTE_PATH),
        Err(RT_REVEAL_FAILED.to_owned())
    );
    assert_eq!(opened.lock().unwrap().len(), 1);
}

#[test]
fn copy_file_puts_only_a_live_artifact_of_the_open_conversation_on_the_clipboard() {
    let copied = Arc::new(Mutex::new(Vec::new()));
    let shell = shell_copying(clipboard_of(&copied, Ok(())));
    ask(&shell, PROMPT, false).unwrap();
    let first = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &first);
    std::fs::create_dir_all(dir.join("artifacts/보고서")).unwrap();
    std::fs::create_dir_all(dir.join("artifacts/tab-previews")).unwrap();
    std::fs::create_dir_all(dir.join("attachments")).unwrap();
    std::fs::create_dir_all(dir.join("tmp")).unwrap();
    std::fs::create_dir_all(dir.join(".internal/trash/0123")).unwrap();
    let name = "결과 #1, 최종.md";
    std::fs::write(dir.join("artifacts/보고서").join(name), "a").unwrap();
    std::fs::write(dir.join("artifacts/tab-previews/t.png"), "t").unwrap();
    std::fs::write(dir.join("attachments/a.txt"), "a").unwrap();
    std::fs::write(dir.join("tmp/a.png"), "a").unwrap();
    std::fs::write(dir.join(".internal/trash/0123/content"), "a").unwrap();
    // Exactly that file, as one path with copy semantics, once.
    let path = format!("artifacts/보고서/{name}");
    assert_eq!(copy_file(&shell, &first, &path), Ok(()));
    let real = std::fs::canonicalize(dir.join("artifacts/보고서").join(name)).unwrap();
    assert_eq!(
        *copied.lock().unwrap(),
        [file_clipboard::payload(&real).unwrap()]
    );
    // Anything else reaches no clipboard.
    for path in [
        "session.json",
        "messages.jsonl",
        "artifacts/../session.json",
        "../../workspace.json",
        "artifacts/missing.txt",
        "artifacts/보고서",
        "artifacts",
        "artifacts/tab-previews/t.png",
        "attachments/a.txt",
        "tmp/a.png",
        ".internal/trash/0123/content",
        "./artifacts/보고서/결과 #1, 최종.md",
        "C:\\Windows\\win.ini",
        "/etc/passwd",
        "",
    ] {
        assert_eq!(
            copy_file(&shell, &first, path),
            Err(RT_COPY_FILE_NO_FILE.to_owned()),
            "{path}"
        );
    }
    assert_eq!(
        copy_file(&shell, "no-such-conversation", &path),
        Err("대화를 찾을 수 없습니다.".to_owned())
    );
    assert_eq!(copied.lock().unwrap().len(), 1);
    // Once another conversation is open, the first one's file is stale.
    send(
        &shell.handle,
        json!({"type": "ai_new_conversation", "project_id": null}),
    )
    .unwrap();
    ask(&shell, PROMPT, false).unwrap();
    let second = wait_until(&shell.handle, |ai| {
        ai["workspace"]["active_id"] != json!(first) && ai["session"]["status"] == "idle"
    })
    .1;
    let second = conversation_id(&second);
    assert_eq!(
        copy_file(&shell, &first, &path),
        Err(RT_COPY_FILE_NO_FILE.to_owned())
    );
    assert_eq!(
        copy_file(&shell, &second, &path),
        Err(RT_COPY_FILE_NO_FILE.to_owned())
    );
    assert_eq!(copied.lock().unwrap().len(), 1);
}

#[test]
fn copy_file_tells_the_user_when_the_clipboard_refuses() {
    let copied = Arc::new(Mutex::new(Vec::new()));
    let shell = shell_copying(clipboard_of(&copied, Err("busy".into())));
    ask(&shell, PROMPT, false).unwrap();
    let id = conversation_id(&session_is(&shell, "idle"));
    let dir = session_dir(&shell, &id);
    std::fs::create_dir_all(dir.join("artifacts")).unwrap();
    std::fs::write(dir.join("artifacts/a b.txt"), "a").unwrap();
    assert_eq!(
        copy_file(&shell, &id, "artifacts/a b.txt"),
        Err(RT_COPY_FILE_FAILED.to_owned())
    );
    assert_eq!(copied.lock().unwrap().len(), 1);
}

#[test]
fn open_with_passes_only_supported_live_files_of_the_active_conversation() {
    let (seen, files) = mpsc::channel();
    let (shell, id, dir) = shell_with_app_picker(Arc::new(move |file| {
        seen.send(file.to_owned()).unwrap();
        Ok(app_picker::Picked::Opened)
    }));
    let path = "artifacts/보고서/회의 최종.HWP";
    send_outcome(&shell.handle, open_with(&id, path)).unwrap();
    assert_eq!(
        files.recv_timeout(WAIT).unwrap(),
        std::fs::canonicalize(dir.join(path)).unwrap()
    );
    std::fs::write(dir.join("artifacts/document.pdf.exe"), "a").unwrap();
    assert_eq!(
        refused(send_outcome(
            &shell.handle,
            open_with(&id, "artifacts/document.pdf.exe")
        )),
        RT_OPEN_WITH_UNSUPPORTED
    );
    std::fs::create_dir_all(dir.join("artifacts/folder.pdf")).unwrap();
    std::fs::create_dir_all(dir.join("tmp")).unwrap();
    std::fs::write(dir.join("tmp/note.txt"), "a").unwrap();
    for path in [
        "artifacts/folder.pdf",
        "artifacts/missing.txt",
        "tmp/note.txt",
        "artifacts/../tmp/note.txt",
        "artifacts/note.txt:stream",
        "C:\\Windows\\win.ini",
    ] {
        assert_eq!(
            refused(send_outcome(&shell.handle, open_with(&id, path))),
            RT_REVEAL_NO_FILE,
            "{path}"
        );
    }
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(dir.join(path), dir.join("artifacts/link.hwp"));
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(dir.join(path), dir.join("artifacts/link.hwp"));
    #[cfg(any(unix, windows))]
    if linked.is_ok() {
        assert_eq!(
            refused(send_outcome(
                &shell.handle,
                open_with(&id, "artifacts/link.hwp")
            )),
            RT_REVEAL_NO_FILE
        );
    }
    send(
        &shell.handle,
        json!({ "type": "ai_new_conversation", "project_id": null }),
    )
    .unwrap();
    assert_eq!(
        refused(send_outcome(&shell.handle, open_with(&id, path))),
        RT_REVEAL_NO_FILE
    );
    assert!(files.try_recv().is_err());
}

#[test]
fn open_with_cancellation_is_success_and_failure_releases_the_picker() {
    let calls = AtomicU64::new(0);
    let (shell, id, _) = shell_with_app_picker(Arc::new(move |_| {
        if calls.fetch_add(1, Ordering::AcqRel) == 0 {
            Err(())
        } else {
            Ok(app_picker::Picked::Cancelled)
        }
    }));
    let command = open_with(&id, "artifacts/보고서/회의 최종.HWP");
    assert_eq!(
        refused(send_outcome(&shell.handle, command.clone())),
        RT_OPEN_WITH_FAILED
    );
    send_outcome(&shell.handle, command).unwrap();
}

#[test]
fn open_with_keeps_the_core_responsive_and_does_not_hold_shutdown() {
    let (opened, ready) = mpsc::sync_channel(1);
    let (close, closed) = mpsc::sync_channel(1);
    let closed = Mutex::new(closed);
    let (shell, id, dir) = shell_with_app_picker(Arc::new(move |_| {
        let _ = opened.try_send(());
        let _ = closed.lock().unwrap().recv_timeout(WAIT);
        Ok(app_picker::Picked::Cancelled)
    }));
    let path = "artifacts/보고서/회의 최종.HWP";
    let command = open_with(&id, path);
    let (reply, answer) = mpsc::sync_channel(1);
    shell
        .handle
        .command_with_outcome(command.to_string().as_bytes(), move |result| {
            let _ = reply.send(result);
        });
    ready.recv_timeout(WAIT).unwrap();
    assert!(answer.try_recv().is_err());
    assert_eq!(
        refused(send_outcome(&shell.handle, command)),
        RT_OPEN_WITH_BUSY
    );
    #[cfg(windows)]
    assert!(std::fs::rename(dir.join(path), dir.join("artifacts/moved.HWP")).is_err());
    #[cfg(not(windows))]
    let _ = dir;
    session_is(&shell, "idle");
    shell.handle.shutdown();
    assert_eq!(refused(answer.recv_timeout(WAIT).unwrap()), SHUTTING_DOWN);
    close.send(()).unwrap();
}
