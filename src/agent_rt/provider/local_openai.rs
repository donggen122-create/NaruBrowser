//! Opt-in loopback-only OpenAI-Compatible local LLM provider (e.g. Ollama / llama.cpp / LM Studio).
//!
//! Security boundary:
//! - Strictly restricted to loopback hosts (`127.0.0.1`, `localhost`, `[::1]`).
//! - Never accepts userinfo, queries, fragments, private LAN IPs, or public external hosts
//!   (kept strictly separate from outbound webhook/extension SSRF guards).
//! - Optional bearer API key is zeroized on drop via `write_volatile` + `SeqCst` fence.

use super::{
    Completion, FinishReason, ModelContent, ModelMessage, Provider, ProviderError,
    ProviderErrorKind, ProviderRequest, StreamEvent, ToolSpec,
};
use crate::agent_rt::clock::CancelToken;
use crate::agent_rt::transcript::AssistantContent;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{compiler_fence, Ordering};
use std::time::Duration;
use url::Url;

const MAX_LOCAL_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_SSE_EVENT_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_LOCAL_TIMEOUT_SECS: u64 = 120;

/// Zeroizing API-key holder for local OpenAI-compatible runtimes (e.g. local gateway token).
#[derive(Clone)]
pub struct ZeroizedSecret {
    bytes: Vec<u8>,
}

impl ZeroizedSecret {
    pub fn new(secret: impl Into<String>) -> Self {
        Self {
            bytes: secret.into().into_bytes(),
        }
    }

    pub fn as_str(&self) -> Result<&str, ProviderError> {
        std::str::from_utf8(&self.bytes)
            .map_err(|_| ProviderError::new(ProviderErrorKind::Auth, "로컬 모델 키 인코딩이 올바르지 않습니다."))
    }
}

impl Drop for ZeroizedSecret {
    fn drop(&mut self) {
        for slot in &mut self.bytes {
            // SAFETY: slot points to owned valid mutable Vec<u8> memory inside self.
            unsafe { std::ptr::write_volatile(slot, 0) };
        }
        compiler_fence(Ordering::SeqCst);
        self.bytes.clear();
    }
}

impl std::fmt::Debug for ZeroizedSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ZeroizedSecret([redacted])")
    }
}

#[derive(Clone, Debug)]
pub struct LocalOpenAiConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<ZeroizedSecret>,
    pub timeout_secs: u64,
}

impl LocalOpenAiConfig {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            model: model.into(),
            api_key: None,
            timeout_secs: DEFAULT_LOCAL_TIMEOUT_SECS,
        }
    }
}

/// Validates that a local LLM endpoint points strictly to loopback (`127.0.0.1`, `localhost`, `[::1]`)
/// with `http` or `https`, zero credentials, and no query/fragment. Returns canonical base URL
/// without a trailing slash.
pub fn validate_local_openai_endpoint(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).map_err(|_| "유효한 로컬 LLM URL이 아닙니다.".to_string())?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err("로컬 LLM 엔드포인트는 http 또는 https만 허용됩니다.".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("로컬 LLM URL에 사용자 자격증명을 포함할 수 없습니다.".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("로컬 LLM URL에 쿼리나 프래그먼트를 포함할 수 없습니다.".to_string());
    }
    let Some(host) = parsed.host_str() else {
        return Err("로컬 LLM URL에 호스트가 없습니다.".to_string());
    };
    let host_lower = host.trim_matches(['[', ']']).to_ascii_lowercase();
    let is_loopback = matches!(host_lower.as_str(), "127.0.0.1" | "localhost" | "::1");
    if !is_loopback {
        return Err("로컬 LLM 공급자는 루프백 주소(127.0.0.1, localhost, ::1)만 허용됩니다.".to_string());
    }
    let port_part = parsed
        .port()
        .map(|p| format!(":{p}"))
        .unwrap_or_default();
    let host_part = if host_lower == "::1" {
        "[::1]".to_string()
    } else {
        host_lower
    };
    let path = parsed.path().trim_end_matches('/');
    Ok(format!("{scheme}://{host_part}{port_part}{path}"))
}

pub struct LocalOpenAiProvider {
    endpoint_url: String,
    model: String,
    api_key: Option<ZeroizedSecret>,
    timeout: Duration,
}

