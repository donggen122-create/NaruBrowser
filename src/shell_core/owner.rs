//! The shell owner thread, timers, state publication, and shutdown.

use super::*;

struct Waiter {
    id: u64,
    since: u64,
    deadline: Instant,
    reply: WaitReply,
}

/// Serializes the state after each batch and answers the waiters.
struct Publisher {
    revision: u64,
    ai_json: String,
    snapshot: StateSnapshot,
    waiters: Vec<Waiter>,
}

impl Publisher {
    pub(super) fn new() -> Self {
        Self {
            revision: 0,
            ai_json: String::new(),
            snapshot: StateSnapshot {
                revision: 0,
                json: Arc::from(""),
            },
            waiters: Vec::new(),
        }
    }

    /// Raises the revision only when the serialized state differs.
    fn publish(&mut self, state: &AiState) {
        let ai_json = serde_json::to_string(state).expect("the AI state is JSON serializable");
        if self.revision != 0 && ai_json == self.ai_json {
            return;
        }
        self.revision += 1;
        self.snapshot = StateSnapshot {
            revision: self.revision,
            json: Arc::from(format!(
                r#"{{"ok":true,"revision":{},"ai":{}}}"#,
                self.revision, ai_json
            )),
        };
        self.ai_json = ai_json;
    }

    /// A waiter is due when the state moved past what it has, when it holds a
    /// revision this core never issued (a page from before a restart), or when
    /// its time is up.
    fn answer_waiters(&mut self, now: Instant, all: bool) {
        let revision = self.revision;
        let (due, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waiters)
            .into_iter()
            .partition(|waiter| all || waiter.since != revision || waiter.deadline <= now);
        self.waiters = waiting;
        for waiter in due {
            (waiter.reply)(self.snapshot.clone());
        }
    }

    pub(super) fn next_deadline(&self) -> Option<Instant> {
        self.waiters.iter().map(|waiter| waiter.deadline).min()
    }
}

/// How long the owner thread may sleep: until the next waiter times out or
/// the next core timer is due.
fn wait_time(core: &Core, publisher: &Publisher) -> Option<Duration> {
    let waiter = publisher
        .next_deadline()
        .into_iter()
        .chain(
            core.session_message_preparations
                .iter()
                .map(|(_, prep)| prep.deadline),
        )
        .min()
        .map(|deadline| deadline.saturating_duration_since(Instant::now()));
    let timer = core
        .next_deadline()
        .map(|deadline| deadline.saturating_duration_since(core.now()));
    match (waiter, timer) {
        (Some(waiter), Some(timer)) => Some(waiter.min(timer)),
        (waiter, timer) => waiter.or(timer),
    }
}

