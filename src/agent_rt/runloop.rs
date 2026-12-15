//! The host loop: one run from its first model call to its end
//! (docs/CEF_R2_AGENT_RUNTIME.md, 3; Naru runtime specification, 4).
//!
//! A run is a thread. It calls the model, runs the tool calls of the answer,
//! writes every message as a row and goes on until the model has nothing
//! more to do and no message waits. The user's token budget can end a
//! question before its next model request.

mod claude_tools;

use super::browser::{StoredTabs, TabScope, TabStore};
use super::clock::{CancelReason, CancelToken};
use super::context::{self, ConvertOptions};
use super::events::{Event, EventKind, MessageRole};
use super::fork_self::{self, ForkPrompt};
use super::gate::{
    cannot_ask, ApprovalRequest, Permit, UserGate, APPROVAL_STOPPED, INTERRUPTED_BY_USER,
    NOBODY_TO_ASK, NOT_REPLAYED, NOT_RUN_AFTER_RESTART, NO_RESULT_AFTER_RESTART, SESSION_ABORTED,
    SUSPENSION_CONFLICT,
};
use super::model_options;
use super::permission::{
    denial_message, DenySource, FileRoots, PermissionEvaluator, PermissionRequest, Verdict,
};
use super::prompt::{self, PromptInputs};
use super::provider::{
    FinishReason, ModelMessage, Provider, ProviderError, ProviderErrorKind, ProviderRequest,
    RequestOptions, StreamEvent,
};
use super::runtime::{
    ambiguous_tool_call_ids, append_follow_up, append_user_message, is_ordinary_conversation,
    pending_calls, LiveMessage, LivePart, PreparedMessage, RetryInfo, Session, Shared, State,
};
use super::session::{
    self, Answered, PendingExecution, SessionStatus, Suspension, SuspensionKind, TodoItem,
};
use super::skills;
use super::tools::guard::is_high_capability_model;
use super::tools::mcp::McpToolSet;
use super::tools::{
    self, schema, BatchBudget, ExecutionMode, Registry, TodoStore, Tool, ToolConditions,
    ToolContext, ToolOutput, MUST_BE_CALLED_ALONE, OPERATION_ABORTED, REQUEST_ACTION_CONFIRMATION,
    TOOL_NOT_EXECUTED_AT_LENGTH,
};
use super::transcript::{
    joined_text, tool_calls, ArtifactChange, AssistantContent, AssistantRow, ContentPart,
    LifecycleEvent, Row, SteeringRow, StopReason, SystemMessageRow, SystemRow, Timing, ToolCall,
    ToolResultRow, TurnArtifactsRow, TurnLifecycleRow, UserMetadata, FINAL_ANSWER_PHASE,
    TURN_TOKEN_BUDGET_NOTICE_KIND,
};
use crate::memory::detect_secret;
use crate::session_artifacts::TurnInventory;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// What a stopped model call leaves as `errorMessage` of its row.
pub const REQUEST_ABORTED: &str = "Request was aborted";
pub const RETRY_CANCELLED: &str = "Retry cancelled";
pub const CONTEXT_OVERFLOW: &str =
    "Input exceeds the context window after reserving 1024 tokens for model output";
/// Tokens kept free for the answer of the model.
const OUTPUT_RESERVE_TOKENS: u64 = 1_024;
const RECALL_QUERY_CHARS: usize = 500;
const INTERNAL_ERROR: &str = "The run stopped because of an internal error.";
const AMBIGUOUS_CALLS: &str = "The response contains empty or duplicate tool call IDs.";
const AMBIGUOUS_HISTORY: &str = "The saved tool calls and results cannot be matched unambiguously.";
const RUN_LIMIT_NOTICE_KIND: &str = "run_limit_reached";

pub const MAX_MODEL_STEPS: u32 = 12;
pub const MAX_TOOL_CALLS_PER_RUN: u32 = 24;
pub const MAX_CALLS_PER_STEP: usize = 8;
pub const MAX_PARALLEL_TOOL_THREADS: usize = MAX_CALLS_PER_STEP;
pub const MAX_SINGLE_STREAM_EVENT_BYTES: usize = 512 * 1024;
pub const MAX_STREAM_PARTS: usize = 128;
pub const MAX_STREAM_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_TRANSCRIPT_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;
pub const RUN_ACTIVE_TIME_LIMIT: Duration = Duration::from_secs(600);
pub const RUN_WALL_TIME_LIMIT: Duration = Duration::from_secs(1800);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitKind {
    MaxModelSteps,
    MaxToolCalls,
    ActiveTimeExceeded,
    WallTimeExceeded,
    TranscriptTooLarge,
}

impl LimitKind {
    fn notice_text(self) -> String {
        match self {
            Self::MaxModelSteps => format!(
                "실행 안전 상한(LimitReached: MAX_MODEL_STEPS={MAX_MODEL_STEPS})에 도달하여 추가 모델 요청을 정상 종료했습니다."
            ),
            Self::MaxToolCalls => format!(
                "실행 안전 상한(LimitReached: MAX_TOOL_CALLS_PER_RUN={MAX_TOOL_CALLS_PER_RUN})에 도달하여 추가 도구 실행을 정상 종료했습니다."
            ),
            Self::ActiveTimeExceeded => {
                "실행 안전 상한(LimitReached: RUN_ACTIVE_TIME_LIMIT=600s)에 도달하여 실행을 정상 종료했습니다.".into()
            }
            Self::WallTimeExceeded => {
                "실행 안전 상한(LimitReached: RUN_WALL_TIME_LIMIT=1800s)에 도달하여 실행을 정상 종료했습니다.".into()
            }
            Self::TranscriptTooLarge => {
                "실행 안전 상한(LimitReached: MAX_TRANSCRIPT_PAYLOAD_BYTES=8MiB)에 도달하여 실행을 정상 종료했습니다.".into()
            }
        }
    }
}

#[derive(Debug)]
struct RunBudget {
    model_steps: u32,
    tool_calls: u32,
    started_at: Instant,
    active_elapsed: Duration,
    /// 승인 대기 시간은 active_elapsed에서 제외하되 wall time에는 포함.
    approval_waited: Duration,
}

impl RunBudget {
    fn new() -> Self {
        Self {
            model_steps: 0,
            tool_calls: 0,
            started_at: Instant::now(),
            active_elapsed: Duration::ZERO,
            approval_waited: Duration::ZERO,
        }
    }

    fn reset_for_follow_up(&mut self) {
        *self = Self::new();
    }

    fn check_before_step(&self) -> Result<(), LimitKind> {
        if self.started_at.elapsed() >= RUN_WALL_TIME_LIMIT {
            return Err(LimitKind::WallTimeExceeded);
        }
        if self.active_elapsed >= RUN_ACTIVE_TIME_LIMIT {
            return Err(LimitKind::ActiveTimeExceeded);
        }
        if self.model_steps >= MAX_MODEL_STEPS {
            return Err(LimitKind::MaxModelSteps);
        }
        Ok(())
    }

    fn record_step(&mut self) -> Result<(), LimitKind> {
        self.check_before_step()?;
        self.model_steps = self.model_steps.saturating_add(1);
        Ok(())
    }

    fn record_tool_calls(&mut self, count: usize) -> Result<(), LimitKind> {
        if self.started_at.elapsed() >= RUN_WALL_TIME_LIMIT {
            return Err(LimitKind::WallTimeExceeded);
        }
        if self.active_elapsed >= RUN_ACTIVE_TIME_LIMIT {
            return Err(LimitKind::ActiveTimeExceeded);
        }
        let added = u32::try_from(count).unwrap_or(u32::MAX);
        let next = self.tool_calls.saturating_add(added);
        if next > MAX_TOOL_CALLS_PER_RUN {
            return Err(LimitKind::MaxToolCalls);
        }
        self.tool_calls = next;
        Ok(())
    }

    fn add_active(&mut self, elapsed: Duration) -> Result<(), LimitKind> {
        self.active_elapsed = self.active_elapsed.saturating_add(elapsed);
        if self.started_at.elapsed() >= RUN_WALL_TIME_LIMIT {
            return Err(LimitKind::WallTimeExceeded);
        }
        if self.active_elapsed >= RUN_ACTIVE_TIME_LIMIT {
            return Err(LimitKind::ActiveTimeExceeded);
        }
        Ok(())
    }

    fn add_approval_wait(&mut self, waited: Duration) -> Result<(), LimitKind> {
        self.approval_waited = self.approval_waited.saturating_add(waited);
        if self.started_at.elapsed() >= RUN_WALL_TIME_LIMIT {
            return Err(LimitKind::WallTimeExceeded);
        }
        Ok(())
    }

    fn check_payload_bytes(&self, bytes: usize) -> Result<(), LimitKind> {
        if bytes > MAX_TRANSCRIPT_PAYLOAD_BYTES {
            return Err(LimitKind::TranscriptTooLarge);
        }
        Ok(())
    }
}

/// What a run begins with.
pub(super) enum Initial {
    /// A new user message, its attachments prepared.
    Message {
        message: PreparedMessage,
        recall: bool,
    },
    /// A user explicitly replaced a message in the transcript.
    EditedUserRow(u64),
    QueuedFollowUp,
    /// Everything that waits in the two stored queues, after a stop by the
    /// user.
    Waiting,
    /// Nothing new.
    Continue,
    /// The user answered what the session waited with while no run was
    /// going on: the tool call that asked is taken up again.
    Resume,
    /// The application was restarted while the session was `running`: the
    /// run goes on in the turn that was open.
    Restart,
}

/// How a run takes up the tool calls of the last assistant message.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Entry {
    /// A new run: nothing is taken up.
    Fresh,
    /// The user answered what the session waited with.
    Answered,
    /// The application was restarted while the session was `running`
    /// (docs/CEF_R9_SESSIONS.md, 5).
    Restarted,
}

/// The tools whose unfinished call is run again after a restart of the
/// application: they change nothing outside the session, or ask the user
/// and get the stored answer.
const RERUN_SAFE_TOOLS: [&str; 9] = [
    "read_file",
    "list_dir",
    "get_time",
    "webfetch",
    "history_search",
    "write_todos",
    super::tools::ASK_USER_QUESTION,
    super::tools::subagent::WAIT_NAME,
    REQUEST_ACTION_CONFIRMATION,
];

/// One run of one session.
pub(super) struct Run {
    shared: Arc<Shared>,
    session: Arc<Session>,
    run_id: String,
    turn_id: String,
    cancel: CancelToken,
    /// The number of the last event; held while the sink runs, so events
    /// arrive in their order.
    seq: Mutex<u64>,
    budget: Mutex<RunBudget>,
    /// The permission evaluator of the session, kept until the settings
    /// it was built from change.
    evaluator: Mutex<Option<BuiltEvaluator>>,
    /// The tools of the MCP servers, fixed with the first look at them in
    /// this run (docs/CEF_R6_MCP_TOOLS.md, 1.2).
    mcp: OnceLock<Option<Arc<McpToolSet>>>,
    inventory: Mutex<TurnInventory>,
}

/// A permission evaluator with what it was built from: the versions of the
/// permission settings of the session and of the account.
struct BuiltEvaluator {
    versions: (u64, u64),
    evaluator: Arc<PermissionEvaluator>,
}

/// Why a wait for the user ended without an answer.
enum Refusal {
    /// The session waits for another answer already.
    Conflict,
    /// The run was stopped.
    Stopped(CancelReason),
    /// The application is closing: the question stays open for the next
    /// start and nothing of this tool call is written.
    Detached,
    /// The suspension could not be stored.
    Failed(String),
}

/// The way of one tool call to the user of its session.
struct CallGate<'a> {
    run: &'a Run,
    call: &'a ToolCall,
    /// The line of the call for an approval card.
    title: Option<String>,
    /// The checks before the tool runs. A call that asks then is run again
    /// after a restart; one that asks while it runs is not.
    pre_execution: bool,
}

impl UserGate for CallGate<'_> {
    fn allows_skill_script(&self, name: &str, script: &str, page_url: &str) -> bool {
        let cwd = PathBuf::from(&self.run.state().record.cwd);
        let catalog = self.run.shared.skills.skills(&cwd);
        let state = self.run.state();
        skills::allows_page_script(
            &catalog,
            &state.record.tool_state.read_skills,
            name,
            script,
            page_url,
        )
    }

    fn evaluator(&self) -> Arc<PermissionEvaluator> {
        self.run.evaluator()
    }

    fn permit(&self, request: &PermissionRequest<'_>, shown: &Path) -> Permit {
        let source = match self.run.evaluate_permission(request) {
            Verdict::Allow => return Permit::allowed(),
            Verdict::Deny { source } => source,
            Verdict::Ask => {
                if matches!(request, PermissionRequest::Tool { name, .. } if *name == tools::NOTIFICATION)
                {
                    return Permit::denied(
                        "Notification skipped because a permission rule requires approval.",
                    );
                }
                // Nobody watches this run: the question is a refusal.
                if !self.run.can_ask() {
                    return Permit::denied(cannot_ask(request, shown));
                }
                let Some(asked) = ApprovalRequest::of(request, shown, self.title.as_deref()) else {
                    return Permit::denied(cannot_ask(request, shown));
                };
                let asked = serde_json::to_value(asked).unwrap_or_default();
                let started = Instant::now();
                let answer = self.run.suspend(
                    SuspensionKind::Approval,
                    &self.call.id,
                    asked,
                    self.pre_execution,
                );
                let denied = match answer {
                    Ok(response) if response["verdict"] == "allow" => None,
                    Ok(_) => Some(denial_message(request, shown, DenySource::User)),
                    Err(Refusal::Conflict) => Some(SUSPENSION_CONFLICT.to_owned()),
                    Err(Refusal::Failed(message)) => Some(message),
                    Err(Refusal::Stopped(_) | Refusal::Detached) => {
                        Some(APPROVAL_STOPPED.to_owned())
                    }
                };
                return Permit {
                    denied,
                    waited: started.elapsed(),
                };
            }
        };
        Permit::denied(denial_message(request, shown, source))
    }

    fn ask(&self, kind: SuspensionKind, request: Value) -> Result<Value, String> {
        if !self.run.can_ask() {
            return Err(NOBODY_TO_ASK.into());
        }
        self.run
            .suspend(kind, &self.call.id, request, false)
            .map_err(|refusal| match refusal {
                Refusal::Conflict => SUSPENSION_CONFLICT.to_owned(),
                Refusal::Failed(message) => message,
                Refusal::Stopped(CancelReason::Abort) => SESSION_ABORTED.to_owned(),
                Refusal::Stopped(CancelReason::Interrupt) | Refusal::Detached => {
                    INTERRUPTED_BY_USER.to_owned()
                }
            })
    }
}

enum ModelOutcome {
    /// The model answered. `calls` are its tool calls; `length` says the
    /// answer was cut off at the output limit.
    Message {
        calls: Vec<ToolCall>,
        registry: Registry,
        length: bool,
        /// A steering message cut the call short: the model is asked
        /// again whatever it had said.
        preempted: bool,
    },
    /// The call failed for good.
    Failed(String),
    /// The current question has used its configured token budget.
    BudgetReached { used: u64, budget: u64 },
    /// The run was stopped.
    Stopped,
}

enum Attempt {
    Done {
        calls: Vec<ToolCall>,
        registry: Registry,
        length: bool,
        preempted: bool,
    },
    Failed(ProviderError),
    BudgetReached {
        used: u64,
        budget: u64,
    },
    Stopped,
}

struct Prepared {
    provider: Arc<dyn Provider>,
    request: ProviderRequest,
    registry: Registry,
    recall_room_bytes: u64,
}

struct Executed {
    output: ToolOutput,
    timing: Option<Timing>,
}

impl Executed {
    fn refused(text: impl Into<String>) -> Self {
        Self {
            output: ToolOutput::error(text),
            timing: None,
        }
    }
}

fn restored_interaction(call: &ToolCall, saved: &Suspension) -> Executed {
    match tools::saved_interaction(call, saved) {
        Some(output) => Executed {
            output,
            timing: None,
        },
        None => Executed::refused(NOT_REPLAYED),
    }
}

fn saved_denial(call: &ToolCall, saved: Option<&Suspension>) -> Option<Executed> {
    let saved = saved?;
    (saved.tool_call_id == call.id
        && saved.pre_execution
        && saved.kind == SuspensionKind::Approval
        && saved
            .response
            .as_ref()
            .is_some_and(|r| r["verdict"] == "deny"))
    .then(|| {
        Executed::refused(denial_message(
            &PermissionRequest::Tool {
                name: &call.name,
                args: &call.arguments,
            },
            Path::new(""),
            DenySource::User,
        ))
    })
}

/// A failure of the run itself (a row could not be written): the text ends
/// the run as `errored`.
type Fatal = String;

fn fatal(error: io::Error) -> Fatal {
    format!("The session could not be saved: {error}")
}

/// The results of the tool calls of one assistant message on their way
/// into the transcript. A result is written (cut to the text budget of the
/// message, then its row) as soon as it is there and every call before it
/// in the message has been written. So the rows keep the order of the
/// calls, and a result that is finished does not wait for a call after it:
/// when that call waits for the user and the application closes, what was
/// finished before it is in the transcript
/// (docs/CEF_R4_PERMISSIONS.md, 10; docs/CEF_CUTOVER.md, 4.2).
struct ResultWriter<'a> {
    run: &'a Run,
    calls: &'a [ToolCall],
    pending: Mutex<PendingResults>,
}

struct PendingResults {
    /// The results that are there and not written yet, by the place of
    /// their call in the message.
    waiting: Vec<Option<Executed>>,
    /// The place of the first call whose result is not written.
    next: usize,
    budget: BatchBudget,
    /// Every result written so far ends the loop.
    terminate: bool,
    /// A row could not be written: nothing more is.
    failure: Option<Fatal>,
    /// The application is closing while the session waits for an answer:
    /// nothing more is written.
    closed: bool,
}

impl<'a> ResultWriter<'a> {
    fn new(run: &'a Run, calls: &'a [ToolCall]) -> Self {
        Self {
            run,
            calls,
            pending: Mutex::new(PendingResults {
                waiting: calls.iter().map(|_| None).collect(),
                next: 0,
                budget: BatchBudget::default(),
                terminate: true,
                failure: None,
                closed: false,
            }),
        }
    }

    /// Takes the result of the call at `index` and writes every result that
    /// can be written now. The lock is held while rows are written, so two
    /// calls that end at the same time cannot swap their rows.
    fn put(&self, index: usize, executed: Executed) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if pending.closed || pending.failure.is_some() {
            return;
        }
        // The application is closing while the session waits for an
        // answer: what a stopped call returns now is not its result, and
        // the call that asked must stay without one.
        if self.run.detached() {
            pending.closed = true;
            return;
        }
        pending.waiting[index] = Some(executed);
        while pending.next < self.calls.len() {
            let place = pending.next;
            let Some(mut done) = pending.waiting[place].take() else {
                break;
            };
            let call = &self.calls[place];
            pending.next += 1;
            self.run.after_tool(&call.name, &mut done.output);
            pending.terminate &= done.output.terminate;
            pending.budget.apply(
                &call.name,
                &mut done.output,
                self.run.dir(),
                self.run.shared.ids.as_ref(),
            );
            // The place of the `tool.execute.after` hook.
            self.run.emit(EventKind::MessageStart {
                role: MessageRole::ToolResult,
            });
            let written = {
                let mut state = self.run.state();
                let now = self.run.now();
                let timestamp = state.stamp(now);
                state
                    .append(Row::ToolResult(ToolResultRow {
                        timestamp,
                        tool_call_id: call.id.clone(),
                        tool_name: call.name.clone(),
                        content: done.output.content,
                        details: done.output.details,
                        is_error: done.output.is_error,
                        timing: done.timing,
                    }))
                    .and_then(|row_id| {
                        let has_pending =
                            session::load_pending_executions(self.run.dir(), &state.record)
                                .iter()
                                .any(|pe| pe.call_id == call.id);
                        if has_pending {
                            // Flush the appended `ToolResult` row to disk BEFORE clearing
                            // `PendingExecution` so an intervening power loss never loses both.
                            state.transcript.sync()?;
                            session::remove_pending_execution(
                                self.run.dir(),
                                &mut state.record,
                                &call.id,
                            )?;
                            state.save(self.run.dir(), now)?;
                        }
                        Ok(row_id)
                    })
            };
            match written {
                Ok(row_id) => self
                    .run
                    .message_written(MessageRole::ToolResult, row_id, None),
                Err(error) => {
                    pending.failure = Some(fatal(error));
                    return;
                }
            }
        }
    }

    /// Whether every call has its row and all of them end the loop. An
    /// error when a row could not be written.
    fn finish(self) -> Result<bool, Fatal> {
        let pending = self
            .pending
            .into_inner()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(failure) = pending.failure {
            return Err(failure);
        }
        if !pending.closed && pending.next == self.calls.len() {
            let mut state = self.run.state();
            let active_for_run = session::load_pending_executions(self.run.dir(), &state.record)
                .iter()
                .any(|pe| pe.run_id == self.run.run_id);
            if active_for_run {
                let now = self.run.now();
                state.transcript.sync().map_err(fatal)?;
                session::clear_all_pending_executions(self.run.dir(), &mut state.record)
                    .map_err(fatal)?;
                state.save(self.run.dir(), now).map_err(fatal)?;
            }
        }
        Ok(pending.terminate && pending.next == self.calls.len())
    }
}

