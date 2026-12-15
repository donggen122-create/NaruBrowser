//! The browser agent's transport-independent MCP session.
#![cfg_attr(not(windows), allow(dead_code))]

use crate::agent_contract::{
    is_valid_ext_mcp_tool_name, is_valid_workspace_extra_tool_name, mcp_tools, parse_tool, Effect,
    ErrorCode, ExtraToolCall, RunKey, ToolError, ToolRequest, ToolResult, ToolStatus,
    MAX_ARGUMENT_BYTES, MAX_PROVIDER_CALL_ID_BYTES, MAX_TOOL_CALLS, TOOL_NAMES,
};
use serde::de::{DeserializeOwned, Error as _, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, value::RawValue, Value};
use std::collections::{HashMap, HashSet};
use std::fmt;

pub(crate) const MAX_MCP_INPUT: usize = 32 * 1024;
pub(crate) const MAX_MCP_OUTPUT: usize = 512 * 1024;
pub(crate) const SERVER_NAME: &str = "naru_browser";

const SERVER_VERSION: &str = "1.0.0";
const LATEST_PROTOCOL: &str = "2025-11-25";
const MAX_ID_BYTES: usize = 128;
const MAX_REQUESTS: usize = 128;
const MAX_TEXT_CHARS: usize = 40_000;
const MAX_EXTRA_TOOLS: usize = 70;
const MAX_EXTRA_SCHEMA_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ExtraMcpTool {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) input_schema: Value,
}

#[derive(Clone)]
pub(crate) struct ToolSet {
    names: Vec<&'static str>,
    extra: Vec<ExtraMcpTool>,
}

impl ToolSet {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(names: &[&str]) -> Result<Self, McpFault> {
        Self::with_extra(names, Vec::new())
    }

    pub(crate) fn with_extra(names: &[&str], extra: Vec<ExtraMcpTool>) -> Result<Self, McpFault> {
        let ordered: Vec<_> = TOOL_NAMES
            .into_iter()
            .filter(|name| names.contains(name))
            .collect();
        if ordered.is_empty() || ordered.len() != names.len() || extra.len() > MAX_EXTRA_TOOLS {
            return Err(McpFault::InvalidToolSet);
        }
        let mut seen_extra = HashSet::with_capacity(extra.len());
        for tool in &extra {
            if TOOL_NAMES.contains(&tool.name.as_str())
                || (!is_valid_workspace_extra_tool_name(&tool.name)
                    && !is_valid_ext_mcp_tool_name(&tool.name))
                || !seen_extra.insert(tool.name.as_str())
                || !tool.input_schema.is_object()
            {
                return Err(McpFault::InvalidToolSet);
            }
            let schema_len = serde_json::to_vec(&tool.input_schema)
                .map(|b| b.len())
                .unwrap_or(usize::MAX);
            if schema_len > MAX_EXTRA_SCHEMA_BYTES {
                return Err(McpFault::InvalidToolSet);
            }
        }
        Ok(Self {
            names: ordered,
            extra,
        })
    }

    pub(crate) fn extra_names(&self) -> HashSet<String> {
        self.extra.iter().map(|tool| tool.name.clone()).collect()
    }

    pub(crate) fn claude_names(&self) -> Vec<String> {
        self.names
            .iter()
            .map(|name| format!("mcp__{SERVER_NAME}__{name}"))
            .chain(
                self.extra
                    .iter()
                    .map(|tool| format!("mcp__{SERVER_NAME}__{}", tool.name)),
            )
            .collect()
    }

    fn schemas(&self) -> Vec<Value> {
        let mut out: Vec<Value> = mcp_tools()
            .into_iter()
            .filter(|tool| {
                tool["name"]
                    .as_str()
                    .is_some_and(|name| self.names.contains(&name))
            })
            .collect();
        for tool in &self.extra {
            out.push(json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": tool.input_schema,
            }));
        }
        out
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub(crate) enum McpAction {
    Reply(Vec<u8>),
    Dispatch(ToolRequest),
    CancelPending,
    Ignore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum McpFault {
    InvalidToolSet,
    Frame,
    DuplicateId,
    ToolUseReceipt,
    RequestLimit,
    CallLimit,
    HostResult,
    EffectUnknown,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    New,
    AwaitInitialized,
    Initialized,
    Discovered,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum RequestId {
    Text(String),
    Integer(Box<str>),
}

impl RequestId {
    fn parse(raw: &RawValue) -> Option<Self> {
        let text = raw.get();
        if text.starts_with('"') {
            let decoded = serde_json::from_str::<String>(text).ok()?;
            return (decoded.len() <= MAX_ID_BYTES).then_some(Self::Text(decoded));
        }
        let digits = text.strip_prefix('-').unwrap_or(text);
        if digits.is_empty() || !digits.bytes().all(|digit| digit.is_ascii_digit()) {
            return None;
        }
        // Preserve exact integers without converting large IDs to floating point.
        let canonical = if text == "-0" { "0" } else { text };
        Some(Self::Integer(canonical.into()))
    }
}

impl Serialize for RequestId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Text(id) => serializer.serialize_str(id),
            Self::Integer(id) => {
                let raw: &RawValue = serde_json::from_str(id).map_err(serde::ser::Error::custom)?;
                raw.serialize(serializer)
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<'a> {
    jsonrpc: String,
    method: String,
    #[serde(borrow, default, deserialize_with = "present_raw")]
    id: Option<&'a RawValue>,
    #[serde(borrow, default, deserialize_with = "present_raw")]
    params: Option<&'a RawValue>,
}

// Missing and explicit null must remain distinct, including for arguments.
fn present_raw<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<&'de RawValue>, D::Error> {
    <&RawValue>::deserialize(deserializer).map(Some)
}

fn object<'a, T: Deserialize<'a>>(raw: &'a RawValue) -> Option<T> {
    let text = raw.get();
    if !text.starts_with('{') {
        return None;
    }
    serde_json::from_str(text).ok()
}

// Accept extension metadata and capability objects without treating their fields
// as permissions. Check for repeated keys before discarding the object.
#[derive(Default)]
struct IgnoredObject;

impl<'de> Deserialize<'de> for IgnoredObject {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor;
        impl<'de> Visitor<'de> for ObjectVisitor {
            type Value = IgnoredObject;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut keys = HashSet::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !keys.insert(key) {
                        return Err(M::Error::custom("duplicate object key"));
                    }
                    map.next_value::<IgnoredAny>()?;
                }
                Ok(IgnoredObject)
            }
        }
        deserializer.deserialize_map(ObjectVisitor)
    }
}

struct StrictJsonValue(Value);

