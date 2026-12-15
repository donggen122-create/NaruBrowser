//! The legacy global send queue.

use super::*;

/// The attachments of a queued message as it is sent: the text and the
/// images for the provider, the sources for the stored message.
pub(super) fn queued_attachments(
    attachments: &[send_queue::Attachment],
) -> (Vec<PageContext>, Vec<ImageInput>, Vec<MessageAttachment>) {
    let mut context = Vec::new();
    let mut images = Vec::new();
    let mut sources = Vec::new();
    for attachment in attachments {
        let image = attachment.image.as_ref();
        match image {
            Some(image) => images.push(ImageInput {
                name: attachment.title.clone(),
                format: image.mime,
                width: image.width,
                height: image.height,
                data: image.data.clone(),
            }),
            None => context.push(PageContext {
                kind: attachment.kind,
                title: attachment.title.clone(),
                url: attachment.url.clone(),
                text: attachment.text.clone(),
            }),
        }
        sources.push(MessageAttachment {
            kind: attachment.kind,
            title: attachment.title.clone(),
            url: attachment.url.clone(),
            stale: attachment.stale,
            chars: attachment.chars,
            bytes: image.map_or(0, |image| image.data.len()),
            width: image.map_or(0, |image| image.width),
            height: image.map_or(0, |image| image.height),
        });
    }
    (context, images, sources)
}

impl Core {
    /// Rebuilds `ai.queue`: after the queue or the conversations changed,
    /// never per state request.
    pub(super) fn refresh_queue_view(&mut self) {
        let conversations = &self.workspace.conversations;
        self.state.queue = self.queue.view(|id| {
            conversations
                .iter()
                .find(|conversation| conversation.id == id)
                .map(|conversation| conversation.title.clone())
        });
    }

    /// Drops the waiting messages of conversations that no longer exist.
    pub(super) fn prune_queue(&mut self) {
        if !self.state.workspace.ready {
            return;
        }
        let conversations = &self.workspace.conversations;
        self.queue.keep_conversations(|id| {
            conversations
                .iter()
                .any(|conversation| conversation.id == id)
        });
    }

    /// A queue command. The queue is managed while a response is running
    /// too.
    pub(super) fn queue_command(
        &mut self,
        edit: impl FnOnce(&mut SendQueue) -> Result<(), String>,
    ) -> Result<(), String> {
        let result = edit(&mut self.queue);
        self.refresh_queue_view();
        result?;
        self.state.error.clear();
        Ok(())
    }

    /// `ai_send` while a response is running: the message waits with what
    /// it would have been sent with now. The attachments go with it and
    /// leave the screen, as they do when a message is sent.
    pub(super) fn enqueue(
        &mut self,
        provider: Provider,
        model: String,
        prompt: String,
    ) -> Result<(), String> {
        self.require_workspace()?;
        if self.workspace.active().is_some_and(Conversation::is_v1) || self.sends_to_rt() {
            return Err("새 실행 구조에서는 세션별 대기열을 사용하세요.".into());
        }
        self.ai()?;
        let ai = &self.state;
        if provider != ai.provider
            || model != ai.model
            || !ai.models.iter().any(|available| available.id == model)
        {
            return Err("현재 선택한 공급자와 모델로 메시지를 보내세요.".into());
        }
        if !self.provider_connected(provider) {
            return Err(ROUTINE_NOT_CONNECTED.into());
        }
        let mode = send_queue::Mode::Off;
        let prompt = send_queue::clean_prompt(&prompt)?;
        if self.queue.is_full() {
            return Err(send_queue::FULL.into());
        }
        // A tool run reads the live pages itself: it takes no attachment.
        let attachments = if mode == send_queue::Mode::Off {
            if self.state.context.image_count() > 0 && !provider_takes_images(provider) {
                return Err(IMAGE_UNSUPPORTED.into());
            }
            self.state.context.queued()
        } else {
            Vec::new()
        };
        let conversation_id = match self.workspace.active_id.clone() {
            Some(id) => {
                self.mark_conversation_read(&id)?;
                id
            }
            // As a message sent at once does: it opens a conversation.
            None => {
                let mut workspace = self.workspace.clone();
                let id = self.new_conversation(&mut workspace, None, provider, &model)?;
                workspace.set_read_at(&id, unix_millis())?;
                self.commit_workspace(workspace)?;
                id
            }
        };
        let pushed = self.queue.push(send_queue::NewItem {
            conversation_id,
            prompt,
            provider: provider_key(provider).into(),
            model,
            mode,
            attachments,
            queued_at_ms: unix_millis(),
        });
        self.refresh_queue_view();
        pushed?;
        self.clear_page_context();
        self.state.error.clear();
        Ok(())
    }

    /// Sends the first waiting message when nothing else is running.
    /// Returns whether the state may have changed.
    pub(super) fn queue_tick(&mut self) -> bool {
        if !self.queue.waiting() || self.engaged() {
            return false;
        }
        let Some(item) = self.queue.first().cloned() else {
            return false;
        };
        let provider = provider_from_key(&item.provider);
        let origin = Origin::Queue(item.id.clone());
        let result = if item.mode == send_queue::Mode::Off {
            self.send_ai(provider, item.model, item.prompt, origin)
        } else {
            Err(AGENT_UNAVAILABLE.into())
        };
        if let Err(reason) = result {
            self.queue_failed(&item.id, &reason);
        }
        self.refresh_queue_view();
        true
    }

