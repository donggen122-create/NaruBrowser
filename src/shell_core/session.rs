//! Runtime session creation, settings, edits, branches, and answers.

use super::*;

/// The text of an error of the runtime for the user.
pub(super) fn rt_error(error: RuntimeError) -> String {
    match error {
        RuntimeError::NotFound => "대화의 세션 폴더를 찾을 수 없습니다.".into(),
        RuntimeError::Busy => "진행 중인 응답을 먼저 마치거나 중지하세요.".into(),
        RuntimeError::RunLimit => {
            "동시에 실행할 수 있는 작업 수를 넘었습니다. 다른 작업이 끝난 뒤 다시 시도해 주세요."
                .into()
        }
        RuntimeError::NothingToContinue => "이어서 할 작업이 없습니다.".into(),
        RuntimeError::NotWaiting => RT_NOT_WAITING.into(),
        RuntimeError::ToolApprovalUnavailable => "이 Claude 대화에서는 대기 중인 도구를 실행할 수 없습니다. 거절하거나 요청을 중지할 수 있습니다.".into(),
        RuntimeError::QueueConflict => RT_QUEUE_CONFLICT.into(),
        RuntimeError::Closing => SHUTTING_DOWN.into(),
        RuntimeError::TurnEnded => RT_TURN_ENDED.into(),
        RuntimeError::QueueMoveConflict => RT_QUEUE_MOVE_CONFLICT.into(),
        RuntimeError::QueueFull => RT_QUEUE_FULL.into(),
        // The sentence of the refusal itself.
        RuntimeError::Edit(error) => error.text().to_owned(),
        RuntimeError::Branch(error) => error.text(),
        RuntimeError::Attachment(error) => {
            use agent_rt::AttachmentError as E;
            match error {
                E::TooMany => RT_TOO_MANY_ATTACHMENTS,
                E::FileMissing => RT_FILE_GONE,
                E::FolderMissing => RT_FOLDER_GONE,
                E::TabForbidden => RT_TAB_FORBIDDEN,
            }
            .into()
        }
        RuntimeError::Invalid(message) | RuntimeError::Io(message) => {
            format!("새 실행 구조에서 요청을 처리하지 못했습니다: {message}")
        }
    }
}

/// The text of a refused change of the agent settings for the user.
pub(super) fn settings_error(error: agent_rt::SettingsError) -> String {
    use agent_rt::SettingsError as E;
    match error {
        E::FolderNotAbsolute(folder) if folder.is_empty() => "폴더 경로를 입력하세요.".into(),
        E::FolderNotAbsolute(folder) => {
            format!("폴더는 드라이브부터 쓴 전체 경로여야 합니다: {folder}")
        }
        E::FolderMissing(folder) => format!("폴더를 찾을 수 없습니다: {folder}"),
        E::TooManyFolders => "폴더는 목록마다 100개까지 넣을 수 있습니다.".into(),
        E::PatternEmpty => "도구 이름이나 글롭을 입력하세요.".into(),
        E::PatternTooLong => "도구 이름이나 글롭은 200자까지 쓸 수 있습니다.".into(),
        E::TooManyRules => "도구 규칙은 200개까지 넣을 수 있습니다.".into(),
        E::RoutineTimezoneUnknown(key) => format!("Windows에서 시간대를 찾을 수 없습니다: {key}"),
        E::Save(error) => {
            format!("접근 권한을 저장하지 못했습니다. 이전 설정을 유지합니다: {error}")
        }
    }
}

