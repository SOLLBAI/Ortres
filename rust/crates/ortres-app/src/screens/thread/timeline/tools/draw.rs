//! Draws steps of work, their groups and subagents (`TimelineWorkEntryRow.tsx`).

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::Icon as Glyph;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::store::Row;
use serde_json::{Value, json};

use super::super::draw::{chevron, id, pressable};
use super::super::lines::Line;
use super::super::rows::{RowKey, TimelineRow};
use super::super::strings;
use super::super::view::TimelineView;
use super::super::words::I18n;
use super::detail::{Block, Fetch, Fetched, Notes, Tone, output};
use super::groups::Group;
use super::icon::Icon;
use super::subagents::{Agent, AgentGroup};
use crate::live;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant};

/// The most lines of a thought above what the agent does now.
const THOUGHT_LINES: usize = 4;
/// How high a long output gets before it scrolls.
const LONG_TEXT_HEIGHT: Pixels = px(280.);
const CODE_LINE_HEIGHT: f32 = 1.5;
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

fn glyph(icon: Icon, color: Hsla) -> Glyph {
    Glyph::new(icon.name())
        .size_4()
        .flex_shrink_0()
        .text_color(color)
}

/// The icon, what the step did and the detail beside it.
struct ToolLine<'a> {
    icon: Icon,
    label: &'a str,
    detail: Option<&'a str>,
    failed: bool,
    detail_failed: bool,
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
    let tint = if line.failed {
        colors.tool_error_icon
    } else {
        colors.muted_foreground
    };
    let detail_tint = if line.detail_failed {
        colors.error
    } else {
        colors.muted_foreground.opacity(0.75)
    };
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
    row.min_w_0()
        .flex()
        .items_center()
        .gap_2()
        .py_0p5()
        .text_sm()
        .text_color(colors.muted_foreground)
        .child(glyph(line.icon, tint))
        .child(label)
        .children(line.detail.map(|detail| {
            div()
                .min_w_0()
                .truncate()
                .text_color(detail_tint)
                .child(detail.to_owned())
        }))
        .children(line.open.map(|open| chevron(open, theme)))
}

fn plain(label: &str) -> AnyElement {
    div()
        .min_w_0()
        .truncate()
        .child(label.to_owned())
        .into_any_element()
}

impl TimelineView {
    pub(in super::super) fn line(&self, line: &Line) -> AnyElement {
        let shown = ToolLine {
            icon: if line.failed { Icon::Alert } else { Icon::Zap },
            label: &line.label,
            detail: line.detail.as_deref(),
            failed: line.failed,
            detail_failed: false,
            open: None,
        };
        let name = SharedString::from("line");
        div()
            .pb_2()
            .child(tool_line(name, &shown, plain(&line.label), &self.theme))
            .into_any_element()
    }

