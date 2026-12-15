//! Local wall time for the routines (docs/CEF_C9_ROUTINES.md).
//!
//! A time zone is only asked for its offset at a UTC instant
//! ([`TimeZone::offset_ms`]). Everything else is calculated here: the calendar,
//! and the way back from a wall time to an instant with the rules the routines
//! need at a daylight saving boundary. A wall time that does not exist (the
//! clock jumped over it) becomes the next one that does, and a wall time that
//! comes twice becomes its first instant.
//!
//! "Local milliseconds" are the wall time written as if it were UTC:
//! milliseconds since 1970-01-01 00:00 on the local calendar.

pub const MINUTE_MS: i64 = 60_000;
pub const HOUR_MS: i64 = 60 * MINUTE_MS;
pub const DAY_MS: i64 = 24 * HOUR_MS;

/// Further than any zone is from UTC, and than any two offsets of one zone
/// are apart: a probe this far from a wall time is on a known side of it.
const PROBE_MS: i64 = 26 * HOUR_MS;

pub trait TimeZone {
    /// What identifies the setting: another key means the user (or Windows)
    /// changed the time zone.
    fn key(&self) -> String;
    /// The name shown to the user.
    fn name(&self) -> String;
    /// Local time minus UTC at this instant, in milliseconds.
    fn offset_ms(&self, utc_ms: i64) -> i64;
    /// An instant the system itself maps the wall time to, when it offers
    /// that conversion. It is only a candidate: [`to_utc`] checks it.
    fn utc_hint(&self, _local_ms: i64) -> Option<i64> {
        None
    }
}

/// Days since 1970-01-01 of a date of the proleptic Gregorian calendar.
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month = i64::from(month);
    let day_of_year =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The date (year, month, day) of a day number.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The weekday of a day number: 1 is Monday, 7 is Sunday.
pub fn weekday(days: i64) -> u8 {
    // 1970-01-01 was a Thursday.
    ((days + 3).rem_euclid(7) + 1) as u8
}

/// Whether the calendar has this date.
pub fn valid_date(year: i64, month: u32, day: u32) -> bool {
    (1..=days_in_month(year, month)).contains(&day)
}

pub(crate) fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 0,
    }
}

/// The wall time of an instant.
pub fn to_local(zone: &dyn TimeZone, utc_ms: i64) -> i64 {
    utc_ms + zone.offset_ms(utc_ms)
}

/// The instant of a wall time. One that does not exist is the instant the
/// clock jumped; one that comes twice is its first instant.
pub fn to_utc(zone: &dyn TimeZone, local_ms: i64) -> i64 {
    let before = zone.offset_ms(local_ms - PROBE_MS);
    let after = zone.offset_ms(local_ms + PROBE_MS);
    let exists = |utc: &i64| to_local(zone, *utc) == local_ms;
    let candidates = [
        Some(local_ms - before),
        Some(local_ms - after),
        zone.utc_hint(local_ms),
    ];
    if let Some(first) = candidates.into_iter().flatten().filter(exists).min() {
        return first;
    }
    // The wall time was skipped. The clock jumped somewhere in (low, high]:
    // the first instant with the later offset is the jump.
    let mut low = (local_ms - before).min(local_ms - after);
    let mut high = (local_ms - before).max(local_ms - after);
    let later = zone.offset_ms(high);
    if zone.offset_ms(low) == later {
        // Not a zone this module understands; any answer is a guess.
        return high;
    }
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        if zone.offset_ms(middle) == later {
            high = middle;
        } else {
            low = middle;
        }
    }
    high
}

#[cfg(windows)]
pub use system::{windows_zones, SystemZone};

#[cfg(windows)]
mod system {
    use super::{civil_from_days, days_from_civil, TimeZone, DAY_MS, HOUR_MS, MINUTE_MS};
    use windows::Win32::{
        Foundation::{ERROR_SUCCESS, SYSTEMTIME},
        System::Time::{
            EnumDynamicTimeZoneInformation, GetDynamicTimeZoneInformation,
            SystemTimeToTzSpecificLocalTimeEx, TzSpecificLocalTimeToSystemTimeEx,
            DYNAMIC_TIME_ZONE_INFORMATION,
        },
    };

    /// `GetDynamicTimeZoneInformation` reports that daylight time is in use.
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;

    /// A Windows time zone, with the rules Windows knows for every year.
    pub struct SystemZone {
        info: DYNAMIC_TIME_ZONE_INFORMATION,
        // Absent for a named zone, whose display uses its standard offset.
        system_daylight: Option<bool>,
    }

