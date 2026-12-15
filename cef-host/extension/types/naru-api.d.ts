// TypeScript definition file for the Naru built-in CEF extension and Rust host bridge.
// Source of truth: cef-host/src/api.rs, shell_core, and agent_rt.
// Endpoint: https://naru-api.localhost/ (Zero-TCP scheme bridge).

/* =========================================================================
 * 1. Basic Enums and Literals
 * ========================================================================= */

export type Provider = "openai-codex" | "claude-code" | "openai-api" | "anthropic-api" | "gemini-api" | "local-openai";

export type AgentMode = "off" | "read" | "navigate" | "act" | "repl";

export type PermissionMode = "read_only" | "ask" | "full_access";

export type ThinkingLevel = "off" | "low" | "medium" | "high";

export type RememberChoice = "once" | "run" | "site";

export type SessionStatus = "idle" | "running" | "paused" | "error" | "done" | "interrupted";

export type SuspensionKind = "approval" | "action-confirmation" | "ask-user-question";

/* =========================================================================
 * 2. Shell Commands & CommandPlan (POST /v1/command, POST /v1/terminal)
 * ========================================================================= */

export interface SendAttachment {
  name: string;
  mime_type: string;
  size: number;
  kind?: string;
  id?: string;
  [key: string]: unknown;
}

export interface AiStatus {
  type: "ai_status";
}

export interface AiConnect {
  type: "ai_connect";
  provider: Provider;
}

export interface AiCancelLogin {
  type: "ai_cancel_login";
}

export interface AiDisconnect {
  type: "ai_disconnect";
  provider: Provider;
}

export interface AiByokSave {
  type: "ai_byok_save";
  provider: Provider;
  api_key?: string;
  base_url?: string | null;
  models?: string[];
  replace_models?: boolean;
}

export interface AiByokTest {
  type: "ai_byok_test";
  provider: Provider;
}

export interface AiSelect {
  type: "ai_select";
  provider: Provider;
  model: string;
}

export interface AiDefaultModelGet {
  type: "ai_default_model_get";
  mode?: never;
  provider?: never;
  model?: never;
}

export type AiDefaultModelSet = { type: "ai_default_model_set" } & (
  | { mode: "auto"; provider?: never; model?: never }
  | { mode: "fixed"; provider: Provider; model: string }
);

type AiDefaultModelPlan = AiDefaultModelGet | AiDefaultModelSet;

export interface AiSend {
  type: "ai_send";
  provider: Provider;
  model: string;
  prompt: string;
  expected_active_id?: string | null;
  steer?: boolean;
  expected_turn_id?: string | null;
  clear_queue?: boolean;
  permission_mode?: PermissionMode | null;
  final_confirm?: boolean | null;
  attachments?: SendAttachment[];
}

export interface AiCancel {
  type: "ai_cancel";
}

export interface AiStopConversation {
  type: "ai_stop_conversation";
  id: string;
}

export interface AiAgentMode {
  type: "ai_agent_mode";
  enabled: boolean;
  mode?: AgentMode;
}

export interface AiAgentApproval {
  type: "ai_agent_approval";
  run_id: string;
  call_id: string;
  approval_id: string;
  allow: boolean;
  remember?: RememberChoice;
}

export interface AiHistoryResult {
  type: "ai_history_result";
  id: string;
  results?: Array<Record<string, unknown>> | null;
  error?: string | null;
}

export interface AiNoticeResult {
  type: "ai_notice_result";
  id: string;
  shown: boolean;
  reason?: string | null;
}

export interface AiSitePermissionSet {
  type: "ai_site_permission_set";
  origin: string;
  tool: string;
  rule: string;
}

export interface AiSitePermissionClear {
  type: "ai_site_permission_clear";
}

export interface AiAgentRunGrantsClear {
  type: "ai_agent_run_grants_clear";
}

export interface AiReadPage {
  type: "ai_read_page";
}

export interface AiAttachTabs {
  type: "ai_attach_tabs";
  tab_ids: number[];
}

export interface AiAttachSelection {
  type: "ai_attach_selection";
}

export interface AiDetachContext {
  type: "ai_detach_context";
  index: number;
}

export interface AiClearContext {
  type: "ai_clear_context";
}

export interface AiListTabs {
  type: "ai_list_tabs";
}

export interface AiClearConversation {
  type: "ai_clear_conversation";
}

export interface AiNewConversation {
  type: "ai_new_conversation";
  provider?: Provider;
  model?: string;
  title?: string;
}

export interface AiSelectConversation {
  type: "ai_select_conversation";
  id: string;
}

export interface AiConversationRead {
  type: "ai_conversation_read";
  id: string;
}

export interface AiRenameConversation {
  type: "ai_rename_conversation";
  id: string;
  title: string;
}

export interface AiArchiveConversation {
  type: "ai_archive_conversation";
  id: string;
  archived: boolean;
}

export interface AiPinConversationSummary {
  type: "ai_pin_conversation_summary";
  id: string;
  summary?: string | null;
}

export interface AiConversationMemoryOff {
  type: "ai_conversation_memory_off";
  id: string;
  memory_off: boolean;
}

export interface AiDeleteConversation {
  type: "ai_delete_conversation";
  id: string;
}

export interface AiAssignProject {
  type: "ai_assign_project";
  id: string;
  project_id?: string | null;
}

export interface AiSearchConversations {
  type: "ai_search_conversations";
  query: string;
}

export interface AiCreateProject {
  type: "ai_create_project";
  name: string;
  instructions?: string;
}

export interface AiUpdateProject {
  type: "ai_update_project";
  id: string;
  name: string;
  instructions?: string;
}

export interface AiDeleteProject {
  type: "ai_delete_project";
  id: string;
}

export interface AiProjectFileAdd {
  type: "ai_project_file_add";
  project_id: string;
  name: string;
  text: string;
}

export interface AiProjectFileRemove {
  type: "ai_project_file_remove";
  project_id: string;
  name: string;
}

export interface AiSetProjectFolder {
  type: "ai_set_project_folder";
  project_id: string;
  path: string;
}

export interface AiOpenProjectFolder {
  type: "ai_open_project_folder";
  project_id: string;
}

export interface AiProjectFolderAttachment {
  type: "ai_project_folder_attachment";
  project_id: string;
  enabled: boolean;
}

export interface AiProjectFileView {
  type: "ai_project_file_view";
  project_id: string;
  name: string;
}

export interface AiProjectFileReplace {
  type: "ai_project_file_replace";
  project_id: string;
  name: string;
  text: string;
}

export interface AiArchiveProject {
  type: "ai_archive_project";
  project_id: string;
  archived: boolean;
}

export interface AiSetProjectAppearance {
  type: "ai_set_project_appearance";
  project_id: string;
  appearance: Record<string, unknown>;
}

export interface AiSessionSendMessage {
  type: "ai_session_send_message";
  conversation_id: string;
  text: string;
  attachments?: unknown[];
  steer?: boolean;
  expected_turn_id?: string | null;
}

export interface AiSessionResolve {
  type: "ai_session_resolve";
  conversation_id: string;
  suspension_id: string;
  response: unknown;
}

export interface AiSessionRows {
  type: "ai_session_rows";
  conversation_id: string;
  since_row_id?: number;
  limit?: number;
}

export interface AiMcpServers {
  type: "ai_mcp_servers";
}

export interface AiMcpTools {
  type: "ai_mcp_tools";
  server?: string;
}

export interface AiMcpCall {
  type: "ai_mcp_call";
  server: string;
  tool: string;
  args: Record<string, unknown>;
}

export interface AiMcpToggle {
  type: "ai_mcp_toggle";
  server: string;
  enabled: boolean;
}

export interface TerminalOpen {
  type: "terminal_open";
  project_id?: string;
  path?: string;
}

export interface NaruDeviceRequest {
  type: "naru_device_request";
  token?: string;
  operation?: string;
  action?: string;
  [key: string]: unknown;
}

export type NaruRemoteExecutorRequest =
  | {
      type: "naru_remote_executor";
      action: "stage";
      command_id: string;
      claim_id: string;
      sender_device_label: string;
      payload: Record<string, unknown>;
      lease_remaining_secs?: number;
    }
  | {
      type: "naru_remote_executor";
      action: "cancel";
      command_id: string;
    }
  | {
      type: "naru_remote_executor";
      action: "resolve";
      command_id: string;
      claim_id: string;
      approval_nonce: string;
      allow: boolean;
    }
  | {
      type: "naru_remote_executor";
      action: "status";
      command_id: string;
    };

