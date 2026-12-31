//! What the message box looks like, and its keys, from `ChatComposer.tsx`,
//! `ComposerPrimaryActions.tsx` and `composerCommandKey.ts`.

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{
    Enter, Escape, IndentInline, InputToken, MoveDown, MoveUp, OutdentInline, Textarea,
};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::composer_dispatch::{ActiveTurnComposerAction, ComposerDispatchMode};
use ortres_client::composer_list_continuation::{
    ComposerListEdit, list_continuation_for_enter, list_indent_for_tab, list_outdent_for_tab,
};
use serde_json::Value;

use super::draft::Notice;
use super::popup::PopupKind;
use super::state::{BoxId, Composer, preference};
use super::strings as copy;
use crate::screens::thread::attachments::ATTACH;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, Spinner, SpinnerSize, Tooltip};

const MODIFIER: &str = if cfg!(target_os = "macos") {
    "⌘"
} else {
    "Ctrl"
};

/// Whether Enter sends, for the `sendShortcut` preference.
pub(super) fn enter_sends(shortcut: Option<&str>, enter: &Enter, text: &str) -> bool {
    match shortcut {
        _ if enter.secondary => true,
        _ if enter.shift => false,
        Some("mod-enter") => false,
        Some("mod-enter-multiline") => !text.contains('\n'),
        _ => true,
    }
}

/// The round button at the end of the box.
struct Primary {
    icon: IconName,
    label: SharedString,
    tooltip: SharedString,
    is_busy: bool,
    is_disabled: bool,
}

