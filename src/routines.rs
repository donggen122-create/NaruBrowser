//! Routines (docs/CEF_C9_ROUTINES.md): prompts Naru sends by itself on a
//! schedule.
//!
//! This module is the store and the calendar. It never reads a clock: the
//! shell core hands in the wall clock (`now_ms`, UTC) and the time zone on
//! every call, so the same code runs under the fake clock and the fake zones
//! of the tests. Sending the prompt is the shell core's part.
//!
//! The store lives on the shell-core owner thread and is written to
//! `<profile>\naru\ai\routines.json` with the same atomic replace as the AI
//! workspace. A file that cannot be understood is moved aside as
//! `routines.json.corrupt-<unix ms>` and the store starts empty.
//!
//! A routine that is due keeps its `next_run_at_ms` in the past until its run
//! starts. That is the whole waiting list: a routine waits at most once, and
//! a run that was due while the app was closed is found again at the next
//! start.

use crate::{
    agent_rt::PermissionMode,
    ai_workspace::{move_new, replace_file},
    local_time::{
        civil_from_days, days_from_civil, days_in_month, to_local, to_utc, valid_date, weekday,
        TimeZone, DAY_MS, HOUR_MS, MINUTE_MS,
    },
    rrule::{self, End, Frequency, Rule},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

/// Most routines the store keeps.
pub const MAX_ROUTINES: usize = 50;
/// Finished runs kept per routine; the oldest goes first.
pub const MAX_HISTORY: usize = 50;
pub const MAX_NAME_CHARS: usize = 80;
pub const MAX_PROMPT_CHARS: usize = 4_000;
pub const MIN_INTERVAL_MINUTES: u32 = 1;
pub const MAX_INTERVAL_MINUTES: u32 = 1_440;
/// How far a clock that was set back is followed: a run that was started
/// up to this long "in the future" is not repeated, and a clock set back by
/// more starts over from now. A run that was missed is never given up for
/// its age (docs/CEF_R10_ROUTINES.md, 3).
pub const CATCH_UP_MS: u64 = 24 * 60 * 60 * 1000;

const VERSION: u32 = 2;
pub const DIRECTORY_NAME: &str = "ai";
pub const FILE_NAME: &str = "routines.json";
const BACKUP_NAME: &str = "routines.json.c9";
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ID_BYTES: usize = 128;
const MAX_MODEL_CHARS: usize = 120;
const MAX_REASON_CHARS: usize = 500;
/// How far back the calendar is walked for the most recent run that was due.
/// The original daily, weekly and interval schedules run within this time.
const LOOK_BACK_MS: i64 = 9 * DAY_MS;

const NAME_EMPTY: &str = "루틴 이름을 입력하세요.";
const NAME_TOO_LONG: &str = "루틴 이름은 80자까지 입력할 수 있습니다.";
const PROMPT_EMPTY: &str = "루틴이 보낼 질문을 입력하세요.";
const PROMPT_TOO_LONG: &str = "루틴의 질문은 4,000자까지 입력할 수 있습니다.";
const BAD_CHARS: &str = "루틴에 지원하지 않는 문자가 있습니다.";
const BAD_INTERVAL: &str = "반복 간격은 1분에서 1,440분(24시간) 사이여야 합니다.";
const BAD_TIME: &str = "시각은 HH:MM 형식(00:00~23:59)이어야 합니다.";
const BAD_WEEKDAY: &str = "요일은 1(월요일)부터 7(일요일)까지입니다.";
const NO_WEEKDAY: &str = "실행할 요일을 하나 이상 고르세요.";
const BAD_ONCE: &str = "한 번 실행할 시각은 YYYY-MM-DDTHH:MM 형식이어야 합니다.";
const ONCE_PAST: &str = "한 번 실행할 시각이 이미 지났습니다. 앞으로의 시각을 고르세요.";
const BAD_MONTH_DAY: &str = "1일부터 31일까지의 날짜를 입력하거나 매월 마지막 날을 선택하세요.";
const CUSTOM_ENDED: &str = "사용자 지정 일정에 앞으로 실행할 시각이 없습니다.";
const BAD_CONVERSATION: &str = "루틴의 대화가 올바르지 않습니다.";
const BAD_PROJECT: &str = "루틴에 연결할 프로젝트가 올바르지 않습니다.";
const BAD_MODEL: &str = "루틴에 쓸 공급자와 모델을 먼저 고르세요.";
const TOO_MANY: &str = "루틴은 50개까지 만들 수 있습니다.";
const NOT_FOUND: &str = "루틴을 찾을 수 없습니다. 목록을 새로 고쳐 주세요.";
const NOTHING_TO_CHANGE: &str = "바꿀 내용이 없습니다.";
/// The reason of a `missed` run. No run is recorded as missed any more
/// (docs/CEF_R10_ROUTINES.md, 3); the text is what the records of earlier
/// versions carry.
pub const MISSED: &str = "나루가 꺼져 있었거나 절전 중이어서 실행하지 못했습니다.";
const CORRUPT: &str = "루틴 파일이 손상되어 빈 목록으로 시작합니다. 원본은 따로 보존했습니다.";
const CORRUPT_KEPT: &str =
    "루틴 파일이 손상되어 빈 목록으로 시작합니다. 원본을 옮기지 못해 루틴을 저장하지 않습니다.";
const UNREADABLE: &str =
    "루틴 파일을 읽지 못해 빈 목록으로 시작합니다. 원본을 보존하며 루틴을 저장하지 않습니다.";

// ---------------------------------------------------------------- schedule

/// When a `once` routine runs: a wall time of the Windows time zone
/// (`"2026-11-13T15:00"`) or an instant (UTC milliseconds).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OnceAt {
    Local(String),
    UtcMs(u64),
}

/// Wall times are those of the Windows time zone. Weekdays count from 1
/// (Monday) to 7 (Sunday).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Schedule {
    Once {
        at: OnceAt,
    },
    /// Every `minutes` minutes, counted from when the routine was created,
    /// edited or resumed.
    Interval {
        minutes: u32,
    },
    /// At `time` ("HH:MM") on the listed weekdays; `None` is every day.
    Daily {
        time: String,
        weekdays: Option<Vec<u8>>,
    },
    Weekly {
        weekday: u8,
        time: String,
    },
    Monthly {
        /// A day of the month, or -1 for the last day.
        day: i16,
        time: String,
    },
    Custom {
        rule: String,
    },
}

