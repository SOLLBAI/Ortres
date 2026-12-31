//! The Scheduled tasks page, built from the shared settings controls.

use gpui_kit::component::IconName;
use gpui_kit::component::input::InputState;
use gpui_kit::*;
use serde_json::json;

use super::{
    EditorMode, LoadState, OnMutation, Schedule, ScheduledTask, ScheduledTasksModel, copy,
    schedule_label, weekday_short_label,
};
use crate::theme::Theme;
use crate::ui::{
    ActionMenu, AlertDialog, Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Dialog,
    InputField, InputSize, SettingsGroup, SettingsPageContainer, SettingsRow, SettingsSection,
    SettingsSectionVariant, Switch,
};

/// The text fields of the open editor.
#[derive(Clone)]
struct Fields {
    title: Entity<InputState>,
    prompt: Entity<InputState>,
    interval: Entity<InputState>,
    time: Entity<InputState>,
    run_at: Entity<InputState>,
}

pub struct ScheduledTasksScreen {
    theme: Theme,
    model: ScheduledTasksModel,
    on_mutation: OnMutation,
    fields: Option<Fields>,
    /// Why the last save did nothing.
    error: Option<&'static str>,
    deleting: Option<String>,
}

fn run_status(status: &str) -> Option<(&'static str, BadgeVariant)> {
    match status {
        "running" => Some((copy::RUNNING, BadgeVariant::Secondary)),
        "succeeded" => Some((copy::SUCCEEDED, BadgeVariant::Success)),
        "failed" => Some((copy::FAILED, BadgeVariant::Destructive)),
        _ => None,
    }
}

/// The line under a task: when it runs, then whether it is waiting to.
pub(super) fn status_line(task: &ScheduledTask) -> String {
    let state = if !task.enabled {
        copy::PAUSED
    } else if task.schedule == Schedule::Webhook {
        copy::LISTENING
    } else {
        copy::NOT_SCHEDULED
    };
    let schedule = match &task.schedule {
        Schedule::Once { run_at } => schedule_label(
            &Schedule::Once {
                run_at: run_at.replace('T', " "),
            },
            None,
        ),
        schedule => schedule_label(schedule, None),
    };
    format!("{schedule} · {state}")
}

