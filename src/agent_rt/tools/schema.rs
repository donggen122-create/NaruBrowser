//! Checks tool arguments against the JSON schema of the tool. Only the part
//! of JSON Schema the tools of this runtime use is understood: `type`
//! (object, string, integer, number, boolean, array), `properties`,
//! `required`, `additionalProperties: false`, `enum`, `minLength`,
//! `maxLength`, `minimum`, `maximum`, `items`, `minItems` and `maxItems`.
//! Anything else in a schema is ignored.

use serde_json::Value;

/// More problems than this are not listed; the model has enough to fix.
const MAX_PROBLEMS: usize = 5;

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) if number.is_i64() || number.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn matches_type(expected: &str, value: &Value) -> bool {
    match expected {
        "object" => value.is_object(),
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "null" => value.is_null(),
        _ => true,
    }
}

fn check(schema: &Value, value: &Value, at: &str, problems: &mut Vec<String>) {
    if problems.len() >= MAX_PROBLEMS {
        return;
    }
    let place = if at.is_empty() { "arguments" } else { at };
    if let Some(expected) = schema.get("type").and_then(Value::as_str) {
        if !matches_type(expected, value) {
            problems.push(format!(
                "{place}: must be {expected}, got {}",
                type_name(value)
            ));
            return;
        }
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
        if !allowed.contains(value) {
            let list: Vec<String> = allowed.iter().map(Value::to_string).collect();
            problems.push(format!("{place}: must be one of {}", list.join(", ")));
            return;
        }
    }
    match value {
        Value::String(text) => {
            let chars = text.chars().count() as u64;
            if let Some(min) = schema.get("minLength").and_then(Value::as_u64) {
                if chars < min {
                    problems.push(format!("{place}: must have at least {min} character(s)"));
                }
            }
            if let Some(max) = schema.get("maxLength").and_then(Value::as_u64) {
                if chars > max {
                    problems.push(format!(
                        "{place}: must have at most {max} character(s), got {chars}"
                    ));
                }
            }
        }
        Value::Number(number) => {
            let number = number.as_f64().unwrap_or(f64::NAN);
            if let Some(min) = schema.get("minimum").and_then(Value::as_f64) {
                if number < min {
                    problems.push(format!("{place}: must be at least {min}"));
                }
            }
            if let Some(max) = schema.get("maximum").and_then(Value::as_f64) {
                if number > max {
                    problems.push(format!("{place}: must be at most {max}"));
                }
            }
        }
        Value::Array(items) => {
            let count = items.len() as u64;
            if let Some(min) = schema.get("minItems").and_then(Value::as_u64) {
                if count < min {
                    problems.push(format!("{place}: must have at least {min} item(s)"));
                }
            }
            if let Some(max) = schema.get("maxItems").and_then(Value::as_u64) {
                if count > max {
                    problems.push(format!("{place}: must have at most {max} item(s)"));
                }
            }
            if let Some(item_schema) = schema.get("items") {
                for (index, item) in items.iter().enumerate() {
                    check(item_schema, item, &format!("{at}[{index}]"), problems);
                }
            }
        }
        Value::Object(fields) => {
            let properties = schema.get("properties").and_then(Value::as_object);
            let child = |name: &str| {
                if at.is_empty() {
                    name.to_owned()
                } else {
                    format!("{at}.{name}")
                }
            };
            if let Some(required) = schema.get("required").and_then(Value::as_array) {
                for name in required.iter().filter_map(Value::as_str) {
                    if !fields.contains_key(name) {
                        problems.push(format!("{}: is required", child(name)));
                    }
                }
            }
            for (name, field) in fields {
                match properties.and_then(|properties| properties.get(name)) {
                    Some(field_schema) => check(field_schema, field, &child(name), problems),
                    None if schema.get("additionalProperties") == Some(&Value::Bool(false)) => {
                        problems.push(format!("{}: is not a known argument", child(name)));
                    }
                    None => {}
                }
            }
        }
        _ => {}
    }
}

