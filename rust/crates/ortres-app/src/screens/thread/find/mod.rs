//! Screen C13 (Chat: find in the thread and the minimap). The server searches the whole thread
//! (`orchestration.searchThread`); the timeline shows the match it answers with.

pub mod minimap;
mod strings;

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use serde_json::{Value, json};

use super::page::{ThreadContext, ThreadEvent};
use crate::live::{self, Live};
use crate::shell::shortcuts::{self, ModifierState, ShortcutContext};
use crate::theme::{Appearance, Theme};
use crate::ui::input::input_state;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, InputField, InputSize};

pub const SCREEN_ID: &str = "C13";
pub const IMPLEMENTED: bool = true;

const SEARCH_THREAD: &str = "orchestration.searchThread";
const MAX_QUERY: usize = 200;
/// How long typing rests before the server searches.
const TYPING_REST: Duration = Duration::from_millis(100);
/// How long the thread rests before the count is brought up to date.
const REFRESH_REST: Duration = Duration::from_millis(300);

/// A search to open with the thread, asked for before its page may exist.
struct Asked(Option<(String, String, Option<String>)>);

impl Global for Asked {}

/// Opens the search of `thread` on `query`, at the message `entry` when the server named one.
pub fn ask(thread: String, query: String, entry: Option<String>, cx: &mut App) {
    cx.set_global(Asked(Some((thread, query, entry))));
}

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::page::render(shell, window, cx)
}

/// The search over the messages of the thread; `None` for a new thread.
pub fn part(context: &Entity<ThreadContext>, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    context.read(cx).thread_id()?;
    let bar = cx.new(|cx| FindBar::new(Some(context.clone()), window, cx));
    Some(bar.into())
}

/// A match for the timeline to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindMatch {
    /// The turn item it is in.
    pub entry: String,
    pub query: String,
    /// Which match of the item it is, from 0.
    pub occurrence: usize,
}

/// `OrchestrationV2SearchThreadResult`
#[derive(Clone, Debug, PartialEq, Eq)]
struct Found {
    total: u64,
    index: u64,
    is_complete: bool,
    /// Its item and its place in that.
    at: Option<(String, u64)>,
}

