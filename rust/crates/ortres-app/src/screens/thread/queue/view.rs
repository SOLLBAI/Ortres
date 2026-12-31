//! What the queue and the stash look like.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::store::Row;
use ortres_client::thread_commands::QueuedAction;
use ortres_client::thread_workflows::{QueuedRun, ThreadQueue};
use ortres_shared::composer_trigger::is_slash_command;
use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::js_trim;
use serde_json::Value;

use super::stash::{Stash, snippet};
use super::state::plain_words;
use super::strings as copy;
use crate::live::{self, Live};
use crate::screens::settings::archived::ago;
use crate::screens::thread::composer::banner::{drawer, icon};
use crate::screens::thread::composer::popup::{PopupKind, step};
use crate::screens::thread::composer::state::{BoxId, Composer, now_ms};
use crate::screens::thread::timeline::clock::Clock;
use crate::screens::thread::timeline::images::{Picture, attachment_bytes, format};
use crate::screens::thread::timeline::rows::{Author, author};
use crate::screens::thread::timeline::strings as timeline;
use crate::shell::shortcuts::{self, ShortcutContext};
use crate::theme::Theme;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, IconButton, InlineButton, InlineButtonTone, Tooltip,
};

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

/// The id and name of an attachment that is a picture.
fn picture_of(held: &Value) -> Option<(String, String)> {
    let text = |key: &str| held.get(key).and_then(Value::as_str).unwrap_or_default();
    let is_picture = text("type") == "image" || text("mimeType").starts_with("image/");
    is_picture.then(|| (text("id").to_owned(), text("name").to_owned()))
}

/// The frame of a picture on a queued message.
fn thumbnail(cx: &App) -> Div {
    let colors = Theme::installed(cx).colors;
    div()
        .flex_none()
        .size(px(32.))
        .rounded(Theme::installed(cx).sizes.radius_md)
        .overflow_hidden()
        .border_1()
        .border_color(colors.border.opacity(0.7))
        .bg(colors.background)
}

fn group_of(run_id: &str) -> SharedString {
    format!("queued-{run_id}").into()
}

/// The keys of `command` as they are where it applies.
fn shortcut(command: &str, in_composer: bool, cx: &mut App) -> Option<String> {
    let context = ShortcutContext {
        composer_focus: in_composer,
        ..ShortcutContext::default()
    };
    shortcuts::keymap(cx).label(command, context, cfg!(target_os = "macos"))
}

/// Larger pictures show no thumbnail.
const MOST_BYTES: usize = 32 * 1024 * 1024;

/// `QUEUE_VISIBLE_ROWS`; the last of them says how many more there are.
const VISIBLE: usize = 3;

