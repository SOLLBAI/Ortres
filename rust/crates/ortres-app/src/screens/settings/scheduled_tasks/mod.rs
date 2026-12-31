//! Settings → Scheduled tasks (S20, #4184): task list, editor with schedule, run now, pause and
//! history from `ScheduledTasksSettings.tsx` and `scheduledTasksSettings.logic.ts`. Recorded
//! fixture state, one mutation callback (F4 serverEnvironment/orchestration commands), F2 theme
//! tokens and private controls per F3 #4145 until F3 lands. Long lists draw only `visible_rows`.

pub mod strings;

use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

pub use strings as copy;

type OnMutation = Arc<dyn Fn(&Value) + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub enum LoadState {
    Loading,
    Failed,
    Disconnected,
    NoPermission,
    Ready,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Schedule {
    Fixed {
        time_of_day: String,
        weekdays: Vec<u8>,
    },
    Once {
        run_at: String,
    },
    Interval {
        every_ms: u64,
    },
    Webhook,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScheduledTask {
    pub id: String,
    pub title: String,
    pub prompt: String,
    pub project_id: String,
    pub enabled: bool,
    pub schedule: Schedule,
    pub thread_mode: String,
    pub workspace_mode: String,
    pub last_run_status: Option<String>,
    pub last_run_at: Option<String>,
    pub webhook_url: Option<String>,
    pub deliveries: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum EditorMode {
    Closed,
    New,
    Existing(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScheduledTasksModel {
    pub state: LoadState,
    pub can_write: bool,
    pub environment_label: String,
    pub projects: Vec<(String, String)>,
    pub tasks: Vec<ScheduledTask>,
    pub editor: EditorMode,
    pub draft_title: String,
    pub draft_prompt: String,
    pub draft_enabled: bool,
    pub draft_mode: String,
    pub draft_interval_minutes: String,
    pub draft_weekdays: Vec<u8>,
    pub draft_run_at: String,
    pub visible_rows: usize,
    pub history_open_for: Option<String>,
    pub running: Option<String>,
}

impl Default for ScheduledTasksModel {
    fn default() -> Self {
        Self {
            state: LoadState::Ready,
            can_write: true,
            environment_label: String::new(),
            projects: Vec::new(),
            tasks: Vec::new(),
            editor: EditorMode::Closed,
            draft_title: String::new(),
            draft_prompt: String::new(),
            draft_enabled: true,
            draft_mode: "fixed".to_owned(),
            draft_interval_minutes: String::new(),
            draft_weekdays: Vec::new(),
            draft_run_at: String::new(),
            visible_rows: 10,
            history_open_for: None,
            running: None,
        }
    }
}

impl ScheduledTasksModel {
    pub fn from_fixture(value: &Value) -> Self {
        let text = |value: &Value, key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let state = match value.get("connection").and_then(Value::as_str) {
            Some("loading") => LoadState::Loading,
            Some("failed") => LoadState::Failed,
            Some("disconnected") => LoadState::Disconnected,
            _ if value.get("canManageAccess").and_then(Value::as_bool) == Some(false) => {
                LoadState::NoPermission
            }
            _ => LoadState::Ready,
        };
        let schedule = |value: &Value| match value.get("type").and_then(Value::as_str) {
            Some("once") => Schedule::Once {
                run_at: text(value, "runAt"),
            },
            Some("interval") => Schedule::Interval {
                every_ms: value.get("everyMs").and_then(Value::as_u64).unwrap_or(0),
            },
            Some("webhook") => Schedule::Webhook,
            _ => Schedule::Fixed {
                time_of_day: text(value, "timeOfDay"),
                weekdays: value
                    .get("weekdays")
                    .and_then(Value::as_array)
                    .map(|days| {
                        days.iter()
                            .filter_map(Value::as_u64)
                            .map(|day| day as u8)
                            .collect()
                    })
                    .unwrap_or_default(),
            },
        };
        Self {
            state,
            can_write: value
                .get("canWrite")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            environment_label: text(value, "environmentLabel"),
            projects: value
                .get("projects")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| (text(item, "id"), text(item, "title")))
                        .collect()
                })
                .unwrap_or_default(),
            tasks: value
                .get("tasks")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|task| ScheduledTask {
                            id: text(task, "id"),
                            title: text(task, "title"),
                            prompt: text(task, "prompt"),
                            project_id: text(task, "projectId"),
                            enabled: task
                                .get("enabled")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            schedule: task
                                .get("schedule")
                                .map(schedule)
                                .unwrap_or(Schedule::Webhook),
                            thread_mode: text(task, "threadMode"),
                            workspace_mode: text(task, "workspaceMode"),
                            last_run_status: task
                                .get("lastRunStatus")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            last_run_at: task
                                .get("lastRunAt")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            webhook_url: task
                                .get("webhookUrl")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            deliveries: task.get("deliveries").and_then(Value::as_u64).unwrap_or(0)
                                as u32,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            ..Self::default()
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    pub fn can_mutate(&self) -> bool {
        self.state == LoadState::Ready && self.can_write
    }

    pub fn visible_tasks(&self) -> &[ScheduledTask] {
        let end = self.tasks.len().min(self.visible_rows);
        &self.tasks[..end]
    }

    pub fn open_new(&mut self, cx: &mut Context<Self>) {
        self.editor = EditorMode::New;
        self.draft_title.clear();
        self.draft_prompt.clear();
        self.draft_mode = "fixed".to_owned();
        self.draft_enabled = true;
        cx.notify();
    }

    pub fn open_edit(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(task) = self.tasks.iter().find(|task| task.id == id).cloned() else {
            return;
        };
        self.editor = EditorMode::Existing(id.to_owned());
        self.draft_title = task.title.clone();
        self.draft_prompt = task.prompt.clone();
        self.draft_enabled = task.enabled;
        self.draft_mode = match task.schedule {
            Schedule::Fixed { .. } => "fixed",
            Schedule::Once { .. } => "once",
            Schedule::Interval { .. } => "interval",
            Schedule::Webhook => "webhook",
        }
        .to_owned();
        cx.notify();
    }

    pub fn close_editor(&mut self, cx: &mut Context<Self>) {
        self.editor = EditorMode::Closed;
        cx.notify();
    }

    /// The one mutation path: saves the editor, toggles pause, runs now, deletes, or opens history.
    pub fn mutate(&mut self, action: Value, on_mutation: &OnMutation) {
        if !self.can_mutate() {
            return;
        }
        match action.get("type").and_then(Value::as_str) {
            Some("saveDraft") => {
                let title = self.draft_title.trim().to_owned();
                if title.is_empty() {
                    return;
                }
                let prompt = self.draft_prompt.clone();
                let schedule = self.schedule_from_draft();
                let Some(schedule) = schedule else {
                    return;
                };
                let payload = match &self.editor {
                    EditorMode::Existing(id) => {
                        if let Some(task) = self.tasks.iter_mut().find(|task| &task.id == id) {
                            task.title = title.clone();
                            task.prompt = prompt.clone();
                            task.enabled = self.draft_enabled;
                            task.schedule = schedule.clone();
                        }
                        json!({ "type": "scheduledTaskUpsert", "id": id, "input": { "title": title, "prompt": prompt, "enabled": self.draft_enabled } })
                    }
                    _ => {
                        let id = format!("task-{}", self.tasks.len() + 1);
                        self.tasks.push(ScheduledTask {
                            id: id.clone(),
                            title: title.clone(),
                            prompt: prompt.clone(),
                            project_id: self
                                .projects
                                .first()
                                .map(|(id, _)| id.clone())
                                .unwrap_or_default(),
                            enabled: self.draft_enabled,
                            schedule,
                            thread_mode: "new_thread".to_owned(),
                            workspace_mode: "worktree".to_owned(),
                            last_run_status: None,
                            last_run_at: None,
                            webhook_url: None,
                            deliveries: 0,
                        });
                        json!({ "type": "scheduledTaskUpsert", "input": { "title": title, "prompt": prompt, "enabled": self.draft_enabled } })
                    }
                };
                self.editor = EditorMode::Closed;
                on_mutation(&payload);
            }
            Some("togglePause") => {
                if let Some(id) = action.get("id").and_then(Value::as_str) {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        task.enabled = !task.enabled;
                        let enabled = task.enabled;
                        on_mutation(
                            &json!({ "type": "scheduledTaskSetEnabled", "id": id, "enabled": enabled }),
                        );
                    }
                }
            }
            Some("runNow") => {
                if let Some(id) = action.get("id").and_then(Value::as_str) {
                    self.running = Some(id.to_owned());
                    on_mutation(&json!({ "type": "scheduledTaskRunNow", "id": id }));
                }
            }
            Some("deleteTask") => {
                if let Some(id) = action.get("id").and_then(Value::as_str) {
                    self.tasks.retain(|task| task.id != id);
                    if self.history_open_for.as_deref() == Some(id) {
                        self.history_open_for = None;
                    }
                    on_mutation(&json!({ "type": "scheduledTaskDelete", "id": id }));
                }
            }
            Some("openHistory") => {
                if let Some(id) = action.get("id").and_then(Value::as_str) {
                    self.history_open_for = if self.history_open_for.as_deref() == Some(id) {
                        None
                    } else {
                        Some(id.to_owned())
                    };
                }
            }
            _ => return,
        }
    }

    pub fn schedule_from_draft(&self) -> Option<Schedule> {
        match self.draft_mode.as_str() {
            "once" => {
                if self.draft_run_at.trim().is_empty() {
                    None
                } else {
                    Some(Schedule::Once {
                        run_at: self.draft_run_at.trim().to_owned(),
                    })
                }
            }
            "interval" => self
                .draft_interval_minutes
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|minutes| *minutes >= 1)
                .map(|minutes| Schedule::Interval {
                    every_ms: minutes * 60_000,
                }),
            "webhook" => Some(Schedule::Webhook),
            _ => {
                if self.draft_interval_minutes.is_empty() && self.draft_run_at.is_empty() {
                    Some(Schedule::Fixed {
                        time_of_day: "09:00".to_owned(),
                        weekdays: self.draft_weekdays.clone(),
                    })
                } else {
                    Some(Schedule::Fixed {
                        time_of_day: "09:00".to_owned(),
                        weekdays: self.draft_weekdays.clone(),
                    })
                }
            }
        }
    }
}

/// `weekdayShortLabel`, fixed English labels as the web weekday order (0 = Sunday).
pub fn weekday_short_label(day: u8) -> &'static str {
    match day {
        0 => "Su",
        1 => "Mo",
        2 => "Tu",
        3 => "We",
        4 => "Th",
        5 => "Fr",
        6 => "Sa",
        _ => "",
    }
}

/// `scheduleLabel` without timestamp formatting dependencies.
pub fn schedule_label(schedule: &Schedule, time_zone: Option<&str>) -> String {
    match schedule {
        Schedule::Webhook => copy::ON_WEBHOOK.to_owned(),
        Schedule::Once { run_at } => format!("Once, {run_at}"),
        Schedule::Interval { every_ms } => {
            let minutes = *every_ms as f64 / 60_000.0;
            if minutes.fract() == 0.0 {
                format!("Every {} min", minutes as u64)
            } else {
                format!("Every {} sec", (*every_ms as f64 / 1000.0).round() as u64)
            }
        }
        Schedule::Fixed {
            time_of_day,
            weekdays,
        } => {
            let zone = time_zone
                .filter(|zone| !zone.is_empty())
                .map(|zone| format!(" {zone}"))
                .unwrap_or_default();
            let mut days: Vec<u8> = weekdays.clone();
            days.sort_unstable();
            days.dedup();
            if days.is_empty() {
                format!("Daily at {time_of_day}{zone}")
            } else if days.len() == 5 && days.iter().all(|day| (1..=5).contains(day)) {
                format!("Weekdays at {time_of_day}{zone}")
            } else {
                let labels: Vec<&str> = days.iter().map(|day| weekday_short_label(*day)).collect();
                format!("{} at {time_of_day}{zone}", labels.join(", "))
            }
        }
    }
}

/// `validateScheduledTasksSearch`: keeps non-empty environmentId/taskId strings.
pub fn validate_scheduled_tasks_search(
    environment_id: Option<&str>,
    task_id: Option<&str>,
) -> (Option<String>, Option<String>) {
    let clean = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    (clean(environment_id), clean(task_id))
}

/// `toDateTimeLocalValue` for UTC dates (YYYY-MM-DDTHH:MM).
pub fn to_date_time_local_value(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> String {
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}")
}

pub struct ScheduledTasksScreen {
    theme: Theme,
    model: ScheduledTasksModel,
    on_mutation: OnMutation,
}

impl ScheduledTasksScreen {
    pub fn new(theme: Theme, model: ScheduledTasksModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
        }
    }

    pub fn model(&self) -> &ScheduledTasksModel {
        &self.model
    }
}

impl Render for ScheduledTasksScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let muted = theme.colors.muted_foreground;
        let enabled = self.model.can_mutate();
        let button = |id: String, label: &str, action: Value, cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(id))
                .px_2()
                .py_1()
                .rounded(theme.sizes.radius_sm)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.secondary)
                .text_color(theme.colors.secondary_foreground)
                .when(enabled, |el| {
                    el.cursor_pointer().on_click(cx.listener(
                        move |this, _: &ClickEvent, _: &mut Window, cx| {
                            let on_mutation = Arc::clone(&this.on_mutation);
                            this.model.mutate(action.clone(), &on_mutation);
                            cx.notify();
                        },
                    ))
                })
                .child(label.to_owned())
                .into_any_element()
        };
        let content: AnyElement = match self.model.state {
            LoadState::Loading => div()
                .text_color(muted)
                .child(copy::LOADING_TASKS)
                .into_any_element(),
            LoadState::Failed => div()
                .text_color(muted)
                .child(copy::COULD_NOT_LOAD)
                .into_any_element(),
            LoadState::Disconnected => div()
                .text_color(muted)
                .child(copy::ENV_DISCONNECTED)
                .into_any_element(),
            LoadState::NoPermission => div()
                .text_color(muted)
                .child(copy::TASK_UNAVAILABLE)
                .into_any_element(),
            LoadState::Ready => {
                if self.model.tasks.is_empty() {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().child(copy::NO_TASKS))
                        .child(
                            div()
                                .text_size(theme.typography.text_2xs)
                                .text_color(muted)
                                .child(copy::NO_TASKS_MATCH),
                        )
                        .into_any_element()
                } else {
                    let rows = self
                        .model
                        .visible_tasks()
                        .iter()
                        .map(|task| {
                            let status = if !task.enabled {
                                copy::PAUSED.to_owned()
                            } else {
                                match task.schedule {
                                    Schedule::Webhook => copy::LISTENING.to_owned(),
                                    _ => copy::NOT_SCHEDULED_LABEL.to_owned(),
                                }
                            };
                            div()
                                .flex()
                                .justify_between()
                                .items_center()
                                .gap_4()
                                .py_3()
                                .border_b_1()
                                .border_color(theme.colors.border)
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(task.title.clone())
                                        .child(
                                            div()
                                                .text_size(theme.typography.text_2xs)
                                                .text_color(muted)
                                                .child(format!(
                                                    "{} · {}",
                                                    schedule_label(&task.schedule, None),
                                                    status
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(theme.typography.text_2xs)
                                                .text_color(muted)
                                                .child(task.prompt.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(button(
                                            format!("task-edit-{}", task.id),
                                            copy::EDIT,
                                            json!({ "type": "openEdit", "id": task.id }),
                                            cx,
                                        ))
                                        .child(button(
                                            format!("task-run-{}", task.id),
                                            copy::RUN_NOW,
                                            json!({ "type": "runNow", "id": task.id }),
                                            cx,
                                        ))
                                        .child(button(
                                            format!("task-pause-{}", task.id),
                                            if task.enabled {
                                                copy::PAUSED
                                            } else {
                                                copy::EDIT
                                            },
                                            json!({ "type": "togglePause", "id": task.id }),
                                            cx,
                                        ))
                                        .child(button(
                                            format!("task-delete-{}", task.id),
                                            copy::DELETE_TASK,
                                            json!({ "type": "deleteTask", "id": task.id }),
                                            cx,
                                        )),
                                )
                                .into_any_element()
                        })
                        .collect::<Vec<_>>();
                    div()
                        .flex()
                        .flex_col()
                        .rounded(theme.sizes.radius_xl)
                        .border_1()
                        .border_color(theme.colors.border)
                        .bg(theme.colors.card)
                        .px_4()
                        .children(rows)
                        .into_any_element()
                }
            }
        };
        div()
            .id("settings-scheduled-tasks")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(theme.typography.interface_size)
            .child(
                div()
                    .max_w(px(900.0))
                    .mx_auto()
                    .p_8()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .items_center()
                            .child(div().text_size(px(20.0)).child("Scheduled tasks"))
                            .child(button(
                                "scheduled-new".to_owned(),
                                copy::NEW_TASK,
                                json!({ "type": "openNew" }),
                                cx,
                            )),
                    )
                    .when(!matches!(self.model.editor, EditorMode::Closed), |el| {
                        el.child(
                            div()
                                .rounded(theme.sizes.radius_xl)
                                .border_1()
                                .border_color(theme.colors.border)
                                .bg(theme.colors.card)
                                .p_4()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(if self.model.draft_title.is_empty() {
                                    copy::NEW_TASK.to_owned()
                                } else {
                                    self.model.draft_title.clone()
                                })
                                .child(self.model.draft_prompt.clone())
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(button(
                                            "scheduled-cancel".to_owned(),
                                            "Cancel",
                                            json!({ "type": "closeEditor" }),
                                            cx,
                                        ))
                                        .child(button(
                                            "scheduled-save".to_owned(),
                                            "Save",
                                            json!({ "type": "saveDraft" }),
                                            cx,
                                        )),
                                ),
                        )
                    })
                    .child(content),
            )
    }
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: ScheduledTasksModel,
    on_mutation: OnMutation,
) -> Task<Result<(AnyWindowHandle, Entity<ScheduledTasksScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_mutation = Arc::clone(&on_mutation);
        cx.new(move |_| ScheduledTasksScreen::new(theme, model, on_mutation))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S20";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
