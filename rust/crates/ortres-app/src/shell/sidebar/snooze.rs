//! The snooze menu's presets: `resolveSnoozePresets` of `state/threadSettled.ts`, with the
//! defaults of `contracts/settings.ts`.

use std::collections::HashSet;

use serde_json::{Value, json};

use crate::live::commands::{from_local, offset_minutes};
use crate::screens::snooze::iso_from_ms;

use super::strings;

const MINUTE_MS: i64 = 60_000;
const DAY_MS: i64 = 24 * 60 * MINUTE_MS;

/// The far-future wake stored for an indefinite snooze, so older clients still see it snoozed.
pub const INDEFINITE_UNTIL: &str = "9999-12-31T23:59:59.000Z";
pub const INDEFINITE_UNTIL_MS: i64 = 253_402_300_799_000;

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

fn duration_label(minutes: i64) -> String {
    let (count, unit) = if minutes % (24 * 60) == 0 {
        (minutes / (24 * 60), "day")
    } else if minutes % 60 == 0 {
        (minutes / 60, "hour")
    } else {
        (minutes, "minute")
    };
    format!("In {count} {unit}{}", if count == 1 { "" } else { "s" })
}

const DAYS: [(&str, &str); 7] = [
    ("sunday", "Sunday"),
    ("monday", "Monday"),
    ("tuesday", "Tuesday"),
    ("wednesday", "Wednesday"),
    ("thursday", "Thursday"),
    ("friday", "Friday"),
    ("saturday", "Saturday"),
];

/// Sunday is 0. The epoch was a Thursday.
fn weekday(day: i64) -> usize {
    (day + 4).rem_euclid(7) as usize
}

/// Days from `today` to a set-time preset's day; a weekday is always ahead.
fn days_ahead(day: &str, today: i64) -> Option<i64> {
    let index = match day {
        "today" => return Some(0),
        "tomorrow" => return Some(1),
        _ => DAYS.iter().position(|(name, _)| *name == day)?,
    };
    Some(match (index as i64 - weekday(today) as i64).rem_euclid(7) {
        0 => 7,
        days => days,
    })
}

/// `snoozePresetLabel` of a set time: it follows the actual day gap.
fn day_label(day: &str, ahead: i64, hour: i64) -> String {
    match ahead {
        0 if hour < 12 => "This morning".to_owned(),
        0 if hour < 17 => "This afternoon".to_owned(),
        0 => "This evening".to_owned(),
        1 => "Tomorrow".to_owned(),
        _ if day == "monday" => "Next week".to_owned(),
        _ => {
            let name = DAYS.iter().find(|(name, _)| *name == day);
            let name = name.map_or("", |(_, name)| name);
            if ahead == 7 {
                format!("Next {name}")
            } else {
                name.to_owned()
            }
        }
    }
}

fn clock(minute_of_day: i64, twelve_hour: bool) -> String {
    let (hour, minute) = (minute_of_day / 60, minute_of_day % 60);
    if !twelve_hour {
        return format!("{hour:02}:{minute:02}");
    }
    let half = if hour < 12 { "AM" } else { "PM" };
    let hour = match hour % 12 {
        0 => 12,
        hour => hour,
    };
    format!("{hour}:{minute:02} {half}")
}

fn resolve(setting: &Value, now_ms: i64, twelve_hour: bool) -> Option<Preset> {
    let wall_now = now_ms + offset_minutes(now_ms) * MINUTE_MS;
    let today = wall_now.div_euclid(DAY_MS);
    let (label, until_ms, wall, names_day) = match setting.get("kind")?.as_str()? {
        "after" => {
            let minutes = setting.get("minutes")?.as_i64().filter(|it| *it > 0)?;
            let until = now_ms + minutes * MINUTE_MS;
            let wall = until + offset_minutes(until) * MINUTE_MS;
            (duration_label(minutes), until, wall, false)
        }
        "at" => {
            let day = setting.get("day")?.as_str()?;
            let (hour, minute) = setting.get("time")?.as_str()?.split_once(':')?;
            let (hour, minute) = (hour.parse::<i64>().ok()?, minute.parse::<i64>().ok()?);
            let ahead = days_ahead(day, today)?;
            // Calendar days, so a change of clocks does not skip one.
            let wall = (today + ahead) * DAY_MS + (hour * 60 + minute) * MINUTE_MS;
            let until = from_local(iso_from_ms(wall).trim_end_matches('Z'))?;
            // A today option whose time has passed is left out until tomorrow.
            if until <= now_ms {
                return None;
            }
            let names_day = !(ahead > 1 && day == "monday");
            (day_label(day, ahead, hour), until, wall, names_day)
        }
        _ => return None,
    };
    let time = clock(wall.rem_euclid(DAY_MS) / MINUTE_MS, twelve_hour);
    let wake_day = wall.div_euclid(DAY_MS);
    // Durations and "Next week" do not name the wake day, so another day shows it.
    let when = if names_day || wake_day == today {
        time
    } else {
        let (_, name) = DAYS[weekday(wake_day)];
        format!("{} {time}", &name[..3])
    };
    Some(Preset {
        label,
        when,
        until_ms,
    })
}

/// The menu: soonest first, one row per wake minute.
pub fn presets(config: Option<&Value>, now_ms: i64, twelve_hour: bool) -> Vec<Preset> {
    let saved = config
        .and_then(|config| config.get("settings")?.get("snoozePresets")?.as_array())
        .cloned()
        .unwrap_or_else(defaults);
    let mut presets: Vec<Preset> = saved
        .iter()
        .filter_map(|setting| resolve(setting, now_ms, twelve_hour))
        .collect();
    presets.sort_by_key(|preset| preset.until_ms / MINUTE_MS);
    let mut seen = HashSet::new();
    presets.retain(|preset| seen.insert(preset.until_ms / MINUTE_MS));
    presets.push(Preset {
        label: strings::UNTIL_I_WAKE.to_owned(),
        when: String::new(),
        until_ms: INDEFINITE_UNTIL_MS,
    });
    presets
}
