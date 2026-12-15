//! Provider state and chat or browser-agent runs of the legacy runtime.

use super::*;

pub(super) fn provider_index(provider: Provider) -> usize {
    provider.index()
}

pub(super) fn provider_key(provider: Provider) -> &'static str {
    provider.key()
}

pub(super) fn provider_from_key(key: &str) -> Provider {
    Provider::from_key(key).unwrap_or(Provider::OpenAiCodex)
}

pub(super) fn first_model(models: &[AiModel]) -> String {
    models
        .first()
        .map(|model| model.id.clone())
        .unwrap_or_default()
}

pub(super) fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Adds the user message and the answer that is about to stream to the
/// conversation, and returns the id of the answer. `background`: a routine
/// or the queue sends the message.
pub(super) fn prepare_response(
    workspace: &mut Workspace,
    id: &str,
    provider: Provider,
    model: &str,
    user: StoredMessage,
    background: bool,
) -> Result<String, String> {
    let conversation = workspace
        .conversations
        .iter_mut()
        .find(|item| item.id == id && (background || !item.archived))
        .ok_or("응답을 시작할 대화를 찾을 수 없습니다.")?;
    let suggest_title =
        conversation.messages.is_empty() && conversation.title == DEFAULT_CONVERSATION_TITLE;
    if !background {
        // A message sent in the background leaves the model of its
        // conversation, which is the user's choice: the answer names its
        // own author.
        conversation.model = model.to_owned();
    }
    if suggest_title {
        let title: String = user
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(60)
            .collect();
        workspace.rename_conversation(id, &title)?;
    }
    workspace.push_message(id, user)?;
    let assistant = StoredMessage::new(
        "assistant",
        String::new(),
        "streaming",
        Some(MessageAuthor {
            provider: provider_key(provider).into(),
            model: model.into(),
        }),
    );
    let assistant_message_id = assistant.id.clone();
    workspace.push_message(id, assistant)?;
    Ok(assistant_message_id)
}

pub(super) fn streaming_response<'a>(
    messages: &'a mut [StoredMessage],
    id: &str,
) -> Option<&'a mut StoredMessage> {
    messages.iter_mut().find(|message| {
        message.id == id && message.role == "assistant" && message.status == "streaming"
    })
}

pub(super) fn complete_history(messages: &[StoredMessage]) -> Vec<ChatMessage> {
    let mut pairs = Vec::new();
    let mut chars = 0;
    for pair in messages.as_chunks::<2>().0.iter().rev() {
        if pair[0].role != "user"
            || pair[1].role != "assistant"
            || pair.iter().any(|message| message.status != "complete")
        {
            continue;
        }
        let size = pair
            .iter()
            .map(|message| message.text.chars().count())
            .sum::<usize>();
        if pairs.len() == 6 || chars + size > MAX_HISTORY_CHARS {
            break;
        }
        chars += size;
        pairs.push(pair);
    }
    pairs
        .into_iter()
        .rev()
        .flat_map(|pair| {
            pair.iter().map(|message| ChatMessage {
                role: message.role.clone(),
                text: message.text.clone(),
            })
        })
        .collect()
}

pub(super) fn valid_openai_login_url(input: &str) -> bool {
    if input.len() > 16_384 || input.chars().any(char::is_control) {
        return false;
    }
    url::Url::parse(input).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str() == Some("auth.openai.com")
            && url.port_or_known_default() == Some(443)
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/api/accounts/authorize"
            && url.fragment().is_none()
    })
}

/// Opens a verified address in the system browser.
pub(super) fn open_system_target(target: &str) -> Result<(), String> {
    use windows::{
        core::PCWSTR,
        Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    };
    if target.contains('\0') {
        return Err("시스템에서 열 수 없는 주소입니다.".into());
    }
    let verb: Vec<u16> = "open".encode_utf16().chain(Some(0)).collect();
    let target: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize <= 32 {
        Err("시스템 브라우저 또는 다운로드 폴더를 열지 못했습니다.".into())
    } else {
        Ok(())
    }
}

