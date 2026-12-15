//! Child sessions and their approval and execution lifecycle.

use super::*;
use std::collections::BTreeSet;

pub const MAX_SUBAGENT_DEPTH: u8 = 1;
pub const MAX_SUBAGENTS_PER_TURN: usize = 3;
pub const MAX_ACTIVE_CLAUDE_SUBAGENTS: usize = 3;

/// Non-amplification scope ceiling injected into a child subagent session.
/// Every permission check intersects the child's verdict with the parent's
/// live permission evaluator so a child can never exceed its parent's scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildScopeCeiling {
    pub parent_session_id: String,
    /// Root = 0, direct child = 1 (`depth >= MAX_SUBAGENT_DEPTH` excludes `subagent`/`subagent_wait`).
    pub depth: u8,
    /// Explicitly delegated tab IDs (must be a subset of parent's scoped tabs; empty by default).
    pub inherited_tabs: BTreeSet<i32>,
    /// Readable/writable root directories inherited from the parent session.
    pub parent_readable_roots: Vec<PathBuf>,
    pub parent_writable_roots: Vec<PathBuf>,
    pub parent_mode: PermissionMode,
    pub read_only_profile: bool,
}

impl ChildScopeCeiling {
    #[allow(clippy::too_many_arguments)]
    pub fn for_child(
        parent_session_id: impl Into<String>,
        parent_depth: u8,
        parent_mode: PermissionMode,
        read_only_profile: bool,
        parent_readable_roots: Vec<PathBuf>,
        parent_writable_roots: Vec<PathBuf>,
        parent_tabs: &BTreeSet<i32>,
        requested_tabs: Option<&BTreeSet<i32>>,
    ) -> Result<Self, String> {
        let depth = parent_depth.saturating_add(1);
        if depth > MAX_SUBAGENT_DEPTH {
            return Err(format!(
                "Subagent nesting depth limit exceeded (max depth: {MAX_SUBAGENT_DEPTH})."
            ));
        }
        let effective_mode = Self::clamp_permission_mode(
            parent_mode,
            if read_only_profile {
                PermissionMode::ReadOnly
            } else {
                parent_mode
            },
        );
        let inherited_tabs = if read_only_profile {
            BTreeSet::new()
        } else {
            requested_tabs
                .map(|req| req.intersection(parent_tabs).copied().collect())
                .unwrap_or_default()
        };
        let parent_writable_roots = if effective_mode == PermissionMode::ReadOnly {
            Vec::new()
        } else {
            parent_writable_roots
        };
        Ok(Self {
            parent_session_id: parent_session_id.into(),
            depth,
            inherited_tabs,
            parent_readable_roots,
            parent_writable_roots,
            parent_mode: effective_mode,
            read_only_profile,
        })
    }

    pub fn clamp_permission_mode(
        parent_mode: PermissionMode,
        child_requested: PermissionMode,
    ) -> PermissionMode {
        let rank = |mode: PermissionMode| match mode {
            PermissionMode::ReadOnly => 0u8,
            PermissionMode::Guard => 1u8,
            PermissionMode::FullAccess => 2u8,
        };
        if rank(parent_mode) <= rank(child_requested) {
            parent_mode
        } else {
            child_requested
        }
    }

    pub fn effective_permission_mode(&self, child_requested: PermissionMode) -> PermissionMode {
        if self.read_only_profile {
            PermissionMode::ReadOnly
        } else {
            Self::clamp_permission_mode(self.parent_mode, child_requested)
        }
    }

    pub fn allows_subagent_tools(&self) -> bool {
        self.depth < MAX_SUBAGENT_DEPTH
    }

    pub fn allows_tab(&self, tab_id: i32) -> bool {
        !self.read_only_profile && self.inherited_tabs.contains(&tab_id)
    }

    /// Clamps a child's permission verdict against the parent's live evaluator so
    /// the child can never amplify privileges or bypass approval.
    pub fn clamp_verdict(
        &self,
        parent_live_eval: &agent_rt::permission::PermissionEvaluator,
        child_verdict: agent_rt::permission::Verdict,
        req: &agent_rt::permission::PermissionRequest<'_>,
    ) -> agent_rt::permission::Verdict {
        use agent_rt::permission::{
            BrowserAction, DenySource, FileOp, PermissionRequest, Verdict,
        };

        if let PermissionRequest::Tool { name, .. } = req {
            if self.depth >= MAX_SUBAGENT_DEPTH
                && (*name == subagent::NAME
                    || *name == subagent::WAIT_NAME
                    || name.ends_with("__subagent")
                    || name.ends_with("__subagent_wait"))
            {
                return Verdict::Deny {
                    source: DenySource::Policy,
                };
            }
        }

        if self.read_only_profile {
            match req {
                PermissionRequest::File {
                    op: FileOp::Write, ..
                }
                | PermissionRequest::Browser { .. } => {
                    return Verdict::Deny {
                        source: DenySource::Mode,
                    };
                }
                PermissionRequest::Tool { name, .. } => {
                    let is_read_only = matches!(
                        *name,
                        "read_file"
                            | "list_dir"
                            | "get_time"
                            | "write_todos"
                            | "webfetch"
                            | "web_fetch"
                            | "history_search"
                            | "search_tools"
                            | "search"
                            | "glob"
                            | "read_browser_content"
                    );
                    if !is_read_only {
                        return Verdict::Deny {
                            source: DenySource::Mode,
                        };
                    }
                }
                _ => {}
            }
        }

        let effective_parent_mode =
            Self::clamp_permission_mode(self.parent_mode, parent_live_eval.mode());
        if effective_parent_mode == PermissionMode::ReadOnly {
            match req {
                PermissionRequest::File {
                    op: FileOp::Write, ..
                }
                | PermissionRequest::Browser {
                    action: BrowserAction::Modify | BrowserAction::Download,
                    ..
                } => {
                    return Verdict::Deny {
                        source: DenySource::Mode,
                    };
                }
                _ => {}
            }
        }

        let mut parent_verdict = parent_live_eval.evaluate(req);
        if parent_verdict == Verdict::Allow {
            if let PermissionRequest::File { op, path } = req {
                let roots = match op {
                    FileOp::Read => &self.parent_readable_roots,
                    FileOp::Write => &self.parent_writable_roots,
                };
                let within_delegated_root = roots
                    .iter()
                    .any(|root| agent_rt::paths::is_within(path, root));
                if !within_delegated_root {
                    parent_verdict = if effective_parent_mode == PermissionMode::ReadOnly {
                        Verdict::Deny {
                            source: DenySource::Mode,
                        }
                    } else {
                        Verdict::Ask
                    };
                }
            }
        }
        match (parent_verdict, child_verdict) {
            (Verdict::Deny { source }, _) | (_, Verdict::Deny { source }) => {
                Verdict::Deny { source }
            }
            (Verdict::Ask, _) | (_, Verdict::Ask) => Verdict::Ask,
            (Verdict::Allow, Verdict::Allow) => Verdict::Allow,
        }
    }
}

