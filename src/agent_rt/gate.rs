//! Asking the user in the middle of a run (docs/CEF_R4_PERMISSIONS.md, 3
//! to 6): an approval for something the permission evaluator asks about,
//! the final confirmation of an action and the questions of the model.
//!
//! All three are a *suspension* of the session. It is made inside a tool
//! call, which waits until the user answers; the answer is stored with it
//! in `session.json`. Nothing here has a timer: a wait ends with an answer
//! or with the stop of the run.

use super::paths::without_verbatim;
use super::permission::{
    denial_message, BrowserAction, DenySource, FileOp, PermissionConfig, PermissionEvaluator,
    PermissionRequest, Rule, Verdict, MCP_TOOL_PREFIX,
};
use super::session::{Suspension, SuspensionKind};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// A tool call asks while the session already waits for another answer.
pub const SUSPENSION_CONFLICT: &str = "Suspension conflict";
/// What a wait for an approval ends with when the run is stopped.
pub const APPROVAL_STOPPED: &str = "Approval expired or execution stopped.";
/// What a question or a confirmation that still waits is refused with when
/// the user stops the run, and when the conversation goes away.
pub const INTERRUPTED_BY_USER: &str = "Session interrupted by user.";
pub const SESSION_ABORTED: &str = "Session aborted.";
/// The result of a tool call that waited for an approval in the middle of
/// its work when the application stopped.
pub const NOT_REPLAYED: &str = "The tool was interrupted during execution while waiting for \
    permission. It was not replayed because earlier effects may already have occurred. Inspect \
    the current state before planning another action.";
/// The result of the other calls of that message: they have no result and
/// are not run again.
pub const NO_RESULT_AFTER_RESTART: &str = "This tool call had no result when the application \
    restarted. Whether it ran is unknown: check the current state before trying it again.";

/// The result of a tool call that was not finished when the application
/// closed and is not run again after the restart.
pub const NOT_RUN_AFTER_RESTART: &str = "The app was restarted before this tool call reported a result. Whether it ran, partly ran or never started is unknown: check the current state before you try it again.";
/// Why a session could not be taken up again after its restarts.
pub const RESUME_GIVEN_UP: &str = "앱을 세 번 다시 시작하는 동안 실행을 이어 가지 못했습니다.";

/// The most characters of the instructions a user sends instead of a
/// confirmation, and of one answer to a question.
pub const MAX_ANSWER_CHARS: usize = 8_000;

/// What an approval is asked for, as it is stored and shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ApprovalRequest {
    File {
        op: FileOp,
        /// The path as the model wrote it out.
        path: String,
        /// Where the file really is: its folder is what "do not ask again"
        /// remembers.
        real_path: String,
    },
    Tool {
        name: String,
        /// One line about the call for the user.
        title: String,
        /// The arguments as JSON text. For an MCP tool: indented, and cut
        /// to [`MCP_ARGS_MAX_CHARS`].
        args: String,
        /// `args` is only the beginning of the arguments.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        args_truncated: bool,
    },
    Browser {
        action: BrowserAction,
        url: String,
    },
    Network {
        url: String,
    },
}

/// The most characters of the arguments of an MCP call an approval shows.
pub const MCP_ARGS_MAX_CHARS: usize = 4_000;

/// The arguments of a call for a person to read: indented, cut to
/// [`MCP_ARGS_MAX_CHARS`]. `true` when they were cut.
fn shown_arguments(args: &Value) -> (String, bool) {
    let text = serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string());
    if text.chars().count() <= MCP_ARGS_MAX_CHARS {
        return (text, false);
    }
    (text.chars().take(MCP_ARGS_MAX_CHARS).collect(), true)
}

