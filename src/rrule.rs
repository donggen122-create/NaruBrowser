//! The bounded recurrence rule subset used by routines. Times are supplied
//! by the caller, and floating dates use the caller's time zone.

use crate::local_time::{
    civil_from_days, days_from_civil, days_in_month, to_local, to_utc, valid_date, weekday,
    TimeZone, DAY_MS, HOUR_MS, MINUTE_MS,
};

pub(crate) const DAYS: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];
const WORK_LIMIT: usize = 300_000;
// Include neighboring local dates when seeking by UTC. A time-zone jump can
// move a candidate to another date (or even month).
const ZONE_MARGIN: i64 = 2 * DAY_MS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Frequency {
    Minutely,
    Hourly,
    Daily,
    Weekly,
    Monthly,
}

impl Frequency {
    fn name(self) -> &'static str {
        match self {
            Self::Minutely => "MINUTELY",
            Self::Hourly => "HOURLY",
            Self::Daily => "DAILY",
            Self::Weekly => "WEEKLY",
            Self::Monthly => "MONTHLY",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    Count(u32),
    Until { ms: i64, utc: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rule {
    pub(crate) start: i64,
    pub(crate) frequency: Frequency,
    pub(crate) interval: u32,
    pub(crate) days: Vec<u8>,
    pub(crate) month_days: Vec<i8>,
    pub(crate) hours: Vec<u8>,
    pub(crate) minutes: Vec<u8>,
    pub(crate) end: Option<End>,
}

fn time_error(part: &str) -> String {
    if part == "UNTIL" {
        "UNTIL은 YYYYMMDDTHHMMSS 또는 YYYYMMDDTHHMMSSZ 형식의 유효한 시각이어야 합니다.".into()
    } else {
        "DTSTART는 YYYYMMDDTHHMMSS 형식의 유효한 현지 시각이어야 합니다.".into()
    }
}

fn parse_stamp(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() != 15
        || !bytes[8].eq_ignore_ascii_case(&b'T')
        || !bytes[..8].iter().chain(&bytes[9..]).all(u8::is_ascii_digit)
    {
        return None;
    }
    let year = text[..4].parse().ok()?;
    let month = text[4..6].parse().ok()?;
    let day = text[6..8].parse().ok()?;
    let hour: i64 = text[9..11].parse().ok()?;
    let minute: i64 = text[11..13].parse().ok()?;
    let second: i64 = text[13..15].parse().ok()?;
    (year >= 1 && valid_date(year, month, day) && hour < 24 && minute < 60 && second < 60).then(
        || {
            days_from_civil(year, month, day) * DAY_MS
                + hour * HOUR_MS
                + minute * MINUTE_MS
                + second * 1_000
        },
    )
}

fn first_supported_ms() -> i64 {
    days_from_civil(1, 1, 1) * DAY_MS
}

fn last_supported_ms() -> i64 {
    days_from_civil(10_000, 1, 1) * DAY_MS - 1
}

pub(crate) fn stamp(ms: i64) -> String {
    let ms = ms.clamp(first_supported_ms(), last_supported_ms());
    let (year, month, day) = civil_from_days(ms.div_euclid(DAY_MS));
    let time = ms.rem_euclid(DAY_MS);
    let (hour, minute, second) = (
        time / HOUR_MS,
        time % HOUR_MS / MINUTE_MS,
        time % MINUTE_MS / 1_000,
    );
    format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}")
}

fn number(part: &str, value: &str, min: u32, max: u32) -> Result<u32, String> {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| value.parse::<u32>().ok())
        .flatten()
        .filter(|value| (min..=max).contains(value))
        .ok_or_else(|| format!("{part} 값은 {min}~{max} 범위의 정수여야 합니다."))
}

fn list<T: Ord>(
    part: &str,
    value: &str,
    parse: impl Fn(&str) -> Result<T, String>,
) -> Result<Vec<T>, String> {
    if value.split(',').any(str::is_empty) {
        return Err(format!("{part} 목록에 빈 값이 있습니다."));
    }
    let mut items = value.split(',').map(parse).collect::<Result<Vec<_>, _>>()?;
    items.sort_unstable();
    items.dedup();
    Ok(items)
}

fn numeric_list(part: &str, value: &str, min: u32, max: u32) -> Result<Vec<u8>, String> {
    list(part, value, |item| {
        number(part, item, min, max).map(|item| item as u8)
    })
}

fn push_numeric_part<T: ToString>(parts: &mut Vec<String>, key: &str, values: &[T]) {
    if !values.is_empty() {
        let values: Vec<_> = values.iter().map(ToString::to_string).collect();
        parts.push(format!("{key}={}", values.join(",")));
    }
}

impl Rule {
    pub(crate) fn parse(text: &str, default_start: i64) -> Result<Self, String> {
        Self::parse_with_interval_limit(text, default_start, 1_000)
    }