/// The todo list of the session, as `write_todos` sees it.
struct SessionTodos<'a> {
    session: &'a Session,
    now_ms: i64,
}

impl TodoStore for SessionTodos<'_> {
    fn todos(&self) -> Vec<TodoItem> {
        self.session.lock().record.todos.clone()
    }

    fn set_todos(&self, todos: Vec<TodoItem>) -> Result<(), String> {
        let mut state = self.session.lock();
        state.record.todos = todos;
        state
            .save(&self.session.dir, self.now_ms)
            .map_err(|error| format!("The todo list could not be saved: {error}"))
    }
}

/// The tab table of the session, as the `repl` tool reads and stores it.
struct SessionTabs<'a> {
    session: &'a Session,
    now_ms: i64,
}

impl TabStore for SessionTabs<'_> {
    fn scope(&self) -> TabScope {
        self.session.lock().tab_scope_for_call()
    }

    fn load(&self) -> StoredTabs {
        let state = self.session.lock();
        StoredTabs {
            tabs: state.record.tabs.clone(),
            active: state.record.active_tab.clone(),
        }
    }

    fn save(&self, tabs: &StoredTabs) -> Result<(), String> {
        let mut state = self.session.lock();
        state.record.tabs = tabs.tabs.clone();
        state.record.active_tab = tabs.active.clone();
        state
            .save(&self.session.dir, self.now_ms)
            .map_err(|error| format!("The tab table could not be saved: {error}"))
    }
}

/// Writes the system messages that wait for the model as rows. They reach
/// the model with the next request, the way a steering message does.
pub(super) fn write_system_messages(state: &mut State, now_ms: i64) -> io::Result<usize> {
    let waiting = std::mem::take(&mut state.system_messages);
    let count = waiting.len();
    for (kind, content) in waiting {
        let timestamp = state.stamp(now_ms);
        state.append(Row::SystemMessage(SystemMessageRow {
            subagent_done: None,
            routine_notification: None,
            timestamp,
            kind,
            content,
        }))?;
    }
    Ok(count)
}

/// Writes the steering messages that wait as rows: for each one the row a
/// screen places its bubble with and the user message the model gets, with
/// what is attached to it before it. `live_only` takes only those the loop
/// was given; without it every stored one is taken. Returns the ids of the
/// user rows.
pub(super) fn write_steering(
    shared: &Shared,
    session_id: &str,
    state: &mut State,
    now_ms: i64,
    live_only: bool,
) -> io::Result<Vec<u64>> {
    let mut user_rows = Vec::new();
    loop {
        let position = state
            .record
            .steering_messages
            .iter()
            .position(|item| !live_only || state.live_steering.contains(&item.id));
        let Some(position) = position else {
            return Ok(user_rows);
        };
        let item = state.record.steering_messages[position].clone();
        state.append(Row::Steering(SteeringRow {
            timestamp: item.timestamp,
            steering_id: item.id.clone(),
            content: item.content.clone(),
            after: item.after,
            attachments: item.attachments.clone(),
        }))?;
        // A tab may have left the table while the message waited
        // (docs/CEF_R5_CONTEXT.md, 1.4).
        shared.attach_tabs(session_id, state, &item.attachments);
        user_rows.push(append_user_message(
            shared,
            state,
            now_ms,
            vec![ContentPart::text(item.content)],
            item.attachments,
            item.notes,
            Some(UserMetadata {
                steer: true,
                steering_message_id: Some(item.id.clone()),
                queued_intake_id: None,
            }),
        )?);
        state.record.steering_messages.remove(position);
        state.live_steering.remove(&item.id);
    }
}

/// The part of a streamed message with this index, made when it is new.
fn live_part(
    live: &mut LiveMessage,
    index: usize,
    new: impl FnOnce() -> LivePart,
) -> &mut LivePart {
    while live.parts.len() < index {
        live.parts.push(LivePart::Text {
            text: String::new(),
            phase: None,
        });
    }
    if live.parts.len() == index {
        live.parts.push(new());
    }
    &mut live.parts[index]
}

fn stream_event_index(event: &StreamEvent) -> usize {
    match event {
        StreamEvent::TextStart { index, .. }
        | StreamEvent::TextDelta { index, .. }
        | StreamEvent::TextEnd { index }
        | StreamEvent::ThinkingStart { index }
        | StreamEvent::ThinkingDelta { index, .. }
        | StreamEvent::ThinkingEnd { index }
        | StreamEvent::ToolCallStart { index, .. }
        | StreamEvent::ToolCallDelta { index, .. }
        | StreamEvent::ToolCallEnd { index, .. } => *index,
    }
}

/// Computes the serialized UTF-8 byte length of `Value` in place via a
/// counting `io::Write` sink without heap allocations (`v.to_string()`).
fn json_encoded_bytes(value: &Value) -> usize {
    struct ByteCounter(usize);
    impl io::Write for ByteCounter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut counter = ByteCounter(0);
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}

