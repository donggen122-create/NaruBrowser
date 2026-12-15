//! Routine sessions, results, and retention in the agent runtime.

use super::*;

/// The most bytes of a memory file that are read: enough for the characters
/// the prompt carries and one more, so a cut can be told.
const ROUTINE_MEMORY_READ_BYTES: u64 = 4 * (agent_rt::prompt::ROUTINE_MEMORY_CHARS as u64 + 1);

/// The memory file of a routine in `dir` (`<account>\memory\routines\<id>`):
/// made with the line `# <name>` when it is missing, then read. `None` when
/// the folder or the file cannot be made or read.
fn routine_memory(dir: &Path, name: &str) -> Option<String> {
    use std::io::{Read as _, Write as _};
    std::fs::create_dir_all(dir).ok()?;
    let file = dir.join(agent_rt::prompt::ROUTINE_MEMORY_FILE);
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
    {
        Ok(mut created) => created.write_all(format!("# {name}\n").as_bytes()).ok()?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&file)
        .ok()?
        .take(ROUTINE_MEMORY_READ_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The session rules that imitate the tool mode of a read-only routine
/// (docs/CEF_CUTOVER.md, 2.2): "read" refuses whatever changes a page or
/// downloads from one, and "off" refuses the tools that read as well. The
/// session itself is `read-only`.
fn routine_permission(
    routine: &Routine,
    webhook_ceiling: bool,
) -> agent_rt::permission::PermissionConfig {
    use agent_rt::permission::{BrowserAction, PermissionConfig, Rule};
    let mut config = PermissionConfig::default();
    if !webhook_ceiling && routine.permission_mode != PermissionMode::ReadOnly {
        return config;
    }
    for action in [BrowserAction::Modify, BrowserAction::Download] {
        config.rules.deny.push(Rule::Browser {
            action: Some(action),
            url: None,
        });
    }
    if webhook_ceiling {
        for tool in ["run_command", "pty_session", "os_window"] {
            config.rules.deny.push(Rule::tool(tool));
        }
    }
    if routine.tool_mode == ToolMode::Off {
        config.rules.deny.push(Rule::tool("repl"));
        config.rules.deny.push(Rule::tool("read_file"));
        if webhook_ceiling {
            config.rules.deny.push(Rule::Browser {
                action: Some(BrowserAction::Read),
                url: None,
            });
        }
    }
    config
}

/// A conversation a run of a routine left behind and the user did nothing
/// with ([`Core::untouched_run`]).
struct UntouchedRun {
    /// The routine whose run it was.
    routine_id: String,
    /// The run is over and nobody stopped it: it ended by itself or it
    /// failed. A run that goes on, waits for an answer or was stopped is
    /// not.
    over: bool,
}

impl Core {
    /// Whether `conversation` is what a run of a routine left behind and
    /// the user did nothing with (docs/CEF_CUTOVER.md, 2.2); if so, the
    /// routine and whether the run is over. Such a conversation does not
    /// count toward the limit of the conversations, and a routine keeps
    /// only the newest of its own ([`Self::prune_routine_runs`]).
    ///
    /// Its session was started by a routine and holds what one run of a
    /// routine leaves: one message that was sent and one turn. A row does
    /// not say who wrote it, so a second message is taken to be the user's,
    /// and a second turn is a run the user told to go on. No message waits
    /// in it, it is not put away and in no project, and no routine names it
    /// as the conversation its runs go to. Whatever cannot be read counts as
    /// touched.
    fn untouched_run(
        &self,
        conversation: &Conversation,
        sessions: &HashMap<String, SessionOverview>,
    ) -> Option<UntouchedRun> {
        if !conversation.is_v1() || conversation.archived || conversation.project_id.is_some() {
            return None;
        }
        let session = sessions.get(&conversation.id)?;
        let routine_id = session.routine_id.clone()?;
        let id = conversation.id.as_str();
        let chosen = self
            .routines
            .items()
            .iter()
            .any(|routine| routine.conversation.conversation_id() == Some(id));
        if chosen || session.waiting > 0 {
            return None;
        }
        let used = self
            .rt
            .as_ref()?
            .runtime
            .session_use(id, conversation.session_dir.as_deref())
            .ok()?;
        (used.messages == 1 && used.turns == 1).then_some(UntouchedRun {
            routine_id,
            // A run that failed is over like one that ended: a routine that
            // fails every time (no connection, a limit of the account) must
            // not keep every conversation it made. A run somebody stopped,
            // or one the closing of the app cut off, is left to them.
            over: matches!(session.status, SessionStatus::Idle | SessionStatus::Errored),
        })
    }

    /// How many conversations of `workspace` do not count toward
    /// [`ai_workspace::MAX_CONVERSATIONS`]: the ones runs of routines left
    /// behind untouched. The sessions are looked at only when a new
    /// conversation would otherwise be refused, and no further than it
    /// takes to let it in.
    ///
    /// Being shown does not make such a conversation count, and neither
    /// does a title that is not the name of its routine any more: the
    /// routine may have been renamed, not the conversation. Both keep a
    /// conversation from being deleted ([`Self::prune_routine_runs`]),
    /// which is where they matter; here they would only make the limit
    /// depend on what the user looks at.
    pub(super) fn uncounted_conversations(&self, workspace: &Workspace) -> usize {
        let missing =
            (workspace.conversations.len() + 1).saturating_sub(ai_workspace::MAX_CONVERSATIONS);
        if missing == 0 || self.rt.is_none() {
            return 0;
        }
        let sessions = self.rt_sessions();
        workspace
            .conversations
            .iter()
            .filter(|conversation| {
                conversation.routine_home.is_some()
                    || conversation.subagent.is_some()
                    || conversation.side_chat_parent_id.is_some()
                    || self.untouched_run(conversation, &sessions).is_some()
            })
            .take(missing)
            .count()
    }

    /// A routine keeps the newest [`ROUTINE_RUNS_KEPT`] conversations of its
    /// runs that nobody touched; the older ones are deleted, the oldest
    /// first, the way `ai_delete_conversation` deletes a conversation
    /// (docs/CEF_CUTOVER.md, 2.2). It is looked at when a run of the routine
    /// has started and when one has ended.
    ///
    /// Only a conversation whose run is over by itself is deleted, one that
    /// ended or failed: one that runs, waits for an answer or was stopped
    /// stays. So does every
    /// conversation the user touched ([`Self::untouched_run`]), the one
    /// shown, and one whose title is not the name of the routine: whether
    /// the user renamed the conversation or the routine cannot be told
    /// apart. The conversations of a routine that was deleted stay as they
    /// are. Nothing here fails the run: what could not be deleted is
    /// written to the standard error stream, and the user's `ai.error` is
    /// left alone.
    pub(super) fn prune_routine_runs(&mut self, routine_id: &str) {
        // What the user is doing goes first, and so does closing: the next
        // run tidies up.
        if self.closing || !self.state.workspace.ready || self.idle_ai().is_err() {
            return;
        }
        let Some(routine) = self.routines.get(routine_id) else {
            return;
        };
        let sessions = self.rt_sessions();
        let shown = self.workspace.active_id.as_deref();
        // The oldest first: the list is in the order the conversations
        // were made, whatever a clock said then.
        let runs: Vec<(&str, bool)> = self
            .workspace
            .conversations
            .iter()
            .filter(|conversation| {
                conversation.title == routine.name
                    && shown != Some(conversation.id.as_str())
                    && conversation.routine_home.is_none()
                    && !self
                        .routines
                        .items()
                        .iter()
                        .any(|routine| routine.home.as_ref() == Some(&conversation.id))
            })
            .filter_map(|conversation| {
                let run = self.untouched_run(conversation, &sessions)?;
                let waiting = routine.history.iter().any(|entry| {
                    entry.status == RunStatus::Waiting
                        && entry.conversation_id.as_deref() == Some(conversation.id.as_str())
                });
                (run.routine_id == routine_id)
                    .then_some((conversation.id.as_str(), run.over && !waiting))
            })
            .collect();
        let old: Vec<String> = runs[..runs.len().saturating_sub(ROUTINE_RUNS_KEPT)]
            .iter()
            .filter(|(_, over)| *over)
            .map(|(id, _)| (*id).to_owned())
            .collect();
        if old.is_empty() {
            return;
        }
        // The shell core has no log of its own. A stream nobody reads must
        // not end the owner thread, so the line is not printed with a macro
        // that panics when it cannot write.
        let report = |line: String| {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "naru: {line}");
        };
        match self.delete_conversations(&old, false) {
            Ok(deleted) => {
                for (id, error) in deleted.session_folders_left {
                    report(format!(
                        "루틴 실행 대화 {id}의 세션 폴더를 지우지 못했습니다: {error}"
                    ));
                }
            }
            Err(error) => report(format!(
                "루틴의 오래된 실행 대화를 지우지 못했습니다: {error}"
            )),
        }
    }

    /// The run of a routine on the new agent runtime is over: the status
    /// its session ended with becomes the entry of the routine's history
    /// (docs/CEF_CUTOVER.md, 2.2).
    pub(super) fn rt_routine_ended(
        &mut self,
        run: RoutineRun,
        status: SessionStatus,
        error: Option<String>,
    ) {
        if self.rt_homes_enabled() {
            self.rt_finish_routine_result(&run, status);
        }
        let (status, reason) = match status {
            SessionStatus::Idle => (RunStatus::Completed, String::new()),
            SessionStatus::Errored => (
                RunStatus::Failed,
                error.filter(|error| !error.trim().is_empty()).map_or_else(
                    || ROUTINE_FAILED.into(),
                    |error| routines::clean_reason(&error),
                ),
            ),
            _ => (RunStatus::Cancelled, String::new()),
        };
        // A row has no message id: the entry names the conversation only.
        self.close_routine_run(run, status, reason, None, true);
    }

    /// What a run of `routine` is told about it: its schedule as text, the
    /// results of the runs before it (newest first, from the routine's
    /// history and the transcripts of those runs) and the content of its
    /// `MEMORY.md`, which is made with the line `# <name>` when it is
    /// missing (docs/CEF_R10_ROUTINES.md, 2). Nothing here fails the run: a
    /// result that cannot be read is told as such, and a memory that cannot
    /// be read or made is absent from the prompt.
    fn rt_routine_context(
        &self,
        runtime: &agent_rt::Runtime,
        routine: &Routine,
        current: Option<&str>,
        zone: &dyn TimeZone,
    ) -> agent_rt::prompt::RoutineContext {
        use agent_rt::prompt::{self, EarlierRun, RoutineContext};
        let earlier = routine
            .history
            .iter()
            .rev()
            .filter(|run| {
                (current.is_none() || run.conversation_id.as_deref() != current)
                    && matches!(
                        run.status,
                        RunStatus::Completed
                            | RunStatus::Failed
                            | RunStatus::Cancelled
                            | RunStatus::Waiting
                    )
            })
            .take(prompt::ROUTINE_EARLIER_RUNS)
            .map(|run| match run.status {
                RunStatus::Failed => EarlierRun::Failed,
                RunStatus::Cancelled => EarlierRun::Cancelled,
                RunStatus::Waiting => EarlierRun::Waiting,
                _ => {
                    let conversation = run.conversation_id.as_deref().and_then(|id| {
                        self.workspace
                            .conversations
                            .iter()
                            .find(|conversation| conversation.id == id)
                    });
                    match conversation.map(|conversation| {
                        runtime.last_answer(&conversation.id, conversation.session_dir.as_deref())
                    }) {
                        Some(Ok(Some(text))) => EarlierRun::Completed(text),
                        Some(Ok(None)) => EarlierRun::CompletedEmpty,
                        _ => EarlierRun::Unavailable,
                    }
                }
            })
            .collect();
        let memory = prompt::routine_memory_dir(runtime.account_root(), &routine.id)
            .and_then(|dir| routine_memory(&dir, &routine.name));
        RoutineContext {
            id: routine.id.clone(),
            name: routine.name.clone(),
            has_home: self.rt_homes_enabled() && routine.home.is_some(),
            schedule: format!(
                "{} ({})\n{}",
                routine.schedule.describe(zone),
                zone.name(),
                routine.rule_text(zone),
            ),
            earlier,
            memory,
        }
    }

    /// A run resumes with the session's saved permission mode and rules.
    pub(super) fn rt_run_settings(
        &self,
        runtime: &agent_rt::Runtime,
        conversation: &Conversation,
        record: &agent_rt::session::SessionRecord,
    ) -> SessionSettings {
        let mut settings = rt_settings(
            &self.workspace,
            conversation,
            &self.memory,
            &self.project_files,
            self.rt_model_info(&conversation.model),
        );
        if let Some(id) = &record.routine_id {
            settings.can_ask = record.permission_mode != PermissionMode::ReadOnly;
            settings.routine = Some(self.routines.get(id).map_or_else(
                || {
                    agent_rt::prompt::RoutineContext {
                        id: id.clone(),
                        name: conversation.title.clone(),
                        memory: agent_rt::prompt::routine_memory_dir(runtime.account_root(), id)
                            .and_then(|dir| routine_memory(&dir, &conversation.title)),
                        ..Default::default()
                    }
                },
                |routine| {
                    let zone = self.routine_zone();
                    self.rt_routine_context(
                        runtime,
                        routine,
                        Some(&conversation.id),
                        zone.effective.as_ref(),
                    )
                },
            ));
        }
        settings
    }

    pub(super) fn rt_ensure_routine_home(
        &mut self,
        routine: &Routine,
        zone: &dyn TimeZone,
    ) -> Result<String, String> {
        if let Some(home) =
            self.workspace.conversations.iter().find(|home| {
                home.is_v1() && home.routine_home.as_deref() == Some(routine.id.as_str())
            })
        {
            // The workspace may have been saved just before an earlier
            // shutdown interrupted the write of the routine.
            let home = home.id.clone();
            self.routines.set_home(&routine.id, home.clone(), zone)?;
            return Ok(home);
        }
        let previous = self.workspace.clone();
        let mut workspace = previous.clone();
        // A routine's own conversations use the space reserved for them.
        let home = workspace.create_run_conversation(&routine.provider, &routine.model)?;
        self.rt_create_session(
            &mut workspace,
            &home,
            None,
            provider_from_key(&routine.provider),
            &routine.model,
            RtStart::default(),
        )?;
        workspace.active_id.clone_from(&previous.active_id);
        let folder = workspace.conversation(&home)?.session_dir.clone();
        let saved = (|| {
            workspace.rename_conversation(&home, &routine.name)?;
            if let Some(home) = workspace
                .conversations
                .iter_mut()
                .find(|item| item.id == home)
            {
                home.routine_home = Some(routine.id.clone());
            }
            self.commit_workspace(workspace)
        })();
        if let Err(error) = saved {
            if let Some(rt) = &self.rt {
                let _ = rt.runtime.delete_session(&home, folder.as_deref());
            }
            return Err(error);
        }
        if let Err(error) = self.routines.set_home(&routine.id, home.clone(), zone) {
            self.commit_workspace(previous)?;
            if let Some(rt) = &self.rt {
                let _ = rt.runtime.delete_session(&home, folder.as_deref());
            }
            return Err(error);
        }
        self.refresh_routines_view(self.routine_zone());
        Ok(home)
    }

    pub(super) fn rt_cancel_routine(&mut self, routine: &Routine) {
        let active: Vec<String> = self
            .routine_run
            .iter()
            .chain(&self.resumed_routine_runs)
            .filter(|run| run.id == routine.id)
            .filter_map(|run| run.conversation_id.clone())
            .collect();
        for id in &active {
            let _ = self.rt_stop_session(id, agent_rt::Command::Abort);
        }
        for entry in routine
            .history
            .iter()
            .filter(|entry| entry.status == RunStatus::Waiting)
        {
            let Some(id) = entry
                .conversation_id
                .as_deref()
                .filter(|id| !active.iter().any(|active| active == *id))
            else {
                continue;
            };
            if self.routines.get(&routine.id).is_some() {
                let _ = self.rt_stop_session(id, agent_rt::Command::Abort);
                continue;
            }
            let stopped = self.rt_session(id).and_then(|runtime| {
                runtime
                    .command(id, agent_rt::Command::Abort)
                    .map_err(rt_error)
            });
            let run = RoutineRun {
                id: routine.id.clone(),
                name: routine.name.clone(),
                notifications: routine.notifications,
                home: routine.home.clone(),
                started_at_ms: entry.started_at_ms,
                conversation_id: Some(id.to_owned()),
                error: String::new(),
            };
            if stopped == Ok(agent_rt::Accepted::Stopping) {
                // Its thread still has an AgentEnd to report.
                self.retiring_routine_runs.insert(id.into(), run);
            } else {
                self.rt_routine_ended(run, SessionStatus::Aborted, None);
            }
        }
    }

    pub(super) fn rt_clear_routine_notifications(&self, routine: &Routine) -> Result<(), String> {
        let Some(home) = routine
            .home
            .as_deref()
            .and_then(|id| self.workspace.conversation(id).ok())
        else {
            return Ok(());
        };
        let runtime = &self.rt.as_ref().ok_or(RT_UNAVAILABLE)?.runtime;
        match runtime.open_session(&home.id, home.session_dir.as_deref()) {
            Ok(_) => runtime
                .remove_routine_notifications(&home.id, &routine.id)
                .map_err(rt_error),
            Err(RuntimeError::NotFound) => Ok(()),
            Err(error) => Err(rt_error(error)),
        }
    }

    pub(super) fn rt_notify_parent(&mut self, id: &str, text: String) -> Result<bool, String> {
        let routine_id = self
            .routine_run
            .iter()
            .chain(&self.resumed_routine_runs)
            .find(|run| run.conversation_id.as_deref() == Some(id))
            .map(|run| run.id.clone())
            .or_else(|| self.rt_waiting_routine(id).map(|run| run.id));
        let Some(routine_id) = routine_id else {
            return Ok(false);
        };
        let sent = self.rt_deliver_routine_result(&routine_id, id, text)?;
        if sent {
            self.routine_notifications_sent.insert(id.into());
        }
        Ok(sent)
    }

    fn rt_deliver_routine_result(
        &mut self,
        routine_id: &str,
        run: &str,
        text: String,
    ) -> Result<bool, String> {
        use agent_rt::transcript::RoutineNotification;
        const FAILED: &str = "The home conversation could not receive the result.";
        let Some(routine) = self
            .routines
            .get(routine_id)
            .filter(|r| !self.closing && !r.paused)
        else {
            return Ok(false);
        };
        let Some(home) = routine
            .home
            .as_deref()
            .and_then(|id| self.workspace.conversation(id).ok())
            .filter(|home| home.is_v1() && !home.archived && home.id != run)
            .cloned()
        else {
            return Ok(false);
        };
        let mark = RoutineNotification {
            routine_id: routine_id.to_owned(),
            name: routine.name.clone(),
            run_conversation_id: run.to_owned(),
        };
        self.rt_open_home_session(&home)
            .map_err(|_| FAILED.to_owned())?;
        let runtime = &self.rt.as_ref().ok_or(FAILED)?.runtime;
        self.rt_configure_home(runtime, &home)
            .map_err(|_| FAILED.to_owned())?;
        runtime
            .queue_routine_notification(&home.id, mark, text)
            .map_err(|error| match error {
                RuntimeError::QueueFull => "The home conversation's queue is full.".to_owned(),
                _ => FAILED.to_owned(),
            })?;
        Ok(true)
    }

    fn rt_configure_home(
        &self,
        runtime: &agent_rt::Runtime,
        home: &Conversation,
    ) -> Result<(), RuntimeError> {
        runtime.configure(
            &home.id,
            ModelRef {
                provider: home.provider.clone(),
                id: home.model.clone(),
            },
            rt_settings(
                &self.workspace,
                home,
                &self.memory,
                &self.project_files,
                self.rt_model_info(&home.model),
            ),
        )
    }

    fn rt_open_home_session(&mut self, home: &Conversation) -> Result<(), String> {
        let runtime = &self.rt.as_ref().ok_or(RT_UNAVAILABLE)?.runtime;
        match runtime.open_session(&home.id, home.session_dir.as_deref()) {
            Ok(_) => return Ok(()),
            Err(RuntimeError::NotFound) => {}
            Err(error) => return Err(rt_error(error)),
        }
        let info = runtime
            .create_session(NewSession {
                id: home.id.clone(),
                project_id: home.project_id.clone(),
                model: ModelRef {
                    provider: home.provider.clone(),
                    id: home.model.clone(),
                },
                permission_mode: None,
                final_confirm: false,
                routine_id: None,
                permission: agent_rt::permission::PermissionConfig::default(),
            })
            .map_err(rt_error)?;
        let saved = self.change_workspace(|workspace| workspace.mark_v1(&home.id, &info.folder));
        if saved.is_err() {
            if let Some(rt) = &self.rt {
                let _ = rt.runtime.delete_session(&home.id, Some(&info.folder));
            }
        }
        saved
    }

    fn rt_finish_routine_result(&mut self, run: &RoutineRun, status: SessionStatus) {
        let Some(id) = run.conversation_id.as_deref() else {
            return;
        };
        if self.routine_notifications_sent.contains(id) {
            return;
        }
        let Some((notified, text)) = self
            .rt_session(id)
            .ok()
            .and_then(|runtime| runtime.routine_result(id).ok())
        else {
            return;
        };
        let already_in_home = run
            .home
            .as_deref()
            .or_else(|| {
                self.routines
                    .get(&run.id)
                    .and_then(|routine| routine.home.as_deref())
            })
            .is_some_and(|home| {
                self.rt_session(home).is_ok_and(|runtime| {
                    runtime.has_routine_notification(home, id).unwrap_or(false)
                })
            });
        let delivered = notified
            || already_in_home
            || (status == SessionStatus::Idle
                && text.is_some_and(|text| {
                    self.rt_deliver_routine_result(&run.id, id, text)
                        .unwrap_or(false)
                }));
        if delivered {
            self.routine_notifications_sent.insert(id.into());
        }
    }

    pub(super) fn rt_start_home_queues(&self) {
        for home in self
            .routines
            .items()
            .iter()
            .filter(|routine| !routine.paused)
            .filter_map(|routine| routine.home.as_deref())
        {
            self.rt_start_home_queue(home);
        }
    }

    pub(super) fn rt_start_home_queue(&self, id: &str) {
        let Some(rt) = self.rt.as_ref().filter(|rt| rt.enabled && !self.closing) else {
            return;
        };
        let Ok(home) = self.workspace.conversation(id) else {
            return;
        };
        if home.archived
            || !home.is_v1()
            || !self
                .routines
                .items()
                .iter()
                .any(|routine| !routine.paused && routine.home.as_deref() == Some(id))
            || !rt
                .runtime
                .session_overview(id)
                .is_some_and(|session| session.status == SessionStatus::Idle && session.waiting > 0)
        {
            return;
        }
        if rt
            .runtime
            .open_session(id, home.session_dir.as_deref())
            .is_ok()
            && self.rt_configure_home(&rt.runtime, home).is_ok()
        {
            let _ = rt.runtime.start_queued_routine_notification(id);
        }
    }

    /// A run of a routine on the new agent runtime (docs/CEF_CUTOVER.md,
    /// 2.2). Every run is a conversation of its own with a session of its
    /// own: its title and permission mode come from the routine, and its
    /// `routine_id` links it to the routine. The conversation named for its
    /// runs is not written to. Nothing the user sees elsewhere changes:
    /// not the conversation shown, and a run of the user is not held up.
    pub(super) fn rt_launch_routine(
        &mut self,
        routine: &Routine,
        zone: &dyn TimeZone,
        webhook_ceiling: bool,
    ) -> Result<(), String> {
        let provider = provider_from_key(&routine.provider);
        self.require_workspace()?;
        self.ai()?;
        if self.rt.is_none() {
            return Err(RT_UNAVAILABLE.into());
        }
        if !self.provider_connected(provider) {
            return Err(ROUTINE_NOT_CONNECTED.into());
        }
        if !self.model_cache[provider_index(provider)]
            .iter()
            .any(|model| model.id == routine.model)
        {
            return Err(ROUTINE_MODEL_GONE.into());
        }
        let mut routine = routine.clone();
        if routine.home.is_none() {
            routine.home = Some(self.rt_ensure_routine_home(&routine, zone)?);
            if let Some(run) = &mut self.routine_run {
                run.home.clone_from(&routine.home);
            }
        }
        let prompt = routine.prompt.trim().to_owned();
        let notes = Vec::new();
        // What the run is told about its routine, and the memory file it
        // starts with (docs/CEF_R10_ROUTINES.md, 2).
        let Some(rt) = &self.rt else {
            return Err(RT_UNAVAILABLE.into());
        };
        let runtime = &rt.runtime;
        let routine_context = self.rt_routine_context(runtime, &routine, None, zone);
        let can_ask = !webhook_ceiling && routine.permission_mode != PermissionMode::ReadOnly;
        let effective_mode = if webhook_ceiling {
            PermissionMode::ReadOnly
        } else {
            routine.permission_mode
        };
        let mut workspace = self.workspace.clone();
        let shown = workspace.active_id.clone();
        let id = self.rt_create(
            &mut workspace,
            None,
            provider,
            &routine.model,
            RtStart {
                permission_mode: Some(effective_mode),
                final_confirm: can_ask,
                routine_id: Some(routine.id.clone()),
                parent: None,
                permission: routine_permission(&routine, webhook_ceiling),
            },
        )?;
        // A new conversation that does not become the one shown.
        workspace.active_id = shown;
        let started = (|| {
            workspace.rename_conversation(&id, &routine.name)?;
            let index = workspace
                .conversations
                .iter()
                .position(|conversation| conversation.id == id)
                .ok_or("대화를 찾을 수 없습니다.")?;
            if let Some(run) = &self.routine_run {
                // The conversation preserves the run's start before it has a history entry.
                workspace.conversations[index].created_at = run.started_at_ms;
            }
            // Stamped once, only for display: the run itself stays in no
            // project and is told nothing of it.
            workspace.conversations[index].routine_project_id = routine
                .project_id
                .clone()
                .filter(|project| self.active_project(&workspace, project));
            let conversation = &workspace.conversations[index];
            runtime
                .configure(
                    &id,
                    ModelRef {
                        provider: provider_key(provider).into(),
                        id: routine.model.clone(),
                    },
                    SessionSettings {
                        can_ask,
                        routine: Some(routine_context),
                        ..rt_settings(
                            &workspace,
                            conversation,
                            &self.memory,
                            &self.project_files,
                            self.rt_model_info(&conversation.model),
                        )
                    },
                )
                .map_err(rt_error)?;
            let message = agent_rt::MessageInput {
                text: prompt,
                attachments: Vec::new(),
                notes,
            };
            runtime
                .command(&id, agent_rt::Command::Prompt { message })
                .map_err(rt_error)?;
            Ok::<_, String>(())
        })();
        if let Err(error) = started {
            let _ = runtime.delete_session(&id, None);
            return Err(error);
        }
        if let Err(error) = self.commit_workspace(workspace) {
            if let Some(rt) = &self.rt {
                let _ = rt.runtime.delete_session(&id, None);
            }
            return Err(error);
        }
        if let Some(run) = self.routine_run.as_mut() {
            run.conversation_id = Some(id);
        }
        // The run has started, whatever becomes of the conversations of
        // the runs before it.
        self.prune_routine_runs(&routine.id);
        Ok(())
    }
}
