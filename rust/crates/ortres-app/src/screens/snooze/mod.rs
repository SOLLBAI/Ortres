//! Snoozing at an own time (U9), drawn like the web's `CustomSnoozeDialog`: a date and time or
//! a duration, opened by "Custom…" in the sidebar's snooze menu. The date rules are the web's.

pub mod strings;
mod view;

use gpui_kit::{AnyElement, Context, Window};

pub use self::view::SnoozeForm;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Date,
    Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Minutes,
    Hours,
    Days,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    Date { date: String, time: String },
    Duration { amount: String, unit: Unit },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CalendarDay {
    Blank,
    Day {
        day: u32,
        /// Before today.
        disabled: bool,
        date: String,
    },
}

/// The days of a month, in weeks that start on Sunday.
pub fn calendar_days(year: i32, month: u32, today: &str) -> Vec<CalendarDay> {
    let blanks = (0..weekday_of(year, month, 1)).map(|_| CalendarDay::Blank);
    let days = (1..=days_in_month(year, month)).map(|day| {
        let date = format!("{year:04}-{month:02}-{day:02}");
        CalendarDay::Day {
            day,
            disabled: date.as_str() < today,
            date,
        }
    });
    blanks.chain(days).collect()
}

/// The month `delta` months from `(year, month)`.
pub fn shift_month((year, month): (i32, u32), delta: i32) -> (i32, u32) {
    let months = year * 12 + month as i32 - 1 + delta;
    (months.div_euclid(12), months.rem_euclid(12) as u32 + 1)
}

/// The number field's plus and minus: never below zero.
pub fn step_amount(amount: &str, delta: f64) -> String {
    let current = amount.trim().parse::<f64>().ok();
    let current = current.filter(|value| value.is_finite()).unwrap_or(0.0);
    format!("{}", (current + delta).max(0.0))
}

pub fn local_snooze_date(ms: i64, offset_minutes: i64) -> String {
    let (year, month, day) = calendar_parts(ms, offset_minutes);
    format!("{year:04}-{month:02}-{day:02}")
}

pub fn local_snooze_time(ms: i64, offset_minutes: i64) -> String {
    let local = ms + offset_minutes * MINUTE_MS;
    let minute_of_day = local.div_euclid(MINUTE_MS).rem_euclid(1440);
    format!("{:02}:{:02}", minute_of_day / 60, minute_of_day % 60)
}

fn calendar_parts(ms: i64, offset_minutes: i64) -> (i32, u32, u32) {
    let local = ms + offset_minutes * MINUTE_MS;
    let days = local.div_euclid(DAY_MS);
    let (year, month, day) = civil_from_days(days);
    (year, month as u32, day as u32)
}

fn civil_from_days(days: i64) -> (i32, i32, i32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    ((y + if m <= 2 { 1 } else { 0 }) as i32, m as i32, d as i32)
}

fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = year as i64 - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn parse_date(value: &str) -> Option<(i32, u32, u32)> {
    let bytes = value.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let mut digits = [0u8; 8];
    let mut at = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if index == 4 || index == 7 {
            continue;
        }
        if !byte.is_ascii_digit() {
            return None;
        }
        digits[at] = *byte - b'0';
        at += 1;
    }
    let number = |from: usize, len: usize| -> u32 {
        digits[from..from + len]
            .iter()
            .fold(0, |total, digit| total * 10 + *digit as u32)
    };
    let year = number(0, 4) as i32;
    let month = number(4, 2);
    let day = number(6, 2);
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    Some((year, month, day))
}

pub fn parse_time(value: &str) -> Option<(u32, u32)> {
    let bytes = value.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return None;
    }
    if !bytes
        .iter()
        .enumerate()
        .all(|(i, b)| i == 2 || b.is_ascii_digit())
    {
        return None;
    }
    let hour: u32 = (bytes[0] - b'0') as u32 * 10 + (bytes[1] - b'0') as u32;
    let minute: u32 = (bytes[3] - b'0') as u32 * 10 + (bytes[4] - b'0') as u32;
    if hour > 23 || minute > 59 {
        return None;
    }
    Some((hour, minute))
}

pub fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn weekday_of(year: i32, month: u32, day: u32) -> i32 {
    // 0 = Sunday
    (days_from_civil(year, month, day) + 4).rem_euclid(7) as i32
}

pub fn resolve_custom_snooze(input: &Input, now: i64, offset_minutes: i64) -> Option<String> {
    let wake = match input {
        Input::Duration { amount, unit } => {
            let amount = amount.trim().parse::<f64>().ok()?;
            if !amount.is_finite() || amount <= 0.0 {
                return None;
            }
            let unit_ms = match unit {
                Unit::Minutes => MINUTE_MS as f64,
                Unit::Hours => HOUR_MS as f64,
                Unit::Days => (24 * HOUR_MS) as f64,
            };
            let delta = amount * unit_ms;
            if !delta.is_finite() || delta > i64::MAX as f64 {
                return None;
            }
            now.checked_add(delta.round() as i64)?
        }
        Input::Date { date, time } => {
            let (year, month, day) = parse_date(date)?;
            let (hour, minute) = parse_time(time)?;
            let days = days_from_civil(year, month, day);
            let local_ms = days * DAY_MS + (hour as i64 * 60 + minute as i64) * MINUTE_MS;
            let wake = local_ms.checked_sub(offset_minutes * MINUTE_MS)?;
            // Reject rolled-over dates and nonexistent local times at DST transitions.
            if local_snooze_date(wake, offset_minutes) != *date
                || local_snooze_time(wake, offset_minutes) != *time
            {
                return None;
            }
            wake
        }
    };
    if wake > now {
        Some(iso_from_ms(wake))
    } else {
        None
    }
}

pub fn iso_from_ms(ms: i64) -> String {
    let days = ms.div_euclid(DAY_MS);
    let rem = ms.rem_euclid(DAY_MS);
    let (year, month, day) = civil_from_days(days);
    let seconds = rem / 1000;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.000Z",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

pub const SCREEN_ID: &str = "U9";
pub const IMPLEMENTED: bool = true;

/// This is a dialog over the sidebar, so its address shows the thread page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

#[cfg(test)]
mod tests;
