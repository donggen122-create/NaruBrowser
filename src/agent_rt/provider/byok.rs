//! Commercial BYOK API providers (OpenAI Platform, Anthropic Messages, Google Gemini).
//!
//! Security invariants:
//! - Endpoints are strictly pinned to official HTTPS URLs (no user-configurable base URLs).
//! - API keys are held in `ZeroizedSecret` (volatile-zeroed on drop, redacted in `Debug`) and sent
//!   exclusively in HTTP headers (`Authorization: Bearer`, `x-api-key`, `x-goog-api-key`), never URLs.
//! - HTTP redirects are disabled (`redirect::Policy::none()`) to prevent credential forwarding.
//! - Gemini model IDs undergo strict `[A-Za-z0-9._-]` validation before URL path formatting.

use super::local_openai::ZeroizedSecret;
use super::{
    Completion, FinishReason, ModelContent, ModelMessage, Provider, ProviderError,
    ProviderErrorKind, ProviderRequest, StreamEvent, ToolSpec,
};
use crate::agent_rt::clock::CancelToken;
use crate::agent_rt::model_options::ThinkingLevel;
use crate::agent_rt::session::ModelRef;
use crate::agent_rt::transcript::{AssistantContent, Usage};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::Duration;

const OPENAI_CHAT_URL: &str = "https://api.openai.com/v1/chat/completions";
const ANTHROPIC_MESSAGES_URL: &str = "https://api.anthropic.com/v1/messages";
const ANTHROPIC_VERSION: &str = "2023-06-01";
const GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/models";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_SSE_EVENT_BYTES: usize = 4 * 1024 * 1024;
const MAX_IMAGE_FILE_BYTES: usize = 8 * 1024 * 1024;
const ANTHROPIC_MAX_TOKENS: u64 = 8192;

#[derive(Default)]
struct SseFrameBuffer {
    pending: Vec<u8>,
    event_name: Option<String>,
    data: String,
    total_bytes: usize,
}

