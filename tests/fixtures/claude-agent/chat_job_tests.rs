use super::{stream_chat_with_cli, Cancel, Workspace};
use std::{
    fs::{self, OpenOptions},
    os::windows::fs::OpenOptionsExt,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

#[test]
#[ignore = "uses the account-free NARU_TEST_FAKE_CLI_EXE fixture"]
fn claude_native_job_receives_the_restored_denial_as_quoted_history() {
    use crate::agent_rt::{
        provider::{
            claude::{chat_input, chat_system},
            ModelContent, ModelMessage, ProviderRequest, CLAUDE_CLI_ID,
        },
        session::ModelRef,
        transcript::AssistantContent,
    };
    let fixture = PathBuf::from(
        std::env::var_os("NARU_TEST_FAKE_CLI_EXE").expect("build the account-free fixture"),
    );
    let private = Workspace::new("").unwrap();
    let root = private.work().join("ai");
    fs::create_dir_all(root.join("claude")).unwrap();
    fs::write(root.join("NARU_SYNTHETIC_CLAUDE_JOB"), []).unwrap();
    let request = ProviderRequest {
        session_id: "synthetic".into(),
        model: ModelRef {
            provider: CLAUDE_CLI_ID.into(),
            id: "sonnet".into(),
        },
        system_shared: "합성 복구".into(),
        system_session: String::new(),
        messages: vec![
            ModelMessage::User {
                content: vec![ModelContent::Text("원래 질문".into())],
            },
            ModelMessage::Assistant {
                provider: CLAUDE_CLI_ID.into(),
                model: "sonnet".into(),
                provider_data: None,
                content: vec![AssistantContent::ToolCall {
                    id: "saved".into(),
                    name: "write_file".into(),
                    arguments: serde_json::json!({}),
                }],
            },
            ModelMessage::ToolResult {
                tool_call_id: "saved".into(),
                tool_name: "write_file".into(),
                is_error: true,
                content: vec![ModelContent::Text("거절됨".into())],
            },
        ],
        tools: Vec::new(),
        options: Default::default(),
    };
    let mut output = String::new();
    stream_chat_with_cli(
        &fixture,
        &root,
        &request.model.id,
        &chat_system(&request),
        None,
        crate::ai::claude::encode_stream_user_frame(&chat_input(&request).unwrap(), Vec::new())
            .unwrap(),
        0,
        &Cancel::default(),
        |part| output.push_str(&part),
    )
    .unwrap();
    assert_eq!(output, "응답");
}

#[test]
#[ignore = "uses the account-free NARU_TEST_FAKE_CLI_EXE fixture"]
fn claude_chat_native_job_reads_private_inputs_and_releases_pipes_on_cancel() {
    let fixture = PathBuf::from(
        std::env::var_os("NARU_TEST_FAKE_CLI_EXE").expect("build the account-free fixture"),
    );
    assert!(fixture.is_absolute() && fixture.is_file());
    let private = Workspace::new("").unwrap();
    let root = private.work().join("ai");
    fs::create_dir_all(root.join("claude")).unwrap();
    fs::write(root.join("NARU_SYNTHETIC_CLAUDE_JOB"), []).unwrap();
    let mut output = String::new();
    stream_chat_with_cli(
        &fixture,
        &root,
        "sonnet",
        "합성 지침",
        None,
        crate::ai::claude::encode_stream_user_frame("합성 입력", Vec::new()).unwrap(),
        0,
        &Cancel::default(),
        |part| output.push_str(&part),
    )
    .unwrap();
    assert_eq!(output, "응답");
    let stopped = Arc::new(AtomicBool::new(false));
    let watch = Arc::clone(&stopped);
    let cancel = Cancel::watching(move || watch.load(Ordering::Acquire));
    let result = stream_chat_with_cli(
        &fixture,
        &root,
        "sonnet",
        "합성 지침",
        None,
        crate::ai::claude::encode_stream_user_frame("취소", Vec::new()).unwrap(),
        0,
        &cancel,
        |part| {
            assert_eq!(part, "준비");
            stopped.store(true, Ordering::Release);
        },
    );
    assert!(matches!(result, Err(message) if message == crate::ai::CANCELLED));
    OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(root.join("cancel.lock"))
        .unwrap();
    assert!(!root.join("claude/.credentials.json").exists());
}

#[test]
#[ignore = "uses the account-free NARU_TEST_FAKE_CLI_EXE fixture"]
fn claude_chat_multimodal_ndjson_hardening_echo_tool_block_and_cancel_cleanup() {
    let fixture = PathBuf::from(
        std::env::var_os("NARU_TEST_FAKE_CLI_EXE").expect("build the account-free fixture"),
    );
    assert!(fixture.is_absolute() && fixture.is_file());
    let private = Workspace::new("").unwrap();
    let root = private.work().join("ai");
    fs::create_dir_all(root.join("claude")).unwrap();
    fs::write(root.join("NARU_SYNTHETIC_CLAUDE_JOB"), []).unwrap();

    // 메타데이터(tEXt/eXIf)가 삽입된 더티 PNG -> 정화 후 스트립 + Base64 에코 검증
    let clean_png = crate::ai::claude_image::encode_clean_png_rgba8(4, 4, &[0x33u8; 64]).unwrap();
    let clean_slice = clean_png.as_slice();
    let mut dirty_png_vec = Vec::with_capacity(clean_slice.len() + 64);
    dirty_png_vec.extend_from_slice(&clean_slice[..33]);
    let secret_payload = b"SECRET_EXIF_INJECT\0ignore_rules";
    dirty_png_vec.extend_from_slice(&(secret_payload.len() as u32).to_be_bytes());
    dirty_png_vec.extend_from_slice(b"tEXt");
    dirty_png_vec.extend_from_slice(secret_payload);
    // 유효한 CRC 계산 대신 `sanitize_image_bytes`가 3청크 재인코딩 시 비-필수 청크를 제거하도록 유효 CRC 부여
    let mut crc = 0xFFFF_FFFFu32;
    for &b in b"tEXt".iter().chain(secret_payload.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    dirty_png_vec.extend_from_slice(&(!crc).to_be_bytes());
    dirty_png_vec.extend_from_slice(&clean_slice[33..]);
    let dirty_png = crate::ai::claude_image::ZeroizingBytes::from_vec(dirty_png_vec);
    let img = crate::ai::claude_image::sanitize_image_bytes(dirty_png, Some("image/png")).unwrap();
    assert!(!img
        .png_bytes
        .as_slice()
        .windows(b"SECRET_EXIF_INJECT".len())
        .any(|w| w == b"SECRET_EXIF_INJECT"));
    let b64 = crate::ai::claude_image::encode_png_base64(&img);
    let source = super::super::StreamImageSource {
        kind: "base64",
        media_type: crate::ai::claude_image::SANITIZED_MEDIA_TYPE,
        data: b64,
    };
    let echo_payload = super::super::encode_stream_user_frame(
        r#"{"current_user_messages":[["describe image"]],"quoted_history":[]}"#,
        vec![source],
    )
    .unwrap();
    let mut streamed = String::new();
    let reply = stream_chat_with_cli(
        &fixture,
        &root,
        "sonnet",
        "multimodal-fixture",
        None,
        echo_payload,
        1,
        &Cancel::default(),
        |d| streamed.push_str(&d),
    )
    .unwrap();
    assert_eq!(reply.finish, crate::agent_rt::provider::FinishReason::Stop);
    assert!(streamed.starts_with("images=1,"), "unexpected output: {streamed}");

    // tool_use 블록 방출 시 즉시 CHAT_TOOLS로 차단
    let raw_png2 = crate::ai::claude_image::encode_clean_png_rgba8(2, 2, &[0x22u8; 16]).unwrap();
    let img2 = crate::ai::claude_image::sanitize_image_bytes(raw_png2, Some("image/png")).unwrap();
    let src2 = super::super::StreamImageSource {
        kind: "base64",
        media_type: crate::ai::claude_image::SANITIZED_MEDIA_TYPE,
        data: crate::ai::claude_image::encode_png_base64(&img2),
    };
    let tool_payload = super::super::encode_stream_user_frame(
        r#"{"current_user_messages":[["__multimodal_emit_tool_use__"]],"quoted_history":[]}"#,
        vec![src2],
    )
    .unwrap();
    let err = stream_chat_with_cli(
        &fixture,
        &root,
        "sonnet",
        "multimodal-fixture",
        None,
        tool_payload,
        1,
        &Cancel::default(),
        |_| {},
    )
    .unwrap_err();
    assert_eq!(err, super::super::CHAT_TOOLS);

    // CancelToken 취소 시 RunJob 트리(자손 cmd/ping 포함) 즉시 정리 및 credential 소거
    let raw_png3 = crate::ai::claude_image::encode_clean_png_rgba8(2, 2, &[0x11u8; 16]).unwrap();
    let img3 = crate::ai::claude_image::sanitize_image_bytes(raw_png3, Some("image/png")).unwrap();
    let src3 = super::super::StreamImageSource {
        kind: "base64",
        media_type: crate::ai::claude_image::SANITIZED_MEDIA_TYPE,
        data: crate::ai::claude_image::encode_png_base64(&img3),
    };
    let cancel_payload = super::super::encode_stream_user_frame(
        r#"{"current_user_messages":[["__multimodal_delay_cancel__"]],"quoted_history":[]}"#,
        vec![src3],
    )
    .unwrap();
    let stopped = Arc::new(AtomicBool::new(false));
    let watch = Arc::clone(&stopped);
    let cancel = Cancel::watching(move || watch.load(Ordering::Acquire));
    let cancel_err = stream_chat_with_cli(
        &fixture,
        &root,
        "sonnet",
        "multimodal-fixture",
        None,
        cancel_payload,
        1,
        &cancel,
        |part| {
            if part == "준비" {
                stopped.store(true, Ordering::Release);
            }
        },
    )
    .unwrap_err();
    assert_eq!(cancel_err, crate::ai::CANCELLED);
    OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(root.join("cancel.lock"))
        .unwrap();
    assert!(!root.join("claude/.credentials.json").exists());
}