export interface RemoteApprovalCardDto {
  command_id: string;
  claim_id: string;
  sender_device_label: string;
  target_profile_id: string | null;
  active_profile_id: string | null;
  profile_mismatch: boolean;
  kind: "device_info" | "count_text" | "share_link" | "open_url" | "run_prompt";
  full_text_or_url: string;
  lease_remaining_secs: number;
  lease_expires_at_ms: number;
  approval_nonce?: string;
}

export interface NaruBookmarkOutbox {
  type: "naru_bookmark_outbox";
  action: string;
  [key: string]: unknown;
}

export interface NaruSyncCredential {
  type: "naru_sync_credential";
  [key: string]: unknown;
}

export interface NaruAutoSync {
  type: "naru_auto_sync";
  [key: string]: unknown;
}

// Preserve dynamic command names while checking the default-model commands
// against their declared payloads when the name is statically known.
type OtherCommandPlan<Name extends string> =
  { type: Name; [key: string]: unknown } &
  (string extends Name ? unknown
    : Extract<AiDefaultModelPlan["type"], Name> extends never ? unknown : never);

export type CommandPlan<Name extends string = string> =
  | AiStatus
  | AiConnect
  | AiCancelLogin
  | AiDisconnect
  | AiByokSave
  | AiByokTest
  | AiSelect
  | AiDefaultModelPlan
  | AiSend
  | AiCancel
  | AiStopConversation
  | AiAgentMode
  | AiAgentApproval
  | AiHistoryResult
  | AiNoticeResult
  | AiSitePermissionSet
  | AiSitePermissionClear
  | AiAgentRunGrantsClear
  | AiReadPage
  | AiAttachTabs
  | AiAttachSelection
  | AiDetachContext
  | AiClearContext
  | AiListTabs
  | AiClearConversation
  | AiNewConversation
  | AiSelectConversation
  | AiConversationRead
  | AiRenameConversation
  | AiArchiveConversation
  | AiPinConversationSummary
  | AiConversationMemoryOff
  | AiDeleteConversation
  | AiAssignProject
  | AiSearchConversations
  | AiCreateProject
  | AiUpdateProject
  | AiDeleteProject
  | AiProjectFileAdd
  | AiProjectFileRemove
  | AiSetProjectFolder
  | AiOpenProjectFolder
  | AiProjectFolderAttachment
  | AiProjectFileView
  | AiProjectFileReplace
  | AiArchiveProject
  | AiSetProjectAppearance
  | AiSessionSendMessage
  | AiSessionResolve
  | AiSessionRows
  | AiMcpServers
  | AiMcpTools
  | AiMcpCall
  | AiMcpToggle
  | TerminalOpen
  | NaruDeviceRequest
  | NaruRemoteExecutorRequest
  | NaruBookmarkOutbox
  | NaruSyncCredential
  | NaruAutoSync
  | OtherCommandPlan<Name>;

export interface CommandReply {
  ok: boolean;
  revision: number | null;
  queued?: boolean;
  error?: string;
  [field: string]: unknown;
}

export type AiDefaultModelReply = CommandReply & (
  | ({ ok: true; effective_provider: Provider | null; effective_model: string | null; unavailable: boolean } & (
    | { mode: "auto"; provider: null; model: null }
    | { mode: "fixed"; provider: Provider; model: string }
  ))
  | { ok: false; error: string }
);

/* =========================================================================
 * 3. Workspace & WorkspaceSnapshot (GET /v1/state)
 * ========================================================================= */

export interface ProjectItem {
  id: string;
  name: string;
  instructions: string;
  created_at?: number;
  updated_at?: number;
}

export interface ConversationSummary {
  id: string;
  title: string;
  project_id?: string | null;
  provider: string;
  model: string;
  archived: boolean;
  created_at: number;
  updated_at: number;
  read_at?: number | null;
  pinned_summary?: string | null;
  runtime?: string | null;
  session_dir?: string | null;
  memory_off?: boolean;
  unread?: boolean;
}

export interface ArchivedConversationSummary {
  id: string;
  title: string;
  project_id: string | null;
  routine_home: string | null;
}

export interface AiModel {
  id: string;
  name: string;
  reasoning_levels?: string[];
  default_reasoning_level?: string | null;
  fast_tier?: boolean | null;
  thinking_levels?: string[];
  default_thinking_level?: string | null;
  supports_fast_mode?: boolean;
}

export interface ProviderStatus {
  provider: Provider;
  available: boolean;
  connected: boolean;
  verified?: boolean;
  account?: string | null;
  detail: string;
  custom_models?: string[];
  models?: AiModel[];
  testing?: boolean;
}

export interface WorkspaceAiState {
  workspace: {
    archived_conversations: ArchivedConversationSummary[];
    [key: string]: unknown;
  };
  version?: number;
  active_id?: string | null;
  providers?: ProviderStatus[];
  models?: AiModel[];
  conversations?: ConversationSummary[];
  projects?: ProjectItem[];
  error?: string | null;
  sessions?: Record<string, SessionSummary>;
  [key: string]: unknown;
}

export interface WorkspaceSnapshot {
  ok: boolean;
  revision: number;
  ai?: WorkspaceAiState;
}

/* =========================================================================
 * 4. SessionSummary & Suspension (agent_rt)
 * ========================================================================= */

export interface LiveMessage {
  text?: string;
  turn_id?: string;
  [key: string]: unknown;
}

export interface TodoItem {
  id: string;
  text: string;
  done: boolean;
}

export interface QueuedView {
  id: string;
  text: string;
  created_at_ms: number;
}

export interface SteeringView {
  id: string;
  text: string;
  turn_id: string;
}

export interface RetryInfo {
  can_retry: boolean;
  reason?: string;
}

export interface SubagentSummary {
  id: string;
  status: string;
  brief?: string;
}

export interface SuspensionRaw {
  id: string;
  kind: SuspensionKind;
  tool_call_id: string;
  server_slug?: string;
  original_tool_name?: string;
  digest?: string;
  request?: Record<string, unknown> | null;
  can_allow?: boolean;
  can_remember?: boolean;
  title?: string;
  message?: string;
  artifact?: Record<string, unknown> | null;
  questions?: Array<{
    question: string;
    header?: string;
    multiple?: boolean;
    options: Array<{ label: string; description?: string }>;
  }>;
  resolved_at_ms?: number | null;
  expires_at_ms?: number | null;
  response?: unknown;
}

export interface SessionSummary {
  id: string;
  status: SessionStatus;
  permission_mode: PermissionMode;
  final_confirm: boolean;
  session_seq?: number;
  thinking_level?: ThinkingLevel | null;
  fast_mode?: boolean | null;
  effective_thinking_level?: ThinkingLevel | null;
  suspension?: SuspensionRaw | null;
  run_id?: string | null;
  last_row_id?: number | null;
  live?: LiveMessage | null;
  todos?: TodoItem[];
  queued?: QueuedView[];
  steering?: SteeringView[];
  open_turn_id?: string | null;
  queue_paused: boolean;
  retry?: RetryInfo | null;
  error?: string | null;
  transcript_revision: number;
  feedback_revision: number;
  subagents?: SubagentSummary[];
}

export type AcceptedStarted = { Started: { run_id: string; turn_id: string } };
export type Accepted =
  | AcceptedStarted
  | "Queued"
  | "Steering"
  | "NotRunning"
  | "running"
  | "queued"
  | "wait"
  | string;

export interface RowsPage {
  rows: Array<Record<string, unknown>>;
  more?: boolean;
  has_more?: boolean;
  next_row_id?: number | null;
  feedback?: Record<string, string> | unknown;
}

export interface IntakeAck {
  accepted: Accepted;
  intake_id: string;
  session_seq: number;
  last_row_id?: number | null;
  transcript_revision: number;
}

export interface ResyncSnapshot {
  summary: SessionSummary;
  session_seq: number;
  rows: RowsPage;
  full_reset: boolean;
}