impl SseFrameBuffer {
    fn push(&mut self, chunk: &[u8]) -> Result<Vec<(Option<String>, String)>, ProviderError> {
        let bad = || ProviderError::new(ProviderErrorKind::Other, "API 스트림 형식이 올바르지 않습니다.");
        self.total_bytes = self.total_bytes.saturating_add(chunk.len());
        if self.total_bytes > MAX_RESPONSE_BYTES {
            return Err(ProviderError::new(
                ProviderErrorKind::Other,
                "API 응답 크기가 허용 상한을 초과했습니다.",
            ));
        }
        self.pending.extend_from_slice(chunk);
        let mut events = Vec::new();
        let mut start = 0usize;
        while let Some(pos) = self.pending[start..].iter().position(|b| *b == b'\n') {
            let line = self.pending[start..start + pos]
                .strip_suffix(b"\r")
                .unwrap_or(&self.pending[start..start + pos]);
            start += pos + 1;
            if line.is_empty() {
                if !self.data.is_empty() {
                    events.push((self.event_name.take(), std::mem::take(&mut self.data)));
                } else {
                    self.event_name = None;
                }
            } else if let Some(ev) = line.strip_prefix(b"event:") {
                let s = std::str::from_utf8(ev).map_err(|_| bad())?;
                self.event_name = Some(s.trim().to_string());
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

    fn flush(&mut self) -> Option<(Option<String>, String)> {
        if self.data.is_empty() {
            self.event_name = None;
            None
        } else {
            Some((self.event_name.take(), std::mem::take(&mut self.data)))
        }
    }
}

fn build_async_client() -> Result<reqwest::Client, ProviderError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| ProviderError::new(ProviderErrorKind::Connection, "HTTP 클라이언트를 초기화하지 못했습니다."))
}

fn run_cancellable<F>(cancel: &CancelToken, fut: F) -> Result<Completion, ProviderError>
where
    F: std::future::Future<Output = Result<Completion, ProviderError>>,
{
    if cancel.is_cancelled() {
        return Err(ProviderError::aborted());
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| ProviderError::new(ProviderErrorKind::Other, "API 런타임을 초기화하지 못했습니다."))?;
    let stopped = async {
        while !cancel.is_cancelled() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    let result = runtime.block_on(async {
        tokio::select! {
            _ = stopped => Err(ProviderError::aborted()),
            res = fut => res,
        }
    });
    runtime.shutdown_timeout(Duration::from_millis(100));
    result
}

fn sanitize_error_detail(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut words = Vec::new();
    let mut prev_bearer = false;
    for word in cleaned.split_whitespace() {
        let lower = word.to_ascii_lowercase();
        let looks_like_secret = prev_bearer
            || lower.contains("sk-")
            || lower.contains("aiza")
            || lower.contains("ya29.")
            || lower.contains("ghp_")
            || lower.contains("xox")
            || word.len() >= 40;
        if looks_like_secret {
            words.push("[redacted]");
            prev_bearer = false;
        } else {
            prev_bearer = lower == "bearer" || lower == "authorization:";
            words.push(word);
        }
    }
    let joined = words.join(" ");
    let mut out: String = joined.chars().take(max_chars).collect();
    out.truncate(out.trim_end().len());
    out
}

fn sanitize_retry_after(raw: Option<&str>) -> Option<String> {
    let text = raw?.trim();
    if text.is_empty() {
        return None;
    }
    let clean: String = text
        .chars()
        .filter(|c| c.is_ascii() && !c.is_control())
        .take(32)
        .collect();
    let trimmed = clean.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn extract_http_error_detail(body_text: &str, retry_after: Option<&str>) -> String {
    let mut parts = Vec::new();
    if let Ok(parsed) = serde_json::from_str::<Value>(body_text) {
        let err_type = parsed
            .get("error")
            .and_then(|e| {
                e.get("type")
                    .or_else(|| e.get("code"))
                    .or_else(|| e.get("status"))
            })
            .and_then(|v| v.as_str())
            .map(|s| sanitize_error_detail(s, 48))
            .filter(|s| !s.is_empty());
        let err_msg = parsed
            .get("error")
            .and_then(|e| {
                e.get("message")
                    .and_then(|v| v.as_str())
                    .or_else(|| e.as_str())
            })
            .or_else(|| parsed.get("message").and_then(|v| v.as_str()))
            .map(|s| sanitize_error_detail(s, 140))
            .filter(|s| !s.is_empty());
        let combined = match (err_type, err_msg) {
            (Some(t), Some(m)) => format!("{t}: {m}"),
            (None, Some(m)) => m,
            (Some(t), None) => t,
            (None, None) => String::new(),
        };
        let capped: String = combined.chars().take(160).collect();
        let capped = capped.trim();
        if !capped.is_empty() {
            parts.push(capped.to_string());
        }
    }
    if let Some(ra) = sanitize_retry_after(retry_after) {
        parts.push(format!("retry-after: {ra}"));
    }
    parts.join(", ")
}

fn map_http_error(
    label: &str,
    status: u16,
    retry_after: Option<&str>,
    body_text: &str,
) -> ProviderError {
    let lower = body_text.to_ascii_lowercase();
    let kind = if status == 401 || status == 403 {
        ProviderErrorKind::Auth
    } else if status == 429 {
        ProviderErrorKind::UsageLimit
    } else if status == 400
        && (lower.contains("context")
            || lower.contains("too long")
            || lower.contains("token limit")
            || lower.contains("maximum context"))
    {
        ProviderErrorKind::ContextOverflow
    } else if status == 503 || status == 529 {
        ProviderErrorKind::Overloaded
    } else if (500..=599).contains(&status) {
        ProviderErrorKind::Server
    } else {
        ProviderErrorKind::Other
    };
    let mut message = match kind {
        ProviderErrorKind::Auth => format!("{label} API 인증에 실패했습니다 (HTTP {status}). API 키를 확인해 주세요."),
        ProviderErrorKind::UsageLimit => format!("{label} API 사용 한도 또는 요청 제한에 도달했습니다 (HTTP {status})."),
        ProviderErrorKind::ContextOverflow => format!("{label} 요청이 모델의 최대 입력 길이를 초과했습니다."),
        ProviderErrorKind::Overloaded => format!("{label} API 서버가 혼잡합니다 (HTTP {status})."),
        ProviderErrorKind::Server => format!("{label} API 서버 오류가 발생했습니다 (HTTP {status})."),
        _ => format!("{label} API 요청이 거부되었습니다 (HTTP {status})."),
    };
    let detail = extract_http_error_detail(body_text, retry_after);
    if !detail.is_empty() {
        message.push_str(&format!(" ({detail})"));
    }
    ProviderError::new(kind, message)
}

fn prompt_cache_key(system_shared: &str) -> String {
    let digest = Sha256::digest(system_shared.as_bytes());
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        let _ = write!(hex, "{byte:02x}");
    }
    format!("naru-byok-{hex}")
}

fn combined_system(request: &ProviderRequest) -> String {
    if request.system_session.trim().is_empty() {
        request.system_shared.clone()
    } else if request.system_shared.trim().is_empty() {
        request.system_session.clone()
    } else {
        format!("{}\n\n{}", request.system_shared, request.system_session)
    }
}

fn read_image_base64(path: &std::path::Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_IMAGE_FILE_BYTES as u64 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() > MAX_IMAGE_FILE_BYTES {
        return None;
    }
    Some(STANDARD.encode(bytes))
}

fn tool_result_text(content: &[ModelContent]) -> String {
    content
        .iter()
        .map(|p| match p {
            ModelContent::Text(t) => t.as_str(),
            ModelContent::Image { .. } => "[Image result omitted]",
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ============================================================================
// 1. OpenAI Platform API Provider (api.openai.com/v1/chat/completions)
// ============================================================================

pub struct ByokOpenAiProvider {
    api_key: ZeroizedSecret,
    endpoint_url: String,
}

impl ByokOpenAiProvider {
    pub fn new(api_key: ZeroizedSecret) -> Self {
        Self {
            api_key,
            endpoint_url: OPENAI_CHAT_URL.to_string(),
        }
    }

    #[cfg(test)]
    pub fn with_test_endpoint(api_key: ZeroizedSecret, endpoint_url: String) -> Self {
        Self {
            api_key,
            endpoint_url,
        }
    }

    fn build_request_body(&self, request: &ProviderRequest) -> Value {
        let mut messages = Vec::new();
        let sys = combined_system(request);
        if !sys.trim().is_empty() {
            messages.push(json!({ "role": "system", "content": sys }));
        }
        let mut pending_tool_images: Vec<Value> = Vec::new();
        let flush_tool_images = |msgs: &mut Vec<Value>, pending: &mut Vec<Value>| {
            if pending.is_empty() {
                return;
            }
            let mut parts = vec![json!({
                "type": "text",
                "text": "Images from the tool results above.",
            })];
            parts.append(pending);
            msgs.push(json!({ "role": "user", "content": parts }));
        };
        for msg in &request.messages {
            if !matches!(msg, ModelMessage::ToolResult { .. }) {
                flush_tool_images(&mut messages, &mut pending_tool_images);
            }
            match msg {
                ModelMessage::User { content } => {
                    let parts: Vec<Value> = content
                        .iter()
                        .map(|part| match part {
                            ModelContent::Text(text) => json!({ "type": "text", "text": text }),
                            ModelContent::Image { path, mime_type } => {
                                if let Some(b64) = read_image_base64(path) {
                                    json!({
                                        "type": "image_url",
                                        "image_url": { "url": format!("data:{mime_type};base64,{b64}") }
                                    })
                                } else {
                                    json!({ "type": "text", "text": "[Image omitted]" })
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
                    obj.insert("role".into(), json!("assistant"));
                    obj.insert(
                        "content".into(),
                        if text_buf.is_empty() {
                            Value::Null
                        } else {
                            json!(text_buf)
                        },
                    );
                    if !tool_calls.is_empty() {
                        obj.insert("tool_calls".into(), Value::Array(tool_calls));
                    }
                    messages.push(Value::Object(obj));
                }
                ModelMessage::ToolResult {
                    tool_call_id,
                    content,
                    ..
                } => {
                    let mut text_parts: Vec<&str> = Vec::new();
                    for part in content {
                        match part {
                            ModelContent::Text(t) => text_parts.push(t.as_str()),
                            ModelContent::Image { path, mime_type } => {
                                if let Some(b64) = read_image_base64(path) {
                                    pending_tool_images.push(json!({
                                        "type": "image_url",
                                        "image_url": { "url": format!("data:{mime_type};base64,{b64}") }
                                    }));
                                    text_parts.push("[The image follows in the next message.]");
                                } else {
                                    text_parts.push("[Image omitted]");
                                }
                            }
                        }
                    }
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": tool_call_id,
                        "content": text_parts.join("\n"),
                    }));
                }
            }
        }
        flush_tool_images(&mut messages, &mut pending_tool_images);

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

        let mut body = serde_json::Map::new();
        body.insert("model".into(), json!(request.model.id));
        body.insert("messages".into(), Value::Array(messages));
        body.insert("stream".into(), json!(true));
        body.insert("stream_options".into(), json!({ "include_usage": true }));
        if !request.system_shared.trim().is_empty() {
            body.insert("prompt_cache_key".into(), json!(prompt_cache_key(&request.system_shared)));
        }
        if let Some(level) = request.options.thinking_level {
            if request.model.id.starts_with('o') || request.model.id.starts_with("gpt-5") {
                body.insert("reasoning_effort".into(), json!(level.api_effort()));
            }
        }
        if !tools.is_empty() {
            body.insert("tools".into(), Value::Array(tools));
        }
        Value::Object(body)
    }
}

impl Provider for ByokOpenAiProvider {
    fn context_window(&self, model: &ModelRef) -> Option<u64> {
        if model.id.starts_with("gpt-4.1") {
            Some(1_000_000)
        } else if model.id.starts_with("gpt-5") {
            Some(272_000)
        } else if model.id.starts_with("o1")
            || model.id.starts_with("o3")
            || model.id.starts_with("o4")
        {
            Some(200_000)
        } else {
            Some(128_000)
        }
    }

    fn stream(
        &self,
        request: &ProviderRequest,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<Completion, ProviderError> {
        let token = self.api_key.as_str()?.to_string();
        let body = self.build_request_body(request);
        let endpoint = self.endpoint_url.clone();

        run_cancellable(cancel, async move {
            let client = build_async_client()?;
            let mut resp = client
                .post(&endpoint)
                .bearer_auth(token)
                .json(&body)
                .send()
                .await
                .map_err(|err| {
                    if err.is_timeout() {
                        ProviderError::new(ProviderErrorKind::Timeout, "OpenAI API 응답 시간이 초과되었습니다.")
                    } else {
                        ProviderError::new(ProviderErrorKind::Connection, "OpenAI API 서버에 연결하지 못했습니다.")
                    }
                })?;

            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                let retry_after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let err_body = resp.text().await.unwrap_or_default();
                return Err(map_http_error(
                    "OpenAI",
                    status,
                    retry_after.as_deref(),
                    &err_body,
                ));
            }

            let mut sse = SseFrameBuffer::default();
            let mut text_started = false;
            let mut text_index = 0usize;
            let mut next_part_index = 0usize;
            let mut text_buf = String::new();
            let mut finish_reason = FinishReason::Stop;
            let mut usage: Option<Usage> = None;
            let mut tool_acc: BTreeMap<usize, (usize, String, String, String)> = BTreeMap::new();

            loop {
                let Some(chunk) = resp
                    .chunk()
                    .await
                    .map_err(|_| ProviderError::new(ProviderErrorKind::Connection, "OpenAI API 스트림 연결이 끊겼습니다."))?
                else {
                    break;
                };
                for (_, raw_event) in sse.push(&chunk)? {
                    if raw_event == "[DONE]" {
                        break;
                    }
                    let parsed: Value = serde_json::from_str(&raw_event)
                        .map_err(|_| ProviderError::new(ProviderErrorKind::Other, "OpenAI 스트림 JSON 파싱 오류"))?;
                    if let Some(u) = parsed.get("usage").and_then(|v| v.as_object()) {
                        let input = u.get("prompt_tokens").and_then(|v| v.as_u64());
                        let output = u.get("completion_tokens").and_then(|v| v.as_u64());
                        let cache_read = u
                            .get("prompt_tokens_details")
                            .and_then(|d| d.get("cached_tokens"))
                            .and_then(|v| v.as_u64());
                        let total_tokens = u.get("total_tokens").and_then(|v| v.as_u64());
                        usage = Some(Usage {
                            input,
                            output,
                            cache_read,
                            cache_write: None,
                            total_tokens,
                        });
                    }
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
                                    .unwrap_or_else(|| format!("openai_call_{tc_idx}"));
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
                    "OpenAI API 응답이 비어 있습니다.",
                ));
            }
            Ok(Completion {
                content,
                finish: finish_reason,
                usage,
                provider_data: None,
            })
        })
    }
}

// ============================================================================
// 2. Anthropic Messages API Provider (api.anthropic.com/v1/messages)
// ============================================================================

pub struct ByokAnthropicProvider {
    api_key: ZeroizedSecret,
    endpoint_url: String,
}

impl ByokAnthropicProvider {
    pub fn new(api_key: ZeroizedSecret) -> Self {
        Self {
            api_key,
            endpoint_url: ANTHROPIC_MESSAGES_URL.to_string(),
        }
    }

    #[cfg(test)]
    pub fn with_test_endpoint(api_key: ZeroizedSecret, endpoint_url: String) -> Self {
        Self {
            api_key,
            endpoint_url,
        }
    }

    fn build_request_body(&self, request: &ProviderRequest) -> Value {
        let mut messages: Vec<(String, Vec<Value>)> = Vec::new();
        let push_msg = |msgs: &mut Vec<(String, Vec<Value>)>, role: &str, mut blocks: Vec<Value>| {
            if blocks.is_empty() {
                return;
            }
            if let Some((last_role, last_blocks)) = msgs.last_mut() {
                if last_role == role {
                    last_blocks.append(&mut blocks);
                    return;
                }
            }
            msgs.push((role.to_string(), blocks));
        };

        for msg in &request.messages {
            match msg {
                ModelMessage::User { content } => {
                    let blocks: Vec<Value> = content
                        .iter()
                        .map(|part| match part {
                            ModelContent::Text(text) => json!({ "type": "text", "text": text }),
                            ModelContent::Image { path, mime_type } => {
                                if let Some(b64) = read_image_base64(path) {
                                    json!({
                                        "type": "image",
                                        "source": {
                                            "type": "base64",
                                            "media_type": mime_type,
                                            "data": b64,
                                        }
                                    })
                                } else {
                                    json!({ "type": "text", "text": "[Image omitted]" })
                                }
                            }
                        })
                        .collect();
                    push_msg(&mut messages, "user", blocks);
                }
                ModelMessage::Assistant { content, .. } => {
                    let mut blocks = Vec::new();
                    for item in content {
                        match item {
                            AssistantContent::Text { text, .. } if !text.is_empty() => {
                                blocks.push(json!({ "type": "text", "text": text }));
                            }
                            AssistantContent::ToolCall { id, name, arguments } => {
                                blocks.push(json!({
                                    "type": "tool_use",
                                    "id": id,
                                    "name": name,
                                    "input": arguments,
                                }));
                            }
                            AssistantContent::Text { .. } | AssistantContent::Thinking { .. } => {}
                        }
                    }
                    push_msg(&mut messages, "assistant", blocks);
                }
                ModelMessage::ToolResult {
                    tool_call_id,
                    content,
                    is_error,
                    ..
                } => {
                    let content_val = if content.iter().any(|p| matches!(p, ModelContent::Image { .. })) {
                        let mut blocks = Vec::new();
                        let mut has_image = false;
                        for part in content {
                            match part {
                                ModelContent::Text(t) => {
                                    if !t.is_empty() {
                                        blocks.push(json!({ "type": "text", "text": t }));
                                    }
                                }
                                ModelContent::Image { path, mime_type } => {
                                    if let Some(b64) = read_image_base64(path) {
                                        has_image = true;
                                        blocks.push(json!({
                                            "type": "image",
                                            "source": {
                                                "type": "base64",
                                                "media_type": mime_type,
                                                "data": b64,
                                            }
                                        }));
                                    } else {
                                        blocks.push(json!({ "type": "text", "text": "[Image omitted]" }));
                                    }
                                }
                            }
                        }
                        if has_image {
                            Value::Array(blocks)
                        } else {
                            let text = content
                                .iter()
                                .map(|p| match p {
                                    ModelContent::Text(t) => t.as_str(),
                                    ModelContent::Image { .. } => "[Image omitted]",
                                })
                                .collect::<Vec<_>>()
                                .join("\n");
                            json!(text)
                        }
                    } else {
                        json!(tool_result_text(content))
                    };
                    let block = json!({
                        "type": "tool_result",
                        "tool_use_id": tool_call_id,
                        "content": content_val,
                        "is_error": is_error,
                    });
                    push_msg(&mut messages, "user", vec![block]);
                }
            }
        }

        let api_messages: Vec<Value> = messages
            .into_iter()
            .map(|(role, content)| json!({ "role": role, "content": content }))
            .collect();

        let mut tools: Vec<Value> = request
            .tools
            .iter()
            .map(|t: &ToolSpec| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                })
            })
            .collect();
        if let Some(last_tool) = tools.last_mut().and_then(|v| v.as_object_mut()) {
            last_tool.insert("cache_control".into(), json!({ "type": "ephemeral" }));
        }

        let (max_tokens, budget_tokens) = match request.options.thinking_level {
            None | Some(ThinkingLevel::Off) => (ANTHROPIC_MAX_TOKENS, 0u64),
            Some(ThinkingLevel::Minimal | ThinkingLevel::Low) => (10_240, 2_048),
            Some(ThinkingLevel::Medium) => (14_336, 6_144),
            Some(ThinkingLevel::High) => (20_480, 12_288),
            Some(ThinkingLevel::Xhigh | ThinkingLevel::Max) => (32_768, 24_576),
        };

        let mut body = serde_json::Map::new();
        body.insert("model".into(), json!(request.model.id));
        body.insert("max_tokens".into(), json!(max_tokens));
        body.insert("stream".into(), json!(true));
        if budget_tokens > 0 {
            body.insert(
                "thinking".into(),
                json!({ "type": "enabled", "budget_tokens": budget_tokens }),
            );
        }
        if !request.system_shared.trim().is_empty() {
            let mut sys_blocks = vec![json!({
                "type": "text",
                "text": request.system_shared,
                "cache_control": { "type": "ephemeral" },
            })];
            if !request.system_session.trim().is_empty() {
                sys_blocks.push(json!({
                    "type": "text",
                    "text": request.system_session,
                }));
            }
            body.insert("system".into(), Value::Array(sys_blocks));
        } else if !request.system_session.trim().is_empty() {
            body.insert("system".into(), json!(request.system_session));
        }
        body.insert("messages".into(), Value::Array(api_messages));
        if !tools.is_empty() {
            body.insert("tools".into(), Value::Array(tools));
        }
        Value::Object(body)
    }
}

enum AnthropicBlock {
    Text { part_idx: usize, buf: String },
    Thinking { part_idx: usize, buf: String },
    ToolUse { part_idx: usize, id: String, name: String, raw_json: String },
}

impl Provider for ByokAnthropicProvider {
    fn context_window(&self, _model: &ModelRef) -> Option<u64> {
        Some(200_000)
    }

    fn stream(
        &self,
        request: &ProviderRequest,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<Completion, ProviderError> {
        let token = self.api_key.as_str()?.to_string();
        let body = self.build_request_body(request);
        let endpoint = self.endpoint_url.clone();

        run_cancellable(cancel, async move {
            let client = build_async_client()?;
            let mut resp = client
                .post(&endpoint)
                .header("x-api-key", token)
                .header("anthropic-version", ANTHROPIC_VERSION)
                .json(&body)
                .send()
                .await
                .map_err(|err| {
                    if err.is_timeout() {
                        ProviderError::new(ProviderErrorKind::Timeout, "Anthropic API 응답 시간이 초과되었습니다.")
                    } else {
                        ProviderError::new(ProviderErrorKind::Connection, "Anthropic API 서버에 연결하지 못했습니다.")
                    }
                })?;

            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                let retry_after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let err_body = resp.text().await.unwrap_or_default();
                return Err(map_http_error(
                    "Anthropic",
                    status,
                    retry_after.as_deref(),
                    &err_body,
                ));
            }

            let mut sse = SseFrameBuffer::default();
            let mut blocks: BTreeMap<usize, AnthropicBlock> = BTreeMap::new();
            let mut finished_blocks: Vec<(usize, AssistantContent)> = Vec::new();
            let mut next_part_index = 0usize;
            let mut finish_reason = FinishReason::Stop;
            let mut usage = Usage::default();
            let mut saw_usage = false;

            let mut handle_frame = |event_name: Option<String>, raw_data: String| -> Result<(), ProviderError> {
                if raw_data == "[DONE]" {
                    return Ok(());
                }
                let parsed: Value = serde_json::from_str(&raw_data)
                    .map_err(|_| ProviderError::new(ProviderErrorKind::Other, "Anthropic 스트림 JSON 파싱 오류"))?;
                let ty = event_name
                    .as_deref()
                    .or_else(|| parsed.get("type").and_then(|v| v.as_str()))
                    .unwrap_or("");
                match ty {
                    "message_start" => {
                        if let Some(u) = parsed.get("message").and_then(|m| m.get("usage")) {
                            usage.input = u.get("input_tokens").and_then(|v| v.as_u64()).or(usage.input);
                            usage.cache_read = u.get("cache_read_input_tokens").and_then(|v| v.as_u64()).or(usage.cache_read);
                            usage.cache_write = u.get("cache_creation_input_tokens").and_then(|v| v.as_u64()).or(usage.cache_write);
                            saw_usage = true;
                        }
                    }
                    "content_block_start" => {
                        let block_idx = parsed.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        let Some(cb) = parsed.get("content_block") else { return Ok(()); };
                        let cb_type = cb.get("type").and_then(|v| v.as_str()).unwrap_or("");
                        let part_idx = next_part_index;
                        next_part_index += 1;
                        match cb_type {
                            "thinking" => {
                                on_event(StreamEvent::ThinkingStart { index: part_idx });
                                blocks.insert(block_idx, AnthropicBlock::Thinking { part_idx, buf: String::new() });
                            }
                            "tool_use" => {
                                let id = cb.get("id").and_then(|v| v.as_str()).unwrap_or("toolu_call").to_string();
                                let name = cb.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                on_event(StreamEvent::ToolCallStart {
                                    index: part_idx,
                                    id: id.clone(),
                                    name: name.clone(),
                                });
                                blocks.insert(block_idx, AnthropicBlock::ToolUse {
                                    part_idx,
                                    id,
                                    name,
                                    raw_json: String::new(),
                                });
                            }
                            _ => {
                                on_event(StreamEvent::TextStart { index: part_idx, phase: None });
                                blocks.insert(block_idx, AnthropicBlock::Text { part_idx, buf: String::new() });
                            }
                        }
                    }
                    "content_block_delta" => {
                        let block_idx = parsed.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        let Some(delta) = parsed.get("delta") else { return Ok(()); };
                        let Some(block) = blocks.get_mut(&block_idx) else { return Ok(()); };
                        match block {
                            AnthropicBlock::Text { part_idx, buf } => {
                                if let Some(t) = delta.get("text").and_then(|v| v.as_str()) {
                                    if !t.is_empty() {
                                        buf.push_str(t);
                                        on_event(StreamEvent::TextDelta {
                                            index: *part_idx,
                                            delta: t.to_string(),
                                        });
                                    }
                                }
                            }
                            AnthropicBlock::Thinking { part_idx, buf } => {
                                if let Some(t) = delta.get("thinking").and_then(|v| v.as_str()) {
                                    if !t.is_empty() {
                                        buf.push_str(t);
                                        on_event(StreamEvent::ThinkingDelta {
                                            index: *part_idx,
                                            delta: t.to_string(),
                                        });
                                    }
                                }
                            }
                            AnthropicBlock::ToolUse { part_idx, raw_json, .. } => {
                                if let Some(p) = delta.get("partial_json").and_then(|v| v.as_str()) {
                                    raw_json.push_str(p);
                                    on_event(StreamEvent::ToolCallDelta {
                                        index: *part_idx,
                                        delta: p.to_string(),
                                    });
                                }
                            }
                        }
                    }
                    "content_block_stop" => {
                        let block_idx = parsed.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        if let Some(block) = blocks.remove(&block_idx) {
                            match block {
                                AnthropicBlock::Text { part_idx, buf } => {
                                    on_event(StreamEvent::TextEnd { index: part_idx });
                                    if !buf.is_empty() {
                                        finished_blocks.push((part_idx, AssistantContent::Text { text: buf, phase: None }));
                                    }
                                }
                                AnthropicBlock::Thinking { part_idx, buf } => {
                                    on_event(StreamEvent::ThinkingEnd { index: part_idx });
                                    if !buf.is_empty() {
                                        finished_blocks.push((part_idx, AssistantContent::Thinking { thinking: buf }));
                                    }
                                }
                                AnthropicBlock::ToolUse { part_idx, id, name, raw_json } => {
                                    let args: Value = if raw_json.trim().is_empty() {
                                        json!({})
                                    } else {
                                        serde_json::from_str(&raw_json).unwrap_or_else(|_| json!({}))
                                    };
                                    on_event(StreamEvent::ToolCallEnd {
                                        index: part_idx,
                                        arguments: args.clone(),
                                    });
                                    finished_blocks.push((part_idx, AssistantContent::ToolCall { id, name, arguments: args }));
                                }
                            }
                        }
                    }
                    "message_delta" => {
                        if let Some(sr) = parsed.get("delta").and_then(|d| d.get("stop_reason")).and_then(|v| v.as_str()) {
                            finish_reason = match sr {
                                "tool_use" => FinishReason::ToolUse,
                                "max_tokens" => FinishReason::Length,
                                _ => FinishReason::Stop,
                            };
                        }
                        if let Some(u) = parsed.get("usage") {
                            usage.output = u.get("output_tokens").and_then(|v| v.as_u64()).or(usage.output);
                            saw_usage = true;
                        }
                    }
                    "error" => {
                        let err_type = parsed.get("error").and_then(|e| e.get("type")).and_then(|v| v.as_str()).unwrap_or("");
                        let kind = match err_type {
                            "authentication_error" => ProviderErrorKind::Auth,
                            "rate_limit_error" => ProviderErrorKind::UsageLimit,
                            "overloaded_error" => ProviderErrorKind::Overloaded,
                            _ => ProviderErrorKind::Server,
                        };
                        return Err(ProviderError::new(
                            kind,
                            format!("Anthropic API 스트림 오류가 발생했습니다 ({err_type})."),
                        ));
                    }
                    _ => {}
                }
                Ok(())
            };

            loop {
                let Some(chunk) = resp
                    .chunk()
                    .await
                    .map_err(|_| ProviderError::new(ProviderErrorKind::Connection, "Anthropic API 스트림 연결이 끊겼습니다."))?
                else {
                    break;
                };
                for (ev_name, data) in sse.push(&chunk)? {
                    handle_frame(ev_name, data)?;
                }
            }
            if let Some((ev_name, data)) = sse.flush() {
                handle_frame(ev_name, data)?;
            }

            // Close any unclosed blocks on EOF
            for (_, block) in blocks {
                match block {
                    AnthropicBlock::Text { part_idx, buf } => {
                        on_event(StreamEvent::TextEnd { index: part_idx });
                        if !buf.is_empty() {
                            finished_blocks.push((part_idx, AssistantContent::Text { text: buf, phase: None }));
                        }
                    }
                    AnthropicBlock::Thinking { part_idx, buf } => {
                        on_event(StreamEvent::ThinkingEnd { index: part_idx });
                        if !buf.is_empty() {
                            finished_blocks.push((part_idx, AssistantContent::Thinking { thinking: buf }));
                        }
                    }
                    AnthropicBlock::ToolUse { part_idx, id, name, raw_json } => {
                        let args: Value = serde_json::from_str(&raw_json).unwrap_or_else(|_| json!({}));
                        on_event(StreamEvent::ToolCallEnd { index: part_idx, arguments: args.clone() });
                        finished_blocks.push((part_idx, AssistantContent::ToolCall { id, name, arguments: args }));
                    }
                }
            }

            finished_blocks.sort_by_key(|(idx, _)| *idx);
            let content: Vec<AssistantContent> = finished_blocks.into_iter().map(|(_, c)| c).collect();
            if content.is_empty() {
                return Err(ProviderError::new(
                    ProviderErrorKind::EmptyStream,
                    "Anthropic API 응답이 비어 있습니다.",
                ));
            }
            Ok(Completion {
                content,
                finish: finish_reason,
                usage: saw_usage.then_some(usage),
                provider_data: None,
            })
        })
    }
}

// ============================================================================
// 3. Google Gemini Developer API Provider (generativelanguage.googleapis.com)
// ============================================================================

pub struct ByokGeminiProvider {
    api_key: ZeroizedSecret,
    base_url: String,
}

pub(crate) fn validate_gemini_model_id(raw: &str) -> Result<String, ProviderError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 96
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(ProviderError::new(
            ProviderErrorKind::Other,
            "Gemini 모델 ID 형식이 올바르지 않습니다.",
        ));
    }
    Ok(trimmed.to_string())
}

