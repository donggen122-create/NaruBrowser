//! The JSON-RPC 2.0 stdio bridge for the user-started CLI MCP server, supporting
//! both NDJSON and `Content-Length` framing, `notifications/progress`, and `notifications/cancelled`.

use naru_browser::mcp_client::{PROTOCOL_VERSION, SUPPORTED_VERSIONS};
use serde::{Deserialize, Deserializer};
use serde_json::{json, value::RawValue, Map, Value};
use std::{
    collections::HashMap,
    io::{BufRead, Read, Write},
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::Duration,
};

pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;
// Naru's MCP client accepts up to 16 MiB, including the newline or framing header.
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_HEADER_LINE_BYTES: usize = 1024;
const MAX_HEADERS: usize = 16;
const WORKER_QUEUE_CAPACITY: usize = 64;
const EOF_DRAIN_GRACE: Duration = Duration::from_millis(400);

const FRAMING_NDJSON: u8 = 0;
const FRAMING_CONTENT_LENGTH: u8 = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    New,
    AwaitInitialized,
    Ready,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    jsonrpc: String,
    method: String,
    #[serde(default, deserialize_with = "present")]
    id: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    params: Option<Value>,
}

// A missing ID identifies a notification. An explicit null ID is invalid.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// Thread-safe stdout JSON-RPC 2.0 frame writer preventing stdout pollution and enforcing `MAX_RESPONSE_BYTES`.
pub struct FrameWriter<W: Write> {
    inner: Arc<Mutex<W>>,
    framing: Arc<AtomicU8>,
}

impl<W: Write> Clone for FrameWriter<W> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            framing: Arc::clone(&self.framing),
        }
    }
}

impl<W: Write> FrameWriter<W> {
    pub fn new(output: W) -> Self {
        Self {
            inner: Arc::new(Mutex::new(output)),
            framing: Arc::new(AtomicU8::new(FRAMING_NDJSON)),
        }
    }

    fn set_framing(&self, mode: u8) {
        self.framing.store(mode, Ordering::Release);
    }

    pub fn send_response(&self, response: Value) -> Result<(), String> {
        let mut body = serde_json::to_string(&response)
            .map_err(|_| "MCP 응답을 직렬화할 수 없습니다.".to_owned())?;
        let use_content_length = self.framing.load(Ordering::Acquire) == FRAMING_CONTENT_LENGTH;
        let overhead = if use_content_length { 64 } else { 1 };
        if body.len() + overhead > MAX_RESPONSE_BYTES {
            body = error_reply(&response["id"], -32603, "Response is too large").to_string();
        }
        self.write_raw_frame(&body, use_content_length)
    }

    pub fn send_progress(
        &self,
        progress_token: &Value,
        progress: u64,
        total: Option<u64>,
        message: &str,
    ) -> Result<(), String> {
        if !(progress_token.is_string() || progress_token.is_i64() || progress_token.is_u64()) {
            return Ok(());
        }
        let mut params = Map::new();
        params.insert("progressToken".into(), progress_token.clone());
        params.insert("progress".into(), json!(progress));
        if let Some(total) = total {
            params.insert("total".into(), json!(total));
        }
        if !message.is_empty() {
            params.insert("message".into(), json!(message));
        }
        let notification = json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": Value::Object(params),
        });
        let body = serde_json::to_string(&notification)
            .map_err(|_| "MCP 진행 알림을 직렬화할 수 없습니다.".to_owned())?;
        let use_content_length = self.framing.load(Ordering::Acquire) == FRAMING_CONTENT_LENGTH;
        let overhead = if use_content_length { 64 } else { 1 };
        if body.len() + overhead > MAX_RESPONSE_BYTES {
            // Drop oversized progress frames rather than polluting stdout or breaking the session.
            return Ok(());
        }
        self.write_raw_frame(&body, use_content_length)
    }

    fn write_raw_frame(&self, json_body: &str, use_content_length: bool) -> Result<(), String> {
        // Guarantee single-line serialized JSON without raw control line breaks outside strings.
        if json_body.contains('\n') || json_body.contains('\r') {
            return Err("MCP 응답 프레임에 허용되지 않는 개행 문자가 포함되었습니다.".into());
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let io_res = if use_content_length {
            let header = format!("Content-Length: {}\r\n\r\n", json_body.len());
            guard
                .write_all(header.as_bytes())
                .and_then(|()| guard.write_all(json_body.as_bytes()))
                .and_then(|()| guard.flush())
        } else {
            guard
                .write_all(json_body.as_bytes())
                .and_then(|()| guard.write_all(b"\n"))
                .and_then(|()| guard.flush())
        };
        io_res.map_err(|error| format!("MCP 응답을 보낼 수 없습니다. {error}"))
    }
}

pub struct ToolCallContext<'a, W: Write> {
    pub request_id: &'a Value,
    pub progress_token: Option<&'a Value>,
    pub cancelled: Arc<AtomicBool>,
    pub writer: &'a FrameWriter<W>,
}

pub trait McpToolHandler<W: Write> {
    fn authorize_tools(&self) -> Result<(), String> {
        Ok(())
    }

    fn tools(&self) -> Value;
    fn call(
        &mut self,
        name: &str,
        args: &Map<String, Value>,
        ctx: &ToolCallContext<'_, W>,
    ) -> Result<Value, String>;
}

enum ReadOutcome {
    Eof,
    Frame {
        bytes: Vec<u8>,
        mode: u8,
    },
    Oversized {
        mode: u8,
        fatal: bool,
    },
    BadHeader {
        mode: u8,
        code: i32,
        message: &'static str,
        fatal: bool,
    },
}

