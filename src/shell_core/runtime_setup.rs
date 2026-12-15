//! Builds the agent runtime and connects its providers and tools to the shell.

use super::*;

/// The scripted model selected by the debug harness or a unit test.
#[cfg(any(test, debug_assertions))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RtFixture {
    #[default]
    Off,
    Play(agent_rt::provider::fixture::Scenario),
    /// `NARU_TEST_RT_FIXTURE` names no scenario: every run fails with that.
    Invalid,
}

/// How the new agent runtime is set up for this process
/// (docs/CEF_R2_AGENT_RUNTIME.md, 0 and 9).
#[derive(Clone, Default)]
pub(super) struct RtSetup {
    /// Creates new conversations on the agent runtime when enabled.
    pub(super) enabled: bool,
    /// Debug builds, `NARU_TEST_RT_FIXTURE=<scenario>`.
    #[cfg(any(test, debug_assertions))]
    pub(super) fixture: RtFixture,
    /// Debug builds, `NARU_TEST_RT_RETRY_MS=<milliseconds>`: the wait before
    /// the first retry of a failed model call, instead of two seconds.
    #[cfg(any(test, debug_assertions))]
    pub(super) retry_base_ms: Option<u64>,
    /// The clock the scripted model waits on during a unit test.
    #[cfg(any(test, debug_assertions))]
    pub(super) fixture_clock: Option<Arc<dyn agent_rt::clock::Clock>>,
    /// Debug builds, `NARU_TEST_RT_FIXTURE_ORIGIN=<origin>`: where the test
    /// pages of the `browse` scenarios are.
    #[cfg(any(test, debug_assertions))]
    pub(super) fixture_origin: String,
    /// Debug builds, `NARU_TEST_RT_FIXTURE_DIR=<folder>`: the folder the
    /// `perm-write` scenario writes to.
    #[cfg(any(test, debug_assertions))]
    pub(super) fixture_dir: String,
    /// The test callback for the native `ai_pick_folder` dialog.
    #[cfg(any(test, debug_assertions))]
    pub(super) picker: Option<FolderPicker>,
    /// The test callback for the file explorer opened by `ai_session_reveal`.
    #[cfg(any(test, debug_assertions))]
    pub(super) opener: Option<FolderOpener>,
    /// The test callback for clipboard writes from `ai_session_copy_file`.
    #[cfg(any(test, debug_assertions))]
    pub(super) file_clipboard: Option<file_clipboard::Sink>,
    #[cfg(any(test, debug_assertions))]
    pub(super) app_picker: Option<app_picker::Picker>,
    /// Lets state publication tests control every event that can change their revision.
    #[cfg(test)]
    pub(super) skip_recall: bool,
    /// The times the `repl` tool keeps. Debug builds,
    /// `NARU_TEST_REPL_TIMEOUT_MS=<milliseconds>`: the limit of one run of
    /// the tool, instead of 120 seconds.
    pub(super) browser: agent_rt::browser::BrowserOptions,
}

impl RtSetup {
    /// Keep the background recall-ready event out of tests that assert exact revisions.
    #[cfg(test)]
    pub(super) fn for_state_test() -> Self {
        Self {
            skip_recall: true,
            ..Self::default()
        }
    }

