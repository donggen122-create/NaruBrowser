//! Account-free console fixture. Build only for the ignored Windows bridge tests.
//! This binary never launches Claude, opens a profile, or uses the network.
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    fs::OpenOptions,
    io::{self, Read, Write},
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const NO_WINDOW: u32 = 0x0800_0000;
const TAB: &str = "t_32c2999e-6015-4264-af75-418073ed7609";

fn emit(value: Value) -> io::Result<()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &value)?;
    output.write_all(b"\n")?;
    output.flush()
}

fn decode_base64_std(s: &str) -> io::Result<Vec<u8>> {
    let bytes: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.is_empty() || bytes.len() % 4 != 0 {
        return Err(io::Error::other("invalid base64 length"));
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.chunks_exact(4) {
        let a = val(chunk[0]).ok_or_else(|| io::Error::other("bad b64 char"))?;
        let b = val(chunk[1]).ok_or_else(|| io::Error::other("bad b64 char"))?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        let c = if pad2 {
            0
        } else {
            val(chunk[2]).ok_or_else(|| io::Error::other("bad b64 char"))?
        };
        let d = if pad3 {
            0
        } else {
            val(chunk[3]).ok_or_else(|| io::Error::other("bad b64 char"))?
        };
        if pad2 && !pad3 {
            return Err(io::Error::other("bad b64 padding"));
        }
        out.push((a << 2) | (b >> 4));
        if !pad2 {
            out.push((b << 4) | (c >> 2));
        }
        if !pad3 {
            out.push((c << 6) | d);
        }
    }
    Ok(out)
}

fn png_crc32(kind: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in kind.iter().chain(data.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    crc ^ 0xFFFF_FFFF
}

fn verify_sanitized_png_3chunks(bytes: &[u8]) -> io::Result<()> {
    if bytes.len() < 33 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(io::Error::other("invalid sanitized png magic"));
    }
    let mut pos = 8usize;
    let mut ihdr = false;
    let mut idat = false;
    let mut iend = false;
    while pos < bytes.len() {
        if iend || pos + 12 > bytes.len() {
            return Err(io::Error::other("trailing or truncated png chunk"));
        }
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let kind: [u8; 4] = bytes[pos + 4..pos + 8]
            .try_into()
            .map_err(|_| io::Error::other("png chunk"))?;
        let data_end = pos
            .checked_add(8 + len)
            .and_then(|e| e.checked_add(4))
            .ok_or_else(|| io::Error::other("png overflow"))?;
        if data_end > bytes.len() {
            return Err(io::Error::other("png chunk out of bounds"));
        }
        let data = &bytes[pos + 8..pos + 8 + len];
        let crc = u32::from_be_bytes([
            bytes[pos + 8 + len],
            bytes[pos + 9 + len],
            bytes[pos + 10 + len],
            bytes[pos + 11 + len],
        ]);
        if png_crc32(&kind, data) != crc {
            return Err(io::Error::other("png crc mismatch"));
        }
        match &kind {
            b"IHDR" => {
                if ihdr || pos != 8 || len != 13 {
                    return Err(io::Error::other("png ihdr"));
                }
                ihdr = true;
            }
            b"IDAT" => {
                if !ihdr {
                    return Err(io::Error::other("png idat order"));
                }
                idat = true;
            }
            b"IEND" => {
                if !ihdr || !idat || len != 0 {
                    return Err(io::Error::other("png iend"));
                }
                iend = true;
            }
            _ => return Err(io::Error::other("unexpected png metadata chunk")),
        }
        pos = data_end;
    }
    if !iend || pos != bytes.len() {
        return Err(io::Error::other("png incomplete"));
    }
    Ok(())
}

struct ParsedStreamStdin {
    text: String,
    images: Vec<Vec<u8>>,
    raw_line: String,
}

fn verify_no_image_path_leak(args: &[OsString], system_text: &str) -> io::Result<()> {
    let mut prev_sys_file = false;
    for arg in args {
        let s = arg.to_string_lossy();
        if prev_sys_file {
            prev_sys_file = false;
            continue;
        }
        if s == "--system-prompt-file" {
            prev_sys_file = true;
            continue;
        }
        let lower = s.to_ascii_lowercase();
        if lower.contains("attachments\\")
            || lower.contains("attachments/")
            || lower.contains("secret-img")
            || lower.ends_with(".jpg")
            || lower.ends_with(".webp")
            || lower.ends_with(".png")
        {
            return Err(io::Error::other("image path leaked into cli args"));
        }
    }
    let sys_lower = system_text.to_ascii_lowercase();
    if sys_lower.contains("secret-img")
        || sys_lower.contains("attachments\\secret")
        || sys_lower.contains("attachments/secret")
    {
        return Err(io::Error::other("image path leaked into system prompt"));
    }
    Ok(())
}

fn read_stream_json_stdin(require_stream_json: bool) -> io::Result<ParsedStreamStdin> {
    let mut raw = String::new();
    io::stdin().read_to_string(&mut raw)?;
    if !require_stream_json {
        return Ok(ParsedStreamStdin {
            text: raw.clone(),
            images: Vec::new(),
            raw_line: raw,
        });
    }
    let lines: Vec<&str> = raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    if lines.len() != 1 {
        return Err(io::Error::other("expected single ndjson line on stdin"));
    }
    let frame: Value =
        serde_json::from_str(lines[0]).map_err(|_| io::Error::other("invalid stdin ndjson"))?;
    if frame["type"] != "user" || frame["message"]["role"] != "user" {
        return Err(io::Error::other("invalid stdin user envelope"));
    }
    let blocks = frame["message"]["content"]
        .as_array()
        .ok_or_else(|| io::Error::other("missing stdin content blocks"))?;
    let mut text = None;
    let mut images = Vec::new();
    for block in blocks {
        match block["type"].as_str() {
            Some("text") => {
                if text.is_some() {
                    return Err(io::Error::other("duplicate text block"));
                }
                text = block["text"].as_str().map(str::to_owned);
            }
            Some("image") => {
                if block["source"]["type"] != "base64"
                    || block["source"]["media_type"] != "image/png"
                {
                    return Err(io::Error::other("invalid image source metadata"));
                }
                let data = block["source"]["data"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("missing image base64"))?;
                let decoded = decode_base64_std(data)?;
                verify_sanitized_png_3chunks(&decoded)?;
                images.push(decoded);
            }
            _ => return Err(io::Error::other("disallowed stdin block type")),
        }
    }
    Ok(ParsedStreamStdin {
        text: text.ok_or_else(|| io::Error::other("missing stdin text"))?,
        images,
        raw_line: lines[0].to_owned(),
    })
}

fn frame(reader: &mut impl Read) -> io::Result<Value> {
    let mut bytes = Vec::new();
    loop {
        let mut byte = [0];
        reader.read_exact(&mut byte)?;
        if byte[0] == b'\n' {
            return serde_json::from_slice(&bytes).map_err(io::Error::other);
        }
        if bytes.len() == 512 * 1024 {
            return Err(io::Error::other("fixture frame limit"));
        }
        bytes.push(byte[0]);
    }
}

fn send(writer: &mut impl Write, value: Value) -> io::Result<()> {
    // Split UTF-8 and JSON boundaries to exercise the companion's line decoder.
    let mut bytes = serde_json::to_vec(&value)?;
    bytes.push(b'\n');
    for chunk in bytes.chunks(3) {
        writer.write_all(chunk)?;
    }
    writer.flush()
}

fn park() -> ! {
    loop {
        thread::sleep(Duration::from_secs(1));
    }
}

fn wait(child: &mut Child) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other("fixture companion exit"))
            };
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other("fixture companion timeout"));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn raw_peer(mode: &str, server: &Value) -> io::Result<()> {
    let pipe_name = server["args"][1]
        .as_str()
        .ok_or_else(|| io::Error::other("fixture pipe"))?;
    let mut pipe = OpenOptions::new()
        .access_mode(0x0010_0083) // read/write data, read attributes, synchronize
        .custom_flags(0x0011_0000) // SQOS present + identification
        .open(pipe_name)?;
    let token = std::env::var("NARU_MCP_TOKEN").map_err(io::Error::other)?;
    if token.len() != 64 {
        return Err(io::Error::other("fixture capability length"));
    }
    let mut hello = [0u8; 40];
    hello[..8].copy_from_slice(b"NARUMCP1");
    for (index, pair) in token.as_bytes().chunks_exact(2).enumerate() {
        let text = std::str::from_utf8(pair).map_err(io::Error::other)?;
        hello[index + 8] = u8::from_str_radix(text, 16).map_err(io::Error::other)?;
    }
    if mode == "wrong-token" {
        hello[8] ^= 1;
    }
    let _ = pipe.write_all(&hello);
    if mode == "outside-job" || mode == "wrong-token" {
        // The test must explicitly reap an outside-job process. Bridge cleanup
        // is forbidden from touching it; remaining alive is an assertion.
        park();
    }
    let mut ack = [0; 8];
    pipe.read_exact(&mut ack)?;
    if &ack != b"NARUOK01" {
        return Err(io::Error::other("fixture handshake"));
    }
    pipe.write_all(&32u32.to_le_bytes())?;
    pipe.write_all(b"{\"")?; // Deliberately incomplete length-framed body.
    emit(json!({"fixture":"partial"}))?;
    park();
}

