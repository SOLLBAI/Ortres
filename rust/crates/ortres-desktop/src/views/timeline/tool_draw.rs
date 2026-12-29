//! Draws steps of work, their groups and subagents.

use std::sync::Arc;

use eframe::egui::{
    Align, Button, Color32, CursorIcon, FontId, Frame, Label, Layout, Margin, Pos2, Response,
    RichText, Role, ScrollArea, Sense, Stroke, TextWrapMode, Ui, WidgetInfo,
    text::{LayoutJob, TextFormat},
    vec2,
};

use super::draw::{Painter, SMALL_TEXT};
use super::rows::RowKey;
use super::subagents::{Agent, AgentGroup};
use super::tool_detail::{Block, Fetch, Fetched, Tone};
use super::tool_groups::Group;
use super::tool_icon::{self, Icon};
use crate::views::color;

const ICON_SIZE: f32 = 13.0;
const ICON_SPACE: f32 = 16.0;
const CHEVRON_SPACE: f32 = 12.0;
const INDENT: f32 = 20.0;
const LEAST_DETAIL_WIDTH: f32 = 40.0;
const OPEN_CHAT_WIDTH: f32 = 90.0;
/// The most lines of a thought above what the agent does now.
const THOUGHT_LINES: usize = 4;
const LONG_TEXT_HEIGHT: f32 = 280.0;
const CODE_TEXT: f32 = 12.0;
const ADDED: Color32 = Color32::from_rgb(34, 160, 84);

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

struct ToolLine<'a> {
    icon: Icon,
    label: &'a str,
    detail: Option<&'a str>,
    failed: bool,
    detail_failed: bool,
    /// Whether what it stands for is open; `None` when a click does nothing.
    open: Option<bool>,
    /// Kept free at the right.
    reserved: f32,
    /// A part of the label that is clicked on its own.
    link: Option<&'a str>,
}

/// What of a line the reader clicked.
#[derive(Clone, Copy, Default)]
struct Clicked {
    line: bool,
    link: bool,
}

