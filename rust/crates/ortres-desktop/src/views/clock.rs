//! Times as the reader's computer writes them (`apps/web/src/timestampFormat.ts`). The web app
//! takes a locale's forms from the browser; this knows the hour cycle and the order of a short
//! date.

use std::sync::OnceLock;

use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};

use super::settings::{ClientSettings, TIMESTAMP_FORMAT};
use crate::i18n::{I18n, system_locales};

const TWELVE_HOUR_LANGUAGES: &[&str] = &["en", "ar", "hi", "bn", "ko", "ur"];
const TWELVE_HOUR_REGIONS: &[&str] = &[
    "US", "CA", "AU", "NZ", "IN", "PK", "BD", "PH", "LK", "MY", "SG", "HK", "TW", "KR", "EG", "SA",
    "AE", "JO", "KW", "QA", "BH", "OM", "CO", "PR",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShortDate {
    /// `7/31`
    MonthFirst,
    /// `7/31`, but `2026/7/31`
    YearFirst,
    /// `31/7`
    DayFirst,
    /// `31.7`
    Dotted,
    /// `07-31`
    Iso,
}

#[derive(Clone, Debug)]
pub struct Clock {
    zone: TimeZone,
    twelve_hour: bool,
    date: ShortDate,
}

fn system_locale() -> &'static str {
    static LOCALE: OnceLock<String> = OnceLock::new();
    LOCALE.get_or_init(|| system_locales().into_iter().next().unwrap_or_default())
}

fn parts(locale: &str) -> (&str, Option<&str>) {
    let mut parts = locale.split(['-', '_']);
    let language = parts.next().unwrap_or_default();
    (language, parts.find(|part| part.len() == 2))
}

fn has_twelve_hours(locale: &str) -> bool {
    match parts(locale) {
        // French Canada counts to 24.
        ("fr", _) => false,
        (_, Some(region)) => TWELVE_HOUR_REGIONS.contains(&region),
        (language, None) => TWELVE_HOUR_LANGUAGES.contains(&language),
    }
}

fn short_date(locale: &str) -> ShortDate {
    match parts(locale) {
        ("en", Some("CA")) | ("fr", Some("CA")) | ("sv" | "lt", _) => ShortDate::Iso,
        ("en", None | Some("US" | "PH")) => ShortDate::MonthFirst,
        ("ja" | "zh" | "ko", _) => ShortDate::YearFirst,
        (
            "de" | "ru" | "uk" | "pl" | "cs" | "sk" | "fi" | "nb" | "no" | "da" | "tr" | "hu"
            | "ro" | "bg",
            _,
        ) => ShortDate::Dotted,
        _ => ShortDate::DayFirst,
    }
}

/// Whether times show as `6:05 PM`.
pub fn is_twelve_hour(preferences: &ClientSettings) -> bool {
    match preferences.choice(TIMESTAMP_FORMAT) {
        "12-hour" => true,
        "24-hour" => false,
        _ => has_twelve_hours(system_locale()),
    }
}

fn ordinal(day: i8) -> &'static str {
    match (day % 10, day) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    }
}

impl Clock {
    pub fn new(preferences: &ClientSettings) -> Self {
        Self::of(
            system_locale(),
            is_twelve_hour(preferences),
            TimeZone::system(),
        )
    }

    pub fn of(locale: &str, twelve_hour: bool, zone: TimeZone) -> Self {
        Self {
            zone,
            twelve_hour,
            date: short_date(locale),
        }
    }

    fn at(&self, ms: i64) -> Option<ZonedDateTime> {
        let at = Timestamp::from_millisecond(ms).ok()?;
        Some(at.to_zoned_datetime(self.zone.clone()))
    }

    fn time(&self, at: &ZonedDateTime) -> String {
        let pattern = if self.twelve_hour {
            "%-I:%M %p"
        } else {
            "%H:%M"
        };
        at.strftime(pattern).to_string()
    }

    fn date(&self, at: &ZonedDateTime, with_year: bool) -> String {
        let pattern = match (self.date, with_year) {
            (ShortDate::MonthFirst | ShortDate::YearFirst, false) => "%-m/%-d",
            (ShortDate::MonthFirst, true) => "%-m/%-d/%Y",
            (ShortDate::YearFirst, true) => "%Y/%-m/%-d",
            (ShortDate::DayFirst, false) => "%-d/%-m",
            (ShortDate::DayFirst, true) => "%-d/%-m/%Y",
            (ShortDate::Dotted, false) => "%-d.%-m.",
            (ShortDate::Dotted, true) => "%-d.%-m.%Y",
            (ShortDate::Iso, false) => "%m-%d",
            (ShortDate::Iso, true) => "%Y-%m-%d",
        };
        at.strftime(pattern).to_string()
    }