/// What a session is told that is not in its `session.json`: the texts of
/// `<contexts>` of its prompt. These are the instructions of the project of
/// its conversation, when there are any, and after them the memory of the
/// user as one text, when memory is switched on and has an item
/// (docs/CEF_CUTOVER.md, 2.2). The prompt of the session is built again
/// when one of them changed (docs/CEF_R2_AGENT_RUNTIME.md, 6.2).
pub(super) fn rt_settings(
    workspace: &Workspace,
    conversation: &Conversation,
    memory: &Memory,
    files: &ai_workspace::ProjectFiles,
    model_info: Option<agent_rt::Declared>,
) -> SessionSettings {
    let project = conversation
        .project_id
        .as_deref()
        .and_then(|id| workspace.projects.iter().find(|project| project.id == id));
    let mut contexts: Vec<ContextFile> = project
        .filter(|project| !project.instructions.trim().is_empty())
        .map(|project| ContextFile {
            path: format!("naru://project/{}/instructions", project.id),
            description: PROJECT_INSTRUCTIONS.into(),
            text: project.instructions.clone(),
        })
        .into_iter()
        .collect();
    // Texts the user linked to the project: data to read, one block each. The
    // name reaches the model only inside an escaped attribute.
    if let Some(project) = project {
        contexts.extend(files.files(&project.id).iter().map(|file| ContextFile {
            path: format!("naru://project/{}/files/{}", project.id, file.id),
            description: format!("{PROJECT_FILE_DESCRIPTION} {}", file.name),
            text: file.text.clone(),
        }));
    }
    // The user's choice for this conversation can only take the memory away;
    // the profile switch is already inside `block()`.
    if let Some(text) = conversation_memory(conversation, memory) {
        contexts.push(ContextFile {
            path: MEMORY_CONTEXT_PATH.into(),
            description: MEMORY_CONTEXT_DESCRIPTION.into(),
            text,
        });
    }
    SessionSettings {
        contexts,
        can_ask: conversation.subagent.is_none(),
        model_info,
        routine: None,
        subagent_read_only: conversation
            .subagent
            .as_ref()
            .is_some_and(|mark| mark.read_only),
    }
}

/// What a session of the new agent runtime is made with.
#[derive(Default)]
pub(super) struct RtStart {
    pub(super) permission_mode: Option<PermissionMode>,
    pub(super) final_confirm: bool,
    /// The routine the session is one run of.
    pub(super) routine_id: Option<String>,
    /// A child's parent id and working directory.
    pub(super) parent: Option<(String, String)>,
    /// The rules the session begins with.
    pub(super) permission: agent_rt::permission::PermissionConfig,
}

impl Core {
    /// The conversation shown, when it runs on the new agent runtime.
    pub(super) fn active_rt_conversation(&self) -> Option<String> {
        self.workspace
            .active()
            .filter(|conversation| conversation.is_v1())
            .map(|conversation| conversation.id.clone())
    }

    /// Whether a message sent now goes to the new agent runtime: the
    /// conversation shown runs on it, or there is none and the one that is
    /// made for the message will.
    pub(super) fn sends_to_rt(&self) -> bool {
        match self.workspace.active() {
            Some(conversation) => conversation.is_v1(),
            None => self.rt.as_ref().is_some_and(|rt| rt.enabled),
        }
    }

    /// The session folder of a conversation of the new agent runtime;
    /// `None` for any other conversation.
    pub(super) fn rt_folder(&self, conversation_id: &str) -> Option<Option<String>> {
        self.workspace
            .conversations
            .iter()
            .find(|conversation| conversation.id == conversation_id && conversation.is_v1())
            .map(|conversation| conversation.session_dir.clone())
    }

    /// What the model list of the ChatGPT backend says about a model
    /// (levels of thinking, fast tier); `None` when it says nothing or the
    /// model is not in the list.
    pub(super) fn rt_model_info(&self, model_id: &str) -> Option<agent_rt::Declared> {
        self.model_cache[provider_index(Provider::OpenAiCodex)]
            .iter()
            .find(|model| model.id == model_id)
            .map(AiModel::declared)
            .filter(|declared| !declared.is_empty())
    }

    /// The runtime, with the session of this conversation read.
    pub(super) fn rt_session(&self, conversation_id: &str) -> Result<&agent_rt::Runtime, String> {
        let conversation = self
            .workspace
            .conversations
            .iter()
            .find(|conversation| conversation.id == conversation_id)
            .ok_or("대화를 찾을 수 없습니다.")?;
        if !conversation.is_v1() {
            return Err(RT_NOT_V1.into());
        }
        let runtime = &self.rt.as_ref().ok_or(RT_UNAVAILABLE)?.runtime;
        runtime
            .open_session(conversation_id, conversation.session_dir.as_deref())
            .map_err(rt_error)?;
        Ok(runtime)
    }

    /// The sessions of the new agent runtime by their id, as far as their
    /// `session.json` can be read.
    pub(super) fn rt_sessions(&self) -> HashMap<String, SessionOverview> {
        self.rt.as_ref().map_or_else(HashMap::new, |rt| {
            rt.runtime
                .overview()
                .into_iter()
                .map(|session| (session.id.clone(), session))
                .collect()
        })
    }

