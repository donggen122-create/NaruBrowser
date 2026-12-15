//! Command validation and synchronous or deferred completion.

use super::*;

/// `reply`, with `fields` added to the answer of a command that worked.
pub(super) fn with_fields(reply: CommandReply, fields: serde_json::Value) -> CommandReply {
    Box::new(move |result| {
        reply(result.map(|done| CommandDone {
            fields: Some(fields.to_string()),
            ..done
        }));
    })
}

pub(super) fn reply_with_conversation(
    reply: Option<CommandReply>,
    id: &str,
) -> Option<CommandReply> {
    reply.map(|reply| with_fields(reply, serde_json::json!({"conversation_id": id})))
}

impl Core {
    pub(super) fn default_model_reply(&mut self) -> Result<(), String> {
        let settings = self.rt_runtime()?.agent_settings();
        let (mode, configured) = match &settings.default_model {
            DefaultModel::Auto => ("auto", None),
            DefaultModel::Fixed(choice) => ("fixed", Some(choice)),
        };
        let initial = ModelChoice {
            provider: self.state.provider,
            model: self.state.model.clone(),
        };
        let candidate = configured
            .or(settings.last_used_model.as_ref())
            .unwrap_or(&initial);
        let effective = self.model_available(candidate).then_some(candidate);
        let fields = serde_json::json!({
            "mode": mode,
            "provider": configured.map(|m| m.provider),
            "model": configured.map(|m| &m.model),
            "effective_provider": effective.map(|m| m.provider),
            "effective_model": effective.map(|m| &m.model),
            "unavailable": effective.is_none(),
        });
        self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
        Ok(())
    }

    /// Runs a command and answers `reply`, now or (for a command that waits
    /// for the engine) later, through [`Self::take_finished`]. A rejected
    /// command leaves its message in `ai.error`.
    pub(super) fn command_with_reply(&mut self, command: Command, reply: CommandReply) {
        if let Command::AiHistoryResult { id, results, error } = &command {
            // A request nobody waits for any more is refused without a word
            // in `ai.error`: the page is not at fault.
            let answer = match (results, error) {
                (Some(results), None) => Ok(results.as_slice()),
                (None, Some(error)) => Err(error.as_str()),
                _ => return reply(Err(CommandError::BadCommand)),
            };
            let outcome = if self.history.complete(id, answer) {
                Ok(())
            } else {
                Err("방문 기록 요청을 찾을 수 없습니다.".to_owned())
            };
            self.finished.push((reply, outcome));
            return;
        }
        if let Command::AiNoticeResult { id, shown, reason } = &command {
            let outcome = if self.notices.complete(id, *shown, reason.clone()) {
                Ok(())
            } else {
                Err("알림 요청을 찾을 수 없습니다.".to_owned())
            };
            self.finished.push((reply, outcome));
            return;
        }
        self.reply = Some(reply);
        let result = self.command_inner(command);
        match self.reply.take() {
            Some(reply) => self.finish_command(Some(reply), result),
            // Deferred: the command stored its reply.
            None => {
                if let Err(error) = result {
                    self.state.error = error;
                }
            }
        }
    }

    pub(super) fn finish_command(
        &mut self,
        reply: Option<CommandReply>,
        result: Result<(), String>,
    ) {
        if let Err(error) = &result {
            self.state.error.clone_from(error);
        }
        if let Some(reply) = reply {
            self.finished.push((reply, result));
        }
    }

    pub(super) fn take_finished(&mut self) -> Vec<(CommandReply, Result<(), String>)> {
        std::mem::take(&mut self.finished)
    }

    pub(super) fn require_composer_conversation(
        &self,
        expected_active_id: Option<&str>,
    ) -> Result<(), String> {
        if expected_active_id.is_some_and(|expected| {
            expected != self.workspace.active_id.as_deref().unwrap_or_default()
        }) {
            return Err(COMPOSER_CONVERSATION_CHANGED.into());
        }
        Ok(())
    }

    pub(super) fn reply_with_active_conversation(
        &self,
        reply: Option<CommandReply>,
    ) -> Option<CommandReply> {
        match self.workspace.active_id.as_deref() {
            Some(id) => reply_with_conversation(reply, id),
            None => reply,
        }
    }

