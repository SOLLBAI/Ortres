//! The tasks of an agent that is in no team (`TasksPanel` in `AgentsWorkspacePage.tsx`).

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::strings as s;
use crate::screens::agents::workspace::Workspace;
use crate::screens::agents::workspace::document::{agent, list, number, text};
use crate::theme::Theme;

const COLUMNS: [(&str, &str); 4] = [
    ("queued", s::QUEUED),
    ("running", s::IN_PROGRESS),
    ("completed", s::COMPLETED),
    ("failed", s::FAILED),
];

pub struct AgentTasks {
    workspace: Entity<Workspace>,
    agent: String,
    _workspace: Subscription,
}

impl AgentTasks {
    pub fn new(workspace: Entity<Workspace>, agent: String, cx: &mut Context<Self>) -> Self {
        let follow = cx.observe(&workspace, |_, _, cx| cx.notify());
        Self {
            workspace,
            agent,
            _workspace: follow,
        }
    }
}

impl Render for AgentTasks {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let colors = &theme.colors;
        let doc = self.workspace.read(cx).doc();
        let tasks: Vec<&Value> = list(doc, "tasks")
            .iter()
            .filter(|task| text(task, "agentId") == self.agent)
            .collect();
        if tasks.is_empty() {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .p_8()
                .child(
                    Icon::new(IconName::ListChecks)
                        .size(px(28.))
                        .text_color(colors.muted_foreground),
                )
                .child(
                    div()
                        .mt_2()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .child(s::NO_TASKS),
                )
                .child(
                    div()
                        .mt_1()
                        .text_size(theme.typography.text_3xs)
                        .text_color(colors.muted_foreground)
                        .child(s::NO_TASKS_DETAIL),
                )
                .into_any_element();
        }
        let name = agent(doc, &self.agent)
            .map_or(self.agent.as_str(), |agent| text(agent, "name"))
            .to_owned();
        let columns = COLUMNS.map(|(status, label)| {
            let tasks: Vec<&&Value> = tasks
                .iter()
                .filter(|task| text(task, "status") == status)
                .collect();
            div()
                .rounded(theme.sizes.radius_xl)
                .border_1()
                .border_color(colors.border)
                .bg(colors.card.opacity(0.4))
                .p_2()
                .child(
                    div()
                        .mb_2()
                        .px_1()
                        .flex()
                        .justify_between()
                        .text_size(theme.typography.text_3xs)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.muted_foreground)
                        .child(label)
                        .child(tasks.len().to_string()),
                )
                .when(tasks.is_empty(), |this| {
                    this.child(
                        div()
                            .px_1()
                            .py_3()
                            .text_center()
                            .text_size(theme.typography.text_4xs)
                            .text_color(colors.muted_foreground)
                            .child(s::NOTHING_HERE),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .children(tasks.into_iter().map(|task| draw_task(task, &name, &theme))),
                )
        });
        let narrow = window.viewport_size().width < px(768.);
        div()
            .id("agent-tasks")
            .size_full()
            .overflow_y_scroll()
            .p_3()
            .child(
                div()
                    .grid()
                    .grid_cols(if narrow { 1 } else { 2 })
                    .gap_3()
                    .children(columns),
            )
            .into_any_element()
    }
}

fn draw_task(task: &Value, name: &str, theme: &Theme) -> Div {
    let colors = &theme.colors;
    let share = (number(task, "progress") / 100.).clamp(0., 1.) as f32;
    div()
        .rounded(theme.sizes.radius_lg)
        .border_1()
        .border_color(colors.border)
        .bg(colors.background)
        .p_2()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .child(text(task, "title").to_owned()),
        )
        .child(
            div()
                .mt(px(2.))
                .text_size(theme.typography.text_4xs)
                .text_color(colors.muted_foreground)
                .child(name.to_owned()),
        )
        .child(
            div()
                .mt(px(6.))
                .h(px(4.))
                .overflow_hidden()
                .rounded_full()
                .bg(colors.muted)
                .child(
                    div()
                        .h_full()
                        .rounded_full()
                        .bg(colors.primary)
                        .w(relative(share)),
                ),
        )
}
