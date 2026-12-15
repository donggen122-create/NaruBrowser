//! Moves legacy conversations to runtime sessions and retains recovery state.

use super::*;

impl Core {
    /// `ai_migration_retry` (docs/CEF_CUTOVER.md, 3.4 and 3.5): moves the
    /// conversations that are still in the old shape, or the one that is
    /// named, into session folders of the new agent runtime. The command
    /// is answered when the move has begun; `ai.migration` says how far it
    /// is and how it ended.
    ///
    /// The backup, the session folders and their check are the work of a
    /// thread of its own. The workspace stays with the owner thread: the
    /// worker gets a copy, and when it is done the owner thread takes the
    /// messages out of the conversations that are still what was copied,
    /// in one save ([`Self::migration_prepared`]). Until then nothing
    /// changes the workspace: `ai.workspace.ready` is false, which every
    /// command that would change it looks at and which locks the composer
    /// of a screen, and nothing starts by itself ([`Self::engaged`]).
    /// The conversations of the old structure are moved when the application
    /// starts (docs/CEF_CUTOVER.md, 3.4 and T8): after the workspace was
    /// read and what version 0.8 left was taken in, and not when the old
    /// structure was asked for with `NARU_AGENT_LEGACY=1`. A start that
    /// cannot begin the move leaves every conversation as it is; the
    /// settings have "남은 대화 모두 옮기기" for it. What could not be moved is
    /// tried again at every start: nothing is lost by that, and a folder
    /// that was in the way may be gone by then.
    pub(super) fn migrate_at_start(&mut self) {
        if !self.rt.as_ref().is_some_and(|rt| rt.enabled) {
            return;
        }
        // Nothing the user did asked for this: what it cannot do is not an
        // error of theirs.
        let error = std::mem::take(&mut self.state.error);
        let _ = self.migration_retry(None);
        self.state.error = error;
    }

