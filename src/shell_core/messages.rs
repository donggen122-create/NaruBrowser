//! Messages delivered to the shell owner thread.

use super::*;

pub(super) type CommandReply = Box<dyn FnOnce(Result<CommandDone, CommandError>) + Send>;
pub(super) type WaitReply = Box<dyn FnOnce(StateSnapshot) + Send>;

/// Hands an upload to the owner thread, a `.docx` as the text extracted
/// from it ([`file_attach::convert_upload`]). Runs on the calling thread.
pub(super) fn convert_and_send(
    sender: &Sender<Message>,
    name: String,
    content_type: String,
    pasted: bool,
    provenance: Option<crate::ai::claude_image::ImageProvenance>,
    bytes: Vec<u8>,
    reply: CommandReply,
) {
    let (bytes, conversion) = file_attach::convert_upload(&name, pasted, bytes);
    send_upload(
        sender,
        Message::AttachFile {
            name,
            content_type,
            pasted,
            provenance,
            bytes,
            conversion,
            reply,
        },
    );
}

pub(super) fn send_upload(sender: &Sender<Message>, message: Message) {
    if let Err(mpsc::SendError(Message::AttachFile { reply, .. })) = sender.send(message) {
        reply(Err(CommandError::Closed));
    }
}

pub(super) type TranslationProviderResult = Result<(Arc<dyn RtProvider>, ModelRef), String>;

#[allow(clippy::enum_variant_names)]
pub(super) enum Message {
    Command {
        command: Command,
        reply: CommandReply,
    },
    /// An uploaded file (docs/CEF_C11_FILES.md, docs/CEF_R5_CONTEXT.md
    /// 9.1), answered like a command.
    AttachFile {
        name: String,
        content_type: String,
        /// The file is a long text the user pasted.
        pasted: bool,
        provenance: Option<crate::ai::claude_image::ImageProvenance>,
        bytes: Vec<u8>,
        /// What the upload's thread made of the file (a `.docx` is text
        /// by now).
        conversion: file_attach::Conversion,
        reply: CommandReply,
    },
    AddSessionArtifactBytes {
        conversation_id: String,
        path: String,
        name: String,
        bytes: Vec<u8>,
        answer: Sender<Result<serde_json::Value, String>>,
    },
    /// What the browser reported for `ai_context_tabs` or
    /// `ai_context_selection`: the fields of the answer of that command.
    ContextAnswer {
        reply: CommandReply,
        fields: serde_json::Value,
    },
    /// Whether this conversation of the new runtime is the one on the
    /// screen ("PDF 본문 미리보기"). Only ids are compared on the owner
    /// thread; the file is read and parsed elsewhere.
    IsShown {
        conversation: String,
        answer: Sender<bool>,
    },
    ResolveTranslationProvider {
        answer: Sender<TranslationProviderResult>,
    },
    PrepareSessionMessage {
        conversation_id: String,
        preparation: SessionMessagePreparation,
    },
    #[cfg(windows)]
    PrepareDevExec {
        session_id: Option<String>,
        provider: Option<String>,
        preparation: SessionMessagePreparation,
    },
    #[cfg(windows)]
    DevExec {
        command: crate::profile_control::PipeCommand,
        request_id: String,
        answer: Sender<Result<crate::profile_control::PipeReply, String>>,
    },
    /// The folder window of `ai_pick_folder` closed.
    FolderPicked(folder_picker::Picked),
    AppPicked(Result<(), &'static str>),
    /// The worker of a move of the conversations is done with more of
    /// them. One such message stands for any number of conversations.
    MigrationProgress,
    /// The worker of a move of the conversations has ended: what it
    /// prepared waits to be committed.
    MigrationPrepared,
    Ai(AiEvent),
    /// Something of the MCP servers changed; a job may have ended.
    Mcp(McpEvent),
    /// Runs of the new agent runtime reported something since the owner
    /// thread last looked. One such message stands for any number of
    /// events: the state is read from the runtime, not from the events.
    RuntimeChanged,
    RuntimeSuspended {
        session_id: String,
        run_id: String,
        suspension_id: String,
    },
    RuntimeSubagentActivity(String),
    EpisodeTurnStarted(String, String),
    EpisodeExtracted(episodes::Extracted),
    DreamFinished(dreams::Finished),
    RecallReady,
    /// A run asks for the browsing history, or gives its request up.
    History(HistoryMsg),
    Notice(NoticeMsg),
    RoutineUpdate {
        conversation: String,
        action: RoutineAction,
        change: RoutineChange,
        cancel: agent_rt::clock::CancelToken,
        answer: Sender<Result<String, String>>,
    },
    RoutineNotification {
        run: String,
        text: String,
        cancel: agent_rt::clock::CancelToken,
        answer: Sender<Result<bool, String>>,
    },
    Subagent {
        parent: String,
        call_id: String,
        action: subagent::Action,
        cancel: agent_rt::clock::CancelToken,
        answer: SubagentAnswer,
    },
    /// A call of this conversation that waited for a subagent gave up
    /// because its run was cut short: the subagents of the conversation
    /// that still run are stopped.
    SubagentAbandoned(String),
    /// A run of this session of the new agent runtime has ended, with the
    /// status the session has from then on.
    RuntimeEnded {
        session_id: String,
        run_id: String,
        status: SessionStatus,
    },
    Wait {
        id: u64,
        since: u64,
        deadline: Instant,
        reply: WaitReply,
    },
    CancelWait(u64),
    Shutdown,
}
