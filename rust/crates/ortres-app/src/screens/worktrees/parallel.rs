//! The dialog that starts a thread for each task, every one in its own worktree
//! (`ParallelWorktreesDialog.tsx`).

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::TextareaState;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Disableable as _, Icon, WindowExt as _};
use gpui_kit::*;

use super::rules::{Origin, tasks};
use super::strings;
use crate::data::ORCHESTRATION_OPERATE;
use crate::live;
use crate::live::commands::{holds, notify};
use crate::screens::thread::git::place::Place;
use crate::screens::thread::page::ThreadContext;
use crate::theme::Theme;
use crate::ui::dialog::open_with_content;
use crate::ui::input::textarea_state;
use crate::ui::{Alert, Button, ButtonVariant, TextareaField};

pub struct ParallelWorktrees {
    environment_id: String,
    origin: Origin,
    text: Entity<TextareaState>,
    agent_splits: bool,
    starting: bool,
    error: Option<&'static str>,
    _typed: Subscription,
}

impl ParallelWorktrees {
    /// Opens the dialog for the thread of the page. Does nothing for a thread that was not sent
    /// yet or has no branch, where the web app does not offer it.
    pub fn open(context: &ThreadContext, window: &mut Window, cx: &mut App) {
        let place = Place::read(context, cx);
        let origin = place.project.as_ref().zip(place.thread.as_ref());
        let origin = origin.and_then(|(project, thread)| Origin::of(project, thread));
        let (Some(origin), Some(environment)) = (origin, context.environment_id()) else {
            return;
        };
        let environment = environment.to_owned();
        let body = cx.new(|cx| Self::new(environment, origin, window, cx));
        let text = body.read(cx).text.clone();
        open_with_content(window, cx, move |dialog, _, cx| {
            let idle = !body.read(cx).starting;
            dialog
                .title(
                    h_flex()
                        .gap_2()
                        .child(Icon::new(IconName::Layers).size_4())
                        .child(strings::PARALLEL),
                )
                .w(px(576.))
                .overlay_closable(idle)
                .keyboard(idle)
                .close_button(idle)
                .child(body.clone())
        });
        text.update(cx, |text, cx| text.focus(window, cx));
    }

    pub fn new(
        environment_id: String,
        origin: Origin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = textarea_state(window, cx, strings::TASKS_EXAMPLE);
        // The number of tasks shows under the field and on the button.
        let typed = cx.observe(&text, |_, _, cx| cx.notify());
        Self {
            environment_id,
            origin,
            text,
            agent_splits: false,
            starting: false,
            error: None,
            _typed: typed,
        }
    }

    /// Puts in recorded tasks, for pictures.
    pub fn fill(&self, text: String, window: &mut Window, cx: &mut App) {
        self.text
            .update(cx, |input, cx| input.set_value(text, window, cx));
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text.read(cx).value().to_string();
        if self.starting || text.trim().is_empty() {
            return;
        }
        let launches = self.origin.launches(&text, self.agent_splits);
        if launches.is_empty() {
            self.error = Some(strings::ADD_A_TASK);
            cx.notify();
            return;
        }
        self.starting = true;
        self.error = None;
        cx.notify();
        let total = launches.len();
        let handle = window.window_handle();
        live::run(
            cx,
            move |data| async move {
                let mut started = Vec::new();
                for launch in launches {
                    let id = launch["threadId"].as_str().unwrap_or_default().to_owned();
                    let answer = data.call(None, "orchestration.launchThread", launch).await;
                    if answer.is_ok() {
                        started.push(id);
                    }
                }
                Ok(started)
            },
            move |this: &mut Self, answer, cx| {
                this.starting = false;
                cx.notify();
                let started = answer.unwrap_or_default();
                let Some(first) = started.first() else {
                    this.error = Some(strings::NONE_STARTED);
                    return;
                };
                let count = started.len().to_string();
                let note = if started.len() < total {
                    let title = strings::STARTED_SOME.replace("{started}", &count);
                    Notification::warning(title.replace("{total}", &total.to_string()))
                } else {
                    Notification::success(strings::STARTED.replace("{count}", &count))
                };
                notify(handle, note, cx);
                let _ = handle.update(cx, |_, window, cx| window.close_dialog(cx));
                crate::shell::navigate(format!("/{}/{first}", this.environment_id), cx);
            },
        );
    }
}

impl Render for ParallelWorktrees {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let muted = theme.colors.muted_foreground;
        let text = self.text.read(cx).value().to_string();
        let count = tasks(&text).len();
        let numbered = |text: &str| text.replace("{count}", &count.to_string());
        let summary = match (self.agent_splits, count) {
            (true, _) => strings::ONE_COORDINATOR.to_owned(),
            (false, 1) => strings::ONE_TASK.to_owned(),
            (false, _) => numbered(strings::MANY_TASKS),
        };
        let summary = summary.replace("{branch}", &self.origin.branch);
        let start = match (self.agent_splits, count) {
            (true, _) => strings::START_COORDINATOR.to_owned(),
            (false, 1) => strings::START_ONE.to_owned(),
            (false, _) => numbered(strings::START_MANY),
        };
        let may_start = holds(cx, ORCHESTRATION_OPERATE);
        v_flex()
            .gap_4()
            .text_sm()
            .child(
                div()
                    .text_color(muted)
                    .child(strings::ABOUT.replace("{project}", &self.origin.project_title)),
            )
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        TextareaField::new("parallel-tasks", self.text.clone())
                            .aria_label(strings::TASKS)
                            .height(px(176.))
                            .disabled(self.starting),
                    )
                    .child(
                        div().child(
                            Checkbox::new("parallel-agent-splits")
                                .label(strings::AGENT_SPLITS)
                                .text_xs()
                                .text_color(muted)
                                .checked(self.agent_splits)
                                .disabled(self.starting)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.agent_splits = *checked;
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(div().text_xs().text_color(muted).child(summary))
                    .children(
                        self.error
                            .map(|error| Alert::error("parallel-error").description(error)),
                    ),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("parallel-cancel")
                            .label(strings::CANCEL)
                            .variant(ButtonVariant::Outline)
                            .disabled(self.starting)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("parallel-start")
                            .label(start)
                            .loading(self.starting)
                            .disabled(self.starting || !may_start || text.trim().is_empty())
                            .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                    ),
            )
    }
}
