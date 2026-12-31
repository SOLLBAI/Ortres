//! The scheduled tasks that send to a thread (`ThreadAutomationsPanel.tsx`).

use gpui_kit::assets::IconName;
use gpui_kit::base::h_flex;
use gpui_kit::*;
use serde_json::{Value, json};

use super::{rules, strings};
use crate::data::ORCHESTRATION_OPERATE;
use crate::live::commands::{holds, notify_failure, now_ms, reason, twelve_hour};
use crate::live::{self, Live};
use crate::screens::thread::page::ThreadContext;
use crate::screens::thread::panel::details::items::{self, Item};
use crate::screens::thread::panel::details::row;
use crate::shell::navigate;
use crate::shell::sidebar::encode;
use crate::theme::Theme;
use crate::ui::{ButtonSize, ButtonVariant, IconButton, Switch, Tooltip};

/// `max-h-[13.5rem]`
pub const LIST_HEIGHT: f32 = 216.;

pub struct Automations {
    context: Entity<ThreadContext>,
    tasks: Vec<Value>,
    error: Option<String>,
    busy: bool,
    /// The thread whose list is followed.
    thread: Option<String>,
    following: live::Following,
    recorded: bool,
    _context: Subscription,
}

impl Automations {
    pub fn new(context: Entity<ThreadContext>, cx: &mut Context<Self>) -> Self {
        let changed = cx.observe(&context, |this, _, cx| {
            this.follow(cx);
            cx.notify();
        });
        let mut this = Self {
            context,
            tasks: Vec::new(),
            error: None,
            busy: false,
            thread: None,
            following: live::Following::default(),
            recorded: false,
            _context: changed,
        };
        this.follow(cx);
        this
    }

    pub fn record(&mut self, tasks: Vec<Value>) {
        self.tasks = tasks;
        self.recorded = true;
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty() && self.error.is_none()
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let thread = self.context.read(cx).thread_id().map(str::to_owned);
        let connected = Live::get(cx).is_some_and(|live| live.data().is_some());
        let is_due = connected && (thread != self.thread || self.following.is_due(cx));
        let Some(thread) = thread.filter(|_| is_due) else {
            return;
        };
        let own = thread.clone();
        let task = live::follow(
            cx,
            "scheduledTasks.subscribe",
            json!({}),
            move |this: &mut Self, list, cx| {
                let tasks = list["tasks"].as_array().into_iter().flatten();
                let tasks = tasks.filter(|task| task["threadId"] == own.as_str());
                this.tasks = tasks.cloned().collect();
                this.error = None;
                cx.notify();
            },
            |this, error, cx| {
                this.error = error.as_ref().map(reason);
                this.following.end();
                cx.notify();
            },
        );
        self.thread = Some(thread);
        self.following.start(task, cx);
    }

    fn change(
        &mut self,
        method: &'static str,
        request: Value,
        failed: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        let handle = window.window_handle();
        live::call(cx, method, request, move |this, answer, cx| {
            this.busy = false;
            if let Err(error) = answer {
                notify_failure(handle, failed, &error, cx);
            }
            cx.notify();
        });
    }

    fn render_task(
        &self,
        index: usize,
        task: &Value,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = task["id"].as_str().unwrap_or_default().to_owned();
        let title = task["title"].as_str().unwrap_or_default().to_owned();
        let named = |text: &str| text.replace("{title}", &title);
        let twelve = twelve_hour(&items::preferences(cx));
        let line = rules::schedule_line(task, now_ms(), twelve);
        let hint = format!("{title}\n{line}");
        let can_change = !self.busy && holds(cx, ORCHESTRATION_OPERATE);
        let status = task["lastRunStatus"].as_str();
        let dot = match status {
            Some("running") => theme.colors.info,
            Some("succeeded") => theme.colors.success,
            Some("failed") => theme.colors.destructive,
            _ => theme.colors.muted_foreground.opacity(0.4),
        };
        let enabled = task["enabled"] == Value::Bool(true);
        let edit = format!("/settings/scheduled-tasks?taskId={}", encode(&id));
        let button = |name: &str, icon, label: &str| {
            IconButton::new(format!("automation-{name}-{index}"), icon)
                .label(named(label))
                .variant(ButtonVariant::GhostMuted)
                .size(ButtonSize::IconXs)
        };
        // A webhook task needs a request from its address.
        let run = (task["schedule"]["type"] != "webhook").then(|| {
            let id = id.clone();
            button("run", IconName::Play, strings::RUN)
                .tooltip(strings::RUN_NOW)
                .disabled(!can_change || status == Some("running"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let request = json!({ "id": id });
                    let method = "scheduledTasks.runNow";
                    this.change(method, request, strings::RUN_FAILED, window, cx);
                }))
        });
        let view = cx.entity();
        h_flex()
            .id(("automation", index))
            .w_full()
            .gap_2p5()
            .px_2p5()
            .py_1p5()
            .child(
                div()
                    .relative()
                    .flex_shrink_0()
                    .child(row::icon(IconName::CalendarClock, theme))
                    .child(
                        div()
                            .absolute()
                            .top(px(-4.))
                            .right(px(-4.))
                            .size_1p5()
                            .rounded_full()
                            .bg(dot),
                    ),
            )
            .child(
                div()
                    .id("text")
                    .flex_1()
                    .min_w_0()
                    .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.colors.foreground.opacity(0.8))
                            .child(title.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme.typography.text_2xs)
                            .text_color(theme.colors.muted_foreground)
                            .child(line),
                    ),
            )
            .child(
                button("edit", IconName::Pencil, strings::EDIT)
                    .tooltip(strings::EDIT_AUTOMATION)
                    .on_click(move |_, _, cx| navigate(edit.clone(), cx)),
            )
            .children(run)
            .child(
                Switch::new(format!("automation-enabled-{index}"))
                    .checked(enabled)
                    .disabled(!can_change)
                    .aria_label(named(if enabled {
                        strings::PAUSE
                    } else {
                        strings::RESUME
                    }))
                    .on_change(move |enabled, window, cx| {
                        let request = json!({ "id": id, "enabled": enabled });
                        view.update(cx, |this, cx| {
                            let method = "scheduledTasks.setEnabled";
                            this.change(method, request, strings::UPDATE_FAILED, window, cx);
                        });
                    }),
            )
    }
}

impl Render for Automations {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let shown = self.recorded || items::is_shown(Item::Automations, &items::preferences(cx));
        if self.is_empty() || !shown {
            return div().into_any_element();
        }
        let manage = IconButton::new("automations-manage", IconName::Settings2)
            .label(strings::MANAGE)
            .tooltip(strings::MANAGE)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::IconXs)
            .on_click(|_, _, cx| navigate("/settings/scheduled-tasks", cx));
        let tasks = self.tasks.clone();
        let rows: Vec<_> = tasks
            .iter()
            .enumerate()
            .map(|(index, task)| self.render_task(index, task, &theme, cx))
            .collect();
        let error = self.error.as_ref().map(|error| {
            div()
                .px_2p5()
                .py_1p5()
                .text_size(theme.typography.text_2xs)
                .text_color(theme.colors.destructive)
                .child(strings::LOAD_FAILED.replace("{error}", error))
        });
        let heading = (strings::AUTOMATIONS.into(), Some(manage.into_any_element()));
        row::section(
            "details-automations",
            strings::AUTOMATIONS,
            Some(heading),
            true,
            &theme,
        )
        .child(
            div()
                .id("automations")
                .max_h(px(LIST_HEIGHT))
                .overflow_y_scroll()
                .children(rows),
        )
        .children(error)
        .into_any_element()
    }
}
