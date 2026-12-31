//! The dialog's form.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Enter, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    CalendarDay, Input, Mode, Unit, calendar_days, local_snooze_date, local_snooze_time,
    parse_date, resolve_custom_snooze, shift_month, step_amount, strings,
};
use crate::live::commands::{from_local, now_ms, offset_minutes};
use crate::theme::Theme;
use crate::ui::Control as _;
use crate::ui::dialog::open_with_content;
use crate::ui::input::input_state;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Choice, IconButton, InputField, InputSize, SegmentedTab,
    SegmentedTabs,
};

const WIDTH: f32 = 448.0;
const HOUR_MS: i64 = 3_600_000;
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

/// Gets the wake time, as the server reads it.
type OnSnooze = Rc<dyn Fn(String, &mut Window, &mut App)>;

fn date_label(date: &str) -> String {
    match parse_date(date) {
        Some((year, month, day)) => {
            let month = MONTHS.get(month as usize - 1).copied().unwrap_or_default();
            format!("{} {day}, {year}", month.get(..3).unwrap_or(month))
        }
        None => String::new(),
    }
}

pub struct SnoozeForm {
    mode: Mode,
    date: String,
    today: String,
    month: (i32, u32),
    calendar_open: bool,
    time: Entity<InputState>,
    amount: Entity<InputState>,
    unit: Unit,
    error: Option<&'static str>,
    on_snooze: OnSnooze,
    _subscriptions: Vec<Subscription>,
}

impl SnoozeForm {
    /// Opens the dialog. `on_snooze` gets the chosen wake time.
    pub fn open(
        on_snooze: impl Fn(String, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let now = now_ms();
        let form = cx.new(|cx| Self::new(now, offset_minutes(now), on_snooze, window, cx));
        open_with_content(window, cx, move |dialog, _, _| {
            dialog
                .title(strings::TITLE)
                .w(px(WIDTH))
                // Enter is the form's to read.
                .child(form.clone())
        });
    }

    fn new(
        now: i64,
        offset: i64,
        on_snooze: impl Fn(String, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial = now + HOUR_MS;
        let date = local_snooze_date(initial, offset);
        let today = local_snooze_date(now, offset);
        let month = parse_date(&today).map_or((1970, 1), |(year, month, _)| (year, month));
        let time = input_state(window, cx, strings::TIME_PLACEHOLDER);
        let amount = input_state(window, cx, "");
        time.update(cx, |input, cx| {
            input.set_value(local_snooze_time(initial, offset), window, cx);
        });
        amount.update(cx, |input, cx| input.set_value("2", window, cx));
        let subscriptions = [&time, &amount]
            .map(|input| {
                cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) && this.error.take().is_some() {
                        cx.notify();
                    }
                })
            })
            .into();
        Self {
            mode: Mode::Date,
            date,
            today,
            month,
            calendar_open: false,
            time,
            amount,
            unit: Unit::Hours,
            error: None,
            on_snooze: Rc::new(on_snooze),
            _subscriptions: subscriptions,
        }
    }

    /// The recorded form, for pictures.
    pub fn recorded(mode: Mode, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // 31 December 2026, 09:00 UTC.
        let mut this = Self::new(1_798_707_600_000, 0, |_, _, _| {}, window, cx);
        this.mode = mode;
        this.calendar_open = mode == Mode::Date;
        this
    }

    fn input(&self, cx: &App) -> Input {
        match self.mode {
            Mode::Date => Input::Date {
                date: self.date.clone(),
                time: self.time.read(cx).value().to_string(),
            },
            Mode::Duration => Input::Duration {
                amount: self.amount.read(cx).value().to_string(),
                unit: self.unit,
            },
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.input(cx);
        let now = now_ms();
        // The offset at the chosen moment, which daylight saving may move away from today's.
        let offset = match &input {
            Input::Date { date, time } => from_local(&format!("{date}T{time}:00"))
                .map_or_else(|| offset_minutes(now), offset_minutes),
            Input::Duration { .. } => 0,
        };
        let Some(until) = resolve_custom_snooze(&input, now, offset) else {
            self.error = Some(match self.mode {
                Mode::Date => strings::INVALID_DATE,
                Mode::Duration => strings::INVALID_DURATION,
            });
            cx.notify();
            return;
        };
        window.close_dialog(cx);
        let on_snooze = self.on_snooze.clone();
        window.defer(cx, move |window, cx| on_snooze(until, window, cx));
    }

    fn step(&mut self, delta: f64, window: &mut Window, cx: &mut Context<Self>) {
        let next = step_amount(&self.amount.read(cx).value(), delta);
        self.amount
            .update(cx, |input, cx| input.set_value(next, window, cx));
        self.error = None;
        cx.notify();
    }

    fn label(&self, text: &'static str) -> impl IntoElement {
        div().text_sm().font_weight(FontWeight::MEDIUM).child(text)
    }

    fn calendar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let (year, month) = self.month;
        let current = parse_date(&self.today).map_or((year, month), |(y, m, _)| (y, m));
        let title = format!(
            "{} {year}",
            MONTHS.get(month as usize - 1).copied().unwrap_or_default()
        );
        let cell = || {
            div()
                .w(px(32.))
                .h(px(32.))
                .flex()
                .items_center()
                .justify_center()
        };
        let days = calendar_days(year, month, &self.today)
            .into_iter()
            .map(|day| match day {
                CalendarDay::Blank => cell().into_any_element(),
                CalendarDay::Day {
                    day,
                    disabled,
                    date,
                } => {
                    let chosen = date == self.date;
                    let name = date.clone();
                    cell()
                        .id(("snooze-day", day as usize))
                        .rounded(theme.sizes.radius_md)
                        .text_sm()
                        .child(day.to_string())
                        .map(|cell| {
                            if disabled {
                                cell.text_color(theme.colors.muted_foreground.opacity(0.5))
                                    .into_any_element()
                            } else {
                                cell.control(Role::Button, name, cx)
                                    .aria_selected(chosen)
                                    .when(chosen, |cell| {
                                        cell.bg(theme.colors.primary)
                                            .text_color(theme.colors.primary_foreground)
                                    })
                                    .when(!chosen, |cell| {
                                        cell.hover(|cell| cell.bg(theme.colors.accent))
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.date.clone_from(&date);
                                        this.calendar_open = false;
                                        this.error = None;
                                        cx.notify();
                                    }))
                                    .into_any_element()
                            }
                        })
                }
            })
            .collect::<Vec<_>>();
        let arrow = |id: &'static str, icon: IconName, label: &'static str| {
            IconButton::new(id, icon)
                .label(label)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconSm)
        };
        v_flex()
            .w(px(224.))
            .gap_1()
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        arrow(
                            "snooze-previous-month",
                            IconName::ChevronLeft,
                            strings::PREV_MONTH,
                        )
                        .disabled(self.month <= current)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.month = shift_month(this.month, -1);
                            cx.notify();
                        })),
                    )
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                    .child(
                        arrow(
                            "snooze-next-month",
                            IconName::ChevronRight,
                            strings::NEXT_MONTH,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.month = shift_month(this.month, 1);
                            cx.notify();
                        })),
                    ),
            )
            .child(div().flex().flex_wrap().children(days))
    }

    fn date_fields(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_3()
                    .items_start()
                    .child(
                        v_flex()
                            .flex_1()
                            .gap_1()
                            .child(self.label(strings::DATE))
                            .child(
                                Button::new("snooze-date")
                                    .icon(IconName::Calendar)
                                    .label(date_label(&self.date))
                                    .aria_label(strings::CHOOSE_DATE)
                                    .variant(ButtonVariant::Outline)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.calendar_open = !this.calendar_open;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .gap_1()
                            .child(self.label(strings::TIME))
                            .child(
                                InputField::new("snooze-time", self.time.clone())
                                    .aria_label(strings::TIME),
                            ),
                    ),
            )
            .when(self.calendar_open, |fields| fields.child(self.calendar(cx)))
    }

    fn duration_fields(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let unit = match self.unit {
            Unit::Minutes => "minutes",
            Unit::Hours => "hours",
            Unit::Days => "days",
        };
        h_flex()
            .gap_3()
            .items_start()
            .child(
                v_flex()
                    .flex_1()
                    .gap_1()
                    .child(self.label(strings::SNOOZE_FOR))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                IconButton::new("snooze-less", IconName::Minus)
                                    .label(strings::DECREASE)
                                    .variant(ButtonVariant::Outline)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.step(-1.0, window, cx);
                                    })),
                            )
                            .child(
                                div().flex_1().child(
                                    InputField::new("snooze-amount", self.amount.clone())
                                        .size(InputSize::Compact)
                                        .aria_label(strings::SNOOZE_FOR),
                                ),
                            )
                            .child(
                                IconButton::new("snooze-more", IconName::Plus)
                                    .label(strings::INCREASE)
                                    .variant(ButtonVariant::Outline)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.step(1.0, window, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .gap_1()
                    .child(self.label(strings::UNIT))
                    .child(
                        Choice::new("snooze-unit", unit)
                            .tall()
                            .option("minutes", strings::MINUTES)
                            .option("hours", strings::HOURS)
                            .option("days", strings::DAYS)
                            .aria_label(strings::UNIT)
                            .on_pick(move |chosen, _, cx| {
                                let unit = match AsRef::<str>::as_ref(chosen) {
                                    "minutes" => Unit::Minutes,
                                    "days" => Unit::Days,
                                    _ => Unit::Hours,
                                };
                                let _ = view.update(cx, |this, cx| {
                                    this.unit = unit;
                                    this.error = None;
                                    cx.notify();
                                });
                            }),
                    ),
            )
    }
}

