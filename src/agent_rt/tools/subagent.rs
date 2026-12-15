use super::{schema, Tool, ToolContext, ToolOutput};
use crate::agent_rt::{
    clock::CancelToken,
    gate::{ApprovalRequest, NOBODY_TO_ASK},
    session::{Suspension, SuspensionKind},
    transcript::joined_text,
    ModelRef, SessionStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub(crate) const NAME: &str = "subagent";
pub(crate) const WAIT_NAME: &str = "subagent_wait";

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Profile {
    #[default]
    Default,
    ContextExplorer,
    CodeExplorer,
    ForkSelf,
}

impl Profile {
    pub fn read_only(self) -> bool {
        self == Self::CodeExplorer
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Action {
    Spawn {
        description: String,
        prompt: String,
        profile: Profile,
        model: Option<ModelRef>,
        run_in_background: bool,
    },
    Wait {
        task_ids: Vec<String>,
    },
    Resume {
        task_id: String,
        prompt: String,
    },
    RequestApproval {
        task_id: String,
        request_id: String,
    },
    // Internal continuation after the parent has heard from the user.
    AnswerApproval {
        task_id: String,
        request_id: String,
        verdict: String,
    },
    ListModels {
        query: String,
        limit: usize,
    },
}

pub(crate) type Host =
    dyn Fn(&str, &str, Action, &CancelToken) -> Result<ToolOutput, String> + Send + Sync;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Summary {
    pub task_id: String,
    pub tool_call_id: String,
    pub description: String,
    pub profile: Profile,
    pub model: String,
    pub status: &'static str,
    pub background: bool,
    pub started_at_ms: u64,
    pub finished_at_ms: Option<u64>,
    /// One line about the subagent: the title of the tool call that is
    /// going on (may be empty), or what came of its run.
    pub activity: String,
    /// The tool whose call `activity` is about, while one is going on. A
    /// screen says in its own words what that tool is doing.
    pub activity_tool: Option<String>,
}

pub(super) struct Subagent(pub std::sync::Arc<Host>);

pub(super) struct SubagentWait(pub std::sync::Arc<Host>);

fn parameters() -> Value {
    json!({
        "type": "object",
        "required": ["action"],
        "additionalProperties": false,
        "properties": {
            "action": {"type": "string", "enum": ["spawn", "resume", "list_models", "request_approval"]},
            "description": {"type": "string", "minLength": 1,
                "description": "For spawn, a 3 to 5 word label, at most 80 characters after trimming."},
            "prompt": {"type": "string", "minLength": 1, "maxLength": 32000},
            "subagent_profile": {"type": "string", "enum": ["default", "context_explorer", "code_explorer", "fork_self"]},
            "model": {"type": "object", "required": ["provider", "modelId"], "additionalProperties": false,
                "properties": {"provider": {"type": "string"}, "modelId": {"type": "string"}}},
            "run_in_background": {"type": "boolean", "default": false, "description": "For spawn only. Start the subagent and return immediately."},
            "task_id": {"type": "string"},
            "request_id": {"type": "string", "description": "The pending approval request id, for request_approval only."},
            "query": {"type": "string"},
            "limit": {"type": "integer", "minimum": 1, "maximum": 50}
        }
    })
}

fn parse(arguments: &Value) -> Result<Action, String> {
    schema::validate(NAME, &parameters(), arguments)?;
    let object = arguments.as_object().expect("validated object");
    let action = arguments["action"].as_str().expect("validated action");
    let (required, optional): (&[&str], &[&str]) = match action {
        "spawn" => (
            &["description", "prompt"],
            &["subagent_profile", "model", "run_in_background"],
        ),
        "resume" => (&["task_id", "prompt"], &[]),
        "request_approval" => (&["task_id", "request_id"], &[]),
        _ => (&[], &["query", "limit"]),
    };
    if let Some(key) = required.iter().find(|key| !object.contains_key(**key)) {
        return Err(format!(
            "Provide '{key}' when calling subagent with action '{action}'."
        ));
    }
    if let Some(key) = object.keys().find(|key| {
        *key != "action" && !required.contains(&key.as_str()) && !optional.contains(&key.as_str())
    }) {
        return Err(format!(
            "Remove '{key}' when calling subagent with action '{action}'."
        ));
    }
    let value = |key: &str| arguments[key].as_str().unwrap_or_default();
    let prompt = value("prompt");
    if matches!(action, "spawn" | "resume") && prompt.trim().is_empty() {
        return Err("Provide a nonblank 'prompt' for the subagent.".into());
    }
    Ok(match action {
        "spawn" => {
            let description = value("description").trim();
            if !(1..=80).contains(&description.chars().count()) {
                return Err("Provide a 'description' of 1 to 80 characters after trimming.".into());
            }
            let model = object.get("model").map(|model| ModelRef {
                provider: model["provider"].as_str().unwrap_or_default().to_owned(),
                id: model["modelId"].as_str().unwrap_or_default().to_owned(),
            });
            let profile = match value("subagent_profile") {
                "context_explorer" => Profile::ContextExplorer,
                "code_explorer" => Profile::CodeExplorer,
                "fork_self" => Profile::ForkSelf,
                _ => Profile::Default,
            };
            if profile == Profile::ForkSelf && model.is_some() {
                return Err("Remove 'model' when using the 'fork_self' profile. It uses this conversation's model.".into());
            }
            Action::Spawn {
                description: description.to_owned(),
                prompt: prompt.to_owned(),
                profile,
                model,
                run_in_background: arguments["run_in_background"].as_bool().unwrap_or_default(),
            }
        }
        "resume" => Action::Resume {
            task_id: value("task_id").to_owned(),
            prompt: prompt.to_owned(),
        },
        "request_approval" => Action::RequestApproval {
            task_id: value("task_id").to_owned(),
            request_id: value("request_id").to_owned(),
        },
        _ => Action::ListModels {
            query: value("query").to_lowercase(),
            limit: arguments["limit"].as_u64().unwrap_or(20) as usize,
        },
    })
}

impl Tool for Subagent {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self) -> &str {
        "Hand an independent piece of the task to a subagent that works apart from this \
         conversation. Use it when a task has pieces that do not depend on each other; several \
         spawn calls in one message run at the same time. Include everything the subagent \
         needs in its prompt when starting it with a fresh context. It has browser tabs of \
         its own, and the user does not see its answer: report what matters yourself.\n\
         Profiles: `default` for general work; `context_explorer` for looking things up and \
         gathering context; `code_explorer` only reads (no file writes, no browser); `fork_self` \
         copies the conversation up to this call and uses this conversation's model.\n\
         Actions: `spawn` starts a subagent and waits for its result by default. Set \
         `run_in_background` to true to return immediately and collect results with \
         `subagent_wait` or receive a completion message. `resume` sends a follow-up \
         message to a subagent that has ended and waits; `list_models` lists the models a \
         subagent can be given with `model`. A result with status `waiting_approval` means the \
         subagent needs the user's permission: ask with `request_approval` using the task_id and \
         request_id; only the user can grant permission, and a resume message cannot grant it."
    }

    fn parameters(&self) -> Value {
        parameters()
    }

    fn validates_arguments(&self) -> bool {
        false // parse checks the schema and the fields allowed for each action.
    }

    fn title(&self, arguments: &Value) -> Option<String> {
        match parse(arguments).ok()? {
            Action::Spawn { description, .. } => Some(description),
            _ => None,
        }
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let call_host =
            |action| self.0(context.session_id, context.call_id, action, context.cancel);
        let (task_id, request_id) = match parse(arguments)? {
            Action::RequestApproval {
                task_id,
                request_id,
            } => (task_id, request_id),
            action => return call_host(action),
        };
        let request = call_host(Action::RequestApproval {
            task_id: task_id.clone(),
            request_id: request_id.clone(),
        })?;
        let response = context
            .gate
            .ask(SuspensionKind::Approval, request.details)
            .map_err(|error| {
                if error == NOBODY_TO_ASK {
                    "Nobody can be asked in this conversation.".into()
                } else {
                    error
                }
            })?;
        let verdict = response["verdict"]
            .as_str()
            .filter(|verdict| matches!(*verdict, "allow" | "deny"))
            .ok_or("The approval answer did not contain a valid verdict.")?;
        call_host(Action::AnswerApproval {
            task_id,
            request_id,
            verdict: verdict.to_owned(),
        })
    }
}

impl Tool for SubagentWait {
    fn name(&self) -> &str {
        WAIT_NAME
    }

    fn description(&self) -> &str {
        "Wait for these subagents to finish or pause for approval, and return their results in the order given."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "required": ["task_ids"],
            "additionalProperties": false,
            "properties": {
                "task_ids": {
                    "type": "array", "minItems": 1, "maxItems": 8, "uniqueItems": true,
                    "items": {"type": "string", "minLength": 1}
                }
            }
        })
    }

    fn validates_arguments(&self) -> bool {
        false // Also checks for blank and duplicate IDs in execute.
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        schema::validate(WAIT_NAME, &self.parameters(), arguments)?;
        let ids = arguments["task_ids"].as_array().expect("validated array");
        let mut task_ids = Vec::with_capacity(ids.len());
        for id in ids {
            let id = id.as_str().expect("validated string");
            if id.trim().is_empty() {
                return Err("Provide nonblank 'task_ids' for subagent_wait.".into());
            }
            if task_ids.iter().any(|seen| seen == id) {
                return Err("Provide distinct 'task_ids' for subagent_wait.".into());
            }
            task_ids.push(id.to_owned());
        }
        self.0(
            context.session_id,
            context.call_id,
            Action::Wait { task_ids },
            context.cancel,
        )
    }
}