    /// Returns whether to dispatch the command after its preconditions pass.
    pub(super) fn check_command(&self, command: &Command) -> Result<bool, String> {
        if let Command::AiSend {
            expected_active_id, ..
        } = command
        {
            self.require_composer_conversation(expected_active_id.as_deref())?;
        }
        if let Command::AiArchiveConversation {
            id,
            archived,
            ordinary_only: true,
        } = command
        {
            self.require_workspace()?;
            let target = self.workspace.conversation(id)?;
            if !target.is_ordinary() {
                return Err("일반 대화만 보관하거나 보관을 해제할 수 있습니다.".into());
            }
            // A repeated CLI request should neither require an idle workspace nor touch its session.
            if target.archived == *archived {
                return Ok(false);
            }
        }
        if let Command::AiDeleteConversation {
            id,
            ordinary_only: true,
        } = command
        {
            self.require_workspace()?;
            if !self.workspace.conversation(id)?.is_ordinary() {
                return Err("일반 대화만 삭제할 수 있습니다.".into());
            }
        }
        if let Command::AiSessionQueueRemove {
            conversation_id,
            ordinary_only: true,
            ..
        }
        | Command::AiSessionQueueUpdate {
            conversation_id,
            ordinary_only: true,
            ..
        }
        | Command::AiSessionQueueMove {
            conversation_id,
            ordinary_only: true,
            ..
        }
        | Command::AiSessionQueueSendNow {
            conversation_id,
            ordinary_only: true,
            ..
        } = command
        {
            self.require_workspace()?;
            let target = self.workspace.conversation(conversation_id)?;
            if !target.is_ordinary() {
                return Err("일반 대화의 대기 메시지만 바꿀 수 있습니다.".into());
            }
            if target.archived && matches!(command, Command::AiSessionQueueSendNow { .. }) {
                return Err("대기 메시지를 보내려면 먼저 대화의 보관을 해제하세요.".into());
            }
        }
        let target = match command {
            Command::AiSend { .. }
            | Command::AiSelect { .. }
            | Command::AiCancel {}
            | Command::AiClearConversation {} => self.workspace.active_id.as_deref(),
            Command::AiRenameConversation { id, .. }
            | Command::AiArchiveConversation { id, .. }
            | Command::AiPinConversationSummary { id, .. }
            | Command::AiConversationMemoryOff { id, .. }
            | Command::AiDeleteConversation { id, .. }
            | Command::AiAssignProject { id, .. } => Some(id.as_str()),
            Command::AiSessionSet {
                conversation_id, ..
            }
            | Command::AiSessionResolve {
                conversation_id, ..
            }
            | Command::AiSessionContinue { conversation_id }
            | Command::AiSessionEditMessage {
                conversation_id, ..
            }
            | Command::AiSessionBranch {
                conversation_id, ..
            }
            | Command::AiSessionFeedback {
                conversation_id, ..
            }
            | Command::AiSessionQueueRemove {
                conversation_id, ..
            }
            | Command::AiSessionQueueUpdate {
                conversation_id, ..
            }
            | Command::AiSessionQueueSendNow {
                conversation_id, ..
            }
            | Command::AiSessionQueueMove {
                conversation_id, ..
            } => Some(conversation_id.as_str()),
            _ => None,
        };
        if target
            .and_then(|id| self.workspace.conversation(id).ok())
            .is_some_and(|conversation| conversation.subagent.is_some())
        {
            return Err(SUBAGENT_PAGE_WRITE.into());
        }
        let exclusive = match command {
            Command::AiSelectConversation { id, .. }
            | Command::AiRenameConversation { id, .. }
            | Command::AiArchiveConversation { id, .. }
            | Command::AiPinConversationSummary { id, .. }
            | Command::AiConversationMemoryOff { id, .. }
            | Command::AiDeleteConversation { id, .. }
            | Command::AiAssignProject { id, .. } => Some(id),
            Command::AiSessionBranch {
                conversation_id, ..
            }
            | Command::AiSessionFeedback {
                conversation_id, ..
            } => Some(conversation_id),
            _ => None,
        };
        if exclusive
            .and_then(|id| self.workspace.conversation(id).ok())
            .is_some_and(|c| c.side_chat_parent_id.is_some())
        {
            return Err("곁대화는 옆 패널에서 다룹니다.".into());
        }
        // The mark is for the answers of an ordinary conversation, as the
        // screen offers it: not of a conversation that is put away, a routine
        // (its home or one of its runs), or one that is only read. The
        // screen hid the buttons there, but the command itself accepted them.
        if let Command::AiSessionFeedback {
            conversation_id, ..
        } = command
        {
            if let Ok(c) = self.workspace.conversation(conversation_id) {
                if c.archived || c.routine_home.is_some() || c.routine_run.is_some() || !c.is_v1() {
                    return Err(FEEDBACK_ORDINARY_ONLY.into());
                }
            }
        }
        Ok(true)
    }
}