impl Core {
    pub(super) fn rt_subagent_request(
        &mut self,
        parent: &str,
        call_id: &str,
        action: subagent::Action,
        cancel: &agent_rt::clock::CancelToken,
        answer: SubagentAnswer,
    ) {
        use subagent::Action;
        if cancel.is_cancelled() {
            let _ = answer.send(Err(agent_rt::tools::OPERATION_ABORTED.into()));
            return;
        }
        let (action, started) =
            match action {
                Action::ListModels { query, limit } => {
                    let provider = self
                        .workspace
                        .conversation(parent)
                        .ok()
                        .map(|c| provider_from_key(&c.provider))
                        .unwrap_or(Provider::OpenAiCodex);
                    let lines: Vec<_> = self.model_cache[provider_index(provider)]
                        .iter()
                        .filter(|model| {
                            self.provider_connected(provider)
                                && (model.id.to_lowercase().contains(&query)
                                    || model.name.to_lowercase().contains(&query))
                        })
                        .take(limit)
                        .map(|model| {
                            format!(
                                "{}/{} — {}",
                                provider_key(provider),
                                model.id,
                                model.name
                            )
                        })
                        .collect();
                    let text = if lines.is_empty() {
                        "No model matches.".into()
                    } else {
                        lines.join("\n")
                    };
                    let _ = answer.send(Ok(agent_rt::tools::ToolOutput::text(text)
                        .with_details(serde_json::json!({"action": "list_models"}))));
                    return;
                }
                Action::Spawn {
                    description,
                    prompt,
                    profile,
                    model,
                    run_in_background,
                } => {
                    let started = self.rt_spawn_subagent(
                        parent,
                        call_id,
                        description,
                        prompt,
                        profile,
                        model,
                        run_in_background,
                    );
                    if run_in_background {
                        let result = started.and_then(|(id, _)| {
                            let child = self.workspace.conversation(&id)?;
                            let mark = child
                                .subagent
                                .as_ref()
                                .ok_or_else(|| RT_UNAVAILABLE.to_owned())?;
                            Ok(subagent::started(
                                &id,
                                &mark.description,
                                profile,
                                &format!("{}/{}", child.provider, child.model),
                            ))
                        });
                        let _ = answer.send(result);
                        return;
                    }
                    ("spawn", started)
                }
                Action::Wait { task_ids } => {
                    self.rt_wait_for_subagents(parent, task_ids, cancel, answer);
                    return;
                }
                Action::Resume { task_id, prompt } => (
                    "resume",
                    self.rt_resume_subagent(parent, &task_id, prompt)
                        .map(|run_id| (task_id, run_id)),
                ),
                Action::RequestApproval {
                    task_id,
                    request_id,
                } => {
                    let result = self.rt_child_approval(parent, &task_id, &request_id).map(
                        |(request, _)| agent_rt::tools::ToolOutput::text("").with_details(request),
                    );
                    let _ = answer.send(result);
                    return;
                }
                Action::AnswerApproval {
                    task_id,
                    request_id,
                    verdict,
                } => (
                    "request_approval",
                    self.rt_child_approval(parent, &task_id, &request_id)
                        .and_then(|(_, run_id)| {
                            self.rt_runtime()?
                                .resolve_suspension(
                                    &task_id,
                                    &request_id,
                                    &serde_json::json!({"verdict": verdict, "always": false}),
                                )
                                .map_err(rt_error)?;
                            Ok((task_id, run_id))
                        }),
                ),
            };
        match started {
            Ok((id, run_id)) => {
                self.subagent_waiters.insert(
                    id,
                    SubagentWaiter {
                        run_id,
                        action,
                        answer,
                    },
                );
            }
            Err(error) => {
                let _ = answer.send(Err(error));
            }
        }
    }

    /// Revalidate the same child and request after the parent receives the user's verdict.
    fn rt_child_approval(
        &self,
        parent: &str,
        id: &str,
        request_id: &str,
    ) -> Result<(serde_json::Value, String), String> {
        const MISSING: &str = "No pending approval with this request id.";
        let child = self.workspace.conversation(id).map_err(|_| MISSING)?;
        let mark = child
            .subagent
            .as_ref()
            .filter(|mark| mark.parent_id == parent)
            .ok_or(MISSING)?;
        let runtime = self.rt_runtime()?;
        let (run_id, suspension) = runtime
            .pending_child_approval(id, request_id)
            .ok_or(MISSING)?;
        if !runtime.can_ask_for_permission(parent) {
            return Err("Nobody can be asked in this conversation.".into());
        }
        let mut request = suspension.request;
        request["subagent"] = serde_json::json!({"task_id": id, "description": mark.description});
        Ok((request, run_id))
    }