impl<'de> Deserialize<'de> for StrictJsonValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StrictVisitor;
        impl<'de> Visitor<'de> for StrictVisitor {
            type Value = StrictJsonValue;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON value without duplicate keys")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(Value::Bool(v)))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(Value::Number(v.into())))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(Value::Number(v.into())))
            }

            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> {
                let Some(num) = serde_json::Number::from_f64(v) else {
                    return Err(E::custom("non-finite JSON number"));
                };
                Ok(StrictJsonValue(Value::Number(num)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(Value::String(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(Value::String(v)))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(Value::Null))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(Value::Null))
            }

            fn visit_some<D2: Deserializer<'de>>(self, deserializer: D2) -> Result<Self::Value, D2::Error> {
                StrictJsonValue::deserialize(deserializer)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(elem) = seq.next_element::<StrictJsonValue>()? {
                    items.push(elem.0);
                }
                Ok(StrictJsonValue(Value::Array(items)))
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut obj = serde_json::Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if obj.contains_key(&key) {
                        return Err(M::Error::custom("duplicate object key"));
                    }
                    let val = map.next_value::<StrictJsonValue>()?;
                    obj.insert(key, val.0);
                }
                Ok(StrictJsonValue(Value::Object(obj)))
            }
        }
        deserializer.deserialize_any(StrictVisitor)
    }
}

pub(crate) fn parse_strict_json_object(raw: &str, max_bytes: usize) -> Result<Value, ErrorCode> {
    if raw.len() > max_bytes {
        return Err(ErrorCode::LimitReached);
    }
    if !raw.trim_start().starts_with('{') {
        return Err(ErrorCode::InvalidArguments);
    }
    let parsed: StrictJsonValue =
        serde_json::from_str(raw).map_err(|_| ErrorCode::InvalidArguments)?;
    if parsed.0.is_object() {
        Ok(parsed.0)
    } else {
        Err(ErrorCode::InvalidArguments)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MetaParams {
    #[serde(default)]
    _meta: IgnoredObject,
}

fn optional_object<T: DeserializeOwned>(raw: Option<&RawValue>) -> bool {
    raw.is_none_or(|raw| object::<T>(raw).is_some())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientInfo {
    #[serde(rename = "name")]
    _name: String,
    #[serde(rename = "version")]
    _version: String,
    #[serde(rename = "title", default)]
    _title: String,
    #[serde(rename = "description", default)]
    _description: String,
    #[serde(rename = "websiteUrl", default)]
    _website_url: String,
    #[serde(rename = "icons", default)]
    _icons: Vec<IgnoredObject>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InitializeParams<'a> {
    #[serde(rename = "protocolVersion")]
    protocol_version: String,
    #[serde(rename = "capabilities")]
    _capabilities: IgnoredObject,
    #[serde(rename = "clientInfo", borrow)]
    client_info: &'a RawValue,
    #[serde(default)]
    _meta: IgnoredObject,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CallParams<'a> {
    name: String,
    #[serde(borrow, default, deserialize_with = "present_raw")]
    arguments: Option<&'a RawValue>,
    #[serde(rename = "_meta", borrow, default, deserialize_with = "present_raw")]
    meta: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct ClaudeCallMeta<'a> {
    #[serde(rename = "claudecode/toolUseId", borrow)]
    tool_use_id: &'a RawValue,
}

fn valid_tool_use_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_PROVIDER_CALL_ID_BYTES && !id.chars().any(char::is_control)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelParams<'a> {
    #[serde(rename = "requestId", borrow)]
    request_id: &'a RawValue,
    #[serde(rename = "reason", default)]
    _reason: String,
    #[serde(default)]
    _meta: IgnoredObject,
}

pub(crate) struct McpSession {
    run: RunKey,
    tools: ToolSet,
    phase: Phase,
    seen: HashSet<RequestId>,
    claude_ids: Option<HashSet<String>>,
    dispatched: usize,
    pending: Option<(RequestId, ToolRequest)>,
}

impl McpSession {
    pub(crate) fn new(run: RunKey, tools: ToolSet) -> Self {
        Self {
            run,
            tools,
            phase: Phase::New,
            seen: HashSet::new(),
            claude_ids: None,
            dispatched: 0,
            pending: None,
        }
    }

    pub(crate) fn for_claude(run: RunKey, tools: ToolSet) -> Self {
        let mut session = Self::new(run, tools);
        session.claude_ids = Some(HashSet::new());
        session
    }

    pub(crate) fn accept(&mut self, frame: &[u8]) -> Result<McpAction, McpFault> {
        let action = self.accept_frame(frame);
        if action.is_err() || matches!(&action, Ok(McpAction::CancelPending)) {
            self.close();
        }
        action
    }

    pub(crate) fn discovery_complete(&self) -> bool {
        self.phase == Phase::Discovered
    }

    pub(crate) fn finish(&mut self, result: ToolResult) -> Result<Vec<u8>, McpFault> {
        let reply = self.finish_pending(result);
        if reply.is_err() {
            self.close();
        }
        reply
    }

    fn close(&mut self) {
        self.phase = Phase::Closed;
        self.pending = None;
    }

    fn accept_frame(&mut self, frame: &[u8]) -> Result<McpAction, McpFault> {
        if self.phase == Phase::Closed
            || frame.len() > MAX_MCP_INPUT
            || frame.iter().any(|byte| matches!(*byte, b'\r' | b'\n'))
        {
            return Err(McpFault::Frame);
        }
        let input = std::str::from_utf8(frame).map_err(|_| McpFault::Frame)?;
        if !input.trim_start().starts_with('{') {
            return Err(McpFault::Frame);
        }
        let envelope: Envelope<'_> = serde_json::from_str(input).map_err(|_| McpFault::Frame)?;
        if envelope.jsonrpc != "2.0" {
            return Err(McpFault::Frame);
        }
        let Some(raw_id) = envelope.id else {
            return self.notification(&envelope.method, envelope.params);
        };
        let id = RequestId::parse(raw_id).ok_or(McpFault::Frame)?;
        if self.seen.contains(&id) {
            return Err(McpFault::DuplicateId);
        }
        if self.seen.len() == MAX_REQUESTS {
            return Err(McpFault::RequestLimit);
        }
        self.seen.insert(id.clone());
        self.request(id, &envelope.method, envelope.params)
    }

    fn notification(
        &mut self,
        method: &str,
        params: Option<&RawValue>,
    ) -> Result<McpAction, McpFault> {
        match method {
            "notifications/initialized" => {
                if self.phase != Phase::AwaitInitialized || !optional_object::<MetaParams>(params) {
                    return Err(McpFault::Frame);
                }
                self.phase = Phase::Initialized;
            }
            "notifications/cancelled" => {
                let cancelled = params
                    .and_then(object::<CancelParams<'_>>)
                    .and_then(|params| RequestId::parse(params.request_id));
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|(pending, _)| cancelled.as_ref() == Some(pending))
                {
                    return Ok(McpAction::CancelPending);
                }
            }
            _ => {}
        }
        Ok(McpAction::Ignore)
    }

    fn request(
        &mut self,
        id: RequestId,
        method: &str,
        params: Option<&RawValue>,
    ) -> Result<McpAction, McpFault> {
        let result = match method {
            "initialize" if self.phase == Phase::New => {
                let Some(params) = params.and_then(object::<InitializeParams<'_>>) else {
                    return invalid_params(&id);
                };
                if object::<ClientInfo>(params.client_info).is_none() {
                    return invalid_params(&id);
                }
                let version = match params.protocol_version.as_str() {
                    "2025-06-18" => "2025-06-18",
                    _ => LATEST_PROTOCOL,
                };
                self.phase = Phase::AwaitInitialized;
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION}
                })
            }
            "ping" if optional_object::<MetaParams>(params) => json!({}),
            "tools/list" | "resources/list" | "resources/templates/list" | "prompts/list"
                if matches!(self.phase, Phase::Initialized | Phase::Discovered)
                    && optional_object::<MetaParams>(params) =>
            {
                // This server never returns a cursor or exposes resource/prompt content.
                match method {
                    "tools/list" => {
                        self.phase = Phase::Discovered;
                        json!({"tools": self.tools.schemas()})
                    }
                    "resources/list" => json!({"resources": []}),
                    "resources/templates/list" => json!({"resourceTemplates": []}),
                    _ => json!({"prompts": []}),
                }
            }
            "tools/call" if self.discovery_complete() => {
                return self.call(id, params);
            }
            "initialize"
            | "ping"
            | "tools/list"
            | "tools/call"
            | "resources/list"
            | "resources/templates/list"
            | "prompts/list"
            | "notifications/initialized"
            | "notifications/cancelled" => return invalid_params(&id),
            _ => return error_reply(&id, -32601, "Method not found."),
        };
        result_reply(&id, result)
            .ok_or(McpFault::Frame)
            .map(McpAction::Reply)
    }

    fn call(&mut self, id: RequestId, params: Option<&RawValue>) -> Result<McpAction, McpFault> {
        let Some(params) = params.and_then(object::<CallParams<'_>>) else {
            return invalid_params(&id);
        };
        if !optional_object::<IgnoredObject>(params.meta) {
            return invalid_params(&id);
        }
        let provider_call_id = if let Some(ids) = &mut self.claude_ids {
            let meta = params
                .meta
                .and_then(object::<ClaudeCallMeta<'_>>)
                .ok_or(McpFault::ToolUseReceipt)?;
            let provider_id: String = serde_json::from_str(meta.tool_use_id.get())
                .map_err(|_| McpFault::ToolUseReceipt)?;
            if !valid_tool_use_id(&provider_id) || !ids.insert(provider_id.clone()) {
                return Err(McpFault::ToolUseReceipt);
            }
            Some(provider_id)
        } else {
            None
        };
        let is_builtin = self.tools.names.contains(&params.name.as_str());
        let is_extra = !is_builtin && self.tools.extra.iter().any(|t| t.name == params.name);
        if !is_builtin && !is_extra {
            return invalid_params(&id);
        }
        let raw_args = params.arguments.map_or("{}", RawValue::get);
        let request = if is_builtin {
            let call = match parse_tool(&params.name, raw_args) {
                Ok(call) => call,
                Err(error) => return tool_error_reply(&id, error.code),
            };
            ToolRequest::new(self.run.clone(), provider_call_id, call)
        } else {
            let args_val = match parse_strict_json_object(raw_args, MAX_ARGUMENT_BYTES) {
                Ok(val) => val,
                Err(code) => return tool_error_reply(&id, code),
            };
            let extra = if is_valid_ext_mcp_tool_name(&params.name) {
                ExtraToolCall::ExternalMcp {
                    name: params.name.clone(),
                    arguments: args_val,
                }
            } else {
                ExtraToolCall::Workspace {
                    name: params.name.clone(),
                    arguments: args_val,
                }
            };
            if let Err(error) = extra.validate() {
                return tool_error_reply(&id, error.code);
            }
            ToolRequest::new_extra(self.run.clone(), provider_call_id, extra)
        };
        if self.pending.is_some() {
            return tool_error_reply(&id, ErrorCode::LimitReached);
        }
        if self.dispatched >= MAX_TOOL_CALLS {
            return Err(McpFault::CallLimit);
        }
        self.dispatched += 1;
        self.pending = Some((id, request.clone()));
        Ok(McpAction::Dispatch(request))
    }

    fn finish_pending(&mut self, result: ToolResult) -> Result<Vec<u8>, McpFault> {
        let (id, request) = self.pending.take().ok_or(McpFault::HostResult)?;
        result
            .validate_for(&request)
            .map_err(|_| McpFault::HostResult)?;
        if self.claude_ids.is_some()
            && (result.effect == Effect::Unknown
                || result.error.as_ref().map(|error| error.code) == Some(ErrorCode::EffectUnknown))
        {
            return Err(McpFault::EffectUnknown);
        }
        if let Some(reply) = tool_reply(
            &id,
            result.model_projection(),
            result.status != ToolStatus::Ok,
        ) {
            return Ok(reply);
        }

        let limited = ToolResult::failed(
            &request,
            ToolStatus::Error,
            result.effect,
            ToolError::new(ErrorCode::LimitReached),
        );
        limited
            .validate_for(&request)
            .map_err(|_| McpFault::HostResult)?;
        tool_reply(&id, limited.model_projection(), true).ok_or(McpFault::HostResult)
    }
}

