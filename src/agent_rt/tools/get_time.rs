//! `get_time`: the current date and time of this computer in one line
//! (docs/CEF_R2_AGENT_RUNTIME.md, 4.4).

use super::{Tool, ToolContext, ToolOutput};
use crate::agent_rt::clock::{format_offset, Zone};
use crate::local_time::{civil_from_days, weekday, DAY_MS};
use serde_json::{json, Value};

const DESCRIPTION: &str = "Get the current date, time and time zone of the user's computer. \
    Call it whenever the answer depends on today's date or the time of day.";

const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

pub struct GetTime;

/// `Friday, November 13, 2026 at 3:04:05 PM Korea Standard Time (UTC+09:00)`.
pub fn format_long(utc_ms: i64, zone: &Zone) -> String {
    let local = utc_ms + zone.offset_ms;
    let days = local.div_euclid(DAY_MS);
    let (year, month, day) = civil_from_days(days);
    let seconds = local.rem_euclid(DAY_MS) / 1_000;
    let (hour, minute, second) = (seconds / 3_600, seconds % 3_600 / 60, seconds % 60);
    let (hour12, half) = match hour {
        0 => (12, "AM"),
        1..=11 => (hour, "AM"),
        12 => (12, "PM"),
        _ => (hour - 12, "PM"),
    };
    format!(
        "{}, {} {day}, {year} at {hour12}:{minute:02}:{second:02} {half} {} ({})",
        WEEKDAYS[usize::from(weekday(days)) - 1],
        MONTHS[month as usize - 1],
        zone.name,
        format_offset(zone.offset_ms)
    )
}

impl Tool for GetTime {
    fn name(&self) -> &str {
        "get_time"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }

    fn execute(&self, _arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let now = context.clock.now_ms();
        let zone = context.clock.zone(now);
        Ok(
            ToolOutput::text(format_long(now, &zone)).with_details(json!({
                "unixMs": now,
                "timezone": zone.name,
                "utcOffsetMinutes": zone.offset_ms.div_euclid(60_000),
            })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::START_MS;
    use crate::agent_rt::tools::testing::{text_of, Bench};

    #[test]
    fn the_time_is_one_english_line_with_the_zone() {
        let bench = Bench::new();
        let output = bench.run(&GetTime, json!({})).unwrap();
        assert_eq!(
            text_of(&output),
            "Friday, November 13, 2026 at 3:04:05 PM Korea Standard Time (UTC+09:00)"
        );
        assert_eq!(output.details["unixMs"], START_MS);
        assert_eq!(output.details["utcOffsetMinutes"], 540);
        assert_eq!(
            bench.run(&GetTime, json!({"zone": "UTC"})).unwrap_err(),
            "Invalid arguments for tool \"get_time\": zone: is not a known argument"
        );
    }

    #[test]
    fn midnight_noon_and_a_zone_west_of_utc() {
        let utc = Zone {
            name: "UTC".into(),
            offset_ms: 0,
        };
        // 2026-01-01 00:00:00 UTC was a Thursday.
        let new_year = crate::local_time::days_from_civil(2026, 1, 1) * DAY_MS;
        assert_eq!(
            format_long(new_year, &utc),
            "Thursday, January 1, 2026 at 12:00:00 AM UTC (UTC+00:00)"
        );
        assert_eq!(
            format_long(new_year + 12 * 3_600_000 + 59_000, &utc),
            "Thursday, January 1, 2026 at 12:00:59 PM UTC (UTC+00:00)"
        );
        let west = Zone {
            name: "Pacific Standard Time".into(),
            offset_ms: -8 * 3_600_000,
        };
        assert_eq!(
            format_long(new_year, &west),
            "Wednesday, December 31, 2025 at 4:00:00 PM Pacific Standard Time (UTC-08:00)"
        );
    }
}
