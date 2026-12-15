//! Developer CLI (`naru-cli exec`) session execution, streaming poll, and cancel handlers.

use super::*;
use crate::agent_rt::runtime::LivePart;
use crate::profile_control::{ExecPollReply, ExecStartReply, PipeCommand, PipeReply};
use serde_json::{json, Value};

const MAX_DEV_EXEC_TRACKERS: usize = 64;
const MAX_DEV_EXEC_EVENTS: usize = 4_096;

pub(super) struct DevExecTracker {
    session_id: String,
    baseline_row_id: Option<u64>,
    live_timestamp: Option<i64>,
    streamed_text: String,
    announced_tools: HashSet<String>,
    announced_suspension: Option<String>,
    next_seq: u64,
    events: Vec<(u64, Value)>,
    done: bool,
    updated_at: Instant,
}

impl DevExecTracker {
    fn new(session_id: String, baseline_row_id: Option<u64>) -> Self {
        Self {
            session_id,
            baseline_row_id,
            live_timestamp: None,
            streamed_text: String::new(),
            announced_tools: HashSet::new(),
            announced_suspension: None,
            next_seq: 1,
            events: Vec::new(),
            done: false,
            updated_at: Instant::now(),
        }
    }

    fn push_event(&mut self, mut payload: Value) {
        if self.events.len() >= MAX_DEV_EXEC_EVENTS {
            let drop_count = self.events.len() / 4;
            self.events.drain(..drop_count);
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("seq".into(), Value::from(seq));
        }
        self.events.push((seq, payload));
        self.updated_at = Instant::now();
    }
}

fn parse_exec_permission_mode(mode: &str) -> Result<PermissionMode, String> {
    match mode {
        "read-only" => Ok(PermissionMode::ReadOnly),
        "guard" => Ok(PermissionMode::Guard),
        _ => Err("지원하지 않는 exec 권한 모드입니다. read-only 또는 guard를 지정하세요.".into()),
    }
}

fn parse_exec_provider(key: &str) -> Result<Provider, String> {
    Provider::from_key(key).ok_or_else(|| {
        "지원하지 않는 공급자입니다. openai-codex, claude-code, openai-api, anthropic-api, gemini-api 또는 local-openai를 지정하세요."
            .to_string()
    })
}

fn extract_assistant_text_and_usage(row: &Value) -> Option<(String, Option<Value>)> {
    if row.get("role").and_then(Value::as_str) != Some("assistant") {
        return None;
    }
    let mut parts = Vec::new();
    if let Some(content) = row.get("content").and_then(Value::as_array) {
        for item in content {
            let is_text = item.get("type").and_then(Value::as_str) == Some("text");
            if is_text {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        parts.push(text);
                    }
                }
            }
        }
    }
    let answer = parts.join("\n");
    let usage = row.get("usage").filter(|u| !u.is_null()).cloned();
    Some((answer, usage))
}

impl Core {
    pub(super) fn prepare_dev_exec(
        &mut self,
        session_id: Option<&str>,
        provider_override: Option<&str>,
        preparation: SessionMessagePreparation,
    ) {
        self.prepare_message_provider(preparation, |core| {
            if let Some(sid) = session_id {
                let (chat, _, _) = core.session_message_target(sid)?;
                let existing = provider_from_key(&chat.provider);
                if let Some(explicit) = provider_override {
                    let parsed = parse_exec_provider(explicit)?;
                    if parsed != existing {
                        return Err("재개할 세션의 공급자와 지정한 --provider가 일치하지 않습니다.".into());
                    }
                }
                Ok(existing)
            } else if let Some(explicit) = provider_override {
                parse_exec_provider(explicit)
            } else {
                Ok(core.exec_default_provider())
            }
        });
    }

    pub(super) fn handle_dev_exec(
        &mut self,
        command: PipeCommand,
        request_id: &str,
    ) -> Result<PipeReply, String> {
        if self.closing {
            return Err(SHUTTING_DOWN.into());
        }
        match command {
            PipeCommand::ExecStart {
                source,
                session_id,
                project_id,
                provider,
                model,
                prompt,
                permission_mode,
            } => self.dev_exec_start(
                source,
                session_id,
                project_id,
                (provider, model),
                prompt,
                permission_mode,
            ),
            PipeCommand::ExecPoll { run_id, after_seq } => self.dev_exec_poll(&run_id, after_seq),
            PipeCommand::ExecCancel { run_id } => {
                self.dev_exec_cancel(request_id, run_id.as_deref())
            }
            PipeCommand::ReplEval { .. } | PipeCommand::ReplReset { .. } => {
                Err("REPL 요청은 브라우저 격리 실행기에서 직접 처리되어야 합니다.".into())
            }
        }
    }

    fn exec_default_provider(&self) -> Provider {
        self.preferred_model()
            .map_or(self.state.provider, |choice| choice.provider)
    }

