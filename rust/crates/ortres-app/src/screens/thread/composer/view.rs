//! What the message box looks like, and its keys, from `ChatComposer.tsx`,
//! `ComposerPrimaryActions.tsx` and `composerCommandKey.ts`.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{
    Enter, Escape, IndentInline, InputToken, MoveDown, MoveUp, OutdentInline, Textarea,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::composer_dispatch::{ActiveTurnComposerAction, ComposerDispatchMode};
use ortres_client::composer_list_continuation::{
    ComposerListEdit, list_continuation_for_enter, list_indent_for_tab, list_outdent_for_tab,
};
use serde_json::Value;

use super::banner::{self, Banner, NoticeCard, Tone};
use super::control::{self, Action, control};
use super::draft::Notice;
use super::popup::PopupKind;
use super::state::{BoxId, Composer, preference};
use super::strings as copy;
use crate::live::Live;
use crate::screens::thread::attachments::ATTACH;
use crate::screens::thread::panel::files::DraggedFile;
use crate::shell::shortcuts::{self, ModifierState, ShortcutContext};
use crate::theme::{Appearance, Theme};
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, Spinner, SpinnerSize, Tooltip};

const MODIFIER: &str = if cfg!(target_os = "macos") {
    "⌘"
} else {
    "Ctrl"
};