export interface SuspensionCardApproval {
  id: string;
  kind: "approval";
  toolCallId: string;
  canAllow: boolean;
  canRemember: boolean;
  expires_at_ms?: number | null;
  expiresAtMs?: number | null;
  request: {
    tool?: string;
    action?: string;
    origin?: string;
    url?: string;
    title?: string;
    subagent?: Record<string, unknown> | null;
    server_slug?: string;
    original_tool_name?: string;
    digest?: string;
    [key: string]: unknown;
  };
}

export interface SuspensionCardActionConfirmation {
  id: string;
  kind: "action-confirmation";
  toolCallId: string;
  title: string;
  message: string;
  artifact?: Record<string, unknown> | null;
}

export interface SuspensionCardAskUserQuestion {
  id: string;
  kind: "ask-user-question";
  toolCallId: string;
  questions: Array<{
    question: string;
    header: string;
    multiple: boolean;
    options: Array<{ label: string; description: string }>;
  }>;
}

export type SuspensionCard =
  | SuspensionCardApproval
  | SuspensionCardActionConfirmation
  | SuspensionCardAskUserQuestion;

/* =========================================================================
 * 5. ContextActivity (POST /v1/context-activity, POST /v1/context-activity-worker)
 * ========================================================================= */

export interface ActivityDayItem {
  day: number;
  domains: Record<string, number>;
  apps: Record<string, number>;
}

export interface ActivityView {
  enabled: boolean;
  collecting: boolean;
  busy: boolean;
  revision: string;
  domains: string[];
  apps: string[];
  retention_days: number;
  days: ActivityDayItem[];
  ocr_enabled?: boolean;
  ocr_available?: boolean;
  ocr_snippet_count?: number;
  error?: string | null;
}

export type ActivitySettingsRequest =
  | { op?: "view" }
  | {
      op: "configure";
      revision: string;
      domains: string[];
      apps: string[];
      retention_days: number;
    }
  | { op: "set_enabled"; revision: string; enabled: boolean }
  | { op: "set_ocr_enabled"; revision: string; enabled: boolean }
  | { op: "delete"; revision: string; range: "today" | "week" | "all" }
  | { op: "delete_ocr"; revision: string };

export type ActivityWorkerRequest =
  | { op: "policy" }
  | { op: "observe"; revision: string; domain: string };

export interface ActivityWorkerPolicyReply {
  collecting: boolean;
  revision: string;
  domains: string[];
}

/* =========================================================================
 * 6. Startup (POST /v1/startup-settings, POST /v1/startup-pages)
 * ========================================================================= */

export type StartupSettingsRequest =
  | { op: "view" }
  | { op: "filter_pages"; pages: string[] }
  | { op: "set_mode"; expected: number; mode: 1 | 4 | 5 }
  | { op: "set_pages"; expected: string[]; pages: string[] };

export interface StartupSettingsReply {
  ok: boolean;
  mode?: number;
  pages?: string[];
  can_set_mode?: boolean;
  can_set_pages?: boolean;
  urls?: Array<string | null>;
  error?: string;
}

export interface StartupPagesReply {
  pages: string[];
}

/* =========================================================================
 * 7. DefaultApps (POST /v1/default-apps)
 * ========================================================================= */

export interface DefaultAppsRequest {
  action: "open";
}

export interface DefaultAppsReply {
  ok: boolean;
  action?: "open";
  error?: string;
}

/* =========================================================================
 * 8. Profiles (POST /v1/profiles)
 * ========================================================================= */

export type ProfileRequest =
  | { action: "list" }
  | { action: "create"; name: string }
  | { action: "open"; id: string }
  | { action: "rename"; id: string; name: string }
  | { action: "set_windows_open"; id: string }
  | { action: "reset_windows_open" };

export interface ProfileItem {
  id: string;
  name: string;
  default: boolean;
  current: boolean;
}

export interface WindowsOpenInfo {
  id: string;
  state: "default" | "chosen" | "fallback";
  applies: boolean;
}

export interface ProfileReply {
  ok: boolean;
  profiles?: ProfileItem[];
  current?: string;
  windows_open?: WindowsOpenInfo;
  created_id?: string;
  error?: string;
}

/* =========================================================================
 * 8b. BrowserImport (POST /v1/browser-import)
 * ========================================================================= */

export type BrowserImportPermissionKind =
  | "notifications"
  | "camera"
  | "microphone"
  | "geolocation"
  | "clipboard";

export type BrowserImportPermissionDecision = "allow" | "block";

export interface BrowserImportPermissionSelection {
  origin: string;
  permission: BrowserImportPermissionKind;
  decision: BrowserImportPermissionDecision;
}

export type BrowserImportRequest =
  | { op: "list" }
  | { op: "read_bookmarks"; profile: string; id: string }
  | { op: "read_history"; profile: string }
  | { op: "read_permissions"; profile: string }
  | { op: "apply_permissions"; profile: string; rules: BrowserImportPermissionSelection[] };

export interface BrowserImportProfileBookmark {
  id: string;
  label: string;
  kind: "chromium" | "firefox" | string;
}

export interface BrowserImportProfile {
  id: string;
  label: string;
  bookmarks: BrowserImportProfileBookmark[];
  history: boolean;
  permissions: boolean;
}

export interface BrowserImportPermissionRule extends BrowserImportPermissionSelection {
  already_exists?: boolean;
}

export interface BrowserImportPermissionStats {
  skipped_invalid_origin: number;
  skipped_unsupported_setting: number;
  skipped_non_whitelisted_types: number;
  skipped_scoped_or_expired: number;
  skipped_over_limit: number;
}

export interface BrowserImportEncryptedSkipped {
  v20_count: number;
  other_encrypted_count: number;
  total_skipped: number;
  locked_stores: number;
  notice: string | null;
}

export interface BrowserImportReply {
  ok: boolean;
  profiles?: BrowserImportProfile[];
  truncated?: boolean;
  rules?: BrowserImportPermissionRule[];
  stats?: BrowserImportPermissionStats;
  encrypted_skipped?: BrowserImportEncryptedSkipped;
  applied?: boolean;
  added?: number;
  skipped_existing?: number;
  error?: string;
}

/* =========================================================================
 * 9. Additional API Routes & Replies
 * ========================================================================= */

export interface PingReply {
  ok: boolean;
  name: string;
  version: string;
  profile: string;
  fresh_profile: boolean;
  time_ms: number;
}

export interface ReadyReply {
  ok: boolean;
}

export interface AttachmentInfo {
  id: string;
  name: string;
  mime_type: string;
  size: number;
  kind?: string;
  [key: string]: unknown;
}

export interface AttachFileReply {
  ok: boolean;
  error?: string;
  attachment?: AttachmentInfo;
}

export interface SessionArtifactReply {
  ok: boolean;
  error?: string;
}

export interface ProjectDocumentPreviewReply {
  ok: boolean;
  error?: string;
  text?: string;
}

export interface SessionFileTextReply {
  ok: boolean;
  text?: string;
  error?: string;
}

export interface UpdateCheckRequest {
  action: "status" | "check";
}

export interface UpdateCheckReply {
  ok: boolean;
  status?: "configured" | "unconfigured" | "up_to_date" | "update_available" | string;
  currentVersion?: string;
  latestVersion?: string;
  channel?: "stable" | "beta" | string;
  publishedAt?: string;
  msiBytes?: number;
  releaseNotesUrl?: string | null;
  configured?: boolean;
  updateAvailable?: boolean;
  error?: string;
}

export type DiagnosticCheckStatus = "pass" | "warn" | "fail";

export interface DiagnosticCheckDto {
  id: string;
  label: string;
  status: DiagnosticCheckStatus;
  detail: string;
}

export interface DiagnosticsReportReply {
  ok: boolean;
  overall?: DiagnosticCheckStatus;
  version?: string;
  checked_at_ms?: number;
  checks?: DiagnosticCheckDto[];
  error?: string;
}

export interface NaruUpdateCheckPanel {
  el: HTMLElement;
  ready: Promise<UpdateCheckReply | null>;
  refreshStatus(): Promise<UpdateCheckReply | null>;
  checkNow(): Promise<UpdateCheckReply | null>;
  destroy(): void;
}

export interface NaruUpdateCheckApi {
  createPanel(env?: unknown): NaruUpdateCheckPanel;
  create(env?: unknown): NaruUpdateCheckPanel;
  isSafeReleaseNotesUrl(raw: unknown): boolean;
  formatBytes(bytes: unknown): string;
}