impl Composer {
    pub fn draw_queue(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let info = self.info.clone();
        let runs = &info.queue.runs;
        let saving = self.saving(&info.queue, cx);
        let count = runs.len() + usize::from(saving.is_some());
        if count == 0 {
            return Empty.into_any_element();
        }
        let theme = Theme::installed(cx).clone();
        let sizes = theme.sizes;
        let has_more = count > VISIBLE;
        let shown = if has_more && !self.queue.show_all {
            VISIBLE - 1
        } else {
            count
        };
        let mut rows: Vec<AnyElement> = runs
            .iter()
            .take(shown)
            .enumerate()
            .map(|(index, run)| self.queued(index, count, run, cx))
            .collect();
        if let Some(saving) = saving.filter(|_| shown > runs.len()) {
            rows.push(saving);
        }
        let more = has_more.then(|| {
            let is_open = self.queue.show_all;
            let label = if is_open {
                copy::SHOW_LESS.to_owned()
            } else {
                format!("Show all {count} queued")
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
        let label = match count {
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
                    .gap_2()
                    .pb_4()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .items_end()
                            .gap_3()
                            .children(rows),
                    )
                    .children(more),
            )
            .into_any_element()
    }

    fn queued(
        &mut self,
        index: usize,
        total: usize,
        run: &QueuedRun,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes, small) = (theme.colors, theme.sizes, theme.typography.text_2xs);
        let info = self.info.clone();
        let queue = &info.queue;
        let run_id = &run.run_id;
        let editing = self.queue.editing.as_ref();
        let is_editing = editing.is_some_and(|editing| editing.run_id == *run_id);
        let is_busy = self.queue.busy.is_some() || !self.can_operate(cx);
        let words = plain_words(run.text().unwrap_or_default());
        let pictures: Vec<(String, String)> =
            run.attachments().iter().filter_map(picture_of).collect();
        let thumbnails = self.thumbnails(&pictures, cx);
        let message = run.message.as_ref();
        let by = message.map(author);
        let fold = match &by {
            Some(Author::Agent(sender)) => {
                let title = sender.as_deref().and_then(|id| self.thread_title(id));
                let title = title.unwrap_or(timeline::AGENT).to_owned();
                Some((IconName::MessagesSquare, title))
            }
            Some(Author::Automation) => {
                Some((IconName::CalendarClock, timeline::AUTOMATION.to_owned()))
            }
            _ => None,
        };
        let above = match &by {
            Some(Author::Ortres) => Some(timeline::SENT_BY_ORTRES.to_owned()),
            Some(Author::Guest(name)) => Some(timeline::guest(name)),
            _ => None,
        };
        let is_guest = matches!(by, Some(Author::Guest(_)));
        let goal = words.trim_start().strip_prefix("/goal");
        let is_goal =
            goal.is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace));
        let send_tip = if queue.can_send_now {
            copy::START_TURN
        } else if queue.promote_skips_compaction {
            copy::SKIP_COMPACTION
        } else if is_slash_command(&words) && !is_goal {
            copy::MOVE_TO_FRONT
        } else {
            copy::SEND_INTO_TURN
        };
        // The keys act on the first message to send and on the last to edit.
        let steer = (index == 0).then(|| shortcut("thread.steerQueuedMessage", false, cx));
        let edit_keys =
            (index + 1 == total).then(|| shortcut("thread.editQueuedMessage", true, cx));
        let with = |words: &str, keys: Option<Option<String>>| match keys.flatten() {
            Some(keys) => format!("{words} ({keys})"),
            None => words.to_owned(),
        };
        let (send_tip, edit_tip) = (with(send_tip, steer), with(copy::EDIT_TIP, edit_keys));
        let send = (queue.can_send(run) && !is_editing).then(|| {
            let run_id = run_id.clone();
            Button::new(format!("queue-send-{run_id}"))
                .label(copy::SEND_NOW)
                .icon(IconName::ArrowUp)
                .size(ButtonSize::Xs)
                .variant(ButtonVariant::GhostMuted)
                .tooltip(send_tip)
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
            .children(message.map(|message| self.queued_meta(run_id, message, cx)))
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
                        .tooltip(edit_tip)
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
            .group(group_of(run_id))
            .children(above.map(|text| {
                div()
                    .mr_1()
                    .text_size(small)
                    .text_color(colors.muted_foreground.opacity(0.7))
                    .child(text)
            }))
            .child({
                let is_open = fold.is_none() || self.queue.open.contains(run_id);
                let is_folded = fold.is_some();
                let head = fold.map(|(icon, label)| {
                    let mut lines = words.lines().map(str::trim);
                    let summary = lines.find(|line| !line.is_empty()).unwrap_or_default();
                    let toggled = run_id.clone();
                    div()
                        .id(SharedString::from(format!("queued-head-{run_id}")))
                        .role(Role::Button)
                        .aria_label(label.clone())
                        .aria_expanded(is_open)
                        .tab_index(0)
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .px_3()
                        .py_2()
                        .rounded(sizes.radius_2xl)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if !this.queue.open.remove(&toggled) {
                                this.queue.open.insert(toggled.clone());
                            }
                            cx.notify();
                        }))
                        .child(
                            Icon::new(icon)
                                .size_4()
                                .flex_shrink_0()
                                .text_color(colors.muted_foreground),
                        )
                        .child(
                            div()
                                .flex_none()
                                .max_w(relative(0.5))
                                .truncate()
                                .text_color(colors.muted_foreground)
                                .child(label),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(summary.chars().take(300).collect::<String>()),
                        )
                        .child(
                            Icon::new(if is_open {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .size_3p5()
                            .flex_shrink_0()
                            .text_color(colors.muted_foreground),
                        )
                        .test_support()
                });
                let body = is_open.then(|| {
                    div()
                        .id(SharedString::from(format!("queued-body-{run_id}")))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .when(is_folded, |body| {
                            body.max_h(px(384.)).overflow_y_scroll().px_3().pb_2()
                        })
                        .children(thumbnails)
                        .when(!words.is_empty(), |body| body.child(words.clone()))
                });
                div()
                    .min_w_0()
                    .max_w(relative(0.8))
                    .flex()
                    .flex_col()
                    .rounded(sizes.radius_2xl)
                    .border_1()
                    .border_dashed()
                    .border_color(if is_editing {
                        colors.primary.opacity(0.6)
                    } else if is_guest {
                        colors.guest.opacity(0.5)
                    } else {
                        colors.muted_foreground.opacity(0.4)
                    })
                    .text_color(if is_editing {
                        colors.foreground
                    } else {
                        colors.muted_foreground
                    })
                    .text_sm()
                    .when(!is_folded, |bubble| bubble.px_3().py_2())
                    .when(is_folded && is_open, |bubble| bubble.w_full())
                    .children(head)
                    .children(body)
            })
            .child(actions)
            .into_any_element()
    }

