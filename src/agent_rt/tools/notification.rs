//! An in-app notification requested by the agent.

use super::{clean_text, Tool, ToolContext, ToolOutput, OPERATION_ABORTED};
use crate::agent_rt::clock::CancelToken;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

pub const NOTIFICATION: &str = "notification";
/// How long the answer of the extension is waited for. Its service worker can
/// be asleep, and then it wakes with its alarm, every 30 seconds at the
/// latest (cef-host/extension/attention.js): the wait is longer than that.
#[cfg(not(test))]
const NOTICE_TIMEOUT: Duration = Duration::from_secs(40);
/// The tests wait for the timeout itself.
#[cfg(test)]
const NOTICE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_TITLE: usize = 80;
const MAX_MESSAGE: usize = 300;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Notice {
    pub title: String,
    pub message: String,
    pub require_interaction: bool,
    pub silent: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum NoticeOutcome {
    Shown,
    Skipped(Option<String>),
    Disabled,
    Busy,
    Cancelled,
    NoAnswer,
}

pub trait NoticeHost: Send + Sync {
    fn show(
        &self,
        conversation_id: &str,
        notice: Notice,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> NoticeOutcome;
}

pub(super) struct Notification(pub Arc<dyn NoticeHost>);

fn notice_of(arguments: &Value) -> Result<Notice, String> {
    let field = |name: &str, max: usize| {
        let text = arguments[name].as_str().unwrap_or_default().trim();
        if text.is_empty() || text.chars().count() > max {
            return Err(format!(
                "Provide a {name} of 1 to {max} characters after trimming."
            ));
        }
        Ok(text.to_owned())
    };
    Ok(Notice {
        title: field("title", MAX_TITLE)?,
        message: field("message", MAX_MESSAGE)?,
        require_interaction: arguments["requireInteraction"]
            .as_bool()
            .unwrap_or_default(),
        silent: arguments["silent"].as_bool().unwrap_or_default(),
    })
}

impl Tool for Notification {
    fn name(&self) -> &str {
        NOTIFICATION
    }

    fn description(&self) -> &str {
        "Show a Naru notification to the user when they asked to be notified of a result \
         or when their attention is needed."
    }

    fn parameters(&self) -> Value {
        // Length is measured after trimming, which the schema cannot express.
        json!({
            "type": "object",
            "properties": {
                "title": {"type": "string", "description": "1 to 80 characters after trimming."},
                "message": {"type": "string", "description": "1 to 300 characters after trimming."},
                "requireInteraction": {
                    "type": "boolean", "default": false,
                    "description": "Keep the notification visible until the user dismisses it."
                },
                "silent": {"type": "boolean", "default": false, "description": "Show without sound."}
            },
            "required": ["title", "message"],
            "additionalProperties": false
        })
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let notice = notice_of(arguments)?;
        let text = match self
            .0
            .show(context.session_id, notice, NOTICE_TIMEOUT, context.cancel)
        {
            NoticeOutcome::Shown => "Notification shown.",
            NoticeOutcome::Skipped(reason) => {
                let reason = clean_text(reason.as_deref().unwrap_or_default(), 200);
                let reason = reason.trim_end_matches('.').trim_end();
                return Ok(ToolOutput::text(if reason.is_empty() {
                    "Notification skipped.".into()
                } else {
                    format!("Notification skipped because {reason}.")
                }));
            }
            NoticeOutcome::Disabled => {
                "Notification skipped because notifications are turned off in the settings."
            }
            NoticeOutcome::Busy => {
                return Err("Notification could not be shown: too many notices are waiting.".into())
            }
            NoticeOutcome::Cancelled => return Err(OPERATION_ABORTED.into()),
            NoticeOutcome::NoAnswer => {
                return Err(
                    "Notification could not be shown: the notification service did not answer."
                        .into(),
                )
            }
        };
        Ok(ToolOutput::text(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::tools::{assemble_with_hosts, schema, ToolConditions, ToolHosts};
    use crate::agent_rt::PermissionMode;

    struct StubHost;

    impl NoticeHost for StubHost {
        fn show(&self, _: &str, _: Notice, _: Duration, _: &CancelToken) -> NoticeOutcome {
            NoticeOutcome::NoAnswer
        }
    }

    #[test]
    fn notification_validates_arguments_and_applies_defaults() {
        let tool = Notification(Arc::new(StubHost));
        let parse = |arguments: Value| {
            schema::validate(tool.name(), &tool.parameters(), &arguments)?;
            notice_of(&arguments)
        };
        assert_eq!(
            parse(json!({"title": " 제목 ", "message": " 내용\n"})).unwrap(),
            Notice {
                title: "제목".into(),
                message: "내용".into(),
                require_interaction: false,
                silent: false,
            }
        );
        let title = "가".repeat(80);
        let message = "나".repeat(300);
        let valid = parse(json!({
            "title": format!("  {title} "), "message": message,
            "requireInteraction": true, "silent": true
        }))
        .unwrap();
        assert_eq!((valid.title, valid.message), (title, message));
        assert!(valid.require_interaction && valid.silent);
        for (invalid, field) in [
            (json!({"message": "m"}), "title"),
            (json!({"title": "t"}), "message"),
            (json!({"title": "  ", "message": "m"}), "title"),
            (json!({"title": 3, "message": "m"}), "title"),
            (json!({"title": "가".repeat(81), "message": "m"}), "title"),
            (json!({"title": "t", "message": "  "}), "message"),
            (
                json!({"title": "t", "message": "가".repeat(301)}),
                "message",
            ),
            (json!({"title": "t", "message": "m", "other": 1}), "other"),
            (
                json!({"title": "t", "message": "m", "requireInteraction": 1}),
                "requireInteraction",
            ),
            (
                json!({"title": "t", "message": "m", "silent": "false"}),
                "silent",
            ),
        ] {
            assert!(parse(invalid).unwrap_err().contains(field));
        }
    }

    #[test]
    fn notification_is_only_given_to_sessions_that_can_ask_a_user() {
        let host: Arc<dyn NoticeHost> = Arc::new(StubHost);
        let has_tool = |conditions| {
            assemble_with_hosts(
                &conditions,
                &[],
                None,
                &[],
                ToolHosts {
                    notice: Some(&host),
                    ..ToolHosts::default()
                },
            )
            .contains(NOTIFICATION)
        };
        for mode in [
            PermissionMode::ReadOnly,
            PermissionMode::Guard,
            PermissionMode::FullAccess,
        ] {
            assert!(has_tool(ToolConditions::top_level(mode)));
        }
        let top = ToolConditions::top_level(PermissionMode::Guard);
        assert!(!has_tool(ToolConditions {
            is_routine: true,
            ..top
        }));
        assert!(!has_tool(ToolConditions {
            headless: true,
            ..top
        }));
        assert!(!has_tool(ToolConditions {
            has_parent: true,
            ..top
        }));
        assert!(has_tool(ToolConditions {
            has_parent: true,
            side_chat: true,
            ..top
        }));
    }
}
