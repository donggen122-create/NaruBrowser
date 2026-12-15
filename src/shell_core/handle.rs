//! Host-facing shell startup, commands, state polling, and file reads.

use super::*;

pub struct ShellCore;

impl ShellCore {
    /// Starts the owner thread. Data goes to `<profile_dir>\naru`.
    pub fn start(profile_dir: &Path) -> Result<ShellHandle, String> {
        Self::start_with(profile_dir, AiManager::new, Arc::new(Instant::now))
    }

    /// The setup of the new agent runtime: what the environment asks for.
    /// The unit tests of this module hand in their own.
    pub(super) fn rt_setup() -> RtSetup {
        if cfg!(test) {
            RtSetup::default()
        } else {
            RtSetup::from_environment()
        }
    }

    /// With the account-free chat fixture for the accounts and this setup
    /// of the new agent runtime.
    #[cfg(test)]
    pub(super) fn start_with_rt(profile_dir: &Path, rt: RtSetup) -> Result<ShellHandle, String> {
        Self::start_configured(
            profile_dir,
            |data_dir, sink| AiManager::with_chat_fixture(data_dir, ChatFixture::Echo, sink),
            Arc::new(Instant::now),
            None,
            mcp_client::Config::default(),
            rt,
        )
    }

    /// `start_with_rt` with other settings of the MCP servers (a callback
    /// port of their own, short limits).
    #[cfg(test)]
    pub(super) fn start_with_rt_mcp(
        profile_dir: &Path,
        rt: RtSetup,
        mcp: mcp_client::Config,
    ) -> Result<ShellHandle, String> {
        Self::start_configured(
            profile_dir,
            |data_dir, sink| AiManager::with_chat_fixture(data_dir, ChatFixture::Echo, sink),
            Arc::new(Instant::now),
            None,
            mcp,
            rt,
        )
    }

    /// Answers with the account-free chat fixture in debug builds and unit tests.
    #[cfg(any(test, debug_assertions))]
    #[doc(hidden)]
    pub fn start_with_chat_fixture(
        profile_dir: &Path,
        fixture: ChatFixture,
    ) -> Result<ShellHandle, String> {
        Self::start_with(
            profile_dir,
            move |data_dir, sink| AiManager::with_chat_fixture(data_dir, fixture, sink),
            Arc::new(Instant::now),
        )
    }

    pub(super) fn start_with(
        profile_dir: &Path,
        manager: impl FnOnce(&Path, Box<dyn Fn(AiEvent) + Send + Sync>) -> Result<AiManager, String>
            + Send
            + 'static,
        clock: Clock,
    ) -> Result<ShellHandle, String> {
        Self::start_with_time(profile_dir, manager, clock, None)
    }

    /// With other settings of the MCP servers than the product's: the
    /// tests give each core a callback port of its own and short limits.
    #[cfg(test)]
    pub(super) fn start_with_mcp(
        profile_dir: &Path,
        mcp: mcp_client::Config,
    ) -> Result<ShellHandle, String> {
        Self::start_configured(
            profile_dir,
            AiManager::new,
            Arc::new(Instant::now),
            None,
            mcp,
            RtSetup::for_state_test(),
        )
    }

    /// `time` replaces the Windows clock and time zone of the routines.
    pub(super) fn start_with_time(
        profile_dir: &Path,
        manager: impl FnOnce(&Path, Box<dyn Fn(AiEvent) + Send + Sync>) -> Result<AiManager, String>
            + Send
            + 'static,
        clock: Clock,
        time: Option<RoutineTime>,
    ) -> Result<ShellHandle, String> {
        Self::start_configured(
            profile_dir,
            manager,
            clock,
            time,
            mcp_client::Config::default(),
            Self::rt_setup(),
        )
    }

