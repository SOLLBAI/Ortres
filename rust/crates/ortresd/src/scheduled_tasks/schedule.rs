#![allow(dead_code)]

use serde::{Deserialize, Serialize};

const MIN_SCHEDULED_TASK_INTERVAL_MS: i64 = 60_000;

pub const MINUTE_MS: i64 = 60_000;
pub const MISSED_FIXED_TIME_GRACE_MS: i64 = 10 * MINUTE_MS;

/// Minimal `DateTime` for this module: epoch milliseconds in the calendar the schedule reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DateTime(pub i64);

/// `ScheduledTaskSchedule` from `@ortres/contracts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduledTaskSchedule {
    Interval {
        #[serde(rename = "everyMs")]
        every_ms: i64,
    },
    FixedTime {
        #[serde(rename = "timeOfDay")]
        time_of_day: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        weekdays: Option<Vec<i64>>,
    },
    Once {
        #[serde(rename = "runAt")]
        run_at: String,
    },
    Webhook,
}

fn is_js_space(character: char) -> bool {
    matches!(
        character,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn parse_number(bytes: &[u8], range: std::ops::Range<usize>) -> Option<i64> {
    let slice = bytes.get(range)?;
    if !slice.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut value = 0i64;
    for &byte in slice {
        value = value * 10 + i64::from(byte - b'0');
    }
    Some(value)
}

/// JavaScript `Date.parse` for the ISO date-time forms schedules store (with `Z` or `±HH:MM`).
fn parse_iso_millis(text: &str) -> Option<i64> {
    let text = js_trim(text);
    let bytes = text.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    if bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || !matches!(bytes.get(10), Some(b'T') | Some(b't') | Some(b' '))
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }
    let year = parse_number(bytes, 0..4)?;
    let month = parse_number(bytes, 5..7)?;
    let day = parse_number(bytes, 8..10)?;
    let hour = parse_number(bytes, 11..13)?;
    let minute = parse_number(bytes, 14..16)?;
    let second = parse_number(bytes, 17..19)?;
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let mut at = 19usize;
    let mut fraction_ms = 0i64;
    if bytes.get(at) == Some(&b'.') {
        at += 1;
        let start = at;
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        if at == start {
            return None;
        }
        let mut scale = 100i64;
        for &byte in bytes.get(start..at)? {
            if scale == 0 {
                break;
            }
            fraction_ms += i64::from(byte - b'0') * scale;
            scale /= 10;
        }
    }
    let offset_minutes = match bytes.get(at) {
        Some(b'Z') | Some(b'z') if at + 1 == bytes.len() => 0,
        Some(sign @ (b'+' | b'-')) => {
            let sign = if *sign == b'+' { 1 } else { -1 };
            let offset_hour = parse_number(bytes, at + 1..at + 3)?;
            let offset_minute = if bytes.get(at + 3) == Some(&b':') {
                if at + 6 != bytes.len() {
                    return None;
                }
                parse_number(bytes, at + 4..at + 6)?
            } else if at + 5 == bytes.len() {
                parse_number(bytes, at + 3..at + 5)?
            } else {
                return None;
            };
            if offset_hour > 23 || offset_minute > 59 {
                return None;
            }
            sign * (offset_hour * 60 + offset_minute)
        }
        None if at == bytes.len() => 0,
        _ => return None,
    };
    let days = days_from_civil(year, month, day);
    Some(
        days * 86_400_000 + hour * 3_600_000 + minute * 60_000 + second * 1_000 + fraction_ms
            - offset_minutes * 60_000,
    )
}

fn week_day_of_days(days: i64) -> i64 {
    // 1970-01-01 was a Thursday (4), and 0 is Sunday like Effect's weekDay.
    (days + 4).rem_euclid(7)
}

fn parse_time_parts(value: &str) -> Option<(i64, i64)> {
    let trimmed = js_trim(value);
    let bytes = trimmed.as_bytes();
    let (hour, minute) = match bytes.len() {
        4 if bytes.get(1) == Some(&b':') => {
            (parse_number(bytes, 0..1)?, parse_number(bytes, 2..4)?)
        }
        5 if bytes.get(2) == Some(&b':') => {
            (parse_number(bytes, 0..2)?, parse_number(bytes, 3..5)?)
        }
        _ => return None,
    };
    if hour > 23 || minute > 59 {
        return None;
    }
    Some((hour, minute))
}

pub fn parse_time_of_day(value: &str) -> Option<(i64, i64)> {
    parse_time_parts(value)
}

/// Calendar parts of a `DateTime`, used for the fixed-time weekday/hour checks.
fn parts(date: DateTime) -> (i64, i64, i64) {
    let days = date.0.div_euclid(86_400_000);
    let of_day = date.0.rem_euclid(86_400_000);
    (
        week_day_of_days(days),
        of_day / 3_600_000,
        of_day / 60_000 % 60,
    )
}

pub fn next_scheduled_run_at(schedule: &ScheduledTaskSchedule, from: DateTime) -> Option<DateTime> {
    match schedule {
        ScheduledTaskSchedule::Webhook => None,
        ScheduledTaskSchedule::Once { run_at } => {
            let run_at = parse_iso_millis(run_at)?;
            (run_at > from.0).then_some(DateTime(run_at))
        }
        ScheduledTaskSchedule::Interval { every_ms } => Some(DateTime(
            from.0 + (*every_ms).max(MIN_SCHEDULED_TASK_INTERVAL_MS),
        )),
        ScheduledTaskSchedule::FixedTime {
            time_of_day,
            weekdays,
        } => {
            let (hour, minute) = parse_time_of_day(time_of_day)?;
            let weekdays = weekdays.as_ref().filter(|days| !days.is_empty());
            let from_day = from.0.div_euclid(86_400_000);
            for offset in 0..=7 {
                let candidate_day = from_day + offset;
                let candidate =
                    DateTime(candidate_day * 86_400_000 + hour * 3_600_000 + minute * 60_000);
                if candidate.0 <= from.0 {
                    continue;
                }
                if let Some(weekdays) = weekdays
                    && !weekdays.contains(&week_day_of_days(candidate_day))
                {
                    continue;
                }
                return Some(candidate);
            }
            None
        }
    }
}

pub fn weekday_key(weekdays: Option<&[i64]>) -> String {
    let mut unique = weekdays.unwrap_or(&[]).to_vec();
    unique.sort_unstable();
    unique.dedup();
    if unique.is_empty() || unique.len() == 7 {
        return "daily".to_owned();
    }
    unique
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn same_parsed_instant(a: &str, b: &str) -> bool {
    match (parse_iso_millis(a), parse_iso_millis(b)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

pub fn is_same_schedule(a: &ScheduledTaskSchedule, b: &ScheduledTaskSchedule) -> bool {
    match a {
        ScheduledTaskSchedule::Interval { every_ms } => {
            matches!(b, ScheduledTaskSchedule::Interval { every_ms: other } if every_ms == other)
        }
        ScheduledTaskSchedule::Webhook => matches!(b, ScheduledTaskSchedule::Webhook),
        ScheduledTaskSchedule::Once { run_at } => {
            matches!(b, ScheduledTaskSchedule::Once { run_at: other } if same_parsed_instant(run_at, other))
        }
        ScheduledTaskSchedule::FixedTime {
            time_of_day: a_time,
            weekdays: a_weekdays,
        } => {
            let ScheduledTaskSchedule::FixedTime {
                time_of_day: b_time,
                weekdays: b_weekdays,
            } = b
            else {
                return false;
            };
            let Some((a_hour, a_minute)) = parse_time_of_day(a_time) else {
                return false;
            };
            let Some((b_hour, b_minute)) = parse_time_of_day(b_time) else {
                return false;
            };
            a_hour == b_hour
                && a_minute == b_minute
                && weekday_key(a_weekdays.as_deref()) == weekday_key(b_weekdays.as_deref())
        }
    }
}

pub fn is_missed_fixed_time_run(
    schedule: &ScheduledTaskSchedule,
    due_at: DateTime,
    now: DateTime,
) -> bool {
    if !matches!(schedule, ScheduledTaskSchedule::FixedTime { .. }) {
        return false;
    }
    now.0 - due_at.0 > MISSED_FIXED_TIME_GRACE_MS
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn millis(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> DateTime {
        let days = days_from_civil(year, month, day);
        DateTime(days * 86_400_000 + hour * 3_600_000 + minute * 60_000)
    }

    #[test]
    fn skips_to_the_next_matching_fixed_time_weekday() {
        let schedule = ScheduledTaskSchedule::FixedTime {
            time_of_day: "09:00".to_owned(),
            weekdays: Some(vec![1, 2, 3, 4, 5]),
        };
        let from = millis(2026, 7, 3, 10, 0);
        let next = next_scheduled_run_at(&schedule, from);
        let (week_day, hour, minute) = next.map(parts).unwrap_or((7, 0, 0));
        assert_eq!(week_day, 1);
        assert_eq!(hour, 9);
        assert_eq!(minute, 0);
    }

    #[test]
    fn compares_schedules_structurally() {
        assert!(is_same_schedule(
            &ScheduledTaskSchedule::Once {
                run_at: "2026-11-01T03:00:00-05:00".to_owned(),
            },
            &ScheduledTaskSchedule::Once {
                run_at: "2026-11-01T08:00:00.000Z".to_owned(),
            },
        ));
        assert!(is_same_schedule(
            &ScheduledTaskSchedule::Interval { every_ms: 60_000 },
            &ScheduledTaskSchedule::Interval { every_ms: 60_000 },
        ));
        assert!(!is_same_schedule(
            &ScheduledTaskSchedule::Interval { every_ms: 60_000 },
            &ScheduledTaskSchedule::Interval { every_ms: 30_000 },
        ));
        assert!(is_same_schedule(
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![1, 2]),
            },
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![1, 2]),
            },
        ));
        assert!(is_same_schedule(
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![5, 1]),
            },
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![1, 5, 5]),
            },
        ));
        assert!(is_same_schedule(
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: None,
            },
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![0, 1, 2, 3, 4, 5, 6]),
            },
        ));
        assert!(is_same_schedule(
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![]),
            },
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: None,
            },
        ));
        assert!(!is_same_schedule(
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![1, 2]),
            },
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: Some(vec![1, 3]),
            },
        ));
        assert!(!is_same_schedule(
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: None,
            },
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:30".to_owned(),
                weekdays: None,
            },
        ));
        assert!(!is_same_schedule(
            &ScheduledTaskSchedule::Interval { every_ms: 60_000 },
            &ScheduledTaskSchedule::FixedTime {
                time_of_day: "09:00".to_owned(),
                weekdays: None,
            },
        ));
    }
}