impl Composer {
    pub fn draw_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let hero = self.thread_id().is_none().then(|| self.draw_hero(cx));
        let menu = self.draw_menu(cx);
        let banners = self.draw_banner_stack(cx);
        let notices = self.draw_notices(cx);
        let attachments = self.draw_attachments(cx);
        let input = self.draw_input(window, cx);
        let footer = self.draw_footer(cx);
        let image = self.draw_image(window, cx);
        let surface = div()
            .id("composer")
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .rounded(sizes.radius_2xl)
            .border_1()
            .border_color(colors.border)
            .bg(colors.card)
            .shadow_sm()
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.border_color(colors.ring))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.drop_files(paths.paths(), window, cx);
            }))
            .children(menu)
            .child(
                div()
                    .px_4()
                    .pt_4()
                    .pb_2()
                    .children(attachments)
                    .child(input),
            )
            .child(footer);
        div()
            .w_full()
            .px(sizes.workspace_gutter)
            .pb_4()
            .flex()
            .justify_center()
            .on_key_down(cx.listener(Self::key_down))
            .child(
                div()
                    .w_full()
                    .max_w(sizes.chat_content_max_width)
                    .flex()
                    .flex_col()
                    .children(hero)
                    .children(banners)
                    .children(notices)
                    .child(surface),
            )
            .children(image)
            .into_any_element()
    }

    fn placeholder(&self, cx: &App) -> &'static str {
        if let Some(words) = self.request_placeholder() {
            words
        } else if self.thread_id().is_none() && self.project.is_none() && self.config(cx).is_some()
        {
            copy::PLACEHOLDER_NO_PROJECT
        } else if self.lacks_provider(cx) {
            copy::PLACEHOLDER_NO_PROVIDER
        } else {
            copy::PLACEHOLDER
        }
    }

    /// Whether the server is there and has no provider that can answer.
    fn lacks_provider(&self, cx: &App) -> bool {
        self.config(cx).is_some() && !self.is_loading() && self.selection(cx).is_none()
    }

    fn draw_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let id = self.active_box();
        let placeholder = self.placeholder(cx);
        let is_disabled = self.box_is_disabled();
        let input = self.draft(&id, window, cx).input.clone();
        input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
        });
        let typography = &Theme::installed(cx).typography;
        let (size, line_height) = (typography.prompt_size, typography.line_height_prompt);
        let family = typography.interface_font_family.clone();
        let this = cx.entity().downgrade();
        let field = Textarea::new(&input)
            .appearance(false)
            .bordered(false)
            .disabled(is_disabled)
            .aria_label(copy::MESSAGE)
            .token(|context, _, _| InputToken::new(context))
            .on_paste(move |item, window, cx| {
                let taken = this.update(cx, |this, cx| this.paste(item, window, cx));
                taken.unwrap_or_default()
            });
        div()
            .w_full()
            .text_size(size)
            .line_height(relative(line_height))
            .font_family(family)
            .capture_action(cx.listener(Self::enter))
            .capture_action(cx.listener(Self::escape))
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                this.arrow(true, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                this.arrow(false, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                cx.stop_propagation();
                if this.menu.has_items() {
                    this.accept_menu(window, cx);
                } else if !this.edit_list(list_indent_for_tab, window, cx) {
                    window.focus_next(cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                cx.stop_propagation();
                if !this.edit_list(list_outdent_for_tab, window, cx) {
                    window.focus_prev(cx);
                }
            }))
            .child(field)
            .into_any_element()
    }

    fn is_composing(&self, cx: &App) -> bool {
        self.active_draft()
            .is_some_and(|draft| draft.input.read(cx).is_composing())
    }

    fn enter(&mut self, enter: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing(cx) {
            return;
        }
        if self.menu.has_items() && !enter.shift && !enter.secondary {
            cx.stop_propagation();
            self.accept_menu(window, cx);
            return;
        }
        let shortcut = preference(cx, "sendShortcut").and_then(Value::as_str);
        let text = self.active_draft().map(|draft| draft.text(cx));
        let sends = enter_sends(shortcut, enter, &text.unwrap_or_default());
        // The modifier means the other action only where Enter alone sends.
        let alternate = enter.secondary && matches!(shortcut, None | Some("enter"));
        if sends {
            cx.stop_propagation();
            self.submit(alternate, window, cx);
        } else if self.edit_list(list_continuation_for_enter, window, cx) {
            cx.stop_propagation();
        }
    }

    fn escape(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_open() {
            self.menu.dismiss();
            cx.notify();
        } else if self.queue.editing.is_some() {
            self.cancel_edit(window, cx);
        } else {
            return;
        }
        cx.stop_propagation();
    }

    fn arrow(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing(cx) {
            return;
        }
        if self.menu.is_open() {
            self.menu.move_highlight(!up);
            cx.stop_propagation();
            cx.notify();
        } else if self.recall(up, window, cx) {
            cx.stop_propagation();
        }
    }

    /// Continues or indents the list the caret is in.
    fn edit_list(
        &mut self,
        edit: fn(&str, usize) -> Option<ComposerListEdit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let id = self.active_box();
        if matches!(id, BoxId::Answer { .. }) || self.is_composing(cx) {
            return false;
        }
        let draft = self.draft(&id, window, cx);
        let range = draft.input.read(cx).selected_range();
        let Some(edit) = edit(&draft.text(cx), range.start).filter(|_| range.is_empty()) else {
            return false;
        };
        let caret = edit.cursor_after;
        draft.replace(edit.start..edit.end, &edit.replacement, caret, window, cx);
        self.edited(&id, window, cx);
        true
    }

    /// The shortcuts that work anywhere in the composer.
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &event.keystroke;
        let held = keys.modifiers;
        match keys.key.as_str() {
            "s" if held.secondary(cx) && !held.shift && !held.alt => {
                if self.can_stash(cx) {
                    self.stash(window, cx);
                } else {
                    self.toggle_popup(PopupKind::Stash, None, window, cx);
                }
            }
            "enter" if held.secondary(cx) && held.shift => {
                let first = self.info.queue.runs.first();
                if let Some(run_id) = first.map(|run| run.run_id.clone()) {
                    self.send_queued(&run_id, window, cx);
                }
            }
            "up" if held.alt && !held.secondary(cx) && !held.shift => {
                let last = self.info.queue.runs.last();
                if let Some(run_id) = last.map(|run| run.run_id.clone()) {
                    self.edit_queued(&run_id, window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// What was refused, and that the next message starts a session of its own.
    fn draw_notices(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut notices = Vec::new();
        let Some(draft) = self.active_draft() else {
            return notices;
        };
        let (notice, fresh_session) = (draft.notice.clone(), draft.fresh_session);
        if fresh_session {
            let words = Notice::info(copy::FRESH_SESSION).detail(copy::FRESH_SESSION_DETAIL);
            let keep = |this: &mut Self| {
                if let Some(draft) = this.drafts.get_mut(&BoxId::Thread) {
                    draft.fresh_session = false;
                }
            };
            notices.push(notice_row(
                "fresh-session",
                &words,
                IconName::Eraser,
                copy::FRESH_SESSION_OFF,
                keep,
                cx,
            ));
        }
        if let Some(notice) = notice {
            let icon = if notice.is_error {
                IconName::CircleAlert
            } else {
                IconName::Info
            };
            let dismiss = |this: &mut Self| {
                let id = this.active_box();
                if let Some(draft) = this.drafts.get_mut(&id) {
                    draft.notice = None;
                }
            };
            let row = notice_row("notice", &notice, icon, copy::DISMISS, dismiss, cx);
            notices.push(row);
        }
        notices
    }

    fn draw_footer(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let is_answering = matches!(self.active_box(), BoxId::Answer { .. });
        let attach = IconButton::new("composer-attach", IconName::Paperclip)
            .label(ATTACH)
            .tooltip(ATTACH)
            .size(ButtonSize::IconSm)
            .variant(ButtonVariant::GhostMuted)
            .disabled(self.box_is_disabled())
            .on_click(cx.listener(|this, _, window, cx| this.pick_files(window, cx)));
        let pickers = if is_answering {
            None
        } else if self.lacks_provider(cx) {
            let settings = Button::new("composer-provider-settings")
                .label(copy::OPEN_PROVIDER_SETTINGS)
                .tooltip(copy::NO_PROVIDER)
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Ghost)
                .on_click(|_, _, cx| crate::shell::navigate(copy::PROVIDER_SETTINGS_PATH, cx));
            Some(settings.into_any_element())
        } else {
            Some(self.draw_pickers(cx))
        };
        let stash = self.draw_stash(cx);
        let actions = self.draw_actions(cx);
        div()
            .w_full()
            .flex()
            .items_center()
            .gap_1()
            .px_2p5()
            .pb_2p5()
            .child(attach)
            .children(pickers)
            .child(div().flex_1())
            .children(stash)
            .child(actions)
            .into_any_element()
    }

    fn draw_actions(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let row = div().flex().flex_none().items_center().gap_2();
        let can_stop = self.info.active_run.is_some() && self.can_operate(cx);
        if let Some(open) = self.open_question() {
            let progress = self.progress(&open, cx);
            let label = if open.responding {
                copy::SUBMITTING_ANSWERS
            } else if !progress.is_last {
                copy::NEXT_QUESTION
            } else if open.index > 0 {
                copy::SUBMIT_ANSWERS
            } else {
                copy::SUBMIT_ANSWER
            };
            let is_disabled = !open.takes_answers()
                || !progress.can_submit()
                || !self.is_connected(cx)
                || !self.can_operate(cx);
            let previous = (open.index > 0).then(|| {
                Button::new("question-previous")
                    .label(copy::PREVIOUS)
                    .size(ButtonSize::Sm)
                    .variant(ButtonVariant::Outline)
                    .disabled(open.responding)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.previous_question(window, cx);
                    }))
            });
            let next = Button::new("question-next")
                .label(label)
                .size(ButtonSize::Sm)
                .disabled(is_disabled)
                .on_click(cx.listener(|this, _, window, cx| this.submit(false, window, cx)));
            return row
                .children(previous)
                .child(next)
                .children(can_stop.then(|| self.stop_button(cx)))
                .into_any_element();
        }
        let has_content = self
            .active_draft()
            .is_some_and(|draft| !draft.is_blank(cx) || draft.held_send.is_some());
        let is_editing = self.queue.editing.is_some();
        if can_stop && !has_content && !is_editing {
            return row.child(self.stop_button(cx)).into_any_element();
        }
        let stopping = self.stopping.is_some().then(|| self.stop_button(cx));
        let primary = self.primary(has_content, cx);
        row.child(self.primary_button(primary, cx))
            .children(stopping)
            .into_any_element()
    }

    fn primary(&self, has_content: bool, cx: &App) -> Primary {
        let is_editing = self.queue.editing.as_ref();
        let running = self.info.running;
        let queues = self.dispatch_mode(false, cx) == ComposerDispatchMode::Queue;
        let (icon, label) = if is_editing.is_some() {
            (IconName::Check, copy::UPDATE_QUEUED)
        } else if running && queues {
            (IconName::ListPlus, copy::QUEUE)
        } else if running {
            (IconName::CornerUpRight, copy::STEER)
        } else {
            (IconName::ArrowUp, copy::SUBMIT)
        };
        let draft = self.active_draft();
        let is_held = draft.is_some_and(|draft| draft.held_send.is_some());
        let is_saving = is_editing.is_some_and(|editing| editing.is_saving());
        let is_sending =
            draft.is_some_and(|draft| draft.sending.is_some()) || self.is_redirecting();
        let refusal = if !self.is_connected(cx) {
            Some(copy::DISCONNECTED)
        } else if !self.can_operate(cx) {
            Some(copy::CANNOT_CHANGE_THREADS)
        } else if self.lacks_provider(cx) {
            Some(copy::NO_PROVIDER)
        } else {
            None
        };
        let status = if is_held {
            Some(copy::SENDING_WHEN_READY)
        } else if is_saving {
            Some(copy::UPDATING_QUEUED)
        } else if is_sending {
            Some(copy::SUBMITTING)
        } else {
            refusal
        };
        let tooltip = match status {
            Some(status) => status.to_owned(),
            None if running && is_editing.is_none() && self.info.can_steer => {
                let other = match self.follow_up(cx) {
                    ActiveTurnComposerAction::Steer | ActiveTurnComposerAction::Restart => {
                        ("steer", "queue")
                    }
                    ActiveTurnComposerAction::Queue => ("queue", "steer"),
                };
                format!("Click to {}, {MODIFIER}-click to {}", other.0, other.1)
            }
            None => label.to_owned(),
        };
        let is_busy = is_held || is_saving || is_sending;
        Primary {
            icon,
            label: status.unwrap_or(label).into(),
            tooltip: tooltip.into(),
            is_busy,
            is_disabled: is_busy || refusal.is_some() || self.is_loading() || !has_content,
        }
    }

    fn primary_button(&self, primary: Primary, cx: &mut Context<Self>) -> AnyElement {
        let colors = Theme::installed(cx).colors;
        let tooltip = primary.tooltip;
        let button = div()
            .id("composer-send")
            .role(Role::Button)
            .aria_label(primary.label)
            .flex_none()
            .size(px(32.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx));
        let button = if primary.is_disabled {
            button
                .bg(colors.foreground.opacity(0.12))
                .text_color(colors.muted_foreground)
        } else {
            button
                .tab_index(0)
                .cursor_pointer()
                .bg(colors.message_action)
                .text_color(colors.message_action_foreground)
                .hover(|button| button.bg(colors.message_action_hover))
                .focus_visible(|button| button.border_2().border_color(colors.ring))
                .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                    this.submit(event.modifiers().secondary(cx), window, cx);
                }))
        };
        button
            .child(if primary.is_busy {
                Spinner::new("composer-sending")
                    .size(SpinnerSize::Sm)
                    .into_any_element()
            } else {
                Icon::new(primary.icon).small().into_any_element()
            })
            .into_any_element()
    }

    fn stop_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = Theme::installed(cx).colors;
        let is_pending = self.stopping.is_some();
        let (label, tooltip) = if is_pending {
            (copy::STOPPING, copy::STOPPING_TIP)
        } else {
            (copy::STOP, copy::INTERRUPT)
        };
        div()
            .id("composer-stop")
            .role(Role::Button)
            .aria_label(label)
            .flex_none()
            .size(px(32.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(colors.destructive.opacity(0.9))
            .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
            .map(|button| {
                if is_pending {
                    button.opacity(0.64)
                } else {
                    button
                        .tab_index(0)
                        .cursor_pointer()
                        .hover(|button| button.bg(colors.destructive))
                        .focus_visible(|button| button.border_2().border_color(colors.ring))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.stop(window, cx);
                        }))
                }
            })
            .child(
                div()
                    .size(px(8.))
                    .rounded(px(1.5))
                    .bg(colors.message_action_foreground),
            )
            .into_any_element()
    }
}

