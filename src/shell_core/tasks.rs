//! Legacy task history and runtime session task summaries.

use super::*;

/// One line that says what a session waits for the user with
/// (docs/CEF_CUTOVER.md, 2.2): the line of the approval card
/// (docs/CEF_R4_PERMISSIONS.md, 4), the title and message of a confirmation, or the
/// first question.
pub(super) fn attention_text(suspension: &serde_json::Value) -> String {
    let field = |value: &serde_json::Value, name: &str| -> String {
        value[name].as_str().unwrap_or_default().trim().to_owned()
    };
    let text = match suspension["kind"].as_str().unwrap_or_default() {
        "approval" => {
            let request = &suspension["request"];
            match request["type"].as_str().unwrap_or_default() {
                "tool" => {
                    let title = field(request, "title");
                    if title.is_empty() {
                        field(request, "name")
                    } else {
                        title
                    }
                }
                "file" => {
                    let verb = if request["op"] == "read" {
                        "읽기"
                    } else {
                        "쓰기"
                    };
                    format!("{verb} {}", field(request, "path"))
                }
                "browser" => {
                    let verb = match request["action"].as_str().unwrap_or_default() {
                        "read" => "브라우저 읽기",
                        "download" => "브라우저에서 내려받기",
                        _ => "브라우저 조작",
                    };
                    format!("{verb} {}", field(request, "url"))
                }
                "network" => format!("네트워크 접근 {}", field(request, "url")),
                _ => String::new(),
            }
        }
        "action-confirmation" => {
            let title = field(suspension, "title");
            let message = field(suspension, "message");
            if message.is_empty() {
                title
            } else if title.is_empty() {
                message
            } else {
                format!("{title}: {message}")
            }
        }
        "ask-user-question" => field(&suspension["questions"][0], "question"),
        _ => String::new(),
    };
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > ATTENTION_TEXT_CHARS {
        let mut cut: String = text.chars().take(ATTENTION_TEXT_CHARS - 1).collect();
        cut.push('…');
        cut
    } else {
        text
    }
}

/// The session that waits for the user longest.
pub(super) struct WaitingSession {
    pub(super) conversation_id: String,
    pub(super) suspension_id: String,
    pub(super) kind: &'static str,
    pub(super) text: String,
    since_ms: i64,
}

impl Core {
    /// Rebuilds `ai.tasks` from memory: after the task list or the
    /// conversations changed, never per state request.
    pub(super) fn refresh_tasks_view(&mut self) {
        let (items, mut last_finished) = self.tasks.view(&self.workspace);
        // Whichever run ended last, of the old structure or of the new
        // runtime, is the one a notice is about.
        if let Some(ended) = &self.rt_finished {
            let later = last_finished
                .as_ref()
                .is_none_or(|last| last.finished_at_ms <= ended.finished_at_ms);
            let title = self
                .workspace
                .conversations
                .iter()
                .find(|conversation| conversation.id == ended.conversation_id)
                .map(|conversation| conversation.title.clone());
            if let (true, Some(title)) = (later, title) {
                last_finished = Some(agent_tasks::LastFinished {
                    run_id: ended.run_id.clone(),
                    conversation_id: Some(ended.conversation_id.clone()),
                    status: ended.status,
                    title,
                    finished_at_ms: ended.finished_at_ms,
                });
            }
        }
        self.state.tasks.items = items;
        self.state.tasks.last_finished = last_finished;
    }

    pub(super) fn migrated_task_history(
        &self,
        conversation_id: &str,
        after: Option<u64>,
    ) -> Result<agent_tasks::MigratedHistoryPage, String> {
        self.require_workspace()?;
        let conversation = self
            .workspace
            .conversations
            .iter()
            .find(|conversation| {
                conversation.id == conversation_id
                    && conversation.is_v1()
                    && !conversation.archived
                    && conversation.is_ordinary()
            })
            .ok_or(TASK_CONVERSATION_GONE)?;
        self.rt.as_ref().ok_or(RT_UNAVAILABLE)?;
        agent_tasks::migrated_history(&self.data_dir, conversation, after)
    }