pub(super) fn run(mut core: Core, receiver: Receiver<Message>) {
    let mut publisher = Publisher::new();
    core.migrate_at_start();
    core.sync_state();
    publisher.publish(&core.state);
    loop {
        let first = match wait_time(&core, &publisher) {
            Some(timeout) => match receiver.recv_timeout(timeout) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => Some(Message::Shutdown),
            },
            None => Some(receiver.recv().unwrap_or(Message::Shutdown)),
        };
        let mut shutdown = false;
        let mut next = first;
        let mut handled = 0;
        // Waiters alone cannot change the state: it is serialized again only
        // after a command, an event or a timer.
        let mut touched = false;
        while let Some(message) = next.take() {
            match message {
                Message::Command { command, reply } => {
                    touched = true;
                    core.command_with_reply(command, reply);
                }
                Message::AttachFile {
                    name,
                    content_type,
                    pasted,
                    provenance,
                    bytes,
                    conversion,
                    reply,
                } => {
                    touched = true;
                    let staging = core.sends_to_rt();
                    match core.attach_file(&name, &content_type, pasted, provenance, bytes, conversion) {
                        Ok(Some(attachment)) => {
                            let fields = serde_json::json!({ "attachment": attachment });
                            core.finish_command(Some(with_fields(reply, fields)), Ok(()));
                        }
                        Ok(None) => core.finish_command(Some(reply), Ok(())),
                        // Why a file of the new runtime was not taken is
                        // shown where its chip would be: the answer says it
                        // and `ai.error` stays as it is.
                        Err(error) if staging => core.finished.push((reply, Err(error))),
                        Err(error) => core.finish_command(Some(reply), Err(error)),
                    }
                }
                Message::AddSessionArtifactBytes {
                    conversation_id,
                    path,
                    name,
                    bytes,
                    answer,
                } => {
                    let _ = answer.send(core.rt_artifact_add_bytes(
                        &conversation_id,
                        &path,
                        &name,
                        &bytes,
                    ));
                }
                Message::ContextAnswer { reply, fields } => {
                    core.finish_command(Some(with_fields(reply, fields)), Ok(()));
                }
                Message::PrepareSessionMessage {
                    conversation_id,
                    preparation,
                } => core.prepare_session_message(&conversation_id, preparation),
                #[cfg(windows)]
                Message::PrepareDevExec {
                    session_id,
                    provider,
                    preparation,
                } => core.prepare_dev_exec(session_id.as_deref(), provider.as_deref(), preparation),
                #[cfg(windows)]
                Message::DevExec {
                    command,
                    request_id,
                    answer,
                } => {
                    touched = true;
                    let _ = answer.send(core.handle_dev_exec(command, &request_id));
                }
                Message::IsShown {
                    conversation,
                    answer,
                } => {
                    let shown = core.workspace.active_id.as_deref() == Some(conversation.as_str())
                        && core
                            .workspace
                            .conversation(&conversation)
                            .is_ok_and(|found| found.is_v1());
                    let _ = answer.send(shown);
                }
                Message::ResolveTranslationProvider { answer } => {
                    let _ = answer.send(core.resolve_translation_provider());
                }
                Message::FolderPicked(picked) => core.folder_picked(picked),
                Message::AppPicked(result) => {
                    if let Some((reply, _)) = core.app_pick.take() {
                        core.finished.push((reply, result.map_err(str::to_owned)));
                    }
                }
                Message::MigrationProgress => {
                    touched = true;
                    core.migration_progress();
                }
                Message::MigrationPrepared => {
                    touched = true;
                    core.migration_prepared();
                }
                Message::Ai(event) => {
                    touched = true;
                    core.ai_event(event);
                }
                Message::Mcp(event) => {
                    touched = true;
                    core.mcp_event(event);
                }
                Message::RuntimeChanged => {
                    touched = true;
                    core.rt_changed();
                }
                Message::RuntimeSuspended {
                    session_id,
                    run_id,
                    suspension_id,
                } => {
                    touched = true;
                    if core
                        .workspace
                        .conversation(&session_id)
                        .is_ok_and(|c| c.side_chat_parent_id.is_some())
                    {
                        core.bump_side_chat();
                    }
                    core.rt_subagent_suspended(&session_id, &run_id, &suspension_id);
                    core.rt_routine_suspended(&session_id);
                }
                Message::EpisodeTurnStarted(id, run) => core.episode_started(id, run),
                Message::RecallReady => touched = true,
                Message::DreamFinished(done) => {
                    core.finish_dream(done);
                    touched = true;
                }
                Message::EpisodeExtracted(done) => {
                    core.episode_extracted(done);
                    touched = true;
                }
                Message::RuntimeSubagentActivity(id) => {
                    touched = core.workspace.active_id.as_deref().is_some_and(|shown| {
                        id == shown
                            || core
                                .workspace
                                .conversation(&id)
                                .ok()
                                .and_then(|child| child.subagent.as_ref())
                                .is_some_and(|mark| mark.parent_id == shown)
                    });
                }
                Message::History(message) => {
                    touched = true;
                    core.history.handle(message);
                }
                Message::Notice(message) => {
                    touched = true;
                    let enabled = core
                        .rt
                        .as_ref()
                        .is_some_and(|rt| rt.runtime.agent_settings().notify_task_completions);
                    core.notices.handle(message, enabled);
                }
                Message::RoutineUpdate {
                    conversation,
                    action,
                    change,
                    cancel,
                    answer,
                } => {
                    let result = if cancel.is_cancelled() {
                        Err(agent_rt::tools::OPERATION_ABORTED.into())
                    } else {
                        core.rt_update_routine(&conversation, action, change)
                    };
                    touched |= matches!(action, RoutineAction::Apply);
                    let _ = answer.send(result);
                }
                Message::RoutineNotification {
                    run,
                    text,
                    cancel,
                    answer,
                } => {
                    touched = true;
                    let result = if cancel.is_cancelled() {
                        Ok(false)
                    } else {
                        core.rt_notify_parent(&run, text)
                    };
                    let _ = answer.send(result);
                }
                Message::RuntimeEnded {
                    session_id,
                    run_id,
                    status,
                } => {
                    touched = true;
                    core.rt_ended(&session_id, &run_id, status);
                }
                Message::Subagent {
                    parent,
                    call_id,
                    action,
                    cancel,
                    answer,
                } => {
                    touched = true;
                    core.rt_subagent_request(&parent, &call_id, action, &cancel, answer);
                }
                Message::SubagentAbandoned(parent) => {
                    touched = true;
                    core.rt_stop_subagents(&parent, &agent_rt::Command::Interrupt);
                }
                Message::Wait {
                    id,
                    since,
                    deadline,
                    reply,
                } => publisher.waiters.push(Waiter {
                    id,
                    since,
                    deadline,
                    reply,
                }),
                Message::CancelWait(id) => publisher.waiters.retain(|waiter| waiter.id != id),
                Message::Shutdown => {
                    shutdown = true;
                    break;
                }
            }
            handled += 1;
            if handled < MAX_BATCH {
                next = receiver.try_recv().ok();
            }
        }
        let now = Instant::now();
        core.session_message_preparations
            .retain(|(_, preparation)| {
                if preparation.deadline > now {
                    return true;
                }
                let _ = preparation
                    .answer
                    .send(Err(RT_ACCOUNT_CHECK_TIMEOUT.into()));
                false
            });
        touched |= core.tick();
        if shutdown {
            close(&mut core);
        }
        if touched || shutdown {
            core.sync_state();
            publisher.publish(&core.state);
        }
        let revision = publisher.revision;
        for (reply, result) in core.take_finished() {
            reply(
                result
                    .map(|()| CommandDone {
                        revision,
                        queued: None,
                        fields: None,
                    })
                    .map_err(|message| CommandError::Rejected { message, revision }),
            );
        }
        publisher.answer_waiters(Instant::now(), shutdown);
        if shutdown {
            return;
        }
    }
}