fn two_digits(text: &str) -> Option<i64> {
    (text.len() == 2 && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// Milliseconds after midnight of an "HH:MM" time.
fn parse_time(time: &str) -> Option<i64> {
    let (hour, minute) = time.split_once(':')?;
    let (hour, minute) = (two_digits(hour)?, two_digits(minute)?);
    (hour < 24 && minute < 60).then_some(hour * HOUR_MS + minute * MINUTE_MS)
}

/// Local milliseconds of a "YYYY-MM-DDTHH:MM" wall time.
fn parse_local(text: &str) -> Option<i64> {
    let (date, time) = text.split_once('T')?;
    let mut parts = date.split('-');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || year.len() != 4 || !year.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i64 = year.parse().ok()?;
    let (month, day) = (two_digits(month)? as u32, two_digits(day)? as u32);
    if !valid_date(year, month, day) || !(1970..=9999).contains(&year) {
        return None;
    }
    Some(crate::local_time::days_from_civil(year, month, day) * DAY_MS + parse_time(time)?)
}

fn once_instant(at: &OnceAt, zone: &dyn TimeZone) -> Option<i64> {
    match at {
        OnceAt::Local(text) => parse_local(text).map(|local| to_utc(zone, local)),
        OnceAt::UtcMs(ms) => i64::try_from(*ms).ok(),
    }
}

fn valid_month_day(day: i16) -> bool {
    day == -1 || (1..=31).contains(&day)
}

impl Schedule {
    /// The schedule as it is stored: checked, weekdays sorted without
    /// repetition.
    fn checked(mut self, start: i64) -> Result<Self, String> {
        match &mut self {
            Self::Once { at } => {
                let valid = match at {
                    OnceAt::Local(text) => parse_local(text).is_some(),
                    OnceAt::UtcMs(ms) => *ms <= i64::MAX as u64 / 2,
                };
                if !valid {
                    return Err(BAD_ONCE.into());
                }
            }
            Self::Interval { minutes } => {
                if !(MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(minutes) {
                    return Err(BAD_INTERVAL.into());
                }
            }
            Self::Daily { time, weekdays } => {
                parse_time(time).ok_or(BAD_TIME)?;
                if let Some(days) = weekdays {
                    if days.iter().any(|day| !(1..=7).contains(day)) {
                        return Err(BAD_WEEKDAY.into());
                    }
                    days.sort_unstable();
                    days.dedup();
                    if days.is_empty() {
                        return Err(NO_WEEKDAY.into());
                    }
                }
            }
            Self::Weekly { weekday, time } => {
                parse_time(time).ok_or(BAD_TIME)?;
                if !(1..=7).contains(weekday) {
                    return Err(BAD_WEEKDAY.into());
                }
            }
            Self::Monthly { day, time } => {
                parse_time(time).ok_or(BAD_TIME)?;
                if !valid_month_day(*day) {
                    return Err(BAD_MONTH_DAY.into());
                }
            }
            Self::Custom { rule } => {
                let text = Rule::parse(rule, start)?.text();
                // A rule that says what one of the other kinds says is that
                // kind at once: the file gives it back as that kind anyway,
                // so the page shows the same before and after a restart.
                return Ok(
                    Self::from_rule_text(&text, start, None).unwrap_or(Self::Custom { rule: text })
                );
            }
        }
        Ok(self)
    }

    fn has_end(&self) -> bool {
        match self {
            Self::Once { .. } => true,
            Self::Custom { rule } => Rule::parse(rule, 0).is_ok_and(|rule| rule.has_end()),
            _ => false,
        }
    }

    fn no_future_run(&self) -> String {
        if matches!(self, Self::Custom { .. }) {
            CUSTOM_ENDED.into()
        } else {
            ONCE_PAST.into()
        }
    }

    fn rule_text(&self, anchor_ms: i64, zone: &dyn TimeZone) -> String {
        let local_anchor = to_local(zone, anchor_ms);
        let (start, parts) = match self {
            Self::Once { at } => {
                let local = match at {
                    OnceAt::Local(text) => parse_local(text),
                    OnceAt::UtcMs(ms) => Some(to_local(zone, *ms as i64)),
                };
                (local.unwrap_or(local_anchor), "FREQ=DAILY;COUNT=1".into())
            }
            Self::Interval { minutes } => {
                (local_anchor, format!("FREQ=MINUTELY;INTERVAL={minutes}"))
            }
            Self::Daily { time, weekdays } => {
                let days = weekdays.as_ref().map_or_else(String::new, |days| {
                    let days: Vec<_> = days
                        .iter()
                        .map(|day| rrule::DAYS[usize::from(*day - 1)])
                        .collect();
                    format!(";BYDAY={}", days.join(","))
                });
                (
                    minute_floor(local_anchor),
                    format!("FREQ=DAILY{days}{}", rule_time(time)),
                )
            }
            Self::Weekly { weekday, time } => {
                let day = rrule::DAYS[usize::from(*weekday - 1)];
                (
                    minute_floor(local_anchor),
                    format!("FREQ=WEEKLY;BYDAY={day}{}", rule_time(time)),
                )
            }
            Self::Monthly { day, time } => (
                minute_floor(local_anchor),
                format!("FREQ=MONTHLY;BYMONTHDAY={day}{}", rule_time(time)),
            ),
            Self::Custom { rule } => return rule.clone(),
        };
        format!("DTSTART:{}\nRRULE:{parts}", rrule::stamp(start))
    }

    fn from_rule_text(text: &str, default_start: i64, instant: Option<u64>) -> Option<Self> {
        let rule =
            Rule::parse_with_interval_limit(text, default_start, MAX_INTERVAL_MINUTES).ok()?;
        // Presets use a DTSTART line. Other valid text is canonicalized as
        // Custom with an explicit start, including bare rules from disk.
        let has_start = text.lines().any(|line| {
            line.trim()
                .split_once(':')
                .is_some_and(|(name, _)| name.eq_ignore_ascii_case("DTSTART"))
        });
        let has_interval = text.split([':', ';']).any(|part| {
            part.split_once('=')
                .is_some_and(|(name, _)| name.eq_ignore_ascii_case("INTERVAL"))
        });
        if has_start {
            let Rule {
                start,
                frequency,
                interval,
                days,
                month_days,
                hours,
                minutes,
                end,
            } = &rule;
            let clock = match (hours.as_slice(), minutes.as_slice()) {
                ([hour], [minute]) if start % MINUTE_MS == 0 => {
                    Some(format!("{hour:02}:{minute:02}"))
                }
                _ => None,
            };
            if month_days.is_empty() && days.is_empty() && hours.is_empty() && minutes.is_empty() {
                if *frequency == Frequency::Minutely
                    && has_interval
                    && end.is_none()
                    && instant.is_none()
                {
                    return Some(Self::Interval { minutes: *interval });
                }
                if *frequency == Frequency::Daily && *interval == 1 && *end == Some(End::Count(1)) {
                    if let Some(ms) = instant {
                        return Some(Self::Once {
                            at: OnceAt::UtcMs(ms),
                        });
                    }
                    let (year, month, day) = civil_from_days(start.div_euclid(DAY_MS));
                    if *start % MINUTE_MS == 0 && year >= 1970 {
                        let minute = start.rem_euclid(DAY_MS) / MINUTE_MS;
                        let time = format!("{:02}:{:02}", minute / 60, minute % 60);
                        return Some(Self::Once {
                            at: OnceAt::Local(format!("{year:04}-{month:02}-{day:02}T{time}")),
                        });
                    }
                }
            }
            if *interval == 1 && end.is_none() && instant.is_none() {
                if let Some(time) = clock {
                    match (frequency, days.as_slice(), month_days.as_slice()) {
                        (Frequency::Daily, _, []) => {
                            return Some(Self::Daily {
                                time,
                                weekdays: (!days.is_empty()).then(|| days.clone()),
                            })
                        }
                        (Frequency::Weekly, [weekday], []) => {
                            return Some(Self::Weekly {
                                weekday: *weekday,
                                time,
                            })
                        }
                        (Frequency::Monthly, [], [day]) if valid_month_day(i16::from(*day)) => {
                            return Some(Self::Monthly {
                                day: i16::from(*day),
                                time,
                            })
                        }
                        _ => {}
                    }
                }
            }
        }
        (rule.interval <= 1_000 && instant.is_none()).then(|| Self::Custom { rule: rule.text() })
    }
}

fn minute_floor(local: i64) -> i64 {
    local.div_euclid(MINUTE_MS) * MINUTE_MS
}

fn rule_time(time: &str) -> String {
    let minute = parse_time(time).unwrap_or_default() / MINUTE_MS;
    format!(";BYHOUR={};BYMINUTE={}", minute / 60, minute % 60)
}

const WEEKDAY_NAMES: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

fn weekday_name(day: u8) -> &'static str {
    WEEKDAY_NAMES[usize::from(day.clamp(1, 7)) - 1]
}

impl Schedule {
    /// The schedule as a short English text for the model of a run
    /// (`<routine_instructions>`): "every day at 09:00", "every 30
    /// minutes". The times are wall times of the time zone of the computer.
    pub fn describe(&self, zone: &dyn TimeZone) -> String {
        match self {
            Self::Once { at } => {
                let local = match at {
                    OnceAt::Local(text) => parse_local(text),
                    OnceAt::UtcMs(ms) => i64::try_from(*ms).ok().map(|ms| to_local(zone, ms)),
                };
                match local {
                    Some(local) => {
                        let (year, month, day) = civil_from_days(local.div_euclid(DAY_MS));
                        let minutes = local.rem_euclid(DAY_MS) / MINUTE_MS;
                        format!(
                            "once, on {year:04}-{month:02}-{day:02} at {:02}:{:02}",
                            minutes / 60,
                            minutes % 60
                        )
                    }
                    None => "once".to_owned(),
                }
            }
            Self::Interval { minutes } => match *minutes {
                1 => "every minute".to_owned(),
                60 => "every hour".to_owned(),
                minutes if minutes % 60 == 0 => format!("every {} hours", minutes / 60),
                minutes => format!("every {minutes} minutes"),
            },
            Self::Daily { time, weekdays } => match weekdays {
                None => format!("every day at {time}"),
                Some(days) => {
                    let names: Vec<&str> = days.iter().map(|day| weekday_name(*day)).collect();
                    format!("every {} at {time}", names.join(", "))
                }
            },
            Self::Weekly { weekday, time } => {
                format!("every {} at {time}", weekday_name(*weekday))
            }
            Self::Monthly { day: -1, time } => format!("on the last day of every month at {time}"),
            Self::Monthly { day, time } => format!("on day {day} of every month at {time}"),
            Self::Custom { rule } => Rule::parse(rule, 0)
                .map_or_else(|_| "custom recurrence".into(), |rule| rule.describe()),
        }
    }
}

/// The first run of a schedule strictly after `after_ms` (UTC). `anchor_ms`
/// is where an interval starts counting. `None` when nothing is left.
pub fn next_after(
    schedule: &Schedule,
    anchor_ms: i64,
    after_ms: i64,
    zone: &dyn TimeZone,
) -> Option<i64> {
    let daily = |time: &str, accepts: &dyn Fn(u8) -> bool| {
        let time = parse_time(time)?;
        // The day before: a wall time of yesterday's date can still be ahead
        // where the clock was turned back.
        let first = to_local(zone, after_ms).div_euclid(DAY_MS) - 1;
        (first..first + 16)
            .filter(|day| accepts(weekday(*day)))
            .map(|day| to_utc(zone, day * DAY_MS + time))
            .find(|run| *run > after_ms)
    };
    match schedule {
        Schedule::Once { at } => once_instant(at, zone).filter(|run| *run > after_ms),
        Schedule::Interval { minutes } => {
            let step = i64::from(*minutes) * MINUTE_MS;
            let count = ((after_ms - anchor_ms).div_euclid(step) + 1).max(1);
            Some(anchor_ms + count * step)
        }
        Schedule::Daily { time, weekdays } => daily(time, &|day| {
            weekdays.as_ref().is_none_or(|days| days.contains(&day))
        }),
        Schedule::Weekly {
            weekday: chosen,
            time,
        } => daily(time, &|day| day == *chosen),
        Schedule::Monthly { day, time } => {
            let time = parse_time(time)?;
            let local = to_local(zone, after_ms);
            let (year, month, _) = civil_from_days(local.div_euclid(DAY_MS));
            let current = 12 * year + i64::from(month - 1);
            (current - 1..=current + 3)
                .filter_map(|index| {
                    let year = index.div_euclid(12);
                    let month = index.rem_euclid(12) as u32 + 1;
                    let day = if *day == -1 {
                        days_in_month(year, month)
                    } else {
                        u32::try_from(*day).ok()?
                    };
                    valid_date(year, month, day)
                        .then(|| to_utc(zone, days_from_civil(year, month, day) * DAY_MS + time))
                })
                .find(|run| *run > after_ms)
        }
        Schedule::Custom { rule } => Rule::parse(rule, 0).ok()?.next_after(after_ms, zone),
    }
}

// ---------------------------------------------------------------- routines

/// Where a run puts its message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConversationTarget {
    /// `"new"`: a new conversation for every run.
    New(NewConversation),
    /// `{"conversation_id": ...}`: always the same conversation.
    Existing(ExistingConversation),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExistingConversation {
    pub conversation_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NewConversation {
    New,
}

impl ConversationTarget {
    pub const NEW: Self = Self::New(NewConversation::New);

    pub fn existing(conversation_id: &str) -> Self {
        Self::Existing(ExistingConversation {
            conversation_id: conversation_id.to_owned(),
        })
    }

    /// The conversation every run continues; `None` for a new one each time.
    pub fn conversation_id(&self) -> Option<&str> {
        match self {
            Self::New(_) => None,
            Self::Existing(existing) => Some(&existing.conversation_id),
        }
    }

    fn valid(&self) -> bool {
        self.conversation_id()
            .is_none_or(|id| !id.is_empty() && id.len() <= MAX_ID_BYTES)
    }
}

/// The tools a run may use. Nothing that waits for an approval: nobody is
/// there to give it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolMode {
    Off,
    Read,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Waiting,
    Completed,
    Failed,
    Cancelled,
    /// Due more than a day ago while the app was closed, in the rules of
    /// C9. Never recorded any more (a missed run is run once, however late);
    /// the records of earlier versions are still read and shown.
    Missed,
    /// Could not be sent (no account, no model, no conversation).
    Skipped,
}

/// One entry of a routine's history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    /// For a missed run: when it was due.
    pub started_at_ms: u64,
    /// When the run ended or, while waiting, when it was parked.
    pub finished_at_ms: u64,
    pub status: RunStatus,
    /// Why it failed or did not run; empty otherwise.
    pub reason: String,
    pub conversation_id: Option<String>,
    /// The user message the run sent.
    pub message_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Routine<S = Schedule> {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub schedule: S,
    pub conversation: ConversationTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    #[serde(default, skip_serializing_if = "RoutineOrigin::is_page")]
    pub origin: RoutineOrigin,
    /// The project the user filed this routine under. Only the task list
    /// uses it: each run conversation made from now on copies it once
    /// (`Conversation::routine_project_id`), so a later move or clear leaves
    /// the runs already made where they were. It changes no schedule,
    /// permission, prompt or conversation. Absent in every file written
    /// without it and left out then. Only the user sets it
    /// (`ai_routine_create` / `ai_routine_update`); the id of a project that
    /// is gone or put away is kept as it is and the routine runs as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub tool_mode: ToolMode,
    #[serde(default = "read_only")]
    pub permission_mode: PermissionMode,
    /// `openai-codex` or `claude-code`: what was selected when the routine
    /// was created.
    pub provider: String,
    pub model: String,
    pub paused: bool,
    #[serde(default = "notifications_on")]
    pub notifications: bool,
    /// Where an interval starts counting.
    pub anchor_ms: u64,
    /// The next run (UTC); in the past while the run is waiting. `None` when
    /// paused or when nothing is left to run.
    pub next_run_at_ms: Option<u64>,
    /// The scheduled time of the run that was started or recorded last.
    pub last_scheduled_at_ms: Option<u64>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    /// Oldest first, with at most [`MAX_HISTORY`] finished runs.
    pub history: Vec<Run>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutineOrigin {
    #[default]
    Page,
    Conversation,
}

impl RoutineOrigin {
    fn is_page(&self) -> bool {
        *self == Self::Page
    }
}

fn notifications_on() -> bool {
    true
}

fn read_only() -> PermissionMode {
    PermissionMode::ReadOnly
}

impl<S> Routine<S> {
    fn map_schedule<T>(self, map: impl FnOnce(S) -> T) -> Routine<T> {
        Routine {
            id: self.id,
            name: self.name,
            prompt: self.prompt,
            schedule: map(self.schedule),
            conversation: self.conversation,
            home: self.home,
            origin: self.origin,
            project_id: self.project_id,
            tool_mode: self.tool_mode,
            permission_mode: self.permission_mode,
            provider: self.provider,
            model: self.model,
            paused: self.paused,
            notifications: self.notifications,
            anchor_ms: self.anchor_ms,
            next_run_at_ms: self.next_run_at_ms,
            last_scheduled_at_ms: self.last_scheduled_at_ms,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
            history: self.history,
        }
    }
}

impl Routine {
    pub fn rule_text(&self, zone: &dyn TimeZone) -> String {
        self.schedule.rule_text(self.anchor_ms as i64, zone)
    }

    fn first_after(&self, after_ms: u64, zone: &dyn TimeZone) -> Option<u64> {
        next_after(&self.schedule, self.anchor_ms as i64, after_ms as i64, zone)
            .and_then(|run| u64::try_from(run).ok())
    }

    fn set_paused(&mut self, paused: bool, now_ms: u64, zone: &dyn TimeZone) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        let already_ran_once =
            matches!(self.schedule, Schedule::Once { .. }) && self.last_scheduled_at_ms.is_some();
        self.next_run_at_ms = if paused || already_ran_once {
            None
        } else {
            self.anchor_ms = now_ms;
            if matches!(self.schedule, Schedule::Custom { .. }) {
                self.expected_next(now_ms, zone)
            } else {
                self.first_after(now_ms, zone)
            }
        };
    }

    /// What `next_run_at_ms` should be when no run is waiting.
    fn expected_next(&self, now_ms: u64, zone: &dyn TimeZone) -> Option<u64> {
        if let Schedule::Once { at } = &self.schedule {
            // Its one time stays, whatever the clock says, until it ran.
            return once_instant(at, zone)
                .filter(|_| self.last_scheduled_at_ms.is_none())
                .and_then(|run| u64::try_from(run).ok());
        }
        // A clock set back a little must not repeat the run that was just
        // started; a clock set back by more than a day starts over from now.
        let floor = match self.last_scheduled_at_ms {
            Some(last)
                if last > now_ms && (last - now_ms <= CATCH_UP_MS || self.schedule.has_end()) =>
            {
                last
            }
            _ => now_ms,
        };
        self.first_after(floor, zone)
    }

    /// The most recent run that was due at `now_ms`, given the first one
    /// that was (`first_due_ms`).
    fn latest_due(&self, first_due_ms: u64, now_ms: u64, zone: &dyn TimeZone) -> u64 {
        if let Schedule::Custom { rule } = &self.schedule {
            return Rule::parse(rule, 0)
                .ok()
                .and_then(|rule| rule.latest_due(first_due_ms as i64, now_ms as i64, zone))
                .map_or(first_due_ms, |run| run as u64);
        }
        let look_back = if matches!(self.schedule, Schedule::Monthly { .. }) {
            70 * DAY_MS
        } else {
            LOOK_BACK_MS
        };
        let mut latest = first_due_ms;
        let mut cursor = first_due_ms.max(now_ms.saturating_sub(look_back as u64));
        while let Some(run) = self.first_after(cursor, zone).filter(|run| *run <= now_ms) {
            latest = run;
            cursor = run;
        }
        latest
    }

    /// An exhausted finite schedule that has had at least one scheduled run.
    pub fn completed(&self) -> bool {
        self.next_run_at_ms.is_none()
            && self.last_scheduled_at_ms.is_some()
            && (!self.paused || matches!(self.schedule, Schedule::Once { .. }))
            && self.schedule.has_end()
    }

    fn push_run(&mut self, run: Run, replace: bool) {
        if let Some(index) = self.history.iter().position(|previous| {
            replace
                && run.conversation_id.is_some()
                && previous.conversation_id == run.conversation_id
        }) {
            self.history.remove(index);
        }
        self.history.push(run);
        let mut extra = self.finished_runs().saturating_sub(MAX_HISTORY);
        self.history.retain(|run| {
            if extra == 0 || run.status == RunStatus::Waiting {
                return true;
            }
            extra -= 1;
            false
        });
    }

    fn finished_runs(&self) -> usize {
        self.history
            .iter()
            .filter(|run| run.status != RunStatus::Waiting)
            .count()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Data {
    version: u32,
    /// [`TimeZone::key`] the run times were calculated with.
    timezone: String,
    routines: Vec<Routine>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredData {
    version: u32,
    timezone: String,
    routines: Vec<Routine<String>>,
    // iCalendar text shows the wall time, while an explicitly supplied UTC
    // instant keeps its exact milliseconds and survives a time-zone change.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    once_instants: BTreeMap<String, u64>,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            version: VERSION,
            timezone: String::new(),
            routines: Vec::new(),
        }
    }
}

/// What `ai_routine_create` names.
#[derive(Clone, Debug)]
pub struct NewRoutine {
    pub name: String,
    pub prompt: String,
    pub schedule: Schedule,
    pub conversation: ConversationTarget,
    pub home: Option<String>,
    /// Set by the user's `ai_routine_create` only; an agent's tool never
    /// names a project.
    pub project_id: Option<String>,
    pub paused: bool,
    pub tool_mode: ToolMode,
    pub permission_mode: PermissionMode,
    pub notifications: bool,
}

/// What `ai_routine_update` may change.
#[derive(Clone, Debug, Default)]
pub struct Patch {
    pub name: Option<String>,
    pub prompt: Option<String>,
    pub schedule: Option<Schedule>,
    pub conversation: Option<ConversationTarget>,
    pub tool_mode: Option<ToolMode>,
    pub permission_mode: Option<PermissionMode>,
    pub notifications: Option<bool>,
    pub paused: Option<bool>,
    /// `None` leaves the project as it is, `Some(None)` clears it and
    /// `Some(Some(id))` files the routine under `id`. Only the user's
    /// `ai_routine_update` fills it; the agent tool leaves it `None`.
    pub project_id: Option<Option<String>>,
}

/// The routine whose run should start next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Due {
    pub id: String,
    pub provider: String,
    /// The scheduled time; `None` for "run now".
    pub scheduled_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LastRun {
    pub status: RunStatus,
    pub at_ms: u64,
}

/// The project a routine is filed under, as the page shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RoutineProject {
    pub id: String,
    /// Left out when the workspace no longer has the project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `active`, `archived` or `missing`.
    pub state: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RoutineUi {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub schedule: Schedule,
    pub rule: String,
    pub conversation: ConversationTarget,
    pub home_conversation_id: Option<String>,
    pub origin: RoutineOrigin,
    /// The project the routine is filed under, as stored; left out without
    /// one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// What that project is now; filled in by the shell core, which knows
    /// the workspace. Left out without a project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<RoutineProject>,
    pub tool_mode: ToolMode,
    pub permission_mode: PermissionMode,
    pub provider: String,
    pub model: String,
    pub paused: bool,
    pub notifications: bool,
    /// A finite schedule that ran and has no next run is shown as
    /// completed. Neither paused nor active.
    pub completed: bool,
    pub next_run_at_ms: Option<u64>,
    pub last: Option<LastRun>,
    /// Most recent first.
    pub history: Vec<Run>,
}

/// The run that ended last since the core started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LastFinished {
    pub routine_id: String,
    pub name: String,
    pub notifications: bool,
    pub status: RunStatus,
    pub finished_at_ms: u64,
    /// The conversation the run wrote to, if it got that far and the
    /// conversation was kept.
    pub conversation_id: Option<String>,
    pub home_conversation_id: Option<String>,
    pub delivered: bool,
}

/// The run in progress.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RunningRoutine {
    pub routine_id: String,
    pub name: String,
    pub started_at_ms: u64,
    /// The conversation it writes to, once its message is stored.
    pub conversation_id: Option<String>,
}

/// `ai.routines` of the published state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RoutinesUi {
    /// In the order they were created.
    pub items: Vec<RoutineUi>,
    /// The display name of the effective time zone.
    pub timezone: String,
    pub timezone_key: String,
    pub timezone_follows_system: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone_missing: Option<String>,
    pub error: Option<String>,
    /// Filled in by the shell core while a run is in progress.
    pub running: Option<RunningRoutine>,
    pub last_finished: Option<LastFinished>,
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn new_id() -> String {
    format!("r_{}", Uuid::new_v4().simple())
}

/// A routine identifier in the form emitted by the store.
pub fn valid_id(id: &str) -> bool {
    id.strip_prefix("r_").is_some_and(|hex| {
        hex.len() == 32
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// A text as it is stored: line breaks as `\n`, no blank edges, 1 to `max`
/// characters, no control characters but line breaks and tabs.
fn clean_text(input: &str, max: usize, empty: &str, too_long: &str) -> Result<String, String> {
    let text = input.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim();
    if text.is_empty() {
        return Err(empty.into());
    }
    if text.chars().count() > max {
        return Err(too_long.into());
    }
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err(BAD_CHARS.into());
    }
    Ok(text.to_owned())
}

pub(crate) fn clean_name(input: &str) -> Result<String, String> {
    let name = clean_text(input, MAX_NAME_CHARS, NAME_EMPTY, NAME_TOO_LONG)?;
    if name.contains(['\n', '\t']) {
        return Err(BAD_CHARS.into());
    }
    Ok(name)
}

pub(crate) fn clean_prompt(input: &str) -> Result<String, String> {
    clean_text(input, MAX_PROMPT_CHARS, PROMPT_EMPTY, PROMPT_TOO_LONG)
}

/// The id of a project as it is stored. Whether the workspace has the
/// project is for the shell core to say; a project that is gone later does
/// not make the routine invalid.
fn clean_project_id(id: &str) -> Result<String, String> {
    if id.is_empty() || id.len() > MAX_ID_BYTES || id.chars().any(char::is_control) {
        return Err(BAD_PROJECT.into());
    }
    Ok(id.to_owned())
}

fn valid_provider(provider: &str, model: &str) -> bool {
    matches!(provider, "openai-codex" | "claude-code")
        && !model.is_empty()
        && model.chars().count() <= MAX_MODEL_CHARS
}

/// A reason as it is stored in a run.
pub fn clean_reason(reason: &str) -> String {
    reason.trim().chars().take(MAX_REASON_CHARS).collect()
}

// ---------------------------------------------------------------- store

pub struct Routines {
    directory: PathBuf,
    data: Data,
    /// "Run now" requests that wait for their turn, in the order they came.
    manual: Vec<String>,
    last_finished: Option<LastFinished>,
    error: Option<String>,
    /// The original file could not be read or moved aside: it is never
    /// replaced, so nothing is saved until the next start.
    blocked: bool,
    /// The exact v1 bytes, until the backup and v2 replace both succeed.
    migration: Option<Vec<u8>>,
    last_observed_ms: Option<u64>,
}

enum ReadFault {
    Io,
    Corrupt,
}

struct LoadedData {
    data: Data,
    migration: Option<Vec<u8>>,
}

/// Definitions from one durable snapshot, before the scheduler observes them.
#[derive(Default)]
pub struct SavedRoutines {
    pub timezone_key: String,
    pub routines: Vec<SavedRoutine>,
}

pub struct SavedRoutine {
    pub definition: Routine,
    /// The rule as written in v2. V1 stored a structured schedule instead.
    pub rule: Option<String>,
}

/// Reads and validates the opened routine file without updating any store files.
pub fn read_saved(file: File, zone: &dyn TimeZone) -> Result<SavedRoutines, &'static str> {
    const INVALID: &str = "저장된 루틴 파일이 손상되었거나 지원하지 않는 형식입니다.";
    let bytes = read_bytes(file).map_err(|fault| match fault {
        ReadFault::Io => "저장된 루틴 파일을 읽지 못했습니다.",
        ReadFault::Corrupt => INVALID,
    })?;
    let mut rules = Vec::new();
    let data = parse(&bytes, zone, Some(&mut rules)).ok_or(INVALID)?;
    let mut rules = rules.into_iter();
    Ok(SavedRoutines {
        timezone_key: data.timezone,
        routines: data
            .routines
            .into_iter()
            .map(|definition| SavedRoutine {
                definition,
                rule: rules.next(),
            })
            .collect(),
    })
}

impl Routines {
    /// Loads the routines below `data_dir` (`<profile>\naru`). A missing
    /// file is an empty store.
    pub(crate) fn empty(data_dir: &Path) -> Self {
        Self {
            directory: data_dir.join(DIRECTORY_NAME),
            data: Data::default(),
            manual: Vec::new(),
            last_finished: None,
            error: None,
            blocked: false,
            migration: None,
            last_observed_ms: None,
        }
    }

    pub fn load(data_dir: &Path, zone: &dyn TimeZone) -> Self {
        let mut store = Self::empty(data_dir);
        let path = store.directory.join(FILE_NAME);
        match read(&path, zone) {
            Ok(Some(LoadedData { data, migration })) => {
                store.data = data;
                store.migration = migration;
                if store.migration.is_some() {
                    let mut data = store.data.clone();
                    data.version = VERSION;
                    store.keep(data, zone);
                }
            }
            Ok(None) => {}
            Err(ReadFault::Io) => {
                store.error = Some(UNREADABLE.into());
                store.blocked = true;
            }
            Err(ReadFault::Corrupt) => {
                let aside = path.with_file_name(format!("{FILE_NAME}.corrupt-{}", unix_millis()));
                // An earlier preserved file of the same name is never replaced.
                if !aside.exists() && fs::rename(&path, &aside).is_ok() {
                    store.error = Some(CORRUPT.into());
                } else {
                    store.error = Some(CORRUPT_KEPT.into());
                    store.blocked = true;
                }
            }
        }
        store
    }

    pub fn items(&self) -> &[Routine] {
        &self.data.routines
    }

    pub fn get(&self, id: &str) -> Option<&Routine> {
        self.data.routines.iter().find(|routine| routine.id == id)
    }

    pub(crate) fn migration_pending(&self) -> bool {
        self.migration.is_some()
    }

    /// Resolves a pending migration before a caller that requires a durable
    /// result attempts to edit the named routine.
    pub(crate) fn finish_migration_for(&mut self, id: &str, zone: &dyn TimeZone) -> Result<(), String> {
        self.index(id)?;
        if !self.migration_pending() {
            return Ok(());
        }
        let data = self.data.clone();
        let result = self.write(&data, zone);
        self.error = result.as_ref().err().cloned();
        result
    }

    fn index(&self, id: &str) -> Result<usize, String> {
        self.data
            .routines
            .iter()
            .position(|routine| routine.id == id)
            .ok_or_else(|| NOT_FOUND.into())
    }

    /// Stores a new routine and returns its id. `provider` and `model` are
    /// what is selected now.
    pub fn create(
        &mut self,
        new: NewRoutine,
        provider: &str,
        model: &str,
        now_ms: u64,
        zone: &dyn TimeZone,
    ) -> Result<String, String> {
        let name = clean_name(&new.name)?;
        let prompt = clean_prompt(&new.prompt)?;
        let schedule = new
            .schedule
            .checked(minute_floor(to_local(zone, now_ms as i64)))?;
        if !new.conversation.valid() {
            return Err(BAD_CONVERSATION.into());
        }
        if !valid_provider(provider, model) {
            return Err(BAD_MODEL.into());
        }
        let project_id = new
            .project_id
            .as_deref()
            .map(clean_project_id)
            .transpose()?;
        if self.data.routines.len() >= MAX_ROUTINES {
            return Err(TOO_MANY.into());
        }
        let mut routine = Routine {
            id: new_id(),
            name,
            prompt,
            schedule,
            conversation: new.conversation,
            origin: if new.home.is_some() {
                RoutineOrigin::Conversation
            } else {
                RoutineOrigin::Page
            },
            home: new.home,
            project_id,
            tool_mode: new.tool_mode,
            permission_mode: new.permission_mode,
            provider: provider.into(),
            model: model.into(),
            paused: false,
            notifications: new.notifications,
            anchor_ms: now_ms,
            next_run_at_ms: None,
            last_scheduled_at_ms: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            history: Vec::new(),
        };
        routine.next_run_at_ms = routine.first_after(now_ms, zone);
        if routine.next_run_at_ms.is_none() {
            return Err(routine.schedule.no_future_run());
        }
        routine.set_paused(new.paused, now_ms, zone);
        let id = routine.id.clone();
        let mut data = self.data.clone();
        if data.routines.is_empty() {
            // Nothing was calculated with the zone the file names.
            data.timezone = zone.key();
        }
        data.routines.push(routine);
        self.commit(data, zone)?;
        Ok(id)
    }

    pub fn set_home(&mut self, id: &str, home: String, zone: &dyn TimeZone) -> Result<(), String> {
        let index = self.index(id)?;
        let mut data = self.data.clone();
        data.routines[index].home = Some(home);
        self.commit(data, zone)
    }

    /// Changes what the patch names. A new schedule starts counting now and
    /// the next run is calculated from it.
    pub fn update(
        &mut self,
        id: &str,
        patch: Patch,
        now_ms: u64,
        zone: &dyn TimeZone,
    ) -> Result<(), String> {
        let index = self.index(id)?;
        let mut data = self.data.clone();
        let routine = &mut data.routines[index];
        if let Some(name) = &patch.name {
            routine.name = clean_name(name)?;
        }
        if let Some(prompt) = &patch.prompt {
            routine.prompt = clean_prompt(prompt)?;
        }
        if let Some(conversation) = patch.conversation {
            if !conversation.valid() {
                return Err(BAD_CONVERSATION.into());
            }
            routine.conversation = conversation;
        }
        if let Some(tool_mode) = patch.tool_mode {
            routine.tool_mode = tool_mode;
        }
        if let Some(permission_mode) = patch.permission_mode {
            routine.permission_mode = permission_mode;
        }
        if let Some(notifications) = patch.notifications {
            routine.notifications = notifications;
        }
        match &patch.project_id {
            // Left out: the project stays, whatever it is now.
            None => {}
            Some(None) => routine.project_id = None,
            Some(Some(project)) => routine.project_id = Some(clean_project_id(project)?),
        }
        if let Some(schedule) = patch.schedule {
            let schedule = schedule.checked(minute_floor(to_local(zone, now_ms as i64)))?;
            if schedule != routine.schedule {
                routine.schedule = schedule;
                routine.anchor_ms = now_ms;
                routine.last_scheduled_at_ms = None;
                let next = routine.first_after(now_ms, zone);
                if next.is_none() {
                    return Err(routine.schedule.no_future_run());
                }
                if !routine.paused {
                    routine.next_run_at_ms = next;
                }
            }
        }
        if let Some(paused) = patch.paused {
            routine.set_paused(paused, now_ms, zone);
        }
        if *routine == self.data.routines[index] {
            return if patch.paused.is_some() {
                Ok(())
            } else {
                Err(NOTHING_TO_CHANGE.into())
            };
        }
        routine.updated_at_ms = routine.updated_at_ms.max(now_ms);
        self.commit(data, zone)
    }

    pub fn delete(&mut self, id: &str, zone: &dyn TimeZone) -> Result<(), String> {
        self.delete_all(&[id.to_owned()], zone)
    }

    pub fn delete_all(&mut self, ids: &[String], zone: &dyn TimeZone) -> Result<(), String> {
        for id in ids {
            self.index(id)?;
        }
        let mut data = self.data.clone();
        data.routines.retain(|routine| !ids.contains(&routine.id));
        self.commit(data, zone)?;
        self.manual.retain(|waiting| !ids.contains(waiting));
        Ok(())
    }

    /// Pauses a routine or lets it go on. What was due in between is not
    /// made up for: the next run is the first one after resuming. Returns
    /// whether the state changed.
    pub fn set_paused(
        &mut self,
        id: &str,
        paused: bool,
        now_ms: u64,
        zone: &dyn TimeZone,
    ) -> Result<bool, String> {
        let index = self.index(id)?;
        if self.data.routines[index].paused == paused {
            return Ok(false);
        }
        let mut data = self.data.clone();
        let routine = &mut data.routines[index];
        routine.set_paused(paused, now_ms, zone);
        routine.updated_at_ms = routine.updated_at_ms.max(now_ms);
        self.commit(data, zone)?;
        Ok(true)
    }

    /// "Run now": the routine runs as soon as nothing else is running, once
    /// however often it is asked for until then.
    pub fn request_run(&mut self, id: &str) -> Result<(), String> {
        self.index(id)?;
        if !self.manual.iter().any(|waiting| waiting == id) {
            self.manual.push(id.to_owned());
        }
        Ok(())
    }

    /// Takes back a "run now" request that has not started.
    pub fn cancel_request(&mut self, id: &str) {
        self.manual.retain(|waiting| waiting != id);
    }

    /// Looks at the wall clock and the time zone as they are now. Call it on
    /// every wake-up: the clock may have jumped (sleep, a new time) and the
    /// zone may be another one.
    ///
    /// * Another time zone: the runs still ahead are calculated again.
    /// * A clock set back: a next run further away than the schedule says is
    ///   pulled in.
    ///
    /// A run that was due while the app was closed or the computer slept
    /// stays due, however long ago, and runs once when its turn comes: the
    /// runs between it and now are not made up for
    /// (docs/CEF_R10_ROUTINES.md, 3). Nothing is recorded as missed.
    ///
    /// Returns whether anything changed.
    pub fn observe(&mut self, now_ms: u64, zone: &dyn TimeZone) -> bool {
        let moved_back = self
            .last_observed_ms
            .replace(now_ms)
            .is_none_or(|last| last > now_ms);
        if self.data.routines.is_empty() {
            return false;
        }
        let key = zone.key();
        let zone_changed = self.data.timezone != key;
        let mut data = self.data.clone();
        data.timezone = key;
        for routine in &mut data.routines {
            let Some(next) = routine.next_run_at_ms.filter(|_| !routine.paused) else {
                continue;
            };
            if next > now_ms {
                if matches!(routine.schedule, Schedule::Custom { .. })
                    && !zone_changed
                    && !moved_back
                {
                    continue;
                }
                let expected = routine.expected_next(now_ms, zone);
                if zone_changed || expected.is_some_and(|expected| expected < next) {
                    routine.next_run_at_ms = expected;
                }
            }
        }
        if data == self.data {
            return false;
        }
        self.keep(data, zone);
        true
    }

    /// Whether a run is waiting to start at `now_ms`.
    pub fn has_due(&self, now_ms: u64) -> bool {
        !self.manual.is_empty() || self.scheduled_due(now_ms).is_some()
    }

    fn scheduled_due(&self, now_ms: u64) -> Option<&Routine> {
        self.data
            .routines
            .iter()
            .filter(|routine| {
                !routine.paused && routine.next_run_at_ms.is_some_and(|n| n <= now_ms)
            })
            .min_by_key(|routine| routine.next_run_at_ms)
    }

    /// The run to start next: a "run now" request first, then the routine
    /// that has been due the longest. Call [`Self::observe`] before.
    pub fn due(&self, now_ms: u64, zone: &dyn TimeZone) -> Option<Due> {
        if let Some(routine) = self.manual.first().and_then(|id| self.get(id)) {
            return Some(Due {
                id: routine.id.clone(),
                provider: routine.provider.clone(),
                scheduled_at_ms: None,
            });
        }
        let routine = self.scheduled_due(now_ms)?;
        let first = routine.next_run_at_ms?;
        Some(Due {
            id: routine.id.clone(),
            provider: routine.provider.clone(),
            scheduled_at_ms: Some(routine.latest_due(first, now_ms, zone)),
        })
    }

    /// Advances a schedule that is due while the home is archived.
    pub fn skip_scheduled(&mut self, id: &str, now_ms: u64, zone: &dyn TimeZone) -> bool {
        let Some(routine) = self.get(id).filter(|routine| !routine.paused) else {
            return false;
        };
        let Some(first) = routine.next_run_at_ms.filter(|next| *next <= now_ms) else {
            return false;
        };
        let due = Due {
            id: id.to_owned(),
            provider: routine.provider.clone(),
            scheduled_at_ms: Some(routine.latest_due(first, now_ms, zone)),
        };
        self.begin(&due, now_ms, zone).is_some()
    }

    /// The run of `due` starts: the routine no longer waits and its next
    /// run is the first one after now. Returns the routine as it runs.
    pub fn begin(&mut self, due: &Due, now_ms: u64, zone: &dyn TimeZone) -> Option<Routine> {
        let index = self.index(&due.id).ok()?;
        match due.scheduled_at_ms {
            None => self.manual.retain(|waiting| waiting != &due.id),
            Some(scheduled) => {
                let mut data = self.data.clone();
                let routine = &mut data.routines[index];
                routine.last_scheduled_at_ms = Some(scheduled);
                routine.next_run_at_ms = routine.first_after(now_ms, zone);
                self.keep(data, zone);
            }
        }
        Some(self.data.routines[index].clone())
    }

    /// Adds the run to the history of a routine that still exists.
    pub fn record(&mut self, id: &str, run: Run, zone: &dyn TimeZone) {
        self.record_run(id, run, zone, false);
    }

    /// Records a run with a session of its own, replacing its previous entry.
    pub fn record_session_run(&mut self, id: &str, run: Run, zone: &dyn TimeZone) {
        self.record_run(id, run, zone, true);
    }

    fn record_run(&mut self, id: &str, run: Run, zone: &dyn TimeZone, replace: bool) {
        let Ok(index) = self.index(id) else {
            return;
        };
        let mut data = self.data.clone();
        data.routines[index].push_run(run, replace);
        self.keep(data, zone);
    }

    /// The run the state reports as the one that ended last.
    pub fn set_last_finished(&mut self, last: LastFinished) {
        self.last_finished = Some(last);
    }

    /// Milliseconds until the next run is due; zero when one already is.
    /// `None` when nothing is scheduled.
    pub fn next_wake_ms(&self, now_ms: u64) -> Option<u64> {
        self.data
            .routines
            .iter()
            .filter(|routine| !routine.paused)
            .filter_map(|routine| routine.next_run_at_ms)
            .min()
            .map(|next| next.saturating_sub(now_ms))
    }

    /// The view for the state in the current time zone.
    pub fn view(&self, zone: &dyn TimeZone) -> RoutinesUi {
        RoutinesUi {
            items: self
                .data
                .routines
                .iter()
                .map(|routine| RoutineUi {
                    id: routine.id.clone(),
                    name: routine.name.clone(),
                    prompt: routine.prompt.clone(),
                    schedule: routine.schedule.clone(),
                    rule: routine.rule_text(zone),
                    conversation: routine.conversation.clone(),
                    home_conversation_id: routine.home.clone(),
                    origin: routine.origin,
                    project_id: routine.project_id.clone(),
                    project: None,
                    tool_mode: routine.tool_mode,
                    permission_mode: routine.permission_mode,
                    provider: routine.provider.clone(),
                    model: routine.model.clone(),
                    paused: routine.paused,
                    notifications: routine.notifications,
                    completed: routine.completed(),
                    next_run_at_ms: routine.next_run_at_ms,
                    last: routine.history.last().map(|run| LastRun {
                        status: run.status,
                        at_ms: run.finished_at_ms,
                    }),
                    history: routine.history.iter().rev().cloned().collect(),
                })
                .collect(),
            timezone: zone.name(),
            timezone_key: zone.key(),
            timezone_follows_system: true,
            timezone_missing: None,
            error: self.error.clone(),
            running: None,
            last_finished: self.last_finished.clone(),
        }
    }

    /// A command is written before it counts. While a migration is pending,
    /// edits count in memory and will be included in the next save attempt.
    fn commit(&mut self, data: Data, zone: &dyn TimeZone) -> Result<(), String> {
        let migrating = self.migration.is_some();
        match self.write(&data, zone) {
            Ok(()) => {
                self.data = data;
                self.error = None;
                Ok(())
            }
            Err(error) => {
                self.error = Some(error.clone());
                if migrating {
                    self.data = data;
                    Ok(())
                } else {
                    Err(error)
                }
            }
        }
    }

    /// What the scheduler decided counts for this run of the app even when
    /// the file cannot be written: a run must not start twice. The failure
    /// stays in the view.
    fn keep(&mut self, data: Data, zone: &dyn TimeZone) {
        match self.write(&data, zone) {
            Ok(()) => self.error = None,
            Err(error) => self.error = Some(error),
        }
        self.data = data;
    }

    fn write(&mut self, data: &Data, zone: &dyn TimeZone) -> Result<(), String> {
        if self.blocked {
            return Err(self.error.clone().unwrap_or_else(|| UNREADABLE.to_owned()));
        }
        let mut stored = StoredData {
            version: VERSION,
            timezone: data.timezone.clone(),
            routines: Vec::with_capacity(data.routines.len()),
            once_instants: BTreeMap::new(),
        };
        for routine in &data.routines {
            if let Schedule::Once {
                at: OnceAt::UtcMs(ms),
            } = routine.schedule
            {
                stored.once_instants.insert(routine.id.clone(), ms);
            }
            let text = routine.rule_text(zone);
            stored.routines.push(routine.clone().map_schedule(|_| text));
        }
        let bytes =
            serde_json::to_vec(&stored).map_err(|_| "루틴을 직렬화하지 못했습니다.".to_owned())?;
        let failed = |error: io::Error| {
            format!("루틴을 저장하지 못했습니다. 이전 파일을 보존합니다: {error}")
        };
        fs::create_dir_all(&self.directory).map_err(failed)?;
        if let Some(original) = &self.migration {
            let backup = self.directory.join(BACKUP_NAME);
            match fs::symlink_metadata(&backup) {
                Ok(metadata) if metadata.is_file() => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    write_atomic(original, &backup, move_new).map_err(failed)?;
                }
                Ok(_) => return Err(
                    "루틴 이전본을 보존하지 못했습니다. 기존 routines.json.c9 항목을 확인하세요."
                        .into(),
                ),
                Err(error) => return Err(failed(error)),
            }
        }
        write_atomic(&bytes, &self.directory.join(FILE_NAME), replace_file).map_err(failed)?;
        self.migration = None;
        Ok(())
    }
}

fn write_atomic(
    bytes: &[u8],
    target: &Path,
    install: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let temporary = target.with_file_name(format!("{FILE_NAME}.tmp-{}", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| install(&temporary, target));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn read(path: &Path, zone: &dyn TimeZone) -> Result<Option<LoadedData>, ReadFault> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ReadFault::Io),
    };
    if !metadata.is_file() {
        // Not something this module wrote; it is left where it is.
        return Err(ReadFault::Io);
    }
    let bytes = read_bytes(File::open(path).map_err(|_| ReadFault::Io)?)?;
    let data = parse(&bytes, zone, None).ok_or(ReadFault::Corrupt)?;
    let migration = (data.version == 1).then_some(bytes);
    Ok(Some(LoadedData { data, migration }))
}