    /// A stored selection stays identifiable even when the provider catalog changes.
    pub(super) fn preferred_model(&self) -> Option<ModelChoice> {
        let settings = self.rt.as_ref()?.runtime.agent_settings();
        match settings.default_model {
            DefaultModel::Auto => settings.last_used_model,
            DefaultModel::Fixed(choice) => Some(choice),
        }
    }

    pub(super) fn model_available(&self, choice: &ModelChoice) -> bool {
        !choice.model.trim().is_empty()
            && choice.model.chars().count() <= ai_workspace::MAX_MODEL_CHARS
            && self.provider_connected(choice.provider)
            && self.model_cache[provider_index(choice.provider)]
                .iter()
                .any(|m| m.id == choice.model)
    }

    pub(super) fn new_chat_model(&self) -> Result<(Provider, String), String> {
        if !self.state.workspace.composer_model_selected {
            if let Some(choice) = self.preferred_model() {
                if !self.model_available(&choice) {
                    return Err("기본 모델을 사용할 수 없습니다.".into());
                }
                return Ok((choice.provider, choice.model));
            }
        }
        Ok((self.state.provider, self.state.model.clone()))
    }

    pub(super) fn resolve_conversation_model(&self, provider: Provider, stored: &str) -> String {
        let trimmed = stored.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
        let models = &self.model_cache[provider_index(provider)];
        if self.state.provider == provider
            && !self.state.model.trim().is_empty()
            && models.iter().any(|model| model.id == self.state.model)
        {
            return self.state.model.clone();
        }
        if let Some(choice) = self
            .preferred_model()
            .filter(|choice| choice.provider == provider && !choice.model.trim().is_empty())
        {
            if models.iter().any(|model| model.id == choice.model) {
                return choice.model;
            }
        }
        first_model(models)
    }

    pub(super) fn require_conversation_model(
        &self,
        provider: Provider,
        stored: &str,
    ) -> Result<String, String> {
        let model = self.resolve_conversation_model(provider, stored);
        if model.trim().is_empty() {
            return Err(
                "사용 가능한 모델을 찾지 못했습니다. 공급자 연결 상태와 모델 목록을 확인해 주세요."
                    .into(),
            );
        }
        Ok(model)
    }

    pub(super) fn heal_conversation_model(&mut self, conversation_id: &str, model: &str) {
        if model.trim().is_empty() {
            return;
        }
        let mut changed = false;
        if let Some(conversation) = self
            .workspace
            .conversations
            .iter_mut()
            .find(|conversation| conversation.id == conversation_id)
        {
            if conversation.model.trim().is_empty() {
                conversation.model = model.to_owned();
                changed = true;
            }
        }
        if changed {
            if self.workspace.active_id.as_deref() == Some(conversation_id)
                && self.state.model.trim().is_empty()
            {
                self.state.model = model.to_owned();
            }
            self.workspace_dirty = true;
            let _ = self.flush_workspace();
            self.refresh_workspace_view();
        }
    }

    /// Once the run was accepted a settings write failure must not invite a second send.
    pub(super) fn remember_used_model(&mut self, provider: Provider, model: &str) {
        let choice = ModelChoice {
            provider,
            model: model.to_owned(),
        };
        let Some(rt) = &self.rt else { return };
        if !self.model_available(&choice)
            || rt.runtime.agent_settings().last_used_model.as_ref() == Some(&choice)
        {
            return;
        }
        if let Err(error) = rt.runtime.update_agent_settings(agent_rt::SettingsPatch {
            last_used_model: Some(choice),
            ..Default::default()
        }) {
            self.state.error = settings_error(error);
        }
    }

    /// Reflect the policy in an empty composer so the first send carries the
    /// same model checked by the normal send path. A manual choice wins.
    pub(super) fn restore_empty_composer_model(&mut self) {
        if self.workspace.active_id.is_none() && !self.state.workspace.composer_model_selected {
            if let Some(choice) = self.preferred_model() {
                self.state.provider = choice.provider;
                self.state.models = self.model_cache[provider_index(choice.provider)].clone();
                self.state.model = choice.model;
            }
        }
    }