    fn resolve_exec_model(&self, provider: Provider, requested: Option<&str>) -> Result<String, String> {
        if let Some(model) = requested.map(str::trim).filter(|m| !m.is_empty()) {
            return Ok(model.to_owned());
        }
        if let Some(choice) = self
            .preferred_model()
            .filter(|choice| choice.provider == provider)
        {
            if !self.model_available(&choice) {
                return Err("기본 모델을 사용할 수 없습니다.".into());
            }
            return Ok(choice.model);
        }
        if provider == self.state.provider && !self.state.model.trim().is_empty() {
            return Ok(self.state.model.clone());
        }
        if let Some(first) = self.model_cache[provider_index(provider)].first() {
            if !first.id.trim().is_empty() {
                return Ok(first.id.clone());
            }
        }
        Err("사용 가능한 모델을 찾을 수 없습니다. --model을 지정하거나 공급자 연결 상태를 확인하세요.".into())
    }

    fn prune_dev_execs(&mut self) {
        while self.dev_execs.len() >= MAX_DEV_EXEC_TRACKERS {
            let oldest_done = self
                .dev_execs
                .iter()
                .filter(|(_, tracker)| tracker.done)
                .min_by_key(|(_, tracker)| tracker.updated_at)
                .map(|(k, _)| k.clone());
            let victim = oldest_done.or_else(|| {
                self.dev_execs
                    .iter()
                    .min_by_key(|(_, tracker)| tracker.updated_at)
                    .map(|(k, _)| k.clone())
            });
            let Some(key) = victim else {
                break;
            };
            self.dev_execs.remove(&key);
        }
    }

    fn dev_exec_start(
        &mut self,
        source: ai_workspace::ExecSource,
        session_id: Option<String>,
        project_id: Option<String>,
        (provider_override, model_override): (Option<String>, Option<String>),
        prompt: String,
        permission_mode: String,
    ) -> Result<PipeReply, String> {
        self.idle_ai()?;
        self.require_workspace()?;
        self.ai()?;
        if self.rt.is_none() {
            return Err(RT_UNAVAILABLE.into());
        }

        let prompt = prompt.trim().to_owned();
        if prompt.is_empty() {
            return Err("프롬프트를 입력해 주세요.".into());
        }
        if prompt.chars().count() > agent_rt::runtime::MAX_MESSAGE_CHARS {
            return Err(RT_MESSAGE_TOO_LONG.into());
        }
        let perm_mode = parse_exec_permission_mode(&permission_mode)?;

        let (conversation_id, resumed) = if let Some(sid) = session_id {
            let (conversation, runtime, _record) = self.session_message_target(&sid)?;
            let existing_provider = provider_from_key(&conversation.provider);
            if let Some(explicit) = provider_override.as_deref() {
                if parse_exec_provider(explicit)? != existing_provider {
                    return Err("재개할 세션의 공급자와 지정한 --provider가 일치하지 않습니다.".into());
                }
            }
            self.session_message_account_status(existing_provider)?;
            runtime
                .open_session(&sid, conversation.session_dir.as_deref())
                .map_err(rt_error)?;
            let existing_summary = runtime.summary(&sid).map_err(rt_error)?;
            if !existing_summary.status.is_terminal() {
                return Err("해당 세션에서 이미 다른 실행이 진행 중입니다. 완료 또는 중지 후 다시 시도하세요.".into());
            }
            let target_model = model_override
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .unwrap_or(conversation.model.as_str())
                .to_owned();
            if target_model != conversation.model {
                if let Some(chat) = self
                    .workspace
                    .conversations
                    .iter_mut()
                    .find(|c| c.id == sid)
                {
                    chat.model = target_model;
                    self.workspace_dirty = true;
                }
            }
            (sid, true)
        } else {
            let provider = parse_exec_provider(
                provider_override.as_deref().ok_or("실행 공급자 확인이 필요합니다.")?,
            )?;
            self.session_message_account_status(provider)?;
            let model = self.resolve_exec_model(provider, model_override.as_deref())?;
            if let Some(pid) = project_id.as_deref() {
                if !self.workspace.projects.iter().any(|p| p.id == pid) {
                    return Err("지정한 프로젝트를 찾을 수 없습니다.".into());
                }
            }
            let profile = self
                .data_dir
                .parent()
                .ok_or("프로필 경로를 확인할 수 없습니다.")?;
            let visible = crate::settings_controls::read(profile)?.save_sessions;
            let mut workspace = self.workspace.clone();
            let id = self.rt_create(
                &mut workspace,
                project_id.as_deref(),
                provider,
                &model,
                RtStart {
                    permission_mode: Some(perm_mode),
                    ..RtStart::default()
                },
            )?;
            let created = workspace
                .active_mut()
                .expect("rt_create selected the new session");
            created.exec_session = Some(ai_workspace::ExecSession { source, visible });
            let _ = workspace.set_read_at(&id, unix_millis());
            if !visible {
                workspace.active_id.clone_from(&self.workspace.active_id);
            }
            if let Err(error) = self.commit_workspace(workspace) {
                if let Some(rt) = &self.rt {
                    let _ = rt.runtime.delete_session(&id, None);
                }
                return Err(error);
            }
            (id, false)
        };

        let (conversation, runtime, record) = self.session_message_target(&conversation_id)?;
        runtime
            .open_session(&conversation_id, conversation.session_dir.as_deref())
            .map_err(rt_error)?;
        let context = rt_settings(
            &self.workspace,
            conversation,
            &self.memory,
            &self.project_files,
            self.rt_model_info(&conversation.model),
        );
        if record.model.provider != conversation.provider || record.model.id != conversation.model {
            runtime
                .configure(
                    &conversation_id,
                    ModelRef {
                        provider: conversation.provider.clone(),
                        id: conversation.model.clone(),
                    },
                    context.clone(),
                )
                .map_err(rt_error)?;
        }
        runtime
            .set_permission_mode(&conversation_id, perm_mode)
            .map_err(rt_error)?;
        let used_provider = provider_from_key(&conversation.provider);
        let used_model = conversation.model.clone();
        let pre_summary = runtime.summary(&conversation_id).map_err(rt_error)?;
        let baseline_row_id = pre_summary.last_row_id;
        let first = conversation.title == DEFAULT_CONVERSATION_TITLE && baseline_row_id.is_none();

        let accepted = runtime
            .submit_user_text(&conversation_id, prompt.clone(), context)
            .map_err(rt_error)?;
        if matches!(accepted, agent_rt::Accepted::Queued) {
            return Err("해당 세션에서 이미 다른 실행이 진행 중입니다.".into());
        }

        let post_summary = runtime.summary(&conversation_id).map_err(rt_error)?;
        let run_id = post_summary
            .run_id
            .clone()
            .unwrap_or_else(|| format!("exec_{}", uuid::Uuid::new_v4().simple()));
        let turn_id = post_summary
            .open_turn_id
            .clone()
            .unwrap_or_else(|| format!("turn_{}", uuid::Uuid::new_v4().simple()));

        if first {
            let title: String = prompt
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(60)
                .collect();
            let _ = self.workspace.rename_conversation(&conversation_id, &title);
        }
        if let Some(chat) = self
            .workspace
            .conversations
            .iter_mut()
            .find(|c| c.id == conversation_id)
        {
            touch_conversation(chat);
        }
        self.workspace_dirty = true;
        let _ = self.flush_workspace();
        self.refresh_workspace_view();

        self.remember_used_model(used_provider, &used_model);
        self.restore_empty_composer_model();
        self.prune_dev_execs();
        self.dev_execs.insert(
            run_id.clone(),
            DevExecTracker::new(conversation_id.clone(), baseline_row_id),
        );

        Ok(PipeReply::ExecStarted(ExecStartReply {
            session_id: conversation_id,
            run_id,
            turn_id,
            resumed,
        }))
    }