impl ApprovalRequest {
    /// The request of a permission check. `shown` is the path of a file as
    /// the model sees it and `title` the line of a tool call for the user.
    pub fn of(request: &PermissionRequest<'_>, shown: &Path, title: Option<&str>) -> Option<Self> {
        Some(match request {
            PermissionRequest::File { op, path } => Self::File {
                op: *op,
                path: shown.to_string_lossy().into_owned(),
                real_path: without_verbatim(path).to_string_lossy().into_owned(),
            },
            PermissionRequest::Tool { name, args } => {
                let (args, args_truncated) = if name.starts_with(MCP_TOOL_PREFIX) {
                    shown_arguments(args)
                } else {
                    (args.to_string(), false)
                };
                Self::Tool {
                    name: (*name).to_owned(),
                    title: title
                        .map(str::trim)
                        .filter(|title| !title.is_empty())
                        .unwrap_or(name)
                        .to_owned(),
                    args,
                    args_truncated,
                }
            }
            PermissionRequest::Browser { action, url } => Self::Browser {
                action: *action,
                url: (*url).to_owned(),
            },
            PermissionRequest::Network { url } => Self::Network {
                url: (*url).to_owned(),
            },
            PermissionRequest::Computer => return None,
        })
    }
}

/// How a permission check ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Permit {
    /// The text the request is refused with; `None` when it may go on.
    pub denied: Option<String>,
    /// How long the user took to answer. A tool with a time limit of its
    /// own does not count this time.
    pub waited: Duration,
}

impl Permit {
    pub fn allowed() -> Self {
        Self {
            denied: None,
            waited: Duration::ZERO,
        }
    }

    pub fn denied(text: impl Into<String>) -> Self {
        Self {
            denied: Some(text.into()),
            waited: Duration::ZERO,
        }
    }
}

/// How a tool call reaches the user of its session.
pub trait UserGate: Send + Sync {
    /// Has this session read an enabled skill declaring this page reader?
    fn allows_skill_script(&self, _skill: &str, _script: &str, _page_url: &str) -> bool {
        false
    }

    /// The permission evaluator of the session as it stands now.
    fn evaluator(&self) -> Arc<PermissionEvaluator>;

    /// Judges a request. What the evaluator asks about waits for the user
    /// here; in a run that cannot ask it is refused by policy.
    fn permit(&self, request: &PermissionRequest<'_>, shown: &Path) -> Permit;

    /// Stops the tool call until the user has answered. `Err` is the text
    /// the call ends with instead.
    fn ask(&self, kind: SuspensionKind, request: Value) -> Result<Value, String>;
}

/// A gate with nobody behind it: what would be asked is refused by policy.
pub struct ClosedGate(pub Arc<PermissionEvaluator>);

impl UserGate for ClosedGate {
    fn evaluator(&self) -> Arc<PermissionEvaluator> {
        Arc::clone(&self.0)
    }

    fn permit(&self, request: &PermissionRequest<'_>, shown: &Path) -> Permit {
        match self.0.decide(request) {
            Verdict::Deny { source } => Permit::denied(denial_message(request, shown, source)),
            _ => Permit::allowed(),
        }
    }

    fn ask(&self, _kind: SuspensionKind, _request: Value) -> Result<Value, String> {
        Err(NOBODY_TO_ASK.into())
    }
}

/// What a question ends with in a run nobody watches. The tools that ask
/// are not registered in such a run, so a model does not get to see this.
pub const NOBODY_TO_ASK: &str = "Nobody can be asked in this run.";

/// The text a request is refused with when a run cannot ask.
pub fn cannot_ask(request: &PermissionRequest<'_>, shown: &Path) -> String {
    denial_message(request, shown, DenySource::Policy)
}

fn field<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name).and_then(Value::as_str)
}

fn answer_text(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?.trim();
    (!text.is_empty() && text.chars().count() <= MAX_ANSWER_CHARS).then(|| text.to_owned())
}