/// Shutdown: an agent run is cancelled and the workspace is saved.
fn close(core: &mut Core) {
    core.begin_shutdown();
    core.shutdown();
}

impl Core {
    pub(super) fn new(
        data_dir: &Path,
        ai: Result<AiManager, String>,
        open_target: OpenTarget,
        clock: Clock,
        mcp: mcp_client::Config,
        time: RoutineTime,
    ) -> Self {
        let (ai, error) = match ai {
            Ok(manager) => (Some(manager), String::new()),
            Err(error) => (None, error),
        };
        let (workspace, workspace_ui) = match ai_workspace::load(data_dir) {
            Ok(workspace) => (
                workspace,
                WorkspaceUi {
                    ready: true,
                    ..Default::default()
                },
            ),
            Err(error) => (
                Workspace::default(),
                WorkspaceUi {
                    error,
                    ..Default::default()
                },
            ),
        };
        let mut core = Self {
            state: AiState {
                provider: Provider::OpenAiCodex,
                model: String::new(),
                providers: PROVIDERS
                    .into_iter()
                    .map(|provider| ProviderStatus {
                        provider,
                        available: false,
                        connected: false,
                        verified: false,
                        account: None,
                        detail: "연결 상태 확인 전입니다.".into(),
                        custom_models: Vec::new(),
                        models: Vec::new(),
                        testing: false,
                    })
                    .collect(),
                models: Vec::new(),
                login_url: None,
                login_busy: false,
                running: false,
                messages: Vec::new(),
                context: Attachments::default(),
                context_total_chars: 0,
                tab_choices: Vec::new(),
                error,
                workspace: workspace_ui,
                agent: AgentUi::default(),
                permissions: PermissionsUi::default(),
                tasks: TasksUi::default(),
                memory: MemoryUi::default(),
                episodes: serde_json::Value::Null,
                dream: serde_json::Value::Null,
                recall: serde_json::Value::Null,
                routines: RoutinesUi::default(),
                queue: QueueUi::default(),
                skills: SkillsUi::default(),
                mcp: McpUi::default(),
                session: None,
                side_chat_revision: 0,
                agent_settings: None,
                migration: None,
                history_request: None,
                notice_request: None,
            },
            ai,
            model_cache: std::array::from_fn(|_| Vec::new()),
            next_request: 0,
            active_request: None,
            output_chars: 0,
            pending_login: None,
            login_cancelled: false,
            workspace,
            project_archive: ai_workspace::ProjectArchive::load(data_dir),
            project_appearance: ai_workspace::ProjectAppearance::load(data_dir),
            project_folders: crate::project_folders::ProjectFolders::load(data_dir),
            project_files: ai_workspace::ProjectFiles::load(data_dir),
            data_dir: data_dir.to_owned(),
            workspace_dirty: false,
            open_target,
            clock,
            permissions: SitePermissions::load(data_dir),
            // The one read of the journal folder at start.
            tasks: Tasks::load(data_dir),
            memory: Memory::load(data_dir, unix_millis()),
            episodes: crate::episodic_memory::Episodes::load(data_dir, unix_millis()),
            episode_capture: episodes::Capture::default(),
            dreams: crate::memory_consolidation::Dreams::load(data_dir),
            dream_worker: dreams::Worker::default(),
            recall: crate::semantic_recall::Recall::load(data_dir),
            routines: Routines::empty(data_dir),
            queue: SendQueue::load(data_dir),
            skills: Skills::load(data_dir),
            // Nothing is run or asked here: a server is only talked to by
            // a command. The owner loop gives it its channel.
            mcp: Mcp::load(data_dir, mcp),
            mcp_replies: HashMap::new(),
            history: HistoryQueue::default(),
            notices: NoticeQueue::default(),
            completion_sound: completion_sound::Sound::load(data_dir),
            time,
            routine_run: None,
            resumed_routine_runs: VecDeque::new(),
            retiring_routine_runs: HashMap::new(),
            routine_notifications_sent: HashSet::new(),
            pending_webhook_payloads: HashMap::new(),
            routine_wait: None,
            routine_checked_ms: 0,
            status_known: [false; Provider::COUNT],
            session_message_preparations: Vec::new(),
            closing: false,
            reply: None,
            finished: Vec::new(),
            rt: None,
            staged: HashMap::new(),
            picked_folders: HashMap::new(),
            project_folder_picks: HashMap::new(),
            pick_reply: None,
            app_pick: None,
            rt_finished: None,
            subagent_waiters: HashMap::new(),
            subagent_groups: Vec::new(),
            subagent_wakes: HashSet::new(),
            search_texts: HashMap::new(),
            migration: None,
            // One small file, when it is there: nothing is moved at the
            // start (docs/CEF_CUTOVER.md, 5.1, T8 does that).
            migration_report: ai_migrate::read_state(&ai_migrate::account_root(data_dir))
                .ok()
                .flatten(),
            migration_backup: None,
            unmoved: HashSet::new(),
            routine_clock_guard: None,
            turn_spawn_counters: HashMap::new(),
            #[cfg(windows)]
            dev_execs: HashMap::new(),
        };
        core.refresh_migration_backup();
        // An upload that was not sent before the application closed has
        // nobody who could send it now.
        empty_staging(data_dir);
        core.restore_conversation();
        core.prune_queue();
        core.refresh_episode_view();
        core.refresh_workspace_view();
        core.state.skills = core.skills.view();
        core.refresh_mcp_view();
        core
    }

