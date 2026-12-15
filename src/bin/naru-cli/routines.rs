//! Inspects and controls routines in the selected browser profile.

use naru_browser::{
    agent_rt::PermissionMode,
    local_time::{civil_from_days, SystemZone, TimeZone},
    profile_control,
    routines::{
        self, OnceAt, Routine, RoutineOrigin, SavedRoutine, SavedRoutines, Schedule, ToolMode,
    },
    shell_core::DATA_DIR_NAME,
};
use serde_json::{json, Value};
use std::{
    io::{self, Write},
    path::Path,
};

use super::{launch_browser, profile_file, LaunchTarget, BAD_ARGS, OUTPUT_ERROR};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Command {
    List,
    Get(String),
    SetPaused { id: String, paused: bool },
}

pub(super) fn parse(words: &[&str]) -> Result<Command, &'static str> {
    match words {
        ["list"] => Ok(Command::List),
        ["get", id] if routines::valid_id(id) => Ok(Command::Get((*id).to_owned())),
        [verb @ ("pause" | "resume"), id] if routines::valid_id(id) => Ok(Command::SetPaused {
            id: (*id).to_owned(),
            paused: *verb == "pause",
        }),
        ["get" | "pause" | "resume", _] => {
            Err("루틴 ID가 올바르지 않습니다. routines list에서 ID를 확인하세요.")
        }
        _ => Err(BAD_ARGS),
    }
}

fn load(profile: &Path, zone: &dyn TimeZone) -> Result<SavedRoutines, String> {
    Ok(profile_file::open(
        profile,
        &[DATA_DIR_NAME, routines::DIRECTORY_NAME],
        routines::FILE_NAME,
        "루틴 파일",
    )?
    .map(|(file, path)| {
        routines::read_saved(file, zone).map_err(|error| format!("{error} ({})", path.display()))
    })
    .transpose()?
    .unwrap_or_default())
}

fn find<'a>(saved: &'a SavedRoutines, id: &str) -> Result<&'a SavedRoutine, &'static str> {
    saved
        .routines
        .iter()
        .find(|saved| saved.definition.id == id)
        .ok_or("이 프로필에서 루틴을 찾을 수 없습니다.")
}

pub(super) fn run(
    profile: &Path,
    command: Command,
    output: &mut impl Write,
    as_json: bool,
) -> Result<(), String> {
    match command {
        Command::List => {
            let saved = load(profile, &SystemZone::current())?;
            write_list(output, &saved, as_json)
        }
        Command::Get(id) => {
            let zone = SystemZone::current();
            let saved = load(profile, &zone)?;
            let timezone = saved_timezone(&saved);
            let item = find(&saved, &id)?;
            let routine = &item.definition;
            let rule = item.rule.clone().unwrap_or_else(|| {
                // V1 stored a structured schedule without recurrence text.
                let named = timezone
                    .filter(|key| *key != zone.key())
                    .and_then(|key| key.split('|').next())
                    .and_then(SystemZone::named);
                routine.rule_text(named.as_ref().unwrap_or(&zone))
            });
            if as_json {
                let mut detail = summary(routine);
                detail["prompt"] = json!(routine.prompt);
                detail["rule"] = json!(rule);
                detail["tool_mode"] = json!(routine.tool_mode);
                detail["permission_mode"] = json!(routine.permission_mode);
                detail["provider"] = json!(routine.provider);
                detail["model"] = json!(routine.model);
                detail["notifications"] = json!(routine.notifications);
                detail["anchor_ms"] = json!(routine.anchor_ms);
                detail["last_scheduled_at_ms"] = json!(routine.last_scheduled_at_ms);
                detail["created_at_ms"] = json!(routine.created_at_ms);
                detail["updated_at_ms"] = json!(routine.updated_at_ms);
                writeln!(
                    output,
                    "{}",
                    json!({ "ok": true, "routine": detail, "timezone_key": timezone })
                )
            } else {
                write_detail(output, routine, timezone, &rule)
            }
        }
        Command::SetPaused { id, paused } => {
            profile_control::request_routine_pause(profile, &id, paused, || {
                let saved = load(profile, &SystemZone::current())?;
                find(&saved, &id)?;
                launch_browser(profile, LaunchTarget::ProfileControl)
            })?;
            write_pause_result(output, &id, paused, as_json)
        }
    }
    .map_err(|_| OUTPUT_ERROR.into())
}

