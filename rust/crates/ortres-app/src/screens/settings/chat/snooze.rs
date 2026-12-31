//! The options of the snooze menu: `threadSettled.ts` and `SnoozePresetsSettings.logic.ts`.
//! Times are minutes since 1970 on this computer's clock.

use serde_json::{Value, json};

use super::strings as copy;

pub const MOST_PRESETS: usize = 8;
pub const MOST_MINUTES: i64 = 30 * 24 * 60;
const DAY: i64 = 24 * 60;
const NINE: i64 = 9 * 60;

pub const UNITS: [(&str, i64); 3] = [("minute", 1), ("hour", 60), ("day", DAY)];

/// The name of a unit after `amount`.
pub fn unit_label(unit: usize, amount: i64) -> String {
    let name = UNITS[unit].0;
    if amount == 1 {
        name.to_owned()
    } else {
        format!("{name}s")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    After {
        minutes: i64,
    },
    /// `day` is a place in [`copy::DAYS`], `time` the minute of that day.
    At {
        day: usize,
        time: i64,
    },
}

use Preset::{After, At};

const TODAY: usize = 0;
const TOMORROW: usize = 1;
const MONDAY: usize = 2;
const SATURDAY: usize = 7;

pub const DEFAULTS: [Preset; 5] = [
    After { minutes: 60 },
    After { minutes: 180 },
    At {
        day: TODAY,
        time: 18 * 60,
    },
    At {
        day: TOMORROW,
        time: NINE,
    },
    At {
        day: MONDAY,
        time: NINE,
    },
];
/// Offered after the defaults to a person who adds an option.
const MORE: [Preset; 3] = [
    After { minutes: 30 },
    At {
        day: SATURDAY,
        time: NINE,
    },
    After { minutes: DAY },
];

pub fn time_text(time: i64) -> String {
    format!("{:02}:{:02}", time / 60, time % 60)
}

pub fn read_time(text: &str) -> Option<i64> {
    let (hour, minute) = text.trim().split_once(':')?;
    let number = |text: &str, below: i64| {
        let is_plain = (1..=2).contains(&text.len()) && text.bytes().all(|it| it.is_ascii_digit());
        text.parse::<i64>()
            .ok()
            .filter(|it| is_plain && *it < below)
    };
    Some(number(hour, 24)? * 60 + number(minute, 60).filter(|_| minute.len() == 2)?)
}

/// The presets of the settings; one that this app does not know is left out.
pub fn read(value: &Value) -> Vec<Preset> {
    let Some(presets) = value.as_array() else {
        return DEFAULTS.to_vec();
    };
    presets
        .iter()
        .filter_map(|preset| {
            if preset["kind"] == "after" {
                let minutes = preset["minutes"].as_i64()?;
                return Some(After { minutes });
            }
            let named = preset["day"].as_str()?;
            Some(At {
                day: copy::DAYS.iter().position(|(key, ..)| *key == named)?,
                time: read_time(preset["time"].as_str()?)?,
            })
        })
        .collect()
}

pub fn write(presets: &[Preset]) -> Value {
    let written = presets.iter().map(|preset| match *preset {
        After { minutes } => json!({ "kind": "after", "minutes": minutes }),
        At { day, time } => {
            json!({ "kind": "at", "day": copy::DAYS[day].0, "time": time_text(time) })
        }
    });
    Value::Array(written.collect())
}

/// `splitMinutes`: the amount and the largest unit that says `minutes` exactly.
pub fn split(minutes: i64) -> (i64, usize) {
    let unit = (0..UNITS.len())
        .rev()
        .find(|unit| minutes % UNITS[*unit].1 == 0)
        .unwrap_or(0);
    (minutes / UNITS[unit].1, unit)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wake {
    pub label: String,
    pub when: String,
    pub at: i64,
}

/// Monday is 0.
fn weekday(at: i64) -> i64 {
    (at.div_euclid(DAY) + 3).rem_euclid(7)
}

fn clock_text(at: i64, twelve_hour: bool) -> String {
    let time = at.rem_euclid(DAY);
    if !twelve_hour {
        return time_text(time);
    }
    let (hour, half) = (time / 60, if time < DAY / 2 { "AM" } else { "PM" });
    format!("{}:{:02} {half}", (hour + 11) % 12 + 1, time % 60)
}

/// `resolveSnoozePreset`; `None` for a time of today that has passed.
pub fn wake(preset: Preset, now: i64, twelve_hour: bool) -> Option<Wake> {
    let midnight = now - now.rem_euclid(DAY);
    let (at, label, names_day) = match preset {
        After { minutes } => {
            let (amount, unit) = split(minutes);
            let label = format!("In {amount} {}", unit_label(unit, amount));
            (now + minutes, label, false)
        }
        At { day, time } => {
            let ahead = match day {
                TODAY => 0,
                TOMORROW => 1,
                _ => match (day as i64 - MONDAY as i64 - weekday(now)).rem_euclid(7) {
                    0 => 7,
                    ahead => ahead,
                },
            };
            let at = midnight + ahead * DAY + time;
            if at <= now {
                return None;
            }
            let label = match (ahead, time / 60) {
                (0, ..12) => copy::THIS_MORNING.to_owned(),
                (0, 12..17) => copy::THIS_AFTERNOON.to_owned(),
                (0, _) => copy::THIS_EVENING.to_owned(),
                (1, _) => copy::DAYS[TOMORROW].1.to_owned(),
                _ if day == MONDAY => copy::NEXT_WEEK.to_owned(),
                (7, _) => format!("Next {}", copy::DAYS[day].1),
                _ => copy::DAYS[day].1.to_owned(),
            };
            (at, label, ahead < 2 || day != MONDAY)
        }
    };
    let time = clock_text(at, twelve_hour);
    let when = if names_day || at.div_euclid(DAY) == now.div_euclid(DAY) {
        time
    } else {
        let name = copy::DAYS[MONDAY + weekday(at) as usize].1;
        format!("{} {time}", &name[..3])
    };
    Some(Wake { label, when, at })
}

/// What stands beside a row: its place in the menu, or why it has none.
pub fn preview(
    presets: &[Preset],
    index: usize,
    now: i64,
    twelve_hour: bool,
) -> Result<Wake, &'static str> {
    let preset = presets[index];
    let wake_of = |preset| wake(preset, now, twelve_hour);
    let found = wake_of(preset).ok_or(copy::PASSED_TODAY)?;
    let above = &presets[..index];
    if above.contains(&preset) {
        return Err(copy::DUPLICATE);
    }
    let is_taken = above
        .iter()
        .any(|it| wake_of(*it).is_some_and(|it| it.at == found.at));
    if is_taken {
        Err(copy::SAME_TIME)
    } else {
        Ok(found)
    }
}

/// The line under the rows.
pub fn menu_line(presets: &[Preset], now: i64, twelve_hour: bool) -> String {
    let mut menu: Vec<Wake> = (0..presets.len())
        .filter_map(|index| preview(presets, index, now, twelve_hour).ok())
        .collect();
    menu.sort_by_key(|wake| wake.at);
    if menu.is_empty() {
        return copy::ONLY_CUSTOM.to_owned();
    }
    let words: Vec<String> = menu
        .iter()
        .map(|wake| {
            let repeats = menu.iter().filter(|it| it.label == wake.label).count() > 1;
            if repeats {
                format!("{} {}", wake.label, wake.when)
            } else {
                wake.label.clone()
            }
        })
        .collect();
    format!("Menu now: {}", words.join(" · "))
}

/// Whether two lists offer the same; their order is only how they are shown.
pub fn is_same(left: &[Preset], right: &[Preset]) -> bool {
    left.len() == right.len()
        && left.iter().all(|preset| {
            let count = |list: &[Preset]| list.iter().filter(|it| *it == preset).count();
            count(left) == count(right)
        })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub key: u64,
    pub preset: Preset,
    /// The chosen unit stays while the amount changes, so 59 → 60 minutes is not 1 hour.
    pub unit: usize,
    /// What the other kind of option last held, for a person who switches back.
    minutes: i64,
    time: i64,
}

impl Row {
    /// The amount and unit shown for a duration.
    pub fn amount(&self) -> (i64, usize) {
        let After { minutes } = self.preset else {
            return (1, 1);
        };
        if minutes % UNITS[self.unit].1 == 0 {
            (minutes / UNITS[self.unit].1, self.unit)
        } else {
            split(minutes)
        }
    }

    /// Switches to a duration (`None`) or to a day.
    pub fn set_when(&mut self, day: Option<usize>) {
        match self.preset {
            After { minutes } => self.minutes = minutes,
            At { time, .. } => self.time = time,
        }
        self.preset = match day {
            None => After {
                minutes: self.minutes,
            },
            Some(day) => At {
                day,
                time: self.time,
            },
        };
    }

    pub fn set_amount(&mut self, amount: i64, unit: usize) {
        self.unit = unit;
        let most = MOST_MINUTES / UNITS[unit].1;
        self.preset = After {
            minutes: amount.clamp(1, most) * UNITS[unit].1,
        };
    }
}

/// Edits build on a draft, so a second one made before the first is saved does not undo it.
#[derive(Debug, Default)]
pub struct Editor {
    pub rows: Vec<Row>,
    saved: Option<Vec<Preset>>,
    /// Sent to the server and not seen in its settings yet.
    pending: Vec<Vec<Preset>>,
    next_key: u64,
}

impl Editor {
    fn row(&mut self, preset: Preset) -> Row {
        self.next_key += 1;
        let (minutes, time) = match preset {
            After { minutes } => (minutes, NINE),
            At { time, .. } => (60, time),
        };
        Row {
            key: self.next_key,
            preset,
            unit: split(minutes).1,
            minutes,
            time,
        }
    }

    pub fn presets(&self) -> Vec<Preset> {
        self.rows.iter().map(|row| row.preset).collect()
    }

    pub fn replace(&mut self, presets: &[Preset], now: i64) {
        self.rows = presets.iter().map(|preset| self.row(*preset)).collect();
        self.sort(now);
    }

    /// Reads the server's list: the echo of an edit made here keeps the draft, anything else
    /// replaces it.
    pub fn sync(&mut self, saved: Vec<Preset>, now: i64) {
        if self.saved.as_ref() == Some(&saved) {
            return;
        }
        match self.pending.iter().position(|sent| *sent == saved) {
            Some(index) => {
                self.pending.drain(..=index);
            }
            None => {
                self.pending.clear();
                self.replace(&saved, now);
            }
        }
        self.saved = Some(saved);
    }

    /// The list to send after an edit.
    pub fn sent(&mut self) -> Value {
        let presets = self.presets();
        let written = write(&presets);
        self.pending.push(presets);
        written
    }

    /// The server refused; its list is read again.
    pub fn fail(&mut self) {
        self.pending.clear();
        self.saved = None;
    }

    pub fn add(&mut self) -> bool {
        let presets = self.presets();
        if presets.len() >= MOST_PRESETS {
            return false;
        }
        let next = DEFAULTS
            .iter()
            .chain(&MORE)
            .find(|preset| !presets.contains(preset))
            .copied()
            .unwrap_or(DEFAULTS[0]);
        let row = self.row(next);
        self.rows.push(row);
        true
    }

    /// Soonest first, and options that wake at no time now last.
    pub fn sort(&mut self, now: i64) {
        self.rows
            .sort_by_key(|row| wake(row.preset, now, false).map_or(i64::MAX, |wake| wake.at));
    }
}
