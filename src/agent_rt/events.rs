//! What a run reports while it goes on (docs/CEF_R2_AGENT_RUNTIME.md, 3.2).
//! Every event carries the session id, the run id and a number that starts
//! at 1 for each run and goes up by one.
//!
//! The first event of a run is `agent_start` and the last one `agent_end`.
//! The session state is already final when `agent_end` is delivered, so a
//! consumer may read the projection from inside the sink.

use super::provider::StreamEvent;
use super::session::{SessionStatus, SuspensionKind};
use super::transcript::StopReason;
use serde::Serialize;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum MessageRole {
    #[serde(rename = "user")]
    User,
    #[serde(rename = "assistant")]
    Assistant,
    #[serde(rename = "toolResult")]
    ToolResult,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    AgentStart,
    TurnStart,
    MessageStart {
        role: MessageRole,
    },
    /// A piece of the assistant message that is being written.
    MessageUpdate {
        update: StreamEvent,
    },
    /// The message is a row of the transcript now.
    #[serde(rename_all = "camelCase")]
    MessageEnd {
        role: MessageRole,
        row_id: u64,
        stop_reason: Option<StopReason>,
    },
    #[serde(rename_all = "camelCase")]
    ToolExecutionStart {
        tool_call_id: String,
        tool_name: String,
        #[serde(skip)]
        subagent: bool,
    },
    #[serde(rename_all = "camelCase")]
    ToolExecutionEnd {
        tool_call_id: String,
        tool_name: String,
        is_error: bool,
        #[serde(skip)]
        subagent: bool,
    },
    TurnEnd,
    /// The session waits for an answer of the user: an approval, a final
    /// confirmation or questions (docs/CEF_R4_PERMISSIONS.md, 3).
    #[serde(rename_all = "camelCase")]
    SessionSuspended {
        suspension_id: String,
        kind: SuspensionKind,
        tool_call_id: String,
    },
    /// The wait is over: the user answered, or the run was stopped.
    #[serde(rename_all = "camelCase")]
    SessionResumed {
        suspension_id: String,
    },
    #[serde(rename_all = "camelCase")]
    AutoRetryStart {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        error_message: String,
    },
    #[serde(rename_all = "camelCase")]
    AutoRetryEnd {
        success: bool,
        attempt: u32,
        final_error: Option<String>,
    },
    AgentError {
        message: String,
    },
    AgentEnd {
        status: SessionStatus,
    },
}

impl EventKind {
    pub fn name(&self) -> &'static str {
        match self {
            Self::AgentStart => "agent_start",
            Self::TurnStart => "turn_start",
            Self::MessageStart { .. } => "message_start",
            Self::MessageUpdate { .. } => "message_update",
            Self::MessageEnd { .. } => "message_end",
            Self::ToolExecutionStart { .. } => "tool_execution_start",
            Self::ToolExecutionEnd { .. } => "tool_execution_end",
            Self::TurnEnd => "turn_end",
            Self::SessionSuspended { .. } => "session_suspended",
            Self::SessionResumed { .. } => "session_resumed",
            Self::AutoRetryStart { .. } => "auto_retry_start",
            Self::AutoRetryEnd { .. } => "auto_retry_end",
            Self::AgentError { .. } => "agent_error",
            Self::AgentEnd { .. } => "agent_end",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Event {
    pub session_id: String,
    pub run_id: String,
    /// Run 내부 순번 (기존 호환 유지)
    pub seq: u64,
    /// 세션 수명 동안 단조 증가하는 authoritative 순번 (S5-E4).
    pub session_seq: u64,
    #[serde(flatten)]
    pub kind: EventKind,
}

/// Where events go. It is called on a thread of the run, one event at a time
/// and in the order of their numbers, never while the runtime holds the
/// state of the session. It must return quickly: a slow sink slows the run.
pub type EventSink = Arc<dyn Fn(Event) + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn events_serialize_with_their_name_and_camel_case_fields() {
        let event = |kind| Event {
            session_id: "s".into(),
            run_id: "r".into(),
            seq: 3,
            session_seq: 7,
            kind,
        };
        assert_eq!(
            serde_json::to_value(event(EventKind::AutoRetryStart {
                attempt: 1,
                max_attempts: 3,
                delay_ms: 2000,
                error_message: "HTTP 503".into(),
            }))
            .unwrap(),
            json!({"session_id":"s","run_id":"r","seq":3,"session_seq":7,"type":"auto_retry_start",
                "attempt":1,"maxAttempts":3,"delayMs":2000,"errorMessage":"HTTP 503"})
        );
        assert_eq!(
            serde_json::to_value(event(EventKind::MessageUpdate {
                update: StreamEvent::ToolCallStart {
                    index: 0,
                    id: "c".into(),
                    name: "read_file".into(),
                },
            }))
            .unwrap(),
            json!({"session_id":"s","run_id":"r","seq":3,"session_seq":7,"type":"message_update",
                "update":{"type":"toolcall_start","index":0,"id":"c","name":"read_file"}})
        );
        assert_eq!(
            serde_json::to_value(event(EventKind::MessageEnd {
                role: MessageRole::Assistant,
                row_id: 412,
                stop_reason: Some(StopReason::ToolUse),
            }))
            .unwrap(),
            json!({"session_id":"s","run_id":"r","seq":3,"session_seq":7,"type":"message_end",
                "role":"assistant","rowId":412,"stopReason":"toolUse"})
        );
        assert_eq!(
            serde_json::to_value(event(EventKind::SessionSuspended {
                suspension_id: "w1".into(),
                kind: SuspensionKind::ActionConfirmation,
                tool_call_id: "c1".into(),
            }))
            .unwrap(),
            json!({"session_id":"s","run_id":"r","seq":3,"session_seq":7,"type":"session_suspended",
                "suspensionId":"w1","kind":"action-confirmation","toolCallId":"c1"})
        );
        assert_eq!(
            serde_json::to_value(event(EventKind::SessionResumed {
                suspension_id: "w1".into(),
            }))
            .unwrap(),
            json!({"session_id":"s","run_id":"r","seq":3,"session_seq":7,"type":"session_resumed",
                "suspensionId":"w1"})
        );
        for (kind, name) in [
            (EventKind::AgentStart, "agent_start"),
            (EventKind::TurnStart, "turn_start"),
            (EventKind::TurnEnd, "turn_end"),
            (
                EventKind::AgentEnd {
                    status: SessionStatus::Idle,
                },
                "agent_end",
            ),
        ] {
            assert_eq!(kind.name(), name);
            assert_eq!(serde_json::to_value(&kind).unwrap()["type"], json!(name));
        }
    }
}