    fn dev_exec_poll(&mut self, run_id: &str, after_seq: u64) -> Result<PipeReply, String> {
        let Some(session_id) = self.dev_execs.get(run_id).map(|t| t.session_id.clone()) else {
            return Err("해당 exec 실행을 찾을 수 없습니다.".into());
        };
        let already_done = self.dev_execs.get(run_id).is_some_and(|t| t.done);
        if !already_done {
            let folder = self
                .workspace
                .conversations
                .iter()
                .find(|c| c.id == session_id)
                .and_then(|c| c.session_dir.clone());
            let runtime = &self.rt.as_ref().ok_or(RT_UNAVAILABLE)?.runtime;
            let _ = runtime.open_session(&session_id, folder.as_deref());
            let summary = runtime.summary(&session_id).map_err(rt_error)?;

            let baseline_row_id = self
                .dev_execs
                .get(run_id)
                .and_then(|t| t.baseline_row_id);
            let mut final_row_answer: Option<(String, Option<Value>)> = None;
            let is_finished = summary.status.is_terminal()
                || (summary.run_id.is_some()
                    && summary.run_id.as_deref() != Some(run_id)
                    && summary.live.is_none());
            if is_finished {
                if let Ok(page) = runtime.rows(&session_id, baseline_row_id, 128) {
                    for row in page.rows.iter().rev() {
                        if let Some(found) = extract_assistant_text_and_usage(row) {
                            final_row_answer = Some(found);
                            break;
                        }
                    }
                }
                if final_row_answer.is_none() {
                    if let Ok(Some(ans)) = runtime.last_answer(&session_id, folder.as_deref()) {
                        final_row_answer = Some((ans, None));
                    }
                }
            }

            if let Some(tracker) = self.dev_execs.get_mut(run_id) {
                if let Some(live) = &summary.live {
                    if tracker.live_timestamp != Some(live.timestamp) {
                        tracker.live_timestamp = Some(live.timestamp);
                        tracker.streamed_text.clear();
                    }
                    let mut combined = String::new();
                    for part in &live.parts {
                        match part {
                            LivePart::Text { text, .. } => combined.push_str(text),
                            LivePart::ToolCall { id, name, .. } => {
                                if tracker.announced_tools.insert(id.clone()) {
                                    tracker.push_event(json!({
                                        "event": "tool_status",
                                        "call_id": id,
                                        "tool": name,
                                        "status": "running",
                                    }));
                                }
                            }
                            LivePart::Thinking { .. } => {}
                        }
                    }
                    if combined.len() > tracker.streamed_text.len()
                        && combined.starts_with(&tracker.streamed_text)
                    {
                        let delta = combined[tracker.streamed_text.len()..].to_owned();
                        tracker.streamed_text = combined;
                        if !delta.is_empty() {
                            tracker.push_event(json!({
                                "event": "delta",
                                "text": delta,
                            }));
                        }
                    } else if combined != tracker.streamed_text && !combined.is_empty() {
                        tracker.streamed_text = combined.clone();
                        tracker.push_event(json!({
                            "event": "delta",
                            "text": combined,
                        }));
                    }
                }

                if summary.status == SessionStatus::Suspended {
                    if let Some(susp) = &summary.suspension {
                        let call_id = susp
                            .get("id")
                            .and_then(Value::as_str)
                            .or_else(|| susp.get("call_id").and_then(Value::as_str))
                            .unwrap_or("approval")
                            .to_owned();
                        if tracker.announced_suspension.as_deref() != Some(call_id.as_str()) {
                            let summary_text = susp
                                .get("summary")
                                .and_then(Value::as_str)
                                .or_else(|| susp.get("tool").and_then(Value::as_str))
                                .unwrap_or("브라우저에서 도구 실행 승인을 기다리고 있습니다.")
                                .to_owned();
                            tracker.announced_suspension = Some(call_id.clone());
                            tracker.push_event(json!({
                                "event": "approval_waiting",
                                "call_id": call_id,
                                "summary": summary_text,
                            }));
                        }
                    }
                }

                if is_finished {
                    tracker.done = true;
                    match summary.status {
                        SessionStatus::Errored => {
                            let msg = summary
                                .error
                                .clone()
                                .filter(|e| !e.trim().is_empty())
                                .unwrap_or_else(|| "에이전트 실행 중 오류가 발생했습니다.".into());
                            tracker.push_event(json!({
                                "event": "failed",
                                "code": "runtime_error",
                                "message": msg,
                            }));
                        }
                        SessionStatus::Interrupted => {
                            tracker.push_event(json!({
                                "event": "failed",
                                "code": "cancelled",
                                "message": "실행이 중단되었습니다.",
                            }));
                        }
                        _ => {
                            let (answer, usage) = final_row_answer
                                .unwrap_or_else(|| (tracker.streamed_text.clone(), None));
                            let mut payload = json!({
                                "event": "completed",
                                "session_id": session_id,
                                "answer": answer,
                            });
                            if let Some(u) = usage {
                                if let Some(obj) = payload.as_object_mut() {
                                    obj.insert("usage".into(), u);
                                }
                            }
                            tracker.push_event(payload);
                        }
                    }
                }
            }
        }

        let Some(tracker) = self.dev_execs.get(run_id) else {
            return Err("해당 exec 실행을 찾을 수 없습니다.".into());
        };
        let events = tracker
            .events
            .iter()
            .filter(|(seq, _)| *seq > after_seq)
            .map(|(_, value)| value.clone())
            .collect();
        Ok(PipeReply::ExecPolled(ExecPollReply {
            events,
            done: tracker.done,
        }))
    }

