//! A wait observes the runs named at registration, even if a sibling is resumed
//! before the rest of the group is ready. All registrations and completions
//! are handled on the shell owner thread.
use super::*;
use agent_rt::{
    clock::CancelToken,
    session::Suspension,
    tools::ToolOutput,
    transcript::{joined_text, SubagentDone},
};

pub(super) struct SubagentGroup {
    pub(super) parent: String,
    cancel: CancelToken,
    answer: SubagentAnswer,
    tasks: Vec<WaitTask>,
}

struct WaitTask {
    id: String,
    run: Option<String>,
    output: Option<ToolOutput>,
}

impl SubagentGroup {
    fn complete(&self) -> bool {
        self.tasks.iter().all(|task| task.output.is_some())
    }

    fn reply(self) {
        let results = self
            .tasks
            .into_iter()
            .map(|task| task.output.expect("finished wait"))
            .collect();
        let _ = self.answer.send(Ok(subagent::waited(results)));
    }
}

impl Core {
    fn child_output(
        &self,
        id: &str,
        status: SessionStatus,
        pending: Option<&Suspension>,
    ) -> Result<ToolOutput, String> {
        let child = self.workspace.conversation(id)?;
        let mark = child.subagent.as_ref().ok_or("Not a subagent.")?;
        let runtime = self.rt_runtime()?;
        let model = format!("{}/{}", child.provider, child.model);
        if let Some(suspension) = pending {
            return Ok(subagent::waiting_approval(
                "wait",
                id,
                &mark.description,
                mark.profile,
                &model,
                suspension,
            ));
        }
        let body = if status == SessionStatus::Errored {
            runtime.summary(id).map_err(rt_error)?.error
        } else {
            runtime
                .last_answer(id, child.session_dir.as_deref())
                .map_err(rt_error)?
        };
        Ok(subagent::result(
            "wait",
            id,
            &mark.description,
            mark.profile,
            &model,
            subagent::status(status),
            body.as_deref(),
        ))
    }

    pub(super) fn rt_wait_for_subagents(
        &mut self,
        parent: &str,
        ids: Vec<String>,
        cancel: &CancelToken,
        answer: SubagentAnswer,
    ) {
        let mut tasks = Vec::with_capacity(ids.len());
        let mut receipts = Vec::new();
        let prepared = (|| {
            for id in ids {
                const MISSING: &str = "No subagent with this task id belongs to this conversation.";
                let child = self.workspace.conversation(&id).map_err(|_| MISSING)?;
                let mark = child
                    .subagent
                    .as_ref()
                    .filter(|mark| mark.parent_id == parent)
                    .ok_or(MISSING)?;
                let runtime = self.rt_session(&id)?;
                let summary = runtime.summary(&id).map_err(rt_error)?;
                let pending = summary
                    .suspension
                    .as_ref()
                    .and_then(|s| s["id"].as_str())
                    .and_then(|key| runtime.pending_child_approval(&id, key));
                let output = if let Some((_, s)) = pending {
                    receipts.push((id.clone(), s.id.clone()));
                    Some(self.child_output(&id, SessionStatus::Suspended, Some(&s))?)
                } else if summary.status.is_terminal() {
                    if let Some(run) = &mark.background_run_id {
                        receipts.push((id.clone(), run.clone()));
                    }
                    Some(self.child_output(&id, summary.status, None)?)
                } else {
                    None
                };
                tasks.push(WaitTask {
                    id,
                    run: summary.run_id,
                    output,
                });
            }
            Ok::<_, String>(())
        })();
        if let Err(error) = prepared {
            let _ = answer.send(Err(error));
            return;
        }
        if !receipts.is_empty() {
            if let Err(error) = self.rt_runtime().and_then(|runtime| {
                runtime
                    .claim_subagent_events(parent, &receipts)
                    .map_err(rt_error)
            }) {
                let _ = answer.send(Err(error));
                return;
            }
            for (id, key) in receipts {
                self.record_subagent_receipt(&id, &key);
            }
            if let Err(error) = self.flush_workspace() {
                let _ = answer.send(Err(error));
                return;
            }
        }
        let group = SubagentGroup {
            parent: parent.to_owned(),
            cancel: cancel.clone(),
            answer,
            tasks,
        };
        if group.complete() {
            group.reply();
        } else {
            self.subagent_groups.push(group);
        }
    }

    fn record_subagent_receipt(&mut self, id: &str, key: &str) {
        if let Some(mark) = self
            .workspace
            .conversations
            .iter_mut()
            .find(|child| child.id == id)
            .and_then(|child| child.subagent.as_mut())
            .filter(|mark| mark.background_run_id.is_some())
        {
            mark.reported_event = Some(key.to_owned());
            self.workspace_dirty = true;
        }
    }