fn text_chat(args: &[OsString]) -> io::Result<()> {
    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| io::Error::other("fixture config"))?;
    let root = config
        .parent()
        .ok_or_else(|| io::Error::other("fixture root"))?;
    if !root.join("NARU_SYNTHETIC_CLAUDE_JOB").is_file() {
        return Err(io::Error::other("synthetic profile required"));
    }
    if args
        .windows(2)
        .any(|pair| pair[0] == "auth" && pair[1] == "status")
    {
        return emit(json!({
            "loggedIn":true, "authMethod":"claude.ai", "subscriptionType":"pro",
            "configDirectory":config
        }));
    }
    let value = |name: &str| {
        args.windows(2)
            .find(|pair| pair[0] == name)
            .map(|pair| &pair[1])
    };
    let prompt =
        value("--system-prompt-file").ok_or_else(|| io::Error::other("fixture prompt path"))?;
    let system = std::fs::read_to_string(prompt)?;
    let has_stream_json = value("--input-format") == Some(&OsString::from("stream-json"));
    if has_stream_json {
        if ![
            "--safe-mode",
            "--no-chrome",
            "--print",
            "--include-partial-messages",
            "--verbose",
            "--strict-mcp-config",
            "--disable-slash-commands",
            "--restricted",
            "--no-session-persistence",
        ]
        .iter()
        .all(|flag| args.iter().any(|arg| arg == *flag))
            || value("--output-format") != Some(&OsString::from("stream-json"))
            || value("--setting-sources") != Some(&OsString::from(""))
            || value("--tools") != Some(&OsString::from(""))
            || value("--mcp-config") != Some(&OsString::from(r#"{"mcpServers":{}}"#))
            || value("--permission-mode") != Some(&OsString::from("dontAsk"))
            || value("--permission-prompts") != Some(&OsString::from("none"))
            || value("--max-turns") != Some(&OsString::from("1"))
        {
            return Err(io::Error::other("chat CLI hardening invariant failed"));
        }
        verify_no_image_path_leak(args, &system)?;
    }
    let s2_recovery = root.join("NARU_SYNTHETIC_CLAUDE_S2_RECOVERY").is_file();
    if s2_recovery {
        if !system.contains("quoted_history") || value("--tools") != Some(&OsString::new()) {
            return Err(io::Error::other("s2 recovery prompt or tool set"));
        }
        let parsed = read_stream_json_stdin(has_stream_json)?;
        let body: Value = serde_json::from_str(&parsed.text)?;
        let history = body["quoted_history"]
            .as_array()
            .ok_or_else(|| io::Error::other("s2 recovery quoted_history"))?;
        let has_unknown_receipt = history.iter().any(|entry| {
            entry["role"] == "tool_result"
                && entry["is_error"] == true
                && entry["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|t| {
                        t.contains("Effect::Unknown") && t.contains("재실행하지 않았습니다")
                    })
        });
        if !has_unknown_receipt {
            return Err(io::Error::other("s2 recovery missing Effect::Unknown receipt"));
        }
        emit(json!({"type":"system","subtype":"init","tools":[],"mcp_servers":[]}))?;
        return emit(json!({
            "type":"result",
            "subtype":"success",
            "is_error":false,
            "result":"크래시 복구 완료: 상태 변경 도구를 재실행하지 않았습니다.",
            "terminal_reason":"completed",
            "stop_reason":"end_turn",
            "permission_denials":[]
        }));
    }
    let multimodal_test = system.contains("multimodal-fixture");
    let recovery = system.starts_with("합성 복구\n\n") && system.contains("quoted_history");
    if (!recovery && !multimodal_test && system != "합성 지침")
        || value("--tools") != Some(&OsString::new())
    {
        return Err(io::Error::other("fixture prompt or tool set"));
    }
    let parsed = read_stream_json_stdin(has_stream_json)?;
    let input = parsed.text;
    emit(json!({"type":"system","subtype":"init","tools":[],"mcp_servers":[]}))?;
    if !parsed.images.is_empty() || multimodal_test {
        let body: Value = serde_json::from_str(&input)?;
        let prompt_str = body["current_user_messages"]
            .as_array()
            .and_then(|a| a.last())
            .and_then(|a| a.as_array())
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .unwrap_or_default();
        if prompt_str == "__multimodal_emit_tool_use__" {
            emit(json!({
                "type":"stream_event",
                "event":{"type":"content_block_start","content_block":{"type":"tool_use"}}
            }))?;
            return Ok(());
        }
        if prompt_str == "__multimodal_delay_cancel__" {
            let _held = OpenOptions::new()
                .create_new(true)
                .write(true)
                .share_mode(0)
                .open(root.join("cancel.lock"))?;
            let _child = Command::new("cmd")
                .args(["/C", "ping -n 30 127.0.0.1 >NUL"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(NO_WINDOW)
                .spawn()?;
            emit(
                json!({"type":"stream_event","event":{"type":"content_block_delta",
                "delta":{"type":"text_delta","text":"준비"}}}),
            )?;
            park();
        }
        let img_summary = format!(
            "images={},bytes={:?}",
            parsed.images.len(),
            parsed.images.iter().map(Vec::len).collect::<Vec<_>>()
        );
        // Claude CLI --verbose user echo 시뮬레이션 (큰 Base64 포함 가능)
        if !parsed.images.is_empty() {
            let _ = emit(serde_json::from_str(&parsed.raw_line)?);
        }
        emit(
            json!({"type":"stream_event","event":{"type":"content_block_delta",
            "delta":{"type":"text_delta","text":img_summary}}}),
        )?;
        return emit(
            json!({"type":"result","subtype":"success","is_error":false,"result":img_summary,
            "terminal_reason":"completed","stop_reason":"end_turn","permission_denials":[]}),
        );
    }
    if input == "취소" {
        let _held = OpenOptions::new()
            .create_new(true)
            .write(true)
            .share_mode(0)
            .open(root.join("cancel.lock"))?;
        emit(
            json!({"type":"stream_event","event":{"type":"content_block_delta",
            "delta":{"type":"text_delta","text":"준비"}}}),
        )?;
        park();
    }
    if recovery {
        let body: Value = serde_json::from_str(&input)?;
        if body["current_user_messages"] != json!([["원래 질문"]])
            || body["quoted_history"]
                != json!([
                    {"role":"assistant","content":[{"type":"tool_call","id":"saved","name":"write_file","arguments":{}}]},
                    {"role":"tool_result","call_id":"saved","name":"write_file","content":["거절됨"],"is_error":true}
                ])
        {
            return Err(io::Error::other("fixture receipt or current user changed"));
        }
    } else if input != "합성 입력" {
        return Err(io::Error::other("fixture input"));
    }
    emit(
        json!({"type":"result","subtype":"success","is_error":false,"result":"응답",
        "terminal_reason":"completed","stop_reason":"end_turn","permission_denials":[]}),
    )
}

fn companion(server: &Value) -> io::Result<(Child, ChildStdin, ChildStdout)> {
    let helper = server["command"]
        .as_str()
        .ok_or_else(|| io::Error::other("fixture helper"))?;
    let helper_args = server["args"]
        .as_array()
        .ok_or_else(|| io::Error::other("fixture helper args"))?;
    let mut child = Command::new(helper)
        .args(
            helper_args
                .iter()
                .map(|arg| arg.as_str().unwrap_or_default()),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(NO_WINDOW)
        .spawn()?;
    let input = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("fixture stdin"))?;
    let output = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("fixture stdout"))?;
    Ok((child, input, output))
}

fn discover(input: &mut ChildStdin, output: &mut ChildStdout) -> io::Result<Value> {
    discover_expected(input, output, &["list_tabs", "inspect_tab"])
}

fn discover_expected(
    input: &mut ChildStdin,
    output: &mut ChildStdout,
    expected: &[&str],
) -> io::Result<Value> {
    send(
        input,
        json!({"jsonrpc":"2.0", "id":0, "method":"initialize", "params":{
            "protocolVersion":"2025-11-25", "capabilities":{}, "clientInfo":{"name":"fixture-한글", "version":"1"}
        }}),
    )?;
    let initialized = frame(output)?;
    if initialized["id"] != 0 || initialized["result"]["protocolVersion"] != "2025-11-25" {
        return Err(io::Error::other("fixture initialize"));
    }
    send(
        input,
        json!({"jsonrpc":"2.0", "method":"notifications/initialized"}),
    )?;
    send(
        input,
        json!({"jsonrpc":"2.0", "id":1, "method":"tools/list"}),
    )?;
    let listed = frame(output)?;
    let tools = listed["result"]["tools"]
        .as_array()
        .ok_or_else(|| io::Error::other("fixture tools"))?;
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap_or_default())
        .collect();
    if listed["id"] != 1 || names != expected {
        return Err(io::Error::other("fixture exact tools"));
    }
    Ok(listed["result"]["tools"].clone())
}