    pub(super) fn now(&self) -> Instant {
        (self.clock)()
    }

    /// The next moment (on the core clock) [`Self::tick`] has work to do.
    pub(super) fn next_deadline(&self) -> Option<Instant> {
        [
            self.routine_deadline(),
            self.dream_deadline().and_then(|ms| {
                self.now()
                    .checked_add(Duration::from_millis(ms.saturating_sub(unix_millis())))
            }),
            self.episodes.next_expiry().and_then(|ms| {
                self.now()
                    .checked_add(Duration::from_millis(ms.saturating_sub(unix_millis())))
            }),
            // A waiting message is sent as soon as nothing else runs.
            (self.queue.waiting() && !self.engaged()).then(|| self.now()),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Runs the timers that are due. Returns whether the state may have changed.
    pub(super) fn tick(&mut self) -> bool {
        let mut changed = false;
        // The queue goes before the routines.
        if self.episodes.expire_if_due(unix_millis()) {
            self.refresh_episode_view();
            changed = true;
        }
        changed |= self.dream_tick(unix_millis());
        changed |= self.queue_tick();
        changed |= self.routine_tick();
        changed
    }

    /// Copies what lives outside `state` into it before publication.
    pub(super) fn sync_state(&mut self) {
        self.sync_dream_availability();
        self.state.recall = self.recall.view();
        self.state.history_request = self.history.view();
        self.state.notice_request = self.notices.view();
        self.state.context_total_chars = self.state.context.total_chars();
        self.state.agent = AgentUi::default();
        self.state.permissions = self.permissions.view();
        // Only the session of the conversation shown, and only when that
        // conversation runs on the new agent runtime. It is read before
        // the sessions are looked through for one that waits: a question
        // the state shows is then one the state asks attention for.
        self.state.session = self
            .workspace
            .active()
            .filter(|c| c.is_v1())
            .and_then(|c| self.rt_conversation_summary(c).ok());
        // A session of the new agent runtime that waits for an answer asks
        // for attention the same way, whichever conversation is shown: the
        // one that waits longest, with a line that says what it waits for
        // (docs/CEF_CUTOVER.md, 2.2). While new conversations run on the
        // new runtime the task list is the list of their sessions.
        let (waiting, sessions) = self.rt_tasks();
        self.state.tasks.sessions = sessions;
        let (conversation_id, kind, text, session) = match waiting {
            Some(waiting) => (
                Some(waiting.conversation_id.clone()),
                Some(waiting.kind),
                Some(waiting.text),
                Some(SessionAttention {
                    conversation_id: waiting.conversation_id,
                    suspension_id: waiting.suspension_id,
                    kind: waiting.kind,
                }),
            ),
            None => (None, None, None, None),
        };
        self.state.tasks.attention = Attention {
            approval: session.is_some(),
            run_id: None,
            conversation_id,
            kind,
            text,
            session,
        };
        // A routine's run is shown where it happens: `ai.running` only
        // while its conversation is the one shown.
        let shown = self.workspace.active_id.as_deref();
        if let Some(request) = &self.active_request {
            if request.background {
                self.state.running = shown == Some(request.conversation_id.as_str());
            }
        }
        self.state.routines.running = self.routine_run.as_ref().map(|run| RunningRoutine {
            routine_id: run.id.clone(),
            name: run.name.clone(),
            started_at_ms: run.started_at_ms,
            conversation_id: run.conversation_id.clone(),
        });
        self.state.agent_settings = self.rt.as_ref().filter(|rt| rt.enabled).map(|rt| {
            let settings = rt.runtime.agent_settings();
            AgentSettingsUi {
                default_permission_mode: settings.default_permission_mode,
                follow_up_behavior: settings.follow_up_behavior,
                default_thinking_level: settings.default_thinking_level,
                default_fast_mode: settings.default_fast_mode,
                resume_after_restart: settings.resume_after_restart,
                notify_needs_attention: settings.notify_needs_attention,
                notify_task_completions: settings.notify_task_completions,
                notify_routine_completions: settings.notify_routine_completions,
                completion_sound: settings.completion_sound,
                completion_sound_file: self
                    .completion_sound
                    .as_ref()
                    .map(|sound| sound.name().to_owned()),
                attach: AttachUi::current(),
            }
        });
        self.state.migration = self.migration_view();
        for status in &mut self.state.providers {
            if status.connected {
                let cached = &self.model_cache[provider_index(status.provider)];
                if status.models != *cached {
                    status.models = cached.clone();
                }
            } else {
                status.models.clear();
                status.verified = false;
            }
        }
    }

    /// First half of shutdown: commands still waiting are refused.
    pub(super) fn begin_shutdown(&mut self) {
        self.closing = true;
        self.cancel_dream(false);
        self.episode_capture.cancel(None);
        for (_, preparation) in self.session_message_preparations.drain(..) {
            let _ = preparation.answer.send(Err(SHUTTING_DOWN.into()));
        }
        // The folder window may still be open: its command is answered
        // here, and what the window reports later finds nobody waiting.
        if let Some(reply) = self.pick_reply.take() {
            self.finish_command(Some(reply), Err(SHUTTING_DOWN.into()));
        }
        if let Some((reply, stop)) = self.app_pick.take() {
            stop.store(true, Ordering::Release);
            self.finished.push((reply, Err(SHUTTING_DOWN.into())));
        }
        // A move of the conversations ends before its next conversation;
        // what it has checked by then is committed when the core shuts
        // down.
        if let Some(run) = &self.migration {
            run.stop.store(true, Ordering::Release);
        }
        // The MCP servers that are running are told to end now; the
        // commands that waited for them are refused.
        self.mcp.begin_shutdown();
        for (_, reply) in std::mem::take(&mut self.mcp_replies) {
            self.finish_command(Some(reply), Err(SHUTTING_DOWN.into()));
        }
        self.refresh_mcp_view();
    }

    /// Cancels the running request, saves the workspace and joins the AI workers.
    pub(super) fn shutdown(&mut self) {
        if self.active_request.is_some() {
            let _ = self.ai().and_then(AiManager::cancel);
            let _ = self.finish_response("cancelled");
        }
        // Waits for the worker of a move, which was told to stop, and
        // saves what it got to: the workspace is saved by nobody else.
        if let Some(run) = &self.migration {
            run.stop.store(true, Ordering::Release);
        }
        self.migration_prepared();
        let _ = self.flush_workspace();
        self.rt_shutdown_routines();
        // The runs have ended (the runtime joins them when it is dropped):
        // the connections of the conversations close. `Mcp::shutdown` below
        // ends what is left, so a connection closes by either of the two.
        let mcp_host = self.rt.as_ref().map(|rt| Arc::clone(&rt.mcp));
        self.rt.take();
        if let Some(mcp_host) = mcp_host {
            mcp_host.close_all();
        }
        // No MCP server process is left behind: bounded, see `Mcp`.
        self.mcp.shutdown();
        // Drop cancels an outstanding login and waits for every worker.
        self.ai.take();
    }
}
