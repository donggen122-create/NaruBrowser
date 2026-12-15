//! The boundary to a model provider (docs/CEF_R2_AGENT_RUNTIME.md, 1 and
//! 3.2). The host loop hands over one request and reads one assistant
//! message back as a stream; everything a provider speaks on the wire stays
//! behind this trait.
//!
//! The shape follows what a Responses stream needs: text, reasoning and
//! function calls arrive as start, delta and end; a call keeps the
//! provider's call id; items that must be sent back unchanged with the next
//! request (encrypted reasoning) travel in `provider_data`; an incomplete
//! response is a normal end with the stop reason `length`.

pub mod byok;
#[cfg(windows)]
pub mod claude;
#[cfg(any(test, debug_assertions))]
pub mod fixture;
pub mod local_openai;
#[cfg(windows)]
pub mod openai;
pub mod scripted;

pub(crate) const CLAUDE_CLI_ID: &str = "claude-code";
pub(crate) const OPENAI_API_ID: &str = "openai-api";
pub(crate) const ANTHROPIC_API_ID: &str = "anthropic-api";
pub(crate) const GEMINI_API_ID: &str = "gemini-api";
pub(crate) const LOCAL_OPENAI_ID: &str = "local-openai";

use super::clock::CancelToken;
use super::model_options::ThinkingLevel;
use super::session::ModelRef;
use super::transcript::{AssistantContent, ContentPart, Usage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// A tool as a provider is told about it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// The JSON schema of the arguments.
    pub parameters: Value,
}

/// Text or an image of a user message or a tool result. The image is a file
/// the adapter reads when it builds the request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelContent {
    Text(String),
    Image { path: PathBuf, mime_type: String },
}