    /// Reads the runtime switch and the fixture setup for debug builds and unit tests.
    ///
    /// The new agent runtime is the default (docs/CEF_CUTOVER.md, T7).
    /// `NARU_AGENT_LEGACY=1` is the way back while the new structure settles:
    /// with it a new conversation is one of the old structure. The earlier
    /// switch `NARU_AGENT_RT` is not read any more.
    pub(super) fn from_environment() -> Self {
        let enabled = !std::env::var("NARU_AGENT_LEGACY").is_ok_and(|value| value.trim() == "1");
        #[cfg(any(test, debug_assertions))]
        {
            use agent_rt::provider::fixture::Scenario;
            let fixture = match std::env::var_os("NARU_TEST_RT_FIXTURE") {
                None => RtFixture::Off,
                Some(name) => name
                    .to_str()
                    .and_then(Scenario::parse)
                    .map_or(RtFixture::Invalid, RtFixture::Play),
            };
            let retry_base_ms = std::env::var("NARU_TEST_RT_RETRY_MS")
                .ok()
                .and_then(|value| value.trim().parse().ok());
            let mut browser = agent_rt::browser::BrowserOptions::default();
            let run_timeout_ms = std::env::var("NARU_TEST_REPL_TIMEOUT_MS")
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .filter(|ms| (100..=600_000).contains(ms));
            if let Some(ms) = run_timeout_ms {
                browser.run_timeout = Duration::from_millis(ms);
            }
            Self {
                enabled,
                fixture,
                retry_base_ms,
                fixture_clock: None,
                fixture_origin: std::env::var("NARU_TEST_RT_FIXTURE_ORIGIN").unwrap_or_default(),
                fixture_dir: std::env::var("NARU_TEST_RT_FIXTURE_DIR").unwrap_or_default(),
                picker: None,
                opener: None,
                file_clipboard: None,
                app_picker: None,
                #[cfg(test)]
                skip_recall: false,
                browser,
            }
        }
        #[cfg(not(any(test, debug_assertions)))]
        Self {
            enabled,
            browser: agent_rt::browser::BrowserOptions::default(),
        }
    }
}

/// The profile's model connections and the optional test provider.
struct RtProviders {
    openai: Option<crate::ai::OpenAiAccess>,
    claude_root: Option<PathBuf>,
    byok_root: Option<PathBuf>,
    #[cfg(any(test, debug_assertions))]
    fixture: RtFixture,
    #[cfg(any(test, debug_assertions))]
    clock: Arc<dyn agent_rt::clock::Clock>,
    #[cfg(any(test, debug_assertions))]
    fixture_origin: String,
    #[cfg(any(test, debug_assertions))]
    fixture_dir: String,
}