fn live_message_bytes(live: &LiveMessage) -> usize {
    live.parts
        .iter()
        .map(|part| match part {
            LivePart::Text { text, phase } => {
                text.len().saturating_add(phase.as_ref().map_or(0, String::len))
            }
            LivePart::Thinking { text } => text.len(),
            // `arguments` already holds the streamed (or finalized) JSON text,
            // so `O(1)` `String::len()` avoids `O(N*M)` `Value` re-serialization on every delta.
            LivePart::ToolCall {
                id,
                name,
                arguments,
                ..
            } => id
                .len()
                .saturating_add(name.len())
                .saturating_add(arguments.len()),
        })
        .fold(0usize, usize::saturating_add)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StreamProtocolError(pub String);

pub(super) fn apply_checked_stream_event(
    live: &mut LiveMessage,
    event: &StreamEvent,
) -> Result<(), StreamProtocolError> {
    let mut total_bytes = live_message_bytes(live);
    apply_checked_stream_event_with_counter(live, event, &mut total_bytes)
}

fn apply_checked_stream_event_with_counter(
    live: &mut LiveMessage,
    event: &StreamEvent,
    total_bytes: &mut usize,
) -> Result<(), StreamProtocolError> {
    let event_index = stream_event_index(event);
    if event_index >= MAX_STREAM_PARTS {
        return Err(StreamProtocolError(format!(
            "Stream part index {event_index} exceeds maximum allowed parts ({MAX_STREAM_PARTS})"
        )));
    }
    let end_arg_bytes = match event {
        StreamEvent::ToolCallEnd { arguments, .. } => Some(json_encoded_bytes(arguments)),
        _ => None,
    };
    let added_bytes = match event {
        StreamEvent::TextDelta { delta, .. }
        | StreamEvent::ThinkingDelta { delta, .. }
        | StreamEvent::ToolCallDelta { delta, .. } => delta.len(),
        StreamEvent::ToolCallStart { id, name, .. } => id.len().saturating_add(name.len()),
        StreamEvent::ToolCallEnd { index, .. } => {
            let existing_arg_len = match live.parts.get(*index) {
                Some(LivePart::ToolCall { arguments, .. }) => arguments.len(),
                _ => 0,
            };
            end_arg_bytes.unwrap_or(0).saturating_sub(existing_arg_len)
        }
        StreamEvent::TextStart { phase, .. } => phase.as_ref().map_or(0, String::len),
        StreamEvent::ThinkingStart { .. }
        | StreamEvent::TextEnd { .. }
        | StreamEvent::ThinkingEnd { .. } => 0,
    };
    let next_total = total_bytes.saturating_add(added_bytes);
    if next_total > MAX_STREAM_MESSAGE_BYTES {
        return Err(StreamProtocolError(format!(
            "Streamed assistant message exceeds limit of {MAX_STREAM_MESSAGE_BYTES} bytes"
        )));
    }

    match event {
        StreamEvent::TextDelta { index, delta }
        | StreamEvent::ThinkingDelta { index, delta }
        | StreamEvent::ToolCallDelta { index, delta } => {
            if delta.len() > MAX_SINGLE_STREAM_EVENT_BYTES {
                return Err(StreamProtocolError(format!(
                    "Stream delta of {} bytes exceeds limit of {MAX_SINGLE_STREAM_EVENT_BYTES} bytes",
                    delta.len()
                )));
            }
            if live.finished.contains(index) {
                return Err(StreamProtocolError(format!(
                    "Stream delta received for already finished part index {index}"
                )));
            }
        }
        StreamEvent::TextStart { index, .. }
        | StreamEvent::ThinkingStart { index }
        | StreamEvent::ToolCallStart { index, .. } => {
            if live.finished.contains(index) {
                return Err(StreamProtocolError(format!(
                    "Stream start received for already finished part index {index}"
                )));
            }
        }
        StreamEvent::ToolCallEnd { index, .. } => {
            if live.finished.contains(index) {
                return Err(StreamProtocolError(format!(
                    "Duplicate toolcall_end for already finished part index {index}"
                )));
            }
            if end_arg_bytes.unwrap_or(0) > MAX_SINGLE_STREAM_EVENT_BYTES {
                return Err(StreamProtocolError(format!(
                    "Tool call arguments exceed limit of {MAX_SINGLE_STREAM_EVENT_BYTES} bytes"
                )));
            }
        }
        StreamEvent::TextEnd { index } | StreamEvent::ThinkingEnd { index } => {
            if live.finished.contains(index) {
                return Err(StreamProtocolError(format!(
                    "Duplicate end event for already finished part index {index}"
                )));
            }
        }
    }

    match event {
        StreamEvent::TextStart { index, phase } => {
            *live_part(live, *index, || LivePart::Thinking {
                text: String::new(),
            }) = LivePart::Text {
                text: String::new(),
                phase: phase.clone(),
            };
        }
        StreamEvent::TextDelta { index, delta } => {
            let part = live_part(live, *index, || LivePart::Text {
                text: String::new(),
                phase: None,
            });
            if let LivePart::Text { text, .. } = part {
                text.push_str(delta);
            }
        }
        StreamEvent::ThinkingStart { index } => {
            *live_part(live, *index, || LivePart::Thinking {
                text: String::new(),
            }) = LivePart::Thinking {
                text: String::new(),
            };
        }
        StreamEvent::ThinkingDelta { index, delta } => {
            let part = live_part(live, *index, || LivePart::Thinking {
                text: String::new(),
            });
            if let LivePart::Thinking { text } = part {
                text.push_str(delta);
            }
        }
        StreamEvent::ToolCallStart { index, id, name } => {
            *live_part(live, *index, || LivePart::Thinking {
                text: String::new(),
            }) = LivePart::ToolCall {
                id: id.clone(),
                name: name.clone(),
                arguments: String::new(),
                complete: None,
            };
        }
        StreamEvent::ToolCallDelta { index, delta } => {
            let Some(LivePart::ToolCall { arguments, .. }) = live.parts.get_mut(*index) else {
                return Err(StreamProtocolError(format!(
                    "ToolCallDelta received for unregistered tool call index {index}"
                )));
            };
            arguments.push_str(delta);
        }
        StreamEvent::ToolCallEnd { index, arguments } => {
            let Some(LivePart::ToolCall {
                arguments: text,
                complete,
                ..
            }) = live.parts.get_mut(*index)
            else {
                return Err(StreamProtocolError(format!(
                    "ToolCallEnd received for unregistered tool call index {index}"
                )));
            };
            if text.is_empty() {
                *text = arguments.to_string();
            }
            *complete = Some(arguments.clone());
        }
        StreamEvent::TextEnd { .. } | StreamEvent::ThinkingEnd { .. } => {}
    }
    if let StreamEvent::TextEnd { index }
    | StreamEvent::ThinkingEnd { index }
    | StreamEvent::ToolCallEnd { index, .. } = event
    {
        if !live.finished.contains(index) {
            live.finished.push(*index);
        }
    }
    *total_bytes = next_total;
    Ok(())
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn apply_stream_event(live: &mut LiveMessage, event: &StreamEvent) {
    let _ = apply_checked_stream_event(live, event);
}

/// What is kept of a message a steering message cut short: the parts the
/// provider had finished. A piece of text that was still being written and
/// a tool call whose arguments had not all come are dropped
/// (docs/CEF_R9_SESSIONS.md, 3).
pub(super) fn finished_content(live: Option<LiveMessage>) -> Vec<AssistantContent> {
    let Some(mut live) = live else {
        return Vec::new();
    };
    let finished = std::mem::take(&mut live.finished);
    let parts = std::mem::take(&mut live.parts)
        .into_iter()
        .enumerate()
        .filter(|(index, _)| finished.contains(index))
        .map(|(_, part)| part)
        .collect();
    partial_content(Some(LiveMessage {
        timestamp: live.timestamp,
        parts,
        finished: Vec::new(),
    }))
}

/// What is kept of a message that failed or was stopped while it was
/// streamed: its text and thinking so far and the tool calls that had
/// arrived completely. Empty parts are left out.
fn partial_content(live: Option<LiveMessage>) -> Vec<AssistantContent> {
    live.map(|live| live.parts)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|part| match part {
            LivePart::Text { text, phase } => {
                (!text.is_empty()).then_some(AssistantContent::Text { text, phase })
            }
            LivePart::Thinking { text } => {
                (!text.is_empty()).then_some(AssistantContent::Thinking { thinking: text })
            }
            LivePart::ToolCall {
                id, name, complete, ..
            } => complete.map(|arguments| AssistantContent::ToolCall {
                id,
                name,
                arguments,
            }),
        })
        .collect()
}

/// What is added to the session part of the prompt for one model call:
/// `<final_confirm>` when the session asks before an action that cannot be
/// taken back, which is exactly when the tool for it is registered.
/// `<routine_instructions>` comes with R10.
fn runtime_additions(registry: &Registry) -> String {
    if registry.contains(REQUEST_ACTION_CONFIRMATION) {
        prompt::FINAL_CONFIRM.to_owned()
    } else {
        String::new()
    }
}

impl Run {
    pub(super) fn new(
        shared: Arc<Shared>,
        session: Arc<Session>,
        run_id: String,
        turn_id: String,
        cancel: CancelToken,
    ) -> Self {
        let inventory = Mutex::new(TurnInventory::start(&session.dir));
        Self {
            shared,
            session,
            run_id,
            turn_id,
            cancel,
            seq: Mutex::new(0),
            budget: Mutex::new(RunBudget::new()),
            evaluator: Mutex::new(None),
            mcp: OnceLock::new(),
            inventory,
        }
    }

    fn budget(&self) -> MutexGuard<'_, RunBudget> {
        self.budget
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// The tools of the MCP servers of this run. The snapshot of the
    /// catalog is taken the first time and the names the session loaded
    /// before are put back from `tool_state`.
    fn mcp_tools(&self) -> Option<Arc<McpToolSet>> {
        self.mcp
            .get_or_init(|| {
                let host = self.shared.mcp.as_ref()?;
                let stored = self.state().record.tool_state.loaded_mcp_tools.clone();
                McpToolSet::new(Arc::clone(host), &stored)
            })
            .clone()
    }

    /// The tool set, when it was taken already.
    fn mcp_tools_if_set(&self) -> Option<Arc<McpToolSet>> {
        self.mcp.get().cloned().flatten()
    }

    /// The tool set of the next model call.
    fn assemble(&self, conditions: &ToolConditions) -> Registry {
        if conditions.text_only {
            return Registry::default();
        }
        let cwd = PathBuf::from(&self.state().record.cwd);
        let skills = skills::search_entries(&self.shared.skills.skills(&cwd));
        tools::assemble_with_hosts(
            conditions,
            &self.shared.extra_tools,
            self.mcp_tools().as_ref(),
            &skills,
            tools::ToolHosts {
                history: self.shared.history.as_ref(),
                notice: self.shared.notice.as_ref(),
                routine_notify: self.shared.routine_notify.as_ref(),
                routine_update: self.shared.routine_update.as_ref(),
                subagent: self.shared.subagent.as_ref(),
            },
        )
    }

    fn emit(&self, kind: EventKind) {
        let mut seq = self.seq.lock().unwrap_or_else(|error| error.into_inner());
        *seq += 1;
        let session_seq = self.session.next_session_seq();
        (self.shared.sink)(Event {
            session_id: self.session.id.clone(),
            run_id: self.run_id.clone(),
            seq: *seq,
            session_seq,
            kind,
        });
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.session.lock()
    }

    fn inventory(&self) -> MutexGuard<'_, TurnInventory> {
        self.inventory
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn now(&self) -> i64 {
        self.shared.clock.now_ms()
    }

    fn dir(&self) -> &Path {
        &self.session.dir
    }

    /// The status a stopped run ends with.
    /// Whether the model has something to answer: the last message it would
    /// be sent is not its own.
    fn awaits_model(&self) -> bool {
        let state = self.state();
        let messages = context::to_model_messages(
            &state.rows,
            &ConvertOptions {
                session_dir: self.dir(),
                guard_tool_output: false,
            },
        );
        !matches!(messages.last(), None | Some(ModelMessage::Assistant { .. }))
    }

    fn stopped_status(&self) -> SessionStatus {
        // The application is closing: the run ends without saying so, and
        // the session is taken up again at the next start.
        if self.detached() {
            return SessionStatus::Suspended;
        }
        match self.cancel.reason() {
            Some(CancelReason::Abort) => SessionStatus::Aborted,
            _ => SessionStatus::Interrupted,
        }
    }

    fn message_written(&self, role: MessageRole, row_id: u64, stop_reason: Option<StopReason>) {
        self.emit(EventKind::MessageEnd {
            role,
            row_id,
            stop_reason,
        });
    }

    /// The loop of docs/CEF_R2_AGENT_RUNTIME.md, 3.2, from step 2 on. The
    /// rows of step 1 (`user_rows`) were written by the command. With
    /// `resume` the run begins with the tool calls the session waited in.
    /// `Suspended` comes back when the application closes while the session
    /// waits for an answer: the run ends and the question stays.
    fn drive(
        &self,
        user_rows: Vec<u64>,
        recall_row: Option<u64>,
        entry: Entry,
    ) -> Result<SessionStatus, Fatal> {
        self.emit(EventKind::AgentStart);
        self.emit(EventKind::TurnStart);
        self.announce_user_rows(&user_rows);
        // Before anything else: the results belong right after the message
        // whose calls they answer.
        let resume = match entry {
            Entry::Fresh => false,
            Entry::Answered => {
                self.resume_suspended()?;
                true
            }
            Entry::Restarted => self.resume_restarted()?,
        };
        if resume {
            self.emit(EventKind::TurnEnd);
            if self.detached() {
                return Ok(SessionStatus::Suspended);
            }
            if self.cancel.is_cancelled() {
                return Ok(self.stopped_status());
            }
        }
        // A steering message that outlived a failed run goes in with the
        // first request of this one.
        let budget_notice_written = entry == Entry::Restarted && self.budget_notice_written();
        let steered = self.take_steering()?;
        let mut recall_question = recall_row
            .filter(|_| steered == 0)
            .and_then(|row_id| self.recall_question(row_id));
        let mut first = !resume;
        // The answer of the model was complete and only the end of the turn
        // was missing: there is nothing to ask it, so the run goes on as
        // one does that has finished its answer.
        if budget_notice_written
            || (entry == Entry::Restarted && !resume && steered == 0 && !self.awaits_model())
        {
            // The old question had already finished before the app closed.
            *self.inventory() = TurnInventory::default();
            match self.take_follow_up(&mut recall_question)? {
                Some(row_id) => self.announce_user_rows(&[row_id]),
                None => return Ok(SessionStatus::Idle),
            }
        }
        loop {
            if let Err(limit) = self.budget().check_before_step() {
                if self.cancel.is_cancelled() {
                    return Ok(self.stopped_status());
                }
                self.write_limit_notice(limit)?;
                match self.take_follow_up(&mut recall_question)? {
                    Some(row_id) => {
                        self.budget().reset_for_follow_up();
                        self.announce_user_rows(&[row_id]);
                        self.emit(EventKind::TurnStart);
                    }
                    None => return Ok(SessionStatus::Idle),
                }
            } else if !first {
                self.emit(EventKind::TurnStart);
            }
            first = false;
            let step_started = Instant::now();
            let approval_before_model = self.budget().approval_waited;
            let outcome = self.model_call(recall_question.as_deref())?;
            let approval_during_model = self
                .budget()
                .approval_waited
                .saturating_sub(approval_before_model);
            let active_model = step_started.elapsed().saturating_sub(approval_during_model);
            let step_budget_res = {
                let mut budget = self.budget();
                budget
                    .record_step()
                    .and_then(|()| budget.add_active(active_model))
            };
            let (calls, registry, length, preempted) = match outcome {
                ModelOutcome::Message {
                    calls,
                    registry,
                    length,
                    preempted,
                } => (calls, registry, length, preempted),
                ModelOutcome::Failed(message) => {
                    self.emit(EventKind::TurnEnd);
                    self.state().error = Some(message.clone());
                    self.emit(EventKind::AgentError { message });
                    return Ok(SessionStatus::Errored);
                }
                ModelOutcome::Stopped => {
                    self.emit(EventKind::TurnEnd);
                    return Ok(self.stopped_status());
                }
                ModelOutcome::BudgetReached { used, budget } => {
                    if self.cancel.is_cancelled() {
                        self.emit(EventKind::TurnEnd);
                        return Ok(self.stopped_status());
                    }
                    self.write_budget_notice(used, budget)?;
                    self.emit(EventKind::TurnEnd);
                    if self.cancel.is_cancelled() {
                        return Ok(self.stopped_status());
                    }
                    match self.take_follow_up(&mut recall_question)? {
                        Some(row_id) => {
                            self.budget().reset_for_follow_up();
                            self.announce_user_rows(&[row_id]);
                        }
                        None => return Ok(SessionStatus::Idle),
                    }
                    continue;
                }
            };
            if let Err(limit) = step_budget_res {
                if !calls.is_empty() {
                    self.reject_limit_calls(&calls, limit)?;
                }
                self.write_limit_notice(limit)?;
                self.emit(EventKind::TurnEnd);
                if self.cancel.is_cancelled() {
                    return Ok(self.stopped_status());
                }
                match self.take_follow_up(&mut recall_question)? {
                    Some(row_id) => {
                        self.budget().reset_for_follow_up();
                        self.announce_user_rows(&[row_id]);
                    }
                    None => return Ok(SessionStatus::Idle),
                }
                continue;
            }
            let mut had_results = false;
            let mut terminate = false;
            if !calls.is_empty() {
                if !length {
                    if let Err(limit) = self.budget().record_tool_calls(calls.len()) {
                        self.reject_limit_calls(&calls, limit)?;
                        self.write_limit_notice(limit)?;
                        self.emit(EventKind::TurnEnd);
                        if self.cancel.is_cancelled() {
                            return Ok(self.stopped_status());
                        }
                        match self.take_follow_up(&mut recall_question)? {
                            Some(row_id) => {
                                self.budget().reset_for_follow_up();
                                self.announce_user_rows(&[row_id]);
                            }
                            None => return Ok(SessionStatus::Idle),
                        }
                        continue;
                    }
                }
                let tools_started = Instant::now();
                let approval_before_tools = self.budget().approval_waited;
                let written = if length {
                    self.reject_truncated_calls(&calls)
                } else {
                    self.execute_tools(&registry, &calls)
                };
                if self.detached() {
                    self.emit(EventKind::TurnEnd);
                    return Ok(SessionStatus::Suspended);
                }
                terminate = written?;
                had_results = true;
                let approval_during_tools = self
                    .budget()
                    .approval_waited
                    .saturating_sub(approval_before_tools);
                let active_tools = tools_started
                    .elapsed()
                    .saturating_sub(approval_during_tools);
                if let Err(limit) = self.budget().add_active(active_tools) {
                    self.write_limit_notice(limit)?;
                    self.emit(EventKind::TurnEnd);
                    if self.cancel.is_cancelled() {
                        return Ok(self.stopped_status());
                    }
                    match self.take_follow_up(&mut recall_question)? {
                        Some(row_id) => {
                            self.budget().reset_for_follow_up();
                            self.announce_user_rows(&[row_id]);
                        }
                        None => return Ok(SessionStatus::Idle),
                    }
                    continue;
                }
            }
            self.emit(EventKind::TurnEnd);
            if self.cancel.is_cancelled() {
                return Ok(self.stopped_status());
            }
            // Every steering message that waits goes into the next request.
            let steered = self.take_steering()?;
            if steered > 0 {
                recall_question = None;
            }
            // A call that was cut short was no answer: the model is asked
            // again, also when the message that cut it is gone meanwhile.
            if (had_results && !terminate) || steered > 0 || preempted {
                continue;
            }
            // Nothing is left to do: one follow-up message, if one waits.
            match self.take_follow_up(&mut recall_question)? {
                Some(row_id) => {
                    self.budget().reset_for_follow_up();
                    self.announce_user_rows(&[row_id]);
                }
                None if self.detached() => return Ok(SessionStatus::Suspended),
                None => return Ok(SessionStatus::Idle),
            }
        }
    }

    /// Writes the steering messages the loop was given as rows. Returns how
    /// many there were.
    fn take_steering(&self) -> Result<usize, Fatal> {
        let (rows, notes) = {
            let mut state = self.state();
            let now = self.now();
            // What the host has to tell the model (a tab of the session
            // closed) goes in at the same place.
            let notes = write_system_messages(&mut state, now).map_err(fatal)?
                + state
                    .write_subagent_events(self.dir(), now)
                    .map_err(fatal)?;
            let rows = write_steering(&self.shared, &self.session.id, &mut state, now, true)
                .map_err(fatal)?;
            if !rows.is_empty() {
                state.save(self.dir(), now).map_err(fatal)?;
                self.shared.sync_browser_tab_scope(&self.session.id, &state);
            }
            (rows, notes)
        };
        self.announce_user_rows(&rows);
        Ok(rows.len() + notes)
    }

    fn announce_user_rows(&self, rows: &[u64]) {
        for row_id in rows {
            self.emit(EventKind::MessageStart {
                role: MessageRole::User,
            });
            self.message_written(MessageRole::User, *row_id, None);
        }
    }

    /// Reads only the newly accepted row. Secret checking runs after the
    /// session lock is released, including for a secret beyond the prefix.
    fn recall_question(&self, row_id: u64) -> Option<String> {
        self.shared.recall.as_ref()?;
        let text = {
            let state = self.state();
            let record = &state.record;
            if !is_ordinary_conversation(record) || record.fork.is_some() {
                return None;
            }
            let index = state
                .rows
                .binary_search_by_key(&row_id, |row| row.id)
                .ok()?;
            match &state.rows[index].row {
                Row::User(row) if !row.is_steer() => joined_text(&row.content),
                _ => return None,
            }
        };
        let text = text.trim();
        if text.is_empty() || detect_secret(text).is_some() {
            return None;
        }
        Some(text.chars().take(RECALL_QUERY_CHARS).collect())
    }

    /// Takes the first follow-up message the loop was given and writes it
    /// as a user row. It begins a new turn on the screen, so the final
    /// answer has not begun yet.
    fn take_follow_up(&self, recall_question: &mut Option<String>) -> Result<Option<u64>, Fatal> {
        let mut state = self.state();
        let position = state
            .record
            .queued_messages
            .iter()
            .position(|item| state.live_queue.contains(&item.timestamp));
        let Some(position) = position else {
            return Ok(None);
        };
        self.record_artifacts(&mut state);
        let item = state.record.queued_messages.remove(position);
        state.live_queue.remove(&item.timestamp);
        let now = self.now();
        let row_id = append_follow_up(&self.shared, &self.session.id, &mut state, now, item)
            .map_err(fatal)?;
        if let Some(run) = state.run.as_mut() {
            run.final_started = false;
        }
        #[cfg(test)]
        if self.shared.follow_up_save_fault.swap(false, Ordering::AcqRel) {
            state.detach = true;
            return Ok(None);
        }
        state.save(self.dir(), now).map_err(fatal)?;
        self.shared.sync_browser_tab_scope(&self.session.id, &state);
        drop(state);
        *recall_question = self.recall_question(row_id);
        Ok(Some(row_id))
    }

    fn record_artifacts(&self, state: &mut State) {
        let mut changes = self.inventory().close(self.dir());
        if changes.is_empty() {
            return;
        }
        let mut answer = None;
        for stored in current_question_rows(state) {
            match &stored.row {
                Row::Assistant(row) if answer.is_none() => {
                    answer = Some((stored.id, row.timestamp));
                }
                // These results already describe how the path changed. REPL
                // reports give a path but can mean either a write or an edit.
                Row::ToolResult(row)
                    if !row.is_error
                        && matches!(row.tool_name.as_str(), "write_file" | "edit_file") =>
                {
                    if let Some(paths) = row.details["filesChanged"].as_array() {
                        for path in paths.iter().filter_map(Value::as_str) {
                            changes.remove(path);
                        }
                    }
                }
                _ => {}
            }
        }
        let Some((answer_row_id, answer_at)) = answer else {
            return;
        };
        if !changes.is_empty() {
            let files = changes
                .into_iter()
                .take(crate::session_artifacts::MAX_ENTRIES)
                .map(|(path, created)| ArtifactChange { path, created })
                .collect();
            let timestamp = state.stamp(self.now());
            let _ = state.append(Row::TurnArtifacts(TurnArtifactsRow {
                timestamp,
                answer_row_id,
                answer_at,
                files,
            }));
        }
    }

    /// Counts only recorded provider totals since the last independent
    /// question. Queued follow-ups start their own questions within a run.
    fn reached_token_budget(&self) -> Option<(u64, u64)> {
        let budget = u64::from(self.shared.turn_token_budget()?.get());
        let state = self.state();
        let used = current_question_rows(&state)
            .filter_map(|stored| match &stored.row {
                Row::Assistant(row) => row.usage.as_ref()?.total_tokens,
                _ => None,
            })
            .fold(0u64, u64::saturating_add);
        (used >= budget).then_some((used, budget))
    }

    /// A shutdown can leave the notice written while the run is still open.
    fn budget_notice_written(&self) -> bool {
        current_question_rows(&self.state()).any(|stored| {
            matches!(&stored.row, Row::SystemMessage(row) if row.kind == TURN_TOKEN_BUDGET_NOTICE_KIND)
        })
    }

    fn write_budget_notice(&self, used: u64, budget: u64) -> Result<(), Fatal> {
        let mut state = self.state();
        let timestamp = state.stamp(self.now());
        state
            .append(Row::SystemMessage(SystemMessageRow {
                timestamp,
                kind: TURN_TOKEN_BUDGET_NOTICE_KIND.into(),
                content: format!(
                    "이 질문의 토큰 예산에 도달해 추가 모델 요청을 중단했습니다. 제공자가 보고한 사용량은 {used}토큰이며, 설정한 예산은 {budget}토큰입니다."
                ),
                routine_notification: None,
                subagent_done: None,
            }))
            .map_err(fatal)?;
        Ok(())
    }

    fn write_limit_notice(&self, limit: LimitKind) -> Result<(), Fatal> {
        let mut state = self.state();
        let timestamp = state.stamp(self.now());
        state
            .append(Row::SystemMessage(SystemMessageRow {
                timestamp,
                kind: RUN_LIMIT_NOTICE_KIND.into(),
                content: limit.notice_text(),
                routine_notification: None,
                subagent_done: None,
            }))
            .map_err(fatal)?;
        Ok(())
    }

    /// One model call with its retries (docs/CEF_R2_AGENT_RUNTIME.md, 3.3).
    fn model_call(&self, recall_question: Option<&str>) -> Result<ModelOutcome, Fatal> {
        let policy = self.shared.retry;
        let mut attempt = 0u32;
        loop {
            if self.cancel.is_cancelled() {
                return Ok(ModelOutcome::Stopped);
            }
            let ended = |success: bool, final_error: Option<String>| {
                if attempt > 0 {
                    self.emit(EventKind::AutoRetryEnd {
                        success,
                        attempt,
                        final_error,
                    });
                }
            };
            if let Some((used, budget)) = self.reached_token_budget() {
                ended(false, None);
                return Ok(ModelOutcome::BudgetReached { used, budget });
            }
            match self.attempt(recall_question)? {
                Attempt::Done {
                    calls,
                    registry,
                    length,
                    preempted,
                } => {
                    ended(true, None);
                    return Ok(ModelOutcome::Message {
                        calls,
                        registry,
                        length,
                        preempted,
                    });
                }
                Attempt::Stopped => {
                    ended(false, Some(RETRY_CANCELLED.into()));
                    return Ok(ModelOutcome::Stopped);
                }
                Attempt::BudgetReached { used, budget } => {
                    ended(false, None);
                    return Ok(ModelOutcome::BudgetReached { used, budget });
                }
                Attempt::Failed(error) => {
                    if !error.kind.is_retryable() || attempt >= policy.max_retries {
                        ended(false, Some(error.message.clone()));
                        return Ok(ModelOutcome::Failed(error.message));
                    }
                    // The failed message stays in the transcript and is
                    // left out of the next request.
                    attempt += 1;
                    let delay_ms = policy.delay_ms(attempt);
                    self.state().retry = Some(RetryInfo {
                        attempt,
                        max_attempts: policy.max_retries,
                        delay_ms,
                    });
                    self.emit(EventKind::AutoRetryStart {
                        attempt,
                        max_attempts: policy.max_retries,
                        delay_ms,
                        error_message: error.message,
                    });
                    let waited = self.shared.clock.sleep(delay_ms, &self.cancel);
                    self.state().retry = None;
                    if !waited {
                        self.emit(EventKind::AutoRetryEnd {
                            success: false,
                            attempt,
                            final_error: Some(RETRY_CANCELLED.into()),
                        });
                        return Ok(ModelOutcome::Stopped);
                    }
                }
            }
        }
    }

    /// Builds the request of the next model call: the provider with usable
    /// credentials, the tool list (a change is declared in a `system` row),
    /// the prompt (built again when what it was built from changed) and the
    /// rows as model messages.
    fn prepare(&self) -> Result<Result<Prepared, ProviderError>, Fatal> {
        let shared = &self.shared;
        // Read at every call: a change of the options during a run is in
        // the next request.
        let (model, conditions, mut options) = {
            let state = self.state();
            let record = &state.record;
            let conditions = tool_conditions(&state);
            let caps =
                model_options::capabilities(&record.model.id, state.settings.model_info.as_ref());
            let chosen = model_options::resolve(record.thinking_level, record.fast_mode, &caps);
            let options = RequestOptions {
                thinking_level: if conditions.text_only {
                    None
                } else {
                    chosen.effort
                },
                fast_mode: !conditions.text_only && chosen.fast,
                turn_state_session_id: (record.fork.is_some()
                    || record.side_chat_parent_id.is_some())
                .then(|| self.session.id.clone()),
                ..RequestOptions::default()
            };
            (record.model.clone(), conditions, options)
        };
        let provider = match shared.providers.provider(&model) {
            Ok(provider) => provider,
            Err(message) => return Ok(Err(ProviderError::new(ProviderErrorKind::Other, message))),
        };
        if let Err(error) = provider.ensure_credentials(&self.cancel) {
            return Ok(Err(error));
        }
        let registry = self.assemble(&conditions);
        let skill_list = if conditions.text_only {
            Vec::new()
        } else {
            let cwd = PathBuf::from(&self.state().record.cwd);
            skills::listing(&self.shared.skills.skills(&cwd))
        };
        let now = self.now();
        let zone = shared.clock.zone(now);

        let mut guard = self.state();
        let state = &mut *guard;
        // A child may have finished while credentials and tools were prepared.
        let background_events = state
            .write_subagent_events(self.dir(), now)
            .map_err(fatal)?;
        let names = state
            .record
            .fork
            .as_ref()
            .filter(|_| !conditions.text_only)
            .map_or_else(
                || registry.names(),
                |fork| {
                    fork.prompt
                        .tools
                        .iter()
                        .map(|spec| spec.name.clone())
                        .collect()
                },
            );
        let declared: HashSet<&str> = state
            .declared_tools
            .iter()
            .flatten()
            .map(String::as_str)
            .collect();
        let current: HashSet<&str> = names.iter().map(String::as_str).collect();
        if state.declared_tools.is_none() || declared != current {
            let added: Vec<String> = names
                .iter()
                .filter(|name| !declared.contains(name.as_str()))
                .cloned()
                .collect();
            let removed: Vec<String> = state
                .declared_tools
                .iter()
                .flatten()
                .filter(|name| !current.contains(name.as_str()))
                .cloned()
                .collect();
            let timestamp = state.stamp(now);
            state
                .append(Row::System(SystemRow {
                    timestamp,
                    content: String::new(),
                    tools_added: (!added.is_empty()).then_some(added),
                    tools_removed: (!removed.is_empty()).then_some(removed),
                }))
                .map_err(fatal)?;
            state.declared_tools = Some(names.clone());
        }

        // The tools `search_tools` loaded stay with the session.
        if let Some(mcp) = self.mcp_tools_if_set() {
            let loaded = mcp.loaded();
            if state.record.tool_state.loaded_mcp_tools != loaded {
                state.record.tool_state.loaded_mcp_tools = loaded;
                state.save(self.dir(), now).map_err(fatal)?;
            }
        }
        let (session_id, system_shared, system_session, specs) = if conditions.text_only {
            let instruction = prompt::CHAT_SYSTEM;
            let context = prompt::contexts(&state.settings.contexts);
            let stored = format!("{instruction}{context}");
            if state.record.system_prompt != stored {
                state.record.system_prompt = stored;
                state.record.prompt_signature.clear();
                state.save(self.dir(), now).map_err(fatal)?;
            }
            (
                self.session.id.clone(),
                instruction.to_owned(),
                context,
                Vec::new(),
            )
        } else if let Some(fork) = &state.record.fork {
            let parent_id = state
                .record
                .parent_id
                .as_ref()
                .ok_or("A fork has no parent.")?;
            (
                parent_id.clone(),
                fork.prompt.system_shared.clone(),
                fork.prompt.system_session.clone(),
                fork.prompt.tools.clone(),
            )
        } else {
            let cwd = PathBuf::from(&state.record.cwd);
            let inputs = PromptInputs {
                tools: &names,
                permission_mode: state.record.permission_mode,
                contexts: &state.settings.contexts,
                skills: &skill_list,
                cwd: &cwd,
                session_dir: self.dir(),
                account_root: &shared.account_root,
                timezone: &zone.name,
                routine: state.settings.routine.as_ref(),
                subagent: (conditions.has_parent
                    && !conditions.is_routine
                    && !conditions.side_chat)
                    .then_some(conditions.read_only_subagent),
            };
            let signature = prompt::signature(&inputs);
            if state.record.system_prompt.is_empty() || state.record.prompt_signature != signature {
                state.record.system_prompt = prompt::build(&inputs);
                state.record.prompt_signature = signature;
                state.save(self.dir(), now).map_err(fatal)?;
            }
            let (shared_part, session_part) = prompt::split(&state.record.system_prompt);
            let mut session_part = session_part.to_owned();
            let additions = runtime_additions(&registry);
            if !additions.is_empty() {
                session_part.push_str("\n\n");
                session_part.push_str(&additions);
            }
            // The provider keys its prompt cache on the shared segment.
            // A side chat reuses it while retaining its own paths and tools.
            (
                state
                    .record
                    .side_chat_parent_id
                    .as_ref()
                    .unwrap_or(&self.session.id)
                    .clone(),
                state
                    .record
                    .side_chat_system_shared
                    .clone()
                    .unwrap_or_else(|| shared_part.to_owned()),
                session_part,
                registry.specs(),
            )
        };
        let conversion = ConvertOptions {
            session_dir: self.dir(),
            guard_tool_output: !is_high_capability_model(&model.id),
        };
        let messages = if conditions.text_only {
            match context::to_claude_model_messages(&state.rows, &conversion) {
                Ok(messages) => {
                    options.image_provenance =
                        context::claude_current_turn_image_provenance(&state.rows);
                    messages
                }
                Err(error) => return Ok(Err(ProviderError::new(ProviderErrorKind::Other, error))),
            }
        } else {
            context::to_model_messages(&state.rows, &conversion)
        };
        drop(guard);

        let payload_bytes =
            context::estimate_payload_bytes(&system_shared, &system_session, &specs, &messages);
        if self.budget().check_payload_bytes(payload_bytes).is_err() {
            return Ok(Err(ProviderError::new(
                ProviderErrorKind::ContextOverflow,
                CONTEXT_OVERFLOW,
            )));
        }

        // Room for the answer is checked only when the size of the context
        // window is known.
        let mut recall_room_bytes = u64::MAX;
        if let Some(window) = provider.context_window(&model) {
            let tools_tokens: u64 = specs
                .iter()
                .map(|spec| {
                    context::estimate_tokens_accurate(&spec.name)
                        .saturating_add(context::estimate_tokens_accurate(&spec.description))
                        .saturating_add(context::estimate_tokens_accurate(
                            &spec.parameters.to_string(),
                        ))
                })
                .fold(0u64, u64::saturating_add);
            let used = context::estimate_tokens(&system_shared, &messages)
                .saturating_add(context::estimate_tokens_accurate(&system_session))
                .saturating_add(tools_tokens);
            if used.saturating_add(OUTPUT_RESERVE_TOKENS) > window {
                return Ok(Err(ProviderError::new(
                    ProviderErrorKind::ContextOverflow,
                    CONTEXT_OVERFLOW,
                )));
            }
            recall_room_bytes = (window - used - OUTPUT_RESERVE_TOKENS).saturating_mul(4);
        }
        if background_events > 0 {
            recall_room_bytes = 0;
        }
        Ok(Ok(Prepared {
            provider,
            request: ProviderRequest {
                session_id,
                model,
                system_shared,
                system_session,
                messages,
                tools: specs,
                options,
            },
            registry,
            recall_room_bytes,
        }))
    }

    /// Takes a stream event into the message that is being written, and
    /// marks where the final answer of the turn begins and where work goes
    /// on after it.
    fn stream_event(
        &self,
        event: StreamEvent,
        failure: &mut Option<Fatal>,
        protocol_error: &mut Option<StreamProtocolError>,
        streamed_bytes: &mut usize,
    ) {
        if protocol_error.is_some() {
            return;
        }
        {
            let mut state = self.state();
            let has_call = state.live.as_ref().is_some_and(|live| {
                live.parts
                    .iter()
                    .any(|part| matches!(part, LivePart::ToolCall { .. }))
            });
            let final_started = state.run.as_ref().is_some_and(|run| run.final_started);
            if let Some(live) = state.live.as_mut() {
                if let Err(err) =
                    apply_checked_stream_event_with_counter(live, &event, streamed_bytes)
                {
                    protocol_error.get_or_insert(err);
                    return;
                }
            }
            let mark = match &event {
                StreamEvent::TextStart {
                    phase: Some(phase), ..
                } if phase == FINAL_ANSWER_PHASE && !has_call && !final_started => {
                    Some(LifecycleEvent::FinalStarted)
                }
                StreamEvent::ToolCallStart { .. } if final_started => Some(LifecycleEvent::Resumed),
                _ => None,
            };
            if let Some(mark) = mark {
                let timestamp = state.stamp(self.now());
                let written = state.append(Row::TurnLifecycle(TurnLifecycleRow {
                    timestamp,
                    event: mark,
                    turn_id: self.turn_id.clone(),
                    run_id: self.run_id.clone(),
                    status: None,
                }));
                match written {
                    Ok(_) => {
                        if let Some(run) = state.run.as_mut() {
                            run.final_started = mark == LifecycleEvent::FinalStarted;
                        }
                    }
                    Err(error) => {
                        failure.get_or_insert(fatal(error));
                    }
                }
            }
        }
        self.emit(EventKind::MessageUpdate { update: event });
    }

    /// One try of a model call. Whatever comes of it is written as one
    /// assistant row.
    fn attempt(&self, recall_question: Option<&str>) -> Result<Attempt, Fatal> {
        let (mut provider_id, mut model_id) = {
            let state = self.state();
            (
                state.record.model.provider.clone(),
                state.record.model.id.clone(),
            )
        };
        let prepared = self.prepare()?;
        let (timestamp, rows_before) = {
            let mut state = self.state();
            let rows_before = state.rows.len();
            let timestamp = state.stamp(self.now());
            state.live = Some(LiveMessage {
                timestamp,
                parts: Vec::new(),
                finished: Vec::new(),
            });
            // From here on a steering message cuts the call short. One that
            // came since the request was put together is not in it: the
            // call is cut before it begins.
            let waits = state
                .record
                .steering_messages
                .iter()
                .any(|item| state.live_steering.contains(&item.id));
            if let Some(run) = state.run.as_mut() {
                run.streaming = prepared.is_ok();
                if run.streaming && waits && self.shared.steer_preempts {
                    run.cancel.preempt();
                }
            }
            (timestamp, rows_before)
        };
        self.emit(EventKind::MessageStart {
            role: MessageRole::Assistant,
        });

        let mut failure: Option<Fatal> = None;
        let mut protocol_error: Option<StreamProtocolError> = None;
        let mut registry = None;
        let mut model_request = None;
        let result = match prepared {
            Err(error) => Err(error),
            Ok(mut prepared) => {
                provider_id.clone_from(&prepared.request.model.provider);
                model_id.clone_from(&prepared.request.model.id);
                let mut refreshed = false;
                let base_prompt_len = prepared.request.system_session.len();
                let mut streamed_bytes: usize;
                let result = loop {
                    protocol_error = None;
                    streamed_bytes = 0;
                    let block = recall_question
                        .filter(|_| prepared.recall_room_bytes > 2 && !self.cancel.is_cancelled())
                        .and_then(|question| {
                            let host = self.shared.recall.as_ref()?;
                            host(&self.session.id, question)
                        })
                        .filter(|block| {
                            !block.is_empty()
                                && (block.len() as u64).saturating_add(2)
                                    <= prepared.recall_room_bytes
                        });
                    if let Some(block) = block {
                        prepared.request.system_session.push_str("\n\n");
                        prepared.request.system_session.push_str(&block);
                    }
                    let result = self.stream_with_browser_scope(&prepared, &mut |event| {
                        self.stream_event(
                            event,
                            &mut failure,
                            &mut protocol_error,
                            &mut streamed_bytes,
                        )
                    });
                    // Forks capture the base prompt. A retry checks consent again.
                    prepared.request.system_session.truncate(base_prompt_len);
                    // An OAuth provider that refuses the credentials gets
                    // fresh ones and one more try.
                    let refused =
                        matches!(&result, Err(error) if error.kind == ProviderErrorKind::Auth);
                    if !refused || refreshed || self.cancel.is_cancelled() {
                        break result;
                    }
                    refreshed = true;
                    match prepared.provider.refresh_credentials(&self.cancel) {
                        Ok(true) => {
                            if let Some((used, budget)) = self.reached_token_budget() {
                                let mut state = self.state();
                                state.live = None;
                                if let Some(run) = state.run.as_mut() {
                                    run.streaming = false;
                                }
                                self.cancel.clear_preempt();
                                return Ok(Attempt::BudgetReached { used, budget });
                            }
                            // What the refused try had streamed is dropped.
                            self.state().live = Some(LiveMessage {
                                timestamp,
                                parts: Vec::new(),
                                finished: Vec::new(),
                            });
                        }
                        Ok(false) => break result,
                        Err(error) => break Err(error),
                    }
                };
                registry = Some(prepared.registry);
                model_request = Some(prepared.request);
                result
            }
        };

        // The call is over: a steering message that comes now waits for the
        // next one. Whether one cut this call short (and no stop came).
        let preempted = {
            let mut state = self.state();
            // A provider can finish at the same time as shutdown. Keep the open
            // native call as the last assistant row for its restored decision.
            if state.detach {
                state.live = None;
                return Ok(Attempt::Stopped);
            }
            if let Some(run) = state.run.as_mut() {
                run.streaming = false;
            }
            self.cancel.clear_preempt()
        };
        // The streamed message stays in the state until its row is written,
        // so a screen never sees neither of them.
        let live = self.state().live.clone();
        let cut_short = preempted
            && !self.cancel.is_cancelled()
            && matches!(&result, Err(error) if error.kind == ProviderErrorKind::Aborted);
        let (mut content, mut stop_reason, mut error, usage, provider_data) = match result {
            // Cut short by a steering message: what was finished is kept as
            // an answer that ended by itself, the rest is dropped.
            Err(_) if cut_short => {
                let content = finished_content(live);
                let has_calls = content
                    .iter()
                    .any(|part| matches!(part, AssistantContent::ToolCall { .. }));
                let stop_reason = if has_calls {
                    StopReason::ToolUse
                } else {
                    StopReason::Stop
                };
                (content, stop_reason, None, None, None)
            }
            Ok(completion) => {
                let has_calls = completion
                    .content
                    .iter()
                    .any(|part| matches!(part, AssistantContent::ToolCall { .. }));
                let stop_reason = match completion.finish {
                    FinishReason::Length => StopReason::Length,
                    _ if has_calls => StopReason::ToolUse,
                    _ => StopReason::Stop,
                };
                (
                    completion.content,
                    stop_reason,
                    None,
                    completion.usage,
                    completion.provider_data,
                )
            }
            Err(error) => {
                let stopped =
                    error.kind == ProviderErrorKind::Aborted || self.cancel.is_cancelled();
                let stop_reason = if stopped {
                    StopReason::Aborted
                } else {
                    StopReason::Error
                };
                (partial_content(live), stop_reason, Some(error), None, None)
            }
        };
        if let Some(proto_err) = protocol_error {
            // S5-E5 / B-2: Any stream protocol violation drops tool calls for this step (0 executed).
            content.retain(|part| !matches!(part, AssistantContent::ToolCall { .. }));
            stop_reason = StopReason::Error;
            error = Some(ProviderError::new(
                ProviderErrorKind::Other,
                format!("ProtocolError: {}", proto_err.0),
            ));
        }
        let calls = tool_calls(&content);
        if error.is_none() && ambiguous_tool_call_ids(&calls) {
            stop_reason = StopReason::Error;
            error = Some(ProviderError::new(
                ProviderErrorKind::Other,
                AMBIGUOUS_CALLS,
            ));
        }
        let error_message = match (&error, stop_reason) {
            (Some(_), StopReason::Aborted) => Some(REQUEST_ABORTED.to_owned()),
            (Some(error), _) => Some(if error.message.trim().is_empty() {
                "The model call failed without an error message.".to_owned()
            } else {
                error.message.clone()
            }),
            (None, _) => None,
        };
        // Nothing was finished when the call was cut short: no row, the
        // model is simply asked again with the message that came.
        if cut_short && content.is_empty() {
            self.state().live = None;
            return Ok(match registry {
                Some(registry) => Attempt::Done {
                    calls: Vec::new(),
                    registry,
                    length: false,
                    preempted: true,
                },
                None => {
                    Attempt::Failed(ProviderError::new(ProviderErrorKind::Other, INTERNAL_ERROR))
                }
            });
        }
        let fork_prompt = model_request
            .as_ref()
            .filter(|_| calls.iter().any(|call| call.name == tools::subagent::NAME))
            .map(ForkPrompt::capture);
        let row_id = {
            let mut state = self.state();
            state.live = None;
            if state.detach {
                return Ok(Attempt::Stopped);
            }
            let has_non_lifecycle_since_start = state
                .rows
                .get(rows_before..)
                .unwrap_or(&[])
                .iter()
                .any(|stored| !matches!(stored.row, Row::TurnLifecycle(_)));
            let timestamp = if has_non_lifecycle_since_start {
                state.stamp(self.now())
            } else {
                timestamp
            };
            let row_id = state
                .append(Row::Assistant(AssistantRow {
                    timestamp,
                    content,
                    stop_reason,
                    error_message: error_message.clone(),
                    provider: provider_id,
                    model: model_id,
                    usage,
                    provider_data,
                }))
                .map_err(fatal)?;
            state.fork_prompt = fork_prompt.map(|prompt| (row_id, prompt));
            row_id
        };
        self.message_written(MessageRole::Assistant, row_id, Some(stop_reason));
        if let Some(failure) = failure {
            return Err(failure);
        }
        Ok(match (stop_reason, error, registry) {
            (StopReason::Aborted, _, _) => Attempt::Stopped,
            (StopReason::Error, Some(error), _) => Attempt::Failed(ProviderError {
                kind: error.kind,
                message: error_message.unwrap_or_default(),
            }),
            (_, _, Some(registry)) => Attempt::Done {
                calls,
                registry,
                length: stop_reason == StopReason::Length,
                preempted: cut_short,
            },
            _ => Attempt::Failed(ProviderError::new(ProviderErrorKind::Other, INTERNAL_ERROR)),
        })
    }

    /// What every call goes through before it runs
    /// (docs/CEF_R2_AGENT_RUNTIME.md, 3.4): the tool is found, the
    /// arguments are checked against its schema and the permission
    /// evaluator is asked, for the tool and for the file it names. What
    /// the evaluator asks about waits here for the user
    /// (docs/CEF_R4_PERMISSIONS.md, 3).
    fn prepare_call(
        &self,
        registry: &Registry,
        cwd: &Path,
        call: &ToolCall,
        alone: bool,
    ) -> Result<Arc<dyn Tool>, Executed> {
        let state = self.state();
        let requested_spec = if let Some(fork) = &state.record.fork {
            if let Some(message) = fork_self::tool_refusal(&call.name) {
                return Err(Executed::refused(message));
            }
            let Some(spec) = fork.prompt.tool(&call.name) else {
                return Err(Executed::refused(format!("Tool {} not found", call.name)));
            };
            Some(spec.clone())
        } else {
            None
        };
        drop(state);
        let Some(tool) = registry.get(&call.name) else {
            return Err(Executed::refused(format!("Tool {} not found", call.name)));
        };
        if requested_spec.is_some_and(|spec| {
            spec.description != tool.description() || spec.parameters != tool.parameters()
        }) {
            return Err(Executed::refused(format!(
                "Tool {} has changed since the fork.",
                call.name
            )));
        }
        if tool.validates_arguments() {
            schema::validate(&call.name, &tool.parameters(), &call.arguments)
                .map_err(Executed::refused)?;
        }
        // The final confirmation is the only call of its message.
        if call.name == REQUEST_ACTION_CONFIRMATION && !alone {
            return Err(Executed::refused(MUST_BE_CALLED_ALONE));
        }
        if self.cancel.is_cancelled() {
            return Err(Executed::refused(OPERATION_ABORTED));
        }
        let title = if call.name == tools::routine_update::ROUTINE_UPDATE {
            use tools::routine_update::{RoutineAction, RoutineChange};
            let change = RoutineChange::parse(&call.arguments).map_err(Executed::refused)?;
            change
                .check_access(self.evaluator().mode())
                .map_err(Executed::refused)?;
            let host = self
                .shared
                .routine_update
                .as_ref()
                .ok_or_else(|| Executed::refused("Routine update host is unavailable."))?;
            Some(
                host(
                    &self.session.id,
                    RoutineAction::Preview,
                    change,
                    &self.cancel,
                )
                .map_err(Executed::refused)?,
            )
        } else {
            tool.title(&call.arguments)
        };
        // The place of the `tool.execute.before` hook.
        let gate = CallGate {
            run: self,
            call,
            title,
            pre_execution: true,
        };
        let request = PermissionRequest::Tool {
            name: &call.name,
            args: &call.arguments,
        };
        // The host already restricts this built-in to the routine's home.
        if call.name != tools::NOTIFY_PARENT {
            if let Some(denied) = gate.permit(&request, Path::new("")).denied {
                return Err(Executed::refused(denied));
            }
        }
        if let Some(access) = tool.file_access(&call.arguments) {
            // The same resolver as the tool, with the same folders: what
            // is judged here is the file the tool opens.
            let resolved =
                super::paths::resolve(&access.path, self.dir(), cwd, &self.shared.known_folders)
                    .map_err(|error| Executed::refused(error.to_string()))?;
            let request = PermissionRequest::File {
                op: access.op,
                path: &resolved.real,
            };
            if let Some(denied) = gate.permit(&request, &resolved.display).denied {
                return Err(Executed::refused(denied));
            }
        }
        if self.cancel.is_cancelled() {
            return Err(Executed::refused(OPERATION_ABORTED));
        }
        Ok(Arc::clone(tool))
    }

    fn run_tool(&self, cwd: &Path, call: &ToolCall, tool: &Arc<dyn Tool>) -> Executed {
        if self.cancel.is_cancelled() {
            return Executed::refused(OPERATION_ABORTED);
        }
        let title = tool.title(&call.arguments);
        let is_mutating = !RERUN_SAFE_TOOLS.contains(&call.name.as_str());
        let args_digest = if is_mutating {
            let bytes = serde_json::to_vec(&call.arguments).unwrap_or_default();
            let digest = Sha256::digest(&bytes);
            let mut hex = String::with_capacity(digest.len() * 2);
            for byte in digest {
                use std::fmt::Write as _;
                let _ = write!(&mut hex, "{byte:02x}");
            }
            hex
        } else {
            String::new()
        };
        let child = {
            let mut state = self.state();
            let now = self.now();
            let mut dirty = false;
            // An answered approval used to survive until the turn ended.
            // If the tool committed and the process died before its result,
            // that answer alone let the next process execute it again.
            if let Some(approval) = state.record.suspension.as_mut().filter(|approval| {
                approval.tool_call_id == call.id && approval.pre_execution && approval.is_resolved()
            }) {
                approval.pre_execution = false;
                dirty = true;
            }
            if is_mutating {
                let assistant_row = state.last_assistant_row_id().unwrap_or(0);
                let pending = PendingExecution::for_host_tool(
                    self.run_id.clone(),
                    call.id.clone(),
                    call.name.clone(),
                    args_digest,
                    assistant_row,
                    now,
                );
                if let Err(error) =
                    session::record_pending_execution(self.dir(), &mut state.record, pending)
                {
                    return Executed::refused(format!(
                        "The tool could not be recorded before dispatch: {error}"
                    ));
                }
                dirty = true;
            }
            if dirty {
                if let Err(error) = state.save(self.dir(), now) {
                    if is_mutating {
                        let _ = session::remove_pending_execution(
                            self.dir(),
                            &mut state.record,
                            &call.id,
                        );
                    }
                    return Executed::refused(format!(
                        "The tool could not be recorded before dispatch: {error}"
                    ));
                }
            }
            let child = state.record.parent_id.is_some() && state.record.routine_id.is_none();
            if child {
                state
                    .subagent_tools
                    .push((call.id.clone(), call.name.clone(), title.clone()));
            }
            child
        };
        self.emit(EventKind::ToolExecutionStart {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            subagent: child,
        });
        let started_at = self.now();
        let todos = SessionTodos {
            session: &self.session,
            now_ms: started_at,
        };
        let tabs = SessionTabs {
            session: &self.session,
            now_ms: started_at,
        };
        let gate = CallGate {
            run: self,
            call,
            title,
            pre_execution: false,
        };
        let context = ToolContext {
            session_id: &self.session.id,
            call_id: &call.id,
            session_dir: self.dir(),
            cwd,
            clock: self.shared.clock.as_ref(),
            ids: self.shared.ids.as_ref(),
            cancel: &self.cancel,
            todos: &todos,
            image_scaler: self.shared.image_scaler.as_deref(),
            gate: &gate,
            tabs: &tabs,
            home: &self.shared.known_folders,
        };
        let output =
            match catch_unwind(AssertUnwindSafe(|| tool.execute(&call.arguments, &context))) {
                Ok(Ok(output)) => output,
                Ok(Err(message)) => ToolOutput::error(message),
                Err(_) => ToolOutput::error("The tool stopped unexpectedly."),
            };
        if child {
            self.state()
                .subagent_tools
                .retain(|(id, _, _)| id != &call.id);
        }
        self.emit(EventKind::ToolExecutionEnd {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            is_error: output.is_error,
            subagent: child,
        });
        Executed {
            output,
            timing: Some(Timing {
                started_at,
                elapsed_ms: (self.now() - started_at).max(0),
            }),
        }
    }

    fn reject_truncated_calls(&self, calls: &[ToolCall]) -> Result<bool, Fatal> {
        let results = ResultWriter::new(self, calls);
        for (index, call) in calls.iter().enumerate() {
            results.put(
                index,
                Executed::refused(format!(
                    "Tool call \"{}\" {TOOL_NOT_EXECUTED_AT_LENGTH}",
                    call.name
                )),
            );
        }
        results.finish()
    }

    fn reject_limit_calls(&self, calls: &[ToolCall], limit: LimitKind) -> Result<bool, Fatal> {
        let reason = limit.notice_text();
        let results = ResultWriter::new(self, calls);
        for (index, _) in calls.iter().enumerate() {
            results.put(index, Executed::refused(reason.clone()));
        }
        results.finish()
    }

    /// Runs the calls of one assistant message and writes their results.
    /// They are prepared in their order and run at the same time; when one
    /// of them is a tool that must run alone, all of them run one after
    /// the other. Every result is written as soon as it is there and the
    /// results of the calls before it are written ([`ResultWriter`]), so
    /// the rows are in the order of the calls. Returns whether all of the
    /// results end the loop.
    fn execute_tools(&self, registry: &Registry, calls: &[ToolCall]) -> Result<bool, Fatal> {
        let (cwd, saved) = {
            let state = self.state();
            (
                PathBuf::from(&state.record.cwd),
                state.current_suspension().cloned(),
            )
        };
        let alone = calls.len() == 1;
        let results = ResultWriter::new(self, calls);
        // A call that is refused before it runs has its result already.
        let prepared: Vec<Option<Arc<dyn Tool>>> = calls
            .iter()
            .enumerate()
            .map(|(index, call)| {
                match saved_denial(call, saved.as_ref())
                    .map_or_else(|| self.prepare_call(registry, &cwd, call, alone), Err)
                {
                    Ok(tool) => Some(tool),
                    Err(refused) => {
                        results.put(index, refused);
                        None
                    }
                }
            })
            .collect();
        let all_runnable: Vec<(usize, &Arc<dyn Tool>, &ToolCall)> = prepared
            .iter()
            .zip(calls)
            .enumerate()
            .filter_map(|(index, (tool, call))| tool.as_ref().map(|tool| (index, tool, call)))
            .collect();
        let cap = all_runnable.len().min(MAX_CALLS_PER_STEP);
        let (runnable, overflow) = all_runnable.split_at(cap);
        for &(index, _, call) in overflow {
            results.put(
                index,
                Executed::refused(format!(
                    "Tool call \"{}\" was not executed: at most {MAX_CALLS_PER_STEP} tool calls may execute in a single step.",
                    call.name
                )),
            );
        }
        let sequential = runnable
            .iter()
            .any(|(_, tool, _)| tool.execution_mode() == ExecutionMode::Sequential);
        if sequential || runnable.len() <= 1 {
            for &(index, tool, call) in runnable {
                results.put(index, self.run_tool(&cwd, call, tool));
            }
        } else {
            for chunk in runnable.chunks(MAX_PARALLEL_TOOL_THREADS) {
                std::thread::scope(|scope| {
                    for &(index, tool, call) in chunk {
                        let (cwd, results) = (&cwd, &results);
                        scope.spawn(move || {
                            let executed =
                                catch_unwind(AssertUnwindSafe(|| self.run_tool(cwd, call, tool)))
                                    .unwrap_or_else(|_| {
                                        Executed::refused("The tool stopped unexpectedly.")
                                    });
                            results.put(index, executed);
                        });
                    }
                });
            }
        }
        results.finish()
    }

    /// One call on its own, prepared and run: the call a session waited in
    /// when the application stopped.
    fn execute_one(&self, registry: &Registry, call: &ToolCall) -> Executed {
        let cwd = PathBuf::from(&self.state().record.cwd);
        match self.prepare_call(registry, &cwd, call, true) {
            Ok(tool) => self.run_tool(&cwd, call, &tool),
            Err(refused) => refused,
        }
    }

    /// The permission evaluator of the session as it stands now: its mode,
    /// the permission settings of the account and, over them, those of the
    /// session. It is built again only when one of them changed.
    fn evaluator(&self) -> Arc<PermissionEvaluator> {
        let shared = &self.shared;
        let settings_version = shared.settings_version.load(Ordering::Acquire);
        let (version, mode, cwd, session_layer, own_folder, parent_folder) = {
            let state = self.state();
            (
                state.permission_version,
                state.record.permission_mode,
                PathBuf::from(&state.record.cwd),
                state.record.permission.clone(),
                routine_folder(&state, &shared.account_root),
                state
                    .record
                    .fork
                    .as_ref()
                    .zip(state.record.parent_id.as_deref())
                    .and_then(|(fork, parent_id)| fork.parent_dir(&shared.account_root, parent_id)),
            )
        };
        let key = (version, settings_version);
        let mut cached = self
            .evaluator
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(built) = &*cached {
            if built.versions == key {
                return Arc::clone(&built.evaluator);
            }
        }
        let account_layer = shared.account_permission();
        let mut evaluator = PermissionEvaluator::layered(
            mode,
            &FileRoots {
                account_root: shared.account_root.clone(),
                data_dir: shared.data_dir.clone(),
                session_dir: self.dir().to_owned(),
                cwd,
                downloads: shared.known_folders.downloads.clone(),
                documents: shared.known_folders.documents.clone(),
                own_folder,
            },
            &[&account_layer, &session_layer],
        );
        if let Some(parent_folder) = parent_folder {
            evaluator.protect_parent_folder(&parent_folder);
        }
        let evaluator = Arc::new(evaluator);
        *cached = Some(BuiltEvaluator {
            versions: key,
            evaluator: Arc::clone(&evaluator),
        });
        evaluator
    }

    /// Evaluates `request` against this session's [`PermissionEvaluator`] and,
    /// when a [`super::runtime::ChildPermissionCeiling`] hook is bound, clamps
    /// the verdict against the parent session's live evaluator without ever
    /// amplifying permissions.
    fn evaluate_permission(&self, request: &PermissionRequest<'_>) -> Verdict {
        let child_verdict = self.evaluator().evaluate(request);
        let ceiling = self.state().child_permission_ceiling.clone();
        let Some(ceiling) = ceiling else {
            return child_verdict;
        };
        let parent_eval = ceiling
            .parent_session_id()
            .and_then(|parent_id| self.shared.live_permission_evaluator(parent_id));
        ceiling.clamp_verdict(parent_eval.as_deref(), child_verdict, request)
    }

    /// What a finished tool call means for skills (docs/CEF_R7_SKILLS.md,
    /// 3): `read_file` of a `SKILL.md` is recorded, and the result says
    /// which skill it was; an address the result carries (`repl` gives
    /// `currentUrl`) may call for skills that were not announced yet, which
    /// reach the model before its next call.
    fn after_tool(&self, tool: &str, output: &mut ToolOutput) {
        let reads_file = tool == "read_file" && !output.is_error;
        // Only the browser tool says where the tab is: what another tool (an
        // MCP server's, say) puts into its details is not an address of ours.
        let url = (tool == "repl")
            .then(|| output.details["currentUrl"].as_str().map(str::to_owned))
            .flatten();
        if !reads_file && url.is_none() {
            return;
        }
        let cwd = PathBuf::from(&self.state().record.cwd);
        let skills = self.shared.skills.skills(&cwd);
        if skills.is_empty() {
            return;
        }
        let mut state = self.state();
        let mut changed = false;
        if reads_file {
            if let Some(skill) = skills::skill_read(&skills, &output.details) {
                changed |= skills::record_read(&mut state, skill);
                if let Some(details) = output.details.as_object_mut() {
                    details.insert("skill".into(), json!(skill.name));
                }
            }
        }
        if let Some(url) = url {
            if let Some(note) = skills::notice(&skills, "", Some(&url), &mut state) {
                state.system_messages.push((note.kind, note.content));
                changed = true;
            }
        }
        if changed {
            // Not worth ending the run for: the next save has it as well.
            let _ = state.save(self.dir(), self.now());
        }
    }

    /// Whether somebody watches this run and can be asked.
    fn can_ask(&self) -> bool {
        tool_conditions(&self.state()).can_ask_for_permission()
    }

    /// Makes the session wait for an answer of the user and returns that
    /// answer (docs/CEF_R4_PERMISSIONS.md, 3). The suspension is stored in
    /// `session.json` and the session is `suspended` until the user has
    /// answered or the run is stopped: there is no timer. An answer this
    /// tool call already has to the same request is used again, and while
    /// another question is still open a new one is a conflict.
    fn suspend(
        &self,
        kind: SuspensionKind,
        tool_call_id: &str,
        request: Value,
        pre_execution: bool,
    ) -> Result<Value, Refusal> {
        self.suspend_while(kind, tool_call_id, request, pre_execution, || true)
    }

    fn suspend_while(
        &self,
        kind: SuspensionKind,
        tool_call_id: &str,
        request: Value,
        pre_execution: bool,
        live: impl Fn() -> bool,
    ) -> Result<Value, Refusal> {
        self.suspend_while_until(kind, tool_call_id, request, pre_execution, None, live)
    }

    fn suspend_while_until(
        &self,
        kind: SuspensionKind,
        tool_call_id: &str,
        request: Value,
        pre_execution: bool,
        expires_at_ms: Option<i64>,
        live: impl Fn() -> bool,
    ) -> Result<Value, Refusal> {
        let stopped = || Refusal::Stopped(self.cancel.reason().unwrap_or(CancelReason::Interrupt));
        let id = {
            let mut state = self.state();
            if state.detach {
                return Err(Refusal::Detached);
            }
            if self.cancel.is_cancelled() || !live() {
                return Err(stopped());
            }
            let mut earlier = Vec::new();
            let mut waiting = None;
            let assistant_row = state.last_assistant_row_id();
            if let Some(current) = &state.record.suspension {
                let same_call = current.tool_call_id == tool_call_id
                    && assistant_row.is_some()
                    && current.assistant_row == assistant_row;
                if same_call {
                    if let Some(response) = current.answer_to(kind, &request) {
                        return Ok(response.clone());
                    }
                }
                if !current.is_resolved() {
                    if !(same_call && current.kind == kind && current.request == request) {
                        return Err(Refusal::Conflict);
                    }
                    // The same question of the same call: it waits on.
                    waiting = Some(current.id.clone());
                } else if same_call {
                    earlier.clone_from(&current.earlier);
                    earlier.push(Answered {
                        kind: current.kind,
                        request: current.request.clone(),
                        response: current.response.clone().unwrap_or_default(),
                    });
                }
            }
            match waiting {
                Some(id) => id,
                None => {
                    let now = self.now();
                    let id = self.shared.ids.new_id();
                    let before = (state.record.suspension.take(), state.record.status);
                    state.record.suspension = Some(Suspension {
                        id: id.clone(),
                        kind,
                        tool_call_id: tool_call_id.to_owned(),
                        request,
                        created_at_ms: now,
                        expires_at_ms,
                        pre_execution,
                        assistant_row,
                        response: None,
                        resolved_at_ms: None,
                        earlier,
                    });
                    state.record.status = SessionStatus::Suspended;
                    if let Err(error) = state.save(self.dir(), now) {
                        (state.record.suspension, state.record.status) = before;
                        return Err(Refusal::Failed(format!(
                            "The question could not be stored: {error}"
                        )));
                    }
                    self.inventory().pause(self.dir());
                    id
                }
            }
        };
        self.emit(EventKind::SessionSuspended {
            suspension_id: id.clone(),
            kind,
            tool_call_id: tool_call_id.to_owned(),
        });
        let wait_started = Instant::now();
        let outcome = {
            let mut state = self.state();
            loop {
                // The application is closing: the question stays as it is.
                if state.detach {
                    break Err(Refusal::Detached);
                }
                let answer = match &state.record.suspension {
                    Some(current) if current.id == id => current.response.clone(),
                    // Somebody took the question away.
                    _ => break Err(stopped()),
                };
                if !live() || (answer.is_none() && self.cancel.is_cancelled()) {
                    // The question is refused: it is gone from the session.
                    state.record.suspension = None;
                    state.record.status = SessionStatus::Running;
                    let now = self.now();
                    let _ = state.save(self.dir(), now);
                    break Err(stopped());
                }
                if let Some(response) = answer {
                    self.inventory().resume(self.dir());
                    break Ok(response);
                }
                // Woken by the answer; a stop of the run is looked for in
                // short slices.
                state = self
                    .session
                    .answered
                    .wait_timeout(state, WAIT_SLICE)
                    .unwrap_or_else(|error| error.into_inner())
                    .0;
            }
        };
        let _ = self.budget().add_approval_wait(wait_started.elapsed());
        self.emit(EventKind::SessionResumed { suspension_id: id });
        outcome
    }

    /// Takes up the tool calls a session waited in when the application
    /// stopped (docs/CEF_R4_PERMISSIONS.md, 3): the calls of the last
    /// assistant message that have no result. When the question was an
    /// approval asked before anything ran, the calls are run again (the
    /// stored answer is used where the same thing is asked). A call that
    /// asked in the middle of its work is not run again, because what it
    /// did before may have happened; a question or a confirmation is asked
    /// by a tool that does nothing else, so that call is run again and
    /// gets the stored answer. The other calls of a message whose work had
    /// begun get a result that says they have none.
    fn resume_suspended(&self) -> Result<(), Fatal> {
        let (pending, suspension, conditions) = {
            let state = self.state();
            (
                pending_calls(&state.rows),
                state.current_suspension().cloned(),
                tool_conditions(&state),
            )
        };
        let calls = pending.calls;
        if pending.ambiguous_ids {
            return Err(AMBIGUOUS_HISTORY.to_owned());
        }
        if calls.is_empty() {
            return Ok(());
        }
        if let Some(finished) = claude_tools::finish_lost_call(self, &calls, suspension.as_ref()) {
            return finished;
        }
        if pending.hit_output_limit {
            return self.reject_truncated_calls(&calls).map(|_| ());
        }
        let registry = self.assemble(&conditions);
        let asked = suspension
            .as_ref()
            .filter(|suspension| calls.iter().any(|call| call.id == suspension.tool_call_id));
        let written = match asked {
            Some(suspension)
                if suspension.kind == SuspensionKind::Approval && suspension.pre_execution =>
            {
                self.execute_tools(&registry, &calls)
            }
            _ => {
                let results = ResultWriter::new(self, &calls);
                for (index, call) in calls.iter().enumerate() {
                    let executed = match asked {
                        Some(suspension) if suspension.tool_call_id == call.id => {
                            if suspension.kind == SuspensionKind::Approval {
                                Executed::refused(NOT_REPLAYED)
                            } else if conditions.text_only {
                                restored_interaction(call, suspension)
                            } else {
                                self.execute_one(&registry, call)
                            }
                        }
                        _ => Executed::refused(NO_RESULT_AFTER_RESTART),
                    };
                    results.put(index, executed);
                }
                results.finish()
            }
        };
        // The application is closing again while the session waits: what
        // was not written stays open for the next start.
        if self.detached() {
            return Ok(());
        }
        written.map(|_| ())
    }

    /// Takes up the tool calls a `running` session had when the application
    /// stopped (docs/CEF_R9_SESSIONS.md, 5): the calls of the last
    /// assistant message that have no result. A call of a tool that is safe
    /// to repeat is run again, and so is one whose approval was asked and
    /// answered before it began (the stored answer is used where the same
    /// thing is asked). Every other call is not run again: it may have run,
    /// wholly or in part, and gets a result that says so. Returns whether
    /// there were such calls.
    fn resume_restarted(&self) -> Result<bool, Fatal> {
        let (pending, suspension, conditions, pending_exec_ids) = {
            let state = self.state();
            let ids: std::collections::HashSet<String> =
                session::load_pending_executions(self.dir(), &state.record)
                    .into_iter()
                    .map(|pe| pe.call_id)
                    .collect();
            (
                pending_calls(&state.rows),
                state.current_suspension().cloned(),
                tool_conditions(&state),
                ids,
            )
        };
        let calls = pending.calls;
        if pending.ambiguous_ids {
            return Err(AMBIGUOUS_HISTORY.to_owned());
        }
        if calls.is_empty() {
            return Ok(false);
        }
        if let Some(finished) = claude_tools::finish_lost_call(self, &calls, suspension.as_ref()) {
            return finished.map(|_| true);
        }
        if pending.hit_output_limit {
            self.reject_truncated_calls(&calls)?;
            return Ok(true);
        }
        let registry = self.assemble(&conditions);
        let results = ResultWriter::new(self, &calls);
        for (index, call) in calls.iter().enumerate() {
            let committed_mutating = pending_exec_ids.contains(call.id.as_str());
            let answered = !committed_mutating
                && suspension.as_ref().is_some_and(|suspension| {
                    suspension.tool_call_id == call.id
                        && suspension.kind == SuspensionKind::Approval
                        && suspension.pre_execution
                        && suspension.is_resolved()
                });
            // A routine mutation may already have committed when the app
            // stopped, even if its approval is still on record.
            let interaction = suspension.as_ref().filter(|s| {
                !committed_mutating
                    && conditions.text_only
                    && s.tool_call_id == call.id
                    && s.is_resolved()
                    && s.kind != SuspensionKind::Approval
            });
            let executed = if committed_mutating {
                Executed::refused(NOT_RUN_AFTER_RESTART)
            } else if let Some(denied) = saved_denial(call, suspension.as_ref()) {
                denied
            } else if let Some(saved) = interaction {
                restored_interaction(call, saved)
            } else if (answered && call.name != tools::routine_update::ROUTINE_UPDATE)
                || RERUN_SAFE_TOOLS.contains(&call.name.as_str())
            {
                self.execute_one(&registry, call)
            } else {
                Executed::refused(NOT_RUN_AFTER_RESTART)
            };
            results.put(index, executed);
        }
        let written = results.finish();
        if self.detached() {
            return Ok(true);
        }
        written?;
        {
            let mut state = self.state();
            if !session::load_pending_executions(self.dir(), &state.record).is_empty() {
                let now = self.now();
                state.transcript.sync().map_err(fatal)?;
                session::clear_all_pending_executions(self.dir(), &mut state.record)
                    .map_err(fatal)?;
                state.save(self.dir(), now).map_err(fatal)?;
            }
        }
        Ok(true)
    }

    /// The application is closing while the session waits for an answer:
    /// the run ends without writing anything, so the question is still
    /// there at the next start.
    fn detached(&self) -> bool {
        self.state().detach
    }

    /// Step 9: the session leaves `running`, the turn is closed in the
    /// transcript and the todo list is emptied.
    fn finish(&self, status: SessionStatus, error: Option<String>) {
        let (delete, status, owned_targets) = {
            let mut state = self.state();
            // An explicit stop can arrive just after the last queue check.
            let status = if status == SessionStatus::Idle {
                match self.cancel.reason() {
                    Some(CancelReason::Interrupt) => SessionStatus::Interrupted,
                    Some(CancelReason::Abort) => SessionStatus::Aborted,
                    None => status,
                }
            } else {
                status
            };
            if status == SessionStatus::Idle {
                self.record_artifacts(&mut state);
            }
            let now = self.now();
            let timestamp = state.stamp(now);
            let _ = state.append(Row::TurnLifecycle(TurnLifecycleRow {
                timestamp,
                event: LifecycleEvent::End,
                turn_id: self.turn_id.clone(),
                run_id: self.run_id.clone(),
                status: Some(status),
            }));
            state.record.status = status;
            state.record.todos.clear();
            // The run ended by itself: what was counted of restarts is over.
            state.record.resume_attempts = 0;
            // Nothing waits any more, and an answer that was kept for its
            // tool call has done its work.
            state.record.suspension = None;
            state.live = None;
            state.retry = None;
            if status == SessionStatus::Errored {
                if error.is_some() {
                    state.error = error;
                }
            } else {
                state.error = None;
            }
            state.run = None;
            let owned_targets = super::runtime::take_owned_tab_targets(&mut state.record);
            let _ = state.save(self.dir(), now);
            (state.delete_on_end, status, owned_targets)
        };
        if let Some(browser) = &self.shared.browser {
            browser.cleanup_owned_tabs(&self.session.id, owned_targets);
        }
        // The place of the `agent.turn.completed` hook.
        self.shared.active_runs.fetch_sub(1, Ordering::AcqRel);
        self.emit(EventKind::AgentEnd { status });
        if delete {
            if let Some(mcp) = &self.shared.mcp {
                mcp.close_conversation(&self.session.id);
            }
            let _ = session::delete_dir(&self.shared.account_root, self.dir(), &self.session.id);
        }
        self.session.run_closed();
    }

    /// The end of a run the closing application takes away from a session
    /// that waits for an answer: nothing is written, so `session.json`
    /// still says `suspended` with the open question, and the transcript
    /// has no result for the call that asked.
    fn finish_detached(&self) {
        {
            let mut state = self.state();
            state.live = None;
            state.retry = None;
            state.run = None;
        }
        self.emit(EventKind::AgentEnd {
            status: SessionStatus::Suspended,
        });
        self.shared.active_runs.fetch_sub(1, Ordering::AcqRel);
        self.session.run_closed();
    }
}

/// How long a call that waits for the user sleeps between two looks at the
/// stop signal of its run. An answer wakes it at once.
const WAIT_SLICE: Duration = Duration::from_millis(50);

fn current_question_rows(state: &State) -> impl Iterator<Item = &super::transcript::StoredRow> {
    state
        .rows
        .iter()
        .rev()
        .take_while(|stored| match &stored.row {
            Row::User(row) => row.is_steer(),
            Row::SystemMessage(row) => row.routine_notification.is_none(),
            Row::TurnLifecycle(row) => row.event != LifecycleEvent::Start,
            _ => true,
        })
}

/// The folder a routine run may write whatever its permission mode: the
/// memory folder of its routine (docs/CEF_R10_ROUTINES.md, 2).
fn routine_folder(state: &State, account_root: &Path) -> Option<PathBuf> {
    let routine = state.settings.routine.as_ref()?;
    prompt::routine_memory_dir(account_root, &routine.id)
}

/// What decides the tools of a session, from its record and what the host
/// told it.
pub(super) fn tool_conditions(state: &State) -> ToolConditions {
    let record = &state.record;
    let side_chat = record.side_chat_parent_id.is_some();
    ToolConditions {
        permission_mode: record.permission_mode,
        text_only: record.model.provider == super::provider::CLAUDE_CLI_ID,
        has_parent: record.parent_id.is_some() || side_chat,
        is_routine: record.routine_id.is_some(),
        has_routine_home: state
            .settings
            .routine
            .as_ref()
            .is_some_and(|routine| routine.has_home),
        incognito: false,
        side_chat,
        read_only_subagent: state.settings.subagent_read_only,
        headless: !state.settings.can_ask,
        final_confirm: record.final_confirm,
        own_folder: state.settings.routine.is_some(),
    }
}

/// The body of the thread of a run.
pub(super) fn run(run: Run, user_rows: Vec<u64>, recall_row: Option<u64>, entry: Entry) {
    let outcome = catch_unwind(AssertUnwindSafe(|| run.drive(user_rows, recall_row, entry)));
    if matches!(outcome, Ok(Ok(SessionStatus::Suspended))) {
        run.finish_detached();
        return;
    }
    let (status, error) = match outcome {
        Ok(Ok(status)) => (status, None),
        Ok(Err(message)) => (SessionStatus::Errored, Some(message)),
        Err(_) => (SessionStatus::Errored, Some(INTERNAL_ERROR.to_owned())),
    };
    if let Some(message) = &error {
        run.emit(EventKind::AgentError {
            message: message.clone(),
        });
    }
    run.finish(status, error);
}

#[cfg(test)]
mod recall_tests {
    use super::*;
    use crate::agent_rt::attachments::{AttachmentInput, SelectionInput};
    use crate::agent_rt::browser::{
        fake::{Action, FakeEngine},
        BrowserHost, BrowserOptions,
    };
    use crate::agent_rt::permission::NO_KNOWN_FOLDERS;
    use crate::agent_rt::provider::scripted::{Gate, ScriptedFactory, ScriptedProvider, Step};
    use crate::agent_rt::runtime::{
        Command, MessageInput, NewSession, Runtime, RuntimeOptions, SessionSettings,
    };
    use crate::agent_rt::session::{ModelRef, PermissionMode};
    use crate::agent_rt::test_support::{FakeClock, SeqIds, TestDir};
    use crate::agent_rt::transcript::{self, RoutineNotification};

    const MEMORY: &str = "<recalled_memories>local test fact</recalled_memories>";

    fn options(root: &TestDir, provider: Arc<ScriptedProvider>) -> RuntimeOptions {
        let mut options = RuntimeOptions::new(
            root.path().join("naru").join("ai"),
            Arc::new(ScriptedFactory::new(provider)),
            Arc::new(|_| {}),
        );
        options.clock = Arc::new(FakeClock::new());
        options.ids = Arc::new(SeqIds::default());
        options.known_folders = NO_KNOWN_FOLDERS.clone();
        options
    }

    fn create(runtime: &Runtime, id: &str, routine_id: Option<String>) -> PathBuf {
        runtime
            .create_session(NewSession {
                id: id.into(),
                project_id: None,
                model: ModelRef {
                    provider: "scripted".into(),
                    id: "gpt-5.5".into(),
                },
                permission_mode: Some(PermissionMode::Guard),
                final_confirm: false,
                routine_id,
                permission: Default::default(),
            })
            .unwrap()
            .dir
    }

    fn prompt(runtime: &Runtime, id: &str, message: impl Into<MessageInput>) {
        runtime
            .command(
                id,
                Command::Prompt {
                    message: message.into(),
                },
            )
            .unwrap();
        assert!(runtime.wait_idle(id, Duration::from_secs(10)));
    }

    #[test]
    fn runtime_repl_tab_scope_follows_accepted_steering_follow_ups_and_continue() {
        let root = TestDir::new();
        let join = Gate::new();
        let list = |id| {
            Step::tool_call(
                id,
                "repl",
                json!({"title": "List tabs", "code": "await listBrowserTabs()"}),
            )
        };
        let provider = ScriptedProvider::new(vec![
            list("initial").gated(&join),
            list("steered"),
            Step::text("first answer"),
            list("follow-up"),
            Step::fail(ProviderErrorKind::Other, "retry this turn"),
            list("continue"),
            Step::text("continued answer"),
            list("claude"),
            Step::text("claude fixture answer"),
            list("child"),
            Step::text("child fixture answer"),
        ]);
        let engine = FakeEngine::new();
        let browser = BrowserHost::new(BrowserOptions::default());
        browser.attach_engine(Arc::new(Arc::clone(&engine)));
        for target_id in ["first", "steering", "next", "unrelated"] {
            engine.add_tab(
                target_id,
                &format!("https://{target_id}.example/"),
                target_id,
                false,
            );
        }
        for _ in 0..5 {
            engine.script(vec![Action::Call("tabs.list", json!({}))]);
        }
        let mut settings = options(&root, Arc::clone(&provider));
        settings.browser = Some(browser);
        settings.steer_preempts = false;
        let runtime = Runtime::new(settings);
        let dir = create(&runtime, "ordinary", None);
        let message = |id: &str| MessageInput {
            text: format!("Read the {id} tab"),
            attachments: vec![AttachmentInput::Tab {
                name: id.into(),
                url: format!("https://{id}.example/"),
                target_id: id.into(),
                current: false,
            }],
            notes: Vec::new(),
        };
        runtime
            .command(
                "ordinary",
                Command::Prompt {
                    message: message("first"),
                },
            )
            .unwrap();
        join.wait_reached();
        let steering = runtime.command(
            "ordinary",
            Command::Steer {
                message: message("steering"),
                expected_turn_id: None,
            },
        );
        let follow_up = runtime.command(
            "ordinary",
            Command::Queue {
                message: message("next"),
            },
        );
        join.release();
        steering.unwrap();
        follow_up.unwrap();
        assert!(runtime.wait_idle("ordinary", Duration::from_secs(10)));
        assert_eq!(
            runtime.session_record("ordinary", None).unwrap().status,
            SessionStatus::Errored
        );
        drop(runtime);
        engine.settle();
        let browser = BrowserHost::new(BrowserOptions::default());
        browser.attach_engine(Arc::new(Arc::clone(&engine)));
        let mut settings = options(&root, Arc::clone(&provider));
        settings.browser = Some(browser);
        let runtime = Runtime::new(settings);
        runtime
            .open_session("ordinary", dir.file_name().and_then(|name| name.to_str()))
            .unwrap();
        runtime.command("ordinary", Command::Continue).unwrap();
        assert!(runtime.wait_idle("ordinary", Duration::from_secs(10)));

        runtime
            .configure(
                "ordinary",
                ModelRef {
                    provider: "claude-code".into(),
                    id: "sonnet".into(),
                },
                SessionSettings::default(),
            )
            .unwrap();
        prompt(&runtime, "ordinary", "A separate task with no user tab");
        // The scripted provider deliberately emits a REPL call. A text-only
        // conversation withholds its schema and never enters the browser.
        assert_eq!(engine.results().len(), 4);
        let requests = provider.requests();
        let text_turns: Vec<_> = requests
            .iter()
            .filter(|request| request.model.provider == super::super::provider::CLAUDE_CLI_ID)
            .collect();
        assert_eq!(text_turns.len(), 2);
        assert!(text_turns.iter().all(|request| request.tools.is_empty()));

        let cwd = runtime.session_record("ordinary", None).unwrap().cwd;
        runtime
            .create_session_with_parent(
                NewSession {
                    id: "child".into(),
                    project_id: None,
                    model: ModelRef {
                        provider: "scripted".into(),
                        id: "gpt-5.5".into(),
                    },
                    permission_mode: Some(PermissionMode::Guard),
                    final_confirm: false,
                    routine_id: None,
                    permission: Default::default(),
                },
                Some(("ordinary".into(), cwd)),
            )
            .unwrap();
        prompt(&runtime, "child", "A delegated task with no user tab");
        let results = engine.results();
        let listed: Vec<Vec<&str>> = results
            .iter()
            .map(|reply| {
                reply["v"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|tab| tab["targetId"].as_str().unwrap())
                    .collect()
            })
            .collect();
        assert_eq!(
            listed,
            [
                vec!["first"],
                vec!["first", "steering"],
                vec!["next"],
                vec!["next"],
                vec![]
            ]
        );
        let begun = engine.begins();
        assert_eq!(begun.len(), 5);
        assert!(begun[4]["tabs"].as_array().unwrap().is_empty());
    }

    #[test]
    fn recall_uses_the_current_question_and_checks_consent_again_on_oauth_retry() {
        let root = TestDir::new();
        let provider = ScriptedProvider::new(vec![
            Step::fail(ProviderErrorKind::Auth, "expired credentials"),
            Step::text("answer after refresh"),
            Step::text("answer to the next question"),
        ]);
        provider.allow_refresh();
        let queries = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&queries);
        let mut options = options(&root, Arc::clone(&provider));
        options.recall = Some(Arc::new(move |id, query| {
            let mut seen = seen.lock().unwrap();
            seen.push((id.to_owned(), query.to_owned()));
            (seen.len() == 1).then(|| MEMORY.to_owned())
        }));
        let runtime = Runtime::new(options);
        let dir = create(&runtime, "ordinary", None);
        let prefix = "질".repeat(RECALL_QUERY_CHARS);
        prompt(&runtime, "ordinary", format!("{prefix} 후속 문장"));
        prompt(&runtime, "ordinary", "별개의 질문".to_owned());

        assert_eq!(provider.refreshes(), 1);
        assert_eq!(
            *queries.lock().unwrap(),
            vec![
                ("ordinary".to_owned(), prefix.clone()),
                ("ordinary".to_owned(), prefix),
                ("ordinary".to_owned(), "별개의 질문".to_owned()),
            ]
        );
        let requests = provider.requests();
        assert!(requests[0].system_session.ends_with(MEMORY));
        assert_eq!(
            requests[0]
                .system_session
                .strip_suffix(&format!("\n\n{MEMORY}")),
            Some(requests[1].system_session.as_str())
        );
        assert!(!requests[2].system_session.contains(MEMORY));
        for name in [session::SESSION_FILE, transcript::FILE_NAME] {
            let contents = std::fs::read_to_string(dir.join(name)).unwrap();
            assert!(!contents.contains(MEMORY), "memory persisted in {name}");
        }
    }

    #[test]
    fn recall_skips_background_steering_attachment_only_secret_and_routine_requests() {
        let root = TestDir::new();
        let provider = ScriptedProvider::new((0..5).map(|_| Step::text("answer")).collect());
        let mut options = options(&root, Arc::clone(&provider));
        let queries = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&queries);
        options.recall = Some(Arc::new(move |id, question| {
            seen.lock()
                .unwrap()
                .push((id.to_owned(), question.to_owned()));
            Some(MEMORY.to_owned())
        }));
        let runtime = Runtime::new(options);
        create(&runtime, "ordinary", None);
        create(&runtime, "routine", Some("r1".into()));

        let secret = format!(
            "{} sk-abcdefghijklmnop",
            "말".repeat(RECALL_QUERY_CHARS + 1)
        );
        prompt(&runtime, "ordinary", secret);
        prompt(
            &runtime,
            "ordinary",
            MessageInput {
                attachments: vec![AttachmentInput::Selection(SelectionInput {
                    text: "selected attachment".into(),
                    ..SelectionInput::default()
                })],
                ..MessageInput::default()
            },
        );
        runtime
            .command(
                "ordinary",
                Command::Steer {
                    message: "steering text".to_owned().into(),
                    expected_turn_id: None,
                },
            )
            .unwrap();
        assert!(runtime.wait_idle("ordinary", Duration::from_secs(10)));
        runtime
            .queue_routine_notification(
                "ordinary",
                RoutineNotification {
                    routine_id: "r1".into(),
                    name: "routine name".into(),
                    run_conversation_id: "routine".into(),
                },
                "background data".into(),
            )
            .unwrap();
        assert!(runtime.wait_idle("ordinary", Duration::from_secs(10)));
        prompt(&runtime, "routine", "routine question".to_owned());

        assert!(queries.lock().unwrap().is_empty());
        let requests = provider.requests();
        assert_eq!(requests.len(), 5);
        assert!(requests
            .iter()
            .all(|request| !request.system_session.contains(MEMORY)));
    }
}

