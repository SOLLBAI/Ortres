//! Draws steps of work, their groups and subagents (`TimelineWorkEntryRow.tsx`).

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme as _, Icon as Glyph};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::store::Row;
use serde_json::{Value, json};

use super::super::clock::now_ms;
use super::super::draw::{RELAXED, id, pressable};
use super::super::lines::Line;
use super::super::rows::{RowKey, TimelineRow};
use super::super::strings;
use super::super::view::TimelineView;
use super::super::words::I18n;
use super::detail::{Block, Fetch, Fetched, Notes, Tone, output};
use super::groups::Group;
use super::icon::Icon;
use super::light;
use super::subagents::{Agent, AgentGroup};
use crate::live;
use crate::screens::thread::page::ToolDiff;
use crate::theme::{Appearance, Theme};
use crate::ui::{Button, ButtonSize, ButtonVariant};

/// The most lines of a thought above what the agent does now.
const THOUGHT_LINES: usize = 4;
/// How high a long output gets before it scrolls.
const LONG_TEXT_HEIGHT: Pixels = px(320.);
/// How high an opened thought gets before it scrolls, 24 rem.
const THOUGHT_HEIGHT: Pixels = px(384.);
const GET_TURN_ITEM: &str = "orchestration.getTurnItem";
/// Markdown in details is named after its row from here on.
const DETAIL_PART: usize = 1_000_000;

/// One step of work, and once the reader opened it, what it has to show.
#[derive(Clone, Debug, PartialEq)]
pub struct StepRow {
    /// Names it among what the reader opened.
    pub key: String,
    pub icon: Icon,
    pub label: String,
    pub detail: Option<String>,
    pub failed: bool,
    /// In a group the reader opened.
    pub nested: bool,
    /// Shows its text without a line above it.
    pub bare: bool,
    pub expands: bool,
    pub body: Option<Arc<[Block]>>,
    pub fetch: Option<Fetch>,
    /// The change of an opened file step, which the diff tab shows.
    pub diff: Option<ToolDiff>,
    /// The thread it made.
    pub thread: Option<String>,
    /// The thread it reads, as (title in the label, thread id): the title leads there.
    pub reads: Option<(String, String)>,
}

fn read_detail(reply: Value) -> Fetched {
    let failed = |error: &str| Fetched::Failed(strings::output_failed(error));
    let Value::Object(mut reply) = reply else {
        return failed(strings::UNKNOWN_ANSWER);
    };
    match reply.remove("item") {
        Some(item) if !item.is_null() => {
            Fetched::Loaded(output(&Row::from(item), &Notes::of_loaded(&I18n)).into())
        }
        _ => failed(strings::OUTPUT_GONE),
    }
}

/// The colour of an icon that `ToolActivityIconView` mutes.
fn muted_icon(failed: bool, theme: &Theme) -> Hsla {
    let color = if failed {
        theme.colors.tool_error_icon.opacity(0.4)
    } else {
        theme.colors.icon_muted
    };
    let mut color = color.opacity(0.7);
    if theme.appearance == Appearance::Light {
        color.l *= 0.6;
    }
    color
}

/// The icon, what the step did and the detail beside it (`WorkLogLine`).
struct ToolLine<'a> {
    icon: Icon,
    label: &'a str,
    detail: Option<&'a str>,
    failed: bool,
    /// Whether what it stands for is open; `None` when a click does nothing.
    open: Option<bool>,
}

fn tool_line(
    id: SharedString,
    line: &ToolLine<'_>,
    label: AnyElement,
    theme: &Theme,
) -> Stateful<Div> {
    let colors = &theme.colors;
    let row = match line.open {
        Some(open) => {
            let name = if line.failed {
                strings::failed_step(line.label)
            } else {
                line.label.to_owned()
            };
            pressable(id, name, theme).aria_expanded(open)
        }
        None => div().id(id),
    };
    let icon = div()
        .w_6()
        .h_6()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center();
    let icon = icon.child(
        Glyph::new(line.icon.name())
            .size_4()
            .text_color(muted_icon(line.failed, theme)),
    );
    row.w_full()
        .min_w_0()
        .min_h_6()
        .flex()
        .items_center()
        .gap_1p5()
        .text_sm()
        .line_height(relative(RELAXED))
        .text_color(colors.secondary_label)
        .child(icon)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .gap_1p5()
                .child(label)
                .children(line.detail.map(|detail| {
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(colors.muted_foreground)
                        .child(detail.to_owned())
                })),
        )
}

