//! Shell settings and state for skills and MCP servers.

use super::*;

/// What the form of a skill sends, as the store takes it.
pub(super) fn skill_draft(
    name: String,
    description: String,
    instructions: String,
    keywords: Vec<String>,
    websites: Vec<String>,
) -> skill_store::SkillDraft {
    skill_store::SkillDraft {
        name,
        description,
        instructions,
        keywords,
        websites,
        enabled: true,
    }
}

impl Core {
    /// A skill command. Skills are managed while a response is running too:
    /// a message is read when it is sent, so what changed counts from the
    /// next one, a waiting message and a routine's included.
    pub(super) fn skill_command(
        &mut self,
        edit: impl FnOnce(&mut Skills) -> Result<(), String>,
    ) -> Result<(), String> {
        // The new runtime reads the skills from the folders of the account;
        // the old store is not written again.
        if self.rt.as_ref().is_some_and(|rt| rt.enabled) {
            return Err(SKILLS_OLD_REFUSED.into());
        }
        let result = edit(&mut self.skills);
        // A failed save leaves its message in the view.
        self.state.skills = self.skills.view();
        result?;
        self.state.error.clear();
        Ok(())
    }

    /// The project a skills list or read is scoped to: only one that is
    /// registered in the workspace, never a path.
    pub(super) fn skills_project(
        &self,
        project_id: Option<String>,
    ) -> Result<Option<String>, String> {
        match project_id {
            None => Ok(None),
            Some(id)
                if agent_rt::session::valid_id(&id)
                    && self.workspace.projects.iter().any(|item| item.id == id) =>
            {
                Ok(Some(id))
            }
            Some(_) => Err("프로젝트를 찾을 수 없습니다.".into()),
        }
    }

    /// A command of the skills of the account (`ai_skills_*`), answered at
    /// once with the fields `run` gives. `run` gets the folders the user
    /// picked in this run. Only while the new runtime is in use.
    pub(super) fn skills_command(
        &mut self,
        run: impl FnOnce(
            &agent_rt::runtime::SkillAdmin<'_>,
            &HashMap<String, PathBuf>,
        ) -> Result<serde_json::Value, String>,
    ) -> Result<(), String> {
        if self.closing {
            return Err(SHUTTING_DOWN.into());
        }
        let rt = self
            .rt
            .as_ref()
            .filter(|rt| rt.enabled)
            .ok_or(SKILLS_NEW_ONLY)?;
        let fields = run(&rt.runtime.skills(), &self.picked_folders)?;
        self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
        self.state.error.clear();
        Ok(())
    }

    /// Rebuilds `ai.mcp`: after a command or an event of the MCP servers,
    /// never per state request.
    pub(super) fn refresh_mcp_view(&mut self) {
        self.state.mcp = self.mcp.view();
    }

    /// An MCP server command. The servers are managed while a response is
    /// running too. A command that is done answers with its fields at
    /// once; one that started a job is answered by [`Self::mcp_event`].
    pub(super) fn mcp_command(
        &mut self,
        start: impl FnOnce(&Mcp) -> Result<Started, String>,
    ) -> Result<(), String> {
        let started = if self.closing {
            Err(SHUTTING_DOWN.into())
        } else {
            start(&self.mcp)
        };
        // A failed save leaves its message in the view.
        self.refresh_mcp_view();
        match started? {
            Started::Done(fields) => {
                self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
            }
            Started::Job(id) => {
                if let Some(reply) = self.reply.take() {
                    self.mcp_replies.insert(id, reply);
                }
            }
        }
        self.state.error.clear();
        Ok(())
    }

    /// Something of the MCP servers changed on another thread: a job
    /// ended, an authorization came back or ran out. The command that
    /// waited for the job is answered.
    pub(super) fn mcp_event(&mut self, event: McpEvent) {
        self.refresh_mcp_view();
        let Some((id, result)) = event.done else {
            return;
        };
        let Some(reply) = self.mcp_replies.remove(&id) else {
            return;
        };
        match result {
            Ok(fields) => self.finish_command(Some(with_fields(reply, fields)), Ok(())),
            Err(message) => self.finish_command(Some(reply), Err(message)),
        }
    }
}