fn read_found(reply: &Value) -> Option<Found> {
    let number = |key: &str| reply.get(key).and_then(Value::as_u64);
    let at = reply.get("match").and_then(|found| {
        let entry = found.get("entryId")?.as_str()?;
        Some((entry.to_owned(), found.get("occurrence")?.as_u64()?))
    });
    Some(Found {
        total: number("totalMatches")?,
        index: number("activeIndex")?,
        is_complete: reply.get("complete") != Some(&Value::Bool(false)),
        at,
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Status {
    /// Nothing to search for.
    #[default]
    Idle,
    Searching,
    Failed,
    Found(Found),
}

impl Status {
    /// `formatThreadFindCount`, or why there is no count.
    fn label(&self) -> String {
        match self {
            Self::Idle => String::new(),
            Self::Searching => strings::SEARCHING.to_owned(),
            Self::Failed => strings::FAILED.to_owned(),
            Self::Found(found) if found.total == 0 => "0/0".to_owned(),
            Self::Found(found) => {
                let shown = found.index.min(found.total - 1) + 1;
                if found.is_complete {
                    format!("{shown}/{}", found.total)
                } else {
                    format!("{shown}/…")
                }
            }
        }
    }

    fn has_matches(&self) -> bool {
        matches!(self, Self::Found(found) if found.total > 0)
    }
}

fn request(
    thread: &str,
    query: &str,
    is_dark: bool,
    start: Option<&(String, u64)>,
    offset: i64,
) -> Value {
    let mut request = json!({
        "threadId": thread,
        "query": query,
        "theme": if is_dark { "dark" } else { "light" },
    });
    if let Some((entry, occurrence)) = start {
        request["start"] = json!({"entryId": entry, "occurrence": occurrence});
        request["offset"] = offset.into();
    }
    request
}

/// The matches step for the platform's `G` chord: `mod+G` forward and `mod+Shift+G` back, only
/// while the find bar is open. Modifiers are the raw keystroke flags so the rule is testable.
fn key_step(
    key: &str,
    control: bool,
    alt: bool,
    shift: bool,
    platform: bool,
    is_mac: bool,
    is_open: bool,
) -> Option<i64> {
    if !is_open || key != "g" || alt {
        return None;
    }
    let primary = if is_mac {
        platform && !control
    } else {
        control && !platform
    };
    primary.then_some(if shift { -1 } else { 1 })
}

pub struct FindBar {
    context: Option<Entity<ThreadContext>>,
    input: Entity<InputState>,
    is_open: bool,
    status: Status,
    /// The match shown last, which steps and refreshes start from.
    at: Option<(String, u64)>,
    /// Counts requests, so that an answer to an older one is dropped.
    asked: u64,
    wait: Option<Task<()>>,
    /// The messages that the count is of.
    searched: Option<usize>,
    _subscriptions: Vec<Subscription>,
}

impl FindBar {
    fn new(
        context: Option<Entity<ThreadContext>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = input_state(window, cx, strings::FIND);
        let view = cx.weak_entity();
        let step_keys = cx.intercept_keystrokes(move |event, _window, cx| {
            let consumed = view
                .update(cx, |this, cx| {
                    let keys = &event.keystroke;
                    let held = keys.modifiers;
                    let is_mac = cfg!(target_os = "macos");
                    key_step(
                        &keys.key,
                        held.control,
                        held.alt,
                        held.shift,
                        held.platform,
                        is_mac,
                        this.is_open,
                    )
                    .map_or(false, |by| {
                        this.step(by, cx);
                        true
                    })
                })
                .unwrap_or(false);
            if consumed {
                cx.stop_propagation();
            }
        });
        let mut subscriptions = vec![
            step_keys,
            cx.subscribe_in(&input, window, |this, _, event, _, cx| match event {
                InputEvent::Change => this.search_soon(TYPING_REST, cx),
                InputEvent::PressEnter { shift, .. } => this.step(if *shift { -1 } else { 1 }, cx),
                _ => {}
            }),
            cx.observe_keystrokes(|this, event, window, cx| {
                let keys = &event.keystroke;
                let held = keys.modifiers;
                let modifiers = ModifierState {
                    control: held.control,
                    alt: held.alt,
                    shift: held.shift,
                    platform: held.platform,
                };
                let keymap = shortcuts::keymap(cx);
                let context = ShortcutContext::default();
                let is_mac = cfg!(target_os = "macos");
                let command = keymap.command_for(&keys.key, modifiers, context, is_mac);
                if command == Some("chat.find") {
                    this.open(window, cx);
                } else if keys.key == "escape" && this.is_open && this.has_focus(window, cx) {
                    this.close(cx);
                }
            }),
        ];
        if let Some(context) = &context {
            subscriptions.push(
                cx.subscribe_in(context, window, |this, _, event, window, cx| {
                    if *event == ThreadEvent::Find {
                        this.open(window, cx);
                    }
                }),
            );
            subscriptions.push(cx.observe(context, |this, _, cx| this.refresh(cx)));
            subscriptions.push(cx.observe_global_in::<Asked>(window, Self::take_asked));
            cx.defer_in(window, Self::take_asked);
        }
        Self {
            context,
            input,
            is_open: false,
            status: Status::Idle,
            at: None,
            asked: 0,
            wait: None,
            searched: None,
            _subscriptions: subscriptions,
        }
    }

    /// Runs the search asked for with [`ask`], if it is for this thread.
    fn take_asked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let thread = self
            .context
            .as_ref()
            .and_then(|context| context.read(cx).thread_id().map(str::to_owned));
        let is_ours = cx
            .try_global::<Asked>()
            .and_then(|asked| asked.0.as_ref())
            .is_some_and(|(asked, ..)| Some(asked) == thread.as_ref());
        if !is_ours {
            return;
        }
        let Some((_, query, entry)) = cx.global_mut::<Asked>().0.take() else {
            return;
        };
        self.open(window, cx);
        self.input
            .update(cx, |input, cx| input.set_value(query, window, cx));
        // After the input has reported the change, which would drop the place to start at.
        cx.defer_in(window, move |this, _, cx| {
            this.wait = None;
            this.at = entry.map(|entry| (entry, 0));
            this.status = Status::Searching;
            this.search(0, true, cx);
            cx.notify();
        });
    }

    /// The open bar with a count, for pictures.
    pub fn recorded(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut bar = Self::new(None, window, cx);
        bar.input
            .update(cx, |input, cx| input.set_value("cache", window, cx));
        bar.is_open = true;
        bar.status = Status::Found(Found {
            total: 6,
            index: 1,
            is_complete: true,
            at: None,
        });
        bar
    }

    fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.input
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
    }

    fn query(&self, cx: &App) -> String {
        let value = self.input.read(cx).value();
        value.trim().chars().take(MAX_QUERY).collect()
    }

    /// The version of the messages, which changes with them.
    fn messages(&self, cx: &App) -> Option<usize> {
        let state = self.context.as_ref()?.read(cx).timeline()?.state();
        let items = &state.projection.as_ref()?.visible_turn_items;
        Some(std::sync::Arc::as_ptr(items) as usize)
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = Live::get(cx).and_then(Live::server_config);
        let is_offered =
            config.is_some_and(|config| config.get("threadFind") == Some(&Value::Bool(true)));
        if !is_offered {
            return;
        }
        self.input.update(cx, |input, cx| {
            input.focus(window, cx);
        });
        if !self.is_open {
            self.is_open = true;
            self.tell_open(cx);
            self.search_soon(Duration::ZERO, cx);
        }
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.is_open = false;
        self.asked += 1;
        self.wait = None;
        self.at = None;
        self.status = Status::Idle;
        self.show(None, cx);
        self.tell_open(cx);
        cx.notify();
    }

    /// The timeline keeps the loaded rows while the search is open.
    fn tell_open(&self, cx: &mut Context<Self>) {
        let is_open = self.is_open;
        if let Some(context) = &self.context {
            context.update(cx, |_, cx| cx.emit(ThreadEvent::Finding(is_open)));
        }
    }

    fn show(&self, found: Option<FindMatch>, cx: &mut Context<Self>) {
        if let Some(context) = &self.context {
            context.update(cx, |_, cx| cx.emit(ThreadEvent::Match(found)));
        }
    }

    fn search_soon(&mut self, rest: Duration, cx: &mut Context<Self>) {
        if !self.is_open {
            return;
        }
        self.at = None;
        self.asked += 1;
        if self.query(cx).is_empty() {
            self.wait = None;
            self.status = Status::Idle;
            self.show(None, cx);
        } else {
            self.status = Status::Searching;
            self.search_after(rest, true, cx);
        }
        cx.notify();
    }

    fn search_after(&mut self, rest: Duration, reveals: bool, cx: &mut Context<Self>) {
        self.wait = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(rest).await;
            let _ = this.update(cx, |this, cx| this.search(0, reveals, cx));
        }));
    }

    /// Counts again after the messages changed, without moving the reader.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let is_shown = self.is_open && matches!(self.status, Status::Found(_));
        if is_shown && self.messages(cx) != self.searched {
            self.searched = self.messages(cx);
            self.search_after(REFRESH_REST, false, cx);
        }
    }

    fn step(&mut self, by: i64, cx: &mut Context<Self>) {
        if self.status.has_matches() {
            self.search(by, true, cx);
        }
    }

    fn search(&mut self, offset: i64, reveals: bool, cx: &mut Context<Self>) {
        let query = self.query(cx);
        let thread = self
            .context
            .as_ref()
            .and_then(|context| context.read(cx).thread_id().map(str::to_owned));
        let Some(thread) = thread.filter(|_| !query.is_empty()) else {
            return;
        };
        self.asked += 1;
        let asked = self.asked;
        self.searched = self.messages(cx);
        let is_dark = Theme::installed(cx).appearance == Appearance::Dark;
        let payload = request(&thread, &query, is_dark, self.at.as_ref(), offset);
        live::call(cx, SEARCH_THREAD, payload, move |this, reply, cx| {
            if this.asked != asked {
                return;
            }
            match reply.ok().as_ref().and_then(read_found) {
                Some(found) => {
                    let moved = found.at != this.at;
                    this.at.clone_from(&found.at);
                    if reveals || (moved && found.at.is_none()) {
                        let shown = found.at.clone().map(|(entry, occurrence)| FindMatch {
                            entry,
                            query,
                            occurrence: occurrence as usize,
                        });
                        this.show(shown, cx);
                    }
                    this.status = Status::Found(found);
                }
                None => this.status = Status::Failed,
            }
            cx.notify();
        });
    }
}

