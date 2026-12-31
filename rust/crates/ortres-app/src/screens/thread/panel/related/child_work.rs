//! What the children of an agent's own subagent did (`NativeChildWorkDialog.tsx`). The message
//! box opens it for a thread that takes no messages.

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::strings;
use crate::live;
use crate::live::commands::reason;
use crate::theme::Theme;
use crate::ui::dialog::open_with_content;
use crate::ui::{Button, ButtonSize, ButtonVariant};

pub struct ChildWork {
    thread_id: String,
    children: Option<Vec<Value>>,
    error: Option<String>,
    pending: bool,
}

/// `stepLabel`: `RUN_COMMAND` reads "Run command".
pub(super) fn step_label(kind: &str) -> String {
    let mut words = kind.to_lowercase().replace('_', " ");
    if let Some(first) = words.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    words
}

impl ChildWork {
    pub fn open(thread_id: &str, window: &mut Window, cx: &mut App) {
        let body = cx.new(|cx| {
            let mut this = Self {
                thread_id: thread_id.to_owned(),
                children: None,
                error: None,
                pending: false,
            };
            this.load(cx);
            this
        });
        open_with_content(window, cx, move |dialog, _, _| {
            dialog
                .title(strings::SUBAGENT_WORK)
                .w(px(672.))
                .child(body.clone())
        });
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.pending = true;
        cx.notify();
        let request = json!({ "threadId": self.thread_id });
        live::call(
            cx,
            "orchestration.getNativeChildWork",
            request,
            |this, answer, cx| {
                this.pending = false;
                match answer {
                    Ok(mut work) => {
                        let children = work["children"].take();
                        this.children = Some(children.as_array().cloned().unwrap_or_default());
                        this.error = None;
                    }
                    Err(error) => this.error = Some(reason(&error)),
                }
                cx.notify();
            },
        );
    }
}

fn render_step(step: &Value, theme: &Theme) -> impl IntoElement + use<> {
    let text = |key: &str| step[key].as_str().unwrap_or_default();
    let mut label = step_label(text("type"));
    if !matches!(text("status"), "" | "DONE") {
        label.push_str(&format!(" · {}", step_label(text("status"))));
    }
    let calls: Vec<String> = step["toolCalls"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|call| {
            let part = |key: &str| call[key].as_str().unwrap_or_default();
            format!("{} {}", part("name"), part("input"))
        })
        .collect();
    let code = theme.typography.code_font_family.clone();
    v_flex()
        .gap_1()
        .min_w_0()
        .text_xs()
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.colors.muted_foreground)
                .child(label),
        )
        .when(!calls.is_empty(), |item| {
            item.child(div().font_family(code.clone()).child(calls.join("\n")))
        })
        .children(step["text"].as_str().map(|text| {
            let id = step["index"].as_u64().unwrap_or_default() as usize;
            div()
                .id(("step", id))
                .max_h(px(192.))
                .overflow_y_scroll()
                .font_family(code)
                .child(text.to_owned())
        }))
}

fn render_child(index: usize, child: &Value, theme: &Theme) -> impl IntoElement + use<> {
    let muted = theme.colors.muted_foreground;
    let role = child["role"].as_str().filter(|role| !role.is_empty());
    let steps = child["steps"].as_array().map(|steps| {
        v_flex()
            .gap_2()
            .border_l_1()
            .border_color(theme.colors.border)
            .pl_3()
            .children(steps.iter().map(|step| render_step(step, theme)))
    });
    let note = |text: &'static str| div().text_xs().text_color(muted).child(text);
    v_flex()
        .id(("child", index))
        .gap_2()
        .min_w_0()
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .child(role.unwrap_or(strings::SUBAGENT).to_owned()),
        )
        .child(
            div()
                .text_color(muted)
                .child(child["prompt"].as_str().unwrap_or_default().to_owned()),
        )
        .when(child["truncated"] == Value::Bool(true), |section| {
            section.child(note(strings::EARLIER_STEPS))
        })
        .when(steps.is_none(), |section| {
            section.child(note(strings::NO_TRANSCRIPT))
        })
        .children(steps)
}

impl Render for ChildWork {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let muted = theme.colors.muted_foreground;
        let message = match (&self.error, &self.children) {
            (Some(error), _) => Some((error.clone(), theme.colors.destructive_foreground)),
            (None, None) => Some((strings::LOADING.to_owned(), muted)),
            (None, Some(children)) if children.is_empty() => {
                Some((strings::NO_CHILDREN.to_owned(), muted))
            }
            _ => None,
        };
        let children = self.children.iter().flatten().enumerate();
        let children: Vec<_> = children
            .filter(|_| message.is_none())
            .map(|(index, child)| render_child(index, child, &theme))
            .collect();
        v_flex()
            .gap_4()
            .text_sm()
            .child(div().text_color(muted).child(strings::READ_ONLY))
            .children(message.map(|(text, tone)| div().text_color(tone).child(text)))
            .child(
                v_flex()
                    .id("children")
                    .gap_4()
                    .max_h(px(480.))
                    .overflow_y_scroll()
                    .children(children),
            )
            .child(
                h_flex().justify_end().child(
                    Button::new("child-work-refresh")
                        .label(strings::REFRESH)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .disabled(self.pending)
                        .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
                ),
            )
    }
}
