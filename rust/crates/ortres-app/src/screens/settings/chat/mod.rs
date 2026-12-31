//! Settings → Chat and Settings → Threads (`#4174`, S10). Mirrors
//! `apps/web/src/components/settings/SettingsPanels.tsx` (`ChatSettingsPanel`,
//! `ThreadsSettingsPanel`), `SnoozePresetsSettings.tsx`, its `.logic.ts`, and the snooze
//! helpers it calls from `packages/client-runtime/src/state/threadSettled.ts`.
//!
//! Transport is behind `SettingsMutations`; rendering is a pure projection of `ScreenState`.
//! `Now` is supplied by the host instead of a per-minute timer so the screen never repaints
//! while idle. The sleep/wake rules are local pure functions; `resolveSnoozePreset`,
//! `resolveSnoozePresets` and `snoozePresetId` do not exist yet in `ortres-client`/`ortres-types`,
//! so the PR names them as missing server-side/helper methods.

pub mod strings;

#[cfg(test)]
mod tests;

use std::ops::Range;
use strings as s;

// Temporary private stand-ins until F2 (`crate::theme`) and F3 (`crate::ui`) merge. Replace
// these modules with those crate-level items; no other change is needed.
pub(crate) mod theme {
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Theme {
        pub foreground: u32,
        pub muted_foreground: u32,
        pub background: u32,
        pub destructive: u32,
        pub border: u32,
        pub row_height: f32,
    }
    impl Theme {
        pub fn dark() -> Self {
            Self {
                foreground: 0xf2f2f2,
                muted_foreground: 0x9ca3af,
                background: 0x111111,
                destructive: 0xef4444,
                border: 0x333333,
                row_height: 48.0,
            }
        }
        pub fn light() -> Self {
            Self {
                foreground: 0x18181b,
                muted_foreground: 0x71717a,
                background: 0xffffff,
                destructive: 0xdc2626,
                border: 0xe4e4e7,
                row_height: 48.0,
            }
        }
    }
}
pub(crate) mod ui {
    //! Temporary private controls until `crate::ui` (F3) merges.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Control {
        Toggle {
            aria_label: String,
            checked: bool,
            disabled: bool,
        },
        Select {
            aria_label: String,
            value: String,
            options: Vec<String>,
            disabled: bool,
        },
        Input {
            aria_label: String,
            value: String,
            placeholder: Option<String>,
            disabled: bool,
        },
        Number {
            aria_label: String,
            value: Option<i64>,
            min: i64,
            max: i64,
            disabled: bool,
        },
        Presets,
        ModelPicker {
            value: Option<String>,
            state: String,
        },
    }
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Button {
        pub label: String,
        pub aria_label: Option<String>,
        pub disabled: bool,
    }
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Toast {
        pub title: String,
        pub error: bool,
    }
    #[derive(Clone, Debug, PartialEq)]
    pub struct Layout {
        pub width: f32,
        pub content_width: f32,
        pub row_height: f32,
    }
    pub fn layout_at(width: f32, row_height: f32) -> Layout {
        Layout {
            width,
            content_width: width.min(760.0),
            row_height,
        }
    }
    pub fn visible_range(
        scroll_rows: usize,
        len: usize,
        viewport_height: f32,
        row_height: f32,
    ) -> std::ops::Range<usize> {
        if len == 0 || row_height <= 0.0 || viewport_height <= 0.0 {
            return 0..0;
        }
        let first = scroll_rows.min(len);
        let visible = (viewport_height / row_height).ceil() as usize + 1;
        first..(first + visible).min(len)
    }
}
use theme::Theme;
use ui::{Button, Control, Layout, Toast};