fn saved_timezone(saved: &SavedRoutines) -> Option<&str> {
    (!saved.timezone_key.is_empty()).then_some(saved.timezone_key.as_str())
}

fn write_list(output: &mut impl Write, saved: &SavedRoutines, as_json: bool) -> io::Result<()> {
    if as_json {
        let items: Vec<_> = saved
            .routines
            .iter()
            .map(|saved| summary(&saved.definition))
            .collect();
        let timezone = saved_timezone(saved);
        writeln!(
            output,
            "{}",
            json!({ "ok": true, "routines": items, "total": items.len(), "timezone_key": timezone })
        )
    } else if saved.routines.is_empty() {
        writeln!(output, "저장된 루틴이 없습니다.")
    } else {
        saved
            .routines
            .iter()
            .try_for_each(|saved| write_summary(output, &saved.definition))
    }
}

fn write_pause_result(
    output: &mut impl Write,
    id: &str,
    paused: bool,
    as_json: bool,
) -> io::Result<()> {
    if as_json {
        writeln!(
            output,
            "{}",
            json!({ "ok": true, "id": id, "paused": paused })
        )
    } else {
        let message = if paused {
            "루틴을 일시 정지했습니다."
        } else {
            "루틴을 다시 시작했습니다."
        };
        writeln!(output, "{message}  {id}")
    }
}

fn summary(routine: &Routine) -> Value {
    json!({
        "id": routine.id,
        "name": routine.name,
        "schedule": routine.schedule,
        "status": status(routine).0,
        "paused": routine.paused,
        "completed": routine.completed(),
        "next_run_at_ms": routine.next_run_at_ms,
        "conversation": routine.conversation,
        "home_conversation_id": routine.home,
        "origin": routine.origin,
        "project_id": routine.project_id,
    })
}

fn status(routine: &Routine) -> (&'static str, &'static str) {
    if routine.completed() {
        ("completed", "완료")
    } else if routine.paused {
        ("paused", "일시 중지")
    } else {
        ("active", "활성")
    }
}

fn write_summary(output: &mut impl Write, routine: &Routine) -> io::Result<()> {
    let state = status(routine).1;
    let schedule = schedule_text(&routine.schedule);
    let next = routine
        .next_run_at_ms
        .map_or_else(|| "없음".to_owned(), utc_text);
    writeln!(
        output,
        "{}  {}  {state} · {schedule}  다음 실행 {next}",
        routine.id, routine.name
    )
}

fn write_detail(
    output: &mut impl Write,
    routine: &Routine,
    timezone: Option<&str>,
    rule: &str,
) -> io::Result<()> {
    write_summary(output, routine)?;
    if let Some(timezone) = timezone {
        writeln!(output, "저장된 시간대  {}", one_line(timezone))?;
    }
    let origin = match routine.origin {
        RoutineOrigin::Conversation => "대화",
        RoutineOrigin::Page => "루틴 페이지",
    };
    writeln!(output, "만든 곳  {origin}")?;
    match routine.conversation.conversation_id() {
        Some(id) => writeln!(output, "실행 대화  {}", one_line(id))?,
        None => writeln!(output, "실행 대화  매번 새 대화")?,
    }
    if let Some(id) = &routine.home {
        writeln!(output, "루틴 대화  {}", one_line(id))?;
    }
    if let Some(id) = &routine.project_id {
        writeln!(output, "프로젝트  {}", one_line(id))?;
    }
    let tools = match routine.tool_mode {
        ToolMode::Off => "끔",
        ToolMode::Read => "읽기",
    };
    let permissions = match routine.permission_mode {
        PermissionMode::ReadOnly => "읽기 전용",
        PermissionMode::Guard => "보호",
        PermissionMode::FullAccess => "전체 접근",
    };
    let notifications = if routine.notifications { "켬" } else { "끔" };
    let model = one_line(&routine.model);
    let rule: String = rule
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect();
    writeln!(
        output,
        "모델  {} / {model}\n도구  {tools}\n권한  {permissions}\n알림  {notifications}\n\n프롬프트\n{}\n\n반복 규칙\n{rule}",
        routine.provider, routine.prompt
    )
}

