//! A panel addresses its parent or a single side chat explicitly. The global
//! workspace selection remains the conversation shown in the main window.
use super::*;

pub(super) struct Scope {
    pub(super) parent_id: String,
    pub(super) conversation_id: Option<String>,
}

impl Core {
    pub(super) fn bump_side_chat(&mut self) {
        self.state.side_chat_revision = self.state.side_chat_revision.wrapping_add(1).max(1);
    }

    pub(super) fn side_chat_target(
        &self,
        parent: &str,
        id: Option<&str>,
    ) -> Result<&Conversation, String> {
        let owner = self.workspace.conversation(parent)?;
        if !owner.is_v1()
            || owner.archived
            || owner.subagent.is_some()
            || owner.side_chat_parent_id.is_some()
            || owner.routine_run.is_some()
            || owner.routine_home.is_some()
        {
            return Err("일반 대화에서 곁대화를 열 수 있습니다.".into());
        }
        match id {
            Some(id) if id != parent => self
                .workspace
                .conversation(id)
                .ok()
                .filter(|chat| {
                    !chat.archived && chat.side_chat_parent_id.as_deref() == Some(parent)
                })
                .ok_or_else(|| "이 상위 대화에 속한 곁대화를 찾을 수 없습니다.".into()),
            _ => Ok(owner),
        }
    }

    pub(super) fn rt_side_chat_state(
        &mut self,
        parent: &str,
        id: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let target = self.side_chat_target(parent, id)?;
        let model =
            self.resolve_conversation_model(provider_from_key(&target.provider), &target.model);
        let session = if id.is_some() {
            Some(self.rt_conversation_summary(target)?)
        } else {
            None
        };
        let chats: Vec<_> = self
            .workspace
            .conversations
            .iter()
            .filter(|c| !c.archived && c.side_chat_parent_id.as_deref() == Some(parent))
            .map(|c| serde_json::json!({"id":c.id, "title":c.title}))
            .collect();
        let fields = serde_json::json!({"side_chats":chats, "session":session, "provider":target.provider, "model":model});
        // A panel can be watching a conversation absent from the full-page snapshot.
        if self.state.side_chat_revision == 0 {
            self.bump_side_chat();
        }
        Ok(fields)
    }

    pub(super) fn rt_conversation_summary(
        &self,
        c: &Conversation,
    ) -> Result<SessionSummary, String> {
        let runtime = self.rt_session(&c.id)?;
        let mut session = runtime.summary(&c.id).map_err(rt_error)?;
        let model = self.resolve_conversation_model(provider_from_key(&c.provider), &c.model);
        let declared = self.rt_model_info(&model);
        let caps = agent_rt::model_options::capabilities(&model, declared.as_ref());
        session.effective_thinking_level =
            agent_rt::model_options::effective_level(session.thinking_level, &caps);
        session.subagents = self.rt_subagents(runtime, &c.id);
        Ok(session)
    }

    pub(super) fn rt_side_chat_destination(
        &self,
        workspace: &mut Workspace,
        scope: &Scope,
    ) -> Result<(String, bool), String> {
        let parent = self.side_chat_target(&scope.parent_id, scope.conversation_id.as_deref())?;
        if scope.conversation_id.is_some() {
            return Ok((parent.id.clone(), false));
        }
        let provider = provider_from_key(&parent.provider);
        let model = self.require_conversation_model(provider, &parent.model)?;
        let runtime = self.rt_session(&parent.id)?;
        let shown = workspace.active_id.clone();
        let id = workspace.create_hidden_conversation(
            parent.project_id.as_deref(),
            &parent.provider,
            &model,
        )?;
        let chat = workspace.conversations.last_mut().expect("new side chat");
        chat.side_chat_parent_id = Some(parent.id.clone());
        workspace.active_id = shown;
        self.rt_create_session(
            workspace,
            &id,
            parent.project_id.as_deref(),
            provider,
            &model,
            RtStart::default(),
        )?;
        if let Err(error) = runtime.seed_side_chat(&parent.id, &id) {
            let _ = runtime.delete_session(&id, None);
            return Err(rt_error(error));
        }
        let chat = workspace.conversation(&id)?;
        if runtime
            .session_record(&id, chat.session_dir.as_deref())
            .is_some_and(|record| record.model.id.trim().is_empty())
        {
            let settings = self.rt_configure_settings(runtime, workspace, chat, &model);
            if let Err(error) = runtime.configure(
                &id,
                ModelRef {
                    provider: provider_key(provider).into(),
                    id: model.clone(),
                },
                settings,
            ) {
                let _ = runtime.delete_session(&id, None);
                return Err(rt_error(error));
            }
        }
        Ok((id, true))
    }
}