pub const MAX_SNOOZE_PRESETS: usize = 8;
pub const MAX_SNOOZE_PRESET_MINUTES: u32 = 30 * 24 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Chat,
    Threads,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendShortcut {
    Enter,
    ModEnterMultiline,
    ModEnter,
}
impl SendShortcut {
    pub fn value(self) -> &'static str {
        match self {
            Self::Enter => "enter",
            Self::ModEnterMultiline => "mod-enter-multiline",
            Self::ModEnter => "mod-enter",
        }
    }
    pub fn label(self, modifier: &str) -> String {
        match self {
            Self::Enter => "Enter".to_owned(),
            Self::ModEnterMultiline => s::modifier_enter_multiline(modifier),
            Self::ModEnter => s::modifier_enter_always(modifier),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowUp {
    Queue,
    Steer,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideThreadTarget {
    Panel,
    Main,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolCalls {
    ShowAll,
    HideSuccessful,
    HideAll,
    Zen,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Announcements {
    Status,
    Messages,
    Everything,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffColors {
    RedGreen,
    BlueOrange,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    Local,
    Any,
    None,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamingMode {
    Turn,
    Paragraph,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub composer_rich_text_enabled: bool,
    pub send_shortcut: SendShortcut,
    pub show_skills_in_slash_menu: bool,
    pub follow_up_behavior: FollowUp,
    pub side_thread_open_target: SideThreadTarget,
    pub tool_call_visibility: ToolCalls,
    pub screen_reader_announcements: Announcements,
    pub screen_reader_window_title: bool,
    pub diff_color_scheme: DiffColors,
    pub add_project_base_directory: String,
    pub ghq_clone_layout: bool,
    pub sidebar_auto_settle_on_merge: bool,
    pub sidebar_auto_settle_after_days: Option<u32>,
    pub sidebar_auto_settle_keep_pull_requests: bool,
    pub auto_resume_limited_threads: bool,
    pub snooze_limited_threads: bool,
    pub snooze_presets: Vec<SnoozePresetSetting>,
    pub text_generation_model: Option<String>,
    pub text_generation_fallback: Fallback,
    pub response_streaming_mode: Option<StreamingMode>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            composer_rich_text_enabled: true,
            send_shortcut: SendShortcut::Enter,
            show_skills_in_slash_menu: true,
            follow_up_behavior: FollowUp::Queue,
            side_thread_open_target: SideThreadTarget::Panel,
            tool_call_visibility: ToolCalls::ShowAll,
            screen_reader_announcements: Announcements::Status,
            screen_reader_window_title: true,
            diff_color_scheme: DiffColors::RedGreen,
            add_project_base_directory: String::new(),
            ghq_clone_layout: false,
            sidebar_auto_settle_on_merge: true,
            sidebar_auto_settle_after_days: Some(7),
            sidebar_auto_settle_keep_pull_requests: true,
            auto_resume_limited_threads: false,
            snooze_limited_threads: true,
            snooze_presets: default_snooze_presets(),
            text_generation_model: None,
            text_generation_fallback: Fallback::Local,
            response_streaming_mode: Some(StreamingMode::Turn),
        }
    }
}

// ---- Snooze rules (copied from SnoozePresetsSettings.logic.ts and threadSettled.ts) ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SnoozePresetDay {
    Today,
    Tomorrow,
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}
impl SnoozePresetDay {
    pub const ALL: [Self; 9] = [
        Self::Today,
        Self::Tomorrow,
        Self::Monday,
        Self::Tuesday,
        Self::Wednesday,
        Self::Thursday,
        Self::Friday,
        Self::Saturday,
        Self::Sunday,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Today => "today",
            Self::Tomorrow => "tomorrow",
            Self::Monday => "monday",
            Self::Tuesday => "tuesday",
            Self::Wednesday => "wednesday",
            Self::Thursday => "thursday",
            Self::Friday => "friday",
            Self::Saturday => "saturday",
            Self::Sunday => "sunday",
        }
    }
    pub fn weekday_index(self) -> Option<u8> {
        match self {
            Self::Sunday => Some(0),
            Self::Monday => Some(1),
            Self::Tuesday => Some(2),
            Self::Wednesday => Some(3),
            Self::Thursday => Some(4),
            Self::Friday => Some(5),
            Self::Saturday => Some(6),
            _ => None,
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Self::Today => s::TODAY,
            Self::Tomorrow => s::TOMORROW,
            Self::Monday => s::MONDAY,
            Self::Tuesday => s::TUESDAY,
            Self::Wednesday => s::WEDNESDAY,
            Self::Thursday => s::THURSDAY,
            Self::Friday => s::FRIDAY,
            Self::Saturday => s::SATURDAY,
            Self::Sunday => s::SUNDAY,
        }
    }
    pub fn next_title(self) -> &'static str {
        match self {
            Self::Monday => s::NEXT_MONDAY,
            Self::Tuesday => s::NEXT_TUESDAY,
            Self::Wednesday => s::NEXT_WEDNESDAY,
            Self::Thursday => s::NEXT_THURSDAY,
            Self::Friday => s::NEXT_FRIDAY,
            Self::Saturday => s::NEXT_SATURDAY,
            Self::Sunday => s::NEXT_SUNDAY,
            _ => "",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SnoozePresetSetting {
    After {
        minutes: u32,
    },
    At {
        day: SnoozePresetDay,
        time_minutes: u16,
    },
}
pub fn default_snooze_presets() -> Vec<SnoozePresetSetting> {
    vec![
        SnoozePresetSetting::After { minutes: 60 },
        SnoozePresetSetting::After { minutes: 180 },
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Today,
            time_minutes: 18 * 60,
        },
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Tomorrow,
            time_minutes: 9 * 60,
        },
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Monday,
            time_minutes: 9 * 60,
        },
    ]
}
pub fn add_candidates() -> Vec<SnoozePresetSetting> {
    let mut candidates = default_snooze_presets();
    candidates.push(SnoozePresetSetting::After { minutes: 30 });
    candidates.push(SnoozePresetSetting::At {
        day: SnoozePresetDay::Saturday,
        time_minutes: 9 * 60,
    });
    candidates.push(SnoozePresetSetting::After { minutes: 24 * 60 });
    candidates
}
pub fn snooze_preset_id(setting: SnoozePresetSetting) -> String {
    match setting {
        SnoozePresetSetting::After { minutes } => format!("after:{minutes}"),
        SnoozePresetSetting::At { day, time_minutes } => format!(
            "at:{}:{:02}:{:02}",
            day.as_str(),
            time_minutes / 60,
            time_minutes % 60
        ),
    }
}
pub fn parse_snooze_time(text: &str) -> Option<u16> {
    let bytes = text.as_bytes();
    if bytes.len() != 5
        || bytes[2] != b':'
        || !bytes[..2].iter().all(u8::is_ascii_digit)
        || !bytes[3..].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let hour: u16 = text[..2].parse().ok()?;
    let minute: u16 = text[3..].parse().ok()?;
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}
pub fn format_snooze_time(time_minutes: u16) -> String {
    format!("{:02}:{:02}", time_minutes / 60, time_minutes % 60)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub weekday: u8,
    pub minute_of_day: u16,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedSnooze {
    pub id: String,
    pub label: String,
    pub when_label: String,
    pub snoozed_until_key: String,
    pub wake_minute: i64,
}

fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}
fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        _ => 28,
    }
}
fn add_days(mut year: i32, mut month: u8, mut day: u8, offset: u8) -> (i32, u8, u8) {
    for _ in 0..offset {
        day += 1;
        if day > days_in_month(year, month) {
            day = 1;
            month += 1;
            if month > 12 {
                month = 1;
                year += 1;
            }
        }
    }
    (year, month, day)
}
fn snooze_days_ahead(setting: SnoozePresetSetting, now: Now) -> u8 {
    match setting {
        SnoozePresetSetting::After { .. } => 0,
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Today,
            ..
        } => 0,
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Tomorrow,
            ..
        } => 1,
        SnoozePresetSetting::At { day, .. } => {
            let target = day.weekday_index().unwrap_or(now.weekday) as i16;
            let ahead = (target - now.weekday as i16 + 7) % 7;
            if ahead == 0 { 7 } else { ahead as u8 }
        }
    }
}
pub fn resolve_snooze_preset(setting: SnoozePresetSetting, now: Now) -> Option<ResolvedSnooze> {
    let (days_ahead, label, wake_minute, date) = match setting {
        SnoozePresetSetting::After { minutes } => {
            let wake = now.minute_of_day as i64 + minutes as i64;
            let day_offset = wake / 1440;
            let (y, mo, d) = add_days(now.year, now.month, now.day, day_offset as u8);
            let label = if minutes % 1440 == 0 {
                s::in_days((minutes / 1440) as u64)
            } else if minutes % 60 == 0 {
                s::in_hours((minutes / 60) as u64)
            } else {
                s::in_minutes(minutes as u64)
            };
            let wake_minute = epoch_ish(now.year, now.month, now.day, 0) + wake;
            (0, label, wake_minute, (y, mo, d))
        }
        SnoozePresetSetting::At { day, time_minutes } => {
            let days_ahead = snooze_days_ahead(setting, now);
            if days_ahead == 0 && time_minutes <= now.minute_of_day {
                return None;
            }
            let (y, mo, d) = add_days(now.year, now.month, now.day, days_ahead);
            let hour = time_minutes / 60;
            let label = if days_ahead == 0 {
                if hour < 12 {
                    s::THIS_MORNING.to_owned()
                } else if hour < 17 {
                    s::THIS_AFTERNOON.to_owned()
                } else {
                    s::THIS_EVENING.to_owned()
                }
            } else if days_ahead == 1 {
                s::TOMORROW.to_owned()
            } else if day == SnoozePresetDay::Monday {
                s::NEXT_WEEK.to_owned()
            } else if day == SnoozePresetDay::Today || day == SnoozePresetDay::Tomorrow {
                String::new()
            } else if days_ahead == 7 {
                day.next_title().to_owned()
            } else {
                day.title().to_owned()
            };
            let wake_minute = epoch_ish(now.year, now.month, now.day, 0)
                + days_ahead as i64 * 1440
                + time_minutes as i64;
            (days_ahead, label, wake_minute, (y, mo, d))
        }
    };
    let label_names_day = matches!(setting, SnoozePresetSetting::At { .. })
        && !(days_ahead > 1
            && matches!(
                setting,
                SnoozePresetSetting::At {
                    day: SnoozePresetDay::Monday,
                    ..
                }
            ));
    let time = match setting {
        SnoozePresetSetting::After { minutes } => {
            format_snooze_time(((now.minute_of_day as u32 + minutes) % 1440) as u16)
        }
        SnoozePresetSetting::At { time_minutes, .. } => format_snooze_time(time_minutes),
    };
    let same_day = date == (now.year, now.month, now.day);
    let weekday_short = short_weekday(date);
    let when_label = if label_names_day || same_day {
        time.clone()
    } else {
        format!("{weekday_short} {time}")
    };
    Some(ResolvedSnooze {
        id: snooze_preset_id(setting),
        label,
        when_label,
        snoozed_until_key: format!("{:04}-{:02}-{:02}T{}:00", date.0, date.1, date.2, time),
        wake_minute,
    })
}
fn epoch_ish(year: i32, month: u8, day: u8, _: i64) -> i64 {
    // Only relative ordering within one editor day and "+N days" arithmetic matter here.
    let mut days: i64 = 0;
    for y in 1970..year {
        days += if is_leap(y) { 366 } else { 365 };
    }
    for m in 1..month {
        days += days_in_month(year, m) as i64;
    }
    days += (day - 1) as i64;
    days * 1440
}
fn short_weekday(date: (i32, u8, u8)) -> &'static str {
    // 2024-01-01 was a Monday; derive the weekday from the day count.
    let days = epoch_ish(date.0, date.1, date.2, 0) / 1440;
    match (days + 4).rem_euclid(7) {
        0 => "Sun",
        1 => "Mon",
        2 => "Tue",
        3 => "Wed",
        4 => "Thu",
        5 => "Fri",
        _ => "Sat",
    }
}

