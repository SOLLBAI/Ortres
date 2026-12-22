//! The snooze menu's presets: `resolveSnoozePresets` of `state/threadSettled.ts`, with the
//! defaults of `contracts/settings.ts`.

use std::collections::HashSet;

use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan, ZonedDateTime};
use serde_json::{Value, json};

use crate::i18n::I18n;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preset {
    pub label: String,
    /// When it wakes, as the menu shows it.
    pub when: String,
    pub until_ms: i64,
}

/// `DEFAULT_SNOOZE_PRESETS`.
fn defaults() -> Vec<Value> {
    vec![
        json!({"kind": "after", "minutes": 60}),
        json!({"kind": "after", "minutes": 180}),
        json!({"kind": "at", "day": "today", "time": "18:00"}),
        json!({"kind": "at", "day": "tomorrow", "time": "09:00"}),
        json!({"kind": "at", "day": "monday", "time": "09:00"}),
    ]
}

/// The wire form of an instant, as `Date.toISOString` writes it.
pub fn iso(ms: i64) -> Option<String> {
    let at = Timestamp::from_millisecond(ms).ok()?;
    Some(at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

fn duration_label(i18n: &I18n, minutes: u64) -> String {
    if minutes.is_multiple_of(24 * 60) {
        i18n.plural(
            "{count, plural, one {In {count} day} other {In {count} days}}",
            minutes / (24 * 60),
        )
    } else if minutes.is_multiple_of(60) {
        i18n.plural(
            "{count, plural, one {In {count} hour} other {In {count} hours}}",
            minutes / 60,
        )
    } else {
        i18n.plural(
            "{count, plural, one {In {count} minute} other {In {count} minutes}}",
            minutes,
        )
    }
}

/// Days from `now` to a set-time preset's day, and the day's weekday from Sunday.
fn days_ahead(day: &str, now: &ZonedDateTime) -> Option<i64> {
    let index = match day {
        "today" => return Some(0),
        "tomorrow" => return Some(1),
        "sunday" => 0,
        "monday" => 1,
        "tuesday" => 2,
        "wednesday" => 3,
        "thursday" => 4,
        "friday" => 5,
        "saturday" => 6,
        _ => return None,
    };
    let today = i64::from(now.weekday().to_sunday_zero_offset());
    Some(match (index - today + 7) % 7 {
        0 => 7,
        days => days,
    })
}

/// `snoozePresetLabel` of a set time: it follows the actual day gap.
fn day_label(i18n: &I18n, day: &str, ahead: i64, hour: i8) -> String {
    let next = ahead == 7;
    match ahead {
        0 if hour < 12 => i18n.t("This morning"),
        0 if hour < 17 => i18n.t("This afternoon"),
        0 => i18n.t("This evening"),
        1 => i18n.t("Tomorrow"),
        _ => match day {
            "monday" => i18n.t("Next week"),
            "tuesday" if next => i18n.t("Next Tuesday"),
            "tuesday" => i18n.t("Tuesday"),
            "wednesday" if next => i18n.t("Next Wednesday"),
            "wednesday" => i18n.t("Wednesday"),
            "thursday" if next => i18n.t("Next Thursday"),
            "thursday" => i18n.t("Thursday"),
            "friday" if next => i18n.t("Next Friday"),
            "friday" => i18n.t("Friday"),
            "saturday" if next => i18n.t("Next Saturday"),
            "saturday" => i18n.t("Saturday"),
            "sunday" if next => i18n.t("Next Sunday"),
            "sunday" => i18n.t("Sunday"),
            _ => String::new(),
        },
    }
}

fn resolve(i18n: &I18n, setting: &Value, now: &ZonedDateTime, twelve_hour: bool) -> Option<Preset> {
    let (label, wake, names_day) = match setting.get("kind")?.as_str()? {
        "after" => {
            let minutes = setting.get("minutes")?.as_i64()?;
            let wake = now.checked_add(minutes.minutes()).ok()?;
            let minutes = u64::try_from(minutes).ok()?;
            (duration_label(i18n, minutes), wake, false)
        }
        "at" => {
            let day = setting.get("day")?.as_str()?;
            let (hour, minute) = setting.get("time")?.as_str()?.split_once(':')?;
            let (hour, minute) = (hour.parse().ok()?, minute.parse().ok()?);
            let ahead = days_ahead(day, now)?;
            // Calendar days, so a change of clocks does not skip one.
            let wake = now
                .checked_add(ahead.days())
                .ok()?
                .with()
                .hour(hour)
                .minute(minute)
                .second(0)
                .subsec_nanosecond(0)
                .build()
                .ok()?;
            // A today option whose time has passed is left out until tomorrow.
            if wake.timestamp() <= now.timestamp() {
                return None;
            }
            let label = day_label(i18n, day, ahead, hour);
            (label, wake, !(ahead > 1 && day == "monday"))
        }
        _ => return None,
    };
    let pattern = if twelve_hour { "%-I:%M %p" } else { "%H:%M" };
    let time = wake.strftime(pattern).to_string();
    // Durations and "Next week" do not name the wake day, so another day shows it.
    let when = if names_day || wake.date() == now.date() {
        time
    } else {
        format!("{} {time}", wake.strftime("%a"))
    };
    Some(Preset {
        label,
        when,
        until_ms: wake.timestamp().as_millisecond(),
    })
}

/// The menu: soonest first, one row per wake minute.
pub fn presets(
    i18n: &I18n,
    config: Option<&Value>,
    now_ms: i64,
    zone: &TimeZone,
    twelve_hour: bool,
) -> Vec<Preset> {
    let Ok(now) = Timestamp::from_millisecond(now_ms) else {
        return Vec::new();
    };
    let now = now.to_zoned_datetime(zone.clone());
    let saved = config
        .and_then(|config| config.get("settings")?.get("snoozePresets")?.as_array())
        .cloned()
        .unwrap_or_else(defaults);
    let mut presets: Vec<Preset> = saved
        .iter()
        .filter_map(|setting| resolve(i18n, setting, &now, twelve_hour))
        .collect();
    presets.sort_by_key(|preset| preset.until_ms / 60_000);
    let mut seen = HashSet::new();
    presets.retain(|preset| seen.insert(preset.until_ms / 60_000));
    presets
}
