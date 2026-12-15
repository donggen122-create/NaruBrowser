//! `write_todos`: the todo list of the session
//! (docs/CEF_R2_AGENT_RUNTIME.md, 4.4).

use super::{Tool, ToolContext, ToolOutput};
use crate::agent_rt::session::{TodoItem, TodoStatus};
use serde_json::{json, Value};

/// More items than this are not kept: the list is a plan, not a log.
const MAX_TODOS: usize = 100;

const DESCRIPTION: &str = "Keep the todo list of this task. Use it for work with three or more \
    steps, and update it as steps start and finish, in the same turn as the other tool calls. \
    Each item has an id, a short content (at most 200 characters) and a status: pending, \
    in_progress, completed or cancelled. With merge (the default) items with a known id are \
    updated and new ones are added; with merge false the list is replaced. The result is the \
    list as it is now.";

pub struct WriteTodos;

fn status_of(text: &str) -> Option<TodoStatus> {
    match text {
        "pending" => Some(TodoStatus::Pending),
        "in_progress" => Some(TodoStatus::InProgress),
        "completed" => Some(TodoStatus::Completed),
        "cancelled" => Some(TodoStatus::Cancelled),
        _ => None,
    }
}

/// Adds `item` to `list`, or updates the item with its id.
fn upsert(list: &mut Vec<TodoItem>, item: TodoItem) {
    match list.iter_mut().find(|known| known.id == item.id) {
        Some(known) => *known = item,
        None => list.push(item),
    }
}

fn render(list: &[TodoItem]) -> String {
    if list.is_empty() {
        return "The todo list is empty.".into();
    }
    let mut text = format!("Todos ({}):", list.len());
    for item in list {
        text.push_str(&format!(
            "\n- [{}] {}: {}",
            item.status.as_str(),
            item.id,
            item.content
        ));
    }
    text
}

impl Tool for WriteTodos {
    fn name(&self) -> &str {
        "write_todos"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "todos": {
                    "type": "array",
                    "maxItems": MAX_TODOS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": {"type": "string", "minLength": 1, "maxLength": 64},
                            "content": {"type": "string", "minLength": 1, "maxLength": 200},
                            "status": {
                                "type": "string",
                                "enum": ["pending", "in_progress", "completed", "cancelled"]
                            }
                        },
                        "required": ["id", "content", "status"],
                        "additionalProperties": false
                    }
                },
                "merge": {
                    "type": "boolean",
                    "description": "Update and add items (default) instead of replacing the list."
                }
            },
            "required": ["todos"],
            "additionalProperties": false
        })
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let merge = arguments["merge"].as_bool().unwrap_or(true);
        let mut list = if merge {
            context.todos.todos()
        } else {
            Vec::new()
        };
        for item in arguments["todos"].as_array().into_iter().flatten() {
            let status = item["status"]
                .as_str()
                .and_then(status_of)
                .ok_or("A todo has an unknown status.")?;
            upsert(
                &mut list,
                TodoItem {
                    id: item["id"].as_str().unwrap_or_default().to_owned(),
                    content: item["content"].as_str().unwrap_or_default().to_owned(),
                    status,
                },
            );
        }
        if list.len() > MAX_TODOS {
            return Err(format!("The todo list can hold at most {MAX_TODOS} items."));
        }
        context.todos.set_todos(list.clone())?;
        Ok(ToolOutput::text(render(&list)).with_details(json!({"todos": list})))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::tools::testing::{text_of, Bench};
    use crate::agent_rt::tools::TodoStore;

    fn todo(id: &str, content: &str, status: &str) -> Value {
        json!({"id": id, "content": content, "status": status})
    }

    #[test]
    fn merging_updates_known_items_and_adds_new_ones() {
        let bench = Bench::new();
        let output = bench
            .run(
                &WriteTodos,
                json!({"todos": [todo("1", "파일 읽기", "in_progress"), todo("2", "고치기", "pending")]}),
            )
            .unwrap();
        assert_eq!(
            text_of(&output),
            "Todos (2):\n- [in_progress] 1: 파일 읽기\n- [pending] 2: 고치기"
        );
        let output = bench
            .run(
                &WriteTodos,
                json!({"todos": [todo("1", "파일 읽기", "completed"), todo("3", "확인", "pending")],
                    "merge": true}),
            )
            .unwrap();
        assert_eq!(
            text_of(&output),
            "Todos (3):\n- [completed] 1: 파일 읽기\n- [pending] 2: 고치기\n- [pending] 3: 확인"
        );
        assert_eq!(
            output.details["todos"][0],
            json!({"id": "1", "content": "파일 읽기", "status": "completed"})
        );
        assert_eq!(bench.todos.todos().len(), 3);
    }

    #[test]
    fn without_merge_the_list_is_replaced() {
        let bench = Bench::new();
        bench
            .run(&WriteTodos, json!({"todos": [todo("1", "a", "pending")]}))
            .unwrap();
        let output = bench
            .run(
                &WriteTodos,
                json!({"todos": [todo("9", "b", "cancelled")], "merge": false}),
            )
            .unwrap();
        assert_eq!(text_of(&output), "Todos (1):\n- [cancelled] 9: b");
        let output = bench
            .run(&WriteTodos, json!({"todos": [], "merge": false}))
            .unwrap();
        assert_eq!(text_of(&output), "The todo list is empty.");
        assert!(bench.todos.todos().is_empty());
    }

    #[test]
    fn items_are_checked_against_the_schema() {
        let bench = Bench::new();
        let long = "가".repeat(201);
        assert_eq!(
            bench
                .run(&WriteTodos, json!({"todos": [todo("1", &long, "pending")]}))
                .unwrap_err(),
            "Invalid arguments for tool \"write_todos\": todos[0].content: must have at most \
             200 character(s), got 201"
        );
        assert!(bench
            .run(&WriteTodos, json!({"todos": [todo("1", "a", "done")]}))
            .unwrap_err()
            .contains("todos[0].status: must be one of"));
        assert!(bench
            .run(&WriteTodos, json!({"todos": [{"id": "1", "content": "a"}]}))
            .unwrap_err()
            .contains("todos[0].status: is required"));
        // 200 characters are fine, whatever their size in bytes.
        let fits = "가".repeat(200);
        assert!(bench
            .run(&WriteTodos, json!({"todos": [todo("1", &fits, "pending")]}))
            .is_ok());
    }
}