    pub(super) fn start_configured(
        profile_dir: &Path,
        manager: impl FnOnce(&Path, Box<dyn Fn(AiEvent) + Send + Sync>) -> Result<AiManager, String>
            + Send
            + 'static,
        clock: Clock,
        time: Option<RoutineTime>,
        mcp: mcp_client::Config,
        rt: RtSetup,
    ) -> Result<ShellHandle, String> {
        let data_dir = profile_dir.join(DATA_DIR_NAME);
        let handle_data_dir = data_dir.clone();
        let (sender, receiver) = mpsc::channel();
        let events = sender.clone();
        let mcp_events = Mutex::new(sender.clone());
        let runtime_events = sender.clone();
        let browser = agent_rt::browser::BrowserHost::new(rt.browser);
        let core_browser = Arc::clone(&browser);
        let thread = std::thread::Builder::new()
            .name("naru-shell-core".into())
            .spawn(move || {
                let ai = std::fs::create_dir_all(&data_dir)
                    .map_err(|error| {
                        format!(
                            "나루 자료 폴더를 만들지 못했습니다 ({}): {error}",
                            data_dir.display()
                        )
                    })
                    .and_then(|()| {
                        // The callback only enqueues: it takes no lock of this
                        // module, so AiManager may call it while holding its own.
                        manager(
                            &data_dir,
                            Box::new(move |event| {
                                let _ = events.send(Message::Ai(event));
                            }),
                        )
                    });
                let time = time.unwrap_or_else(RoutineTime::system);
                let mut core = Core::new(&data_dir, ai, open_system_target, clock, mcp, time);
                // Only enqueues, like the other sinks.
                core.mcp.set_sink(Arc::new(move |event| {
                    let sender = mcp_events.lock().unwrap_or_else(|error| error.into_inner());
                    let _ = sender.send(Message::Mcp(event));
                }));
                // Only enqueues, like the other sinks.
                core.attach_runtime(rt, runtime_events, core_browser);
                run(core, receiver);
            })
            .map_err(|error| format!("나루 셸 코어 스레드를 시작하지 못했습니다: {error}"))?;
        Ok(ShellHandle {
            sender,
            next_wait: AtomicU64::new(1),
            thread: Mutex::new(Some(thread)),
            data_dir: handle_data_dir,
            browser,
        })
    }
}

/// Cheap to share between threads; every method may be called from any thread.
pub struct ShellHandle {
    pub(super) sender: Sender<Message>,
    next_wait: AtomicU64,
    thread: Mutex<Option<JoinHandle<()>>>,
    /// `<profile_dir>\naru`.
    pub(super) data_dir: PathBuf,
    /// The browser side of the new agent runtime (the `repl` tool).
    browser: Arc<agent_rt::browser::BrowserHost>,
}

/// The largest file the conversation panel uploads or `/v1/session-file` hands out.
pub const MAX_SESSION_FILE_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const TEXT_PREVIEW_BYTES: u64 = 64 * 1024;

/// A file of the session folder of a conversation of the new agent runtime
/// (docs/CEF_R2_AGENT_RUNTIME.md, 8.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionFile {
    pub bytes: Vec<u8>,
    /// The MIME type when the content is an image a page may show (PNG,
    /// JPEG, GIF, WebP); `None` for every other file, which is only ever
    /// offered as a download.
    pub image_mime: Option<&'static str>,
    /// The name of the file.
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionFileError {
    /// No such conversation or file, or a path that is not one of a
    /// session's `artifacts`, `tmp` or `attachments` folders.
    NotFound,
    /// Larger than [`MAX_SESSION_FILE_BYTES`].
    TooLarge,
}

/// Reads an artifact resolved by `session_artifacts::live_file`. The opened
/// handle must still refer to the same plain file.
pub(super) fn read_artifact_preview_bytes(
    real: &Path,
    limit: u64,
) -> Result<Vec<u8>, SessionFileError> {
    use std::io::Read;
    let file =
        agent_rt::browser::open_session_file(real).map_err(|_| SessionFileError::NotFound)?;
    let size = file
        .metadata()
        .map_err(|_| SessionFileError::NotFound)?
        .len();
    if size > limit {
        return Err(SessionFileError::TooLarge);
    }
    let mut bytes = Vec::with_capacity(size as usize);
    (&file)
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| SessionFileError::NotFound)?;
    if bytes.len() as u64 > limit {
        return Err(SessionFileError::TooLarge);
    }
    if file
        .metadata()
        .map_err(|_| SessionFileError::NotFound)?
        .len()
        != bytes.len() as u64
    {
        return Err(SessionFileError::NotFound);
    }
    Ok(bytes)
}

