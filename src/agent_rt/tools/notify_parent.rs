//! Delivers a result from a routine run to its home conversation.

use super::{Tool, ToolContext, ToolOutput};
use crate::agent_rt::clock::CancelToken;
use serde_json::{json, Value};
use std::sync::Arc;

pub const NOTIFY_PARENT: &str = "notify_parent";
pub const PARENT_NOTIFIED: &str = "Sent to the home conversation.";
const PARENT_UNAVAILABLE: &str = "The home conversation is unavailable.";
const MAX_MESSAGE: usize = 4000;

pub type RoutineNotifyHost =
    dyn Fn(&str, String, &CancelToken) -> Result<bool, String> + Send + Sync;

pub(super) struct NotifyParent(pub Arc<RoutineNotifyHost>);

impl Tool for NotifyParent {
    fn name(&self) -> &str {
        NOTIFY_PARENT
    }

    fn description(&self) -> &str {
        "Send a result to this routine's home conversation. The user does not see the \
         message directly. The home conversation decides what to share."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "message": {"type": "string", "minLength": 1, "maxLength": MAX_MESSAGE}
            },
            "required": ["message"],
            "additionalProperties": false
        })
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let message = arguments["message"].as_str().unwrap_or_default();
        if message.trim().is_empty() || message.chars().count() > MAX_MESSAGE {
            return Err(format!(
                "Provide a message of 1 to {MAX_MESSAGE} characters."
            ));
        }
        let sent = (self.0)(context.session_id, message.to_owned(), context.cancel)?;
        Ok(ToolOutput::text(if sent {
            PARENT_NOTIFIED
        } else {
            PARENT_UNAVAILABLE
        }))
    }
}