fn valid_origin_port(port: &str) -> bool {
    !port.is_empty()
        && port.len() <= 5
        && !port.starts_with('0')
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|n| n >= 1)
}

/// Strictly validates an HTTP/MCP `Origin` value against explicit loopback authorities
/// (`localhost`, `127.0.0.1`, `[::1]`). Rejects `null`, empty strings, `chrome-extension://`,
/// subdomain suffix spoofing (`localhost.evil.com`), userinfo (`@`), and paths/queries.
fn is_allowed_origin(origin: &str) -> bool {
    let trimmed = origin.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
        return false;
    }
    let Some((scheme, authority)) = trimmed.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    if authority.is_empty()
        || authority
            .chars()
            .any(|c| matches!(c, '/' | '?' | '#' | '@' | '\\') || c.is_whitespace() || c.is_control())
    {
        return false;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((ipv6_host, after_bracket)) = rest.split_once(']') else {
            return false;
        };
        if ipv6_host != "::1" {
            return false;
        }
        return match after_bracket {
            "" => true,
            port_part => port_part
                .strip_prefix(':')
                .is_some_and(valid_origin_port),
        };
    }
    let (host, port_opt) = match authority.split_once(':') {
        None => (authority, None),
        Some((h, p)) => {
            if p.contains(':') {
                return false;
            }
            (h, Some(p))
        }
    };
    if let Some(port) = port_opt {
        if !valid_origin_port(port) {
            return false;
        }
    }
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1"
}

fn read_next_frame(input: &mut impl BufRead) -> Result<ReadOutcome, String> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let count = input
            .take(MAX_REQUEST_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|error| format!("MCP 요청을 읽을 수 없습니다. {error}"))?;
        if count == 0 {
            return Ok(ReadOutcome::Eof);
        }
        if count > MAX_REQUEST_BYTES {
            if line.last() != Some(&b'\n') {
                input
                    .skip_until(b'\n')
                    .map_err(|error| format!("MCP 요청을 읽을 수 없습니다. {error}"))?;
            }
            return Ok(ReadOutcome::Oversized {
                mode: FRAMING_NDJSON,
                fatal: false,
            });
        }
        // Ignore pure blank separator lines between frames.
        if line.iter().all(|b| matches!(b, b'\r' | b'\n')) {
            continue;
        }
        if looks_like_header_line(&line) {
            return read_content_length_frame(input, &line);
        }
        return Ok(ReadOutcome::Frame {
            bytes: line,
            mode: FRAMING_NDJSON,
        });
    }
}