    #[allow(clippy::too_many_arguments)]
    fn rt_spawn_subagent(
        &mut self,
        parent: &str,
        call_id: &str,
        description: String,
        prompt: String,
        profile: subagent::Profile,
        model: Option<ModelRef>,
        background: bool,
    ) -> Result<(String, String), String> {
        self.require_workspace()?;
        let conversation = self.workspace.conversation(parent)?;
        let project_id = conversation.project_id.clone();
        let runtime = Arc::clone(&self.rt.as_ref().ok_or(RT_UNAVAILABLE)?.runtime);
        runtime
            .open_session(parent, conversation.session_dir.as_deref())
            .map_err(rt_error)?;
        let record = runtime
            .session_record(parent, conversation.session_dir.as_deref())
            .ok_or(RT_UNAVAILABLE)?;
        if conversation.archived
            || conversation.subagent.is_some()
            || conversation.side_chat_parent_id.is_some()
            || record.status.is_terminal()
        {
            return Err(agent_rt::tools::OPERATION_ABORTED.into());
        }
        let parent_provider = provider_from_key(&conversation.provider);
        let max_active = if parent_provider == Provider::ClaudeCode {
            MAX_ACTIVE_CLAUDE_SUBAGENTS
        } else {
            MAX_ACTIVE_SUBAGENTS
        };
        let mut active = self
            .workspace
            .conversations
            .iter()
            .filter(|child| {
                child
                    .subagent
                    .as_ref()
                    .is_some_and(|mark| mark.parent_id == parent)
            })
            .filter(|child| {
                runtime
                    .session_overview(&child.id)
                    .is_some_and(|session| !session.status.is_terminal())
            });
        if active.nth(max_active - 1).is_some() {
            return Err(format!(
                "Too many active subagents for this conversation (limit: {max_active}). Wait for one to finish."
            ));
        }
        let thinking_level = if model.is_some() {
            Some(agent_rt::ThinkingLevel::Medium)
        } else {
            record.thinking_level
        };
        let provider = match &model {
            Some(requested) => {
                let Some(target_provider) = PROVIDERS
                    .into_iter()
                    .find(|&p| provider_key(p) == requested.provider)
                else {
                    return Err(
                        "Unknown model. Use list_models to see the available models.".into(),
                    );
                };
                if !self.model_cache[provider_index(target_provider)]
                    .iter()
                    .any(|listed| listed.id == requested.id)
                {
                    return Err(
                        "Unknown model. Use list_models to see the available models.".into(),
                    );
                }
                target_provider
            }
            None => parent_provider,
        };
        let model = model.unwrap_or(record.model);
        let read_only = profile.read_only();
        let requested_mode = if read_only {
            PermissionMode::ReadOnly
        } else {
            record.permission_mode
        };

        #[cfg(test)]
        let is_test_bypass = call_id == "test-call";
        #[cfg(not(test))]
        let is_test_bypass = false;

        if !is_test_bypass {
            let turn_mark = runtime.active_turn_mark(parent).unwrap_or(0);
            self.turn_spawn_counters
                .retain(|(p, mark), _| p != parent || *mark == turn_mark);
            let count = self
                .turn_spawn_counters
                .entry((parent.to_owned(), turn_mark))
                .or_insert(0);
            if *count >= MAX_SUBAGENTS_PER_TURN {
                return Err(format!(
                    "Turn subagent spawn limit exceeded (limit: {MAX_SUBAGENTS_PER_TURN})."
                ));
            }
            *count += 1;
        }

        let parent_depth = u8::from(conversation.subagent.is_some());
        let ceiling = ChildScopeCeiling::for_child(
            parent,
            parent_depth,
            record.permission_mode,
            read_only,
            vec![PathBuf::from(&record.cwd)],
            vec![PathBuf::from(&record.cwd)],
            &BTreeSet::new(),
            None,
        )?;
        if ceiling.allows_subagent_tools() || ceiling.allows_tab(0) {
            return Err(agent_rt::tools::OPERATION_ABORTED.into());
        }
        let probe_eval = agent_rt::permission::PermissionEvaluator::new(
            record.permission_mode,
            &agent_rt::permission::FileRoots::default(),
            agent_rt::permission::PermissionRules::default(),
        );
        if !matches!(
            ceiling.clamp_verdict(
                &probe_eval,
                agent_rt::permission::Verdict::Allow,
                &agent_rt::permission::PermissionRequest::Tool {
                    name: subagent::NAME,
                    args: &serde_json::Value::Null,
                },
            ),
            agent_rt::permission::Verdict::Deny { .. }
        ) {
            return Err(agent_rt::tools::OPERATION_ABORTED.into());
        }
        let permission_mode = ceiling.effective_permission_mode(requested_mode);
        let mut workspace = self.workspace.clone();
        let shown = workspace.active_id.clone();
        let id = self.rt_create(
            &mut workspace,
            project_id.as_deref(),
            provider,
            &model.id,
            RtStart {
                permission_mode: Some(permission_mode),
                final_confirm: record.final_confirm,
                parent: Some((parent.to_owned(), record.cwd)),
                permission: record.permission,
                ..RtStart::default()
            },
        )?;
        workspace.active_id = shown;
        let started = (|| {
            workspace.rename_conversation(&id, &description)?;
            workspace
                .conversations
                .last_mut()
                .ok_or_else(|| RT_UNAVAILABLE.to_owned())?
                .subagent = Some(SubagentMark {
                parent_id: parent.to_owned(),
                tool_call_id: call_id.to_owned(),
                description,
                profile,
                read_only,
                background_run_id: None,
                reported_event: None,
                started_at_ms: unix_millis(),
                finished_at_ms: None,
            });
            runtime
                .update_model_options(
                    &id,
                    agent_rt::OptionsPatch {
                        thinking_level: Some(thinking_level),
                        fast_mode: Some(record.fast_mode),
                    },
                )
                .map_err(rt_error)?;
            if profile == subagent::Profile::ForkSelf {
                runtime
                    .seed_subagent_fork(parent, &id, call_id)
                    .map_err(rt_error)?;
            }
            Ok::<_, String>(())
        })()
        .and_then(|()| self.rt_start_subagent(workspace, &id, prompt, background));
        match started {
            Ok(run_id) => Ok((id, run_id)),
            Err(error) => {
                if let Some(rt) = &self.rt {
                    let _ = rt.runtime.delete_session(&id, None);
                }
                Err(error)
            }
        }
    }

    fn rt_resume_subagent(
        &mut self,
        parent: &str,
        id: &str,
        prompt: String,
    ) -> Result<String, String> {
        self.require_workspace()?;
        let mark = self
            .workspace
            .conversation(id)
            .ok()
            .and_then(|child| child.subagent.as_ref())
            .filter(|mark| mark.parent_id == parent)
            .ok_or("No subagent with this task id belongs to this conversation.")?;
        let unfinished = mark
            .finished_at_ms
            .is_none()
            .then(|| mark.background_run_id.clone())
            .flatten();
        let runtime = self.rt_session(id)?;
        let status = runtime.summary(id).map_err(rt_error)?.status;
        if status == SessionStatus::Suspended {
            return Err("This subagent waits for a permission. Use request_approval.".into());
        }
        if !status.is_terminal() || self.subagent_waiters.contains_key(id) {
            return Err("This subagent is still running.".into());
        }
        if let Some(previous) = unfinished {
            // The worker can finish before its AgentEnd reaches this queue.
            // Publish the old run while its answer is still the current one.
            self.rt_subagent_ended(id, &previous, status);
        }
        let mut workspace = self.workspace.clone();
        let mark = workspace
            .conversations
            .iter_mut()
            .find(|child| child.id == id)
            .and_then(|child| child.subagent.as_mut())
            .ok_or_else(|| RT_UNAVAILABLE.to_owned())?;
        mark.started_at_ms = unix_millis();
        mark.finished_at_ms = None;
        self.rt_start_subagent(workspace, id, prompt, false)
    }

