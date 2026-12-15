//! Date and time cells of a workbook: a number whose cell style (`s` of the
//! cell, `cellXfs` of the workbook's internal styles part, its `numFmtId`)
//! is an unmistakable date or time format is shown as a calendar date and
//! clock time (`2011-07-05`, `18:00:00`, `2011-07-05 18:00:00`) instead of
//! its serial number. Nothing else is: any custom format that is not one of
//! the three plain ones below, and every duration, condition, currency, unit
//! or number format, keeps the number as written.
//!
//! Serial numbers follow `workbookPr/@date1904` (1900 system: 2011-07-05 is
//! 40729; 1904 system: 39267). Fields are calendar fields, never converted
//! between UTC and local time. The 1900 system's fake leap day (serial 60) and
//! its day 0 are not real dates and stay numbers.

use super::{walk, Ns, Step, XLSX_DAMAGED};
use crate::office_package::Package;
use std::collections::HashMap;

/// Most `cellXfs` the styles part may list before it is left unread.
const MAX_STYLES: usize = 65_536;
/// Most custom number formats the styles part may list.
const MAX_NUMBER_FORMATS: usize = 1_000;
/// Longest format code that is looked at.
const MAX_CODE_CHARS: usize = 64;
/// Last serial day of 9999-12-31 in the 1900 and 1904 systems.
const LAST_DAY_1900: i64 = 2_958_465;
const LAST_DAY_1904: i64 = 2_957_003;
/// Days from 1970-01-01 back to the 1904 epoch (serial 0, 1904-01-01).
const EPOCH_1904: i64 = 24_107;
/// Serial 25569 is 1970-01-01 in the 1900 system (from serial 61 on).
const EPOCH_1900: i64 = 25_569;

/// What a date format shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Date,
    Time,
    DateTime,
}

/// The kind of a built-in number format id, `None` for any other.
fn builtin_kind(id: u32) -> Option<Kind> {
    match id {
        14..=17 => Some(Kind::Date),
        18..=21 => Some(Kind::Time),
        22 => Some(Kind::DateTime),
        _ => None,
    }
}

/// The kind of a custom format code: only `yyyy-mm-dd`,
/// `yyyy-mm-dd hh:mm:ss` and `hh:mm:ss`, letter case and spaces aside
/// (`\-` and `\ ` escapes as Excel writes them are the plain characters).
fn code_kind(code: &str) -> Option<Kind> {
    if code.chars().count() > MAX_CODE_CHARS {
        return None;
    }
    let plain = code
        .replace("\\-", "-")
        .replace("\\:", ":")
        .replace("\\ ", " ")
        .to_lowercase();
    match plain.split_whitespace().collect::<Vec<_>>().join(" ").as_str() {
        "yyyy-mm-dd" => Some(Kind::Date),
        "yyyy-mm-dd hh:mm:ss" => Some(Kind::DateTime),
        "hh:mm:ss" => Some(Kind::Time),
        _ => None,
    }
}

/// The date format of each cell style, and the date system of the workbook.
pub(super) struct Formats {
    date1904: bool,
    /// By `cellXfs` index.
    styles: Vec<Option<Kind>>,
}

impl Formats {
    /// A workbook with no usable styles: every number stays a number.
    pub(super) fn none(date1904: bool) -> Self {
        Formats {
            date1904,
            styles: Vec::new(),
        }
    }

    /// Reads the internal styles part; anything damaged, oversized or
    /// unclear leaves the numbers as they are.
    pub(super) fn load(package: &mut Package, part: &str, date1904: bool, limit: u64) -> Self {
        let Ok(xml) = package.read(part, limit) else {
            return Self::none(date1904);
        };
        match styles(&xml) {
            Ok(styles) => Formats { date1904, styles },
            Err(_) => Self::none(date1904),
        }
    }

