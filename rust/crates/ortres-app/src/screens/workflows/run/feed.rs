//! One run told as a feed (`WorkflowRunFeed.tsx`): its header, the steps so far and what
//! happened at the step shown, with the question it asks answered in place.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::InputState;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::look::{chip, link, measure, pressable, state_word, tone_color};
use super::model::{
    self, AgentShell, Beat, Detail, Item, Line, Node, Question, Reference, RunTone, Shown, Step,
    ThreadTarget, Tone,
};
use super::pane::PaneTab;
use super::strings as copy;
use crate::live::{self, Live};
use crate::screens::thread::panel::shared::failure;
use crate::theme::Theme;
use crate::ui::markdown::{MarkdownOptions, markdown_view};
use crate::ui::{
    Alert, AlertDialog, Button, ButtonSize, ButtonVariant, InputField, InputSize, Spinner,
    SpinnerSize,
};

/// An agent that wrote a page gets a few lines of it; the rest is a click away.
const SAID_SHOWN: usize = 320;
/// Below this the step's panel sits under the timeline (`@2xl/feed`).
const SIDE_BY_SIDE: Pixels = px(672.);

/// What the page does for the feed.
#[derive(Clone, Debug, PartialEq)]
pub enum FeedEvent {
    Select(Option<String>),
    OpenThread(ThreadTarget),
    OpenReference(Reference),
}

#[derive(Clone, Debug, PartialEq)]
enum Entry {
    Header,
    Loading,
    PausedCard,
    QuestionCard(usize),
    Step(usize),
    Detail,
}

pub struct RunFeed {
    theme: Theme,
    node: Node,
    parent: Option<(String, String)>,
    detail: Option<Arc<Detail>>,
    detail_error: Option<String>,
    /// What the detail was last read for.
    read_for: Option<String>,
    /// The reader picked this step; else the panel follows the run.
    picked: Option<String>,
    shells: HashMap<String, AgentShell>,
    /// A reason typed for a question, kept while the cards around it are replaced.
    reasons: HashMap<String, Entity<InputState>>,
    said_open: HashSet<String>,
    busy: bool,
    failure: Option<(&'static str, String)>,
    confirm_cancel: bool,
    shown_tab: Option<PaneTab>,
    /// Below `md` the page shows one of the list and the run.
    pub(crate) has_back: bool,
    /// Whether the list of runs is out of sight, as `md:hidden` asks.
    narrow: bool,
    width: Pixels,
    /// Fixed for pictures and tests; else the clock of this computer.
    now: Option<i64>,
    feed: Option<model::Feed>,
    entries: Vec<Entry>,
    list: ListState,
    tick: Option<Task<()>>,
    _live: Subscription,
}

impl EventEmitter<FeedEvent> for RunFeed {}

fn now_ms() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as i64)
}

fn can(cx: &App, method: &str) -> bool {
    let data = Live::get(cx).and_then(Live::data);
    let environment = data.and_then(|data| data.environment(None).ok());
    // Without a server there is nothing to refuse; only recorded runs show then.
    environment.is_none_or(|it| it.check_permission(method, &Value::Null).is_ok())
}

