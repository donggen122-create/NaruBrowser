//! Manages scheduled work owned by the calling conversation.

use super::{schema, ExecutionMode, Tool, ToolContext, ToolOutput};
use crate::agent_rt::{clock::CancelToken, PermissionMode};
use crate::routines::{self, Patch, Schedule, MAX_NAME_CHARS, MAX_PROMPT_CHARS};
use crate::rrule::{Frequency, Rule};
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) const ROUTINE_UPDATE: &str = "routine_update";
const READ_ONLY: &str = "Routines cannot be changed in read-only mode.";
const MORE_ACCESS: &str = "A routine cannot have more access than this conversation.";

#[derive(Debug)]
pub(crate) enum RoutineChange {
    Create {
        name: String,
        prompt: String,
        rule: String,
        permission_mode: Option<PermissionMode>,
        notifications: Option<bool>,
        paused: bool,
    },
    Update {
        id: String,
        patch: Patch,
    },
    Delete {
        id: String,
    },
}

#[derive(Clone, Copy)]
pub(crate) enum RoutineAction {
    Preview,
    Apply,
}

pub(crate) type RoutineUpdateHost = dyn Fn(&str, RoutineAction, RoutineChange, &CancelToken) -> Result<String, String>
    + Send
    + Sync;

pub(super) struct RoutineUpdate(pub Arc<RoutineUpdateHost>);

fn parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "mode": {"enum": ["create", "update", "delete"], "type": "string"},
            "id": {"type": "string", "minLength": 1, "description": "Required for update and delete only."},
            "name": {"type": "string", "description": format!("1 to {MAX_NAME_CHARS} characters after trimming.")},
            "prompt": {"type": "string", "description": format!("1 to {MAX_PROMPT_CHARS} characters after trimming.")},
            "rrule": {"type": "string", "description": "Recurrence rule in Naru's time zone. DTSTART is optional."},
            "permissionMode": {"enum": ["read-only", "guard", "full-access"], "type": "string"},
            "notificationsEnabled": {"type": "boolean"},
            "status": {"enum": ["active", "paused"], "type": "string"}
        },
        "required": ["mode"],
        "additionalProperties": false
    })
}

impl RoutineChange {
    pub(crate) fn parse(arguments: &Value) -> Result<Self, String> {
        schema::validate(ROUTINE_UPDATE, &parameters(), arguments)?;
        let string = |field: &str| arguments[field].as_str();
        let required = |field| {
            string(field).ok_or_else(|| format!("Provide {field} for this routine operation."))
        };
        let mode = required("mode")?;
        if mode == "delete" {
            let id = required("id")?;
            if arguments
                .as_object()
                .is_some_and(|fields| fields.len() != 2)
            {
                return Err("Provide only mode and id to delete a routine.".into());
            }
            return Ok(Self::Delete {
                id: routine_id(id)?,
            });
        }
        if mode == "create" && arguments.get("id").is_some() {
            return Err("Omit id when creating a routine.".into());
        }
        let name = string("name")
            .map(routines::clean_name)
            .transpose()
            .map_err(|error| format!("Invalid name. {error}"))?;
        let prompt = string("prompt")
            .map(routines::clean_prompt)
            .transpose()
            .map_err(|error| format!("Invalid prompt. {error}"))?;
        let rule = string("rrule");
        if let Some(rule) = rule {
            // The store supplies the actual DTSTART when it is omitted.
            Rule::parse(rule, 0)?;
        }
        let permission_mode = arguments
            .get("permissionMode")
            .map(|value| serde_json::from_value(value.clone()).expect("validated permission mode"));
        let notifications = arguments["notificationsEnabled"].as_bool();
        let paused = string("status").map(|status| status == "paused");
        if mode == "create" {
            required("name")?;
            required("prompt")?;
            return Ok(Self::Create {
                name: name.expect("required name"),
                prompt: prompt.expect("required prompt"),
                rule: required("rrule")?.to_owned(),
                permission_mode,
                notifications,
                paused: paused.unwrap_or_default(),
            });
        }
        let id = routine_id(required("id")?)?;
        if arguments
            .as_object()
            .is_some_and(|fields| fields.len() == 2)
        {
            return Err("Provide at least one field to update besides the routine id.".into());
        }
        Ok(Self::Update {
            id,
            patch: Patch {
                name,
                prompt,
                schedule: rule.map(|rule| Schedule::Custom { rule: rule.into() }),
                permission_mode,
                notifications,
                paused,
                ..Patch::default()
            },
        })
    }