fn looks_like_header_line(line: &[u8]) -> bool {
    let trimmed = line.strip_suffix(b"\n").unwrap_or(line);
    let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
    let Some(first) = trimmed.first() else {
        return false;
    };
    if matches!(first, b'{' | b'[' | b'"' | b' ' | b'\t') || first.is_ascii_digit() {
        return false;
    }
    trimmed.len() <= MAX_HEADER_LINE_BYTES
        && std::str::from_utf8(trimmed).is_ok_and(|s| {
            let Some((name, _)) = s.split_once(':') else {
                return false;
            };
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn read_content_length_frame(
    input: &mut impl BufRead,
    first_line: &[u8],
) -> Result<ReadOutcome, String> {
    let mut content_length: Option<usize> = None;
    let mut origin_rejected = false;
    let mut header_count = 0usize;
    let mut current = first_line.to_vec();

    loop {
        header_count += 1;
        if header_count > MAX_HEADERS || current.len() > MAX_HEADER_LINE_BYTES {
            return Ok(ReadOutcome::BadHeader {
                mode: FRAMING_CONTENT_LENGTH,
                code: -32700,
                message: "Invalid or oversized MCP header block",
                fatal: true,
            });
        }
        let header_str = match std::str::from_utf8(&current) {
            Ok(s) => s.trim_end_matches(['\r', '\n']),
            Err(_) => {
                return Ok(ReadOutcome::BadHeader {
                    mode: FRAMING_CONTENT_LENGTH,
                    code: -32700,
                    message: "Invalid UTF-8 in MCP header",
                    fatal: true,
                });
            }
        };
        let Some((name, value)) = header_str.split_once(':') else {
            return Ok(ReadOutcome::BadHeader {
                mode: FRAMING_CONTENT_LENGTH,
                code: -32700,
                message: "Malformed MCP header line",
                fatal: true,
            });
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("Content-Length") {
            if content_length.is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Ok(ReadOutcome::BadHeader {
                    mode: FRAMING_CONTENT_LENGTH,
                    code: -32700,
                    message: "Invalid Content-Length header",
                    fatal: true,
                });
            }
            let Ok(parsed) = value.parse::<usize>() else {
                return Ok(ReadOutcome::Oversized {
                    mode: FRAMING_CONTENT_LENGTH,
                    fatal: true,
                });
            };
            content_length = Some(parsed);
        } else if name.eq_ignore_ascii_case("Origin") && !is_allowed_origin(value) {
            origin_rejected = true;
        }

        current.clear();
        let n = input
            .take(MAX_HEADER_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut current)
            .map_err(|error| format!("MCP 헤더를 읽을 수 없습니다. {error}"))?;
        if n == 0 {
            return Ok(ReadOutcome::BadHeader {
                mode: FRAMING_CONTENT_LENGTH,
                code: -32700,
                message: "Unexpected EOF in MCP headers",
                fatal: true,
            });
        }
        if current == b"\r\n" || current == b"\n" {
            break;
        }
    }

    let Some(len) = content_length else {
        return Ok(ReadOutcome::BadHeader {
            mode: FRAMING_CONTENT_LENGTH,
            code: -32700,
            message: "Missing Content-Length header",
            fatal: true,
        });
    };

    if len > MAX_REQUEST_BYTES {
        // Drain up to 4 MiB if small enough so the stream can recover; otherwise fail closed
        // and terminate the session immediately to prevent request smuggling.
        if len <= 4 * MAX_REQUEST_BYTES {
            let drained = std::io::copy(&mut input.take(len as u64), &mut std::io::sink())
                .map_err(|error| format!("MCP 본문을 건너뛸 수 없습니다. {error}"))?;
            if drained < len as u64 {
                return Ok(ReadOutcome::Eof);
            }
            return Ok(ReadOutcome::Oversized {
                mode: FRAMING_CONTENT_LENGTH,
                fatal: false,
            });
        }
        return Ok(ReadOutcome::Oversized {
            mode: FRAMING_CONTENT_LENGTH,
            fatal: true,
        });
    }

    let mut body = vec![0u8; len];
    input
        .read_exact(&mut body)
        .map_err(|error| format!("MCP 요청 본문을 읽을 수 없습니다. {error}"))?;

    if origin_rejected {
        return Ok(ReadOutcome::BadHeader {
            mode: FRAMING_CONTENT_LENGTH,
            code: -32600,
            message: "Untrusted Origin rejected",
            fatal: false,
        });
    }

    Ok(ReadOutcome::Frame {
        bytes: body,
        mode: FRAMING_CONTENT_LENGTH,
    })
}

fn id_key(id: &Value) -> Option<String> {
    if let Some(s) = id.as_str() {
        Some(format!("s:{s}"))
    } else if let Some(n) = id.as_i64() {
        Some(format!("i:{n}"))
    } else {
        id.as_u64().map(|u| format!("u:{u}"))
    }
}

type ActiveCancelMap = Arc<Mutex<HashMap<String, Vec<(u64, Arc<AtomicBool>)>>>>;

fn register_cancel_entry(
    key: String,
    seq: u64,
    active: &ActiveCancelMap,
) -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    let mut map = active.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(key).or_default().push((seq, Arc::clone(&flag)));
    flag
}

fn unregister_cancel_entry(key: &str, seq: u64, active: &ActiveCancelMap) {
    let mut map = active.lock().unwrap_or_else(|e| e.into_inner());
    let remove_key = if let Some(entries) = map.get_mut(key) {
        entries.retain(|(s, _)| *s != seq);
        entries.is_empty()
    } else {
        false
    };
    if remove_key {
        map.remove(key);
    }
}

fn pre_register_request_cancellation(
    line: &[u8],
    seq: u64,
    active: &ActiveCancelMap,
) -> Option<(String, u64, Arc<AtomicBool>)> {
    let frame = serde_json::from_slice::<&RawValue>(line).ok()?;
    if !frame.get().starts_with('{') {
        return None;
    }
    let envelope = serde_json::from_str::<Envelope>(frame.get()).ok()?;
    if envelope.jsonrpc != "2.0" {
        return None;
    }
    let key = id_key(envelope.id.as_ref()?)?;
    let flag = register_cancel_entry(key.clone(), seq, active);
    Some((key, seq, flag))
}

fn cancel_all_active(active: &ActiveCancelMap) {
    let map = active.lock().unwrap_or_else(|e| e.into_inner());
    for entries in map.values() {
        for (_, flag) in entries {
            flag.store(true, Ordering::Release);
        }
    }
}

enum WorkerTask {
    RawOutcome {
        outcome: ReadOutcome,
        pre_registered: Option<(String, u64, Arc<AtomicBool>)>,
    },
}

/// Streaming MCP stdio server with concurrent `notifications/cancelled` propagation.
pub fn serve_streaming<R, W, H>(input: R, output: W, mut handler: H) -> Result<(), String>
where
    R: BufRead + Send,
    W: Write + Send,
    H: McpToolHandler<W> + Send,
{
    let tools_val = handler.tools();
    let Some(tools) = tools_val.as_array().cloned() else {
        return Err("MCP 도구 목록을 준비할 수 없습니다.".into());
    };
    let writer = FrameWriter::new(output);
    let active: ActiveCancelMap = Arc::new(Mutex::new(HashMap::new()));
    let (tx, rx) = mpsc::sync_channel::<WorkerTask>(WORKER_QUEUE_CAPACITY);
    let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
    let worker_stopped = Arc::new(AtomicBool::new(false));

    let reader_active = Arc::clone(&active);
    let worker_active = Arc::clone(&active);
    let worker_writer = writer.clone();
    let worker_stopped_flag = Arc::clone(&worker_stopped);

    struct WorkerStoppedGuard<'a>(&'a AtomicBool);
    impl Drop for WorkerStoppedGuard<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    thread::scope(|scope| -> Result<(), String> {
        let worker = scope.spawn(move || -> Result<(), String> {
            let _stopped_guard = WorkerStoppedGuard(&worker_stopped_flag);
            let mut phase = Phase::New;
            let mut res = Ok(());
            while let Ok(WorkerTask::RawOutcome {
                outcome,
                pre_registered,
            }) = rx.recv()
            {
                let step = match outcome {
                    ReadOutcome::Eof => break,
                    ReadOutcome::Oversized { mode, fatal } => {
                        worker_writer.set_framing(mode);
                        let sent = worker_writer.send_response(error_reply(
                            &Value::Null,
                            -32700,
                            "Request is too large",
                        ));
                        if sent.is_err() {
                            sent
                        } else if fatal {
                            break;
                        } else {
                            Ok(())
                        }
                    }
                    ReadOutcome::BadHeader {
                        mode,
                        code,
                        message,
                        fatal,
                    } => {
                        worker_writer.set_framing(mode);
                        let sent =
                            worker_writer.send_response(error_reply(&Value::Null, code, message));
                        if sent.is_err() {
                            sent
                        } else if fatal {
                            break;
                        } else {
                            Ok(())
                        }
                    }
                    ReadOutcome::Frame { bytes, mode } => {
                        worker_writer.set_framing(mode);
                        let response = dispatch_frame(
                            &bytes,
                            &mut phase,
                            &tools,
                            &mut handler,
                            &worker_writer,
                            &worker_active,
                            pre_registered.as_ref().map(|(_, _, flag)| Arc::clone(flag)),
                        );
                        if let Some((key, seq, _)) = pre_registered {
                            unregister_cancel_entry(&key, seq, &worker_active);
                        }
                        match response {
                            Some(response) => worker_writer.send_response(response),
                            None => Ok(()),
                        }
                    }
                };
                if let Err(err) = step {
                    res = Err(err);
                    break;
                }
            }
            let _ = done_tx.send(());
            res
        });

        let mut reader = input;
        let mut read_err: Option<String> = None;
        let mut clean_eof = false;
        let mut next_seq = 1u64;
        loop {
            // Stop reading immediately once the worker has exited (e.g. stdout BrokenPipe).
            // Note: blocking OS stdin reads still return only on the next input frame or EOF,
            // after which this loop exits immediately and propagates the worker's error.
            if worker_stopped.load(Ordering::Acquire) {
                break;
            }
            match read_next_frame(&mut reader) {
                Ok(ReadOutcome::Eof) => {
                    clean_eof = true;
                    let _ = tx.send(WorkerTask::RawOutcome {
                        outcome: ReadOutcome::Eof,
                        pre_registered: None,
                    });
                    break;
                }
                Ok(ReadOutcome::Frame { bytes, mode }) => {
                    if worker_stopped.load(Ordering::Acquire) {
                        break;
                    }
                    if intercept_cancel_notification(&bytes, &reader_active) {
                        continue;
                    }
                    let seq = next_seq;
                    next_seq = next_seq.saturating_add(1);
                    let pre_registered =
                        pre_register_request_cancellation(&bytes, seq, &reader_active);
                    if tx
                        .send(WorkerTask::RawOutcome {
                            outcome: ReadOutcome::Frame { bytes, mode },
                            pre_registered,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(other) => {
                    let is_fatal = matches!(
                        other,
                        ReadOutcome::Oversized { fatal: true, .. }
                            | ReadOutcome::BadHeader { fatal: true, .. }
                    );
                    if tx
                        .send(WorkerTask::RawOutcome {
                            outcome: other,
                            pre_registered: None,
                        })
                        .is_err()
                        || is_fatal
                    {
                        break;
                    }
                }
                Err(err) => {
                    read_err = Some(err);
                    break;
                }
            }
        }

        drop(tx);
        if clean_eof {
            // Allow normal half-closed batch pipelines (`wire.as_bytes()`) to drain queued work,
            // then cancel any long-blocking zombie tool call if the peer closed stdin mid-run.
            if matches!(
                done_rx.recv_timeout(EOF_DRAIN_GRACE),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                cancel_all_active(&reader_active);
            }
        } else {
            cancel_all_active(&reader_active);
        }

        let worker_res = match worker.join() {
            Ok(res) => res,
            Err(_) => Err("MCP 요청 처리 작업이 예기치 않게 중단되었습니다.".into()),
        };
        if let Some(err) = read_err {
            return Err(err);
        }
        worker_res
    })
}

fn intercept_cancel_notification(line: &[u8], active: &ActiveCancelMap) -> bool {
    let Ok(frame) = serde_json::from_slice::<&RawValue>(line) else {
        return false;
    };
    if !frame.get().starts_with('{') {
        return false;
    }
    let Ok(envelope) = serde_json::from_str::<Envelope>(frame.get()) else {
        return false;
    };
    if envelope.jsonrpc != "2.0"
        || envelope.id.is_some()
        || envelope.method != "notifications/cancelled"
    {
        return false;
    }
    if let Some(req_id) = envelope
        .params
        .as_ref()
        .and_then(Value::as_object)
        .and_then(|p| p.get("requestId"))
        .and_then(id_key)
    {
        let map = active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entries) = map.get(&req_id) {
            for (_, flag) in entries {
                flag.store(true, Ordering::Release);
            }
        }
    }
    true
}

fn dispatch_frame<W: Write, H: McpToolHandler<W>>(
    line: &[u8],
    phase: &mut Phase,
    tools: &[Value],
    handler: &mut H,
    writer: &FrameWriter<W>,
    active: &ActiveCancelMap,
    pre_registered_cancel: Option<Arc<AtomicBool>>,
) -> Option<Value> {
    let invalid = || error_reply(&Value::Null, -32600, "Invalid Request");
    let frame: &RawValue = match serde_json::from_slice(line) {
        Ok(frame) => frame,
        Err(_) => return Some(error_reply(&Value::Null, -32700, "Parse error")),
    };
    if !frame.get().starts_with('{') {
        return Some(invalid());
    };
    let Ok(request) = serde_json::from_str::<Envelope>(frame.get()) else {
        return Some(invalid());
    };
    if request.jsonrpc != "2.0" {
        return Some(invalid());
    }
    let empty = Map::new();
    let params = match &request.params {
        Some(params) => params.as_object(),
        None => Some(&empty),
    };
    let Some(id) = request.id else {
        if request.method == "notifications/initialized"
            && *phase == Phase::AwaitInitialized
            && params.is_some()
        {
            *phase = Phase::Ready;
        }
        return None;
    };
    let Some(key) = id_key(&id) else {
        return Some(invalid());
    };
    let Some(params) = params else {
        return Some(error_reply(&id, -32602, "Invalid params"));
    };
    // Fail-closed origin check if `_meta.origin` is present (including non-string types).
    if let Some(meta_origin) = params
        .get("_meta")
        .and_then(Value::as_object)
        .and_then(|meta| meta.get("origin"))
    {
        let Some(origin_str) = meta_origin.as_str() else {
            return Some(error_reply(&id, -32600, "Untrusted Origin rejected"));
        };
        if !is_allowed_origin(origin_str) {
            return Some(error_reply(&id, -32600, "Untrusted Origin rejected"));
        }
    }

    if *phase == Phase::Ready && matches!(request.method.as_str(), "tools/list" | "tools/call") {
        if let Err(error) = handler.authorize_tools() {
            return Some(error_reply(&id, -32001, &error));
        }
    }
    let result = match request.method.as_str() {
        "ping" => json!({}),
        "initialize" if *phase == Phase::New => {
            let Some(version) = initialize_version(params) else {
                return Some(error_reply(&id, -32602, "Invalid initialize params"));
            };
            *phase = Phase::AwaitInitialized;
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "naru-cli", "version": env!("CARGO_PKG_VERSION")},
            })
        }
        "initialize" => return Some(error_reply(&id, -32600, "Server already initialized")),
        "tools/list" | "tools/call" if *phase != Phase::Ready => {
            return Some(error_reply(&id, -32002, "Server not initialized"));
        }
        "tools/list" => {
            if params.contains_key("cursor") {
                return Some(error_reply(&id, -32602, "Invalid cursor"));
            }
            json!({"tools": tools})
        }
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(error_reply(&id, -32602, "Missing tool name"));
            };
            let arguments = match params.get("arguments") {
                None => &empty,
                Some(Value::Object(arguments)) => arguments,
                Some(_) => return Some(error_reply(&id, -32602, "Invalid tool arguments")),
            };
            if !tools.iter().any(|tool| tool["name"].as_str() == Some(name)) {
                return Some(error_reply(&id, -32602, "Unknown tool"));
            }
            let progress_token = params
                .get("_meta")
                .and_then(Value::as_object)
                .and_then(|meta| meta.get("progressToken"));
            let (cancelled, temp_seq) = match pre_registered_cancel {
                Some(flag) => (flag, None),
                None => (register_cancel_entry(key.clone(), 0, active), Some(0u64)),
            };
            let ctx = ToolCallContext {
                request_id: &id,
                progress_token,
                cancelled: Arc::clone(&cancelled),
                writer,
            };
            let outcome = handler.call(name, arguments, &ctx);
            if let Some(seq) = temp_seq {
                unregister_cancel_entry(&key, seq, active);
            }
            let (contents, is_error) = match outcome {
                Ok(payload) => (payload.to_string(), false),
                Err(message) => (message, true),
            };
            json!({"content": [{"type": "text", "text": contents}], "isError": is_error})
        }
        _ => return Some(error_reply(&id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// Synchronous compatibility wrapper around the JSON-RPC engine.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn serve(
    mut input: impl BufRead,
    output: &mut impl Write,
    tools: Value,
    mut call: impl FnMut(&str, &Map<String, Value>) -> Result<Value, String>,
) -> Result<(), String> {
    struct FnAdapter<F> {
        tools: Value,
        call: F,
    }
    impl<W: Write, F: FnMut(&str, &Map<String, Value>) -> Result<Value, String>> McpToolHandler<W>
        for FnAdapter<F>
    {
        fn tools(&self) -> Value {
            self.tools.clone()
        }
        fn call(
            &mut self,
            name: &str,
            args: &Map<String, Value>,
            _ctx: &ToolCallContext<'_, W>,
        ) -> Result<Value, String> {
            (self.call)(name, args)
        }
    }

    let tools_arr = tools
        .as_array()
        .cloned()
        .ok_or_else(|| "MCP 도구 목록을 준비할 수 없습니다.".to_owned())?;
    let mut adapter = FnAdapter { tools, call: &mut call };
    let writer = FrameWriter::new(output);
    let active = Arc::new(Mutex::new(HashMap::new()));
    let mut phase = Phase::New;
    loop {
        match read_next_frame(&mut input)? {
            ReadOutcome::Eof => return Ok(()),
            ReadOutcome::Oversized { mode, fatal } => {
                writer.set_framing(mode);
                writer.send_response(error_reply(&Value::Null, -32700, "Request is too large"))?;
                if fatal {
                    return Ok(());
                }
            }
            ReadOutcome::BadHeader {
                mode,
                code,
                message,
                fatal,
            } => {
                writer.set_framing(mode);
                writer.send_response(error_reply(&Value::Null, code, message))?;
                if fatal {
                    return Ok(());
                }
            }
            ReadOutcome::Frame { bytes, mode } => {
                writer.set_framing(mode);
                if intercept_cancel_notification(&bytes, &active) {
                    continue;
                }
                if let Some(resp) = dispatch_frame(
                    &bytes,
                    &mut phase,
                    &tools_arr,
                    &mut adapter,
                    &writer,
                    &active,
                    None,
                ) {
                    writer.send_response(resp)?;
                }
            }
        }
    }
}

fn initialize_version(params: &Map<String, Value>) -> Option<&str> {
    let requested = params.get("protocolVersion")?.as_str()?;
    params.get("capabilities")?.as_object()?;
    let client = params.get("clientInfo")?;
    client.get("name")?.as_str()?;
    client.get("version")?.as_str()?;
    Some(if SUPPORTED_VERSIONS.contains(&requested) {
        requested
    } else {
        PROTOCOL_VERSION
    })
}

fn error_reply(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn request(id: Value, method: &str, params: Value) -> String {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
    }

    fn initialize(version: &str) -> String {
        request(
            json!(23),
            "initialize",
            json!({"protocolVersion": version, "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"}}),
        )
    }

    const INITIALIZED: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;

    fn exchange(
        lines: &[&str],
        call: impl FnMut(&str, &Map<String, Value>) -> Result<Value, String>,
    ) -> Vec<Value> {
        let schemas = json!([{"name": "echo", "inputSchema": {"type": "object"}}]);
        let mut output = Vec::new();
        let input = lines.join("\r\n");
        serve(input.as_bytes(), &mut output, schemas, call).unwrap();
        String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn negotiates_versions_and_serves_json_text_after_handshake() {
        for requested in SUPPORTED_VERSIONS.into_iter().chain(["1999-01-01"]) {
            let listing = request(json!("list"), "tools/list", json!({}));
            let call = request(
                json!(9_007_199_254_740_993u64),
                "tools/call",
                json!({"name": "echo", "arguments": {"text": "상태\n확인"}}),
            );
            let replies = exchange(
                &[
                    &initialize(requested),
                    &listing,
                    INITIALIZED,
                    &listing,
                    &call,
                ],
                |name, arguments| {
                    assert_eq!(name, "echo");
                    Ok(json!(arguments))
                },
            );
            assert_eq!(replies.len(), 4);
            let version = if requested == "1999-01-01" {
                PROTOCOL_VERSION
            } else {
                requested
            };
            assert_eq!(replies[0]["result"]["protocolVersion"], version);
            assert_eq!(replies[1]["error"]["code"], -32002);
            assert_eq!(replies[2]["id"], "list");
            assert_eq!(replies[2]["result"]["tools"][0]["name"], "echo");
            assert_eq!(replies[3]["id"], 9_007_199_254_740_993u64);
            let content = &replies[3]["result"]["content"][0];
            assert_eq!(content["type"], "text");
            assert_eq!(
                serde_json::from_str::<Value>(content["text"].as_str().unwrap()).unwrap(),
                json!({"text": "상태\n확인"})
            );
        }
    }

    #[test]
    fn recovers_from_bad_frames_and_never_dispatches_invalid_calls() {
        let oversized = " ".repeat(MAX_REQUEST_BYTES + 1);
        let unknown = request(json!(1), "tools/call", json!({"name": "unknown"}));
        let bad_args = request(
            json!(2),
            "tools/call",
            json!({"name": "echo", "arguments": null}),
        );
        let error = request(json!(3), "tools/call", json!({"name": "echo"}));
        let mut dispatched = 0;
        let replies = exchange(
            &[
                &oversized,
                "{",
                r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
                &initialize(PROTOCOL_VERSION),
                INITIALIZED,
                &unknown,
                &bad_args,
                &error,
                r#"{"jsonrpc":"2.0","id":"last","method":"ping"}"#,
            ],
            |name, args| {
                dispatched += 1;
                assert_eq!(name, "echo");
                assert!(args.is_empty());
                Err("tool failed".into())
            },
        );
        assert_eq!(dispatched, 1);
        assert_eq!(replies.len(), 8);
        for (index, code) in [
            (0, -32700),
            (1, -32700),
            (2, -32600),
            (4, -32602),
            (5, -32602),
        ] {
            assert_eq!(replies[index]["error"]["code"], code);
        }
        assert_eq!(replies[6]["result"]["isError"], true);
        assert_eq!(replies[6]["result"]["content"][0]["text"], "tool failed");
        assert_eq!(
            replies[7],
            json!({"jsonrpc": "2.0", "id": "last", "result": {}})
        );
    }

    #[test]
    fn supports_content_length_framing_blocks_untrusted_origin_and_caps_16mib_responses() {
        fn cl_frame(body: &str, extra_header: Option<&str>) -> String {
            match extra_header {
                Some(h) => format!("Content-Length: {}\r\n{h}\r\n\r\n{body}", body.len()),
                None => format!("Content-Length: {}\r\n\r\n{body}", body.len()),
            }
        }

        let init = initialize(PROTOCOL_VERSION);
        let evil_origin = request(json!("evil"), "ping", json!({}));
        let huge_call = request(json!("huge"), "tools/call", json!({"name": "echo"}));
        let wire = format!(
            "{}{}{}{}",
            cl_frame(&init, None),
            cl_frame(INITIALIZED, None),
            cl_frame(&evil_origin, Some("Origin: https://attacker.example")),
            cl_frame(&huge_call, Some("Origin: http://127.0.0.1:3000")),
        );

        let schemas = json!([{"name": "echo", "inputSchema": {"type": "object"}}]);
        let mut output = Vec::new();
        serve(wire.as_bytes(), &mut output, schemas, |_, _| {
            Ok(json!({"blob": "x".repeat(MAX_RESPONSE_BYTES)}))
        })
        .unwrap();

        let text = String::from_utf8(output).unwrap();
        assert!(text.starts_with("Content-Length: "));
        // Evil origin was rejected (-32600), and >16 MiB response turned into -32603.
        assert!(text.contains("Untrusted Origin rejected"));
        assert!(text.contains("Response is too large"));
    }

    #[test]
    fn streams_progress_notifications_and_propagates_async_cancellation() {
        struct SlowCancelHandler;
        impl<W: Write> McpToolHandler<W> for SlowCancelHandler {
            fn tools(&self) -> Value {
                json!([{"name": "long_job", "inputSchema": {"type": "object"}}])
            }
            fn call(
                &mut self,
                _name: &str,
                _args: &Map<String, Value>,
                ctx: &ToolCallContext<'_, W>,
            ) -> Result<Value, String> {
                if let Some(tok) = ctx.progress_token {
                    ctx.writer
                        .send_progress(tok, 1, Some(2), "첫 단계 진행 중")
                        .unwrap();
                }
                let deadline = Instant::now() + Duration::from_secs(3);
                while !ctx.cancelled.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "cancellation did not arrive");
                    thread::sleep(Duration::from_millis(10));
                }
                Err("cancelled by client".into())
            }
        }

        struct PipeReader(mpsc::Receiver<Vec<u8>>, Vec<u8>);
        impl Read for PipeReader {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                if self.1.is_empty() {
                    match self.0.recv() {
                        Ok(chunk) => self.1 = chunk,
                        Err(_) => return Ok(0),
                    }
                }
                let n = out.len().min(self.1.len());
                out[..n].copy_from_slice(&self.1[..n]);
                self.1.drain(..n);
                Ok(n)
            }
        }

        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        let shared_out: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));

        struct SharedOut(Arc<Mutex<Vec<u8>>>);
        impl Write for SharedOut {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let out_writer = SharedOut(Arc::clone(&shared_out));
        let server_thread = thread::spawn(move || {
            let buf_reader = std::io::BufReader::new(PipeReader(in_rx, Vec::new()));
            serve_streaming(buf_reader, out_writer, SlowCancelHandler)
        });

        let send_line = |line: String| {
            in_tx.send(format!("{line}\n").into_bytes()).unwrap();
        };
        send_line(initialize(PROTOCOL_VERSION));
        send_line(INITIALIZED.to_owned());
        send_line(request(
            json!("req-77"),
            "tools/call",
            json!({
                "name": "long_job",
                "arguments": {},
                "_meta": {"progressToken": "prog-1"}
            }),
        ));

        // Wait until progress notification appears in output, then send `notifications/cancelled`.
        let wait_deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let snapshot = String::from_utf8(shared_out.lock().unwrap().clone()).unwrap();
            if snapshot.contains("notifications/progress") {
                break;
            }
            assert!(Instant::now() < wait_deadline, "progress notification missing");
            thread::sleep(Duration::from_millis(10));
        }

        send_line(
            json!({
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": {"requestId": "req-77"}
            })
            .to_string(),
        );
        drop(in_tx);

        server_thread.join().unwrap().unwrap();
        let lines: Vec<Value> = String::from_utf8(shared_out.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1]["method"], "notifications/progress");
        assert_eq!(lines[1]["params"]["progressToken"], "prog-1");
        assert_eq!(lines[2]["id"], "req-77");
        assert_eq!(lines[2]["result"]["isError"], true);
        assert_eq!(lines[2]["result"]["content"][0]["text"], "cancelled by client");
    }

    #[test]
    fn strict_origin_validator_blocks_spoofed_hosts_null_extension_and_non_string_meta() {
        for allowed in [
            "http://127.0.0.1",
            "http://127.0.0.1:3000",
            "https://127.0.0.1:8443",
            "http://localhost",
            "http://LOCALHOST:5173",
            "https://localhost:443",
            "http://[::1]",
            "http://[::1]:8080",
        ] {
            assert!(is_allowed_origin(allowed), "rejected valid loopback: {allowed}");
        }

        for spoofed in [
            "",
            "null",
            "NULL",
            "chrome-extension://abcdefghijklmnop",
            "http://localhost.evil.com",
            "https://127.0.0.1.nip.io",
            "http://127.0.0.100",
            "http://localhost@evil.com",
            "http://localhost/path",
            "http://localhost?query=1",
            "http://localhost#frag",
            "http://localhost:",
            "http://localhost:0",
            "http://localhost:080",
            "http://localhost:65536",
            "ws://127.0.0.1:8080",
            "http://[::2]:8080",
        ] {
            assert!(!is_allowed_origin(spoofed), "accepted spoofed origin: {spoofed}");
        }

        // Non-string `_meta.origin` values (number, array, null, object) must fail closed (-32600).
        let replies = exchange(
            &[
                &initialize(PROTOCOL_VERSION),
                INITIALIZED,
                &request(json!("n1"), "ping", json!({"_meta": {"origin": 123}})),
                &request(json!("n2"), "ping", json!({"_meta": {"origin": ["http://localhost"]}})),
                &request(json!("n3"), "ping", json!({"_meta": {"origin": null}})),
                &request(
                    json!("n4"),
                    "ping",
                    json!({"_meta": {"origin": "http://localhost.evil.com"}}),
                ),
                &request(
                    json!("ok"),
                    "ping",
                    json!({"_meta": {"origin": "http://localhost:3000"}}),
                ),
            ],
            |_, _| Ok(json!({})),
        );
        for bad_id in ["n1", "n2", "n3", "n4"] {
            let r = replies.iter().find(|v| v["id"] == bad_id).unwrap();
            assert_eq!(r["error"]["code"], -32600, "{bad_id}");
        }
        let ok = replies.iter().find(|v| v["id"] == "ok").unwrap();
        assert_eq!(ok["result"], json!({}));
    }

    #[test]
    fn corrupted_content_length_terminates_session_immediately_and_eof_cancels_queued_or_active_calls() {
        // 1) Duplicate/malformed Content-Length header terminates the session instead of executing smuggled JSON!
        let init = initialize(PROTOCOL_VERSION);
        let smuggled_call = request(json!("smuggled"), "tools/call", json!({"name": "echo"}));
        let wire = format!(
            "Content-Length: {}\r\n\r\n{}Content-Length: {}\r\n\r\n{}Content-Length: 10\r\nContent-Length: 20\r\n\r\n{}\n",
            init.len(),
            init,
            INITIALIZED.len(),
            INITIALIZED,
            smuggled_call
        );
        let schemas = json!([{"name": "echo", "inputSchema": {"type": "object"}}]);
        let mut out = Vec::new();
        let mut called = false;
        serve_streaming(
            std::io::BufReader::new(wire.as_bytes()),
            &mut out,
            {
                struct Guard<'a>(&'a mut bool, Value);
                impl<W: Write> McpToolHandler<W> for Guard<'_> {
                    fn tools(&self) -> Value {
                        self.1.clone()
                    }
                    fn call(
                        &mut self,
                        _: &str,
                        _: &Map<String, Value>,
                        _: &ToolCallContext<'_, W>,
                    ) -> Result<Value, String> {
                        *self.0 = true;
                        Ok(json!({}))
                    }
                }
                Guard(&mut called, schemas)
            },
        )
        .unwrap();
        assert!(!called, "smuggled tool call after bad Content-Length must never execute");

        // 2) Pre-queued request cancellation + stdin EOF cancels active worker automatically.
        struct QueueAndEofHandler {
            first_started: mpsc::SyncSender<()>,
            saw_second_cancelled: Arc<AtomicBool>,
        }
        impl<W: Write> McpToolHandler<W> for QueueAndEofHandler {
            fn tools(&self) -> Value {
                json!([{"name": "job", "inputSchema": {"type": "object"}}])
            }
            fn call(
                &mut self,
                _name: &str,
                _args: &Map<String, Value>,
                ctx: &ToolCallContext<'_, W>,
            ) -> Result<Value, String> {
                if ctx.request_id == &json!("first") {
                    let _ = self.first_started.send(());
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while !ctx.cancelled.load(Ordering::Acquire) {
                        assert!(Instant::now() < deadline, "stdin EOF must cancel active job");
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err("eof-cancelled".into())
                } else {
                    if ctx.cancelled.load(Ordering::Acquire) {
                        self.saw_second_cancelled.store(true, Ordering::Release);
                        return Err("queued-cancelled".into());
                    }
                    Ok(json!({"ran": true}))
                }
            }
        }

        struct PipeReader(mpsc::Receiver<Vec<u8>>, Vec<u8>);
        impl Read for PipeReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.1.is_empty() {
                    match self.0.recv() {
                        Ok(chunk) => self.1 = chunk,
                        Err(_) => return Ok(0),
                    }
                }
                let n = buf.len().min(self.1.len());
                buf[..n].copy_from_slice(&self.1[..n]);
                self.1.drain(..n);
                Ok(n)
            }
        }

        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        let (started_tx, started_rx) = mpsc::sync_channel::<()>(1);
        let saw_second = Arc::new(AtomicBool::new(false));
        let saw_second_check = Arc::clone(&saw_second);

        let srv = thread::spawn(move || {
            let mut sink = Vec::new();
            serve_streaming(
                std::io::BufReader::new(PipeReader(in_rx, Vec::new())),
                &mut sink,
                QueueAndEofHandler {
                    first_started: started_tx,
                    saw_second_cancelled: saw_second_check,
                },
            )
            .unwrap();
        });

        let push = |s: String| in_tx.send(format!("{s}\n").into_bytes()).unwrap();
        push(initialize(PROTOCOL_VERSION));
        push(INITIALIZED.to_owned());
        push(request(json!("first"), "tools/call", json!({"name": "job"})));
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();

        // Enqueue `second` while `first` occupies the worker, then immediately cancel `second`
        // BEFORE the worker dequeues `second`, then drop `in_tx` (EOF) to cancel `first`!
        push(request(json!("second"), "tools/call", json!({"name": "job"})));
        push(
            json!({
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": {"requestId": "second"}
            })
            .to_string(),
        );
        thread::sleep(Duration::from_millis(30));
        drop(in_tx);

        srv.join().unwrap();
        assert!(
            saw_second.load(Ordering::Acquire),
            "cancellation sent while request was queued must be preserved"
        );

        // 3) BrokenPipe writer stops worker and skips subsequent frames cleanly.
        struct BrokenPipeWriter;
        impl Write for BrokenPipeWriter {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "broken pipe"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        struct CountCallsHandler(Arc<AtomicUsize>);
        impl<W: Write> McpToolHandler<W> for CountCallsHandler {
            fn tools(&self) -> Value {
                json!([{"name": "job", "inputSchema": {"type": "object"}}])
            }
            fn call(
                &mut self,
                _name: &str,
                _args: &Map<String, Value>,
                _ctx: &ToolCallContext<'_, W>,
            ) -> Result<Value, String> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Ok(json!({"ok": true}))
            }
        }
        use std::sync::atomic::AtomicUsize;
        let count = Arc::new(AtomicUsize::new(0));
        let wire = format!(
            "{}\n{}\n{}\n",
            initialize(PROTOCOL_VERSION),
            INITIALIZED,
            request(json!(1), "tools/call", json!({"name": "job"})),
        );
        let err = serve_streaming(
            std::io::BufReader::new(wire.as_bytes()),
            BrokenPipeWriter,
            CountCallsHandler(Arc::clone(&count)),
        )
        .unwrap_err();
        assert!(err.contains("broken pipe"));
        assert_eq!(count.load(Ordering::Relaxed), 0);
    }
}