    // The original interval picker still accepts up to 1,440 minutes.
    // Only the store's exact interval shape may use this wider limit.
    pub(crate) fn parse_with_interval_limit(
        text: &str,
        default_start: i64,
        limit: u32,
    ) -> Result<Self, String> {
        let (mut start, mut parts) = (None, None);
        for line in text.trim().lines() {
            let line = line.trim();
            let (name, value) = line.split_once(':').unwrap_or(("RRULE", line));
            if name.to_ascii_uppercase().contains("TZID") {
                return Err("TZID는 지원하지 않습니다. 나루의 시간대를 사용하세요.".into());
            }
            match name.to_ascii_uppercase().as_str() {
                "DTSTART" if start.is_none() => {
                    start = Some(parse_stamp(value).ok_or_else(|| time_error("DTSTART"))?);
                }
                "RRULE" if parts.is_none() => parts = Some(value),
                "DTSTART" | "RRULE" => {
                    return Err(format!(
                        "{} 항목이 중복되었습니다.",
                        name.to_ascii_uppercase()
                    ))
                }
                _ => {
                    return Err(format!(
                        "{} 항목은 지원하지 않습니다.",
                        name.to_ascii_uppercase()
                    ))
                }
            }
        }
        let mut rule = Self {
            start: start.unwrap_or_else(|| default_start.div_euclid(1_000) * 1_000),
            frequency: Frequency::Daily,
            interval: 1,
            days: Vec::new(),
            month_days: Vec::new(),
            hours: Vec::new(),
            minutes: Vec::new(),
            end: None,
        };
        if !(first_supported_ms()..=last_supported_ms()).contains(&rule.start) {
            return Err(time_error("DTSTART"));
        }
        let mut seen = 0u16;
        for pair in parts.ok_or("FREQ 항목이 필요합니다.")?.split(';') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let key = key.to_ascii_uppercase();
            let bit = match key.as_str() {
                "FREQ" => 1,
                "INTERVAL" => 2,
                "BYDAY" => 4,
                "BYMONTHDAY" => 8,
                "BYHOUR" => 16,
                "BYMINUTE" => 32,
                "COUNT" => 64,
                "UNTIL" => 128,
                _ => {
                    let part = if key.is_empty() { "RRULE" } else { &key };
                    return Err(format!("{part} 항목은 지원하지 않습니다."));
                }
            };
            if seen & bit != 0 {
                return Err(format!("{key} 항목이 중복되었습니다."));
            }
            seen |= bit;
            match key.as_str() {
                "FREQ" => {
                    rule.frequency = match value.to_ascii_uppercase().as_str() {
                        "MINUTELY" => Frequency::Minutely,
                        "HOURLY" => Frequency::Hourly,
                        "DAILY" => Frequency::Daily,
                        "WEEKLY" => Frequency::Weekly,
                        "MONTHLY" => Frequency::Monthly,
                        _ => return Err(
                            "FREQ는 MINUTELY, HOURLY, DAILY, WEEKLY, MONTHLY 중 하나여야 합니다."
                                .into(),
                        ),
                    };
                }
                "INTERVAL" => rule.interval = number(&key, value, 1, limit)?,
                "BYDAY" => {
                    rule.days = list(&key, value, |item| {
                        DAYS.iter()
                            .position(|day| day.eq_ignore_ascii_case(item))
                            .map(|index| index as u8 + 1)
                            .ok_or_else(|| "BYDAY에는 숫자 접두사 없이 MO, TU, WE, TH, FR, SA, SU를 입력하세요.".into())
                    })?;
                }
                "BYMONTHDAY" => {
                    rule.month_days = list(&key, value, |item| {
                        item.parse::<i8>()
                            .ok()
                            .filter(|day| *day != 0 && (-31..=31).contains(day))
                            .ok_or_else(|| {
                                "BYMONTHDAY 값은 -31~-1 또는 1~31 범위의 정수여야 합니다.".into()
                            })
                    })?;
                }
                "BYHOUR" => rule.hours = numeric_list(&key, value, 0, 23)?,
                "BYMINUTE" => rule.minutes = numeric_list(&key, value, 0, 59)?,
                "COUNT" | "UNTIL" if rule.end.is_some() => {
                    return Err("COUNT와 UNTIL은 함께 사용할 수 없습니다.".into());
                }
                "COUNT" => rule.end = Some(End::Count(number(&key, value, 1, 100_000)?)),
                "UNTIL" => {
                    let date = value.strip_suffix(['Z', 'z']);
                    let ms = parse_stamp(date.unwrap_or(value)).ok_or_else(|| time_error(&key))?;
                    rule.end = Some(End::Until {
                        ms,
                        utc: date.is_some(),
                    });
                }
                _ => unreachable!(),
            }
        }
        if seen & 1 == 0 {
            return Err("FREQ 항목이 필요합니다.".into());
        }
        if rule.frequency == Frequency::Weekly && !rule.month_days.is_empty() {
            return Err("FREQ=WEEKLY에는 BYMONTHDAY를 사용할 수 없습니다.".into());
        }
        Ok(rule)
    }