    /// `ai_task_retry`: legacy agent runs cannot be restarted after removing
    /// the legacy engine host.
    pub(super) fn retry_task(&mut self, run_id: &str) -> Result<(), String> {
        self.tasks.get(run_id).ok_or(TASK_NOT_FOUND)?;
        Err(AGENT_UNAVAILABLE.into())
    }

    /// The session that waits for the user longest, and, while new
    /// conversations run on the new agent runtime, the task list: one
    /// entry for every conversation of the runtime that is not put away,
    /// the one whose session changed last first
    /// (docs/CEF_CUTOVER.md, 2.2 and 7).
    pub(super) fn rt_tasks(&self) -> (Option<WaitingSession>, Option<Vec<SessionTask>>) {
        let Some(rt) = &self.rt else {
            return (None, None);
        };
        let conversations: HashMap<&str, &Conversation> = self
            .workspace
            .conversations
            .iter()
            .filter(|conversation| {
                conversation.is_v1()
                    && !conversation.archived
                    && conversation.subagent.is_none()
                    && conversation.side_chat_parent_id.is_none()
            })
            .map(|conversation| (conversation.id.as_str(), conversation))
            .collect();
        let mut waiting: Option<WaitingSession> = None;
        let mut sessions = Vec::new();
        for session in rt.runtime.overview() {
            let Some(conversation) = conversations.get(session.id.as_str()) else {
                continue;
            };
            if let Some(suspension) = &session.suspension {
                let kind = match suspension["kind"].as_str() {
                    Some("approval") => Some("approval"),
                    Some("action-confirmation") => Some("action-confirmation"),
                    Some("ask-user-question") => Some("ask-user-question"),
                    _ => None,
                };
                let since_ms = suspension["created_at_ms"].as_i64().unwrap_or(i64::MAX);
                let earlier = waiting.as_ref().is_none_or(|known| {
                    (since_ms, session.id.as_str())
                        < (known.since_ms, known.conversation_id.as_str())
                });
                if let (Some(kind), true) = (kind, earlier) {
                    waiting = Some(WaitingSession {
                        conversation_id: session.id.clone(),
                        suspension_id: suspension["id"].as_str().unwrap_or_default().to_owned(),
                        kind,
                        text: attention_text(suspension),
                        since_ms,
                    });
                }
            }
            if rt.enabled {
                let updated_at_ms = u64::try_from(session.updated_at_ms).unwrap_or(0);
                sessions.push((updated_at_ms, session, *conversation));
            }
        }
        if !rt.enabled {
            return (waiting, None);
        }
        sessions.sort_by(|(left_ms, left, _), (right_ms, right, _)| {
            (right_ms, &right.id).cmp(&(left_ms, &left.id))
        });
        sessions.truncate(agent_tasks::MAX_TASKS);
        let items = sessions
            .into_iter()
            .map(|(updated_at_ms, session, conversation)| {
                let preview = rt
                    .runtime
                    .task_answer_preview(&session.id, conversation.session_dir.as_deref());
                let unread = session_is_unread(conversation, &session, || preview.is_some());
                SessionTask {
                    preview: preview.unwrap_or_default(),
                    unread,
                    conversation_id: session.id,
                    title: conversation.title.clone(),
                    project_id: conversation.project_id.clone(),
                    routine_project_id: self.routine_run_project(conversation),
                    routine: session.routine_id.is_some(),
                    status: match session.status {
                        SessionStatus::Idle => "idle",
                        SessionStatus::Running => "running",
                        SessionStatus::Suspended => "suspended",
                        SessionStatus::Errored => "errored",
                        // A conversation that was put away and taken out
                        // again: its run was stopped.
                        SessionStatus::Interrupted | SessionStatus::Aborted => "interrupted",
                    },
                    updated_at_ms,
                    provider: conversation.provider.clone(),
                    model: conversation.model.clone(),
                }
            })
            .collect();
        (waiting, Some(items))
    }
}