/// Checks the answer of the user to a suspension and returns it in the
/// form it is stored in (docs/CEF_R4_PERMISSIONS.md, 6.2):
///
/// - approval: `{verdict: "allow" | "deny", always}`
/// - confirmation: `{verdict: "confirm" | "cancel", instruction?}`
/// - questions: `{answers: [{header, answer}]}`, one for every question
pub fn check_response(suspension: &Suspension, response: &Value) -> Result<Value, String> {
    let invalid = |what: &str| Err(format!("The answer is not valid: {what}."));
    if !response.is_object() {
        return invalid("it must be an object");
    }
    match suspension.kind {
        SuspensionKind::Approval => {
            let verdict = match field(response, "verdict") {
                Some(verdict @ ("allow" | "deny")) => verdict,
                _ => return invalid("verdict must be allow or deny"),
            };
            if suspension.request.get("subagent").is_some() {
                return Ok(json!({"verdict": verdict, "always": false}));
            }
            let always = match response.get("always") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(always)) => *always,
                Some(_) => return invalid("always must be true or false"),
            };
            Ok(json!({"verdict": verdict, "always": always}))
        }
        SuspensionKind::ActionConfirmation => match field(response, "verdict") {
            Some("confirm") => Ok(json!({"verdict": "confirm"})),
            Some("cancel") => match response.get("instruction") {
                None | Some(Value::Null) => Ok(json!({"verdict": "cancel"})),
                Some(Value::String(text)) if text.trim().is_empty() => {
                    Ok(json!({"verdict": "cancel"}))
                }
                instruction => match answer_text(instruction) {
                    Some(text) => Ok(json!({"verdict": "cancel", "instruction": text})),
                    None => invalid("instruction must be a text of at most 8,000 characters"),
                },
            },
            _ => invalid("verdict must be confirm or cancel"),
        },
        SuspensionKind::AskUserQuestion => {
            let questions = suspension.request["questions"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let Some(answers) = response.get("answers").and_then(Value::as_array) else {
                return invalid("answers must be a list");
            };
            if answers.len() != questions.len() {
                return invalid("there must be one answer for every question");
            }
            let mut checked = Vec::with_capacity(answers.len());
            for (question, answer) in questions.iter().zip(answers) {
                let header = field(question, "header").unwrap_or_default();
                if field(answer, "header") != Some(header) {
                    return invalid("the answers must name the questions in their order");
                }
                let Some(text) = answer_text(answer.get("answer")) else {
                    return invalid("an answer must be a text of 1 to 8,000 characters");
                };
                checked.push(json!({"header": header, "answer": text}));
            }
            Ok(json!({ "answers": checked }))
        }
    }
}

/// "Do not ask again": puts the answer to an approval into the permission
/// settings of the session (docs/CEF_R4_PERMISSIONS.md, 4). An allowed file
/// adds its folder to the folders the session reads or writes; a refused
/// file is not remembered. Any other request becomes an approved rule when
/// it was allowed and a deny rule when it was refused. Returns whether the
/// settings changed.
pub fn remember(
    permission: &mut PermissionConfig,
    suspension: &Suspension,
    response: &Value,
) -> bool {
    if suspension.kind != SuspensionKind::Approval
        || suspension.request.get("subagent").is_some()
        || response["always"] != true
    {
        return false;
    }
    let allowed = response["verdict"] == "allow";
    let Ok(request) = serde_json::from_value::<ApprovalRequest>(suspension.request.clone()) else {
        return false;
    };
    match request {
        ApprovalRequest::File { op, real_path, .. } => {
            let folder = Path::new(&real_path).parent().filter(|_| allowed);
            folder.is_some_and(|folder| permission.remember_folder(op, folder))
        }
        ApprovalRequest::Tool { name, .. } => permission.remember_rule(allowed, Rule::tool(name)),
        ApprovalRequest::Browser { action, url } => permission.remember_rule(
            allowed,
            Rule::Browser {
                action: Some(action),
                url: Some(url),
            },
        ),
        ApprovalRequest::Network { url } => {
            permission.remember_rule(allowed, Rule::Network { url })
        }
    }
}