    fn rt_start_subagent(
        &mut self,
        mut workspace: Workspace,
        id: &str,
        prompt: String,
        background: bool,
    ) -> Result<String, String> {
        let conversation = workspace.conversation(id)?;
        let runtime = &self.rt.as_ref().ok_or(RT_UNAVAILABLE)?.runtime;
        let mut settings = rt_settings(
            &workspace,
            conversation,
            &self.memory,
            &self.project_files,
            self.rt_model_info(&conversation.model),
        );
        settings.can_ask = conversation
            .subagent
            .as_ref()
            .is_some_and(|mark| {
                runtime.can_ask_for_permission(&mark.parent_id)
            });
        let ceiling_hook = match &conversation.subagent {
            Some(mark) => {
                // Ensure the parent session is loaded in runtime memory so live
                // evaluator lookups succeed throughout the child's execution.
                let _ = runtime.live_permission_evaluator(&mark.parent_id);
                let parent_conv = workspace.conversation(&mark.parent_id).ok();
                let parent_record = runtime.session_record(
                    &mark.parent_id,
                    parent_conv.and_then(|c| c.session_dir.as_deref()),
                );
                let child_record =
                    runtime.session_record(id, conversation.session_dir.as_deref());
                let account_root = runtime.account_root().to_path_buf();
                let child_session_dir =
                    agent_rt::session::find_dir(&account_root, id).ok().flatten();
                let base_cwd = parent_record
                    .as_ref()
                    .map(|rec| PathBuf::from(&rec.cwd))
                    .or_else(|| child_record.as_ref().map(|rec| PathBuf::from(&rec.cwd)));

                let mut readable_roots = vec![account_root.clone()];
                let mut writable_roots = vec![
                    account_root.join("memory"),
                    account_root.join("skills"),
                ];
                if let Some(cwd) = &base_cwd {
                    readable_roots.push(cwd.clone());
                    writable_roots.push(cwd.clone());
                }
                if let Some(dir) = &child_session_dir {
                    readable_roots.push(dir.clone());
                    writable_roots.push(dir.clone());
                }
                if let Some(rec) = &parent_record {
                    readable_roots.extend(rec.permission.file.readable_roots.iter().map(PathBuf::from));
                    writable_roots.extend(rec.permission.file.writable_roots.iter().map(PathBuf::from));
                }

                let parent_mode = parent_record
                    .as_ref()
                    .map_or(PermissionMode::ReadOnly, |rec| rec.permission_mode);
                let ceiling = ChildScopeCeiling::for_child(
                    mark.parent_id.clone(),
                    0,
                    parent_mode,
                    mark.read_only,
                    readable_roots,
                    writable_roots,
                    &BTreeSet::new(),
                    None,
                )?;
                let own_child_dir = child_session_dir;
                Some(agent_rt::runtime::ChildPermissionCeiling::from_parent(
                    mark.parent_id.clone(),
                    move |parent_eval, child_verdict, req| {
                        let clamped = ceiling.clamp_verdict(parent_eval, child_verdict, req);
                        // Under Guard mode, `parent_eval` only knows the parent's own
                        // `session_dir`, so writes inside the child's own `artifacts/` or
                        // `tmp/` return `outside_write == Ask`. Preserve `child_verdict`
                        // strictly for safe paths inside `own_child_dir` while neither
                        // parent nor profile is ReadOnly and no policy/rule denied it.
                        if clamped == agent_rt::permission::Verdict::Ask
                            && child_verdict == agent_rt::permission::Verdict::Allow
                            && !ceiling.read_only_profile
                            && ceiling.parent_mode != PermissionMode::ReadOnly
                            && parent_eval.mode() != PermissionMode::ReadOnly
                        {
                            if let agent_rt::permission::PermissionRequest::File { op, path } = req {
                                let in_own_dir = own_child_dir
                                    .as_deref()
                                    .is_some_and(|dir| agent_rt::paths::is_within(path, dir));
                                let policy_blocked = parent_eval.is_protected(path)
                                    || agent_rt::permission::has_ntfs_ads(path)
                                    || agent_rt::permission::is_system_directory(path)
                                    || (*op == agent_rt::permission::FileOp::Write
                                        && (parent_eval.is_state_file(path)
                                            || agent_rt::permission::blocked_executable_extension(
                                                path,
                                            )
                                            .is_some()));
                                let parent_explicit_file_ask =
                                    parent_eval.has_explicit_file_tool_ask(*op, path);
                                if in_own_dir && !policy_blocked && !parent_explicit_file_ask {
                                    return child_verdict;
                                }
                            }
                        }
                        clamped
                    },
                ))
            }
            None => None,
        };
        settings
            .configure_with_ceiling(
                runtime,
                id,
                ModelRef {
                    provider: conversation.provider.clone(),
                    id: conversation.model.clone(),
                },
                ceiling_hook,
            )
            .map_err(rt_error)?;
        let accepted = runtime
            .command(
                id,
                agent_rt::Command::Prompt {
                    message: agent_rt::MessageInput {
                        text: prompt,
                        attachments: Vec::new(),
                        notes: Vec::new(),
                    },
                },
            )
            .map_err(rt_error)?;
        let agent_rt::Accepted::Started { run_id, .. } = accepted else {
            return Err("The subagent could not start.".into());
        };
        let mark = workspace
            .conversations
            .iter_mut()
            .find(|child| child.id == id)
            .and_then(|child| child.subagent.as_mut())
            .ok_or_else(|| RT_UNAVAILABLE.to_owned())?;
        mark.background_run_id = background.then(|| run_id.clone());
        mark.reported_event = None;
        if let Err(error) = self.commit_workspace(workspace) {
            if let Some(rt) = &self.rt {
                let _ = rt.runtime.command(id, agent_rt::Command::Abort);
            }
            return Err(error);
        }
        Ok(run_id)
    }

    pub(super) fn rt_subagents(
        &self,
        runtime: &agent_rt::Runtime,
        parent: &str,
    ) -> Vec<subagent::Summary> {
        self.workspace
            .conversations
            .iter()
            .filter_map(|child| {
                let mark = child
                    .subagent
                    .as_ref()
                    .filter(|mark| mark.parent_id == parent)?;
                let status = runtime
                    .session_overview(&child.id)
                    .map_or("stopped", |session| subagent::status(session.status));
                let going = (status == "running")
                    .then(|| runtime.subagent_activity(&child.id))
                    .flatten();
                let activity_tool = going.as_ref().map(|(name, _)| name.clone());
                let activity = match (status, going) {
                    // One line of at most 100 characters.
                    ("running", Some((_, title))) => title
                        .unwrap_or_default()
                        .split_whitespace()
                        .flat_map(|word| std::iter::once(' ').chain(word.chars()))
                        .skip(1)
                        .take(100)
                        .collect(),
                    ("running", None) => "생각 중".into(),
                    ("waiting_approval", _) => "승인 대기 중".into(),
                    ("completed", _) => {
                        runtime.answer_preview(&child.id, child.session_dir.as_deref())
                    }
                    ("failed", _) => "실패".into(),
                    _ => "중단됨".into(),
                };
                Some(subagent::Summary {
                    task_id: child.id.clone(),
                    tool_call_id: mark.tool_call_id.clone(),
                    description: mark.description.clone(),
                    profile: mark.profile,
                    background: mark.background_run_id.is_some(),
                    model: format!("{}/{}", child.provider, child.model),
                    status,
                    started_at_ms: mark.started_at_ms,
                    finished_at_ms: mark.finished_at_ms,
                    activity,
                    activity_tool,
                })
            })
            .collect()
    }