impl Render for FindBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_open {
            return div().into_any_element();
        }
        let theme = Theme::installed(cx).clone();
        let has_none = matches!(&self.status, Status::Found(found) if found.total == 0);
        let count_color = if has_none || self.status == Status::Failed {
            theme.colors.destructive
        } else {
            theme.colors.muted_foreground
        };
        let can_step = self.status.has_matches();
        let step = |id: &'static str, icon: IconName, label: &'static str, by: i64| {
            IconButton::new(id, icon)
                .label(label)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconXs)
                .disabled(!can_step)
                .on_click(cx.listener(move |this, _, _, cx| this.step(by, cx)))
        };
        let previous = step("find-previous", IconName::ChevronUp, strings::PREVIOUS, -1);
        let next = step("find-next", IconName::ChevronDown, strings::NEXT, 1);
        let retry = (self.status == Status::Failed).then(|| {
            Button::new("find-retry")
                .label(strings::RETRY)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Xs)
                .on_click(cx.listener(|this, _, _, cx| this.search_soon(Duration::ZERO, cx)))
        });
        let close = IconButton::new("find-close", IconName::X)
            .label(strings::CLOSE)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::IconXs)
            .on_click(cx.listener(|this, _, _, cx| this.close(cx)));
        div()
            .id("thread-find")
            .role(Role::Search)
            .aria_label(strings::FIND)
            .absolute()
            .top_3()
            .right_3()
            .w(theme.sizes.thread_details_panel_width)
            .max_w(relative(0.95))
            .occlude()
            .p_0p5()
            .pr_1()
            .flex()
            .items_center()
            .gap_0p5()
            .rounded(theme.sizes.radius_2xl)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.popover)
            .text_color(theme.colors.popover_foreground)
            .shadow_md()
            .child(
                div().flex_1().min_w_0().child(
                    InputField::new("find-query", self.input.clone())
                        .size(InputSize::Compact)
                        .borderless()
                        .aria_label(strings::FIND),
                ),
            )
            .child(
                div()
                    .min_w_10()
                    .flex_shrink_0()
                    .text_center()
                    .text_xs()
                    .text_color(count_color)
                    .child(self.status.label()),
            )
            .children(retry)
            .child(previous)
            .child(next)
            .child(close)
            .into_any_element()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn found(total: u64, index: u64, is_complete: bool) -> Status {
        Status::Found(Found {
            total,
            index,
            is_complete,
            at: None,
        })
    }

    #[test]
    fn counts_as_the_web_app_does() {
        assert_eq!(found(0, 0, true).label(), "0/0");
        assert_eq!(found(6, 1, true).label(), "2/6");
        assert_eq!(found(6, 9, true).label(), "6/6");
        assert_eq!(found(6, 0, false).label(), "1/…");
        assert_eq!(Status::Searching.label(), "Searching…");
        assert!(!found(0, 0, true).has_matches());
    }

    #[test]
    fn reads_the_answer_of_the_server() {
        let reply = json!({"snapshotSequence": 4, "totalMatches": 3, "activeIndex": 2,
            "match": {"entryId": "a1", "runId": null, "occurrence": 1}});
        let read = read_found(&reply).unwrap();
        assert_eq!((read.total, read.index, read.is_complete), (3, 2, true));
        assert_eq!(read.at, Some(("a1".into(), 1)));
        let none = json!({"snapshotSequence": 4, "totalMatches": 0, "activeIndex": 0,
            "match": null, "complete": false});
        assert_eq!(read_found(&none).unwrap().at, None);
        assert_eq!(read_found(&json!({})), None);
    }

    #[test]
    fn steps_by_platform_g_and_shift_g_only_while_find_is_open() {
        assert_eq!(
            key_step("g", false, false, false, true, true, true),
            Some(1)
        );
        assert_eq!(
            key_step("g", false, false, true, true, true, true),
            Some(-1)
        );
        assert_eq!(
            key_step("g", true, false, false, false, false, true),
            Some(1)
        );
        assert_eq!(
            key_step("g", true, false, true, false, false, true),
            Some(-1)
        );
        assert_eq!(key_step("g", false, false, false, true, true, false), None);
        assert_eq!(key_step("g", true, false, false, false, true, true), None);
        assert_eq!(key_step("g", false, false, false, false, false, true), None);
        assert_eq!(key_step("g", false, true, false, true, true, true), None);
        assert_eq!(key_step("h", false, false, false, true, true, true), None);
    }

    #[test]
    fn a_step_starts_from_the_match_shown() {
        let first = request("t", "cache", true, None, 0);
        assert_eq!(
            first,
            json!({"threadId": "t", "query": "cache", "theme": "dark"})
        );
        let back = request("t", "cache", false, Some(&("a1".into(), 2)), -1);
        assert_eq!(back["start"], json!({"entryId": "a1", "occurrence": 2}));
        assert_eq!(
            (&back["offset"], &back["theme"]),
            (&json!(-1), &json!("light"))
        );
    }
}