pub(crate) fn status(status: SessionStatus) -> &'static str {
    match status {
        SessionStatus::Running => "running",
        SessionStatus::Suspended => "waiting_approval",
        SessionStatus::Idle => "completed",
        SessionStatus::Errored => "failed",
        SessionStatus::Interrupted | SessionStatus::Aborted => "stopped",
    }
}

fn attribute(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
}

pub(crate) fn started(
    task_id: &str,
    description: &str,
    profile: Profile,
    model: &str,
) -> ToolOutput {
    let id = attribute(task_id);
    let model_attribute = attribute(model);
    ToolOutput::text(format!(
        "<subagent_started task_id=\"{id}\" model=\"{model_attribute}\"/>\n\
         Collect the result with subagent_wait or receive it when the subagent finishes."
    ))
    .with_details(json!({
        "action": "spawn", "task_id": task_id, "description": description, "profile": profile,
        "model": model, "status": "running", "background": true,
    }))
}

pub(crate) fn waited(outputs: Vec<ToolOutput>) -> ToolOutput {
    let mut text = Vec::with_capacity(outputs.len());
    let mut results = Vec::with_capacity(outputs.len());
    for output in outputs {
        text.push(joined_text(&output.content));
        results.push(output.details);
    }
    ToolOutput::text(text.join("\n")).with_details(json!({"results": results}))
}