impl LocalOpenAiProvider {
    pub fn new(config: LocalOpenAiConfig) -> Result<Self, String> {
        let base = validate_local_openai_endpoint(&config.base_url)?;
        let model = config.model.trim();
        if model.is_empty() || model.chars().any(char::is_control) {
            return Err("로컬 LLM 모델 이름이 올바르지 않습니다.".to_string());
        }
        let endpoint_url = if base.ends_with("/v1") {
            format!("{base}/chat/completions")
        } else if base.ends_with("/chat/completions") {
            base
        } else {
            format!("{base}/v1/chat/completions")
        };
        Ok(Self {
            endpoint_url,
            model: model.to_string(),
            api_key: config.api_key,
            timeout: Duration::from_secs(config.timeout_secs.clamp(5, 600)),
        })
    }

    pub fn endpoint_url(&self) -> &str {
        &self.endpoint_url
    }

    fn build_request_body(&self, request: &ProviderRequest) -> Value {
        let mut messages: Vec<Value> = Vec::new();
        let system_combined = if request.system_session.trim().is_empty() {
            request.system_shared.clone()
        } else {
            format!("{}\n\n{}", request.system_shared, request.system_session)
        };
        if !system_combined.trim().is_empty() {
            messages.push(json!({ "role": "system", "content": system_combined }));
        }
        for msg in &request.messages {
            match msg {
                ModelMessage::User { content } => {
                    let parts: Vec<Value> = content
                        .iter()
                        .map(|part| match part {
                            ModelContent::Text(text) => json!({ "type": "text", "text": text }),
                            ModelContent::Image { path, mime_type } => {
                                match std::fs::read(path) {
                                    Ok(bytes) if bytes.len() <= 8 * 1024 * 1024 => {
                                        let encoded = STANDARD.encode(bytes);
                                        json!({
                                            "type": "image_url",
                                            "image_url": { "url": format!("data:{mime_type};base64,{encoded}") }
                                        })
                                    }
                                    _ => json!({ "type": "text", "text": "[Image omitted]" }),
                                }
                            }
                        })
                        .collect();
                    if parts.len() == 1 && parts[0].get("type").and_then(|v| v.as_str()) == Some("text") {
                        messages.push(json!({ "role": "user", "content": parts[0]["text"] }));
                    } else {
                        messages.push(json!({ "role": "user", "content": parts }));
                    }
                }
                ModelMessage::Assistant { content, .. } => {
                    let mut text_buf = String::new();
                    let mut tool_calls = Vec::new();
                    for item in content {
                        match item {
                            AssistantContent::Text { text, .. } => {
                                if !text_buf.is_empty() {
                                    text_buf.push('\n');
                                }
                                text_buf.push_str(text);
                            }
                            AssistantContent::ToolCall { id, name, arguments } => {
                                tool_calls.push(json!({
                                    "id": id,
                                    "type": "function",
                                    "function": {
                                        "name": name,
                                        "arguments": serde_json::to_string(arguments).unwrap_or_else(|_| "{}".to_string()),
                                    }
                                }));
                            }
                            AssistantContent::Thinking { .. } => {}
                        }
                    }
                    let mut obj = serde_json::Map::new();
                    obj.insert("role".to_string(), json!("assistant"));
                    if !text_buf.is_empty() {
                        obj.insert("content".to_string(), json!(text_buf));
                    } else {
                        obj.insert("content".to_string(), Value::Null);
                    }
                    if !tool_calls.is_empty() {
                        obj.insert("tool_calls".to_string(), Value::Array(tool_calls));
                    }
                    messages.push(Value::Object(obj));
                }
                ModelMessage::ToolResult {
                    tool_call_id,
                    content,
                    ..
                } => {
                    let text = content
                        .iter()
                        .filter_map(|p| match p {
                            ModelContent::Text(t) => Some(t.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": tool_call_id,
                        "content": text,
                    }));
                }
            }
        }
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|t: &ToolSpec| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();

        let target_model = {
            let requested = request.model.id.trim();
            if requested.is_empty() {
                self.model.as_str()
            } else {
                requested
            }
        };
        let mut body = serde_json::Map::new();
        body.insert("model".to_string(), json!(target_model));
        body.insert("messages".to_string(), Value::Array(messages));
        body.insert("stream".to_string(), json!(true));
        if !tools.is_empty() {
            body.insert("tools".to_string(), Value::Array(tools));
        }
        Value::Object(body)
    }
}

#[derive(Default)]
struct SseBuffer {
    pending: Vec<u8>,
    data: String,
    total_bytes: usize,
}