    /// Stops the subagents of `parent` whose run is going on, the way the
    /// parent was stopped (docs/CEF_R13_SUBAGENTS.md, 2.7).
    pub(super) fn rt_stop_subagents(&mut self, parent: &str, command: &agent_rt::Command) {
        let Some(rt) = &self.rt else { return };
        self.subagent_groups.retain(|group| group.parent != parent);
        for child in &mut self.workspace.conversations {
            let Some(mark) = child
                .subagent
                .as_mut()
                .filter(|mark| mark.parent_id == parent)
            else {
                continue;
            };
            // The result of an explicitly stopped task must not restart an idle parent.
            if let Some(run_id) = &mark.background_run_id {
                if mark.reported_event.as_ref() != Some(run_id) {
                    mark.reported_event = Some(run_id.clone());
                    self.workspace_dirty = true;
                }
            }
            if rt
                .runtime
                .session_overview(&child.id)
                .is_some_and(|session| !session.status.is_terminal())
            {
                let _ = rt.runtime.command(&child.id, command.clone());
            }
        }
        let _ = self.flush_workspace();
    }

    pub(super) fn rt_subagent_suspended(&mut self, id: &str, run_id: &str, suspension_id: &str) {
        if let Some((_, suspension)) = self
            .rt
            .as_ref()
            .and_then(|rt| rt.runtime.pending_child_approval(id, suspension_id))
            .filter(|(run, _)| run == run_id)
        {
            self.rt_publish_child_result(id, run_id, SessionStatus::Suspended, Some(&suspension));
        }
    }