    impl SystemZone {
        pub fn current() -> Self {
            let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
            // SAFETY: `info` is a valid structure for the call to fill.
            let id = unsafe { GetDynamicTimeZoneInformation(&mut info) };
            Self {
                info,
                system_daylight: Some(id == TIME_ZONE_ID_DAYLIGHT),
            }
        }

        pub fn named(key: &str) -> Option<Self> {
            named_zones().find(|zone| zone.windows_key() == key)
        }

        fn windows_key(&self) -> String {
            text(&self.info.TimeZoneKeyName)
        }

        fn standard_minutes(&self) -> i64 {
            -i64::from(self.info.Bias) - i64::from(self.info.StandardBias)
        }
    }

    fn named_zones() -> impl Iterator<Item = SystemZone> {
        (0..).map_while(|index| {
            let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
            // SAFETY: `info` is a valid structure for the call to fill.
            let result = unsafe { EnumDynamicTimeZoneInformation(index, &mut info) };
            if result != ERROR_SUCCESS.0 {
                return None;
            }
            // Named zones always use their own daylight rules.
            info.DynamicDaylightTimeDisabled = false;
            Some(SystemZone {
                info,
                system_daylight: None,
            })
        })
    }

    /// Windows time zones sorted by standard offset, then display name.
    pub fn windows_zones() -> Vec<SystemZone> {
        let mut zones: Vec<_> = named_zones().collect();
        zones.sort_by_cached_key(|zone| (zone.standard_minutes(), zone.name(), zone.key()));
        zones
    }

    fn text(wide: &[u16]) -> String {
        let end = wide
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(wide.len());
        String::from_utf16_lossy(&wide[..end])
    }

    /// `None` outside the years a `SYSTEMTIME` can hold.
    fn system_time(ms: i64) -> Option<SYSTEMTIME> {
        let (year, month, day) = civil_from_days(ms.div_euclid(DAY_MS));
        if !(1601..=30_827).contains(&year) {
            return None;
        }
        let rest = ms.rem_euclid(DAY_MS);
        Some(SYSTEMTIME {
            wYear: year as u16,
            wMonth: month as u16,
            wDayOfWeek: 0,
            wDay: day as u16,
            wHour: (rest / HOUR_MS) as u16,
            wMinute: (rest % HOUR_MS / MINUTE_MS) as u16,
            wSecond: (rest % MINUTE_MS / 1_000) as u16,
            wMilliseconds: (rest % 1_000) as u16,
        })
    }

    fn millis(time: &SYSTEMTIME) -> i64 {
        days_from_civil(
            i64::from(time.wYear),
            u32::from(time.wMonth),
            u32::from(time.wDay),
        ) * DAY_MS
            + i64::from(time.wHour) * HOUR_MS
            + i64::from(time.wMinute) * MINUTE_MS
            + i64::from(time.wSecond) * 1_000
            + i64::from(time.wMilliseconds)
    }

    impl TimeZone for SystemZone {
        fn key(&self) -> String {
            let key = self.windows_key();
            if self.system_daylight.is_none() {
                return key;
            }
            format!(
                "{}|{}|{}",
                key, self.info.Bias, self.info.DynamicDaylightTimeDisabled
            )
        }

        fn name(&self) -> String {
            let name = text(if self.system_daylight == Some(true) {
                &self.info.DaylightName
            } else {
                &self.info.StandardName
            });
            let name = if name.is_empty() {
                self.windows_key()
            } else {
                name
            };
            if self.system_daylight.is_some() {
                return name;
            }
            let minutes = self.standard_minutes();
            let sign = if minutes < 0 { '-' } else { '+' };
            let minutes = minutes.abs();
            format!("(UTC{sign}{:02}:{:02}) {name}", minutes / 60, minutes % 60)
        }

        fn offset_ms(&self, utc_ms: i64) -> i64 {
            let standard = self.standard_minutes() * MINUTE_MS;
            let Some(utc) = system_time(utc_ms) else {
                return standard;
            };
            let mut local = SYSTEMTIME::default();
            // SAFETY: the three pointers are valid for the call.
            let converted =
                unsafe { SystemTimeToTzSpecificLocalTimeEx(Some(&self.info), &utc, &mut local) };
            match converted {
                Ok(()) => millis(&local) - utc_ms,
                Err(_) => standard,
            }
        }