    /// `formatDayAwareTimestamp`
    pub fn day_aware(&self, ms: i64, now_ms: i64, i18n: &I18n) -> String {
        let (Some(at), Some(now)) = (self.at(ms), self.at(now_ms)) else {
            return String::new();
        };
        let time = self.time(&at);
        if at.date() >= now.date() {
            return time;
        }
        if at.date().tomorrow().is_ok_and(|next| next == now.date()) {
            return i18n.with("yesterday at {time}", &[("time", &time)]);
        }
        format!("{} {time}", self.date(&at, at.year() != now.year()))
    }

    /// `formatChatTimestampTooltip`; other languages than English show the short date.
    pub fn full(&self, ms: i64, i18n: &I18n) -> String {
        let Some(at) = self.at(ms) else {
            return String::new();
        };
        let time = self.time(&at);
        if i18n.locale() != "en" {
            return i18n.in_context_with(
                "message time, then its date",
                "{time}, {date}",
                &[("time", &time), ("date", &self.date(&at, true))],
            );
        }
        let day = at.day();
        format!("{time}, {day}{} {}", ordinal(day), at.strftime("%B %Y"))
    }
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
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn ms(text: &str) -> i64 {
        text.parse::<Timestamp>().unwrap().as_millisecond()
    }

    #[test]
    fn names_the_day_of_older_times() {
        let i18n = I18n::default();
        let now = ms("2026-03-10T12:00:00Z");
        let shown = |locale: &str, twelve, at: &str| {
            Clock::of(locale, twelve, TimeZone::UTC).day_aware(ms(at), now, &i18n)
        };
        assert_eq!(shown("en-US", true, "2026-03-10T18:05:00Z"), "6:05 PM");
        assert_eq!(shown("en-US", false, "2026-03-10T08:05:00Z"), "08:05");
        assert_eq!(
            shown("en-US", true, "2026-03-09T23:59:00Z"),
            "yesterday at 11:59 PM"
        );
        assert_eq!(shown("en-US", true, "2026-03-01T08:00:00Z"), "3/1 8:00 AM");
        assert_eq!(shown("vi-VN", false, "2026-03-01T08:00:00Z"), "1/3 08:00");
        assert_eq!(
            shown("vi-VN", false, "2025-12-31T08:00:00Z"),
            "31/12/2025 08:00"
        );
        assert_eq!(
            shown("de-DE", false, "2025-12-31T08:00:00Z"),
            "31.12.2025 08:00"
        );
        assert_eq!(
            shown("ja-JP", false, "2025-12-31T08:00:00Z"),
            "2025/12/31 08:00"
        );
    }

    #[test]
    fn a_day_starts_at_the_readers_midnight() {
        let zone = TimeZone::fixed(jiff::tz::offset(7));
        let clock = Clock::of("vi-VN", false, zone);
        let shown = clock.day_aware(
            ms("2026-03-09T16:30:00Z"),
            ms("2026-03-09T17:30:00Z"),
            &I18n::default(),
        );
        assert_eq!(shown, "yesterday at 23:30");
    }

    #[test]
    fn says_the_whole_date_on_hover() {
        let clock = Clock::of("en-US", true, TimeZone::UTC);
        let mut i18n = I18n::default();
        let at = ms("2026-03-22T08:05:00Z");
        assert_eq!(clock.full(at, &i18n), "8:05 AM, 22nd March 2026");
        assert_eq!(
            clock.full(ms("2026-03-11T08:05:00Z"), &i18n),
            "8:05 AM, 11th March 2026"
        );
        i18n.set_language("de", &[]).unwrap();
        assert!(clock.full(at, &i18n).contains("3/22/2026"));
    }

    #[test]
    fn follows_the_system_locale_for_the_hour_cycle() {
        for (locale, twelve) in [
            ("en-US", true),
            ("en-GB", false),
            ("fr-CA", false),
            ("vi-VN", false),
            ("de", false),
            ("en", true),
            ("zh-Hant-TW", true),
            ("", false),
        ] {
            assert_eq!(has_twelve_hours(locale), twelve, "{locale}");
        }
    }

    #[test]
    fn writes_durations_as_the_web_app_does() {
        let i18n = I18n::default();
        for (ms, text) in [
            (0, "0ms"),
            (400, "400ms"),
            (1_000, "1s"),
            (2_340, "2.3s"),
            (22_000, "22s"),
            (59_600, "1m 0s"),
            (61_000, "1m 1s"),
            (3_600_000, "1h"),
            (3_605_000, "1h 5s"),
            (3_725_000, "1h 2m 5s"),
        ] {
            assert_eq!(duration(ms, &i18n), text);
        }
    }
}
