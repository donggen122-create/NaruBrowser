//! Agent runtime completion and recovery of running or parked sessions.

use super::*;

impl Core {
    /// Runs of the runtime reported something. From here on another
    /// message is sent for what they report next.
    pub(super) fn rt_changed(&mut self) {
        if self.state.side_chat_revision != 0 {
            self.bump_side_chat();
        }
        if let Some(rt) = &self.rt {
            rt.pending.store(false, Ordering::Release);
        }
    }

    pub(super) fn rt_stop_session(
        &mut self,
        id: &str,
        command: agent_rt::Command,
    ) -> Result<(), String> {
        let runtime = self.rt_session(id)?;
        let stopped = runtime.command(id, command.clone()).map_err(rt_error)?;
        self.rt_stop_subagents(id, &command);
        if stopped == agent_rt::Accepted::NotRunning {
            if let Some(run) = self.rt_waiting_routine(id) {
                let summary = self.rt_runtime()?.summary(id).map_err(rt_error)?;
                self.rt_routine_ended(run, summary.status, summary.error);
            }
        }
        Ok(())
    }

    /// Restores attention first, then lets the runtime apply the usual restart policy.
    pub(super) fn rt_restore_runs(&mut self, resume: bool) {
        let mut unfinished = Vec::new();
        let mut suspended = Vec::new();
        let Some(rt) = &self.rt else {
            return;
        };
        let runtime = &rt.runtime;
        let mut recovered_children = Vec::new();
        let restore_children = resume && runtime.agent_settings().resume_after_restart;
        let now = unix_millis();
        for conversation in self
            .workspace
            .conversations
            .iter_mut()
            .filter(|item| item.is_v1())
        {
            let id = conversation.id.as_str();
            let folder = conversation.session_dir.as_deref();
            let Some(record) = runtime.session_record(id, folder) else {
                continue;
            };
            if let Some(mark) = &conversation.subagent {
                if restore_children
                    && mark.background_run_id.is_some()
                    && mark.background_run_id != mark.reported_event
                    && now.saturating_sub(mark.finished_at_ms.unwrap_or(mark.started_at_ms))
                        <= agent_rt::session::RESUME_WINDOW_MS as u64
                {
                    recovered_children.push(id.to_owned());
                }
                if !record.status.is_terminal() {
                    // Opening a stale running session persists its interrupted status.
                    let _ = runtime.open_session(id, folder);
                    if record.status == SessionStatus::Suspended {
                        let _ = runtime.command(id, agent_rt::Command::Interrupt);
                    }
                }
                if mark.finished_at_ms.is_none() {
                    if let Some(mark) = &mut conversation.subagent {
                        mark.finished_at_ms = Some(unix_millis());
                    }
                    self.workspace_dirty = true;
                }
                continue;
            }
            if restore_children
                && !conversation.archived
                && provider_from_key(&conversation.provider) != Provider::ClaudeCode
                && runtime.has_recent_subagent_wake(&record)
            {
                self.subagent_wakes.insert(id.to_owned());
            }
            let forwarded = record.status == SessionStatus::Suspended
                && record.suspension.as_ref().is_some_and(|s| {
                    s.kind == agent_rt::SuspensionKind::Approval
                        && s.request.get("subagent").is_some()
                });
            if forwarded {
                // Startup interrupts the child, so this card no longer has a recipient.
                let _ = runtime.open_session(id, folder);
                let _ = runtime.command(id, agent_rt::Command::Interrupt);
            } else if record.status == SessionStatus::Suspended && !conversation.archived {
                let _ = runtime.open_session(id, folder);
            }
            let Some(routine) = record
                .routine_id
                .as_deref()
                .and_then(|id| self.routines.get(id))
            else {
                continue;
            };
            let previous = routine
                .history
                .iter()
                .find(|run| run.conversation_id.as_deref() == Some(id));
            let was_waiting = previous.is_some_and(|run| run.status == RunStatus::Waiting);
            // A later turn in a conversation the user picked up is their own.
            // An open first turn can also have a provisional history entry.
            if !was_waiting
                && (record.status.is_terminal()
                    || (!forwarded
                        && previous.is_some()
                        && record.status == SessionStatus::Suspended)
                    || runtime
                        .session_use(id, folder)
                        .is_ok_and(|used| used.turns > 1))
            {
                continue;
            }
            let run = RoutineRun {
                id: routine.id.clone(),
                name: routine.name.clone(),
                notifications: routine.notifications,
                home: routine.home.clone(),
                started_at_ms: previous.map_or(conversation.created_at, |run| run.started_at_ms),
                conversation_id: Some(conversation.id.clone()),
                error: String::new(),
            };
            if record.status == SessionStatus::Suspended && !forwarded {
                if !was_waiting {
                    suspended.push(run);
                }
            } else {
                unfinished.push((run, folder.map(str::to_owned), record.status));
            }
        }
        for run in suspended {
            self.rt_record_waiting(run);
        }
        let Some(rt) = &self.rt else {
            return;
        };
        let runtime = &rt.runtime;
        let resumed = if resume {
            runtime.resume_after_restart(&|id| {
                let conversation = self.workspace.conversations.iter().find(|item| {
                    item.id == id
                        && item.is_v1()
                        && !item.archived
                        && item.subagent.is_none()
                        && provider_from_key(&item.provider) != Provider::ClaudeCode
                })?;
                let is_routine_run = unfinished
                    .iter()
                    .any(|(run, _, _)| run.conversation_id.as_deref() == Some(id));
                Some(if is_routine_run {
                    let record = runtime.session_record(id, conversation.session_dir.as_deref())?;
                    self.rt_run_settings(runtime, conversation, &record)
                } else {
                    rt_settings(
                        &self.workspace,
                        conversation,
                        &self.memory,
                        &self.project_files,
                        self.rt_model_info(&conversation.model),
                    )
                })
            })
        } else {
            Vec::new()
        };
        let reconciled = runtime.reconcile_pending_executions();
        if !reconciled.is_empty() {
            eprintln!(
                "reconciled {} pending executions after restart: {:?}",
                reconciled.len(),
                reconciled
            );
        }
        unfinished.sort_by_key(|(run, _, _)| run.started_at_ms);
        let mut ended = Vec::new();
        for (run, folder, original) in unfinished {
            let Some(id) = run.conversation_id.as_deref() else {
                continue;
            };
            if resumed.iter().any(|resumed| resumed == id) {
                self.resumed_routine_runs.push_back(run);
            } else {
                let summary = runtime
                    .open_session(id, folder.as_deref())
                    .and_then(|_| runtime.summary(id))
                    .ok();
                let fallback = if original.is_terminal() {
                    original
                } else {
                    SessionStatus::Interrupted
                };
                let (status, error) =
                    summary.map_or((fallback, None), |summary| (summary.status, summary.error));
                ended.push((run, status, error));
            }
        }
        self.routine_run = self.resumed_routine_runs.pop_front();
        let _ = self.flush_workspace();
        for (run, status, error) in ended {
            self.rt_routine_ended(run, status, error);
        }
        self.rt_restore_subagent_results(recovered_children);
    }