export interface NaruDiagnosticsPanel {
  el: HTMLElement;
  run(): Promise<DiagnosticsReportReply | null>;
  getLastReport(): DiagnosticsReportReply | null;
}

export interface NaruDiagnosticsApi {
  createPanel(env?: unknown): NaruDiagnosticsPanel;
}

/* =========================================================================
 * 10. HostApi & naruApi Bridge Definition
 * ========================================================================= */

export interface RoutedInboundNotice {
  channel_id: string;
  reply_id: string;
  project_id?: string | null;
  session_id?: string | null;
  routed_at_unix: number;
}

export interface ChannelsReply {
  ok: boolean;
  error?: string;
  webhooks?: Array<Record<string, unknown>>;
  channels?: Array<Record<string, unknown>>;
  pendingReplies?: Array<Record<string, unknown>>;
  seenDeliveryCount?: number;
  workerStatus?: Record<string, unknown>;
  routedNotices?: RoutedInboundNotice[];
  ready?: boolean;
  pluginVersion?: string;
}

export interface WorkspaceSessionSummary {
  id: string;
  name: string;
  created_at_unix: number;
  updated_at_unix: number;
  tab_count: number;
  group_count: number;
}

export interface WorkspaceSessionsReply {
  ok: boolean;
  error?: string;
  sessions?: WorkspaceSessionSummary[];
  status?: string;
  restoredTabs?: number;
  mode?: string;
}

export interface ReaderModeDocument {
  title?: string;
  source_url?: string;
  site_name?: string;
  byline?: string;
  reading_time_mins?: number;
  truncated?: boolean;
  blocks?: Array<{ kind: string; text?: string; level?: number; ordered?: boolean; items?: string[] }>;
}

export interface ReaderModeReply {
  ok: boolean;
  error?: string;
  active?: boolean;
  isPrivate?: boolean;
  document?: ReaderModeDocument | null;
}

export interface ResearchCompareSourceInput {
  id: string;
  kind: "web_tab" | "pdf_document" | "reader_extract";
  title: string;
  url: string;
  content_text: string;
  page_label?: string | null;
  is_private?: boolean;
  truncated?: boolean;
}

export interface ResearchCompareRequest {
  action: "list_tabs" | "preview" | "compare";
  question?: string | null;
  topics?: string[] | null;
  sources?: ResearchCompareSourceInput[];
}

export interface SelectionPromptItem {
  seq: number;
  kind: string;
  prompt: string;
  source_title: string;
  source_url: string;
}

export interface SelectionPromptReply {
  ok: boolean;
  error?: string;
  pending?: SelectionPromptItem | null;
  consumed?: boolean;
}

export interface AudibleSyncRequest {
  urls: string[];
}

export interface LoginSaveHint {
  tab_id: number;
  origin: string;
  mode: "add" | "replace";
  entry_name: string;
  username_label?: string | null;
}

export interface DekTransferReply {
  ok: boolean;
  error?: string;
  cancelled?: boolean;
  imported?: boolean;
  keyGenerationId?: string;
  sasCode?: string;
  envelope?: Record<string, unknown>;
}

export interface WorkspaceSyncReply {
  ok: boolean;
  error?: string;
  exists?: boolean;
  objectId?: string;
  version?: number;
  added?: number;
  updated?: number;
  conflictsPreserved?: number;
}

export interface PasskeyTabContextReply {
  ok: boolean;
  supported: boolean;
  origin: string;
  rpId: string;
  title?: string;
  reason?: string;
  error?: string;
}

export interface RelayWebAuthnCreateReply {
  ok: boolean;
  error?: string;
  operation?: "create" | string;
  verified_origin?: string;
  verified_rp_id?: string;
  credential_id_b64url?: string;
  client_data_json_b64url?: string;
  attestation_object_b64url?: string;
  authenticator_data_b64url?: string;
  format_type?: string;
  resident_key?: boolean | null;
  used_transport?: number | null;
  passkey?: Record<string, unknown>;
}

export interface RelayWebAuthnGetReply {
  ok: boolean;
  error?: string;
  operation?: "get" | string;
  verified_origin?: string;
  verified_rp_id?: string;
  credential_id_b64url?: string;
  client_data_json_b64url?: string;
  authenticator_data_b64url?: string;
  signature_b64url?: string;
  user_handle_b64url?: string | null;
  used_transport?: number | null;
}

export interface CustomModelPricing {
  provider?: string;
  model?: string;
  input: number;
  output: number;
  cacheRead?: number;
  cacheWrite?: number;
  cache_read?: number;
  cache_write?: number;
}

export interface UsageAnalyticsProviderModelRow {
  provider: string;
  model: string;
  input: number;
  output: number;
  cache_read: number;
  cache_write: number;
  total_tokens: number;
  cache_hit_rate: number | null;
  estimated_cost_usd: number | null;
  estimated_cache_savings_usd: number | null;
  pricing_status: "local" | "subscription" | "priced" | "unknown";
}

export interface UsageAnalyticsSummary {
  totalInput: number;
  totalOutput: number;
  totalCacheRead: number;
  totalCacheWrite: number;
  totalReportedTokens: number;
  cacheHitRate: number | null;
  estimatedCostUsd: number | null;
  estimatedCacheSavingsUsd: number | null;
  unpricedRowCount: number;
  byProviderModel: UsageAnalyticsProviderModelRow[];
}

export interface ResearchCompareCitationJump {
  url: string;
  jumpUrl: string | null;
  pageNumber: number | null;
  sourceId: string;
  kind: string;
  title: string;
}

export interface ResearchComparePreviewReply {
  ok: boolean;
  error?: string;
  preview?: {
    total_submitted: number;
    included_count: number;
    excluded_count: number;
    items: Array<{
      source_id: string;
      original_id: string;
      kind: string;
      title: string;
      citation_url: string;
      included: boolean;
      excluded_reason?: string | null;
      char_count: number;
      truncated: boolean;
      page_label?: string | null;
    }>;
  };
}

export interface ResearchCompareReply {
  ok: boolean;
  error?: string;
  question?: string | null;
  report?: {
    preview: NonNullable<ResearchComparePreviewReply["preview"]>;
    rows: Array<{
      topic: string;
      claims: Array<{
        source_id: string;
        citation_label: string;
        citation_url: string;
        excerpt: string;
        normalized_metrics: string[];
      }>;
      conflict: boolean;
      status: "verified" | "conflict" | "unverified";
      summary: string;
    }>;
    warnings: string[];
    markdown: string;
    csv: string;
  };
}

export interface FillFocusedFieldReply {
  ok: boolean;
  filled: boolean;
  decision: string;
  rejectReason: string | null;
  userReason?: string | null;
  vaultLocked: boolean;
}

export interface VaultSyncStatusReply {
  ok: boolean;
  error?: string;
  enrolled?: boolean;
  masterLockEnabled?: boolean;
  objectId?: string;
  accountId?: string;
  endpoint?: string;
  lastVersion?: number;
  requiresSharedDek?: boolean;
  dekRecoveryGuidance?: string;
}

export type SettingsPageTarget =
  | "bookmark_transfer" | "browser_import" | "profile_cli" | "conversation" | "history_view" | "history_clear" | "startup_settings";
export type SitePermission = "notifications" | "camera" | "microphone" | "geolocation" | "clipboard";
export type SitePermissionDecision = "allow" | "block" | "ask";
export interface SitePermissionChange {
  origin: string;
  permission: SitePermission;
  decision: SitePermissionDecision;
}
export interface SitePermissionRule extends SitePermissionChange {
  decision: Exclude<SitePermissionDecision, "ask">;
  updated_at_ms: number;
}
export type SettingsPreferenceSupport = "supported" | "managed" | "unsupported";
export interface HostNavigationTarget {
  window_id: number;
  tab_id: number;
  url: string;
}
export interface NewtabNavigateRequest {
  input: string;
  disposition: "current" | "beside";
}
export type NewtabNavigateReply = ({ ok: true } & HostNavigationTarget) | { ok: false; error: string };
export interface ManagedExtension {
  id: string;
  name: string;
  version: string;
  source: "cws" | "crx_file" | "unpacked";
  enabled: boolean;
  pinned: boolean;
  description?: string;
  popup_path?: string | null;
  user_shortcut: string;
  supports_action_shortcut: boolean;
}
export type ExtensionsReply =
  | { ok: true; cws_url: string; extensions: ManagedExtension[]; restart_required_note: string; up_to_date: boolean }
  | { ok: false; error: string; status?: number };