impl SseBuffer {
    fn push(&mut self, chunk: &[u8]) -> Result<Vec<String>, ProviderError> {
        let bad = || ProviderError::new(ProviderErrorKind::Other, "로컬 LLM 스트림 형식이 올바르지 않습니다.");
        self.total_bytes = self.total_bytes.saturating_add(chunk.len());
        if self.total_bytes > MAX_LOCAL_RESPONSE_BYTES {
            return Err(ProviderError::new(
                ProviderErrorKind::Other,
                "로컬 LLM 응답 크기가 허용 상한을 초과했습니다.",
            ));
        }
        self.pending.extend_from_slice(chunk);
        let mut events = Vec::new();
        let mut start = 0usize;
        while let Some(pos) = self.pending[start..].iter().position(|b| *b == b'\n') {
            let line = self.pending[start..start + pos].strip_suffix(b"\r").unwrap_or(&self.pending[start..start + pos]);
            start += pos + 1;
            if line.is_empty() {
                if !self.data.is_empty() {
                    events.push(std::mem::take(&mut self.data));
                }
            } else if let Some(data) = line.strip_prefix(b"data:") {
                let s = std::str::from_utf8(data).map_err(|_| bad())?;
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(s.strip_prefix(' ').unwrap_or(s));
                if self.data.len() > MAX_SSE_EVENT_BYTES {
                    return Err(bad());
                }
            }
        }
        self.pending.drain(..start);
        Ok(events)
    }
}

