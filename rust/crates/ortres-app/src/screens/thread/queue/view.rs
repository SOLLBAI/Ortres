//! What the queue and the stash look like.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::thread_commands::QueuedAction;
use ortres_client::thread_workflows::QueuedRun;

use super::stash::snippet;
use super::state::plain_words;
use super::strings as copy;
use crate::screens::thread::composer::popup::{Edge, PopupKind, anchored, step};
use crate::screens::thread::composer::state::Composer;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, InlineButton, InlineButtonTone};

/// `QUEUE_COLLAPSED_COUNT`
const COLLAPSED: usize = 3;

impl Composer {
    pub fn draw_queue(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let info = self.info.clone();
        let runs = &info.queue.runs;
        if runs.is_empty() {
            return Empty.into_any_element();
        }
        let theme = Theme::installed(cx);
        let (sizes, text) = (theme.sizes, theme.typography.text_2xs);
        let shown = if self.queue.show_all {
            runs.len()
        } else {
            runs.len().min(COLLAPSED)
        };
        let rows: Vec<AnyElement> = runs[..shown]
            .iter()
            .enumerate()
            .map(|(index, run)| self.queued(index, runs.len(), run, cx))
            .collect();
        let more = (runs.len() > COLLAPSED).then(|| {
            let label = if self.queue.show_all {
                copy::SHOW_LESS.to_owned()
            } else {
                format!("Show all {} queued", runs.len())
            };
            InlineButton::new("queue-show-all", label)
                .tone(InlineButtonTone::Muted)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.queue.show_all = !this.queue.show_all;
                    cx.notify();
                }))
        });
        let label = match runs.len() {
            1 => "1 queued message".to_owned(),
            count => format!("{count} queued messages"),
        };
        div()
            .w_full()
            .px(sizes.workspace_gutter)
            .flex()
            .justify_center()
            .child(
                div()
                    .id("queue")
                    .role(Role::List)
                    .aria_label(label)
                    .w_full()
                    .max_w(sizes.chat_content_max_width)
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap_3()
                    .pb_4()
                    .children(rows)
                    .children(more.map(|more| div().pr_1().text_size(text).child(more))),
            )
            .into_any_element()
    }

    fn queued(
        &self,
        index: usize,
        total: usize,
        run: &QueuedRun,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes, small) = (theme.colors, theme.sizes, theme.typography.text_2xs);
        let queue = &self.info.queue;
        let run_id = &run.run_id;
        let editing = self.queue.editing.as_ref();
        let is_editing = editing.is_some_and(|editing| editing.run_id == *run_id);
        let is_busy = self.queue.busy.is_some() || !self.can_operate(cx);
        let words = plain_words(run.text().unwrap_or_default());
        let names = run.attachments().iter().filter_map(|held| {
            let name = held.get("name")?.as_str()?;
            Some(name.to_owned())
        });
        let names: Vec<String> = names.collect();
        let send = (queue.can_send(run) && !is_editing).then(|| {
            let run_id = run_id.clone();
            Button::new(format!("queue-send-{run_id}"))
                .label(copy::SEND_NOW)
                .icon(IconName::ArrowUp)
                .size(ButtonSize::Xs)
                .variant(ButtonVariant::GhostMuted)
                .tooltip(if queue.can_send_now {
                    copy::START_TURN
                } else if queue.promote_skips_compaction {
                    copy::SKIP_COMPACTION
                } else {
                    copy::SEND_INTO_TURN
                })
                .disabled(is_busy)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.send_queued(&run_id, window, cx);
                }))
        });
        let actions = div().flex().items_center().gap_1().children(send);
        let actions = if is_editing {
            actions
                .child(
                    div()
                        .px_1()
                        .text_size(small)
                        .text_color(colors.foreground)
                        .child(copy::EDITING),
                )
                .child(
                    Button::new("queue-cancel-edit")
                        .label(copy::CANCEL)
                        .aria_label(copy::CANCEL_EDIT)
                        .size(ButtonSize::Xs)
                        .variant(ButtonVariant::Ghost)
                        .on_click(cx.listener(|this, _, window, cx| this.cancel_edit(window, cx))),
                )
        } else {
            let (edited, removed) = (run_id.clone(), run_id.clone());
            let can_edit = self.can_edit_queued() && run.message.is_some() && !run.is_from_guest();
            actions
                .child(
                    IconButton::new(format!("queue-edit-{run_id}"), IconName::Pencil)
                        .label(copy::EDIT)
                        .tooltip(copy::EDIT_TIP)
                        .size(ButtonSize::IconXs)
                        .variant(ButtonVariant::GhostMuted)
                        .disabled(!can_edit || is_busy)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.edit_queued(&edited, window, cx);
                        })),
                )
                .child(
                    IconButton::new(format!("queue-remove-{run_id}"), IconName::X)
                        .label(copy::REMOVE)
                        .tooltip(copy::REMOVE_TIP)
                        .size(ButtonSize::IconXs)
                        .variant(ButtonVariant::GhostMuted)
                        .disabled(is_busy)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let action = QueuedAction::Cancel;
                            this.act_on_queued(&removed, action, copy::REMOVE_FAILED, window, cx);
                        })),
                )
        };
        div()
            .id(SharedString::from(format!("queued-{run_id}")))
            .role(Role::ListItem)
            .aria_label(format!("Queued message {} of {total}, not sent", index + 1))
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .items_end()
            .gap_1()
            .child(
                div()
                    .max_w(relative(0.8))
                    .px_3()
                    .py_2()
                    .rounded(sizes.radius_2xl)
                    .border_1()
                    .border_dashed()
                    .border_color(if is_editing {
                        colors.ring
                    } else {
                        colors.border
                    })
                    .bg(colors.message_surface.opacity(0.6))
                    .text_color(colors.message_foreground)
                    .text_sm()
                    .when(!words.is_empty(), |bubble| {
                        bubble.child(div().line_clamp(3).child(words))
                    })
                    .children(names.into_iter().map(|name| {
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(small)
                            .text_color(colors.secondary_label)
                            .child(Icon::new(IconName::Paperclip).xsmall())
                            .child(div().min_w_0().truncate().child(name))
                    })),
            )
            .child(actions)
            .into_any_element()
    }

    /// The bookmark beside the send button, with the prompts that are set aside.
    pub fn draw_stash(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let count = self.queue.stash.len();
        let popup = self
            .popup_is(&PopupKind::Stash)
            .then(|| self.stash_list(cx));
        if count == 0 && popup.is_none() {
            return None;
        }
        let button = Button::new("composer-stash")
            .label(count.to_string())
            .icon(IconName::Bookmark)
            .aria_label(format!("Stashed prompts: {count}. Open stash."))
            .tooltip(copy::STASH)
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Ghost)
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_popup(PopupKind::Stash, None, window, cx);
            }));
        Some(anchored(button, Edge::Right, popup).into_any_element())
    }

    fn stash_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes, small) = (theme.colors, theme.sizes, theme.typography.text_2xs);
        let highlighted = self.popup.as_ref().map_or(0, |popup| popup.highlighted);
        let count = self.queue.stash.len();
        let rows = self.queue.stash.iter().enumerate().map(|(index, entry)| {
            div()
                .id(("stashed", entry.id as usize))
                .role(Role::ListItem)
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .pl_2()
                .rounded(sizes.radius_sm)
                .when(index == highlighted, |row| row.bg(colors.accent))
                .hover(|row| row.bg(colors.accent))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.restore_stashed(index, window, cx);
                }))
                .child(
                    Icon::new(IconName::FileText)
                        .small()
                        .text_color(colors.icon_muted),
                )
                .child(div().flex_1().min_w_0().truncate().child(snippet(entry)))
                .child(
                    IconButton::new(format!("stash-delete-{}", entry.id), IconName::X)
                        .label(copy::DELETE_STASHED)
                        .tooltip(copy::DELETE_STASHED)
                        .size(ButtonSize::IconXs)
                        .variant(ButtonVariant::GhostMuted)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.delete_stashed(index, window, cx);
                        })),
                )
        });
        let rows: Vec<_> = rows.collect();
        let is_empty = rows.is_empty();
        self.popup_surface("stash", cx)
            .role(Role::List)
            .aria_label("Stashed prompts")
            .w(px(360.))
            .max_h(px(280.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .text_sm()
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                cx.stop_propagation();
                match event.keystroke.key.as_str() {
                    "escape" => this.close_popup(window, cx),
                    "enter" => this.restore_stashed(highlighted, window, cx),
                    "backspace" if event.keystroke.modifiers.secondary(cx) => {
                        this.delete_stashed(highlighted, window, cx);
                    }
                    _ => {
                        if let Some(next) = step(event, highlighted, count)
                            && let Some(popup) = &mut this.popup
                        {
                            popup.highlighted = next;
                            cx.notify();
                        }
                    }
                }
            }))
            .child(
                div()
                    .flex_none()
                    .px_2()
                    .py_1()
                    .text_size(small)
                    .text_color(colors.muted_foreground)
                    .child(copy::STASH),
            )
            .when(is_empty, |list| {
                let words = div().px_2().py_1().text_color(colors.muted_foreground);
                let modifier = if cfg!(target_os = "macos") {
                    "⌘S"
                } else {
                    "Ctrl+S"
                };
                list.child(words.child(format!(
                    "{} Press {modifier} with a prompt in the composer to stash it.",
                    copy::STASH_EMPTY
                )))
            })
            .children(rows)
            .into_any_element()
    }
}