export type SettingsControlRequest =
  | { op: "open_page"; target: SettingsPageTarget }
  | { op: "get_default_zoom" | "get_default_font_size" | "list_site_permissions" }
  | { op: "set_default_zoom"; percent: number }
  | { op: "set_default_font_size"; px: number }
  | ({ op: "set_site_permission" } & SitePermissionChange)
  | { op: "get_all" | "get_language_settings" | "get_cookie_policy" | "get_developer_settings" | "get_mini_popup" }
  | { op: "set_screenshot_enabled" | "set_sidebar_bookmarks" | "set_save_sessions" | "set_external_mcp_enabled" | "set_mini_popup_enabled" | "set_spellcheck_enabled"; value: boolean }
  | { op: "set_preferred_languages"; value: string[] }
  | { op: "set_third_party_cookies"; value: "allow" | "block_all" }
  | { op: "set_sidebar_recent_chats"; value: 3 | 5 | 10 }
  | { op: "set_tab_switch_order"; value: "mru" | "tab_order" }
  | { op: "set_new_tab_position"; value: "top" | "bottom" }
  | { op: "set_default_cli_profile"; value: string };

export type PreferenceState<T> = { supported: true; value: T } | { supported: false; value?: T; reason: string };
export interface SettingsControlReply extends Partial<HostNavigationTarget> {
  support?: SettingsPreferenceSupport;
  percent?: number | null;
  level?: number | null;
  host_percent?: number | null;
  host_level?: number | null;
  steps?: number[];
  px?: number | null;
  min?: number;
  max?: number;
  rules?: SitePermissionRule[];
  ok: boolean;
  error?: string;
  reason?: string;
  supported?: boolean;
  settings?: { screenshot_enabled: boolean; sidebar_bookmarks: boolean; sidebar_recent_chats: 3 | 5 | 10;
    tab_switch_order: "mru" | "tab_order"; new_tab_position: "top" | "bottom"; save_sessions: boolean; mini_popup_enabled: boolean };
  preferred_languages?: PreferenceState<{selected: string[]; effective: string[]; forced: string[]; choices: string[]}>;
  spellcheck_enabled?: PreferenceState<boolean>;
  third_party_cookies?: PreferenceState<"allow" | "block_all">;
  save_sessions?: boolean;
  default_cli_profile?: string;
  default_profile_available?: boolean;
  external_mcp_enabled?: boolean;
  cli_path?: string | null;
  mcp_configs?: Partial<Record<"generic" | "claude" | "codex" | "cursor", string>>;
  profiles?: Array<{ id: string; name: string; default: boolean; current: boolean }>;
  mini_popup_enabled?: boolean;
  global_hotkey_registered?: boolean;
  chord?: {ctrl: boolean; alt: boolean; shift: boolean; code: string} | null;
}

export interface SettingsControls {
  (req: SettingsControlRequest): Promise<SettingsControlReply>;
  openPage(target: SettingsPageTarget): Promise<SettingsControlReply>;
  getDefaultZoom(): Promise<SettingsControlReply>;
  setDefaultZoom(percent: number): Promise<SettingsControlReply>;
  getDefaultFontSize(): Promise<SettingsControlReply>;
  setDefaultFontSize(px: number): Promise<SettingsControlReply>;
  listSitePermissions(): Promise<SettingsControlReply>;
  setSitePermission(rule: SitePermissionChange): Promise<SettingsControlReply>;
  getLanguageSettings(): Promise<SettingsControlReply>;
  setPreferredLanguages(value: string[]): Promise<SettingsControlReply>;
  setSpellcheckEnabled(value: boolean): Promise<SettingsControlReply>;
  getCookiePolicy(): Promise<SettingsControlReply>;
  setThirdPartyCookies(value: "allow" | "block_all"): Promise<SettingsControlReply>;
}

export interface HostApiOptions {
  fetch?: typeof fetch;
  sleep?: (ms: number) => Promise<unknown>;
}

export interface HostApi {
  (
    method: string,
    path: string,
    body?: unknown,
    signal?: AbortSignal
  ): Promise<{ status: number; json: any; text: string }>;
  command(obj: AiDefaultModelPlan): Promise<AiDefaultModelReply>;
  command<Name extends string>(obj: CommandPlan<Name>): Promise<CommandReply>;
  subscribe(
    onState: (state: WorkspaceSnapshot) => void,
    onConnection?: (connected: boolean, error?: unknown) => void
  ): () => void;
  upload(
    file: Blob | File | ArrayBuffer,
    name?: string,
    extra?: { pasted?: boolean; uploadOrigin?: string }
  ): Promise<AttachFileReply>;
  addSessionArtifact(
    conversationId: string,
    path: string,
    name: string,
    bytes: ArrayBuffer | Uint8Array
  ): Promise<SessionArtifactReply>;
  previewProjectDocument(
    file: Blob | File | ArrayBuffer,
    name?: string
  ): Promise<ProjectDocumentPreviewReply>;
  updateCheck(payload: UpdateCheckRequest): Promise<UpdateCheckReply>;
  runDiagnostics(): Promise<DiagnosticsReportReply>;
  vault(payload: Record<string, unknown>): Promise<Record<string, unknown> & { ok: boolean; error?: string }>;
  channels(payload: Record<string, unknown>): Promise<ChannelsReply>;
  paymentPolicy(payload: Record<string, unknown>): Promise<Record<string, unknown> & { ok: boolean; error?: string }>;
  activityDigest(payload: Record<string, unknown>): Promise<Record<string, unknown> & { ok: boolean; error?: string }>;
  contextActivity(payload: Record<string, unknown>): Promise<Record<string, unknown> & { ok: boolean; error?: string }>;
  pageTranslate(payload: Record<string, unknown>): Promise<Record<string, unknown> & { ok: boolean; error?: string }>;
  extensions(payload: Record<string, unknown>): Promise<ExtensionsReply>;
  mediaPrefs(payload: Record<string, unknown>): Promise<Record<string, unknown> & { ok: boolean; error?: string }>;
  tabSleep(payload: Record<string, unknown>): Promise<Record<string, unknown> & { ok: boolean; error?: string }>;
  adblock(payload: Record<string, unknown>): Promise<Record<string, unknown> & { ok: boolean; error?: string }>;
  settingsControls: SettingsControls;
  newtabNavigate(req: NewtabNavigateRequest): Promise<NewtabNavigateReply>;
  newtabSearch(req: { text: string }): Promise<{ ok: true; url: string } | { ok: false; error: string }>;
  browserSettings(payload?: Record<string, unknown>): Promise<Record<string, unknown> & { ok: boolean; error?: string }>;
  workspaceSessions(payload?: { action?: "list" | "save_current" | "restore" | "delete" | "rename"; [key: string]: unknown }): Promise<WorkspaceSessionsReply>;
  readerMode(payload: { action: "enter" | "exit" | "current" }): Promise<ReaderModeReply>;
  researchCompare(payload: ResearchCompareRequest): Promise<ResearchComparePreviewReply | ResearchCompareReply>;
  selectionPrompt(payload?: { action?: "peek" | "consume"; seq?: number }): Promise<SelectionPromptReply>;
  frame(payload: Record<string, unknown>): Promise<Record<string, unknown> & { ok: boolean; error?: string }>;
  create(options?: HostApiOptions): HostApi;
  ping(): Promise<{ status: number; json: unknown; text: string }>;
}

/* =========================================================================
 * 10.1. Sprint S2-S4 Extended DTOs (Download, Shortcuts, Scoped Browser Tools)
 * ========================================================================= */

export interface DownloadSettings {
  ask_where_to_save?: boolean;
  default_download_directory?: string | null;
  [key: string]: unknown;
}

export type ShortcutCommand =
  | "new_tab"
  | "close_tab"
  | "restore_closed_tab"
  | "focus_address_bar"
  | "reload_page"
  | "navigate_back"
  | "navigate_forward"
  | "find_in_page"
  | "find_next"
  | "find_previous"
  | "dismiss_overlay"
  | "toggle_side_panel"
  | "open_device_search"
  | "open_mini_popup"
  | "switch_previous_tab"
  | "switch_split_pane"
  | "open_in_private_window";

