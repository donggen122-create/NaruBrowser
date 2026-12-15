//! Shell command and reply wire types.

use super::*;

#[derive(Debug, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DefaultModelRequest {
    Auto {},
    Fixed { provider: Provider, model: String },
}

/// Same names and fields as the WebView2 host's `Command` (AI subset).
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
// The variant names are the wire names (`ai_status`, ...).
#[allow(clippy::enum_variant_names)]
pub(super) enum Command {
    // Field-less commands are empty struct variants: serde checks unknown
    // fields of an internally tagged enum only for struct variants.
    AiStatus {},
    AiConnect {
        provider: Provider,
    },
    AiCancelLogin {},
    AiDisconnect {
        provider: Provider,
    },
    AiByokSave {
        provider: Provider,
        #[serde(default)]
        api_key: String,
        #[serde(default)]
        base_url: Option<String>,
        #[serde(default)]
        models: Vec<String>,
        #[serde(default)]
        replace_models: bool,
    },
    AiByokTest {
        provider: Provider,
    },
    AiDefaultModelGet {},
    AiDefaultModelSet(DefaultModelRequest),
    AiSelect {
        provider: Provider,
        model: String,
    },
    AiSend {
        provider: Provider,
        model: String,
        prompt: String,
        /// The selected conversation the composer saw, or an empty string for a new chat.
        #[serde(default, deserialize_with = "deserialize_expected_active_id")]
        expected_active_id: Option<String>,
        /// Only for a conversation of the new agent runtime that is
        /// running: the message goes in at the end of the turn instead of
        /// waiting for the run to end (docs/CEF_R2_AGENT_RUNTIME.md, 8.1).
        #[serde(default)]
        steer: bool,
        /// With `steer`: the turn the screen saw open (`session.open_turn_id`).
        /// A steer is refused when that is not the newest turn or it has
        /// ended.
        #[serde(default)]
        expected_turn_id: Option<String>,
        /// A message to a session that was stopped while messages wait:
        /// remove them before it is sent.
        #[serde(default)]
        clear_queue: bool,
        /// Only for the first message of a conversation that does not
        /// exist yet and will run on the new agent runtime: what the
        /// composer chose before there was a session to set it on
        /// (docs/CEF_R4_PERMISSIONS.md, 8).
        #[serde(default)]
        permission_mode: Option<PermissionMode>,
        #[serde(default)]
        final_confirm: Option<bool>,
        /// Only for a conversation of the new agent runtime: what the
        /// composer holds for this message (docs/CEF_R5_CONTEXT.md, 9.1).
        #[serde(default)]
        attachments: Vec<SendAttachment>,
    },
    AiCancel {},
    AiStopConversation {
        id: String,
    },
    AiAgentMode {
        enabled: bool,
        #[serde(default)]
        #[allow(dead_code)]
        mode: AgentMode,
    },
    AiAgentApproval {
        #[allow(dead_code)]
        run_id: String,
        #[allow(dead_code)]
        call_id: String,
        #[allow(dead_code)]
        approval_id: String,
        #[allow(dead_code)]
        allow: bool,
        /// `once` (default), `run` or `site`; ignored when `allow` is false.
        #[serde(default)]
        #[allow(dead_code)]
        remember: Remember,
    },
    /// What the built-in extension found for `ai.history_request` (docs/
    /// CEF_R12_TOOLS.md, 3): the entries `{url, title, last_visit_ms,
    /// visit_count}` or the reason it could not search. Not trusted.
    AiHistoryResult {
        id: String,
        #[serde(default)]
        results: Option<Vec<serde_json::Value>>,
        #[serde(default)]
        error: Option<String>,
    },
    /// The built-in extension's response to `ai.notice_request`.
    AiNoticeResult {
        id: String,
        shown: bool,
        #[serde(default)]
        reason: Option<String>,
    },
    /// Sets the stored rule for an origin and a page action tool
    /// (docs/CEF_C5_SITE_PERMISSIONS.md); `ask` deletes it.
    AiSitePermissionSet {
        origin: String,
        tool: PermissionTool,
        level: Level,
    },
    /// Deletes every stored rule.
    AiSitePermissionClear {},
    /// Forgets what was allowed for the rest of the running run.
    AiAgentRunGrantsClear {},
    /// Attaches the text of the current tab.
    AiReadPage {},
    /// Attaches the text of the chosen tabs, one after the other.
    AiAttachTabs {
        tab_ids: Vec<TabId>,
    },
    /// Attaches the text selected in the current tab.
    AiAttachSelection {},
    /// Removes one attachment; `index` counts `ai.context` from 0.
    AiDetachContext {
        index: usize,
    },
    AiClearContext {},
    /// Fills `ai.tab_choices` from the tabs as they are now.
    AiListTabs {},
    AiClearConversation {},
    AiNewConversation {
        project_id: Option<String>,
        /// Only for a conversation of the new agent runtime: whether it
        /// asks before an action that cannot be taken back. A screen sends
        /// the choice the user made last (docs/CEF_R4_PERMISSIONS.md, 5).
        #[serde(default)]
        final_confirm: Option<bool>,
        #[serde(default)]
        return_conversation_id: bool,
    },
    AiSelectConversation {
        id: String,
        #[serde(default)]
        ordinary_only: bool,
    },
    AiConversationRead {
        id: String,
    },
    AiRenameConversation {
        id: String,
        title: String,
    },
    AiArchiveConversation {
        id: String,
        archived: bool,
        #[serde(default)]
        ordinary_only: bool,
    },
    /// Pins the personal summary of a conversation (`summary`), or unpins it
    /// (`null` or absent). A note of the screen only.
    AiPinConversationSummary {
        id: String,
        previous: Option<String>,
        #[serde(default)]
        summary: Option<String>,
    },
    /// Turns the automatic use of the saved memory off (`off`) or on again
    /// for the next turns of one ordinary conversation. `previous` is what
    /// the screen showed; a different stored value means another window
    /// changed it. The profile setting still wins, and nothing already sent
    /// or saved is touched.
    AiConversationMemoryOff {
        id: String,
        previous: bool,
        off: bool,
    },
    AiDeleteConversation {
        id: String,
        #[serde(default)]
        ordinary_only: bool,
    },
    AiAssignProject {
        id: String,
        project_id: Option<String>,
    },
    AiSearchConversations {
        query: String,
    },
    AiCreateProject {
        name: String,
        instructions: String,
    },
    /// `expected_name` / `expected_instructions` (optional) are what the
    /// screen showed when editing began; stored values that differ mean
    /// another window saved first, and the save is refused.
    AiUpdateProject {
        id: String,
        name: String,
        instructions: String,
        #[serde(default)]
        expected_name: Option<String>,
        #[serde(default)]
        expected_instructions: Option<String>,
    },
    AiDeleteProject {
        id: String,
    },
    /// Links a copy of a UTF-8 `.txt`/`.md` file the user chose to a project
    /// that is not put away ([`ai_workspace::ProjectFiles`]). `known` are the
    /// ids of the files the screen showed; other files by now mean another
    /// window changed the list. From the next question of the project on its
    /// text goes to the model; messages already sent are not touched.
    AiProjectFileAdd {
        project_id: String,
        known: Vec<String>,
        name: String,
        text: String,
    },
    /// Unlinks one file by its id; another file is never touched.
    AiProjectFileRemove {
        project_id: String,
        file_id: String,
    },
    /// Stores a directory returned by the native picker, or clears the previous choice.
    AiSetProjectFolder {
        project_id: String,
        expected: Option<String>,
        folder_id: Option<String>,
    },
    /// Opens the selected, still-current directory in the system file manager.
    AiOpenProjectFolder {
        project_id: String,
        expected: String,
    },
    /// Issues a directory attachment for one active project conversation.
    AiProjectFolderAttachment {
        project_id: String,
        conversation_id: String,
        expected: String,
    },
    /// Replies to the requesting screen with one linked copy.
    AiProjectFileView {
        project_id: String,
        file_id: String,
    },
    /// Replaces the copy `file_id` by a newly read file (new id, same place)
    /// in one write; `known` as for [`Command::AiProjectFileAdd`]. Counts from
    /// the next question; a failure keeps the old copy.
    AiProjectFileReplace {
        project_id: String,
        file_id: String,
        known: Vec<String>,
        name: String,
        text: String,
    },
    /// Puts a project away (`archived: true`) or takes it back out. A
    /// put-away project keeps its name, instructions and conversations; the
    /// screens no longer offer it for a new conversation. Asking for the
    /// state it is in already changes nothing.
    AiArchiveProject {
        id: String,
        archived: bool,
    },
    /// The icon and colour of a project, keys of a small allowlist
    /// ([`ai_workspace::ProjectAppearance`]). Each supplied key updates its own
    /// part. The empty string clears one part and omitting both clears the look.
    AiSetProjectAppearance {
        id: String,
        #[serde(default)]
        icon: Option<String>,
        #[serde(default)]
        color: Option<String>,
    },
    /// Sends the original user message of an unfinished run again, in its
    /// conversation and tool mode (docs/CEF_C6_TASKS.md).
    AiTaskRetry {
        run_id: String,
    },
    /// Reads the journal folder again.
    AiTasksRefresh {},
    /// Reads a page of local browser-run metadata linked to a migrated session.
    AiTaskMigratedHistory {
        conversation_id: String,
        after: Option<u64>,
    },
    /// Stores a memory item (docs/CEF_C8_MEMORY.md). Without `source` the
    /// user typed it.
    AiMemoryAdd {
        text: String,
        source: Option<MemorySourceArg>,
    },
    /// Changes the text, the switch or both of an item.
    AiMemoryUpdate {
        id: String,
        text: Option<String>,
        enabled: Option<bool>,
    },
    /// Moves an item to the trash.
    AiMemoryDelete {
        id: String,
    },
    AiMemoryRestore {
        id: String,
    },
    /// Empties the trash.
    AiMemoryPurge {},
    /// Imports the list lines of a Markdown text.
    AiMemoryImport {
        markdown: String,
    },
    /// Reads active memories and the IDs reserved by the local trash.
    AiMemoryCopyList {},
    /// Saves a confirmed copy if the local text is still the expected one.
    AiMemoryCopyApply {
        id: String,
        text: String,
        #[serde(deserialize_with = "Option::deserialize")]
        expected_text: Option<String>,
    },
    AiEpisodeEnable {
        enabled: bool,
    },
    AiEpisodeRetention {
        days: u16,
    },
    AiEpisodeDelete {
        id: String,
    },
    AiEpisodeRemember {
        id: String,
    },
    AiRecallEnable {
        enabled: bool,
    },
    AiRecallSearch {
        query: String,
    },
    AiDreamRun {},
    AiDreamAuto {
        enabled: bool,
    },
    AiDreamRevert {
        id: String,
    },
    /// Switches the use of memory as a whole.
    AiMemoryEnable {
        enabled: bool,
    },
    /// Stores a routine (docs/CEF_C9_ROUTINES.md) for the provider and the
    /// model that are selected now. `tool_mode` is `off` or `read`.
    AiRoutineCreate {
        name: String,
        prompt: String,
        schedule: Schedule,
        conversation: ConversationTarget,
        tool_mode: String,
        permission_mode: Option<PermissionMode>,
        notifications: Option<bool>,
        /// A project of the workspace that is not put away: the task list
        /// groups the new runs under it. Nothing else about a run changes.
        #[serde(default)]
        project_id: Option<String>,
    },
    /// Changes the named fields; a new schedule is counted from now.
    AiRoutineUpdate {
        id: String,
        name: Option<String>,
        prompt: Option<String>,
        schedule: Option<Schedule>,
        conversation: Option<ConversationTarget>,
        tool_mode: Option<String>,
        permission_mode: Option<PermissionMode>,
        notifications: Option<bool>,
        /// Left out: the project stays. `null`: the routine is filed under
        /// no project. An id: that project (not one that is put away).
        #[serde(default, deserialize_with = "agent_rt::model_options::present")]
        project_id: Option<Option<String>>,
    },
    AiRoutineDelete {
        id: String,
    },
    AiRoutinePause {
        id: String,
        paused: bool,
        #[serde(default)]
        require_saved: bool,
    },
    /// Runs the routine as soon as nothing else is running.
    AiRoutineRunNow {
        id: String,
    },
    /// Webhook-triggered routine run: atomically enforces `!paused` and
    /// `PermissionMode::ReadOnly`, delivering bounded untrusted webhook payload.
    AiRoutineRunWebhook {
        id: String,
        wrapped_payload: String,
        #[serde(default)]
        enforce_read_only_ceiling: bool,
    },
    /// The available Windows time zones and the current choice.
    AiRoutineTimezones {},
    /// Replaces the question of a waiting message (docs/CEF_C10_QUEUE.md).
    AiQueueUpdate {
        id: String,
        prompt: String,
    },
    AiQueueRemove {
        id: String,
    },
    /// Moves a waiting message one place up (`-1`) or down (`1`).
    AiQueueMove {
        id: String,
        delta: i64,
    },
    AiQueueClear {},
    /// Ends a pause: the first waiting message is sent as soon as nothing
    /// else is running.
    AiQueueResume {},
    /// Stores a skill of the user's own (docs/CEF_C12_SKILLS.md). Without a
    /// title the name is shown.
    AiSkillCreate {
        name: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        description: String,
        instructions: String,
        #[serde(default)]
        argument_hint: String,
    },
    /// Changes the named fields of one of the user's own skills; `new_name`
    /// renames it.
    AiSkillUpdate {
        name: String,
        new_name: Option<String>,
        title: Option<String>,
        description: Option<String>,
        instructions: Option<String>,
        argument_hint: Option<String>,
    },
    /// Copies a skill, built in or not, into one of the user's own.
    AiSkillDuplicate {
        name: String,
    },
    AiSkillDelete {
        name: String,
    },
    /// Switches a skill, built in or not.
    AiSkillEnable {
        name: String,
        enabled: bool,
    },
    /// Imports one skill or an array of skills from a JSON text; what came
    /// in is switched off.
    AiSkillImport {
        json: String,
    },
    /// The skills of the account in the new runtime (docs/CEF_R7_SKILLS.md,
    /// 4): built-in and the user's own, named by the absolute path of their
    /// `SKILL.md`, which counts only when the skills on disk have a skill
    /// with exactly that path. Refused in the old structure, whose commands
    /// are the `ai_skill_*` ones above.
    /// With `project_id` of a registered project: only that project's own
    /// skills, read-only (docs/CEF_R7_SKILLS.md, 4); without, the account's.
    AiSkillsList {
        #[serde(default)]
        project_id: Option<String>,
    },
    AiSkillsRead {
        path: String,
        #[serde(default)]
        project_id: Option<String>,
    },
    AiSkillsCreate {
        name: String,
        description: String,
        instructions: String,
        #[serde(default)]
        keywords: Vec<String>,
        #[serde(default)]
        websites: Vec<String>,
    },
    AiSkillsUpdate {
        path: String,
        name: String,
        description: String,
        instructions: String,
        #[serde(default)]
        keywords: Vec<String>,
        #[serde(default)]
        websites: Vec<String>,
    },
    AiSkillsDuplicate {
        path: String,
    },
    /// `folder` is the `id` (or the `path`) of a folder `ai_pick_folder`
    /// answered with in this run.
    AiSkillsImport {
        folder: String,
    },
    AiSkillsDelete {
        path: String,
    },
    AiSkillsEnable {
        path: String,
        enabled: bool,
    },
    /// The MCP servers (Naru runtime specification; the behaviour is that of
    /// Naru runtime specification 1.5). A server is known by its name. What a
    /// command reports comes back as fields of its answer; a command that
    /// talks to a server is answered when that is done.
    ///
    /// Connects with the settings of the command and initializes; nothing
    /// stored changes.
    AiMcpTest {
        name: String,
        server: ServerInput,
    },
    /// Creates a server, or with `previous_name` changes one. `server`
    /// carries the value of every environment variable or header.
    AiMcpSave {
        name: String,
        server: ServerInput,
        #[serde(default)]
        previous_name: Option<String>,
        /// Only for an OAuth server; a blank text deletes the stored one.
        #[serde(default)]
        client_secret: Option<McpSecret>,
    },
    AiMcpDelete {
        name: String,
    },
    AiMcpEnable {
        name: String,
        enabled: bool,
    },
    /// Connects a server; for an OAuth server without usable tokens the
    /// answer carries the address the user has to visit.
    AiMcpConnect {
        name: String,
    },
    /// Ends an authorization that is in progress.
    AiMcpCancel {
        name: String,
    },
    AiMcpRefresh {
        name: String,
    },
    /// The cached tools of a server.
    AiMcpTools {
        name: String,
    },
    /// The settings of a server with the values of its environment
    /// variables or headers, for the edit form.
    AiMcpServerGet {
        name: String,
    },
    /// The commands of a conversation of the new agent runtime
    /// (docs/CEF_R2_AGENT_RUNTIME.md, 8).
    ///
    /// Changes the permission mode and whether the session asks before an
    /// action that cannot be taken back; only while the session is idle.
    ///
    /// The options of the model (`thinking_level`, `fast_mode`; `null` takes
    /// a choice back to "not chosen") are changed at any time, also while a
    /// run goes on: the next model call has them
    /// (docs/CEF_R9_SESSIONS.md, 4).
    AiSessionSet {
        conversation_id: String,
        #[serde(default)]
        permission_mode: Option<PermissionMode>,
        #[serde(default)]
        final_confirm: Option<bool>,
        #[serde(default, deserialize_with = "agent_rt::model_options::present")]
        thinking_level: Option<Option<agent_rt::ThinkingLevel>>,
        #[serde(default, deserialize_with = "agent_rt::model_options::present")]
        fast_mode: Option<Option<bool>>,
    },
    /// The answer of the user to what the session waits with: an approval
    /// `{verdict: "allow" | "deny", always}`, a final confirmation
    /// `{verdict: "confirm" | "cancel", instruction?}` or the answers to
    /// questions `{answers: [{header, answer}]}`
    /// (docs/CEF_R4_PERMISSIONS.md, 8).
    AiSessionResolve {
        conversation_id: String,
        suspension_id: String,
        response: serde_json::Value,
    },
    /// The agent settings of the account for the settings screen:
    /// `{settings}`.
    AiPermissionSettingsGet {},
    AiCompletionSoundSet {
        name: String,
        wav_base64: String,
    },
    TerminalOpen {
        project_id: String,
    },
    AiCompletionSoundReset {},
    AiCompletionSoundPlay {},
    /// User-initiated preview from the notification settings: `{enabled, custom, requested}`.
    /// Same switch and WAV as `AiCompletionSoundPlay`, plus the Windows notification sound
    /// when no file is chosen. Takes no name or path.
    AiCompletionSoundPreview {},
    /// Replaces the fields that are given, each as a whole; answers with
    /// the stored `{settings}`.
    AiPermissionSettingsSet {
        #[serde(default)]
        default_permission_mode: Option<PermissionMode>,
        /// `"queue"` or `"steer"`.
        #[serde(default)]
        follow_up_behavior: Option<agent_rt::FollowUpBehavior>,
        /// The level of thinking a new conversation starts with; `null`
        /// takes the choice back.
        #[serde(default, deserialize_with = "agent_rt::model_options::present")]
        default_thinking_level: Option<Option<agent_rt::ThinkingLevel>>,
        #[serde(default, deserialize_with = "agent_rt::model_options::present")]
        default_fast_mode: Option<Option<bool>>,
        #[serde(default, deserialize_with = "agent_rt::model_options::present")]
        turn_token_budget: Option<Option<std::num::NonZeroU32>>,
        #[serde(default, deserialize_with = "agent_rt::model_options::present")]
        routine_timezone: Option<Option<String>>,
        /// Whether a run that was going on when the application closed
        /// goes on at the next start.
        #[serde(default)]
        resume_after_restart: Option<bool>,
        notify_needs_attention: Option<bool>,
        notify_task_completions: Option<bool>,
        notify_routine_completions: Option<bool>,
        completion_sound: Option<bool>,
        #[serde(default)]
        readable_roots: Option<Vec<String>>,
        #[serde(default)]
        writable_roots: Option<Vec<String>>,
        #[serde(default)]
        tool_rules: Option<Vec<agent_rt::ToolRule>>,
    },
    /// The rows after the row `after` (from the first one without it), at
    /// most `limit` and never more than 500: `{rows, more}`.
    AiSideChatState {
        parent_id: String,
        conversation_id: Option<String>,
    },
    AiSideChatSend {
        parent_id: String,
        conversation_id: Option<String>,
        /// The provider under which the composer picked the tabs.
        expected_provider: Option<Provider>,
        prompt: String,
        #[serde(default)]
        attachments: Vec<SendAttachment>,
        #[serde(default)]
        steer: bool,
        expected_turn_id: Option<String>,
        #[serde(default)]
        clear_queue: bool,
    },
    AiSideChatStop {
        parent_id: String,
        conversation_id: String,
    },
    AiSessionRows {
        conversation_id: String,
        #[serde(default)]
        after: Option<u64>,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// One row in full: `{row}`.
    AiSessionRow {
        conversation_id: String,
        id: u64,
    },
    /// Opens the folder that holds a file of a session in the file
    /// explorer (docs/CEF_R5B_OUTPUTS.md, 2). `path` is relative to the
    /// session folder and must be one the file route would serve.
    AiSessionReveal {
        conversation_id: String,
        path: String,
    },
    /// Puts one plain file of `artifacts/` of the conversation open on the
    /// screen on the Windows clipboard as a file object (`CF_HDROP`, one
    /// path, copy), on the click of the user (src/shell_core/file_clipboard.rs).
    /// The file is never opened or run and nothing goes to the model.
    AiSessionCopyFile {
        conversation_id: String,
        path: String,
    },
    /// Shows the Windows app chooser for one supported file of the shown session.
    AiSessionOpenWith {
        conversation_id: String,
        path: String,
    },
    /// One folder of `artifacts/` of a session for the "대화 파일" panel,
    /// read only and for the screen alone (src/session_artifacts.rs): `path`
    /// is `artifacts` or a folder below it. Answers
    /// `{listing: {path, entries: [{name, kind, size?}], more, scan_capped}}`.
    /// `after_kind` (`folder`|`file`) with `after_name` asks for the entries
    /// that come after that one in the listing order (the "더 보기" page);
    /// both absent is the first page.
    AiSessionArtifacts {
        conversation_id: String,
        path: String,
        #[serde(default)]
        after_kind: Option<String>,
        #[serde(default)]
        after_name: Option<String>,
    },
    /// Gives one plain file or folder of `artifacts/` a new name in its parent
    /// (src/session_artifacts.rs): only on the click of the user, never over
    /// another file, and nothing else (no record, no tool) changes. Answers
    /// `{renamed: {path, name}}`.
    AiSessionArtifactRename {
        conversation_id: String,
        path: String,
        name: String,
        #[serde(default)]
        entry_kind: crate::session_artifacts::EntryKind,
    },
    /// Moves an artifact into an existing folder of the open conversation.
    /// Answers `{moved: {path, name}}`.
    AiSessionArtifactMove {
        conversation_id: String,
        path: String,
        destination: String,
        entry_kind: crate::session_artifacts::EntryKind,
    },
    /// Puts a file the user chose into the folder `path` (`artifacts` or a
    /// folder below it) the panel shows (src/session_artifacts.rs): only on
    /// the click of the user, at most 1 MiB, never over another file or
    /// folder. The file is not attached to a message and nothing goes to the
    /// model. Answers `{added: {path, name, size}}`.
    AiSessionArtifactAdd {
        conversation_id: String,
        path: String,
        name: String,
        data_base64: String,
    },
    /// Makes one empty folder `name` directly in the folder `path` the panel
    /// shows (src/session_artifacts.rs): only on the click of the user, never
    /// over a file or folder, nothing goes to the model. Answers
    /// `{created: {path, name}}`.
    AiSessionArtifactCreateFolder {
        conversation_id: String,
        path: String,
        name: String,
    },
    /// Moves one plain file of `artifacts/` the panel lists into the private,
    /// reversible trash of the session (src/session_artifacts/trash.rs):
    /// only on the confirmed click of the user; the content is kept whole.
    /// Answers `{trashed: {id, path, name, size}}`.
    AiSessionArtifactTrash {
        conversation_id: String,
        path: String,
    },
    /// The files in the trash of the open session, newest first (ties by id),
    /// 200 at a time. Answers
    /// `{trash: {items: [{id, path, name, size, trashed_at}], more, scan_capped}}`.
    /// `after_trashed_at` with `after_id` (the last item the screen has) asks
    /// for the page after it; both absent is the first page.
    AiSessionArtifactTrashList {
        conversation_id: String,
        #[serde(default)]
        after_trashed_at: Option<u64>,
        #[serde(default)]
        after_id: Option<String>,
    },
    /// Puts the item `id` of the trash back at its old path, never over a
    /// file or folder that has the name now. Answers `{restored: {path, name}}`.
    /// With `new_name` (one file name) it comes back into the same folder under
    /// that name instead; `restored.path` is then the path it really has.
    AiSessionArtifactRestore {
        conversation_id: String,
        id: String,
        #[serde(default)]
        new_name: Option<String>,
    },
    /// Permanently deletes one item from the open conversation's private
    /// trash. Answers `{purged: {id, path, name}}`.
    AiSessionArtifactPurge {
        conversation_id: String,
        id: String,
    },
    /// Sends text to an existing ordinary conversation or queues a follow-up there.
    AiSessionSendMessage {
        conversation_id: String,
        text: String,
    },
    /// Goes on without a new message after an error or a stop.
    AiSessionContinue {
        conversation_id: String,
    },
    /// Edits a message of the user in place (docs/CEF_R9_SESSIONS.md, 1):
    /// the turn of the message and everything after it is replaced by the
    /// message with the new text, and the session goes on from it. Answers
    /// `{row_id, transcript_revision, removed_turns}`.
    AiSessionEditMessage {
        conversation_id: String,
        row_id: u64,
        text: String,
    },
    /// Branches a conversation from one of its answers
    /// (docs/CEF_R9_SESSIONS.md, 2): a new conversation with the rows up to
    /// and including that answer, shown from then on. Answers
    /// `{conversation_id}`, the new one.
    AiSessionBranch {
        conversation_id: String,
        row_id: u64,
    },
    /// The private mark of the user on one finished answer of a
    /// conversation: `value` is `helpful` or `improve`, or absent to take
    /// the mark away. It is kept in a file of the session folder for this
    /// screen alone (src/agent_rt/feedback.rs); nothing goes to the model,
    /// a provider or the network. `ai_session_rows` answers `feedback`
    /// (`{"<row id>": value}`) for the answers of its page, and the session
    /// state carries `feedback_revision`, which changes whenever a mark
    /// changed. `answer_at` is the timestamp of the answer row the screen
    /// saw and `seen` the mark it saw on it (absent: none); when either is
    /// out of date nothing is changed. Answers `{row_id, feedback, applied}`:
    /// the mark the answer really has now, and whether the change was made.
    AiSessionFeedback {
        conversation_id: String,
        row_id: u64,
        answer_at: i64,
        #[serde(default)]
        seen: Option<String>,
        #[serde(default)]
        value: Option<String>,
    },
    /// Takes a message out of the follow-up queue of a session
    /// (docs/CEF_CUTOVER.md, 7). `timestamp` is the one `session.queued`
    /// names the message with.
    AiSessionQueueRemove {
        conversation_id: String,
        timestamp: i64,
        #[serde(default)]
        ordinary_only: bool,
    },
    /// Replaces the text of a message that waits in the follow-up queue;
    /// what is attached to it stays.
    AiSessionQueueUpdate {
        conversation_id: String,
        timestamp: i64,
        text: String,
        #[serde(default)]
        ordinary_only: bool,
    },
    /// Takes a message out of the queue and steers it at once, with what
    /// is attached to it (docs/CEF_R9_SESSIONS.md, 3).
    AiSessionQueueSendNow {
        conversation_id: String,
        timestamp: i64,
        #[serde(default)]
        ordinary_only: bool,
    },
    /// Puts a queued message before another one; without
    /// `before_timestamp` (or with `null`) at the end.
    AiSessionQueueMove {
        conversation_id: String,
        timestamp: i64,
        #[serde(default)]
        before_timestamp: Option<i64>,
        #[serde(default)]
        ordinary_only: bool,
    },
    /// Throws away uploaded files that were not sent
    /// (docs/CEF_R5_CONTEXT.md, 9.1). An id nobody knows is passed over.
    AiAttachmentDiscard {
        ids: Vec<String>,
    },
    /// The tabs a message may name: `{tabs: [{target_id, title, url,
    /// active}]}`. Answered when the browser has reported them.
    AiContextTabs {},
    /// The text the user selected in a tab: `{selection: null | {text,
    /// source_kind, chars, truncated}}`.
    AiContextRegion {
        target_id: String,
    },
    AiContextSelection {
        target_id: String,
    },
    /// Opens the folder picker of Windows and answers when the user has
    /// closed it: `{folder: null | {id, name, path}}`
    /// (docs/CEF_R5_CONTEXT.md, 3 and 9.1). The `id` is what `ai_send`
    /// attaches the folder by.
    AiPickFolder {},
    /// Moves the conversations of the old structure into sessions of the
    /// new agent runtime (docs/CEF_CUTOVER.md, 3.4 and 7): the one that is
    /// named, or without an id every conversation that is still in the old
    /// shape. Answered when the move has begun; `ai.migration` says how
    /// far it is and how it ended.
    AiMigrationRetry {
        #[serde(default)]
        id: Option<String>,
    },
}

fn deserialize_expected_active_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    String::deserialize(deserializer).map(Some)
}