impl Render for SnoozeForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let view = cx.weak_entity();
        let chosen = match self.mode {
            Mode::Date => "date",
            Mode::Duration => "duration",
        };
        let tabs = vec![
            SegmentedTab::new("date", strings::DATE_AND_TIME),
            SegmentedTab::new("duration", strings::DURATION),
        ];
        v_flex()
            .gap_3()
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                cx.stop_propagation();
                this.submit(window, cx);
            }))
            .child(
                div()
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .child(strings::DESCRIPTION),
            )
            .child(
                SegmentedTabs::new("snooze-mode", tabs, chosen)
                    .aria_label(strings::SCHEDULE_TYPE)
                    .on_change(move |chosen, _, cx| {
                        let mode = if AsRef::<str>::as_ref(chosen) == "duration" {
                            Mode::Duration
                        } else {
                            Mode::Date
                        };
                        let _ = view.update(cx, |this, cx| {
                            this.mode = mode;
                            this.error = None;
                            cx.notify();
                        });
                    }),
            )
            .child(match self.mode {
                Mode::Date => self.date_fields(cx).into_any_element(),
                Mode::Duration => self.duration_fields(cx).into_any_element(),
            })
            .children(
                self.error
                    .map(|error| div().text_sm().text_color(theme.colors.error).child(error)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .pt_2()
                    .child(
                        Button::new("snooze-options")
                            .icon(IconName::Settings)
                            .label(strings::EDIT_OPTIONS)
                            .variant(ButtonVariant::Ghost)
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                                crate::shell::navigate("/settings/threads#snooze-options", cx);
                            }),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("snooze-cancel")
                            .label(strings::CANCEL)
                            .variant(ButtonVariant::Outline)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("snooze-submit")
                            .label(strings::SNOOZE)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}