fn scoped_call(
    input: &mut ChildStdin,
    output: &mut ChildStdout,
    rpc_id: Value,
    provider_id: &str,
    name: &str,
    arguments: Value,
) -> io::Result<Value> {
    let message_id = format!("msg-{provider_id}");
    let provider_name = format!("mcp__naru_browser__{name}");
    stream_event(json!({"type":"message_start","message":{"id":message_id,"role":"assistant"}}))?;
    stream_event(json!({"type":"content_block_start","index":0,
        "content_block":{"type":"tool_use","id":provider_id,"name":provider_name}}))?;
    send(
        input,
        json!({
            "jsonrpc":"2.0", "id":rpc_id, "method":"tools/call", "params":{
                "name":name, "arguments":arguments, "_meta":{"claudecode/toolUseId":provider_id}
            }
        }),
    )?;
    emit(
        json!({"type":"assistant","message":{"id":message_id,"content":[{
            "type":"tool_use","id":provider_id,"name":provider_name,"input":arguments
        }]}}),
    )?;
    stream_event(json!({"type":"content_block_stop","index":0}))?;
    stream_event(json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}))?;
    stream_event(json!({"type":"message_stop"}))?;
    let reply = frame(output)?;
    if reply["jsonrpc"] != "2.0" || reply["id"] != rpc_id {
        return Err(io::Error::other("scoped MCP reply ID"));
    }
    emit(json!({"type":"user","message":{"content":[{
        "type":"tool_result","tool_use_id":provider_id,"content":reply["result"]["content"]
    }]}}))?;
    Ok(reply["result"].clone())
}

fn stream_event(event: Value) -> io::Result<()> {
    emit(json!({"type":"stream_event","event":event}))
}

fn parse_tool_payload(reply: &Value) -> io::Result<Value> {
    let text = reply["content"][0]["text"]
        .as_str()
        .ok_or_else(|| io::Error::other("scoped tool payload text"))?;
    serde_json::from_str(text).map_err(io::Error::other)
}

fn finish_scoped_stream(
    mut child: Child,
    input: ChildStdin,
    text: &str,
    stop: &str,
) -> io::Result<()> {
    stream_event(json!({"type":"message_start","message":{"id":"msg-end","role":"assistant"}}))?;
    stream_event(json!({"type":"content_block_delta","delta":{"type":"text_delta","text":text}}))?;
    stream_event(json!({"type":"message_delta","delta":{"stop_reason":stop}}))?;
    stream_event(json!({"type":"message_stop"}))?;
    emit(
        json!({"type":"result","subtype":"success","is_error":false,"result":text,
            "terminal_reason":"completed","stop_reason":stop,"permission_denials":[],
            "usage":{"input_tokens":10,"output_tokens":4,"cache_read_input_tokens":2}}),
    )?;
    drop(input);
    wait(&mut child)
}