        fn utc_hint(&self, local_ms: i64) -> Option<i64> {
            let local = system_time(local_ms)?;
            let mut utc = SYSTEMTIME::default();
            // SAFETY: the three pointers are valid for the call.
            unsafe { TzSpecificLocalTimeToSystemTimeEx(Some(&self.info), &local, &mut utc) }
                .ok()
                .map(|()| millis(&utc))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::local_time::fake::{utc, FakeZone};
        use crate::local_time::{to_local, to_utc};

        #[test]
        fn the_windows_zone_list_is_sorted_and_each_key_builds_its_zone() {
            let zones = windows_zones();
            assert!(!zones.is_empty());
            assert!(zones.iter().any(|zone| zone.key() == "UTC"));
            assert!(zones.iter().any(|zone| zone.key() == "Korea Standard Time"));
            let order = |zone: &SystemZone| (zone.standard_minutes(), zone.name(), zone.key());
            assert!(zones
                .windows(2)
                .all(|pair| order(&pair[0]) <= order(&pair[1])));
            for zone in zones {
                let key = zone.key();
                assert!(!key.is_empty());
                let named = SystemZone::named(&key).unwrap();
                assert_eq!(named.key(), key);
                assert_eq!(named.name(), zone.name());
            }
            let system = SystemZone::current();
            if let Some(named) = SystemZone::named(&system.windows_key()) {
                assert_ne!(system.key(), named.key());
            }
        }

        #[test]
        fn the_windows_named_zones_convert_fixed_time_and_both_daylight_changes() {
            let korea = SystemZone::named("Korea Standard Time").unwrap();
            let pacific = SystemZone::named("Pacific Standard Time").unwrap();
            assert!(korea.name().starts_with("(UTC+09:00) "));
            assert!(pacific.name().starts_with("(UTC-08:00) "));
            let pacific_rules = FakeZone {
                name: "Pacific",
                standard_ms: -8 * HOUR_MS,
                daylight: true,
            };
            let spring = utc(2026, 3, 8, 10, 0);
            let fall = utc(2026, 11, 1, 9, 0);
            for (instant, offset) in [
                (spring - 1, -8 * HOUR_MS),
                (spring, -7 * HOUR_MS),
                (fall - 1, -7 * HOUR_MS),
                (fall, -8 * HOUR_MS),
            ] {
                assert_eq!(pacific.offset_ms(instant), offset);
                let local = to_local(&pacific_rules, instant);
                assert_eq!(to_local(&pacific, instant), local);
                assert_eq!(to_utc(&pacific, local), to_utc(&pacific_rules, local));
                let local = to_local(&FakeZone::seoul(), instant);
                assert_eq!(to_local(&korea, instant), local);
                assert_eq!(to_utc(&korea, local), instant);
            }
            let skipped = utc(2026, 3, 8, 2, 30);
            assert_eq!(to_utc(&pacific, skipped), spring);
            assert_eq!(to_utc(&pacific, skipped), to_utc(&pacific_rules, skipped));
        }

        #[test]
        fn the_windows_zone_has_a_name_and_converts_there_and_back() {
            let zone = SystemZone::current();
            assert!(!zone.key().is_empty());
            assert!(!zone.name().is_empty());
            // 2026-11-12 03:04:05.006 UTC and half a year later.
            let instant =
                days_from_civil(2026, 11, 12) * DAY_MS + 3 * HOUR_MS + 4 * MINUTE_MS + 5_006;
            for utc in [instant, instant + 182 * DAY_MS] {
                let offset = zone.offset_ms(utc);
                assert!(offset.abs() <= 14 * HOUR_MS, "{offset}");
                assert_eq!(offset % MINUTE_MS, 0);
                let local = to_local(&zone, utc);
                // A wall time that comes twice maps to its first instant.
                let back = to_utc(&zone, local);
                assert!(back == utc || (back < utc && to_local(&zone, back) == local));
            }
            assert!(system_time(i64::MIN / 2).is_none());
        }
    }
}

/// Rule-based zones for the tests: no test depends on the Windows setting.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;