/// One message of the model input, converted from the transcript rows.
#[derive(Clone, Debug, PartialEq)]
pub enum ModelMessage {
    User {
        content: Vec<ModelContent>,
    },
    Assistant {
        content: Vec<AssistantContent>,
        /// The provider and model that wrote the message. An adapter replays
        /// `provider_data` only for its own messages.
        provider: String,
        model: String,
        provider_data: Option<Value>,
    },
    ToolResult {
        tool_call_id: String,
        tool_name: String,
        content: Vec<ModelContent>,
        is_error: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestOptions {
    /// The loop runs the calls of one message at the same time, so a model
    /// may make several.
    pub parallel_tool_calls: bool,
    /// How hard the model thinks, as the session chose it and the model
    /// supports it (docs/CEF_R9_SESSIONS.md, 4). `None` when nothing was
    /// chosen: the request then says nothing about reasoning.
    pub thinking_level: Option<ThinkingLevel>,
    /// The session chose the faster tier and the model has it.
    pub fast_mode: bool,
    /// The runtime session that owns the transport's continuation state
    /// when the provider cache identity belongs to the parent.
    pub(crate) turn_state_session_id: Option<String>,
    /// Layer 2 typed provenance guard for multimodal attachments (`G-3`).
    pub image_provenance: Option<crate::ai::claude_image::ImageProvenance>,
}

impl Default for RequestOptions {
    fn default() -> Self {
        Self {
            parallel_tool_calls: true,
            thinking_level: None,
            fast_mode: false,
            turn_state_session_id: None,
            image_provenance: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderRequest {
    /// The id a provider may key its prompt cache on: the session id.
    pub session_id: String,
    pub model: ModelRef,
    /// The part of the system prompt every session shares.
    pub system_shared: String,
    /// The part that belongs to this session (from `# Working directory`
    /// on). A Responses adapter sends it as a `developer` message.
    pub system_session: String,
    pub messages: Vec<ModelMessage>,
    pub tools: Vec<ToolSpec>,
    pub options: RequestOptions,
}

/// What a provider reports while the assistant message is being written.
/// `index` is the position of the part in the message's content.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    TextStart {
        index: usize,
        /// The stage the provider marks this text with (`final_answer`),
        /// when it marks it at all.
        phase: Option<String>,
    },
    TextDelta {
        index: usize,
        delta: String,
    },
    TextEnd {
        index: usize,
    },
    ThinkingStart {
        index: usize,
    },
    ThinkingDelta {
        index: usize,
        delta: String,
    },
    ThinkingEnd {
        index: usize,
    },
    #[serde(rename = "toolcall_start")]
    ToolCallStart {
        index: usize,
        id: String,
        name: String,
    },
    /// A piece of the JSON text of the arguments.
    #[serde(rename = "toolcall_delta")]
    ToolCallDelta {
        index: usize,
        delta: String,
    },
    #[serde(rename = "toolcall_end")]
    ToolCallEnd {
        index: usize,
        arguments: Value,
    },
}

/// How a finished response ended. An error or a stop by the user is not a
/// completion; see [`ProviderError`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinishReason {
    Stop,
    ToolUse,
    /// The response reached its output limit (`incomplete` in Responses).
    Length,
}

/// The finished assistant message.
#[derive(Clone, Debug, PartialEq)]
pub struct Completion {
    pub content: Vec<AssistantContent>,
    pub finish: FinishReason,
    pub usage: Option<Usage>,
    pub provider_data: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderErrorKind {
    /// The provider is overloaded.
    Overloaded,
    /// A 5xx answer.
    Server,
    /// The connection could not be made or was lost.
    Connection,
    Timeout,
    /// The stream ended without a single event.
    EmptyStream,
    /// The credentials were refused (401).
    Auth,
    /// The plan or usage limit of the account is reached.
    UsageLimit,
    /// The input does not fit the context window.
    ContextOverflow,
    /// The run was stopped while the provider worked.
    Aborted,
    /// Anything else: a refused request, a protocol error.
    Other,
}

impl ProviderErrorKind {
    /// Whether the loop calls the provider again after a wait
    /// (docs/CEF_R2_AGENT_RUNTIME.md, 3.3).
    pub fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::Overloaded | Self::Server | Self::Connection | Self::Timeout | Self::EmptyStream
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderError {
    pub kind: ProviderErrorKind,
    /// The text kept as `errorMessage` of the assistant row and shown to
    /// the user.
    pub message: String,
}

impl ProviderError {
    pub fn new(kind: ProviderErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn aborted() -> Self {
        Self::new(ProviderErrorKind::Aborted, "Request was aborted")
    }
}

#[cfg(windows)]
pub type ObservedToolUseHandler<'a> = &'a mut dyn FnMut(&str, &str, &serde_json::Map<String, Value>);

#[cfg(windows)]
pub struct ScopedBrowserTools<'a> {
    pub extra_tools: &'a [ToolSpec],
    pub on_observed_tool_use: ObservedToolUseHandler<'a>,
}

pub trait Provider: Send + Sync {
    /// A live official CLI invocation may ask the host to approve a scoped browser read.
    #[cfg(windows)]
    fn stream_scoped_browser(
        &self,
        _request: &ProviderRequest,
        _mode: crate::agent_contract::AgentMode,
        _tools: ScopedBrowserTools<'_>,
        _cancel: &CancelToken,
        _submit: crate::ai::claude::ScopedToolSubmit,
        _on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<Completion, ProviderError> {
        Err(ProviderError::new(
            ProviderErrorKind::Other,
            "이 공급자는 탭 읽기를 지원하지 않습니다.",
        ))
    }

    /// Makes sure the credentials can be used, refreshing them when they are
    /// about to expire. Called before every request.
    fn ensure_credentials(&self, _cancel: &CancelToken) -> Result<(), ProviderError> {
        Ok(())
    }

    /// Replaces the credentials after the provider refused them. `Ok(true)`
    /// means there are new ones and the request is worth one more try;
    /// `Ok(false)` means this provider has nothing to refresh.
    fn refresh_credentials(&self, _cancel: &CancelToken) -> Result<bool, ProviderError> {
        Ok(false)
    }

    /// The context window of a model in tokens, when it is known.
    fn context_window(&self, _model: &ModelRef) -> Option<u64> {
        None
    }

    /// Sends the request and reports the assistant message while it is
    /// written. It blocks until the response is complete, has failed, or
    /// `cancel` fired; a stopped request ends with
    /// [`ProviderErrorKind::Aborted`] as soon as it can.
    fn stream(
        &self,
        request: &ProviderRequest,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<Completion, ProviderError>;
}

/// Chooses the provider for a model. An unsupported provider id is an error
/// whose text ends the run.
pub trait ProviderFactory: Send + Sync {
    fn provider(&self, model: &ModelRef) -> Result<Arc<dyn Provider>, String>;
}

/// The file of an image a row names. A row only ever names a file inside
/// its session folder: a path that is absolute or climbs out is not followed.
pub fn session_image_file(session_dir: &Path, path: &str) -> Option<PathBuf> {
    let relative = Path::new(path);
    let inside = relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    let file = session_dir.join(relative);
    (inside && !path.is_empty() && file.is_file()).then_some(file)
}

impl ModelContent {
    /// Converts the parts of a row. An image whose file is gone becomes a
    /// line of text, so an old transcript still makes a valid request.
    pub fn from_parts(parts: &[ContentPart], session_dir: &Path) -> Vec<Self> {
        parts
            .iter()
            .map(|part| match part {
                ContentPart::Text { text } => Self::Text(text.clone()),
                ContentPart::Image { path, mime_type } => {
                    match session_image_file(session_dir, path) {
                        Some(file) => Self::Image {
                            path: file,
                            mime_type: mime_type.clone(),
                        },
                        None => Self::Text(format!("[Image is no longer available: {path}]")),
                    }
                }
            })
            .collect()
    }
}