fn read_bytes(file: File) -> Result<Vec<u8>, ReadFault> {
    let metadata = file.metadata().map_err(|_| ReadFault::Io)?;
    if !metadata.is_file() {
        return Err(ReadFault::Io);
    }
    if metadata.len() > MAX_FILE_BYTES as u64 {
        return Err(ReadFault::Corrupt);
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ReadFault::Io)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(ReadFault::Corrupt);
    }
    Ok(bytes)
}

fn parse(
    bytes: &[u8],
    zone: &dyn TimeZone,
    mut saved_rules: Option<&mut Vec<String>>,
) -> Option<Data> {
    #[derive(Deserialize)]
    struct Version {
        version: u32,
    }
    let version = serde_json::from_slice::<Version>(bytes).ok()?.version;
    let data: Data = match version {
        1 => serde_json::from_slice(bytes).ok()?,
        VERSION => {
            let mut stored: StoredData = serde_json::from_slice(bytes).ok()?;
            let routines = stored
                .routines
                .into_iter()
                .map(|routine| {
                    let instant = stored.once_instants.remove(&routine.id);
                    let start = minute_floor(to_local(zone, routine.anchor_ms as i64));
                    let schedule = Schedule::from_rule_text(&routine.schedule, start, instant)?;
                    Some(routine.map_schedule(|rule| {
                        if let Some(rules) = &mut saved_rules {
                            rules.push(rule);
                        }
                        schedule
                    }))
                })
                .collect::<Option<Vec<_>>>()?;
            if !stored.once_instants.is_empty() {
                return None;
            }
            Data {
                version,
                timezone: stored.timezone,
                routines,
            }
        }
        _ => return None,
    };
    if data.routines.len() > MAX_ROUTINES {
        return None;
    }
    let mut ids = HashSet::new();
    for routine in &data.routines {
        let valid = valid_id(&routine.id)
            && ids.insert(routine.id.as_str())
            && clean_name(&routine.name).as_deref() == Ok(routine.name.as_str())
            && clean_prompt(&routine.prompt).as_deref() == Ok(routine.prompt.as_str())
            && (version != 1
                || !matches!(
                    routine.schedule,
                    Schedule::Monthly { .. } | Schedule::Custom { .. }
                ))
            && routine.schedule.clone().checked(0).as_ref() == Ok(&routine.schedule)
            && routine.conversation.valid()
            && valid_provider(&routine.provider, &routine.model)
            && routine.finished_runs() <= MAX_HISTORY
            && !(routine.paused && routine.next_run_at_ms.is_some())
            && routine.history.iter().all(|run| {
                run.reason.chars().count() <= MAX_REASON_CHARS
                    && [&run.conversation_id, &run.message_id]
                        .into_iter()
                        .flatten()
                        .all(|id| !id.is_empty() && id.len() <= MAX_ID_BYTES)
            });
        if !valid {
            return None;
        }
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_time::fake::{utc, FakeZone};
    use serde_json::{json, Value};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join(".tools")
                .join("temp")
                .join(format!("routines-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn file(&self) -> PathBuf {
            self.0.join("ai").join(FILE_NAME)
        }

        fn stored(&self) -> Value {
            serde_json::from_slice(&fs::read(self.file()).unwrap()).unwrap()
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const SEOUL: FakeZone = FakeZone::seoul();
    const NEW_YORK: FakeZone = FakeZone::new_york();

    /// The instant of a Seoul wall time.
    fn kst(year: i64, month: u32, day: u32, hour: i64, minute: i64) -> u64 {
        (utc(year, month, day, hour, minute) - 9 * HOUR_MS) as u64
    }

    fn at(year: i64, month: u32, day: u32, hour: i64, minute: i64) -> u64 {
        utc(year, month, day, hour, minute) as u64
    }

    fn daily(time: &str) -> Schedule {
        Schedule::Daily {
            time: time.into(),
            weekdays: None,
        }
    }

    fn weekdays(time: &str, days: &[u8]) -> Schedule {
        Schedule::Daily {
            time: time.into(),
            weekdays: Some(days.to_vec()),
        }
    }

    fn interval(minutes: u32) -> Schedule {
        Schedule::Interval { minutes }
    }

    fn new(name: &str, schedule: Schedule) -> NewRoutine {
        NewRoutine {
            name: name.into(),
            prompt: format!("{name} 질문"),
            schedule,
            conversation: ConversationTarget::NEW,
            home: None,
            project_id: None,
            paused: false,
            tool_mode: ToolMode::Off,
            permission_mode: PermissionMode::ReadOnly,
            notifications: true,
        }
    }

    fn add(
        store: &mut Routines,
        name: &str,
        schedule: Schedule,
        now: u64,
        zone: &FakeZone,
    ) -> String {
        store
            .create(
                new(name, schedule),
                "openai-codex",
                "fixture-echo",
                now,
                zone,
            )
            .unwrap()
    }

    fn next(store: &Routines, id: &str) -> Option<u64> {
        store.get(id).unwrap().next_run_at_ms
    }

    /// Starts the due run like the shell core does, and returns its
    /// scheduled time.
    fn start(store: &mut Routines, now: u64, zone: &FakeZone) -> Option<(String, Option<u64>)> {
        store.observe(now, zone);
        let due = store.due(now, zone)?;
        store.begin(&due, now, zone).unwrap();
        Some((due.id, due.scheduled_at_ms))
    }

    fn statuses(store: &Routines, id: &str) -> Vec<RunStatus> {
        store
            .get(id)
            .unwrap()
            .history
            .iter()
            .map(|run| run.status)
            .collect()
    }

    fn after(schedule: &Schedule, anchor: u64, after: u64, zone: &FakeZone) -> Option<u64> {
        next_after(schedule, anchor as i64, after as i64, zone).map(|run| run as u64)
    }

    #[test]
    fn every_schedule_knows_its_next_run() {
        // Thursday 2026-11-12 10:00 in Seoul.
        let now = kst(2026, 11, 12, 10, 0);
        // Daily: later today, or tomorrow when today's time has passed. A
        // run exactly at `after` is not repeated.
        assert_eq!(
            after(&daily("18:30"), 0, now, &SEOUL),
            Some(kst(2026, 11, 12, 18, 30))
        );
        assert_eq!(
            after(&daily("09:00"), 0, now, &SEOUL),
            Some(kst(2026, 11, 13, 9, 0))
        );
        assert_eq!(
            after(&daily("10:00"), 0, now, &SEOUL),
            Some(kst(2026, 11, 13, 10, 0))
        );
        assert_eq!(after(&daily("10:00"), 0, now - 1, &SEOUL), Some(now));
        // Local midnight is not UTC midnight.
        assert_eq!(
            after(&daily("00:00"), 0, now, &SEOUL),
            Some(kst(2026, 11, 13, 0, 0))
        );

        // Weekly: Thursday is 4, Monday is 1.
        let weekly = |weekday, time: &str| Schedule::Weekly {
            weekday,
            time: time.into(),
        };
        assert_eq!(
            after(&weekly(4, "18:00"), 0, now, &SEOUL),
            Some(kst(2026, 11, 12, 18, 0))
        );
        assert_eq!(
            after(&weekly(4, "09:00"), 0, now, &SEOUL),
            Some(kst(2026, 11, 19, 9, 0))
        );
        assert_eq!(
            after(&weekly(1, "09:00"), 0, now, &SEOUL),
            Some(kst(2026, 11, 16, 9, 0))
        );
        assert_eq!(
            after(&weekly(7, "23:59"), 0, now, &SEOUL),
            Some(kst(2026, 11, 15, 23, 59))
        );

        // Interval: counted from the anchor, never the anchor itself.
        let anchor = now;
        assert_eq!(
            after(&interval(120), anchor, now, &SEOUL),
            Some(now + 2 * 3_600_000)
        );
        assert_eq!(
            after(&interval(120), anchor, now + 2 * 3_600_000, &SEOUL),
            Some(now + 4 * 3_600_000)
        );
        assert_eq!(
            after(&interval(120), anchor, now + 5 * 3_600_000, &SEOUL),
            Some(now + 6 * 3_600_000)
        );
        assert_eq!(
            after(&interval(15), anchor, now - 86_400_000, &SEOUL),
            Some(now + 15 * 60_000)
        );

        // Once: a wall time of the zone or an instant; nothing after it.
        let local = Schedule::Once {
            at: OnceAt::Local("2026-11-13T15:00".into()),
        };
        let run = kst(2026, 11, 13, 15, 0);
        assert_eq!(after(&local, 0, now, &SEOUL), Some(run));
        assert_eq!(after(&local, 0, run, &SEOUL), None);
        assert_eq!(
            after(&local, 0, now, &NEW_YORK),
            Some(at(2026, 11, 13, 20, 0))
        );
        let instant = Schedule::Once {
            at: OnceAt::UtcMs(run),
        };
        assert_eq!(after(&instant, 0, now, &NEW_YORK), Some(run));
        assert_eq!(after(&instant, 0, run + 1, &SEOUL), None);
    }

    #[test]
    fn weekday_filters_skip_the_other_days() {
        // Thursday 2026-11-12 10:00 in Seoul; weekdays are Monday to Friday.
        let now = kst(2026, 11, 12, 10, 0);
        let work = weekdays("18:30", &[1, 2, 3, 4, 5]);
        let mut cursor = now;
        let mut runs = Vec::new();
        for _ in 0..4 {
            cursor = after(&work, 0, cursor, &SEOUL).unwrap();
            runs.push(cursor);
        }
        assert_eq!(
            runs,
            [
                kst(2026, 11, 12, 18, 30),
                kst(2026, 11, 13, 18, 30),
                kst(2026, 11, 16, 18, 30),
                kst(2026, 11, 17, 18, 30)
            ]
        );
        assert_eq!(
            after(&weekdays("09:00", &[6, 7]), 0, now, &SEOUL),
            Some(kst(2026, 11, 14, 9, 0))
        );
        assert_eq!(
            after(&weekdays("09:00", &[4]), 0, now, &SEOUL),
            Some(kst(2026, 11, 19, 9, 0))
        );
    }

    #[test]
    fn a_skipped_wall_time_runs_at_the_next_one_that_exists() {
        // New York, 2026-03-08: 02:00 becomes 03:00 at 07:00 UTC.
        let schedule = daily("02:30");
        let saturday = at(2026, 3, 7, 12, 0);
        let first = after(&schedule, 0, saturday, &NEW_YORK).unwrap();
        // 02:30 does not exist on the 8th: the run is at 03:00 EDT.
        assert_eq!(first, at(2026, 3, 8, 7, 0));
        // The day after, 02:30 EDT exists again: once a day, never twice.
        let second = after(&schedule, 0, first, &NEW_YORK).unwrap();
        assert_eq!(second, at(2026, 3, 9, 6, 30));
        // Before the change the same schedule ran at 02:30 EST.
        assert_eq!(
            after(&schedule, 0, at(2026, 3, 6, 12, 0), &NEW_YORK),
            Some(at(2026, 3, 7, 7, 30))
        );
        // A once routine in the gap follows the same rule.
        let once = Schedule::Once {
            at: OnceAt::Local("2026-03-08T02:15".into()),
        };
        assert_eq!(
            after(&once, 0, saturday, &NEW_YORK),
            Some(at(2026, 3, 8, 7, 0))
        );
    }

    #[test]
    fn a_repeated_wall_time_runs_once_at_its_first_instant() {
        // New York, 2026-11-01: 02:00 EDT becomes 01:00 EST at 06:00 UTC, so
        // 01:30 comes at 05:30 UTC and again at 06:30 UTC.
        let schedule = daily("01:30");
        let first = after(&schedule, 0, at(2026, 10, 31, 12, 0), &NEW_YORK).unwrap();
        assert_eq!(first, at(2026, 11, 1, 5, 30));
        // After the first 01:30 the next run is tomorrow's, not the second
        // 01:30 an hour later.
        let second = after(&schedule, 0, first, &NEW_YORK).unwrap();
        assert_eq!(second, at(2026, 11, 2, 6, 30));
        // Asked between the two 01:30s: still tomorrow.
        assert_eq!(
            after(&schedule, 0, at(2026, 11, 1, 6, 0), &NEW_YORK),
            Some(second)
        );

        // Through a store: one run on the day the hour repeats.
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &NEW_YORK);
        let id = add(
            &mut store,
            "새벽",
            schedule,
            at(2026, 10, 31, 12, 0),
            &NEW_YORK,
        );
        let mut starts = Vec::new();
        let mut now = at(2026, 10, 31, 12, 0);
        while now <= at(2026, 11, 2, 12, 0) {
            if let Some((_, scheduled)) = start(&mut store, now, &NEW_YORK) {
                starts.push(scheduled.unwrap());
            }
            now += 60_000;
        }
        assert_eq!(starts, [first, second]);
        assert_eq!(next(&store, &id), Some(at(2026, 11, 3, 6, 30)));
    }

    #[test]
    fn commands_validate_what_they_store() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let now = kst(2026, 11, 12, 10, 0);
        let mut create = |change: &dyn Fn(&mut NewRoutine)| {
            let mut routine = new("아침 뉴스", daily("09:00"));
            change(&mut routine);
            store
                .create(routine, "openai-codex", "fixture-echo", now, &SEOUL)
                .unwrap_err()
        };
        assert_eq!(create(&|r| r.name = "  ".into()), NAME_EMPTY);
        assert_eq!(create(&|r| r.name = "가".repeat(81)), NAME_TOO_LONG);
        assert_eq!(create(&|r| r.name = "두\n줄".into()), BAD_CHARS);
        assert_eq!(create(&|r| r.prompt = String::new()), PROMPT_EMPTY);
        assert_eq!(create(&|r| r.prompt = "가".repeat(4_001)), PROMPT_TOO_LONG);
        assert_eq!(create(&|r| r.prompt = "종\u{7}".into()), BAD_CHARS);
        assert_eq!(create(&|r| r.schedule = interval(0)), BAD_INTERVAL);
        assert_eq!(create(&|r| r.schedule = interval(1_441)), BAD_INTERVAL);
        for time in ["9:00", "24:00", "09:60", "0900", "09:00:00", "aa:bb", ""] {
            assert_eq!(create(&|r| r.schedule = daily(time)), BAD_TIME, "{time}");
        }
        assert_eq!(
            create(&|r| r.schedule = weekdays("09:00", &[0])),
            BAD_WEEKDAY
        );
        assert_eq!(
            create(&|r| r.schedule = weekdays("09:00", &[8])),
            BAD_WEEKDAY
        );
        assert_eq!(create(&|r| r.schedule = weekdays("09:00", &[])), NO_WEEKDAY);
        assert_eq!(
            create(&|r| {
                r.schedule = Schedule::Weekly {
                    weekday: 0,
                    time: "09:00".into(),
                }
            }),
            BAD_WEEKDAY
        );
        for text in [
            "2026-11-13 15:00",
            "2026-02-30T10:00",
            "26-11-13T15:00",
            "x",
        ] {
            assert_eq!(
                create(&|r| {
                    r.schedule = Schedule::Once {
                        at: OnceAt::Local(text.into()),
                    }
                }),
                BAD_ONCE,
                "{text}"
            );
        }
        assert_eq!(
            create(&|r| {
                r.schedule = Schedule::Once {
                    at: OnceAt::Local("2026-11-12T10:00".into()),
                }
            }),
            ONCE_PAST
        );
        assert_eq!(
            create(&|r| {
                r.schedule = Schedule::Once {
                    at: OnceAt::UtcMs(now - 1),
                }
            }),
            ONCE_PAST
        );
        assert_eq!(
            create(&|r| { r.conversation = ConversationTarget::existing("") }),
            BAD_CONVERSATION
        );
        assert_eq!(
            store
                .create(new("이름", daily("09:00")), "openai-codex", "", now, &SEOUL)
                .unwrap_err(),
            BAD_MODEL
        );
        assert!(store.items().is_empty());
        assert!(!dir.file().exists());

        // What is stored is trimmed, and weekdays are sorted once each.
        let mut routine = new("  평일 저녁 ", weekdays("18:30", &[5, 1, 3, 1]));
        routine.prompt = " 오늘 할 일을\r\n정리해 줘 ".into();
        let id = store
            .create(routine, "claude-code", "fixture-echo", now, &SEOUL)
            .unwrap();
        let stored = store.get(&id).unwrap();
        assert!(valid_id(&id));
        assert_eq!(stored.name, "평일 저녁");
        assert_eq!(stored.prompt, "오늘 할 일을\n정리해 줘");
        assert_eq!(stored.schedule, weekdays("18:30", &[1, 3, 5]));
        assert_eq!(stored.provider, "claude-code");
        assert_eq!(stored.next_run_at_ms, Some(kst(2026, 11, 13, 18, 30)));
        assert_eq!(
            store.update(&id, Patch::default(), now, &SEOUL),
            Err(NOTHING_TO_CHANGE.into())
        );
        assert_eq!(store.delete("r_missing", &SEOUL), Err(NOT_FOUND.into()));
        assert_eq!(store.request_run("r_missing"), Err(NOT_FOUND.into()));
        assert_eq!(
            store.set_paused("r_missing", true, now, &SEOUL),
            Err(NOT_FOUND.into())
        );
    }

    #[test]
    fn the_schedule_and_conversation_have_the_documented_json_shapes() {
        let parse = |value: Value| serde_json::from_value::<Schedule>(value);
        assert_eq!(
            parse(json!({"kind": "once", "at": "2026-11-13T15:00"})).unwrap(),
            Schedule::Once {
                at: OnceAt::Local("2026-11-13T15:00".into())
            }
        );
        assert_eq!(
            parse(json!({"kind": "once", "at": 1_800_000_000_000_u64})).unwrap(),
            Schedule::Once {
                at: OnceAt::UtcMs(1_800_000_000_000)
            }
        );
        assert_eq!(
            parse(json!({"kind": "interval", "minutes": 120})).unwrap(),
            interval(120)
        );
        assert_eq!(
            parse(json!({"kind": "daily", "time": "09:00", "weekdays": null})).unwrap(),
            daily("09:00")
        );
        assert_eq!(
            parse(json!({"kind": "daily", "time": "09:00"})).unwrap(),
            daily("09:00")
        );
        assert_eq!(
            parse(json!({"kind": "daily", "time": "18:30", "weekdays": [1, 5]})).unwrap(),
            weekdays("18:30", &[1, 5])
        );
        assert_eq!(
            parse(json!({"kind": "weekly", "weekday": 7, "time": "08:00"})).unwrap(),
            Schedule::Weekly {
                weekday: 7,
                time: "08:00".into()
            }
        );
        assert!(parse(json!({"kind": "hourly"})).is_err());
        assert!(parse(json!({"kind": "interval", "minutes": 30, "extra": 1})).is_err());
        assert_eq!(
            serde_json::to_value(daily("09:00")).unwrap(),
            json!({"kind": "daily", "time": "09:00", "weekdays": null})
        );

        let target = |value: Value| serde_json::from_value::<ConversationTarget>(value);
        assert_eq!(target(json!("new")).unwrap(), ConversationTarget::NEW);
        assert_eq!(
            target(json!({"conversation_id": "c1"})).unwrap(),
            ConversationTarget::existing("c1")
        );
        assert!(target(json!("old")).is_err());
        assert!(target(json!({"conversation_id": "c1", "x": 1})).is_err());
        assert_eq!(
            serde_json::to_value(ConversationTarget::NEW).unwrap(),
            json!("new")
        );
        assert_eq!(
            serde_json::to_value(ConversationTarget::existing("c1")).unwrap(),
            json!({"conversation_id": "c1"})
        );
        assert_eq!(serde_json::to_value(ToolMode::Read).unwrap(), json!("read"));
        assert!(serde_json::from_value::<ToolMode>(json!("navigate")).is_err());
    }

    #[test]
    fn a_due_run_starts_once_and_waits_without_piling_up() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let created = kst(2026, 11, 12, 10, 0);
        let id = add(&mut store, "두 시간마다", interval(120), created, &SEOUL);
        let hour = 3_600_000;
        assert_eq!(next(&store, &id), Some(created + 2 * hour));
        assert_eq!(store.next_wake_ms(created), Some(2 * hour));
        assert_eq!(store.next_wake_ms(created + hour), Some(hour));

        // Not due: nothing to start.
        assert!(!store.observe(created + hour, &SEOUL));
        assert_eq!(store.due(created + hour, &SEOUL), None);
        assert!(!store.has_due(created + hour));

        // Due, but something else is running: the shell core does not begin.
        // It stays due, once, however long it waits and however many runs
        // pass in between.
        let due_at = created + 2 * hour;
        store.observe(due_at, &SEOUL);
        assert!(store.has_due(due_at));
        assert_eq!(store.next_wake_ms(due_at + 5), Some(0));
        let waiting = store.due(due_at + 5 * hour, &SEOUL).unwrap();
        assert_eq!(waiting.id, id);
        assert_eq!(waiting.provider, "openai-codex");
        // Three more runs came due while it waited: the latest one counts.
        assert_eq!(waiting.scheduled_at_ms, Some(created + 6 * hour));
        assert_eq!(statuses(&store, &id), []);

        // It starts: one run, and the next one is after now.
        let now = due_at + 5 * hour + 60_000;
        let started = start(&mut store, now, &SEOUL).unwrap();
        assert_eq!(started, (id.clone(), Some(created + 6 * hour)));
        assert_eq!(next(&store, &id), Some(created + 8 * hour));
        assert_eq!(
            store.get(&id).unwrap().last_scheduled_at_ms,
            Some(created + 6 * hour)
        );
        assert_eq!(start(&mut store, now, &SEOUL), None);
        assert_eq!(start(&mut store, now + 1_000, &SEOUL), None);
        assert!(!store.has_due(now));
    }

    #[test]
    fn only_the_latest_missed_run_is_made_up_for_within_a_day() {
        let dir = TestDir::new();
        let created = kst(2026, 11, 12, 8, 0);
        let (daily_id, hourly_id) = {
            let mut store = Routines::load(&dir.0, &SEOUL);
            (
                add(&mut store, "아침", daily("09:00"), created, &SEOUL),
                add(&mut store, "매시간", interval(60), created, &SEOUL),
            )
        };

        // The app was closed for three days and starts at 09:30: the daily
        // run of today is 30 minutes late and runs; the three runs before
        // it are gone without a trace. The hourly routine runs once too.
        let now = kst(2026, 11, 15, 9, 30);
        let mut store = Routines::load(&dir.0, &SEOUL);
        let mut started = Vec::new();
        while let Some(run) = start(&mut store, now, &SEOUL) {
            started.push(run);
        }
        // Both have been waiting since the 12th at 09:00: the one created
        // first goes first.
        assert_eq!(
            started,
            [
                (daily_id.clone(), Some(kst(2026, 11, 15, 9, 0))),
                (hourly_id.clone(), Some(kst(2026, 11, 15, 9, 0))),
            ]
        );
        assert_eq!(next(&store, &daily_id), Some(kst(2026, 11, 16, 9, 0)));
        assert_eq!(next(&store, &hourly_id), Some(kst(2026, 11, 15, 10, 0)));
        assert_eq!(statuses(&store, &daily_id), []);
        assert_eq!(statuses(&store, &hourly_id), []);
    }

    fn patch(schedule: Schedule) -> Patch {
        Patch {
            schedule: Some(schedule),
            ..Patch::default()
        }
    }

    #[test]
    fn a_missed_run_runs_once_however_late_and_is_never_recorded_as_missed() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let created = kst(2026, 11, 9, 8, 0);
        // Monday 09:00 only.
        let id = add(
            &mut store,
            "주간 보고",
            weekdays("09:00", &[1]),
            created,
            &SEOUL,
        );
        let due = kst(2026, 11, 9, 9, 0);
        assert_eq!(next(&store, &id), Some(due));

        // A day and a millisecond late: it runs, as the one due run.
        let mut late = Routines::load(&dir.0, &SEOUL);
        assert_eq!(
            start(&mut late, due + CATCH_UP_MS + 1, &SEOUL),
            Some((id.clone(), Some(due)))
        );

        // The app was closed for fourteen weeks and two days: one run, for
        // the Monday just before now; the thirteen between are not made up
        // for, and nothing is recorded as missed.
        let now = kst(2027, 2, 17, 12, 0);
        assert!(!store.observe(now, &SEOUL));
        assert!(store.has_due(now));
        assert_eq!(
            start(&mut store, now, &SEOUL),
            Some((id.clone(), Some(kst(2027, 2, 15, 9, 0))))
        );
        assert_eq!(statuses(&store, &id), []);
        assert_eq!(next(&store, &id), Some(kst(2027, 2, 22, 9, 0)));
        assert_eq!(start(&mut store, now, &SEOUL), None);
        assert!(!store.has_due(now));

        // A routine that was due when the app was closed, whatever the
        // schedule, starts as soon as the app is back.
        let every_minute = add(&mut store, "매분", interval(1), now, &SEOUL);
        assert_eq!(next(&store, &every_minute), Some(now + 60_000));
        let back = now + 400 * 86_400_000;
        let (started, scheduled) = start(&mut store, back, &SEOUL).unwrap();
        assert_eq!(started, every_minute);
        assert_eq!(scheduled, Some(back - back % 60_000));
        assert_eq!(statuses(&store, &every_minute), []);
    }

    #[test]
    fn a_once_routine_that_ran_is_completed_and_stays_so() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let created = kst(2026, 11, 10, 9, 0);
        let once = |text: &str| Schedule::Once {
            at: OnceAt::Local(text.into()),
        };
        let id = add(
            &mut store,
            "한 번",
            once("2026-11-11T12:00"),
            created,
            &SEOUL,
        );
        let completed = |store: &Routines, id: &str| {
            serde_json::to_value(store.view(&SEOUL)).unwrap()["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["id"] == id)
                .unwrap()["completed"]
                .clone()
        };
        assert_eq!(completed(&store, &id), json!(false));

        // Missed by days: it runs once, then there is nothing left.
        let now = kst(2026, 11, 13, 12, 0);
        assert_eq!(
            start(&mut store, now, &SEOUL),
            Some((id.clone(), Some(kst(2026, 11, 11, 12, 0))))
        );
        assert!(store.get(&id).unwrap().completed());
        let other = add(&mut store, "매일", daily("09:00"), now, &SEOUL);
        assert_eq!(completed(&store, &id), json!(true));
        assert_eq!(completed(&store, &other), json!(false));
        assert_eq!(next(&store, &id), None);
        assert_eq!(statuses(&store, &id), []);
        for later in [now + 1, now + 30 * 86_400_000] {
            store.observe(later, &SEOUL);
            assert_ne!(store.due(later, &SEOUL).map(|due| due.id), Some(id.clone()));
        }
        // It is stored so, and found so after a restart.
        let reloaded = Routines::load(&dir.0, &SEOUL);
        assert!(reloaded.get(&id).unwrap().completed());
        assert_eq!(next(&reloaded, &id), None);

        // "Run now" still works and changes nothing about the state.
        store.request_run(&id).unwrap();
        let due = store.due(now, &SEOUL).unwrap();
        assert_eq!((due.id.as_str(), due.scheduled_at_ms), (id.as_str(), None));
        store.begin(&due, now, &SEOUL).unwrap();
        assert!(store.get(&id).unwrap().completed());

        // Pausing and resuming does not run it again.
        store.set_paused(&id, true, now, &SEOUL).unwrap();
        store.set_paused(&id, false, now, &SEOUL).unwrap();
        assert_eq!(next(&store, &id), None);
        // A new time makes it a routine that waits again.
        store
            .update(&id, patch(once("2026-11-20T12:00")), now, &SEOUL)
            .unwrap();
        assert!(!store.get(&id).unwrap().completed());
        assert_eq!(next(&store, &id), Some(kst(2026, 11, 20, 12, 0)));
        // A routine that repeats is never completed.
        assert!(!store.get(&other).unwrap().completed());
    }

    #[test]
    fn the_records_of_missed_runs_of_earlier_versions_are_still_read() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let now = kst(2026, 11, 12, 10, 0);
        let id = add(&mut store, "아침", daily("09:00"), now, &SEOUL);
        store.record(
            &id,
            Run {
                started_at_ms: now - 3 * 86_400_000,
                finished_at_ms: now,
                status: RunStatus::Missed,
                reason: MISSED.into(),
                conversation_id: None,
                message_id: None,
            },
            &SEOUL,
        );
        assert_eq!(
            dir.stored()["routines"][0]["history"][0]["status"],
            "missed"
        );
        let reloaded = Routines::load(&dir.0, &SEOUL);
        assert_eq!(statuses(&reloaded, &id), [RunStatus::Missed]);
        let view = serde_json::to_value(reloaded.view(&SEOUL)).unwrap();
        assert_eq!(view["items"][0]["history"][0]["status"], "missed");
        assert_eq!(view["items"][0]["last"]["status"], "missed");
        assert_eq!(view["error"], Value::Null);
    }

    #[test]
    fn an_interval_is_from_one_minute_to_a_day() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let now = kst(2026, 11, 12, 10, 0);
        for minutes in [0, 1_441] {
            let error = store
                .create(
                    new("간격", interval(minutes)),
                    "openai-codex",
                    "fixture-echo",
                    now,
                    &SEOUL,
                )
                .unwrap_err();
            assert_eq!(error, BAD_INTERVAL);
        }
        assert!(BAD_INTERVAL.starts_with("반복 간격은 1분에서 1,440분"));
        let every_minute = add(&mut store, "매분", interval(1), now, &SEOUL);
        let every_day = add(&mut store, "하루", interval(1_440), now, &SEOUL);
        assert_eq!(next(&store, &every_minute), Some(now + 60_000));
        assert_eq!(next(&store, &every_day), Some(now + 86_400_000));
        // Two and a half minutes later: one run, for the latest minute that
        // is due.
        let later = now + 150_000;
        assert_eq!(
            start(&mut store, later, &SEOUL),
            Some((every_minute.clone(), Some(now + 120_000)))
        );
        assert_eq!(next(&store, &every_minute), Some(now + 180_000));
        // An edit to a shorter interval is accepted as well.
        store
            .update(&every_day, patch(interval(1)), later, &SEOUL)
            .unwrap();
        assert_eq!(next(&store, &every_day), Some(later + 60_000));
        assert_eq!(
            store.update(&every_day, patch(interval(0)), later, &SEOUL),
            Err(BAD_INTERVAL.into())
        );
    }

    #[test]
    fn a_schedule_is_described_in_words() {
        let say = |schedule: Schedule| schedule.describe(&SEOUL);
        assert_eq!(say(interval(1)), "every minute");
        assert_eq!(say(interval(30)), "every 30 minutes");
        assert_eq!(say(interval(90)), "every 90 minutes");
        assert_eq!(say(interval(60)), "every hour");
        assert_eq!(say(interval(120)), "every 2 hours");
        assert_eq!(say(daily("09:05")), "every day at 09:05");
        assert_eq!(
            say(weekdays("18:00", &[1, 3, 5])),
            "every Monday, Wednesday, Friday at 18:00"
        );
        assert_eq!(
            say(Schedule::Weekly {
                weekday: 7,
                time: "23:59".into()
            }),
            "every Sunday at 23:59"
        );
        assert_eq!(
            say(Schedule::Once {
                at: OnceAt::Local("2026-11-13T15:00".into())
            }),
            "once, on 2026-11-13 at 15:00"
        );
        // An instant is shown as the wall time of the zone.
        assert_eq!(
            say(Schedule::Once {
                at: OnceAt::UtcMs(kst(2026, 11, 13, 15, 0))
            }),
            "once, on 2026-11-13 at 15:00"
        );
    }

    #[test]
    fn the_five_preset_shapes_round_trip_through_rule_text_and_v2() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let now = kst(2026, 11, 12, 8, 0) + 12_345;
        let examples = [
            (
                Schedule::Once {
                    at: OnceAt::Local("2026-11-13T15:00".into()),
                },
                "DTSTART:20261113T150000\nRRULE:FREQ=DAILY;COUNT=1",
            ),
            (
                interval(1_440),
                "DTSTART:20261112T080012\nRRULE:FREQ=MINUTELY;INTERVAL=1440",
            ),
            (
                interval(1),
                "DTSTART:20261112T080012\nRRULE:FREQ=MINUTELY;INTERVAL=1",
            ),
            (
                daily("09:05"),
                "DTSTART:20261112T080000\nRRULE:FREQ=DAILY;BYHOUR=9;BYMINUTE=5",
            ),
            (
                weekdays("09:05", &[1, 5]),
                "DTSTART:20261112T080000\nRRULE:FREQ=DAILY;BYDAY=MO,FR;BYHOUR=9;BYMINUTE=5",
            ),
            (
                Schedule::Weekly {
                    weekday: 3,
                    time: "09:05".into(),
                },
                "DTSTART:20261112T080000\nRRULE:FREQ=WEEKLY;BYDAY=WE;BYHOUR=9;BYMINUTE=5",
            ),
            (
                Schedule::Monthly {
                    day: 31,
                    time: "09:05".into(),
                },
                "DTSTART:20261112T080000\nRRULE:FREQ=MONTHLY;BYMONTHDAY=31;BYHOUR=9;BYMINUTE=5",
            ),
            (
                Schedule::Monthly {
                    day: -1,
                    time: "09:05".into(),
                },
                "DTSTART:20261112T080000\nRRULE:FREQ=MONTHLY;BYMONTHDAY=-1;BYHOUR=9;BYMINUTE=5",
            ),
            (
                Schedule::Custom {
                    rule: "DTSTART:20261112T080000\nRRULE:FREQ=MONTHLY;BYMONTHDAY=-2;BYHOUR=9;BYMINUTE=5".into(),
                },
                "DTSTART:20261112T080000\nRRULE:FREQ=MONTHLY;BYMONTHDAY=-2;BYHOUR=9;BYMINUTE=5",
            ),
            (
                Schedule::Custom {
                    rule: "DTSTART:20261112T080000\nRRULE:FREQ=MINUTELY".into(),
                },
                "DTSTART:20261112T080000\nRRULE:FREQ=MINUTELY",
            ),
        ];
        for (schedule, _) in &examples {
            add(&mut store, "일정", schedule.clone(), now, &SEOUL);
        }
        let before = fs::read(dir.file()).unwrap();
        let stored = dir.stored();
        assert_eq!(stored["version"], 2);
        let reloaded = Routines::load(&dir.0, &SEOUL);
        assert_eq!(fs::read(dir.file()).unwrap(), before);
        assert!(!dir.file().with_file_name(BACKUP_NAME).exists());
        assert_eq!(store.items(), reloaded.items());
        assert_eq!(store.view(&SEOUL), reloaded.view(&SEOUL));
        for (index, (schedule, text)) in examples.into_iter().enumerate() {
            assert_eq!(stored["routines"][index]["schedule"], text);
            assert_eq!(reloaded.items()[index].schedule, schedule);
            assert_eq!(reloaded.view(&SEOUL).items[index].rule, text);
        }
    }

    fn legacy_file(dir: &TestDir) -> (Vec<u8>, String, u64) {
        let mut store = Routines::load(&dir.0, &SEOUL);
        let now = kst(2026, 11, 12, 8, 0);
        let instant = kst(2026, 11, 13, 15, 0) + 1_234;
        let id = add(
            &mut store,
            "한 번",
            Schedule::Once {
                at: OnceAt::UtcMs(instant),
            },
            now,
            &SEOUL,
        );
        let mut legacy = store.data;
        legacy.version = 1;
        let bytes = serde_json::to_vec_pretty(&legacy).unwrap();
        fs::write(dir.file(), &bytes).unwrap();
        (bytes, id, instant)
    }

    #[test]
    fn saved_v1_snapshot_leaves_the_file_and_next_run_intact() {
        let dir = TestDir::new();
        let (original, id, instant) = legacy_file(&dir);
        let saved = read_saved(File::open(dir.file()).unwrap(), &NEW_YORK).unwrap();

        assert_eq!(saved.timezone_key, SEOUL.key());
        let routine = &saved.routines[0];
        assert_eq!(routine.definition.id, id);
        assert_eq!(routine.definition.next_run_at_ms, Some(instant));
        assert_eq!(
            routine.definition.schedule,
            Schedule::Once {
                at: OnceAt::UtcMs(instant)
            }
        );
        assert_eq!(routine.rule, None);
        assert_eq!(fs::read(dir.file()).unwrap(), original);
        assert!(!dir.file().with_file_name(BACKUP_NAME).exists());
    }

    #[test]
    fn saved_v2_snapshot_uses_the_stored_rule_instead_of_the_current_zone() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let now = kst(2026, 11, 12, 8, 0);
        let instant = kst(2026, 11, 13, 15, 0) + 1_234;
        let id = add(
            &mut store,
            "한 번",
            Schedule::Once {
                at: OnceAt::UtcMs(instant),
            },
            now,
            &SEOUL,
        );
        let saved = read_saved(File::open(dir.file()).unwrap(), &NEW_YORK).unwrap();

        assert_eq!(saved.timezone_key, SEOUL.key());
        let routine = &saved.routines[0];
        assert_eq!(&routine.definition, store.get(&id).unwrap());
        assert_eq!(
            routine.rule.as_deref(),
            Some("DTSTART:20261113T150001\nRRULE:FREQ=DAILY;COUNT=1")
        );
    }

    #[test]
    fn v1_migration_keeps_the_original_bytes_and_once_instant() {
        let dir = TestDir::new();
        let (original, id, instant) = legacy_file(&dir);
        let migrated = Routines::load(&dir.0, &SEOUL);
        assert_eq!(migrated.view(&SEOUL).error, None);
        assert_eq!(
            fs::read(dir.file().with_file_name(BACKUP_NAME)).unwrap(),
            original
        );
        let stored = dir.stored();
        assert_eq!(stored["version"], 2);
        assert_eq!(
            stored["routines"][0]["schedule"],
            "DTSTART:20261113T150001\nRRULE:FREQ=DAILY;COUNT=1"
        );
        assert_eq!(stored["once_instants"][&id], instant);
        let mut reloaded = Routines::load(&dir.0, &NEW_YORK);
        assert_eq!(migrated.items(), reloaded.items());
        assert!(reloaded.observe(kst(2026, 11, 12, 8, 0), &NEW_YORK));
        assert_eq!(next(&reloaded, &id), Some(instant));
        assert_eq!(
            reloaded.view(&NEW_YORK).items[0].rule,
            "DTSTART:20261113T010001\nRRULE:FREQ=DAILY;COUNT=1"
        );
    }

    #[test]
    fn v1_migration_leaves_an_earlier_backup_alone() {
        let dir = TestDir::new();
        legacy_file(&dir);
        let backup = dir.file().with_file_name(BACKUP_NAME);
        fs::write(&backup, b"earlier backup").unwrap();
        let migrated = Routines::load(&dir.0, &SEOUL);
        assert_eq!(migrated.view(&SEOUL).error, None);
        assert_eq!(dir.stored()["version"], 2);
        assert_eq!(fs::read(backup).unwrap(), b"earlier backup");
    }

    #[test]
    fn a_failed_migration_is_retried_with_the_next_save() {
        let dir = TestDir::new();
        let (original, id, _) = legacy_file(&dir);
        let backup = dir.file().with_file_name(BACKUP_NAME);
        fs::create_dir(&backup).unwrap();
        let mut store = Routines::load(&dir.0, &SEOUL);
        assert!(store.view(&SEOUL).error.is_some());
        let now = kst(2026, 11, 12, 8, 0);
        store
            .update(
                &id,
                Patch {
                    name: Some("메모리에 저장".into()),
                    ..Patch::default()
                },
                now,
                &SEOUL,
            )
            .unwrap();
        assert_eq!(store.get(&id).unwrap().name, "메모리에 저장");
        assert_eq!(fs::read(dir.file()).unwrap(), original);
        fs::remove_dir(&backup).unwrap();
        add(&mut store, "추가 일정", interval(1), now, &SEOUL);
        assert_eq!(store.view(&SEOUL).error, None);
        assert_eq!(fs::read(&backup).unwrap(), original);
        let reloaded = Routines::load(&dir.0, &SEOUL);
        assert_eq!(reloaded.items(), store.items());
    }

    #[test]
    fn a_monthly_routine_skips_short_months_and_makes_up_the_latest_run() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let now = kst(2026, 1, 31, 9, 5);
        let schedule = Schedule::Monthly {
            day: 31,
            time: "09:05".into(),
        };
        let id = add(&mut store, "매월 말", schedule, now, &SEOUL);
        assert_eq!(next(&store, &id), Some(kst(2026, 3, 31, 9, 5)));
        let late = kst(2026, 6, 18, 9, 5);
        assert_eq!(
            start(&mut store, late, &SEOUL),
            Some((id.clone(), Some(kst(2026, 5, 31, 9, 5))))
        );
        assert_eq!(next(&store, &id), Some(kst(2026, 7, 31, 9, 5)));
        assert_eq!(start(&mut store, late, &SEOUL), None);
    }

    #[test]
    fn a_month_end_routine_survives_reload_and_makes_up_the_latest_run() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let now = kst(2028, 1, 31, 9, 5);
        let schedule = Schedule::Monthly {
            day: -1,
            time: "09:05".into(),
        };
        let id = add(&mut store, "매월 말", schedule.clone(), now, &SEOUL);
        let mut store = Routines::load(&dir.0, &SEOUL);
        assert_eq!(store.get(&id).unwrap().schedule, schedule);
        assert_eq!(next(&store, &id), Some(kst(2028, 2, 29, 9, 5)));
        assert_eq!(
            schedule.describe(&SEOUL),
            "on the last day of every month at 09:05"
        );

        let late = kst(2028, 5, 1, 9, 5);
        assert_eq!(
            start(&mut store, late, &SEOUL),
            Some((id.clone(), Some(kst(2028, 4, 30, 9, 5))))
        );
        let mut store = Routines::load(&dir.0, &SEOUL);
        assert_eq!(next(&store, &id), Some(kst(2028, 5, 31, 9, 5)));
        assert_eq!(start(&mut store, late, &SEOUL), None);
    }

    #[test]
    fn a_custom_routine_completes_after_its_second_scheduled_occurrence() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let now = kst(2026, 11, 12, 8, 0);
        let rule = Schedule::Custom {
            rule: "DTSTART:20261112T090000\nRRULE:FREQ=MONTHLY;COUNT=2".into(),
        };
        let id = add(&mut store, "두 번", rule.clone(), now, &SEOUL);
        let late_id = add(&mut store, "놓친 실행", rule, now, &SEOUL);
        store.request_run(&id).unwrap();
        assert_eq!(start(&mut store, now, &SEOUL), Some((id.clone(), None)));
        assert!(!store.get(&id).unwrap().completed());
        let first = kst(2026, 11, 12, 9, 0);
        let second = kst(2026, 12, 12, 9, 0);
        assert_eq!(
            start(&mut store, first, &SEOUL),
            Some((id.clone(), Some(first)))
        );
        assert!(!store.get(&id).unwrap().completed());
        store.set_paused(&id, true, first, &SEOUL).unwrap();
        assert!(!store.get(&id).unwrap().completed());
        store.set_paused(&id, false, first, &SEOUL).unwrap();
        assert_eq!(
            start(&mut store, second, &SEOUL),
            Some((late_id.clone(), Some(second)))
        );
        assert!(store.get(&late_id).unwrap().completed());
        assert_eq!(
            start(&mut store, second, &SEOUL),
            Some((id.clone(), Some(second)))
        );
        assert_eq!(start(&mut store, second, &SEOUL), None);
        assert!(store.get(&id).unwrap().completed());
        assert_eq!(next(&store, &id), None);
        let reloaded = Routines::load(&dir.0, &SEOUL);
        assert!(reloaded.get(&id).unwrap().completed());
    }

    #[test]
    fn sleep_and_a_changed_clock_follow_the_same_rules() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let created = kst(2026, 11, 12, 8, 0);
        let id = add(&mut store, "아침", daily("09:00"), created, &SEOUL);

        // The computer slept from 08:30 to 11:00: the 09:00 run starts when
        // it wakes, once.
        assert_eq!(start(&mut store, kst(2026, 11, 12, 8, 30), &SEOUL), None);
        assert_eq!(
            start(&mut store, kst(2026, 11, 12, 11, 0), &SEOUL),
            Some((id.clone(), Some(kst(2026, 11, 12, 9, 0))))
        );
        assert_eq!(next(&store, &id), Some(kst(2026, 11, 13, 9, 0)));

        // The clock is set back ten minutes before that run: it is not
        // started a second time.
        assert_eq!(start(&mut store, kst(2026, 11, 12, 8, 50), &SEOUL), None);
        assert_eq!(start(&mut store, kst(2026, 11, 12, 9, 5), &SEOUL), None);
        assert_eq!(next(&store, &id), Some(kst(2026, 11, 13, 9, 0)));

        // The clock is set forward by four days: one run (today's), and
        // nothing for the days that never happened.
        assert_eq!(
            start(&mut store, kst(2026, 11, 16, 9, 20), &SEOUL),
            Some((id.clone(), Some(kst(2026, 11, 16, 9, 0))))
        );
        assert_eq!(start(&mut store, kst(2026, 11, 16, 9, 21), &SEOUL), None);
        assert_eq!(next(&store, &id), Some(kst(2026, 11, 17, 9, 0)));
        assert_eq!(statuses(&store, &id), []);

        // The clock is set back by days: the schedule starts over from the
        // new time instead of waiting for the old next run.
        assert!(store.observe(kst(2026, 11, 13, 7, 0), &SEOUL));
        assert_eq!(next(&store, &id), Some(kst(2026, 11, 13, 9, 0)));
        assert_eq!(
            start(&mut store, kst(2026, 11, 13, 9, 0), &SEOUL),
            Some((id.clone(), Some(kst(2026, 11, 13, 9, 0))))
        );

        // Set forward by a week: again only the latest run that was due.
        assert_eq!(
            start(&mut store, kst(2026, 11, 20, 12, 0), &SEOUL),
            Some((id.clone(), Some(kst(2026, 11, 20, 9, 0))))
        );
        assert_eq!(statuses(&store, &id), []);
        assert_eq!(next(&store, &id), Some(kst(2026, 11, 21, 9, 0)));
    }

    #[test]
    fn run_now_is_asked_once_and_leaves_the_schedule_alone() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let now = kst(2026, 11, 12, 10, 0);
        let id = add(&mut store, "아침", daily("09:00"), now, &SEOUL);
        let other = add(&mut store, "저녁", daily("18:00"), now, &SEOUL);
        let scheduled = next(&store, &id);

        store.request_run(&id).unwrap();
        store.request_run(&id).unwrap();
        store.request_run(&other).unwrap();
        assert!(store.has_due(now));
        assert_eq!(start(&mut store, now, &SEOUL), Some((id.clone(), None)));
        assert_eq!(start(&mut store, now, &SEOUL), Some((other.clone(), None)));
        assert_eq!(start(&mut store, now, &SEOUL), None);
        assert_eq!(next(&store, &id), scheduled);
        assert_eq!(store.get(&id).unwrap().last_scheduled_at_ms, None);

        // A paused routine can be run by hand; a deleted one cannot, and a
        // request can be taken back.
        store.set_paused(&id, true, now, &SEOUL).unwrap();
        store.request_run(&id).unwrap();
        assert_eq!(start(&mut store, now, &SEOUL), Some((id.clone(), None)));
        store.request_run(&id).unwrap();
        store.request_run(&other).unwrap();
        store.cancel_request(&other);
        store.delete(&id, &SEOUL).unwrap();
        assert!(!store.has_due(now));
        assert_eq!(start(&mut store, now, &SEOUL), None);
    }

    #[test]
    fn a_paused_routine_does_not_run_and_resumes_from_now() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let created = kst(2026, 11, 12, 8, 0);
        let id = add(&mut store, "아침", daily("09:00"), created, &SEOUL);
        let hourly = add(&mut store, "매시간", interval(60), created, &SEOUL);

        store.set_paused(&id, true, created, &SEOUL).unwrap();
        store.set_paused(&hourly, true, created, &SEOUL).unwrap();
        store.set_paused(&id, true, created, &SEOUL).unwrap();
        assert_eq!(next(&store, &id), None);
        assert_eq!(store.next_wake_ms(created), None);
        assert_eq!(start(&mut store, kst(2026, 11, 14, 9, 30), &SEOUL), None);
        assert_eq!(statuses(&store, &id), []);
        assert_eq!(dir.stored()["routines"][0]["paused"], true);

        // Resumed two days later at 09:30: no run for the time it was
        // paused, the next one is tomorrow's; the interval counts from now.
        let resumed = kst(2026, 11, 14, 9, 30);
        store.set_paused(&id, false, resumed, &SEOUL).unwrap();
        store.set_paused(&hourly, false, resumed, &SEOUL).unwrap();
        assert_eq!(next(&store, &id), Some(kst(2026, 11, 15, 9, 0)));
        assert_eq!(next(&store, &hourly), Some(kst(2026, 11, 14, 10, 30)));
        assert_eq!(start(&mut store, resumed, &SEOUL), None);
        assert_eq!(statuses(&store, &id), []);
    }

    #[test]
    fn retrying_pause_or_resume_keeps_the_schedule_and_the_other_routine() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let created = kst(2026, 11, 12, 8, 0);
        let target = add(&mut store, "대상", interval(60), created, &SEOUL);
        let other = add(&mut store, "다른 루틴", interval(30), created, &SEOUL);
        let original_other = store.get(&other).unwrap().clone();

        let paused = created + 1_000;
        assert!(store.set_paused(&target, true, paused, &SEOUL).unwrap());
        let saved_paused = fs::read(dir.file()).unwrap();
        assert!(!store.set_paused(&target, true, paused + 1, &SEOUL).unwrap());
        assert_eq!(fs::read(dir.file()).unwrap(), saved_paused);
        assert_eq!(next(&store, &target), None);

        let resumed = created + 10_000;
        assert!(store.set_paused(&target, false, resumed, &SEOUL).unwrap());
        let saved_resumed = fs::read(dir.file()).unwrap();
        assert!(!store
            .set_paused(&target, false, resumed + 1_000, &SEOUL)
            .unwrap());
        assert_eq!(fs::read(dir.file()).unwrap(), saved_resumed);
        assert_eq!(next(&store, &target), Some(resumed + HOUR_MS as u64));
        assert_eq!(store.get(&other), Some(&original_other));
    }

    #[test]
    fn resuming_a_completed_one_time_routine_keeps_it_completed_after_a_clock_rollback() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let created = kst(2026, 11, 12, 8, 0);
        let at = kst(2026, 11, 12, 9, 0);
        let id = add(
            &mut store,
            "한 번",
            Schedule::Once {
                at: OnceAt::UtcMs(at),
            },
            created,
            &SEOUL,
        );
        assert_eq!(start(&mut store, at, &SEOUL), Some((id.clone(), Some(at))));
        assert!(store.get(&id).unwrap().completed());

        assert!(store.set_paused(&id, true, at, &SEOUL).unwrap());
        assert!(store.set_paused(&id, false, created, &SEOUL).unwrap());
        assert!(store.get(&id).unwrap().completed());
        assert_eq!(next(&store, &id), None);
        assert_eq!(start(&mut store, at, &SEOUL), None);
    }

    fn project_patch(project: Option<Option<&str>>) -> Patch {
        Patch {
            project_id: project.map(|project| project.map(str::to_owned)),
            ..Patch::default()
        }
    }

    #[test]
    fn a_routine_project_is_set_changed_and_cleared_on_its_own() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let now = kst(2026, 11, 12, 8, 0);
        let mut filed = new("묶음", daily("09:00"));
        filed.project_id = Some("p-one".into());
        let id = store
            .create(filed, "openai-codex", "fixture-echo", now, &SEOUL)
            .unwrap();
        let plain = add(&mut store, "그냥", daily("10:00"), now, &SEOUL);
        let before = store.get(&id).unwrap().clone();
        assert_eq!(before.project_id.as_deref(), Some("p-one"));
        assert_eq!(store.get(&plain).unwrap().project_id, None);

        // Left out: nothing changes, and saying nothing else is no change.
        assert_eq!(
            store.update(&id, project_patch(None), now + 1, &SEOUL),
            Err(NOTHING_TO_CHANGE.into())
        );
        // Another field leaves the project alone.
        store
            .update(
                &id,
                Patch {
                    notifications: Some(false),
                    ..Patch::default()
                },
                now + 2,
                &SEOUL,
            )
            .unwrap();
        assert_eq!(store.get(&id).unwrap().project_id.as_deref(), Some("p-one"));
        // The same project again changes nothing.
        assert_eq!(
            store.update(&id, project_patch(Some(Some("p-one"))), now + 3, &SEOUL),
            Err(NOTHING_TO_CHANGE.into())
        );

        // Another project.
        store
            .update(&id, project_patch(Some(Some("p-two"))), now + 10, &SEOUL)
            .unwrap();
        let moved = store.get(&id).unwrap().clone();
        assert_eq!(moved.project_id.as_deref(), Some("p-two"));
        assert_eq!(store.view(&SEOUL).items[0].project_id.as_deref(), Some("p-two"));

        // What runs, and when, is what it was.
        let scheduling = |routine: &Routine| {
            (
                routine.schedule.clone(),
                routine.next_run_at_ms,
                routine.anchor_ms,
                routine.tool_mode,
                routine.permission_mode,
                routine.prompt.clone(),
                routine.conversation.clone(),
                routine.provider.clone(),
                routine.model.clone(),
                routine.history.clone(),
            )
        };
        assert_eq!(scheduling(&moved), scheduling(&before));

        // An explicit clear is not the same as leaving it out.
        store
            .update(&id, project_patch(Some(None)), now + 20, &SEOUL)
            .unwrap();
        let cleared = store.get(&id).unwrap();
        assert_eq!(cleared.project_id, None);
        assert_eq!(
            store.update(&id, project_patch(Some(None)), now + 21, &SEOUL),
            Err(NOTHING_TO_CHANGE.into())
        );
        // The other routine never moved.
        assert_eq!(store.get(&plain).unwrap().project_id, None);
        // An id that cannot be one is refused and changes nothing.
        let too_long = "x".repeat(MAX_ID_BYTES + 1);
        for bad in ["", "p\n1", too_long.as_str()] {
            assert_eq!(
                store.update(&id, project_patch(Some(Some(bad))), now + 22, &SEOUL),
                Err(BAD_PROJECT.into())
            );
        }
        let mut bad = new("나쁨", daily("11:00"));
        bad.project_id = Some(String::new());
        assert_eq!(
            store.create(bad, "openai-codex", "fixture-echo", now, &SEOUL),
            Err(BAD_PROJECT.into())
        );
        assert_eq!(store.items().len(), 2);
    }

    #[test]
    fn a_routine_project_survives_a_reload_and_an_old_record_has_none() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let now = kst(2026, 11, 12, 8, 0);
        let old = add(&mut store, "옛것", daily("09:00"), now, &SEOUL);
        // Nothing is written for a routine without a project: an older build
        // that does not know the fields still reads the file.
        let stored = dir.stored();
        assert!(stored["routines"][0].get("project_id").is_none());
        let mut filed = new("새것", daily("10:00"));
        filed.project_id = Some("p-one".into());
        let id = store
            .create(filed, "openai-codex", "fixture-echo", now, &SEOUL)
            .unwrap();
        assert_eq!(dir.stored()["routines"][1]["project_id"], "p-one");

        let mut store = Routines::load(&dir.0, &SEOUL);
        assert_eq!(store.get(&old).unwrap().project_id, None);
        assert_eq!(store.get(&id).unwrap().project_id.as_deref(), Some("p-one"));
        let view = store.view(&SEOUL);
        assert_eq!(view.items[0].project_id, None);
        assert_eq!(view.items[1].project_id.as_deref(), Some("p-one"));
        // The old record takes a project like any other and an edit of
        // something else leaves the file's other fields alone.
        store
            .update(&old, project_patch(Some(Some("p-two"))), now + 1, &SEOUL)
            .unwrap();
        let store = Routines::load(&dir.0, &SEOUL);
        assert_eq!(store.get(&old).unwrap().project_id.as_deref(), Some("p-two"));
        assert_eq!(store.get(&id).unwrap().project_id.as_deref(), Some("p-one"));

        // Clearing is written as the field being gone.
        let mut store = store;
        store
            .update(&id, project_patch(Some(None)), now + 2, &SEOUL)
            .unwrap();
        assert!(dir.stored()["routines"][1].get("project_id").is_none());
        assert_eq!(Routines::load(&dir.0, &SEOUL).get(&id).unwrap().project_id, None);
    }

    #[test]
    fn a_stored_routine_without_notifications_defaults_to_on_and_can_be_turned_off() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let now = kst(2026, 11, 12, 8, 0);
        let id = add(&mut store, "아침", daily("09:00"), now, &SEOUL);
        let mut stored = dir.stored();
        stored["routines"][0]
            .as_object_mut()
            .unwrap()
            .remove("notifications");
        fs::write(dir.file(), serde_json::to_vec(&stored).unwrap()).unwrap();

        let mut store = Routines::load(&dir.0, &SEOUL);
        let original = store.get(&id).unwrap().clone();
        assert!(store.view(&SEOUL).items[0].notifications);
        store
            .update(
                &id,
                Patch {
                    notifications: Some(false),
                    ..Patch::default()
                },
                now + 1,
                &SEOUL,
            )
            .unwrap();
        let store = Routines::load(&dir.0, &SEOUL);
        assert!(!store.view(&SEOUL).items[0].notifications);
        assert_eq!(
            store.get(&id).unwrap().next_run_at_ms,
            original.next_run_at_ms
        );
    }

    #[test]
    fn editing_the_schedule_calculates_the_next_run_again() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let created = kst(2026, 11, 12, 8, 0);
        let id = add(&mut store, "아침", daily("09:00"), created, &SEOUL);
        let now = kst(2026, 11, 12, 8, 30);

        // Another name or prompt leaves the run time alone.
        let patch = Patch {
            name: Some("아침 브리핑".into()),
            prompt: Some("오늘 일정 알려 줘".into()),
            tool_mode: Some(ToolMode::Read),
            conversation: Some(ConversationTarget::existing("c1")),
            ..Patch::default()
        };
        store.update(&id, patch, now, &SEOUL).unwrap();
        let routine = store.get(&id).unwrap().clone();
        assert_eq!(routine.name, "아침 브리핑");
        assert_eq!(routine.prompt, "오늘 일정 알려 줘");
        assert_eq!(routine.tool_mode, ToolMode::Read);
        assert_eq!(routine.next_run_at_ms, Some(kst(2026, 11, 12, 9, 0)));
        assert_eq!(routine.updated_at_ms, now);
        assert_eq!(routine.provider, "openai-codex");

        // A new schedule counts from now.
        let schedule = |schedule| Patch {
            schedule: Some(schedule),
            ..Patch::default()
        };
        store
            .update(&id, schedule(daily("08:45")), now, &SEOUL)
            .unwrap();
        assert_eq!(next(&store, &id), Some(kst(2026, 11, 12, 8, 45)));
        store
            .update(&id, schedule(interval(30)), now, &SEOUL)
            .unwrap();
        assert_eq!(next(&store, &id), Some(kst(2026, 11, 12, 9, 0)));
        assert_eq!(store.get(&id).unwrap().anchor_ms, now);
        // The same schedule again is no change.
        assert_eq!(
            store.update(&id, schedule(interval(30)), now + 60_000, &SEOUL),
            Err(NOTHING_TO_CHANGE.into())
        );
        assert_eq!(store.get(&id).unwrap().anchor_ms, now);
        // A bad value changes nothing at all.
        let bad = Patch {
            name: Some("새 이름".into()),
            schedule: Some(interval(0)),
            ..Patch::default()
        };
        assert_eq!(
            store.update(&id, bad, now, &SEOUL),
            Err(BAD_INTERVAL.into())
        );
        assert_eq!(store.get(&id).unwrap().name, "아침 브리핑");

        // A once routine that already ran can be given a new time; a past
        // time is refused.
        let once = |text: &str| {
            schedule(Schedule::Once {
                at: OnceAt::Local(text.into()),
            })
        };
        store
            .update(&id, once("2026-11-12T08:40"), now, &SEOUL)
            .unwrap();
        let run_at = kst(2026, 11, 12, 8, 40);
        assert_eq!(
            start(&mut store, run_at, &SEOUL),
            Some((id.clone(), Some(run_at)))
        );
        assert_eq!(next(&store, &id), None);
        assert_eq!(start(&mut store, run_at + 60_000, &SEOUL), None);
        assert_eq!(
            store.update(&id, once("2026-11-12T08:00"), run_at, &SEOUL),
            Err(ONCE_PAST.into())
        );
        store
            .update(&id, once("2026-11-12T12:00"), run_at, &SEOUL)
            .unwrap();
        assert_eq!(next(&store, &id), Some(kst(2026, 11, 12, 12, 0)));
        assert_eq!(
            start(&mut store, kst(2026, 11, 12, 12, 0), &SEOUL),
            Some((id.clone(), Some(kst(2026, 11, 12, 12, 0))))
        );

        // Editing a paused routine keeps it paused.
        store.set_paused(&id, true, run_at, &SEOUL).unwrap();
        store
            .update(&id, schedule(daily("07:00")), run_at, &SEOUL)
            .unwrap();
        assert_eq!(next(&store, &id), None);
        assert!(store.get(&id).unwrap().paused);
    }

    #[test]
    fn a_custom_rule_that_says_what_another_kind_says_is_that_kind_at_once() {
        // 2026-11-12 08:00 as a wall time.
        let start = crate::local_time::days_from_civil(2026, 11, 12) * DAY_MS + 8 * HOUR_MS;
        let checked = |rule: &str| Schedule::Custom { rule: rule.into() }.checked(start);
        assert_eq!(
            checked("FREQ=DAILY;BYHOUR=9;BYMINUTE=0").unwrap(),
            Schedule::Daily {
                time: "09:00".into(),
                weekdays: None
            }
        );
        assert_eq!(
            checked("freq=weekly;byday=tu;byhour=18;byminute=30").unwrap(),
            Schedule::Weekly {
                weekday: 2,
                time: "18:30".into()
            }
        );
        assert_eq!(
            checked("FREQ=MONTHLY;BYMONTHDAY=15;BYHOUR=9;BYMINUTE=0").unwrap(),
            Schedule::Monthly {
                day: 15,
                time: "09:00".into()
            }
        );
        assert_eq!(
            checked("FREQ=MONTHLY;BYMONTHDAY=-1;BYHOUR=9;BYMINUTE=0").unwrap(),
            Schedule::Monthly {
                day: -1,
                time: "09:00".into()
            }
        );
        assert_eq!(
            checked("FREQ=MINUTELY;INTERVAL=45").unwrap(),
            Schedule::Interval { minutes: 45 }
        );
        // What no other kind says stays a rule, in its canonical text.
        assert_eq!(
            checked("FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,TH;BYHOUR=9;BYMINUTE=0").unwrap(),
            Schedule::Custom {
                rule: "DTSTART:20261112T080000\nRRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,TH;BYHOUR=9;BYMINUTE=0"
                    .into()
            }
        );
        assert!(checked("FREQ=DAILY;BYSETPOS=1").is_err());
    }

    #[test]
    fn an_old_v2_routine_defaults_to_read_only_and_waiting_history_survives_reload() {
        let dir = TestDir::new();
        let now = kst(2026, 11, 12, 10, 0);
        let mut store = Routines::load(&dir.0, &SEOUL);
        let id = add(&mut store, "아침", interval(1), now, &SEOUL);
        let mut old = dir.stored();
        assert_eq!(old["version"], 2);
        old["routines"][0]
            .as_object_mut()
            .unwrap()
            .remove("permission_mode");
        fs::write(dir.file(), serde_json::to_vec(&old).unwrap()).unwrap();
        store = Routines::load(&dir.0, &SEOUL);
        assert_eq!(
            store.view(&SEOUL).items[0].permission_mode,
            PermissionMode::ReadOnly
        );

        let parked = Run {
            started_at_ms: now,
            finished_at_ms: now + 1,
            status: RunStatus::Waiting,
            reason: String::new(),
            conversation_id: Some("waiting".into()),
            message_id: None,
        };
        store.record_session_run(&id, parked.clone(), &SEOUL);
        for index in 0..MAX_HISTORY as u64 {
            store.record_session_run(
                &id,
                Run {
                    started_at_ms: now + index + 2,
                    finished_at_ms: now + index + 3,
                    status: RunStatus::Completed,
                    conversation_id: Some(format!("later-{index}")),
                    ..parked.clone()
                },
                &SEOUL,
            );
        }
        let reloaded = Routines::load(&dir.0, &SEOUL);
        assert_eq!(reloaded.get(&id).unwrap().history.len(), MAX_HISTORY + 1);
        assert_eq!(reloaded.get(&id).unwrap().history[0], parked);
    }

    #[test]
    fn the_history_keeps_the_last_fifty_runs() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let now = kst(2026, 11, 12, 10, 0);
        let id = add(&mut store, "아침", daily("09:00"), now, &SEOUL);
        for index in 0..61_u64 {
            store.record(
                &id,
                Run {
                    started_at_ms: now + index,
                    finished_at_ms: now + index + 1,
                    status: if index % 2 == 0 {
                        RunStatus::Completed
                    } else {
                        RunStatus::Failed
                    },
                    reason: clean_reason(&format!(" 사유 {index} ")),
                    conversation_id: Some(format!("c{index}")),
                    message_id: Some(format!("m{index}")),
                },
                &SEOUL,
            );
        }
        // A run of a routine that is gone is dropped.
        store.record(
            "r_missing",
            store.get(&id).unwrap().history[0].clone(),
            &SEOUL,
        );
        let history = &store.get(&id).unwrap().history;
        assert_eq!(history.len(), MAX_HISTORY);
        assert_eq!(history[0].started_at_ms, now + 11);
        assert_eq!(history[49].started_at_ms, now + 60);
        assert_eq!(history[49].reason, "사유 60");

        // The view: most recent first, and `last` is the newest run.
        store.set_last_finished(LastFinished {
            routine_id: id.clone(),
            name: "아침".into(),
            notifications: true,
            status: RunStatus::Completed,
            finished_at_ms: now + 61,
            conversation_id: Some("c60".into()),
            home_conversation_id: None,
            delivered: false,
        });
        let view = serde_json::to_value(store.view(&SEOUL)).unwrap();
        assert_eq!(view["timezone"], "대한민국 표준시");
        assert_eq!(view["error"], Value::Null);
        assert_eq!(
            view["last_finished"],
            json!({"routine_id": id, "name": "아침", "status": "completed",
                "notifications": true,
                "finished_at_ms": now + 61, "conversation_id": "c60",
                "home_conversation_id": null, "delivered": false})
        );
        let item = &view["items"][0];
        assert_eq!(item["history"].as_array().unwrap().len(), 50);
        assert_eq!(
            item["history"][0],
            json!({"started_at_ms": now + 60, "finished_at_ms": now + 61,
                "status": "completed", "reason": "사유 60", "conversation_id": "c60",
                "message_id": "m60"})
        );
        assert_eq!(item["history"][49]["started_at_ms"], now + 11);
        assert_eq!(
            item["last"],
            json!({"status": "completed", "at_ms": now + 61})
        );
        assert_eq!(clean_reason(&"가".repeat(600)).chars().count(), 500);

        // The file keeps fifty too.
        let reloaded = Routines::load(&dir.0, &SEOUL);
        assert_eq!(reloaded.get(&id).unwrap().history.len(), MAX_HISTORY);
        assert_eq!(reloaded.view(&SEOUL).last_finished, None);
    }

    #[test]
    fn at_most_fifty_routines_are_kept() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        let now = kst(2026, 11, 12, 10, 0);
        for index in 0..MAX_ROUTINES {
            add(
                &mut store,
                &format!("루틴 {index}"),
                interval(60),
                now,
                &SEOUL,
            );
        }
        assert_eq!(
            store.create(
                new("하나 더", interval(60)),
                "openai-codex",
                "fixture-echo",
                now,
                &SEOUL
            ),
            Err(TOO_MANY.into())
        );
        assert_eq!(store.items().len(), MAX_ROUTINES);
        let first = store.items()[0].id.clone();
        store.delete(&first, &SEOUL).unwrap();
        add(&mut store, "하나 더", interval(60), now, &SEOUL);
        assert_eq!(Routines::load(&dir.0, &SEOUL).items().len(), MAX_ROUTINES);
    }

    #[test]
    fn routines_survive_a_restart_and_a_corrupt_file_is_kept_aside() {
        let dir = TestDir::new();
        let created = kst(2026, 11, 12, 8, 0);
        let id = {
            let mut store = Routines::load(&dir.0, &SEOUL);
            assert_eq!(store.view(&SEOUL).error, None);
            let id = add(&mut store, "아침", daily("09:00"), created, &SEOUL);
            // The run of 09:00 starts and is recorded.
            assert!(start(&mut store, kst(2026, 11, 12, 9, 0), &SEOUL).is_some());
            store.record(
                &id,
                Run {
                    started_at_ms: kst(2026, 11, 12, 9, 0),
                    finished_at_ms: kst(2026, 11, 12, 9, 1),
                    status: RunStatus::Completed,
                    reason: String::new(),
                    conversation_id: Some("c".into()),
                    message_id: Some("m".into()),
                },
                &SEOUL,
            );
            id
        };
        let stored = dir.stored();
        assert_eq!(stored["version"], 2);
        assert_eq!(stored["timezone"], "대한민국 표준시");
        assert_eq!(
            stored["routines"][0]["next_run_at_ms"],
            kst(2026, 11, 13, 9, 0)
        );
        assert_eq!(
            stored["routines"][0]["last_scheduled_at_ms"],
            kst(2026, 11, 12, 9, 0)
        );
        // No temporary file is left behind.
        let names: Vec<String> = fs::read_dir(dir.0.join("ai"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, [FILE_NAME]);

        // Restart the same day: the run of 09:00 is not started again.
        let mut store = Routines::load(&dir.0, &SEOUL);
        assert_eq!(store.items().len(), 1);
        assert_eq!(statuses(&store, &id), [RunStatus::Completed]);
        assert_eq!(start(&mut store, kst(2026, 11, 12, 9, 30), &SEOUL), None);
        // Restart the next morning after the time: that run is made up for.
        let mut store = Routines::load(&dir.0, &SEOUL);
        assert_eq!(
            start(&mut store, kst(2026, 11, 13, 9, 40), &SEOUL),
            Some((id.clone(), Some(kst(2026, 11, 13, 9, 0))))
        );
        drop(store);

        // A file this module did not write is moved aside, whatever is
        // wrong with it, and the store starts empty and usable.
        let good = fs::read(dir.file()).unwrap();
        let mut another_version: Value = serde_json::from_slice(&good).unwrap();
        another_version["version"] = json!(3);
        let mut bad_time: Value = serde_json::from_slice(&good).unwrap();
        bad_time["routines"][0]["schedule"] =
            json!("DTSTART:20261112T080000\nRRULE:FREQ=DAILY;BYHOUR=24;BYMINUTE=0");
        let mut v2_with_v1_schedule: Value = serde_json::from_slice(&good).unwrap();
        v2_with_v1_schedule["routines"][0]["schedule"] = json!({"kind": "daily", "time": "09:00"});
        let mut unknown_field: Value = serde_json::from_slice(&good).unwrap();
        unknown_field["routines"][0]["extra"] = json!(1);
        let mut twice: Value = serde_json::from_slice(&good).unwrap();
        let copy = twice["routines"][0].clone();
        twice["routines"].as_array_mut().unwrap().push(copy);
        for (index, broken) in [
            b"{ not json".to_vec(),
            another_version.to_string().into_bytes(),
            bad_time.to_string().into_bytes(),
            v2_with_v1_schedule.to_string().into_bytes(),
            unknown_field.to_string().into_bytes(),
            twice.to_string().into_bytes(),
        ]
        .into_iter()
        .enumerate()
        {
            fs::write(dir.file(), &broken).unwrap();
            let mut store = Routines::load(&dir.0, &SEOUL);
            assert!(store.items().is_empty(), "{index}");
            assert_eq!(
                store.view(&SEOUL).error.as_deref(),
                Some(CORRUPT),
                "{index}"
            );
            assert!(!dir.file().exists());
            let aside: Vec<PathBuf> = fs::read_dir(dir.0.join("ai"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| {
                    path.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("routines.json.corrupt-")
                })
                .collect();
            assert_eq!(aside.len(), 1, "{index}");
            assert_eq!(fs::read(&aside[0]).unwrap(), broken);
            // A new routine is stored and clears the message.
            add(&mut store, "새 루틴", interval(60), created, &SEOUL);
            assert_eq!(store.view(&SEOUL).error, None);
            assert_eq!(Routines::load(&dir.0, &SEOUL).items().len(), 1);
            fs::remove_file(&aside[0]).unwrap();
        }

        // Something that is not a file is left alone and nothing is saved.
        fs::remove_file(dir.file()).unwrap();
        fs::create_dir_all(dir.file()).unwrap();
        let mut store = Routines::load(&dir.0, &SEOUL);
        assert_eq!(store.view(&SEOUL).error.as_deref(), Some(UNREADABLE));
        assert_eq!(
            store.create(
                new("새 루틴", interval(60)),
                "openai-codex",
                "fixture-echo",
                created,
                &SEOUL
            ),
            Err(UNREADABLE.into())
        );
        assert!(store.items().is_empty());
        assert!(dir.file().is_dir());
    }

    #[test]
    fn another_time_zone_calculates_the_runs_ahead_again() {
        let dir = TestDir::new();
        let mut store = Routines::load(&dir.0, &SEOUL);
        // Thursday 2026-11-12 10:00 in Seoul is 20:00 on Wednesday in New
        // York (EST, UTC-5).
        let now = kst(2026, 11, 12, 10, 0);
        let morning = add(&mut store, "아침", daily("09:00"), now, &SEOUL);
        let hourly = add(&mut store, "두 시간마다", interval(120), now, &SEOUL);
        let once_local = add(
            &mut store,
            "한 번",
            Schedule::Once {
                at: OnceAt::Local("2026-11-13T15:00".into()),
            },
            now,
            &SEOUL,
        );
        let once_instant = add(
            &mut store,
            "그때 한 번",
            Schedule::Once {
                at: OnceAt::UtcMs(kst(2026, 11, 13, 15, 0)),
            },
            now,
            &SEOUL,
        );
        assert!(!store.observe(now, &SEOUL));
        assert_eq!(next(&store, &morning), Some(kst(2026, 11, 13, 9, 0)));
        assert_eq!(dir.stored()["timezone"], "대한민국 표준시");

        // The user flies to New York.
        assert!(store.observe(now + 60_000, &NEW_YORK));
        assert_eq!(dir.stored()["timezone"], "미국 동부 표준시");
        // 09:00 is now New York's 09:00 (14:00 UTC), on its Thursday.
        assert_eq!(next(&store, &morning), Some(at(2026, 11, 12, 14, 0)));
        // An interval and an instant do not depend on the zone.
        assert_eq!(next(&store, &hourly), Some(now + 2 * 3_600_000));
        assert_eq!(next(&store, &once_instant), Some(kst(2026, 11, 13, 15, 0)));
        // A wall time does.
        assert_eq!(next(&store, &once_local), Some(at(2026, 11, 13, 20, 0)));
        assert!(!store.observe(now + 120_000, &NEW_YORK));

        // Noticed at the next start as well: the file remembers the zone.
        let mut store = Routines::load(&dir.0, &SEOUL);
        assert!(store.observe(now + 180_000, &SEOUL));
        assert_eq!(next(&store, &morning), Some(kst(2026, 11, 13, 9, 0)));
        assert_eq!(next(&store, &once_local), Some(kst(2026, 11, 13, 15, 0)));

        // A run that is already due is not moved by the change: it runs.
        let due = kst(2026, 11, 13, 9, 0);
        assert!(store.observe(due + 60_000, &NEW_YORK));
        let mut started = Vec::new();
        while let Some(run) = start(&mut store, due + 60_000, &NEW_YORK) {
            started.push(run);
        }
        assert_eq!(started.len(), 2);
        assert_eq!(started[0].0, hourly);
        assert_eq!(started[1], (morning.clone(), Some(due)));
        // 00:01 UTC on the 13th is 19:01 on the 12th in New York.
        assert_eq!(next(&store, &morning), Some(at(2026, 11, 13, 14, 0)));
    }
}