    /// Adds a conversation of the new agent runtime to `workspace` and makes
    /// its session folder. Returns the id of the conversation.
    pub(super) fn rt_create(
        &self,
        workspace: &mut Workspace,
        project_id: Option<&str>,
        provider: Provider,
        model: &str,
        start: RtStart,
    ) -> Result<String, String> {
        let routine_run = start.routine_id.clone();
        let id = match (&routine_run, &start.parent) {
            // The conversation of a run does not count toward the limit of
            // the conversations, so the limit does not hold a run back.
            (Some(_), _) => workspace.create_run_conversation(provider_key(provider), model)?,
            (_, Some(_)) => {
                workspace.create_hidden_conversation(project_id, provider_key(provider), model)?
            }
            _ => self.new_conversation(workspace, project_id, provider, model)?,
        };
        self.rt_create_session(workspace, &id, project_id, provider, model, start)?;
        if routine_run.is_some() {
            workspace
                .conversations
                .last_mut()
                .expect("the conversation was just added")
                .routine_run = routine_run;
        }
        Ok(id)
    }

    pub(super) fn rt_create_session(
        &self,
        workspace: &mut Workspace,
        id: &str,
        project_id: Option<&str>,
        provider: Provider,
        model: &str,
        start: RtStart,
    ) -> Result<(), String> {
        let runtime = &self.rt.as_ref().ok_or(RT_UNAVAILABLE)?.runtime;
        let info = runtime
            .create_session_with_parent(
                NewSession {
                    id: id.to_owned(),
                    project_id: project_id.map(str::to_owned),
                    model: ModelRef {
                        provider: provider_key(provider).into(),
                        id: model.into(),
                    },
                    permission_mode: start.permission_mode,
                    final_confirm: start.final_confirm,
                    routine_id: start.routine_id,
                    permission: start.permission,
                },
                start.parent,
            )
            .map_err(rt_error)?;
        if let Err(error) = workspace.mark_v1(id, &info.folder) {
            let _ = runtime.delete_session(id, Some(&info.folder));
            return Err(error);
        }
        Ok(())
    }

    /// `ai_new_conversation` while the switch is on.
    pub(super) fn rt_new_conversation(
        &mut self,
        project_id: Option<&str>,
        provider: Provider,
        model: &str,
        final_confirm: bool,
    ) -> Result<String, String> {
        self.idle_ai()?;
        self.require_workspace()?;
        let mut workspace = self.workspace.clone();
        // The mode is the default of the account.
        let chosen = RtStart {
            final_confirm,
            ..RtStart::default()
        };
        let id = self.rt_create(&mut workspace, project_id, provider, model, chosen)?;
        workspace.set_read_at(&id, unix_millis())?;
        if let Err(error) = self.commit_workspace(workspace) {
            if let Some(rt) = &self.rt {
                let _ = rt.runtime.delete_session(&id, None);
            }
            return Err(error);
        }
        self.state.error.clear();
        Ok(id)
    }

    /// `ai_session_continue`: goes on without a new message after an error
    /// or a stop.
    pub(super) fn rt_continue(&mut self, conversation_id: &str) -> Result<(), String> {
        self.ai()?;
        let runtime = self.rt_session(conversation_id)?;
        let conversation = self
            .workspace
            .conversations
            .iter()
            .find(|conversation| conversation.id == conversation_id)
            .ok_or("대화를 찾을 수 없습니다.")?;
        let provider = provider_from_key(&conversation.provider);
        if provider == Provider::ClaudeCode && !conversation.is_ordinary() {
            return Err(RT_CLAUDE_CHAT_ONLY.into());
        }
        if !self.provider_connected(provider) {
            return Err(ROUTINE_NOT_CONNECTED.into());
        }
        let status = runtime.summary(conversation_id).map_err(rt_error)?.status;
        if !matches!(status, SessionStatus::Errored | SessionStatus::Interrupted) {
            return Err(RT_NOT_RETRYABLE.into());
        }
        let model = self.require_conversation_model(provider, &conversation.model)?;
        let needs_heal = conversation.model.trim().is_empty();
        runtime
            .configure(
                conversation_id,
                ModelRef {
                    provider: conversation.provider.clone(),
                    id: model.clone(),
                },
                rt_settings(
                    &self.workspace,
                    conversation,
                    &self.memory,
                    &self.project_files,
                    self.rt_model_info(&model),
                ),
            )
            .map_err(rt_error)?;
        runtime
            .command(conversation_id, agent_rt::Command::Continue)
            .map_err(rt_error)?;
        if needs_heal {
            self.heal_conversation_model(conversation_id, &model);
        }
        self.state.error.clear();
        Ok(())
    }