    /// The text of a number cell of this style when it is a clear date or
    /// time, `None` when it stays a number.
    pub(super) fn show(&self, style: Option<usize>, serial: f64) -> Option<String> {
        let kind = (*self.styles.get(style?)?)?;
        format(serial, self.date1904, kind)
    }
}

/// The date kind of every `cellXfs` entry, by index.
fn styles(xml: &str) -> Result<Vec<Option<Kind>>, String> {
    let mut custom: HashMap<u32, Option<Kind>> = HashMap::new();
    let mut ids: Vec<u32> = Vec::new();
    let mut lists = 0usize;
    // 1 inside `numFmts`, 2 inside `cellXfs`.
    let mut section = 0u8;
    walk(xml, (Ns::Sml, "styleSheet"), |step| {
        match step {
            Step::Open(e) if e.depth == 2 && e.is("numFmts") => section = 1,
            Step::Open(e) if e.depth == 2 && e.is("cellXfs") => {
                lists += 1;
                if lists > 1 {
                    return Err(XLSX_DAMAGED.into());
                }
                section = 2;
            }
            Step::Open(e) if e.depth == 3 && section == 1 && e.is("numFmt") => {
                if custom.len() >= MAX_NUMBER_FORMATS {
                    return Err(XLSX_DAMAGED.into());
                }
                let id = e
                    .raw("numFmtId")?
                    .and_then(|id| id.trim().parse::<u32>().ok())
                    .ok_or(XLSX_DAMAGED)?;
                let code = e.raw("formatCode")?.unwrap_or_default();
                custom.insert(id, code_kind(&code));
            }
            Step::Open(e) if e.depth == 3 && section == 2 && e.is("xf") => {
                if ids.len() >= MAX_STYLES {
                    return Err(XLSX_DAMAGED.into());
                }
                let id = match e.raw("numFmtId")? {
                    Some(id) => id.trim().parse::<u32>().map_err(|_| XLSX_DAMAGED)?,
                    None => 0,
                };
                let enabled = e.raw("applyNumberFormat")?;
                ids.push(if matches!(enabled.as_deref(), None | Some("1" | "true")) { id } else { 0 });
            }
            Step::Close(_, _, 2) => section = 0,
            _ => {}
        }
        Ok(())
    })?;
    // A custom definition of an id, even of a built-in one, decides it.
    Ok(ids
        .iter()
        .map(|id| match custom.get(id) {
            Some(kind) => *kind,
            None => builtin_kind(*id),
        })
        .collect())
}

/// A serial number as text, `None` when it is not a clear date or time of
/// the system: out of the valid range, or (for a date) the 1900 system's
/// day 0 and fake leap day 60.
pub(super) fn format(serial: f64, date1904: bool, kind: Kind) -> Option<String> {
    if !serial.is_finite() || !(0.0..1.0e7).contains(&serial) {
        return None;
    }
    // Rounded to the second, as Excel shows it; a carry moves to the day.
    let seconds = (serial * 86_400.0).round() as i64;
    let days = if kind == Kind::Date { serial.floor() as i64 } else { seconds.div_euclid(86_400) };
    let day_seconds = seconds.rem_euclid(86_400);
    if days > if date1904 { LAST_DAY_1904 } else { LAST_DAY_1900 } {
        return None;
    }
    let time = format!(
        "{:02}:{:02}:{:02}",
        day_seconds / 3_600,
        day_seconds / 60 % 60,
        day_seconds % 60
    );
    if kind == Kind::Time {
        return Some(time);
    }
    let since_1970 = if date1904 {
        days - EPOCH_1904
    } else {
        match days {
            0 | 60 => return None,
            1..=59 => days - EPOCH_1900 + 1,
            _ => days - EPOCH_1900,
        }
    };
    let (year, month, day) = civil(since_1970);
    let date = format!("{year:04}-{month:02}-{day:02}");
    Some(match kind {
        Kind::DateTime => format!("{date} {time}"),
        _ => date,
    })
}

/// The proleptic Gregorian date of a day count from 1970-01-01.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}
