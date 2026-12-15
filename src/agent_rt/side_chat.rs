//! The parent history a side chat takes when it receives its first message.

use super::transcript::{AssistantContent, AssistantRow, Row, StopReason, StoredRow};
use std::collections::HashSet;

pub(super) const INSTRUCTIONS_KIND: &str = "sidechat_directive";
pub(super) const INSTRUCTIONS: &str = concat!(
    "<sidechat_directive>\n",
    "This is a side chat. The preceding messages are a snapshot of the parent conversation. ",
    "Use them as context for the user's question here. The parent may still be working. ",
    "Inspect by default and make changes only when the user explicitly asks. ",
    "Keep the parent's browser tabs undisturbed and answer the user directly in this chat. ",
    "The working directory is shared. Relative attachment and artifact paths belong to this chat. ",
    "Subagent tools are unavailable here.\n",
    "</sidechat_directive>",
);

/// Keep completed tool interactions. The live response has no transcript
/// row yet. A written response can have some results and other calls that
/// still await an answer or will never receive one.
pub(super) fn settled_history(rows: &[StoredRow]) -> Vec<StoredRow> {
    let mut settled = Vec::new();
    let mut assistant = None;
    let mut outputs = Vec::new();
    for stored in rows {
        match &stored.row {
            Row::Assistant(row)
                if matches!(row.stop_reason, StopReason::Aborted | StopReason::Error) => {}
            Row::Assistant(row) => {
                finish_reply(&mut settled, assistant.take(), &mut outputs);
                assistant = Some((stored.id, row));
            }
            Row::ToolResult(_) if assistant.is_some() => outputs.push(stored),
            Row::User(_) | Row::UserMessageMetadata(_) | Row::SystemMessage(_) => {
                finish_reply(&mut settled, assistant.take(), &mut outputs);
                settled.push(stored.clone());
            }
            _ => {}
        }
    }
    finish_reply(&mut settled, assistant, &mut outputs);
    settled
}

fn finish_reply(
    settled: &mut Vec<StoredRow>,
    assistant: Option<(u64, &AssistantRow)>,
    outputs: &mut Vec<&StoredRow>,
) {
    let Some((id, source)) = assistant else {
        return;
    };
    let mut row = source.clone();
    let mut calls: HashSet<_> = source
        .content
        .iter()
        .filter_map(|part| match part {
            AssistantContent::ToolCall { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    let results: Vec<_> = outputs
        .drain(..)
        .filter(|stored| {
            matches!(&stored.row, Row::ToolResult(result)
            if calls.remove(result.tool_call_id.as_str()))
        })
        .collect();
    if !calls.is_empty() {
        row.content.retain(|part| match part {
            AssistantContent::ToolCall { id, .. } => !calls.contains(id.as_str()),
            AssistantContent::Text { .. } => true,
            AssistantContent::Thinking { .. } => false,
        });
        // Provider-specific items encode the original whole message.
        row.provider_data = None;
        if results.is_empty() && row.stop_reason == StopReason::ToolUse {
            row.stop_reason = StopReason::Stop;
        }
    }
    if !row.content.is_empty() {
        settled.push(StoredRow {
            id,
            row: Row::Assistant(row),
        });
        settled.extend(results.into_iter().cloned());
    }
}

#[cfg(all(test, windows))]
#[path = "tests_side_chat.rs"]
mod tests;