    fn dev_exec_cancel(&mut self, request_id: &str, run_id: Option<&str>) -> Result<PipeReply, String> {
        let session_id = run_id
            .and_then(|rid| self.dev_execs.get(rid).map(|t| t.session_id.clone()))
            .unwrap_or_else(|| request_id.to_owned());
        if let Err(err) = self.rt_stop_session(&session_id, agent_rt::Command::Interrupt) {
            // If the session is already finished or missing, treat cancel as idempotent.
            if !self.dev_execs.values().any(|t| t.session_id == session_id && t.done) {
                return Err(err);
            }
        }
        Ok(PipeReply::ExecCancelled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::provider::fixture::Scenario;
    use crate::agent_rt::test_support::FakeClock;
    use crate::profile_control::{PipeCommand, PipeReply};

    fn start_test_shell(scenario: Scenario) -> (PathBuf, ShellHandle) {
        let dir = std::env::temp_dir().join(format!("naru-dev-exec-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let handle = open_test_shell(&dir, scenario);
        (dir, handle)
    }

    fn open_test_shell(dir: &Path, scenario: Scenario) -> ShellHandle {
        let clock = Arc::new(FakeClock::new());
        let handle = ShellCore::start_with_rt(
            dir,
            RtSetup {
                enabled: true,
                fixture: RtFixture::Play(scenario),
                retry_base_ms: Some(1),
                fixture_clock: Some(clock),
                ..RtSetup::default()
            },
        )
        .unwrap();
        connect_providers(&handle);
        handle
    }

    fn connect_providers(handle: &ShellHandle) {
        // Trigger initial status check so fixture-echo provider is connected.
        let _ = handle.command(br#"{"type":"ai_status"}"#);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut since = 0;
        loop {
            let snap = handle.wait_state(since, Duration::from_secs(1)).unwrap();
            let v: Value = serde_json::from_str(&snap.json).unwrap();
            if v["ai"]["model"] == "fixture-echo"
                && v["ai"]["providers"]
                    .as_array()
                    .is_some_and(|list| list.iter().all(|p| p["connected"] == true))
            {
                break;
            }
            assert!(Instant::now() < deadline, "fixture provider never connected: {v}");
            since = snap.revision;
        }
    }

    fn poll_until_done(handle: &ShellHandle, session_id: &str, run_id: &str) -> Vec<Value> {
        let mut after_seq = 0u64;
        let mut collected = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let reply = handle
                .dev_control(
                    PipeCommand::ExecPoll {
                        run_id: run_id.to_owned(),
                        after_seq,
                    },
                    session_id,
                )
                .unwrap();
            let PipeReply::ExecPolled(polled) = reply else {
                panic!("expected ExecPolled, got {reply:?}");
            };
            for ev in polled.events {
                let seq = ev["seq"].as_u64().expect("event must carry monotonic seq");
                assert!(seq > after_seq, "duplicate or non-monotonic seq {seq} <= {after_seq}");
                after_seq = seq;
                collected.push(ev);
            }
            if polled.done {
                return collected;
            }
            assert!(Instant::now() < deadline, "dev exec did not finish in time");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn run_fixture_exec(
        handle: &ShellHandle,
        source: ai_workspace::ExecSource,
        id: Option<&str>,
    ) -> String {
        let reply = handle
            .dev_control(
                PipeCommand::ExecStart {
                    source,
                    session_id: id.map(str::to_owned),
                    project_id: None,
                    provider: None,
                    model: None,
                    prompt: "visibility test".into(),
                    permission_mode: "read-only".into(),
                },
                id.unwrap_or("new"),
            )
            .unwrap();
        let PipeReply::ExecStarted(run) = reply else {
            panic!("expected exec start")
        };
        assert_eq!(run.resumed, id.is_some());
        assert!(poll_until_done(handle, &run.session_id, &run.run_id)
            .iter()
            .any(|event| event["event"] == "completed"));
        run.session_id
    }

    #[test]
    fn exec_visibility_and_active_chat_survive_restart_and_explicit_resume() {
        use ai_workspace::ExecSource::{Cli, Mcp};
        let (dir, handle) = start_test_shell(Scenario::Echo);
        handle
            .command(br#"{"type":"ai_new_conversation"}"#)
            .unwrap();
        let data = dir.join(DATA_DIR_NAME);
        let mut active = ai_workspace::load(&data).unwrap().active_id;
        assert!(active.is_some());
        let mut records = Vec::new();
        for (source, visible) in [(Cli, false), (Mcp, true), (Mcp, false), (Cli, true)] {
            crate::settings_controls::update(&dir, |s| s.save_sessions = visible).unwrap();
            let id = run_fixture_exec(&handle, source, None);
            if visible {
                active = Some(id.clone());
            }
            let saved = ai_workspace::load(&data).unwrap();
            assert_eq!(saved.active_id, active);
            let chat = saved.conversation(&id).unwrap();
            assert_eq!(
                chat.exec_session,
                Some(ai_workspace::ExecSession { source, visible })
            );
            assert!(chat.is_ordinary());
            assert_eq!(
                conversation_summaries(&saved, "visibility", &HashSet::new(), &HashSet::new())
                    .iter()
                    .any(|summary| summary.id == id),
                visible
            );
            records.push((id, source, visible));
        }
        handle.shutdown();
        drop(handle);
        let reopened = open_test_shell(&dir, Scenario::Echo);
        for (id, source, visible) in records {
            crate::settings_controls::update(&dir, |s| s.save_sessions = !visible).unwrap();
            assert_eq!(run_fixture_exec(&reopened, source, Some(&id)), id);
            let saved = ai_workspace::load(&data).unwrap();
            assert_eq!(saved.active_id, active);
            assert_eq!(saved.conversation(&id).unwrap().is_listed(), visible);
        }
        reopened.shutdown();
        drop(reopened);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn model_command(handle: &ShellHandle, command: Value) -> Value {
        let (tx, rx) = std::sync::mpsc::channel();
        handle.command_with_outcome(&serde_json::to_vec(&command).unwrap(), move |res| {
            tx.send(res).unwrap();
        });
        serde_json::from_str(&rx.recv().unwrap().unwrap().to_json()).unwrap()
    }

    fn model_probe(session: Option<&str>, provider: Option<&str>, model: Option<&str>) -> PipeCommand {
        PipeCommand::ExecStart {
            source: ai_workspace::ExecSource::Cli,
            session_id: session.map(str::to_owned),
            project_id: None,
            provider: provider.map(str::to_owned),
            model: model.map(str::to_owned),
            // This fixture prompt returns the model and session ID received by the provider.
            prompt: "fork-child report model".into(),
            permission_mode: "read-only".into(),
        }
    }

    fn start_after_default_switch(status_known: bool, disconnect: bool) {
        use crate::agent_rt::{session, test_support::TestDir};
        let dir = TestDir::new();
        let handle = ShellCore::start_with_rt(
            dir.path(),
            RtSetup {
                enabled: true,
                fixture: RtFixture::Play(Scenario::Subagent),
                ..RtSetup::default()
            },
        )
        .unwrap();
        if status_known {
            connect_providers(&handle);
        }
        let a = Provider::OpenAiCodex;
        let before = model_command(&handle, json!({"type":"ai_default_model_get"}));
        assert_eq!(
            before["effective_provider"].as_str(),
            status_known.then_some(provider_key(a))
        );
        let (sender, messages) = mpsc::channel();
        let wait = Duration::from_secs(10);
        let result = std::thread::scope(|scope| {
            let probe = model_probe(None, None, None);
            let caller = scope.spawn(move || ShellHandle::dispatch_dev_exec(&sender, probe, "probe"));
            let prepare = messages.recv_timeout(wait).unwrap();
            assert!(matches!(
                prepare,
                Message::PrepareDevExec { provider: None, .. }
            ));
            handle.sender.send(prepare).unwrap();
            // The real dispatch sends this second message only after the status check succeeded.
            let start = messages.recv_timeout(wait).unwrap();
            assert!(matches!(&start, Message::DevExec {
                command: PipeCommand::ExecStart { provider: Some(key), .. }, ..
            } if key == provider_key(a)));
            if !status_known {
                connect_providers(&handle);
            }
            let switched = model_command(
                &handle,
                json!({
                    "type":"ai_default_model_set","mode":"fixed","provider":"openai-api","model":"fixture-echo"
                }),
            );
            assert_eq!(switched["effective_provider"], "openai-api");
            if disconnect {
                handle
                    .sender
                    .send(Message::Ai(AiEvent::Status {
                        provider: a,
                        available: true,
                        connected: false,
                        account: None,
                        detail: String::new(),
                    }))
                    .unwrap();
            }
            handle.sender.send(start).unwrap();
            caller.join().unwrap()
        });
        let workspace = ai_workspace::load(&handle.data_dir).unwrap();
        let account = handle.data_dir.join("ai");
        if disconnect {
            assert_eq!(result, Err(ROUTINE_NOT_CONNECTED.into()));
            assert!(workspace.conversations.is_empty());
            // Every submitted prompt requires a session folder and its transcript.
            match std::fs::read_dir(session::sessions_root(&account)) {
                Ok(mut entries) => assert!(entries.next().is_none()),
                Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::NotFound),
            }
        } else {
            let PipeReply::ExecStarted(run) = result.unwrap() else {
                panic!("expected ExecStarted")
            };
            let events = poll_until_done(&handle, &run.session_id, &run.run_id);
            let completed = events.iter().find(|ev| ev["event"] == "completed").unwrap();
            let answer = completed["answer"].as_str().unwrap();
            assert!(
                answer
                    .lines()
                    .any(|line| line == "model: openai-codex/fixture-echo"),
                "{answer}"
            );
            assert!(answer
                .lines()
                .any(|line| line == format!("session: {}", run.session_id)));
            let chat = workspace.conversation(&run.session_id).unwrap();
            assert_eq!(chat.provider, provider_key(a));
            let folder = session::find_dir(&account, &run.session_id)
                .unwrap()
                .unwrap();
            let record = session::load(&folder).unwrap();
            assert_eq!(record.model.provider, provider_key(a));
            assert_eq!(record.model.id, "fixture-echo");
        }
    }

    #[test]
    fn new_exec_keeps_known_provider_across_default_switch() {
        start_after_default_switch(true, false);
        start_after_default_switch(true, true);
    }

    #[test]
    fn new_exec_keeps_asynchronously_checked_provider_across_default_switch() {
        start_after_default_switch(false, false);
        start_after_default_switch(false, true);
    }

    #[test]
    fn exec_explicit_provider_and_model_override_default_and_mismatched_resume_is_rejected() {
        let (dir, handle) = start_test_shell(Scenario::Subagent);
        let probe = model_probe(None, Some("openai-api"), Some("explicit-model"));
        let PipeReply::ExecStarted(run) = handle.dev_control(probe, "explicit").unwrap() else {
            panic!("expected ExecStarted")
        };
        let events = poll_until_done(&handle, &run.session_id, &run.run_id);
        let completed = events.iter().find(|ev| ev["event"] == "completed").unwrap();
        let answer = completed["answer"].as_str().unwrap();
        assert!(answer.lines().any(|line| line == "model: openai-api/explicit-model"), "{answer}");
        let resume = model_probe(Some(&run.session_id), Some("openai-codex"), None);
        assert_eq!(
            handle.dev_control(resume, &run.session_id),
            Err("재개할 세션의 공급자와 지정한 --provider가 일치하지 않습니다.".into())
        );
        handle.shutdown();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pending_exec_preparation_times_out_and_shutdown_releases_waiters() {
        use crate::agent_rt::test_support::TestDir;
        let dir = TestDir::new();
        let handle = ShellCore::start_with(
            dir.path(),
            |data, _| AiManager::with_chat_fixture(data, ChatFixture::Echo, |_| {}),
            Arc::new(Instant::now),
        )
        .unwrap();
        let prepare = |timeout| {
            let (answer, receiver) = mpsc::channel();
            handle
                .sender
                .send(Message::PrepareDevExec {
                    session_id: None,
                    provider: None,
                    preparation: SessionMessagePreparation {
                        deadline: Instant::now() + timeout,
                        answer,
                    },
                })
                .unwrap();
            receiver
        };
        let wait = Duration::from_secs(10);
        assert_eq!(
            prepare(Duration::from_millis(50))
                .recv_timeout(wait)
                .unwrap(),
            Err(RT_ACCOUNT_CHECK_TIMEOUT.into())
        );
        let pending = prepare(wait);
        handle.wait_state(0, wait).unwrap();
        assert!(matches!(pending.try_recv(), Err(mpsc::TryRecvError::Empty)));
        handle.shutdown();
        assert_eq!(
            pending.recv_timeout(wait).unwrap(),
            Err(SHUTTING_DOWN.into())
        );
        assert_eq!(
            handle.dev_control(model_probe(None, None, None), "closed"),
            Err(SHUTTING_DOWN.into())
        );
    }

    #[test]
    fn default_model_round_trip_preserves_open_chat_and_is_used_by_new_chats() {
        let (dir, handle) = start_test_shell(Scenario::Echo);
        let data = dir.join(DATA_DIR_NAME);
        let fixed = json!({"type":"ai_default_model_set","mode":"fixed","provider":"openai-api","model":"fixture-echo"});
        let get = json!({"type":"ai_default_model_get"});
        let initial = model_command(&handle, get.clone());
        assert_eq!(initial["mode"], "auto");
        assert!(initial["model"].is_null());
        for bad in [
            json!({"type":"ai_default_model_get","mode":"auto"}),
            json!({"type":"ai_default_model_set","mode":"auto","provider":null}),
            json!({"type":"ai_default_model_set","mode":"fixed","provider":"openai-api"}),
            json!({"type":"ai_default_model_set","mode":"fixed","provider":"openai-api","model":"gone"}),
        ] {
            assert!(handle.command(&serde_json::to_vec(&bad).unwrap()).is_err());
        }
        let result = model_command(&handle, fixed.clone());
        assert_eq!(result["effective_provider"], "openai-api");
        assert_eq!(result["effective_model"], "fixture-echo");
        assert_eq!(result["unavailable"], false);

        // The first send uses the model projected into the empty composer.
        model_command(
            &handle,
            json!({"type":"ai_send","provider":"openai-api","model":"fixture-echo",
            "prompt":"first send","expected_active_id":""}),
        );
        // Completion updates the sending conversation's timestamp asynchronously.
        // Observe the settled record across a restart before testing the settings write.
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut since = 0;
        loop {
            let snap = handle.wait_state(since, Duration::from_secs(1)).unwrap();
            let state: Value = serde_json::from_str(&snap.json).unwrap();
            if state["ai"]["session"]["status"] == "idle"
                && state["ai"]["session"]["last_row_id"].is_number()
            {
                break;
            }
            assert!(Instant::now() < deadline, "first run did not finish");
            since = snap.revision;
        }
        handle.shutdown();
        drop(handle);
        let handle = open_test_shell(&dir, Scenario::Echo);
        let before = ai_workspace::load(&data).unwrap();
        assert_eq!(before.active().unwrap().provider, "openai-api");
        let mut next = fixed;
        next["provider"] = json!("openai-codex");
        model_command(&handle, next);
        assert_eq!(ai_workspace::load(&data).unwrap(), before);
        handle.shutdown();
        drop(handle);
        let reopened = open_test_shell(&dir, Scenario::Echo);
        let stored = model_command(&reopened, get.clone());
        assert_eq!(stored["provider"], "openai-codex");
        let exec_id = run_fixture_exec(&reopened, ai_workspace::ExecSource::Cli, None);
        let after_exec = ai_workspace::load(&data).unwrap();
        assert_eq!(after_exec.active_id, before.active_id);
        assert_eq!(
            after_exec.conversation(&exec_id).unwrap().provider,
            "openai-codex"
        );
        model_command(&reopened, json!({"type":"ai_new_conversation"}));
        assert_eq!(
            ai_workspace::load(&data)
                .unwrap()
                .active()
                .unwrap()
                .provider,
            "openai-codex"
        );
        let auto = model_command(
            &reopened,
            json!({"type":"ai_default_model_set","mode":"auto"}),
        );
        assert_eq!(auto["effective_provider"], "openai-codex");
        assert!(auto["provider"].is_null());
        reopened.shutdown();
        drop(reopened);

        // On a later launch the saved catalog ID may no longer be offered.
        let mut store = agent_rt::settings::SettingsStore::load(&data.join("ai"), 0);
        let mut settings = store.get().clone();
        settings.default_model = DefaultModel::Fixed(ModelChoice {
            provider: Provider::OpenAiApi,
            model: "retired-model".into(),
        });
        store.replace(settings).unwrap();
        let restarted = open_test_shell(&dir, Scenario::Echo);
        let unavailable = model_command(&restarted, get);
        assert_eq!(unavailable["model"], "retired-model");
        assert_eq!(unavailable["unavailable"], true);
        assert!(unavailable["effective_provider"].is_null());
        assert!(unavailable["effective_model"].is_null());
        let before = ai_workspace::load(&data).unwrap();
        assert!(restarted
            .command(br#"{"type":"ai_new_conversation"}"#)
            .is_err());
        let start = PipeCommand::ExecStart {
            source: ai_workspace::ExecSource::Cli,
            session_id: None,
            project_id: None,
            provider: None,
            model: None,
            prompt: "no fallback".into(),
            permission_mode: "guard".into(),
        };
        assert!(restarted.dev_control(start, "new").is_err());
        assert_eq!(ai_workspace::load(&data).unwrap(), before);
        assert_eq!(
            run_fixture_exec(&restarted, ai_workspace::ExecSource::Mcp, Some(&exec_id)),
            exec_id
        );
        restarted.shutdown();
        drop(restarted);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dev_exec_start_poll_and_resume_completes_with_answer() {
        let (dir, handle) = start_test_shell(Scenario::Tools);
        let started = handle
            .dev_control(
                PipeCommand::ExecStart {
                    source: crate::ai_workspace::ExecSource::Cli,
                    session_id: None,
                    project_id: None,
                    provider: Some("openai-codex".into()),
                    model: Some("fixture-echo".into()),
                    prompt: "노트를 만들어 줘".into(),
                    permission_mode: "read-only".into(),
                },
                "req-1",
            )
            .unwrap();
        let PipeReply::ExecStarted(first) = started else {
            panic!("expected ExecStarted, got {started:?}");
        };
        assert!(!first.resumed);
        let events = poll_until_done(&handle, &first.session_id, &first.run_id);
        let completed = events
            .iter()
            .find(|ev| ev["event"] == "completed")
            .expect("must emit completed event");
        assert_eq!(completed["session_id"], first.session_id);
        assert!(
            !completed["answer"].as_str().unwrap_or("").is_empty(),
            "completed answer should be non-empty: {events:?}"
        );

        let resumed = handle
            .dev_control(
                PipeCommand::ExecStart {
                    source: crate::ai_workspace::ExecSource::Cli,
                    session_id: Some(first.session_id.clone()),
                    project_id: None,
                    provider: Some("openai-codex".into()),
                    model: None,
                    prompt: "이어서 답해 줘".into(),
                    permission_mode: "guard".into(),
                },
                &first.session_id,
            )
            .unwrap();
        let PipeReply::ExecStarted(second) = resumed else {
            panic!("expected ExecStarted on resume, got {resumed:?}");
        };
        assert!(second.resumed);
        assert_eq!(second.session_id, first.session_id);
        let events2 = poll_until_done(&handle, &second.session_id, &second.run_id);
        assert!(events2.iter().any(|ev| ev["event"] == "completed"));

        handle.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dev_exec_rejects_invalid_permission_mode_and_unknown_session() {
        let (dir, handle) = start_test_shell(Scenario::Tools);
        let bad_mode = handle.dev_control(
            PipeCommand::ExecStart {
                source: crate::ai_workspace::ExecSource::Cli,
                session_id: None,
                project_id: None,
                provider: Some("openai-codex".into()),
                model: Some("fixture-echo".into()),
                prompt: "안녕".into(),
                permission_mode: "yolo".into(),
            },
            "req-bad-mode",
        );
        assert!(bad_mode.is_err());

        let missing = handle.dev_control(
            PipeCommand::ExecStart {
                source: crate::ai_workspace::ExecSource::Cli,
                session_id: Some("12345678-1234-4abc-8def-1234567890ab".into()),
                project_id: None,
                provider: None,
                model: None,
                prompt: "안녕".into(),
                permission_mode: "read-only".into(),
            },
            "12345678-1234-4abc-8def-1234567890ab",
        );
        assert!(missing.is_err());

        handle.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dev_exec_cancel_stops_session_cleanly() {
        let (dir, handle) = start_test_shell(Scenario::Slow);
        let started = handle
            .dev_control(
                PipeCommand::ExecStart {
                    source: crate::ai_workspace::ExecSource::Cli,
                    session_id: None,
                    project_id: None,
                    provider: Some("openai-codex".into()),
                    model: Some("fixture-echo".into()),
                    prompt: "천천히".into(),
                    permission_mode: "read-only".into(),
                },
                "req-cancel",
            )
            .unwrap();
        let PipeReply::ExecStarted(run) = started else {
            panic!("expected ExecStarted, got {started:?}");
        };
        let cancel_reply = handle
            .dev_control(
                PipeCommand::ExecCancel {
                    run_id: Some(run.run_id.clone()),
                },
                &run.session_id,
            )
            .unwrap();
        assert_eq!(cancel_reply, PipeReply::ExecCancelled);
        let events = poll_until_done(&handle, &run.session_id, &run.run_id);
        assert!(
            events
                .iter()
                .any(|ev| ev["event"] == "failed" || ev["event"] == "completed"),
            "terminal event expected after cancel: {events:?}"
        );

        handle.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
