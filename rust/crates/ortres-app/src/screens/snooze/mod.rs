//! Custom snooze dialog: date/time or duration, with the web date rules.
//! Rendering will use `crate::theme` and `crate::ui` once the native app base lands.

pub mod strings;

use serde::{Deserialize, Serialize};

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Fixture {
    pub connection: String,
    #[serde(default)]
    pub can_snooze: bool,
    pub thread_id: String,
    #[serde(default)]
    pub thread_title: String,
    pub now: i64,
    #[serde(default)]
    pub offset_minutes: i64,
    #[serde(default)]
    pub week_starts_on: u32,
    #[serde(default)]
    pub locale: String,
    #[serde(default)]
    pub saving: bool,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Date,
    Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
pub enum ViewState {
    Loading,
    Ready,
    Failed(String),
    Disconnected,
    NoPermission,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Focus {
    ModeDate,
    ModeDuration,
    Date,
    Time,
    Amount,
    Unit,
    EditOptions,
    Cancel,
    Submit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Callback {
    Submit { snoozed_until: String },
    Cancel,
    EditOptions,
    Close,
    Retry,
}

pub trait Callbacks {
    fn dispatch(&mut self, callback: Callback);
}

#[derive(Clone, Debug)]
pub struct Screen {
    pub fixture: Fixture,
    pub mode: Mode,
    pub date: String,
    pub time: String,
    pub calendar_open: bool,
    pub calendar_month: (i32, u32),
    pub amount: String,
    pub unit: Unit,
    pub error: Option<String>,
    pub focus: Focus,
    pub saved_until: Option<String>,
    pub submit_error: Option<String>,
}

impl Screen {
    pub fn new(fixture: Fixture) -> Self {
        let initial = fixture.now + HOUR_MS;
        let date = local_snooze_date(initial, fixture.offset_minutes);
        let time = local_snooze_time(initial, fixture.offset_minutes);
        let (year, month, _) = calendar_parts(fixture.now, fixture.offset_minutes);
        Self {
            fixture,
            mode: Mode::Date,
            date,
            time,
            calendar_open: false,
            calendar_month: (year, month),
            amount: "2".into(),
            unit: Unit::Hours,
            error: None,
            focus: Focus::Date,
            saved_until: None,
            submit_error: None,
        }
    }

    pub fn view_state(&self) -> ViewState {
        if self.fixture.connection == "loading" {
            return ViewState::Loading;
        }
        if self.fixture.connection == "disconnected" {
            return ViewState::Disconnected;
        }
        if !self.fixture.can_snooze {
            return ViewState::NoPermission;
        }
        if self.fixture.connection == "failed" {
            return ViewState::Failed(
                self.fixture
                    .error
                    .clone()
                    .unwrap_or_else(|| strings::FAILED.to_owned()),
            );
        }
        ViewState::Ready
    }

    pub fn can_submit(&self) -> bool {
        self.view_state() == ViewState::Ready && !self.fixture.saving && self.saved_until.is_none()
    }

    pub fn input(&self) -> Input {
        match self.mode {
            Mode::Date => Input::Date {
                date: self.date.clone(),
                time: self.time.clone(),
            },
            Mode::Duration => Input::Duration {
                amount: self.amount.clone(),
                unit: self.unit.clone(),
            },
        }
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.error = None;
        self.focus = match mode {
            Mode::Date => Focus::Date,
            Mode::Duration => Focus::Amount,
        };
    }

    pub fn set_date(&mut self, date: String) {
        if self.day_disabled(&date) {
            return;
        }
        if let Some((year, month, _)) = parse_date(&date) {
            self.calendar_month = (year, month);
        }
        self.date = date;
        self.calendar_open = false;
        self.error = None;
    }

    pub fn set_time(&mut self, time: String) {
        self.time = time;
        self.error = None;
    }

    pub fn set_amount(&mut self, amount: String) {
        self.amount = amount;
        self.error = None;
    }

    pub fn set_unit(&mut self, unit: Unit) {
        self.unit = unit;
        self.error = None;
    }

    pub fn step_amount(&mut self, delta: f64) {
        let current = self
            .amount
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let next = (current + delta).max(0.0);
        self.amount = if next.fract() == 0.0 {
            format!("{}", next as i64)
        } else {
            format!("{next}")
        };
        self.error = None;
    }

    pub fn today(&self) -> String {
        local_snooze_date(self.fixture.now, self.fixture.offset_minutes)
    }

    pub fn calendar_days(&self) -> Vec<CalendarDay> {
        let (year, month) = self.calendar_month;
        let today = self.today();
        let first_weekday = weekday_of(year, month, 1);
        let start = (first_weekday - (self.fixture.week_starts_on as i32)).rem_euclid(7);
        let total = days_in_month(year, month) as usize;
        let mut days = Vec::new();
        for _ in 0..start {
            days.push(CalendarDay::Blank);
        }
        for day in 1..=total {
            let date = format!("{year:04}-{month:02}-{day:02}");
            days.push(CalendarDay::Day {
                day: day as u32,
                disabled: date < today,
                selected: date == self.date,
                date,
            });
        }
        days
    }

    pub fn day_disabled(&self, date: &str) -> bool {
        date < self.today().as_str()
    }

    pub fn move_month(&mut self, delta: i32) {
        let (mut year, mut month) = self.calendar_month;
        let total = year * 12 + (month as i32 - 1) + delta;
        year = total.div_euclid(12);
        month = (total.rem_euclid(12) + 1) as u32;
        let (today_year, today_month, _) =
            calendar_parts(self.fixture.now, self.fixture.offset_minutes);
        if (year, month) < (today_year, today_month) {
            return;
        }
        self.calendar_month = (year, month);
    }

    pub fn toggle_calendar(&mut self, open: bool) {
        self.calendar_open = open;
        if open {
            let (year, month, _) = calendar_parts(self.fixture.now, self.fixture.offset_minutes);
            if self.calendar_month < (year, month) {
                self.calendar_month = (year, month);
            }
        }
    }

    pub fn submit(&mut self, now: i64, callbacks: &mut dyn Callbacks) {
        if !self.can_submit() {
            return;
        }
        let input = self.input();
        let Some(until) = resolve_custom_snooze(&input, now, self.fixture.offset_minutes) else {
            self.error = Some(match self.mode {
                Mode::Date => strings::INVALID_DATE.to_owned(),
                Mode::Duration => strings::INVALID_DURATION.to_owned(),
            });
            return;
        };
        self.error = None;
        self.saved_until = Some(until.clone());
        self.fixture.saving = true;
        callbacks.dispatch(Callback::Submit {
            snoozed_until: until,
        });
    }

    pub fn submit_now(&mut self, callbacks: &mut dyn Callbacks) {
        let now = self.fixture.now;
        self.submit(now, callbacks);
    }

    pub fn finish_submit(&mut self, ok: bool, error: Option<String>) {
        self.fixture.saving = false;
        if ok {
            self.submit_error = None;
        } else {
            self.saved_until = None;
            self.submit_error = Some(error.unwrap_or_else(|| strings::FAILED.to_owned()));
        }
    }

    pub fn cancel(&mut self, callbacks: &mut dyn Callbacks) {
        callbacks.dispatch(Callback::Cancel);
    }

    pub fn edit_options(&mut self, callbacks: &mut dyn Callbacks) {
        callbacks.dispatch(Callback::EditOptions);
    }

    pub fn close_backdrop(&mut self, callbacks: &mut dyn Callbacks) {
        callbacks.dispatch(Callback::Close);
    }

    pub fn retry(&mut self, callbacks: &mut dyn Callbacks) {
        self.fixture.error = None;
        callbacks.dispatch(Callback::Retry);
    }

    pub fn focus_order(&self) -> Vec<Focus> {
        match self.mode {
            Mode::Date => vec![
                Focus::ModeDate,
                Focus::ModeDuration,
                Focus::Date,
                Focus::Time,
                Focus::EditOptions,
                Focus::Cancel,
                Focus::Submit,
            ],
            Mode::Duration => vec![
                Focus::ModeDate,
                Focus::ModeDuration,
                Focus::Amount,
                Focus::Unit,
                Focus::EditOptions,
                Focus::Cancel,
                Focus::Submit,
            ],
        }
    }

    pub fn focus_next(&mut self, delta: i32) {
        let order = self.focus_order();
        let Some(index) = order.iter().position(|f| *f == self.focus) else {
            self.focus = order[0].clone();
            return;
        };
        let next = (index as i32 + delta).rem_euclid(order.len() as i32) as usize;
        self.focus = order[next].clone();
    }

    /// Keyboard alone: Enter activates the focused control, Esc closes the dialog.
    pub fn key_enter(&mut self, callbacks: &mut dyn Callbacks) {
        match self.focus {
            Focus::ModeDate => self.set_mode(Mode::Date),
            Focus::ModeDuration => self.set_mode(Mode::Duration),
            Focus::EditOptions => self.edit_options(callbacks),
            Focus::Cancel => self.cancel(callbacks),
            Focus::Submit => self.submit_now(callbacks),
            Focus::Date => self.toggle_calendar(!self.calendar_open),
            _ => {}
        }
    }

    pub fn key_escape(&mut self, callbacks: &mut dyn Callbacks) {
        if self.calendar_open {
            self.calendar_open = false;
        } else {
            self.cancel(callbacks);
        }
    }

    pub fn error_text(&self) -> Option<&str> {
        self.submit_error.as_deref().or(self.error.as_deref())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CalendarDay {
    Blank,
    Day {
        day: u32,
        disabled: bool,
        selected: bool,
        date: String,
    },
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

#[expect(
    clippy::expect_used,
    reason = "the recorded file is part of the program"
)]
pub fn load_fixture() -> Fixture {
    serde_json::from_str(include_str!("fixture.json")).expect("valid snooze fixture")
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "U9";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
mod tests;