    /// What the agent does while no step shows it.
    pub(in super::super) fn live(&self, label: &str) -> AnyElement {
        let muted = self.theme.colors.muted_foreground;
        div()
            .pb_2()
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .text_color(muted)
            .child(glyph(Icon::Brain, muted))
            .child(div().min_w_0().truncate().child(label.to_owned()))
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
            failed: group.failed,
            detail_failed: false,
            open: Some(group.expanded),
        };
        let muted = self.theme.colors.muted_foreground;
        let thought = group.thought.as_ref().map(|thought| {
            div()
                .flex()
                .items_start()
                .gap_2()
                .pb_1()
                .text_sm()
                .text_color(muted)
                .child(div().pt_0p5().child(glyph(Icon::Brain, muted)))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .line_clamp(THOUGHT_LINES)
                        .child(thought.clone()),
                )
        });
        let key = group.key.clone();
        let name = id(&row.key, "group");
        div()
            .pb_2()
            .children(thought)
            .child(
                tool_line(name, &line, plain(&group.label), &self.theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(&key, cx))),
            )
            .into_any_element()
    }

    pub(in super::super) fn agents(
        &self,
        row: &TimelineRow,
        group: &AgentGroup,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let line = ToolLine {
            icon: Icon::Bot,
            label: &group.label,
            detail: Some(&group.statuses),
            failed: false,
            detail_failed: group.failed && !group.active,
            open: Some(group.expanded),
        };
        let key = group.key.clone();
        let name = id(&row.key, "agents");
        div()
            .pb_2()
            .child(
                tool_line(name, &line, plain(&group.label), &self.theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(&key, cx))),
            )
            .into_any_element()
    }

    pub(in super::super) fn step(
        &mut self,
        row: &TimelineRow,
        step: &StepRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Rc::clone(&self.theme);
        let frame = div().pb_2().when(step.nested, |this| this.pl_6());
        if let Some(body) = step.body.as_ref().filter(|_| step.bare) {
            let blocks: Vec<AnyElement> = body
                .iter()
                .enumerate()
                .map(|(at, block)| self.block(&row.key, at, block, cx))
                .collect();
            return frame.children(blocks).into_any_element();
        }
        let line = ToolLine {
            icon: step.icon,
            label: &step.label,
            detail: step.detail.as_deref(),
            failed: step.failed,
            detail_failed: false,
            open: step.expands.then_some(step.body.is_some()),
        };
        let label = match &step.reads {
            Some((title, thread)) => self.linked_label(&row.key, &step.label, title, thread, cx),
            None => plain(&step.label),
        };
        let key = step.key.clone();
        let head = tool_line(id(&row.key, "step"), &line, label, &theme)
            .flex_1()
            .when(step.expands, |this| {
                this.on_click(cx.listener(move |this, _, _, cx| this.toggle(&key, cx)))
            });
        let open = step.thread.clone().map(|thread| {
            Button::new(id(&row.key, "open"))
                .label(strings::OPEN_CHAT)
                .variant(ButtonVariant::Link)
                .size(ButtonSize::Xs)
                .on_click(cx.listener(move |this, _, _, cx| this.open_thread(None, &thread, cx)))
        });
        let body = step
            .body
            .clone()
            .map(|body| self.details(&row.key, &body, step.fetch.as_ref(), cx));
        frame
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(head)
                    .children(open),
            )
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
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Rc::clone(&self.theme);
        let mut blocks: Vec<AnyElement> = body
            .iter()
            .enumerate()
            .map(|(at, block)| self.block(key, at, block, cx))
            .collect();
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
                        .italic()
                        .child(strings::LOADING_OUTPUT)
                        .into_any_element(),
                ),
            }
        }
        div()
            .mt_1()
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_1p5()
            .rounded(theme.sizes.radius_lg)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.card)
            .text_xs()
            .text_color(theme.colors.muted_foreground)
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
        let name = block.name.clone().map(|name| {
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.foreground)
                .child(name)
        });
        let frame = div().min_w_0().children(name);
        if block.tone == Tone::Markdown {
            let key = RowKey {
                item: Arc::clone(&key.item),
                part: DETAIL_PART + at,
            };
            return frame
                .text_sm()
                .child(self.markdown(&key, &block.text, None, cx))
                .into_any_element();
        }
        let tint = match block.tone {
            Tone::Error => colors.error,
            Tone::Plain => colors.foreground,
            _ => colors.muted_foreground,
        };
        let size = theme.typography.code_size;
        let code = frame
            .font_family(theme.typography.code_font_family.clone())
            .text_size(size)
            .line_height(relative(CODE_LINE_HEIGHT))
            .text_color(tint);
        let name = id(key, &format!("block-{at}"));
        if block.lines.is_empty() {
            let text = block.text.trim_end().to_owned();
            return code
                .child(base::SelectableText::new(name, text))
                .into_any_element();
        }
        let line_height = size * CODE_LINE_HEIGHT;
        let height = (line_height * block.lines.len() as f32).min(LONG_TEXT_HEIGHT);
        let (text, lines) = (Arc::clone(&block.text), Arc::clone(&block.lines));
        let is_patch = block.tone == Tone::Patch;
        let (added, removed) = (theme.diff.addition, theme.diff.deletion);
        let shown = uniform_list(name, lines.len(), move |range, _, _| {
            lines
                .get(range)
                .unwrap_or_default()
                .iter()
                .map(|line| {
                    let line = text.get(line.clone()).unwrap_or_default();
                    let tint = match line.as_bytes().first() {
                        Some(b'+') if is_patch => added,
                        Some(b'-') if is_patch => removed,
                        _ => tint,
                    };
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

    pub(in super::super) fn agent(
        &self,
        row: &TimelineRow,
        agent: &Agent,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = &self.theme;
        let tint = if agent.failed {
            theme.colors.error
        } else {
            theme.colors.muted_foreground
        };
        let title = match agent.thread.clone() {
            Some(thread) => {
                let label = strings::open_thread(&agent.title);
                pressable(id(&row.key, "agent"), label, theme)
                    .min_w_0()
                    .truncate()
                    .text_color(theme.colors.foreground)
                    .hover(|style| style.underline())
                    .child(agent.title.clone())
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.open_thread(None, &thread, cx)),
                    )
                    .into_any_element()
            }
            None => plain(&agent.title),
        };
        let status = (agent.detail.is_some() && !agent.is_done).then(|| {
            div()
                .flex_shrink_0()
                .text_color(tint)
                .child(agent.status.clone())
        });
        let place = agent.place.as_deref().map(plain);
        div()
            .pb_2()
            .pl_6()
            .text_sm()
            .text_color(theme.colors.muted_foreground)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(glyph(Icon::Bot, tint))
                    .child(title)
                    .children(place)
                    .child(div().flex_1())
                    .children(status),
            )
            .child(
                div()
                    .pl_6()
                    .truncate()
                    .text_color(tint)
                    .child(agent.detail.as_ref().unwrap_or(&agent.status).clone()),
            )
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