impl ProviderFactory for RtProviders {
    fn provider(&self, model: &ModelRef) -> Result<Arc<dyn RtProvider>, String> {
        use agent_rt::provider::byok::{
            ByokAnthropicProvider, ByokGeminiProvider, ByokOpenAiProvider,
        };
        use agent_rt::provider::local_openai::{
            LocalOpenAiConfig, LocalOpenAiProvider, ZeroizedSecret,
        };
        use agent_rt::provider::openai::{
            ChatGptTokens, HttpTransport, OpenAiProvider, PROVIDER_ID,
        };
        use agent_rt::provider::{
            ANTHROPIC_API_ID, GEMINI_API_ID, LOCAL_OPENAI_ID, OPENAI_API_ID,
        };
        #[cfg(any(test, debug_assertions))]
        match self.fixture {
            RtFixture::Play(scenario) => {
                return Ok(Arc::new(
                    agent_rt::provider::fixture::FixtureProvider::new(
                        scenario,
                        Arc::clone(&self.clock),
                    )
                    .with_origin(&self.fixture_origin)
                    .with_dir(&self.fixture_dir),
                ))
            }
            RtFixture::Invalid => return Err(RT_FIXTURE_ERROR.into()),
            RtFixture::Off => {}
        }
        if model.provider == agent_rt::provider::CLAUDE_CLI_ID {
            let root = self.claude_root.clone().ok_or(RT_UNAVAILABLE)?;
            return Ok(Arc::new(agent_rt::provider::claude::ClaudeProvider::new(
                root,
            )));
        }
        if matches!(
            model.provider.as_str(),
            OPENAI_API_ID | ANTHROPIC_API_ID | GEMINI_API_ID | LOCAL_OPENAI_ID
        ) {
            let root = self.byok_root.as_deref().ok_or(RT_UNAVAILABLE)?;
            let provider = Provider::from_key(&model.provider).ok_or(RT_UNAVAILABLE)?;
            let cfg = crate::ai::byok::load_config(root, provider)?
                .ok_or_else(|| "사용할 API 키 또는 로컬 모델 설정을 먼저 저장하세요.".to_string())?;
            return match provider {
                Provider::OpenAiApi => {
                    if cfg.api_key.is_empty() {
                        return Err("저장된 OpenAI API 키가 없습니다.".into());
                    }
                    Ok(Arc::new(ByokOpenAiProvider::new(ZeroizedSecret::new(
                        cfg.api_key.clone(),
                    ))))
                }
                Provider::AnthropicApi => {
                    if cfg.api_key.is_empty() {
                        return Err("저장된 Anthropic API 키가 없습니다.".into());
                    }
                    Ok(Arc::new(ByokAnthropicProvider::new(ZeroizedSecret::new(
                        cfg.api_key.clone(),
                    ))))
                }
                Provider::GeminiApi => {
                    if cfg.api_key.is_empty() {
                        return Err("저장된 Gemini API 키가 없습니다.".into());
                    }
                    Ok(Arc::new(ByokGeminiProvider::new(ZeroizedSecret::new(
                        cfg.api_key.clone(),
                    ))))
                }
                Provider::LocalOpenAi => {
                    let base = cfg
                        .base_url
                        .clone()
                        .ok_or_else(|| "로컬 LLM 루프백 주소가 설정되지 않았습니다.".to_string())?;
                    let default_model = cfg
                        .custom_models
                        .first()
                        .cloned()
                        .unwrap_or_else(|| model.id.clone());
                    let mut local_cfg = LocalOpenAiConfig::new(base, default_model);
                    if !cfg.api_key.is_empty() {
                        local_cfg.api_key = Some(ZeroizedSecret::new(cfg.api_key.clone()));
                    }
                    let local_provider = LocalOpenAiProvider::new(local_cfg)?;
                    Ok(Arc::new(local_provider))
                }
                Provider::OpenAiCodex | Provider::ClaudeCode => unreachable!(),
            };
        }
        if model.provider != PROVIDER_ID {
            return Err("지원하지 않는 대화 공급자입니다.".into());
        }
        let access = self.openai.clone().ok_or(RT_UNAVAILABLE)?;
        Ok(Arc::new(OpenAiProvider::new(
            Arc::new(ChatGptTokens(access)),
            Arc::new(HttpTransport),
        )))
    }
}

/// The new agent runtime with what the shell core needs beside it.
pub(super) struct RtHost {
    pub(super) runtime: Arc<agent_rt::Runtime>,
    /// New conversations run on it.
    pub(super) enabled: bool,
    /// A `RuntimeChanged` message is on its way to the owner thread.
    pub(super) pending: Arc<AtomicBool>,
    /// The browser side of the runtime, for what a composer asks it.
    pub(super) browser: Arc<agent_rt::browser::BrowserHost>,
    /// The connections of the conversations to the MCP servers.
    pub(super) mcp: Arc<ShellMcp>,
    /// The way back to the owner thread for an answer that took a while.
    pub(super) sender: Mutex<Sender<Message>>,
    /// What shows the folder picker.
    pub(super) picker: FolderPicker,
    /// What opens a folder in the file explorer.
    pub(super) opener: FolderOpener,
    /// What puts a file object on the clipboard.
    pub(super) file_clipboard: file_clipboard::Sink,
    pub(super) app_picker: app_picker::Picker,
}