/// A click on `line` opens or closes `key`. The press counts as well when the line moved away
/// before the button came up, which drops the click: new steps push the lines up all the time.
fn toggles(line: Stateful<Div>, key: String, cx: &mut Context<TimelineView>) -> Stateful<Div> {
    let pressed = key.clone();
    line.on_mouse_down(
        MouseButton::Left,
        cx.listener(move |this, event: &MouseDownEvent, _, _| {
            this.pressed = Some((pressed.clone(), event.position));
        }),
    )
    .on_click(cx.listener(move |this, _, _, cx| {
        this.pressed = None;
        this.toggle(&key, cx);
    }))
}

/// The mark at the end of a step that opens.
fn disclosure(is_open: bool, theme: &Theme) -> Div {
    let icon = if is_open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    let color = theme.colors.icon_muted.opacity(0.7);
    let frame = div()
        .size_4()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center();
    frame.child(Glyph::new(icon).size_3().text_color(color))
}

fn plain(label: &str) -> AnyElement {
    div()
        .min_w_0()
        .truncate()
        .child(label.to_owned())
        .into_any_element()
}

impl TimelineView {
    /// `TimelineSystemDivider`
    pub(in super::super) fn line(&self, key: &RowKey, line: &Line) -> AnyElement {
        let theme = &self.theme;
        let colors = theme.colors;
        let (text, rule) = if line.failed {
            (colors.destructive, colors.destructive.opacity(0.3))
        } else {
            (colors.muted_foreground, colors.border.opacity(0.7))
        };
        let rule = || div().h_px().flex_1().bg(rule);
        let detail = line.detail.as_ref().map(|detail| {
            div()
                .min_w_0()
                .max_w(px(320.))
                .truncate()
                .opacity(0.7)
                .child(format!("· {detail}"))
        });
        div()
            .id(id(key, "line"))
            .py_2()
            .mb_2()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .text_size(theme.typography.text_2xs)
            .text_color(text)
            .child(rule())
            .child(
                div()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(line.label.clone()),
                    )
                    .children(detail),
            )
            .child(rule())
            .into_any_element()
    }

    /// What the server or a provider says in passing: a row of the log, in the colour of a
    /// warning unless it only informs.
    pub(in super::super) fn notice(&self, key: &RowKey, line: &Line, is_info: bool) -> AnyElement {
        let colors = &self.theme.colors;
        let (icon, color) = if is_info {
            (Icon::Zap, colors.secondary_label)
        } else {
            (Icon::Alert, colors.warning_foreground)
        };
        div()
            .id(id(key, "notice"))
            .w_full()
            .min_w_0()
            .min_h_6()
            .mb_2()
            .flex()
            .items_center()
            .gap_1p5()
            .text_sm()
            .text_color(color)
            .child(
                div()
                    .size_6()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Glyph::new(icon.name()).size_4().text_color(color)),
            )
            .child(div().flex_1().min_w_0().child(line.label.clone()))
            .into_any_element()
    }

    /// The words for what the agent does now, with the light that runs over them.
    fn busy(&self, label: &str) -> AnyElement {
        if !self.moves {
            return plain(label);
        }
        let colors = &self.theme.colors;
        let lit = light::colors(label, now_ms(), colors.secondary_label, colors.foreground);
        div()
            .min_w_0()
            .truncate()
            .child(StyledText::new(label.to_owned()).with_highlights(lit))
            .into_any_element()
    }

    /// What the agent does while no step shows it.
    pub(in super::super) fn live(&self, key: &RowKey, label: &str) -> AnyElement {
        let line = ToolLine {
            icon: Icon::Brain,
            label,
            detail: None,
            failed: false,
            open: None,
        };
        div()
            .px_0p5()
            .py_0p5()
            .child(tool_line(
                id(key, "live"),
                &line,
                self.busy(label),
                &self.theme,
            ))
            .into_any_element()
    }

    pub(in super::super) fn group(
        &self,
        row: &TimelineRow,
        group: &Group,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let line = ToolLine {
            icon: group.icon,
            label: &group.label,
            detail: None,
            failed: group.failed && group.tail,
            open: Some(group.expanded),
        };
        let theme = &self.theme;
        let thought = group.thought.as_ref().map(|thought| {
            let icon = div()
                .size_6()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center();
            div()
                .flex()
                .items_start()
                .gap_1p5()
                .text_sm()
                .line_height(relative(RELAXED))
                .text_color(theme.colors.secondary_label)
                .child(
                    icon.child(
                        Glyph::new(Icon::Brain.name())
                            .size_4()
                            .text_color(muted_icon(false, theme)),
                    ),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .line_clamp(THOUGHT_LINES)
                        .text_ellipsis()
                        .child(thought.clone()),
                )
        });
        let label = if row.is_busy() {
            self.busy(&group.label)
        } else {
            plain(&group.label)
        };
        let key = group.key.clone();
        let hover = id(&row.key, "row");
        let time = (!group.tail)
            .then(|| self.row_time(row, hover.clone()))
            .flatten();
        div()
            .group(hover)
            .px_0p5()
            .py_0p5()
            .children(thought)
            .child(
                tool_line(id(&row.key, "group"), &line, label, theme)
                    .relative()
                    .children(time.map(|time| time.absolute().right_0()))
                    .map(|line| toggles(line, key, cx)),
            )
            .into_any_element()
    }

    /// `V2SubagentGroup`
    pub(in super::super) fn agents(
        &self,
        row: &TimelineRow,
        group: &AgentGroup,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = &self.theme;
        let colors = theme.colors;
        let is_strong = group.expanded || group.active;
        let status_color = match () {
            () if group.active => colors.info,
            () if group.failed => colors.destructive,
            () => colors.muted_foreground,
        };
        let line = pressable(id(&row.key, "agents"), group.label.clone(), theme);
        toggles(line, group.key.clone(), cx)
            .aria_expanded(group.expanded)
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2p5()
            .py_2()
            .pr(px(13.))
            .text_color(if is_strong {
                colors.foreground
            } else {
                colors.muted_foreground
            })
            .opacity(if is_strong { 1. } else { 0.55 })
            .hover(|style| style.opacity(1.))
            .child(self.agent_mark())
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(group.label.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme.typography.text_3xs)
                            .text_color(status_color)
                            .child(group.statuses.clone()),
                    ),
            )
            .child(
                Glyph::new(if group.expanded {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                })
                .size_3p5()
                .flex_shrink_0()
                .text_color(colors.muted_foreground),
            )
            .into_any_element()
    }

    /// `SubagentAvatar` of an agent without a provider's icon.
    fn agent_mark(&self) -> Div {
        let colors = self.theme.colors;
        div()
            .size_6()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .border_1()
            .border_color(colors.border.opacity(0.7))
            .bg(colors.muted)
            .child(
                Glyph::new(Icon::Bot.name())
                    .size_3p5()
                    .text_color(colors.muted_foreground),
            )
    }

    pub(in super::super) fn step(
        &mut self,
        row: &TimelineRow,
        step: &StepRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Rc::clone(&self.theme);
        if let Some(body) = step.body.as_ref().filter(|_| step.bare) {
            return self.details(&row.key, body, None, None, cx);
        }
        let line = ToolLine {
            icon: step.icon,
            label: &step.label,
            detail: step.detail.as_deref(),
            failed: step.failed,
            open: step.expands.then_some(step.body.is_some()),
        };
        let label = match &step.reads {
            Some((title, thread)) => self.linked_label(&row.key, &step.label, title, thread, cx),
            None => plain(&step.label),
        };
        let key = step.key.clone();
        let open = step.thread.clone().map(|thread| {
            Button::new(id(&row.key, "open"))
                .label(strings::OPEN_CHAT)
                .variant(ButtonVariant::Link)
                .size(ButtonSize::Sm)
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.open_subagent(&thread, window, cx);
                }))
        });
        let hover = id(&row.key, "row");
        let end = if step.expands { px(16.) } else { px(0.) };
        let time = self.row_time(row, hover.clone());
        let head = tool_line(id(&row.key, "step"), &line, label, &theme)
            .relative()
            .children(time.map(|time| time.absolute().right(end)))
            .children(open)
            .children(line.open.map(|open| disclosure(open, &theme)))
            .when(step.expands, |this| toggles(this, key, cx));
        let body = step.body.clone().map(|body| {
            let diff = step.diff.as_ref();
            self.details(&row.key, &body, step.fetch.as_ref(), diff, cx)
        });
        div()
            .group(hover)
            .px_0p5()
            .when(!step.nested, |this| this.py_0p5())
            .child(head)
            .children(body)
            .into_any_element()
    }

    /// A label in which the title of a thread is clicked on its own.
    fn linked_label(
        &self,
        key: &RowKey,
        label: &str,
        title: &str,
        thread: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((before, after)) = label.rsplit_once(title) else {
            return plain(label);
        };
        let thread = thread.to_owned();
        let link = pressable(id(key, "reads"), strings::open_thread(title), &self.theme)
            .min_w_0()
            .truncate()
            .text_color(self.theme.colors.foreground)
            .hover(|style| style.underline())
            .child(title.to_owned())
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.open_thread(None, &thread, cx);
            }));
        div()
            .min_w_0()
            .flex()
            .child(div().flex_shrink_0().child(before.to_owned()))
            .child(link)
            .child(div().flex_shrink_0().child(after.to_owned()))
            .into_any_element()
    }

    fn details(
        &mut self,
        key: &RowKey,
        body: &[Block],
        fetch: Option<&Fetch>,
        diff: Option<&ToolDiff>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Rc::clone(&self.theme);
        let is_thought = body.iter().any(|block| block.tone == Tone::Markdown);
        let mut blocks: Vec<AnyElement> = body
            .iter()
            .enumerate()
            .map(|(at, block)| self.block(key, at, block, cx))
            .collect();
        if is_thought {
            return div()
                .id(id(key, "thought"))
                .ml_7()
                .px_0p5()
                .py_1()
                .max_h(THOUGHT_HEIGHT)
                .overflow_y_scroll()
                .children(blocks)
                .into_any_element();
        }
        if let Some(diff) = diff.cloned() {
            let button = Button::new(id(key, "diff"))
                .label(strings::OPEN_DIFF)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .on_click(cx.listener(move |this, _, _, cx| this.open_diff(diff.clone(), cx)));
            // After the file and its counts, before the list of what moved.
            let at = blocks.len().min(1);
            blocks.insert(at, div().flex().child(button).into_any_element());
        }
        if let Some(fetch) = fetch {
            match self.detail(fetch, cx) {
                Fetched::Loaded(loaded) => {
                    for (at, block) in loaded.iter().enumerate() {
                        blocks.push(self.block(key, body.len() + at, block, cx));
                    }
                }
                Fetched::Failed(error) => blocks.push(
                    div()
                        .text_color(theme.colors.error)
                        .child(error)
                        .into_any_element(),
                ),
                Fetched::Loading => blocks.push(
                    div()
                        .text_color(theme.colors.muted_foreground)
                        .italic()
                        .child(strings::LOADING_OUTPUT)
                        .into_any_element(),
                ),
            }
        }
        div()
            .mt_0p5()
            .mb_1p5()
            .pb_2()
            .flex()
            .flex_col()
            .gap_1p5()
            .text_xs()
            .children(blocks)
            .into_any_element()
    }

    /// What the server left out of the step (`useTurnItemDetail`), asked for when it first shows.
    fn detail(&mut self, fetch: &Fetch, cx: &mut Context<Self>) -> Fetched {
        if let Some(held) = self.details.get(fetch) {
            return held.clone();
        }
        // An older version of the step.
        self.details.retain(|other, _| other.item != fetch.item);
        self.details.insert(fetch.clone(), Fetched::Loading);
        let payload = json!({
            "threadId": &*fetch.thread,
            "itemId": &*fetch.item,
            "revision": fetch.revision,
        });
        let fetch = fetch.clone();
        live::call(cx, GET_TURN_ITEM, payload, move |this, reply, cx| {
            if let Some(held) = this.details.get_mut(&fetch) {
                *held = match reply {
                    Ok(reply) => read_detail(reply),
                    Err(error) => Fetched::Failed(strings::output_failed(&error.to_string())),
                };
                cx.notify();
            }
        });
        Fetched::Loading
    }

    fn block(
        &mut self,
        key: &RowKey,
        at: usize,
        block: &Block,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Rc::clone(&self.theme);
        let colors = theme.colors;
        let name = block.name.clone();
        let name = name.map(|name| div().text_color(colors.muted_foreground).child(name));
        let frame = div().min_w_0().children(name);
        if block.tone == Tone::Markdown {
            let key = RowKey {
                item: Arc::clone(&key.item),
                part: DETAIL_PART + at,
            };
            return frame
                .text_sm()
                .line_height(relative(RELAXED))
                .text_color(colors.foreground)
                .child(self.markdown(&key, &block.text, None, cx))
                .into_any_element();
        }
        let tint = match block.tone {
            Tone::Error => colors.destructive,
            Tone::Plain => colors.foreground.opacity(0.85),
            _ => colors.muted_foreground,
        };
        let size = theme.typography.code_size;
        let code = frame
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(size)
            .line_height(relative(RELAXED))
            .text_color(tint);
        let name = id(key, &format!("block-{at}"));
        if let Some((added, removed)) = &block.counts {
            let count = |color: Hsla, text: String| div().text_xs().text_color(color).child(text);
            return code
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(base::SelectableText::new(name, block.text.to_string()))
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .font_family(theme.typography.interface_font_family.clone())
                        .child(count(theme.diff.addition, format!("+{added}")))
                        .child(count(theme.diff.deletion, format!("-{removed}"))),
                )
                .into_any_element();
        }
        if block.lines.is_empty() {
            let text = block.text.trim_end().to_owned();
            return code
                .child(base::SelectableText::new(name, text))
                .into_any_element();
        }
        let line_height = size * RELAXED;
        let height = (line_height * block.lines.len() as f32).min(LONG_TEXT_HEIGHT);
        let (text, lines) = (Arc::clone(&block.text), Arc::clone(&block.lines));
        let shown = uniform_list(name, lines.len(), move |range, _, _| {
            lines
                .get(range)
                .unwrap_or_default()
                .iter()
                .map(|line| {
                    let line = text.get(line.clone()).unwrap_or_default();
                    div()
                        .h(line_height)
                        .whitespace_nowrap()
                        .text_color(tint)
                        .child(line.to_owned())
                })
                .collect()
        })
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .h(height)
        .w_full();
        code.child(shown).into_any_element()
    }

    /// The row of a subagent in `V2LifecycleRow`.
    pub(in super::super) fn agent(
        &self,
        row: &TimelineRow,
        agent: &Agent,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = &self.theme;
        let colors = theme.colors;
        let tint = if agent.failed {
            colors.destructive
        } else {
            colors.muted_foreground
        };
        let status = (agent.detail.is_some() && !agent.is_done).then(|| {
            div()
                .flex_shrink_0()
                .text_xs()
                .text_color(tint)
                .child(agent.status.clone())
        });
        let place = agent.place.clone().map(|place| {
            div()
                .flex_shrink_0()
                .text_xs()
                .text_color(colors.muted_foreground)
                .child(place)
        });
        let title = div()
            .min_w_0()
            .truncate()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(colors.foreground)
            .child(agent.title.clone());
        let name = id(&row.key, "agent");
        let line = match agent.thread.clone() {
            Some(thread) => pressable(name, strings::open_thread(&agent.title), theme)
                .hover(move |style| style.bg(colors.accent.opacity(0.2)))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.open_subagent(&thread, window, cx)),
                ),
            None => div().id(name),
        };
        line.w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2p5()
            .px_2()
            .py_2()
            .child(self.agent_mark())
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .child(title)
                            .children(place),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme.typography.text_2xs)
                            .line_height(relative(RELAXED))
                            .text_color(tint)
                            .child(agent.detail.as_ref().unwrap_or(&agent.status).clone()),
                    ),
            )
            .children(status)
            .children(agent.thread.as_ref().map(|_| {
                Glyph::new(IconName::ChevronRight)
                    .size_3p5()
                    .flex_shrink_0()
                    .text_color(colors.muted_foreground.opacity(0.6))
            }))
            .into_any_element()
    }
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn shows_the_loaded_output_or_why_there_is_none() {
        let loaded = read_detail(json!({"item": {"type": "command_execution", "output": "hi"}}));
        let Fetched::Loaded(blocks) = loaded else {
            panic!("{loaded:?}");
        };
        assert_eq!(&*blocks[0].text, "hi");
        let failed = |reply| read_detail(reply);
        assert_eq!(
            failed(json!({"item": null})),
            Fetched::Failed("Couldn't load output: Output is no longer available.".into())
        );
        assert!(matches!(failed(json!([])), Fetched::Failed(_)));
    }
}