/// The height of the buttons that send and stop; the small one is for a question.
const LARGE: Pixels = px(32.);
const SMALL: Pixels = px(28.);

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
        if let Some(bar) = self.draw_subagent_bar(cx) {
            return bar;
        }
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let is_light = theme.appearance == Appearance::Light;
        let (fill, outline) = (banner::fill(theme), banner::outline(theme));
        let has_focus = self
            .active_draft()
            .is_some_and(|draft| draft.input.focus_handle(cx).is_focused(window));
        let border = if has_focus { colors.ring } else { outline };
        let hero = self.thread_id().is_none().then(|| self.draw_hero(cx));
        let mut banners = self.draw_banner_stack(cx);
        banners.extend(self.draw_notices(cx));
        if let Some(open) = self.open_question() {
            banners.push(self.question(&open, cx));
        }
        let badge = self.stash_badge(cx);
        let drawer = self.draw_menu(cx);
        let stash = drawer.is_none().then(|| self.draw_stash(cx)).flatten();
        // The open stash stands where the cards were and takes its own room, so that it covers
        // nothing of the queue above.
        let dock = match stash {
            Some(stash) => Some(div().mx(banner::INSET).mb(-banner::OVERLAP).child(stash)),
            None => banner::dock(banners, badge, cx),
        };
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
            .border_color(border)
            .bg(fill)
            .when(is_light, |surface| surface.shadow_sm())
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.border_color(colors.ring))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.drop_files(paths.paths(), window, cx);
            }))
            .drag_over::<DraggedFile>(move |style, _, _, _| style.border_color(colors.ring))
            .on_drop(cx.listener(|this, file: &DraggedFile, window, cx| {
                let mentions = crate::screens::thread::panel::files::dragged_mentions(&file.paths);
                this.insert(&format!("{mentions} "), window, cx);
                this.focus(window, cx);
            }))
            .child(
                // The field has a padding of its own, 10 px wide and 8 px high.
                div()
                    .px(px(6.))
                    .pt_2()
                    .min_h(px(71.))
                    .children(attachments.map(|strip| div().px(px(10.)).pt_2().child(strip)))
                    .child(input),
            )
            .child(footer)
            .test_support();
        let strip = self.draw_strip(cx);
        let place = self.draw_place(cx);
        // Cards on the box have their own glass, and then the line stands on the page.
        let is_card = place.is_some() && dock.is_none();
        let drawer = drawer.map(|drawer| {
            div()
                .absolute()
                .left(banner::INSET)
                .right(banner::INSET)
                .bottom(relative(1.))
                .mb(-banner::OVERLAP)
                .child(drawer)
        });
        div()
            .w_full()
            .px(sizes.workspace_gutter)
            .map(|lane| {
                if hero.is_some() {
                    // The room that the web leaves under the box of a new thread.
                    lane.pb_5()
                } else if strip.is_some() {
                    lane.pb_3()
                } else {
                    lane.pb_4()
                }
            })
            .flex()
            .justify_center()
            .on_key_down(cx.listener(Self::key_down))
            .child(
                div()
                    .w_full()
                    .max_w(sizes.chat_content_max_width)
                    .flex()
                    .flex_col()
                    .relative()
                    .children(hero.map(|hero| {
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom(relative(1.))
                            .child(hero)
                    }))
                    .children(dock)
                    .child(
                        div()
                            .id("composer-card")
                            .relative()
                            .rounded(sizes.radius_2xl)
                            .when(is_card, |card| card.bg(fill))
                            .children(drawer.map(|drawer| {
                                // Above the box, not above the line under it.
                                div().absolute().top_0().left_0().right_0().child(drawer)
                            }))
                            .child(surface)
                            .children(place)
                            .test_support(),
                    )
                    .children(strip),
            )
            .children(image)
            .into_any_element()
    }

    /// Whether the row under the box is the one that Settings asks for ("Composer context").
    fn keeps_strip(cx: &App) -> bool {
        let preferences = Live::get(cx).map(|live| live.preferences().values());
        preferences.is_some_and(|held| held["persistComposerContextStrip"] == true)
    }

    /// The line in the card of the box that says where a sent thread works
    /// (`ComposerWorkspaceStatus`).
    pub(super) fn draw_place(&self, cx: &App) -> Option<AnyElement> {
        let bar = self.strip.clone()?;
        if self.thread_id().is_none() || Self::keeps_strip(cx) || !bar.read(cx).knows_place(cx) {
            return None;
        }
        let line = div().id("composer-place").w_full().px_2().py(px(4.));
        Some(line.child(bar).test_support().into_any_element())
    }

    /// The row under the box; a new thread also names its permissions there.
    pub(super) fn draw_strip(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let bar = self.strip.clone()?;
        let is_new = self.thread_id().is_none();
        if !is_new && !Self::keeps_strip(cx) {
            return None;
        }
        let mode = is_new.then(|| self.mode_button(true, cx)).flatten();
        let row = div()
            .w_full()
            .flex()
            .items_center()
            .gap_1()
            .min_h_8()
            .pt_2()
            // A sent thread has one centred line there.
            .when(is_new, |row| row.pr_2());
        let row = row
            .child(div().flex_1().min_w_0().child(bar))
            .children(mode);
        Some(row.into_any_element())
    }

    fn placeholder(&self, cx: &App) -> SharedString {
        let words = if let Some(words) = self.request_placeholder() {
            words
        } else if self.thread_id().is_none() && self.project.is_none() && self.config(cx).is_some()
        {
            copy::PLACEHOLDER_NO_PROJECT
        } else if self.lacks_provider(cx) {
            copy::PLACEHOLDER_NO_PROVIDER
        } else if let Some(guess) = self.suggestion_placeholder() {
            return guess.into();
        } else {
            copy::PLACEHOLDER
        };
        words.into()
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
        // Setting it asks for another frame, which would never end.
        if input.read(cx).presentation().placeholder() != &placeholder {
            input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx);
            });
        }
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
                } else if !this.accept_suggestion(window, cx)
                    && !this.edit_list(list_indent_for_tab, window, cx)
                {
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
        if self.voice.is_busy() {
            self.cancel_voice(cx);
        } else if self.menu.is_open() {
            self.menu.dismiss();
            cx.notify();
        } else if self.queue.editing.is_some() {
            self.cancel_edit(window, cx);
        } else if !self.dismiss_suggestion(cx) {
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
        let modifiers = ModifierState {
            control: held.control,
            alt: held.alt,
            shift: held.shift,
            platform: held.platform,
        };
        let context = ShortcutContext {
            composer_focus: true,
            draft_thread_route: self.thread_id().is_none(),
            turn_running: self.info.running,
            ..ShortcutContext::default()
        };
        let is_mac = cfg!(target_os = "macos");
        let keymap = shortcuts::keymap(cx);
        match keymap.command_for(&keys.key, modifiers, context, is_mac) {
            Some("composer.stash") => {
                if self.can_stash(cx) {
                    self.stash(window, cx);
                } else {
                    self.toggle_popup(PopupKind::Stash, None, window, cx);
                }
            }
            Some("thread.steerQueuedMessage") => {
                let first = self.info.queue.runs.first();
                if let Some(run_id) = first.map(|run| run.run_id.clone()) {
                    self.send_queued(&run_id, window, cx);
                }
            }
            Some("thread.editQueuedMessage") => {
                let last = self.info.queue.runs.last();
                if let Some(run_id) = last.map(|run| run.run_id.clone()) {
                    self.edit_queued(&run_id, window, cx);
                }
            }
            // Under their default keys these are what Enter does with a modifier; here they
            // answer to any other key.
            Some("composer.sendAlternate" | "composer.sendBackground") => {
                self.submit(true, window, cx);
            }
            Some("composer.sendAndNewThread") => self.send_and_start_new(window, cx),
            None if keys.key == "v" && held.secondary(cx) && held.shift && !held.alt => {
                let text = cx.read_from_clipboard().and_then(|item| item.text());
                match text {
                    // Pasted as text however large, instead of as a file.
                    Some(text) if self.is_typing(window, cx) => self.insert(&text, window, cx),
                    _ => return,
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// What was refused, and that the next message starts a session of its own.
    fn draw_notices(&mut self, cx: &mut Context<Self>) -> Vec<Banner> {
        let mut notices = Vec::new();
        let Some(draft) = self.active_draft() else {
            return notices;
        };
        let (notice, fresh_session) = (draft.notice.clone(), draft.fresh_session);
        let reply_to = draft.reply_to.clone();
        if let Some(record) = reply_to {
            notices.push(self.reply_card(&record, cx));
        }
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
            let icon = Some(IconName::CircleAlert);
            let label = copy::OPEN_PROVIDER_SETTINGS.into();
            let settings = control("composer-provider-settings", icon, label, false, false, cx)
                .aria_label(copy::OPEN_PROVIDER_SETTINGS)
                .tooltip(|window, cx| Tooltip::new(copy::NO_PROVIDER).build(window, cx))
                .on_click(|_, _, cx| crate::shell::navigate(copy::PROVIDER_SETTINGS_PATH, cx));
            Some(settings.into_any_element())
        } else {
            Some(self.draw_pickers(cx))
        };
        let actions = self.draw_actions(cx);
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_end()
            .gap_2()
            .px_2()
            .pb(px(11.))
            .when(is_answering, |footer| footer.pt_2())
            .child(attach)
            // All the room in between, so that a long model name is cut only when that is full.
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .justify_end()
                    .children(pickers),
            )
            .children({
                self.voice.drawn = true;
                self.draw_voice(cx)
            })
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
            let next = control::action("question-next", Action::Send, SMALL, is_disabled, cx)
                .aria_label(label)
                .px_4()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .whitespace_nowrap()
                .child(label)
                .when(!is_disabled, |next| {
                    next.on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.submit(false, window, cx);
                    }))
                });
            return row
                .children(previous)
                .child(next)
                .children(can_stop.then(|| self.stop_button(SMALL, cx)))
                .into_any_element();
        }
        let has_content = self
            .active_draft()
            .is_some_and(|draft| !draft.is_blank(cx) || draft.held_send.is_some());
        let is_editing = self.queue.editing.is_some();
        if can_stop && !has_content && !is_editing {
            return row.child(self.stop_button(LARGE, cx)).into_any_element();
        }
        let stopping = self.stopping.is_some().then(|| self.stop_button(LARGE, cx));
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
            is_disabled: is_busy
                || refusal.is_some()
                || self.is_loading()
                || self.is_rewinding()
                // While voice input runs, Send waits for its words.
                || (!self.voice.takes_send() && (self.voice.is_busy() || !has_content)),
        }
    }

    fn primary_button(&self, primary: Primary, cx: &mut Context<Self>) -> AnyElement {
        let tooltip = primary.tooltip;
        // The arrow alone is drawn smaller.
        let size = if primary.icon == IconName::ArrowUp {
            px(14.)
        } else {
            px(16.)
        };
        control::action(
            "composer-send",
            Action::Send,
            LARGE,
            primary.is_disabled,
            cx,
        )
        .aria_label(primary.label)
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .when(!primary.is_disabled, |button| {
            button.on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                this.submit(event.modifiers().secondary(cx), window, cx);
            }))
        })
        .child(if primary.is_busy {
            Spinner::new("composer-sending")
                .size(SpinnerSize::Sm)
                .into_any_element()
        } else {
            Icon::new(primary.icon).size(size).into_any_element()
        })
        .test_support()
        .into_any_element()
    }

    fn stop_button(&self, size: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let colors = Theme::installed(cx).colors;
        let is_pending = self.stopping.is_some();
        let (label, tooltip) = if is_pending {
            (copy::STOPPING, copy::STOPPING_TIP)
        } else {
            (copy::STOP, copy::INTERRUPT)
        };
        control::action("composer-stop", Action::Stop, size, is_pending, cx)
            .aria_label(label)
            .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
            .when(!is_pending, |button| {
                button.on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.stop(window, cx);
                }))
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
) -> Banner {
    let button = IconButton::new(format!("{id}-dismiss"), IconName::X)
        .label(dismiss_label)
        .tooltip(dismiss_label)
        .size(ButtonSize::IconXs)
        .variant(ButtonVariant::Ghost)
        .on_click(cx.listener(move |this, _, _, cx| {
            dismiss(this);
            cx.notify();
        }));
    let card = NoticeCard {
        id,
        icon,
        tone: if notice.is_error {
            Tone::Error
        } else {
            Tone::Neutral
        },
        title: notice.title.clone(),
        description: notice.detail.clone(),
        actions: vec![button.into_any_element()],
    };
    card.banner(cx)
}