    /// `ai_session_edit_message`: the runtime stops the run, rewrites the
    /// transcript and starts the run again, so the session is told its model
    /// and its project first, as before any other run.
    pub(super) fn rt_edit_message(
        &mut self,
        conversation_id: &str,
        row_id: u64,
        text: &str,
    ) -> Result<(), String> {
        self.ai()?;
        let runtime = self.rt_session(conversation_id)?;
        let conversation = self
            .workspace
            .conversations
            .iter()
            .find(|conversation| conversation.id == conversation_id)
            .ok_or("대화를 찾을 수 없습니다.")?;
        if conversation.archived {
            return Err(RT_ARCHIVED_EDIT.into());
        }
        if text.trim().chars().count() > agent_rt::runtime::MAX_MESSAGE_CHARS {
            return Err(RT_MESSAGE_TOO_LONG.into());
        }
        let provider = provider_from_key(&conversation.provider);
        if provider == Provider::ClaudeCode && !conversation.is_ordinary() {
            return Err(RT_CLAUDE_CHAT_ONLY.into());
        }
        if !self.provider_connected(provider) {
            return Err(ROUTINE_NOT_CONNECTED.into());
        }
        let model = self.require_conversation_model(provider, &conversation.model)?;
        let needs_heal = conversation.model.trim().is_empty();
        runtime
            .configure(
                conversation_id,
                ModelRef {
                    provider: conversation.provider.clone(),
                    id: model.clone(),
                },
                rt_settings(
                    &self.workspace,
                    conversation,
                    &self.memory,
                    &self.project_files,
                    self.rt_model_info(&model),
                ),
            )
            .map_err(rt_error)?;
        let edited = runtime
            .edit_user_message(conversation_id, row_id, text)
            .map_err(rt_error)?;
        if needs_heal {
            self.heal_conversation_model(conversation_id, &model);
        }
        self.episode_capture.cancel(Some(conversation_id));
        let fields = serde_json::json!({
            "row_id": edited.row_id,
            "transcript_revision": edited.transcript_revision,
            "removed_turns": edited.removed_turns,
        });
        self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
        self.state.error.clear();
        Ok(())
    }

    /// `ai_session_branch`: the new conversation is added to the workspace
    /// first (it makes the id), then the runtime makes the session with
    /// that id, then the workspace is saved. A failure of the last two
    /// removes the session folder again and leaves the workspace as it was.
    /// The source is not touched, a running one included, so no run has to
    /// end first.
    pub(super) fn rt_branch(&mut self, conversation_id: &str, row_id: u64) -> Result<(), String> {
        self.require_workspace()?;
        self.rt_session(conversation_id)?;
        let source = self
            .workspace
            .conversations
            .iter()
            .find(|conversation| conversation.id == conversation_id)
            .ok_or("대화를 찾을 수 없습니다.")?;
        let (title, project_id) = (source.title.clone(), source.project_id.clone());
        let mut workspace = self.workspace.clone();
        let uncounted = self.uncounted_conversations(&workspace);
        let id = workspace.branch_conversation(uncounted, conversation_id)?;
        let runtime = &self.rt.as_ref().ok_or(RT_UNAVAILABLE)?.runtime;
        let info = runtime
            .branch_session(
                conversation_id,
                row_id,
                agent_rt::BranchRequest {
                    new_id: &id,
                    project_id: project_id.as_deref(),
                    parent_title: &title,
                },
            )
            .map_err(rt_error)?;
        if let Err(error) = workspace.mark_v1(&id, &info.folder) {
            let _ = runtime.delete_session(&id, Some(&info.folder));
            return Err(error);
        }
        if let Err(error) = self.commit_workspace(workspace) {
            if let Some(rt) = &self.rt {
                let _ = rt.runtime.delete_session(&id, Some(&info.folder));
            }
            return Err(error);
        }
        let fields = serde_json::json!({ "conversation_id": id });
        self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
        self.state.error.clear();
        Ok(())
    }

    /// The new agent runtime, whichever conversation is shown.
    pub(super) fn rt_runtime(&self) -> Result<&agent_rt::Runtime, String> {
        Ok(&self.rt.as_ref().ok_or(RT_UNAVAILABLE)?.runtime)
    }