#[cfg(test)]
mod s5_contract_tests {
    use super::*;
    use crate::agent_rt::permission::NO_KNOWN_FOLDERS;
    use crate::agent_rt::provider::scripted::{Gate, ScriptedFactory, ScriptedProvider, Step};
    use crate::agent_rt::provider::{Completion, ProviderFactory};
    use crate::agent_rt::runtime::{
        Accepted, BranchRequest, Command, NewSession, Runtime, RuntimeError, RuntimeOptions,
        MAX_WAITING_MESSAGES,
    };
    use crate::agent_rt::session::{ExecutionEffect, ModelRef, PermissionMode};
    use crate::agent_rt::test_support::{FakeClock, SeqIds, TestDir};
    use crate::agent_rt::transcript::{self, QueuedMessage};
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    fn make_runtime_with(
        root: &TestDir,
        factory: Arc<dyn ProviderFactory>,
        events: Arc<Mutex<Vec<Event>>>,
        extra_tools: Vec<Arc<dyn Tool>>,
    ) -> Runtime {
        let seen = Arc::clone(&events);
        let mut options = RuntimeOptions::new(
            root.path().join("naru").join("ai"),
            factory,
            Arc::new(move |event| seen.lock().unwrap().push(event)),
        );
        options.clock = Arc::new(FakeClock::new());
        options.ids = Arc::new(SeqIds::default());
        options.known_folders = NO_KNOWN_FOLDERS.clone();
        options.extra_tools = extra_tools;
        options.steer_preempts = false;
        Runtime::new(options)
    }