fn notice_row(
    id: &'static str,
    notice: &Notice,
    icon: IconName,
    dismiss_label: &'static str,
    dismiss: fn(&mut Composer),
    cx: &mut Context<Composer>,
) -> AnyElement {
    let theme = Theme::installed(cx);
    let (colors, sizes) = (theme.colors, theme.sizes);
    let (border, background, tone) = if notice.is_error {
        (
            colors.error.opacity(0.32),
            colors.error_surface,
            colors.error_foreground,
        )
    } else {
        (colors.border, colors.card, colors.muted_foreground)
    };
    div()
        .id(id)
        .role(Role::Alert)
        .aria_label(notice.title.clone())
        .w_full()
        .mb_2()
        .px_2()
        .py_1()
        .flex()
        .items_center()
        .gap_2()
        .rounded(sizes.radius_lg)
        .border_1()
        .border_color(border)
        .bg(background)
        .text_xs()
        .text_color(colors.foreground)
        .child(Icon::new(icon).xsmall().text_color(tone))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(notice.title.clone())
                .children(
                    notice
                        .detail
                        .clone()
                        .map(|detail| div().text_color(colors.muted_foreground).child(detail)),
                ),
        )
        .child(
            IconButton::new(format!("{id}-dismiss"), IconName::X)
                .label(dismiss_label)
                .tooltip(dismiss_label)
                .size(ButtonSize::IconXs)
                .variant(ButtonVariant::GhostMuted)
                .on_click(cx.listener(move |this, _, _, cx| {
                    dismiss(this);
                    cx.notify();
                })),
        )
        .into_any_element()
}