impl Core {
    pub(super) fn ai(&self) -> Result<&AiManager, String> {
        self.ai
            .as_ref()
            .ok_or_else(|| "AI 모듈을 초기화하지 못했습니다. 앱을 다시 실행해 주세요.".into())
    }

    /// Whether what the user is doing has to end first. A routine's run does
    /// not count: the user goes on while it runs.
    pub(super) fn idle_ai(&self) -> Result<(), String> {
        if self.foreground_running() || self.pending_login.is_some() {
            Err("진행 중인 응답 또는 로그인을 먼저 마치거나 취소하세요.".into())
        } else {
            Ok(())
        }
    }

    /// The running response is a routine's.
    fn background_run(&self) -> bool {
        self.active_request
            .as_ref()
            .is_some_and(|request| request.background)
    }

    /// A response the user asked for is running.
    pub(super) fn foreground_running(&self) -> bool {
        self.state.running && !self.background_run()
    }

    /// Whether a turn of a conversation of the project runs or waits for an
    /// answer of the user. Linked files only count for turns that start
    /// later, so they are not changed under one.
    pub(super) fn project_turn_pending(&self, project_id: &str) -> bool {
        self.workspace
            .conversations
            .iter()
            .filter(|conversation| conversation.project_id.as_deref() == Some(project_id))
            .any(|conversation| {
                if conversation.is_v1() {
                    self.rt_session(&conversation.id)
                        .and_then(|runtime| runtime.summary(&conversation.id).map_err(rt_error))
                        .is_ok_and(|summary| {
                            matches!(
                                summary.status,
                                SessionStatus::Running | SessionStatus::Suspended
                            )
                        })
                } else {
                    self.state.running
                        && self
                            .active_request
                            .as_ref()
                            .is_some_and(|request| request.conversation_id == conversation.id)
                }
            })
    }

    /// One response at a time: what cannot wait in the queue (an account
    /// change, a task sent again) is refused while a routine runs or a
    /// queued message is being sent.
    pub(super) fn no_background_run(&self) -> Result<(), String> {
        if let Some(run) = &self.routine_run {
            return Err(format!(
                "루틴 「{}」이(가) 실행 중입니다. 끝난 뒤 다시 시도해 주세요.",
                run.name
            ));
        }
        if self
            .active_request
            .as_ref()
            .is_some_and(|request| request.background)
        {
            return Err(QUEUE_SENDING.into());
        }
        Ok(())
    }

    /// A response is running or about to start, whoever asked for it: a
    /// message sent now waits in the queue.
    pub(super) fn busy(&self) -> bool {
        self.state.running || self.active_request.is_some() || self.routine_run.is_some()
    }

    pub(super) fn clear_page_context(&mut self) {
        self.state.context.clear();
    }

    /// `POST /v1/attach-file`: a file the user chose, dropped or pasted.
    /// `name` is the percent-encoded name header and `content_type` the
    /// MIME type the browser gave. What the bytes are is decided here,
    /// whatever the page checked before.
    ///
    /// While the conversation shown runs on the new agent runtime (or
    /// there is none and the next one will), the file is kept until its
    /// message is sent and the answer describes it (`Some`,
    /// docs/CEF_R5_CONTEXT.md 9.1). In a conversation of the old structure
    /// (docs/CEF_C11_FILES.md) a text file joins `ai.context` with its
    /// text and an image with its bytes; over a limit nothing changes.
    ///
    /// A `.docx` arrives as the text extracted from it on the upload's own
    /// thread (`conversion`, [`file_attach::convert_upload`]): a
    /// conversation of the new runtime stages that text as a plain text
    /// file; the old structure takes no Word document.
    pub(super) fn attach_file(
        &mut self,
        name: &str,
        content_type: &str,
        pasted: bool,
        provenance: Option<crate::ai::claude_image::ImageProvenance>,
        bytes: Vec<u8>,
        conversion: file_attach::Conversion,
    ) -> Result<Option<serde_json::Value>, String> {
        use file_attach::Conversion;
        if provenance
            .as_ref()
            .is_some_and(crate::ai::claude_image::ImageProvenance::is_blocked)
        {
            return Err(
                crate::ai::claude_image::ClaudeImageError::SensitiveSourceBlocked
                    .user_message()
                    .into(),
            );
        }
        if self.sends_to_rt() {
            return match conversion {
                Conversion::AsIs => {
                    self.stage_file_with_provenance(name, content_type, pasted, provenance, bytes)
                }
                Conversion::DocxText => self.stage_document_text(name, bytes, "docx"),
                Conversion::PptxText => self.stage_document_text(name, bytes, "pptx"),
                Conversion::XlsxText => self.stage_document_text(name, bytes, "xlsx"),
                Conversion::HwpxText => self.stage_document_text(name, bytes, "hwpx"),
                Conversion::Refused(reason) => Err(reason),
            }
            .map(Some);
        }
        if conversion != Conversion::AsIs {
            return Err(file_attach::UNSUPPORTED.into());
        }
        self.attach_context_file(name, content_type, bytes)?;
        Ok(None)
    }