impl ByokGeminiProvider {
    pub fn new(api_key: ZeroizedSecret) -> Self {
        Self {
            api_key,
            base_url: GEMINI_BASE_URL.to_string(),
        }
    }

    #[cfg(test)]
    pub fn with_test_base_url(api_key: ZeroizedSecret, base_url: String) -> Self {
        Self { api_key, base_url }
    }

    fn build_request_body(&self, request: &ProviderRequest) -> Value {
        let mut contents = Vec::new();
        for msg in &request.messages {
            match msg {
                ModelMessage::User { content } => {
                    let parts: Vec<Value> = content
                        .iter()
                        .map(|part| match part {
                            ModelContent::Text(text) => json!({ "text": text }),
                            ModelContent::Image { path, mime_type } => {
                                if let Some(b64) = read_image_base64(path) {
                                    json!({
                                        "inlineData": {
                                            "mimeType": mime_type,
                                            "data": b64,
                                        }
                                    })
                                } else {
                                    json!({ "text": "[Image omitted]" })
                                }
                            }
                        })
                        .collect();
                    if !parts.is_empty() {
                        contents.push(json!({ "role": "user", "parts": parts }));
                    }
                }
                ModelMessage::Assistant { content, .. } => {
                    let mut parts = Vec::new();
                    for item in content {
                        match item {
                            AssistantContent::Text { text, .. } if !text.is_empty() => {
                                parts.push(json!({ "text": text }));
                            }
                            AssistantContent::ToolCall { name, arguments, .. } => {
                                parts.push(json!({
                                    "functionCall": {
                                        "name": name,
                                        "args": arguments,
                                    }
                                }));
                            }
                            AssistantContent::Text { .. } | AssistantContent::Thinking { .. } => {}
                        }
                    }
                    if !parts.is_empty() {
                        contents.push(json!({ "role": "model", "parts": parts }));
                    }
                }
                ModelMessage::ToolResult {
                    tool_name,
                    content,
                    is_error,
                    ..
                } => {
                    let mut text_parts: Vec<&str> = Vec::new();
                    let mut inline_parts: Vec<Value> = Vec::new();
                    for part in content {
                        match part {
                            ModelContent::Text(t) => text_parts.push(t.as_str()),
                            ModelContent::Image { path, mime_type } => {
                                if let Some(b64) = read_image_base64(path) {
                                    text_parts.push("[The image follows.]");
                                    inline_parts.push(json!({
                                        "inlineData": {
                                            "mimeType": mime_type,
                                            "data": b64,
                                        }
                                    }));
                                } else {
                                    text_parts.push("[Image omitted]");
                                }
                            }
                        }
                    }
                    let output_text = text_parts.join("\n");
                    let response_obj = if *is_error {
                        json!({ "error": output_text })
                    } else {
                        json!({ "result": output_text })
                    };
                    let mut new_parts = vec![json!({
                        "functionResponse": {
                            "name": tool_name,
                            "response": response_obj,
                        }
                    })];
                    new_parts.extend(inline_parts);
                    if let Some(last_parts) = contents
                        .last_mut()
                        .filter(|c| c.get("role").and_then(|r| r.as_str()) == Some("user"))
                        .and_then(|c| c.get_mut("parts"))
                        .and_then(|p| p.as_array_mut())
                    {
                        last_parts.extend(new_parts);
                    } else {
                        contents.push(json!({
                            "role": "user",
                            "parts": new_parts,
                        }));
                    }
                }
            }
        }

        let mut body = serde_json::Map::new();
        let sys = combined_system(request);
        if !sys.trim().is_empty() {
            body.insert(
                "systemInstruction".into(),
                json!({ "parts": [{ "text": sys }] }),
            );
        }
        body.insert("contents".into(), Value::Array(contents));
        if !request.tools.is_empty() {
            let decls: Vec<Value> = request
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    })
                })
                .collect();
            body.insert("tools".into(), json!([{ "functionDeclarations": decls }]));
        }
        if let Some(level) = request.options.thinking_level {
            let thinking_cfg = match level {
                ThinkingLevel::Off => {
                    let budget = if request.model.id.contains("-pro") { 128 } else { 0 };
                    if budget == 0 {
                        json!({ "thinkingBudget": 0 })
                    } else {
                        json!({ "thinkingBudget": budget, "includeThoughts": false })
                    }
                }
                ThinkingLevel::Minimal => json!({ "thinkingBudget": 1024, "includeThoughts": true }),
                ThinkingLevel::Low => json!({ "thinkingBudget": 2048, "includeThoughts": true }),
                ThinkingLevel::Medium => json!({ "thinkingBudget": 6144, "includeThoughts": true }),
                ThinkingLevel::High => json!({ "thinkingBudget": 12288, "includeThoughts": true }),
                ThinkingLevel::Xhigh | ThinkingLevel::Max => {
                    json!({ "thinkingBudget": 24576, "includeThoughts": true })
                }
            };
            body.insert(
                "generationConfig".into(),
                json!({ "thinkingConfig": thinking_cfg }),
            );
        }
        Value::Object(body)
    }
}