/// Observations belong to one authenticated CLI process and its one MCP run.
/// Digests retain argument equality without retaining request text.
#[derive(Default)]
pub(crate) struct ClaudeToolReceipts {
    observed: HashMap<String, ToolObservation>,
    allowed_extra: HashSet<String>,
    finished: bool,
}

struct ToolObservation {
    digest: Option<String>,
    retired: bool,
}

impl ClaudeToolReceipts {
    pub(crate) fn with_extra(allowed_extra: HashSet<String>) -> Self {
        Self {
            observed: HashMap::new(),
            allowed_extra,
            finished: false,
        }
    }

    pub(crate) fn observe(
        &mut self,
        id: &str,
        name: &str,
        input: &RawValue,
    ) -> Result<(), McpFault> {
        if self.finished || !valid_tool_use_id(id) || self.observed.contains_key(id) {
            return Err(McpFault::ToolUseReceipt);
        }
        if self.observed.len() >= MAX_REQUESTS {
            return Err(McpFault::RequestLimit);
        }
        let short_name = name
            .strip_prefix("mcp__naru_browser__")
            .ok_or(McpFault::ToolUseReceipt)?;
        let digest = if TOOL_NAMES.contains(&short_name) {
            parse_tool(short_name, input.get())
                .and_then(|call| call.args_digest())
                .ok()
        } else if self.allowed_extra.contains(short_name) {
            parse_strict_json_object(input.get(), MAX_ARGUMENT_BYTES)
                .ok()
                .and_then(|args| ToolRequest::extra_args_digest(short_name, &args).ok())
        } else {
            return Err(McpFault::ToolUseReceipt);
        };
        self.observed.insert(
            id.to_owned(),
            ToolObservation {
                digest,
                retired: false,
            },
        );
        Ok(())
    }

    pub(crate) fn retire(&mut self, id: &str) {
        if let Some(observation) = self.observed.get_mut(id) {
            observation.retired = true;
        }
    }

    pub(crate) fn finish(&mut self) {
        self.finished = true;
        self.observed.clear();
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.finished
    }