    pub(crate) fn text(&self) -> String {
        let mut parts = vec![format!("FREQ={}", self.frequency.name())];
        if self.interval != 1 {
            parts.push(format!("INTERVAL={}", self.interval));
        }
        if !self.days.is_empty() {
            let days: Vec<_> = self
                .days
                .iter()
                .map(|day| DAYS[usize::from(*day - 1)])
                .collect();
            parts.push(format!("BYDAY={}", days.join(",")));
        }
        push_numeric_part(&mut parts, "BYMONTHDAY", &self.month_days);
        push_numeric_part(&mut parts, "BYHOUR", &self.hours);
        push_numeric_part(&mut parts, "BYMINUTE", &self.minutes);
        match self.end {
            Some(End::Count(count)) => parts.push(format!("COUNT={count}")),
            Some(End::Until { ms, utc }) => {
                let suffix = if utc { "Z" } else { "" };
                parts.push(format!("UNTIL={}{suffix}", stamp(ms)));
            }
            None => {}
        }
        format!("DTSTART:{}\nRRULE:{}", stamp(self.start), parts.join(";"))
    }

    pub(crate) fn has_end(&self) -> bool {
        self.end.is_some()
    }

    pub(crate) fn describe(&self) -> String {
        let unit = match self.frequency {
            Frequency::Minutely => "minute",
            Frequency::Hourly => "hour",
            Frequency::Daily => "day",
            Frequency::Weekly => "week",
            Frequency::Monthly => "month",
        };
        let mut text = if self.interval == 1 {
            format!("every {unit}")
        } else {
            format!("every {} {unit}s", self.interval)
        };
        if self.has_filters() {
            text.push_str(" at the times selected by the recurrence rule");
        }
        match self.end {
            Some(End::Count(count)) => text.push_str(&format!(", up to {count} occurrences")),
            Some(End::Until { .. }) => text.push_str(", through the rule's end time"),
            None => {}
        }
        text
    }

    fn has_filters(&self) -> bool {
        !self.days.is_empty()
            || !self.month_days.is_empty()
            || !self.hours.is_empty()
            || !self.minutes.is_empty()
    }

    pub(crate) fn next_after(&self, after: i64, zone: &dyn TimeZone) -> Option<i64> {
        self.search(
            after.checked_add(1)?,
            last_supported_ms() + ZONE_MARGIN,
            false,
            zone,
        )
    }

    pub(crate) fn latest_due(&self, first: i64, through: i64, zone: &dyn TimeZone) -> Option<i64> {
        self.search(first, through, true, zone)
    }

    fn search(&self, first: i64, through: i64, latest: bool, zone: &dyn TimeZone) -> Option<i64> {
        let calendar = Calendar::new(self, zone);
        let first = first.max(calendar.start_utc);
        let through = match self.end {
            Some(End::Until { ms, utc: false }) => through.min(to_utc(zone, ms)),
            Some(End::Until { ms, utc: true }) => through.min(ms),
            _ => through,
        }
        .min(last_supported_ms() + ZONE_MARGIN);
        if through < first {
            return None;
        }
        let count = match self.end {
            Some(End::Count(count)) => Some(count),
            _ => None,
        };
        // COUNT needs the rank from DTSTART. Other queries can jump
        // straight to the relevant period, including when catching up.
        let reverse = latest && count.is_none();
        let first_period = if count.is_some() {
            0
        } else {
            calendar.period(first - calendar.margin())
        };
        let last_period = calendar.period(through + calendar.margin());
        let mut period = if reverse { last_period } else { first_period };
        let mut candidates = Vec::new();
        let mut previous = None;
        let mut found = None;
        let mut occurrences = 0;
        let mut work = 0;
        while (first_period..=last_period).contains(&period) && work < WORK_LIMIT {
            if let Some(next) = calendar.skip_minutely(period, reverse) {
                period = next;
                work += 1;
                continue;
            }
            work += 1 + calendar.candidates(period, &mut candidates);
            if reverse {
                candidates.reverse();
            }
            for &run in &candidates {
                if run < calendar.start_utc || previous == Some(run) {
                    continue;
                }
                if run > through {
                    if !reverse {
                        return found;
                    }
                    continue;
                }
                previous = Some(run);
                occurrences += 1;
                if run >= first {
                    if reverse || !latest {
                        return Some(run);
                    }
                    found = Some(run);
                }
                if count == Some(occurrences) {
                    return found;
                }
            }
            period += if reverse { -1 } else { 1 };
        }
        found
    }
}

struct Calendar<'a> {
    rule: &'a Rule,
    zone: &'a dyn TimeZone,
    start_utc: i64,
    base: i64,
    step: i64,
}