impl Provider for ByokGeminiProvider {
    fn context_window(&self, _model: &ModelRef) -> Option<u64> {
        Some(1_000_000)
    }

    fn stream(
        &self,
        request: &ProviderRequest,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<Completion, ProviderError> {
        let model_id = validate_gemini_model_id(&request.model.id)?;
        let token = self.api_key.as_str()?.to_string();
        let body = self.build_request_body(request);
        let endpoint = format!(
            "{}/{}:streamGenerateContent?alt=sse",
            self.base_url.trim_end_matches('/'),
            model_id
        );

        run_cancellable(cancel, async move {
            let client = build_async_client()?;
            let mut resp = client
                .post(&endpoint)
                .header("x-goog-api-key", token)
                .json(&body)
                .send()
                .await
                .map_err(|err| {
                    if err.is_timeout() {
                        ProviderError::new(ProviderErrorKind::Timeout, "Gemini API 응답 시간이 초과되었습니다.")
                    } else {
                        ProviderError::new(ProviderErrorKind::Connection, "Gemini API 서버에 연결하지 못했습니다.")
                    }
                })?;

            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                let retry_after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let err_body = resp.text().await.unwrap_or_default();
                return Err(map_http_error(
                    "Gemini",
                    status,
                    retry_after.as_deref(),
                    &err_body,
                ));
            }

            let mut sse = SseFrameBuffer::default();
            let mut next_part_index = 0usize;
            let mut text_started = false;
            let mut text_index = 0usize;
            let mut text_buf = String::new();
            let mut thinking_started = false;
            let mut thinking_index = 0usize;
            let mut thinking_buf = String::new();
            let mut content: Vec<AssistantContent> = Vec::new();
            let mut finish_reason = FinishReason::Stop;
            let mut has_tool_call = false;
            let mut usage = Usage::default();
            let mut saw_usage = false;
            let mut call_seq = 0usize;

            let close_thinking = |on_event: &mut dyn FnMut(StreamEvent),
                                  started: &mut bool,
                                  idx: usize,
                                  buf: &mut String,
                                  out: &mut Vec<AssistantContent>| {
                if *started {
                    on_event(StreamEvent::ThinkingEnd { index: idx });
                    *started = false;
                    if !buf.is_empty() {
                        out.push(AssistantContent::Thinking {
                            thinking: std::mem::take(buf),
                        });
                    }
                }
            };
            let close_text = |on_event: &mut dyn FnMut(StreamEvent),
                              started: &mut bool,
                              idx: usize,
                              buf: &mut String,
                              out: &mut Vec<AssistantContent>| {
                if *started {
                    on_event(StreamEvent::TextEnd { index: idx });
                    *started = false;
                    if !buf.is_empty() {
                        out.push(AssistantContent::Text {
                            text: std::mem::take(buf),
                            phase: None,
                        });
                    }
                }
            };

            loop {
                let Some(chunk) = resp
                    .chunk()
                    .await
                    .map_err(|_| ProviderError::new(ProviderErrorKind::Connection, "Gemini API 스트림 연결이 끊겼습니다."))?
                else {
                    break;
                };
                for (_, raw_event) in sse.push(&chunk)? {
                    if raw_event == "[DONE]" {
                        break;
                    }
                    let parsed: Value = serde_json::from_str(&raw_event)
                        .map_err(|_| ProviderError::new(ProviderErrorKind::Other, "Gemini 스트림 JSON 파싱 오류"))?;
                    if let Some(um) = parsed.get("usageMetadata") {
                        usage.input = um.get("promptTokenCount").and_then(|v| v.as_u64()).or(usage.input);
                        let cand = um.get("candidatesTokenCount").and_then(|v| v.as_u64()).unwrap_or(0);
                        let thoughts = um.get("thoughtsTokenCount").and_then(|v| v.as_u64()).unwrap_or(0);
                        usage.output = Some(cand.saturating_add(thoughts).max(usage.output.unwrap_or(0)));
                        usage.cache_read = um
                            .get("cachedContentTokenCount")
                            .and_then(|v| v.as_u64())
                            .or(usage.cache_read);
                        saw_usage = true;
                    }
                    let Some(cand) = parsed.get("candidates").and_then(|c| c.as_array()).and_then(|a| a.first()) else {
                        continue;
                    };
                    if let Some(fr) = cand.get("finishReason").and_then(|v| v.as_str()) {
                        finish_reason = match fr {
                            "MAX_TOKENS" => FinishReason::Length,
                            _ => FinishReason::Stop,
                        };
                    }
                    let Some(parts) = cand.get("content").and_then(|c| c.get("parts")).and_then(|p| p.as_array()) else {
                        continue;
                    };
                    for part in parts {
                        if let Some(fc) = part.get("functionCall") {
                            close_thinking(on_event, &mut thinking_started, thinking_index, &mut thinking_buf, &mut content);
                            close_text(on_event, &mut text_started, text_index, &mut text_buf, &mut content);
                            let name = fc.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                            if !name.is_empty() {
                                call_seq += 1;
                                let id = fc
                                    .get("id")
                                    .and_then(|v| v.as_str())
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| format!("gemini_call_{call_seq}"));
                                let part_idx = next_part_index;
                                next_part_index += 1;
                                on_event(StreamEvent::ToolCallStart {
                                    index: part_idx,
                                    id: id.clone(),
                                    name: name.clone(),
                                });
                                let args_json = serde_json::to_string(&args).unwrap_or_else(|_| "{}".to_string());
                                on_event(StreamEvent::ToolCallDelta {
                                    index: part_idx,
                                    delta: args_json,
                                });
                                on_event(StreamEvent::ToolCallEnd {
                                    index: part_idx,
                                    arguments: args.clone(),
                                });
                                content.push(AssistantContent::ToolCall { id, name, arguments: args });
                                has_tool_call = true;
                            }
                            continue;
                        }
                        if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                            if t.is_empty() {
                                continue;
                            }
                            let is_thought = part.get("thought").and_then(|v| v.as_bool()) == Some(true);
                            if is_thought {
                                close_text(on_event, &mut text_started, text_index, &mut text_buf, &mut content);
                                if !thinking_started {
                                    thinking_started = true;
                                    thinking_index = next_part_index;
                                    next_part_index += 1;
                                    on_event(StreamEvent::ThinkingStart { index: thinking_index });
                                }
                                thinking_buf.push_str(t);
                                on_event(StreamEvent::ThinkingDelta {
                                    index: thinking_index,
                                    delta: t.to_string(),
                                });
                            } else {
                                close_thinking(on_event, &mut thinking_started, thinking_index, &mut thinking_buf, &mut content);
                                if !text_started {
                                    text_started = true;
                                    text_index = next_part_index;
                                    next_part_index += 1;
                                    on_event(StreamEvent::TextStart {
                                        index: text_index,
                                        phase: None,
                                    });
                                }
                                text_buf.push_str(t);
                                on_event(StreamEvent::TextDelta {
                                    index: text_index,
                                    delta: t.to_string(),
                                });
                            }
                        }
                    }
                }
            }

            close_thinking(on_event, &mut thinking_started, thinking_index, &mut thinking_buf, &mut content);
            close_text(on_event, &mut text_started, text_index, &mut text_buf, &mut content);

            if has_tool_call {
                finish_reason = FinishReason::ToolUse;
            }
            if content.is_empty() {
                return Err(ProviderError::new(
                    ProviderErrorKind::EmptyStream,
                    "Gemini API 응답이 비어 있습니다.",
                ));
            }
            Ok(Completion {
                content,
                finish: finish_reason,
                usage: saw_usage.then_some(usage),
                provider_data: None,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::provider::RequestOptions;
    use crate::agent_rt::session::ModelRef;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn sample_request(provider: &str, model: &str) -> ProviderRequest {
        ProviderRequest {
            session_id: "sess-1".to_string(),
            model: ModelRef {
                provider: provider.to_string(),
                id: model.to_string(),
            },
            system_shared: "Shared sys".to_string(),
            system_session: "Session sys".to_string(),
            messages: vec![ModelMessage::User {
                content: vec![ModelContent::Text("hello".to_string())],
            }],
            tools: vec![ToolSpec {
                name: "list_tabs".to_string(),
                description: "List open tabs".to_string(),
                parameters: json!({"type": "object", "properties": {}}),
            }],
            options: RequestOptions::default(),
        }
    }

    #[test]
    fn openai_byok_streams_text_and_maps_401_without_key_leak() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let h = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]);
            assert!(req_text.contains("Bearer sk-openai-test-9999"));
            let sse = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"안녕\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"하세요\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
                "data: [DONE]\n\n"
            );
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", sse.len(), sse);
            s.write_all(resp.as_bytes()).unwrap();