impl RunFeed {
    pub fn new(
        theme: Theme,
        node: Node,
        parent: Option<(String, String)>,
        cx: &mut Context<Self>,
    ) -> Self {
        let live = cx.observe_global::<Live>(|this, cx| {
            this.follow_shells(cx);
            this.rebuild(cx);
        });
        let mut feed = Self {
            theme,
            node,
            parent,
            detail: None,
            detail_error: None,
            read_for: None,
            picked: None,
            shells: HashMap::new(),
            reasons: HashMap::new(),
            said_open: HashSet::new(),
            busy: false,
            failure: None,
            confirm_cancel: false,
            shown_tab: None,
            has_back: false,
            narrow: false,
            width: px(0.),
            now: None,
            feed: None,
            entries: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(800.)),
            tick: None,
            _live: live,
        };
        feed.follow_shells(cx);
        feed.rebuild(cx);
        feed
    }

    /// Shows recorded data as it was read at `now`.
    pub fn record(
        &mut self,
        detail: Detail,
        shells: HashMap<String, AgentShell>,
        now: i64,
        cx: &mut Context<Self>,
    ) {
        self.detail = Some(Arc::new(detail));
        self.shells = shells;
        self.now = Some(now);
        self.tick = None;
        self.rebuild(cx);
    }

    /// Takes the run as the live list has it now; `key` changes when its steps must be read again.
    pub fn follow(
        &mut self,
        node: Node,
        parent: Option<(String, String)>,
        key: String,
        cx: &mut Context<Self>,
    ) {
        let changed = self.node != node || self.parent != parent;
        self.node = node;
        self.parent = parent;
        if self.read_for.as_ref() != Some(&key) {
            self.read_for = Some(key);
            self.read(cx);
        }
        if changed {
            self.rebuild(cx);
        }
    }

    pub fn set_shown_tab(&mut self, tab: Option<PaneTab>, cx: &mut Context<Self>) {
        if self.shown_tab != tab {
            self.shown_tab = tab;
            self.changed(cx);
        }
    }

    pub fn references(&self) -> &[Reference] {
        self.detail.as_deref().map_or(&[], |it| &it.references)
    }

    pub fn has_detail(&self) -> bool {
        self.detail.is_some()
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let run = self.node.run.run_id.clone();
        live::call(
            cx,
            "workflows.get",
            json!({ "runId": run }),
            |this: &mut Self, answer, cx| {
                match answer.map(serde_json::from_value::<Detail>) {
                    Ok(Ok(detail)) => {
                        this.detail = Some(Arc::new(detail));
                        this.detail_error = None;
                    }
                    Ok(Err(error)) => this.detail_error = Some(error.to_string()),
                    Err(error) => this.detail_error = Some(failure(&error)),
                }
                this.follow_shells(cx);
                this.rebuild(cx);
            },
        );
    }

    fn follow_shells(&mut self, cx: &mut Context<Self>) {
        let Some(shell) = Live::get(cx).and_then(Live::shell) else {
            return;
        };
        let Some(snapshot) = &shell.snapshot else {
            return;
        };
        let steps = self.detail.iter().flat_map(|it| &it.steps);
        let wanted: HashSet<&str> = steps.filter_map(|it| it.thread_id.as_deref()).collect();
        let shells = snapshot
            .threads
            .iter()
            .filter(|row| wanted.contains(row.id()))
            .map(|row| (row.id().to_owned(), AgentShell::read(row.value())))
            .collect();
        self.shells = shells;
    }

    fn now(&self) -> i64 {
        self.now.unwrap_or_else(now_ms)
    }

    /// An ended run's last step can still read as running for a moment; it ran until the end.
    fn clock(&self) -> i64 {
        let ended = self.node.run.ended_at.as_deref();
        ended.map_or_else(|| self.now(), model::time_ms)
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let now = self.clock();
        let shells = &self.shells;
        let shell = |id: &str| shells.get(id).cloned();
        let steps: Option<&[Step]> = self.detail.as_deref().map(|it| it.steps.as_slice());
        let feed =
            steps.map(|steps| model::feed(&self.node, steps, self.picked.as_deref(), now, &shell));
        let paused_empty = feed
            .as_ref()
            .is_some_and(|feed| feed.items.is_empty() && self.node.run.status == "paused");
        let feed = feed.filter(|_| self.detail_error.is_none() && !paused_empty);
        let mut entries = Vec::new();
        if self.is_wide() {
            // The header and the panel stand beside the list, which holds only the timeline.
            match &feed {
                Some(feed) => entries.extend((0..feed.items.len()).map(Entry::Step)),
                None => self.without_steps(&mut entries),
            }
        } else {
            entries.push(Entry::Header);
            match &feed {
                Some(feed) => {
                    entries.extend((0..feed.items.len()).map(Entry::Step));
                    entries.push(Entry::Detail);
                }
                None => self.without_steps(&mut entries),
            }
        }
        self.feed = feed;
        let old = self.list.item_count();
        let same = (self.entries.iter().zip(&entries))
            .take_while(|(left, right)| left == right)
            .count()
            .min(old);
        if old != entries.len() || same != old {
            self.list.splice(same..old, entries.len() - same);
        }
        self.entries = entries;
        self.follow_tick(cx);
        self.changed(cx);
    }

    fn without_steps(&self, entries: &mut Vec<Entry>) {
        if self.detail_error.is_some() || self.detail.is_none() {
            entries.push(Entry::Loading);
        }
        // A question the run already asks is answerable without its step history.
        if self.node.run.status == "paused" {
            entries.push(Entry::PausedCard);
        }
        entries.extend((0..self.node.questions.len()).map(Entry::QuestionCard));
    }

    /// What a row shows changed, not how many rows there are.
    fn changed(&mut self, cx: &mut Context<Self>) {
        let count = self.list.item_count();
        self.list.remeasure_items(0..count);
        cx.notify();
    }

    fn is_wide(&self) -> bool {
        self.width >= SIDE_BY_SIDE
    }

    fn resize(&mut self, width: Pixels, cx: &mut Context<Self>) {
        let wide = self.is_wide();
        self.width = width;
        if wide != self.is_wide() {
            self.rebuild(cx);
        }
        cx.notify();
    }

    /// The times of a run under way move by the second, those of an ended one by the minute.
    fn follow_tick(&mut self, cx: &mut Context<Self>) {
        if self.now.is_some() || self.tick.is_some() {
            return;
        }
        let ended = self.node.run.ended_at.is_some();
        let wait = Duration::from_secs(if ended { 60 } else { 1 });
        self.tick = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                this.tick = None;
                this.rebuild(cx);
            });
        }));
    }

    fn pick(&mut self, key: &str, cx: &mut Context<Self>) {
        let asks = key.starts_with("question:")
            || self.feed.as_ref().is_some_and(|feed| {
                feed.items.iter().enumerate().any(|(at, item)| {
                    matches!(item, Item::Line(line) if line.key == key)
                        && matches!(feed.items.get(at + 1), Some(Item::Question { .. }))
                })
            });
        self.picked = (!asks).then(|| key.to_owned());
        self.rebuild(cx);
        // Below the timeline on a narrow page, so picking a step brings what it shows into view.
        if !asks && !self.is_wide() && !self.entries.is_empty() {
            self.list.scroll_to_reveal_item(self.entries.len() - 1);
        }
    }

    fn send(
        &mut self,
        method: &'static str,
        payload: Value,
        failed: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.busy = true;
        self.failure = None;
        live::call(cx, method, payload, move |this: &mut Self, answer, cx| {
            this.busy = false;
            if let Err(error) = answer {
                this.failure = Some((failed, failure(&error)));
            }
            this.changed(cx);
        });
        self.changed(cx);
    }

    fn resume(&mut self, cx: &mut Context<Self>) {
        if !self.busy {
            let payload = json!({ "runId": self.node.run.run_id });
            self.send("workflows.resume", payload, copy::COULD_NOT_RESUME, cx);
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.confirm_cancel = false;
        let payload = json!({ "runId": self.node.run.run_id });
        self.send("workflows.cancel", payload, copy::COULD_NOT_CANCEL, cx);
    }

    fn answer(&mut self, question: &Question, choice: &str, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let mut payload = json!({
            "runId": question.run_id,
            "name": question.name,
            "choice": choice,
        });
        let reason = self.reasons.get(&draft_key(question));
        let reason = reason.map(|input| input.read(cx).value().trim().to_owned());
        if let Some(reason) = reason.filter(|reason| !reason.is_empty()) {
            payload["reason"] = json!(reason);
        }
        self.send("workflows.answer", payload, copy::COULD_NOT_ANSWER, cx);
    }

    fn add_reason(&mut self, question: &Question, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(copy::REASON_PLACEHOLDER));
        input.update(cx, |input, cx| input.focus(window, cx));
        self.reasons.insert(draft_key(question), input);
        self.changed(cx);
    }
}