/// A suspension that waits for its answer, as a screen gets it
/// (docs/CEF_R4_PERMISSIONS.md, 8). `None` for one that was answered.
pub fn suspension_view(suspension: &Suspension) -> Option<Value> {
    if suspension.is_resolved() {
        return None;
    }
    let mut view = Map::new();
    view.insert("id".into(), json!(suspension.id));
    view.insert("kind".into(), json!(suspension.kind));
    view.insert("tool_call_id".into(), json!(suspension.tool_call_id));
    view.insert("created_at_ms".into(), json!(suspension.created_at_ms));
    match suspension.kind {
        SuspensionKind::Approval => {
            // Where the file really is stays with the runtime.
            let mut request = suspension.request.clone();
            if let Some(fields) = request.as_object_mut() {
                fields.remove("real_path");
            }
            view.insert("request".into(), request);
            // A forwarded subagent approval applies to one call.
            view.insert(
                "can_remember".into(),
                json!(suspension.request.get("subagent").is_none()),
            );
        }
        SuspensionKind::ActionConfirmation => {
            for name in ["title", "message", "artifact"] {
                if let Some(value) = suspension
                    .request
                    .get(name)
                    .filter(|value| !value.is_null())
                {
                    view.insert(name.into(), value.clone());
                }
            }
        }
        SuspensionKind::AskUserQuestion => {
            view.insert(
                "questions".into(),
                suspension
                    .request
                    .get("questions")
                    .cloned()
                    .unwrap_or_else(|| json!([])),
            );
        }
    }
    Some(Value::Object(view))
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    /// A gate whose user is the test: every question the evaluator asks is
    /// answered from a list, after a wait.
    pub(crate) struct AnsweringGate {
        pub evaluator: Mutex<Arc<PermissionEvaluator>>,
        /// (allow, how long the user takes)
        pub answers: Mutex<VecDeque<(bool, Duration)>>,
        /// What was asked, as the approval card would show it.
        pub asked: Mutex<Vec<Value>>,
    }

    impl AnsweringGate {
        pub(crate) fn new(evaluator: PermissionEvaluator) -> Self {
            Self {
                evaluator: Mutex::new(Arc::new(evaluator)),
                answers: Mutex::new(VecDeque::new()),
                asked: Mutex::new(Vec::new()),
            }
        }

        pub(crate) fn answer(&self, allow: bool, after: Duration) {
            self.answers.lock().unwrap().push_back((allow, after));
        }

        pub(crate) fn asked(&self) -> Vec<Value> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl UserGate for AnsweringGate {
        fn evaluator(&self) -> Arc<PermissionEvaluator> {
            Arc::clone(&self.evaluator.lock().unwrap())
        }

        fn permit(&self, request: &PermissionRequest<'_>, shown: &Path) -> Permit {
            let evaluator = self.evaluator();
            match evaluator.evaluate(request) {
                Verdict::Allow => Permit::allowed(),
                Verdict::Deny { source } => Permit::denied(denial_message(request, shown, source)),
                Verdict::Ask => {
                    let Some((allow, after)) = self.answers.lock().unwrap().pop_front() else {
                        return Permit::denied(cannot_ask(request, shown));
                    };
                    self.asked.lock().unwrap().push(
                        serde_json::to_value(ApprovalRequest::of(request, shown, None)).unwrap(),
                    );
                    std::thread::sleep(after);
                    Permit {
                        denied: (!allow).then(|| denial_message(request, shown, DenySource::User)),
                        waited: after,
                    }
                }
            }
        }

        fn ask(&self, _kind: SuspensionKind, _request: Value) -> Result<Value, String> {
            Err(NOBODY_TO_ASK.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::permission::{FileRoots, PermissionRules, RuleDefault};
    use crate::agent_rt::session::PermissionMode;

    fn suspension(kind: SuspensionKind, request: Value) -> Suspension {
        Suspension {
            id: "w1".into(),
            kind,
            tool_call_id: "c1".into(),
            request,
            created_at_ms: 1_000,
            expires_at_ms: None,
            pre_execution: false,
            assistant_row: None,
            response: None,
            resolved_at_ms: None,
            earlier: Vec::new(),
        }
    }

    fn approval(request: Value) -> Suspension {
        suspension(SuspensionKind::Approval, request)
    }

    #[test]
    fn a_request_is_stored_and_shown_by_its_type() {
        let args = json!({"path": "a.txt"});
        let real = Path::new("D:\\data\\Out\\a.txt");
        let cases = [
            (
                PermissionRequest::File {
                    op: FileOp::Write,
                    path: real,
                },
                json!({"type": "file", "op": "write", "path": "D:\\data\\out\\a.txt",
                    "real_path": "D:\\data\\Out\\a.txt"}),
                json!({"type": "file", "op": "write", "path": "D:\\data\\out\\a.txt"}),
            ),
            (
                PermissionRequest::Tool {
                    name: "read_file",
                    args: &args,
                },
                json!({"type": "tool", "name": "read_file", "title": "a.txt",
                    "args": "{\"path\":\"a.txt\"}"}),
                json!({"type": "tool", "name": "read_file", "title": "a.txt",
                    "args": "{\"path\":\"a.txt\"}"}),
            ),
            (
                PermissionRequest::Browser {
                    action: BrowserAction::Modify,
                    url: "https://shop.example/cart",
                },
                json!({"type": "browser", "action": "modify", "url": "https://shop.example/cart"}),
                json!({"type": "browser", "action": "modify", "url": "https://shop.example/cart"}),
            ),
            (
                PermissionRequest::Network {
                    url: "https://api.example/v1",
                },
                json!({"type": "network", "url": "https://api.example/v1"}),
                json!({"type": "network", "url": "https://api.example/v1"}),
            ),
        ];
        for (request, stored, shown) in cases {
            let made =
                ApprovalRequest::of(&request, Path::new("D:\\data\\out\\a.txt"), Some(" a.txt "))
                    .unwrap();
            assert_eq!(serde_json::to_value(&made).unwrap(), stored);
            assert_eq!(
                suspension_view(&approval(stored)).unwrap(),
                json!({"id": "w1", "kind": "approval", "tool_call_id": "c1",
                    "created_at_ms": 1_000, "request": shown, "can_remember": true})
            );
        }
        // A tool without a line of its own is named by its name.
        assert_eq!(
            ApprovalRequest::of(
                &PermissionRequest::Tool {
                    name: "get_time",
                    args: &json!({})
                },
                Path::new(""),
                None
            ),
            Some(ApprovalRequest::Tool {
                name: "get_time".into(),
                title: "get_time".into(),
                args: "{}".into(),
                args_truncated: false
            })
        );
        assert_eq!(
            ApprovalRequest::of(&PermissionRequest::Computer, Path::new(""), None),
            None
        );
    }

    #[test]
    fn a_confirmation_and_questions_are_shown_with_their_own_fields() {
        let confirm = suspension(
            SuspensionKind::ActionConfirmation,
            json!({"title": "Send the mail", "message": "To a@example.com",
                "artifact": {"type": "screenshot", "path": "tmp/mail.png", "alt": "draft"}}),
        );
        assert_eq!(
            suspension_view(&confirm).unwrap(),
            json!({"id": "w1", "kind": "action-confirmation", "tool_call_id": "c1",
                "created_at_ms": 1_000, "title": "Send the mail", "message": "To a@example.com",
                "artifact": {"type": "screenshot", "path": "tmp/mail.png", "alt": "draft"}})
        );
        let bare = suspension(
            SuspensionKind::ActionConfirmation,
            json!({"title": "Delete", "message": "3 files"}),
        );
        assert_eq!(suspension_view(&bare).unwrap().get("artifact"), None);
        let questions = json!([{"question": "Which one?", "header": "Pick", "multiple": false,
            "options": [{"label": "A", "description": "first"}]}]);
        let asked = suspension(
            SuspensionKind::AskUserQuestion,
            json!({ "questions": questions }),
        );
        assert_eq!(
            suspension_view(&asked).unwrap(),
            json!({"id": "w1", "kind": "ask-user-question", "tool_call_id": "c1",
                "created_at_ms": 1_000, "questions": questions})
        );
        // An answered one is gone from the screen.
        let mut answered = asked;
        answered.response = Some(json!({"answers": [{"header": "Pick", "answer": "A"}]}));
        answered.resolved_at_ms = Some(2_000);
        assert_eq!(suspension_view(&answered), None);
    }

    #[test]
    fn a_forwarded_subagent_approval_is_never_remembered() {
        let metadata = json!({"task_id": "child", "description": "Read notes"});
        let wait = approval(json!({
            "type": "tool", "name": "bash", "title": "bash", "args": "{}", "subagent": metadata,
        }));
        let view = suspension_view(&wait).unwrap();
        assert_eq!(view["can_remember"], false);
        assert_eq!(view["request"]["subagent"], metadata);
        let response = json!({"verdict": "allow", "always": true});
        assert_eq!(
            check_response(&wait, &response).unwrap(),
            json!({"verdict": "allow", "always": false})
        );
        let mut permission = PermissionConfig::default();
        assert!(!remember(&mut permission, &wait, &response));
    }

    #[test]
    fn an_answer_is_checked_against_the_kind_of_the_suspension() {
        let wait = approval(json!({"type": "tool", "name": "bash", "title": "bash", "args": "{}"}));
        assert_eq!(
            check_response(&wait, &json!({"verdict": "allow", "always": true})).unwrap(),
            json!({"verdict": "allow", "always": true})
        );
        assert_eq!(
            check_response(&wait, &json!({"verdict": "deny"})).unwrap(),
            json!({"verdict": "deny", "always": false})
        );
        for bad in [
            json!({"verdict": "confirm"}),
            json!({"verdict": "allow", "always": "yes"}),
            json!({"always": true}),
            json!("allow"),
            json!(null),
        ] {
            assert!(check_response(&wait, &bad).is_err(), "{bad}");
        }

        let confirm = suspension(
            SuspensionKind::ActionConfirmation,
            json!({"title": "t", "message": "m"}),
        );
        assert_eq!(
            check_response(&confirm, &json!({"verdict": "confirm", "instruction": "x"})).unwrap(),
            json!({"verdict": "confirm"})
        );
        assert_eq!(
            check_response(&confirm, &json!({"verdict": "cancel"})).unwrap(),
            json!({"verdict": "cancel"})
        );
        assert_eq!(
            check_response(&confirm, &json!({"verdict": "cancel", "instruction": "  "})).unwrap(),
            json!({"verdict": "cancel"})
        );
        assert_eq!(
            check_response(
                &confirm,
                &json!({"verdict": "cancel", "instruction": " 받는 사람을 바꿔 줘 "})
            )
            .unwrap(),
            json!({"verdict": "cancel", "instruction": "받는 사람을 바꿔 줘"})
        );
        for bad in [
            json!({"verdict": "allow"}),
            json!({"verdict": "cancel", "instruction": 3}),
            json!({"verdict": "cancel", "instruction": "가".repeat(MAX_ANSWER_CHARS + 1)}),
        ] {
            assert!(check_response(&confirm, &bad).is_err(), "{bad}");
        }

        let asked = suspension(
            SuspensionKind::AskUserQuestion,
            json!({"questions": [
                {"question": "Which?", "header": "Pick", "multiple": false, "options": []},
                {"question": "And?", "header": "More", "multiple": true, "options": []}]}),
        );
        assert_eq!(
            check_response(
                &asked,
                &json!({"answers": [{"header": "Pick", "answer": " A "},
                    {"header": "More", "answer": "custom: 둘 다", "extra": 1}]})
            )
            .unwrap(),
            json!({"answers": [{"header": "Pick", "answer": "A"},
                {"header": "More", "answer": "custom: 둘 다"}]})
        );
        for bad in [
            json!({"answers": [{"header": "Pick", "answer": "A"}]}),
            json!({"answers": [{"header": "More", "answer": "A"}, {"header": "Pick", "answer": "B"}]}),
            json!({"answers": [{"header": "Pick", "answer": ""}, {"header": "More", "answer": "B"}]}),
            json!({"answers": [{"header": "Pick", "answer": 1}, {"header": "More", "answer": "B"}]}),
            json!({"answers": "A"}),
            json!({}),
        ] {
            assert!(check_response(&asked, &bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn do_not_ask_again_remembers_a_folder_or_the_request_itself() {
        let always = |verdict: &str| json!({"verdict": verdict, "always": true});
        let file = |op: &str| {
            approval(json!({"type": "file", "op": op, "path": "D:\\out\\a.txt",
                "real_path": "D:\\Real\\Out\\a.txt"}))
        };
        let mut permission = PermissionConfig::default();
        // Without the checkbox nothing is remembered.
        assert!(!remember(
            &mut permission,
            &file("write"),
            &json!({"verdict": "allow", "always": false})
        ));
        // A refused file is not remembered either.
        assert!(!remember(&mut permission, &file("write"), &always("deny")));
        assert!(permission.is_empty());

        // An allowed file: its folder, by what was asked for.
        assert!(remember(&mut permission, &file("write"), &always("allow")));
        assert!(!remember(&mut permission, &file("write"), &always("allow")));
        assert_eq!(permission.file.writable_roots, ["D:\\Real\\Out"]);
        assert!(permission.file.readable_roots.is_empty());
        assert!(remember(&mut permission, &file("read"), &always("allow")));
        assert_eq!(permission.file.readable_roots, ["D:\\Real\\Out"]);

        // A tool, an address in the browser and one on the network.
        let tool =
            approval(json!({"type": "tool", "name": "webfetch", "title": "t", "args": "{}"}));
        let browser = approval(
            json!({"type": "browser", "action": "modify", "url": "https://shop.example/cart"}),
        );
        let network = approval(json!({"type": "network", "url": "https://api.example/v1"}));
        assert!(remember(&mut permission, &tool, &always("allow")));
        assert!(remember(&mut permission, &browser, &always("allow")));
        assert!(remember(&mut permission, &network, &always("deny")));
        assert_eq!(
            permission.rules.approved,
            [
                Rule::tool("webfetch"),
                Rule::Browser {
                    action: Some(BrowserAction::Modify),
                    url: Some("https://shop.example/cart".into())
                }
            ]
        );
        assert_eq!(
            permission.rules.deny,
            [Rule::Network {
                url: "https://api.example/v1".into()
            }]
        );
        // A refusal is remembered as well.
        assert!(remember(&mut permission, &tool, &always("deny")));
        assert_eq!(permission.rules.deny.len(), 2);
        // Only an approval is remembered.
        let confirm = suspension(
            SuspensionKind::ActionConfirmation,
            json!({"title": "t", "message": "m"}),
        );
        let before = permission.clone();
        assert!(!remember(
            &mut permission,
            &confirm,
            &json!({"verdict": "confirm", "always": true})
        ));
        assert_eq!(permission, before);
    }

    #[test]
    fn a_closed_gate_refuses_what_would_be_asked_by_policy() {
        let roots = FileRoots {
            account_root: "D:\\none\\ai".into(),
            session_dir: "D:\\none\\ai\\sessions\\s".into(),
            cwd: "D:\\none\\ai\\home".into(),
            ..FileRoots::default()
        };
        let rules = PermissionRules {
            ask: vec![Rule::tool("webfetch")],
            deny: vec![Rule::tool("bash")],
            default: Some(RuleDefault::Allow),
            ..PermissionRules::default()
        };
        let gate = ClosedGate(Arc::new(PermissionEvaluator::new(
            PermissionMode::Guard,
            &roots,
            rules,
        )));
        let args = json!({});
        let tool = |name: &'static str| {
            gate.permit(
                &PermissionRequest::Tool { name, args: &args },
                Path::new(""),
            )
        };
        assert_eq!(tool("get_time"), Permit::allowed());
        assert_eq!(
            tool("webfetch").denied.as_deref(),
            Some("Permission denied: tool 'webfetch' usage is blocked by policy")
        );
        assert_eq!(
            tool("bash").denied.as_deref(),
            Some("Permission denied: tool 'bash' usage is blocked by rule")
        );
        assert_eq!(
            gate.ask(SuspensionKind::AskUserQuestion, json!({})),
            Err(NOBODY_TO_ASK.to_owned())
        );
    }
}
