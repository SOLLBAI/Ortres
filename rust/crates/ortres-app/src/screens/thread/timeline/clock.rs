//! Times and durations as the chat writes them (`apps/web/src/timestampFormat.ts`).

use std::time::{SystemTime, UNIX_EPOCH};

use ortres_shared::date_parse::date_parse;

use super::words::I18n;

const MINUTE: i64 = 60_000;
const DAY: i64 = 24 * 60 * MINUTE;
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

pub fn now_ms() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as i64)
}

/// How to write a time: the `timestampFormat` setting, `locale` being 12 hours in English.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    twelve_hour: bool,
    /// Fixed for pictures and tests; else the zone of this computer.
    offset: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Wall {
    day: i64,
    year: i64,
    month: usize,
    month_day: i64,
    hour: i64,
    minute: i64,
}

/// The civil date of a day counted from 1970-01-01.
fn civil(day: i64) -> (i64, usize, i64) {
    let shifted = day + 719_468;
    let era = shifted.div_euclid(146_097);
    let of_era = shifted.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * of_year + 2) / 153;
    let month_day = of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = (shifted_month + 2) % 12 + 1;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month as usize, month_day)
}

fn wall(ms: i64) -> Wall {
    let day = ms.div_euclid(DAY);
    let minutes = ms.rem_euclid(DAY) / MINUTE;
    let (year, month, month_day) = civil(day);
    Wall {
        day,
        year,
        month,
        month_day,
        hour: minutes / 60,
        minute: minutes % 60,
    }
}

/// How far this computer's clock is ahead of UTC at `ms`. A date without a zone is local time,
/// so reading the UTC time as one gives the offset; the second pass is right after a change to
/// or from summer time.
pub fn local_offset(ms: i64) -> i64 {
    let offset_of = |local: i64| {
        let at = wall(local);
        let text = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:00",
            at.year, at.month, at.month_day, at.hour, at.minute
        );
        date_parse(&text).map_or(0, |utc| local.div_euclid(MINUTE) * MINUTE - utc)
    };
    offset_of(ms + offset_of(ms))
}

fn ordinal(day: i64) -> &'static str {
    match (day % 10, day) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    }
}

impl Clock {
    pub fn new(format: &str) -> Self {
        Self {
            twelve_hour: format != "24-hour",
            offset: None,
        }
    }

    pub fn utc(twelve_hour: bool) -> Self {
        Self {
            twelve_hour,
            offset: Some(0),
        }
    }

    fn at(self, ms: i64) -> Wall {
        wall(ms + self.offset.unwrap_or_else(|| local_offset(ms)))
    }

    fn time(self, at: Wall) -> String {
        if !self.twelve_hour {
            return format!("{:02}:{:02}", at.hour, at.minute);
        }
        let half = if at.hour < 12 { "AM" } else { "PM" };
        format!("{}:{:02} {half}", (at.hour + 11) % 12 + 1, at.minute)
    }

    /// `02:05 PM`, as the Agents page times a message.
    pub fn is_twelve_hour(self) -> bool {
        self.twelve_hour
    }

    pub fn clock_time(self, ms: i64) -> String {
        let time = self.time(self.at(ms));
        if time.find(':') == Some(1) {
            format!("0{time}")
        } else {
            time
        }
    }

    /// `Dec 30, 02:05 PM`, as the Agents page dates an earlier session.
    pub fn short_date(self, ms: i64) -> String {
        let at = self.at(ms);
        let month = MONTHS.get(at.month - 1).copied().unwrap_or_default();
        let month = month.get(..3).unwrap_or(month);
        format!("{month} {}, {}", at.month_day, self.clock_time(ms))
    }

    /// `formatDayAwareTimestamp`
    pub fn day_aware(self, ms: i64, now_ms: i64) -> String {
        let (at, now) = (self.at(ms), self.at(now_ms));
        let time = self.time(at);
        if at.day >= now.day {
            time
        } else if at.day + 1 == now.day {
            format!("yesterday at {time}")
        } else if at.year == now.year {
            format!("{}/{} {time}", at.month, at.month_day)
        } else {
            format!("{}/{}/{} {time}", at.month, at.month_day, at.year)
        }
    }