    pub(crate) fn check_access(&self, mode: PermissionMode) -> Result<(), String> {
        let requested = match self {
            Self::Create {
                permission_mode, ..
            } => *permission_mode,
            Self::Update { patch, .. } => patch.permission_mode,
            Self::Delete { .. } => None,
        };
        match mode {
            PermissionMode::ReadOnly => Err(READ_ONLY.into()),
            PermissionMode::Guard if requested == Some(PermissionMode::FullAccess) => {
                Err(MORE_ACCESS.into())
            }
            _ => Ok(()),
        }
    }
}

fn routine_id(id: &str) -> Result<String, String> {
    if id.trim().is_empty() {
        return Err("Provide the id of the routine.".into());
    }
    Ok(id.to_owned())
}

pub(crate) fn schedule_title(text: &str) -> String {
    if let Ok(rule) = Rule::parse(text, 0) {
        if rule.interval == 1 && rule.days.is_empty() && rule.end.is_none() {
            let when = match (rule.frequency, rule.month_days.as_slice()) {
                (Frequency::Daily, []) => Some("매일"),
                (Frequency::Monthly, [-1]) => Some("매월 마지막 날"),
                _ => None,
            };
            if let (Some(when), [hour], [minute]) =
                (when, rule.hours.as_slice(), rule.minutes.as_slice())
            {
                let period = if *hour < 12 { "오전" } else { "오후" };
                let hour = (hour + 11) % 12 + 1;
                return format!("{when} {period} {hour}:{minute:02}");
            }
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Tool for RoutineUpdate {
    fn name(&self) -> &str {
        ROUTINE_UPDATE
    }

    fn description(&self) -> &str {
        "Manage this conversation's scheduled work. To create a routine, give its name, prompt, \
         and recurrence rule. To edit it or set its status, give its id and the fields to change. \
         To delete it, give only the id along with the mode."
    }

    fn parameters(&self) -> Value {
        parameters()
    }

    fn validates_arguments(&self) -> bool {
        // Use the same schema and mode-specific checks for approval and execution.
        false
    }

    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Sequential
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let change = RoutineChange::parse(arguments)?;
        (self.0)(
            context.session_id,
            RoutineAction::Apply,
            change,
            context.cancel,
        )
        .map(ToolOutput::text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::tools::{assemble_with_hosts, ToolConditions, ToolHosts};

    #[test]
    fn routine_update_parses_all_modes_and_preserves_omitted_fields() {
        let rule = "FREQ=DAILY;BYHOUR=9;BYMINUTE=0";
        let change = RoutineChange::parse(&json!({
            "mode": "create", "name": " 아침 뉴스 ", "prompt": " 질문 ",
            "rrule": rule, "permissionMode": "read-only",
            "notificationsEnabled": false, "status": "paused"
        }))
        .unwrap();
        assert!(matches!(
            change,
            RoutineChange::Create { name, prompt, rule: stored,
                permission_mode: Some(PermissionMode::ReadOnly), notifications: Some(false), paused: true }
            if name == "아침 뉴스" && prompt == "질문" && stored == rule
        ));
        let with_start = format!("DTSTART:20261120T090000\nRRULE:{rule}");
        let change = RoutineChange::parse(&json!({
            "mode": "update", "id": "r_example", "rrule": with_start, "status": "active"
        }))
        .unwrap();
        let RoutineChange::Update { id, patch } = change else {
            panic!("expected update");
        };
        assert_eq!(id, "r_example");
        assert_eq!(patch.schedule, Some(Schedule::Custom { rule: with_start }));
        assert_eq!(patch.paused, Some(false));
        assert!(
            patch.name.is_none()
                && patch.prompt.is_none()
                && patch.permission_mode.is_none()
                && patch.notifications.is_none()
        );
        assert!(matches!(
            RoutineChange::parse(&json!({"mode": "delete", "id": "r_example"})).unwrap(),
            RoutineChange::Delete { id } if id == "r_example"
        ));
        assert_eq!(schedule_title(rule), "매일 오전 9:00");
        assert_eq!(
            schedule_title("DTSTART:20261120T090000\nRRULE:FREQ=WEEKLY;BYDAY=MO"),
            "DTSTART:20261120T090000 RRULE:FREQ=WEEKLY;BYDAY=MO"
        );
        assert!(RoutineChange::parse(&json!({
            "mode":"create", "name":"가".repeat(80), "prompt":"가".repeat(4000), "rrule":rule
        }))
        .is_ok());
    }

    #[test]
    fn routine_update_refuses_missing_unknown_and_invalid_arguments() {
        for (args, expected) in [
            (json!({}), "mode"),
            (json!({"mode":"other"}), "mode"),
            (json!({"mode":"create"}), "name"),
            (json!({"mode":"create","name":"n"}), "prompt"),
            (json!({"mode":"create","name":"n","prompt":"p"}), "rrule"),
            (json!({"mode":"create","id":"r"}), "Omit id"),
            (json!({"mode":"update","name":"n"}), "id"),
            (json!({"mode":"update","id":"r"}), "at least one field"),
            (json!({"mode":"delete"}), "id"),
            (
                json!({"mode":"delete","id":"r","status":"paused"}),
                "only mode and id",
            ),
            (json!({"mode":"delete","id":"  "}), "id"),
            (json!({"mode":"update","id":"r","anything":1}), "anything"),
            (json!({"mode":"update","id":"r","name":"  "}), "name"),
            (
                json!({"mode":"update","id":"r","name":"가".repeat(81)}),
                "name",
            ),
            (
                json!({"mode":"update","id":"r","prompt":"가".repeat(4001)}),
                "prompt",
            ),
            (json!({"mode":"update","id":"r","status":"done"}), "status"),
            (
                json!({"mode":"update","id":"r","permissionMode":"all"}),
                "permissionMode",
            ),
            (
                json!({"mode":"update","id":"r","notificationsEnabled":"false"}),
                "notificationsEnabled",
            ),
            (
                json!({"mode":"update","id":"r","rrule":"FREQ=DAILY;BYSETPOS=1"}),
                "BYSETPOS 항목은 지원하지 않습니다.",
            ),
            (
                json!({"mode":"update","id":"r","rrule":"FREQ=DAILY;BYHOUR=24"}),
                "BYHOUR",
            ),
        ] {
            let error = RoutineChange::parse(&args).unwrap_err();
            assert!(error.contains(expected), "{args}: {error}");
        }
    }

    #[test]
    fn routine_update_is_only_available_in_user_conversations_that_can_ask() {
        let host: Arc<RoutineUpdateHost> = Arc::new(|_, _, _, _| unreachable!());
        let available = |conditions| {
            assemble_with_hosts(
                &conditions,
                &[],
                None,
                &[],
                ToolHosts {
                    routine_update: Some(&host),
                    ..ToolHosts::default()
                },
            )
            .contains(ROUTINE_UPDATE)
        };
        for mode in [
            PermissionMode::ReadOnly,
            PermissionMode::Guard,
            PermissionMode::FullAccess,
        ] {
            assert!(available(ToolConditions::top_level(mode)));
        }
        let top = ToolConditions::top_level(PermissionMode::Guard);
        assert!(!available(ToolConditions {
            is_routine: true,
            ..top
        }));
        assert!(!available(ToolConditions {
            headless: true,
            ..top
        }));
        assert!(!available(ToolConditions {
            incognito: true,
            ..top
        }));
        assert!(!available(ToolConditions {
            has_parent: true,
            ..top
        }));
        assert!(available(ToolConditions {
            has_parent: true,
            side_chat: true,
            ..top
        }));
    }
}