export interface KeyModifiers {
  ctrl: boolean;
  alt: boolean;
  shift: boolean;
}

export interface KeyChord {
  modifiers: KeyModifiers;
  code: string;
}

export type ShortcutError =
  | { kind: "reserved_system_chord"; chord: KeyChord }
  | { kind: "conflict_with_command"; existing: ShortcutCommand; chord: KeyChord }
  | { kind: "conflict_with_extension"; extension_id: string; command_name: string; chord: KeyChord }
  | { kind: "corrupt_store_preserved"; message: string };

export type ScopedBrowserToolName =
  | "list_tabs"
  | "inspect_tab"
  | "open_tab"
  | "navigate"
  | "click"
  | "fill"
  | "scroll"
  | "press_key"
  | "select_option"
  | "drag_and_drop"
  | "repl";

/* =========================================================================
 * 10.2. v0.13.0 Vault Lock, Autofill Guard & Merkle Delta Sync DTOs
 * ========================================================================= */

export type VaultLockState = "uninitialized" | "locked" | "unlocked";

export interface VaultLockSnapshot {
  state: VaultLockState;
  hasMasterPassword: boolean;
  hasWindowsHello: boolean;
  hasRecoveryKey: boolean;
  remainingIdleSecs: number | null;
  backoffRemainingSecs: number;
  failedAttempts: number;
}

export type VaultLockAction =
  | "lock_status"
  | "enroll_lock"
  | "unlock_password"
  | "unlock_recovery"
  | "reset_master_password"
  | "lock_now";

export type AutofillFieldKind =
  | "username"
  | "password"
  | "totp_code"
  | "identity_full_name"
  | "identity_email"
  | "identity_phone"
  | "identity_address"
  | "identity_postal_code"
  | "card_number"
  | "card_holder"
  | "card_expiry_month"
  | "card_expiry_year"
  | "card_expiry_mm_yy"
  | "other";

export type AutofillDecisionCode =
  | "allow"
  | "deny_cross_origin_ancestor"
  | "deny_insecure_scheme"
  | "deny_opaque_sandbox"
  | "deny_origin_mismatch";

export interface AutofillVerifyRequest {
  action: "verify_autofill_target";
  saved_origin: string;
  ancestors_top_to_target: string[];
  target_is_main: boolean;
  target_sandboxed_opaque: boolean;
  field_type: AutofillFieldKind;
}

export interface VerifyTabAutofillRequest {
  action: "verify_tab_autofill";
  saved_origin: string;
  field_type: AutofillFieldKind;
  tab_id?: number;
}

export interface AutofillVerifyReply {
  ok: boolean;
  allowed: boolean;
  decision: AutofillDecisionCode;
  vaultLocked: boolean;
  verifiedBy?: string;
  error?: string;
}

/* =========================================================================
 * 10.3. v1.4.0 Page Translate, Identity, Card Secret, Server Sync & WebAuthn DTOs
 * ========================================================================= */

export type PageTranslateAction = "translate" | "restore" | "status";

export interface PageTranslateRequest {
  action: PageTranslateAction;
  target_lang?: string;
  tab_id?: number;
}

export interface PageTranslateReply {
  ok: boolean;
  state: "idle" | "translating" | "translated";
  targetLang: string | null;
  translatedCount: number;
  limitReached: boolean;
  reason?: string;
  error?: string;
}

export interface IdentityProfileSummary {
  id: string;
  label: string;
  maskedName: string;
  maskedEmail: string;
  maskedPhone: string;
  hasAddress: boolean;
  hasPostalCode: boolean;
  hasCountry: boolean;
  updatedAtUnix: number;
}

export interface CardSecretStatusReply {
  ok: boolean;
  hasCardSecret: boolean;
  cardId: string | null;
  last4: string | null;
}

export interface ServerSyncStatusReply {
  ok: boolean;
  objectId: string;
  enrolled: boolean;
  masterLockEnabled: boolean;
  accountId?: string;
  endpoint?: string;
  lastVersion: number;
}

export interface WebAuthnStatusReply {
  ok: boolean;
  available: boolean;
  apiVersion: number;
}

export interface MerkleChildSummaryDto {
  prefix: string;
  hash_hex: string;
  item_count: number;
}

export interface MerkleNodeDto {
  prefix: string;
  hash_hex: string;
  item_count: number;
  children: MerkleChildSummaryDto[];
}

export interface MerkleLeafDto {
  id: string;
  version: number;
  cursor: number;
  deleted: boolean;
  content_sha256: string;
}

export interface MerkleLeavesDto {
  prefix: string;
  leaves: MerkleLeafDto[];
}

export interface MerkleCacheSnapshotDto {
  generation: string;
  rootHash: string;
  nodes: Record<string, MerkleNodeDto>;
  leaves: Record<string, MerkleLeafDto[]>;
}

export type MerkleBootstrapResult =
  | { status: "ok"; root: MerkleNodeDto }
  | { status: "unsupported"; root: null }
  | { status: "error"; code: number; root: null };

export type MerkleDiffResult =
  | {
      mode: "unchanged";
      rootHash: string;
      rootNode: MerkleNodeDto;
      requestsUsed: number;
    }
  | {
      mode: "delta";
      rootHash: string;
      rootNode: MerkleNodeDto;
      changedIds: string[];
      removedIds: string[];
      requestsUsed: number;
      multiRoundTrip: boolean;
      nextCache: MerkleCacheSnapshotDto;
    }
  | {
      mode: "fallback";
      reason: string;
      rootHash?: string;
      rootNode?: MerkleNodeDto | null;
      requestsUsed?: number;
      bootstrapCache?: MerkleCacheSnapshotDto | null;
    }
  | { mode: "error"; status: number };

export interface MerkleTransport {
  root: () => Promise<{ status: number; body: unknown }>;
  node: (prefix: string) => Promise<{ status: number; body: unknown }>;
  leaves: (prefix: string) => Promise<{ status: number; body: unknown }>;
}

export interface NaruSyncMerkleApi {
  readonly MERKLE_DEPTH: number;
  readonly MAX_CHILDREN: number;
  readonly MAX_LEAVES: number;
  readonly MAX_QUEUE: number;
  readonly PREFIX: string;
  storageKey(server: { endpoint: string; account_id: string }): string;
  validNodePrefix(value: unknown): boolean;
  validLeafPrefix(value: unknown): boolean;
  validateNode(raw: unknown, expectedPrefix: string): MerkleNodeDto;
  validateLeaves(raw: unknown, expectedPrefix: string): MerkleLeafDto[];
  validateSnapshot(raw: unknown, expectedGeneration?: string): MerkleCacheSnapshotDto | null;
  minimalSnapshot(generation: string, rootNode: MerkleNodeDto): MerkleCacheSnapshotDto;
  bootstrapRoot(
    transport: Pick<MerkleTransport, "root">
  ): Promise<MerkleBootstrapResult>;
  load(
    area: chrome.storage.StorageArea,
    server: { endpoint: string; account_id: string },
    expectedGeneration?: string
  ): Promise<MerkleCacheSnapshotDto | null>;
  save(
    area: chrome.storage.StorageArea,
    server: { endpoint: string; account_id: string },
    snapshot: MerkleCacheSnapshotDto
  ): Promise<void>;
  clear(
    area: chrome.storage.StorageArea,
    server: { endpoint: string; account_id: string }
  ): Promise<void>;
  diff(options: {
    transport: MerkleTransport;
    cached: MerkleCacheSnapshotDto | null;
    generation: string;
    maxRequests?: number;
  }): Promise<MerkleDiffResult>;
  commitAfterSync(options: {
    area: chrome.storage.StorageArea;
    server: { endpoint: string; account_id: string };
    transport: Pick<MerkleTransport, "root">;
    generation: string;
    diffResult: MerkleDiffResult | null;
  }): Promise<{ committed: boolean; mode?: string; reason?: string }>;
}

/* =========================================================================
 * 11. Chrome & Window Global Declarations
 * ========================================================================= */