    /// Recover the gap between a child saving its terminal status and the host
    /// saving the parent's notification. A replayed wait claims pending events
    /// before its run builds the next model request.
    pub(super) fn rt_restore_subagent_results(&mut self, children: Vec<String>) {
        if self.closing {
            return;
        }
        for id in children {
            let Some(rt) = &self.rt else { return };
            let Ok(child) = self.workspace.conversation(&id) else {
                continue;
            };
            let Some(mark) = &child.subagent else {
                continue;
            };
            let Some(run) = mark
                .background_run_id
                .clone()
                .filter(|run| Some(run) != mark.reported_event.as_ref())
            else {
                continue;
            };
            let Ok(parent) = self.workspace.conversation(&mark.parent_id) else {
                continue;
            };
            if parent.archived
                || !parent.is_v1()
                || provider_from_key(&parent.provider) == Provider::ClaudeCode
            {
                continue;
            }
            let Some(record) = rt
                .runtime
                .session_record(&parent.id, parent.session_dir.as_deref())
            else {
                continue;
            };
            let Some(status) = rt
                .runtime
                .session_record(&id, child.session_dir.as_deref())
                .map(|r| r.status)
            else {
                continue;
            };
            if !status.is_terminal() {
                continue;
            }
            if record.status == SessionStatus::Idle {
                let settings = self.rt_configure_settings(
                    &rt.runtime,
                    &self.workspace,
                    parent,
                    &record.model.id,
                );
                if let Err(error) = rt.runtime.configure(&parent.id, record.model, settings) {
                    self.state.error = rt_error(error);
                    continue;
                }
            }
            self.rt_publish_child_result(&id, &run, status, None);
        }
    }

    pub(super) fn rt_wake_subagent_parents(&mut self) {
        if self.closing {
            return;
        }
        let Some(rt) = &self.rt else { return };
        self.subagent_wakes.retain(|id| {
            self.workspace.conversation(id).is_ok_and(|c| !c.archived)
                && matches!(
                    rt.runtime.start_pending_subagent_events(id),
                    Err(RuntimeError::RunLimit)
                )
        });
    }

    /// A direct spawn/resume/approval and any simultaneous group waits may
    /// all observe the same result. Only unclaimed background results wake the parent.
    pub(super) fn rt_publish_child_result(
        &mut self,
        id: &str,
        run: &str,
        status: SessionStatus,
        pending: Option<&Suspension>,
    ) {
        let output = self.child_output(id, status, pending);
        let mut claimed = false;
        if self
            .subagent_waiters
            .get(id)
            .is_some_and(|w| w.run_id == run)
        {
            let w = self.subagent_waiters.remove(id).expect("matched waiter");
            let direct = output.clone().map(|mut result| {
                result.details["action"] = serde_json::json!(w.action);
                result
            });
            claimed = w.answer.send(direct).is_ok() && output.is_ok();
        }
        let mut still_waiting = Vec::new();
        for mut group in self.subagent_groups.drain(..) {
            if group.cancel.is_cancelled() {
                continue;
            }
            if let Some(task) = group.tasks.iter_mut().find(|task| {
                task.id == id && task.run.as_deref() == Some(run) && task.output.is_none()
            }) {
                match &output {
                    Ok(result) => {
                        task.output = Some(result.clone());
                        claimed = true;
                    }
                    Err(error) => {
                        let _ = group.answer.send(Err(error.clone()));
                        continue;
                    }
                }
            }
            if group.complete() {
                group.reply();
            } else {
                still_waiting.push(group);
            }
        }
        self.subagent_groups = still_waiting;
        let key = pending.map_or(run, |s| s.id.as_str());
        let Some(mark) = self
            .workspace
            .conversation(id)
            .ok()
            .and_then(|c| c.subagent.as_ref())
            .filter(|m| {
                m.background_run_id.as_deref() == Some(run)
                    && m.reported_event.as_deref() != Some(key)
                    && m.reported_event.as_deref() != Some(run)
            })
        else {
            return;
        };
        if !claimed {
            let parent = mark.parent_id.clone();
            if self.closing
                || !self
                    .workspace
                    .conversation(&parent)
                    .is_ok_and(|c| !c.archived)
            {
                return;
            }
            let status = subagent::status(status);
            let mark = SubagentDone {
                task_id: id.to_owned(),
                description: mark.description.clone(),
                status: status.to_owned(),
            };
            // IDs and status are generated internally. Escape closing tags in child text.
            let output = match output {
                Ok(output) => output,
                Err(error) => {
                    self.state.error = error;
                    return;
                }
            };
            let mut body = joined_text(&output.content);
            for (at, _) in body.to_ascii_lowercase().rmatch_indices("</subagent_done") {
                body.insert(at + 1, ' ');
            }
            let text = format!(
                "<subagent_done task_id=\"{id}\" status=\"{status}\">\n{body}\n</subagent_done>"
            );
            let Some(rt) = &self.rt else { return };
            match rt.runtime.deliver_subagent_event(&parent, key, mark, text) {
                Ok(()) => {}
                // The event was stored before the attempt to start the parent.
                Err(RuntimeError::RunLimit) => {
                    self.subagent_wakes.insert(parent);
                }
                Err(error) => {
                    self.state.error = rt_error(error);
                    return;
                }
            }
        }
        self.record_subagent_receipt(id, key);
        let _ = self.flush_workspace();
    }
}