fn month_index(local: i64) -> i64 {
    let (year, month, _) = civil_from_days(local.div_euclid(DAY_MS));
    year * 12 + i64::from(month - 1)
}

fn matches(list: &[u8], value: u8) -> bool {
    list.is_empty() || list.binary_search(&value).is_ok()
}

fn matches_month_day(list: &[i8], day: i8, length: i8) -> bool {
    list.binary_search(&day).is_ok() || list.binary_search(&(day - length - 1)).is_ok()
}

impl<'a> Calendar<'a> {
    fn new(rule: &'a Rule, zone: &'a dyn TimeZone) -> Self {
        let start_utc = to_utc(zone, rule.start);
        let day = rule.start.div_euclid(DAY_MS);
        let (base, unit) = match rule.frequency {
            Frequency::Minutely => (start_utc, MINUTE_MS),
            Frequency::Hourly if !rule.minutes.is_empty() => (
                start_utc - to_local(zone, start_utc).rem_euclid(HOUR_MS),
                HOUR_MS,
            ),
            Frequency::Hourly => (start_utc, HOUR_MS),
            Frequency::Daily => (day, 1),
            Frequency::Weekly => (day + 1 - i64::from(weekday(day)), 7),
            Frequency::Monthly => (month_index(rule.start), 1),
        };
        Self {
            rule,
            zone,
            start_utc,
            base,
            step: unit * i64::from(rule.interval),
        }
    }

    fn margin(&self) -> i64 {
        match self.rule.frequency {
            Frequency::Minutely | Frequency::Hourly => 0,
            _ => ZONE_MARGIN,
        }
    }

    fn period(&self, instant: i64) -> i64 {
        let position = match self.rule.frequency {
            Frequency::Minutely | Frequency::Hourly => instant,
            Frequency::Daily | Frequency::Weekly => to_local(self.zone, instant).div_euclid(DAY_MS),
            Frequency::Monthly => month_index(to_local(self.zone, instant)),
        };
        (position - self.base).div_euclid(self.step).max(0)
    }

    /// A minutely rule can discard an entire stretch of time based on its
    /// wall filters. Skip it without changing the grid of elapsed minutes.
    fn skip_minutely(&self, period: i64, reverse: bool) -> Option<i64> {
        let rule = self.rule;
        if rule.frequency != Frequency::Minutely || !rule.has_filters() {
            return None;
        }
        let instant = self.base + period * self.step;
        let offset = self.zone.offset_ms(instant);
        let local = instant + offset;
        let edge = |unit: i64| {
            let first = local.div_euclid(unit) * unit;
            if reverse {
                first
            } else {
                first + unit
            }
        };
        let time = local.rem_euclid(DAY_MS);
        let minute = (time % HOUR_MS / MINUTE_MS) as u8;
        let boundary = if !self.accepts_day(local.div_euclid(DAY_MS)) {
            edge(DAY_MS)
        } else if !matches(&rule.hours, (time / HOUR_MS) as u8) {
            edge(HOUR_MS)
        } else if !matches(&rule.minutes, minute) {
            let index = rule.minutes.partition_point(|value| *value < minute);
            let nearest = if reverse {
                index.checked_sub(1).map_or_else(
                    || i64::from(rule.minutes[rule.minutes.len() - 1]) - 60,
                    |index| i64::from(rule.minutes[index]),
                )
            } else {
                rule.minutes.get(index).map_or_else(
                    || i64::from(rule.minutes[0]) + 60,
                    |minute| i64::from(*minute),
                )
            };
            let delta = nearest - i64::from(minute) + i64::from(reverse);
            (local.div_euclid(MINUTE_MS) + delta) * MINUTE_MS
        } else {
            return None;
        } - offset;
        // A jump in local time can change the set of excluded instants.
        // Walk through it on the original grid instead.
        if self.zone.offset_ms(boundary) != offset {
            return None;
        }
        let rounding = if reverse { -1 } else { self.step - 1 };
        Some((boundary + rounding - self.base).div_euclid(self.step))
    }

    fn absolute_candidate(&self, instant: i64, out: &mut Vec<i64>) {
        let local = to_local(self.zone, instant);
        let day = local.div_euclid(DAY_MS);
        let time = local.rem_euclid(DAY_MS);
        if self.accepts_day(day)
            && matches(&self.rule.hours, (time / HOUR_MS) as u8)
            && matches(&self.rule.minutes, (time % HOUR_MS / MINUTE_MS) as u8)
            && (self.zone.offset_ms(instant - ZONE_MARGIN) == local - instant
                || to_utc(self.zone, local) == instant)
        {
            out.push(instant);
        }
    }

    fn accepts_day(&self, day: i64) -> bool {
        matches(&self.rule.days, weekday(day)) && self.accepts_month_day(day)
    }

    fn accepts_month_day(&self, day: i64) -> bool {
        if self.rule.month_days.is_empty() {
            return true;
        }
        let (year, month, day) = civil_from_days(day);
        matches_month_day(
            &self.rule.month_days,
            day as i8,
            days_in_month(year, month) as i8,
        )
    }