    pub(super) fn migration_retry(&mut self, id: Option<&str>) -> Result<(), String> {
        if self.closing {
            return Err(SHUTTING_DOWN.into());
        }
        if self.migration.is_some() {
            return Err(MIGRATION_RUNNING.into());
        }
        self.require_workspace()?;
        // An answer that is being written is a message of a conversation
        // of the old shape that is not whole yet.
        if self.engaged() {
            return Err(MIGRATION_BUSY.into());
        }
        let rt = self.rt.as_ref().ok_or(RT_UNAVAILABLE)?;
        let permission_mode = rt.runtime.agent_settings().default_permission_mode;
        let sender = rt
            .sender
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if let Some(id) = id {
            let conversation = self
                .workspace
                .conversations
                .iter()
                .find(|conversation| conversation.id == id)
                .ok_or("대화를 찾을 수 없습니다.")?;
            if conversation.is_v1() {
                return Err(MIGRATION_MOVED.into());
            }
        }
        let total = ai_migrate::plan(&self.workspace, id).conversations.len();
        if total == 0 {
            self.state.error.clear();
            return Ok(());
        }
        // The backup is a copy of the file, and the worker compares the
        // file with its copy of the workspace: the file has to be the
        // workspace in memory.
        self.flush_workspace()?;
        let snapshot = self.workspace.clone();
        let data_dir = self.data_dir.clone();
        let only = id.map(str::to_owned);
        let queue = self.migration_queue();
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicUsize::new(0));
        let pending = Arc::new(AtomicBool::new(false));
        let (stopped, finished, announced) = (stop.clone(), done.clone(), pending.clone());
        let spawned = std::thread::Builder::new()
            .name("naru-ai-migration".into())
            .spawn(move || {
                let work = std::panic::AssertUnwindSafe(|| {
                    let options = ai_migrate::Options {
                        data_dir: &data_dir,
                        clock: &agent_rt::clock::SystemClock,
                        ids: &agent_rt::clock::UuidIds,
                        permission_mode,
                        only: only.as_deref(),
                        queue: &queue,
                    };
                    let progress = |count: usize, _total: usize| {
                        finished.store(count, Ordering::Release);
                        // One message for every burst of conversations.
                        if !announced.swap(true, Ordering::AcqRel) {
                            let _ = sender.send(Message::MigrationProgress);
                        }
                    };
                    let stop = || stopped.load(Ordering::Acquire);
                    ai_migrate::prepare(&options, snapshot, &progress, &stop)
                });
                // The owner thread is told in every case: it waits for
                // this to open the workspace again.
                let prepared = std::panic::catch_unwind(work).ok();
                let _ = sender.send(Message::MigrationPrepared);
                prepared
            });
        match spawned {
            Ok(worker) => {
                self.migration = Some(MigrationRun {
                    worker,
                    stop,
                    done,
                    total,
                    pending,
                });
                self.state.workspace.ready = false;
                self.state.workspace.error = MIGRATING.into();
                self.state.error.clear();
                Ok(())
            }
            Err(error) => Err(format!("대화를 옮기는 작업을 시작하지 못했습니다: {error}")),
        }
    }

    /// What waits in the queue of the old structure, for the record of a
    /// move: the queue itself is not moved (docs/CEF_CUTOVER.md, 3.3).
    fn migration_queue(&self) -> Vec<ai_migrate::QueueItem> {
        self.queue
            .items()
            .iter()
            .map(|item| ai_migrate::QueueItem {
                conversation_id: item.conversation_id.clone(),
                title: self
                    .workspace
                    .conversations
                    .iter()
                    .find(|conversation| conversation.id == item.conversation_id)
                    .map(|conversation| conversation.title.clone())
                    .unwrap_or_default(),
                prompt: item.prompt.clone(),
            })
            .collect()
    }

    /// The worker of the move reported how far it is. From here on another
    /// message is sent for what it reports next.
    pub(super) fn migration_progress(&mut self) {
        if let Some(run) = &self.migration {
            run.pending.store(false, Ordering::Release);
        }
    }

    /// The worker of the move has ended, or the application is closing
    /// and waits for it here. What it prepared is committed
    /// (docs/CEF_CUTOVER.md, 3.4, step 4): the conversations whose session
    /// folder passed its check lose their messages and name the folder, in
    /// one save of `workspace.json`. Before that save every one of them is
    /// whole in the old shape, after it whole in its session folder. A
    /// conversation that is not what the worker copied any more is left as
    /// it is. Then the move is recorded and the state follows.
    pub(super) fn migration_prepared(&mut self) {
        let Some(run) = self.migration.take() else {
            return;
        };
        // The workspace is the owner thread's again.
        self.state.workspace.ready = true;
        self.state.workspace.error.clear();
        let Some(mut prepared) = run.worker.join().ok().flatten() else {
            // Nothing was committed: every conversation is as it was.
            self.state.error = MIGRATION_BROKE.into();
            return;
        };
        // The commit point.
        match ai_migrate::commit(&self.data_dir, &mut self.workspace, &mut prepared) {
            // The whole workspace was saved with it.
            Ok(true) => self.workspace_dirty = false,
            Ok(false) => {}
            Err(error) => self.state.workspace.error = error,
        }
        let report = ai_migrate::finish(&agent_rt::clock::SystemClock, &self.workspace, prepared);
        if let Some(error) = &report.state_error {
            // The shell core has no log of its own; see
            // `prune_routine_runs`.
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "naru: {error}");
        }
        self.migration_report = Some(report.state);
        self.refresh_migration_backup();
        // The runtime learns of the session folders that were made and of
        // the ones that were moved away.
        if let Some(rt) = &self.rt {
            rt.runtime.forget_unread_sessions();
        }
        for id in &report.moved {
            self.search_texts.remove(id);
        }
        self.restore_conversation();
        self.refresh_workspace_view();
    }

    pub(super) fn refresh_migration_backup(&mut self) {
        let backup = ai_migrate::backup_path(&ai_migrate::account_root(&self.data_dir));
        self.migration_backup = backup
            .is_file()
            .then(|| backup.to_string_lossy().into_owned());
    }

    /// `ai.migration`: nothing as long as no conversation was ever moved
    /// in this profile.
    pub(super) fn migration_view(&self) -> Option<MigrationUi> {
        if self.migration.is_none() && self.migration_report.is_none() {
            return None;
        }
        let report = self.migration_report.clone().unwrap_or_default();
        let failed: Vec<ai_migrate::Failure> = report
            .failed
            .into_iter()
            .filter(|failure| self.unmoved.contains(&failure.id))
            .collect();
        let (status, done, total) = match &self.migration {
            Some(run) => (
                ai_migrate::Status::Running,
                run.done.load(Ordering::Acquire).min(run.total),
                run.total,
            ),
            None => {
                let tried = report.migrated + failed.len();
                let status = match report.status {
                    // A move whose end was not recorded is not going on:
                    // the application closed in it. What it left is moved
                    // by the next one.
                    ai_migrate::Status::Running => ai_migrate::Status::None,
                    // What could not be moved then is gone or moved since.
                    ai_migrate::Status::DoneWithErrors if failed.is_empty() => {
                        ai_migrate::Status::Done
                    }
                    status => status,
                };
                (status, tried, tried)
            }
        };
        Some(MigrationUi {
            status,
            done,
            total,
            migrated: report.migrated,
            failed,
            queue_items: report.queue_items,
            backup: self.migration_backup.clone(),
        })
    }
}