fn draft_key(question: &Question) -> String {
    format!(
        "{}:{}:{}",
        question.run_id, question.name, question.asked_at
    )
}

fn step_color(tone: Tone, theme: &Theme) -> Hsla {
    let colors = &theme.colors;
    match tone {
        Tone::Working => colors.info,
        Tone::Input => colors.warning,
        Tone::Quiet | Tone::Ended => colors.muted_foreground.opacity(0.6),
        Tone::Done => colors.muted_foreground.opacity(0.45),
        Tone::Failed => colors.destructive,
    }
}

fn verb_color(tone: Tone, theme: &Theme) -> Hsla {
    tone_color(
        match tone {
            Tone::Input => RunTone::Input,
            Tone::Quiet => RunTone::Quiet,
            Tone::Failed => RunTone::Failed,
            _ => RunTone::Working,
        },
        theme,
    )
}

/// A step's place on the rail: a ring, filled while it works, ticked when it is done.
fn mark(tone: Tone, theme: &Theme) -> Div {
    let color = step_color(tone, theme);
    let inner: Option<AnyElement> = match tone {
        Tone::Working | Tone::Input | Tone::Quiet => {
            Some(div().size_2().rounded_full().bg(color).into_any_element())
        }
        Tone::Done => Some(
            Icon::new(IconName::Check)
                .size_3()
                .text_color(theme.colors.muted_foreground)
                .into_any_element(),
        ),
        Tone::Failed => Some(
            div()
                .text_xs()
                .font_weight(FontWeight::BOLD)
                .text_color(color)
                .child("!")
                .into_any_element(),
        ),
        Tone::Ended => Some(div().w_2().h(px(1.5)).bg(color).into_any_element()),
    };
    div()
        .size_5()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .size(px(17.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .border_1()
                .border_color(color)
                .when(tone == Tone::Input, |this| this.border_dashed())
                .bg(theme.colors.background)
                .children(inner),
        )
}

/// The rail beside a row: from the row above to this mark, and on unless it is the last.
fn rail(first: bool, last: bool, theme: &Theme) -> Option<Div> {
    (!(first && last)).then(|| {
        div()
            .absolute()
            .left(px(9.))
            .w(px(2.))
            .bg(theme.colors.border)
            .map(|this| if first { this.top_4() } else { this.top_0() })
            .map(|this| if last { this.h_4() } else { this.bottom_0() })
    })
}

impl RunFeed {
    fn header(&self, cx: &mut Context<Self>) -> Div {
        let theme = &self.theme;
        let colors = theme.colors;
        let run = &self.node.run;
        let now = self.now();
        let ended = run.ended_at.is_some();
        let ran = match &run.ended_at {
            Some(at) => model::time_ms(at) - model::time_ms(&run.started_at),
            None => model::whole_seconds(self.clock() - model::time_ms(&run.started_at)),
        };
        let started = model::relative_label(&run.started_at, now);
        let mut meta = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_1p5()
            .text_xs()
            .text_color(colors.muted_foreground)
            .child(chip(&run.workflow, theme))
            .child(run.workflow.clone())
            .child("·")
            .child(copy::STARTED.replace("{when}", &started));
        if run.status != "paused" {
            let template = if ended { copy::TOOK } else { copy::SO_FAR };
            meta = meta
                .child("·")
                .child(template.replace("{duration}", &model::duration(ran)));
        }
        if run.retired {
            meta = meta.child("·").child(copy::VERSION_GONE);
        }
        let title_row = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(run.title.clone()),
            )
            .child(state_word(&self.node, theme))
            .when(!ended, |row| {
                row.child(
                    Button::new("workflow-stop")
                        .icon(IconName::Square)
                        .label(copy::STOP)
                        .variant(ButtonVariant::GhostDestructive)
                        .size(ButtonSize::Xs)
                        .tooltip(copy::CANCEL_RUN)
                        .disabled(self.busy || !can(cx, "workflows.cancel"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm_cancel = true;
                            cx.notify();
                        })),
                )
            });
        let parent = self.parent.as_ref().map(|(id, title)| {
            let id = id.clone();
            link(
                "workflow-parent",
                copy::PART_OF.replace("{title}", title),
                theme,
            )
            .self_start()
            .text_xs()
            .text_color(colors.muted_foreground)
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(FeedEvent::Select(Some(id.clone())));
            }))
        });
        let references = self.references();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .when(self.has_back && self.narrow, |header| {
                header.child(
                    div().flex().child(
                        Button::new("workflow-back")
                            .icon(IconName::ArrowLeft)
                            .label(copy::RUNS)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .aria_label(copy::BACK_TO_RUNS_LIST)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(FeedEvent::Select(None)))),
                    ),
                )
            })
            .children(parent)
            .child(title_row)
            .child(meta)
            .when(!references.is_empty(), |header| {
                header.child(div().flex().flex_wrap().gap_1p5().pt_1p5().children(
                    references.iter().enumerate().map(|(at, reference)| {
                        let small =
                            !reference.title.is_empty() && run.title.contains(&reference.title);
                        self.reference_chip(at, reference, small, cx)
                    }),
                ))
            })
            .children(self.failure.as_ref().map(|(title, description)| {
                Alert::error("workflow-failure")
                    .title(*title)
                    .description(description.clone())
            }))
    }

    fn reference_chip(
        &self,
        at: usize,
        reference: &Reference,
        small: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = &self.theme;
        let colors = theme.colors;
        let label = model::reference_label(reference);
        let title = (reference.title != label).then(|| reference.title.clone());
        let name = match &title {
            Some(title) if !title.is_empty() => format!("{label} {title}"),
            _ => label.clone(),
        };
        let open = matches!(&self.shown_tab, Some(PaneTab::Reference { kind, key })
            if *kind == reference.kind && *key == reference.key);
        let icon = match reference.kind.as_str() {
            "pullRequest" => IconName::GitPullRequest,
            "issue" if reference.state.as_deref() == Some("closed") => IconName::CircleCheck,
            "issue" => IconName::CircleDot,
            _ => IconName::Link,
        };
        let opened = reference.clone();
        pressable(("workflow-reference", at), name, theme)
            .flex()
            .items_center()
            .gap_1p5()
            .max_w(px(288.))
            .rounded_full()
            .border_1()
            .border_color(if open { colors.primary } else { colors.border })
            .bg(colors.card)
            .px_2()
            .py_0p5()
            .text_xs()
            .hover(move |style| style.bg(colors.accent))
            .child(Icon::new(icon).size_3().text_color(colors.muted_foreground))
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(colors.muted_foreground)
                    .child(label),
            )
            .children(
                title
                    .filter(|title| !small && !title.is_empty())
                    .map(|title| div().min_w_0().truncate().child(title)),
            )
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(FeedEvent::OpenReference(opened.clone()));
            }))
    }

    fn step_item(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(feed) = &self.feed else {
            return div().into_any_element();
        };
        let Some(item) = feed.items.get(at) else {
            return div().into_any_element();
        };
        let theme = &self.theme;
        let is_last = at + 1 == feed.items.len();
        let live = self.node.run.ended_at.is_none();
        // A branch carries the rail past the steps that ran at once.
        let body = match item {
            Item::Line(line) => self.line(at, line, feed, cx).into_any_element(),
            Item::Parallel {
                tone,
                running,
                label,
                running_label,
                duration,
            } => div()
                .flex()
                .items_center()
                .gap_2p5()
                .py_1p5()
                .pr_2()
                .child(mark(*tone, theme))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .truncate()
                        .map(|this| {
                            if *running > 0 {
                                this.font_weight(FontWeight::MEDIUM)
                            } else {
                                this.text_color(theme.colors.muted_foreground)
                            }
                        })
                        .child(label.clone()),
                )
                .children(running_label.clone().map(|label| {
                    div()
                        .text_xs()
                        .text_color(theme.colors.info_foreground)
                        .child(label)
                }))
                .child(
                    div()
                        .min_w_12()
                        .flex()
                        .justify_end()
                        .text_xs()
                        .text_color(theme.colors.muted_foreground)
                        .child(duration.clone()),
                )
                .child(div().w_3().flex_shrink_0())
                .into_any_element(),
            Item::Question { question, sub } => div()
                .pl(if *sub { px(48.) } else { px(32.) })
                .pt_1()
                .pb_2()
                .child(self.question_card(question, true, cx))
                .into_any_element(),
        };
        div()
            .relative()
            .children(rail(at == 0, is_last && !live, theme))
            .child(body)
            .when(is_last && live, |this| {
                this.child(
                    div()
                        .ml(px(9.))
                        .h_5()
                        .w(px(0.))
                        .border_l_2()
                        .border_dashed()
                        .border_color(theme.colors.border),
                )
            })
            .into_any_element()
    }

    fn line(&self, at: usize, line: &Line, feed: &model::Feed, cx: &mut Context<Self>) -> Div {
        let theme = &self.theme;
        let colors = theme.colors;
        let selected = feed.focus.as_deref() == Some(line.key.as_str());
        let current = feed.current.as_deref() == Some(line.key.as_str());
        let live = matches!(line.tone, Tone::Working | Tone::Input);
        let strong = live || selected || current;
        let dot = |theme: &Theme| {
            let color = step_color(line.tone, theme);
            div()
                .size_5()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .size_2p5()
                        .rounded_full()
                        .border_2()
                        .border_color(color)
                        .bg(if line.tone == Tone::Quiet {
                            theme.colors.background
                        } else {
                            color
                        }),
                )
        };
        let note = line.aside.clone().or_else(|| line.note.clone());
        let failed = line.tone == Tone::Failed && line.aside.is_some();
        let key = line.key.clone();
        let row = pressable(("workflow-step", at), line.name.clone(), theme)
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_2p5()
            .pr_2()
            .map(|this| {
                if line.sub {
                    this.py_1().pl_1()
                } else {
                    this.py_1p5()
                }
            })
            .when(selected, |this| this.bg(colors.accent))
            .hover(move |style| style.bg(colors.accent.opacity(if selected { 1. } else { 0.6 })))
            .child(if line.sub {
                dot(theme)
            } else {
                mark(line.tone, theme)
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .children(line.chip.as_ref().map(|name| chip(name, theme)))
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(relative(0.6))
                            .truncate()
                            .text_sm()
                            .map(|this| {
                                if strong {
                                    this.font_weight(FontWeight::MEDIUM)
                                } else {
                                    this.text_color(colors.foreground.opacity(0.75))
                                }
                            })
                            .child(line.name.clone()),
                    )
                    .children(note.map(|note| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(if failed {
                                colors.destructive
                            } else {
                                colors.muted_foreground
                            })
                            .child(note)
                    })),
            )
            .children(line.verb.clone().map(|verb| {
                div()
                    .flex_shrink_0()
                    .max_w(relative(0.4))
                    .truncate()
                    .text_xs()
                    .text_color(verb_color(line.verb_tone, theme))
                    .child(verb)
            }))
            .child(
                div()
                    .min_w_12()
                    .flex_shrink_0()
                    .flex()
                    .justify_end()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(line.duration.clone().unwrap_or_default()),
            )
            .when(self.is_wide(), |this| {
                this.child(div().w_3().flex_shrink_0().when(selected || current, |it| {
                    it.child(
                        Icon::new(IconName::ChevronRight)
                            .size_3()
                            .text_color(if selected {
                                colors.foreground
                            } else {
                                colors.muted_foreground
                            }),
                    )
                }))
            })
            .on_click(cx.listener(move |this, _, _, cx| this.pick(&key, cx)));
        div().flex().when(line.sub, |this| this.pl_4()).child(row)
    }

    fn pause_card(
        &self,
        name: Option<&str>,
        attempts: u64,
        reason: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = &self.theme;
        let run = &self.node.run;
        let now = self.now();
        let resumes = run.resumes_at.as_deref().map(model::time_ms);
        let next = match resumes {
            _ if run.retired => copy::CANNOT_GO_ON.to_owned(),
            None => copy::WAITS_FOR_RESUME.to_owned(),
            Some(at) if at > now => {
                copy::TRIES_AGAIN_IN.replace("{duration}", &model::duration(at - now))
            }
            Some(_) => copy::ABOUT_TO_TRY.to_owned(),
        };
        let mut sub = format!("{} · {next}", model::relative_label(&run.updated_at, now));
        if attempts > 0 {
            sub = format!("{} · {sub}", model::nth_try(attempts));
        }
        let title = name.map_or_else(
            || copy::PAUSED.to_owned(),
            |step| copy::PAUSED_AT.replace("{step}", step),
        );
        let steps = self.detail.iter().flat_map(|it| &it.steps);
        let kept = steps.into_iter().any(|step| step.status == "completed");
        let disabled = self.busy || !can(cx, "workflows.resume") || run.retired;
        let resume = Button::new("workflow-resume")
            .label(copy::RESUME)
            .size(ButtonSize::Compact)
            .disabled(disabled)
            .on_click(cx.listener(|this, _, _, cx| this.resume(cx)));
        let mark = Icon::new(IconName::CircleAlert)
            .size_3p5()
            .text_color(theme.colors.destructive);
        div()
            .flex()
            .flex_col()
            .child(self.card_head(
                Some(mark.into_any_element()),
                title,
                Some(sub),
                Some(resume.into_any_element()),
            ))
            .children(
                reason
                    .filter(|it| !it.is_empty())
                    .map(|reason| div().mt_3().text_sm().child(reason.to_owned())),
            )
            .when(kept, |card| {
                card.child(
                    div()
                        .mt_2()
                        .text_xs()
                        .text_color(theme.colors.muted_foreground)
                        .child(copy::ONLY_FAILED_AGAIN),
                )
            })
    }

    fn card_head(
        &self,
        mark: Option<AnyElement>,
        name: impl Into<SharedString>,
        sub: Option<String>,
        action: Option<AnyElement>,
    ) -> Div {
        let muted = self.theme.colors.muted_foreground;
        div()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children(mark.map(|mark| div().flex_shrink_0().child(mark)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name.into()),
                    )
                    .children(action.map(|action| {
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_2()
                            .child(action)
                    })),
            )
            .children(
                sub.filter(|sub| !sub.is_empty())
                    .map(|sub| div().mt_0p5().text_xs().text_color(muted).child(sub)),
            )
    }

    /// What a step left behind, as a list of names and values.
    fn facts(&self, facts: &[(String, String)]) -> Div {
        let muted = self.theme.colors.muted_foreground;
        div()
            .mt_3()
            .flex()
            .flex_col()
            .gap_1p5()
            .text_sm()
            .children(facts.iter().map(|(label, value)| {
                div()
                    .flex()
                    .gap_4()
                    .child(
                        div()
                            .w(px(112.))
                            .flex_shrink_0()
                            .truncate()
                            .text_color(muted)
                            .child(label.clone()),
                    )
                    .child(div().flex_1().min_w_0().child(value.clone()))
            }))
    }

    fn results(&self, result: &Value) -> Option<Div> {
        let lines = model::result_lines(result);
        if lines.is_empty() {
            return None;
        }
        if lines.iter().all(|(label, _)| label.is_none()) {
            let values = lines.into_iter().map(|(_, value)| div().child(value));
            return Some(
                div()
                    .mt_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_sm()
                    .children(values),
            );
        }
        let facts: Vec<(String, String)> = lines
            .into_iter()
            .map(|(label, value)| (label.unwrap_or_default(), value))
            .collect();
        Some(self.facts(&facts))
    }

    /// A step with nothing to show but that it happened, and what it left behind.
    fn note(&self, label: &str, sub: String) -> Div {
        self.card_head(None, label.to_owned(), Some(sub), None)
    }

    fn agent_card(&self, beat: &Beat, cx: &mut Context<Self>) -> Div {
        let theme = &self.theme;
        let colors = theme.colors;
        let thread = beat.thread.as_ref();
        let elsewhere = thread.and_then(|it| it.environment_id.as_deref());
        let shell = thread.and_then(|it| self.shells.get(&it.thread_id));
        let under = beat.is_running();
        let live_word = under.then_some(match shell {
            Some(shell) if shell.asks => copy::ASKS_YOU,
            Some(shell) if shell.waits_approval => copy::WAITS_FOR_APPROVAL,
            Some(shell) if shell.starting => copy::STARTING,
            _ => copy::WORKING,
        });
        let sub = [
            shell.map(|shell| shell.model.clone()),
            live_word.map(str::to_owned),
            Some(model::duration(beat.elapsed())),
            (beat.attempts > 1).then(|| model::nth_try(beat.attempts)),
            elsewhere.map(|it| copy::ON_ENVIRONMENT.replace("{environment}", it)),
        ]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
        let open = matches!((&self.shown_tab, thread), (Some(PaneTab::Thread { thread, env }), Some(it))
            if *thread == it.thread_id && *env == it.environment_id);
        // A thread of a linked environment cannot be opened from here yet.
        let action = thread.map(|thread| match &thread.environment_id {
            Some(environment) => div()
                .text_xs()
                .text_color(colors.muted_foreground)
                .child(copy::THREAD_ON.replace("{environment}", environment))
                .into_any_element(),
            None => {
                let target = thread.clone();
                Button::new("workflow-transcript")
                    .label(if under {
                        copy::WATCH_LIVE
                    } else {
                        copy::TRANSCRIPT
                    })
                    .icon(IconName::ArrowUpRight)
                    .variant(if open {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::GhostMuted
                    })
                    .size(ButtonSize::Compact)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(FeedEvent::OpenThread(target.clone()));
                    }))
                    .into_any_element()
            }
        });
        let mark = Icon::new(IconName::Bot).size_4().text_color(if under {
            colors.info_foreground
        } else {
            colors.muted_foreground
        });
        let (said, facts) = model::agent_summary(beat);
        let mut card = div().flex().flex_col().child(self.card_head(
            Some(mark.into_any_element()),
            beat.name.clone(),
            Some(sub),
            action,
        ));
        if beat.status == "failed"
            && let Some(detail) = beat.detail.as_ref().filter(|it| !it.is_empty())
        {
            card = card.child(
                div()
                    .mt_3()
                    .flex()
                    .gap_1p5()
                    .text_sm()
                    .text_color(colors.destructive)
                    .child(Icon::new(IconName::CircleAlert).size_3p5().mt_0p5())
                    .child(div().flex_1().min_w_0().child(detail.clone())),
            );
        }
        if let Some(said) = said {
            let start = model::said_start(&said, SAID_SHOWN);
            let all = self.said_open.contains(&beat.name);
            let name = beat.name.clone();
            let shown = start.clone().filter(|_| !all).unwrap_or(said);
            let id = SharedString::from(format!("workflow-said-{}", beat.name));
            card = card.child(
                div()
                    .mt_3()
                    .pt_3()
                    .border_t_1()
                    .border_color(colors.border.opacity(0.6))
                    .text_sm()
                    .child(markdown_view(id, shown, MarkdownOptions::default()).selectable(true))
                    .when(start.is_some(), |block| {
                        let label = if all {
                            copy::SHOW_LESS
                        } else {
                            copy::SHOW_MORE
                        };
                        block.child(
                            div().flex().mt_1().child(
                                link("workflow-said-toggle", label, theme)
                                    .aria_expanded(all)
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !this.said_open.remove(&name) {
                                            this.said_open.insert(name.clone());
                                        }
                                        this.changed(cx);
                                    })),
                            ),
                        )
                    }),
            );
        }
        if !facts.is_empty() {
            card = card.child(self.facts(&facts));
        }
        card
    }

    fn beat_card(&self, beat: &Beat, cx: &mut Context<Self>) -> Div {
        let theme = &self.theme;
        let under = beat.is_running();
        let length = model::duration(beat.elapsed());
        let tries = if beat.attempts > 1 {
            format!(" · {}", model::nth_try(beat.attempts))
        } else {
            String::new()
        };
        let muted = theme.colors.muted_foreground;
        match beat.kind.as_str() {
            "agent" => self.agent_card(beat, cx),
            "ask" => match model::answer(&beat.result) {
                None => self.note(&beat.name, format!("{} · {length}", copy::NOBODY_ANSWERED)),
                Some((choice, reason)) => {
                    let said = match reason {
                        None => copy::YOU_SAID_SENTENCE.replace("{choice}", &choice),
                        Some(reason) => copy::YOU_SAID_REASON
                            .replace("{choice}", &choice)
                            .replace("{reason}", &reason),
                    };
                    div()
                        .child(self.card_head(None, beat.name.clone(), Some(length), None))
                        .child(div().mt_3().text_sm().child(said))
                }
            },
            "sleep" if under => {
                let wakes = beat.detail.as_deref().map(model::time_ms);
                let now = self.clock();
                let sub = match wakes.filter(|wakes| *wakes > now) {
                    Some(wakes) => copy::WAKES_IN.replace(
                        "{duration}",
                        &model::duration(model::whole_seconds(wakes - now)),
                    ),
                    None => copy::ABOUT_TO_WAKE.to_owned(),
                };
                let mark = Icon::new(IconName::Moon).size_3p5().text_color(muted);
                self.card_head(
                    Some(mark.into_any_element()),
                    beat.name.clone(),
                    Some(sub),
                    None,
                )
            }
            "sleep" => self.note(&beat.name, format!("{} · {length}", copy::SLEPT)),
            "wait" if under => {
                let mark = Icon::new(IconName::Hourglass).size_3p5().text_color(muted);
                self.card_head(
                    Some(mark.into_any_element()),
                    beat.name.clone(),
                    Some(copy::SO_FAR.replace("{duration}", &length)),
                    None,
                )
            }
            "wait" => self.note(&beat.name, format!("{} · {length}", copy::WAITED)),
            "run" => {
                let run = beat.child.clone().unwrap_or_default();
                let child = self
                    .node
                    .children
                    .iter()
                    .find(|it| it.run.run_id == run.run_id);
                let sub = match child {
                    None => format!("{} · {length}", run.workflow),
                    Some(child) => format!("{} · {}", child.run.workflow, model::run_now(child)),
                };
                let id = run.run_id.clone();
                let action = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children(child.map(|child| state_word(child, theme)))
                    .child(
                        Button::new("workflow-open-run")
                            .label(copy::OPEN_RUN)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Compact)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(FeedEvent::Select(Some(id.clone())));
                            })),
                    );
                let mark = chip(&run.workflow, theme);
                self.card_head(
                    Some(mark.into_any_element()),
                    run.title.clone(),
                    Some(sub),
                    Some(action.into_any_element()),
                )
            }
            _ if under => {
                let mark = div().size_1p5().rounded_full().bg(theme.colors.info);
                self.card_head(
                    Some(mark.into_any_element()),
                    beat.name.clone(),
                    Some(format!(
                        "{}{tries}",
                        copy::RUNNING_FOR.replace("{duration}", &length)
                    )),
                    None,
                )
            }
            _ => {
                let head = if beat.status == "failed" {
                    format!("{} · {length}", copy::FAILED)
                } else {
                    length
                };
                self.note(&beat.name, format!("{head}{tries}"))
                    .children(self.results(&beat.result))
            }
        }
    }

    fn detail_panel(&self, cx: &mut Context<Self>) -> Div {
        let theme = &self.theme;
        let Some(feed) = &self.feed else {
            return div();
        };
        let run = &self.node.run;
        let shown = feed.shown.clone();
        let end_word = feed.end_word;
        match shown {
            Shown::Beat { beat, paused } => {
                let pause = paused.then(|| {
                    let reason = beat.detail.as_deref().or(run.detail.as_deref());
                    self.pause_card(Some(&beat.name), beat.attempts, reason, cx)
                });
                let references = self.references();
                // With one reference, the header already says it.
                let touched: Vec<AnyElement> = references
                    .iter()
                    .enumerate()
                    .filter(|(_, it)| references.len() > 1 && it.steps.contains(&beat.name))
                    .map(|(at, it)| {
                        let at = references.len() + at;
                        self.reference_chip(at, it, true, cx).into_any_element()
                    })
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(pause)
                    .child(self.beat_card(&beat, cx))
                    .when(!touched.is_empty(), |this| {
                        this.child(div().mt_1().flex().flex_wrap().gap_1p5().children(touched))
                    })
            }
            Shown::Quick(steps) => {
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .text_sm()
                    .children(steps.iter().map(|step| {
                        div()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(step.name.clone()),
                            )
                            .children(self.results(&step.result))
                    }))
            }
            Shown::Pause => self.pause_card(None, run.pauses, run.detail.as_deref(), cx),
            Shown::End => {
                let completed = run.status == "completed";
                let mark = completed.then(|| {
                    Icon::new(IconName::Check)
                        .size_3p5()
                        .text_color(theme.colors.success_foreground)
                        .into_any_element()
                });
                let at = run.ended_at.as_deref().unwrap_or(&run.updated_at);
                let sub = model::relative_label(at, self.now());
                div()
                    .child(self.card_head(mark, end_word, Some(sub), None))
                    .children(
                        run.detail
                            .clone()
                            .filter(|detail| !completed && !detail.is_empty())
                            .map(|detail| div().mt_3().text_sm().child(detail)),
                    )
                    .children(self.results(&run.result))
            }
            Shown::Asking => div(),
            Shown::Nothing => div()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(copy::NOTHING_YET),
        }
    }

    fn question_card(&self, question: &Question, inline: bool, cx: &mut Context<Self>) -> Div {
        let theme = &self.theme;
        let colors = theme.colors;
        let view = model::read_question(question);
        let can_answer = can(cx, "workflows.answer");
        let disabled = self.busy || !can_answer;
        let key = draft_key(question);
        let reason = self.reasons.get(&key);
        let reachable = question
            .thread
            .as_ref()
            .filter(|thread| thread.environment_id.is_none());
        let asked = model::relative_label(&question.asked_at, self.now());
        let choices = view.choices.into_iter().enumerate().map(|(at, choice)| {
            let question = question.clone();
            let picked = choice.clone();
            Button::new(format!("workflow-choice-{key}-{at}"))
                .label(choice)
                .size(ButtonSize::Sm)
                .variant(if at == 0 {
                    ButtonVariant::Default
                } else {
                    ButtonVariant::Outline
                })
                .disabled(disabled)
                .on_click(cx.listener(move |this, _, _, cx| this.answer(&question, &picked, cx)))
        });
        let choices: Vec<_> = choices.collect();
        let mut links = div()
            .flex()
            .flex_wrap()
            .gap_x_4()
            .gap_y_1()
            .mt_2()
            .text_xs()
            .text_color(colors.muted_foreground);
        if reason.is_none() {
            let question = question.clone();
            links = links.child(
                pressable("workflow-add-reason", copy::ADD_A_REASON, theme)
                    .child(copy::ADD_A_REASON)
                    .hover(move |style| style.text_color(colors.foreground))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if !this.busy {
                            this.add_reason(&question, window, cx);
                        }
                    })),
            );
        }
        if let Some(thread) = reachable {
            let target = thread.clone();
            links = links.child(
                pressable("workflow-ask-agent", copy::ASK_THE_AGENT, theme)
                    .child(copy::ASK_THE_AGENT)
                    .hover(move |style| style.text_color(colors.foreground))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(FeedEvent::OpenThread(target.clone()));
                    })),
            );
        }
        div()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(colors.warning.opacity(0.3))
            .bg(colors.warning_surface)
            .px_3()
            .py_2p5()
            .when(!inline, |card| {
                card.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(colors.warning_foreground)
                                .child(copy::NEEDS_YOU),
                        )
                        .child(copy::ASKED_WAITS.replace("{when}", &asked)),
                )
            })
            .child(
                div()
                    .when(!inline, |it| it.mt_1())
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(view.title.clone()),
            )
            .children(view.body.map(|body| {
                let id = SharedString::from(format!("workflow-question-{key}"));
                div()
                    .mt_1()
                    .text_sm()
                    .child(markdown_view(id, body, MarkdownOptions::default()).selectable(true))
            }))
            .child(
                div()
                    .mt_2p5()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .children(choices),
            )
            .child(links)
            .children(reason.map(|input| {
                div().mt_2().child(
                    InputField::new(format!("workflow-reason-{key}"), input.clone())
                        .size(InputSize::Sm)
                        .disabled(disabled)
                        .aria_label(format!("Reason for {}", view.title)),
                )
            }))
    }

    fn entry(&mut self, index: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.entries.get(index).cloned() else {
            return div().into_any_element();
        };
        let theme = &self.theme;
        let body = match entry {
            Entry::Header => self.header(cx).mb_4().into_any_element(),
            Entry::Loading => match &self.detail_error {
                Some(error) => div()
                    .text_xs()
                    .text_color(theme.colors.destructive)
                    .child(error.clone())
                    .into_any_element(),
                None => div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child(Spinner::new("workflow-steps").size(SpinnerSize::Sm))
                    .child(copy::LOADING_STEPS)
                    .into_any_element(),
            },
            Entry::PausedCard => {
                let run = &self.node.run;
                div()
                    .mt_4()
                    .pt_4()
                    .border_t_1()
                    .border_color(theme.colors.border)
                    .max_w(px(672.))
                    .child(self.pause_card(None, run.pauses, run.detail.as_deref(), cx))
                    .into_any_element()
            }
            Entry::QuestionCard(at) => match self.node.questions.get(at) {
                Some(question) => div()
                    .mt_4()
                    .child(self.question_card(question, false, cx))
                    .into_any_element(),
                None => div().into_any_element(),
            },
            Entry::Step(at) => self.step_item(at, cx),
            Entry::Detail => div()
                .mt_4()
                .pt_4()
                .border_t_1()
                .border_color(theme.colors.border)
                .child(self.detail_panel(cx))
                .into_any_element(),
        };
        div()
            .px_5()
            .when(index == 0, |this| this.pt_5())
            .when(index + 1 == self.entries.len(), |this| this.pb_10())
            .child(div().mx_auto().w_full().max_w(px(1024.)).child(body))
            .into_any_element()
    }
}