    fn thread_title(&self, id: &str) -> Option<&str> {
        let snapshot = self.shell.as_ref()?.snapshot.as_ref()?;
        let thread = snapshot.threads.iter().find(|row| row.id() == id)?;
        thread.str("title")
    }

    /// What stands before the buttons and shows under the pointer: the way to the sender and
    /// when the message was written.
    fn queued_meta(&self, run_id: &str, message: &Row, cx: &mut Context<Self>) -> Div {
        let environment = self.environment_id().to_owned();
        let sender = match author(message) {
            Author::Agent(sender) => sender,
            _ => None,
        };
        let open = sender.map(|thread| {
            let route = format!("/{environment}/{thread}");
            InlineButton::new(format!("queued-thread-{run_id}"), timeline::OPEN_THREAD)
                .tone(InlineButtonTone::Muted)
                .on_click(move |_, _, cx| crate::shell::navigate(route.clone(), cx))
        });
        let automation = message.str("scheduledTaskId").map(|task| {
            let route =
                format!("/settings/scheduled-tasks?environmentId={environment}&taskId={task}");
            InlineButton::new(
                format!("queued-automation-{run_id}"),
                timeline::OPEN_AUTOMATION,
            )
            .tone(InlineButtonTone::Muted)
            .on_click(move |_, _, cx| crate::shell::navigate(route.clone(), cx))
        });
        let format = Live::get(cx).and_then(|live| {
            let held = live.preferences().values().get("timestampFormat")?;
            held.as_str().map(str::to_owned)
        });
        let clock = Clock::new(format.as_deref().unwrap_or_default());
        let time = message.str("createdAt").and_then(date_parse).map(|time| {
            let full: SharedString = clock.full(time).into();
            div()
                .id(SharedString::from(format!("queued-time-{run_id}")))
                .child(clock.day_aware(time, now_ms()))
                .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
        });
        div()
            .mr_1()
            .px_1()
            .flex()
            .items_center()
            .gap_2()
            .opacity(0.)
            .group_hover(group_of(run_id), |style| style.opacity(1.))
            .in_focus(|style| style.opacity(1.))
            .children(open)
            .children(automation)
            .children(time)
    }