    /// `formatChatTimestampTooltip`
    pub fn full(self, ms: i64) -> String {
        let at = self.at(ms);
        let day = at.month_day;
        let month = MONTHS.get(at.month - 1).copied().unwrap_or_default();
        format!(
            "{}, {day}{} {month} {}",
            self.time(at),
            ordinal(day),
            at.year
        )
    }
}

/// `formatWorkingTimerNow`, which counts whole seconds.
pub fn working_for(ms: i64, i18n: &I18n) -> String {
    let seconds = ms.max(0) / 1_000;
    if seconds < 60 {
        return i18n.with("{seconds}s", &[("seconds", &seconds.to_string())]);
    }
    duration(seconds * 1_000, i18n)
}

/// `formatDuration`
pub fn duration(ms: i64, i18n: &I18n) -> String {
    let ms = ms.max(0);
    if ms < 1_000 {
        return i18n.with("{ms}ms", &[("ms", &ms.to_string())]);
    }
    let seconds_only = |seconds: String| i18n.with("{seconds}s", &[("seconds", &seconds)]);
    if ms < 10_000 {
        let tenths = (ms + 50) / 100;
        return seconds_only((tenths as f64 / 10.0).to_string());
    }
    // The unit is chosen after rounding, so 59.5 seconds never shows as "60s".
    let total = (ms + 500) / 1_000;
    if total < 60 {
        return seconds_only(total.to_string());
    }
    let (hours, minutes, seconds) = (total / 3_600, total % 3_600 / 60, total % 60);
    let [h, m, s] = [hours, minutes, seconds].map(|value| value.to_string());
    match (hours, minutes, seconds) {
        (0, ..) => i18n.with("{minutes}m {seconds}s", &[("minutes", &m), ("seconds", &s)]),
        (_, 1.., _) => i18n.with(
            "{hours}h {minutes}m {seconds}s",
            &[("hours", &h), ("minutes", &m), ("seconds", &s)],
        ),
        (_, _, 1..) => i18n.with("{hours}h {seconds}s", &[("hours", &h), ("seconds", &s)]),
        _ => i18n.with("{hours}h", &[("hours", &h)]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(text: &str) -> i64 {
        date_parse(text).unwrap_or_default()
    }

    #[test]
    fn names_the_day_of_older_times() {
        let now = ms("2026-03-10T12:00:00Z");
        let shown = |twelve, at: &str| Clock::utc(twelve).day_aware(ms(at), now);
        assert_eq!(shown(true, "2026-03-10T18:05:00Z"), "6:05 PM");
        assert_eq!(shown(true, "2026-03-10T00:05:00Z"), "12:05 AM");
        assert_eq!(shown(false, "2026-03-10T08:05:00Z"), "08:05");
        assert_eq!(shown(true, "2026-03-09T23:59:00Z"), "yesterday at 11:59 PM");
        assert_eq!(shown(true, "2026-03-01T08:00:00Z"), "3/1 8:00 AM");
        assert_eq!(shown(true, "2025-12-31T08:00:00Z"), "12/31/2025 8:00 AM");
        assert_eq!(
            Clock::utc(true).full(ms("2024-02-29T08:05:00Z")),
            "8:05 AM, 29th February 2024"
        );
    }

    #[test]
    fn a_local_time_reads_back_as_the_same_instant() {
        for text in ["2026-01-02T03:04:00Z", "2026-07-02T21:04:00Z"] {
            let at = Clock::new("24-hour").at(ms(text));
            let local = format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:00",
                at.year, at.month, at.month_day, at.hour, at.minute
            );
            assert_eq!(date_parse(&local), Some(ms(text)), "{text}");
        }
    }

    #[test]
    fn writes_durations_as_the_web_app_does() {
        for (ms, text) in [
            (400, "400ms"),
            (2_340, "2.3s"),
            (22_000, "22s"),
            (59_600, "1m 0s"),
            (3_605_000, "1h 5s"),
            (3_725_000, "1h 2m 5s"),
        ] {
            assert_eq!(duration(ms, &I18n), text);
        }
    }
}
