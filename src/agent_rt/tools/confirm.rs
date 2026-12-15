//! `request_action_confirmation`: the final confirmation of an action
//! (docs/CEF_R4_PERMISSIONS.md, 5). The model calls it by itself before an
//! action that cannot be taken back; nothing intercepts a click or a
//! submission.

use super::{ExecutionMode, Tool, ToolContext, ToolOutput};
use crate::agent_rt::browser::output::image_format;
use crate::agent_rt::paths::{self, session_relative};
use crate::agent_rt::session::{SuspensionKind, SESSION_SUBDIRS};
use serde_json::{json, Map, Value};
use std::fs::File;
use std::io::Read;

pub const REQUEST_ACTION_CONFIRMATION: &str = "request_action_confirmation";
/// What the call is refused with when its message has other tool calls.
pub const MUST_BE_CALLED_ALONE: &str = "request_action_confirmation must be called alone";
pub const CONFIRMED: &str = "User confirmed the action";
pub const NOT_CONFIRMED: &str = "User did not confirm. Do not perform the proposed action.";
pub const INSTRUCTIONS_INSTEAD: &str =
    "User did not confirm and replied with instructions instead. Follow them:";
/// The artifact type that is an image of the session folder.
const SCREENSHOT: &str = "screenshot";
/// The most bytes of an artifact of another type, as JSON text.
const MAX_ARTIFACT_BYTES: usize = 64 * 1024;

const DESCRIPTION: &str = "Ask the user to confirm an action before you carry it out, and wait \
    for the answer. Call it alone: it must be the only tool call of its turn. Give a short \
    title, a message that says exactly what will happen, and when you can an artifact the user \
    can check, such as a screenshot of the prepared state: {\"type\": \"screenshot\", \"path\": \
    \"tmp/review.png\", \"alt\": \"...\", \"caption\": \"...\"} with a path inside the session \
    folder. The result says whether the user confirmed, declined, or sent instructions instead.";

pub struct RequestActionConfirmation;

/// The artifact of a call as it is stored and shown. A screenshot is named
/// by its path relative to the session folder and must be an image file in
/// `artifacts`, `tmp` or `attachments`; an artifact of any other type is
/// passed on as it is.
fn artifact(arguments: &Value, context: &ToolContext<'_>) -> Result<Option<Value>, String> {
    let Some(given) = arguments.get("artifact").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let kind = given["type"].as_str().unwrap_or_default();
    if kind != SCREENSHOT {
        if given.to_string().len() > MAX_ARTIFACT_BYTES {
            return Err("The artifact is too large to show. Leave out what is not needed.".into());
        }
        return Ok(Some(given.clone()));
    }
    let Some(raw) = given["path"]
        .as_str()
        .filter(|path| !path.trim().is_empty())
    else {
        return Err(
            "A screenshot artifact needs `path`: an image file in the session folder.".into(),
        );
    };
    let resolved = paths::resolve(raw, context.session_dir, context.cwd, context.home)
        .map_err(|error| error.to_string())?;
    let relative = session_relative(&resolved.real, context.session_dir).filter(|relative| {
        let first = relative.split('/').next().unwrap_or_default();
        relative.contains('/') && SESSION_SUBDIRS.contains(&first)
    });
    let Some(relative) = relative else {
        return Err(format!(
            "The screenshot \"{raw}\" is not in the session folder. Save it below tmp/ or \
             artifacts/ first."
        ));
    };
    let mut head = [0u8; 16];
    let read = File::open(&resolved.real).and_then(|mut file| file.read(&mut head));
    match read {
        Ok(count) if image_format(&head[..count]).is_some() => {}
        Ok(_) => {
            return Err(format!(
                "The screenshot \"{raw}\" is not an image (png, jpeg, gif or webp)."
            ))
        }
        Err(error) => {
            return Err(format!(
                "The screenshot \"{raw}\" could not be read: {error}"
            ))
        }
    }
    let mut shown = Map::new();
    shown.insert("type".into(), json!(SCREENSHOT));
    shown.insert("path".into(), json!(relative));
    for name in ["alt", "caption"] {
        if let Some(text) = given[name]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            shown.insert(name.into(), json!(text));
        }
    }
    Ok(Some(Value::Object(shown)))
}

/// The text the model gets for the answer of the user.
pub fn answer_text(title: &str, response: &Value) -> String {
    if response["verdict"] == "confirm" {
        return format!("{CONFIRMED}: {title}");
    }
    match response["instruction"].as_str() {
        Some(instruction) => format!("{INSTRUCTIONS_INSTEAD} {instruction}"),
        None => NOT_CONFIRMED.to_owned(),
    }
}