    pub(super) fn rt_shutdown_routines(&mut self) {
        let Some(rt) = &self.rt else { return };
        // The owner stops reading events during shutdown. Inspect the final
        // session state after joining the workers, including parked runs.
        rt.runtime.shutdown();
        let mut ids: Vec<_> = self
            .routines
            .items()
            .iter()
            .flat_map(|routine| &routine.history)
            .filter(|run| run.status == RunStatus::Waiting)
            .filter_map(|run| run.conversation_id.clone())
            .collect();
        for run in self.routine_run.iter().chain(&self.resumed_routine_runs) {
            if let Some(id) = &run.conversation_id {
                if self.rt_folder(id).is_some() && !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
        }
        let outcomes: Vec<_> = ids
            .into_iter()
            .filter_map(|id| {
                let summary = rt.runtime.summary(&id).ok()?;
                Some((id, summary.status, summary.error))
            })
            .collect();
        for (id, status, error) in outcomes {
            if status == SessionStatus::Suspended {
                self.rt_routine_suspended(&id);
            } else if status.is_terminal() {
                if let Some(run) = self
                    .rt_take_active_routine(&id)
                    .or_else(|| self.rt_waiting_routine(&id))
                {
                    self.rt_routine_ended(run, status, error);
                }
            }
        }
    }

    pub(super) fn rt_take_active_routine(&mut self, id: &str) -> Option<RoutineRun> {
        let matches = |run: &RoutineRun| run.conversation_id.as_deref() == Some(id);
        if self.routine_run.as_ref().is_some_and(matches) {
            return std::mem::replace(&mut self.routine_run, self.resumed_routine_runs.pop_front());
        }
        let index = self.resumed_routine_runs.iter().position(matches)?;
        self.resumed_routine_runs.remove(index)
    }

    pub(super) fn rt_waiting_routine(&self, id: &str) -> Option<RoutineRun> {
        self.routines.items().iter().find_map(|routine| {
            let entry = routine.history.iter().find(|run| {
                run.status == RunStatus::Waiting && run.conversation_id.as_deref() == Some(id)
            })?;
            Some(RoutineRun {
                id: routine.id.clone(),
                name: routine.name.clone(),
                notifications: routine.notifications,
                home: routine.home.clone(),
                started_at_ms: entry.started_at_ms,
                conversation_id: entry.conversation_id.clone(),
                error: String::new(),
            })
        })
    }

    pub(super) fn rt_routine_suspended(&mut self, id: &str) {
        if let Some(run) = self.rt_take_active_routine(id) {
            self.rt_record_waiting(run);
        }
    }

    fn rt_record_waiting(&mut self, run: RoutineRun) {
        let zone = self.routine_zone();
        self.routines.record_session_run(
            &run.id,
            Run {
                started_at_ms: run.started_at_ms,
                finished_at_ms: (self.time.wall)().max(run.started_at_ms),
                status: RunStatus::Waiting,
                reason: String::new(),
                conversation_id: run.conversation_id,
                message_id: None,
            },
            zone.effective.as_ref(),
        );
        self.refresh_routines_view(zone);
    }

    /// A run has ended: its conversation was last used now. The run of a
    /// routine ends that run of the routine; any other run is the one that
    /// ended last (docs/CEF_CUTOVER.md, 2.2). A run the closing
    /// application took away from a session that waits for an answer
    /// (`suspended`) has not ended.
    pub(super) fn rt_ended(&mut self, session_id: &str, run_id: &str, status: SessionStatus) {
        if !status.is_terminal() {
            return;
        }
        if self
            .workspace
            .conversation(session_id)
            .is_ok_and(|c| c.side_chat_parent_id.is_some())
        {
            self.bump_side_chat();
            self.rt_wake_subagent_parents();
            self.rt_start_home_queues();
            return;
        }
        if self
            .workspace
            .conversation(session_id)
            .is_ok_and(|conversation| conversation.subagent.is_some())
        {
            self.rt_subagent_ended(session_id, run_id, status);
            self.rt_wake_subagent_parents();
            return;
        }
        self.episode_ended(session_id, run_id, status);
        if status != SessionStatus::Idle {
            self.rt_stop_subagents(session_id, &agent_rt::Command::Interrupt);
        }
        let run = self
            .rt_take_active_routine(session_id)
            .or_else(|| self.retiring_routine_runs.remove(session_id))
            .or_else(|| self.rt_waiting_routine(session_id));
        let routine = run.as_ref().map(|run| run.id.clone());
        if let Some(run) = run {
            let error = self
                .rt
                .as_ref()
                .and_then(|rt| rt.runtime.summary(session_id).ok())
                .and_then(|summary| summary.error);
            self.rt_routine_ended(run, status, error);
        }
        let Some(conversation) = self
            .workspace
            .conversations
            .iter_mut()
            .find(|conversation| conversation.id == session_id)
        else {
            return;
        };
        touch_conversation(conversation);
        if routine.is_none() {
            // The notice of a routine's run is the routine's
            // (`ai.routines.last_finished`).
            self.rt_finished = Some(RtFinished {
                run_id: run_id.to_owned(),
                conversation_id: session_id.to_owned(),
                status: match status {
                    SessionStatus::Idle => TaskStatus::Completed,
                    SessionStatus::Errored => TaskStatus::Failed,
                    _ => TaskStatus::Cancelled,
                },
                finished_at_ms: unix_millis(),
            });
        }
        self.workspace_dirty = true;
        let _ = self.flush_workspace();
        self.refresh_workspace_view();
        if let Some(routine) = routine {
            self.prune_routine_runs(&routine);
        }
        if status == SessionStatus::Idle
            && !self.closing
            && self
                .workspace
                .conversation(session_id)
                .is_ok_and(|c| !c.archived)
        {
            self.subagent_wakes.insert(session_id.to_owned());
        }
        self.rt_wake_subagent_parents();
        self.rt_start_home_queues();
    }
}