    /// The 32px pictures over a queued message's words; a click shows them large.
    fn thumbnails(&mut self, files: &[(String, String)], cx: &mut Context<Self>) -> Option<Div> {
        if files.is_empty() {
            return None;
        }
        let mut shown = Vec::new();
        for (id, name) in files {
            let picture = self.queued_picture(id, cx);
            let (all, id) = (files.to_vec(), id.clone());
            let frame = thumbnail(cx).id(SharedString::from(format!("queued-picture-{id}")));
            shown.push(match picture {
                Picture::Ready(image) => frame
                    .role(Role::Button)
                    .aria_label(format!("Preview {name}"))
                    .cursor_pointer()
                    .child(img(image).size_full().object_fit(ObjectFit::Cover))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.view_queued_picture(&all, &id, window, cx);
                    })),
                _ => frame.aria_label(name.clone()),
            });
        }
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .children(shown),
        )
    }

    fn view_queued_picture(
        &mut self,
        files: &[(String, String)],
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut ready = Vec::new();
        let mut at = 0;
        for (file, name) in files {
            if let Some(Picture::Ready(image)) = self.queue.pictures.get(file) {
                if file == id {
                    at = ready.len();
                }
                ready.push((name.clone(), image.clone()));
            }
        }
        self.view_pictures(ready, at, window, cx);
    }

    /// The picture of an attachment, which is asked for the first time it shows.
    fn queued_picture(&mut self, id: &str, cx: &mut Context<Self>) -> Picture {
        if let Some(picture) = self.queue.pictures.get(id) {
            return picture.clone();
        }
        self.queue.pictures.insert(id.to_owned(), Picture::Loading);
        let (id, asked) = (id.to_owned(), id.to_owned());
        live::run(
            cx,
            move |data| async move { Ok(attachment_bytes(&data, &asked, MOST_BYTES).await.ok()) },
            move |this: &mut Self, file, cx| {
                let image = file.ok().flatten().and_then(|bytes| {
                    let format = format(&bytes)?;
                    Some(Arc::new(Image::from_bytes(format, bytes)))
                });
                let picture = image.map_or(Picture::Failed, Picture::Ready);
                this.queue.pictures.insert(id, picture);
                cx.notify();
            },
        );
        Picture::Loading
    }

    /// The message that was sent behind the running turn, until the server's queue has it.
    fn saving(&self, queue: &ThreadQueue, cx: &mut Context<Self>) -> Option<AnyElement> {
        let draft = self.drafts.get(&BoxId::Thread)?;
        let sending = draft.sending.as_ref().filter(|sending| sending.queued)?;
        let sent = js_trim(&sending.text);
        let is_listed = |run: &QueuedRun| js_trim(run.text().unwrap_or_default()) == sent;
        if queue.runs.iter().any(is_listed) {
            return None;
        }
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let words = plain_words(sent);
        let pictures: Vec<Div> = sending
            .attachments
            .iter()
            .filter(|held| held.is_image)
            .map(|held| {
                let picture = held.preview.clone();
                let picture = picture.map(|image| img(image).size_full());
                thumbnail(cx).children(picture.map(|image| image.object_fit(ObjectFit::Cover)))
            })
            .collect();
        let disabled = |id: &'static str, icon: IconName, label: &'static str| {
            IconButton::new(id, icon)
                .label(label)
                .size(ButtonSize::IconXs)
                .variant(ButtonVariant::GhostMuted)
                .disabled(true)
        };
        let row = div()
            .id("queued-saving")
            .role(Role::ListItem)
            .aria_label(copy::SAVING)
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .items_end()
            .gap_1()
            .child(
                div()
                    .min_w_0()
                    .max_w(relative(0.8))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded(sizes.radius_2xl)
                    .border_1()
                    .border_dashed()
                    .border_color(colors.muted_foreground.opacity(0.4))
                    .text_color(colors.muted_foreground)
                    .text_sm()
                    .when(!pictures.is_empty(), |bubble| {
                        bubble.child(div().flex().flex_wrap().gap_1().children(pictures))
                    })
                    .when(!words.is_empty(), |bubble| bubble.child(words)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .pr_1()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_1()
                            .child(Icon::new(IconName::Clock3).size(px(12.)))
                            .child(copy::SAVING),
                    )
                    .child(disabled("queue-saving-edit", IconName::Pencil, copy::EDIT))
                    .child(disabled("queue-saving-remove", IconName::X, copy::REMOVE)),
            )
            .test_support();
        Some(row.into_any_element())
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