fn schedule_text(schedule: &Schedule) -> String {
    let weekday = |day: u8| ["월", "화", "수", "목", "금", "토", "일"][usize::from(day - 1)];
    match schedule {
        Schedule::Once { at } => {
            let time = match at {
                OnceAt::Local(local) => local.replace('T', " "),
                OnceAt::UtcMs(ms) => utc_text(*ms),
            };
            format!("{time}에 한 번")
        }
        Schedule::Interval { minutes } => format!("{minutes}분마다"),
        Schedule::Daily { time, weekdays } => match weekdays {
            Some(days) => {
                let days: Vec<_> = days.iter().copied().map(weekday).collect();
                format!("매주 {} {time}", days.join("·"))
            }
            None => format!("매일 {time}"),
        },
        Schedule::Weekly { weekday: day, time } => format!("매주 {} {time}", weekday(*day)),
        Schedule::Monthly { day: -1, time } => format!("매월 마지막 날 {time}"),
        Schedule::Monthly { day, time } => format!("매월 {day}일 {time}"),
        Schedule::Custom { .. } => "사용자 지정 일정".into(),
    }
}

fn utc_text(ms: u64) -> String {
    let seconds = ms / 1000;
    let (year, month, day) = civil_from_days((seconds / 86_400) as i64);
    let hours = seconds / 3600 % 24;
    let minutes = seconds / 60 % 60;
    let seconds = seconds % 60;
    format!("{year:04}-{month:02}-{day:02} {hours:02}:{minutes:02}:{seconds:02} UTC")
}