    /// The upload of a conversation of the old structure.
    fn attach_context_file(
        &mut self,
        name: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> Result<(), String> {
        if self.foreground_running() {
            return Err(FILE_RUNNING.into());
        }
        let name = file_attach::decode_name(name)?;
        match file_attach::classify(&name, content_type, bytes)? {
            Upload::Text(file) => self.state.context.add_file(file)?,
            Upload::Image(image) => {
                if !provider_takes_images(self.state.provider) {
                    return Err(IMAGE_UNSUPPORTED.into());
                }
                if self.state.provider == Provider::ClaudeCode {
                    file_attach::validate_claude_image_upload(image.data.bytes(), image.format)?;
                }
                self.state.context.add_image(image)?;
            }
        }
        self.state.error.clear();
        Ok(())
    }

    /// The error of the running response: a routine's stays with its run.
    pub(super) fn set_run_error(&mut self, message: String) {
        match self.routine_run.as_mut() {
            Some(run) if self.active_request.as_ref().is_some_and(|r| r.background) => {
                run.error = message;
            }
            _ => self.state.error = message,
        }
    }

    pub(super) fn select_ai(
        &mut self,
        provider: Provider,
        requested_model: &str,
    ) -> Result<(), String> {
        self.idle_ai()?;
        if self
            .workspace
            .active()
            .is_some_and(|conversation| conversation.archived)
        {
            return Err("보관된 대화의 모델은 바꿀 수 없습니다. 먼저 보관을 해제하세요.".into());
        }
        let models = &self.model_cache[provider_index(provider)];
        let model = if requested_model.is_empty() {
            first_model(models)
        } else {
            if !models.iter().any(|model| model.id == requested_model) {
                return Err("현재 공급자의 사용 가능한 모델을 선택하세요.".into());
            }
            requested_model.to_owned()
        };
        if let Some(conversation) = self.workspace.active() {
            if conversation.is_v1() && conversation.provider != provider_key(provider) {
                let runtime = self.rt_session(&conversation.id)?;
                runtime
                    .check_provider_change(&conversation.id, provider_key(provider))
                    .map_err(rt_error)?;
            }
            self.edit_workspace(|workspace| {
                let conversation = workspace
                    .active_mut()
                    .expect("an active conversation exists");
                conversation.provider = provider_key(provider).into();
                conversation.model.clone_from(&model);
                touch_conversation(conversation);
                Ok(())
            })?;
        }
        self.select_provider(provider);
        self.state.workspace.composer_model_selected = self.workspace.active_id.is_none();
        self.state.model = model;
        self.state.models = self.model_cache[provider_index(provider)].clone();
        self.state.error.clear();
        Ok(())
    }

    pub(super) fn select_provider(&mut self, provider: Provider) {
        self.state.provider = provider;
    }

    /// The running request, when the event belongs to it. A response the
    /// user asked for is in the conversation shown; a routine's or a queued
    /// one may be anywhere.
    fn matching_request(&self, provider: Provider, request_id: u64) -> Option<&ActiveRequest> {
        self.active_request.as_ref().filter(|request| {
            request.provider == provider
                && request.request_id == request_id
                && (request.background
                    || self.workspace.active_id.as_deref()
                        == Some(request.conversation_id.as_str()))
        })
    }

    pub(super) fn cancel_legacy_response(&mut self) -> Result<(), String> {
        self.ai()?.cancel()?;
        self.finish_response("cancelled")?;
        self.state.error.clear();
        Ok(())
    }

    pub(super) fn stop_conversation(&mut self, id: &str) -> Result<(), String> {
        self.require_workspace()?;
        let target = self.workspace.conversation(id)?;
        if target.archived || !target.is_ordinary() {
            return Err("보관하지 않은 일반 대화의 실행만 중지할 수 있습니다.".into());
        }
        if target.is_v1() {
            if !self
                .rt_runtime()?
                .interrupt_active(id, target.session_dir.as_deref())
                .map_err(rt_error)?
            {
                return Err(CONVERSATION_NOT_RUNNING.into());
            }
            self.rt_stop_subagents(id, &agent_rt::Command::Interrupt);
        } else {
            // A queued legacy request can run in a conversation that is not shown.
            if !self
                .active_request
                .as_ref()
                .is_some_and(|request| request.conversation_id == id && !request.routine)
            {
                return Err(CONVERSATION_NOT_RUNNING.into());
            }
            self.cancel_legacy_response()?;
        }
        Ok(())
    }

    pub(super) fn finish_response(&mut self, status: &str) -> Result<(), String> {
        let routine = self.active_request.as_ref().map(|request| request.routine);
        let result = self.finish_stored_response(status);
        let completed = status == "complete" && result.is_ok();
        match routine {
            // The response of a routine run ends that run. How it ended
            // says nothing about the messages that wait.
            Some(true) => self.finish_routine_run(if result.is_ok() { status } else { "error" }),
            // The waiting messages were written to follow this answer.
            Some(false) if !completed => {
                self.queue.pause(send_queue::STOPPED);
                self.refresh_queue_view();
            }
            _ => {}
        }
        result
    }

    fn finish_stored_response(&mut self, status: &str) -> Result<(), String> {
        let Some(request) = self.active_request.take() else {
            return Ok(());
        };
        self.state.running = false;
        let shown = !request.background
            || self.workspace.active_id.as_deref() == Some(request.conversation_id.as_str());
        let conversation = self
            .workspace
            .conversations
            .iter_mut()
            .find(|conversation| conversation.id == request.conversation_id)
            .ok_or("응답을 저장할 대화를 찾을 수 없습니다.")?;
        let stored = streaming_response(&mut conversation.messages, &request.assistant_message_id)
            .ok_or("저장할 AI 응답을 찾을 수 없습니다.")?;
        if shown {
            match streaming_response(&mut self.state.messages, &request.assistant_message_id) {
                Some(message) => {
                    message.status = status.into();
                    stored.text.clone_from(&message.text);
                }
                None if !request.background => {
                    return Err("저장할 AI 응답을 찾을 수 없습니다.".into());
                }
                None => {}
            }
        }
        stored.status = status.into();
        touch_conversation(conversation);
        self.workspace_dirty = true;
        let result = self.flush_workspace();
        if let Err(error) = &result {
            if let Some(message) = self
                .state
                .messages
                .iter_mut()
                .find(|message| message.id == request.assistant_message_id)
            {
                message.status = "error".into();
            }
            match self.routine_run.as_mut() {
                Some(run) if request.background => run.error.clone_from(error),
                _ => self.state.error.clone_from(error),
            }
        }
        self.refresh_workspace_view();
        result
    }

    pub(super) fn refresh_ai_status(&mut self) {
        for provider in PROVIDERS {
            let result = self.ai().and_then(|manager| manager.status(provider));
            if let Err(error) = result {
                self.state.error = error;
            }
        }
    }

    /// Sends a message and starts its response. The user's goes to the
    /// conversation shown, with what is attached. A routine's goes to the
    /// conversation the routine names (or a new one), a queued one to the
    /// conversation it was queued in, with the attachments it was queued
    /// with. Neither changes anything the user sees elsewhere: not the
    /// conversation shown, the model, the tool mode or the attachments.
    pub(super) fn send_ai(
        &mut self,
        provider: Provider,
        model: String,
        prompt: String,
        origin: Origin,
    ) -> Result<(), String> {
        // A queued message is sent as it is in the queue now.
        let item = match &origin {
            Origin::Queue(id) => Some(self.queue.get(id).cloned().ok_or(QUEUE_ITEM_GONE)?),
            _ => None,
        };
        let (provider, model, prompt) = match &item {
            Some(item) => (
                provider_from_key(&item.provider),
                item.model.clone(),
                item.prompt.clone(),
            ),
            None => (provider, model, prompt),
        };
        let background = !matches!(origin, Origin::User { .. });
        if !background {
            self.no_background_run()?;
        }
        if let Origin::User { expected_active_id } = &origin {
            self.require_composer_conversation(expected_active_id.as_deref())?;
        }
        self.idle_ai()?;
        self.require_workspace()?;
        self.ai()?;
        let ai = &self.state;
        if background {
            if !self.model_cache[provider_index(provider)]
                .iter()
                .any(|available| available.id == model)
            {
                return Err(origin.pick(ROUTINE_MODEL_GONE, QUEUE_MODEL_GONE).into());
            }
        } else if provider != ai.provider
            || model != ai.model
            || !ai.models.iter().any(|available| available.id == model)
        {
            return Err("현재 선택한 공급자와 모델로 메시지를 보내세요.".into());
        }
        if !self.provider_connected(provider) {
            return Err(ROUTINE_NOT_CONNECTED.into());
        }
        let prompt = prompt.trim().to_owned();
        if prompt.is_empty() || prompt.chars().count() > 8_000 {
            return Err("메시지는 1~8,000자여야 합니다.".into());
        }
        // `/name` calls a skill (docs/CEF_C12_SKILLS.md). The message is
        // read here, when it is sent: by the user, as a waiting message of
        // the queue, by a routine, with or without the tools. A name that is
        // not a skill in use is refused before anything is stored. The
        // message keeps what was typed; the provider is asked what follows
        // the name, under the skill's instructions.
        let skills::Resolved {
            prompt: request_prompt,
            skill,
        } = self.skills.resolve(&prompt)?;
        let request_id = self
            .next_request
            .checked_add(1)
            .ok_or("AI 요청 번호 한도에 도달했습니다.")?;
        let mut workspace = self.workspace.clone();
        let target = match &origin {
            Origin::User { .. } => None,
            Origin::Routine(routine) => Some(routine.target.conversation_id()),
            Origin::Queue(_) => Some(item.as_ref().map(|item| item.conversation_id.as_str())),
        };
        let conversation_id = match target {
            None => match &workspace.active_id {
                Some(id) => id.clone(),
                None => self.new_conversation(&mut workspace, None, provider, &model)?,
            },
            Some(Some(id)) => id.to_owned(),
            Some(None) => {
                // A new conversation that does not become the one shown.
                let shown = workspace.active_id.clone();
                let id = self.new_conversation(&mut workspace, None, provider, &model)?;
                if let Origin::Routine(routine) = &origin {
                    workspace
                        .conversations
                        .last_mut()
                        .expect("the conversation was just added")
                        .routine_run = Some(routine.mark.id.clone());
                }
                workspace.active_id = shown;
                id
            }
        };
        let conversation = if background {
            workspace
                .conversations
                .iter()
                .find(|conversation| conversation.id == conversation_id)
                .ok_or(origin.pick(ROUTINE_CONVERSATION_GONE, QUEUE_CONVERSATION_GONE))?
        } else {
            workspace
                .active()
                .expect("a conversation was selected or created")
        };
        if background && conversation.archived {
            return Err(origin
                .pick(ROUTINE_CONVERSATION_ARCHIVED, QUEUE_CONVERSATION_ARCHIVED)
                .into());
        }
        // The messages of a conversation of the new agent runtime are the
        // rows of its session, never `messages`.
        if conversation.is_v1() {
            return Err(RT_NO_BACKGROUND.into());
        }
        // Whoever sends it: a routine and the queue are refused too.
        if self.unmoved.contains(&conversation.id) {
            return Err(MIGRATION_READ_ONLY.into());
        }
        let history = complete_history(&conversation.messages);
        let instructions = merge_instructions(
            conversation
                .project_id
                .as_deref()
                .and_then(|id| workspace.projects.iter().find(|project| project.id == id))
                .map(|project| {
                    legacy_project_files(
                        &project.instructions,
                        self.project_files.files(&project.id),
                    )
                }),
            conversation_memory(conversation, &self.memory),
            skill.as_ref().map(|skill| skill.block.clone()),
        );
        // A tool run reads the live pages itself: it takes no attachment
        // (the attach commands are refused in tool mode). What is attached
        // now is for the user's next message, never for a routine's; a
        // queued message has the copies that were made when it was queued.
        let (context, images, sources) = match &item {
            Some(item) => queued_attachments(&item.attachments),
            None if background => Default::default(),
            None => (
                ai.context.contexts(),
                ai.context.images(),
                ai.context.sources(),
            ),
        };
        // The provider may have been changed after an image was attached.
        // Nothing was stored yet: the message is not sent, the attachments
        // stay.
        if !images.is_empty() && !provider_takes_images(provider) {
            return Err(IMAGE_UNSUPPORTED.into());
        }
        if provider == Provider::ClaudeCode {
            if images.len() > crate::ai::claude_image::MAX_CLAUDE_TURN_IMAGES {
                return Err(
                    crate::ai::claude_image::ClaudeImageError::TooManyImages
                        .user_message()
                        .into(),
                );
            }
            for image in &images {
                file_attach::validate_claude_image_upload(image.data.bytes(), image.format)?;
            }
        }
        let request = ChatRequest {
            request_id,
            provider,
            model: model.clone(),
            prompt: request_prompt,
            instructions,
            context,
            image_provenance: (!images.is_empty())
                .then(crate::ai::claude_image::ImageProvenance::default),
            images,
            history,
        };
        let mut user = StoredMessage::new("user", prompt, "complete", None);
        user.attachments = sources;
        user.queued = item.is_some();
        user.skill = skill.map(|skill| SkillMark {
            name: skill.name,
            title: skill.title,
        });
        let queued = item.map(|item| item.id);
        let routine = match origin {
            Origin::Routine(routine) => {
                user.routine = Some(routine.mark);
                true
            }
            _ => false,
        };
        let assistant_message_id = prepare_response(
            &mut workspace,
            &conversation_id,
            request.provider,
            &request.model,
            user,
            background,
        )?;
        if !background {
            workspace.set_read_at(&conversation_id, unix_millis())?;
        }
        self.commit_workspace(workspace)?;
        if let Some(id) = &queued {
            // It is a message of its conversation now.
            self.queue.sent(id);
            self.refresh_queue_view();
        } else if background {
            if let Some(run) = self.routine_run.as_mut() {
                run.conversation_id = Some(conversation_id.clone());
            }
        } else {
            // The attachments belong to this message, which now names their
            // sources; the next message starts without any.
            self.clear_page_context();
        }
        self.next_request = request_id;
        self.active_request = Some(ActiveRequest {
            provider,
            request_id,
            conversation_id,
            assistant_message_id,
            background,
            routine,
        });
        self.output_chars = 0;
        if !background {
            // `ai.running` and `ai.error` are the user's; in the background
            // `sync_state` shows the run only in its own conversation.
            self.state.running = true;
            self.state.error.clear();
        }
        let result = self.ai()?.send(request);
        if let Err(error) = result {
            if background {
                self.set_run_error(error.clone());
            }
            return match self.finish_response("error") {
                Ok(()) => Err(error),
                Err(save_error) => Err(format!("{error}\n{save_error}")),
            };
        }
        if !background {
            self.remember_used_model(provider, &model);
        }
        Ok(())
    }

    pub(super) fn ai_event(&mut self, event: AiEvent) {
        match event {
            AiEvent::AgentToolRequested { .. } | AiEvent::AgentProgress { .. } => {}
            AiEvent::Status {
                provider,
                available,
                connected,
                account,
                detail,
            } => {
                let cached_models = &self.model_cache[provider_index(provider)];
                if let Some(status) = self
                    .state
                    .providers
                    .iter_mut()
                    .find(|status| status.provider == provider)
                {
                    let custom_models = std::mem::take(&mut status.custom_models);
                    let verified = if connected { status.verified } else { false };
                    let models = if connected {
                        cached_models.clone()
                    } else {
                        Vec::new()
                    };
                    let testing = status.testing;
                    *status = ProviderStatus {
                        provider,
                        available,
                        connected,
                        verified,
                        account,
                        detail,
                        custom_models,
                        models,
                        testing,
                    };
                }
                self.status_known[provider_index(provider)] = true;
                if self.state.provider == provider {
                    self.select_provider(provider);
                }
                let result = self.session_message_account_status(provider).map(|()| provider);
                self.session_message_preparations
                    .retain(|(requested, preparation)| {
                        if *requested != provider {
                            return true;
                        }
                        let result = if Instant::now() < preparation.deadline {
                            result.clone()
                        } else {
                            Err(RT_ACCOUNT_CHECK_TIMEOUT.into())
                        };
                        let _ = preparation.answer.send(result);
                        false
                    });
            }
            AiEvent::ByokMeta {
                provider,
                custom_models,
                testing,
                verified,
            } => {
                if let Some(status) = self
                    .state
                    .providers
                    .iter_mut()
                    .find(|status| status.provider == provider)
                {
                    status.custom_models = custom_models;
                    status.testing = testing;
                    status.verified = verified;
                }
            }
            AiEvent::Models { provider, models } => {
                // What a model supports is worked out once, here.
                let models: Vec<AiModel> = if matches!(
                    provider,
                    Provider::OpenAiCodex
                        | Provider::OpenAiApi
                        | Provider::AnthropicApi
                        | Provider::GeminiApi
                ) {
                    models.into_iter().map(AiModel::with_options).collect()
                } else {
                    models
                };
                self.model_cache[provider_index(provider)] = models.clone();
                if let Some(status) = self
                    .state
                    .providers
                    .iter_mut()
                    .find(|status| status.provider == provider)
                {
                    status.models = if status.connected {
                        models.clone()
                    } else {
                        Vec::new()
                    };
                }
                if self.state.provider == provider {
                    let busy = self.foreground_running();
                    let active_model = self.workspace.active().map(|item| item.model.as_str());
                    let ai = &mut self.state;
                    if !busy
                        && active_model.is_none_or(str::is_empty)
                        && !models.iter().any(|model| model.id == ai.model)
                    {
                        ai.model = first_model(&models);
                    }
                    ai.models = models;
                }
                self.restore_empty_composer_model();
            }
            AiEvent::LoginUrl { provider, url } => {
                if self.pending_login != Some(provider) || self.login_cancelled {
                    return;
                }
                if provider == Provider::OpenAiCodex {
                    if !valid_openai_login_url(&url) {
                        self.state.error = "공식 ChatGPT 로그인 주소 검증에 실패했습니다.".into();
                        let _ = self.ai().and_then(AiManager::cancel_login);
                        self.login_cancelled = true;
                        return;
                    }
                    if let Err(error) = (self.open_target)(&url) {
                        self.state.error = error;
                    }
                }
                // Claude's official CLI opens its browser; display its URL as text only.
                self.state.login_url = Some(url);
            }
            AiEvent::LoginCompleted {
                provider,
                success,
                message,
            } => {
                if self.pending_login != Some(provider) {
                    return;
                }
                let cancelled = self.login_cancelled;
                self.pending_login = None;
                self.login_cancelled = false;
                self.state.login_busy = false;
                self.state.login_url = None;
                if success && !cancelled {
                    self.state.error.clear();
                } else {
                    self.state.error = message;
                }
            }
            AiEvent::Delta {
                provider,
                request_id,
                text,
            } => {
                let Some(request) = self.matching_request(provider, request_id) else {
                    return;
                };
                let conversation_id = request.conversation_id.clone();
                let assistant_message_id = request.assistant_message_id.clone();
                let remaining = MAX_MESSAGE_CHARS.saturating_sub(self.output_chars);
                let incoming = text.chars().count();
                // The text goes to the conversation shown (when the answer
                // is in it) and to the stored one, which a routine's answer
                // may be in without being shown.
                let shown = if self.workspace.active_id.as_deref() == Some(conversation_id.as_str())
                {
                    streaming_response(&mut self.state.messages, &assistant_message_id)
                } else {
                    None
                };
                let stored = self
                    .workspace
                    .conversations
                    .iter_mut()
                    .find(|conversation| conversation.id == conversation_id)
                    .and_then(|conversation| {
                        streaming_response(&mut conversation.messages, &assistant_message_id)
                    });
                if shown.is_none() && stored.is_none() {
                    return;
                }
                for message in [shown, stored].into_iter().flatten() {
                    message.text.extend(text.chars().take(remaining));
                }
                self.output_chars += incoming.min(remaining);
                if incoming > remaining {
                    let _ = self.ai().and_then(AiManager::cancel);
                    self.set_run_error("응답이 128,000자 상한을 넘어 중지했습니다.".into());
                    let _ = self.finish_response("error");
                }
            }
            AiEvent::Completed {
                provider,
                request_id,
                cancelled,
            } => {
                if self.matching_request(provider, request_id).is_none() {
                    return;
                }
                let _ = self.finish_response(if cancelled { "cancelled" } else { "complete" });
            }
            AiEvent::Error {
                provider,
                request_id,
                message,
            } => {
                if let Some(request_id) = request_id {
                    if self.matching_request(provider, request_id).is_none() {
                        return;
                    }
                    self.set_run_error(message);
                    let _ = self.finish_response("error");
                } else if self.state.provider == provider || self.pending_login == Some(provider) {
                    self.state.error = message;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_status_exposes_cached_models_for_all_connected_subscription_providers() {
        let dir =
            std::env::temp_dir().join(format!("naru-legacy-chat-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        fn refuse(_: &str) -> Result<(), String> {
            Err("시험에서는 열지 않습니다.".into())
        }
        let mut core = Core::new(
            &dir,
            Err("시험용 AI 없음".into()),
            refuse,
            Arc::new(Instant::now),
            mcp_client::Config::default(),
            RoutineTime::system(),
        );

        // Connect both OpenAiCodex and ClaudeCode and deliver model lists for each.
        for (provider, model_id, model_name) in [
            (Provider::OpenAiCodex, "gpt-5.4", "GPT-5.4"),
            (Provider::ClaudeCode, "sonnet", "Claude Sonnet"),
        ] {
            core.ai_event(AiEvent::Status {
                provider,
                available: true,
                connected: true,
                account: Some("user@example.com".into()),
                detail: "연결됨".into(),
            });
            core.ai_event(AiEvent::Models {
                provider,
                models: vec![AiModel {
                    id: model_id.into(),
                    name: model_name.into(),
                    ..AiModel::default()
                }],
            });
        }

        // Active chat provider is OpenAiCodex, yet BOTH providers expose their cached models.
        assert_eq!(core.state.provider, Provider::OpenAiCodex);
        let openai = core
            .state
            .providers
            .iter()
            .find(|p| p.provider == Provider::OpenAiCodex)
            .unwrap();
        let claude = core
            .state
            .providers
            .iter()
            .find(|p| p.provider == Provider::ClaudeCode)
            .unwrap();
        assert_eq!(openai.models.len(), 1);
        assert_eq!(openai.models[0].id, "gpt-5.4");
        assert_eq!(claude.models.len(), 1);
        assert_eq!(claude.models[0].id, "sonnet");

        // Disconnecting ClaudeCode clears only ClaudeCode's ProviderStatus.models.
        core.ai_event(AiEvent::Status {
            provider: Provider::ClaudeCode,
            available: true,
            connected: false,
            account: None,
            detail: "연결되지 않음".into(),
        });
        let openai = core
            .state
            .providers
            .iter()
            .find(|p| p.provider == Provider::OpenAiCodex)
            .unwrap();
        let claude = core
            .state
            .providers
            .iter()
            .find(|p| p.provider == Provider::ClaudeCode)
            .unwrap();
        assert_eq!(openai.models.len(), 1);
        assert!(claude.models.is_empty());
    }
}
