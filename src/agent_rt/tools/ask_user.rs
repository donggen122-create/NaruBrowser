//! `ask_user_question`: the model stops and asks the user
//! (docs/CEF_R4_PERMISSIONS.md, 6; Naru runtime specification, 10).

use super::{ExecutionMode, Tool, ToolContext, ToolOutput};
use crate::agent_rt::session::SuspensionKind;
use serde_json::{json, Value};

pub const ASK_USER_QUESTION: &str = "ask_user_question";
/// The line of the result the answers follow.
pub const ANSWERS_HEADING: &str = "User responses to asked questions:";
/// The most characters of the short label of a question.
pub const MAX_HEADER_CHARS: u64 = 30;

const DESCRIPTION: &str = "Ask the user one or more questions and wait for the answers. Use it \
    when you cannot go on without a decision only the user can make: a choice between real \
    alternatives, a missing detail you cannot find yourself, a preference. Do not use it for \
    what you can look up, and do not ask for permission to continue. Each question has a short \
    header (at most 30 characters, unique among the questions of the call) and may offer \
    options; the user can always write an answer of their own instead. Set multiple to true \
    when several options may be chosen together. The result lists the answers by header.";

pub struct AskUserQuestion;

/// The questions of a call as they are stored and shown: every question
/// with its header, whether several options may be chosen and its options.
pub(super) fn questions(arguments: &Value) -> Result<Vec<Value>, String> {
    let mut headers: Vec<&str> = Vec::new();
    let mut questions = Vec::new();
    for question in arguments["questions"].as_array().into_iter().flatten() {
        let text = question["question"].as_str().unwrap_or_default().trim();
        let header = question["header"].as_str().unwrap_or_default().trim();
        if text.is_empty() || header.is_empty() {
            return Err("Every question needs a question text and a header.".into());
        }
        // The answers are named by the header.
        if headers.contains(&header) {
            return Err(format!(
                "Two questions have the header \"{header}\". Give every question a header of \
                 its own."
            ));
        }
        headers.push(header);
        let mut options = Vec::new();
        for option in question["options"].as_array().into_iter().flatten() {
            let label = option["label"].as_str().unwrap_or_default().trim();
            if label.is_empty() {
                return Err("Every option needs a label.".into());
            }
            options.push(json!({
                "label": label,
                "description": option["description"].as_str().unwrap_or_default().trim(),
            }));
        }
        questions.push(json!({
            "question": text,
            "header": header,
            "multiple": question["multiple"].as_bool().unwrap_or(false),
            "options": options,
        }));
    }
    if questions.is_empty() {
        return Err("Ask at least one question.".into());
    }
    Ok(questions)
}

/// The text the model gets for the answers of the user.
pub fn answers_text(answers: &[Value]) -> String {
    let mut text = format!(
        "Asked user {} question(s). Received response.\n{ANSWERS_HEADING}",
        answers.len()
    );
    for answer in answers {
        text.push_str(&format!(
            "\n- {}: {}",
            answer["header"].as_str().unwrap_or_default(),
            answer["answer"].as_str().unwrap_or_default()
        ));
    }
    text
}

impl Tool for AskUserQuestion {
    fn name(&self) -> &str {
        ASK_USER_QUESTION
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "questions": {
                    "type": "array",
                    "minItems": 1,
                    "description": "The questions, in the order they are asked.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "question": {
                                "type": "string", "minLength": 1,
                                "description": "The whole question."
                            },
                            "header": {
                                "type": "string", "minLength": 1, "maxLength": MAX_HEADER_CHARS,
                                "description": "A very short label for the question (at most 30 characters)."
                            },
                            "options": {
                                "type": "array",
                                "description": "The answers the user can pick from.",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "label": {
                                            "type": "string", "minLength": 1,
                                            "description": "The answer, a few words."
                                        },
                                        "description": {
                                            "type": "string",
                                            "description": "What choosing it means."
                                        }
                                    },
                                    "required": ["label"],
                                    "additionalProperties": false
                                }
                            },
                            "multiple": {
                                "type": "boolean",
                                "description": "Several options may be chosen together."
                            }
                        },
                        "required": ["question", "header"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["questions"],
            "additionalProperties": false
        })
    }

    /// The session waits for the user: nothing else of the message runs
    /// beside it.
    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Sequential
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let questions = questions(arguments)?;
        let response = context.gate.ask(
            SuspensionKind::AskUserQuestion,
            json!({ "questions": questions }),
        )?;
        let answers = response["answers"].as_array().cloned().unwrap_or_default();
        Ok(ToolOutput::text(answers_text(&answers)).with_details(json!({ "answers": answers })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::tools::schema;

    #[test]
    fn the_questions_are_stored_in_one_shape() {
        let arguments = json!({"questions": [
            {"question": " 어느 쪽으로 할까요? ", "header": " 방향 ",
             "options": [{"label": " A ", "description": " 첫째 "}, {"label": "B"}]},
            {"question": "더 필요한 것?", "header": "추가", "multiple": true}]});
        assert_eq!(
            questions(&arguments).unwrap(),
            [
                json!({"question": "어느 쪽으로 할까요?", "header": "방향", "multiple": false,
                    "options": [{"label": "A", "description": "첫째"},
                        {"label": "B", "description": ""}]}),
                json!({"question": "더 필요한 것?", "header": "추가", "multiple": true,
                    "options": []}),
            ]
        );
        for (bad, message) in [
            (json!({"questions": []}), "Ask at least one question."),
            (
                json!({"questions": [{"question": " ", "header": "h"}]}),
                "Every question needs a question text and a header.",
            ),
            (
                json!({"questions": [{"question": "q", "header": "h",
                    "options": [{"label": " "}]}]}),
                "Every option needs a label.",
            ),
            (
                json!({"questions": [{"question": "a", "header": "h"},
                    {"question": "b", "header": "h"}]}),
                "Two questions have the header \"h\". Give every question a header of its own.",
            ),
        ] {
            assert_eq!(questions(&bad).unwrap_err(), message, "{bad}");
        }
    }

    #[test]
    fn the_schema_asks_for_a_question_and_a_short_header() {
        let tool = AskUserQuestion;
        assert_eq!(tool.execution_mode(), ExecutionMode::Sequential);
        let check =
            |arguments: Value| schema::validate(tool.name(), &tool.parameters(), &arguments);
        assert!(check(json!({"questions": [{"question": "q", "header": "h"}]})).is_ok());
        assert!(check(
            json!({"questions": [{"question": "q", "header": "가".repeat(30),
            "options": [{"label": "a", "description": "d"}], "multiple": true}]})
        )
        .is_ok());
        for bad in [
            json!({}),
            json!({"questions": []}),
            json!({"questions": [{"question": "q"}]}),
            json!({"questions": [{"header": "h"}]}),
            json!({"questions": [{"question": "q", "header": "가".repeat(31)}]}),
            json!({"questions": [{"question": "q", "header": "h", "options": [{}]}]}),
            json!({"questions": [{"question": "q", "header": "h", "skip": true}]}),
        ] {
            assert!(check(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_result_lists_the_answers_by_header() {
        assert_eq!(
            answers_text(&[
                json!({"header": "방향", "answer": "A, B"}),
                json!({"header": "추가", "answer": "custom: 없음"}),
            ]),
            "Asked user 2 question(s). Received response.\n\
             User responses to asked questions:\n\
             - 방향: A, B\n\
             - 추가: custom: 없음"
        );
        assert_eq!(
            answers_text(&[json!({"header": "h", "answer": "a"})]),
            "Asked user 1 question(s). Received response.\nUser responses to asked questions:\n- h: a"
        );
    }
}