declare global {
  const naruApi: HostApi;
  var require: any;
  var module: any;
  var exports: any;

  var NaruIcons: any;
  var NaruMenu: any;
  var NaruComposerTools: any;
  var NaruSessionCards: any;
  var NaruSessionModel: any;
  var NaruDraft: any;
  var NaruSessionView: any;
  var NaruVisual: any;
  var NaruDownloadQueue: any;
  var NaruDownloadRecords: any;
  var NaruProfiles: any;
  var NaruVault: any;
  var NaruTerminal: any;
  var NaruStartupSettings: any;
  var NaruCloudSync: any;
  var NaruBookmarkOutbox: any;
  var NaruNewtabShortcuts: any;
  var NaruBookmarkFollows: any;
  var NaruGroupFollows: any;
  var NaruSyncChanges: any;
  var NaruSyncMerkle: NaruSyncMerkleApi;
  var NaruDownloadHandoff: any;
  var NaruDurableDownloads: any;
  var NaruPasswordGenerator: any;
  var NaruRemoteTasks: any;
  var NaruDeviceManagement: any;
  var NaruMemorySync: any;
  var NaruGroupSync: any;
  var NaruSavedTabGroups: any;
  var NaruBookmarkFollowStore: any;
  var NaruGroupFollowStore: any;
  var NaruAutoSync: any;
  var NaruPrivacyFilter: any;
  var NaruLocalSearch: any;
  var NaruUiKit: any;
  var NaruSessionAttach: any;
  var NaruMarkdown: any;
  var NaruPopupTabs: any;
  var NaruHistoryBridge: any;
  var NaruAttention: any;
  var NaruContextActivity: any;
  var NaruImport: any;
  var NaruRecentTab: any;
  var NaruPages: any;
  var NaruAiView: any;
  var NaruActivityDraft: any;
  var NaruActivityReview: any;
  var NaruAppearance: any;
  var NaruSettingsSearch: any;
  var NaruSkillsPage: any;
  var NaruSidepanel: any;
  var NaruDictation: any;
  var NaruStartup: any;
  var NaruTabPreview: any;
  var NaruTabTidy: any;
  var NaruResearchComparePanel: any;
  var NaruVaultPortabilityValidators: any;
  var NaruFrameShellHelpers: any;
  var NaruFrameOverlays: any;
  var NaruSettingsPanels: any;
  var NaruTasks: any;
  var NaruVisualBlock: any;
  var NaruVisualFrame: any;
  var NaruRoutines: any;
  var NaruMinichat: any;
  var NaruNewtab: any;
  var NaruNewtabTopSites: any;
  var NaruNewtabSuggestions: any;
  var NaruBetaWelcome: any;
  var NaruBrowserImport: any;
  var NaruBrowserImportActions: any;
  var NaruBookmarkTransfer: any;
  var NaruHistoryTransfer: any;
  var NaruHistoryTopSites: any;
  var NaruHistoryTimeline: any;
  var NaruHistoryExport: any;
  var NaruHistoryVisits: any;
  var NaruSafariBookmarkPlist: any;
  var NaruSideChat: any;
  var NaruShellFrame: any;
  var NaruFrameShell: {
    displayAddress: (url: string, title: string) => string;
    activeNaruPage: (url: string) => string;
    securityKind: (url: string) => string;
    buildCommandPaletteItems: (frameData: any, aiState: any, query: string) => any[];
  };

  interface FrameTabGroup {
    id: string;
    title: string;
    color: "slate" | "blue" | "teal" | "green" | "amber" | "rose" | "violet";
    collapsed: boolean;
  }

  interface FrameTabSnapshot {
    id: number;
    browser_id: number | null;
    url: string;
    title: string;
    custom_title?: string | null;
    favicon_url?: string | null;
    loading: boolean;
    can_go_back: boolean;
    can_go_forward: boolean;
    pinned: boolean;
    muted: boolean;
    audible?: boolean;
    zoom_percent: number | null;
    is_naru: boolean;
    group_id?: string | null;
    sleeping?: boolean;
  }

  interface FrameDownloadToast {
    id: number;
    file_name: string;
    received_bytes: number;
    total_bytes: number;
    state: string;
    paused?: boolean;
    can_open_folder?: boolean;
    url?: string | null;
  }

  interface FramePendingPermission {
    id: number;
    browser_id: number;
    origin: string;
    display_origin: string;
    labels: string[];
    permissions: string[];
    can_persist: boolean;
  }

  interface FramePendingDialog {
    id: number;
    browser_id: number;
    dialog_type: "alert" | "confirm" | "prompt" | "beforeunload";
    origin: string;
    display_origin: string;
    message: string;
    default_prompt: string;
    is_reload: boolean;
  }

  interface FrameSitePermissions {
    origin: string | null;
    persistable: boolean;
    is_private: boolean;
    rules: Record<string, "allow" | "block" | "ask">;
  }

  interface FrameWindowSnapshot {
    window_id: number;
    is_private: boolean;
    maximized: boolean;
    fullscreen: boolean;
    sidebar_collapsed: boolean;
    sidebar_bookmarks?: boolean;
    sidebar_recent_chats?: 3 | 5 | 10;
    tab_switch_order?: "mru" | "tab_order";
    new_tab_position?: "top" | "bottom";
    sidepanel_open: boolean;
    dark_theme: boolean;
    sidebar_width?: number;
    sidepanel_width?: number;
    split_ratio?: number;
    active_tab_id: number | null;
    split_tab_id: number | null;
    tabs: FrameTabSnapshot[];
    mru_tab_ids?: number[];
    tab_groups?: FrameTabGroup[];
    closed_count: number;
    closed_tabs: Array<{ title: string; url: string }>;
    bookmarks: Array<{ id: string; label: string; url: string }>;
    downloads: FrameDownloadToast[];
    pending_permission?: FramePendingPermission | null;
    pending_dialog?: FramePendingDialog | null;
    site_permissions?: FrameSitePermissions;
    omnibox_focus_seq: number;
    command_palette_seq: number;
    overlay_close_seq: number;
    readerActive?: boolean;
    readerEligible?: boolean;
    mediaWindowSupported?: boolean;
    inlineMediaActive?: boolean;
    login_save_hint?: LoginSaveHint | null;
    find: {
      open: boolean;
      query: string;
      count: number;
      active_ordinal: number;
      focus_seq: number;
    };
  }

  interface FrameSuggestReply {
    ok: boolean;
    query: string;
    engine: string;
    suggestions: Array<{
      kind: "Navigate" | "Search" | "Tab" | "Bookmark" | "History" | "Closed";
      title: string;
      url: string;
      tab_id?: number;
      query?: string;
    }>;
  }
  var NaruTaskTranscriptSearch: any;
  var NaruSidebarTabs: any;
  var NaruConversationSnapshot: any;
  var NaruConversationSearch: any;
  var NaruUsageReport: any;
  var NaruConversationShare: any;
  var NaruUpdateCheck: NaruUpdateCheckApi;
  var NaruDiagnostics: NaruDiagnosticsApi;
  var NaruPageTranslate: any;
  var NaruExtensionsSettings: { create(doc: Document, env: any): { el: HTMLElement; load(): void } };
  var NaruActivitySummary: any;
  function importScripts(...urls: string[]): void;

  namespace chrome {
    namespace runtime {
      const id: string;
      function getURL(path: string): string;
      const onInstalled: {
        addListener(callback: (details: any) => void): void;
      };
      const onStartup: {
        addListener(callback: () => void): void;
      };
      const onMessage: {
        addListener(
          callback: (
            message: any,
            sender: any,
            sendResponse: (response?: any) => void
          ) => void | boolean
        ): void;
      };
      function sendMessage(
        message: unknown,
        responseCallback?: (response: unknown) => void
      ): Promise<unknown>;
    }

    namespace tabs {
      interface Tab {
        id?: number;
        index: number;
        windowId: number;
        highlighted: boolean;
        active: boolean;
        pinned: boolean;
        url?: string;
        pendingUrl?: string;
        title?: string;
        favIconUrl?: string;
        status?: string;
        incognito: boolean;
        width?: number;
        height?: number;
        sessionId?: string;
        groupId?: number;
      }

      function getCurrent(): Promise<Tab | undefined>;
      function query(queryInfo: {
        active?: boolean;
        currentWindow?: boolean;
        url?: string | string[];
        windowId?: number;
        windowType?: string;
      }): Promise<Tab[]>;
      function get(tabId: number): Promise<Tab>;
      function create(createProperties: {
        url?: string;
        active?: boolean;
        windowId?: number;
        index?: number;
      }): Promise<Tab>;
      function update(
        tabId: number,
        updateProperties: { active?: boolean; url?: string }
      ): Promise<Tab>;
      function remove(tabIds: number | number[]): Promise<void>;
      function group(options: {
        tabIds: number | number[];
        groupId?: number;
        createProperties?: { windowId?: number };
      }): Promise<number>;
      function ungroup(tabIds: number | number[]): Promise<void>;
      const onCreated: {
        addListener(callback: (tab: Tab) => void): void;
      };
      const onUpdated: {
        addListener(callback: (tabId: number, changeInfo: any, tab: Tab) => void): void;
      };
      const onRemoved: {
        addListener(callback: (tabId: number, removeInfo: any) => void): void;
      };
      const onActivated: {
        addListener(callback: (activeInfo: any) => void): void;
      };
    }

    namespace tabGroups {
      interface TabGroup {
        id: number;
        collapsed: boolean;
        color: string;
        title?: string;
        windowId: number;
      }
      function query(queryInfo?: { windowId?: number; title?: string }): Promise<TabGroup[]>;
      function update(
        groupId: number,
        updateProperties: { collapsed?: boolean; color?: string; title?: string }
      ): Promise<TabGroup>;
      function get(groupId: number): Promise<TabGroup>;
    }

    namespace webNavigation {
      const onCommitted: {
        addListener(callback: (details: any) => void): void;
      };
      const onCreatedNavigationTarget: {
        addListener(callback: (details: any) => void): void;
      };
    }

    namespace sidePanel {
      function setOptions(options: any): Promise<void>;
      function open(options: any): Promise<void>;
      function setPanelBehavior(options: any): Promise<void>;
    }

    namespace commands {
      const onCommand: {
        addListener(callback: (command: string) => void): void;
      };
    }

    namespace history {
      function search(query: any): Promise<any[]>;
      function addUrl(details: any): Promise<void>;
      function deleteUrl(details: any): Promise<void>;
    }

    namespace windows {
      interface Window {
        id?: number;
        focused: boolean;
        top?: number;
        left?: number;
        width?: number;
        height?: number;
        tabs?: tabs.Tab[];
        incognito: boolean;
        type?: string;
        state?: string;
      }

      function getLastFocused(getInfo?: {
        populate?: boolean;
        windowTypes?: string[];
      }): Promise<Window>;
      function get(windowId: number, getInfo?: any): Promise<Window>;
      function getAll(getInfo?: any): Promise<Window[]>;
      function create(createData?: any): Promise<Window>;
      function update(
        windowId: number,
        updateInfo: { focused?: boolean; state?: string }
      ): Promise<Window>;
    }

    namespace storage {
      interface StorageArea {
        get(keys?: string | string[] | Record<string, unknown> | null): Promise<Record<string, unknown>>;
        set(items: Record<string, unknown>): Promise<void>;
        remove(keys: string | string[]): Promise<void>;
        clear(): Promise<void>;
      }

      const local: StorageArea;
      const session: StorageArea;
      const sync: StorageArea;
      const onChanged: {
        addListener(
          callback: (
            changes: Record<string, { oldValue?: unknown; newValue?: unknown }>,
            areaName: string
          ) => void
        ): void;
      };
    }

    namespace alarms {
      interface Alarm {
        name: string;
        scheduledTime: number;
        periodInMinutes?: number;
      }

      function create(name: string, alarmInfo: { periodInMinutes?: number; delayInMinutes?: number; when?: number }): Promise<void> | void;
      function get(name: string): Promise<Alarm | undefined>;
      function clear(name: string): Promise<boolean>;
      const onAlarm: {
        addListener(callback: (alarm: Alarm) => void): void;
      };
    }

    namespace notifications {
      interface NotificationOptions {
        type: "basic" | "image" | "list" | "progress";
        iconUrl: string;
        title: string;
        message: string;
        priority?: number;
        eventTime?: number;
        buttons?: Array<{ title: string; iconUrl?: string }>;
        [key: string]: unknown;
      }

      function create(
        notificationId: string,
        options: NotificationOptions
      ): Promise<string>;
      function clear(notificationId: string): Promise<boolean>;
      const onClicked: {
        addListener(callback: (notificationId: string) => void): void;
      };
    }

    namespace action {
      function setBadgeBackgroundColor(details: { color: string | [number, number, number, number] }): Promise<void>;
      function setBadgeText(details: { text: string }): Promise<void>;
    }

    namespace bookmarks {
      interface BookmarkTreeNode {
        id: string;
        parentId?: string;
        index?: number;
        url?: string;
        title: string;
        dateAdded?: number;
        dateGroupModified?: number;
        children?: BookmarkTreeNode[];
      }
      function getTree(): Promise<BookmarkTreeNode[]>;
    }

    namespace extension {
      const inIncognitoContext: boolean;
    }
  }

  interface Window {
    naruApi: HostApi;
    chrome?: typeof chrome;
    NaruIcons?: any;
    NaruMenu?: any;
    NaruComposerTools?: any;
    NaruSessionCards?: any;
    NaruSessionModel?: any;
    NaruDraft?: any;
    NaruSessionView?: any;
    NaruVisual?: any;
    NaruDownloadQueue?: any;
    NaruDownloadRecords?: any;
    NaruProfiles?: any;
    NaruVault?: any;
    NaruTerminal?: any;
    NaruStartupSettings?: any;
    NaruCloudSync?: any;
    NaruBookmarkOutbox?: any;
    NaruNewtabShortcuts?: any;
    NaruBookmarkFollows?: any;
    NaruGroupFollows?: any;
    NaruSyncChanges?: any;
    NaruSyncMerkle?: NaruSyncMerkleApi;
    NaruDownloadHandoff?: any;
    NaruDurableDownloads?: any;
    NaruPasswordGenerator?: any;
    NaruRemoteTasks?: any;
    NaruDeviceManagement?: any;
    NaruMemorySync?: any;
    NaruGroupSync?: any;
    NaruSavedTabGroups?: any;
    NaruBookmarkFollowStore?: any;
    NaruGroupFollowStore?: any;
    NaruAutoSync?: any;
    NaruPrivacyFilter?: any;
    NaruLocalSearch?: any;
    NaruUiKit?: any;
    NaruSessionAttach?: any;
    NaruMarkdown?: any;
    NaruPopupTabs?: any;
    NaruHistoryBridge?: any;
    NaruAttention?: any;
    NaruContextActivity?: any;
    NaruImport?: any;
    NaruRecentTab?: any;
    NaruPages?: any;
    NaruAiView?: any;
    NaruActivityDraft?: any;
    NaruActivityReview?: any;
    NaruAppearance?: any;
    NaruSettingsSearch?: any;
    NaruSkillsPage?: any;
    NaruSidepanel?: any;
    NaruDictation?: any;
    NaruStartup?: any;
    NaruTabPreview?: any;
    NaruTabTidy?: any;
    NaruTasks?: any;
    NaruVisualBlock?: any;
    NaruVisualFrame?: any;
    NaruRoutines?: any;
    NaruMinichat?: any;
    NaruNewtab?: any;
    NaruNewtabTopSites?: any;
    NaruNewtabSuggestions?: any;
    NaruBetaWelcome?: any;
    NaruBrowserImport?: any;
    NaruBrowserImportActions?: any;
    NaruBookmarkTransfer?: any;
    NaruHistoryTransfer?: any;
    NaruHistoryTopSites?: any;
    NaruHistoryTimeline?: any;
    NaruHistoryExport?: any;
    NaruHistoryVisits?: any;
    NaruSafariBookmarkPlist?: any;
    NaruSideChat?: any;
    NaruShellFrame?: any;
    NaruTaskTranscriptSearch?: any;
    NaruSidebarTabs?: any;
    NaruConversationSnapshot?: any;
    NaruConversationSearch?: any;
    NaruUsageReport?: any;
    NaruConversationShare?: any;
    NaruUpdateCheck?: NaruUpdateCheckApi;
    NaruDiagnostics?: NaruDiagnosticsApi;
    NaruVaultPortability?: any;
    NaruChannelsPanel?: any;
    NaruPageTranslate?: any;
    NaruActivitySummary?: any;
    NaruResearchComparePanel?: any;
    NaruVaultPortabilityValidators?: any;
    NaruFrameShellHelpers?: any;
    NaruFrameOverlays?: any;
    NaruSettingsPanels?: any;
    require?: any;
  }
}