impl Render for RunFeed {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.theme = Theme::installed(cx).clone();
        self.narrow = window.viewport_size().width < px(768.);
        let wide = self.is_wide() && self.feed.is_some();
        let timeline = list(
            self.list.clone(),
            cx.processor(|this, index: usize, window, cx| this.entry(index, window, cx)),
        )
        .size_full()
        .min_h(crate::ui::LEAST_LIST_HEIGHT);
        let body = if self.is_wide() {
            let column = div().relative().h_full().child(timeline);
            let panel = wide.then(|| {
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .border_l_1()
                    .border_color(self.theme.colors.border)
                    .child(
                        div().size_full().overflow_y_scrollbar().child(
                            div()
                                .pl_6()
                                .pr_5()
                                .pt_1()
                                .pb_10()
                                .child(self.detail_panel(cx)),
                        ),
                    )
            });
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px_5()
                        .pt_5()
                        .pb_4()
                        .child(self.header(cx).mx_auto().w_full().max_w(px(1024.))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .child(column.map(|it| {
                            if wide {
                                it.w(px(404.)).flex_shrink_0()
                            } else {
                                it.flex_1().min_w_0()
                            }
                        }))
                        .children(panel),
                )
                .into_any_element()
        } else {
            timeline.into_any_element()
        };
        let title = self.node.run.title.clone();
        div()
            .relative()
            .size_full()
            .child(measure(self.width, cx, Self::resize))
            .child(body)
            .child(
                AlertDialog::new("workflow-cancel")
                    .open(self.confirm_cancel)
                    .title(copy::CANCEL_CONFIRM.replace("{title}", &title))
                    .cancel_label(copy::CANCEL)
                    .confirm_label(copy::CONFIRM)
                    .destructive(true)
                    .on_cancel({
                        let view = cx.weak_entity();
                        move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.confirm_cancel = false;
                                cx.notify();
                            });
                        }
                    })
                    .on_confirm({
                        let view = cx.weak_entity();
                        move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| this.cancel(cx));
                        }
                    }),
            )
    }
}