    fn wall_candidates(&self, day: i64, out: &mut Vec<i64>) -> usize {
        if !matches(&self.rule.days, weekday(day)) {
            return 0;
        }
        let time = self.rule.start.rem_euclid(DAY_MS);
        let hour = [(time / HOUR_MS) as u8];
        let minute = [(time % HOUR_MS / MINUTE_MS) as u8];
        let hours = if self.rule.hours.is_empty() {
            &hour[..]
        } else {
            &self.rule.hours
        };
        let minutes = if self.rule.minutes.is_empty() {
            &minute[..]
        } else {
            &self.rule.minutes
        };
        for &hour in hours {
            for &minute in minutes {
                let local = day * DAY_MS
                    + i64::from(hour) * HOUR_MS
                    + i64::from(minute) * MINUTE_MS
                    + time % MINUTE_MS;
                if (self.rule.start..=last_supported_ms()).contains(&local) {
                    out.push(to_utc(self.zone, local));
                }
            }
        }
        hours.len() * minutes.len()
    }

    fn candidates(&self, period: i64, out: &mut Vec<i64>) -> usize {
        out.clear();
        let position = self.base + period * self.step;
        let start_day = self.rule.start.div_euclid(DAY_MS);
        match self.rule.frequency {
            Frequency::Hourly if !self.rule.minutes.is_empty() => {
                // Use both sides of a change in offset (including changes by
                // fractions of an hour). Keep candidates in this elapsed hour.
                let before = self.zone.offset_ms(position);
                let after = self.zone.offset_ms(position + HOUR_MS - 1);
                for offset in [Some(before), (after != before).then_some(after)]
                    .into_iter()
                    .flatten()
                {
                    for &minute in &self.rule.minutes {
                        let wall =
                            i64::from(minute) * MINUTE_MS + self.rule.start.rem_euclid(MINUTE_MS);
                        let instant = position + (wall - position - offset).rem_euclid(HOUR_MS);
                        if self.zone.offset_ms(instant) == offset {
                            self.absolute_candidate(instant, out);
                        }
                    }
                }
                out.sort_unstable();
                self.rule.minutes.len() * if before == after { 1 } else { 2 }
            }
            Frequency::Minutely | Frequency::Hourly => {
                self.absolute_candidate(position, out);
                1
            }
            Frequency::Daily if self.accepts_month_day(position) => {
                self.wall_candidates(position, out)
            }
            Frequency::Daily => 0,
            Frequency::Weekly => {
                let default = [weekday(start_day)];
                let days = if self.rule.days.is_empty() {
                    &default[..]
                } else {
                    &self.rule.days
                };
                days.iter()
                    .map(|day| self.wall_candidates(position + i64::from(*day - 1), out))
                    .sum()
            }
            Frequency::Monthly => {
                let year = position.div_euclid(12);
                let month = position.rem_euclid(12) as u32 + 1;
                let length = days_in_month(year, month) as i8;
                let first_day = days_from_civil(year, month, 1);
                if self.rule.month_days.is_empty() {
                    let day = civil_from_days(start_day).2;
                    if day > length as u32 {
                        return 0;
                    }
                    return self.wall_candidates(first_day + i64::from(day - 1), out);
                }
                // A date such as January 31 can match both 31 and -1.
                (1..=length)
                    .filter(|day| matches_month_day(&self.rule.month_days, *day, length))
                    .map(|day| self.wall_candidates(first_day + i64::from(day - 1), out))
                    .sum()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_time::fake::{utc, FakeZone};

    const SEOUL: FakeZone = FakeZone::seoul();
    const NEW_YORK: FakeZone = FakeZone::new_york();

    fn seoul(month: u32, day: u32, hour: i64, minute: i64) -> i64 {
        to_utc(&SEOUL, utc(2026, month, day, hour, minute))
    }

    fn occurrences(text: &str, after: i64, expected: &[i64]) {
        let rule = Rule::parse(text, utc(2026, 1, 1, 8, 15)).unwrap();
        let mut cursor = after;
        for &run in expected {
            assert_eq!(rule.next_after(cursor, &SEOUL), Some(run), "{text}");
            cursor = run;
        }
        if rule.has_end() {
            assert_eq!(rule.next_after(cursor, &SEOUL), None, "{text}");
        }
        assert_eq!(
            rule.latest_due(after + 1, cursor, &SEOUL),
            expected.last().copied()
        );
    }

    #[test]
    fn rule_text_is_canonical_and_round_trips() {
        let fields = "byminute=23,9,09;byhour=15,8;byday=su,mo,MO;interval=0001;freq=monthly;bymonthday=31,01;count=10";
        let rule =
            Rule::parse(&format!("dtstart:20261112t080405\r\nrrule:{fields}\r\n"), 0).unwrap();
        let text = rule.text();
        assert_eq!(text, "DTSTART:20261112T080405\nRRULE:FREQ=MONTHLY;BYDAY=MO,SU;BYMONTHDAY=1,31;BYHOUR=8,15;BYMINUTE=9,23;COUNT=10");
        assert_eq!(Rule::parse(&text, 0).unwrap(), rule);
        let rule = Rule::parse("FREQ=MONTHLY;BYMONTHDAY=-01,31,+01,-31,-1", 0).unwrap();
        let text = rule.text();
        assert_eq!(
            text,
            "DTSTART:19700101T000000\nRRULE:FREQ=MONTHLY;BYMONTHDAY=-31,-1,1,31"
        );
        assert_eq!(Rule::parse(&text, 0).unwrap(), rule);
        assert_eq!(
            Rule::parse(
                "freq=hourly;interval=2;until=20261114t080000z",
                utc(2026, 11, 12, 8, 4)
            )
            .unwrap()
            .text(),
            "DTSTART:20261112T080400\nRRULE:FREQ=HOURLY;INTERVAL=2;UNTIL=20261114T080000Z"
        );
    }

    #[test]
    fn bad_rule_parts_are_refused_with_the_reason() {
        for (text, reason) in [
            ("", "FREQ 항목이 필요합니다."),
            ("BYHOUR=5", "FREQ 항목이 필요합니다."),
            (
                "FREQ=YEARLY",
                "FREQ는 MINUTELY, HOURLY, DAILY, WEEKLY, MONTHLY 중 하나여야 합니다.",
            ),
            (
                "FREQ=SECONDLY",
                "FREQ는 MINUTELY, HOURLY, DAILY, WEEKLY, MONTHLY 중 하나여야 합니다.",
            ),
            (
                "FREQ=DAILY;BYSETPOS=1",
                "BYSETPOS 항목은 지원하지 않습니다.",
            ),
            ("FREQ=DAILY;BYMONTH=2", "BYMONTH 항목은 지원하지 않습니다."),
            (
                "DTSTART;TZID=Asia/Seoul:20261112T080400\nRRULE:FREQ=DAILY",
                "TZID는 지원하지 않습니다. 나루의 시간대를 사용하세요.",
            ),
            (
                "DTSTART:20261112T080400Z\nRRULE:FREQ=DAILY",
                "DTSTART는 YYYYMMDDTHHMMSS 형식의 유효한 현지 시각이어야 합니다.",
            ),
            (
                "DTSTART:20260229T080400\nRRULE:FREQ=DAILY",
                "DTSTART는 YYYYMMDDTHHMMSS 형식의 유효한 현지 시각이어야 합니다.",
            ),
            (
                "FREQ=MONTHLY;BYDAY=2MO",
                "BYDAY에는 숫자 접두사 없이 MO, TU, WE, TH, FR, SA, SU를 입력하세요.",
            ),
            (
                "FREQ=WEEKLY;BYMONTHDAY=1",
                "FREQ=WEEKLY에는 BYMONTHDAY를 사용할 수 없습니다.",
            ),
            (
                "FREQ=WEEKLY;BYMONTHDAY=-1",
                "FREQ=WEEKLY에는 BYMONTHDAY를 사용할 수 없습니다.",
            ),
            (
                "FREQ=DAILY;UNTIL=20261112T080400;COUNT=2",
                "COUNT와 UNTIL은 함께 사용할 수 없습니다.",
            ),
            (
                "FREQ=MINUTELY;COUNT=2;UNTIL=20261112T080400Z",
                "COUNT와 UNTIL은 함께 사용할 수 없습니다.",
            ),
            (
                "FREQ=DAILY;UNTIL=20261312T080400",
                "UNTIL은 YYYYMMDDTHHMMSS 또는 YYYYMMDDTHHMMSSZ 형식의 유효한 시각이어야 합니다.",
            ),
            ("FREQ=DAILY;freq=MONTHLY", "FREQ 항목이 중복되었습니다."),
            (
                "RRULE:FREQ=DAILY\nrrule:FREQ=DAILY",
                "RRULE 항목이 중복되었습니다.",
            ),
            (
                "FREQ=DAILY;INTERVAL=0",
                "INTERVAL 값은 1~1000 범위의 정수여야 합니다.",
            ),
            (
                "FREQ=MINUTELY;INTERVAL=1001",
                "INTERVAL 값은 1~1000 범위의 정수여야 합니다.",
            ),
            (
                "FREQ=DAILY;COUNT=100001",
                "COUNT 값은 1~100000 범위의 정수여야 합니다.",
            ),
            (
                "FREQ=DAILY;BYMONTHDAY=0",
                "BYMONTHDAY 값은 -31~-1 또는 1~31 범위의 정수여야 합니다.",
            ),
            (
                "FREQ=DAILY;BYMONTHDAY=-32",
                "BYMONTHDAY 값은 -31~-1 또는 1~31 범위의 정수여야 합니다.",
            ),
            (
                "FREQ=DAILY;BYMONTHDAY=32",
                "BYMONTHDAY 값은 -31~-1 또는 1~31 범위의 정수여야 합니다.",
            ),
            (
                "FREQ=DAILY;BYHOUR=24",
                "BYHOUR 값은 0~23 범위의 정수여야 합니다.",
            ),
            (
                "FREQ=DAILY;BYMINUTE=60",
                "BYMINUTE 값은 0~59 범위의 정수여야 합니다.",
            ),
            ("FREQ=DAILY;BYDAY=", "BYDAY 목록에 빈 값이 있습니다."),
            ("FREQ=DAILY;BYHOUR=1,,2", "BYHOUR 목록에 빈 값이 있습니다."),
        ] {
            assert_eq!(Rule::parse(text, 0).unwrap_err(), reason, "{text}");
        }
    }

    #[test]
    fn minutely_and_hourly_rules_count_elapsed_time_and_use_local_filters() {
        let before = seoul(1, 1, 8, 0); // Thursday
        occurrences(
            "FREQ=MINUTELY;INTERVAL=2;COUNT=3",
            before,
            &[seoul(1, 1, 8, 15), seoul(1, 1, 8, 17), seoul(1, 1, 8, 19)],
        );
        occurrences(
            "FREQ=MINUTELY;BYDAY=FR;BYMONTHDAY=2;BYHOUR=8;BYMINUTE=19;COUNT=1",
            before,
            &[seoul(1, 2, 8, 19)],
        );
        occurrences(
            "FREQ=HOURLY;INTERVAL=3;COUNT=3",
            before,
            &[seoul(1, 1, 8, 15), seoul(1, 1, 11, 15), seoul(1, 1, 14, 15)],
        );
        occurrences(
            "FREQ=HOURLY;INTERVAL=2;BYDAY=TH;BYHOUR=8,10;BYMINUTE=0,30;COUNT=3",
            before,
            &[seoul(1, 1, 8, 30), seoul(1, 1, 10, 0), seoul(1, 1, 10, 30)],
        );
    }

    #[test]
    fn daily_and_weekly_rules_use_wall_times_and_monday_weeks() {
        let before = seoul(1, 1, 8, 0);
        occurrences(
            "FREQ=DAILY;INTERVAL=2;COUNT=2",
            before,
            &[seoul(1, 1, 8, 15), seoul(1, 3, 8, 15)],
        );
        occurrences(
            "FREQ=DAILY;BYDAY=FR;BYMONTHDAY=2;BYHOUR=8,9;BYMINUTE=0,30;COUNT=4",
            before,
            &[
                seoul(1, 2, 8, 0),
                seoul(1, 2, 8, 30),
                seoul(1, 2, 9, 0),
                seoul(1, 2, 9, 30),
            ],
        );
        occurrences(
            "FREQ=WEEKLY;INTERVAL=2;COUNT=2",
            before,
            &[seoul(1, 1, 8, 15), seoul(1, 15, 8, 15)],
        );
        occurrences(
            "FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,TH;BYHOUR=9;BYMINUTE=0;COUNT=3",
            before,
            &[seoul(1, 1, 9, 0), seoul(1, 12, 9, 0), seoul(1, 15, 9, 0)],
        );
    }

    #[test]
    fn monthly_rules_skip_months_without_the_selected_day() {
        let before = seoul(1, 1, 8, 0);
        occurrences(
            "DTSTART:20260131T081500\nRRULE:FREQ=MONTHLY;COUNT=3",
            before,
            &[
                seoul(1, 31, 8, 15),
                seoul(3, 31, 8, 15),
                seoul(5, 31, 8, 15),
            ],
        );
        occurrences(
            "FREQ=MONTHLY;INTERVAL=2;BYMONTHDAY=1,31;BYDAY=SU;BYHOUR=12;BYMINUTE=5;COUNT=2",
            before,
            &[seoul(3, 1, 12, 5), seoul(5, 31, 12, 5)],
        );
    }

    #[test]
    fn signed_month_days_count_each_date_once_in_calendar_order() {
        let before = seoul(1, 1, 8, 0);
        occurrences(
            "FREQ=MONTHLY;BYMONTHDAY=31,-1,31,-2;COUNT=5",
            before,
            &[
                seoul(1, 30, 8, 15),
                seoul(1, 31, 8, 15),
                seoul(2, 27, 8, 15),
                seoul(2, 28, 8, 15),
                seoul(3, 30, 8, 15),
            ],
        );
        occurrences(
            "FREQ=MONTHLY;BYMONTHDAY=-31;COUNT=2",
            before,
            &[seoul(1, 1, 8, 15), seoul(3, 1, 8, 15)],
        );
        occurrences(
            "DTSTART:20280201T081500\nRRULE:FREQ=MONTHLY;BYMONTHDAY=-1;COUNT=1",
            to_utc(&SEOUL, utc(2028, 2, 1, 8, 0)),
            &[to_utc(&SEOUL, utc(2028, 2, 29, 8, 15))],
        );
    }

    #[test]
    fn signed_month_days_combine_with_weekday_and_until_filters() {
        for frequency in ["MINUTELY", "HOURLY", "DAILY", "MONTHLY"] {
            occurrences(
                &format!("FREQ={frequency};BYDAY=SA;BYMONTHDAY=-1;BYHOUR=8;BYMINUTE=15;UNTIL=20260228T081500"),
                seoul(1, 1, 8, 0),
                &[seoul(1, 31, 8, 15), seoul(2, 28, 8, 15)],
            );
        }
    }

    #[test]
    fn until_is_inclusive_and_count_includes_occurrences_before_the_query() {
        for end in ["UNTIL=20260102T081500", "UNTIL=20260101T231500Z", "COUNT=2"] {
            occurrences(
                &format!("FREQ=DAILY;{end}"),
                seoul(1, 1, 8, 15),
                &[seoul(1, 2, 8, 15)],
            );
        }
        let rule = Rule::parse("FREQ=DAILY;COUNT=2", utc(2026, 1, 1, 8, 15)).unwrap();
        assert_eq!(
            rule.latest_due(seoul(1, 1, 0, 0), seoul(11, 1, 0, 0), &SEOUL),
            Some(seoul(1, 2, 8, 15))
        );
        assert_eq!(rule.next_after(seoul(11, 1, 0, 0), &SEOUL), None);
    }

    #[test]
    fn daylight_saving_gaps_and_folds_use_the_existing_wall_time_rules() {
        let rule = Rule::parse(
            "DTSTART:20260308T013000\nRRULE:FREQ=DAILY;BYHOUR=2,3;BYMINUTE=0,30;COUNT=2",
            0,
        )
        .unwrap();
        let jump = utc(2026, 3, 8, 7, 0);
        // 02:00, 02:30 and 03:00 all denote the same instant at the jump.
        assert_eq!(rule.next_after(jump - 1, &NEW_YORK), Some(jump));
        assert_eq!(
            rule.next_after(jump, &NEW_YORK),
            Some(jump + 30 * MINUTE_MS)
        );
        assert_eq!(rule.next_after(jump + 30 * MINUTE_MS, &NEW_YORK), None);

        let rule = Rule::parse("DTSTART:20261031T013000\nRRULE:FREQ=DAILY", 0).unwrap();
        let first = utc(2026, 11, 1, 5, 30);
        assert_eq!(rule.next_after(first - 1, &NEW_YORK), Some(first));
        assert_eq!(
            rule.next_after(first, &NEW_YORK),
            Some(utc(2026, 11, 2, 6, 30))
        );

        let rule = Rule::parse("DTSTART:20261031T233000\nRRULE:FREQ=HOURLY;INTERVAL=2", 0).unwrap();
        assert_eq!(rule.next_after(first - 1, &NEW_YORK), Some(first));
        // Four elapsed hours after the start is 02:30 on the new offset.
        assert_eq!(
            rule.next_after(first, &NEW_YORK),
            Some(utc(2026, 11, 1, 7, 30))
        );

        let rule =
            Rule::parse("DTSTART:20261101T003000\nRRULE:FREQ=HOURLY;BYMINUTE=30", 0).unwrap();
        assert_eq!(rule.next_after(first - 1, &NEW_YORK), Some(first));
        assert_eq!(
            rule.next_after(first, &NEW_YORK),
            Some(utc(2026, 11, 1, 7, 30))
        );
    }

    #[test]
    fn an_impossible_rule_stops_at_the_search_limit() {
        let rule = Rule::parse(
            "FREQ=MINUTELY;INTERVAL=60;BYMINUTE=30",
            utc(2026, 1, 1, 0, 0),
        )
        .unwrap();
        assert_eq!(rule.next_after(seoul(1, 1, 0, 0), &SEOUL), None);
    }

    #[test]
    fn sparse_minutely_rules_can_seek_across_months_in_both_directions() {
        let filters = "FREQ=MINUTELY;BYDAY=MO;BYMONTHDAY=31;BYHOUR=12;BYMINUTE=19";
        let first = seoul(8, 31, 12, 19);
        let second = to_utc(&SEOUL, utc(2027, 5, 31, 12, 19));
        occurrences(
            &format!("{filters};COUNT=2"),
            seoul(1, 1, 8, 0),
            &[first, second],
        );
        let rule = Rule::parse(filters, utc(2026, 1, 1, 8, 15)).unwrap();
        assert_eq!(
            rule.latest_due(seoul(1, 1, 8, 0), second - 1, &SEOUL),
            Some(first)
        );
        assert_eq!(rule.next_after(first, &SEOUL), Some(second));
    }
}