    /// Sending a waiting message failed. When it never became a message
    /// (a check before sending refused it) it stays, and the queue stops
    /// with the reason.
    pub(super) fn queue_failed(&mut self, id: &str, reason: &str) {
        if self.queue.get(id).is_some() {
            self.queue.pause(reason);
        }
        self.refresh_queue_view();
    }
}

#[cfg(test)]
mod s5_queue_tests {
    use super::*;
    use crate::agent_rt::session::{self, ModelRef, PendingExecution, SessionStatus};
    use crate::agent_rt::transcript::{
        self, AssistantContent, AssistantRow, ContentPart, LifecycleEvent, Row, StopReason,
        TurnLifecycleRow, UserRow,
    };

    #[test]
    fn v1_conversation_blocks_legacy_enqueue_and_restore_reconciles_claude_pending_execution() {
        let dir = uuid::Uuid::new_v4().simple().to_string();
        let root = std::env::temp_dir().join(format!("naru-s5-q-{}", &dir[..12]));
        std::fs::create_dir_all(&root).unwrap();

        fn refuse(_: &str) -> Result<(), String> {
            Err("offline test".into())
        }
        let data_dir = root.join(DATA_DIR_NAME);
        std::fs::create_dir_all(&data_dir).unwrap();
        let mut core = Core::new(
            &data_dir,
            Err("offline test".into()),
            refuse,
            Arc::new(Instant::now),
            mcp_client::Config::default(),
            RoutineTime::system(),
        );
        let (tx, _rx) = mpsc::channel();
        core.attach_runtime(
            RtSetup {
                enabled: true,
                fixture: RtFixture::Play(agent_rt::provider::fixture::Scenario::Echo),
                ..RtSetup::default()
            },
            tx,
            agent_rt::browser::BrowserHost::new(agent_rt::browser::BrowserOptions::default()),
        );

        let err = core
            .enqueue(
                Provider::OpenAiCodex,
                "fixture-echo".into(),
                "구형 큐 유입 시도".into(),
            )
            .unwrap_err();
        assert_eq!(err, "새 실행 구조에서는 세션별 대기열을 사용하세요.");
        assert!(!core.queue.waiting());

        // Seed a crashed v1 Claude conversation with `PendingExecution` and verify `rt_restore_runs`.
        let ai_root = data_dir.join("ai");
        let mut record = session::SessionRecord {
            version: session::VERSION,
            id: "claude-s5-restore".into(),
            status: SessionStatus::Running,
            permission_mode: agent_rt::PermissionMode::Guard,
            cwd: root.to_string_lossy().into_owned(),
            parent_id: None,
            side_chat_parent_id: None,
            side_chat_system_shared: None,
            routine_id: None,
            final_confirm: false,
            permission: Default::default(),
            model: ModelRef {
                provider: "claude-code".into(),
                id: "sonnet".into(),
            },
            thinking_level: None,
            fast_mode: None,
            tool_state: Default::default(),
            system_prompt: String::new(),
            prompt_signature: String::new(),
            fork: None,
            todos: Vec::new(),
            queued_messages: Vec::new(),
            steering_messages: Vec::new(),
            pending_subagent_events: Vec::new(),
            tabs: Vec::new(),
            active_tab: None,
            suspension: None,
            pending_execution: Some(PendingExecution {
                run_id: "r1".into(),
                call_id: "c1".into(),
                provider_call_id: "p1".into(),
                tool_name: "fill".into(),
                args_digest: "d1".into(),
                approval_digest: None,
                assistant_row: 0,
                committed_at_ms: 20,
            }),
            resume_attempts: 0,
            imported: None,
            transcript_revision: 0,
            branched_from: None,
            created_at_ms: 10,
            updated_at_ms: 20,
        };
        let session_dir = session::create_dir(&ai_root, "2026-11-22", &record).unwrap();
        let mut tx = transcript::Transcript::open(&session_dir.join(transcript::FILE_NAME))
            .unwrap()
            .transcript;
        tx.append(&Row::TurnLifecycle(TurnLifecycleRow {
            timestamp: 10,
            event: LifecycleEvent::Start,
            turn_id: "t1".into(),
            run_id: "r1".into(),
            status: None,
        }))
        .unwrap();
        tx.append(&Row::User(UserRow {
            timestamp: 11,
            content: vec![ContentPart::text("입력해 줘")],
            metadata: None,
        }))
        .unwrap();
        let a_row = tx
            .append(&Row::Assistant(AssistantRow {
                timestamp: 12,
                content: vec![AssistantContent::ToolCall {
                    id: "c1".into(),
                    name: "fill".into(),
                    arguments: serde_json::json!({"value": "x"}),
                }],
                stop_reason: StopReason::ToolUse,
                error_message: None,
                provider: "claude-code".into(),
                model: "sonnet".into(),
                usage: None,
                provider_data: Some(serde_json::json!({"naru_scoped_browser": true})),
            }))
            .unwrap();
        record.pending_execution.as_mut().unwrap().assistant_row = a_row;
        session::save(&session_dir, &record).unwrap();

        core.rt_restore_runs(true);

        let cleaned = session::load(&session_dir).unwrap();
        assert!(cleaned.pending_execution.is_none());
        assert_eq!(cleaned.status, SessionStatus::Interrupted);
        let runtime = &core.rt.as_ref().unwrap().runtime;
        let rows = runtime.rows("claude-s5-restore", None, 50).unwrap().rows;
        assert!(rows.iter().any(|r| {
            r["role"] == "toolResult" && r["toolCallId"] == "c1" && r["isError"] == true
        }));

        drop(core);
        let _ = std::fs::remove_dir_all(&root);
    }
}