fn scoped_s2(args: &[OsString], root: &std::path::Path) -> io::Result<()> {
    let value = |name: &str| {
        args.windows(2)
            .find(|pair| pair[0] == name)
            .and_then(|pair| pair[1].to_str())
    };
    const EXPECTED_ALLOWED: &str = "mcp__naru_browser__list_tabs,mcp__naru_browser__inspect_tab,mcp__naru_browser__open_tab,mcp__naru_browser__navigate,mcp__naru_browser__click,mcp__naru_browser__fill,mcp__naru_browser__scroll,mcp__naru_browser__press_key,mcp__naru_browser__select_option,mcp__naru_browser__drag_and_drop,mcp__naru_browser__repl,mcp__naru_browser__read_file,mcp__naru_browser__list_dir,mcp__naru_browser__write_file,mcp__naru_browser__edit_file,mcp__naru_browser__subagent,mcp__naru_browser__subagent_wait,mcp__naru_browser__run_project_command";
    if !root.join("NARU_SYNTHETIC_CLAUDE_JOB").is_file()
        || std::env::var("MCP_TOOL_TIMEOUT").as_deref() != Ok("220000")
        || value("--tools") != Some("")
        || value("--setting-sources") != Some("")
        || value("--allowedTools") != Some(EXPECTED_ALLOWED)
        || value("--system-prompt").is_some()
        || ![
            "--strict-mcp-config",
            "--restricted",
            "--no-chrome",
            "--disable-slash-commands",
            "--no-session-persistence",
        ]
        .iter()
        .all(|flag| args.iter().any(|arg| arg == *flag))
    {
        return Err(io::Error::other("s2 scoped CLI permissions"));
    }
    let system = std::fs::read_to_string(
        value("--system-prompt-file").ok_or_else(|| io::Error::other("s2 scoped rules file"))?,
    )?;
    if !system.contains(
        "Prefer structured browser tools first and use repl only when multi-step DOM queries or session artifact operations require it;",
    ) || !system.contains("Reply to current_user_messages")
    {
        return Err(io::Error::other("s2 scoped rules content"));
    }
    let config: Value = serde_json::from_str(
        value("--mcp-config").ok_or_else(|| io::Error::other("s2 scoped server config"))?,
    )?;
    let servers = config["mcpServers"]
        .as_object()
        .ok_or_else(|| io::Error::other("s2 scoped servers"))?;
    if servers.len() != 1 {
        return Err(io::Error::other("s2 scoped server count"));
    }
    if value("--input-format") != Some("stream-json") {
        return Err(io::Error::other("missing stream-json input format"));
    }
    let system = value("--system-prompt-file")
        .map(std::fs::read_to_string)
        .transpose()?
        .unwrap_or_default();
    let parsed_stdin = read_stream_json_stdin(true)?;
    verify_no_image_path_leak(args, &system)?;
    let user = parsed_stdin.text;
    let body: Value = serde_json::from_str(&user)?;
    let prompt_text = body["current_user_messages"]
        .as_array()
        .and_then(|arr| arr.last())
        .and_then(|arr| arr.as_array())
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    let (child, mut input, mut output) = companion(&servers["naru_browser"])?;
    discover_expected(
        &mut input,
        &mut output,
        &[
            "list_tabs",
            "inspect_tab",
            "open_tab",
            "navigate",
            "click",
            "fill",
            "scroll",
            "press_key",
            "select_option",
            "drag_and_drop",
            "repl",
            "read_file",
            "list_dir",
            "write_file",
            "edit_file",
            "subagent",
            "subagent_wait",
            "run_project_command",
        ],
    )?;
    emit(json!({
        "type":"system",
        "subtype":"init",
        "plugins":[],
        "mcp_servers":[{"name":"naru_browser","status":"connected"}],
        "tools":[
            "mcp__naru_browser__list_tabs",
            "mcp__naru_browser__inspect_tab",
            "mcp__naru_browser__open_tab",
            "mcp__naru_browser__navigate",
            "mcp__naru_browser__click",
            "mcp__naru_browser__fill",
            "mcp__naru_browser__scroll",
            "mcp__naru_browser__press_key",
            "mcp__naru_browser__select_option",
            "mcp__naru_browser__drag_and_drop",
            "mcp__naru_browser__repl",
            "mcp__naru_browser__read_file",
            "mcp__naru_browser__list_dir",
            "mcp__naru_browser__write_file",
            "mcp__naru_browser__edit_file",
            "mcp__naru_browser__subagent",
            "mcp__naru_browser__subagent_wait",
            "mcp__naru_browser__run_project_command"
        ]
    }))?;

    let list_first_tab =
        |input: &mut ChildStdin, output: &mut ChildStdout, tag: &str| -> io::Result<(String, String)> {
            let reply = scoped_call(
                input,
                output,
                json!(format!("rpc-{tag}-list")),
                &format!("toolu-{tag}-list"),
                "list_tabs",
                json!({}),
            )?;
            let payload = parse_tool_payload(&reply)?;
            if reply["isError"] != false || payload["status"] != "ok" {
                return Err(io::Error::other("s2 list_tabs failed"));
            }
            let tab = payload["data"]["tabs"]
                .as_array()
                .and_then(|t| t.first())
                .ok_or_else(|| io::Error::other("s2 empty tabs"))?;
            let tab_ref = tab["tab_ref"]
                .as_str()
                .ok_or_else(|| io::Error::other("s2 tab_ref"))?
                .to_owned();
            let doc_ref = tab["document_ref"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            Ok((tab_ref, doc_ref))
        };

    let inspect_nodes = |input: &mut ChildStdin,
                         output: &mut ChildStdout,
                         tag: &str,
                         tab_ref: &str|
     -> io::Result<(String, Vec<Value>)> {
        let reply = scoped_call(
            input,
            output,
            json!(format!("rpc-{tag}-inspect")),
            &format!("toolu-{tag}-inspect"),
            "inspect_tab",
            json!({"tab_ref": tab_ref}),
        )?;
        let payload = parse_tool_payload(&reply)?;
        if reply["isError"] != false || payload["status"] != "ok" {
            return Err(io::Error::other("s2 inspect_tab failed"));
        }
        let snap_ref = payload["data"]["snapshot_ref"]
            .as_str()
            .ok_or_else(|| io::Error::other("s2 snapshot_ref"))?
            .to_owned();
        let nodes = payload["data"]["nodes"]
            .as_array()
            .ok_or_else(|| io::Error::other("s2 nodes"))?
            .clone();
        Ok((snap_ref, nodes))
    };

    match prompt_text.as_str() {
        "S2 전체 도구 왕복" => {
            let (tab_ref, doc_ref) = list_first_tab(&mut input, &mut output, "s2-all")?;
            let (snap1, nodes1) = inspect_nodes(&mut input, &mut output, "s2-1", &tab_ref)?;
            let fill_node = nodes1
                .iter()
                .find(|n| matches!(n["role"].as_str(), Some("searchbox" | "textbox")))
                .and_then(|n| n["node_ref"].as_str())
                .ok_or_else(|| io::Error::other("s2 fill node_ref"))?;
            let fill_reply = scoped_call(
                &mut input,
                &mut output,
                json!("rpc-s2-fill"),
                "toolu-s2-fill",
                "fill",
                json!({
                    "tab_ref": tab_ref,
                    "snapshot_ref": snap1,
                    "node_ref": fill_node,
                    "text": "나루 S2 검색어"
                }),
            )?;
            let fill_data = parse_tool_payload(&fill_reply)?;
            if fill_reply["isError"] != false
                || fill_data["status"] != "ok"
                || fill_data["data"]["filled"] != true
            {
                return Err(io::Error::other("s2 fill check"));
            }

            let (snap2, nodes2) = inspect_nodes(&mut input, &mut output, "s2-2", &tab_ref)?;
            let btn_node = nodes2
                .iter()
                .find(|n| n["role"].as_str() == Some("button"))
                .and_then(|n| n["node_ref"].as_str())
                .ok_or_else(|| io::Error::other("s2 button node_ref"))?;
            let click_reply = scoped_call(
                &mut input,
                &mut output,
                json!("rpc-s2-click"),
                "toolu-s2-click",
                "click",
                json!({
                    "tab_ref": tab_ref,
                    "snapshot_ref": snap2,
                    "node_ref": btn_node
                }),
            )?;
            let click_data = parse_tool_payload(&click_reply)?;
            if click_reply["isError"] != false
                || click_data["status"] != "ok"
                || click_data["data"]["clicked"] != true
            {
                return Err(io::Error::other("s2 click check"));
            }

            let (snap3, _) = inspect_nodes(&mut input, &mut output, "s2-3", &tab_ref)?;
            let scroll_reply = scoped_call(
                &mut input,
                &mut output,
                json!("rpc-s2-scroll"),
                "toolu-s2-scroll",
                "scroll",
                json!({
                    "tab_ref": tab_ref,
                    "snapshot_ref": snap3,
                    "direction": "down",
                    "pixels": 320
                }),
            )?;
            let scroll_data = parse_tool_payload(&scroll_reply)?;
            if scroll_reply["isError"] != false
                || scroll_data["status"] != "ok"
                || scroll_data["data"]["scrolled"] != true
            {
                return Err(io::Error::other("s2 scroll check"));
            }

            let nav_reply = scoped_call(
                &mut input,
                &mut output,
                json!("rpc-s2-nav"),
                "toolu-s2-nav",
                "navigate",
                json!({
                    "tab_ref": tab_ref,
                    "document_ref": doc_ref,
                    "url": "https://example.test/next?secret=1"
                }),
            )?;
            let nav_data = parse_tool_payload(&nav_reply)?;
            if nav_reply["isError"] != false
                || nav_data["status"] != "ok"
                || nav_data["data"]["url"] != "https://example.test/next"
            {
                return Err(io::Error::other("s2 navigate check"));
            }

            let open_reply = scoped_call(
                &mut input,
                &mut output,
                json!("rpc-s2-open"),
                "toolu-s2-open",
                "open_tab",
                json!({"url": "https://example.test/opened?token=2"}),
            )?;
            let open_data = parse_tool_payload(&open_reply)?;
            if open_reply["isError"] != false
                || open_data["status"] != "ok"
                || open_data["data"]["url"] != "https://example.test/opened"
            {
                return Err(io::Error::other("s2 open_tab check"));
            }

            let repl_reply = scoped_call(
                &mut input,
                &mut output,
                json!("rpc-s2-repl"),
                "toolu-s2-repl",
                "repl",
                json!({"code": "console.log('s2 repl ok');"}),
            )?;
            let repl_data = parse_tool_payload(&repl_reply)?;
            if repl_reply["isError"] != false
                || repl_data["status"] != "ok"
                || !repl_data["data"]["repl_output"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("s2 repl ok")
            {
                return Err(io::Error::other("s2 repl check"));
            }

            finish_scoped_stream(child, input, "S2 8종 도구 왕복 완료", "end_turn")
        }
        "S2 거절 및 만료" => {
            let (tab_ref, _) = list_first_tab(&mut input, &mut output, "s2-dm")?;
            let (snap_ref, nodes) = inspect_nodes(&mut input, &mut output, "s2-dm", &tab_ref)?;
            let btn_node = nodes
                .iter()
                .find(|n| n["role"].as_str() == Some("button"))
                .and_then(|n| n["node_ref"].as_str())
                .ok_or_else(|| io::Error::other("s2-dm button node_ref"))?;

            let denied_click = scoped_call(
                &mut input,
                &mut output,
                json!("rpc-s2-deny-click"),
                "toolu-s2-deny-click",
                "click",
                json!({
                    "tab_ref": tab_ref,
                    "snapshot_ref": snap_ref,
                    "node_ref": btn_node
                }),
            )?;
            let denied_data = parse_tool_payload(&denied_click)?;
            if denied_click["isError"] != true
                || denied_data["status"] != "denied"
                || denied_data["error"]["code"] != "user_denied"
                || denied_data["effect"] != "none"
            {
                return Err(io::Error::other("s2 user_denied check"));
            }

            let expired_scroll = scoped_call(
                &mut input,
                &mut output,
                json!("rpc-s2-expire-scroll"),
                "toolu-s2-expire-scroll",
                "scroll",
                json!({
                    "tab_ref": tab_ref,
                    "snapshot_ref": snap_ref,
                    "direction": "down",
                    "pixels": 200
                }),
            )?;
            let expired_data = parse_tool_payload(&expired_scroll)?;
            if expired_scroll["isError"] != true
                || expired_data["status"] != "denied"
                || expired_data["error"]["code"] != "approval_expired"
                || expired_data["effect"] != "none"
            {
                return Err(io::Error::other("s2 approval_expired check"));
            }

            finish_scoped_stream(child, input, "거절 및 만료 수렴 확인", "end_turn")
        }
        "S2 승인 취소" => {
            let _ = scoped_call(
                &mut input,
                &mut output,
                json!("rpc-s2-cancel-list"),
                "toolu-s2-cancel-list",
                "list_tabs",
                json!({}),
            )?;
            finish_scoped_stream(child, input, "취소됨", "end_turn")
        }
        "S2 승인 대기 중 변조" => {
            let (tab_ref, _) = list_first_tab(&mut input, &mut output, "s2-stale")?;
            let (snap_ref, nodes) = inspect_nodes(&mut input, &mut output, "s2-stale", &tab_ref)?;
            let btn_node = nodes
                .iter()
                .find(|n| n["role"].as_str() == Some("button"))
                .and_then(|n| n["node_ref"].as_str())
                .ok_or_else(|| io::Error::other("s2-stale button node_ref"))?;

            let stale_click = scoped_call(
                &mut input,
                &mut output,
                json!("rpc-s2-stale-click"),
                "toolu-s2-stale-click",
                "click",
                json!({
                    "tab_ref": tab_ref,
                    "snapshot_ref": snap_ref,
                    "node_ref": btn_node
                }),
            )?;
            let stale_data = parse_tool_payload(&stale_click)?;
            if stale_click["isError"] != true
                || stale_data["status"] != "error"
                || stale_data["error"]["code"] != "stale_target"
                || stale_data["effect"] != "none"
            {
                return Err(io::Error::other("s2 stale_target check"));
            }

            finish_scoped_stream(child, input, "Stage 2 변조 차단 확인", "end_turn")
        }
        "S2 비밀번호 차단" => {
            let (tab_ref, _) = list_first_tab(&mut input, &mut output, "s2-pw")?;
            let (snap_ref, nodes) = inspect_nodes(&mut input, &mut output, "s2-pw", &tab_ref)?;
            let pw_node = nodes
                .first()
                .and_then(|n| n["node_ref"].as_str())
                .ok_or_else(|| io::Error::other("s2-pw node_ref"))?;

            let pw_fill = scoped_call(
                &mut input,
                &mut output,
                json!("rpc-s2-pw-fill"),
                "toolu-s2-pw-fill",
                "fill",
                json!({
                    "tab_ref": tab_ref,
                    "snapshot_ref": snap_ref,
                    "node_ref": pw_node,
                    "text": "top_secret_pw"
                }),
            )?;
            let pw_data = parse_tool_payload(&pw_fill)?;
            if pw_fill["isError"] != true
                || pw_data["status"] != "denied"
                || pw_data["error"]["code"] != "scope_denied"
                || pw_data["effect"] != "none"
            {
                return Err(io::Error::other("s2 password scope_denied check"));
            }

            finish_scoped_stream(child, input, "민감 필드 즉시 차단 확인", "end_turn")
        }
        _ => Err(io::Error::other("unknown s2 prompt")),
    }
}

fn scoped_codex_tools(args: &[OsString], root: &std::path::Path) -> io::Result<()> {
    let value = |name: &str| {
        args.windows(2)
            .find(|pair| pair[0] == name)
            .and_then(|pair| pair[1].to_str())
    };
    const EXPECTED_TOOLS: &[&str] = &[
        "list_tabs",
        "inspect_tab",
        "open_tab",
        "navigate",
        "click",
        "fill",
        "scroll",
        "press_key",
        "select_option",
        "drag_and_drop",
        "repl",
        "read_file",
        "list_dir",
        "write_file",
        "edit_file",
        "subagent",
        "subagent_wait",
        "run_project_command",
        "ext__github__list_issues",
        "ext__github__create_issue",
    ];
    let expected_prefixed: Vec<String> = EXPECTED_TOOLS
        .iter()
        .map(|name| format!("mcp__naru_browser__{name}"))
        .collect();
    let expected_allowed = expected_prefixed.join(",");
    if !root.join("NARU_SYNTHETIC_CLAUDE_JOB").is_file()
        || std::env::var("MCP_TOOL_TIMEOUT").as_deref() != Ok("220000")
        || value("--tools") != Some("")
        || value("--setting-sources") != Some("")
        || value("--allowedTools") != Some(expected_allowed.as_str())
        || value("--system-prompt").is_some()
        || ![
            "--strict-mcp-config",
            "--restricted",
            "--no-chrome",
            "--disable-slash-commands",
            "--no-session-persistence",
        ]
        .iter()
        .all(|flag| args.iter().any(|arg| arg == *flag))
    {
        return Err(io::Error::other("codex tools CLI permissions"));
    }
    let system = std::fs::read_to_string(
        value("--system-prompt-file").ok_or_else(|| io::Error::other("codex tools rules file"))?,
    )?;
    if !system.contains("Reply to current_user_messages") {
        return Err(io::Error::other("codex tools rules content"));
    }
    let config: Value = serde_json::from_str(
        value("--mcp-config").ok_or_else(|| io::Error::other("codex tools server config"))?,
    )?;
    let servers = config["mcpServers"]
        .as_object()
        .ok_or_else(|| io::Error::other("codex tools servers"))?;
    if servers.len() != 1 {
        return Err(io::Error::other("codex tools server count"));
    }
    if value("--input-format") != Some("stream-json") {
        return Err(io::Error::other("missing stream-json input format"));
    }
    let system = value("--system-prompt-file")
        .map(std::fs::read_to_string)
        .transpose()?
        .unwrap_or_default();
    let parsed_stdin = read_stream_json_stdin(true)?;
    verify_no_image_path_leak(args, &system)?;
    let user = parsed_stdin.text;
    let body: Value = serde_json::from_str(&user)?;
    let prompt_text = body["current_user_messages"]
        .as_array()
        .and_then(|arr| arr.last())
        .and_then(|arr| arr.as_array())
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .unwrap_or_default();
    if prompt_text != "Codex Item 3 워크스페이스+외부MCP 왕복" {
        return Err(io::Error::other("codex tools user prompt"));
    }

    let (child, mut input, mut output) = companion(&servers["naru_browser"])?;
    discover_expected(&mut input, &mut output, EXPECTED_TOOLS)?;
    emit(json!({
        "type":"system",
        "subtype":"init",
        "plugins":[],
        "mcp_servers":[{"name":"naru_browser","status":"connected"}],
        "tools": expected_prefixed
    }))?;

    let read_reply = scoped_call(
        &mut input,
        &mut output,
        json!("rpc-codex-read"),
        "toolu-codex-read",
        "read_file",
        json!({"path": "codex-note.txt"}),
    )?;
    let read_data = parse_tool_payload(&read_reply)?;
    let read_text = read_data["data"]["repl_output"]
        .as_str()
        .unwrap_or_default();
    if read_reply["isError"] != false
        || read_data["status"] != "ok"
        || !read_text.contains("codex-item3-workspace-content")
    {
        return Err(io::Error::other("codex tools read_file payload"));
    }

    let mcp_reply = scoped_call(
        &mut input,
        &mut output,
        json!("rpc-codex-mcp"),
        "toolu-codex-mcp",
        "ext__github__list_issues",
        json!({"repo": "naru/browser"}),
    )?;
    let mcp_data = parse_tool_payload(&mcp_reply)?;
    let mcp_text = mcp_data["data"]["repl_output"]
        .as_str()
        .unwrap_or_default();
    if mcp_reply["isError"] != false
        || mcp_data["status"] != "ok"
        || !mcp_text.contains("외부 MCP 서버가 반환한 비신뢰 데이터")
        || !mcp_text.contains("issue #42")
        || mcp_text.contains("ghp_super_secret_token_999")
    {
        return Err(io::Error::other("codex tools ext_mcp payload"));
    }

    finish_scoped_stream(child, input, "Codex Item 3 도구 왕복 완료", "end_turn")
}

fn scoped_guard_stream(args: &[OsString], root: &std::path::Path) -> io::Result<()> {
    let value = |name: &str| {
        args.windows(2)
            .find(|pair| pair[0] == name)
            .and_then(|pair| pair[1].to_str())
    };
    const EXPECTED_TOOLS: &[&str] = &[
        "list_tabs",
        "inspect_tab",
        "open_tab",
        "navigate",
        "click",
        "fill",
        "scroll",
        "press_key",
        "select_option",
        "drag_and_drop",
        "repl",
        "read_file",
        "list_dir",
        "write_file",
        "edit_file",
        "subagent",
        "subagent_wait",
        "run_project_command",
    ];
    let expected_prefixed: Vec<String> = EXPECTED_TOOLS
        .iter()
        .map(|name| format!("mcp__naru_browser__{name}"))
        .collect();
    let expected_allowed = expected_prefixed.join(",");
    if !root.join("NARU_SYNTHETIC_CLAUDE_JOB").is_file()
        || std::env::var("MCP_TOOL_TIMEOUT").as_deref() != Ok("220000")
        || value("--tools") != Some("")
        || value("--setting-sources") != Some("")
        || value("--allowedTools") != Some(expected_allowed.as_str())
        || value("--system-prompt").is_some()
    {
        return Err(io::Error::other("guard stream CLI permissions"));
    }
    let config: Value = serde_json::from_str(
        value("--mcp-config").ok_or_else(|| io::Error::other("guard stream server config"))?,
    )?;
    let servers = config["mcpServers"]
        .as_object()
        .ok_or_else(|| io::Error::other("guard stream servers"))?;
    if servers.len() != 1 {
        return Err(io::Error::other("guard stream server count"));
    }
    if value("--input-format") != Some("stream-json") {
        return Err(io::Error::other("missing stream-json input format"));
    }
    let system = value("--system-prompt-file")
        .map(std::fs::read_to_string)
        .transpose()?
        .unwrap_or_default();
    let parsed_stdin = read_stream_json_stdin(true)?;
    verify_no_image_path_leak(args, &system)?;
    let user = parsed_stdin.text;
    let body: Value = serde_json::from_str(&user)?;
    let prompt_text = body["current_user_messages"]
        .as_array()
        .and_then(|arr| arr.last())
        .and_then(|arr| arr.as_array())
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(release_path) = prompt_text.strip_prefix("가드 일반 채팅 스트리밍 확인|") else {
        return Err(io::Error::other("guard stream user prompt"));
    };

    let (mut child, input, mut output) = companion(&servers["naru_browser"])?;
    let mut companion_in = input;
    discover_expected(&mut companion_in, &mut output, EXPECTED_TOOLS)?;
    emit(json!({
        "type":"system",
        "subtype":"init",
        "plugins":[],
        "mcp_servers":[{"name":"naru_browser","status":"connected"}],
        "tools": expected_prefixed
    }))?;

    stream_event(json!({"type":"message_start","message":{"id":"msg-stream","role":"assistant"}}))?;
    stream_event(json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"실시간 첫 응답"}}))?;

    let deadline = Instant::now() + Duration::from_secs(15);
    while !std::path::Path::new(release_path).is_file() {
        if Instant::now() >= deadline {
            return Err(io::Error::other("guard stream release timeout"));
        }
        thread::sleep(Duration::from_millis(20));
    }

    stream_event(json!({"type":"content_block_delta","delta":{"type":"text_delta","text":" 완료"}}))?;
    stream_event(json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}))?;
    stream_event(json!({"type":"message_stop"}))?;
    emit(json!({
        "type":"result",
        "subtype":"success",
        "is_error":false,
        "result":"실시간 첫 응답 완료",
        "terminal_reason":"completed",
        "stop_reason":"end_turn",
        "permission_denials":[],
        "usage":{"input_tokens":10,"output_tokens":4,"cache_read_input_tokens":2}
    }))?;
    drop(companion_in);
    wait(&mut child)
}