impl ShellHandle {
    /// Commits a file chosen in the conversation panel, with the target checked on the owner thread.
    pub fn add_session_artifact_bytes(
        &self,
        conversation_id: String,
        path: String,
        name: String,
        bytes: Vec<u8>,
    ) -> Result<serde_json::Value, String> {
        if bytes.len() as u64 > MAX_SESSION_FILE_BYTES {
            return Err(RT_FILE_UPLOAD_TOO_LARGE.into());
        }
        let (answer, receiver) = mpsc::channel();
        self.sender
            .send(Message::AddSessionArtifactBytes {
                conversation_id,
                path,
                name,
                bytes,
                answer,
            })
            .map_err(|_| SHUTTING_DOWN)?;
        let added = receiver.recv().map_err(|_| SHUTTING_DOWN)??;
        Ok(serde_json::json!({ "ok": true, "added": added }))
    }

    /// Checks a session and waits on the calling thread for its provider's account status.
    /// This does not submit a message or open the session for writing.
    pub fn prepare_session_message(
        &self,
        conversation_id: &str,
        timeout: Duration,
    ) -> Result<(), String> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(RT_ACCOUNT_CHECK_TIMEOUT)?;
        let (answer, receiver) = mpsc::channel();
        self.sender
            .send(Message::PrepareSessionMessage {
                conversation_id: conversation_id.to_owned(),
                preparation: SessionMessagePreparation { deadline, answer },
            })
            .map_err(|_| SHUTTING_DOWN)?;
        match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(result) => result.map(|_| ()),
            Err(RecvTimeoutError::Timeout) => Err(RT_ACCOUNT_CHECK_TIMEOUT.into()),
            Err(RecvTimeoutError::Disconnected) => Err(SHUTTING_DOWN.into()),
        }
    }

    /// Dispatches a developer CLI (`naru-cli exec` / `naru-cli repl`) pipe command.
    /// Isolated JS REPL commands run directly on the attached `BrowserHost` so they
    /// never block the shell owner thread; `exec` commands coordinate with `agent_rt`.
    #[cfg(windows)]
    pub fn dev_control(
        &self,
        command: crate::profile_control::PipeCommand,
        request_id: &str,
    ) -> Result<crate::profile_control::PipeReply, String> {
        use crate::profile_control::{PipeCommand, PipeReply};
        match command {
            PipeCommand::ReplEval {
                profile_id,
                binding_id,
                script,
                timeout_ms,
                reset_context,
            } => self
                .browser
                .eval_isolated_repl(
                    &profile_id,
                    binding_id.as_deref(),
                    request_id,
                    &script,
                    timeout_ms,
                    reset_context,
                )
                .map(PipeReply::ReplEvaluated),
            PipeCommand::ReplReset {
                profile_id,
                binding_id,
            } => self
                .browser
                .reset_isolated_repl(&profile_id, binding_id.as_deref())
                .map(PipeReply::ReplResetDone),
            PipeCommand::ExecStart { .. }
            | PipeCommand::ExecPoll { .. }
            | PipeCommand::ExecCancel { .. } => {
                Self::dispatch_dev_exec(&self.sender, command, request_id)
            }
        }
    }

    #[cfg(windows)]
    pub(super) fn dispatch_dev_exec(
        sender: &Sender<Message>,
        mut command: crate::profile_control::PipeCommand,
        request_id: &str,
    ) -> Result<crate::profile_control::PipeReply, String> {
        use crate::profile_control::{PipeCommand, SESSION_MESSAGE_STATUS_WAIT};
        if let PipeCommand::ExecStart {
            session_id,
            provider,
            ..
        } = &mut command
        {
            let deadline = Instant::now()
                .checked_add(SESSION_MESSAGE_STATUS_WAIT)
                .ok_or(RT_ACCOUNT_CHECK_TIMEOUT)?;
            let (answer, receiver) = mpsc::channel();
            sender
                .send(Message::PrepareDevExec {
                    session_id: session_id.clone(),
                    provider: provider.clone(),
                    preparation: SessionMessagePreparation { deadline, answer },
                })
                .map_err(|_| SHUTTING_DOWN)?;
            let checked =
                match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(result) => result?,
                    Err(RecvTimeoutError::Timeout) => return Err(RT_ACCOUNT_CHECK_TIMEOUT.into()),
                    Err(RecvTimeoutError::Disconnected) => return Err(SHUTTING_DOWN.into()),
                };
            *provider = Some(provider_key(checked).to_owned());
        }
        let (answer, receiver) = mpsc::channel();
        sender
            .send(Message::DevExec {
                command,
                request_id: request_id.to_owned(),
                answer,
            })
            .map_err(|_| SHUTTING_DOWN)?;
        receiver.recv().map_err(|_| SHUTTING_DOWN.to_owned())?
    }

    /// Runs one command and returns the revision after it.
    pub fn command(&self, json: &[u8]) -> Result<u64, CommandError> {
        let (sender, receiver) = mpsc::sync_channel(1);
        self.command_with(json, move |result| {
            let _ = sender.send(result);
        });
        receiver.recv().unwrap_or(Err(CommandError::Closed))
    }

    /// Like [`Self::command`], but `reply` runs on the owner thread (or on the
    /// calling thread for a malformed command or a closed core). `reply` must
    /// not block.
    pub fn command_with(
        &self,
        json: &[u8],
        reply: impl FnOnce(Result<u64, CommandError>) + Send + 'static,
    ) {
        self.command_with_outcome(json, move |result| reply(result.map(|done| done.revision)));
    }

    /// Like [`Self::command_with`], with everything the command reports:
    /// for `ai_send`, whether the message was queued.
    pub fn command_with_outcome(
        &self,
        json: &[u8],
        reply: impl FnOnce(Result<CommandDone, CommandError>) + Send + 'static,
    ) {
        if json.len() > MAX_COMMAND_BYTES {
            return reply(Err(CommandError::BadCommand));
        }
        let Ok(command) = serde_json::from_slice::<Command>(json) else {
            return reply(Err(CommandError::BadCommand));
        };
        let message = Message::Command {
            command,
            reply: Box::new(reply),
        };
        if let Err(mpsc::SendError(Message::Command { reply, .. })) = self.sender.send(message) {
            reply(Err(CommandError::Closed));
        }
    }

    /// Takes an uploaded file for the next message and returns the
    /// revision after it. `name` is the `X-Naru-File-Name` header as it
    /// came (percent-encoded) and `content_type` the `Content-Type` header.
    /// A file that is refused is [`CommandError::Rejected`] with the
    /// reason. In a conversation of the old structure the file joins
    /// `ai.context` (docs/CEF_C11_FILES.md); for one of the new agent
    /// runtime it is kept until its message is sent, and the answer of
    /// [`Self::attach_file_with`] describes it (docs/CEF_R5_CONTEXT.md,
    /// 9.1).
    pub fn attach_file(
        &self,
        name: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> Result<u64, CommandError> {
        let (sender, receiver) = mpsc::sync_channel(1);
        self.attach_file_with(name, content_type, false, bytes, move |result| {
            let _ = sender.send(result.map(|done| done.revision));
        });
        receiver.recv().unwrap_or(Err(CommandError::Closed))
    }

    /// Like [`Self::attach_file`], but `reply` runs on the owner thread (or
    /// on the calling thread for a closed core). `reply` must not block.
    /// `pasted`: the file is a long text the user pasted (the
    /// `X-Naru-Pasted-Text` header).
    pub fn attach_file_with(
        &self,
        name: &str,
        content_type: &str,
        pasted: bool,
        bytes: Vec<u8>,
        reply: impl FnOnce(Result<CommandDone, CommandError>) + Send + 'static,
    ) {
        self.attach_file_with_provenance(
            name,
            content_type,
            pasted,
            Some(crate::ai::claude_image::ImageProvenance::default()),
            bytes,
            reply,
        );
    }

    /// Like [`Self::attach_file_with`], carrying verified Layer 1 image provenance
    /// from the CEF host for Claude Layer 2 Fail-Closed validation.
    pub fn attach_file_with_provenance(
        &self,
        name: &str,
        content_type: &str,
        pasted: bool,
        provenance: Option<crate::ai::claude_image::ImageProvenance>,
        bytes: Vec<u8>,
        reply: impl FnOnce(Result<CommandDone, CommandError>) + Send + 'static,
    ) {
        let reply: CommandReply = Box::new(reply);
        let (name, content_type) = (name.to_owned(), content_type.to_owned());
        if file_attach::document_conversion(&name, pasted).is_none() {
            return convert_and_send(&self.sender, name, content_type, pasted, provenance, bytes, reply);
        }
        // A Word document is turned into text on a thread of its own, so
        // neither the thread of the upload nor the owner thread waits for
        // it. The job goes through a slot, so it is still here when the
        // thread cannot be started.
        let slot = Arc::new(Mutex::new(Some((name, content_type, provenance, bytes, reply))));
        let taken = Arc::clone(&slot);
        let sender = self.sender.clone();
        let spawned = std::thread::Builder::new()
            .name("naru-document-text".into())
            .spawn(move || {
                let job = taken
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take();
                if let Some((name, content_type, provenance, bytes, reply)) = job {
                    convert_and_send(&sender, name, content_type, pasted, provenance, bytes, reply);
                }
            });
        if spawned.is_err() {
            let job = slot
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            if let Some((name, content_type, provenance, _, reply)) = job {
                send_upload(
                    &self.sender,
                    Message::AttachFile {
                        name,
                        content_type,
                        pasted,
                        provenance,
                        bytes: Vec::new(),
                        reply,
                        conversion: file_attach::Conversion::Refused(
                            "문서 변환을 시작하지 못했습니다. 잠시 후 다시 시도해 주세요.".into(),
                        ),
                    },
                );
            }
        }
    }

    /// Reads a file of the session folder of a conversation of the new
    /// agent runtime. `path` is relative to that folder and must lead into
    /// `artifacts`, `tmp` or `attachments`; a file whose real location is
    /// outside of the session folder is refused. This reads the disk on the
    /// calling thread and does not go through the owner thread.
    pub fn session_file(
        &self,
        conversation_id: &str,
        path: &str,
    ) -> Result<SessionFile, SessionFileError> {
        self.read_session_file(conversation_id, path, false)
    }

    /// Returns the visible prefix plus one byte so the renderer can indicate truncation.
    pub fn session_text_preview(
        &self,
        conversation_id: &str,
        path: &str,
    ) -> Result<SessionFile, SessionFileError> {
        self.read_session_file(conversation_id, path, true)
    }

    fn read_session_file(
        &self,
        conversation_id: &str,
        path: &str,
        text_preview: bool,
    ) -> Result<SessionFile, SessionFileError> {
        use std::io::Read;
        let account_root = self.data_dir.join("ai");
        let dir = agent_rt::session::find_dir(&account_root, conversation_id)
            .ok()
            .flatten()
            .ok_or(SessionFileError::NotFound)?;
        let file =
            agent_rt::resolve_session_file(&dir, path).map_err(|_| SessionFileError::NotFound)?;
        let ext = file.extension().and_then(|s| s.to_str()).unwrap_or("");
        if text_preview
            && !["txt", "md", "csv", "json"]
                .iter()
                .any(|suffix| ext.eq_ignore_ascii_case(suffix))
        {
            return Err(SessionFileError::NotFound);
        }
        let input = std::fs::File::open(&file).map_err(|_| SessionFileError::NotFound)?;
        let size = input
            .metadata()
            .map_err(|_| SessionFileError::NotFound)?
            .len();
        if !text_preview && size > MAX_SESSION_FILE_BYTES {
            return Err(SessionFileError::TooLarge);
        }
        let limit = if text_preview {
            TEXT_PREVIEW_BYTES + 1
        } else {
            MAX_SESSION_FILE_BYTES + 1
        };
        let mut bytes = Vec::with_capacity(size.min(limit) as usize);
        input
            .take(limit)
            .read_to_end(&mut bytes)
            .map_err(|_| SessionFileError::NotFound)?;
        if !text_preview && bytes.len() as u64 > MAX_SESSION_FILE_BYTES {
            return Err(SessionFileError::TooLarge);
        }
        let image_mime = if text_preview {
            None
        } else {
            file_attach::image_info(&bytes).map(|(format, _, _)| format.mime())
        };
        Ok(SessionFile {
            image_mime,
            name: file
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            bytes,
        })
    }

    /// "PDF 본문 미리보기": the text of the plain PDF `path`
    /// (`artifacts/.../name.pdf`) of the conversation on the screen
    /// (`pdf_preview`). Blocks the calling thread while the helper process
    /// reads it, up to its time budget; the owner thread only compares the
    /// conversation id. Nothing goes to the model or the network.
    pub fn session_pdf_preview(
        &self,
        conversation_id: &str,
        path: &str,
    ) -> Result<PdfPreview, PdfPreviewError> {
        if !pdf_preview::previewable(path) {
            return Err(PdfPreviewError::NotFound);
        }
        let _slot = pdf_preview::reserve_slot().ok_or(PdfPreviewError::Busy)?;
        let dir = self
            .shown_session_dir(conversation_id)
            .ok_or(PdfPreviewError::NotFound)?;
        let bytes = pdf_preview::read_verified(&dir, path, MAX_SESSION_FILE_BYTES)?;
        pdf_preview::extract(
            &self.data_dir.join(pdf_preview::TEMP_DIR),
            &bytes,
            MAX_SESSION_FILE_BYTES,
        )
    }

    pub(super) fn shown_session_dir(&self, conversation_id: &str) -> Option<PathBuf> {
        let (answer, shown) = mpsc::channel();
        let asked = self.sender.send(Message::IsShown {
            conversation: conversation_id.to_owned(),
            answer,
        });
        if asked.is_err() || shown.recv_timeout(Duration::from_secs(5)) != Ok(true) {
            return None;
        }
        agent_rt::session::find_dir(&self.data_dir.join("ai"), conversation_id)
            .ok()
            .flatten()
    }

    /// Returns a `SingleTurnTranslationModel` adapter bound to the currently selected provider
    /// and model for lossless full-page translation (`ToolMode::Off`).
    pub fn translation_model(
        &self,
        cancel: agent_rt::clock::CancelToken,
    ) -> Result<page_translate::RtProviderTranslationModel, String> {
        let (answer, received) = mpsc::channel();
        self.sender
            .send(Message::ResolveTranslationProvider { answer })
            .map_err(|_| "나루 AI 코어가 종료되었습니다.".to_owned())?;
        let (provider, model) = received
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| "번역 AI 모델 응답이 지연되고 있습니다.".to_owned())??;
        page_translate::RtProviderTranslationModel::new(provider, model, cancel)
    }

    /// Blocks until the revision differs from `since` or `timeout` passes, then
    /// returns the current state. `since == 0` returns at once. `None` after
    /// shutdown.
    pub fn wait_state(&self, since: u64, timeout: Duration) -> Option<StateSnapshot> {
        let (sender, receiver) = mpsc::sync_channel(1);
        self.wait_state_with(since, timeout, move |snapshot| {
            let _ = sender.send(snapshot);
        })?;
        receiver.recv().ok()
    }

    /// Non-blocking form of [`Self::wait_state`]: `reply` runs on the owner
    /// thread and must not block. Returns the identifier for
    /// [`Self::cancel_wait`], or `None` (without calling `reply`) after
    /// shutdown. A cancelled wait drops `reply` without calling it.
    pub fn wait_state_with(
        &self,
        since: u64,
        timeout: Duration,
        reply: impl FnOnce(StateSnapshot) + Send + 'static,
    ) -> Option<u64> {
        let id = self.next_wait.fetch_add(1, Ordering::Relaxed);
        self.sender
            .send(Message::Wait {
                id,
                since,
                deadline: Instant::now() + timeout,
                reply: Box::new(reply),
            })
            .ok()
            .map(|()| id)
    }

    pub fn cancel_wait(&self, id: u64) {
        let _ = self.sender.send(Message::CancelWait(id));
    }

    /// Gives the new agent runtime its browser engine: the hidden REPL
    /// contexts and the tabs the `repl` tool works with
    /// (docs/CEF_R3_REPL.md). Call once.
    pub fn attach_browser_engine(&self, engine: Arc<dyn agent_rt::browser::engine::BrowserEngine>) {
        self.browser.attach_engine(engine);
    }

    /// Cancels the running request, saves the workspace, answers every waiter
    /// with the final state and joins the owner thread. Safe to call twice.
    ///
    /// An agent run is closed first: a pending approval is cancelled without
    /// effect, a submitted navigation gets up to five seconds to report before
    /// it is recorded as unknown, and the journal is finished within its
    /// storage deadline.
    pub fn shutdown(&self) {
        #[cfg(windows)]
        self.browser.close_all_cli_repls();
        let thread = self
            .thread
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(thread) = thread {
            let _ = self.sender.send(Message::Shutdown);
            let _ = thread.join();
        }
    }
}

impl Drop for ShellHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}