/// A label with one underlined part that is clicked on its own; it stays one line of text, so
/// it wraps and truncates as the others do. Returns whether that part was clicked.
fn linked_label(ui: &mut Ui, label: &str, link: &str, tint: Color32) -> (bool, Response) {
    let (before, after) = label.rsplit_once(link).unwrap_or((label, ""));
    let plain = TextFormat::simple(FontId::proportional(SMALL_TEXT), tint);
    let mut underlined = plain.clone();
    underlined.underline = Stroke::new(1.0, tint);
    let mut job = LayoutJob::default();
    job.append(before, 0.0, plain.clone());
    job.append(link, 0.0, underlined);
    job.append(after, 0.0, plain);
    let (at, galley, response) = Label::new(job)
        .selectable(false)
        .sense(Sense::click())
        .truncate()
        .layout_in_ui(ui);
    let title = before.chars().count()..before.chars().count() + link.chars().count();
    let is_on_title = |pointer: Pos2| {
        let cursor = galley.cursor_from_pos(pointer - at);
        title.contains(&cursor.index.0)
    };
    if response.hover_pos().is_some_and(is_on_title) {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let clicked = response.clicked() && response.interact_pointer_pos().is_some_and(is_on_title);
    ui.painter().galley(at, galley, tint);
    (clicked, response)
}

impl Painter<'_> {
    fn tool_line(&self, ui: &mut Ui, line: &ToolLine<'_>) -> Clicked {
        let muted = color(self.tokens.muted);
        let error = ui.visuals().error_fg_color;
        let sense = if line.open.is_some() {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (at, icon) = ui.allocate_exact_size(vec2(ICON_SPACE, ICON_SPACE), sense);
        let tint = if line.failed { error } else { muted };
        tool_icon::draw(ui, at.center(), ICON_SIZE, line.icon, tint);
        let mut clicked = icon.clicked();
        let gap = ui.spacing().item_spacing.x;
        let kept = line.reserved + CHEVRON_SPACE + gap;
        let mut link_clicked = false;
        ui.scope(|ui| {
            ui.set_max_width((ui.available_width() - kept).max(0.0));
            let linked = line.link.filter(|link| line.label.contains(link));
            let label = self.small(line.label).color(tint);
            let button = if let Some(link) = linked {
                let (clicked_link, button) = linked_label(ui, line.label, link, tint);
                link_clicked = clicked_link;
                button
            } else if line.open.is_some() {
                ui.add(Button::new(label).frame(false).truncate())
            } else {
                ui.add(Label::new(label).truncate())
            };
            let Some(open) = line.open else { return };
            button.widget_info(|| {
                let name = if line.failed {
                    self.i18n
                        .with("{label}, tool call failed", &[("label", line.label)])
                } else {
                    line.label.to_owned()
                };
                WidgetInfo::selected(Role::DisclosureTriangle, ui.is_enabled(), open, name)
            });
            clicked |= button.clicked() && !link_clicked;
        });
        let room = ui.available_width() - kept;
        if let Some(detail) = line.detail.filter(|_| room > LEAST_DETAIL_WIDTH) {
            let tint = if line.detail_failed {
                error
            } else {
                muted.gamma_multiply(0.75)
            };
            ui.scope(|ui| {
                ui.set_max_width(room);
                ui.add(Label::new(self.small(detail).color(tint)).truncate());
            });
        }
        if let Some(open) = line.open {
            let (at, chevron) =
                ui.allocate_exact_size(vec2(CHEVRON_SPACE, ICON_SPACE), Sense::click());
            tool_icon::chevron(ui, at.center(), open, muted);
            clicked |= chevron.clicked();
        }
        Clicked {
            line: clicked,
            link: link_clicked,
        }
    }

    fn toggle_step(&mut self, row: &RowKey, key: &str) {
        self.toggled_step = Some((row.clone(), key.to_owned()));
    }

    pub(super) fn tool_group(&mut self, ui: &mut Ui, row: &RowKey, group: &Group) {
        let line = ToolLine {
            icon: group.icon,
            label: &group.label,
            detail: None,
            failed: group.failed,
            detail_failed: false,
            open: Some(group.expanded),
            reserved: 0.0,
            link: None,
        };
        let thought = group.thought.as_ref();
        let mut clicked = thought.is_some_and(|thought| self.thought(ui, thought));
        clicked |= ui.horizontal(|ui| self.tool_line(ui, &line)).inner.line;
        if clicked {
            self.toggle_step(row, &group.key);
        }
    }

    /// Returns whether the reader clicked it.
    fn thought(&self, ui: &mut Ui, thought: &str) -> bool {
        let muted = color(self.tokens.muted);
        ui.horizontal_top(|ui| {
            let (at, icon) = ui.allocate_exact_size(vec2(ICON_SPACE, ICON_SPACE), Sense::click());
            tool_icon::draw(ui, at.center(), ICON_SIZE, Icon::Brain, muted);
            let font = FontId::proportional(SMALL_TEXT);
            let mut job = LayoutJob::simple(thought.to_owned(), font, muted, ui.available_width());
            job.wrap.max_rows = THOUGHT_LINES;
            let text = ui.add(Label::new(job).selectable(false).sense(Sense::click()));
            icon.clicked() || text.clicked()
        })
        .inner
    }

    /// The `thinking` row.
    pub(super) fn live(&mut self, ui: &mut Ui, label: &str) {
        ui.horizontal(|ui| {
            let (at, _) = ui.allocate_exact_size(vec2(ICON_SIZE, ICON_SIZE), Sense::hover());
            let muted = color(self.tokens.muted);
            tool_icon::draw(ui, at.center(), ICON_SIZE, Icon::Brain, muted);
            ui.add(Label::new(self.small(label)).truncate());
        });
    }

    pub(super) fn agent_group(&mut self, ui: &mut Ui, row: &RowKey, group: &AgentGroup) {
        let line = ToolLine {
            icon: Icon::Bot,
            label: &group.label,
            detail: Some(&group.statuses),
            failed: false,
            detail_failed: group.failed && !group.active,
            open: Some(group.expanded),
            reserved: 0.0,
            link: None,
        };
        if ui.horizontal(|ui| self.tool_line(ui, &line)).inner.line {
            self.toggle_step(row, &group.key);
        }
    }

    pub(super) fn step(&mut self, ui: &mut Ui, row: &RowKey, step: &StepRow) {
        let indent = if step.nested { INDENT } else { 0.0 };
        let margin = Margin {
            left: indent as i8,
            ..Margin::ZERO
        };
        if let Some(body) = step.body.as_ref().filter(|_| step.bare) {
            Frame::NONE.inner_margin(margin).show(ui, |ui| {
                for (index, block) in body.iter().enumerate() {
                    self.block(ui, index, block);
                }
            });
            return;
        }
        let line = ToolLine {
            icon: step.icon,
            label: &step.label,
            detail: step.detail.as_deref(),
            failed: step.failed,
            detail_failed: false,
            open: step.expands.then_some(step.body.is_some()),
            reserved: if step.thread.is_some() {
                OPEN_CHAT_WIDTH
            } else {
                0.0
            },
            link: step.reads.as_ref().map(|(title, _)| title.as_str()),
        };
        let clicked = ui
            .horizontal(|ui| {
                ui.add_space(indent);
                let clicked = self.tool_line(ui, &line);
                if let Some(thread) = &step.thread {
                    let label = self.small(self.i18n.t("Open chat"));
                    if ui.add(Button::new(label)).clicked() {
                        self.opened_thread = Some(thread.clone());
                    }
                }
                clicked
            })
            .inner;
        if clicked.link
            && let Some((_, thread)) = &step.reads
        {
            self.opened_thread = Some(thread.clone());
        }
        if clicked.line {
            self.toggle_step(row, &step.key);
        }
        if let Some(body) = &step.body {
            Frame::NONE
                .inner_margin(margin)
                .show(ui, |ui| self.details(ui, body, step.fetch.as_ref()));
        }
    }

    fn details(&mut self, ui: &mut Ui, body: &[Block], fetch: Option<&Fetch>) {
        Frame::new()
            .fill(color(self.tokens.card))
            .stroke(Stroke::new(1.0, color(self.tokens.border)))
            .corner_radius(8)
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                for (index, block) in body.iter().enumerate() {
                    self.block(ui, index, block);
                }
                let Some(fetch) = fetch else { return };
                match self.fetched.get(fetch) {
                    Some(Fetched::Loaded(blocks)) => {
                        for (index, block) in blocks.iter().enumerate() {
                            self.block(ui, body.len() + index, block);
                        }
                    }
                    Some(Fetched::Failed(error)) => {
                        let error = self.small(error).color(ui.visuals().error_fg_color);
                        ui.add(Label::new(error).wrap());
                    }
                    waiting => {
                        ui.label(self.small(self.i18n.t("Loading output…")).italics());
                        if waiting.is_none() {
                            self.asked_details.push(fetch.clone());
                        }
                    }
                }
            });
    }

    fn block(&mut self, ui: &mut Ui, index: usize, block: &Block) {
        if let Some(name) = &block.name {
            ui.label(self.small(name).strong());
        }
        if block.tone == Tone::Markdown {
            self.markdown(ui, &block.text);
            return;
        }
        let tint = match block.tone {
            Tone::Error => ui.visuals().error_fg_color,
            Tone::Plain => ui.visuals().text_color(),
            _ => color(self.tokens.muted),
        };
        let code =
            |text: &str, tint: Color32| RichText::new(text).monospace().size(CODE_TEXT).color(tint);
        if block.lines.is_empty() {
            ui.add(Label::new(code(block.text.trim_end(), tint)).wrap());
            return;
        }
        let font = FontId::monospace(CODE_TEXT);
        let height = ui.fonts_mut(|fonts| fonts.row_height(&font));
        ScrollArea::both()
            .id_salt(index)
            .max_height(LONG_TEXT_HEIGHT)
            .auto_shrink([false, true])
            .animated(false)
            .show_rows(ui, height, block.lines.len(), |ui, shown| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.style_mut().wrap_mode = Some(TextWrapMode::Extend);
                for line in block.lines.get(shown).unwrap_or_default() {
                    let text = block.text.get(line.clone()).unwrap_or_default();
                    let tint = match text.as_bytes().first() {
                        Some(b'+') if block.tone == Tone::Patch => ADDED,
                        Some(b'-') if block.tone == Tone::Patch => ui.visuals().error_fg_color,
                        _ => tint,
                    };
                    // An empty label is lower than a line.
                    let text = if text.is_empty() { " " } else { text };
                    ui.add(Label::new(code(text, tint)).extend());
                }
            });
    }

    pub(super) fn agent(&mut self, ui: &mut Ui, agent: &Agent) {
        let muted = color(self.tokens.muted);
        let tint = if agent.failed {
            ui.visuals().error_fg_color
        } else {
            muted
        };
        ui.horizontal(|ui| {
            let (at, _) = ui.allocate_exact_size(vec2(ICON_SPACE, ICON_SPACE), Sense::hover());
            tool_icon::draw(ui, at.center(), ICON_SIZE, Icon::Bot, tint);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if agent.detail.is_some() && !agent.is_done {
                    ui.label(self.small(&agent.status).color(tint));
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let title = self
                        .small(&agent.title)
                        .color(color(self.tokens.foreground));
                    if let Some(thread) = &agent.thread {
                        let button = ui.add(Button::new(title).frame(false).truncate());
                        button.widget_info(|| {
                            let title = &[("title", &*agent.title)];
                            let name = self.i18n.with("Open {title}", title);
                            WidgetInfo::labeled(Role::Button, ui.is_enabled(), name)
                        });
                        if button.clicked() {
                            self.opened_thread = Some(thread.clone());
                        }
                    } else {
                        ui.add(Label::new(title).truncate());
                    }
                    if let Some(place) = &agent.place {
                        ui.add(Label::new(self.small(place)).truncate());
                    }
                });
            });
        });
        ui.horizontal(|ui| {
            ui.add_space(INDENT);
            let detail = agent.detail.as_ref().unwrap_or(&agent.status);
            ui.add(Label::new(self.small(detail).color(tint)).truncate());
        });
    }
}