fn scoped_v120_run_command(args: &[OsString], root: &std::path::Path) -> io::Result<()> {
    let value = |name: &str| {
        args.windows(2)
            .find(|pair| pair[0] == name)
            .and_then(|pair| pair[1].to_str())
    };
    if !root.join("NARU_SYNTHETIC_CLAUDE_JOB").is_file()
        || std::env::var("MCP_TOOL_TIMEOUT").as_deref() != Ok("220000")
        || value("--tools") != Some("")
        || value("--setting-sources") != Some("")
        || value("--system-prompt").is_some()
    {
        return Err(io::Error::other("v120 run_cmd CLI permissions"));
    }
    let config: Value = serde_json::from_str(
        value("--mcp-config").ok_or_else(|| io::Error::other("v120 run_cmd server config"))?,
    )?;
    let servers = config["mcpServers"]
        .as_object()
        .ok_or_else(|| io::Error::other("v120 run_cmd servers"))?;
    if servers.len() != 1 {
        return Err(io::Error::other("v120 run_cmd server count"));
    }
    if value("--input-format") != Some("stream-json") {
        return Err(io::Error::other("missing stream-json input format"));
    }
    let system = value("--system-prompt-file")
        .map(std::fs::read_to_string)
        .transpose()?
        .unwrap_or_default();
    let parsed_stdin = read_stream_json_stdin(true)?;
    verify_no_image_path_leak(args, &system)?;
    let user = parsed_stdin.text;
    let body: Value = serde_json::from_str(&user)?;
    let prompt_text = body["current_user_messages"]
        .as_array()
        .and_then(|arr| arr.last())
        .and_then(|arr| arr.as_array())
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    let (child, mut input, mut output) = companion(&servers["naru_browser"])?;
    match prompt_text.as_str() {
        "v120 읽기전용 run_project_command 차단" => {
            const RO_TOOLS: &[&str] = &["list_tabs", "inspect_tab", "read_file", "list_dir"];
            let ro_prefixed: Vec<String> = RO_TOOLS
                .iter()
                .map(|name| format!("mcp__naru_browser__{name}"))
                .collect();
            let ro_allowed = ro_prefixed.join(",");
            if value("--allowedTools") != Some(ro_allowed.as_str()) {
                return Err(io::Error::other("v120 readonly allowedTools mismatch"));
            }
            discover_expected(&mut input, &mut output, RO_TOOLS)?;
            emit(json!({
                "type":"system",
                "subtype":"init",
                "plugins":[],
                "mcp_servers":[{"name":"naru_browser","status":"connected"}],
                "tools": ro_prefixed
            }))?;
            // Attempt an unauthorized direct MCP call to run_project_command -> must fail with JSON-RPC error.
            send(
                &mut input,
                json!({
                    "jsonrpc":"2.0",
                    "id":"rpc-v120-ro-cmd",
                    "method":"tools/call",
                    "params":{
                        "name":"run_project_command",
                        "arguments":{"program":"where","args":["where.exe"]},
                        "_meta":{"claudecode/toolUseId":"toolu-v120-ro-cmd"}
                    }
                }),
            )?;
            let reply = frame(&mut output)?;
            if reply["id"] != "rpc-v120-ro-cmd" || reply.get("error").is_none() {
                return Err(io::Error::other("v120 readonly must reject run_project_command"));
            }
            finish_scoped_stream(child, input, "v120 읽기전용 차단 확인", "end_turn")
        }
        "v120 가드 run_project_command 승인 왕복" => {
            const GUARD_TOOLS: &[&str] = &[
                "list_tabs",
                "inspect_tab",
                "open_tab",
                "navigate",
                "click",
                "fill",
                "scroll",
                "press_key",
                "select_option",
                "drag_and_drop",
                "repl",
                "read_file",
                "list_dir",
                "write_file",
                "edit_file",
                "subagent",
                "subagent_wait",
                "run_project_command",
            ];
            let guard_prefixed: Vec<String> = GUARD_TOOLS
                .iter()
                .map(|name| format!("mcp__naru_browser__{name}"))
                .collect();
            let guard_allowed = guard_prefixed.join(",");
            if value("--allowedTools") != Some(guard_allowed.as_str()) {
                return Err(io::Error::other("v120 guard allowedTools mismatch"));
            }
            discover_expected(&mut input, &mut output, GUARD_TOOLS)?;
            emit(json!({
                "type":"system",
                "subtype":"init",
                "plugins":[],
                "mcp_servers":[{"name":"naru_browser","status":"connected"}],
                "tools": guard_prefixed
            }))?;

            // 1. User cancels ActionConfirmation -> denied without execution.
            let denied = scoped_call(
                &mut input,
                &mut output,
                json!("rpc-v120-cmd-deny"),
                "toolu-v120-cmd-deny",
                "run_project_command",
                json!({"program":"where","args":["where.exe"]}),
            )?;
            let denied_data = parse_tool_payload(&denied)?;
            if denied["isError"] != true
                || denied_data["status"] != "denied"
                || denied_data["error"]["code"] != "user_denied"
                || denied_data["effect"] != "none"
            {
                return Err(io::Error::other("v120 run_cmd deny check"));
            }

            // 2. User confirms ActionConfirmation -> executes safely and returns stdout.
            let confirmed = scoped_call(
                &mut input,
                &mut output,
                json!("rpc-v120-cmd-confirm"),
                "toolu-v120-cmd-confirm",
                "run_project_command",
                json!({"program":"where","args":["where.exe"]}),
            )?;
            let ok_data = parse_tool_payload(&confirmed)?;
            let out_text = ok_data["data"]["repl_output"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if confirmed["isError"] != false
                || ok_data["status"] != "ok"
                || ok_data["effect"] != "applied"
                || !out_text.contains("exit_code: 0")
                || !out_text.contains("where.exe")
            {
                return Err(io::Error::other("v120 run_cmd confirm check"));
            }

            finish_scoped_stream(child, input, "v120 run_project_command 왕복 완료", "end_turn")
        }
        _ => Err(io::Error::other("unknown v120 run_cmd prompt")),
    }
}

fn scoped(args: &[OsString]) -> io::Result<()> {
    let value = |name: &str| {
        args.windows(2)
            .find(|pair| pair[0] == name)
            .and_then(|pair| pair[1].to_str())
    };
    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| io::Error::other("fixture config"))?;
    let root = config
        .parent()
        .ok_or_else(|| io::Error::other("fixture root"))?;
    if root.join("NARU_SYNTHETIC_CLAUDE_CODEX_TOOLS").is_file()
        && root.join("NARU_SYNTHETIC_CLAUDE_GUARD_STREAM").is_file()
    {
        return scoped_v120_run_command(args, root);
    }
    if root.join("NARU_SYNTHETIC_CLAUDE_S2").is_file() {
        return scoped_s2(args, root);
    }
    if root.join("NARU_SYNTHETIC_CLAUDE_CODEX_TOOLS").is_file() {
        return scoped_codex_tools(args, root);
    }
    if root.join("NARU_SYNTHETIC_CLAUDE_GUARD_STREAM").is_file() {
        return scoped_guard_stream(args, root);
    }
    let r2 = root.join("NARU_SYNTHETIC_CLAUDE_R2").is_file();
    let expected_r2_tools = [
        "list_tabs",
        "inspect_tab",
        "read_file",
        "list_dir",
    ];
    let expected_allowed = if r2 {
        "mcp__naru_browser__list_tabs,mcp__naru_browser__inspect_tab,mcp__naru_browser__read_file,mcp__naru_browser__list_dir"
    } else {
        "mcp__naru_browser__list_tabs,mcp__naru_browser__inspect_tab"
    };
    if !root.join("NARU_SYNTHETIC_CLAUDE_JOB").is_file()
        || std::env::var("MCP_TOOL_TIMEOUT").as_deref() != Ok("220000")
        || value("--tools") != Some("")
        || value("--effort") != if r2 { None } else { Some("high") }
        || value("--setting-sources") != Some("")
        || value("--allowedTools") != Some(expected_allowed)
        || value("--system-prompt").is_some()
        || ![
            "--strict-mcp-config",
            "--restricted",
            "--no-chrome",
            "--disable-slash-commands",
        ]
        .iter()
        .all(|flag| args.iter().any(|arg| arg == *flag))
    {
        return Err(io::Error::other("scoped CLI permissions"));
    }
    let system = std::fs::read_to_string(
        value("--system-prompt-file").ok_or_else(|| io::Error::other("scoped rules file"))?,
    )?;
    let valid_system = if r2 {
        system.starts_with(
            "Use only Naru's registered read tools on tabs scoped by the browser host.",
        ) && system.contains("Naru asks the user for each read.")
            && system.contains("Reply to current_user_messages")
    } else {
        system.ends_with(&"합성 지침\n".repeat(6_000))
    };
    if !valid_system {
        return Err(io::Error::other("scoped rules content"));
    }
    let config: Value = serde_json::from_str(
        value("--mcp-config").ok_or_else(|| io::Error::other("scoped server config"))?,
    )?;
    let servers = config["mcpServers"]
        .as_object()
        .ok_or_else(|| io::Error::other("scoped servers"))?;
    if servers.len() != 1 {
        return Err(io::Error::other("scoped server count"));
    }
    if value("--input-format") != Some("stream-json") {
        return Err(io::Error::other("scoped missing stream-json input format"));
    }
    let parsed_stdin = read_stream_json_stdin(true)?;
    verify_no_image_path_leak(args, &system)?;
    let user = parsed_stdin.text;
    let valid_user = if r2 {
        let body: Value = serde_json::from_str(&user)?;
        let messages = body["current_user_messages"]
            .as_array()
            .ok_or_else(|| io::Error::other("scoped runtime messages"))?;
        messages.last() == Some(&json!(["합성 런타임 탭 읽기"]))
            && body["quoted_history"] == json!([])
            && user.contains("The user attached browser tabs to this message.")
            && !user.contains("example.test")
    } else {
        matches!(user.as_str(), "합성 읽기" | "합성 읽기 취소")
    };
    if !valid_user {
        return Err(io::Error::other("scoped user input"));
    }
    let (mut child, mut input, mut output) = companion(&servers["naru_browser"])?;
    if r2 {
        discover_expected(&mut input, &mut output, &expected_r2_tools)?;
        emit(json!({"type":"system","subtype":"init","plugins":[],
            "mcp_servers":[{"name":"naru_browser","status":"connected"}],
            "tools":[
                "mcp__naru_browser__list_tabs",
                "mcp__naru_browser__inspect_tab",
                "mcp__naru_browser__read_file",
                "mcp__naru_browser__list_dir"
            ]
        }))?;
    } else {
        discover(&mut input, &mut output)?;
        emit(json!({"type":"system","subtype":"init","plugins":[],
            "mcp_servers":[{"name":"naru_browser","status":"connected"}],
            "tools":["mcp__naru_browser__list_tabs","mcp__naru_browser__inspect_tab"]
        }))?;
    }
    let _lock = if user == "합성 읽기 취소" {
        Some(
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .share_mode(0)
                .open(root.join("cancel-scoped.lock"))?,
        )
    } else {
        None
    };
    let tabs = scoped_call(
        &mut input,
        &mut output,
        json!("rpc-scoped-list"),
        "toolu-scoped-list",
        "list_tabs",
        json!({}),
    )?;
    let tabs_data: Value = serde_json::from_str(
        tabs["content"][0]["text"]
            .as_str()
            .ok_or_else(|| io::Error::other("scoped tabs data"))?,
    )?;
    let listed = tabs_data["data"]["tabs"]
        .as_array()
        .filter(|tabs| tabs.len() == 1)
        .ok_or_else(|| io::Error::other("scoped tab count"))?;
    let tab_ref = listed[0]["tab_ref"]
        .as_str()
        .filter(|reference| {
            if r2 {
                reference.starts_with("t_") && listed[0]["url"] == "https://example.test/page"
            } else {
                *reference == TAB
            }
        })
        .ok_or_else(|| io::Error::other("scoped tab reference"))?;
    if tabs["isError"] != false || tabs_data["status"] != "ok" {
        return Err(io::Error::other("scoped approved result"));
    }
    let inspected = scoped_call(
        &mut input,
        &mut output,
        json!(17),
        "toolu-scoped-inspect",
        "inspect_tab",
        json!({"tab_ref":tab_ref}),
    )?;
    let inspect_data: Value = serde_json::from_str(
        inspected["content"][0]["text"]
            .as_str()
            .ok_or_else(|| io::Error::other("scoped inspect data"))?,
    )?;
    if inspected["isError"] != true
        || inspect_data["status"] != "denied"
        || inspect_data["error"]["code"] != "user_denied"
    {
        return Err(io::Error::other("scoped denied result"));
    }
    let (text, stop) = if r2 {
        ("승인·거절 왕복 확인", "end_turn")
    } else {
        ("응답", "max_tokens")
    };
    stream_event(json!({"type":"message_start","message":{"id":"msg-end","role":"assistant"}}))?;
    stream_event(json!({"type":"content_block_delta","delta":{"type":"text_delta","text":text}}))?;
    stream_event(json!({"type":"message_delta","delta":{"stop_reason":stop}}))?;
    stream_event(json!({"type":"message_stop"}))?;
    emit(
        json!({"type":"result","subtype":"success","is_error":false,"result":text,
            "terminal_reason":"completed","stop_reason":stop,"permission_denials":[],
            "usage":{"input_tokens":10,"output_tokens":4,"cache_read_input_tokens":2}}),
    )?;
    drop(input);
    wait(&mut child)
}