    pub(crate) fn consume(&mut self, provider_id: &str, digest: &str) -> Result<bool, McpFault> {
        if self.finished {
            return Err(McpFault::ToolUseReceipt);
        }
        let Some(observation) = self.observed.get_mut(provider_id) else {
            return Ok(false);
        };
        if observation.retired || observation.digest.as_deref() != Some(digest) {
            return Err(McpFault::ToolUseReceipt);
        }
        observation.retired = true;
        Ok(true)
    }
}

#[derive(Serialize)]
struct WireReply<'a> {
    jsonrpc: &'static str,
    id: &'a RequestId,
    #[serde(flatten)]
    payload: ReplyPayload,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum ReplyPayload {
    Result(Value),
    Error { code: i32, message: &'static str },
}

fn encode(id: &RequestId, payload: ReplyPayload) -> Option<Vec<u8>> {
    let reply = WireReply {
        jsonrpc: "2.0",
        id,
        payload,
    };
    let bytes = serde_json::to_vec(&reply).ok()?;
    (bytes.len() <= MAX_MCP_OUTPUT).then_some(bytes)
}

fn result_reply(id: &RequestId, result: Value) -> Option<Vec<u8>> {
    encode(id, ReplyPayload::Result(result))
}

fn error_reply(id: &RequestId, code: i32, message: &'static str) -> Result<McpAction, McpFault> {
    encode(id, ReplyPayload::Error { code, message })
        .ok_or(McpFault::Frame)
        .map(McpAction::Reply)
}

fn invalid_params(id: &RequestId) -> Result<McpAction, McpFault> {
    error_reply(id, -32602, "Invalid params.")
}

fn tool_reply(id: &RequestId, projection: Value, is_error: bool) -> Option<Vec<u8>> {
    let text = serde_json::to_string(&projection).ok()?;
    if text.chars().count() > MAX_TEXT_CHARS {
        return None;
    }
    result_reply(
        id,
        json!({"content": [{"type": "text", "text": text}], "isError": is_error}),
    )
}

fn tool_error_reply(id: &RequestId, code: ErrorCode) -> Result<McpAction, McpFault> {
    let projection = json!({
        "status": ToolStatus::Error,
        "effect": Effect::None,
        "data": null,
        "error": ToolError::new(code)
    });
    tool_reply(id, projection, true)
        .ok_or(McpFault::Frame)
        .map(McpAction::Reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_contract::{
        new_opaque_ref, BrowserResult, FrameScope, InspectResult, ListTabsResult, RefKind, TabInfo,
        MAX_ARGUMENT_BYTES, MAX_SNAPSHOT_CHARS,
    };

    const SESSION: &str = include_str!("../tests/fixtures/agent-mcp/session.jsonl");
    const TOOL_SETS: &str = include_str!("../tests/fixtures/agent-mcp/tool-sets.json");
    const READ_TOOLS: [&str; 2] = ["list_tabs", "inspect_tab"];

    fn new_session(names: &[&str]) -> McpSession {
        McpSession::new(RunKey::new(7), ToolSet::new(names).unwrap())
    }

    fn ready() -> McpSession {
        let mut session = new_session(&READ_TOOLS);
        discover(&mut session);
        session
    }

    fn claude_ready(names: &[&str]) -> McpSession {
        let mut session = McpSession::for_claude(RunKey::new(7), ToolSet::new(names).unwrap());
        discover(&mut session);
        session
    }

    fn discover(session: &mut McpSession) {
        for line in SESSION.lines().take(3) {
            session.accept(line.as_bytes()).unwrap();
        }
        assert!(session.discovery_complete());
    }

    fn accept(session: &mut McpSession, frame: &str) -> McpAction {
        session.accept(frame.as_bytes()).unwrap()
    }

    fn request(id: Value, method: &str, params: Value) -> String {
        json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}).to_string()
    }

    fn list_tabs(id: Value) -> String {
        request(id, "tools/call", json!({"name":"list_tabs"}))
    }

    fn claude_call(id: u32, tool_id: Value, name: &str, args: Value) -> String {
        request(
            json!(id),
            "tools/call",
            json!({"name":name, "arguments":args, "_meta":{
                "claudecode/toolUseId":tool_id, "progressToken":id
            }}),
        )
    }

    fn reply(action: McpAction) -> Value {
        let McpAction::Reply(bytes) = action else {
            panic!("expected a JSON-RPC reply");
        };
        assert!(bytes.len() <= MAX_MCP_OUTPUT);
        assert!(!bytes.iter().any(|byte| matches!(*byte, b'\r' | b'\n')));
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["jsonrpc"], "2.0");
        value
    }

    fn dispatched(action: McpAction) -> ToolRequest {
        let McpAction::Dispatch(request) = action else {
            panic!("expected a typed tool request");
        };
        request
    }

    fn model_result(reply: &Value, is_error: bool) -> Value {
        assert_eq!(reply["result"]["isError"], is_error);
        let content = reply["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "text");
        let text = content[0]["text"].as_str().unwrap();
        assert!(text.chars().count() <= MAX_TEXT_CHARS);
        serde_json::from_str(text).unwrap()
    }

    fn finish(session: &mut McpSession, result: ToolResult) -> Value {
        reply(McpAction::Reply(session.finish(result).unwrap()))
    }

    fn empty_list(request: &ToolRequest) -> ToolResult {
        ToolResult::ok(
            request,
            Effect::None,
            BrowserResult::ListTabs(ListTabsResult { tabs: Vec::new() }),
        )
    }

    #[test]
    fn claude_metadata_rejects_reused_ids_under_fresh_rpc_ids() {
        let mut session = claude_ready(&READ_TOOLS);
        let first = claude_call(2, json!("toolu_fixture"), "list_tabs", json!({}));
        let call = dispatched(accept(&mut session, &first));
        assert_eq!(call.provider_call_id.as_deref(), Some("toolu_fixture"));
        let response = finish(&mut session, empty_list(&call));
        assert_eq!(response["id"], 2);
        assert!(!response.to_string().contains("toolu_fixture"));
        let replay = claude_call(3, json!("toolu_fixture"), "list_tabs", json!({}));
        assert_eq!(
            session.accept(replay.as_bytes()).unwrap_err(),
            McpFault::ToolUseReceipt
        );
        assert!(!session.discovery_complete());
    }

    #[test]
    fn claude_requires_tool_use_id_and_preserves_generic_mcp_metadata() {
        let mut generic = ready();
        let without_meta = list_tabs(json!(5));
        let call = dispatched(accept(&mut generic, &without_meta));
        assert!(call.provider_call_id.is_none());
        finish(&mut generic, empty_list(&call));
        for (id, metadata) in [(2, Value::Null), (3, json!("reused")), (4, json!("reused"))] {
            let frame = claude_call(id, metadata, "list_tabs", json!({}));
            let call = dispatched(accept(&mut generic, &frame));
            assert!(call.provider_call_id.is_none());
            finish(&mut generic, empty_list(&call));
        }

        let unrelated_meta = request(
            json!(5),
            "tools/call",
            json!({"name":"list_tabs", "_meta":{"progressToken":5}}),
        );
        for frame in [without_meta, unrelated_meta] {
            let mut session = claude_ready(&READ_TOOLS);
            assert_eq!(
                session.accept(frame.as_bytes()).unwrap_err(),
                McpFault::ToolUseReceipt
            );
            assert!(!session.discovery_complete());
        }

        for metadata in [
            Value::Null,
            json!(1),
            json!(""),
            json!("bad\n"),
            json!("é".repeat(129)),
        ] {
            let mut session = claude_ready(&READ_TOOLS);
            let frame = claude_call(2, metadata, "list_tabs", json!({}));
            assert_eq!(
                session.accept(frame.as_bytes()).unwrap_err(),
                McpFault::ToolUseReceipt
            );
        }
    }

    #[test]
    fn claude_receipts_bind_run_tool_and_exact_validated_arguments_once() {
        let mut receipts = ClaudeToolReceipts::default();
        let href = r#"{"url":"https://example.test/"}"#;
        let input = serde_json::from_str(href).unwrap();
        let digest = parse_tool("open_tab", href).unwrap().args_digest().unwrap();
        assert!(!receipts.consume("one", &digest).unwrap());
        receipts
            .observe("one", "mcp__naru_browser__open_tab", input)
            .unwrap();
        assert_eq!(
            receipts.observe("one", "mcp__naru_browser__open_tab", input),
            Err(McpFault::ToolUseReceipt)
        );
        let altered = parse_tool("open_tab", r#"{"url":"https://EXAMPLE.test/"}"#)
            .unwrap()
            .args_digest()
            .unwrap();
        assert_eq!(
            receipts.consume("one", &altered),
            Err(McpFault::ToolUseReceipt)
        );
        let other_tool = parse_tool("list_tabs", "{}")
            .unwrap()
            .args_digest()
            .unwrap();
        assert_eq!(
            receipts.consume("one", &other_tool),
            Err(McpFault::ToolUseReceipt)
        );
        let mut other_run = ClaudeToolReceipts::default();
        assert!(!other_run.consume("one", &digest).unwrap());
        assert!(!receipts.consume("unobserved", &digest).unwrap());
        assert!(receipts.consume("one", &digest).unwrap());
        assert_eq!(
            receipts.consume("one", &digest),
            Err(McpFault::ToolUseReceipt)
        );

        let duplicated_key =
            serde_json::from_str(r#"{"url":"https://other.test/","url":"https://example.test/"}"#)
                .unwrap();
        receipts
            .observe("invalid", "mcp__naru_browser__open_tab", duplicated_key)
            .unwrap();
        assert_eq!(
            receipts.consume("invalid", &digest),
            Err(McpFault::ToolUseReceipt)
        );
    }

    #[test]
    fn claude_receipts_close_on_retirement_and_terminal() {
        let mut receipts = ClaudeToolReceipts::default();
        let args = serde_json::from_str("{}").unwrap();
        let name = "mcp__naru_browser__list_tabs";
        let digest = parse_tool("list_tabs", "{}")
            .unwrap()
            .args_digest()
            .unwrap();
        receipts.observe("one", name, args).unwrap();
        receipts.observe("two", name, args).unwrap();
        receipts.retire("one");
        assert_eq!(
            receipts.consume("one", &digest),
            Err(McpFault::ToolUseReceipt)
        );
        assert!(receipts.consume("two", &digest).unwrap());
        receipts.observe("three", name, args).unwrap();
        receipts.finish();
        assert_eq!(
            receipts.consume("three", &digest),
            Err(McpFault::ToolUseReceipt)
        );
        assert_eq!(
            receipts.observe("four", name, args),
            Err(McpFault::ToolUseReceipt)
        );
    }

    #[test]
    fn claude_effect_unknown_closes_the_run_even_for_fresh_ids() {
        for (effect, code) in [
            (Effect::Unknown, ErrorCode::EngineError),
            (Effect::None, ErrorCode::EffectUnknown),
        ] {
            let mut session = claude_ready(&["open_tab"]);
            let args = json!({"url":"https://example.test/"});
            let first = claude_call(2, json!("first"), "open_tab", args.clone());
            let call = dispatched(accept(&mut session, &first));
            let result = ToolResult::failed(&call, ToolStatus::Error, effect, ToolError::new(code));
            assert_eq!(session.finish(result), Err(McpFault::EffectUnknown));
            let second = claude_call(3, json!("second"), "open_tab", args);
            assert_eq!(
                session.accept(second.as_bytes()).unwrap_err(),
                McpFault::Frame
            );
        }
    }

    #[test]
    fn lifecycle_fixture_dispatches_the_two_read_tools_and_returns_typed_results() {
        let mut session = new_session(&READ_TOOLS);
        let mut frames = SESSION.lines();
        let initialized = reply(accept(&mut session, frames.next().unwrap()));
        assert_eq!(initialized["id"], 0);
        assert_eq!(
            initialized["result"],
            json!({
                "protocolVersion":"2025-06-18", "capabilities":{"tools":{}},
                "serverInfo":{"name":SERVER_NAME,"version":SERVER_VERSION}
            })
        );
        assert!(!session.discovery_complete());
        assert!(matches!(
            accept(&mut session, frames.next().unwrap()),
            McpAction::Ignore
        ));
        assert!(!session.discovery_complete());
        let listed = reply(accept(&mut session, frames.next().unwrap()));
        assert_eq!(listed["id"], 1);
        assert!(session.discovery_complete());

        let list = dispatched(accept(&mut session, frames.next().unwrap()));
        assert_eq!(list.run, session.run);
        assert!(list.provider_call_id.is_none());
        assert_eq!(list.call.name(), "list_tabs");
        let listed = finish(&mut session, empty_list(&list));
        assert_eq!(listed["id"], "tabs");
        assert_eq!(model_result(&listed, false)["data"], json!({"tabs":[]}));

        let inspect = dispatched(accept(&mut session, frames.next().unwrap()));
        assert_eq!(inspect.run, list.run);
        assert_ne!(inspect.call_id, list.call_id);
        assert!(inspect.provider_call_id.is_none());
        let crate::agent_contract::BrowserCall::InspectTab(args) = &inspect.call else {
            panic!("expected an inspect request");
        };
        assert_eq!(args.tab_ref, "t_32c2999e-6015-4264-af75-418073ed7609");
        let data = BrowserResult::InspectTab(InspectResult {
            tab_ref: args.tab_ref.clone(),
            document_ref: new_opaque_ref(RefKind::Document),
            snapshot_ref: new_opaque_ref(RefKind::Snapshot),
            url: "https://example.test/".into(),
            title: "브라우저 조사".into(),
            scope: FrameScope::MainFrame,
            nodes: Vec::new(),
            truncated: false,
            omitted_frames: 0,
        });
        let inspected = finish(&mut session, ToolResult::ok(&inspect, Effect::None, data));
        assert_eq!(inspected["id"], "inspect");
        let projection = model_result(&inspected, false);
        assert_eq!(projection["data"]["title"], "브라우저 조사");
        assert!(!projection.to_string().contains(&inspect.call_id));
        assert!(!projection.to_string().contains(&inspect.run.run_id));
        assert!(frames.next().is_none());
    }

    #[test]
    fn discovery_uses_common_schemas_in_canonical_order_for_both_tool_sets() {
        #[derive(Deserialize)]
        struct ToolSetFixture {
            registered: Vec<String>,
            advertised: Vec<String>,
        }
        let cases: Vec<ToolSetFixture> = serde_json::from_str(TOOL_SETS).unwrap();
        for case in cases {
            let registered: Vec<_> = case.registered.iter().map(String::as_str).collect();
            let tools = ToolSet::new(&registered).unwrap();
            assert_eq!(
                tools.claude_names(),
                case.advertised
                    .iter()
                    .map(|name| format!("mcp__naru_browser__{name}"))
                    .collect::<Vec<_>>()
            );
            let mut session = McpSession::new(RunKey::new(7), tools);
            let mut frames = SESSION.lines();
            accept(&mut session, frames.next().unwrap());
            accept(&mut session, frames.next().unwrap());
            let listed = reply(accept(&mut session, frames.next().unwrap()));
            let schemas = mcp_tools();
            let expected: Vec<_> = case
                .advertised
                .iter()
                .map(|name| {
                    schemas
                        .iter()
                        .find(|tool| tool["name"].as_str() == Some(name.as_str()))
                        .unwrap()
                        .clone()
                })
                .collect();
            assert_eq!(listed["result"], json!({"tools":expected}));
        }
        for names in [
            &[][..],
            &["list_tabs", "list_tabs"][..],
            &["list_tabs", "unknown"][..],
        ] {
            assert_eq!(ToolSet::new(names).err(), Some(McpFault::InvalidToolSet));
        }
    }

    #[test]
    fn negotiates_versions_and_requires_initialization_and_discovery() {
        for version in ["2025-06-18", "2025-11-25", "1900-01-01"] {
            let mut session = new_session(&READ_TOOLS);
            let early_call = reply(accept(&mut session, &list_tabs(json!(1))));
            assert_eq!(early_call["error"]["code"], -32602);
            let ping = reply(accept(&mut session, &request(json!(2), "ping", json!({}))));
            assert_eq!(ping["result"], json!({}));
            let init = request(
                json!(3),
                "initialize",
                json!({
                    "protocolVersion":version, "capabilities":{"experimental":{}},
                    "clientInfo":{"name":"test","version":"0"}
                }),
            );
            let result = reply(accept(&mut session, &init));
            let expected = if version == "2025-06-18" {
                version
            } else {
                LATEST_PROTOCOL
            };
            assert_eq!(result["result"]["protocolVersion"], expected);
            let early_list = reply(accept(
                &mut session,
                &request(json!(4), "tools/list", json!({})),
            ));
            assert_eq!(early_list["error"]["code"], -32602);
            accept(&mut session, SESSION.lines().nth(1).unwrap());
            let undiscovered_call = reply(accept(&mut session, &list_tabs(json!(5))));
            assert_eq!(undiscovered_call["error"]["code"], -32602);
            let resources = reply(accept(
                &mut session,
                &request(json!(6), "resources/list", json!({})),
            ));
            assert_eq!(resources["result"], json!({"resources":[]}));
            assert!(!session.discovery_complete());
            let paginated = reply(accept(
                &mut session,
                &request(json!(7), "tools/list", json!({"cursor":"invalid"})),
            ));
            assert_eq!(paginated["error"]["code"], -32602);
            accept(&mut session, &request(json!(8), "tools/list", json!({})));
            assert!(session.discovery_complete());
            assert!(matches!(
                accept(
                    &mut session,
                    r#"{"jsonrpc":"2.0","method":"notifications/unknown"}"#
                ),
                McpAction::Ignore
            ));
        }
    }

    #[test]
    fn invalid_frames_and_ids_close_the_session() {
        let malformed: &[&[u8]] = &[
            b"",
            b"[]",
            b"\xff",
            b"{\n}",
            br#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#,
            br#"{"jsonrpc":"2.0","id":1,"\u0069d":2,"method":"ping"}"#,
            br#"{"jsonrpc":"2.0","id":1,"method":"ping","method":"initialize"}"#,
            br#"{"jsonrpc":"2.0","id":1,"method":"ping","params":{},"params":{}}"#,
            br#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
            br#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#,
            br#"{"jsonrpc":"2.0","id":{},"method":"ping"}"#,
            br#"{"jsonrpc":"2.0","id":1.0,"method":"ping"}"#,
            br#"{"jsonrpc":"2.0","id":1e0,"method":"ping"}"#,
            br#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#,
        ];
        for frame in malformed {
            let mut session = new_session(&READ_TOOLS);
            assert_eq!(session.accept(frame).unwrap_err(), McpFault::Frame);
            assert_eq!(
                session
                    .accept(SESSION.lines().next().unwrap().as_bytes())
                    .unwrap_err(),
                McpFault::Frame
            );
        }
        let mut session = new_session(&READ_TOOLS);
        let long_id = request(json!("é".repeat(MAX_ID_BYTES / 2 + 1)), "ping", json!({}));
        assert_eq!(
            session.accept(long_id.as_bytes()).unwrap_err(),
            McpFault::Frame
        );

        let mut session = new_session(&READ_TOOLS);
        let mut frame = request(json!(1), "ping", json!({})).into_bytes();
        frame.resize(MAX_MCP_INPUT, b' ');
        assert_eq!(reply(session.accept(&frame).unwrap())["id"], 1);
        frame.push(b' ');
        assert_eq!(session.accept(&frame).unwrap_err(), McpFault::Frame);
    }

    #[test]
    fn integer_and_string_ids_are_distinct_and_duplicate_ids_are_terminal() {
        #[derive(Deserialize)]
        struct EchoedId<'a> {
            #[serde(borrow)]
            id: &'a RawValue,
        }
        let mut session = new_session(&READ_TOOLS);
        let number = "999999999999999999999999999999999999999999999999";
        let frame = format!(r#"{{"jsonrpc":"2.0","id":{number},"method":"ping"}}"#);
        let McpAction::Reply(bytes) = accept(&mut session, &frame) else {
            panic!("expected the integer ID to round trip");
        };
        let response: EchoedId<'_> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(response.id.get(), number);
        let text = request(json!(number), "ping", json!({}));
        assert_eq!(reply(accept(&mut session, &text))["id"], number);
        let max_id = "é".repeat(MAX_ID_BYTES / 2);
        let text = request(json!(max_id), "ping", json!({}));
        assert_eq!(reply(accept(&mut session, &text))["id"], max_id);
        assert_eq!(
            session.accept(frame.as_bytes()).unwrap_err(),
            McpFault::DuplicateId
        );

        for (first, duplicate) in [(r#""a""#, r#""\u0061""#), ("-0", "0")] {
            let mut session = new_session(&READ_TOOLS);
            let frame = |id| format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ping"}}"#);
            reply(accept(&mut session, &frame(first)));
            assert_eq!(
                session.accept(frame(duplicate).as_bytes()).unwrap_err(),
                McpFault::DuplicateId
            );
        }
    }

    #[test]
    fn rejects_unknown_tools_duplicate_params_and_untrusted_arguments() {
        let mut session = ready();
        let unknown = reply(accept(
            &mut session,
            &request(json!(2), "unknown", json!({})),
        ));
        assert_eq!(unknown["error"]["code"], -32601);
        for frame in [
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"open_tab","arguments":{"url":"https://example.test/"}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"evaluate"}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"list_tabs","name":"inspect_tab"}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"list_tabs","arguments":{},"arguments":null}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"list_tabs","run":{}}}"#,
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"list_tabs","_meta":{"a":1,"a":2}}}"#,
            r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":null}"#,
        ] {
            let response = reply(accept(&mut session, frame));
            assert_eq!(response["error"]["code"], -32602);
        }
        for frame in [
            r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"list_tabs","arguments":null}}"#,
            r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"list_tabs","arguments":[]}}"#,
            r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"inspect_tab","arguments":{"tab_ref":"t_32c2999e-6015-4264-af75-418073ed7609","tab_ref":"t_32c2999e-6015-4264-af75-418073ed7609"}}}"#,
            r#"{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"list_tabs","arguments":{"provider_call_id":"secret"}}}"#,
        ] {
            let result = reply(accept(&mut session, frame));
            let projection = model_result(&result, true);
            assert_eq!(
                projection["error"],
                json!(ToolError::new(ErrorCode::InvalidArguments))
            );
            assert!(!projection.to_string().contains("secret"));
        }

        let mut new = new_session(&READ_TOOLS);
        let duplicate_init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#;
        assert_eq!(
            reply(accept(&mut new, duplicate_init))["error"]["code"],
            -32602
        );
    }

    #[test]
    fn accepts_the_argument_byte_limit_and_rejects_the_next_byte() {
        let mut session = ready();
        let make_call = |id, padding: usize| {
            let args = " ".repeat(padding);
            format!(
                r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"list_tabs","arguments":{{{args}}}}}}}"#
            )
        };
        let at_limit = make_call(2, MAX_ARGUMENT_BYTES - 2);
        let call = dispatched(accept(&mut session, &at_limit));
        finish(&mut session, empty_list(&call));
        let over_limit = make_call(3, MAX_ARGUMENT_BYTES - 1);
        assert!(over_limit.len() < MAX_MCP_INPUT);
        let result = reply(accept(&mut session, &over_limit));
        assert_eq!(
            model_result(&result, true)["error"]["code"],
            "limit_reached"
        );
    }

    #[test]
    fn counts_request_ids_and_successful_dispatches_separately() {
        let mut session = new_session(&READ_TOOLS);
        for id in 0..MAX_REQUESTS {
            let frame = request(json!(id), "unknown", json!({}));
            assert_eq!(reply(accept(&mut session, &frame))["error"]["code"], -32601);
        }
        let next = request(json!(MAX_REQUESTS), "ping", json!({}));
        assert_eq!(
            session.accept(next.as_bytes()).unwrap_err(),
            McpFault::RequestLimit
        );

        let mut session = ready();
        for id in 2..MAX_TOOL_CALLS + 2 {
            let call = dispatched(accept(&mut session, &list_tabs(json!(id))));
            if id == 2 {
                let concurrent = reply(accept(&mut session, &list_tabs(json!("concurrent"))));
                assert_eq!(
                    model_result(&concurrent, true)["error"]["code"],
                    "limit_reached"
                );
            }
            assert_eq!(finish(&mut session, empty_list(&call))["id"], id);
        }
        let next = list_tabs(json!("too-many"));
        assert_eq!(
            session.accept(next.as_bytes()).unwrap_err(),
            McpFault::CallLimit
        );
    }

    #[test]
    fn cancellation_matches_only_the_typed_pending_id() {
        let mut session = ready();
        let call = dispatched(accept(&mut session, &list_tabs(json!(2))));
        let cancellation = |id: Value| {
            json!({
                "jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id}
            })
            .to_string()
        };
        assert!(matches!(
            accept(&mut session, &cancellation(json!("2"))),
            McpAction::Ignore
        ));
        let duplicate = r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2,"requestId":2}}"#;
        assert!(matches!(accept(&mut session, duplicate), McpAction::Ignore));
        finish(&mut session, empty_list(&call));
        assert!(matches!(
            accept(&mut session, &cancellation(json!(2))),
            McpAction::Ignore
        ));

        let call = dispatched(accept(&mut session, &list_tabs(json!(3))));
        assert!(matches!(
            accept(&mut session, &cancellation(json!(3))),
            McpAction::CancelPending
        ));
        assert!(!session.discovery_complete());
        assert_eq!(
            session.finish(empty_list(&call)).unwrap_err(),
            McpFault::HostResult
        );
        assert_eq!(
            session.accept(list_tabs(json!(4)).as_bytes()).unwrap_err(),
            McpFault::Frame
        );
    }

    #[test]
    fn wrong_host_result_identity_and_invalid_data_are_terminal() {
        for wrong in 0..4 {
            let mut session = ready();
            let call = dispatched(accept(&mut session, &list_tabs(json!(2))));
            let mut result = empty_list(&call);
            match wrong {
                0 => result.run = RunKey::new(call.run.run_epoch + 1),
                1 => result.call_id = RunKey::new(0).run_id,
                2 => result.effect = Effect::Applied,
                _ => {
                    result.data = Some(BrowserResult::ListTabs(ListTabsResult {
                        tabs: vec![TabInfo {
                            tab_ref: new_opaque_ref(RefKind::Tab),
                            title: "x".repeat(MAX_SNAPSHOT_CHARS),
                            url: "https://example.test/".into(),
                            document_ref: None,
                            active: true,
                            loading: false,
                        }],
                    }));
                }
            }
            assert_eq!(session.finish(result).unwrap_err(), McpFault::HostResult);
            assert_eq!(
                session.accept(list_tabs(json!(3)).as_bytes()).unwrap_err(),
                McpFault::Frame
            );
        }
    }

    #[test]
    fn projects_fixed_host_errors_and_limits_valid_large_results() {
        let mut session = ready();
        let call = dispatched(accept(&mut session, &list_tabs(json!(2))));
        let mut error = ToolError::new(ErrorCode::EngineError);
        error.message = "private browser diagnostic".into();
        let failed = ToolResult::failed(&call, ToolStatus::Error, Effect::None, error);
        let result = finish(&mut session, failed);
        let projection = model_result(&result, true);
        assert_eq!(
            projection["error"],
            json!(ToolError::new(ErrorCode::EngineError))
        );
        assert!(!projection.to_string().contains("private"));

        let call = dispatched(accept(&mut session, &list_tabs(json!(3))));
        let tabs = (0..340)
            .map(|_| TabInfo {
                tab_ref: new_opaque_ref(RefKind::Tab),
                title: "나루".into(),
                url: "https://example.test/".into(),
                document_ref: None,
                active: true,
                loading: false,
            })
            .collect();
        let large = ToolResult::ok(
            &call,
            Effect::None,
            BrowserResult::ListTabs(ListTabsResult { tabs }),
        );
        assert!(large.validate_for(&call).is_ok());
        assert!(large.model_projection().to_string().chars().count() > MAX_TEXT_CHARS);
        let result = finish(&mut session, large);
        assert_eq!(result["id"], 3);
        assert_eq!(
            model_result(&result, true),
            json!({"status":"error", "effect":"none", "data":null, "error":ToolError::new(ErrorCode::LimitReached)})
        );
    }

    #[test]
    fn output_guards_count_unicode_scalars_and_wire_bytes() {
        let id = RequestId::Text("output".into());
        let exact_text = json!("🙂".repeat(MAX_TEXT_CHARS - 2));
        let bytes = tool_reply(&id, exact_text, false).unwrap();
        let result = reply(McpAction::Reply(bytes));
        let text = result["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(text.chars().count(), MAX_TEXT_CHARS);
        assert!(tool_reply(&id, json!("🙂".repeat(MAX_TEXT_CHARS - 1)), false).is_none());
        assert!(result_reply(&id, json!("x".repeat(MAX_MCP_OUTPUT))).is_none());
    }

    #[test]
    fn claude_receipts_bind_repl_code_digest_once_in_eight_tool_mode() {
        use crate::agent_contract::{AgentMode, BrowserResult, ReplResult};

        let mut session = claude_ready(AgentMode::Repl.tool_names());
        assert_eq!(session.tools.claude_names().len(), 11);

        let args = json!({"code": "console.log('hi');"});
        let receipt_args = serde_json::value::to_raw_value(&json!({"code": "console.log('hi');"})).unwrap();
        let mut receipts = ClaudeToolReceipts::default();
        receipts
            .observe("toolu_repl_1", "mcp__naru_browser__repl", &receipt_args)
            .unwrap();

        let mismatch = claude_call(
            2,
            json!("bad_repl"),
            "repl",
            json!({"code": "console.log('tampered');"}),
        );
        let mismatch_call = dispatched(accept(&mut session, &mismatch));
        let digest_bad = mismatch_call.call.args_digest().unwrap();
        assert_eq!(
            receipts.consume("toolu_repl_1", &digest_bad),
            Err(McpFault::ToolUseReceipt)
        );
        let denied = finish(
            &mut session,
            ToolResult::failed(
                &mismatch_call,
                ToolStatus::Denied,
                Effect::None,
                ToolError::new(ErrorCode::ScopeDenied),
            ),
        );
        assert_eq!(denied["id"], 2);

        let mut receipts = ClaudeToolReceipts::default();
        receipts
            .observe("toolu_repl_2", "mcp__naru_browser__repl", &receipt_args)
            .unwrap();
        let call = claude_call(3, json!("ok_repl"), "repl", args);
        let req = dispatched(accept(&mut session, &call));
        assert_eq!(req.call.name(), "repl");
        let digest = req.call.args_digest().unwrap();
        assert_eq!(receipts.consume("toolu_repl_2", &digest), Ok(true));
        // One-shot consumption blocks replay.
        assert_eq!(
            receipts.consume("toolu_repl_2", &digest),
            Err(McpFault::ToolUseReceipt)
        );

        let ok = ToolResult::ok(
            &req,
            Effect::Applied,
            BrowserResult::Repl(ReplResult {
                repl_output: "hi\n".into(),
                truncated: false,
                artifacts: vec!["artifacts/out.txt".into()],
            }),
        );
        let wire = finish(&mut session, ok);
        assert_eq!(model_result(&wire, false)["data"]["repl_output"], "hi\n");
    }

    #[test]
    fn toolset_with_extra_exposes_workspace_and_ext_mcp_and_validates_receipts() {
        use crate::agent_contract::{AgentMode, BrowserResult, ReplResult};

        let extra = vec![
            ExtraMcpTool {
                name: "read_file".into(),
                description: "Read workspace file".into(),
                input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
            },
            ExtraMcpTool {
                name: "ext__srv__echo".into(),
                description: "Echo external MCP".into(),
                input_schema: json!({"type": "object", "properties": {"q": {"type": "string"}}}),
            },
        ];
        // Reject shadowing built-in browser tool name.
        assert!(matches!(
            ToolSet::with_extra(
                AgentMode::Read.tool_names(),
                vec![ExtraMcpTool {
                    name: "list_tabs".into(),
                    description: "shadow".into(),
                    input_schema: json!({"type": "object"}),
                }],
            ),
            Err(McpFault::InvalidToolSet)
        ));

        let tools = ToolSet::with_extra(AgentMode::Read.tool_names(), extra).unwrap();
        assert_eq!(tools.claude_names().len(), 4);
        assert!(tools
            .claude_names()
            .contains(&"mcp__naru_browser__read_file".to_owned()));
        assert!(tools
            .claude_names()
            .contains(&"mcp__naru_browser__ext__srv__echo".to_owned()));

        let mut receipts = ClaudeToolReceipts::with_extra(tools.extra_names());
        let mut session = McpSession::for_claude(RunKey::new(9), tools);
        discover(&mut session);

        // Observe & call workspace tool with key-order invariance.
        let ws_raw = serde_json::value::to_raw_value(&json!({"b": 2, "path": "a.txt"})).unwrap();
        receipts
            .observe("toolu_ws_1", "mcp__naru_browser__read_file", &ws_raw)
            .unwrap();
        let ws_call = claude_call(
            2,
            json!("ws1"),
            "read_file",
            json!({"path": "a.txt", "b": 2}),
        );
        let ws_req = dispatched(accept(&mut session, &ws_call));
        assert!(matches!(
            ws_req.extra_call,
            Some(ExtraToolCall::Workspace { ref name, .. }) if name == "read_file"
        ));
        let ws_digest = ws_req.args_digest().unwrap();
        assert_eq!(receipts.consume("toolu_ws_1", &ws_digest), Ok(true));
        let ws_res = ToolResult::ok(
            &ws_req,
            Effect::None,
            BrowserResult::Repl(ReplResult {
                repl_output: "hello".into(),
                truncated: false,
                artifacts: Vec::new(),
            }),
        );
        let ws_wire = finish(&mut session, ws_res);
        assert_eq!(model_result(&ws_wire, false)["data"]["repl_output"], "hello");

        // Observe & call external MCP tool.
        let ext_raw = serde_json::value::to_raw_value(&json!({"q": "hi"})).unwrap();
        receipts
            .observe("toolu_ext_1", "mcp__naru_browser__ext__srv__echo", &ext_raw)
            .unwrap();
        let ext_call = claude_call(3, json!("ext1"), "ext__srv__echo", json!({"q": "hi"}));
        let ext_req = dispatched(accept(&mut session, &ext_call));
        assert!(matches!(
            ext_req.extra_call,
            Some(ExtraToolCall::ExternalMcp { ref name, .. }) if name == "ext__srv__echo"
        ));
        let ext_digest = ext_req.args_digest().unwrap();
        assert_eq!(receipts.consume("toolu_ext_1", &ext_digest), Ok(true));
        let ext_res = ToolResult::ok(
            &ext_req,
            Effect::None,
            BrowserResult::Repl(ReplResult {
                repl_output: "echoed".into(),
                truncated: false,
                artifacts: Vec::new(),
            }),
        );
        let ext_wire = finish(&mut session, ext_res);
        assert_eq!(
            model_result(&ext_wire, false)["data"]["repl_output"],
            "echoed"
        );
    }
}