            let (mut s2, _) = listener.accept().unwrap();
            let mut b2 = [0u8; 2048];
            let _ = s2.read(&mut b2);
            let err_body = "{\"error\":\"bad key sk-openai-test-9999\"}";
            let r2 = format!("HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", err_body.len(), err_body);
            s2.write_all(r2.as_bytes()).unwrap();
        });

        let provider = ByokOpenAiProvider::with_test_endpoint(
            ZeroizedSecret::new("sk-openai-test-9999"),
            format!("http://{addr}/v1/chat/completions"),
        );
        let cancel = CancelToken::new();
        let mut events = Vec::new();
        let done = provider
            .stream(&sample_request("openai-api", "gpt-5.4"), &cancel, &mut |ev| events.push(ev))
            .unwrap();
        assert_eq!(done.finish, FinishReason::Stop);
        assert_eq!(done.usage.as_ref().map(|u| u.output), Some(Some(5)));
        assert_eq!(done.content, vec![AssistantContent::Text { text: "안녕하세요".into(), phase: None }]);

        let err = provider
            .stream(&sample_request("openai-api", "gpt-5.4"), &cancel, &mut |_| {})
            .unwrap_err();
        assert_eq!(err.kind, ProviderErrorKind::Auth);
        assert!(!err.message.contains("sk-openai-test-9999"));
        h.join().unwrap();
    }

    #[test]
    fn anthropic_byok_streams_thinking_text_and_tool_use() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let h = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
            assert!(req_text.contains("x-api-key: sk-ant-secret"));
            assert!(req_text.contains("anthropic-version: 2023-06-01"));
            let sse = concat!(
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12}}}\n\n",
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\"}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"생각\"}}\n\n",
                "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\"}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"답변\"}}\n\n",
                "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"list_tabs\"}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{}\"}}\n\n",
                "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":9}}\n\n"
            );
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", sse.len(), sse);
            s.write_all(resp.as_bytes()).unwrap();
        });

        let provider = ByokAnthropicProvider::with_test_endpoint(
            ZeroizedSecret::new("sk-ant-secret"),
            format!("http://{addr}/v1/messages"),
        );
        let cancel = CancelToken::new();
        let done = provider
            .stream(&sample_request("anthropic-api", "claude-sonnet-4-6"), &cancel, &mut |_| {})
            .unwrap();
        assert_eq!(done.finish, FinishReason::ToolUse);
        assert_eq!(done.usage.as_ref().map(|u| (u.input, u.output)), Some((Some(12), Some(9))));
        assert_eq!(done.content.len(), 3);
        h.join().unwrap();
    }

    #[test]
    fn gemini_byok_streams_thought_text_function_call_and_rejects_bad_model_path() {
        let provider = ByokGeminiProvider::new(ZeroizedSecret::new("AIzaTest1234"));
        let bad = provider.stream(
            &sample_request("gemini-api", "../evil?x=1"),
            &CancelToken::new(),
            &mut |_| {},
        );
        assert!(bad.is_err());

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let h = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
            assert!(req_text.contains("x-goog-api-key: aizatest1234"));
            assert!(!req_text.contains("key=aizatest1234"));
            let sse = concat!(
                "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"추론\",\"thought\":true}]}}]}\n\n",
                "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"완료\"},{\"functionCall\":{\"name\":\"list_tabs\",\"args\":{}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":4}}\n\n"
            );
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", sse.len(), sse);
            s.write_all(resp.as_bytes()).unwrap();
        });

        let provider2 = ByokGeminiProvider::with_test_base_url(
            ZeroizedSecret::new("AIzaTest1234"),
            format!("http://{addr}/v1beta/models"),
        );
        let done = provider2
            .stream(&sample_request("gemini-api", "gemini-2.5-flash"), &CancelToken::new(), &mut |_| {})
            .unwrap();
        assert_eq!(done.finish, FinishReason::ToolUse);
        assert_eq!(done.usage.as_ref().map(|u| (u.input, u.output)), Some((Some(7), Some(4))));
        assert_eq!(done.content.len(), 3);
        h.join().unwrap();
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> String {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let mut expected_total: Option<usize> = None;
        loop {
            let n = stream.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if expected_total.is_none() {
                if let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let hdr_str = String::from_utf8_lossy(&raw[..hdr_end]);
                    let content_len = hdr_str
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    expected_total = Some(hdr_end + 4 + content_len);
                }
            }
            if let Some(total) = expected_total {
                if raw.len() >= total {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&raw).to_string()
    }

    #[test]
    fn context_window_matches_provider_and_model_specs() {
        let openai = ByokOpenAiProvider::new(ZeroizedSecret::new("sk-test"));
        assert_eq!(
            openai.context_window(&ModelRef { provider: "openai-api".into(), id: "gpt-4.1".into() }),
            Some(1_000_000)
        );
        assert_eq!(
            openai.context_window(&ModelRef { provider: "openai-api".into(), id: "gpt-4.1-mini".into() }),
            Some(1_000_000)
        );
        assert_eq!(
            openai.context_window(&ModelRef { provider: "openai-api".into(), id: "gpt-5.4".into() }),
            Some(272_000)
        );
        for reasoning in ["o1", "o3-mini", "o4-mini"] {
            assert_eq!(
                openai.context_window(&ModelRef { provider: "openai-api".into(), id: reasoning.into() }),
                Some(200_000)
            );
        }
        assert_eq!(
            openai.context_window(&ModelRef { provider: "openai-api".into(), id: "gpt-4o".into() }),
            Some(128_000)
        );

        let anthropic = ByokAnthropicProvider::new(ZeroizedSecret::new("sk-ant-test"));
        assert_eq!(
            anthropic.context_window(&ModelRef { provider: "anthropic-api".into(), id: "claude-opus-4-6".into() }),
            Some(200_000)
        );

        let gemini = ByokGeminiProvider::new(ZeroizedSecret::new("AIzaTest"));
        assert_eq!(
            gemini.context_window(&ModelRef { provider: "gemini-api".into(), id: "gemini-2.5-pro".into() }),
            Some(1_000_000)
        );
    }

    #[test]
    fn tool_result_images_and_missing_fallback_for_all_three_providers() {
        let img_path = std::env::temp_dir().join(format!("naru-byok-img-{}.png", uuid::Uuid::new_v4()));
        std::fs::write(&img_path, b"\x89PNG\r\n\x1a\nFAKEPNG").unwrap();
        let missing_path = std::env::temp_dir().join("naru-byok-missing-image.png");

        let mut req = sample_request("openai-api", "gpt-5.4");
        req.messages.push(ModelMessage::Assistant {
            content: vec![
                AssistantContent::ToolCall {
                    id: "c1".into(),
                    name: "capture".into(),
                    arguments: json!({}),
                },
                AssistantContent::ToolCall {
                    id: "c2".into(),
                    name: "capture".into(),
                    arguments: json!({}),
                },
            ],
            provider: "openai-api".into(),
            model: "gpt-5.4".into(),
            provider_data: None,
        });
        req.messages.push(ModelMessage::ToolResult {
            tool_call_id: "c1".into(),
            tool_name: "capture".into(),
            content: vec![
                ModelContent::Text("captured".into()),
                ModelContent::Image {
                    path: img_path.clone(),
                    mime_type: "image/png".into(),
                },
            ],
            is_error: false,
        });
        req.messages.push(ModelMessage::ToolResult {
            tool_call_id: "c2".into(),
            tool_name: "capture".into(),
            content: vec![ModelContent::Image {
                path: missing_path,
                mime_type: "image/png".into(),
            }],
            is_error: false,
        });

        // 1. OpenAI: tool text + trailing user message with image_url; missing image keeps fallback text
        let openai = ByokOpenAiProvider::new(ZeroizedSecret::new("sk-test"));
        let oa_body = openai.build_request_body(&req);
        let oa_msgs = oa_body["messages"].as_array().unwrap();
        assert_eq!(oa_msgs[3]["role"], "tool");
        assert_eq!(oa_msgs[3]["content"], "captured\n[The image follows in the next message.]");
        assert_eq!(oa_msgs[4]["role"], "tool");
        assert_eq!(oa_msgs[4]["content"], "[Image omitted]");
        assert_eq!(oa_msgs[5]["role"], "user");
        assert_eq!(oa_msgs[5]["content"][0]["text"], "Images from the tool results above.");
        assert!(oa_msgs[5]["content"][1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,"));

        // 2. Anthropic: readable image tool_result uses block array, missing image falls back to string
        let anthropic = ByokAnthropicProvider::new(ZeroizedSecret::new("sk-ant-test"));
        let ant_body = anthropic.build_request_body(&req);
        let ant_user_blocks = ant_body["messages"][2]["content"].as_array().unwrap();
        assert_eq!(ant_user_blocks[0]["type"], "tool_result");
        let c1_blocks = ant_user_blocks[0]["content"].as_array().unwrap();
        assert_eq!(c1_blocks[0]["type"], "text");
        assert_eq!(c1_blocks[1]["type"], "image");
        assert_eq!(c1_blocks[1]["source"]["type"], "base64");
        assert_eq!(c1_blocks[1]["source"]["media_type"], "image/png");
        assert_eq!(ant_user_blocks[1]["content"], "[Image omitted]");

        // 3. Gemini: consecutive tool results merge into a single user turn with functionResponse + inlineData
        let gemini = ByokGeminiProvider::new(ZeroizedSecret::new("AIzaTest"));
        let gm_body = gemini.build_request_body(&req);
        let gm_contents = gm_body["contents"].as_array().unwrap();
        assert_eq!(gm_contents.len(), 3);
        assert_eq!(gm_contents[2]["role"], "user");
        let gm_parts = gm_contents[2]["parts"].as_array().unwrap();
        assert_eq!(gm_parts.len(), 3);
        assert_eq!(gm_parts[0]["functionResponse"]["name"], "capture");
        assert!(gm_parts[1]["inlineData"]["data"].is_string());
        assert_eq!(gm_parts[2]["functionResponse"]["response"]["result"], "[Image omitted]");

        let _ = std::fs::remove_file(&img_path);
    }

    #[test]
    fn prompt_cache_and_thinking_level_configs_match_provider_specs() {
        let mut req = sample_request("openai-api", "gpt-5.4");
        req.options.thinking_level = Some(ThinkingLevel::High);

        let openai = ByokOpenAiProvider::new(ZeroizedSecret::new("sk-test"));
        let oa_body = openai.build_request_body(&req);
        let cache_key = oa_body["prompt_cache_key"].as_str().unwrap();
        assert!(cache_key.starts_with("naru-byok-"));
        assert_eq!(cache_key.len(), "naru-byok-".len() + 32);
        assert_eq!(oa_body["reasoning_effort"], "high");

        let anthropic = ByokAnthropicProvider::new(ZeroizedSecret::new("sk-ant-test"));
        for (level, expected_max, expected_budget) in [
            (None, 8192, 0),
            (Some(ThinkingLevel::Off), 8192, 0),
            (Some(ThinkingLevel::Minimal), 10240, 2048),
            (Some(ThinkingLevel::Low), 10240, 2048),
            (Some(ThinkingLevel::Medium), 14336, 6144),
            (Some(ThinkingLevel::High), 20480, 12288),
            (Some(ThinkingLevel::Xhigh), 32768, 24576),
            (Some(ThinkingLevel::Max), 32768, 24576),
        ] {
            req.options.thinking_level = level;
            let body = anthropic.build_request_body(&req);
            assert_eq!(body["max_tokens"], expected_max);
            if expected_budget == 0 {
                assert!(body.get("thinking").is_none());
            } else {
                assert_eq!(body["thinking"]["type"], "enabled");
                assert_eq!(body["thinking"]["budget_tokens"], expected_budget);
            }
            assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
            assert_eq!(body["system"][1]["text"], "Session sys");
            assert_eq!(body["tools"][0]["cache_control"]["type"], "ephemeral");
        }

        let gemini = ByokGeminiProvider::new(ZeroizedSecret::new("AIzaTest"));
        req.options.thinking_level = None;
        assert!(gemini.build_request_body(&req).get("generationConfig").is_none());

        req.model.id = "gemini-2.5-pro".into();
        req.options.thinking_level = Some(ThinkingLevel::Off);
        assert_eq!(
            gemini.build_request_body(&req)["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            128
        );

        req.model.id = "gemini-2.5-flash".into();
        assert_eq!(
            gemini.build_request_body(&req)["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            0
        );

        for (level, expected_budget) in [
            (ThinkingLevel::Minimal, 1024),
            (ThinkingLevel::Low, 2048),
            (ThinkingLevel::Medium, 6144),
            (ThinkingLevel::High, 12288),
            (ThinkingLevel::Xhigh, 24576),
            (ThinkingLevel::Max, 24576),
        ] {
            req.options.thinking_level = Some(level);
            let cfg = &gemini.build_request_body(&req)["generationConfig"]["thinkingConfig"];
            assert_eq!(cfg["thinkingBudget"], expected_budget);
            assert_eq!(cfg["includeThoughts"], true);
        }
    }

    #[test]
    fn map_http_error_sanitizes_secrets_control_chars_and_retry_after() {
        let long_secret = "x".repeat(60);
        let body = json!({
            "error": {
                "type": "rate_limit_error",
                "message": format!("bad\n\tkey sk-secret-9999 AIzaSecretKey123 {long_secret} retry soon")
            }
        })
        .to_string();
        let err = map_http_error("OpenAI", 429, Some("15\r\n"), &body);
        assert_eq!(err.kind, ProviderErrorKind::UsageLimit);
        assert!(!err.message.contains("sk-secret-9999"));
        assert!(!err.message.contains("AIzaSecretKey123"));
        assert!(!err.message.contains(&long_secret));
        assert!(!err.message.contains('\n'));
        assert!(err.message.contains("rate_limit_error"));
        assert!(err.message.contains("retry-after: 15"));
    }

    #[test]
    fn tcp_sse_roundtrips_tool_calls_gemini_fc_id_and_429_retry_after() {
        // 1. OpenAI tool call streaming + 429 Retry-After
        let oa_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let oa_addr = oa_listener.local_addr().unwrap();
        let oa_thread = std::thread::spawn(move || {
            let (mut s1, _) = oa_listener.accept().unwrap();
            let req1 = read_http_request(&mut s1);
            assert!(req1.contains("prompt_cache_key"));
            let sse = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"확인 \"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_abc\",\"function\":{\"name\":\"list_tabs\",\"arguments\":\"{\\\"all\\\":true}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":8}}\n\n",
                "data: [DONE]\n\n"
            );
            let r1 = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", sse.len(), sse);
            s1.write_all(r1.as_bytes()).unwrap();

            let (mut s2, _) = oa_listener.accept().unwrap();
            let _ = read_http_request(&mut s2);
            let body = r#"{"error":{"type":"rate_limit_error","message":"Too many requests for sk-live-secret-1111"}}"#;
            let r2 = format!(
                "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 30\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            s2.write_all(r2.as_bytes()).unwrap();
        });

        let oa = ByokOpenAiProvider::with_test_endpoint(
            ZeroizedSecret::new("sk-live-secret-1111"),
            format!("http://{oa_addr}/v1/chat/completions"),
        );
        let done = oa
            .stream(&sample_request("openai-api", "gpt-5.4"), &CancelToken::new(), &mut |_| {})
            .unwrap();
        assert_eq!(done.finish, FinishReason::ToolUse);
        assert_eq!(
            done.content,
            vec![
                AssistantContent::Text { text: "확인 ".into(), phase: None },
                AssistantContent::ToolCall {
                    id: "call_abc".into(),
                    name: "list_tabs".into(),
                    arguments: json!({"all": true}),
                },
            ]
        );
        let err = oa
            .stream(&sample_request("openai-api", "gpt-5.4"), &CancelToken::new(), &mut |_| {})
            .unwrap_err();
        assert_eq!(err.kind, ProviderErrorKind::UsageLimit);
        assert!(err.message.contains("retry-after: 30"));
        assert!(!err.message.contains("sk-live-secret-1111"));
        oa_thread.join().unwrap();

        // 2. Anthropic thinking_level + cache_control + SSE text/tool_use
        let ant_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let ant_addr = ant_listener.local_addr().unwrap();
        let ant_thread = std::thread::spawn(move || {
            let (mut s1, _) = ant_listener.accept().unwrap();
            let req1 = read_http_request(&mut s1);
            assert!(req1.contains("\"budget_tokens\":6144"));
            assert!(req1.contains("\"cache_control\":{\"type\":\"ephemeral\"}"));
            let sse = concat!(
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\"}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"네\"}}\n\n",
                "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n"
            );
            let r1 = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", sse.len(), sse);
            s1.write_all(r1.as_bytes()).unwrap();
        });
        let ant = ByokAnthropicProvider::with_test_endpoint(
            ZeroizedSecret::new("sk-ant-secret"),
            format!("http://{ant_addr}/v1/messages"),
        );
        let mut ant_req = sample_request("anthropic-api", "claude-sonnet-4-6");
        ant_req.options.thinking_level = Some(ThinkingLevel::Medium);
        let ant_done = ant.stream(&ant_req, &CancelToken::new(), &mut |_| {}).unwrap();
        assert_eq!(ant_done.finish, FinishReason::Stop);
        ant_thread.join().unwrap();

        // 3. Gemini fc.id preference + fallback
        let gm_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let gm_addr = gm_listener.local_addr().unwrap();
        let gm_thread = std::thread::spawn(move || {
            let (mut s1, _) = gm_listener.accept().unwrap();
            let req1 = read_http_request(&mut s1);
            assert!(req1.contains("\"thinkingBudget\":2048"));
            let sse = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"id\":\"fc-native-1\",\"name\":\"list_tabs\",\"args\":{}}},{\"functionCall\":{\"name\":\"list_tabs\",\"args\":{}}}]},\"finishReason\":\"STOP\"}]}\n\n";
            let r1 = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", sse.len(), sse);
            s1.write_all(r1.as_bytes()).unwrap();
        });
        let gm = ByokGeminiProvider::with_test_base_url(
            ZeroizedSecret::new("AIzaTest1234"),
            format!("http://{gm_addr}/v1beta/models"),
        );
        let mut gm_req = sample_request("gemini-api", "gemini-2.5-flash");
        gm_req.options.thinking_level = Some(ThinkingLevel::Low);
        let gm_done = gm.stream(&gm_req, &CancelToken::new(), &mut |_| {}).unwrap();
        assert_eq!(gm_done.finish, FinishReason::ToolUse);
        assert_eq!(
            gm_done.content,
            vec![
                AssistantContent::ToolCall { id: "fc-native-1".into(), name: "list_tabs".into(), arguments: json!({}) },
                AssistantContent::ToolCall { id: "gemini_call_2".into(), name: "list_tabs".into(), arguments: json!({}) },
            ]
        );
        gm_thread.join().unwrap();
    }
}