/// `Ok` when `arguments` fit `schema`; otherwise the text the model gets as
/// the error result of the call.
pub fn validate(tool: &str, schema: &Value, arguments: &Value) -> Result<(), String> {
    let mut problems = Vec::new();
    check(schema, arguments, "", &mut problems);
    if problems.is_empty() {
        return Ok(());
    }
    problems.truncate(MAX_PROBLEMS);
    Err(format!(
        "Invalid arguments for tool \"{tool}\": {}",
        problems.join("; ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "minLength": 1},
                "offset": {"type": "integer", "minimum": 1},
                "ratio": {"type": "number", "minimum": 0, "maximum": 1},
                "merge": {"type": "boolean"},
                "todos": {
                    "type": "array", "minItems": 1, "maxItems": 2,
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": {"type": "string"},
                            "content": {"type": "string", "maxLength": 5},
                            "status": {"type": "string", "enum": ["pending", "completed"]}
                        },
                        "required": ["id", "content", "status"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["path"],
            "additionalProperties": false
        })
    }

    fn problem(arguments: Value) -> String {
        validate("t", &schema(), &arguments).unwrap_err()
    }

    #[test]
    fn fitting_arguments_pass() {
        for arguments in [
            json!({"path": "a"}),
            json!({"path": "a", "offset": 1, "ratio": 0.5, "merge": false}),
            json!({"path": "a", "ratio": 1}),
            json!({"path": "a", "todos": [
                {"id": "1", "content": "가나다라마", "status": "pending"},
                {"id": "2", "content": "", "status": "completed"}]}),
        ] {
            assert_eq!(validate("t", &schema(), &arguments), Ok(()), "{arguments}");
        }
        // A schema without constraints accepts anything.
        assert_eq!(validate("t", &json!({}), &json!([1, "x"])), Ok(()));
    }

    #[test]
    fn each_kind_of_problem_names_the_argument() {
        assert_eq!(
            problem(json!({})),
            "Invalid arguments for tool \"t\": path: is required"
        );
        assert_eq!(
            problem(json!("text")),
            "Invalid arguments for tool \"t\": arguments: must be object, got string"
        );
        assert_eq!(
            problem(json!({"path": 3})),
            "Invalid arguments for tool \"t\": path: must be string, got integer"
        );
        assert_eq!(
            problem(json!({"path": ""})),
            "Invalid arguments for tool \"t\": path: must have at least 1 character(s)"
        );
        assert_eq!(
            problem(json!({"path": "a", "offset": 1.5})),
            "Invalid arguments for tool \"t\": offset: must be integer, got number"
        );
        assert_eq!(
            problem(json!({"path": "a", "offset": 0})),
            "Invalid arguments for tool \"t\": offset: must be at least 1"
        );
        assert_eq!(
            problem(json!({"path": "a", "ratio": 1.5})),
            "Invalid arguments for tool \"t\": ratio: must be at most 1"
        );
        assert_eq!(
            problem(json!({"path": "a", "merge": "yes"})),
            "Invalid arguments for tool \"t\": merge: must be boolean, got string"
        );
        assert_eq!(
            problem(json!({"path": "a", "extra": 1})),
            "Invalid arguments for tool \"t\": extra: is not a known argument"
        );
        assert_eq!(
            problem(json!({"path": "a", "todos": []})),
            "Invalid arguments for tool \"t\": todos: must have at least 1 item(s)"
        );
        assert_eq!(
            problem(json!({"path": "a", "todos": [
                {"id": "1", "content": "여섯글자입니", "status": "done", "x": 1}]})),
            "Invalid arguments for tool \"t\": todos[0].content: must have at most 5 \
             character(s), got 6; todos[0].status: must be one of \"pending\", \"completed\"; \
             todos[0].x: is not a known argument"
        );
        assert_eq!(
            problem(json!({"path": "a", "todos": [
                {"id": "1"}, {"id": "2", "content": "a", "status": "pending"},
                {"id": "3", "content": "a", "status": "pending"}]})),
            "Invalid arguments for tool \"t\": todos: must have at most 2 item(s); \
             todos[0].content: is required; todos[0].status: is required"
        );
    }

    #[test]
    fn a_long_list_of_problems_is_cut_short() {
        let schema = json!({"type": "array", "items": {"type": "string"}});
        let error = validate("t", &schema, &json!([1, 2, 3, 4, 5, 6, 7, 8])).unwrap_err();
        assert_eq!(error.matches("must be string").count(), MAX_PROBLEMS);
    }
}