impl Tool for RequestActionConfirmation {
    fn name(&self) -> &str {
        REQUEST_ACTION_CONFIRMATION
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "title": {
                    "type": "string", "minLength": 1, "maxLength": 200,
                    "description": "The action in a few words, in the language of the user."
                },
                "message": {
                    "type": "string", "minLength": 1, "maxLength": 4000,
                    "description": "What exactly will happen: to whom, how much, with what content."
                },
                "artifact": {
                    "type": "object",
                    "description": "Something the user can check before confirming.",
                    "properties": {
                        "type": {
                            "type": "string", "minLength": 1,
                            "description": "screenshot, or the name of a draft type."
                        },
                        "path": {
                            "type": "string",
                            "description": "For a screenshot: the image file in the session folder."
                        },
                        "data": {"description": "For any other type: the content to show."},
                        "alt": {"type": "string", "description": "What the image shows."},
                        "caption": {"type": "string", "description": "A line below the artifact."}
                    },
                    "required": ["type"],
                    "additionalProperties": false
                }
            },
            "required": ["title", "message"],
            "additionalProperties": false
        })
    }

    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Sequential
    }

    fn title(&self, arguments: &Value) -> Option<String> {
        arguments["title"].as_str().map(str::to_owned)
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let title = arguments["title"].as_str().unwrap_or_default().trim();
        let message = arguments["message"].as_str().unwrap_or_default().trim();
        if title.is_empty() || message.is_empty() {
            return Err("A confirmation needs a title and a message.".into());
        }
        let mut request = json!({"title": title, "message": message});
        if let Some(artifact) = artifact(arguments, context)? {
            request["artifact"] = artifact;
        }
        let response = context
            .gate
            .ask(SuspensionKind::ActionConfirmation, request)?;
        Ok(ToolOutput::text(answer_text(title, &response))
            .with_details(json!({"verdict": response["verdict"]})))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::browser::fake::PNG;
    use crate::agent_rt::tools::schema;
    use crate::agent_rt::tools::testing::Bench;
    use std::fs;

    #[test]
    fn the_result_says_what_the_user_answered() {
        assert_eq!(
            answer_text("메일 보내기", &json!({"verdict": "confirm"})),
            "User confirmed the action: 메일 보내기"
        );
        assert_eq!(
            answer_text("메일 보내기", &json!({"verdict": "cancel"})),
            "User did not confirm. Do not perform the proposed action."
        );
        assert_eq!(
            answer_text(
                "메일 보내기",
                &json!({"verdict": "cancel", "instruction": "받는 사람을 바꿔 줘"})
            ),
            "User did not confirm and replied with instructions instead. Follow them: \
             받는 사람을 바꿔 줘"
        );
    }

    #[test]
    fn a_screenshot_artifact_is_an_image_of_the_session_folder() {
        let bench = Bench::new();
        fs::write(bench.session.join("tmp").join("shot.png"), PNG).unwrap();
        fs::write(bench.session.join("tmp").join("note.txt"), b"text").unwrap();
        fs::write(bench.session.join("root.png"), PNG).unwrap();
        fs::write(bench.cwd.join("outside.png"), PNG).unwrap();
        let context = bench.context();
        let made = |given: Value| artifact(&json!({ "artifact": given }), &context);
        assert_eq!(artifact(&json!({}), &context), Ok(None));
        assert_eq!(artifact(&json!({"artifact": null}), &context), Ok(None));
        // The path is written relative to the session folder, whatever way
        // the model named the file.
        let absolute = bench.session.join("tmp").join("shot.png");
        for path in ["tmp/shot.png", "tmp\\shot.png", absolute.to_str().unwrap()] {
            assert_eq!(
                made(json!({"type": "screenshot", "path": path, "alt": " 초안 ", "caption": ""})),
                Ok(Some(
                    json!({"type": "screenshot", "path": "tmp/shot.png", "alt": "초안"})
                )),
                "{path}"
            );
        }
        let beside = bench.session.join("root.png");
        for (path, problem) in [
            ("tmp/missing.png", "could not be read"),
            ("tmp/note.txt", "is not an image"),
            // Only files of the three folders a screen can read from.
            ("tmp", "is not in the session folder"),
            (beside.to_str().unwrap(), "is not in the session folder"),
            ("outside.png", "is not in the session folder"),
            ("tmp/../../x.png", "escapes the session directory"),
        ] {
            let error = made(json!({"type": "screenshot", "path": path})).unwrap_err();
            assert!(error.contains(problem), "{path}: {error}");
        }
        assert!(made(json!({"type": "screenshot"}))
            .unwrap_err()
            .contains("needs `path`"));
        // An artifact of another type is passed on as it is.
        let draft = json!({"type": "gmail-draft", "data": {"to": "a@example.com", "body": "안녕"}});
        assert_eq!(made(draft.clone()), Ok(Some(draft)));
        assert!(made(json!({"type": "blob", "data": "x".repeat(MAX_ARTIFACT_BYTES)})).is_err());
    }

    #[test]
    fn the_schema_asks_for_a_title_and_a_message() {
        let tool = RequestActionConfirmation;
        assert_eq!(tool.execution_mode(), ExecutionMode::Sequential);
        assert_eq!(
            tool.title(&json!({"title": "결제", "message": "m"}))
                .as_deref(),
            Some("결제")
        );
        let check =
            |arguments: Value| schema::validate(tool.name(), &tool.parameters(), &arguments);
        assert!(check(json!({"title": "t", "message": "m"})).is_ok());
        assert!(check(json!({"title": "t", "message": "m",
            "artifact": {"type": "screenshot", "path": "tmp/a.png", "alt": "a", "caption": "c"}}))
        .is_ok());
        assert!(check(json!({"title": "t", "message": "m",
            "artifact": {"type": "x-draft", "data": {"any": ["thing"]}}}))
        .is_ok());
        for bad in [
            json!({"title": "t"}),
            json!({"message": "m"}),
            json!({"title": "", "message": "m"}),
            json!({"title": "t", "message": "m", "artifact": {"path": "tmp/a.png"}}),
            json!({"title": "t", "message": "m", "artifact": "tmp/a.png"}),
            json!({"title": "t", "message": "m", "confirm": true}),
        ] {
            assert!(check(bad.clone()).is_err(), "{bad}");
        }
    }
}