fn one_line(text: &str) -> String {
    text.chars().filter(|ch| !ch.is_control()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_exit;
    use std::{ffi::OsString, fs, path::PathBuf};
    use uuid::Uuid;

    const ACTIVE: &str = "r_00000000000040008000000000000001";
    const PAUSED: &str = "r_00000000000040008000000000000002";
    const COMPLETED: &str = "r_00000000000040008000000000000003";
    const MISSING: &str = "r_00000000000040008000000000000004";

    struct Profile(PathBuf);

    impl Profile {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("naru-routines-cli-{}", Uuid::new_v4())))
        }

        fn store(&self, bytes: &[u8]) -> PathBuf {
            let directory = self.0.join(DATA_DIR_NAME).join(routines::DIRECTORY_NAME);
            fs::create_dir_all(&directory).unwrap();
            let path = directory.join(routines::FILE_NAME);
            fs::write(&path, bytes).unwrap();
            path
        }

        fn invoke(&self, args: &[&str]) -> (u8, String, String) {
            let argv = [OsString::from("--profile"), self.0.as_os_str().to_owned()]
                .into_iter()
                .chain(args.iter().copied().map(OsString::from));
            let (mut output, mut errors) = (Vec::new(), Vec::new());
            let exit = command_exit(argv, &mut output, &mut errors);
            (
                exit,
                String::from_utf8(output).unwrap(),
                String::from_utf8(errors).unwrap(),
            )
        }

        fn json(&self, command: &[&str]) -> Value {
            let args: Vec<_> = ["--json", "routines"]
                .into_iter()
                .chain(command.iter().copied())
                .collect();
            let (exit, output, errors) = self.invoke(&args);
            assert_eq!(exit, 0, "{errors}");
            assert!(errors.is_empty());
            serde_json::from_str(&output).unwrap()
        }
    }

    impl Drop for Profile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn definition(id: &str, name: &str, rule: &str) -> Value {
        json!({
            "id": id,
            "name": name,
            "prompt": "저장된 프롬프트\n두 번째 줄",
            "schedule": rule,
            "conversation": "new",
            "tool_mode": "off",
            "provider": "claude-code",
            "model": "sonnet",
            "paused": false,
            "anchor_ms": 0,
            "next_run_at_ms": 60_123,
            "last_scheduled_at_ms": null,
            "created_at_ms": 0,
            "updated_at_ms": 0,
            "history": [],
        })
    }

    #[test]
    fn list_and_get_report_saved_definitions_without_running_them() {
        let profile = Profile::new();
        let rule = "DTSTART:20261112T080000\nRRULE:FREQ=MONTHLY;BYMONTHDAY=-1;BYHOUR=9;BYMINUTE=5";
        let mut active = definition(ACTIVE, "월말 알림", rule);
        active["conversation"] = json!({ "conversation_id": "parent" });
        active["home"] = json!("home");
        active["origin"] = json!("conversation");
        active["project_id"] = json!("project");
        active["permission_mode"] = json!("guard");
        active["tool_mode"] = json!("read");
        active["notifications"] = json!(false);
        let mut paused = definition(
            PAUSED,
            "잠시 쉼",
            "DTSTART:20261112T080000\nRRULE:FREQ=MINUTELY;INTERVAL=30",
        );
        paused["paused"] = json!(true);
        paused["next_run_at_ms"] = Value::Null;
        let mut completed = definition(
            COMPLETED,
            "한 번 실행",
            "DTSTART:20261113T150000\nRRULE:FREQ=DAILY;COUNT=1",
        );
        completed["next_run_at_ms"] = Value::Null;
        completed["last_scheduled_at_ms"] = json!(60_123);
        let mut snapshot =
            json!({ "version": 2, "timezone": "UTC", "routines": [active, paused, completed] });
        let bytes = serde_json::to_vec(&snapshot).unwrap();
        let file = profile.store(&bytes);

        let list = profile.json(&["list"]);
        assert_eq!(list["total"], 3);
        assert_eq!(list["timezone_key"], "UTC");
        let entries = list["routines"].as_array().unwrap();
        assert_eq!(entries[0]["id"], ACTIVE);
        assert_eq!(entries[0]["status"], "active");
        assert_eq!(entries[0]["next_run_at_ms"], 60_123);
        assert_eq!(
            entries[0]["schedule"],
            json!({"kind": "monthly", "day": -1, "time": "09:05"})
        );
        assert_eq!(entries[0]["conversation"]["conversation_id"], "parent");
        assert_eq!(entries[0]["home_conversation_id"], "home");
        assert_eq!(entries[0]["origin"], "conversation");
        assert_eq!(entries[0]["project_id"], "project");
        assert!(entries[0].get("prompt").is_none());
        assert_eq!(entries[1]["status"], "paused");
        assert_eq!(entries[1]["next_run_at_ms"], Value::Null);
        assert_eq!(entries[1]["project_id"], Value::Null);
        assert_eq!(entries[2]["status"], "completed");

        let detail = profile.json(&["get", ACTIVE]);
        assert_eq!(detail["routine"]["prompt"], "저장된 프롬프트\n두 번째 줄");
        assert_eq!(detail["routine"]["rule"], rule);
        assert_eq!(detail["routine"]["tool_mode"], "read");
        assert_eq!(detail["routine"]["permission_mode"], "guard");
        assert_eq!(detail["routine"]["notifications"], false);
        assert_eq!(
            profile.json(&["get", PAUSED])["routine"]["permission_mode"],
            "read-only"
        );

        let (exit, output, errors) = profile.invoke(&["routines", "list"]);
        assert_eq!(exit, 0, "{errors}");
        assert_eq!(output.lines().count(), 3);
        assert!(output.contains("월말 알림  활성 · 매월 마지막 날 09:05"));
        assert!(output.contains("1970-01-01 00:01:00 UTC"));
        assert!(!output.contains("프롬프트"));
        let (exit, output, errors) = profile.invoke(&["routines", "get", ACTIVE]);
        assert_eq!(exit, 0, "{errors}");
        assert!(output.contains("프로젝트  project"));
        assert!(output.contains("프롬프트\n저장된 프롬프트"));
        assert!(output.contains(rule));
        assert_eq!(fs::read(&file).unwrap(), bytes);
        assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);

        snapshot["routines"][0]["name"] = json!("저장한 새 이름");
        profile.store(&serde_json::to_vec(&snapshot).unwrap());
        assert_eq!(
            profile.json(&["get", ACTIVE])["routine"]["name"],
            "저장한 새 이름"
        );
    }

    #[test]
    fn missing_malformed_and_corrupt_routine_requests_are_distinct() {
        let profile = Profile::new();
        assert_eq!(
            profile.json(&["list"]),
            json!({ "ok": true, "routines": [], "total": 0, "timezone_key": null })
        );
        let (exit, output, errors) = profile.invoke(&["routines", "get", MISSING]);
        assert_eq!(exit, 1);
        assert!(output.is_empty());
        assert!(errors.contains("루틴을 찾을 수 없습니다"));
        assert!(!profile.0.exists());
        let (exit, output, errors) = profile.invoke(&["routines", "get", r"..\routines.json"]);
        assert_eq!(exit, 2);
        assert!(output.is_empty());
        assert!(errors.contains("루틴 ID가 올바르지 않습니다"));
        assert_eq!(profile.invoke(&["routines", "list", "extra"]).0, 2);
        assert_eq!(profile.invoke(&["routines", "get"]).0, 2);

        let corrupt = b"{";
        let file = profile.store(corrupt);
        for args in [&["routines", "list"][..], &["routines", "get", ACTIVE]] {
            let (exit, output, errors) = profile.invoke(args);
            assert_eq!(exit, 1);
            assert!(output.is_empty());
            assert!(errors.contains("손상되었거나 지원하지 않는 형식"));
        }
        assert_eq!(fs::read(&file).unwrap(), corrupt);
        assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);

        fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .set_len(5 * 1024 * 1024)
            .unwrap();
        let (exit, output, errors) = profile.invoke(&["routines", "list"]);
        assert_eq!(exit, 1);
        assert!(output.is_empty());
        assert!(errors.contains("손상되었거나 지원하지 않는 형식"));
        assert_eq!(fs::metadata(file).unwrap().len(), 5 * 1024 * 1024);
    }

    #[test]
    fn routine_pause_and_resume_use_the_active_profile_listener() {
        use profile_control::ControlAction;
        use std::sync::mpsc;

        let profile = Profile::new();
        fs::create_dir(&profile.0).unwrap();
        let (sent, received) = mpsc::channel();
        let _server = profile_control::serve(&profile.0, move |action, id| {
            sent.send((action, id.to_owned())).unwrap();
            if id == MISSING {
                return Err("루틴을 찾을 수 없습니다.".into());
            }
            Ok(())
        })
        .unwrap();

        assert_eq!(
            profile.json(&["pause", ACTIVE]),
            json!({ "ok": true, "id": ACTIVE, "paused": true })
        );
        assert_eq!(
            received.try_recv().unwrap(),
            (ControlAction::RoutinePause, ACTIVE.to_owned())
        );
        assert_eq!(
            profile.json(&["resume", ACTIVE]),
            json!({ "ok": true, "id": ACTIVE, "paused": false })
        );
        assert_eq!(
            received.try_recv().unwrap(),
            (ControlAction::RoutineResume, ACTIVE.to_owned())
        );
        let (exit, output, errors) = profile.invoke(&["routines", "pause", ACTIVE]);
        assert_eq!(exit, 0, "{errors}");
        assert_eq!(
            output.trim_end(),
            format!("루틴을 일시 정지했습니다.  {ACTIVE}")
        );
        assert_eq!(
            received.try_recv().unwrap(),
            (ControlAction::RoutinePause, ACTIVE.to_owned())
        );
        let (exit, output, errors) = profile.invoke(&["--json", "routines", "resume", MISSING]);
        assert_eq!(exit, 1);
        assert!(output.is_empty());
        assert!(errors.contains("루틴을 찾을 수 없습니다"));
        assert_eq!(
            received.try_recv().unwrap(),
            (ControlAction::RoutineResume, MISSING.to_owned())
        );
        assert_eq!(fs::read_dir(&profile.0).unwrap().count(), 0);

        for args in [
            &["routines", "pause", "12345678-1234-4abc-8def-1234567890ab"][..],
            &["routines", "resume", r"..\routines.json"],
            &["routines", "pause", ACTIVE, "extra"],
            &["routines", "resume"],
        ] {
            assert_eq!(profile.invoke(args).0, 2);
        }
        assert!(received.try_recv().is_err());
    }

    #[test]
    fn cold_routine_control_checks_that_the_routine_exists_before_launching() {
        let profile = Profile::new();
        let file = profile.store(br#"{"version":2,"timezone":"UTC","routines":[]}"#);
        let before = fs::read(&file).unwrap();
        for verb in ["pause", "resume"] {
            let (exit, output, errors) = profile.invoke(&["routines", verb, MISSING]);
            assert_eq!(exit, 1);
            assert!(output.is_empty());
            assert!(errors.contains("루틴을 찾을 수 없습니다"));
        }
        assert_eq!(fs::read(&file).unwrap(), before);
        assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
    }
}