    /// A zone with a fixed offset, or one that follows the United States
    /// rule: daylight time from 02:00 on the second Sunday of March to 02:00
    /// (daylight time) on the first Sunday of November.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct FakeZone {
        pub name: &'static str,
        pub standard_ms: i64,
        pub daylight: bool,
    }

    impl FakeZone {
        /// Korea: UTC+9, no daylight time.
        pub(crate) const fn seoul() -> Self {
            Self {
                name: "대한민국 표준시",
                standard_ms: 9 * HOUR_MS,
                daylight: false,
            }
        }

        /// New York: UTC-5, daylight time UTC-4.
        pub(crate) const fn new_york() -> Self {
            Self {
                name: "미국 동부 표준시",
                standard_ms: -5 * HOUR_MS,
                daylight: true,
            }
        }
    }

    /// The day number of the `nth` Sunday of a month.
    fn sunday(year: i64, month: u32, nth: i64) -> i64 {
        let first = days_from_civil(year, month, 1);
        first + i64::from(7 - weekday(first)) + 7 * (nth - 1)
    }

    impl TimeZone for FakeZone {
        fn key(&self) -> String {
            self.name.to_owned()
        }

        fn name(&self) -> String {
            self.name.to_owned()
        }

        fn offset_ms(&self, utc_ms: i64) -> i64 {
            if !self.daylight {
                return self.standard_ms;
            }
            let (year, _, _) = civil_from_days((utc_ms + self.standard_ms).div_euclid(DAY_MS));
            let start = sunday(year, 3, 2) * DAY_MS + 2 * HOUR_MS - self.standard_ms;
            let end = sunday(year, 11, 1) * DAY_MS + 2 * HOUR_MS - (self.standard_ms + HOUR_MS);
            if (start..end).contains(&utc_ms) {
                self.standard_ms + HOUR_MS
            } else {
                self.standard_ms
            }
        }
    }

    /// The instant of a UTC date and time.
    pub(crate) fn utc(year: i64, month: u32, day: u32, hour: i64, minute: i64) -> i64 {
        days_from_civil(year, month, day) * DAY_MS + hour * HOUR_MS + minute * MINUTE_MS
    }
}

#[cfg(test)]
mod tests {
    use super::{fake::*, *};

    #[test]
    fn the_calendar_knows_dates_leap_years_and_weekdays() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        for days in (-800_000..800_000).step_by(997) {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(days_from_civil(year, month, day), days);
        }
        // 2026-11-12 is a Thursday, 2026-11-15 a Sunday, 2026-11-16 a Monday.
        assert_eq!(weekday(days_from_civil(2026, 11, 12)), 4);
        assert_eq!(weekday(days_from_civil(2026, 11, 15)), 7);
        assert_eq!(weekday(days_from_civil(2026, 11, 16)), 1);
        assert_eq!(weekday(days_from_civil(1969, 12, 28)), 7);
        assert!(valid_date(2028, 2, 29));
        assert!(!valid_date(2026, 2, 29));
        assert!(!valid_date(2026, 13, 1));
        assert!(!valid_date(2026, 4, 31));
        assert!(!valid_date(2026, 4, 0));
    }

    #[test]
    fn a_fixed_zone_converts_both_ways() {
        let zone = FakeZone::seoul();
        let noon = utc(2026, 11, 12, 3, 0);
        assert_eq!(to_local(&zone, noon), utc(2026, 11, 12, 12, 0));
        assert_eq!(to_utc(&zone, utc(2026, 11, 12, 12, 0)), noon);
    }

    #[test]
    fn a_skipped_wall_time_is_the_jump_and_a_repeated_one_its_first_instant() {
        let zone = FakeZone::new_york();
        // 2026-03-08: 02:00 EST becomes 03:00 EDT at 07:00 UTC.
        let jump = utc(2026, 3, 8, 7, 0);
        assert_eq!(zone.offset_ms(jump - 1), -5 * HOUR_MS);
        assert_eq!(zone.offset_ms(jump), -4 * HOUR_MS);
        assert_eq!(to_utc(&zone, utc(2026, 3, 8, 1, 59)), jump - MINUTE_MS);
        assert_eq!(to_utc(&zone, utc(2026, 3, 8, 2, 0)), jump);
        assert_eq!(to_utc(&zone, utc(2026, 3, 8, 2, 30)), jump);
        assert_eq!(to_local(&zone, jump), utc(2026, 3, 8, 3, 0));
        assert_eq!(to_utc(&zone, utc(2026, 3, 8, 3, 0)), jump);
        assert_eq!(to_utc(&zone, utc(2026, 3, 8, 3, 30)), jump + 30 * MINUTE_MS);

        // 2026-11-01: 02:00 EDT becomes 01:00 EST at 06:00 UTC, so 01:30
        // comes at 05:30 UTC and again at 06:30 UTC.
        let back = utc(2026, 11, 1, 6, 0);
        assert_eq!(zone.offset_ms(back - 1), -4 * HOUR_MS);
        assert_eq!(zone.offset_ms(back), -5 * HOUR_MS);
        let half = 30 * MINUTE_MS;
        assert_eq!(to_local(&zone, back - half), utc(2026, 11, 1, 1, 30));
        assert_eq!(to_local(&zone, back + half), utc(2026, 11, 1, 1, 30));
        assert_eq!(to_utc(&zone, utc(2026, 11, 1, 1, 30)), back - half);
        assert_eq!(to_utc(&zone, utc(2026, 11, 1, 2, 0)), back + HOUR_MS);
        assert_eq!(
            to_utc(&zone, utc(2026, 11, 1, 0, 59)),
            utc(2026, 11, 1, 4, 59)
        );
    }
}