    /// `ai_session_resolve`: the answer of the user to what a session
    /// waits with. The tool call that asked goes on with it. When that
    /// call does not wait in memory any more (the application was
    /// restarted since), a run takes it up again, so the session is told
    /// its model and its project first, as before any other run.
    pub(super) fn rt_resolve(
        &mut self,
        conversation_id: &str,
        suspension_id: &str,
        response: &serde_json::Value,
    ) -> Result<(), String> {
        let runtime = self.rt_session(conversation_id)?;
        let live = runtime
            .summary(conversation_id)
            .map_err(rt_error)?
            .run_id
            .is_some();
        let mut healed_model = None;
        if !live {
            self.ai()?;
            let conversation = self
                .workspace
                .conversations
                .iter()
                .find(|conversation| conversation.id == conversation_id)
                .ok_or("대화를 찾을 수 없습니다.")?;
            let record = runtime
                .session_record(conversation_id, conversation.session_dir.as_deref())
                .ok_or(RT_UNAVAILABLE)?;
            if record.model.provider != conversation.provider
                || record.model.id != conversation.model
            {
                return Err(RT_NOT_WAITING.into());
            }
            let provider = provider_from_key(&record.model.provider);
            if provider == Provider::ClaudeCode && !conversation.is_ordinary() {
                return Err(RT_CLAUDE_CHAT_ONLY.into());
            }
            if !self.provider_connected(provider) {
                return Err(ROUTINE_NOT_CONNECTED.into());
            }
            let model = self.require_conversation_model(provider, &record.model.id)?;
            if conversation.model.trim().is_empty() {
                healed_model = Some(model.clone());
            }
            runtime
                .configure(
                    conversation_id,
                    ModelRef {
                        provider: record.model.provider,
                        id: model.clone(),
                    },
                    self.rt_configure_settings(runtime, &self.workspace, conversation, &model),
                )
                .map_err(rt_error)?;
        }
        runtime
            .resolve_suspension(conversation_id, suspension_id, response)
            .map_err(|error| match error {
                RuntimeError::Invalid(_) => RT_ANSWER_INVALID.into(),
                other => rt_error(other),
            })?;
        if let Some(model) = healed_model {
            self.heal_conversation_model(conversation_id, &model);
        }
        self.state.error.clear();
        Ok(())
    }