/// `resolveSnoozePresets`: soonest first, deduped by wake minute, stable for ties.
pub fn resolve_snooze_presets(now: Now, presets: &[SnoozePresetSetting]) -> Vec<ResolvedSnooze> {
    let mut resolved: Vec<ResolvedSnooze> = presets
        .iter()
        .filter_map(|p| resolve_snooze_preset(*p, now))
        .collect();
    resolved.sort_by_key(|r| r.wake_minute / 60);
    let mut seen = std::collections::HashSet::new();
    resolved.retain(|r| seen.insert(r.wake_minute / 60));
    resolved
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Preview {
    Menu { label: String, when_label: String },
    Muted(&'static str),
}
pub fn previews(now: Now) -> Vec<(SnoozePresetSetting, Preview)> {
    previews_for(now, &default_snooze_presets())
}
pub fn previews_for(
    now: Now,
    presets: &[SnoozePresetSetting],
) -> Vec<(SnoozePresetSetting, Preview)> {
    let mut seen_ids = std::collections::HashSet::new();
    let mut seen_wakes = std::collections::HashSet::new();
    presets
        .iter()
        .map(|preset| {
            let preview = match resolve_snooze_preset(*preset, now) {
                None => Preview::Muted(s::PASSED_TODAY),
                Some(r) if seen_ids.contains(&r.id) => Preview::Muted(s::DUPLICATE_OPTION),
                Some(r) if seen_wakes.contains(&r.snoozed_until_key) => {
                    Preview::Muted(s::SAME_TIME)
                }
                Some(r) => {
                    seen_ids.insert(r.id.clone());
                    seen_wakes.insert(r.snoozed_until_key.clone());
                    Preview::Menu {
                        label: r.label,
                        when_label: r.when_label,
                    }
                }
            };
            (*preset, preview)
        })
        .collect()
}
pub fn menu_order(now: Now, presets: &[SnoozePresetSetting]) -> (Vec<String>, String) {
    let resolved = resolve_snooze_presets(now, presets);
    let mut repeated = std::collections::HashSet::new();
    for (i, item) in resolved.iter().enumerate() {
        if resolved[..i].iter().any(|other| other.label == item.label) {
            repeated.insert(item.label.clone());
        }
    }
    let order: Vec<String> = resolved
        .iter()
        .map(|item| {
            if repeated.contains(&item.label) {
                format!("{} {}", item.label, item.when_label)
            } else {
                item.label.clone()
            }
        })
        .collect();
    let text = if order.is_empty() {
        s::MENUS_ONLY_CUSTOM.to_owned()
    } else {
        s::menu_now(&order.join(" · "))
    };
    (order, text)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DurationUnit {
    Minutes,
    Hours,
    Days,
}
impl DurationUnit {
    pub const ALL: [Self; 3] = [Self::Minutes, Self::Hours, Self::Days];
    pub fn factor(self) -> u32 {
        match self {
            Self::Minutes => 1,
            Self::Hours => 60,
            Self::Days => 1440,
        }
    }
    pub fn label(self, amount: u32) -> String {
        format!(
            "{amount} {}",
            if amount == 1 {
                s::min_units(self)
            } else {
                s::max_units(self)
            }
        )
    }
}
pub fn split_minutes(minutes: u32) -> (u32, DurationUnit) {
    if minutes % 1440 == 0 {
        (minutes / 1440, DurationUnit::Days)
    } else if minutes % 60 == 0 {
        (minutes / 60, DurationUnit::Hours)
    } else {
        (minutes, DurationUnit::Minutes)
    }
}
pub fn unit_for(minutes: u32, chosen: DurationUnit) -> DurationUnit {
    if minutes.is_multiple_of(chosen.factor()) {
        chosen
    } else {
        split_minutes(minutes).1
    }
}
pub fn clamp_amount(value: i64, unit: DurationUnit) -> u32 {
    let max = (MAX_SNOOZE_PRESET_MINUTES / unit.factor()) as i64;
    value.clamp(1, max) as u32
}
pub fn minutes_from_amount(amount: u32, unit: DurationUnit) -> u32 {
    (amount * unit.factor()).min(MAX_SNOOZE_PRESET_MINUTES)
}
pub fn next_candidate(presets: &[SnoozePresetSetting]) -> SnoozePresetSetting {
    let used: std::collections::HashSet<String> =
        presets.iter().map(|p| snooze_preset_id(*p)).collect();
    add_candidates()
        .into_iter()
        .find(|candidate| !used.contains(&snooze_preset_id(*candidate)))
        .unwrap_or(SnoozePresetSetting::After { minutes: 60 })
}
pub fn same_snooze_presets(left: &[SnoozePresetSetting], right: &[SnoozePresetSetting]) -> bool {
    let mut a: Vec<String> = left.iter().map(|p| snooze_preset_id(*p)).collect();
    let mut b: Vec<String> = right.iter().map(|p| snooze_preset_id(*p)).collect();
    a.sort();
    b.sort();
    a == b
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KindMemory {
    pub minutes: u32,
    pub time_minutes: u16,
}
impl Default for KindMemory {
    fn default() -> Self {
        Self {
            minutes: 60,
            time_minutes: 9 * 60,
        }
    }
}
pub fn with_when(
    preset: SnoozePresetSetting,
    when: Option<SnoozePresetDay>,
    memory: KindMemory,
) -> SnoozePresetSetting {
    match (preset, when) {
        (SnoozePresetSetting::After { .. }, None) => preset,
        (SnoozePresetSetting::At { time_minutes, .. }, None)
            if time_minutes == memory.time_minutes =>
        {
            SnoozePresetSetting::After {
                minutes: memory.minutes,
            }
        }
        (_, None) => SnoozePresetSetting::After {
            minutes: memory.minutes,
        },
        (SnoozePresetSetting::At { time_minutes, .. }, Some(day)) => {
            SnoozePresetSetting::At { day, time_minutes }
        }
        (SnoozePresetSetting::After { .. }, Some(day)) => SnoozePresetSetting::At {
            day,
            time_minutes: memory.time_minutes,
        },
    }
}

// ---- Draft reconciliation and sorting (SnoozePresetsSettings.logic.ts) ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reconcile<T> {
    Adopt,
    Pending(T),
}
pub fn reconcile_snooze_draft<T: PartialEq + Clone>(pending: &[T], saved: &T) -> Reconcile<Vec<T>> {
    match pending.iter().position(|snapshot| snapshot == saved) {
        None => Reconcile::Adopt,
        Some(index) => Reconcile::Pending(pending[index + 1..].to_vec()),
    }
}
pub fn sort_snooze_rows<K: Clone>(
    presets: &[SnoozePresetSetting],
    keys: &[K],
    now: Now,
) -> (Vec<SnoozePresetSetting>, Vec<K>) {
    let mut order: Vec<(usize, Option<i64>)> = presets
        .iter()
        .enumerate()
        .map(|(index, preset)| {
            (
                index,
                resolve_snooze_preset(*preset, now).map(|r| r.wake_minute),
            )
        })
        .collect();
    order.sort_by(|a, b| match (a.1, b.1) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        (Some(x), Some(y)) => x.cmp(&y),
    });
    (
        order.iter().map(|(index, _)| presets[*index]).collect(),
        order
            .iter()
            .map(|(index, _)| keys.get(*index).cloned().unwrap_or_else(|| keys[0].clone()))
            .collect(),
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct SnoozeEditor {
    pub presets: Vec<SnoozePresetSetting>,
    pub keys: Vec<usize>,
    pub next_key: usize,
    pub saved: Vec<SnoozePresetSetting>,
    pub saved_source: Option<Vec<SnoozePresetSetting>>,
    pub written: Vec<Vec<SnoozePresetSetting>>,
    pub mixed: bool,
    pub busy: bool,
    pub memory: KindMemory,
}
impl SnoozeEditor {
    pub fn new(saved: Vec<SnoozePresetSetting>, now: Now, mixed: bool) -> Self {
        let keys: Vec<usize> = (0..saved.len()).collect();
        let (presets, keys) = sort_snooze_rows(&saved, &keys, now);
        Self {
            next_key: saved.len(),
            presets,
            keys,
            saved: saved.clone(),
            saved_source: Some(saved),
            written: Vec::new(),
            mixed,
            busy: false,
            memory: KindMemory::default(),
        }
    }
    fn fresh_keys(&mut self, count: usize) -> Vec<usize> {
        let start = self.next_key;
        self.next_key += count;
        (start..start + count).collect()
    }
    pub fn reconcile(&mut self, now: Now) {
        if self.saved_source.as_ref() == Some(&self.saved) {
            return;
        }
        self.saved_source = Some(self.saved.clone());
        match reconcile_snooze_draft(&self.written, &self.saved) {
            Reconcile::Adopt => {
                self.written.clear();
                let keys = self.fresh_keys(self.saved.len());
                let (presets, keys) = sort_snooze_rows(&self.saved, &keys, now);
                self.presets = presets;
                self.keys = keys;
            }
            Reconcile::Pending(pending) => self.written = pending,
        }
    }
    /// Returns true when the change must be written. A mixed scope always writes.
    pub fn save(&mut self, presets: Vec<SnoozePresetSetting>, keys: Vec<usize>) -> bool {
        if !self.mixed && presets == self.presets {
            return false;
        }
        self.presets = presets.clone();
        self.keys = keys;
        self.written.push(presets);
        true
    }
    pub fn replace_at(&mut self, index: usize, next: SnoozePresetSetting) -> bool {
        if index >= self.presets.len() {
            return false;
        }
        let mut presets = self.presets.clone();
        presets[index] = next;
        let keys = self.keys.clone();
        self.save(presets, keys)
    }
    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.presets.len() {
            return false;
        }
        let mut presets = self.presets.clone();
        presets.remove(index);
        let mut keys = self.keys.clone();
        keys.remove(index);
        self.save(presets, keys)
    }
    pub fn add(&mut self) -> bool {
        if self.presets.len() >= MAX_SNOOZE_PRESETS {
            return false;
        }
        let candidate = next_candidate(&self.presets);
        let mut presets = self.presets.clone();
        presets.push(candidate);
        let mut keys = self.keys.clone();
        keys.extend(self.fresh_keys(1));
        self.save(presets, keys)
    }
    pub fn reset(&mut self, now: Now) -> bool {
        let keys = self.fresh_keys(MAX_SNOOZE_PRESETS.min(default_snooze_presets().len()));
        let defaults = default_snooze_presets();
        let (presets, keys) = sort_snooze_rows(&defaults, &keys, now);
        self.save(presets, keys)
    }
    pub fn settle(&mut self, now: Now) {
        let (presets, keys) = sort_snooze_rows(&self.presets, &self.keys, now);
        self.presets = presets;
        self.keys = keys;
    }
    pub fn reset_visible(&self) -> bool {
        self.mixed || !same_snooze_presets(&self.presets, &default_snooze_presets())
    }
    pub fn on_failed(&mut self) {
        self.written.clear();
        self.saved_source = None;
    }
}

// ---- Screen state, rows and mutations ----

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadState {
    Loading,
    Ready(Settings),
    Failed(String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Connection {
    Connected { can_manage: bool },
    Denied,
    Disconnected(String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelState {
    Ready(String),
    ConnectEnvironment,
    NoProviders,
    Mixed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScreenState {
    pub page: Page,
    pub environment_id: Option<String>,
    pub connection: Connection,
    pub load: LoadState,
    pub mixed_response_streaming: bool,
    pub mixed_add_project_directory: bool,
    pub mixed_text_generation_model: bool,
    pub snooze: SnoozeEditor,
    pub model_state: ModelState,
    pub focus: usize,
    pub toast: Option<Toast>,
    pub modifier: String,
}
impl ScreenState {
    pub fn loading(page: Page, now: Now) -> Self {
        Self {
            page,
            environment_id: None,
            connection: Connection::Connected { can_manage: true },
            load: LoadState::Loading,
            mixed_response_streaming: false,
            mixed_add_project_directory: false,
            mixed_text_generation_model: false,
            snooze: SnoozeEditor::new(default_snooze_presets(), now, false),
            model_state: ModelState::ConnectEnvironment,
            focus: 0,
            toast: None,
            modifier: "Ctrl".into(),
        }
    }
    pub fn ready(
        page: Page,
        environment_id: &str,
        connection: Connection,
        settings: Settings,
        now: Now,
    ) -> Self {
        let snooze = SnoozeEditor::new(settings.snooze_presets.clone(), now, false);
        let model_state = match (&settings.text_generation_model, connection.clone()) {
            (_, Connection::Disconnected(_)) | (_, Connection::Denied) => {
                ModelState::ConnectEnvironment
            }
            (Some(model), _) => ModelState::Ready(model.clone()),
            (None, _) => ModelState::ConnectEnvironment,
        };
        Self {
            page,
            environment_id: Some(environment_id.into()),
            connection,
            load: LoadState::Ready(settings),
            mixed_response_streaming: false,
            mixed_add_project_directory: false,
            mixed_text_generation_model: false,
            snooze,
            model_state,
            focus: 0,
            toast: None,
            modifier: "Ctrl".into(),
        }
    }
    pub fn settings(&self) -> Option<&Settings> {
        if let LoadState::Ready(settings) = &self.load {
            Some(settings)
        } else {
            None
        }
    }
    pub fn ready_settings(&self) -> bool {
        self.settings().is_some()
    }
    pub fn can_manage(&self) -> bool {
        self.environment_id.is_some()
            && matches!(self.connection, Connection::Connected { can_manage: true })
    }
    pub fn loading_visible(&self) -> bool {
        matches!(self.load, LoadState::Loading)
    }
    pub fn failed_message(&self) -> Option<&str> {
        if let LoadState::Failed(message) = &self.load {
            Some(message)
        } else {
            None
        }
    }
    pub fn disconnected_message(&self) -> Option<&str> {
        if let Connection::Disconnected(message) = &self.connection {
            Some(message)
        } else {
            None
        }
    }
    pub fn denied_visible(&self) -> bool {
        matches!(self.connection, Connection::Denied)
    }
    pub fn empty_visible(&self) -> bool {
        self.environment_id.is_none() && !self.loading_visible()
    }
    pub fn no_permission_visible(&self) -> bool {
        self.environment_id.is_some()
            && matches!(
                self.connection,
                Connection::Denied | Connection::Connected { can_manage: false }
            )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptionItem {
    pub value: String,
    pub label: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowModel {
    pub id: String,
    pub title: String,
    pub description: String,
    pub control: Control,
    pub reset: Option<Button>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionModel {
    pub id: &'static str,
    pub title: &'static str,
    pub rows: Vec<RowModel>,
}

fn select(
    id: &str,
    title: &str,
    description: &str,
    aria: &str,
    value: &str,
    options: Vec<OptionItem>,
    reset: Option<&str>,
    enabled: bool,
) -> RowModel {
    RowModel {
        id: id.into(),
        title: title.into(),
        description: description.into(),
        control: Control::Select {
            aria_label: aria.into(),
            value: value.into(),
            options: options
                .into_iter()
                .map(|o| format!("{}={}", o.value, o.label))
                .collect(),
            disabled: !enabled,
        },
        reset: reset.map(|r| Button {
            label: "Reset".into(),
            aria_label: Some(r.into()),
            disabled: !enabled,
        }),
    }
}
fn toggle(
    id: &str,
    description: &str,
    aria: &str,
    checked: bool,
    reset: Option<&str>,
    enabled: bool,
) -> RowModel {
    RowModel {
        id: id.into(),
        title: aria.into(),
        description: description.into(),
        control: Control::Toggle {
            aria_label: aria.into(),
            checked,
            disabled: !enabled,
        },
        reset: reset.map(|r| Button {
            label: "Reset".into(),
            aria_label: Some(r.into()),
            disabled: !enabled,
        }),
    }
}
fn opts(values: &[(&str, &str)]) -> Vec<OptionItem> {
    values
        .iter()
        .map(|(v, l)| OptionItem {
            value: (*v).into(),
            label: (*l).into(),
        })
        .collect()
}

/// Section and row order follows the two web panels. `ProjectDefaultsSettings` (embedded in
/// Threads) and `ThreadTitleInstructionsSettings` are separate web components not listed for
/// this issue; the PR names them as left out rather than inventing their copy.
pub fn sections(state: &ScreenState) -> Vec<SectionModel> {
    let Some(settings) = state.settings() else {
        return Vec::new();
    };
    let enabled = state.can_manage();
    match state.page {
        Page::Chat => vec![
            SectionModel {
                id: "composer",
                title: s::SECTION_COMPOSER,
                rows: vec![
                    toggle(
                        "composer-rich-text",
                        s::RICH_TEXT_DESC,
                        s::RICH_TEXT,
                        settings.composer_rich_text_enabled,
                        Some(s::RESET_RICH_TEXT),
                        enabled,
                    ),
                    select(
                        "send-shortcut",
                        s::SEND_SHORTCUT,
                        s::SEND_SHORTCUT_DESC,
                        s::SEND_SHORTCUT,
                        settings.send_shortcut.value(),
                        vec![
                            OptionItem {
                                value: "enter".into(),
                                label: "Enter".into(),
                            },
                            OptionItem {
                                value: "mod-enter-multiline".into(),
                                label: s::modifier_enter_multiline(&state.modifier),
                            },
                            OptionItem {
                                value: "mod-enter".into(),
                                label: s::modifier_enter_always(&state.modifier),
                            },
                        ],
                        Some(s::RESET_SEND_SHORTCUT),
                        enabled,
                    ),
                    toggle(
                        "skills-in-slash-menu",
                        s::SKILLS_SLASH_DESC,
                        s::SKILLS_SLASH,
                        settings.show_skills_in_slash_menu,
                        Some(s::RESET_SKILLS_SLASH),
                        enabled,
                    ),
                ],
            },
            SectionModel {
                id: "follow-ups",
                title: s::SECTION_FOLLOW_UPS,
                rows: vec![select(
                    "follow-up-behavior",
                    s::FOLLOW_UP,
                    &s::follow_up_desc(&state.modifier, settings.send_shortcut),
                    s::FOLLOW_UP,
                    match settings.follow_up_behavior {
                        FollowUp::Queue => "queue",
                        FollowUp::Steer => "steer",
                    },
                    opts(&[("queue", s::QUEUE), ("steer", s::STEER)]),
                    Some(s::RESET_FOLLOW_UP),
                    enabled,
                )],
            },
            SectionModel {
                id: "side-threads",
                title: s::SECTION_SIDE_THREADS,
                rows: vec![select(
                    "side-thread-open-target",
                    s::SIDE_THREADS_OPEN,
                    &s::side_threads_desc(&state.modifier, settings.side_thread_open_target),
                    s::SIDE_THREADS_OPEN,
                    match settings.side_thread_open_target {
                        SideThreadTarget::Panel => "panel",
                        SideThreadTarget::Main => "main",
                    },
                    opts(&[("panel", s::SIDE_PANEL), ("main", s::MAIN_VIEW)]),
                    Some(s::RESET_SIDE_THREADS),
                    enabled,
                )],
            },
            SectionModel {
                id: "activity",
                title: s::SECTION_ACTIVITY,
                rows: vec![select(
                    "tool-call-visibility",
                    s::TOOL_CALLS,
                    s::TOOL_CALLS_DESC,
                    s::TOOL_CALLS,
                    match settings.tool_call_visibility {
                        ToolCalls::ShowAll => "showAll",
                        ToolCalls::HideSuccessful => "hideSuccessful",
                        ToolCalls::HideAll => "hideAll",
                        ToolCalls::Zen => "zen",
                    },
                    opts(&[
                        ("showAll", s::SHOW_ALL),
                        ("hideSuccessful", s::HIDE_SUCCESSFUL),
                        ("hideAll", s::HIDE_ALL),
                        ("zen", s::ZEN),
                    ]),
                    Some(s::RESET_TOOL_CALLS),
                    enabled,
                )],
            },
            SectionModel {
                id: "screen-reader",
                title: s::SECTION_SCREEN_READER,
                rows: vec![
                    select(
                        "screen-reader-announcements",
                        s::SR_ANNOUNCEMENTS,
                        s::SR_ANNOUNCEMENTS_DESC,
                        s::SR_ANNOUNCEMENTS,
                        match settings.screen_reader_announcements {
                            Announcements::Status => "status",
                            Announcements::Messages => "messages",
                            Announcements::Everything => "everything",
                        },
                        opts(&[
                            ("status", s::STATUS_ONLY),
                            ("messages", s::STATUS_AND_MESSAGES),
                            ("everything", s::EVERYTHING),
                        ]),
                        Some(s::RESET_SR_ANNOUNCEMENTS),
                        enabled,
                    ),
                    toggle(
                        "screen-reader-window-title",
                        s::SR_TITLE_DESC,
                        s::SR_TITLE,
                        settings.screen_reader_window_title,
                        Some(s::RESET_SR_TITLE),
                        enabled,
                    ),
                ],
            },
        ],
        Page::Threads => {
            let model_control = match &state.model_state {
                ModelState::Mixed => Control::ModelPicker {
                    value: None,
                    state: s::MIXED.into(),
                },
                ModelState::ConnectEnvironment => Control::ModelPicker {
                    value: None,
                    state: s::CONNECT_ENV_MODEL.into(),
                },
                ModelState::NoProviders => Control::ModelPicker {
                    value: None,
                    state: s::NO_TEXT_PROVIDERS.into(),
                },
                ModelState::Ready(model) => Control::ModelPicker {
                    value: Some(model.clone()),
                    state: String::new(),
                },
            };
            let model_desc = if settings.text_generation_model.is_some() {
                s::TEXT_MODEL_DESC
            } else {
                s::TEXT_MODEL_AUTO_DESC
            };
            let rows = vec![
                SectionModel {
                    id: "new-projects",
                    title: s::SECTION_NEW_PROJECTS,
                    rows: vec![
                        RowModel {
                            id: "add-project-starts-in".into(),
                            title: s::ADD_PROJECT_DIR.into(),
                            description: s::ADD_PROJECT_DIR_DESC.into(),
                            control: Control::Input {
                                aria_label: s::ADD_PROJECT_DIR.into(),
                                value: if state.mixed_add_project_directory {
                                    String::new()
                                } else {
                                    settings.add_project_base_directory.clone()
                                },
                                placeholder: Some(if state.mixed_add_project_directory {
                                    s::MIXED.into()
                                } else {
                                    "~/".into()
                                }),
                                disabled: !enabled,
                            },
                            reset: Some(Button {
                                label: "Reset".into(),
                                aria_label: Some(s::RESET_ADD_PROJECT_DIR.into()),
                                disabled: !enabled,
                            }),
                        },
                        toggle(
                            "ghq-clone-layout",
                            s::GHQ_DESC,
                            s::GHQ,
                            settings.ghq_clone_layout,
                            Some(s::RESET_GHQ),
                            enabled,
                        ),
                    ],
                },
                SectionModel {
                    id: "snooze",
                    title: s::SECTION_SNOOZE,
                    rows: vec![RowModel {
                        id: "snooze-options".into(),
                        title: s::SNOOZE_DESC.into(),
                        description: s::SNOOZE_DESC.into(),
                        control: Control::Presets,
                        reset: state.snooze.reset_visible().then(|| Button {
                            label: "Reset".into(),
                            aria_label: Some(s::RESET_SNOOZE.into()),
                            disabled: !enabled || state.snooze.busy,
                        }),
                    }],
                },
                SectionModel {
                    id: "usage-limits",
                    title: s::SECTION_USAGE_LIMITS,
                    rows: vec![
                        toggle(
                            "auto-resume-limited-threads",
                            s::USAGE_AUTO_RESUME_DESC,
                            s::RESUME_AFTER_LIMITS,
                            settings.auto_resume_limited_threads,
                            None,
                            enabled,
                        ),
                        toggle(
                            "snooze-limited-threads",
                            s::USAGE_SNOOZE_DESC,
                            s::SNOOZE_UNTIL_LIMITS,
                            settings.snooze_limited_threads,
                            None,
                            enabled,
                        ),
                    ],
                },
                SectionModel {
                    id: "auto-settle",
                    title: s::SECTION_AUTO_SETTLE,
                    rows: vec![
                        toggle(
                            "auto-settle-merged-threads",
                            s::AUTO_SETTLE_MERGE_DESC,
                            s::AUTO_SETTLE_MERGED,
                            settings.sidebar_auto_settle_on_merge,
                            Some(s::RESET_AUTO_SETTLE_MERGE),
                            enabled,
                        ),
                        toggle(
                            "auto-settle-inactive-threads",
                            s::AUTO_SETTLE_INACTIVE_DESC,
                            s::AUTO_SETTLE_INACTIVE,
                            settings.sidebar_auto_settle_after_days.is_some(),
                            Some(s::RESET_AUTO_SETTLE),
                            enabled,
                        ),
                        RowModel {
                            id: "days-before-auto-settle".into(),
                            title: s::AUTO_SETTLE_INACTIVE.into(),
                            description: s::AUTO_SETTLE_DAYS_DESC.into(),
                            control: Control::Number {
                                aria_label: s::AUTO_SETTLE_INACTIVE.into(),
                                value: settings.sidebar_auto_settle_after_days.map(i64::from),
                                min: 1,
                                max: 365,
                                disabled: !enabled,
                            },
                            reset: None,
                        },
                        toggle(
                            "auto-settle-keep-pull-requests",
                            s::KEEP_PR_DESC,
                            s::KEEP_PR,
                            settings.sidebar_auto_settle_keep_pull_requests,
                            None,
                            enabled,
                        ),
                    ],
                },
                SectionModel {
                    id: "text-generation",
                    title: s::SECTION_TEXT_GENERATION,
                    rows: vec![
                        RowModel {
                            id: "text-generation-model".into(),
                            title: s::SECTION_TEXT_GENERATION.into(),
                            description: model_desc.into(),
                            control: model_control,
                            reset: Some(Button {
                                label: "Reset".into(),
                                aria_label: Some(s::RESET_TEXT_MODEL.into()),
                                disabled: !enabled,
                            }),
                        },
                        select(
                            "text-generation-fallback",
                            s::FALLBACK,
                            s::FALLBACK_DESC,
                            s::FALLBACK,
                            match settings.text_generation_fallback {
                                Fallback::Local => "local",
                                Fallback::Any => "any",
                                Fallback::None => "none",
                            },
                            opts(&[
                                ("local", s::FALLBACK_LOCAL),
                                ("any", s::FALLBACK_ANY),
                                ("none", s::FALLBACK_NONE),
                            ]),
                            Some(s::RESET_FALLBACK),
                            enabled,
                        ),
                        select(
                            "response-streaming",
                            s::RESPONSE_STREAMING,
                            if state.mixed_response_streaming {
                                s::MIXED_STREAMING
                            } else if settings.response_streaming_mode
                                == Some(StreamingMode::Paragraph)
                            {
                                "Each paragraph or code block appears as soon as it is complete."
                            } else {
                                "Text appears once the agent finishes its turn."
                            },
                            s::RESPONSE_STREAMING,
                            if state.mixed_response_streaming {
                                ""
                            } else {
                                match settings.response_streaming_mode {
                                    Some(StreamingMode::Turn) => "turn",
                                    Some(StreamingMode::Paragraph) => "paragraph",
                                    None => "",
                                }
                            },
                            opts(&[("turn", s::STREAM_TURN), ("paragraph", s::STREAM_PARAGRAPH)]),
                            Some(s::RESET_STREAMING),
                            enabled,
                        ),
                    ],
                },
            ];
            rows
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mutation {
    SetComposerRichText(bool),
    SetSendShortcut(SendShortcut),
    SetShowSkillsInSlashMenu(bool),
    SetFollowUp(FollowUp),
    SetSideThreadTarget(SideThreadTarget),
    SetToolCalls(ToolCalls),
    SetAnnouncements(Announcements),
    SetScreenReaderWindowTitle(bool),
    SetAddProjectBaseDirectory(String),
    SetGhqCloneLayout(bool),
    SetAutoResumeLimitedThreads(bool),
    SetSnoozeLimitedThreads(bool),
    SetAutoSettleOnMerge(bool),
    SetAutoSettleAfterDays(Option<u32>),
    SetAutoSettleKeepPullRequests(bool),
    SetTextGenerationFallback(Fallback),
    SetResponseStreamingMode(StreamingMode),
    SetSnoozePresets(Vec<SnoozePresetSetting>),
    ResetToDefault(String),
}
pub trait SettingsMutations {
    fn update_settings(&mut self, mutation: &Mutation);
    fn set_snooze_presets(&mut self, presets: &[SnoozePresetSetting]);
}
/// The only call into transport for setting updates and snooze writes.
pub fn dispatch(mutation: &Mutation, callbacks: &mut dyn SettingsMutations) {
    match mutation {
        Mutation::SetSnoozePresets(presets) => callbacks.set_snooze_presets(presets),
        other => callbacks.update_settings(other),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    Focus(usize),
    Activate(usize),
    ResetControl(usize),
    Back,
    AddSnooze,
    RemoveSnooze(usize),
    SettleSnooze,
}
pub fn move_focus(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    (current as isize + delta).clamp(0, len as isize - 1) as usize
}
pub fn handle_key(state: &ScreenState, key: &str) -> Option<Intent> {
    let rows: usize = sections(state)
        .iter()
        .map(|section| section.rows.len())
        .sum();
    match key {
        "ArrowDown" => rows
            .checked_sub(1)
            .map(|_| Intent::Focus(move_focus(state.focus, rows, 1))),
        "ArrowUp" => rows
            .checked_sub(1)
            .map(|_| Intent::Focus(move_focus(state.focus, rows, -1))),
        "Enter" | " " => (state.focus < rows).then_some(Intent::Activate(state.focus)),
        "Escape" => Some(Intent::Back),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RenderedRow {
    pub row_index: usize,
    pub section_id: &'static str,
    pub title: String,
    pub description: String,
    pub control: Control,
    pub reset: Option<Button>,
    pub top: f32,
    pub height: f32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ScreenView {
    pub page: Page,
    pub layout: Layout,
    pub rows: Vec<RenderedRow>,
    pub total_rows: usize,
    pub loading: bool,
    pub failed: Option<String>,
    pub disconnected: Option<String>,
    pub denied: bool,
    pub empty: bool,
    pub no_permission: bool,
    pub toast: Option<Toast>,
}
pub fn visible_range(
    scroll_rows: usize,
    len: usize,
    viewport_height: f32,
    row_height: f32,
) -> Range<usize> {
    ui::visible_range(scroll_rows, len, viewport_height, row_height)
}

pub fn view(
    state: &ScreenState,
    theme: &Theme,
    viewport_height: f32,
    scroll_rows: usize,
) -> ScreenView {
    let layout = ui::layout_at(900.0, theme.row_height);
    let all = sections(state);
    let total_rows: usize = all.iter().map(|section| section.rows.len()).sum();
    let range = visible_range(scroll_rows, total_rows, viewport_height, theme.row_height);
    let mut rows = Vec::new();
    let mut flat = 0usize;
    for section in &all {
        for row in &section.rows {
            if range.contains(&flat) {
                rows.push(RenderedRow {
                    row_index: flat,
                    section_id: section.id,
                    title: row.title.clone(),
                    description: row.description.clone(),
                    control: row.control.clone(),
                    reset: row.reset.clone(),
                    top: (flat - range.start) as f32 * theme.row_height,
                    height: theme.row_height,
                });
            }
            flat += 1;
        }
    }
    ScreenView {
        page: state.page,
        layout,
        rows,
        total_rows,
        loading: state.loading_visible(),
        failed: state.failed_message().map(str::to_owned),
        disconnected: state.disconnected_message().map(str::to_owned),
        denied: state.denied_visible(),
        empty: state.empty_visible(),
        no_permission: state.no_permission_visible(),
        toast: state.toast.clone(),
    }
}

pub fn apply_mutation(state: &ScreenState, mutation: Mutation) -> Option<Mutation> {
    state.can_manage().then_some(mutation)
}
/// Row edits build a `Mutation`; this is the single place that checks permission and forwards to
/// `dispatch`.
pub fn dispatch_row_edit(
    state: &mut ScreenState,
    mutation: Mutation,
    callbacks: &mut dyn SettingsMutations,
) -> bool {
    let Some(mutation) = apply_mutation(state, mutation) else {
        return false;
    };
    dispatch(&mutation, callbacks);
    if let LoadState::Ready(settings) = &mut state.load {
        match &mutation {
            Mutation::SetComposerRichText(v) => settings.composer_rich_text_enabled = *v,
            Mutation::SetSendShortcut(v) => settings.send_shortcut = *v,
            Mutation::SetShowSkillsInSlashMenu(v) => settings.show_skills_in_slash_menu = *v,
            Mutation::SetFollowUp(v) => settings.follow_up_behavior = *v,
            Mutation::SetSideThreadTarget(v) => settings.side_thread_open_target = *v,
            Mutation::SetToolCalls(v) => settings.tool_call_visibility = *v,
            Mutation::SetAnnouncements(v) => settings.screen_reader_announcements = *v,
            Mutation::SetScreenReaderWindowTitle(v) => settings.screen_reader_window_title = *v,
            Mutation::SetAddProjectBaseDirectory(v) => {
                settings.add_project_base_directory = v.clone()
            }
            Mutation::SetGhqCloneLayout(v) => settings.ghq_clone_layout = *v,
            Mutation::SetAutoResumeLimitedThreads(v) => settings.auto_resume_limited_threads = *v,
            Mutation::SetSnoozeLimitedThreads(v) => settings.snooze_limited_threads = *v,
            Mutation::SetAutoSettleOnMerge(v) => settings.sidebar_auto_settle_on_merge = *v,
            Mutation::SetAutoSettleAfterDays(v) => settings.sidebar_auto_settle_after_days = *v,
            Mutation::SetAutoSettleKeepPullRequests(v) => {
                settings.sidebar_auto_settle_keep_pull_requests = *v
            }
            Mutation::SetTextGenerationFallback(v) => settings.text_generation_fallback = *v,
            Mutation::SetResponseStreamingMode(v) => settings.response_streaming_mode = Some(*v),
            Mutation::SetSnoozePresets(v) => settings.snooze_presets = v.clone(),
            Mutation::ResetToDefault(_) => {}
        }
    }
    true
}

pub fn save_snooze_editor(
    state: &mut ScreenState,
    editor_change: impl FnOnce(&mut SnoozeEditor) -> bool,
    callbacks: &mut dyn SettingsMutations,
) -> bool {
    if !state.can_manage() {
        return false;
    }
    let changed = editor_change(&mut state.snooze);
    if !changed {
        return false;
    }
    let presets = state.snooze.presets.clone();
    dispatch(&Mutation::SetSnoozePresets(presets.clone()), callbacks);
    if let LoadState::Ready(settings) = &mut state.load {
        settings.snooze_presets = presets;
    }
    true
}

pub fn snooze_now() -> Now {
    Now {
        year: 2024,
        month: 1,
        day: 1,
        weekday: 1,
        minute_of_day: 10 * 60,
    }
}
pub fn spinner_visible(busy: bool) -> bool {
    busy
}
pub fn catch_scan_error(error: &str) -> String {
    if error.is_empty() {
        "The settings failed to load.".into()
    } else {
        error.into()
    }
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S10";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}
