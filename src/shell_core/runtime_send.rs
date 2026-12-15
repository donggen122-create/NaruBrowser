//! User and CLI messages and follow-up queues in runtime sessions.

use super::*;
use crate::ai::{MAX_CONTEXT_ITEMS, MAX_CONTEXT_TOTAL_CHARS};

/// How `ai_send` treats a message while a run is going on, and what it does
/// with the messages that wait.
pub(super) struct SendFlags {
    pub(super) side_chat: Option<side_chat::Scope>,
    pub(super) steer: bool,
    pub(super) expected_turn_id: Option<String>,
    pub(super) clear_queue: bool,
}

impl Core {
    /// `ai_send` to a conversation of the new agent runtime
    /// (docs/CEF_R2_AGENT_RUNTIME.md, 8.1): a run starts when none is going
    /// on; otherwise the message waits for the run to end, or with `steer`
    /// for the end of the turn. Nothing of the old structure takes part:
    /// no tool mode, no site permissions, no global queue, no MCP servers
    /// and nothing of `ai.context`. What is attached comes with the command
    /// (docs/CEF_R5_CONTEXT.md, 9.1) and goes with the message whichever of
    /// the three ways it takes. Skills and memory are bridged until their
    /// own stages (docs/CEF_CUTOVER.md, 2.2): `/name` adds the instructions
    /// of the skill as a note for the model, and the memory of the user is
    /// one of the texts of `<contexts>` of the prompt.
    pub(super) fn rt_send(
        &mut self,
        provider: Provider,
        model: String,
        prompt: String,
        flags: SendFlags,
        (permission_mode, final_confirm): (Option<PermissionMode>, Option<bool>),
        attachments: Vec<SendAttachment>,
    ) -> Result<(), String> {
        self.idle_ai()?;
        self.require_workspace()?;
        self.ai()?;
        if self.rt.is_none() {
            return Err(RT_UNAVAILABLE.into());
        }
        if provider == Provider::ClaudeCode {
            let ordinary = if let Some(scope) = &flags.side_chat {
                // The panel also uses this route for its ordinary parent.
                scope.conversation_id.as_deref() == Some(scope.parent_id.as_str())
                    && self
                        .side_chat_target(&scope.parent_id, scope.conversation_id.as_deref())?
                        .is_ordinary()
            } else {
                self.workspace
                    .active()
                    .is_none_or(Conversation::is_ordinary)
            };
            if !ordinary {
                return Err(RT_CLAUDE_CHAT_ONLY.into());
            }
            let supported = attachments.iter().all(|item| match item {
                SendAttachment::File { .. } | SendAttachment::Tab { .. } => true,
                SendAttachment::Selection {
                    selection_kind,
                    preview_image,
                    elements,
                    ..
                } => {
                    *selection_kind == agent_rt::attachments::SelectionKind::Text
                        && preview_image.is_none()
                        && elements.is_empty()
                }
                _ => false,
            });
            if !supported {
                return Err(
                    "Claude 대화에는 선택한 글, 글·코드 파일, PNG·JPEG·WebP 이미지(최대 4장), 열린 탭을 첨부할 수 있습니다."
                        .into(),
                );
            }
        }
        let ai = &self.state;
        if flags.side_chat.is_none()
            && (provider != ai.provider
                || model != ai.model
                || !ai.models.iter().any(|available| available.id == model))
        {
            return Err("현재 선택한 공급자와 모델로 메시지를 보내세요.".into());
        }
        if model.trim().is_empty() {
            return Err(
                "사용 가능한 모델을 찾지 못했습니다. 공급자 연결 상태와 모델 목록을 확인해 주세요."
                    .into(),
            );
        }
        if !self.provider_connected(provider) {
            return Err(ROUTINE_NOT_CONNECTED.into());
        }
        let prompt = prompt.trim().to_owned();
        if prompt.chars().count() > agent_rt::runtime::MAX_MESSAGE_CHARS {
            return Err(RT_MESSAGE_TOO_LONG.into());
        }
        let project_chat = self
            .workspace
            .active_id
            .as_deref()
            .filter(|_| flags.side_chat.is_none());
        let (mut attachments, sent_files) = self.rt_attachments(attachments, project_chat)?;
        if provider == Provider::ClaudeCode && (!sent_files.is_empty() || !attachments.is_empty()) {
            let mut text_count = 0usize;
            let mut image_count = 0usize;
            let mut chars = 0usize;
            for item in &mut attachments {
                match item {
                    agent_rt::AttachmentInput::File {
                        id,
                        claude_text_digest,
                        claude_image_provenance,
                        ..
                    } => {
                        let staged = self.staged.get(id).ok_or(RT_FILE_GONE)?;
                        match staged.claude_attachment.as_ref().map_err(Clone::clone)? {
                            super::staged_attachments::StagedClaudeAttachment::Text(file) => {
                                *claude_text_digest = Some(file.digest.clone());
                                *claude_image_provenance = None;
                                text_count += 1;
                                chars += file.chars;
                            }
                            super::staged_attachments::StagedClaudeAttachment::Image(img) => {
                                *claude_text_digest = None;
                                *claude_image_provenance = img.provenance.clone();
                                image_count += 1;
                            }
                        }
                    }
                    agent_rt::AttachmentInput::Selection(selection) => {
                        text_count += 1;
                        chars += selection
                            .text
                            .chars()
                            .take(agent_rt::attachments::MAX_SELECTION_CHARS)
                            .count();
                    }
                    agent_rt::AttachmentInput::Directory { .. }
                    | agent_rt::AttachmentInput::Tab { .. } => {}
                }
            }
            if image_count > crate::ai::claude_image::MAX_CLAUDE_TURN_IMAGES {
                return Err(
                    crate::ai::claude_image::ClaudeImageError::TooManyImages
                        .user_message()
                        .into(),
                );
            }
            if text_count + image_count > MAX_CONTEXT_ITEMS {
                return Err(format!(
                    "첨부는 {}개까지 할 수 있습니다. 필요 없는 첨부를 지운 뒤 다시 시도하세요.",
                    MAX_CONTEXT_ITEMS
                ));
            }
            if chars > MAX_CONTEXT_TOTAL_CHARS {
                return Err(
                    "첨부 전체가 60,000자를 넘습니다. 필요 없는 첨부를 지운 뒤 다시 시도하세요."
                        .into(),
                );
            }
        }
        // A tab alone sends nothing: the side panel names the tab it is
        // beside with every message.
        let carried = attachments
            .iter()
            .any(agent_rt::AttachmentInput::carries_a_message);
        if prompt.is_empty() && !carried {
            return Err(RT_EMPTY_MESSAGE.into());
        }
        // The text goes to the model as it is: skills are found by the
        // runtime from the message (docs/CEF_R7_SKILLS.md, 3).
        let notes = Vec::new();

        let mut workspace = self.workspace.clone();
        // As a message sent at once does: without a conversation it opens
        // one.
        let (id, created) = if let Some(scope) = &flags.side_chat {
            self.rt_side_chat_destination(&mut workspace, scope)?
        } else {
            match workspace.active() {
                Some(conversation) => (conversation.id.clone(), false),
                // What the composer chose for a conversation that did not
                // exist yet goes into the session that is made for it.
                None => (
                    self.rt_create(
                        &mut workspace,
                        None,
                        provider,
                        &model,
                        RtStart {
                            permission_mode,
                            final_confirm: final_confirm.unwrap_or(false),
                            ..RtStart::default()
                        },
                    )?,
                    true,
                ),
            }
        };
        let runtime = &self.rt.as_ref().ok_or(RT_UNAVAILABLE)?.runtime;
        let started = (|| {
            let conversation = workspace
                .conversations
                .iter()
                .find(|conversation| conversation.id == id)
                .ok_or("대화를 찾을 수 없습니다.")?;
            runtime
                .open_session(&id, conversation.session_dir.as_deref())
                .map_err(rt_error)?;
            let first = runtime
                .summary(&id)
                .map_err(rt_error)?
                .last_row_id
                .is_none();
            runtime
                .configure(
                    &id,
                    ModelRef {
                        provider: provider_key(provider).into(),
                        id: model.clone(),
                    },
                    self.rt_configure_settings(runtime, &workspace, conversation, &model),
                )
                .map_err(rt_error)?;
            let message = agent_rt::MessageInput {
                text: prompt.clone(),
                attachments,
                notes,
            };
            // Ctrl+Enter always steers; Enter does what the setting says
            // while a run is going on (and starts a run otherwise).
            // S5-E3: Never synthesize `expected_turn_id` from `summary` here;
            // forward the caller's exact `expected_turn_id` so the session lock
            // validates turn liveness atomically without TOCTOU.
            let running = runtime.summary(&id).map_err(rt_error)?.run_id.is_some();
            let steers = flags.steer
                || (running
                    && runtime.agent_settings().follow_up_behavior
                        == agent_rt::FollowUpBehavior::Steer);
            let command = if steers {
                agent_rt::Command::Steer {
                    message,
                    expected_turn_id: flags.expected_turn_id.clone(),
                }
            } else {
                // The same as a prompt while no run is going on.
                agent_rt::Command::Queue { message }
            };
            if created && conversation.is_ordinary() && !conversation.memory_off {
                // The run can dispatch before the new conversation is committed.
                self.recall.allow_new(&id);
            }
            let ack = runtime
                .command_with_ack(&id, command, flags.clear_queue)
                .map_err(rt_error)?;
            Ok::<_, String>((first, ack))
        })();
        let (first, ack) = match started {
            Ok(started) => started,
            Err(error) => {
                if created {
                    self.refresh_recall_consent();
                    let _ = runtime.delete_session(&id, None);
                    // An upload that was moved into the session folder
                    // went with it: its id names nothing any more.
                    let moved: Vec<String> = sent_files
                        .iter()
                        .filter(|file| {
                            self.staged
                                .get(*file)
                                .is_some_and(|staged| !staged.path.exists())
                        })
                        .cloned()
                        .collect();
                    for file in &moved {
                        self.discard_staged(file);
                    }
                }
                return Err(error);
            }
        };

        workspace.set_read_at(&id, unix_millis())?;
        // The title follows the rule of the old structure: the first
        // question names a conversation that still has the default title.
        let conversation = workspace
            .conversations
            .iter_mut()
            .find(|conversation| conversation.id == id)
            .ok_or("대화를 찾을 수 없습니다.")?;
        // A message that was sent for its attachments alone names nothing.
        let suggest_title = (first || (created && conversation.side_chat_parent_id.is_some()))
            && conversation.title == DEFAULT_CONVERSATION_TITLE
            && !prompt.is_empty();
        conversation.model.clone_from(&model);
        touch_conversation(conversation);
        if suggest_title {
            let title: String = prompt
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(60)
                .collect();
            workspace.rename_conversation(&id, &title)?;
        }
        // The files are in the session folder now: what kept them until
        // here is not needed any more, whatever happens to the workspace.
        for file in &sent_files {
            self.discard_staged(file);
        }
        if let Err(error) = self.commit_workspace(workspace) {
            if created {
                self.refresh_recall_consent();
                if let Some(rt) = &self.rt {
                    let _ = rt.runtime.delete_session(&id, None);
                }
            }
            return Err(error);
        }
        let mut ack_fields = serde_json::Map::new();
        ack_fields.insert("session_seq".into(), serde_json::json!(ack.session_seq));
        ack_fields.insert("intake_id".into(), serde_json::json!(ack.intake_id));
        ack_fields.insert(
            "transcript_revision".into(),
            serde_json::json!(ack.transcript_revision),
        );
        if flags.side_chat.is_some() {
            let item = self.workspace.conversation(&id)?;
            ack_fields.insert("conversation_id".into(), serde_json::json!(id));
            ack_fields.insert("provider".into(), serde_json::json!(item.provider));
            ack_fields.insert("model".into(), serde_json::json!(item.model));
            self.bump_side_chat();
        }
        // The answer says whether the message waits or started a run, and
        // merges `IntakeAck` fields without clobbering outer `conversation_id`.
        let queued = !matches!(ack.accepted, agent_rt::Accepted::Started { .. });
        self.reply = self.reply.take().map(|reply| -> CommandReply {
            Box::new(move |result| {
                reply(result.map(|done| {
                    let mut merged = done
                        .fields
                        .as_deref()
                        .and_then(|raw| {
                            serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw)
                                .ok()
                        })
                        .unwrap_or_default();
                    for (key, value) in ack_fields {
                        merged.entry(key).or_insert(value);
                    }
                    CommandDone {
                        queued: Some(queued),
                        fields: Some(serde_json::Value::Object(merged).to_string()),
                        ..done
                    }
                }));
            })
        });
        self.state.error.clear();
        if flags.side_chat.is_none() && !queued {
            self.remember_used_model(provider, &model);
        }
        Ok(())
    }

    pub(super) fn session_message_target(
        &self,
        conversation_id: &str,
    ) -> Result<
        (
            &Conversation,
            &agent_rt::Runtime,
            agent_rt::session::SessionRecord,
        ),
        String,
    > {
        self.require_workspace()?;
        let conversation = self.workspace.conversation(conversation_id)?;
        if !conversation.is_ordinary() {
            return Err("일반 대화에만 메시지를 보낼 수 있습니다.".into());
        }
        if conversation.archived {
            return Err("메시지를 보내려면 먼저 대화의 보관을 해제하세요.".into());
        }
        if self.unmoved.contains(conversation_id) {
            return Err(MIGRATION_READ_ONLY.into());
        }
        if !conversation.is_v1() {
            return Err(RT_NOT_V1.into());
        }
        let rt = self.rt.as_ref().ok_or(RT_UNAVAILABLE)?;
        if !rt.enabled {
            return Err("새 실행 구조가 꺼져 있습니다.".into());
        }
        self.ai()?;
        let runtime = &rt.runtime;
        let record = runtime
            .session_record(conversation_id, conversation.session_dir.as_deref())
            .ok_or(RT_UNAVAILABLE)?;
        if !PROVIDERS
            .iter()
            .any(|provider| provider_key(*provider) == conversation.provider)
        {
            return Err("지원하지 않는 대화 공급자입니다.".into());
        }
        Ok((conversation, runtime, record))
    }

    pub(super) fn session_message_account_status(&self, provider: Provider) -> Result<(), String> {
        self.provider_connected(provider)
            .then_some(())
            .ok_or_else(|| ROUTINE_NOT_CONNECTED.into())
    }

    pub(super) fn prepare_session_message(
        &mut self,
        conversation_id: &str,
        preparation: SessionMessagePreparation,
    ) {
        self.prepare_message_provider(preparation, |core| {
            let (chat, _, _) = core.session_message_target(conversation_id)?;
            Ok(provider_from_key(&chat.provider))
        });
    }

    pub(super) fn prepare_message_provider(
        &mut self,
        preparation: SessionMessagePreparation,
        select: impl FnOnce(&Self) -> Result<Provider, String>,
    ) {
        let target = if self.closing {
            Err(SHUTTING_DOWN.into())
        } else if Instant::now() >= preparation.deadline {
            Err(RT_ACCOUNT_CHECK_TIMEOUT.into())
        } else {
            select(self)
        };
        let result = match target {
            Ok(provider) if self.status_known[provider_index(provider)] => self
                .session_message_account_status(provider)
                .map(|()| provider),
            Ok(provider) => match self.ai().and_then(|ai| ai.status(provider)) {
                Ok(()) => {
                    self.session_message_preparations
                        .push((provider, preparation));
                    return;
                }
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        };
        let _ = preparation.answer.send(result);
    }

    pub(super) fn rt_send_session_message(
        &mut self,
        conversation_id: &str,
        text: &str,
    ) -> Result<(), String> {
        let (conversation, runtime, record) = self.session_message_target(conversation_id)?;
        let text = text.trim();
        if text.is_empty() {
            return Err("메시지를 입력해 주세요.".into());
        }
        if text.chars().count() > agent_rt::runtime::MAX_MESSAGE_CHARS {
            return Err(RT_MESSAGE_TOO_LONG.into());
        }

        let provider = provider_from_key(&conversation.provider);
        self.session_message_account_status(provider)?;
        let model = self.require_conversation_model(provider, &conversation.model)?;
        let needs_heal = conversation.model.trim().is_empty();
        runtime
            .open_session(conversation_id, conversation.session_dir.as_deref())
            .map_err(rt_error)?;
        let context = rt_settings(
            &self.workspace,
            conversation,
            &self.memory,
            &self.project_files,
            self.rt_model_info(&model),
        );
        if record.model.provider != conversation.provider || record.model.id != model {
            runtime
                .configure(
                    conversation_id,
                    ModelRef {
                        provider: conversation.provider.clone(),
                        id: model.clone(),
                    },
                    context.clone(),
                )
                .map_err(rt_error)?;
        }
        let first = conversation.title == DEFAULT_CONVERSATION_TITLE
            && runtime
                .summary(conversation_id)
                .map_err(rt_error)?
                .last_row_id
                .is_none();
        let accepted = runtime
            .submit_user_text(conversation_id, text.to_owned(), context)
            .map_err(rt_error)?;
        let queued = matches!(accepted, agent_rt::Accepted::Queued);

        // The runtime has accepted delivery. A workspace save error is reported in
        // the workspace state, so the caller is not told to retry the message.
        if first && !queued {
            let title: String = text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(60)
                .collect();
            let _ = self.workspace.rename_conversation(conversation_id, &title);
        }
        if let Some(conversation) = self
            .workspace
            .conversations
            .iter_mut()
            .find(|conversation| conversation.id == conversation_id)
        {
            if needs_heal && conversation.model.trim().is_empty() {
                conversation.model = model.clone();
            }
            touch_conversation(conversation);
        }
        if needs_heal
            && self.workspace.active_id.as_deref() == Some(conversation_id)
            && self.state.model.trim().is_empty()
        {
            self.state.model = model.clone();
        }
        self.workspace_dirty = true;
        let _ = self.flush_workspace();
        self.refresh_workspace_view();
        let fields = serde_json::json!({ "conversation_id": conversation_id });
        self.reply = self.reply.take().map(|reply| -> CommandReply {
            Box::new(move |result| {
                reply(result.map(|done| CommandDone {
                    queued: Some(queued),
                    fields: Some(fields.to_string()),
                    ..done
                }));
            })
        });
        self.state.error.clear();
        if !queued {
            self.remember_used_model(provider, &model);
        }
        Ok(())
    }

    /// `ai_session_queue_send_now`: a message of the queue goes in as a
    /// steering message at once. A session that was stopped runs it alone.
    pub(super) fn rt_queue_send_now(
        &mut self,
        conversation_id: &str,
        timestamp: i64,
    ) -> Result<(), String> {
        self.ai()?;
        let runtime = self.rt_session(conversation_id)?;
        let conversation = self.workspace.conversation(conversation_id)?;
        let record = runtime
            .session_record(conversation_id, conversation.session_dir.as_deref())
            .ok_or(RT_UNAVAILABLE)?;
        let provider = provider_from_key(&record.model.provider);
        if provider == Provider::ClaudeCode && !conversation.is_ordinary() {
            return Err(RT_CLAUDE_CHAT_ONLY.into());
        }
        if !self.provider_connected(provider) {
            return Err(ROUTINE_NOT_CONNECTED.into());
        }
        let stored_model = if record.model.id.trim().is_empty() {
            conversation.model.as_str()
        } else {
            record.model.id.as_str()
        };
        let model = self.require_conversation_model(provider, stored_model)?;
        let needs_heal = conversation.model.trim().is_empty();
        let settings = rt_settings(
            &self.workspace,
            conversation,
            &self.memory,
            &self.project_files,
            self.rt_model_info(&model),
        );
        if record.model.id != model {
            runtime
                .configure(
                    conversation_id,
                    ModelRef {
                        provider: record.model.provider.clone(),
                        id: model.clone(),
                    },
                    settings.clone(),
                )
                .map_err(rt_error)?;
        }
        runtime
            .send_queued_now_with_context(conversation_id, timestamp, settings)
            .map_err(rt_error)?;
        if needs_heal {
            self.heal_conversation_model(conversation_id, &model);
        }
        self.state.error.clear();
        Ok(())
    }

    /// `ai_session_queue_update`: another text for a message that waits in
    /// the follow-up queue of a session (docs/CEF_CUTOVER.md, 2.2 and 7).
    /// A note the old text had is dropped: the text is sent as it is.
    pub(super) fn rt_queue_update(
        &mut self,
        conversation_id: &str,
        timestamp: i64,
        text: &str,
    ) -> Result<(), String> {
        let text = text.trim();
        if text.is_empty() {
            return Err(RT_QUEUED_EMPTY.into());
        }
        if text.chars().count() > agent_rt::runtime::MAX_MESSAGE_CHARS {
            return Err(RT_MESSAGE_TOO_LONG.into());
        }
        self.rt_session(conversation_id)?
            .update_queued(conversation_id, timestamp, text, Vec::new())
            .map_err(rt_error)?;
        self.state.error.clear();
        Ok(())
    }
}
