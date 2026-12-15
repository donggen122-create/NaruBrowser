//! Routine configuration, scheduling, and legacy execution.

use super::*;

/// The tool modes a routine may have: nothing that waits for an approval.
pub(super) fn routine_tool_mode(mode: &str) -> Result<ToolMode, String> {
    match mode {
        "off" => Ok(ToolMode::Off),
        "read" => Ok(ToolMode::Read),
        _ => Err(ROUTINE_TOOL_MODE.into()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockAnomaly {
    Normal,
    /// 시스템 절전/동면(Sleep/Hibernate) 복귀: 벽시계 경과가 단조 시계 경과 또는 기대 틱보다 크게 점프
    SleepOrForwardJump { missed_ms: u64 },
    /// NTP 동기화 또는 사용자 수동 설정으로 벽시계가 과거로 역행
    BackwardJump { delta_ms: u64 },
    /// 타임존 오프셋 또는 서머타임(DST) 규칙 변화 감지
    TimezoneOrDstShift,
    /// 절전 복귀와 타임존/DST 변경이 복합 발생
    SleepWithZoneShift { missed_ms: u64 },
}

pub struct RoutineClockGuard {
    pub last_wall_ms: u64,
    pub last_monotonic: std::time::Instant,
    pub last_zone_key: String,
    pub last_utc_offset_sec: i32,
}

impl RoutineClockGuard {
    pub fn new(
        now_wall_ms: u64,
        now_mono: std::time::Instant,
        zone: &dyn crate::local_time::TimeZone,
    ) -> Self {
        let offset = (zone.offset_ms(now_wall_ms as i64) / 1000) as i32;
        Self {
            last_wall_ms: now_wall_ms,
            last_monotonic: now_mono,
            last_zone_key: zone.key(),
            last_utc_offset_sec: offset,
        }
    }

    /// 벽시계 ΔW와 단조시계 ΔM 비교:
    /// - ΔW < 0: BackwardJump (이미 실행된 last_scheduled_at_ms 이하로 재트리거 금지)
    /// - zone.key() 또는 local offset 변동: TimezoneOrDstShift
    /// - ΔW - ΔM > 60_000 ms 또는 ΔW > 120_000 ms (Sleep/Hibernate): SleepOrForwardJump
    /// - 절전과 타임존/DST 변경이 동시 발생: SleepWithZoneShift
    pub fn observe(
        &mut self,
        now_wall_ms: u64,
        now_mono: std::time::Instant,
        zone: &dyn crate::local_time::TimeZone,
    ) -> ClockAnomaly {
        let key = zone.key();
        let offset = (zone.offset_ms(now_wall_ms as i64) / 1000) as i32;
        let zone_changed = self.last_zone_key != key || self.last_utc_offset_sec != offset;

        let delta_mono_ms = now_mono
            .saturating_duration_since(self.last_monotonic)
            .as_millis() as u64;

        let anomaly = if now_wall_ms < self.last_wall_ms {
            let delta_ms = self.last_wall_ms - now_wall_ms;
            ClockAnomaly::BackwardJump { delta_ms }
        } else {
            let delta_wall = now_wall_ms - self.last_wall_ms;
            let is_sleep_or_forward =
                delta_wall.saturating_sub(delta_mono_ms) > 60_000 || delta_wall > 120_000;
            if is_sleep_or_forward && zone_changed {
                ClockAnomaly::SleepWithZoneShift { missed_ms: delta_wall }
            } else if is_sleep_or_forward {
                ClockAnomaly::SleepOrForwardJump { missed_ms: delta_wall }
            } else if zone_changed {
                ClockAnomaly::TimezoneOrDstShift
            } else {
                ClockAnomaly::Normal
            }
        };

        self.last_wall_ms = now_wall_ms;
        self.last_monotonic = now_mono;
        self.last_zone_key = key;
        self.last_utc_offset_sec = offset;

        anomaly
    }
}

fn routine_change_result(verb: &str, routine: &Routine, zone: &dyn TimeZone) -> String {
    let next = routine.next_run_at_ms.map_or_else(
        || "no next run".to_owned(),
        |next| {
            let local = to_local(zone, next as i64);
            let (year, month, day) = civil_from_days(local.div_euclid(DAY_MS));
            let minutes = local.rem_euclid(DAY_MS) / MINUTE_MS;
            // The system key appends configuration data after the Windows zone id.
            let key = zone.key();
            let id = key.split('|').next().unwrap_or_default().trim();
            let timezone = if id.is_empty() {
                zone.name()
            } else {
                id.to_owned()
            };
            format!(
                "next run: {year:04}-{month:02}-{day:02} {:02}:{:02} ({timezone})",
                minutes / 60,
                minutes % 60,
            )
        },
    );
    format!("{verb} routine {} ({}). {next}.", routine.id, routine.name)
}

impl Core {
    pub(super) fn routine_timezone(&self) -> Option<String> {
        self.rt
            .as_ref()
            .and_then(|rt| rt.runtime.routine_timezone())
    }

    pub(super) fn routine_zone(&self) -> RoutineZone {
        // A test can replace the time zone independently of its wall clock.
        if let Some(zone) = &self.time.zone_override {
            return RoutineZone {
                effective: zone(),
                follows_system: true,
                missing: None,
            };
        }
        let selected = self.routine_timezone();
        if let Some(zone) = selected.as_deref().and_then(SystemZone::named) {
            return RoutineZone {
                effective: Box::new(zone),
                follows_system: false,
                missing: None,
            };
        }
        RoutineZone {
            effective: Box::new(SystemZone::current()),
            follows_system: true,
            missing: selected,
        }
    }

    /// Rebuilds `ai.routines` when the routines or their time zone change.
    pub(super) fn refresh_routines_view(&mut self, zone: RoutineZone) {
        self.state.routines = RoutinesUi {
            timezone_follows_system: zone.follows_system,
            timezone_missing: zone.missing,
            ..self.routines.view(zone.effective.as_ref())
        };
        self.fill_routine_projects();
    }

    /// Says what the project of each routine is now: its name, or that it is
    /// put away or gone. Only for the page; the routine keeps its project id
    /// and runs as before either way.
    pub(super) fn fill_routine_projects(&mut self) {
        let (workspace, archive) = (&self.workspace, &self.project_archive);
        for item in &mut self.state.routines.items {
            item.project = item.project_id.as_deref().map(|id| {
                match workspace.projects.iter().find(|project| project.id == id) {
                    None => RoutineProject {
                        id: id.to_owned(),
                        name: None,
                        state: "missing",
                    },
                    Some(project) => RoutineProject {
                        id: id.to_owned(),
                        name: Some(project.name.clone()),
                        state: if archive.archived_at(id).is_some() {
                            "archived"
                        } else {
                            "active"
                        },
                    },
                }
            });
        }
    }

    /// A project the user may file a routine under: one of the workspace
    /// that is not put away.
    pub(super) fn routine_project_choice(&self, id: &str) -> Result<(), String> {
        self.require_workspace()?;
        if !self
            .workspace
            .projects
            .iter()
            .any(|project| project.id == id)
        {
            return Err("프로젝트를 찾을 수 없습니다.".into());
        }
        self.project_archive.allow_new_assignment(Some(id))
    }

    /// A project the routine may stamp on a run conversation: one of the
    /// workspace that is not put away.
    pub(super) fn active_project(&self, workspace: &Workspace, id: &str) -> bool {
        workspace.projects.iter().any(|project| project.id == id)
            && self.project_archive.archived_at(id).is_none()
    }

    /// The project the task list files a run conversation under: the one
    /// stamped on it when it was made (`Conversation::routine_project_id`),
    /// never the routine's project of today, so a move or a clear of the
    /// routine leaves the runs already made where they were. It is for the
    /// list only: the conversation stays in no project, so what the run is
    /// told, the limit of the conversations and [`Self::untouched_run`] stay
    /// as they were. A run without a stamp, a conversation the user put in a
    /// project themselves (that project wins), a home and a project that is
    /// put away or gone give `None`.
    pub(super) fn routine_run_project(&self, conversation: &Conversation) -> Option<String> {
        let project = conversation.routine_project_id.as_deref()?;
        (conversation.project_id.is_none()
            && conversation.routine_home.is_none()
            && self.active_project(&self.workspace, project))
        .then(|| project.to_owned())
    }

    /// A routine command. Routines are managed while a response is running
    /// too.
    pub(super) fn routine_command<T>(
        &mut self,
        edit: impl FnOnce(&mut Routines, u64, &dyn TimeZone) -> Result<T, String>,
    ) -> Result<T, String> {
        let now = (self.time.wall)();
        let zone = self.routine_zone();
        self.routines.observe(now, zone.effective.as_ref());
        let result = edit(&mut self.routines, now, zone.effective.as_ref());
        // A failed save leaves its message in the view.
        self.refresh_routines_view(zone);
        let result = result?;
        self.state.error.clear();
        Ok(result)
    }

    pub(super) fn rt_homes_enabled(&self) -> bool {
        self.rt.as_ref().is_some_and(|rt| rt.enabled)
    }

    pub(super) fn routine_home_archived(&self, id: &str) -> bool {
        self.rt_homes_enabled()
            && self
                .routines
                .get(id)
                .and_then(|routine| routine.home.as_deref())
                .and_then(|home| self.workspace.conversation(home).ok())
                .is_some_and(|home| home.archived)
    }

    pub(super) fn update_routine(
        &mut self,
        id: &str,
        patch: routines::Patch,
    ) -> Result<(), String> {
        let paused = patch.paused;
        let pause_changed = paused.is_some_and(|paused| {
            self.routines
                .get(id)
                .is_some_and(|routine| routine.paused != paused)
        });
        let mut previous = None;
        if self.rt_homes_enabled() {
            if let Some((routine, home, name)) = self.routines.get(id).and_then(|routine| {
                Some((
                    routine,
                    self.workspace.conversation(routine.home.as_deref()?).ok()?,
                    patch.name.as_deref()?,
                ))
            }) {
                if home.routine_home.as_deref() == Some(id) {
                    let name = routines::clean_name(name)?;
                    if name != routine.name {
                        let home = home.id.clone();
                        previous = Some(self.workspace.clone());
                        self.change_workspace(|workspace| {
                            workspace.rename_conversation(&home, &name)
                        })?;
                    }
                }
            }
        }
        let result = self.routine_command(|store, now, zone| store.update(id, patch, now, zone));
        if result.is_err() {
            if let Some(previous) = previous {
                self.commit_workspace(previous)?;
            }
        }
        result?;
        if let Some(paused) = paused {
            self.after_routine_pause(id, paused, pause_changed)?;
        }
        Ok(())
    }

    pub(super) fn after_routine_pause(
        &mut self,
        id: &str,
        paused: bool,
        changed: bool,
    ) -> Result<(), String> {
        if self.rt_homes_enabled() {
            let Some(routine) = self.routines.get(id) else {
                return Err("루틴을 찾을 수 없습니다.".into());
            };
            if paused {
                let routine = routine.clone();
                if changed {
                    self.routines.cancel_request(id);
                    self.rt_cancel_routine(&routine);
                }
                // A previous pause can have committed before this cleanup failed.
                self.rt_clear_routine_notifications(&routine)?;
            } else if let Some(home) = routine.home.as_ref().filter(|_| changed) {
                self.rt_start_home_queue(home);
            }
        }
        Ok(())
    }

    pub(super) fn delete_routine(&mut self, id: &str) -> Result<(), String> {
        let routine = self.routines.get(id).cloned();
        let mut previous = None;
        if self.rt_homes_enabled() {
            if let Some(routine) = &routine {
                self.rt_clear_routine_notifications(routine)?;
                if let Some(home) = routine.home.as_deref() {
                    if self
                        .workspace
                        .conversation(home)
                        .is_ok_and(|home| home.routine_home.as_deref() == Some(id))
                    {
                        previous = Some(self.workspace.clone());
                        self.change_workspace(|workspace| {
                            if let Some(home) = workspace
                                .conversations
                                .iter_mut()
                                .find(|item| item.id == home)
                            {
                                home.routine_home = None;
                            }
                            Ok(())
                        })?;
                    }
                }
            }
        }
        if let Err(error) = self.routine_command(|store, _, zone| store.delete(id, zone)) {
            if let Some(previous) = previous {
                self.commit_workspace(previous)?;
            }
            return Err(error);
        }
        if self.rt_homes_enabled() {
            if let Some(routine) = routine {
                self.rt_cancel_routine(&routine);
            }
        }
        Ok(())
    }

    pub(super) fn rt_update_routine(
        &mut self,
        conversation: &str,
        action: RoutineAction,
        change: RoutineChange,
    ) -> Result<String, String> {
        let session = self
            .rt
            .as_ref()
            .filter(|rt| rt.enabled && !self.closing)
            .and_then(|rt| {
                let home = self.workspace.conversation(conversation).ok()?;
                if home.archived || !home.is_v1() {
                    return None;
                }
                rt.runtime
                    .session_record(conversation, home.session_dir.as_deref())
            })
            .filter(|session| session.routine_id.is_none())
            .ok_or("This conversation cannot manage routines.")?;
        change.check_access(session.permission_mode)?;
        let owned = |id: &str| {
            self.routines
                .get(id)
                .filter(|routine| routine.home.as_deref() == Some(conversation))
                .ok_or("Routine not found.")
        };
        let (id, verb) = match change {
            RoutineChange::Create {
                name,
                prompt,
                rule,
                permission_mode,
                notifications,
                paused,
            } => {
                if matches!(action, RoutineAction::Preview) {
                    return Ok(format!("루틴 만들기 · {name} · {}", schedule_title(&rule)));
                }
                let new = NewRoutine {
                    name,
                    prompt,
                    schedule: Schedule::Custom { rule },
                    conversation: ConversationTarget::NEW,
                    home: Some(conversation.to_owned()),
                    // A project is the user's choice, never an agent's.
                    project_id: None,
                    tool_mode: ToolMode::Read,
                    permission_mode: permission_mode.unwrap_or(session.permission_mode),
                    notifications: notifications.unwrap_or(true),
                    paused,
                };
                let id = self.routine_command(|store, now, zone| {
                    store.create(new, &session.model.provider, &session.model.id, now, zone)
                })?;
                (id, "Created")
            }
            RoutineChange::Update { id, patch } => {
                let routine = owned(&id)?;
                if matches!(action, RoutineAction::Preview) {
                    return Ok(format!("루틴 고치기 · {}", routine.name));
                }
                self.update_routine(&id, patch)?;
                (id, "Updated")
            }
            RoutineChange::Delete { id } => {
                let routine = owned(&id)?;
                if matches!(action, RoutineAction::Preview) {
                    return Ok(format!("루틴 지우기 · {}", routine.name));
                }
                let name = routine.name.clone();
                self.delete_routine(&id)?;
                return Ok(format!("Deleted routine {id} ({name})."));
            }
        };
        let zone = self.routine_zone();
        let routine = self
            .routines
            .get(&id)
            .ok_or_else(|| "루틴을 찾을 수 없습니다.".to_string())?;
        Ok(routine_change_result(
            verb,
            routine,
            zone.effective.as_ref(),
        ))
    }

    /// A routine names a conversation that exists.
    pub(super) fn routine_conversation(&self, target: &ConversationTarget) -> Result<(), String> {
        let Some(id) = target.conversation_id() else {
            return Ok(());
        };
        self.require_workspace()?;
        match self.workspace.conversation(id) {
            Ok(conversation) if conversation.subagent.is_some() => Err(SUBAGENT_PAGE_WRITE.into()),
            Ok(conversation) if conversation.side_chat_parent_id.is_some() => {
                Err("곁대화에는 루틴을 연결할 수 없습니다.".into())
            }
            Ok(_) => Ok(()),
            Err(_) => Err(ROUTINE_CONVERSATION_GONE.into()),
        }
    }

    /// Whether a routine has to wait: for what is running, and for the
    /// messages of the queue, which go first.
    pub(super) fn routine_blocked(&self) -> bool {
        self.engaged() || self.queue.waiting()
    }

    /// Nothing new may start by itself: something is running or being
    /// asked for, or the app is closing.
    pub(super) fn engaged(&self) -> bool {
        self.closing
            || self.state.running
            || self.active_request.is_some()
            || self.routine_run.is_some()
            || self.pending_login.is_some()
            // A message of the queue or of a routine would be written to a
            // conversation that is being moved.
            || self.migration.is_some()
    }

    /// Right after the start nobody may have asked for the account status
    /// yet: a due routine asks for it and waits a bounded time, instead of
    /// being skipped for an account that is connected.
    pub(super) fn routine_waits_for_status(&mut self, provider: &str) -> bool {
        if self.ai.is_none() {
            return false;
        }
        let provider = provider_from_key(provider);
        let index = provider_index(provider);
        let connected = self.provider_connected(provider);
        if self.status_known[index] && (!connected || !self.model_cache[index].is_empty()) {
            return false;
        }
        match self.routine_wait {
            None => {
                self.refresh_ai_status();
                self.routine_wait = Some(self.now() + ROUTINE_STATUS_WAIT);
                true
            }
            Some(deadline) => self.now() < deadline,
        }
    }

    pub(super) fn provider_connected(&self, provider: Provider) -> bool {
        self.state
            .providers
            .iter()
            .any(|status| status.provider == provider && status.available && status.connected)
    }

    /// Reads the wall clock and the time zone, and starts the routines that
    /// are due as far as nothing else is running. Returns whether the state
    /// may have changed and, when the run of `watch` was started here, how
    /// that went.
    pub(super) fn run_due_routines(
        &mut self,
        watch: Option<&str>,
    ) -> (bool, Option<Result<(), String>>) {
        let now = (self.time.wall)();
        let zone = self.routine_zone();
        let now_mono = std::time::Instant::now();
        let anomaly = match &mut self.routine_clock_guard {
            Some(existing) => existing.observe(now, now_mono, zone.effective.as_ref()),
            None => {
                self.routine_clock_guard = Some(RoutineClockGuard::new(
                    now,
                    now_mono,
                    zone.effective.as_ref(),
                ));
                ClockAnomaly::Normal
            }
        };
        self.routine_checked_ms = now;
        let mut changed = self.routines.observe(now, zone.effective.as_ref());
        let mut watched = None;
        if self.rt_homes_enabled() {
            let archived: Vec<String> = self
                .routines
                .items()
                .iter()
                .filter(|routine| self.routine_home_archived(&routine.id))
                .map(|routine| routine.id.clone())
                .collect();
            for id in archived {
                self.routines.cancel_request(&id);
                changed |= self
                    .routines
                    .skip_scheduled(&id, now, zone.effective.as_ref());
            }
        }
        while !self.routine_blocked() {
            let Some(due) = self.routines.due(now, zone.effective.as_ref()) else {
                self.routine_wait = None;
                break;
            };
            if matches!(anomaly, ClockAnomaly::BackwardJump { .. }) {
                if let Some(routine) = self.routines.get(&due.id) {
                    if routine.last_scheduled_at_ms.is_some_and(|last| now <= last) {
                        // Clock jumped backwards: do not re-trigger schedule that already ran
                        changed |= self
                            .routines
                            .skip_scheduled(&due.id, now, zone.effective.as_ref());
                        continue;
                    }
                }
            }
            if self.routine_waits_for_status(&due.provider) {
                break;
            }
            self.routine_wait = None;
            changed = true;
            let result = self.start_routine(&due, now, zone.effective.as_ref());
            if watch == Some(due.id.as_str()) {
                watched = Some(result);
            }
        }
        let view = &self.state.routines;
        if changed
            || view.timezone != zone.effective.name()
            || view.timezone_key != zone.effective.key()
            || view.timezone_follows_system != zone.follows_system
            || view.timezone_missing != zone.missing
        {
            self.refresh_routines_view(zone);
            changed = true;
        }
        (changed, watched)
    }

    /// The timer part of the routines: cheap while nothing is due.
    pub(super) fn routine_tick(&mut self) -> bool {
        if self.closing {
            return false;
        }
        let now = (self.time.wall)();
        let fresh = now.abs_diff(self.routine_checked_ms) < ROUTINE_CHECK_MS;
        if fresh && (self.routine_blocked() || !self.routines.has_due(now)) {
            return false;
        }
        self.run_due_routines(None).0
    }

    /// When the routines need the owner thread again.
    pub(super) fn routine_deadline(&self) -> Option<Instant> {
        if self.closing {
            return None;
        }
        let now = (self.time.wall)();
        let sleep = if self.routines.has_due(now) {
            if self.routine_blocked() {
                // Whatever is running wakes the thread when it ends.
                ROUTINE_MAX_SLEEP
            } else if let Some(wait) = self.routine_wait {
                return Some(wait.min(self.now() + ROUTINE_MAX_SLEEP));
            } else {
                Duration::ZERO
            }
        } else {
            Duration::from_millis(self.routines.next_wake_ms(now)?).min(ROUTINE_MAX_SLEEP)
        };
        Some(self.now() + sleep)
    }

    /// Starts the run of a due routine. An error means nothing was sent; it
    /// is recorded as a skipped run.
    pub(super) fn start_routine(
        &mut self,
        due: &Due,
        now: u64,
        zone: &dyn TimeZone,
    ) -> Result<(), String> {
        let Some(routine) = self.routines.begin(due, now, zone) else {
            return Ok(());
        };
        self.routine_run = Some(RoutineRun {
            id: routine.id.clone(),
            name: routine.name.clone(),
            notifications: routine.notifications,
            home: routine.home.clone(),
            started_at_ms: now,
            conversation_id: None,
            error: String::new(),
        });
        let result = self.launch_routine(&routine, zone);
        if let Err(reason) = &result {
            // A message that was sent and failed has already been recorded.
            self.abandon_routine(reason);
        }
        result
    }

    /// The routine's message goes through the `ai_send` path, to its own
    /// conversation: what the user has selected, attached or typed stays as
    /// it is.
    pub(super) fn launch_routine(
        &mut self,
        routine: &Routine,
        zone: &dyn TimeZone,
    ) -> Result<(), String> {
        let webhook_payload = self.pending_webhook_payloads.remove(&routine.id);
        let webhook_ceiling = webhook_payload.is_some();
        let mut webhook_routine;
        let effective_routine = if let Some(payload) = webhook_payload {
            if routine.paused || routine.permission_mode != PermissionMode::ReadOnly {
                return Err(
                    "웹훅 실행 대기 중 루틴 권한 또는 일시 정지 상태가 변경되어 중단되었습니다."
                        .into(),
                );
            }
            webhook_routine = routine.clone();
            webhook_routine.prompt = format!("{}\n\n{payload}", routine.prompt.trim());
            webhook_routine.permission_mode = PermissionMode::ReadOnly;
            &webhook_routine
        } else {
            routine
        };

        // While new conversations run on the new agent runtime, so does
        // every run of a routine (docs/CEF_CUTOVER.md, 2.2).
        if self.rt.as_ref().is_some_and(|rt| rt.enabled) {
            return self.rt_launch_routine(effective_routine, zone, webhook_ceiling);
        }
        if routine.permission_mode != PermissionMode::ReadOnly {
            return Err(RT_UNAVAILABLE.into());
        }
        let provider = provider_from_key(&routine.provider);
        self.require_workspace()?;
        self.ai()?;
        if !self.provider_connected(provider) {
            return Err(ROUTINE_NOT_CONNECTED.into());
        }
        if !self.model_cache[provider_index(provider)]
            .iter()
            .any(|model| model.id == routine.model)
        {
            return Err(ROUTINE_MODEL_GONE.into());
        }
        let tools = routine.tool_mode == ToolMode::Read;
        if tools {
            return Err(AGENT_UNAVAILABLE.into());
        }
        self.routine_conversation(&routine.conversation)?;
        let send = Origin::Routine(RoutineSend {
            mark: RoutineMark {
                id: routine.id.clone(),
                name: routine.name.clone(),
            },
            target: routine.conversation.clone(),
        });
        let (model, prompt) = (routine.model.clone(), routine.prompt.clone());
        self.send_ai(provider, model, prompt, send)
    }

    /// The run could not send its message: it is recorded as skipped.
    pub(super) fn abandon_routine(&mut self, reason: &str) {
        let Some(run) = self.routine_run.take() else {
            return;
        };
        let reason = routines::clean_reason(reason);
        self.close_routine_run(run, RunStatus::Skipped, reason, None, false);
    }

    /// The response of a routine run is over, however it ended.
    pub(super) fn finish_routine_run(&mut self, status: &str) {
        let Some(run) = self.routine_run.take() else {
            return;
        };
        let (status, reason) = match status {
            "complete" => (RunStatus::Completed, String::new()),
            "cancelled" => (RunStatus::Cancelled, String::new()),
            _ if run.error.trim().is_empty() => (RunStatus::Failed, ROUTINE_FAILED.into()),
            _ => (RunStatus::Failed, routines::clean_reason(&run.error)),
        };
        let message_id = run
            .conversation_id
            .as_deref()
            .and_then(|id| {
                self.workspace
                    .conversations
                    .iter()
                    .find(|conversation| conversation.id == id)
            })
            .and_then(|conversation| {
                conversation.messages.iter().rev().find(|message| {
                    message
                        .routine
                        .as_ref()
                        .is_some_and(|mark| mark.id == run.id)
                })
            })
            .map(|message| message.id.clone());
        self.close_routine_run(run, status, reason, message_id, false);
    }

    pub(super) fn close_routine_run(
        &mut self,
        run: RoutineRun,
        status: RunStatus,
        reason: String,
        message_id: Option<String>,
        session_run: bool,
    ) {
        let finished_at_ms = (self.time.wall)().max(run.started_at_ms);
        let zone = self.routine_zone();
        let entry = Run {
            started_at_ms: run.started_at_ms,
            finished_at_ms,
            status,
            reason,
            conversation_id: run.conversation_id.clone(),
            message_id,
        };
        if session_run {
            self.routines
                .record_session_run(&run.id, entry, zone.effective.as_ref());
        } else {
            self.routines
                .record(&run.id, entry, zone.effective.as_ref());
        }
        let notifications = self
            .routines
            .get(&run.id)
            .map_or(run.notifications, |routine| routine.notifications);
        let home_conversation_id = self.rt_homes_enabled().then_some(run.home).flatten();
        let delivered = run
            .conversation_id
            .as_deref()
            .is_some_and(|id| self.routine_notifications_sent.remove(id));
        self.routines.set_last_finished(LastFinished {
            routine_id: run.id,
            name: run.name,
            notifications,
            status,
            finished_at_ms,
            conversation_id: run.conversation_id,
            home_conversation_id,
            delivered,
        });
        self.refresh_routines_view(zone);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_time::TimeZone;
    use std::time::{Duration, Instant};

    struct TestZone {
        key: String,
        name: String,
        offset_ms: i64,
    }

    impl TimeZone for TestZone {
        fn key(&self) -> String {
            self.key.clone()
        }
        fn name(&self) -> String {
            self.name.clone()
        }
        fn offset_ms(&self, _utc_ms: i64) -> i64 {
            self.offset_ms
        }
    }

    #[test]
    fn clock_guard_normal_monotonic_ticks() {
        let zone = TestZone {
            key: "UTC".into(),
            name: "UTC".into(),
            offset_ms: 0,
        };
        let t0_wall = 1_000_000_000;
        let t0_mono = Instant::now();
        let mut guard = RoutineClockGuard::new(t0_wall, t0_mono, &zone);

        // 10 seconds later, normal tick
        let t1_wall = t0_wall + 10_000;
        let t1_mono = t0_mono + Duration::from_millis(10_000);
        let anomaly = guard.observe(t1_wall, t1_mono, &zone);
        assert_eq!(anomaly, ClockAnomaly::Normal);
    }

    #[test]
    fn clock_guard_detects_sleep_or_forward_jump() {
        let zone = TestZone {
            key: "UTC".into(),
            name: "UTC".into(),
            offset_ms: 0,
        };
        let t0_wall = 1_000_000_000;
        let t0_mono = Instant::now();
        let mut guard = RoutineClockGuard::new(t0_wall, t0_mono, &zone);

        // 10 hours (36,000,000 ms) passed in wall time, but monotonic advanced only 500 ms (OS sleep)
        let t1_wall = t0_wall + 36_000_000;
        let t1_mono = t0_mono + Duration::from_millis(500);
        let anomaly = guard.observe(t1_wall, t1_mono, &zone);
        assert_eq!(
            anomaly,
            ClockAnomaly::SleepOrForwardJump {
                missed_ms: 36_000_000
            }
        );
    }

    #[test]
    fn clock_guard_detects_backward_jump() {
        let zone = TestZone {
            key: "UTC".into(),
            name: "UTC".into(),
            offset_ms: 0,
        };
        let t0_wall = 1_000_000_000;
        let t0_mono = Instant::now();
        let mut guard = RoutineClockGuard::new(t0_wall, t0_mono, &zone);

        // NTP rolls back 2 hours (7,200,000 ms)
        let t1_wall = t0_wall - 7_200_000;
        let t1_mono = t0_mono + Duration::from_secs(1);
        let anomaly = guard.observe(t1_wall, t1_mono, &zone);
        assert_eq!(
            anomaly,
            ClockAnomaly::BackwardJump {
                delta_ms: 7_200_000
            }
        );
    }

    #[test]
    fn clock_guard_detects_timezone_or_dst_shift() {
        let zone1 = TestZone {
            key: "Asia/Seoul".into(),
            name: "KST".into(),
            offset_ms: 9 * 3600 * 1000,
        };
        let t0_wall = 1_000_000_000;
        let t0_mono = Instant::now();
        let mut guard = RoutineClockGuard::new(t0_wall, t0_mono, &zone1);

        // User changes timezone to UTC
        let zone2 = TestZone {
            key: "UTC".into(),
            name: "UTC".into(),
            offset_ms: 0,
        };
        let t1_wall = t0_wall + 1000;
        let t1_mono = t0_mono + Duration::from_secs(1);
        let anomaly = guard.observe(t1_wall, t1_mono, &zone2);
        assert_eq!(anomaly, ClockAnomaly::TimezoneOrDstShift);
    }

    #[test]
    fn routine_sleep_coalesce_single_catch_up() {
        use crate::agent_rt::PermissionMode;
        use crate::routines::{
            ConversationTarget, NewRoutine, Schedule, ToolMode,
        };

        let zone = TestZone {
            key: "UTC".into(),
            name: "UTC".into(),
            offset_ms: 0,
        };
        let temp_dir = std::env::temp_dir().join(format!(
            "naru-sched-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::create_dir_all(&temp_dir);
        let mut store = Routines::load(&temp_dir, &zone);

        let t0 = 100_000_000;
        let new_routine = NewRoutine {
            name: "Hourly Routine".into(),
            prompt: "Report status".into(),
            schedule: Schedule::Interval { minutes: 60 },
            conversation: ConversationTarget::NEW,
            home: None,
            project_id: None,
            paused: false,
            tool_mode: ToolMode::Read,
            permission_mode: PermissionMode::ReadOnly,
            notifications: true,
        };
        let routine_id = store
            .create(
                new_routine,
                "openai-codex",
                "test-model",
                t0,
                &zone,
            )
            .expect("create routine");

        // 10 hours later (10 missed hourly runs)
        let t10h = t0 + 10 * 3600 * 1000;
        store.observe(t10h, &zone);

        // 1. Due must return exactly one run (the single latest missed run)
        let due = store.due(t10h, &zone).expect("due run exists");
        assert_eq!(due.id, routine_id);

        // 2. Begin execution of the single catch-up run
        let started = store.begin(&due, t10h, &zone).expect("started routine");
        assert!(started.next_run_at_ms.expect("next run") > t10h);

        // 3. No other runs should be due immediately (no multiple repeat backlog)
        assert!(store.due(t10h, &zone).is_none());
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn routine_dst_spring_forward_gap_and_fall_back_ambiguity() {
        use crate::local_time::fake::{utc, FakeZone};
        use crate::local_time::{to_local, to_utc};

        let ny = FakeZone::new_york();

        // Spring forward: 02:30 local does not exist. to_utc maps it to the jump at 07:00 UTC,
        // which evaluates in local time as 03:00 EDT (the next valid local time).
        let local_gap = utc(2026, 3, 8, 2, 30);
        let utc_instant = to_utc(&ny, local_gap);
        let actual_local = to_local(&ny, utc_instant);
        assert_eq!(actual_local, utc(2026, 3, 8, 3, 0));

        // Fall back: 01:30 local occurs twice (at 05:30 UTC and 06:30 UTC).
        // to_utc resolves ambiguity by picking the first occurrence (05:30 UTC).
        let local_ambig = utc(2026, 11, 1, 1, 30);
        let first_utc = to_utc(&ny, local_ambig);
        assert_eq!(first_utc, utc(2026, 11, 1, 5, 30));
        assert_eq!(to_local(&ny, first_utc), local_ambig);
    }

    #[test]
    fn routine_clock_guard_detects_anomalies_and_composite_sleep_zone_shift() {
        use crate::local_time::fake::FakeZone;

        let zone_ny = FakeZone::new_york();
        let t0_wall = 1_700_000_000_000u64;
        let t0_mono = std::time::Instant::now();

        let mut guard = RoutineClockGuard::new(t0_wall, t0_mono, &zone_ny);

        // 1. Normal small advance (e.g. 1 second)
        let t1_wall = t0_wall + 1000;
        let t1_mono = t0_mono + std::time::Duration::from_millis(1000);
        let a1 = guard.observe(t1_wall, t1_mono, &zone_ny);
        assert_eq!(a1, ClockAnomaly::Normal);

        // 2. Backward Jump (wall clock moves backwards by 5000 ms)
        let t2_wall = t1_wall - 5000;
        let t2_mono = t1_mono + std::time::Duration::from_millis(500);
        let a2 = guard.observe(t2_wall, t2_mono, &zone_ny);
        assert_eq!(a2, ClockAnomaly::BackwardJump { delta_ms: 5000 });

        // 3. Sleep / Forward Jump without zone change (e.g. 5 minutes jump)
        let t3_wall = t2_wall + 300_000;
        let t3_mono = t2_mono + std::time::Duration::from_millis(1000); // monotonic only advanced 1s
        let a3 = guard.observe(t3_wall, t3_mono, &zone_ny);
        assert_eq!(a3, ClockAnomaly::SleepOrForwardJump { missed_ms: 300_000 });

        // 4. Composite: Sleep / Forward Jump AND Zone change occurred simultaneously!
        let zone_seoul = FakeZone::seoul();
        let t4_wall = t3_wall + 300_000;
        let t4_mono = t3_mono + std::time::Duration::from_millis(1000);
        let a4 = guard.observe(t4_wall, t4_mono, &zone_seoul);
        assert_eq!(a4, ClockAnomaly::SleepWithZoneShift { missed_ms: 300_000 });
    }

    #[test]
    fn backward_jump_skips_affected_routine_and_continues_subsequent_due() {
        use crate::local_time::fake::FakeZone;

        let zone = FakeZone::seoul();
        let now_wall = 1_700_000_000_000u64;
        let temp = std::env::temp_dir().join(format!("test-routine-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&temp);
        let mut routines = Routines::empty(&temp);

        let new1 = routines::NewRoutine {
            name: "r1".into(),
            prompt: "p1".into(),
            schedule: Schedule::Interval { minutes: 10 },
            conversation: routines::ConversationTarget::NEW,
            home: None,
            project_id: None,
            paused: false,
            tool_mode: routines::ToolMode::Off,
            permission_mode: PermissionMode::ReadOnly,
            notifications: false,
        };
        let id1 = routines.create(new1, "openai-codex", "gpt-4", now_wall - 1_200_000, &zone).unwrap();

        let new2 = routines::NewRoutine {
            name: "r2".into(),
            prompt: "p2".into(),
            schedule: Schedule::Interval { minutes: 10 },
            conversation: routines::ConversationTarget::NEW,
            home: None,
            project_id: None,
            paused: false,
            tool_mode: routines::ToolMode::Off,
            permission_mode: PermissionMode::ReadOnly,
            notifications: false,
        };
        let id2 = routines.create(new2, "openai-codex", "gpt-4", now_wall - 600_000, &zone).unwrap();

        // Mark r1 as if it was scheduled at now_wall + 5000 (before wall clock jumped backwards)
        routines.begin(&routines::Due {
            id: id1.clone(),
            provider: "openai-codex".into(),
            scheduled_at_ms: Some(now_wall + 5000),
        }, now_wall - 1000, &zone);

        let anomaly = ClockAnomaly::BackwardJump { delta_ms: 10_000 };
        let mut executed = Vec::new();

        while let Some(due) = routines.due(now_wall, &zone) {
            if matches!(anomaly, ClockAnomaly::BackwardJump { .. }) {
                if let Some(routine) = routines.get(&due.id) {
                    if routine.last_scheduled_at_ms.is_some_and(|last| now_wall <= last) {
                        routines.skip_scheduled(&due.id, now_wall, &zone);
                        continue;
                    }
                }
            }
            executed.push(due.id.clone());
            routines.begin(&due, now_wall, &zone);
        }

        // id1 was skipped without execution; id2 was NOT blocked and executed!
        assert_eq!(executed, vec![id2]);
        let _ = std::fs::remove_dir_all(&temp);
    }
}