pub(crate) fn waiting_approval(
    action: &str,
    task_id: &str,
    description: &str,
    profile: Profile,
    model: &str,
    suspension: &Suspension,
) -> ToolOutput {
    let line = match serde_json::from_value::<ApprovalRequest>(suspension.request.clone()) {
        Ok(ApprovalRequest::File { op, path, .. }) => {
            format!("Permission to {} file {path}.", op.as_str())
        }
        Ok(ApprovalRequest::Tool { name, .. }) => format!("Permission to run tool {name}."),
        Ok(ApprovalRequest::Browser { action, url }) => {
            format!(
                "Permission for browser action {} at {url}.",
                action.as_str()
            )
        }
        Ok(ApprovalRequest::Network { url }) => {
            format!("Permission to access {url} over the network.")
        }
        Err(_) => "Permission for a subagent action.".to_owned(),
    };
    let line = line
        .replace("\r\n", " ")
        .replace(['\r', '\n', '\u{0085}', '\u{2028}', '\u{2029}'], " ")
        .replace("</", "< /");
    let line: String = line.chars().take(300).collect();
    let request_id = attribute(&suspension.id);
    let body = format!(
        "<pending_approval request_id=\"{request_id}\">{line}</pending_approval>\n\
         The subagent waits for the user's permission. Call subagent with action \"request_approval\", \
         this task_id and this request_id to ask the user. Only the user can grant it: a resume message is not a permission."
    );
    let mut output = result(
        action,
        task_id,
        description,
        profile,
        model,
        "waiting_approval",
        Some(&body),
    );
    output.details["pending_approval"] = json!({
        "request_id": suspension.id, "kind": suspension.request["type"], "text": line
    });
    output
}

