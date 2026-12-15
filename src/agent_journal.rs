//! Append-only, metadata-only run history. Recovery reports state, never actions to replay.

use crate::agent_contract::{
    deserialize_id, is_id, new_id, AgentProvider, AgentRequest, BrowserCall, BrowserScope,
    CallName, Effect, ErrorCode, RunKey, ToolRequest, ToolResult, ToolStatus, MAX_FILL_CHARS,
    MAX_MODEL_STEPS, MAX_TOOL_CALLS, VERSION,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub const MAX_JOURNAL_BYTES: usize = 256 * 1024;
pub const MAX_JOURNAL_LINE_BYTES: usize = 16 * 1024;
pub const MAX_JOURNAL_EVENTS: usize = MAX_MODEL_STEPS + 5 * MAX_TOOL_CALLS + 1;
pub const MAX_SCOPE_TABS: usize = 256;
const MAX_MODEL_ID_BYTES: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunHeader {
    pub version: u16,
    pub run: RunKey,
    #[serde(deserialize_with = "deserialize_id")]
    pub conversation_id: String,
    #[serde(deserialize_with = "deserialize_id")]
    pub user_message_id: String,
    #[serde(deserialize_with = "deserialize_id")]
    pub assistant_message_id: String,
    pub provider: AgentProvider,
    pub model: String,
    pub scope: BrowserScope,
    pub started_at_unix_ms: u64,
}

impl RunHeader {
    pub fn new(run: RunKey, request: &AgentRequest, started_at_unix_ms: u64) -> Self {
        Self {
            version: VERSION,
            run,
            conversation_id: request.conversation_id.clone(),
            user_message_id: request.user_message_id.clone(),
            assistant_message_id: request.assistant_message_id.clone(),
            provider: request.provider,
            model: request.model.clone(),
            scope: request.scope.clone(),
            started_at_unix_ms,
        }
    }

    fn validate(&self) -> bool {
        self.version == VERSION
            && [
                &self.run.run_id,
                &self.conversation_id,
                &self.user_message_id,
                &self.assistant_message_id,
            ]
            .into_iter()
            .all(|id| is_id(id))
            && self.user_message_id != self.assistant_message_id
            && !self.model.is_empty()
            && self.model.len() <= MAX_MODEL_ID_BYTES
            && self
                .model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
            && self.scope.tab_ids.len() <= MAX_SCOPE_TABS
            && self.scope.tab_ids.iter().collect::<HashSet<_>>().len() == self.scope.tab_ids.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    AllowOnce,
    /// Allowed for the rest of the run: chosen on the prompt, or decided
    /// without a prompt by that earlier choice (docs/CEF_C5_SITE_PERMISSIONS.md).
    AllowRun,
    /// Allowed on the prompt together with a stored `allow` rule for the site.
    AllowSite,
    /// Decided without a prompt by a stored `allow` rule.
    AllowRule,
    Deny,
    /// Decided without a prompt by a stored `deny` rule.
    DenyRule,
    Expired,
}

impl ApprovalDecision {
    /// Whether the call may be dispatched after this decision.
    pub const fn allows(self) -> bool {
        matches!(
            self,
            Self::AllowOnce | Self::AllowRun | Self::AllowSite | Self::AllowRule
        )
    }

    /// The decisions that exist only for the page actions.
    const fn page_action_only(self) -> bool {
        !matches!(self, Self::AllowOnce | Self::Deny | Self::Expired)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Completed,
    Refused,
    Failed,
    Cancelled,
    Interrupted,
    LimitReached,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSummary {
    pub status: ToolStatus,
    pub effect: Effect,
    pub error_code: Option<ErrorCode>,
}

impl ToolSummary {
    fn from_result(result: &ToolResult) -> Self {
        Self {
            status: result.status,
            effect: result.effect,
            error_code: result.error.as_ref().map(|e| e.code),
        }
    }

    fn validate(self) -> bool {
        match (self.status, self.error_code) {
            (ToolStatus::Ok, None) => self.effect != Effect::Unknown,
            (ToolStatus::Error, Some(_)) => true,
            (
                ToolStatus::Denied,
                Some(ErrorCode::UserDenied | ErrorCode::ScopeDenied | ErrorCode::ApprovalExpired),
            ) => self.effect == Effect::None,
            (ToolStatus::Cancelled, Some(ErrorCode::Cancelled)) => true,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum JournalEvent {
    ModelStepCompleted {
        step: u16,
    },
    ToolProposed {
        #[serde(deserialize_with = "deserialize_id")]
        call_id: String,
        tool: CallName,
        args_digest: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_call_id_digest: Option<String>,
        fill_chars: Option<u16>,
    },
    ApprovalRequested {
        #[serde(deserialize_with = "deserialize_id")]
        call_id: String,
        #[serde(deserialize_with = "deserialize_id")]
        approval_id: String,
    },
    ApprovalDecided {
        #[serde(deserialize_with = "deserialize_id")]
        call_id: String,
        #[serde(deserialize_with = "deserialize_id")]
        approval_id: String,
        decision: ApprovalDecision,
    },
    ToolDispatchStarted {
        #[serde(deserialize_with = "deserialize_id")]
        call_id: String,
    },
    ToolFinished {
        #[serde(deserialize_with = "deserialize_id")]
        call_id: String,
        summary: ToolSummary,
    },
    RunFinished {
        status: RunStatus,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalRecord {
    pub seq: u64,
    #[serde(deserialize_with = "deserialize_id")]
    pub event_id: String,
    pub event: JournalEvent,
}

#[derive(Debug)]
pub enum JournalError {
    Io(io::Error),
    Corrupt { line: usize },
    InvalidRecord,
    LimitReached,
    Poisoned,
}

impl std::fmt::Display for JournalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(_) => f.write_str("run journal I/O failed"),
            Self::Corrupt { line } => write!(f, "run journal is corrupt at line {line}"),
            Self::InvalidRecord => f.write_str("invalid run journal state transition"),
            Self::LimitReached => f.write_str("run journal limit reached"),
            Self::Poisoned => f.write_str("run journal is unavailable after a failed write"),
        }
    }
}

impl std::error::Error for JournalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for JournalError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub fn journal_path(profile: &Path, run_id: &str) -> Result<PathBuf, JournalError> {
    if !is_id(run_id) {
        return Err(JournalError::InvalidRecord);
    }
    Ok(profile
        .join("ai")
        .join("runs")
        .join(format!("{run_id}.jsonl")))
}

#[derive(Clone)]
struct PendingCall {
    id: String,
    tool: CallName,
    approval: Option<(String, Option<ApprovalDecision>)>,
    dispatched: bool,
}

#[derive(Clone, Default)]
struct Timeline {
    seq: u64,
    used_ids: HashSet<String>,
    used_provider_digests: HashSet<String>,
    model_steps: usize,
    calls: usize,
    pending: Option<PendingCall>,
    terminal: Option<RunStatus>,
    uncertain_calls: Vec<String>,
}

fn is_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn provider_call_id_digest(run: &RunKey, id: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"naru-journal/provider-call-id/v1\0");
    digest.update(run.run_id.as_bytes());
    digest.update([0]);
    digest.update(id.as_bytes());
    format!("{:x}", digest.finalize())
}

impl Timeline {
    fn remember_id(&mut self, id: &str) -> Result<(), JournalError> {
        if !is_id(id) || !self.used_ids.insert(id.into()) {
            return Err(JournalError::InvalidRecord);
        }
        Ok(())
    }

    fn pending(&mut self, id: &str) -> Result<&mut PendingCall, JournalError> {
        self.pending
            .as_mut()
            .filter(|pending| pending.id == id)
            .ok_or(JournalError::InvalidRecord)
    }

    fn apply(&mut self, record: &JournalRecord) -> Result<(), JournalError> {
        use JournalError::{InvalidRecord, LimitReached};
        if self.seq >= MAX_JOURNAL_EVENTS as u64 {
            return Err(LimitReached);
        }
        if record.seq != self.seq + 1 || self.terminal.is_some() {
            return Err(InvalidRecord);
        }
        self.remember_id(&record.event_id)?;
        match &record.event {
            JournalEvent::ModelStepCompleted { step } => {
                if self.model_steps >= MAX_MODEL_STEPS {
                    return Err(LimitReached);
                }
                if usize::from(*step) != self.model_steps + 1 || !self.uncertain_calls.is_empty() {
                    return Err(InvalidRecord);
                }
                self.model_steps += 1;
            }
            JournalEvent::ToolProposed {
                call_id,
                tool,
                args_digest,
                provider_call_id_digest,
                fill_chars,
            } => {
                if self.calls >= MAX_TOOL_CALLS {
                    return Err(LimitReached);
                }
                if self.pending.is_some()
                    || !self.uncertain_calls.is_empty()
                    || !is_digest(args_digest)
                    || (*tool == CallName::Fill) != fill_chars.is_some()
                    || fill_chars.is_some_and(|n| usize::from(n) > MAX_FILL_CHARS)
                {
                    return Err(InvalidRecord);
                }
                self.remember_id(call_id)?;
                if provider_call_id_digest.as_ref().is_some_and(|digest| {
                    !is_digest(digest) || !self.used_provider_digests.insert(digest.clone())
                }) {
                    return Err(InvalidRecord);
                }
                self.pending = Some(PendingCall {
                    id: call_id.clone(),
                    tool: *tool,
                    approval: None,
                    dispatched: false,
                });
                self.calls += 1;
            }
            JournalEvent::ApprovalRequested {
                call_id,
                approval_id,
            } => {
                self.remember_id(approval_id)?;
                let pending = self.pending(call_id)?;
                if !pending.tool.requires_approval()
                    || pending.approval.is_some()
                    || pending.dispatched
                {
                    return Err(InvalidRecord);
                }
                pending.approval = Some((approval_id.clone(), None));
            }
            JournalEvent::ApprovalDecided {
                call_id,
                approval_id,
                decision,
            } => {
                let pending = self.pending(call_id)?;
                let Some((expected, recorded)) = &mut pending.approval else {
                    return Err(InvalidRecord);
                };
                if expected != approval_id
                    || recorded.is_some()
                    || pending.dispatched
                    || (decision.page_action_only()
                        && !matches!(
                            pending.tool,
                            CallName::Click | CallName::Fill | CallName::Scroll
                        ))
                {
                    return Err(InvalidRecord);
                }
                *recorded = Some(*decision);
            }
            JournalEvent::ToolDispatchStarted { call_id } => {
                let pending = self.pending(call_id)?;
                let approved = matches!(
                    pending.approval,
                    Some((_, Some(decision))) if decision.allows()
                );
                if pending.dispatched || (pending.tool.requires_approval() && !approved) {
                    return Err(InvalidRecord);
                }
                pending.dispatched = true;
            }
            JournalEvent::ToolFinished { call_id, summary } => {
                let pending = self.pending(call_id)?;
                if !summary.validate()
                    || (summary.status == ToolStatus::Ok && !pending.dispatched)
                    || (summary.status == ToolStatus::Denied && pending.dispatched)
                    || (summary.effect != Effect::None
                        && (!pending.dispatched || !pending.tool.requires_approval()))
                {
                    return Err(InvalidRecord);
                }
                self.pending = None;
                if summary.effect == Effect::Unknown {
                    self.uncertain_calls.push(call_id.clone());
                }
            }
            JournalEvent::RunFinished { status } => {
                if self.pending.is_some()
                    || (!self.uncertain_calls.is_empty()
                        && matches!(status, RunStatus::Completed | RunStatus::Refused))
                {
                    return Err(InvalidRecord);
                }
                self.terminal = Some(*status);
            }
        }
        self.seq = record.seq;
        Ok(())
    }
}

/// Move this single writer to a worker thread. A successful append acknowledges `sync_all`.
/// A failed append poisons the writer, including when only part of a line was written.
pub struct RunJournal {
    header: RunHeader,
    file: File,
    bytes: usize,
    timeline: Timeline,
    poisoned: bool,
}

impl RunJournal {
    pub fn create(profile: &Path, header: RunHeader) -> Result<Self, JournalError> {
        if !header.validate() {
            return Err(JournalError::InvalidRecord);
        }
        let path = journal_path(profile, &header.run.run_id)?;
        let line = to_line(&header)?;
        fs::create_dir_all(path.parent().ok_or(JournalError::InvalidRecord)?)?;
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        persist(&mut file, &line)?;
        Ok(Self {
            header,
            file,
            bytes: line.len(),
            timeline: Timeline::default(),
            poisoned: false,
        })
    }

    pub fn header(&self) -> &RunHeader {
        &self.header
    }

    pub fn append(&mut self, event: JournalEvent) -> Result<u64, JournalError> {
        if self.poisoned {
            return Err(JournalError::Poisoned);
        }
        let record = JournalRecord {
            seq: self.timeline.seq + 1,
            event_id: new_id(),
            event,
        };
        let mut next = self.timeline.clone();
        next.apply(&record)?;
        let line = to_line(&record)?;
        if self.bytes + line.len() > MAX_JOURNAL_BYTES {
            return Err(JournalError::LimitReached);
        }
        if let Err(error) = persist(&mut self.file, &line) {
            self.poisoned = true;
            return Err(error.into());
        }
        self.bytes += line.len();
        self.timeline = next;
        Ok(record.seq)
    }

    /// Persist validated proposal metadata, including a run-bound digest of any provider call ID.
    pub fn propose(&mut self, request: &ToolRequest) -> Result<u64, JournalError> {
        if request.run != self.header.run {
            return Err(JournalError::InvalidRecord);
        }
        request
            .validate()
            .map_err(|_| JournalError::InvalidRecord)?;
        let args_digest = request
            .call
            .args_digest()
            .map_err(|_| JournalError::InvalidRecord)?;
        let provider_call_id_digest = request
            .provider_call_id
            .as_deref()
            .map(|id| provider_call_id_digest(&request.run, id));
        let fill_chars = match &request.call {
            BrowserCall::Fill(args) => Some(args.text.chars().count() as u16),
            _ => None,
        };
        self.append(JournalEvent::ToolProposed {
            call_id: request.call_id.clone(),
            tool: request.call.kind(),
            args_digest,
            provider_call_id_digest,
            fill_chars,
        })
    }

    /// Call on the writer thread; dispatch may proceed only after this returns `Ok`.
    pub fn dispatch_started(&mut self, call_id: &str) -> Result<u64, JournalError> {
        self.append(JournalEvent::ToolDispatchStarted {
            call_id: call_id.into(),
        })
    }

    /// Store only status/effect and a fixed error code. Browser content and adapter error text stay out.
    pub fn finish_tool(
        &mut self,
        request: &ToolRequest,
        result: &ToolResult,
    ) -> Result<u64, JournalError> {
        if request.run != self.header.run {
            return Err(JournalError::InvalidRecord);
        }
        result
            .validate_for(request)
            .map_err(|_| JournalError::InvalidRecord)?;
        self.append(JournalEvent::ToolFinished {
            call_id: result.call_id.clone(),
            summary: ToolSummary::from_result(result),
        })
    }
}

fn to_line(value: &impl Serialize) -> Result<Vec<u8>, JournalError> {
    let mut line = serde_json::to_vec(value).map_err(|_| JournalError::InvalidRecord)?;
    if line.len() >= MAX_JOURNAL_LINE_BYTES {
        return Err(JournalError::LimitReached);
    }
    line.push(b'\n');
    Ok(line)
}

fn persist(file: &mut File, line: &[u8]) -> io::Result<()> {
    file.write_all(line)?;
    file.flush()?;
    file.sync_all()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpiredApproval {
    pub call_id: String,
    pub approval_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveredRun {
    pub header: RunHeader,
    pub records: Vec<JournalRecord>,
    pub status: RunStatus,
    pub expired_approval: Option<ExpiredApproval>,
    pub uncertain_calls: Vec<String>,
    pub truncated_tail: bool,
}

/// Read without changing the original. A non-newline-terminated final record was not
/// committed as a complete append. A bad complete record or header is corruption.
pub fn recover(profile: &Path, run_id: &str) -> Result<RecoveredRun, JournalError> {
    recover_from_file(File::open(journal_path(profile, run_id)?)?, run_id)
}

pub(crate) fn recover_from_file(file: File, run_id: &str) -> Result<RecoveredRun, JournalError> {
    let mut bytes = Vec::new();
    file.take((MAX_JOURNAL_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_JOURNAL_BYTES {
        return Err(JournalError::LimitReached);
    }

    let mut lines = bytes.split_inclusive(|&b| b == b'\n');
    let first = lines.next().ok_or(JournalError::Corrupt { line: 1 })?;
    let header: RunHeader = read_complete_line(first, 1)?;
    if !header.validate() || header.run.run_id != run_id {
        return Err(JournalError::Corrupt { line: 1 });
    }
    let mut records = Vec::new();
    let mut timeline = Timeline::default();
    let mut truncated_tail = false;
    for (index, bytes) in lines.enumerate() {
        let line = index + 2;
        if !bytes.ends_with(b"\n") {
            if bytes.len() >= MAX_JOURNAL_LINE_BYTES || timeline.terminal.is_some() {
                return Err(JournalError::Corrupt { line });
            }
            truncated_tail = true;
            break;
        }
        let record = read_complete_line(bytes, line)?;
        timeline
            .apply(&record)
            .map_err(|_| JournalError::Corrupt { line })?;
        records.push(record);
    }

    let mut expired_approval = None;
    if let Some(pending) = timeline.pending {
        if pending.dispatched {
            if pending.tool.requires_approval() {
                timeline.uncertain_calls.push(pending.id);
            }
        } else if let Some((approval_id, decision)) = pending.approval {
            // Undecided, or allowed and never dispatched.
            if decision.is_none_or(ApprovalDecision::allows) {
                expired_approval = Some(ExpiredApproval {
                    call_id: pending.id,
                    approval_id,
                });
            }
        }
    }
    Ok(RecoveredRun {
        header,
        records,
        status: timeline.terminal.unwrap_or(RunStatus::Interrupted),
        expired_approval,
        uncertain_calls: timeline.uncertain_calls,
        truncated_tail,
    })
}

fn read_complete_line<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
    line: usize,
) -> Result<T, JournalError> {
    if !bytes.ends_with(b"\n") || bytes.len() > MAX_JOURNAL_LINE_BYTES {
        return Err(JournalError::Corrupt { line });
    }
    serde_json::from_slice(bytes).map_err(|_| JournalError::Corrupt { line })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_contract::{new_opaque_ref, EmptyArgs, FillArgs, FillResult, RefKind};

    struct TestProfile {
        path: PathBuf,
        run_id: String,
    }

    impl TestProfile {
        fn new(run: &RunKey) -> Self {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
            fs::create_dir_all(&root).unwrap();
            let path = root.join(format!("agent-journal-test-{}", new_id()));
            fs::create_dir(&path).unwrap();
            Self {
                path,
                run_id: run.run_id.clone(),
            }
        }

        fn journal_path(&self) -> PathBuf {
            journal_path(&self.path, &self.run_id).unwrap()
        }

        fn append_raw(&self, line: &[u8]) {
            OpenOptions::new()
                .append(true)
                .open(self.journal_path())
                .unwrap()
                .write_all(line)
                .unwrap();
        }

        fn recover(&self) -> Result<RecoveredRun, JournalError> {
            recover(&self.path, &self.run_id)
        }
    }

    impl Drop for TestProfile {
        fn drop(&mut self) {
            let _ = fs::remove_file(self.journal_path());
            let _ = fs::remove_dir(self.path.join("ai").join("runs"));
            let _ = fs::remove_dir(self.path.join("ai"));
            let _ = fs::remove_dir(&self.path);
        }
    }

    fn header() -> RunHeader {
        RunHeader::new(
            RunKey::new(1),
            &AgentRequest {
                request_id: 17,
                conversation_id: new_id(),
                user_message_id: new_id(),
                assistant_message_id: new_id(),
                provider: AgentProvider::OpenAiCodex,
                model: "model-1.2".into(),
                prompt: "private-prompt".into(),
                instructions: Some("private-instructions".into()),
                history: Vec::new(),
                scope: BrowserScope {
                    tab_ids: vec![8, 11],
                },
            },
            1_234,
        )
    }

    fn fill(header: &RunHeader) -> ToolRequest {
        ToolRequest::new(
            header.run.clone(),
            Some(format!("private-provider-call-{}", new_id())),
            BrowserCall::Fill(FillArgs {
                tab_ref: new_opaque_ref(RefKind::Tab),
                snapshot_ref: new_opaque_ref(RefKind::Snapshot),
                node_ref: new_opaque_ref(RefKind::Node),
                text: "private-fill".into(),
                frame_id: None,
            }),
        )
    }

    fn allow(journal: &mut RunJournal, request: &ToolRequest) -> String {
        let approval_id = new_id();
        journal
            .append(JournalEvent::ApprovalRequested {
                call_id: request.call_id.clone(),
                approval_id: approval_id.clone(),
            })
            .unwrap();
        journal
            .append(JournalEvent::ApprovalDecided {
                call_id: request.call_id.clone(),
                approval_id: approval_id.clone(),
                decision: ApprovalDecision::AllowOnce,
            })
            .unwrap();
        approval_id
    }

    #[test]
    fn durable_metadata_only_run_and_single_writer() {
        let header = header();
        let profile = TestProfile::new(&header.run);
        let mut journal = RunJournal::create(&profile.path, header.clone()).unwrap();
        assert!(
            matches!(RunJournal::create(&profile.path, header.clone()), Err(JournalError::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists)
        );
        let call = fill(&header);
        journal
            .append(JournalEvent::ModelStepCompleted { step: 1 })
            .unwrap();
        journal.propose(&call).unwrap();
        assert!(journal.dispatch_started(&call.call_id).is_err());
        allow(&mut journal, &call);
        assert_eq!(journal.dispatch_started(&call.call_id).unwrap(), 5);
        assert!(journal.dispatch_started(&call.call_id).is_err());
        let result = ToolResult::ok(
            &call,
            Effect::Applied,
            crate::agent_contract::BrowserResult::Fill(FillResult { filled: true }),
        );
        journal.finish_tool(&call, &result).unwrap();
        assert!(journal.propose(&call).is_err());
        journal
            .append(JournalEvent::RunFinished {
                status: RunStatus::Completed,
            })
            .unwrap();
        assert!(journal
            .append(JournalEvent::RunFinished {
                status: RunStatus::Failed
            })
            .is_err());
        drop(journal);

        let restored = profile.recover().unwrap();
        assert_eq!(restored.header, header);
        assert_eq!(restored.records.len(), 7);
        assert_eq!(restored.status, RunStatus::Completed);
        let log = fs::read_to_string(profile.journal_path()).unwrap();
        assert!(!log.contains("private-"));
        assert!(!log.contains("node_ref"));
        assert!(!log.contains("filled"));
        assert!(log.contains(&format!(
            r#""args_digest":"{}""#,
            call.call.args_digest().unwrap()
        )));
        assert!(log.contains(&format!(
            r#""provider_call_id_digest":"{}""#,
            provider_call_id_digest(&call.run, call.provider_call_id.as_deref().unwrap())
        )));
        assert!(log.contains(r#""fill_chars":12"#));
    }

    #[test]
    fn duplicate_provider_call_is_rejected_before_writing_under_a_new_internal_id() {
        use crate::agent_contract::ToolError;

        let mut header = header();
        header.provider = AgentProvider::ClaudeCode;
        let profile = TestProfile::new(&header.run);
        let mut journal = RunJournal::create(&profile.path, header.clone()).unwrap();
        let first = fill(&header);
        assert_eq!(journal.propose(&first).unwrap(), 1);
        journal
            .finish_tool(
                &first,
                &ToolResult::failed(
                    &first,
                    ToolStatus::Denied,
                    Effect::None,
                    ToolError::new(ErrorCode::ScopeDenied),
                ),
            )
            .unwrap();

        let replay = ToolRequest::new(
            header.run.clone(),
            first.provider_call_id.clone(),
            BrowserCall::ListTabs(EmptyArgs {}),
        );
        let before = fs::read(profile.journal_path()).unwrap();
        assert_ne!(first.call_id, replay.call_id);
        assert!(matches!(
            journal.propose(&replay),
            Err(JournalError::InvalidRecord)
        ));
        assert_eq!(fs::read(profile.journal_path()).unwrap(), before);

        // The unchanged sequence remains usable with a distinct provider ID.
        let fresh = ToolRequest {
            provider_call_id: Some("private-distinct-call".into()),
            ..replay
        };
        assert_eq!(journal.propose(&fresh).unwrap(), 3);

        let mut other_header = header;
        other_header.run = RunKey::new(first.run.run_epoch);
        let other_profile = TestProfile::new(&other_header.run);
        let mut other_journal =
            RunJournal::create(&other_profile.path, other_header.clone()).unwrap();
        let other = ToolRequest::new(other_header.run, first.provider_call_id.clone(), first.call);
        assert_eq!(other_journal.propose(&other).unwrap(), 1);
        let id = first.provider_call_id.as_deref().unwrap();
        assert_ne!(
            provider_call_id_digest(&first.run, id),
            provider_call_id_digest(&other.run, id)
        );
    }

    #[test]
    fn recovery_accepts_old_proposals_and_rejects_invalid_or_duplicate_provider_digests() {
        use crate::agent_contract::ToolError;

        for corrupt_digest in ["A".repeat(64), "b".repeat(64)] {
            let header = header();
            let profile = TestProfile::new(&header.run);
            let mut journal = RunJournal::create(&profile.path, header.clone()).unwrap();
            let legacy = ToolRequest::new(
                header.run.clone(),
                None,
                BrowserCall::ListTabs(EmptyArgs {}),
            );
            journal.propose(&legacy).unwrap();
            journal
                .finish_tool(
                    &legacy,
                    &ToolResult::failed(
                        &legacy,
                        ToolStatus::Error,
                        Effect::None,
                        ToolError::new(ErrorCode::EngineError),
                    ),
                )
                .unwrap();
            let original = fs::read_to_string(profile.journal_path()).unwrap();
            assert!(!original.contains("provider_call_id_digest"));
            assert!(matches!(
                profile.recover().unwrap().records[0].event,
                JournalEvent::ToolProposed {
                    provider_call_id_digest: None,
                    ..
                }
            ));

            let id = new_id();
            let proposed = |call_id, digest| JournalEvent::ToolProposed {
                call_id,
                tool: CallName::ListTabs,
                args_digest: "0".repeat(64),
                provider_call_id_digest: Some(digest),
                fill_chars: None,
            };
            journal
                .append(proposed(id.clone(), "b".repeat(64)))
                .unwrap();
            journal
                .append(JournalEvent::ToolFinished {
                    call_id: id,
                    summary: ToolSummary {
                        status: ToolStatus::Error,
                        effect: Effect::None,
                        error_code: Some(ErrorCode::EngineError),
                    },
                })
                .unwrap();
            drop(journal);
            profile.append_raw(
                &to_line(&JournalRecord {
                    seq: 5,
                    event_id: new_id(),
                    event: proposed(new_id(), corrupt_digest),
                })
                .unwrap(),
            );
            let before = fs::read(profile.journal_path()).unwrap();
            assert!(matches!(
                profile.recover(),
                Err(JournalError::Corrupt { line: 6 })
            ));
            assert_eq!(fs::read(profile.journal_path()).unwrap(), before);
        }
    }

    #[test]
    fn interrupted_recovery_expires_approval_or_reports_unconfirmed_effect() {
        for dispatched in [false, true] {
            let header = header();
            let profile = TestProfile::new(&header.run);
            let mut journal = RunJournal::create(&profile.path, header.clone()).unwrap();
            let call = fill(&header);
            journal.propose(&call).unwrap();
            let approval_id = allow(&mut journal, &call);
            if dispatched {
                journal.dispatch_started(&call.call_id).unwrap();
            }
            drop(journal);
            profile.append_raw(br#"{"seq":5,"event_id":"incompl"#);
            let before = fs::read(profile.journal_path()).unwrap();
            let restored = profile.recover().unwrap();
            assert_eq!(restored.status, RunStatus::Interrupted);
            assert!(restored.truncated_tail);
            assert_eq!(restored.records.len(), if dispatched { 4 } else { 3 });
            if dispatched {
                assert_eq!(restored.uncertain_calls, [call.call_id]);
                assert_eq!(restored.expired_approval, None);
            } else {
                assert!(restored.uncertain_calls.is_empty());
                assert_eq!(
                    restored.expired_approval,
                    Some(ExpiredApproval {
                        call_id: call.call_id,
                        approval_id
                    })
                );
            }
            assert_eq!(fs::read(profile.journal_path()).unwrap(), before);
        }
    }

    #[test]
    fn bad_middle_and_duplicate_id_are_corruption_and_preserved() {
        for duplicate in [false, true] {
            let header = header();
            let profile = TestProfile::new(&header.run);
            let mut journal = RunJournal::create(&profile.path, header).unwrap();
            journal
                .append(JournalEvent::ModelStepCompleted { step: 1 })
                .unwrap();
            drop(journal);
            if duplicate {
                let mut record = profile.recover().unwrap().records.remove(0);
                record.seq = 2;
                record.event = JournalEvent::ModelStepCompleted { step: 2 };
                profile.append_raw(&to_line(&record).unwrap());
            } else {
                profile.append_raw(b"not-json\n");
            }
            profile.append_raw(
                &to_line(&JournalRecord {
                    seq: 3,
                    event_id: new_id(),
                    event: JournalEvent::RunFinished {
                        status: RunStatus::Failed,
                    },
                })
                .unwrap(),
            );
            let before = fs::read(profile.journal_path()).unwrap();
            assert!(matches!(
                profile.recover(),
                Err(JournalError::Corrupt { line: 3 })
            ));
            assert_eq!(fs::read(profile.journal_path()).unwrap(), before);
        }
    }

    #[test]
    fn failed_pre_dispatch_write_produces_no_ack_and_poisoned_writer() {
        let header = header();
        let profile = TestProfile::new(&header.run);
        let mut journal = RunJournal::create(&profile.path, header.clone()).unwrap();
        let call = fill(&header);
        journal.propose(&call).unwrap();
        allow(&mut journal, &call);
        journal.file = File::open(profile.journal_path()).unwrap();
        assert!(matches!(
            journal.dispatch_started(&call.call_id),
            Err(JournalError::Io(_))
        ));
        assert!(matches!(
            journal.dispatch_started(&call.call_id),
            Err(JournalError::Poisoned)
        ));
        let restored = profile.recover().unwrap();
        assert_eq!(restored.records.len(), 3);
        assert!(restored.uncertain_calls.is_empty());
        assert!(restored.expired_approval.is_some());
    }

    #[test]
    fn call_step_and_file_bounds_keep_space_for_a_terminal_event() {
        let header = header();
        let profile = TestProfile::new(&header.run);
        let mut journal = RunJournal::create(&profile.path, header.clone()).unwrap();
        for step in 1..=MAX_MODEL_STEPS as u16 {
            journal
                .append(JournalEvent::ModelStepCompleted { step })
                .unwrap();
        }
        assert!(matches!(
            journal.append(JournalEvent::ModelStepCompleted {
                step: (MAX_MODEL_STEPS + 1) as u16
            }),
            Err(JournalError::LimitReached)
        ));
        for _ in 0..MAX_TOOL_CALLS {
            let call = fill(&header);
            journal.propose(&call).unwrap();
            allow(&mut journal, &call);
            journal.dispatch_started(&call.call_id).unwrap();
            let result = ToolResult::ok(
                &call,
                Effect::Applied,
                crate::agent_contract::BrowserResult::Fill(FillResult { filled: true }),
            );
            journal.finish_tool(&call, &result).unwrap();
        }
        let read = ToolRequest::new(header.run, None, BrowserCall::ListTabs(EmptyArgs {}));
        assert!(matches!(
            journal.propose(&read),
            Err(JournalError::LimitReached)
        ));
        assert_eq!(
            journal
                .append(JournalEvent::RunFinished {
                    status: RunStatus::LimitReached
                })
                .unwrap(),
            MAX_JOURNAL_EVENTS as u64
        );
        drop(journal);
        assert_eq!(profile.recover().unwrap().status, RunStatus::LimitReached);
        profile.append_raw(&vec![b'x'; MAX_JOURNAL_BYTES]);
        assert!(matches!(profile.recover(), Err(JournalError::LimitReached)));
    }

    #[test]
    fn site_permission_decisions_allow_or_deny_like_the_users_own() {
        use crate::agent_contract::{BrowserResult, OpenArgs, ToolError};
        // The wire names of docs/CEF_C5_SITE_PERMISSIONS.md; the version stays 1.
        for (decision, name) in [
            (ApprovalDecision::AllowOnce, "allow_once"),
            (ApprovalDecision::AllowRun, "allow_run"),
            (ApprovalDecision::AllowSite, "allow_site"),
            (ApprovalDecision::AllowRule, "allow_rule"),
            (ApprovalDecision::Deny, "deny"),
            (ApprovalDecision::DenyRule, "deny_rule"),
            (ApprovalDecision::Expired, "expired"),
        ] {
            assert_eq!(serde_json::to_value(decision).unwrap(), name);
            assert_eq!(
                serde_json::from_value::<ApprovalDecision>(name.into()).unwrap(),
                decision
            );
        }
        assert!(serde_json::from_value::<ApprovalDecision>("allow_always".into()).is_err());
        assert_eq!(VERSION, 1);

        let decide = |journal: &mut RunJournal, call: &ToolRequest, decision| {
            let approval_id = new_id();
            journal
                .append(JournalEvent::ApprovalRequested {
                    call_id: call.call_id.clone(),
                    approval_id: approval_id.clone(),
                })
                .unwrap();
            journal.append(JournalEvent::ApprovalDecided {
                call_id: call.call_id.clone(),
                approval_id,
                decision,
            })
        };
        let filled = |call: &ToolRequest| {
            ToolResult::ok(
                call,
                Effect::Applied,
                BrowserResult::Fill(FillResult { filled: true }),
            )
        };
        let denied = |call: &ToolRequest, code| {
            ToolResult::failed(call, ToolStatus::Denied, Effect::None, ToolError::new(code))
        };

        let header = header();
        let profile = TestProfile::new(&header.run);
        let mut journal = RunJournal::create(&profile.path, header.clone()).unwrap();
        // Every allowing decision lets the call be dispatched and applied.
        for decision in [
            ApprovalDecision::AllowRun,
            ApprovalDecision::AllowSite,
            ApprovalDecision::AllowRule,
        ] {
            let call = fill(&header);
            journal.propose(&call).unwrap();
            decide(&mut journal, &call, decision).unwrap();
            // Not dispatched yet: the permit may still run out.
            journal
                .finish_tool(&call, &denied(&call, ErrorCode::ApprovalExpired))
                .unwrap();
            let call = fill(&header);
            journal.propose(&call).unwrap();
            decide(&mut journal, &call, decision).unwrap();
            journal.dispatch_started(&call.call_id).unwrap();
            assert!(journal
                .finish_tool(&call, &denied(&call, ErrorCode::UserDenied))
                .is_err());
            journal.finish_tool(&call, &filled(&call)).unwrap();
        }
        // A rule denial is a denial: no dispatch, no effect.
        let call = fill(&header);
        journal.propose(&call).unwrap();
        decide(&mut journal, &call, ApprovalDecision::DenyRule).unwrap();
        assert!(journal.dispatch_started(&call.call_id).is_err());
        assert!(journal.finish_tool(&call, &filled(&call)).is_err());
        journal
            .finish_tool(&call, &denied(&call, ErrorCode::UserDenied))
            .unwrap();

        // The site decisions exist only for the page actions.
        let open = ToolRequest::new(
            header.run.clone(),
            None,
            BrowserCall::OpenTab(OpenArgs {
                url: "https://example.test/".into(),
            }),
        );
        journal.propose(&open).unwrap();
        let approval_id = new_id();
        journal
            .append(JournalEvent::ApprovalRequested {
                call_id: open.call_id.clone(),
                approval_id: approval_id.clone(),
            })
            .unwrap();
        for decision in [
            ApprovalDecision::AllowRun,
            ApprovalDecision::AllowSite,
            ApprovalDecision::AllowRule,
            ApprovalDecision::DenyRule,
        ] {
            assert!(matches!(
                journal.append(JournalEvent::ApprovalDecided {
                    call_id: open.call_id.clone(),
                    approval_id: approval_id.clone(),
                    decision,
                }),
                Err(JournalError::InvalidRecord)
            ));
        }
        journal
            .append(JournalEvent::ApprovalDecided {
                call_id: open.call_id.clone(),
                approval_id,
                decision: ApprovalDecision::Deny,
            })
            .unwrap();
        journal
            .finish_tool(&open, &denied(&open, ErrorCode::UserDenied))
            .unwrap();

        // Interrupted after an allowing rule decision: the approval is
        // reported as expired on recovery, like an allow_once.
        let call = fill(&header);
        journal.propose(&call).unwrap();
        decide(&mut journal, &call, ApprovalDecision::AllowRule).unwrap();
        drop(journal);
        let recovered = profile.recover().unwrap();
        assert_eq!(recovered.status, RunStatus::Interrupted);
        assert_eq!(
            recovered.expired_approval.map(|expired| expired.call_id),
            Some(call.call_id)
        );
        assert!(recovered.uncertain_calls.is_empty());
        let log = fs::read_to_string(profile.journal_path()).unwrap();
        for name in ["allow_run", "allow_site", "allow_rule", "deny_rule"] {
            assert!(log.contains(&format!(r#""decision":"{name}""#)), "{name}");
        }
    }
}
