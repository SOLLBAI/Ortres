//! What runs on in the background, one by one, from `BackgroundWorkDetails.tsx`.

use gpui_kit::base::v_flex;
use gpui_kit::component::WindowExt as _;
use gpui_kit::*;
use ortres_client::store::{Row, ThreadState};
use ortres_shared::agent_awareness::background_work_holds_completion;
use serde_json::Value;

use super::activity::kind_label;
use super::strings as copy;
use crate::screens::thread::composer::state::Composer;
use crate::theme::Theme;
use crate::ui::dialog::open_with_content;
use crate::ui::{Button, ButtonSize, ButtonVariant};

/// The turn item of a task: the one it names, or the one with its provider's id.
fn item_of<'a>(shown: Option<&'a ThreadState>, task: &Value) -> Option<&'a Row> {
    let items = &shown?.projection.as_ref()?.turn_items;
    let named = task["itemId"].as_str();
    items.iter().rev().find(|item| match named {
        Some(id) => item.id() == id,
        None => {
            let native = item.get("nativeItemRef");
            let native = native.and_then(|held| held["nativeId"].as_str());
            let own = native.filter(|id| !id.is_empty()).unwrap_or(item.id());
            task["taskId"].as_str() == Some(own)
        }
    })
}

impl Composer {
    pub(super) fn open_work_details(window: &mut Window, composer: Entity<Self>, cx: &mut App) {
        open_with_content(window, cx, move |dialog, _, cx| {
            let body = composer.read(cx).work_details(&composer, cx);
            dialog.title(copy::BACKGROUND_WORK).w(px(560.)).child(body)
        });
    }

    fn work_details(&self, composer: &Entity<Self>, cx: &App) -> Stateful<Div> {
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let thread = self.thread_shell();
        let tasks = thread
            .as_ref()
            .and_then(|thread| thread.get("pendingBackgroundTasks")?.as_array())
            .map_or(&[][..], Vec::as_slice);
        let sections = tasks.iter().enumerate().map(|(index, task)| {
            let item = item_of(self.seen.as_deref(), task);
            let command = task["command"].as_str().or_else(|| {
                let item = item.filter(|item| item.str("type") == Some("command_execution"))?;
                item.str("input")
            });
            let description = task["description"].as_str().map(str::trim);
            let title = match description.filter(|words| !words.is_empty()) {
                Some(words) if Some(words) != command.map(str::trim) => words.to_owned(),
                _ if command.is_some() => copy::COMMAND.to_owned(),
                _ => kind_label(task),
            };
            let status = if background_work_holds_completion(std::slice::from_ref(task)) {
                copy::WAITING
            } else {
                copy::RUNNING
            };
            let child = task["childThreadId"]
                .as_str()
                .filter(|_| task["kind"] == "subagent")
                .map(str::to_owned);
            let composer = composer.clone();
            let open = child.map(|child| {
                Button::new(format!("work-open-{index}"))
                    .label(copy::OPEN_SUBAGENT)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        composer.update(cx, |this, cx| this.open_child(&child, cx));
                    })
            });
            v_flex()
                .gap_2()
                .text_sm()
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .justify_between()
                        .gap_3()
                        .child(div().font_weight(FontWeight::MEDIUM).child(title))
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .child(status),
                        ),
                )
                .children(command.map(|command| {
                    div()
                        .p_3()
                        .rounded(sizes.radius_md)
                        .border_1()
                        .border_color(colors.border)
                        .text_xs()
                        .font_family(theme.typography.code_font_family.clone())
                        .child(command.to_owned())
                }))
                .children(open.map(|open| div().flex().child(open)))
        });
        v_flex()
            .id("background-work-details")
            .max_h(px(420.))
            .overflow_y_scroll()
            .gap_5()
            .children(sections)
    }
}