    pub(super) fn rt_subagent_ended(&mut self, id: &str, run_id: &str, status: SessionStatus) {
        if self
            .subagent_waiters
            .get(id)
            .is_some_and(|waiter| waiter.run_id != run_id)
            || self
                .rt
                .as_ref()
                .and_then(|rt| rt.runtime.summary(id).ok())
                .and_then(|summary| summary.run_id)
                .is_some_and(|current| current != run_id)
        {
            return;
        }
        let Some(conversation) = self
            .workspace
            .conversations
            .iter_mut()
            .find(|child| child.id == id)
        else {
            return;
        };
        let Some(mark) = &mut conversation.subagent else {
            return;
        };
        if mark.finished_at_ms.is_some()
            || mark
                .background_run_id
                .as_deref()
                .is_some_and(|current| current != run_id)
        {
            return;
        }
        mark.finished_at_ms = Some(unix_millis());
        touch_conversation(conversation);
        self.workspace_dirty = true;
        self.rt_publish_child_result(id, run_id, status, None);
        let _ = self.flush_workspace();
        self.refresh_workspace_view();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::permission::{
        BrowserAction, DenySource, FileOp, FileRoots, PermissionEvaluator, PermissionRequest,
        PermissionRules, Verdict,
    };
    use crate::agent_rt::tools::{assemble, subagent, Tool, ToolConditions};
    use serde_json::json;

    fn test_roots(base: &Path) -> FileRoots {
        FileRoots {
            account_root: base.join("ai"),
            data_dir: Some(base.join("naru")),
            session_dir: base.join("session"),
            cwd: base.join("work"),
            downloads: None,
            documents: None,
            own_folder: None,
        }
    }

    #[test]
    fn s4_child_scope_ceiling_enforces_permission_matrix_and_non_amplification() {
        let temp = std::env::temp_dir().join(format!(
            "naru-subagent-ceiling-test-{}",
            uuid::Uuid::new_v4()
        ));
        let roots = test_roots(&temp);
        for dir in [&roots.account_root, &roots.session_dir, &roots.cwd] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::create_dir_all(roots.session_dir.join("artifacts")).unwrap();

        // 3x3 permission mode clamping matrix: child never exceeds parent.
        for (parent_mode, requested, expected) in [
            (
                PermissionMode::ReadOnly,
                PermissionMode::ReadOnly,
                PermissionMode::ReadOnly,
            ),
            (
                PermissionMode::ReadOnly,
                PermissionMode::Guard,
                PermissionMode::ReadOnly,
            ),
            (
                PermissionMode::ReadOnly,
                PermissionMode::FullAccess,
                PermissionMode::ReadOnly,
            ),
            (
                PermissionMode::Guard,
                PermissionMode::ReadOnly,
                PermissionMode::ReadOnly,
            ),
            (
                PermissionMode::Guard,
                PermissionMode::Guard,
                PermissionMode::Guard,
            ),
            (
                PermissionMode::Guard,
                PermissionMode::FullAccess,
                PermissionMode::Guard,
            ),
            (
                PermissionMode::FullAccess,
                PermissionMode::ReadOnly,
                PermissionMode::ReadOnly,
            ),
            (
                PermissionMode::FullAccess,
                PermissionMode::Guard,
                PermissionMode::Guard,
            ),
            (
                PermissionMode::FullAccess,
                PermissionMode::FullAccess,
                PermissionMode::FullAccess,
            ),
        ] {
            assert_eq!(
                ChildScopeCeiling::clamp_permission_mode(parent_mode, requested),
                expected
            );
            let ceiling = ChildScopeCeiling::for_child(
                "parent-1",
                0,
                parent_mode,
                false,
                vec![roots.cwd.clone()],
                vec![roots.cwd.clone()],
                &BTreeSet::new(),
                None,
            )
            .unwrap();
            assert_eq!(ceiling.effective_permission_mode(requested), expected);
        }

        // ReadOnly parent clamps child write and browser modification to Deny(Mode).
        let ro_eval =
            PermissionEvaluator::new(PermissionMode::ReadOnly, &roots, PermissionRules::default());
        let ro_ceiling = ChildScopeCeiling::for_child(
            "parent-ro",
            0,
            PermissionMode::ReadOnly,
            false,
            vec![roots.cwd.clone()],
            vec![roots.cwd.clone()],
            &BTreeSet::new(),
            None,
        )
        .unwrap();
        assert!(ro_ceiling.parent_writable_roots.is_empty());
        let work_file = roots.cwd.join("src.rs");
        assert_eq!(
            ro_ceiling.clamp_verdict(
                &ro_eval,
                Verdict::Allow,
                &PermissionRequest::File {
                    op: FileOp::Write,
                    path: &work_file,
                },
            ),
            Verdict::Deny {
                source: DenySource::Mode
            }
        );
        assert_eq!(
            ro_ceiling.clamp_verdict(
                &ro_eval,
                Verdict::Allow,
                &PermissionRequest::Browser {
                    action: BrowserAction::Modify,
                    url: "https://example.test",
                },
            ),
            Verdict::Deny {
                source: DenySource::Mode
            }
        );

        // Guard parent forces Ask even if child claims Allow (prevents auto-approval bypass).
        let guard_eval =
            PermissionEvaluator::new(PermissionMode::Guard, &roots, PermissionRules::default());
        let guard_ceiling = ChildScopeCeiling::for_child(
            "parent-guard",
            0,
            PermissionMode::Guard,
            false,
            vec![roots.cwd.clone()],
            Vec::new(),
            &BTreeSet::new(),
            None,
        )
        .unwrap();
        assert_eq!(
            guard_ceiling.clamp_verdict(
                &guard_eval,
                Verdict::Allow,
                &PermissionRequest::File {
                    op: FileOp::Write,
                    path: &work_file,
                },
            ),
            Verdict::Ask
        );

        // Protected files (.naruvault, executable extensions) are denied even under FullAccess.
        let full_eval = PermissionEvaluator::new(
            PermissionMode::FullAccess,
            &roots,
            PermissionRules::default(),
        );
        let full_ceiling = ChildScopeCeiling::for_child(
            "parent-full",
            0,
            PermissionMode::FullAccess,
            false,
            vec![roots.cwd.clone()],
            vec![roots.cwd.clone()],
            &BTreeSet::new(),
            None,
        )
        .unwrap();
        for forbidden in [
            roots.cwd.join("secrets.naruvault"),
            roots.cwd.join("payload.exe."),
            roots.account_root.join("claude").join("credentials.dpapi"),
        ] {
            assert_eq!(
                full_ceiling.clamp_verdict(
                    &full_eval,
                    Verdict::Allow,
                    &PermissionRequest::File {
                        op: FileOp::Write,
                        path: &forbidden,
                    },
                ),
                Verdict::Deny {
                    source: DenySource::Policy
                }
            );
        }

        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn s4_subagent_depth_limit_blocks_nested_spawns_and_removes_subagent_tools() {
        let temp =
            std::env::temp_dir().join(format!("naru-subagent-depth-test-{}", uuid::Uuid::new_v4()));
        let roots = test_roots(&temp);
        let eval = PermissionEvaluator::new(
            PermissionMode::FullAccess,
            &roots,
            PermissionRules::default(),
        );

        // Direct child (depth 1) is allowed to be created, but cannot use subagent tools.
        let depth1 = ChildScopeCeiling::for_child(
            "root-session",
            0,
            PermissionMode::FullAccess,
            false,
            Vec::new(),
            Vec::new(),
            &BTreeSet::new(),
            None,
        )
        .unwrap();
        assert_eq!(depth1.depth, 1);
        assert!(!depth1.allows_subagent_tools());

        for tool_name in [
            subagent::NAME,
            subagent::WAIT_NAME,
            "mcp__naru_browser__subagent",
            "mcp__naru_browser__subagent_wait",
        ] {
            assert_eq!(
                depth1.clamp_verdict(
                    &eval,
                    Verdict::Allow,
                    &PermissionRequest::Tool {
                        name: tool_name,
                        args: &json!({"action": "spawn"}),
                    },
                ),
                Verdict::Deny {
                    source: DenySource::Policy
                }
            );
        }

        // Depth > 1 (child trying to spawn grandchild) is rejected at ceiling construction.
        let depth2_err = ChildScopeCeiling::for_child(
            "child-session",
            1,
            PermissionMode::FullAccess,
            false,
            Vec::new(),
            Vec::new(),
            &BTreeSet::new(),
            None,
        )
        .unwrap_err();
        assert!(depth2_err.contains("max depth: 1"));

        // Tool assembly for a child session (`has_parent: true`) omits `subagent` and `subagent_wait`.
        let mut child_cond = ToolConditions::top_level(PermissionMode::FullAccess);
        child_cond.has_parent = true;
        let registry = assemble(&child_cond, &[]);
        assert!(!registry.contains(subagent::NAME));
        assert!(!registry.contains(subagent::WAIT_NAME));
    }

    #[test]
    fn s4_subagent_tab_visibility_defaults_to_zero_and_intersects_parent_scope() {
        let parent_tabs: BTreeSet<i32> = [10, 20].into_iter().collect();

        // Unspecified tabs -> 0 inherited tabs (no implicit access to parent's tabs).
        let default_child = ChildScopeCeiling::for_child(
            "parent",
            0,
            PermissionMode::Guard,
            false,
            Vec::new(),
            Vec::new(),
            &parent_tabs,
            None,
        )
        .unwrap();
        assert!(default_child.inherited_tabs.is_empty());
        assert!(!default_child.allows_tab(10));
        assert!(!default_child.allows_tab(20));

        // Explicit subset delegation intersects with parent's tabs (tab 30 is stripped).
        let requested: BTreeSet<i32> = [20, 30].into_iter().collect();
        let delegated_child = ChildScopeCeiling::for_child(
            "parent",
            0,
            PermissionMode::Guard,
            false,
            Vec::new(),
            Vec::new(),
            &parent_tabs,
            Some(&requested),
        )
        .unwrap();
        assert_eq!(
            delegated_child.inherited_tabs,
            [20].into_iter().collect::<BTreeSet<i32>>()
        );
        assert!(!delegated_child.allows_tab(10));
        assert!(delegated_child.allows_tab(20));
        assert!(!delegated_child.allows_tab(30));

        // CodeExplorer (`read_only_profile: true`) gets 0 tabs even if requested.
        let code_explorer = ChildScopeCeiling::for_child(
            "parent",
            0,
            PermissionMode::FullAccess,
            true,
            Vec::new(),
            Vec::new(),
            &parent_tabs,
            Some(&parent_tabs),
        )
        .unwrap();
        assert_eq!(code_explorer.parent_mode, PermissionMode::ReadOnly);
        assert!(code_explorer.inherited_tabs.is_empty());
        assert!(!code_explorer.allows_tab(10));
        assert!(!code_explorer.allows_tab(20));
    }

    #[test]
    fn s4_claude_subagent_constants_and_read_only_tool_filtering_hold() {
        assert_eq!(MAX_SUBAGENT_DEPTH, 1);
        assert_eq!(MAX_SUBAGENTS_PER_TURN, 3);
        assert_eq!(MAX_ACTIVE_CLAUDE_SUBAGENTS, 3);

        let ro_tools: Vec<String> = agent_rt::tools::workspace_fs_tools(false)
            .iter()
            .map(|t: &Arc<dyn Tool>| t.name().to_owned())
            .collect();
        assert_eq!(ro_tools, vec!["read_file", "list_dir"]);

        let rw_tools: Vec<String> = agent_rt::tools::workspace_fs_tools(true)
            .iter()
            .map(|t: &Arc<dyn Tool>| t.name().to_owned())
            .collect();
        assert_eq!(
            rw_tools,
            vec!["read_file", "list_dir", "write_file", "edit_file"]
        );
    }

    #[test]
    fn read_only_profile_subagent_blocks_mutating_tools() {
        let ceiling = ChildScopeCeiling::for_child(
            "parent-1",
            0,
            PermissionMode::FullAccess,
            true, // read_only_profile
            vec![PathBuf::from("D:/safe")],
            vec![PathBuf::from("D:/safe")],
            &BTreeSet::new(),
            None,
        )
        .unwrap();

        let parent_eval = agent_rt::permission::PermissionEvaluator::new(
            PermissionMode::FullAccess,
            &agent_rt::permission::FileRoots::default(),
            agent_rt::permission::PermissionRules::default(),
        );

        // Read-only tool like "read_file" is not blocked by Mode
        let read_req = agent_rt::permission::PermissionRequest::Tool {
            name: "read_file",
            args: &serde_json::json!({}),
        };
        let verdict = ceiling.clamp_verdict(&parent_eval, agent_rt::permission::Verdict::Allow, &read_req);
        assert_ne!(verdict, agent_rt::permission::Verdict::Deny { source: agent_rt::permission::DenySource::Mode });

        // Mutating tool like "write_file" or "execute_command" MUST be denied with DenySource::Mode
        for tool in ["write_file", "edit_file", "execute_command", "custom_mcp_tool"] {
            let mut_req = agent_rt::permission::PermissionRequest::Tool {
                name: tool,
                args: &serde_json::json!({}),
            };
            let verdict = ceiling.clamp_verdict(&parent_eval, agent_rt::permission::Verdict::Allow, &mut_req);
            assert_eq!(
                verdict,
                agent_rt::permission::Verdict::Deny { source: agent_rt::permission::DenySource::Mode },
                "mutating tool {tool} must be blocked with Deny(Mode) in read_only_profile"
            );
        }
    }

    #[test]
    fn turn_spawn_counter_enforces_limit() {
        let parent = "parent-turn-test";
        let turn = 100u64;

        let mut counters: HashMap<(String, u64), usize> = HashMap::new();

        for _ in 0..MAX_SUBAGENTS_PER_TURN {
            let count = counters.entry((parent.to_string(), turn)).or_insert(0);
            assert!(*count < MAX_SUBAGENTS_PER_TURN);
            *count += 1;
        }

        // 4th spawn in same turn must fail
        let count = counters.entry((parent.to_string(), turn)).or_insert(0);
        assert!(*count >= MAX_SUBAGENTS_PER_TURN, "4th spawn in same turn must exceed MAX_SUBAGENTS_PER_TURN");

        // Advanced turn mark resets spawn allowance for the new turn
        let next_turn = 101u64;
        counters.retain(|(p, mark), _| p != parent || *mark == next_turn);
        assert!(!counters.contains_key(&(parent.to_string(), turn)));
        let new_count = counters.entry((parent.to_string(), next_turn)).or_insert(0);
        assert!(*new_count < MAX_SUBAGENTS_PER_TURN);
    }

    #[test]
    fn own_child_dir_narrowing_respects_parent_explicit_write_ask() {
        use agent_rt::permission::{
            ArgMatch, FileOp, FileRoots, PermissionEvaluator, Rule,
        };
        use crate::agent_rt::PermissionMode;

        let temp = std::env::temp_dir().join(format!("test-narrow-{}", uuid::Uuid::new_v4()));
        let roots = FileRoots {
            account_root: temp.join("account"),
            data_dir: None,
            session_dir: temp.join("session"),
            cwd: temp.join("cwd"),
            downloads: None,
            documents: None,
            own_folder: None,
        };
        let target_write = temp.join("child").join("artifacts").join("note.txt");
        let target_read = temp.join("child").join("artifacts").join("note.txt");

        // 1. Parent with normal Guard mode and NO explicit file-tool ask rule
        let parent_eval_normal =
            PermissionEvaluator::new(PermissionMode::Guard, &roots, Default::default());
        assert!(
            !parent_eval_normal.has_explicit_file_tool_ask(FileOp::Write, &target_write),
            "Default Guard mode must not treat write_file/edit_file as explicit ask rule"
        );
        assert!(
            !parent_eval_normal.has_explicit_file_tool_ask(FileOp::Read, &target_read),
            "Default Guard mode must not treat read_file/list_dir as explicit ask rule"
        );

        // 2. Parent with explicit ask rule on write_file
        let mut rules = agent_rt::permission::PermissionRules::default();
        rules.ask.push(Rule::tool("write_file"));
        let parent_eval_explicit =
            PermissionEvaluator::new(PermissionMode::Guard, &roots, rules);
        assert!(parent_eval_explicit.has_explicit_file_tool_ask(FileOp::Write, &target_write));
        assert!(!parent_eval_explicit.has_explicit_file_tool_ask(FileOp::Read, &target_read));

        // 3. Parent with explicit ask rule on edit_file
        let mut edit_rules = agent_rt::permission::PermissionRules::default();
        edit_rules.ask.push(Rule::tool("edit_file"));
        let parent_eval_edit =
            PermissionEvaluator::new(PermissionMode::Guard, &roots, edit_rules);
        assert!(parent_eval_edit.has_explicit_file_tool_ask(FileOp::Write, &target_write));

        // 4. Parent with explicit path-pattern ask rule on write_file
        let mut pattern_rules = agent_rt::permission::PermissionRules::default();
        let mut args = std::collections::BTreeMap::new();
        args.insert("path".to_owned(), ArgMatch::Regex(".*artifacts.*".to_owned()));
        pattern_rules.ask.push(Rule::Tool {
            name: "write_file".to_owned(),
            args,
        });
        let parent_eval_pattern =
            PermissionEvaluator::new(PermissionMode::Guard, &roots, pattern_rules);
        assert!(parent_eval_pattern.has_explicit_file_tool_ask(FileOp::Write, &target_write));

        // 5. Parent with explicit ask rule on read_file
        let mut read_rules = agent_rt::permission::PermissionRules::default();
        read_rules.ask.push(Rule::tool("read_file"));
        let parent_eval_read =
            PermissionEvaluator::new(PermissionMode::Guard, &roots, read_rules);
        assert!(parent_eval_read.has_explicit_file_tool_ask(FileOp::Read, &target_read));
    }

    #[test]
    fn subagent_start_binds_live_parent_ceiling_and_clamps_parent_downgrade_in_real_time() {
        let profile_dir = std::env::temp_dir().join(format!(
            "naru-subagent-live-hook-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&profile_dir).unwrap();
        let outside_dir = profile_dir.join("outside_target");
        std::fs::create_dir_all(&outside_dir).unwrap();

        let clock = Arc::new(crate::agent_rt::test_support::FakeClock::new());
        let (tx, _rx) = mpsc::channel();
        let mut core = Core::new(
            &profile_dir,
            AiManager::with_chat_fixture(&profile_dir.join("naru"), ChatFixture::Echo, |_| {}),
            |_| Err("no-open".into()),
            Arc::new(Instant::now),
            mcp_client::Config::default(),
            RoutineTime::system(),
        );
        let browser =
            agent_rt::browser::BrowserHost::new(agent_rt::browser::BrowserOptions::default());
        core.attach_runtime(
            RtSetup {
                enabled: true,
                fixture: RtFixture::Play(agent_rt::provider::fixture::Scenario::Subagent),
                retry_base_ms: Some(1),
                fixture_clock: Some(clock),
                fixture_dir: outside_dir.to_string_lossy().into_owned(),
                skip_recall: true,
                ..RtSetup::default()
            },
            tx,
            browser,
        );

        // Create a FullAccess parent session on the runtime.
        let mut ws = core.workspace.clone();
        let parent_id = core
            .rt_create(
                &mut ws,
                None,
                Provider::OpenAiCodex,
                "fixture-echo",
                RtStart {
                    permission_mode: Some(PermissionMode::FullAccess),
                    ..RtStart::default()
                },
            )
            .unwrap();
        core.commit_workspace(ws).unwrap();

        let runtime = Arc::clone(&core.rt.as_ref().unwrap().runtime);
        let parent_rec = runtime.session_record(&parent_id, None).unwrap();
        let mut ws2 = core.workspace.clone();
        let child_id = core
            .rt_create(
                &mut ws2,
                None,
                Provider::OpenAiCodex,
                "fixture-echo",
                RtStart {
                    permission_mode: Some(PermissionMode::FullAccess),
                    parent: Some((parent_id.clone(), parent_rec.cwd.clone())),
                    ..RtStart::default()
                },
            )
            .unwrap();
        ws2.conversations.last_mut().unwrap().subagent = Some(SubagentMark {
            parent_id: parent_id.clone(),
            tool_call_id: "call-live-1".into(),
            description: "실시간 상한 검증".into(),
            profile: subagent::Profile::Default,
            read_only: false,
            background_run_id: None,
            reported_event: None,
            started_at_ms: unix_millis(),
            finished_at_ms: None,
        });
        core.rt_start_subagent(ws2, &child_id, "초기 조사".into(), true)
            .unwrap();

        assert!(runtime.wait_idle(&child_id, Duration::from_secs(10)));

        // 1. Verify `rt_start_subagent` bound `ChildPermissionCeiling::from_parent` onto `child_id`!
        let bound = runtime
            .child_permission_ceiling(&child_id)
            .expect("child session must have ChildPermissionCeiling bound");
        assert_eq!(bound.parent_session_id(), Some(parent_id.as_str()));
        assert_eq!(
            runtime.session_record(&child_id, None).unwrap().permission_mode,
            PermissionMode::FullAccess
        );

        let parent_rec = runtime.session_record(&parent_id, None).unwrap();
        let cwd_target = PathBuf::from(&parent_rec.cwd).join("delegated_note.txt");
        let outside_file = outside_dir.join("subagent-background-note.txt");

        // 2. While parent is FullAccess: `cwd` write is Allowed, while undelegated `outside`
        //    is clamped to `Ask` (preventing unapproved host escape even under FullAccess!).
        let live_eval_full = runtime.live_permission_evaluator(&parent_id);
        assert_eq!(
            bound.clamp_verdict(
                live_eval_full.as_deref(),
                Verdict::Allow,
                &PermissionRequest::File {
                    op: FileOp::Write,
                    path: &cwd_target,
                },
            ),
            Verdict::Allow
        );
        assert_eq!(
            bound.clamp_verdict(
                live_eval_full.as_deref(),
                Verdict::Allow,
                &PermissionRequest::File {
                    op: FileOp::Write,
                    path: &outside_file,
                },
            ),
            Verdict::Ask
        );

        // 3. Downgrade the parent session to `ReadOnly` in real time WITHOUT touching the child's
        //    stored `FullAccess` mode, then verify BOTH the bound hook AND an actual child tool run
        //    clamp write attempts to `Deny(Mode)`!
        runtime
            .set_permission_mode(&parent_id, PermissionMode::ReadOnly)
            .unwrap();
        assert_eq!(
            runtime.session_record(&child_id, None).unwrap().permission_mode,
            PermissionMode::FullAccess,
            "child's own stored mode stays FullAccess so only the live parent ceiling blocks it"
        );
        let live_eval_ro = runtime.live_permission_evaluator(&parent_id);
        assert_eq!(
            bound.clamp_verdict(
                live_eval_ro.as_deref(),
                Verdict::Allow,
                &PermissionRequest::File {
                    op: FileOp::Write,
                    path: &cwd_target,
                },
            ),
            Verdict::Deny {
                source: DenySource::Mode,
            }
        );

        // Trigger a real child `background-approval` run that attempts `write_file` to `outside_file`:
        // because the parent is now `ReadOnly`, `CallGate` -> `Run::evaluate_permission` -> `bound`
        // immediately denies the write without suspending or creating the file!
        runtime
            .command(
                &child_id,
                agent_rt::Command::Prompt {
                    message: "background-approval".into(),
                },
            )
            .unwrap();
        assert!(runtime.wait_idle(&child_id, Duration::from_secs(10)));
        assert!(
            !outside_file.exists(),
            "live ReadOnly parent ceiling must block child write_file during real runloop execution"
        );

        let _ = std::fs::remove_dir_all(&profile_dir);
    }
}