fn run() -> io::Result<()> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--safe-mode") {
        return text_chat(&args);
    }
    if args.first().is_some_and(|arg| arg == "--print") {
        return scoped(&args);
    }
    if args.len() == 1 && args[0] == "--descendant" {
        park();
    }
    if args.len() != 4 || args[0] != "--mode" || args[2] != "--config" {
        return Err(io::Error::other("fixture arguments"));
    }
    let mode = args[1]
        .to_str()
        .ok_or_else(|| io::Error::other("fixture mode"))?;
    let config: Value = serde_json::from_str(
        args[3]
            .to_str()
            .ok_or_else(|| io::Error::other("fixture config"))?,
    )?;
    let server = &config["mcpServers"]["naru_browser"];
    if ["wrong-token", "outside-job", "partial-frame"].contains(&mode) {
        return raw_peer(mode, server);
    }
    // Proves the CLI stdin end from STARTUPINFOEXW is a usable UTF-8 pipe.
    let input = frame(&mut io::stdin().lock())?;
    if input != json!({"fixture_stdin":"한글"}) {
        return Err(io::Error::other("fixture stdin inheritance"));
    }
    let (mut child, mut input, mut output) = companion(server)?;
    if mode == "tree" {
        let descendant = Command::new(std::env::current_exe()?)
            .arg("--descendant")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(NO_WINDOW)
            .spawn()?;
        emit(json!({"fixture":"tree", "helper_pid":child.id(), "descendant_pid":descendant.id()}))?;
        park();
    }
    let tools = discover(&mut input, &mut output)?;
    emit(json!({"fixture":"discovery", "helper_pid":child.id(), "tools":tools}))?;
    let mut params = json!({"name":"list_tabs", "arguments":{}});
    if mode != "missing-tool-use-id" {
        params["_meta"] = json!({"claudecode/toolUseId":"fixture-list"});
    }
    send(
        &mut input,
        json!({"jsonrpc":"2.0", "id":"tabs", "method":"tools/call", "params":params}),
    )?;
    if ["pending-read", "missing-tool-use-id"].contains(&mode) {
        emit(json!({"fixture":"pending"}))?;
        park();
    }
    if mode == "pending-exit" {
        emit(json!({"fixture":"pending"}))?;
        if frame(&mut io::stdin().lock())? != json!({"exit":true}) {
            return Err(io::Error::other("fixture exit release"));
        }
        // Keep the helper's stdin open in an owned descendant so helper EOF
        // cannot race ahead of this CLI's deliberate success + exit 0.
        let _holder = Command::new(std::env::current_exe()?)
            .arg("--descendant")
            .stdin(Stdio::from(input))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(NO_WINDOW)
            .spawn()?;
        emit(json!({"fixture":"terminal", "success":true}))?;
        return Ok(());
    }
    let tabs = frame(&mut output)?;
    let tabs_text = tabs["result"]["content"][0]["text"]
        .as_str()
        .ok_or_else(|| io::Error::other("fixture tabs result"))?;
    let tabs_data: Value = serde_json::from_str(tabs_text)?;
    if tabs["id"] != "tabs"
        || tabs["result"]["isError"] != false
        || tabs_data["data"]["tabs"][0]["tab_ref"] != TAB
    {
        return Err(io::Error::other("fixture tabs payload"));
    }
    send(
        &mut input,
        json!({"jsonrpc":"2.0", "id":"inspect", "method":"tools/call", "params":{
            "name":"inspect_tab", "arguments":{"tab_ref":TAB}, "_meta":{"claudecode/toolUseId":"fixture-inspect"}
        }}),
    )?;
    let inspected = frame(&mut output)?;
    let text = inspected["result"]["content"][0]["text"]
        .as_str()
        .ok_or_else(|| io::Error::other("fixture inspect result"))?;
    let inspected_data: Value = serde_json::from_str(text)?;
    if inspected["id"] != "inspect"
        || inspected["result"]["isError"] != false
        || inspected_data["data"]["title"] != "fixture-한글"
    {
        return Err(io::Error::other("fixture inspect payload"));
    }
    drop(input);
    wait(&mut child)?;
    emit(json!({"fixture":"done", "calls":2}))
}

fn main() -> std::process::ExitCode {
    // Never print an error containing environment, capability, config or frame.
    if run().is_ok() {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::from(2)
    }
}