/// The skills the application brings, and the ones of the old structure,
/// are put where the runtime looks (docs/CEF_R7_SKILLS.md, 2 and 6). Once at
/// start, on a thread of its own: the files are not what a session waits
/// for. A failure is not an error of the user, so it is not shown; a bundle
/// that is not next to the executable (a build without it) is skipped.
fn prepare_skills(account_root: PathBuf) {
    let work = move || {
        let now = unix_millis();
        let skills = account_root.join("skills");
        if let Ok(exe) = std::env::current_exe() {
            if let Some(folder) = exe.parent() {
                let _ = skill_store::sync_builtin(
                    &folder.join("skills").join("builtin"),
                    &skills.join("builtin"),
                    now,
                );
            }
        }
        let _ = skill_store::migrate_legacy_skills(
            &account_root.join("skills.json"),
            &skills.join("user"),
            now,
        );
    };
    let _ = std::thread::Builder::new()
        .name("naru-skill-prepare".into())
        .spawn(work);
}

impl Core {
    /// Starts the new agent runtime below `<data dir>\ai`. Its events only
    /// tell the owner thread to look: the state of a session is read from
    /// the runtime when the state is published.
    pub(super) fn attach_runtime(
        &mut self,
        setup: RtSetup,
        sender: Sender<Message>,
        browser: Arc<agent_rt::browser::BrowserHost>,
    ) {
        let pending = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&pending);
        let answers = Mutex::new(sender.clone());
        let history_sender = Mutex::new(sender.clone());
        let notice_sender = Mutex::new(sender.clone());
        let routine_sender = sender.clone();
        let routine_update_sender = sender.clone();
        let subagent_sender = sender.clone();
        let sender = Mutex::new(sender);
        let sink: agent_rt::EventSink = Arc::new(move |event| {
            let sender = sender.lock().unwrap_or_else(|error| error.into_inner());
            if matches!(event.kind, RtEventKind::AgentStart) {
                let _ = sender.send(Message::EpisodeTurnStarted(
                    event.session_id.clone(),
                    event.run_id.clone(),
                ));
            }
            match event.kind {
                RtEventKind::AgentEnd { status } => {
                    let _ = sender.send(Message::RuntimeEnded {
                        session_id: event.session_id,
                        run_id: event.run_id,
                        status,
                    });
                }
                RtEventKind::SessionSuspended { suspension_id, .. } => {
                    let _ = sender.send(Message::RuntimeSuspended {
                        session_id: event.session_id,
                        run_id: event.run_id,
                        suspension_id,
                    });
                }
                RtEventKind::ToolExecutionStart { subagent: true, .. }
                | RtEventKind::ToolExecutionEnd { subagent: true, .. } => {
                    let _ = sender.send(Message::RuntimeSubagentActivity(event.session_id));
                }
                _ if !flag.swap(true, Ordering::AcqRel) => {
                    // One message for every burst of stream pieces.
                    let _ = sender.send(Message::RuntimeChanged);
                }
                _ => {}
            }
        });
        let account_root = self.data_dir.join("ai");
        // The folders a model is told are absolute paths.
        let account_root = std::path::absolute(&account_root).unwrap_or(account_root);
        #[cfg(any(test, debug_assertions))]
        let clock: Arc<dyn agent_rt::clock::Clock> = setup
            .fixture_clock
            .clone()
            .unwrap_or_else(|| Arc::new(agent_rt::clock::SystemClock));
        let providers = RtProviders {
            openai: self.ai.as_ref().map(AiManager::openai_access),
            claude_root: self.ai.as_ref().map(AiManager::claude_root),
            byok_root: self.ai.as_ref().map(AiManager::byok_root),
            #[cfg(any(test, debug_assertions))]
            fixture: setup.fixture,
            #[cfg(any(test, debug_assertions))]
            clock,
            #[cfg(any(test, debug_assertions))]
            fixture_origin: setup.fixture_origin.clone(),
            #[cfg(any(test, debug_assertions))]
            fixture_dir: setup.fixture_dir.clone(),
        };
        // Not in the old structure: it still reads `skills.json`, which the
        // move renames.
        if setup.enabled {
            // The composer's `/` menu has nothing to show: the skills of the
            // new runtime are listed by `ai_skills_list`.
            self.state.skills = SkillsUi::default();
            prepare_skills(account_root.clone());
        }
        let mut options = RuntimeOptions::new(account_root, Arc::new(providers), sink);
        #[cfg(test)]
        let skip_recall = setup.skip_recall;
        #[cfg(not(test))]
        let skip_recall = false;
        if !skip_recall {
            let notify_recall = answers.lock().unwrap_or_else(|e| e.into_inner()).clone();
            self.recall.start(move || {
                let _ = notify_recall.send(Message::RecallReady);
            });
        }
        options.recall = Some(self.recall.callback());
        // The tests of this file are about what a message that waits is
        // told and keeps, and let it wait during a model call. Cutting the
        // call short is tested where it is done (src/agent_rt/tests_r96.rs)
        // and in the real application (tests/cef-steer-now-live.cjs).
        options.steer_preempts = !cfg!(test);
        // Every session of the new runtime has the `repl` tool. Until the
        // host hands in its engine the tool answers that there is no browser.
        options.browser = Some(Arc::clone(&browser));
        // An image a model would not take in its size is made smaller by
        // the canvas of the same browser (docs/CEF_R5_CONTEXT.md, 2.4).
        options.image_scaler = Some(Arc::new(agent_rt::browser::CanvasScaler(Arc::clone(
            &browser,
        ))));
        // The tools of the MCP servers: the runs ask the client from their
        // own threads (docs/CEF_R6_MCP_TOOLS.md, 3.2).
        let mcp_host = Arc::new(ShellMcp::new(self.mcp.handle()));
        options.mcp = Some(Arc::clone(&mcp_host) as Arc<dyn agent_rt::McpHost>);
        // The browsing history: a run asks the owner thread, which has the
        // extension answer (docs/CEF_R12_TOOLS.md, 3).
        options.history = Some(Arc::new(ShellHistory::new(move |message| {
            let sender = history_sender
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            sender.send(Message::History(message)).is_ok()
        })) as Arc<dyn agent_rt::HistoryHost>);
        options.notice = Some(Arc::new(ShellNotice::new(move |message| {
            notice_sender
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .send(Message::Notice(message))
                .is_ok()
        })));
        options.subagent = Some(Arc::new(move |parent, call_id, action, cancel| {
            let (answer, received) = mpsc::channel();
            let unavailable = || "The subagent host is unavailable.".to_owned();
            subagent_sender
                .send(Message::Subagent {
                    parent: parent.to_owned(),
                    call_id: call_id.to_owned(),
                    action,
                    cancel: cancel.clone(),
                    answer,
                })
                .map_err(|_| unavailable())?;
            while !cancel.is_cancelled() {
                match received.recv_timeout(Duration::from_millis(25)) {
                    Ok(result) if !cancel.is_cancelled() => return result,
                    Ok(_) => break,
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return Err(unavailable()),
                }
            }
            // The run of the parent was cut short, whatever cut it (a stop,
            // an edit of an earlier message): nobody waits for the subagents
            // it started any more, so they do not go on by themselves.
            let _ = subagent_sender.send(Message::SubagentAbandoned(parent.to_owned()));
            Err(agent_rt::tools::OPERATION_ABORTED.into())
        }));
        if setup.enabled {
            options.routine_update = Some(Arc::new(move |id, action, change, cancel| {
                let (answer, received) = mpsc::channel();
                let unavailable = || "The routine store is unavailable.".to_owned();
                routine_update_sender
                    .send(Message::RoutineUpdate {
                        conversation: id.to_owned(),
                        action,
                        change,
                        cancel: cancel.clone(),
                        answer,
                    })
                    .map_err(|_| unavailable())?;
                loop {
                    if cancel.is_cancelled() {
                        return Err(agent_rt::tools::OPERATION_ABORTED.into());
                    }
                    match received.recv_timeout(Duration::from_millis(25)) {
                        Ok(result) => return result,
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => return Err(unavailable()),
                    }
                }
            }));
            options.routine_notify = Some(Arc::new(move |id, text, cancel| {
                let (answer, received) = std::sync::mpsc::channel();
                let failed = || "The home conversation could not receive the result.".to_owned();
                routine_sender
                    .send(Message::RoutineNotification {
                        run: id.to_owned(),
                        text,
                        cancel: cancel.clone(),
                        answer,
                    })
                    .map_err(|_| failed())?;
                while !cancel.is_cancelled() {
                    match received.recv_timeout(Duration::from_millis(25)) {
                        Ok(result) => return result,
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => return Err(failed()),
                    }
                }
                Err(agent_rt::tools::OPERATION_ABORTED.into())
            }));
        }
        #[cfg(any(test, debug_assertions))]
        if let Some(base_delay_ms) = setup.retry_base_ms {
            options.retry.base_delay_ms = base_delay_ms;
        }
        let runtime = Arc::new(agent_rt::Runtime::new(options));
        #[cfg(any(test, debug_assertions))]
        let picker = setup.picker.clone();
        #[cfg(not(any(test, debug_assertions)))]
        let picker: Option<FolderPicker> = None;
        #[cfg(any(test, debug_assertions))]
        let opener = setup.opener.clone();
        #[cfg(not(any(test, debug_assertions)))]
        let opener: Option<FolderOpener> = None;
        #[cfg(any(test, debug_assertions))]
        let clipboard = setup.file_clipboard.clone();
        #[cfg(not(any(test, debug_assertions)))]
        let clipboard: Option<file_clipboard::Sink> = None;
        #[cfg(any(test, debug_assertions))]
        let app_picker = setup.app_picker.clone();
        #[cfg(not(any(test, debug_assertions)))]
        let app_picker: Option<app_picker::Picker> = None;
        self.rt = Some(RtHost {
            runtime,
            enabled: setup.enabled,
            pending,
            browser,
            mcp: mcp_host,
            sender: answers,
            picker: picker.unwrap_or_else(|| Arc::new(folder_picker::pick_folder)),
            opener: opener
                .unwrap_or_else(|| Arc::new(|file: &Path| folder_picker::reveal_file(file))),
            file_clipboard: clipboard.unwrap_or_else(|| Arc::new(file_clipboard::system_sink)),
            app_picker: app_picker.unwrap_or_else(|| Arc::new(app_picker::pick)),
        });
        // The runtime has loaded the settings. Use their time zone even
        // when reading a legacy routine file or resuming a run at startup.
        let zone = self.routine_zone();
        self.routines = Routines::load(&self.data_dir, zone.effective.as_ref());
        self.routines
            .observe((self.time.wall)(), zone.effective.as_ref());
        self.refresh_routines_view(zone);
        let sessions = self.rt_sessions();
        for conversation in &mut self.workspace.conversations {
            if conversation.is_v1() && conversation.routine_run.is_none() {
                conversation.routine_run = sessions
                    .get(&conversation.id)
                    .and_then(|session| session.routine_id.clone());
            }
        }
        self.rt_restore_runs(setup.enabled);
        self.rt_start_home_queues();
        // Which conversations are only read depends on which structure is
        // in charge, and that is known from here on.
        self.refresh_workspace_view();
    }

    /// Resolves the active shell provider + model for a single-turn page translation batch.
    pub(super) fn resolve_translation_provider(
        &self,
    ) -> Result<(Arc<dyn RtProvider>, ModelRef), String> {
        let rt = self.rt.as_ref().ok_or(RT_UNAVAILABLE)?;
        let model_id = self.state.model.trim();
        if model_id.is_empty() {
            return Err("번역에 사용할 AI 모델이 선택되지 않았습니다.".into());
        }
        let model = ModelRef {
            provider: provider_key(self.state.provider).into(),
            id: model_id.to_owned(),
        };
        let provider = rt.runtime.provider_for(&model)?;
        Ok((provider, model))
    }
}
