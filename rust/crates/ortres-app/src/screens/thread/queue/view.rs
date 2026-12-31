//! What the queue and the stash look like.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::thread_commands::QueuedAction;
use ortres_client::thread_workflows::QueuedRun;

use super::stash::{Stash, snippet};
use super::state::plain_words;
use super::strings as copy;
use crate::screens::settings::archived::ago;
use crate::screens::thread::composer::banner::{drawer, icon};
use crate::screens::thread::composer::popup::{PopupKind, step};
use crate::screens::thread::composer::state::{Composer, now_ms};
use crate::shell::shortcuts;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, InlineButton, InlineButtonTone};

/// A queued message while it is dragged.
#[derive(Clone)]
struct DraggedMessage {
    run_id: String,
    words: SharedString,
}

impl Render for DraggedMessage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx);
        div()
            .max_w(px(320.))
            .px_3()
            .py_2()
            .rounded(theme.sizes.radius_sm)
            .border_1()
            .border_color(theme.colors.primary)
            .bg(theme.colors.background)
            .text_sm()
            .truncate()
            .child(self.words.clone())
    }
}

/// `QUEUE_VISIBLE_ROWS`; the last of them says how many more there are.
const VISIBLE: usize = 3;

impl Composer {
    pub fn draw_queue(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let info = self.info.clone();
        let runs = &info.queue.runs;
        if runs.is_empty() {
            return Empty.into_any_element();
        }
        let theme = Theme::installed(cx).clone();
        let sizes = theme.sizes;
        let has_more = runs.len() > VISIBLE;
        let shown = if has_more && !self.queue.show_all {
            VISIBLE - 1
        } else {
            runs.len()
        };
        let rows: Vec<AnyElement> = runs[..shown]
            .iter()
            .enumerate()
            .map(|(index, run)| self.queued(index, runs.len(), run, cx))
            .collect();
        let more = has_more.then(|| {
            let is_open = self.queue.show_all;
            let label = if is_open {
                copy::SHOW_LESS.to_owned()
            } else {
                format!("Show all {} queued", runs.len())
            };
            let button = InlineButton::new("queue-show-all", label)
                .tone(InlineButtonTone::Muted)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.queue.show_all = !this.queue.show_all;
                    cx.notify();
                }));
            div()
                .flex()
                .items_center()
                .gap_1()
                .pr_1()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(button)
                .child(
                    Icon::new(IconName::ChevronDown)
                        .size(px(14.))
                        .when(is_open, |icon| icon.rotate(radians(std::f32::consts::PI))),
                )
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
                    .children(more),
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
        let actions = div()
            .flex()
            .items_center()
            .gap(px(2.))
            .pr_1()
            .text_xs()
            .text_color(colors.muted_foreground)
            .children(send);
        let actions = if is_editing {
            actions
                .child(
                    div()
                        .px_1()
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
            .when(total > 1 && !is_busy, |row| {
                let dragged = DraggedMessage {
                    run_id: run_id.clone(),
                    words: (words.lines().next().unwrap_or_default().to_owned()).into(),
                };
                let (moved, target) = (run_id.clone(), colors.accent);
                row.aria_description(copy::MOVE_HINT)
                    .tab_index(0)
                    .rounded(sizes.radius_sm)
                    .cursor_grab()
                    .focus_visible(|row| row.bg(target))
                    .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                    .drag_over::<DraggedMessage>(move |style, _, _, _| style.bg(target))
                    .on_drop(
                        cx.listener(move |this, dragged: &DraggedMessage, window, cx| {
                            this.move_queued(&dragged.run_id, index, window, cx);
                        }),
                    )
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        let to = match event.keystroke.key.as_str() {
                            "up" if event.keystroke.modifiers.alt => index.checked_sub(1),
                            "down" if event.keystroke.modifiers.alt => Some(index + 1),
                            _ => None,
                        };
                        let Some(to) = to.filter(|to| *to < total) else {
                            return;
                        };
                        cx.stop_propagation();
                        // A message moved out of the short list would take the focus along.
                        this.queue.show_all = true;
                        this.move_queued(&moved, to, window, cx);
                    }))
            })
            .child(
                div()
                    .max_w(relative(0.8))
                    .px_3()
                    .py_2()
                    .rounded(sizes.radius_2xl)
                    .border_1()
                    .border_dashed()
                    .border_color(if is_editing {
                        colors.primary.opacity(0.6)
                    } else {
                        colors.muted_foreground.opacity(0.4)
                    })
                    .text_color(if is_editing {
                        colors.foreground
                    } else {
                        colors.muted_foreground
                    })
                    .text_sm()
                    .when(!words.is_empty(), |bubble| bubble.child(words.clone()))
                    .children(names.into_iter().map(|name| {
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(small)
                            .text_color(colors.secondary_label)
                            .child(Icon::new(IconName::Paperclip).size(px(12.)))
                            .child(div().min_w_0().truncate().child(name))
                    })),
            )
            .child(actions)
            .into_any_element()
    }

    /// `ComposerStashBadge`: how many prompts are set aside, at the right above the box.
    pub fn stash_badge(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let count = cx.global::<Stash>().entries.len();
        if count == 0 {
            return None;
        }
        let colors = Theme::installed(cx).colors;
        let badge = drawer("composer-stash", cx)
            .role(Role::Button)
            .aria_label(format!("Stashed prompts: {count}. Open stash."))
            .tab_index(0)
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .text_color(colors.muted_foreground)
            .cursor_pointer()
            .hover(|badge| badge.text_color(colors.foreground))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.toggle_popup(PopupKind::Stash, None, window, cx);
            }))
            .child(icon(Some(IconName::Bookmark), cx))
            .child(div().line_height(px(24.)).child(copy::STASH))
            .child(self.stash_count(cx).pr_2());
        Some(badge.into_any_element())
    }

    /// `ComposerBanner.Count`
    fn stash_count(&self, cx: &App) -> Div {
        div()
            .font_weight(FontWeight::MEDIUM)
            .text_color(Theme::installed(cx).colors.muted_foreground)
            .child(cx.global::<Stash>().entries.len().to_string())
    }

    /// `ComposerStashMenu`: the prompts that are set aside, in place of the banners.
    pub fn draw_stash(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.popup_is(&PopupKind::Stash) {
            return None;
        }
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let highlighted = self.popup.as_ref().map_or(0, |popup| popup.highlighted);
        let entries = cx.global::<Stash>().entries.clone();
        let count = entries.len();
        let now = now_ms();
        let row = || div().w_full().min_h(px(24.)).flex().items_center().gap_1();
        let rows = entries.iter().enumerate().map(|(index, entry)| {
            let files = entry.attachments.len();
            let when = ago(now - entry.at);
            row()
                .id(("stashed", entry.id as usize))
                .role(Role::ListItem)
                .flex_none()
                .rounded(sizes.radius_sm)
                .when(index == highlighted, |row| row.bg(colors.accent))
                .hover(|row| row.bg(colors.accent))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.restore_stashed(index, window, cx);
                }))
                .child(icon(Some(IconName::FileText), cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(colors.foreground.opacity(0.8))
                        .child(snippet(entry)),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_color(colors.muted_foreground)
                        .when(files > 0, |row| {
                            row.child(Icon::new(IconName::File).size(px(12.)))
                                .child(files.to_string())
                        })
                        .child(when)
                        .child(
                            IconButton::new(format!("stash-delete-{}", entry.id), IconName::X)
                                .label(copy::DELETE_STASHED)
                                .size(ButtonSize::IconXs)
                                .variant(ButtonVariant::Ghost)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.delete_stashed(index, window, cx);
                                })),
                        ),
                )
        });
        let rows: Vec<_> = rows.collect();
        let is_empty = rows.is_empty();
        let modifier = shortcuts::label("composer.stash", cx);
        let header = row()
            .id("stash-close")
            .role(Role::Button)
            .aria_label(copy::CLOSE_STASH)
            .cursor_pointer()
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.close_popup(window, cx);
            }))
            .text_color(colors.muted_foreground)
            .child(icon(Some(IconName::Bookmark), cx))
            .child(div().flex_1().min_w_0().child(copy::STASH))
            .child(self.stash_count(cx))
            .child(Icon::new(IconName::ChevronDown).size(px(14.)).mx(px(5.)));
        let list = self
            .popup_frame(drawer("stash", cx), cx)
            .role(Role::List)
            .aria_label("Stashed prompts")
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                cx.stop_propagation();
                match event.keystroke.key.as_str() {
                    "escape" => this.close_popup(window, cx),
                    "enter" => this.restore_stashed(highlighted, window, cx),
                    "backspace" if event.keystroke.modifiers.secondary(cx) => {
                        this.delete_stashed(highlighted, window, cx);
                    }
                    key => {
                        if let Some(next) = step(key, highlighted, count)
                            && let Some(popup) = &mut this.popup
                        {
                            popup.highlighted = next;
                            cx.notify();
                        }
                    }
                }
            }))
            .child(header)
            .child(
                div()
                    .id("stash-rows")
                    .max_h(px(280.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .when(is_empty, |list| {
                        let words = div().flex_1().min_w_0().text_color(colors.muted_foreground);
                        let hint = modifier.map_or_else(String::new, |keys| {
                            format!(" Press {keys} with a prompt in the composer to stash it.")
                        });
                        let said = format!("{}{hint}", copy::STASH_EMPTY);
                        list.child(row().child(icon(None, cx)).child(words.child(said)))
                    })
                    .children(rows),
            );
        Some(list.into_any_element())
    }
}