    pub(super) fn rt_configure_settings(
        &self,
        runtime: &agent_rt::Runtime,
        workspace: &Workspace,
        conversation: &Conversation,
        model: &str,
    ) -> SessionSettings {
        let id = conversation.id.as_str();
        let active = self
            .routine_run
            .iter()
            .chain(&self.resumed_routine_runs)
            .any(|run| run.conversation_id.as_deref() == Some(id));
        if active || self.rt_waiting_routine(id).is_some() {
            if let Some(record) = runtime.session_record(id, conversation.session_dir.as_deref()) {
                return self.rt_run_settings(runtime, conversation, &record);
            }
        }
        rt_settings(
            workspace,
            conversation,
            &self.memory,
            &self.project_files,
            self.rt_model_info(model),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_available_and_new_chat_model_work_across_connected_providers_without_switching_active_provider(
    ) {
        let dir = std::env::temp_dir().join(format!("naru-session-test-{}", uuid::Uuid::new_v4()));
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
        let (tx, _rx) = mpsc::channel();
        let browser =
            agent_rt::browser::BrowserHost::new(agent_rt::browser::BrowserOptions::default());
        core.attach_runtime(
            RtSetup {
                enabled: true,
                ..RtSetup::for_state_test()
            },
            tx,
            browser,
        );

        // Connect both OpenAiCodex and ClaudeCode; active chat provider remains OpenAiCodex.
        for (provider, model_id) in [
            (Provider::OpenAiCodex, "gpt-5.4"),
            (Provider::ClaudeCode, "sonnet"),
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
                    name: model_id.into(),
                    ..AiModel::default()
                }],
            });
        }
        core.state.provider = Provider::OpenAiCodex;
        core.state.model = "gpt-5.4".into();

        // Set fixed default model to ClaudeCode while active chat provider stays OpenAiCodex.
        let claude_choice = ModelChoice {
            provider: Provider::ClaudeCode,
            model: "sonnet".into(),
        };
        assert!(core.model_available(&claude_choice));
        core.rt_runtime()
            .unwrap()
            .update_agent_settings(agent_rt::SettingsPatch {
                default_model: Some(DefaultModel::Fixed(claude_choice)),
                ..Default::default()
            })
            .unwrap();

        assert_eq!(core.state.provider, Provider::OpenAiCodex);
        assert_eq!(
            core.new_chat_model().unwrap(),
            (Provider::ClaudeCode, "sonnet".to_string())
        );
        assert_eq!(core.state.provider, Provider::OpenAiCodex);
    }

    fn setup_runtime_core(
        dir: &Path,
        scenario: agent_rt::provider::fixture::Scenario,
    ) -> (Core, mpsc::Receiver<super::messages::Message>) {
        fn refuse(_: &str) -> Result<(), String> {
            Err("시험에서는 열지 않습니다.".into())
        }
        let ai_dir = dir.join("naru").join("ai");
        std::fs::create_dir_all(&ai_dir).unwrap();
        let ai = AiManager::with_chat_fixture(&ai_dir, ChatFixture::Echo, |_| {});
        let mut core = Core::new(
            dir,
            ai,
            refuse,
            Arc::new(Instant::now),
            mcp_client::Config::default(),
            RoutineTime::system(),
        );
        let (tx, rx) = mpsc::channel();
        let browser =
            agent_rt::browser::BrowserHost::new(agent_rt::browser::BrowserOptions::default());
        core.attach_runtime(
            RtSetup {
                enabled: true,
                fixture: RtFixture::Play(scenario),
                retry_base_ms: Some(1),
                ..RtSetup::for_state_test()
            },
            tx,
            browser,
        );
        core.ai_event(AiEvent::Status {
            provider: Provider::OpenAiCodex,
            available: true,
            connected: true,
            account: Some("user@example.com".into()),
            detail: "연결됨".into(),
        });
        (core, rx)
    }

    fn add_models(core: &mut Core, provider: Provider, ids: &[&str]) {
        core.ai_event(AiEvent::Models {
            provider,
            models: ids
                .iter()
                .map(|id| AiModel {
                    id: (*id).into(),
                    name: (*id).into(),
                    ..AiModel::default()
                })
                .collect(),
        });
    }

    #[test]
    fn resolve_and_require_conversation_model_fall_back_from_empty_stored_model() {
        let dir = std::env::temp_dir().join(format!("naru-session-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let (mut core, _rx) = setup_runtime_core(&dir, agent_rt::provider::fixture::Scenario::Echo);
        // Empty model cache -> error when stored model is blank.
        assert!(core.require_conversation_model(Provider::OpenAiCodex, "").is_err());

        add_models(&mut core, Provider::OpenAiCodex, &["gpt-5.4", "gpt-5.4-mini"]);
        // Explicit stored model always wins.
        assert_eq!(
            core.resolve_conversation_model(Provider::OpenAiCodex, "custom-stored"),
            "custom-stored"
        );
        // Active state.model takes priority over cache head when valid for provider.
        core.state.provider = Provider::OpenAiCodex;
        core.state.model = "gpt-5.4-mini".into();
        assert_eq!(
            core.require_conversation_model(Provider::OpenAiCodex, "").unwrap(),
            "gpt-5.4-mini"
        );

        // Preferred model is used when state belongs to another provider.
        core.state.provider = Provider::ClaudeCode;
        core.state.model.clear();
        core.rt_runtime()
            .unwrap()
            .update_agent_settings(agent_rt::SettingsPatch {
                default_model: Some(DefaultModel::Fixed(ModelChoice {
                    provider: Provider::OpenAiCodex,
                    model: "gpt-5.4-mini".into(),
                })),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            core.require_conversation_model(Provider::OpenAiCodex, "").unwrap(),
            "gpt-5.4-mini"
        );
    }

    #[test]
    fn side_chat_state_destination_and_send_resolve_and_heal_empty_conversation_model() {
        let dir = std::env::temp_dir().join(format!("naru-session-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let (mut core, _rx) = setup_runtime_core(&dir, agent_rt::provider::fixture::Scenario::Echo);
        let parent_id = core
            .rt_new_conversation(None, Provider::OpenAiCodex, "", false)
            .unwrap();

        // While model cache is empty, sending or creating a side chat is cleanly rejected.
        let err = core
            .command_inner(Command::AiSideChatSend {
                parent_id: parent_id.clone(),
                conversation_id: Some(parent_id.clone()),
                expected_provider: Some(Provider::OpenAiCodex),
                prompt: "안녕".into(),
                attachments: Vec::new(),
                steer: false,
                expected_turn_id: None,
                clear_queue: false,
            })
            .unwrap_err();
        assert!(err.contains("모델"));

        // Populate OpenAI model catalog (as happens right after OAuth login).
        add_models(&mut core, Provider::OpenAiCodex, &["gpt-5.4", "gpt-5.4-mini"]);
        core.state.provider = Provider::OpenAiCodex;
        core.state.model = "gpt-5.4".into();

        // side_chat_state returns the resolved model even before the parent conversation is healed.
        let state_fields = core.rt_side_chat_state(&parent_id, None).unwrap();
        assert_eq!(state_fields["model"], "gpt-5.4");

        // Creating a hidden side chat from a parent with model="" resolves and persists "gpt-5.4".
        let mut ws = core.workspace.clone();
        let (side_id, created) = core
            .rt_side_chat_destination(
                &mut ws,
                &side_chat::Scope {
                    parent_id: parent_id.clone(),
                    conversation_id: None,
                },
            )
            .unwrap();
        assert!(created);
        assert_eq!(ws.conversation(&side_id).unwrap().model, "gpt-5.4");
        let side_record = core
            .rt_runtime()
            .unwrap()
            .session_record(&side_id, ws.conversation(&side_id).unwrap().session_dir.as_deref())
            .unwrap();
        assert_eq!(side_record.model.id, "gpt-5.4");

        // Sending from the side panel directly to the parent conversation configures "gpt-5.4"
        // and heals parent.model in workspace + on disk.
        core.command_inner(Command::AiSideChatSend {
            parent_id: parent_id.clone(),
            conversation_id: Some(parent_id.clone()),
            expected_provider: Some(Provider::OpenAiCodex),
            prompt: "오늘 뉴스 요약".into(),
            attachments: Vec::new(),
            steer: false,
            expected_turn_id: None,
            clear_queue: false,
        })
        .unwrap();

        let healed = core.workspace.conversation(&parent_id).unwrap();
        assert_eq!(healed.model, "gpt-5.4");
        let parent_record = core
            .rt_runtime()
            .unwrap()
            .session_record(&parent_id, healed.session_dir.as_deref())
            .unwrap();
        assert_eq!(parent_record.model.id, "gpt-5.4");
    }

    #[test]
    fn rt_continue_resolves_and_heals_empty_conversation_model_after_error() {
        let dir = std::env::temp_dir().join(format!("naru-session-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let (mut core, _rx) = setup_runtime_core(&dir, agent_rt::provider::fixture::Scenario::Fail);
        let id = core
            .rt_new_conversation(None, Provider::OpenAiCodex, "", false)
            .unwrap();
        let conv = core.workspace.conversation(&id).unwrap().clone();
        let runtime = core.rt_runtime().unwrap();
        runtime
            .command(
                &id,
                agent_rt::Command::Queue {
                    message: agent_rt::MessageInput {
                        text: "다시 시도 테스트".into(),
                        attachments: Vec::new(),
                        notes: Vec::new(),
                    },
                },
            )
            .unwrap();

        let started = Instant::now();
        while runtime.summary(&id).unwrap().status != SessionStatus::Errored {
            assert!(started.elapsed() < Duration::from_secs(5), "session never errored");
            std::thread::sleep(Duration::from_millis(20));
        }

        // Before models arrive, rt_continue rejects with a clear error instead of sending model="".
        assert!(core.rt_continue(&id).is_err());

        // Once OpenAI models are cached, rt_continue configures "gpt-5.4", resumes, and heals workspace.
        add_models(&mut core, Provider::OpenAiCodex, &["gpt-5.4"]);
        core.rt_continue(&id).unwrap();

        let healed = core.workspace.conversation(&id).unwrap();
        assert_eq!(healed.model, "gpt-5.4");
        let record = core
            .rt_runtime()
            .unwrap()
            .session_record(&id, conv.session_dir.as_deref())
            .unwrap();
        assert_eq!(record.model.id, "gpt-5.4");
    }
}