/// One attachment of `ai_send` (docs/CEF_R5_CONTEXT.md, 9.1). A file and a
/// folder are named by the id the core gave them; a tab and a selection are
/// what the screen holds.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum SendAttachment {
    File {
        id: String,
    },
    Directory {
        id: String,
    },
    Tab {
        target_id: String,
        #[serde(default)]
        name: String,
        url: String,
        #[serde(default)]
        current: bool,
    },
    Selection {
        /// `text` unless it is said to be a `region`.
        #[serde(default)]
        selection_kind: agent_rt::attachments::SelectionKind,
        /// Without it: `region` for a region, `document` otherwise.
        #[serde(default)]
        source_kind: Option<agent_rt::attachments::SourceKind>,
        #[serde(default)]
        text: String,
        #[serde(default)]
        truncated: bool,
        #[serde(default)]
        comment: Option<String>,
        #[serde(default)]
        element_summary: Option<String>,
        #[serde(default)]
        preview_image: Option<String>,
        #[serde(default)]
        elements: Vec<agent_rt::attachments::RegionElement>,
    },
}

/// The source a command may name: a message of a stored conversation.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum MemorySourceArg {
    Message {
        conversation_id: String,
        message_id: String,
    },
    /// A stored row of an ordinary session (the v1 transcript): a finished
    /// answer (`role` "assistant") or a plain text message of the user
    /// (`role` "user"). The row is checked against the stored rows; the
    /// item keeps it as `message_id` `v1:<row_id>:<row_at>`.
    Row {
        conversation_id: String,
        row_id: u64,
        row_at: i64,
        role: String,
        shown_start: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandError {
    /// Not a known command: not JSON, unknown type or field, or too large.
    BadCommand,
    /// A well-formed command the current state does not allow. `message` is
    /// the Korean text that is also in the state's `ai.error`.
    Rejected { message: String, revision: u64 },
    /// The core has shut down.
    Closed,
}

/// What a command that was carried out reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandDone {
    /// The revision after the command.
    pub revision: u64,
    /// `ai_send` and `ai_session_send_message`: the message was queued (`true`) or sent
    /// at once (`false`).
    pub queued: Option<bool>,
    /// What else the command answers with: a JSON object whose fields
    /// belong next to `ok` and `revision` in the answer (the `ai_mcp_*`
    /// commands: `connection`, `tools`, `server`, `credential_error`, ...).
    pub fields: Option<String>,
}

impl CommandDone {
    /// The answer to the command as a host sends it to the page:
    /// `{"ok":true,"revision":N}`, with `queued` when the command says it
    /// and then the fields of the command's own. A field cannot replace
    /// one of the answer's.
    pub fn to_json(&self) -> String {
        let mut body = format!(r#"{{"ok":true,"revision":{}"#, self.revision);
        if let Some(queued) = self.queued {
            body.push_str(&format!(r#","queued":{queued}"#));
        }
        let fields = self
            .fields
            .as_deref()
            .and_then(|fields| {
                serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(fields).ok()
            })
            .unwrap_or_default();
        for (name, value) in &fields {
            if matches!(name.as_str(), "ok" | "revision" | "queued") {
                continue;
            }
            body.push(',');
            body.push_str(&serde_json::Value::from(name.as_str()).to_string());
            body.push(':');
            body.push_str(&value.to_string());
        }
        body.push('}');
        body
    }
}

/// One published state: `{"ok":true,"revision":N,"ai":{...}}`.
#[derive(Clone, Debug)]
pub struct StateSnapshot {
    pub revision: u64,
    pub json: Arc<str>,
}