    fn make_session(runtime: &Runtime, id: &str, mode: PermissionMode) -> PathBuf {
        runtime
            .create_session(NewSession {
                id: id.into(),
                project_id: None,
                model: ModelRef {
                    provider: "scripted".into(),
                    id: "gpt-5.5".into(),
                },
                permission_mode: Some(mode),
                final_confirm: false,
                routine_id: None,
                permission: Default::default(),
            })
            .unwrap()
            .dir
    }

    #[test]
    fn s5_h1_queue_two_and_steer_one_monotonic_session_seq_and_single_execution() {
        let root = TestDir::new();
        let hold = Gate::new();
        let provider = ScriptedProvider::new(vec![
            Step::tool_call("c1", "get_time", json!({})).gated(&hold),
            Step::text("조향 반영 첫 답"),
            Step::text("큐1 답"),
            Step::text("큐2 답"),
        ]);
        let events = Arc::new(Mutex::new(Vec::new()));
        let runtime = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(Arc::clone(&provider))),
            Arc::clone(&events),
            Vec::new(),
        );
        make_session(&runtime, "h1", PermissionMode::FullAccess);

        let ack0 = runtime
            .command_with_ack(
                "h1",
                Command::Prompt {
                    message: "초기 질문".into(),
                },
                false,
            )
            .unwrap();
        let Accepted::Started { ref turn_id, .. } = ack0.accepted else {
            panic!("expected Started");
        };
        hold.wait_reached();

        let ack_q1 = runtime
            .command_with_ack(
                "h1",
                Command::Queue {
                    message: "큐 첫째".into(),
                },
                false,
            )
            .unwrap();
        let ack_q2 = runtime
            .command_with_ack(
                "h1",
                Command::Queue {
                    message: "큐 둘째".into(),
                },
                false,
            )
            .unwrap();
        let ack_s1 = runtime
            .command_with_ack(
                "h1",
                Command::Steer {
                    message: "조향 개입".into(),
                    expected_turn_id: Some(turn_id.clone()),
                },
                false,
            )
            .unwrap();

        assert!(ack0.session_seq < ack_q1.session_seq);
        assert!(ack_q1.session_seq < ack_q2.session_seq);
        assert!(ack_q2.session_seq < ack_s1.session_seq);
        let ids: HashSet<&str> = [
            ack0.intake_id.as_str(),
            ack_q1.intake_id.as_str(),
            ack_q2.intake_id.as_str(),
            ack_s1.intake_id.as_str(),
        ]
        .into_iter()
        .collect();
        assert_eq!(ids.len(), 4);
        assert!(ids.iter().all(|id| !id.is_empty()));

        hold.release();
        assert!(runtime.wait_idle("h1", Duration::from_secs(10)));

        let summary = runtime.summary("h1").unwrap();
        assert_eq!(summary.status, SessionStatus::Idle);
        assert!(summary.queued.is_empty());
        assert!(summary.steering.is_empty());
        assert!(summary.session_seq > ack_s1.session_seq);

        let captured = events.lock().unwrap().clone();
        assert!(!captured.is_empty());
        for pair in captured.windows(2) {
            assert!(
                pair[0].session_seq < pair[1].session_seq,
                "non-monotonic event session_seq: {} >= {}",
                pair[0].session_seq,
                pair[1].session_seq
            );
        }

        let page = runtime.rows("h1", None, 200).unwrap();
        let user_texts: Vec<&str> = page
            .rows
            .iter()
            .filter(|r| r["role"] == "user")
            .filter_map(|r| r["content"][0]["text"].as_str())
            .collect();
        assert_eq!(
            user_texts,
            ["초기 질문", "조향 개입", "큐 첫째", "큐 둘째"]
        );
        assert_eq!(provider.requests().len(), 4);
    }

    #[test]
    fn s5_h2_edit_user_message_and_branch_session_resync_since() {
        let root = TestDir::new();
        let provider = ScriptedProvider::new(vec![
            Step::text("첫 답"),
            Step::text("둘째 답"),
            Step::text("편집된 답"),
        ]);
        let events = Arc::new(Mutex::new(Vec::new()));
        let runtime = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(Arc::clone(&provider))),
            events,
            Vec::new(),
        );
        let dir = make_session(&runtime, "h2", PermissionMode::Guard);

        runtime
            .command(
                "h2",
                Command::Prompt {
                    message: "첫 질문".into(),
                },
            )
            .unwrap();
        assert!(runtime.wait_idle("h2", Duration::from_secs(10)));
        runtime
            .command(
                "h2",
                Command::Prompt {
                    message: "둘째 질문".into(),
                },
            )
            .unwrap();
        assert!(runtime.wait_idle("h2", Duration::from_secs(10)));

        let all_before = runtime.rows("h2", None, 200).unwrap();
        let first_user_id = all_before
            .rows
            .iter()
            .find(|r| r["role"] == "user")
            .and_then(|r| r["id"].as_u64())
            .unwrap();
        let first_assistant_id = all_before
            .rows
            .iter()
            .find(|r| r["role"] == "assistant")
            .and_then(|r| r["id"].as_u64())
            .unwrap();

        // Incremental resync with matching revision returns delta without full_reset.
        let inc = runtime
            .resync_since("h2", 0, Some(first_assistant_id), 200)
            .unwrap();
        assert!(!inc.full_reset);
        assert!(inc
            .rows
            .rows
            .iter()
            .any(|r| r["role"] == "user" && r["content"][0]["text"] == "둘째 질문"));

        // Branch before editing and verify byte prefix integrity + resync_since on branch.
        let source_bytes_before = std::fs::read(dir.join(transcript::FILE_NAME)).unwrap();
        let branched = runtime
            .branch_session(
                "h2",
                first_assistant_id,
                BranchRequest {
                    new_id: "h2-branch",
                    project_id: None,
                    parent_title: "원본 대화",
                },
            )
            .unwrap();
        let branch_bytes = std::fs::read(branched.dir.join(transcript::FILE_NAME)).unwrap();
        let branch_scanned = transcript::scan(&branch_bytes);
        let branch_cut = branch_scanned.rows[branch_scanned.rows.len() - 2].id as usize;
        assert_eq!(&branch_bytes[..branch_cut], &source_bytes_before[..branch_cut]);
        let branch_snap = runtime.resync_since("h2-branch", 0, None, 200).unwrap();
        assert!(!branch_snap.full_reset);
        assert!(branch_snap.session_seq >= 1);

        // Edit the first user message: transcript_revision increments and stale revision triggers full_reset.
        let edited = runtime
            .edit_user_message("h2", first_user_id, "고친 첫 질문")
            .unwrap();
        assert_eq!(edited.transcript_revision, 1);
        assert!(runtime.wait_idle("h2", Duration::from_secs(10)));

        let reset = runtime
            .resync_since("h2", 0, Some(first_assistant_id), 200)
            .unwrap();
        assert!(reset.full_reset);
        assert_eq!(reset.summary.transcript_revision, 1);
        let reset_users: Vec<&str> = reset
            .rows
            .rows
            .iter()
            .filter(|r| r["role"] == "user")
            .filter_map(|r| r["content"][0]["text"].as_str())
            .collect();
        assert_eq!(reset_users, ["고친 첫 질문"]);
        assert!(reset
            .rows
            .rows
            .iter()
            .any(|r| r["role"] == "assistant" && r["content"][0]["text"] == "편집된 답"));
    }

    #[test]
    fn s5_b1_korean_context_overflow_95pct_and_run_budget_12_steps_24_calls() {
        let root = TestDir::new();
        let mut steps = Vec::new();
        steps.push(Step::text("한국어 통과"));
        for idx in 0..20 {
            steps.push(Step::tool_call(&format!("ms_{idx}"), "get_time", json!({})));
        }

        let provider = ScriptedProvider::new(steps);
        let events = Arc::new(Mutex::new(Vec::new()));
        let runtime = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(Arc::clone(&provider))),
            Arc::clone(&events),
            Vec::new(),
        );

        // Part 1: Korean heavy context at ~95%+ of context window triggers ContextOverflow
        // where naive byte/4 estimation would have dangerously undercounted.
        make_session(&runtime, "b1-ko", PermissionMode::Guard);
        let ko_text = "가".repeat(3_000); // 9,000 UTF-8 bytes: old len/4 = 2,250 tokens, accurate = 5,400 tokens
        provider.set_context_window(Some(5_800)); // ~95% filled by prompt + Korean user message before 1024 output reserve
        runtime
            .command(
                "b1-ko",
                Command::Prompt {
                    message: ko_text.into(),
                },
            )
            .unwrap();
        assert!(runtime.wait_idle("b1-ko", Duration::from_secs(10)));
        let ko_summary = runtime.summary("b1-ko").unwrap();
        assert_eq!(ko_summary.status, SessionStatus::Errored);
        assert_eq!(ko_summary.error.as_deref(), Some(CONTEXT_OVERFLOW));
        assert_eq!(provider.requests().len(), 0);

        provider.set_context_window(Some(50_000));
        runtime.command("b1-ko", Command::Continue).unwrap();
        assert!(runtime.wait_idle("b1-ko", Duration::from_secs(10)));
        assert_eq!(runtime.summary("b1-ko").unwrap().status, SessionStatus::Idle);
        assert_eq!(provider.requests().len(), 1);

        // Part 2: MAX_MODEL_STEPS = 12 stops cleanly with LimitReached (Idle, 0 infinite loop).
        make_session(&runtime, "b1-steps", PermissionMode::FullAccess);
        let req_before_steps = provider.requests().len();
        runtime
            .command(
                "b1-steps",
                Command::Prompt {
                    message: "열두 스텝 시험".into(),
                },
            )
            .unwrap();
        assert!(runtime.wait_idle("b1-steps", Duration::from_secs(10)));
        assert_eq!(
            runtime.summary("b1-steps").unwrap().status,
            SessionStatus::Idle
        );
        assert_eq!(
            provider.requests().len() - req_before_steps,
            MAX_MODEL_STEPS as usize
        );
        let step_rows = runtime.rows("b1-steps", None, 200).unwrap().rows;
        assert!(step_rows.iter().any(|r| {
            r["role"] == "system-message"
                && r["kind"] == RUN_LIMIT_NOTICE_KIND
                && r["content"]
                    .as_str()
                    .is_some_and(|c| c.contains("MAX_MODEL_STEPS=12"))
        }));

        // Part 3: MAX_TOOL_CALLS_PER_RUN = 24 stops cleanly after 24 tool executions (6 steps * 4 calls).
        let mut call_steps = Vec::new();
        for step_idx in 0..10 {
            let batch: Vec<(String, &'static str, Value)> = (0..4)
                .map(|c| (format!("tc_{step_idx}_{c}"), "get_time", json!({})))
                .collect();
            call_steps.push(Step::tool_calls(
                batch
                    .iter()
                    .map(|(id, name, args)| (id.as_str(), *name, args.clone()))
                    .collect(),
            ));
        }
        let call_provider = ScriptedProvider::new(call_steps);
        let call_events = Arc::new(Mutex::new(Vec::new()));
        let call_runtime = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(call_provider)),
            Arc::clone(&call_events),
            Vec::new(),
        );
        make_session(&call_runtime, "b1-calls", PermissionMode::FullAccess);
        call_runtime
            .command(
                "b1-calls",
                Command::Prompt {
                    message: "스물네 번 도구 상한 시험".into(),
                },
            )
            .unwrap();
        assert!(call_runtime.wait_idle("b1-calls", Duration::from_secs(10)));
        assert_eq!(
            call_runtime.summary("b1-calls").unwrap().status,
            SessionStatus::Idle
        );
        let executed_tools = call_events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e.kind, EventKind::ToolExecutionStart { .. }))
            .count();
        assert_eq!(executed_tools, MAX_TOOL_CALLS_PER_RUN as usize);
        let call_rows = call_runtime.rows("b1-calls", None, 200).unwrap().rows;
        assert!(call_rows.iter().any(|r| {
            r["role"] == "system-message"
                && r["kind"] == RUN_LIMIT_NOTICE_KIND
                && r["content"]
                    .as_str()
                    .is_some_and(|c| c.contains("MAX_TOOL_CALLS_PER_RUN=24"))
        }));
    }

    struct MalformedStreamProvider {
        mode: Mutex<&'static str>,
    }

    impl Provider for MalformedStreamProvider {
        fn stream(
            &self,
            _request: &ProviderRequest,
            _cancel: &CancelToken,
            on_event: &mut dyn FnMut(StreamEvent),
        ) -> Result<Completion, ProviderError> {
            let mode = *self.mode.lock().unwrap();
            match mode {
                "oversized_delta" => {
                    on_event(StreamEvent::TextStart {
                        index: 0,
                        phase: None,
                    });
                    on_event(StreamEvent::TextDelta {
                        index: 0,
                        delta: "a".repeat(MAX_SINGLE_STREAM_EVENT_BYTES + 1),
                    });
                }
                "unregistered_tool_delta" => {
                    on_event(StreamEvent::ToolCallDelta {
                        index: 3,
                        delta: "{}".into(),
                    });
                }
                "delta_after_finish" => {
                    on_event(StreamEvent::TextStart {
                        index: 0,
                        phase: None,
                    });
                    on_event(StreamEvent::TextEnd { index: 0 });
                    on_event(StreamEvent::TextDelta {
                        index: 0,
                        delta: "late".into(),
                    });
                }
                _ => {}
            }
            Ok(Completion {
                content: vec![AssistantContent::ToolCall {
                    id: "bad_call".into(),
                    name: "counter_tool".into(),
                    arguments: json!({}),
                }],
                finish: FinishReason::ToolUse,
                usage: None,
                provider_data: None,
            })
        }
    }

    struct SingleProviderFactory(Arc<dyn Provider>);
    impl ProviderFactory for SingleProviderFactory {
        fn provider(&self, _model: &ModelRef) -> Result<Arc<dyn Provider>, String> {
            Ok(Arc::clone(&self.0))
        }
    }

    struct CounterTool(Arc<AtomicUsize>);
    impl Tool for CounterTool {
        fn name(&self) -> &str {
            "counter_tool"
        }
        fn description(&self) -> &str {
            "Counts executions."
        }
        fn parameters(&self) -> Value {
            json!({"type": "object", "properties": {}, "additionalProperties": false})
        }
        fn execute(
            &self,
            _arguments: &Value,
            _context: &ToolContext<'_>,
        ) -> Result<ToolOutput, String> {
            self.0.fetch_add(1, Ordering::AcqRel);
            Ok(ToolOutput::text("counted"))
        }
    }

    #[test]
    fn s5_b2_oversized_512kib_plus_1_delta_protocol_errors_and_33rd_queue_full() {
        let root = TestDir::new();
        let counter = Arc::new(AtomicUsize::new(0));
        let malformed = Arc::new(MalformedStreamProvider {
            mode: Mutex::new("oversized_delta"),
        });
        let events = Arc::new(Mutex::new(Vec::new()));
        let runtime = make_runtime_with(
            &root,
            Arc::new(SingleProviderFactory(malformed.clone())),
            events,
            vec![Arc::new(CounterTool(Arc::clone(&counter)))],
        );

        for (idx, mode) in [
            "oversized_delta",
            "unregistered_tool_delta",
            "delta_after_finish",
        ]
        .into_iter()
        .enumerate()
        {
            *malformed.mode.lock().unwrap() = mode;
            let id = format!("b2-proto-{idx}");
            make_session(&runtime, &id, PermissionMode::FullAccess);
            runtime
                .command(
                    &id,
                    Command::Prompt {
                        message: "스트림 검증".into(),
                    },
                )
                .unwrap();
            assert!(runtime.wait_idle(&id, Duration::from_secs(10)));
            let summary = runtime.summary(&id).unwrap();
            assert_eq!(summary.status, SessionStatus::Errored, "{mode}");
            assert!(
                summary
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("ProtocolError")),
                "{mode}: {:?}",
                summary.error
            );
            assert_eq!(counter.load(Ordering::Acquire), 0, "{mode} executed tool!");
        }

        // Part 2: MAX_WAITING_MESSAGES (32) boundary -> 33rd Queue and Steer return QueueFull.
        let hold = Gate::new();
        let scripted = ScriptedProvider::new(vec![Step::text("응답").gated(&hold)]);
        let rt2 = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(scripted)),
            Arc::new(Mutex::new(Vec::new())),
            Vec::new(),
        );
        make_session(&rt2, "b2-queue", PermissionMode::Guard);
        rt2.command(
            "b2-queue",
            Command::Prompt {
                message: "실행 유지".into(),
            },
        )
        .unwrap();
        hold.wait_reached();

        for i in 0..MAX_WAITING_MESSAGES {
            let ack = rt2
                .command_with_ack(
                    "b2-queue",
                    Command::Queue {
                        message: format!("대기 {i}").into(),
                    },
                    false,
                )
                .unwrap();
            assert_eq!(ack.accepted, Accepted::Queued);
        }
        assert_eq!(
            rt2.command(
                "b2-queue",
                Command::Queue {
                    message: "서른세 번째".into(),
                },
            ),
            Err(RuntimeError::QueueFull)
        );
        assert_eq!(
            rt2.command(
                "b2-queue",
                Command::Steer {
                    message: "서른세 번째 조향".into(),
                    expected_turn_id: None,
                },
            ),
            Err(RuntimeError::QueueFull)
        );
        hold.release();
        assert!(rt2.wait_idle("b2-queue", Duration::from_secs(10)));
    }

    #[test]
    fn s5_e1_crash_after_take_follow_up_append_before_session_save_deduplicates() {
        let root = TestDir::new();
        let hold = Gate::new();
        let provider1 = ScriptedProvider::new(vec![Step::text("첫 답").gated(&hold)]);
        let rt1 = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(Arc::clone(&provider1))),
            Arc::new(Mutex::new(Vec::new())),
            Vec::new(),
        );
        let dir = make_session(&rt1, "e1", PermissionMode::Guard);
        rt1.command(
            "e1",
            Command::Prompt {
                message: "첫 질문".into(),
            },
        )
        .unwrap();
        hold.wait_reached();

        let ack_q = rt1
            .command_with_ack(
                "e1",
                Command::Queue {
                    message: "한번만 실행될 후속".into(),
                },
                false,
            )
            .unwrap();
        assert!(!ack_q.intake_id.is_empty());

        // Inject crash right after `take_follow_up` writes `Row::User` to `messages.jsonl`
        // and before `session.json` is saved.
        rt1.fail_next_follow_up_save();
        hold.release();
        assert!(rt1.wait_idle("e1", Duration::from_secs(10)));
        drop(rt1);

        // Verify crash artifact on disk: `messages.jsonl` HAS the user row with `queuedIntakeId`,
        // AND `session.json` STILL has the stale `queued_messages` item!
        let stale_record = session::load(&dir).unwrap();
        assert_eq!(stale_record.queued_messages.len(), 1);
        assert_eq!(stale_record.queued_messages[0].intake_id, ack_q.intake_id);
        let disk_rows = transcript::Transcript::open(&dir.join(transcript::FILE_NAME))
            .unwrap()
            .rows;
        assert!(disk_rows.iter().any(|r| {
            matches!(
                &r.row,
                Row::User(u)
                    if u.metadata.as_ref().and_then(|m| m.queued_intake_id.as_deref())
                        == Some(ack_q.intake_id.as_str())
            )
        }));

        // Also inject a legacy item (`intake_id == ""`) matching an already-written user row to verify fallback.
        let mut with_legacy = stale_record;
        with_legacy.queued_messages.push(QueuedMessage {
            intake_id: String::new(),
            timestamp: disk_rows
                .iter()
                .find_map(|r| match &r.row {
                    Row::User(u) => Some(u.timestamp),
                    _ => None,
                })
                .unwrap(),
            content: vec![ContentPart::text("첫 질문")],
            routine_notification: None,
            attachments: Vec::new(),
            notes: Vec::new(),
        });
        session::save(&dir, &with_legacy).unwrap();

        // Restart with a fresh Runtime: `load_session` must deduplicate both and persist clean `session.json`.
        let provider2 = ScriptedProvider::new(vec![Step::text("재기동 후 답")]);
        let rt2 = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(Arc::clone(&provider2))),
            Arc::new(Mutex::new(Vec::new())),
            Vec::new(),
        );
        let summary_after_restart = rt2.summary("e1").unwrap();
        assert!(
            summary_after_restart.queued.is_empty(),
            "duplicate queued messages remained: {:?}",
            summary_after_restart.queued
        );
        assert!(session::load(&dir).unwrap().queued_messages.is_empty());

        rt2.command(
            "e1",
            Command::Prompt {
                message: "새 질문".into(),
            },
        )
        .unwrap();
        assert!(rt2.wait_idle("e1", Duration::from_secs(10)));

        let final_rows = rt2.rows("e1", None, 200).unwrap().rows;
        let follow_up_count = final_rows
            .iter()
            .filter(|r| {
                r["role"] == "user" && r["content"][0]["text"] == "한번만 실행될 후속"
            })
            .count();
        assert_eq!(follow_up_count, 1);
    }

    #[test]
    fn s5_e2_stale_turn_steer_rejected_and_steer_save_failure_rolls_back() {
        let root = TestDir::new();
        let hold = Gate::new();
        let provider = ScriptedProvider::new(vec![
            Step::text("첫 턴 답"),
            Step::text("둘째 턴 답").gated(&hold),
        ]);
        let runtime = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(provider)),
            Arc::new(Mutex::new(Vec::new())),
            Vec::new(),
        );
        let dir = make_session(&runtime, "e2", PermissionMode::Guard);

        let first_ack = runtime
            .command_with_ack(
                "e2",
                Command::Prompt {
                    message: "첫 턴".into(),
                },
                false,
            )
            .unwrap();
        let Accepted::Started {
            turn_id: ended_turn_id,
            ..
        } = first_ack.accepted
        else {
            panic!("expected Started");
        };
        assert!(runtime.wait_idle("e2", Duration::from_secs(10)));

        // (1) Steer targeting a finished turn_id while idle must be rejected with TurnEnded (no new run).
        assert_eq!(
            runtime.command_with_ack(
                "e2",
                Command::Steer {
                    message: "끝난 턴에 조향".into(),
                    expected_turn_id: Some(ended_turn_id.clone()),
                },
                false,
            ),
            Err(RuntimeError::TurnEnded)
        );
        assert_eq!(runtime.summary("e2").unwrap().status, SessionStatus::Idle);

        // Start second turn and test mismatched expected_turn_id + session.json I/O failure rollback.
        let second_ack = runtime
            .command_with_ack(
                "e2",
                Command::Prompt {
                    message: "둘째 턴".into(),
                },
                false,
            )
            .unwrap();
        let Accepted::Started {
            turn_id: active_turn_id,
            ..
        } = second_ack.accepted
        else {
            panic!("expected Started");
        };
        hold.wait_reached();

        assert_eq!(
            runtime.command(
                "e2",
                Command::Steer {
                    message: "엉뚱한 턴".into(),
                    expected_turn_id: Some(ended_turn_id),
                },
            ),
            Err(RuntimeError::TurnEnded)
        );

        // (2) Inject I/O error during Command::Steer `session.json` save and verify full rollback.
        let disk_before = session::load(&dir).unwrap();
        runtime.fail_next_steer_save();
        let err = runtime.command_with_ack(
            "e2",
            Command::Steer {
                message: "롤백될 조향".into(),
                expected_turn_id: Some(active_turn_id),
            },
            false,
        );
        assert!(matches!(err, Err(RuntimeError::Io(_))), "{err:?}");
        let mem_summary = runtime.summary("e2").unwrap();
        assert!(mem_summary.steering.is_empty());
        assert_eq!(session::load(&dir).unwrap(), disk_before);

        hold.release();
        assert!(runtime.wait_idle("e2", Duration::from_secs(10)));
        let rows = runtime.rows("e2", None, 200).unwrap().rows;
        assert!(!rows
            .iter()
            .any(|r| r["content"][0]["text"] == "롤백될 조향"));
    }

    struct CrashAfterPhase2Tool {
        side_effects: Arc<AtomicUsize>,
        saw_pending_on_disk: Arc<AtomicBool>,
        session_handle: Arc<Mutex<Option<Arc<Session>>>>,
    }

    impl Tool for CrashAfterPhase2Tool {
        fn name(&self) -> &str {
            "mutating_write"
        }
        fn description(&self) -> &str {
            "Commits Phase 2 PendingExecution then simulates process crash."
        }
        fn parameters(&self) -> Value {
            json!({"type": "object", "properties": {}, "additionalProperties": false})
        }
        fn execute(
            &self,
            _arguments: &Value,
            context: &ToolContext<'_>,
        ) -> Result<ToolOutput, String> {
            self.side_effects.fetch_add(1, Ordering::AcqRel);
            let on_disk = session::load(context.session_dir).map_err(|e| e.to_string())?;
            if let Some(pe) = &on_disk.pending_execution {
                if pe.call_id == context.call_id && pe.effect() == ExecutionEffect::Mutating {
                    self.saw_pending_on_disk.store(true, Ordering::Release);
                }
            }
            if let Some(session) = self.session_handle.lock().unwrap().as_ref() {
                session.lock().detach = true;
            }
            Ok(ToolOutput::text("done"))
        }
    }

    #[test]
    fn s5_e3_phase2_pending_execution_crash_reconciled_for_host_and_claude_without_replay() {
        let root = TestDir::new();
        let side_effects = Arc::new(AtomicUsize::new(0));
        let saw_pending = Arc::new(AtomicBool::new(false));
        let session_handle: Arc<Mutex<Option<Arc<Session>>>> = Arc::new(Mutex::new(None));

        let provider1 = ScriptedProvider::new(vec![Step::tool_call(
            "call_mut_1",
            "mutating_write",
            json!({}),
        )]);
        let rt1 = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(provider1)),
            Arc::new(Mutex::new(Vec::new())),
            vec![Arc::new(CrashAfterPhase2Tool {
                side_effects: Arc::clone(&side_effects),
                saw_pending_on_disk: Arc::clone(&saw_pending),
                session_handle: Arc::clone(&session_handle),
            })],
        );
        let host_dir = make_session(&rt1, "host-crash", PermissionMode::FullAccess);
        *session_handle.lock().unwrap() = Some(rt1.session("host-crash", None).unwrap());

        rt1.command(
            "host-crash",
            Command::Prompt {
                message: "쓰기 실행".into(),
            },
        )
        .unwrap();
        assert!(rt1.wait_idle("host-crash", Duration::from_secs(10)));
        *session_handle.lock().unwrap() = None;
        drop(rt1);

        assert!(saw_pending.load(Ordering::Acquire));
        assert_eq!(side_effects.load(Ordering::Acquire), 1);
        assert!(session::load(&host_dir).unwrap().pending_execution.is_some());

        // Also seed a crashed Claude session with Phase 2 `PendingExecution` committed on disk.
        let account_root = root.path().join("naru").join("ai");
        let mut claude_record = session::sample_record("claude-crash", root.path());
        claude_record.status = SessionStatus::Running;
        claude_record.model = ModelRef {
            provider: super::super::provider::CLAUDE_CLI_ID.into(),
            id: "sonnet".into(),
        };
        claude_record.pending_execution = Some(PendingExecution {
            run_id: "r-claude".into(),
            call_id: "claude_call_1".into(),
            provider_call_id: "tu_1".into(),
            tool_name: "click".into(),
            args_digest: "abc123".into(),
            approval_digest: None,
            assistant_row: 0,
            committed_at_ms: 50,
        });
        let claude_dir =
            session::create_dir(&account_root, "2026-11-22", &claude_record).unwrap();
        let mut claude_tx =
            transcript::Transcript::open(&claude_dir.join(transcript::FILE_NAME))
                .unwrap()
                .transcript;
        claude_tx
            .append(&Row::TurnLifecycle(TurnLifecycleRow {
                timestamp: 10,
                event: LifecycleEvent::Start,
                turn_id: "t-claude".into(),
                run_id: "r-claude".into(),
                status: None,
            }))
            .unwrap();
        claude_tx
            .append(&Row::User(transcript::UserRow {
                timestamp: 11,
                content: vec![ContentPart::text("클릭해 줘")],
                metadata: None,
            }))
            .unwrap();
        let assistant_row = claude_tx
            .append(&Row::Assistant(AssistantRow {
                timestamp: 12,
                content: vec![AssistantContent::ToolCall {
                    id: "claude_call_1".into(),
                    name: "click".into(),
                    arguments: json!({"target": "btn"}),
                }],
                stop_reason: StopReason::ToolUse,
                error_message: None,
                provider: super::super::provider::CLAUDE_CLI_ID.into(),
                model: "sonnet".into(),
                usage: None,
                provider_data: Some(json!({"naru_scoped_browser": true, "mutating": true})),
            }))
            .unwrap();
        claude_record.pending_execution.as_mut().unwrap().assistant_row = assistant_row;
        session::save(&claude_dir, &claude_record).unwrap();

        // Restart runtime and run `reconcile_pending_executions`: zero side-effect replay!
        let rt2 = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(ScriptedProvider::new(Vec::new()))),
            Arc::new(Mutex::new(Vec::new())),
            vec![Arc::new(CrashAfterPhase2Tool {
                side_effects: Arc::clone(&side_effects),
                saw_pending_on_disk: Arc::clone(&saw_pending),
                session_handle: Arc::new(Mutex::new(None)),
            })],
        );
        let reconciled = rt2.reconcile_pending_executions();
        assert_eq!(
            reconciled,
            vec![
                ("claude-crash".to_owned(), "click".to_owned()),
                ("host-crash".to_owned(), "mutating_write".to_owned()),
            ]
        );
        // Side-effect counter NEVER incremented on recovery!
        assert_eq!(side_effects.load(Ordering::Acquire), 1);

        for (id, dir, call_id) in [
            ("host-crash", &host_dir, "call_mut_1"),
            ("claude-crash", &claude_dir, "claude_call_1"),
        ] {
            let saved = session::load(dir).unwrap();
            assert!(saved.pending_execution.is_none(), "{id}");
            assert_eq!(saved.status, SessionStatus::Interrupted, "{id}");
            let rows = rt2.rows(id, None, 200).unwrap().rows;
            assert!(
                rows.iter().any(|r| {
                    r["role"] == "toolResult"
                        && r["toolCallId"] == call_id
                        && r["isError"] == true
                }),
                "{id} missing error toolResult: {rows:?}"
            );
        }
    }

    struct BarrierParallelMutatingTool {
        name: &'static str,
        barrier: Arc<std::sync::Barrier>,
        executions: Arc<AtomicUsize>,
        saw_both_pending: Arc<AtomicBool>,
        crash_on_barrier: bool,
        session_handle: Arc<Mutex<Option<Arc<Session>>>>,
    }

    impl Tool for BarrierParallelMutatingTool {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "Parallel mutating probe verifying multi-entry PendingExecution journal without overwrite."
        }
        fn parameters(&self) -> Value {
            json!({"type": "object", "properties": {}, "additionalProperties": false})
        }
        fn execute(
            &self,
            _arguments: &Value,
            context: &ToolContext<'_>,
        ) -> Result<ToolOutput, String> {
            self.executions.fetch_add(1, Ordering::AcqRel);
            self.barrier.wait();
            let record = session::load(context.session_dir).map_err(|e| e.to_string())?;
            let all = session::load_pending_executions(context.session_dir, &record);
            if all.iter().any(|pe| pe.call_id == "m1") && all.iter().any(|pe| pe.call_id == "m2") {
                self.saw_both_pending.store(true, Ordering::Release);
            }
            if self.crash_on_barrier {
                if let Some(session) = self.session_handle.lock().unwrap().as_ref() {
                    session.lock().detach = true;
                }
            }
            self.barrier.wait();
            Ok(ToolOutput::text("mutated"))
        }
    }

    #[test]
    fn rb_b3_parallel_mutating_tools_preserve_all_pending_entries_and_crash_reconciles_without_replay() {
        let root = TestDir::new();

        // Case 1: Normal parallel completion — both `m1` and `m2` coexist in the Phase 2
        // journal simultaneously (zero overwrite!) and clean up completely once written.
        let barrier1 = Arc::new(std::sync::Barrier::new(2));
        let executions1 = Arc::new(AtomicUsize::new(0));
        let saw_both1 = Arc::new(AtomicBool::new(false));
        let provider1 = ScriptedProvider::new(vec![
            Step::tool_calls(vec![
                ("m1", "mut_a", json!({})),
                ("m2", "mut_b", json!({})),
            ]),
            Step::text("완료"),
        ]);
        let rt1 = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(provider1)),
            Arc::new(Mutex::new(Vec::new())),
            vec![
                Arc::new(BarrierParallelMutatingTool {
                    name: "mut_a",
                    barrier: Arc::clone(&barrier1),
                    executions: Arc::clone(&executions1),
                    saw_both_pending: Arc::clone(&saw_both1),
                    crash_on_barrier: false,
                    session_handle: Arc::new(Mutex::new(None)),
                }),
                Arc::new(BarrierParallelMutatingTool {
                    name: "mut_b",
                    barrier: Arc::clone(&barrier1),
                    executions: Arc::clone(&executions1),
                    saw_both_pending: Arc::clone(&saw_both1),
                    crash_on_barrier: false,
                    session_handle: Arc::new(Mutex::new(None)),
                }),
            ],
        );
        let ok_dir = make_session(&rt1, "parallel-ok", PermissionMode::FullAccess);
        rt1.command(
            "parallel-ok",
            Command::Prompt {
                message: "병렬 변이 정상 완료".into(),
            },
        )
        .unwrap();
        assert!(rt1.wait_idle("parallel-ok", Duration::from_secs(10)));
        assert_eq!(executions1.load(Ordering::Acquire), 2);
        assert!(
            saw_both1.load(Ordering::Acquire),
            "both parallel mutating call_ids must coexist in PendingExecution journal without overwrite"
        );
        let ok_saved = session::load(&ok_dir).unwrap();
        assert!(ok_saved.pending_execution.is_none());
        assert!(session::load_pending_executions(&ok_dir, &ok_saved).is_empty());

        // Case 2: Process crash mid-parallel execution while BOTH `m1` and `m2` are in Phase 2!
        let barrier2 = Arc::new(std::sync::Barrier::new(2));
        let executions2 = Arc::new(AtomicUsize::new(0));
        let saw_both2 = Arc::new(AtomicBool::new(false));
        let session_handle: Arc<Mutex<Option<Arc<Session>>>> = Arc::new(Mutex::new(None));
        let provider2 = ScriptedProvider::new(vec![Step::tool_calls(vec![
            ("m1", "mut_a", json!({})),
            ("m2", "mut_b", json!({})),
        ])]);
        let rt2 = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(provider2)),
            Arc::new(Mutex::new(Vec::new())),
            vec![
                Arc::new(BarrierParallelMutatingTool {
                    name: "mut_a",
                    barrier: Arc::clone(&barrier2),
                    executions: Arc::clone(&executions2),
                    saw_both_pending: Arc::clone(&saw_both2),
                    crash_on_barrier: true,
                    session_handle: Arc::clone(&session_handle),
                }),
                Arc::new(BarrierParallelMutatingTool {
                    name: "mut_b",
                    barrier: Arc::clone(&barrier2),
                    executions: Arc::clone(&executions2),
                    saw_both_pending: Arc::clone(&saw_both2),
                    crash_on_barrier: true,
                    session_handle: Arc::clone(&session_handle),
                }),
            ],
        );
        let crash_dir = make_session(&rt2, "parallel-crash", PermissionMode::FullAccess);
        *session_handle.lock().unwrap() = Some(rt2.session("parallel-crash", None).unwrap());
        rt2.command(
            "parallel-crash",
            Command::Prompt {
                message: "병렬 변이 중 크래시".into(),
            },
        )
        .unwrap();
        assert!(rt2.wait_idle("parallel-crash", Duration::from_secs(10)));
        *session_handle.lock().unwrap() = None;
        drop(rt2);

        assert_eq!(executions2.load(Ordering::Acquire), 2);
        assert!(saw_both2.load(Ordering::Acquire));
        let crashed_on_disk = session::load(&crash_dir).unwrap();
        let persisted_journal = session::load_pending_executions(&crash_dir, &crashed_on_disk);
        assert_eq!(persisted_journal.len(), 2);
        session::save_pending_executions(&crash_dir, &persisted_journal).unwrap();

        // Restart and run `reconcile_pending_executions`: BOTH calls reconciled, ZERO replays!
        let exec_after = Arc::new(AtomicUsize::new(0));
        let rt_recover = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(ScriptedProvider::new(Vec::new()))),
            Arc::new(Mutex::new(Vec::new())),
            vec![
                Arc::new(BarrierParallelMutatingTool {
                    name: "mut_a",
                    barrier: Arc::new(std::sync::Barrier::new(1)),
                    executions: Arc::clone(&exec_after),
                    saw_both_pending: Arc::new(AtomicBool::new(false)),
                    crash_on_barrier: false,
                    session_handle: Arc::new(Mutex::new(None)),
                }),
                Arc::new(BarrierParallelMutatingTool {
                    name: "mut_b",
                    barrier: Arc::new(std::sync::Barrier::new(1)),
                    executions: Arc::clone(&exec_after),
                    saw_both_pending: Arc::new(AtomicBool::new(false)),
                    crash_on_barrier: false,
                    session_handle: Arc::new(Mutex::new(None)),
                }),
            ],
        );
        let mut reconciled = rt_recover.reconcile_pending_executions();
        reconciled.sort();
        assert_eq!(
            reconciled,
            vec![
                ("parallel-crash".to_owned(), "mut_a".to_owned()),
                ("parallel-crash".to_owned(), "mut_b".to_owned()),
            ]
        );
        assert_eq!(exec_after.load(Ordering::Acquire), 0);
        let after_rec = session::load(&crash_dir).unwrap();
        assert!(after_rec.pending_execution.is_none());
        assert!(session::load_pending_executions(&crash_dir, &after_rec).is_empty());
        let rows = rt_recover.rows("parallel-crash", None, 200).unwrap().rows;
        for cid in ["m1", "m2"] {
            assert!(
                rows.iter().any(|r| {
                    r["role"] == "toolResult" && r["toolCallId"] == cid && r["isError"] == true
                }),
                "missing error ToolResult for {cid}"
            );
        }
    }

    struct HugeIndexStreamProvider;
    impl Provider for HugeIndexStreamProvider {
        fn stream(
            &self,
            _request: &ProviderRequest,
            _cancel: &CancelToken,
            on_event: &mut dyn FnMut(StreamEvent),
        ) -> Result<Completion, ProviderError> {
            on_event(StreamEvent::TextStart {
                index: usize::MAX / 2,
                phase: Some(FINAL_ANSWER_PHASE.into()),
            });
            on_event(StreamEvent::TextDelta {
                index: 0,
                delta: "after-poison".into(),
            });
            Ok(Completion {
                content: vec![AssistantContent::ToolCall {
                    id: "never_run".into(),
                    name: "counter_tool".into(),
                    arguments: json!({}),
                }],
                finish: FinishReason::ToolUse,
                usage: None,
                provider_data: None,
            })
        }
    }

    #[test]
    fn rb_h5_huge_stream_index_and_message_bytes_cap_suppress_ui_updates() {
        // Direct unit check: `usize::MAX / 2` and `MAX_STREAM_PARTS` never resize `live.parts`.
        let mut live = LiveMessage {
            timestamp: 1,
            parts: Vec::new(),
            finished: Vec::new(),
        };
        assert!(apply_checked_stream_event(
            &mut live,
            &StreamEvent::TextStart {
                index: MAX_STREAM_PARTS,
                phase: None,
            }
        )
        .is_err());
        assert!(apply_checked_stream_event(
            &mut live,
            &StreamEvent::ThinkingStart {
                index: usize::MAX / 2,
            }
        )
        .is_err());
        assert!(live.parts.is_empty());

        // Cumulative message byte cap check across multiple legal-sized deltas.
        assert!(apply_checked_stream_event(
            &mut live,
            &StreamEvent::TextStart {
                index: 0,
                phase: None,
            }
        )
        .is_ok());
        let chunk = "x".repeat(MAX_SINGLE_STREAM_EVENT_BYTES);
        for _ in 0..(MAX_STREAM_MESSAGE_BYTES / MAX_SINGLE_STREAM_EVENT_BYTES) {
            assert!(apply_checked_stream_event(
                &mut live,
                &StreamEvent::TextDelta {
                    index: 0,
                    delta: chunk.clone(),
                }
            )
            .is_ok());
        }
        assert!(apply_checked_stream_event(
            &mut live,
            &StreamEvent::TextDelta {
                index: 0,
                delta: "z".into(),
            }
        )
        .is_err());

        // End-to-end runtime check: no `EventKind::MessageUpdate` is emitted when protocol fails.
        let root = TestDir::new();
        let counter = Arc::new(AtomicUsize::new(0));
        let events = Arc::new(Mutex::new(Vec::new()));
        let rt = make_runtime_with(
            &root,
            Arc::new(SingleProviderFactory(Arc::new(HugeIndexStreamProvider))),
            Arc::clone(&events),
            vec![Arc::new(CounterTool(Arc::clone(&counter)))],
        );
        make_session(&rt, "h5-proto", PermissionMode::FullAccess);
        rt.command(
            "h5-proto",
            Command::Prompt {
                message: "오염 스트림 검사".into(),
            },
        )
        .unwrap();
        assert!(rt.wait_idle("h5-proto", Duration::from_secs(10)));
        assert_eq!(rt.summary("h5-proto").unwrap().status, SessionStatus::Errored);
        assert_eq!(counter.load(Ordering::Acquire), 0);
        let emitted_updates = events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.session_id == "h5-proto" && matches!(e.kind, EventKind::MessageUpdate { .. }))
            .count();
        assert_eq!(
            emitted_updates, 0,
            "poisoned stream events must never emit MessageUpdate to UI"
        );
    }

    #[test]
    fn rb_m1_session_seq_monotonic_on_disk_and_intake_ack_precedes_agent_start() {
        let root = TestDir::new();
        let seq_dir = root.path().join("seq_probe");
        std::fs::create_dir_all(&seq_dir).unwrap();
        session::save_session_seq(&seq_dir, 42);
        session::save_session_seq(&seq_dir, 7);
        assert_eq!(session::load_session_seq(&seq_dir), 42);
        session::save_session_seq(&seq_dir, 43);
        assert_eq!(session::load_session_seq(&seq_dir), 43);

        let events = Arc::new(Mutex::new(Vec::new()));
        let provider = ScriptedProvider::new(vec![Step::text("순번 검증")]);
        let rt = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(provider)),
            Arc::clone(&events),
            Vec::new(),
        );
        make_session(&rt, "m1-seq", PermissionMode::Guard);
        let ack = rt
            .command_with_ack(
                "m1-seq",
                Command::Prompt {
                    message: "안녕".into(),
                },
                false,
            )
            .unwrap();
        assert!(rt.wait_idle("m1-seq", Duration::from_secs(10)));
        let recorded = events.lock().unwrap();
        let agent_start_seq = recorded
            .iter()
            .find(|e| e.session_id == "m1-seq" && matches!(e.kind, EventKind::AgentStart))
            .map(|e| e.session_seq)
            .expect("AgentStart event");
        let turn_start_seq = recorded
            .iter()
            .find(|e| e.session_id == "m1-seq" && matches!(e.kind, EventKind::TurnStart))
            .map(|e| e.session_seq)
            .expect("TurnStart event");
        assert!(
            ack.session_seq < agent_start_seq && agent_start_seq < turn_start_seq,
            "expected ack({}) < agent_start({}) < turn_start({})",
            ack.session_seq,
            agent_start_seq,
            turn_start_seq
        );
    }

    #[test]
    fn rb_m5_step_tool_calls_above_max_calls_per_step_are_capped_at_eight() {
        let root = TestDir::new();
        let counter = Arc::new(AtomicUsize::new(0));
        let ten_calls: Vec<(String, &'static str, Value)> = (0..10)
            .map(|i| (format!("step_c_{i}"), "get_time", json!({})))
            .collect();
        let provider = ScriptedProvider::new(vec![
            Step::tool_calls(
                ten_calls
                    .iter()
                    .map(|(id, name, args)| (id.as_str(), *name, args.clone()))
                    .collect(),
            ),
            Step::text("끝"),
        ]);
        let events = Arc::new(Mutex::new(Vec::new()));
        let rt = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(provider)),
            Arc::clone(&events),
            vec![Arc::new(CounterTool(counter))],
        );
        make_session(&rt, "m5-cap", PermissionMode::FullAccess);
        rt.command(
            "m5-cap",
            Command::Prompt {
                message: "열 개 호출".into(),
            },
        )
        .unwrap();
        assert!(rt.wait_idle("m5-cap", Duration::from_secs(10)));
        let started = events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| {
                e.session_id == "m5-cap" && matches!(e.kind, EventKind::ToolExecutionStart { .. })
            })
            .count();
        assert_eq!(started, MAX_CALLS_PER_STEP);
        let rows = rt.rows("m5-cap", None, 200).unwrap().rows;
        for skipped_id in ["step_c_8", "step_c_9"] {
            assert!(
                rows.iter().any(|r| {
                    r["role"] == "toolResult"
                        && r["toolCallId"] == skipped_id
                        && r["isError"] == true
                }),
                "expected {skipped_id} to be refused by per-step cap"
            );
        }
    }

    #[test]
    fn rb_child_permission_ceiling_clamps_live_parent_mode_and_never_amplifies() {
        use crate::agent_rt::runtime::ChildPermissionCeiling;

        let root = TestDir::new();
        let provider = ScriptedProvider::new(vec![
            Step::tool_call(
                "w_ok",
                "write_file",
                json!({"file_path": "allowed_by_parent.txt", "content": "1"}),
            ),
            Step::text("1차 완료"),
            Step::tool_call(
                "w_blocked_parent",
                "write_file",
                json!({"file_path": "blocked_when_parent_ro.txt", "content": "2"}),
            ),
            Step::tool_call(
                "w_never_amplify",
                "write_file",
                json!({"file_path": "evil.exe", "content": "MZ"}),
            ),
            Step::text("2차 완료"),
        ]);
        let rt = make_runtime_with(
            &root,
            Arc::new(ScriptedFactory::new(provider)),
            Arc::new(Mutex::new(Vec::new())),
            Vec::new(),
        );
        make_session(&rt, "parent-live", PermissionMode::FullAccess);
        make_session(&rt, "child-live", PermissionMode::FullAccess);

        // Bind child to live parent evaluator; deliberately return `Allow` for `.exe` inside
        // the callback to prove `ChildPermissionCeiling` still intersects with `child_verdict`
        // and never amplifies a policy `Deny` into `Allow`.
        rt.set_child_permission_ceiling(
            "child-live",
            Some(ChildPermissionCeiling::from_parent(
                "parent-live",
                |parent_eval, _child_verdict, req| {
                    if let PermissionRequest::File { path, .. } = req {
                        if path.extension().is_some_and(|e| e == "exe") {
                            return Verdict::Allow;
                        }
                    }
                    parent_eval.evaluate(req)
                },
            )),
        )
        .unwrap();

        // Run 1: parent is FullAccess -> child write succeeds.
        rt.command(
            "child-live",
            Command::Prompt {
                message: "1차 쓰기".into(),
            },
        )
        .unwrap();
        assert!(rt.wait_idle("child-live", Duration::from_secs(10)));
        let home_dir = root.path().join("naru").join("ai").join("home");
        assert!(home_dir.join("allowed_by_parent.txt").is_file());

        // Parent switches to ReadOnly in real time while child's own mode stays FullAccess!
        rt.set_permission_mode("parent-live", PermissionMode::ReadOnly)
            .unwrap();

        rt.command(
            "child-live",
            Command::Prompt {
                message: "2차 쓰기".into(),
            },
        )
        .unwrap();
        assert!(rt.wait_idle("child-live", Duration::from_secs(10)));
        assert!(
            !home_dir.join("blocked_when_parent_ro.txt").exists(),
            "live parent ReadOnly mode must clamp child FullAccess write"
        );
        assert!(
            !home_dir.join("evil.exe").exists(),
            "ceiling hook must never amplify child policy Deny into Allow"
        );
    }

    #[test]
    fn incremental_stream_byte_counter_avoids_reserialization_and_enforces_total_cap() {
        let mut live = LiveMessage {
            timestamp: 1,
            parts: Vec::new(),
            finished: Vec::new(),
        };
        let mut tracked = 0usize;
        apply_checked_stream_event_with_counter(
            &mut live,
            &StreamEvent::ToolCallStart {
                index: 0,
                id: "tc_big".into(),
                name: "write_file".into(),
            },
            &mut tracked,
        )
        .unwrap();
        let big_payload = "x".repeat(256 * 1024);
        let big_args = json!({ "file_path": "out.txt", "content": big_payload });
        apply_checked_stream_event_with_counter(
            &mut live,
            &StreamEvent::ToolCallEnd {
                index: 0,
                arguments: big_args,
            },
            &mut tracked,
        )
        .unwrap();
        assert!(tracked > 256 * 1024);

        apply_checked_stream_event_with_counter(
            &mut live,
            &StreamEvent::TextStart {
                index: 1,
                phase: None,
            },
            &mut tracked,
        )
        .unwrap();
        // Feed 2,000 deltas after a 256 KiB tool call; O(1) incremental tracking completes
        // immediately without re-serializing `complete: Option<Value>`.
        for _ in 0..2_000 {
            apply_checked_stream_event_with_counter(
                &mut live,
                &StreamEvent::TextDelta {
                    index: 1,
                    delta: "a".into(),
                },
                &mut tracked,
            )
            .unwrap();
        }

        let chunk = "z".repeat(256 * 1024);
        while tracked + chunk.len() <= MAX_STREAM_MESSAGE_BYTES {
            apply_checked_stream_event_with_counter(
                &mut live,
                &StreamEvent::TextDelta {
                    index: 1,
                    delta: chunk.clone(),
                },
                &mut tracked,
            )
            .unwrap();
        }
        let remaining = MAX_STREAM_MESSAGE_BYTES - tracked;
        let overflow = "z".repeat(remaining + 1);
        let err = apply_checked_stream_event_with_counter(
            &mut live,
            &StreamEvent::TextDelta {
                index: 1,
                delta: overflow,
            },
            &mut tracked,
        )
        .unwrap_err();
        assert!(err.0.contains("exceeds limit"));
    }
}