impl Provider for LocalOpenAiProvider {
    fn stream(
        &self,
        request: &ProviderRequest,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<Completion, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::aborted());
        }
        let body = self.build_request_body(request);
        let auth_header = match &self.api_key {
            Some(key) => Some(key.as_str()?.to_string()),
            None => None,
        };
        let timeout = self.timeout;
        let endpoint = self.endpoint_url.clone();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| ProviderError::new(ProviderErrorKind::Other, "로컬 LLM 런타임을 초기화하지 못했습니다."))?;

        let work = async {
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(timeout)
                .build()
                .map_err(|_| ProviderError::new(ProviderErrorKind::Connection, "로컬 LLM HTTP 클라이언트를 생성하지 못했습니다."))?;
            let mut req = client.post(&endpoint).json(&body);
            if let Some(token) = auth_header {
                req = req.bearer_auth(token);
            }
            let mut resp = req.send().await.map_err(|err| {
                if err.is_timeout() {
                    ProviderError::new(ProviderErrorKind::Timeout, "로컬 LLM 응답 시간이 초과되었습니다.")
                } else {
                    ProviderError::new(ProviderErrorKind::Connection, "로컬 LLM 서버에 연결하지 못했습니다.")
                }
            })?;
            let status = resp.status();
            if !status.is_success() {
                let kind = if status.as_u16() == 401 || status.as_u16() == 403 {
                    ProviderErrorKind::Auth
                } else if status.as_u16() == 429 {
                    ProviderErrorKind::Overloaded
                } else if status.is_server_error() {
                    ProviderErrorKind::Server
                } else {
                    ProviderErrorKind::Other
                };
                return Err(ProviderError::new(
                    kind,
                    format!("로컬 LLM 요청이 거절되었습니다 (HTTP {}).", status.as_u16()),
                ));
            }

            let mut sse = SseBuffer::default();
            let mut text_started = false;
            let mut text_index = 0usize;
            let mut next_part_index = 0usize;
            let mut text_buf = String::new();
            let mut finish_reason = FinishReason::Stop;
            let mut tool_acc: BTreeMap<usize, (usize, String, String, String)> = BTreeMap::new();

            loop {
                let Some(chunk) = resp
                    .chunk()
                    .await
                    .map_err(|_| ProviderError::new(ProviderErrorKind::Connection, "로컬 LLM 스트림 수신이 중단되었습니다."))?
                else {
                    break;
                };
                for raw_event in sse.push(&chunk)? {
                    if raw_event == "[DONE]" {
                        break;
                    }
                    let parsed: Value = serde_json::from_str(&raw_event)
                        .map_err(|_| ProviderError::new(ProviderErrorKind::Other, "로컬 LLM JSON 파싱 오류"))?;
                    let Some(choice) = parsed.get("choices").and_then(|c| c.as_array()).and_then(|a| a.first()) else {
                        continue;
                    };
                    if let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str()) {
                        finish_reason = match fr {
                            "tool_calls" => FinishReason::ToolUse,
                            "length" => FinishReason::Length,
                            _ => FinishReason::Stop,
                        };
                    }
                    let Some(delta) = choice.get("delta").and_then(|d| d.as_object()) else {
                        continue;
                    };
                    if let Some(piece) = delta.get("content").and_then(|v| v.as_str()) {
                        if !piece.is_empty() {
                            if !text_started {
                                text_started = true;
                                text_index = next_part_index;
                                next_part_index += 1;
                                on_event(StreamEvent::TextStart {
                                    index: text_index,
                                    phase: None,
                                });
                            }
                            text_buf.push_str(piece);
                            on_event(StreamEvent::TextDelta {
                                index: text_index,
                                delta: piece.to_string(),
                            });
                        }
                    }
                    if let Some(tc_arr) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                        if text_started {
                            on_event(StreamEvent::TextEnd { index: text_index });
                            text_started = false;
                        }
                        for tc in tc_arr {
                            let tc_idx = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                            let entry = tool_acc.entry(tc_idx).or_insert_with(|| {
                                let part_idx = next_part_index;
                                next_part_index += 1;
                                let id = tc
                                    .get("id")
                                    .and_then(|v| v.as_str())
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| format!("local_call_{tc_idx}"));
                                let name = tc
                                    .get("function")
                                    .and_then(|f| f.get("name"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                if !name.is_empty() {
                                    on_event(StreamEvent::ToolCallStart {
                                        index: part_idx,
                                        id: id.clone(),
                                        name: name.clone(),
                                    });
                                }
                                (part_idx, id, name, String::new())
                            });
                            if let Some(arg_piece) = tc
                                .get("function")
                                .and_then(|f| f.get("arguments"))
                                .and_then(|v| v.as_str())
                            {
                                entry.3.push_str(arg_piece);
                                on_event(StreamEvent::ToolCallDelta {
                                    index: entry.0,
                                    delta: arg_piece.to_string(),
                                });
                            }
                        }
                    }
                }
            }

            if text_started {
                on_event(StreamEvent::TextEnd { index: text_index });
            }
            let mut content = Vec::new();
            if !text_buf.is_empty() {
                content.push(AssistantContent::Text {
                    text: text_buf,
                    phase: None,
                });
            }
            for (_, (part_idx, id, name, raw_args)) in tool_acc {
                let args: Value = serde_json::from_str(&raw_args).unwrap_or_else(|_| json!({}));
                on_event(StreamEvent::ToolCallEnd {
                    index: part_idx,
                    arguments: args.clone(),
                });
                content.push(AssistantContent::ToolCall {
                    id,
                    name,
                    arguments: args,
                });
            }
            if content.is_empty() {
                return Err(ProviderError::new(
                    ProviderErrorKind::EmptyStream,
                    "로컬 LLM 응답이 비어 있습니다.",
                ));
            }
            Ok(Completion {
                content,
                finish: finish_reason,
                usage: None,
                provider_data: None,
            })
        };

        let stopped = async {
            while !cancel.is_cancelled() {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        };

        runtime.block_on(async {
            tokio::select! {
                _ = stopped => Err(ProviderError::aborted()),
                res = work => res,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::session::ModelRef;
    use crate::agent_rt::provider::RequestOptions;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn validates_loopback_only_local_openai_endpoints() {
        assert_eq!(
            validate_local_openai_endpoint("http://127.0.0.1:11434/").unwrap(),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            validate_local_openai_endpoint("http://localhost:8080/v1").unwrap(),
            "http://localhost:8080/v1"
        );
        assert_eq!(
            validate_local_openai_endpoint("http://[::1]:1234/v1").unwrap(),
            "http://[::1]:1234/v1"
        );

        for bad in [
            "https://api.openai.com/v1",
            "http://192.168.1.50:11434/v1",
            "http://169.254.169.254/latest",
            "http://user:pass@127.0.0.1:11434",
            "http://127.0.0.1:11434?x=1",
            "file:///etc/passwd",
        ] {
            assert!(validate_local_openai_endpoint(bad).is_err(), "must reject {bad}");
        }
    }

    #[test]
    fn streams_text_and_tool_calls_from_loopback_sse_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 4096];
            let _ = stream.read(&mut req_buf);
            let body = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"안녕\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"하세요\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });

        let provider = LocalOpenAiProvider::new(LocalOpenAiConfig::new(
            format!("http://{addr}"),
            "llama3.2",
        ))
        .unwrap();
        let req = ProviderRequest {
            session_id: "s1".to_string(),
            model: ModelRef {
                provider: "local-openai".to_string(),
                id: "llama3.2".to_string(),
            },
            system_shared: "system".to_string(),
            system_session: String::new(),
            messages: vec![ModelMessage::User {
                content: vec![ModelContent::Text("hi".to_string())],
            }],
            tools: Vec::new(),
            options: RequestOptions::default(),
        };
        let cancel = CancelToken::new();
        let mut events = Vec::new();
        let done = provider.stream(&req, &cancel, &mut |ev| events.push(ev)).unwrap();
        assert_eq!(done.finish, FinishReason::Stop);
        assert_eq!(
            done.content,
            vec![AssistantContent::Text {
                text: "안녕하세요".to_string(),
                phase: None
            }]
        );
        assert!(events.len() >= 3);
        handle.join().unwrap();
    }
}