impl ScheduledTasksScreen {
    pub fn new(theme: Theme, model: ScheduledTasksModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
            fields: None,
            error: None,
            deleting: None,
        }
    }

    pub fn model(&self) -> &ScheduledTasksModel {
        &self.model
    }

    fn button(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        variant: ButtonVariant,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .label(label)
            .variant(variant)
            .size(ButtonSize::Xs)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                on_click(this, window, cx);
                cx.notify();
            }))
    }

    fn open_editor(&mut self, id: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        match id {
            Some(id) => self.model.open_edit(id),
            None => self.model.open_new(),
        }
        let mut field = |value: &str, placeholder: &'static str| {
            let value = value.to_owned();
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        self.fields = Some(Fields {
            title: field(&self.model.draft_title, copy::NAME_PLACEHOLDER),
            prompt: field(&self.model.draft_prompt, copy::PROMPT_PLACEHOLDER),
            interval: field(&self.model.draft_interval_minutes, ""),
            time: field(&self.model.draft_time_of_day, ""),
            run_at: field(&self.model.draft_run_at, ""),
        });
        self.error = None;
    }

    fn close_editor(&mut self) {
        self.model.editor = EditorMode::Closed;
        self.fields = None;
        self.error = None;
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(fields) = &self.fields else {
            return;
        };
        let text = |input: &Entity<InputState>| input.read(cx).value().to_string();
        self.model.draft_title = text(&fields.title);
        self.model.draft_prompt = text(&fields.prompt);
        self.model.draft_interval_minutes = text(&fields.interval);
        self.model.draft_time_of_day = text(&fields.time);
        self.model.draft_run_at = text(&fields.run_at);
        if self.model.draft_title.trim().is_empty() || self.model.draft_prompt.trim().is_empty() {
            self.error = Some(copy::INCOMPLETE);
        } else if self.model.schedule_from_draft().is_none() {
            self.error = Some(if self.model.draft_mode == "interval" {
                copy::INTERVAL_TOO_SHORT
            } else {
                copy::INCOMPLETE
            });
        } else {
            self.model
                .mutate(json!({ "type": "saveDraft" }), &self.on_mutation);
            self.close_editor();
        }
    }

    fn task_row(&self, task: &ScheduledTask, cx: &mut Context<Self>) -> SettingsRow {
        let disabled = !self.model.can_mutate();
        let id = task.id.clone();
        let toggle = Switch::new(format!("task-enabled-{id}"))
            .checked(task.enabled)
            .disabled(disabled)
            .aria_label(copy::ENABLE_TASK.replace("{title}", &task.title))
            .on_change(cx.listener(move |this, _: &bool, _: &mut Window, cx| {
                this.model.mutate(
                    json!({ "type": "togglePause", "id": id }),
                    &this.on_mutation,
                );
                cx.notify();
            }));
        let screen = cx.entity().downgrade();
        let id = task.id.clone();
        let edit = {
            let screen = screen.clone();
            let id = id.clone();
            move |window: &mut Window, cx: &mut App| {
                let _ = screen.update(cx, |this, cx| {
                    this.open_editor(Some(&id), window, cx);
                    cx.notify();
                });
            }
        };
        let mut menu = ActionMenu::new(
            SharedString::from(format!("task-actions-{id}")),
            copy::ACTIONS_FOR.replace("{title}", &task.title),
        )
        .disabled(disabled)
        .item(copy::EDIT, edit);
        if task.schedule != Schedule::Webhook {
            let screen = screen.clone();
            let id = id.clone();
            menu = menu.item(copy::RUN_NOW, move |_, cx| {
                let _ = screen.update(cx, |this, cx| {
                    this.model
                        .mutate(json!({ "type": "runNow", "id": id }), &this.on_mutation);
                    cx.notify();
                });
            });
        }
        menu = menu.item(copy::DELETE_TASK, move |_, cx| {
            let _ = screen.update(cx, |this, cx| {
                this.deleting = Some(id.clone());
                cx.notify();
            });
        });
        let mut row = SettingsRow::new(format!("task-row-{}", task.id), task.title.clone())
            .description(task.prompt.clone())
            .status(status_line(task))
            .control(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(toggle)
                    .child(menu),
            );
        if let Some((label, variant)) = task.last_run_status.as_deref().and_then(run_status) {
            row = row.title_suffix(
                Badge::new(SharedString::from(format!("task-last-{}", task.id)), label)
                    .variant(variant),
            );
        }
        row
    }

    fn tasks(&self, cx: &mut Context<Self>) -> SettingsGroup {
        let notice = |title: &'static str, description: Option<String>| {
            let row = SettingsRow::new("scheduled-notice", title);
            match description {
                Some(description) => row.description(description),
                None => row,
            }
        };
        let group = SettingsGroup::new("scheduled-list");
        match self.model.state {
            LoadState::Loading => group.child(notice(copy::LOADING_TASKS, None)),
            LoadState::Failed => group.child(notice(copy::COULD_NOT_LOAD, None)),
            LoadState::Disconnected => group.child(notice(
                copy::ENV_DISCONNECTED,
                Some(copy::RECONNECT_ENV.replace("{label}", &self.model.environment_label)),
            )),
            LoadState::NoPermission => group.child(notice(copy::TASK_UNAVAILABLE, None)),
            LoadState::Ready if self.model.tasks.is_empty() => group.child(notice(
                copy::NO_TASKS,
                Some(copy::NO_TASKS_MATCH.to_owned()),
            )),
            LoadState::Ready => self
                .model
                .visible_tasks()
                .iter()
                .fold(group, |group, task| group.child(self.task_row(task, cx))),
        }
    }

    fn field(&self, label: &'static str, id: &'static str, input: &Entity<InputState>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(div().text_xs().child(label))
            .child(
                InputField::new(id, input.clone())
                    .size(InputSize::Sm)
                    .aria_label(label),
            )
    }

    /// One of several buttons of which the picked one is filled.
    fn pick(
        &self,
        id: String,
        label: &'static str,
        picked: bool,
        on_click: impl Fn(&mut Self) + 'static,
        cx: &mut Context<Self>,
    ) -> Button {
        let variant = if picked {
            ButtonVariant::Default
        } else {
            ButtonVariant::Outline
        };
        self.button(
            SharedString::from(id),
            label,
            variant,
            move |this, _, _| on_click(this),
            cx,
        )
    }

    fn schedule_fields(&self, fields: &Fields, cx: &mut Context<Self>) -> Div {
        let mode = self.model.draft_mode.clone();
        let mut types = div().flex().flex_wrap().gap_1();
        for (value, label) in [
            ("fixed", copy::AT_A_TIME),
            ("once", copy::ONCE_LABEL),
            ("interval", copy::EVERY_INTERVAL),
            ("webhook", copy::ON_WEBHOOK),
        ] {
            types = types.child(self.pick(
                format!("scheduled-type-{value}"),
                label,
                mode == value,
                move |this| this.model.draft_mode = value.to_owned(),
                cx,
            ));
        }
        let schedule = div().flex().flex_col().gap_2().child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(div().text_xs().child(copy::SCHEDULE))
                .child(types),
        );
        match mode.as_str() {
            "once" => schedule.child(self.field(copy::RUN_AT, "scheduled-run-at", &fields.run_at)),
            "interval" => schedule.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .child(copy::RUN_EVERY)
                    .child(
                        div().w(rems(6.0)).child(
                            InputField::new("scheduled-interval", fields.interval.clone())
                                .size(InputSize::Sm)
                                .aria_label(copy::RUN_EVERY),
                        ),
                    )
                    .child(copy::MINUTES),
            ),
            "fixed" => {
                let mut days = div().flex().flex_wrap().gap_1();
                for day in 0..7u8 {
                    days = days.child(self.pick(
                        format!("scheduled-day-{day}"),
                        weekday_short_label(day),
                        self.model.draft_weekdays.contains(&day),
                        move |this| {
                            let days = &mut this.model.draft_weekdays;
                            if days.contains(&day) {
                                days.retain(|other| *other != day);
                            } else {
                                days.push(day);
                            }
                        },
                        cx,
                    ));
                }
                schedule
                    .child(self.field(copy::AT_A_TIME, "scheduled-time", &fields.time))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(div().text_xs().child(copy::DAYS_TO_RUN))
                            .child(days),
                    )
            }
            _ => schedule,
        }
    }

    fn editor(&self, fields: Fields, cx: &mut Context<Self>) -> Dialog {
        let editing = matches!(self.model.editor, EditorMode::Existing(_));
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.close_editor();
                cx.notify();
            }
        });
        let enabled = Switch::new("scheduled-enabled")
            .checked(self.model.draft_enabled)
            .aria_label(copy::ENABLED)
            .on_change(cx.listener(|this, next: &bool, _: &mut Window, cx| {
                this.model.draft_enabled = *next;
                cx.notify();
            }));
        let mut body = div()
            .px_6()
            .pb_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(self.field(copy::NAME, "scheduled-title", &fields.title))
            .child(self.field(copy::PROMPT, "scheduled-prompt", &fields.prompt))
            .child(self.schedule_fields(&fields, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .text_xs()
                            .child(copy::ENABLED)
                            .child(
                                div()
                                    .text_color(self.theme.colors.muted_foreground)
                                    .child(copy::DISABLED_TASKS),
                            ),
                    )
                    .child(enabled),
            );
        if let Some(error) = self.error {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.destructive)
                    .child(error),
            );
        }
        let cancel = self.button(
            "scheduled-cancel",
            copy::CANCEL,
            ButtonVariant::Outline,
            |this, _, _| this.close_editor(),
            cx,
        );
        let save = self.button(
            "scheduled-save",
            if editing {
                copy::SAVE_TASK
            } else {
                copy::CREATE_TASK
            },
            ButtonVariant::Default,
            |this, _, cx| this.save(cx),
            cx,
        );
        Dialog::new("scheduled-editor")
            .open(true)
            .title(if editing {
                copy::EDIT_TASK
            } else {
                copy::NEW_TASK
            })
            .on_open_change(move |open, window, cx| close(&open, window, cx))
            .child(body)
            .footer(div().flex().justify_end().gap_2().child(cancel).child(save))
    }

    fn delete_dialog(&self, task: &ScheduledTask, cx: &mut Context<Self>) -> AlertDialog {
        let id = task.id.clone();
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.deleting = None;
                cx.notify();
            }
        });
        let confirm = cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
            this.model
                .mutate(json!({ "type": "deleteTask", "id": id }), &this.on_mutation);
            this.deleting = None;
            cx.notify();
        });
        AlertDialog::new("scheduled-delete")
            .open(true)
            .title(copy::DELETE_TITLE.replace("{title}", &task.title))
            .description(copy::CANNOT_UNDO)
            .cancel_label(copy::CANCEL)
            .confirm_label(copy::DELETE_TASK)
            .destructive(true)
            .on_open_change(move |open, window, cx| close(&open, window, cx))
            .on_confirm(confirm)
    }
}

impl Render for ScheduledTasksScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let new_task = self
            .button(
                "scheduled-new",
                copy::NEW_TASK,
                ButtonVariant::GhostMuted,
                |this, window, cx| this.open_editor(None, window, cx),
                cx,
            )
            .icon(IconName::Plus)
            .disabled(!self.model.can_mutate());
        let page = SettingsPageContainer::new("settings-scheduled-tasks-page").child(
            SettingsSection::new("scheduled-tasks", copy::TITLE)
                .variant(SettingsSectionVariant::Plain)
                .header_action(new_task)
                .child(self.tasks(cx)),
        );
        let mut root = div().relative().size_full().child(
            div()
                .id("settings-scheduled-tasks")
                .size_full()
                .overflow_y_scroll()
                .bg(self.theme.colors.background)
                .text_color(self.theme.colors.foreground)
                .child(page),
        );
        if let Some(fields) = self.fields.clone() {
            root = root.child(self.editor(fields, cx));
        }
        let deleting = self
            .model
            .tasks
            .iter()
            .find(|task| Some(&task.id) == self.deleting.as_ref());
        if let Some(task) = deleting {
            let task = task.clone();
            root = root.child(self.delete_dialog(&task, cx));
        }
        root
    }
}