pub(crate) fn result(
    action: &str,
    task_id: &str,
    description: &str,
    profile: Profile,
    model: &str,
    status: &str,
    body: Option<&str>,
) -> ToolOutput {
    const CLOSING: &str = "</subagent_result";
    let body = body
        .filter(|text| !text.trim().is_empty())
        .unwrap_or("(The subagent ended without an answer.)");
    let mut shown = match body.char_indices().nth(40_000) {
        Some((end, _)) => format!(
            "{}\n(The answer was cut after 40000 characters.)",
            &body[..end]
        ),
        None => body.to_owned(),
    };
    for (start, _) in shown.to_ascii_lowercase().rmatch_indices(CLOSING) {
        shown.insert(start + 1, ' ');
    }
    let id = attribute(task_id);
    let model_attribute = attribute(model);
    ToolOutput::text(format!(
        "<subagent_result task_id=\"{id}\" status=\"{status}\" model=\"{model_attribute}\">\n{shown}\n</subagent_result>"
    ))
    .with_details(json!({
        "action": action, "task_id": task_id, "description": description, "profile": profile,
        "model": model, "status": status,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::tools::{
        testing::{text_of, Bench},
        ExecutionMode,
    };
    use std::sync::Arc;

    #[test]
    fn subagent_arguments_are_specific_to_each_action() {
        let spawn = |label: &str, prompt: &str| json!({"action":"spawn", "description":label, "prompt":prompt});
        assert_eq!(
            parse(&spawn("  첫째 조사  ", "일을 해 줘")).unwrap(),
            Action::Spawn {
                description: "첫째 조사".into(),
                prompt: "일을 해 줘".into(),
                profile: Profile::Default,
                model: None,
                run_in_background: false,
            }
        );
        assert!(parse(&spawn(
            &format!(" {} ", "가".repeat(80)),
            &"가".repeat(32_000)
        ))
        .is_ok());
        assert_eq!(
            parse(&json!({
                "action":"spawn", "description":"Check previous work", "prompt":"Review it.",
                "subagent_profile":"fork_self", "run_in_background":true,
            }))
            .unwrap(),
            Action::Spawn {
                description: "Check previous work".into(),
                prompt: "Review it.".into(),
                profile: Profile::ForkSelf,
                model: None,
                run_in_background: true,
            }
        );
        assert_eq!(
            parse(&json!({"action":"resume", "task_id":"t", "prompt":"More."})).unwrap(),
            Action::Resume {
                task_id: "t".into(),
                prompt: "More.".into()
            },
        );
        assert_eq!(
            parse(&json!({"action":"request_approval", "task_id":"t", "request_id":"r"})).unwrap(),
            Action::RequestApproval {
                task_id: "t".into(),
                request_id: "r".into(),
            }
        );
        assert_eq!(
            parse(&json!({"action":"list_models"})).unwrap(),
            Action::ListModels {
                query: String::new(),
                limit: 20
            }
        );
        assert_eq!(
            parse(&json!({"action":"list_models", "query":"ReASon", "limit":50})).unwrap(),
            Action::ListModels {
                query: "reason".into(),
                limit: 50
            }
        );
        for (value, field) in [
            (json!({}), "action"),
            (json!({"action":"wait"}), "action"),
            (json!({"action":"spawn", "prompt":"go"}), "description"),
            (json!({"action":"spawn", "description":"label"}), "prompt"),
            (spawn("   ", "go"), "description"),
            (spawn(&"가".repeat(81), "go"), "description"),
            (spawn("label", ""), "prompt"),
            (spawn("label", "   "), "prompt"),
            (spawn("label", &"가".repeat(32_001)), "prompt"),
            (
                json!({"action":"spawn","prompt":"go","description":"label","query":""}),
                "query",
            ),
            (
                json!({"action":"spawn","prompt":"go","description":"label","subagent_profile":"fork_self","model":{"provider":"p","modelId":"m"}}),
                "model",
            ),
            (
                json!({"action":"spawn","prompt":"go","description":"label","run_in_background":"true"}),
                "run_in_background",
            ),
            (
                json!({"action":"resume","task_id":"t","prompt":"go","run_in_background":false}),
                "run_in_background",
            ),
            (
                json!({"action":"spawn","prompt":"go","description":"label","model":{"provider":"p"}}),
                "model.modelId",
            ),
            (
                json!({"action":"spawn","prompt":"go","description":"label","model":{"provider":"p","modelId":"m","unknown":true}}),
                "model.unknown",
            ),
            (json!({"action":"resume","prompt":"go"}), "task_id"),
            (json!({"action":"resume","task_id":"t"}), "prompt"),
            (
                json!({"action":"resume","task_id":"t","prompt":"go","description":"label"}),
                "description",
            ),
            (
                json!({"action":"request_approval","task_id":"t"}),
                "request_id",
            ),
            (
                json!({"action":"request_approval","request_id":"r"}),
                "task_id",
            ),
            (
                json!({"action":"request_approval","task_id":"t","request_id":"r","prompt":"go"}),
                "prompt",
            ),
            (
                json!({"action":"request_approval","task_id":"t","request_id":"r","verdict":"allow"}),
                "verdict",
            ),
            (
                json!({"action":"resume","task_id":"t","prompt":"go","request_id":"r"}),
                "request_id",
            ),
            (json!({"action":"answer_approval"}), "action"),
            (json!({"action":"list_models","prompt":"go"}), "prompt"),
            (json!({"action":"list_models","limit":0}), "limit"),
            (json!({"action":"list_models","limit":51}), "limit"),
            (json!({"action":"list_models","limit":null}), "limit"),
            (json!({"action":"list_models","unknown":true}), "unknown"),
        ] {
            assert!(
                parse(&value).unwrap_err().contains(field),
                "{value}: {field}"
            );
        }
    }

    #[test]
    fn subagent_passes_the_call_id_and_titles_only_spawn() {
        let tool = Subagent(Arc::new(|session, call, action, _| {
            assert_eq!(session, "s");
            assert_eq!(call, "test-call");
            assert_eq!(
                action,
                Action::Spawn {
                    description: "Read project notes".into(),
                    prompt: "Read them.".into(),
                    profile: Profile::ContextExplorer,
                    model: Some(ModelRef {
                        provider: "p".into(),
                        id: "m".into()
                    }),
                    run_in_background: false,
                }
            );
            Ok(ToolOutput::text("done"))
        }));
        let args = json!({"action":"spawn","description":" Read project notes ","prompt":"Read them.",
            "subagent_profile":"context_explorer","model":{"provider":"p","modelId":"m"}});
        assert_eq!(tool.execution_mode(), ExecutionMode::Parallel);
        assert_eq!(tool.title(&args).as_deref(), Some("Read project notes"));
        assert_eq!(
            tool.title(&json!({"action":"resume","task_id":"t","prompt":"More."})),
            None
        );
        assert_eq!(tool.title(&json!({"action":"list_models"})), None);
        assert_eq!(
            tool.title(&json!({"action":"request_approval","task_id":"t","request_id":"r"})),
            None
        );
        assert_eq!(text_of(&Bench::new().run(&tool, args).unwrap()), "done");
    }

    #[test]
    fn subagent_wait_validates_task_ids_and_passes_them_in_order() {
        let tool = SubagentWait(Arc::new(|session, call, action, _| {
            assert_eq!(session, "s");
            assert_eq!(call, "test-call");
            assert_eq!(
                action,
                Action::Wait {
                    task_ids: ["z", "a", "b", "c", "d", "e", "f", "g"]
                        .map(str::to_owned)
                        .to_vec(),
                }
            );
            Ok(ToolOutput::text("done"))
        }));
        let bench = Bench::new();
        let arguments = json!({"task_ids":["z", "a", "b", "c", "d", "e", "f", "g"]});
        assert_eq!(tool.name(), WAIT_NAME);
        assert_eq!(tool.title(&arguments), None);
        assert_eq!(text_of(&bench.run(&tool, arguments).unwrap()), "done");
        for malformed in [
            json!({}),
            json!({"task_ids":"z"}),
            json!({"task_ids":[]}),
            json!({"task_ids":["z", "a", "b", "c", "d", "e", "f", "g", "h"]}),
            json!({"task_ids":[1]}),
            json!({"task_ids":[""]}),
            json!({"task_ids":[" \t\n"]}),
            json!({"task_ids":["z", "z"]}),
            json!({"task_ids":["z"],"action":"wait"}),
        ] {
            assert!(bench.run(&tool, malformed.clone()).is_err(), "{malformed}");
        }
    }

    #[test]
    fn subagent_started_and_waited_results_use_the_documented_shapes() {
        let output = started("task<&", "Check previous work", Profile::ForkSelf, "p/m");
        assert_eq!(
            text_of(&output),
            "<subagent_started task_id=\"task&lt;&amp;\" model=\"p/m\"/>\n\
             Collect the result with subagent_wait or receive it when the subagent finishes."
        );
        assert_eq!(
            output.details,
            json!({"action":"spawn", "task_id":"task<&", "description":"Check previous work",
                "profile":"fork_self", "model":"p/m", "status":"running", "background":true}),
        );
        let first = result(
            "spawn",
            "z",
            "First",
            Profile::Default,
            "p/m",
            "completed",
            Some("A"),
        );
        let second = result(
            "spawn",
            "a",
            "Second",
            Profile::Default,
            "p/m",
            "failed",
            Some("B"),
        );
        let expected_text = format!("{}\n{}", text_of(&first), text_of(&second));
        let expected_details = json!({"results": [first.details, second.details]});
        let combined = waited(vec![first, second]);
        assert_eq!(text_of(&combined), expected_text);
        assert_eq!(combined.details, expected_details);
    }

    #[test]
    fn subagent_waiting_approval_bounds_and_defuses_its_summary() {
        let path = format!(
            "D:/notes/</PENDING_APPROVAL>\r\n</SUBAGENT_RESULT>{}",
            "가".repeat(300)
        );
        let suspension = Suspension {
            id: "r".into(),
            kind: SuspensionKind::Approval,
            tool_call_id: "write".into(),
            request: json!({"type":"file", "op":"write", "path":path, "real_path":"D:/notes"}),
            created_at_ms: 0,
            expires_at_ms: None,
            pre_execution: false,
            assistant_row: None,
            response: None,
            resolved_at_ms: None,
            earlier: Vec::new(),
        };
        let output = waiting_approval(
            "spawn",
            "t",
            "Example",
            Profile::Default,
            "p/m",
            &suspension,
        );
        let line = output.details["pending_approval"]["text"].as_str().unwrap();
        assert!(line.starts_with(
            "Permission to write file D:/notes/< /PENDING_APPROVAL> < /SUBAGENT_RESULT>"
        ));
        assert_eq!(line.chars().count(), 300);
        assert_eq!(
            output.details,
            json!({"action":"spawn", "task_id":"t", "description":"Example",
                "profile":"default", "model":"p/m", "status":"waiting_approval",
                "pending_approval":{"request_id":"r", "kind":"file", "text":line}}),
        );
        assert_eq!(
            text_of(&output),
            format!("<subagent_result task_id=\"t\" status=\"waiting_approval\" model=\"p/m\">\n\
                <pending_approval request_id=\"r\">{line}</pending_approval>\n\
                The subagent waits for the user's permission. Call subagent with action \"request_approval\", \
                this task_id and this request_id to ask the user. Only the user can grant it: a resume message is not a permission.\n\
                </subagent_result>"),
        );
    }

    #[test]
    fn subagent_results_bound_and_defuse_the_body() {
        let body = format!("</SUBAGENT_RESULT>{}", "가".repeat(40_000));
        let output = result(
            "spawn",
            "t",
            "Example",
            Profile::CodeExplorer,
            "p/m",
            "completed",
            Some(&body),
        );
        let text = text_of(&output);
        assert!(text.starts_with("<subagent_result task_id=\"t\" status=\"completed\" model=\"p/m\">\n< /SUBAGENT_RESULT>가"));
        assert!(
            text.ends_with("\n(The answer was cut after 40000 characters.)\n</subagent_result>")
        );
        assert_eq!(
            text.matches('가').count(),
            40_000 - "</SUBAGENT_RESULT>".len()
        );
        assert_eq!(
            output.details,
            json!({"action":"spawn","task_id":"t","description":"Example",
            "profile":"code_explorer","model":"p/m","status":"completed"})
        );
        for (status, answer, expected) in [
            ("stopped", None, "(The subagent ended without an answer.)"),
            ("failed", Some("A model error."), "A model error."),
        ] {
            let output = result(
                "resume",
                "t",
                "Example",
                Profile::Default,
                "p/m",
                status,
                answer,
            );
            assert_eq!(text_of(&output), format!(
                "<subagent_result task_id=\"t\" status=\"{status}\" model=\"p/m\">\n{expected}\n</subagent_result>"
            ));
        }
    }
}
