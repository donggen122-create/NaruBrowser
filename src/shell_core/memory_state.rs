//! User memory state and conversation memory instructions.

use super::*;

/// The memory text a turn of `conversation` gets: none when the profile
/// memory is off or empty, and none when the user turned it off for this
/// conversation. Read for every turn, so a change reaches only later turns.
pub(super) fn conversation_memory(conversation: &Conversation, memory: &Memory) -> Option<String> {
    if conversation.memory_off {
        None
    } else {
        memory.block().text
    }
}

/// The instructions of a request: the project's, then the memory block
/// (docs/CEF_C8_MEMORY.md), then the block of the skill the message called
/// (docs/CEF_C12_SKILLS.md). None replaces another.
pub(super) fn merge_instructions(
    project: Option<String>,
    memory: Option<String>,
    skill: Option<String>,
) -> Option<String> {
    if memory.is_none() && skill.is_none() {
        return project;
    }
    let parts: Vec<String> = [
        project.filter(|text| !text.trim().is_empty()),
        memory,
        skill,
    ]
    .into_iter()
    .flatten()
    .collect();
    Some(parts.join("\n\n"))
}

impl Core {
    /// Rebuilds `ai.memory`: after the memory or the conversations changed,
    /// never per state request.
    pub(super) fn refresh_memory_view(&mut self) {
        let conversations = &self.workspace.conversations;
        self.state.memory = self.memory.view(|id| {
            conversations
                .iter()
                .find(|conversation| conversation.id == id)
                .map(|conversation| conversation.title.clone())
        });
        self.refresh_recall_documents();
    }

    /// A memory command. Memory is managed while a response is running too:
    /// what changed counts from the next message.
    pub(super) fn memory_command(
        &mut self,
        edit: impl FnOnce(&mut Memory) -> Result<(), String>,
    ) -> Result<(), String> {
        let result = edit(&mut self.memory);
        // A failed save leaves its message in the view.
        self.refresh_memory_view();
        result?;
        self.state.error.clear();
        Ok(())
    }
}
