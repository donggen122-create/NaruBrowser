//! Routes validated wire commands on the shell owner thread.

use super::*;

impl Core {
    pub(super) fn command_inner(&mut self, command: Command) -> Result<(), String> {
        if !self.check_command(&command)? {
            return Ok(());
        }
        match command {
            Command::AiSideChatState {
                parent_id,
                conversation_id,
            } => {
                let fields = self.rt_side_chat_state(&parent_id, conversation_id.as_deref())?;
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiSideChatSend {
                parent_id,
                conversation_id,
                expected_provider,
                prompt,
                attachments,
                steer,
                expected_turn_id,
                clear_queue,
            } => {
                let target = self.side_chat_target(&parent_id, conversation_id.as_deref())?;
                let provider = provider_from_key(&target.provider);
                if let Some(expected) = expected_provider {
                    if provider != expected {
                        return Err(
                            "대화의 공급자가 바뀌었습니다. 메시지를 다시 보내 주세요.".into()
                        );
                    }
                } else if provider == Provider::ClaudeCode
                    && attachments
                        .iter()
                        .any(|item| matches!(item, SendAttachment::Tab { current: false, .. }))
                {
                    return Err("Claude 대화에서 탭을 다시 선택한 뒤 보내 주세요.".into());
                }
                let model = self.require_conversation_model(provider, &target.model)?;
                let existing = conversation_id.is_some();
                let flags = SendFlags {
                    side_chat: Some(side_chat::Scope {
                        parent_id,
                        conversation_id,
                    }),
                    steer: existing && steer,
                    expected_turn_id,
                    clear_queue: existing && clear_queue,
                };
                self.rt_send(provider, model, prompt, flags, (None, None), attachments)?;
            }
            Command::AiSideChatStop {
                parent_id,
                conversation_id,
            } => {
                self.side_chat_target(&parent_id, Some(&conversation_id))?;
                self.rt_stop_session(&conversation_id, agent_rt::Command::Interrupt)?;
                self.bump_side_chat();
            }
            Command::AiStatus {} => self.refresh_ai_status(),
            Command::AiConnect { provider } => {
                self.no_background_run()?;
                self.idle_ai()?;
                self.ai()?.connect(provider)?;
                self.pending_login = Some(provider);
                self.login_cancelled = false;
                self.state.login_busy = true;
                self.state.login_url = None;
                self.state.error.clear();
            }
            Command::AiCancelLogin {} => {
                self.ai()?.cancel_login()?;
                // LoginCompleted must be consumed before another login may begin.
                self.login_cancelled = true;
                self.state.login_url = None;
                self.state.error = "로그인 취소를 처리하고 있습니다.".into();
            }
            Command::AiDisconnect { provider } => {
                self.no_background_run()?;
                self.idle_ai()?;
                self.ai()?.disconnect(provider)?;
                if let Some(status) = self
                    .state
                    .providers
                    .iter_mut()
                    .find(|status| status.provider == provider)
                {
                    status.connected = false;
                    status.verified = false;
                    status.account = None;
                    status.models.clear();
                    status.detail = if provider.is_byok_or_local() {
                        "API 키 연결이 해제되었습니다.".into()
                    } else {
                        "나루 전용 연결을 해제하고 있습니다.".into()
                    };
                }
                if provider.is_byok_or_local() {
                    self.model_cache[provider_index(provider)].clear();
                }
                if self.state.provider == provider {
                    self.select_provider(provider);
                    if provider.is_byok_or_local() {
                        self.state.model.clear();
                        self.state.models.clear();
                    }
                    self.state.error.clear();
                }
            }
            Command::AiByokSave {
                provider,
                api_key,
                base_url,
                models,
                replace_models,
            } => {
                self.no_background_run()?;
                self.idle_ai()?;
                self.ai()?
                    .save_byok(provider, api_key, base_url, models, replace_models)?;
                self.state.error.clear();
            }
            Command::AiByokTest { provider } => {
                self.no_background_run()?;
                self.idle_ai()?;
                self.ai()?.test_byok(provider)?;
                self.state.error.clear();
            }
            Command::AiDefaultModelGet {} => self.default_model_reply()?,
            Command::AiDefaultModelSet(request) => {
                let default_model = match request {
                    command::DefaultModelRequest::Auto {} => DefaultModel::Auto,
                    command::DefaultModelRequest::Fixed { provider, model } => {
                        let choice = ModelChoice { provider, model };
                        if !self.model_available(&choice) {
                            return Err("기본 모델을 사용할 수 없습니다.".into());
                        }
                        DefaultModel::Fixed(choice)
                    }
                };
                self.rt_runtime()?
                    .update_agent_settings(agent_rt::SettingsPatch {
                        default_model: Some(default_model),
                        ..Default::default()
                    })
                    .map_err(settings_error)?;
                self.restore_empty_composer_model();
                self.default_model_reply()?;
            }
            Command::AiSelect { provider, model } => self.select_ai(provider, &model)?,
            Command::AiSend {
                provider,
                model,
                prompt,
                expected_active_id,
                steer,
                expected_turn_id,
                clear_queue,
                permission_mode,
                final_confirm,
                attachments,
            } => {
                if self
                    .workspace
                    .active()
                    .is_some_and(|conversation| conversation.archived)
                {
                    return Err("메시지를 보내려면 먼저 대화의 보관을 해제하세요.".into());
                }
                let report_conversation = expected_active_id.as_deref() == Some("");
                // A conversation of the new agent runtime has its own send
                // path: none of what follows applies to it.
                if self.sends_to_rt() {
                    let chosen = (permission_mode, final_confirm);
                    let flags = SendFlags {
                        side_chat: None,
                        steer,
                        expected_turn_id,
                        clear_queue,
                    };
                    self.rt_send(provider, model, prompt, flags, chosen, attachments)?;
                    if report_conversation {
                        let reply = self.reply.take();
                        self.reply = self.reply_with_active_conversation(reply);
                    }
                    return Ok(());
                }
                // What a composer holds for a message belongs to the new
                // runtime; here attachments are `ai.context`.
                if !attachments.is_empty() {
                    return Err(OLD_NO_ATTACHMENTS.into());
                }
                // A conversation that could not be moved to the new
                // runtime is read, not written to: not now and not from
                // the queue (docs/CEF_CUTOVER.md, 3.5).
                if self
                    .workspace
                    .active()
                    .is_some_and(|conversation| self.unmoved.contains(&conversation.id))
                {
                    return Err(MIGRATION_READ_ONLY.into());
                }
                // While a response is running, or while earlier messages
                // still wait for their turn, the message is queued.
                let queued = self.busy() || self.queue.waiting();
                // The answer says which it was.
                self.reply = self.reply.take().map(|reply| -> CommandReply {
                    Box::new(move |result| {
                        reply(result.map(|done| CommandDone {
                            queued: Some(queued),
                            ..done
                        }));
                    })
                });
                if queued {
                    self.enqueue(provider, model, prompt)?;
                } else {
                    self.send_ai(
                        provider,
                        model,
                        prompt,
                        Origin::User { expected_active_id },
                    )?;
                }
                if report_conversation {
                    let reply = self.reply.take();
                    self.reply = self.reply_with_active_conversation(reply);
                }
            }
            Command::AiCancel {} => {
                // Stop in a conversation of the new agent runtime: the run
                // of its session is interrupted, nothing else is touched.
                if let Some(id) = self.active_rt_conversation() {
                    self.rt_stop_session(&id, agent_rt::Command::Interrupt)?;
                    self.state.error.clear();
                    return Ok(());
                }
                self.cancel_legacy_response()?;
            }
            Command::AiStopConversation { id } => self.stop_conversation(&id)?,
            Command::AiAgentMode { enabled, .. } => {
                self.idle_ai()?;
                if enabled {
                    return Err(AGENT_UNAVAILABLE.into());
                }
            }
            Command::AiAgentApproval { .. } => return Err(AGENT_UNAVAILABLE.into()),
            // Rules may change while a run is active: they count from the
            // next decision.
            Command::AiSitePermissionSet {
                origin,
                tool,
                level,
            } => {
                self.permissions.set(&origin, tool, level, unix_millis())?;
            }
            Command::AiSitePermissionClear {} => self.permissions.clear()?,
            Command::AiAgentRunGrantsClear {} => {}
            // Answered before `command_inner` (see `command_with_reply`).
            Command::AiHistoryResult { .. } | Command::AiNoticeResult { .. } => {}
            Command::AiReadPage {} | Command::AiAttachSelection {} => {
                return Err(PAGE_UNREADABLE.into());
            }
            Command::AiAttachTabs { tab_ids } => {
                let mut tabs: Vec<TabId> = Vec::new();
                for tab in tab_ids {
                    if !tabs.contains(&tab) {
                        tabs.push(tab);
                    }
                }
                if tabs.is_empty() {
                    return Err("첨부할 탭을 고르세요.".into());
                }
                if tabs.len() > MAX_CONTEXT_ITEMS {
                    return Err(format!(
                        "탭은 한 번에 {MAX_CONTEXT_ITEMS}개까지 첨부할 수 있습니다."
                    ));
                }
                return Err(PAGE_UNREADABLE.into());
            }
            Command::AiListTabs {} => return Err(PAGE_UNREADABLE.into()),
            Command::AiDetachContext { index } => {
                self.idle_ai()?;
                self.state.context.detach(index)?;
                self.state.error.clear();
            }
            Command::AiClearContext {} => {
                self.idle_ai()?;
                self.clear_page_context();
            }
            Command::AiClearConversation {} => {
                if self.active_rt_conversation().is_some() {
                    return Err(RT_NO_CLEAR.into());
                }
                self.edit_workspace(|workspace| {
                    let conversation = workspace.active_mut().ok_or("선택한 대화가 없습니다.")?;
                    if conversation.archived {
                        return Err("대화 내용을 지우려면 먼저 대화의 보관을 해제하세요.".into());
                    }
                    conversation.messages.clear();
                    touch_conversation(conversation);
                    Ok(())
                })?;
            }
            Command::AiNewConversation {
                project_id,
                final_confirm,
                return_conversation_id,
            } => {
                self.project_archive
                    .allow_new_assignment(project_id.as_deref())?;
                let (provider, model) = self.new_chat_model()?;
                let id = if self.rt.as_ref().is_some_and(|rt| rt.enabled) {
                    self.rt_new_conversation(
                        project_id.as_deref(),
                        provider,
                        &model,
                        final_confirm.unwrap_or(false),
                    )?
                } else {
                    let uncounted = self.uncounted_conversations(&self.workspace);
                    self.edit_workspace(|workspace| {
                        let id = workspace.create_conversation_beside(
                            uncounted,
                            project_id.as_deref(),
                            provider_key(provider),
                            &model,
                        )?;
                        workspace.set_read_at(&id, unix_millis())?;
                        Ok(id)
                    })?
                };
                if return_conversation_id {
                    self.reply = reply_with_conversation(self.reply.take(), &id);
                }
            }
            Command::AiSelectConversation { id, ordinary_only } => {
                if ordinary_only {
                    self.require_workspace()?;
                    let target = self.workspace.conversation(&id)?;
                    if target.archived || !target.is_ordinary() {
                        return Err("현재 프로필의 일반 대화만 열 수 있습니다.".into());
                    }
                }
                self.idle_ai()?;
                if self
                    .workspace
                    .active()
                    .is_some_and(|conversation| conversation.id == id)
                {
                    self.mark_conversation_read(&id)?;
                    self.state.error.clear();
                } else {
                    let now = unix_millis();
                    let read_at = self.next_read_at(&id, now)?;
                    self.edit_workspace(|workspace| {
                        workspace.select_conversation(&id)?;
                        if let Some(read_at) = read_at {
                            workspace.set_read_at(&id, read_at)?;
                        }
                        Ok(())
                    })?;
                }
            }
            Command::AiConversationRead { id } => self.mark_conversation_read(&id)?,
            Command::AiRenameConversation { id, title } => {
                self.edit_workspace(|workspace| workspace.rename_conversation(&id, &title))?;
            }
            Command::AiPinConversationSummary {
                id,
                previous,
                summary,
            } => {
                let current = self.workspace.conversation(&id)?;
                if self.workspace.active_id.as_deref() != Some(&id)
                    || current.archived
                    || !current.is_v1()
                    || current.routine_home.is_some()
                    || current.routine_run.is_some()
                    || current.subagent.is_some()
                    || current.side_chat_parent_id.is_some()
                {
                    return Err("열려 있는 일반 대화에서 요약을 수정하세요.".into());
                }
                if current.pinned_summary != previous {
                    return Err(
                        "다른 창에서 요약을 수정했습니다. 취소한 뒤 다시 열어 확인하세요.".into(),
                    );
                }
                self.edit_workspace(|workspace| {
                    workspace.set_pinned_summary(&id, summary.as_deref())
                })?;
            }
            Command::AiConversationMemoryOff { id, previous, off } => {
                let current = self.workspace.conversation(&id)?;
                if self.workspace.active_id.as_deref() != Some(&id)
                    || current.archived
                    || !current.is_ordinary()
                {
                    return Err("열려 있는 일반 대화에서 기억 반영을 바꾸세요.".into());
                }
                if self.unmoved.contains(&id) {
                    return Err(MIGRATION_READ_ONLY.into());
                }
                if current.memory_off != previous {
                    return Err(
                        "다른 창에서 기억 반영을 바꿨습니다. 화면을 새로 확인하세요.".into(),
                    );
                }
                // Only the turns after the answer in flight read the choice:
                // a running or waiting turn keeps what it was sent with.
                let turn_pending = if current.is_v1() {
                    matches!(
                        self.rt_session(&id)?.summary(&id).map_err(rt_error)?.status,
                        SessionStatus::Running | SessionStatus::Suspended
                    )
                } else {
                    self.state.running
                        && self
                            .active_request
                            .as_ref()
                            .is_some_and(|request| request.conversation_id == id)
                };
                if turn_pending {
                    return Err("진행 중인 응답이 끝난 뒤에 기억 반영을 바꿀 수 있습니다.".into());
                }
                self.edit_workspace(|workspace| workspace.set_memory_off(&id, off))?;
                if off {
                    self.episode_capture.cancel(Some(&id));
                }
            }
            Command::AiArchiveConversation { id, archived, .. } => {
                let session = self.rt_folder(&id);
                let sides: Vec<_> = self
                    .workspace
                    .conversations
                    .iter()
                    .filter(|c| c.side_chat_parent_id.as_deref() == Some(&id))
                    .map(|c| c.id.clone())
                    .collect();
                self.edit_workspace(|workspace| {
                    workspace.set_archived(&id, archived)?;
                    for side in &sides {
                        workspace.set_archived(side, archived)?;
                    }
                    Ok(())
                })?;
                if archived {
                    self.episode_capture.cancel(Some(&id));
                    for side in &sides {
                        let _ = self.rt_stop_session(side, agent_rt::Command::Abort);
                    }
                }
                // A run of a conversation that is put away is aborted.
                if archived && session.is_some() {
                    let _ = self.rt_stop_session(&id, agent_rt::Command::Abort);
                } else if !archived {
                    self.rt_start_home_queue(&id);
                }
            }
            Command::AiDeleteConversation { id, ordinary_only } => {
                // The session goes with its conversation.
                let session = self.rt_folder(&id).is_some();
                let deleted =
                    self.delete_conversations(std::slice::from_ref(&id), ordinary_only)?;
                let mut fields = serde_json::json!({"routines_deleted": deleted.routines_deleted});
                if ordinary_only {
                    fields["cleanup_folders"] = serde_json::json!(deleted.cleanup_folders);
                }
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
                if session {
                    if let Some(run) = self
                        .rt_take_active_routine(&id)
                        .or_else(|| self.rt_waiting_routine(&id))
                    {
                        self.rt_routine_ended(run, SessionStatus::Aborted, None);
                    }
                }
                let cleanup_error = match deleted.session_folders_left.first() {
                    Some((_, error)) => {
                        format!("대화는 지웠지만 세션 폴더를 지우지 못했습니다: {error}")
                    }
                    None => String::new(),
                };
                if ordinary_only && !cleanup_error.is_empty() {
                    return Err(cleanup_error);
                }
                self.state.error = cleanup_error;
            }
            Command::AiAssignProject { id, project_id } => {
                // A conversation already in the archived project can keep it.
                let same_project = self.workspace.conversations.iter().any(|conversation| {
                    conversation.id == id && conversation.project_id == project_id
                });
                if !same_project {
                    self.project_archive
                        .allow_new_assignment(project_id.as_deref())?;
                }
                self.edit_workspace(|workspace| assign_project(workspace, &id, project_id))?;
            }
            Command::AiSearchConversations { query } => {
                self.require_workspace()?;
                if query.chars().count() > MAX_SEARCH_CHARS {
                    return Err(format!(
                        "대화 검색어는 {MAX_SEARCH_CHARS}자까지 입력할 수 있습니다."
                    ));
                }
                self.state.workspace.query = query;
                self.refresh_workspace_view();
            }
            Command::AiCreateProject { name, instructions } => {
                self.edit_workspace(|workspace| {
                    workspace.create_project(&name, &instructions).map(|_| ())
                })?;
            }
            Command::AiUpdateProject {
                id,
                name,
                instructions,
                expected_name,
                expected_instructions,
            } => {
                self.edit_workspace(|workspace| {
                    workspace.update_project_expecting(
                        &id,
                        &name,
                        &instructions,
                        expected_name.as_deref(),
                        expected_instructions.as_deref(),
                    )
                })?;
            }
            Command::AiDeleteProject { id } => {
                self.edit_workspace(|workspace| workspace.delete_project(&id))?;
                let _ = self.project_folders.forget(&self.data_dir, &id);
                // The project is gone either way; a mark left behind names
                // no project and is dropped at the next change.
                let _ = self
                    .project_archive
                    .forget_missing(&self.data_dir, &self.workspace);
                let _ = self
                    .project_appearance
                    .forget_missing(&self.data_dir, &self.workspace);
                let _ = self
                    .project_files
                    .forget_missing(&self.data_dir, &self.workspace);
            }
            Command::AiProjectFileAdd {
                project_id,
                known,
                name,
                text,
            } => {
                self.require_workspace()?;
                if self.project_archive.archived_at(&project_id).is_some() {
                    return Err(
                        "보관한 프로젝트에는 파일을 연결할 수 없습니다. 먼저 다시 꺼내세요.".into(),
                    );
                }
                if self.project_turn_pending(&project_id) {
                    return Err("이 프로젝트의 응답이 끝난 뒤에 파일을 연결할 수 있습니다.".into());
                }
                self.project_files.add(
                    &self.data_dir,
                    &self.workspace,
                    &project_id,
                    &known,
                    &name,
                    &text,
                )?;
                self.state.error.clear();
                self.refresh_workspace_view();
            }
            Command::AiProjectFileRemove {
                project_id,
                file_id,
            } => {
                self.require_workspace()?;
                if self.project_turn_pending(&project_id) {
                    return Err("이 프로젝트의 응답이 끝난 뒤에 연결을 해제할 수 있습니다.".into());
                }
                self.project_files.remove(
                    &self.data_dir,
                    &self.workspace,
                    &project_id,
                    &file_id,
                )?;
                self.state.error.clear();
                self.refresh_workspace_view();
            }
            Command::AiSetProjectFolder {
                project_id,
                expected,
                folder_id,
            } => {
                self.require_workspace()?;
                if self.project_archive.archived_at(&project_id).is_some() {
                    return Err("보관한 프로젝트의 폴더는 변경할 수 없습니다.".into());
                }
                let path = folder_id
                    .as_ref()
                    .map(|id| {
                        self.picked_folders
                            .get(id)
                            .map(PathBuf::as_path)
                            .ok_or(RT_FOLDER_GONE)
                    })
                    .transpose()?;
                self.project_folders.set(
                    &self.data_dir,
                    &self.workspace,
                    &project_id,
                    expected.as_deref(),
                    path,
                )?;
                self.refresh_workspace_view();
            }
            Command::AiOpenProjectFolder {
                project_id,
                expected,
            } => {
                self.require_workspace()?;
                if !self.workspace.projects.iter().any(|p| p.id == project_id)
                    || self.project_archive.archived_at(&project_id).is_some()
                {
                    return Err("현재 프로젝트의 작업 폴더를 열 수 없습니다.".into());
                }
                let path = self.project_folders.selected(&project_id, &expected)?;
                folder_picker::open_folder(&path)
                    .map_err(|_| "파일 탐색기에서 작업 폴더를 열지 못했습니다.".to_owned())?;
            }
            Command::AiProjectFolderAttachment {
                project_id,
                conversation_id,
                expected,
            } => {
                self.require_workspace()?;
                let conv = self
                    .workspace
                    .active()
                    .ok_or("프로젝트 대화를 먼저 열어 주세요.")?;
                if conv.id != conversation_id
                    || conv.project_id.as_deref() != Some(project_id.as_str())
                    || conv.runtime.as_deref() != Some(ai_workspace::RUNTIME_V1)
                    || conv.archived
                    || conv.routine_home.is_some()
                    || conv.routine_run.is_some()
                    || conv.subagent.is_some()
                    || conv.side_chat_parent_id.is_some()
                    || self.project_archive.archived_at(&project_id).is_some()
                {
                    return Err("현재 프로젝트의 일반 대화에서 폴더를 첨부해 주세요.".into());
                }
                let path = self.project_folders.selected(&project_id, &expected)?;
                self.project_folder_picks
                    .retain(|chat, _| self.workspace.conversation(chat).is_ok());
                let ticket = self
                    .project_folder_picks
                    .entry(conversation_id)
                    .or_insert_with(|| ProjectFolderTicket {
                        id: uuid::Uuid::new_v4().simple().to_string(),
                        project: project_id.clone(),
                        revision: expected.clone(),
                    });
                if ticket.project != project_id || ticket.revision != expected {
                    *ticket = ProjectFolderTicket {
                        id: uuid::Uuid::new_v4().simple().to_string(),
                        project: project_id,
                        revision: expected,
                    };
                }
                let folder = Self::folder_reply(&ticket.id, &path);
                self.reply = self
                    .reply
                    .take()
                    .map(|r| with_fields(r, serde_json::json!({"folder": folder})));
            }
            Command::AiProjectFileView {
                project_id,
                file_id,
            } => {
                self.require_workspace()?;
                let file = self
                    .project_files
                    .file(&project_id, &file_id)
                    .ok_or("이미 연결이 해제되었거나 교체된 파일입니다.")?;
                if !self
                    .workspace
                    .projects
                    .iter()
                    .any(|project| project.id == project_id)
                {
                    return Err("프로젝트를 찾지 못했습니다.".into());
                }
                let fields = serde_json::json!({"project_file": {
                    "project_id": project_id, "file_id": file_id, "name": file.name, "text": file.text
                }});
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiProjectFileReplace {
                project_id,
                file_id,
                known,
                name,
                text,
            } => {
                self.require_workspace()?;
                if self.project_archive.archived_at(&project_id).is_some() {
                    return Err(
                        "보관한 프로젝트의 파일은 바꿀 수 없습니다. 먼저 다시 꺼내세요.".into(),
                    );
                }
                if self.project_turn_pending(&project_id) {
                    return Err("이 프로젝트의 응답이 끝난 뒤에 파일을 바꿀 수 있습니다.".into());
                }
                self.project_files.replace(
                    &self.data_dir,
                    &self.workspace,
                    &project_id,
                    &known,
                    &file_id,
                    &name,
                    &text,
                )?;
                self.state.error.clear();
                self.refresh_workspace_view();
            }
            Command::AiSetProjectAppearance { id, icon, color } => {
                self.require_workspace()?;
                self.project_appearance.set(
                    &self.data_dir,
                    &self.workspace,
                    &id,
                    icon.as_deref(),
                    color.as_deref(),
                )?;
                self.state.error.clear();
                self.refresh_workspace_view();
            }
            Command::AiArchiveProject { id, archived } => {
                self.require_workspace()?;
                self.project_archive.set(
                    &self.data_dir,
                    &self.workspace,
                    &id,
                    archived,
                    unix_millis(),
                )?;
                self.state.error.clear();
                self.refresh_workspace_view();
            }
            Command::AiTaskRetry { run_id } => self.retry_task(&run_id)?,
            Command::AiTasksRefresh {} => {
                self.tasks.refresh();
                self.refresh_tasks_view();
            }
            Command::AiTaskMigratedHistory { conversation_id, after } => {
                let page = self.migrated_task_history(&conversation_id, after)?;
                let fields = serde_json::json!({ "history": page });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiMemoryAdd { text, source } => {
                let source = match source {
                    None => MemorySource::User {},
                    Some(MemorySourceArg::Message {
                        conversation_id,
                        message_id,
                    }) => {
                        self.require_workspace()?;
                        if !self.workspace.conversations.iter().any(|conversation| {
                            conversation.id == conversation_id
                                && conversation
                                    .messages
                                    .iter()
                                    .any(|message| message.id == message_id)
                        }) {
                            return Err(MEMORY_MESSAGE_GONE.into());
                        }
                        MemorySource::Message {
                            conversation_id,
                            message_id,
                        }
                    }
                    Some(MemorySourceArg::Row {
                        conversation_id,
                        row_id,
                        row_at,
                        role,
                        shown_start,
                    }) => {
                        self.require_workspace()?;
                        let conversation = self.workspace.conversation(&conversation_id);
                        // The same conversations as a mark: not put away, not a
                        // routine, subagent, side chat or read-only one.
                        match conversation {
                            Ok(c) if c.is_v1() => {
                                if c.archived
                                    || c.routine_home.is_some()
                                    || c.routine_run.is_some()
                                    || c.subagent.is_some()
                                    || c.side_chat_parent_id.is_some()
                                {
                                    return Err(MEMORY_ORDINARY_ONLY.into());
                                }
                            }
                            _ => return Err(MEMORY_MESSAGE_GONE.into()),
                        }
                        self.rt_session(&conversation_id)?
                            .check_memory_source(
                                &conversation_id,
                                row_id,
                                row_at,
                                &role,
                                &shown_start,
                            )
                            .map_err(rt_error)?;
                        MemorySource::Message {
                            conversation_id,
                            message_id: format!("v1:{row_id}:{row_at}"),
                        }
                    }
                };
                self.memory_command(|memory| memory.add(&text, source, unix_millis()).map(|_| ()))?;
            }
            Command::AiMemoryUpdate { id, text, enabled } => {
                self.memory_command(|memory| {
                    memory.update(&id, text.as_deref(), enabled, unix_millis())
                })?;
            }
            Command::AiMemoryDelete { id } => {
                self.memory_command(|memory| memory.delete(&id, unix_millis()))?;
            }
            Command::AiMemoryRestore { id } => {
                self.memory_command(|memory| memory.restore(&id))?;
            }
            Command::AiMemoryPurge {} => self.memory_command(Memory::purge)?,
            Command::AiMemoryImport { markdown } => {
                // What was imported stays; a line left out or refused is
                // reported as the command's error and in `ai.memory.import`.
                self.memory_command(|memory| {
                    let report = memory.import(&markdown, unix_millis())?;
                    report.problem().map_or(Ok(()), Err)
                })?;
            }
            Command::AiMemoryCopyList {} => {
                let items: Vec<_> = self
                    .memory
                    .items()
                    .iter()
                    .map(|item| {
                        serde_json::json!({
                            "id": item.id,
                            "text": item.text,
                            "enabled": item.enabled,
                        })
                    })
                    .collect();
                let trash_ids: Vec<_> = self
                    .memory
                    .trash()
                    .iter()
                    .map(|item| item.id.as_str())
                    .collect();
                let fields = serde_json::json!({"items": items, "trash_ids": trash_ids});
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiMemoryCopyApply {
                id,
                text,
                expected_text,
            } => self.memory_command(|memory| {
                memory.copy_apply(&id, &text, expected_text.as_deref(), unix_millis())
            })?,
            Command::AiMemoryEnable { enabled } => {
                self.memory_command(|memory| memory.set_enabled(enabled))?;
                if !enabled {
                    self.episode_capture.cancel(None);
                    self.cancel_dream(false);
                    self.refresh_episode_view();
                }
            }
            Command::AiEpisodeEnable { enabled } => {
                let result = self.episodes.set_enabled(enabled);
                if result.is_ok() && !enabled {
                    self.episode_capture.cancel(None);
                }
                self.refresh_episode_view();
                result?;
            }
            Command::AiEpisodeRetention { days } => {
                let result = self.episodes.set_retention(days, unix_millis());
                self.refresh_episode_view();
                result?;
            }
            Command::AiEpisodeDelete { id } => {
                let result = self.episodes.delete(&id);
                self.refresh_episode_view();
                result?;
            }
            Command::AiEpisodeRemember { id } => self.remember_episode(&id)?,
            Command::AiRecallEnable { enabled } => self.recall.set_enabled(enabled)?,
            Command::AiRecallSearch { query } => self.search_recall(&query)?,
            Command::AiDreamRun {} => self.start_dream(false)?,
            Command::AiDreamAuto { enabled } => self.set_dream_auto(enabled)?,
            Command::AiDreamRevert { id } => self.revert_dream(&id)?,
            Command::AiRoutineCreate {
                name,
                prompt,
                schedule,
                conversation,
                tool_mode,
                permission_mode,
                notifications,
                project_id,
            } => {
                let tool_mode = routine_tool_mode(&tool_mode)?;
                self.routine_conversation(&conversation)?;
                if let Some(project) = &project_id {
                    self.routine_project_choice(project)?;
                }
                let provider = provider_key(self.state.provider);
                let model = self.state.model.clone();
                let new = NewRoutine {
                    name,
                    prompt,
                    schedule,
                    conversation,
                    home: None,
                    project_id,
                    paused: false,
                    tool_mode,
                    permission_mode: permission_mode.unwrap_or(PermissionMode::ReadOnly),
                    notifications: notifications.unwrap_or(true),
                };
                let id = self.routine_command(|routines, now, zone| {
                    routines.create(new, provider, &model, now, zone)
                })?;
                let home = if self.rt_homes_enabled() {
                    let zone = self.routine_zone();
                    let routine = self.routines.get(&id).expect("created routine").clone();
                    match self.rt_ensure_routine_home(&routine, zone.effective.as_ref()) {
                        Ok(home) => Some(home),
                        Err(error) => {
                            self.routine_command(|store, _, zone| store.delete(&id, zone))?;
                            return Err(error);
                        }
                    }
                } else {
                    None
                };
                let fields = serde_json::json!({"home_conversation_id": home});
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
                // The task list groups by the project at once.
                self.refresh_workspace_view();
            }
            Command::AiRoutineUpdate {
                id,
                name,
                prompt,
                schedule,
                conversation,
                tool_mode,
                permission_mode,
                notifications,
                project_id,
            } => {
                let tool_mode = tool_mode.as_deref().map(routine_tool_mode).transpose()?;
                if let Some(conversation) = &conversation {
                    self.routine_conversation(conversation)?;
                }
                // The project a routine already has may be named again (a
                // form that saves something else sends it back) even when it
                // was put away or deleted since; only a new choice is checked.
                if let Some(Some(project)) = &project_id {
                    let current = self
                        .routines
                        .get(&id)
                        .and_then(|routine| routine.project_id.as_deref());
                    if current != Some(project.as_str()) {
                        self.routine_project_choice(project)?;
                    }
                }
                let patch = routines::Patch {
                    name,
                    prompt,
                    schedule,
                    conversation,
                    tool_mode,
                    permission_mode,
                    notifications,
                    paused: None,
                    project_id,
                };
                self.update_routine(&id, patch)?;
                self.refresh_workspace_view();
            }
            Command::AiRoutineDelete { id } => {
                self.delete_routine(&id)?;
            }
            Command::AiRoutinePause {
                id,
                paused,
                require_saved,
            } => {
                if require_saved && self.routines.migration_pending() {
                    let zone = self.routine_zone();
                    if let Err(error) = self
                        .routines
                        .finish_migration_for(&id, zone.effective.as_ref())
                    {
                        self.refresh_routines_view(zone);
                        return Err(error);
                    }
                }
                let changed = self.routine_command(|routines, now, zone| {
                    routines.set_paused(&id, paused, now, zone)
                })?;
                self.after_routine_pause(&id, paused, changed)?;
            }
            Command::AiRoutineRunNow { id } => {
                if self.routine_home_archived(&id) {
                    return Err("루틴의 집 대화가 보관되어 실행할 수 없습니다.".into());
                }
                if self.rt_homes_enabled()
                    && self.routines.get(&id).is_some_and(|routine| routine.paused)
                {
                    return Err("일시 정지된 루틴을 실행할 수 없습니다.".into());
                }
                self.routine_command(|routines, _, _| routines.request_run(&id))?;
                // It starts here when nothing else is running; otherwise it
                // waits for its turn.
                if let (_, Some(result)) = self.run_due_routines(Some(&id)) {
                    result?;
                }
            }
            Command::AiRoutineRunWebhook {
                id,
                wrapped_payload,
                enforce_read_only_ceiling,
            } => {
                if !enforce_read_only_ceiling {
                    return Err("웹훅 실행 권한 상한 플래그가 누락되었습니다.".into());
                }
                if wrapped_payload.is_empty()
                    || wrapped_payload.len() > 32 * 1024
                    || wrapped_payload.contains('\0')
                    || !wrapped_payload.starts_with("<untrusted_webhook_payload")
                    || !wrapped_payload.ends_with("</untrusted_webhook_payload>")
                {
                    return Err("유효하지 않은 웹훅 페이로드 형식입니다.".into());
                }
                if self.routine_home_archived(&id) {
                    return Err("루틴의 집 대화가 보관되어 실행할 수 없습니다.".into());
                }
                let Some(routine) = self.routines.get(&id) else {
                    return Err("웹훅에 연결된 루틴을 찾을 수 없습니다.".into());
                };
                if routine.paused {
                    return Err("일시 정지된 루틴은 웹훅으로 실행할 수 없습니다.".into());
                }
                if routine.permission_mode != agent_rt::PermissionMode::ReadOnly {
                    return Err("웹훅 트리거는 읽기 전용 루틴에서만 실행할 수 있습니다.".into());
                }
                if self.pending_webhook_payloads.len() >= 64
                    && !self.pending_webhook_payloads.contains_key(&id)
                {
                    return Err("웹훅 실행 대기열이 가득 찼습니다.".into());
                }
                self.pending_webhook_payloads
                    .insert(id.clone(), wrapped_payload);
                if let Err(err) = self.routine_command(|routines, _, _| routines.request_run(&id)) {
                    self.pending_webhook_payloads.remove(&id);
                    return Err(err);
                }
                if let (_, Some(Err(err))) = self.run_due_routines(Some(&id)) {
                    self.pending_webhook_payloads.remove(&id);
                    return Err(err);
                }
            }
            Command::AiRoutineTimezones {} => {
                let entry =
                    |zone: SystemZone| serde_json::json!({"key": zone.key(), "name": zone.name()});
                let fields = serde_json::json!({
                    "zones": windows_zones().into_iter().map(entry).collect::<Vec<_>>(),
                    "system": entry(SystemZone::current()),
                    "selected": self.routine_timezone(),
                });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiQueueUpdate { id, prompt } => {
                self.queue_command(|queue| queue.update(&id, &prompt))?;
            }
            Command::AiQueueRemove { id } => self.queue_command(|queue| queue.remove(&id))?,
            Command::AiQueueMove { id, delta } => {
                self.queue_command(|queue| queue.move_by(&id, delta))?;
            }
            Command::AiQueueClear {} => self.queue_command(SendQueue::clear)?,
            // The first message goes out with the next look at the timers.
            Command::AiQueueResume {} => self.queue_command(|queue| {
                queue.resume();
                Ok(())
            })?,
            Command::AiSkillCreate {
                name,
                title,
                description,
                instructions,
                argument_hint,
            } => {
                let new = NewSkill {
                    name,
                    title,
                    description,
                    instructions,
                    argument_hint,
                };
                self.skill_command(|skills| skills.create(&new, unix_millis()))?;
            }
            Command::AiSkillUpdate {
                name,
                new_name,
                title,
                description,
                instructions,
                argument_hint,
            } => {
                let patch = skills::Patch {
                    new_name,
                    title,
                    description,
                    instructions,
                    argument_hint,
                };
                self.skill_command(|skills| skills.update(&name, &patch, unix_millis()))?;
            }
            Command::AiSkillDuplicate { name } => {
                self.skill_command(|skills| skills.duplicate(&name, unix_millis()).map(|_| ()))?;
            }
            Command::AiSkillDelete { name } => {
                self.skill_command(|skills| skills.delete(&name))?;
            }
            Command::AiSkillEnable { name, enabled } => {
                self.skill_command(|skills| skills.set_enabled(&name, enabled))?;
            }
            Command::AiSkillImport { json } => {
                // What was imported stays; an entry left out or refused is
                // reported as the command's error and in `ai.skills.import`.
                self.skill_command(|skills| {
                    let report = skills.import(&json, unix_millis())?;
                    report.problem().map_or(Ok(()), Err)
                })?;
            }
            Command::AiSkillsList { project_id } => {
                let scope = self.skills_project(project_id)?;
                self.skills_command(|skills, _| match &scope {
                    Some(id) => skills.list_project(id),
                    None => Ok(skills.list()),
                })?
            }
            Command::AiSkillsRead { path, project_id } => {
                let scope = self.skills_project(project_id)?;
                self.skills_command(|skills, _| match &scope {
                    Some(id) => skills.read_project(id, &path),
                    None => skills.read(&path),
                })?
            }
            Command::AiSkillsCreate {
                name,
                description,
                instructions,
                keywords,
                websites,
            } => {
                let draft = skill_draft(name, description, instructions, keywords, websites);
                self.skills_command(|skills, _| skills.create(draft))?;
            }
            Command::AiSkillsUpdate {
                path,
                name,
                description,
                instructions,
                keywords,
                websites,
            } => {
                let draft = skill_draft(name, description, instructions, keywords, websites);
                self.skills_command(|skills, _| skills.update(&path, draft))?;
            }
            Command::AiSkillsDuplicate { path } => {
                self.skills_command(|skills, _| skills.duplicate(&path))?;
            }
            Command::AiSkillsImport { folder } => self.skills_command(|skills, picked| {
                let key = skill_store::path_key(Path::new(&folder));
                let path = picked.get(&folder).or_else(|| {
                    picked
                        .values()
                        .find(|path| skill_store::path_key(path) == key)
                });
                skills.import(path.ok_or(SKILLS_FOLDER_NOT_PICKED)?)
            })?,
            Command::AiSkillsDelete { path } => {
                self.skills_command(|skills, _| skills.delete(&path))?;
            }
            Command::AiSkillsEnable { path, enabled } => {
                self.skills_command(|skills, _| skills.enable(&path, enabled))?;
            }
            Command::AiMcpTest { name, server } => {
                self.mcp_command(|mcp| mcp.test(&name, server))?;
            }
            Command::AiMcpSave {
                name,
                server,
                previous_name,
                client_secret,
            } => {
                self.mcp_command(|mcp| {
                    mcp.save(
                        previous_name.as_deref(),
                        &name,
                        server,
                        client_secret.as_ref(),
                    )
                })?;
            }
            Command::AiMcpDelete { name } => self.mcp_command(|mcp| mcp.delete(&name))?,
            Command::AiMcpEnable { name, enabled } => {
                self.mcp_command(|mcp| mcp.enable(&name, enabled))?;
            }
            Command::AiMcpConnect { name } => self.mcp_command(|mcp| mcp.connect(&name))?,
            Command::AiMcpCancel { name } => self.mcp_command(|mcp| mcp.cancel(&name))?,
            Command::AiMcpRefresh { name } => self.mcp_command(|mcp| mcp.refresh(&name))?,
            Command::AiMcpTools { name } => self.mcp_command(|mcp| mcp.tools(&name))?,
            Command::AiSessionSet {
                conversation_id,
                permission_mode,
                final_confirm,
                thinking_level,
                fast_mode,
            } => {
                let options = agent_rt::OptionsPatch {
                    thinking_level,
                    fast_mode,
                };
                let runtime = self.rt_session(&conversation_id)?;
                // The mode changes only while the session is idle; the
                // options of the model change whenever.
                if !options.is_empty() && permission_mode.is_none() && final_confirm.is_none() {
                    runtime
                        .update_model_options(&conversation_id, options)
                        .map_err(rt_error)?;
                } else {
                    runtime
                        .update_session(&conversation_id, permission_mode, final_confirm)
                        .map_err(rt_error)?;
                    runtime
                        .update_model_options(&conversation_id, options)
                        .map_err(rt_error)?;
                }
                self.state.error.clear();
            }
            Command::AiSessionResolve {
                conversation_id,
                suspension_id,
                response,
            } => {
                self.rt_resolve(&conversation_id, &suspension_id, &response)?;
            }
            Command::AiPermissionSettingsGet {} => {
                let settings = self.rt_runtime()?.settings_view();
                let fields = serde_json::json!({ "settings": settings,
                    "completion_sound_file": self.completion_sound.as_ref().map(completion_sound::Sound::name),
                });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiCompletionSoundSet { name, wav_base64 } => {
                self.rt_runtime()?;
                let sound = completion_sound::Sound::save(&self.data_dir, name, wav_base64)?;
                let fields = serde_json::json!({ "completion_sound_file": sound.name() });
                self.completion_sound = Some(sound);
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::TerminalOpen { project_id } => self.open_project_terminal(&project_id)?,
            Command::AiCompletionSoundReset {} => {
                self.rt_runtime()?;
                completion_sound::Sound::reset(&self.data_dir)?;
                self.completion_sound = None;
            }
            Command::AiCompletionSoundPlay {} => {
                let enabled = self.rt_runtime()?.agent_settings().completion_sound;
                let played = enabled
                    && self
                        .completion_sound
                        .as_ref()
                        .is_some_and(completion_sound::Sound::play);
                let fields = serde_json::json!({ "played": played, "enabled": enabled });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiCompletionSoundPreview {} => {
                let enabled = self.rt_runtime()?.agent_settings().completion_sound;
                let preview =
                    completion_sound::Preview::run(enabled, self.completion_sound.as_ref());
                let fields = serde_json::json!({
                    "enabled": preview.enabled, "custom": preview.custom, "requested": preview.requested,
                });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiPermissionSettingsSet {
                default_permission_mode,
                follow_up_behavior,
                default_thinking_level,
                default_fast_mode,
                turn_token_budget,
                routine_timezone,
                resume_after_restart,
                notify_needs_attention,
                notify_task_completions,
                notify_routine_completions,
                completion_sound,
                readable_roots,
                writable_roots,
                tool_rules,
            } => {
                let previous_zone = self.routine_timezone();
                let settings = self
                    .rt_runtime()?
                    .update_agent_settings(agent_rt::SettingsPatch {
                        default_permission_mode,
                        follow_up_behavior,
                        default_thinking_level,
                        default_fast_mode,
                        turn_token_budget,
                        routine_timezone,
                        resume_after_restart,
                        notify_needs_attention,
                        notify_task_completions,
                        notify_routine_completions,
                        completion_sound,
                        readable_roots,
                        writable_roots,
                        tool_rules,
                        ..Default::default()
                    })
                    .map_err(settings_error)?;
                if settings.routine_timezone != previous_zone {
                    let zone = self.routine_zone();
                    self.routines
                        .observe((self.time.wall)(), zone.effective.as_ref());
                    self.refresh_routines_view(zone);
                }
                if !settings.notify_task_completions {
                    self.notices.disable();
                }
                let fields = serde_json::json!({ "settings": settings });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
                self.state.error.clear();
            }
            Command::AiSessionRows {
                conversation_id,
                after,
                limit,
            } => {
                let limit = limit.unwrap_or(RT_MAX_ROWS).min(RT_MAX_ROWS) as usize;
                let page = self
                    .rt_session(&conversation_id)?
                    .rows(&conversation_id, after, limit)
                    .map_err(rt_error)?;
                let fields = serde_json::json!({"rows": page.rows, "more": page.more, "feedback": page.feedback});
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiSessionRow {
                conversation_id,
                id,
            } => {
                let row = self
                    .rt_session(&conversation_id)?
                    .row(&conversation_id, id)
                    .map_err(rt_error)?
                    .ok_or(RT_ROW_GONE)?;
                let fields = serde_json::json!({ "row": row });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiSessionReveal {
                conversation_id,
                path,
            } => self.rt_reveal(&conversation_id, &path)?,
            Command::AiSessionCopyFile {
                conversation_id,
                path,
            } => self.rt_copy_file(&conversation_id, &path)?,
            Command::AiSessionOpenWith {
                conversation_id,
                path,
            } => self.rt_open_with(&conversation_id, path),
            Command::AiSessionArtifacts {
                conversation_id,
                path,
                after_kind,
                after_name,
            } => {
                let listing = self.rt_artifacts(
                    &conversation_id,
                    &path,
                    after_kind.as_deref(),
                    after_name.as_deref(),
                )?;
                let fields = serde_json::json!({ "listing": listing });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiSessionArtifactRename {
                conversation_id,
                path,
                name,
                entry_kind,
            } => {
                let renamed =
                    self.rt_artifact_rename(&conversation_id, &path, &name, entry_kind)?;
                let fields = serde_json::json!({ "renamed": renamed });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiSessionArtifactMove {
                conversation_id,
                path,
                destination,
                entry_kind,
            } => {
                let moved =
                    self.rt_artifact_move(&conversation_id, &path, &destination, entry_kind)?;
                let fields = serde_json::json!({ "moved": moved });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiSessionArtifactAdd {
                conversation_id,
                path,
                name,
                data_base64,
            } => {
                let added = self.rt_artifact_add(&conversation_id, &path, &name, &data_base64)?;
                let fields = serde_json::json!({ "added": added });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiSessionArtifactCreateFolder {
                conversation_id,
                path,
                name,
            } => {
                let created = self.rt_artifact_create_folder(&conversation_id, &path, &name)?;
                let fields = serde_json::json!({ "created": created });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiSessionArtifactTrash {
                conversation_id,
                path,
            } => {
                let trashed = self.rt_artifact_trash(&conversation_id, &path)?;
                let fields = serde_json::json!({ "trashed": trashed });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiSessionArtifactTrashList {
                conversation_id,
                after_trashed_at,
                after_id,
            } => {
                let trash = self.rt_artifact_trash_list(
                    &conversation_id,
                    after_trashed_at,
                    after_id.as_deref(),
                )?;
                let fields = serde_json::json!({ "trash": trash });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiSessionArtifactRestore {
                conversation_id,
                id,
                new_name,
            } => {
                let restored =
                    self.rt_artifact_restore(&conversation_id, &id, new_name.as_deref())?;
                let fields = serde_json::json!({ "restored": restored });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiSessionArtifactPurge {
                conversation_id,
                id,
            } => {
                let purged = self.rt_artifact_purge(&conversation_id, &id)?;
                let fields = serde_json::json!({ "purged": purged });
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiSessionSendMessage {
                conversation_id,
                text,
            } => self.rt_send_session_message(&conversation_id, &text)?,
            Command::AiSessionContinue { conversation_id } => {
                self.rt_continue(&conversation_id)?;
            }
            Command::AiSessionEditMessage {
                conversation_id,
                row_id,
                text,
            } => {
                self.rt_edit_message(&conversation_id, row_id, &text)?;
            }
            Command::AiSessionBranch {
                conversation_id,
                row_id,
            } => {
                self.rt_branch(&conversation_id, row_id)?;
            }
            Command::AiSessionFeedback {
                conversation_id,
                row_id,
                answer_at,
                seen,
                value,
            } => {
                let change = self
                    .rt_session(&conversation_id)?
                    .set_feedback(
                        &conversation_id,
                        row_id,
                        answer_at,
                        seen.as_deref(),
                        value.as_deref(),
                    )
                    .map_err(rt_error)?;
                let fields = serde_json::json!({"row_id": row_id, "feedback": change.mark, "applied": change.applied});
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Command::AiSessionQueueRemove {
                conversation_id,
                timestamp,
                ..
            } => {
                self.rt_session(&conversation_id)?
                    .remove_queued(&conversation_id, timestamp)
                    .map_err(rt_error)?;
                self.state.error.clear();
            }
            Command::AiSessionQueueUpdate {
                conversation_id,
                timestamp,
                text,
                ..
            } => {
                self.rt_queue_update(&conversation_id, timestamp, &text)?;
            }
            Command::AiSessionQueueSendNow {
                conversation_id,
                timestamp,
                ..
            } => {
                self.rt_queue_send_now(&conversation_id, timestamp)?;
            }
            Command::AiSessionQueueMove {
                conversation_id,
                timestamp,
                before_timestamp,
                ..
            } => {
                self.rt_session(&conversation_id)?
                    .move_queued(&conversation_id, timestamp, before_timestamp)
                    .map_err(rt_error)?;
                self.state.error.clear();
            }
            Command::AiAttachmentDiscard { ids } => {
                for id in ids {
                    self.discard_staged(&id);
                }
            }
            Command::AiContextRegion { target_id } => {
                self.rt_query(ContextQuery::Region(target_id))?
            }
            Command::AiContextTabs {} => self.rt_query(ContextQuery::Tabs)?,
            Command::AiContextSelection { target_id } => {
                self.rt_query(ContextQuery::Selection(target_id))?;
            }
            Command::AiPickFolder {} => self.pick_folder()?,
            Command::AiMigrationRetry { id } => self.migration_retry(id.as_deref())?,
            Command::AiMcpServerGet { name } => {
                self.mcp_command(|mcp| mcp.server_get(&name))?;
            }
        }
        Ok(())
    }
}
