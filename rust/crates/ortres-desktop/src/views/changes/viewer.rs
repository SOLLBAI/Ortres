//! Draws the files of a diff. Every line has one height, so where each file starts is known
//! without laying anything out, and a frame only touches the lines on screen.

use std::borrow::Cow;

use eframe::egui::scroll_area::ScrollBarVisibility;
use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{
    Align2, Color32, CursorIcon, FontId, Id, IdSalt, Key, Label, Margin, Modifiers, Rect, RichText,
    Role, ScrollArea, Sense, Stroke, StrokeKind, Ui, UiBuilder, Vec2, WidgetInfo, pos2, vec2,
};
use ortres_client::pull_request_diff_fold::{
    DiffFoldGroup, DiffFoldOverride, is_file_diff_collapsed, with_file_diff_fold,
};
use ortres_shared::diff_cut_lines::cut_line_note;

use super::patch::{Change, Document, File, LineKind};
use crate::i18n::{I18n, msg};
use crate::views::color;
use crate::views::timeline::tool_icon::chevron;
use crate::window_shell::ThemeTokens;

const HEADER_HEIGHT: f32 = 28.0;
const FILE_GAP: f32 = 6.0;
const CODE_TEXT: f32 = 12.0;
const PATH_TEXT: f32 = 13.0;
const LINE_SPACE: f32 = 2.0;
/// The same green as added lines in the timeline.
pub const ADDED: Color32 = Color32::from_rgb(34, 160, 84);
/// A longer line is cut: laying one out takes time and memory by its length.
const LONGEST_LINE: usize = 5_000;

/// Where each file starts and which are folded, worked out again only when either changes.
#[derive(Default)]
struct Places {
    /// The top of each file, then where the content ends. 64-bit: 32 bits lose whole pixels.
    tops: Vec<f64>,
    folded: Vec<bool>,
    /// The widest line of an open file, in characters.
    columns: usize,
}

#[derive(Default)]
pub struct Viewer {
    document: Option<Document>,
    places: Option<Places>,
    line_height: f32,
    offset: Vec2,
    window: f32,
    /// Where to scroll to in the next frame.
    scroll_to: Option<Vec2>,
    #[cfg(test)]
    pub drawn_lines: usize,
}

fn cut(text: &str) -> Cow<'_, str> {
    if text.len() <= LONGEST_LINE {
        return text.into();
    }
    let Some((at, _)) = text.char_indices().nth(LONGEST_LINE) else {
        return text.into();
    };
    let (shown, rest) = text.split_at(at);
    let note = cut_line_note(rest.chars().count() as u64);
    format!("{shown}{note}").into()
}

/// What stands in an open file that has no lines.
fn empty_note(file: &File) -> &'static str {
    if file.binary {
        msg("The file is binary and cannot be displayed as text.")
    } else {
        msg("No text diff for this file.")
    }
}

fn row_count(file: &File) -> usize {
    file.lines.len().max(1)
}

impl Viewer {
    pub fn document(&self) -> Option<&Document> {
        self.document.as_ref()
    }

    /// Shows another diff from its start.
    pub fn open(&mut self, document: Document) {
        self.document = Some(document);
        self.places = None;
        self.scroll_to = Some(Vec2::ZERO);
    }

    /// Shows a newer version of the same diff, with the file at the top kept there.
    pub fn replace(&mut self, document: Document, folds: &DiffFoldGroup) {
        let held = self.top_file().and_then(|(index, within)| {
            let file = self.document.as_ref()?.files.get(index)?;
            Some((file.key.clone(), within))
        });
        self.document = Some(document);
        self.places = None;
        self.place(folds);
        let (Some(document), Some(places)) = (&self.document, &self.places) else {
            return;
        };
        let found = held.and_then(|(key, within)| {
            let index = document.files.iter().position(|file| file.key == key)?;
            let height = places.tops[index + 1] - places.tops[index];
            Some(places.tops[index] + within.min(height - 1.0))
        });
        let top = found.unwrap_or(f64::from(self.offset.y)) as f32;
        self.scroll_to = Some(vec2(self.offset.x, top));
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Folds changed elsewhere, such as for every file.
    pub fn refold(&mut self, folds: &DiffFoldGroup) {
        let held = self.top_file();
        self.places = None;
        self.place(folds);
        if let (Some((index, _)), Some(places)) = (held, &self.places) {
            self.scroll_to = Some(vec2(self.offset.x, places.tops[index] as f32));
        }
    }

    pub fn all_folded(&self) -> bool {
        self.places
            .as_ref()
            .is_some_and(|places| !places.folded.is_empty() && !places.folded.contains(&false))
    }

    /// The file at the top of the window and how far the window is into it.
    fn top_file(&self) -> Option<(usize, f64)> {
        let places = self.places.as_ref()?;
        let offset = f64::from(self.offset.y);
        let index = places.file_at(offset)?;
        Some((index, (offset - places.tops[index]).max(0.0)))
    }

    fn header_height(document: &Document) -> f32 {
        if document.raw { 0.0 } else { HEADER_HEIGHT }
    }

    /// Works out where the files are, when that is not known.
    pub fn place(&mut self, folds: &DiffFoldGroup) {
        let Some(document) = self.document.as_ref().filter(|_| self.places.is_none()) else {
            return;
        };
        let mut places = Places::default();
        let mut top = 0.0;
        for file in &document.files {
            places.tops.push(top);
            let folded = !document.raw
                && is_file_diff_collapsed(&file.key, folds.fold_override, &folds.choices, false);
            places.folded.push(folded);
            top += f64::from(Self::header_height(document) + FILE_GAP);
            if !folded {
                top += row_count(file) as f64 * f64::from(self.line_height);
                places.columns = places.columns.max(file.columns as usize);
            }
        }
        places.tops.push(top);
        self.places = Some(places);
    }

    /// Scrolls with the keyboard while no field has it.
    fn read_keys(&mut self, ui: &Ui) {
        if ui.ctx().text_edit_focused() {
            return;
        }
        let page = (self.window - 2.0 * HEADER_HEIGHT).max(HEADER_HEIGHT);
        let end = self
            .places
            .as_ref()
            .and_then(|places| places.tops.last())
            .map_or(0.0, |end| (*end as f32 - self.window).max(0.0));
        for (key, top) in [
            (Key::PageUp, self.offset.y - page),
            (Key::PageDown, self.offset.y + page),
            (Key::Home, 0.0),
            (Key::End, end),
        ] {
            if ui.input_mut(|input| input.consume_key(Modifiers::NONE, key)) {
                self.scroll_to = Some(vec2(self.offset.x, top.clamp(0.0, end)));
            }
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        tokens: &ThemeTokens,
        i18n: &I18n,
        folds: &mut DiffFoldGroup,
    ) {
        #[cfg(test)]
        {
            self.drawn_lines = 0;
        }
        let font = FontId::monospace(CODE_TEXT);
        let (height, glyph) =
            ui.fonts_mut(|fonts| (fonts.row_height(&font), fonts.glyph_width(&font, '0')));
        let line_height = (height + LINE_SPACE).ceil();
        if line_height != self.line_height {
            self.line_height = line_height;
            self.places = None;
        }
        self.place(folds);
        self.window = ui.available_height();
        self.read_keys(ui);
        let (Some(document), Some(places)) = (&self.document, &self.places) else {
            return;
        };
        let digits = document.last_line_number.max(1).ilog10() as f32 + 1.0;
        let pen = Pen {
            document,
            tokens,
            i18n,
            font,
            number_width: (digits + 1.0) * glyph,
            glyph,
        };
        let widest = places.columns.min(LONGEST_LINE + 40) as f32 * glyph;
        let content = vec2(
            pen.gutter() + widest + glyph,
            places.tops.last().copied().unwrap_or_default() as f32,
        );
        // A longer diff scrolled past the old one's end would spring back from there.
        ui.spacing_mut().scroll.kinetic.rubber_band = false;
        let mut area = ScrollArea::both()
            .id_salt(IdSalt::new("changes"))
            .auto_shrink(false)
            .animated(false)
            .content_margin(Margin::ZERO)
            .scroll_bar_visibility(ScrollBarVisibility::VisibleWhenNeeded);
        if let Some(offset) = self.scroll_to.take() {
            area = area.scroll_offset(offset);
        }
        let mut toggled = None;
        #[cfg(test)]
        let mut drawn_lines = 0;
        let output = area.show_viewport(ui, |ui, viewport| {
            let clip = ui.clip_rect();
            ui.allocate_space(content);
            let (start, end) = (f64::from(viewport.min.y), f64::from(viewport.max.y));
            let Some(first) = places.file_at(start) else {
                return;
            };
            let at = |top: f64| clip.top() + (top - start) as f32;
            for index in first..document.files.len() {
                let top = places.tops[index];
                if top >= end {
                    break;
                }
                let file = &document.files[index];
                let header = Viewer::header_height(document);
                let body = top + f64::from(header);
                if !places.folded[index] {
                    let row = |y: f64| ((y - body) / f64::from(line_height)).max(0.0);
                    let rows = row(start) as usize..(row(end).ceil() as usize).min(row_count(file));
                    #[cfg(test)]
                    {
                        drawn_lines += rows.len();
                    }
                    for row in rows {
                        let y = at(body + row as f64 * f64::from(line_height));
                        let line = Rect::from_min_size(
                            pos2(clip.left(), y),
                            vec2(clip.width(), line_height),
                        );
                        pen.line(ui, line, (index, row), viewport.min.x);
                    }
                }
                if !document.raw {
                    // The header stays in view as long as any of its file does.
                    let last = places.tops[index + 1] - f64::from(header + FILE_GAP);
                    let y = at(start.clamp(top, last.max(top)));
                    let rect =
                        Rect::from_min_size(pos2(clip.left(), y), vec2(clip.width(), header));
                    if pen.header(ui, rect, file, places.folded[index]) {
                        toggled = Some(index);
                    }
                }
            }
        });
        self.offset = output.state.clamped_offset();
        #[cfg(test)]
        {
            self.drawn_lines = drawn_lines;
        }
        if let Some(index) = toggled {
            let folded = places.folded[index];
            let top = places.tops[index] as f32;
            with_file_diff_fold(
                &mut folds.choices,
                &document.files[index].key,
                Some(!folded),
            );
            // Folded from far down, the file would leave the window with its lines.
            if top < self.offset.y {
                self.scroll_to = Some(vec2(self.offset.x, top));
            }
            self.places = None;
            self.place(folds);
            ui.ctx().request_repaint();
        }
    }

    #[cfg(test)]
    pub fn offset(&self) -> Vec2 {
        self.offset
    }
}

/// Folds or opens every file, and forgets what was chosen one by one.
pub fn fold_all(folds: &mut DiffFoldGroup, folded: bool) {
    folds.choices.clear();
    folds.fold_override = Some(if folded {
        DiffFoldOverride::Folded
    } else {
        DiffFoldOverride::Expanded
    });
}

impl Places {
    /// The file this far down; the last one below the end.
    fn file_at(&self, offset: f64) -> Option<usize> {
        let tops = &self.tops[..self.folded.len()];
        (!tops.is_empty()).then(|| tops.partition_point(|top| *top <= offset).saturating_sub(1))
    }
}

/// How one diff is drawn.
struct Pen<'a> {
    document: &'a Document,
    tokens: &'a ThemeTokens,
    i18n: &'a I18n,
    font: FontId,
    number_width: f32,
    glyph: f32,
}

impl Pen<'_> {
    /// The room for both line numbers and the sign; a raw text has neither.
    fn gutter(&self) -> f32 {
        if self.document.raw {
            self.glyph
        } else {
            2.0 * self.number_width + 3.0 * self.glyph
        }
    }

    fn line(&self, ui: &mut Ui, at: Rect, (file, row): (usize, usize), scrolled: f32) {
        let muted = color(self.tokens.muted);
        let background = color(self.tokens.background);
        let removed = ui.visuals().error_fg_color;
        let file = &self.document.files[file];
        let Some(line) = file.lines.get(row) else {
            let note = self.i18n.t(empty_note(file));
            let left = at.left_center() + vec2(self.glyph, 0.0);
            let font = FontId::proportional(CODE_TEXT);
            ui.painter()
                .text(left, Align2::LEFT_CENTER, note, font, muted);
            return;
        };
        let (tint, fill, sign) = match line.kind {
            LineKind::Added => (ADDED, background.lerp_to_gamma(ADDED, 0.1), "+"),
            LineKind::Removed => (removed, background.lerp_to_gamma(removed, 0.1), "-"),
            LineKind::Hunk => (muted, color(self.tokens.card), ""),
            LineKind::Note => (muted, background, ""),
            LineKind::Context => (ui.visuals().text_color(), background, ""),
        };
        ui.painter().rect_filled(at, 0, fill);
        let text = self.document.text(file, line);
        if !text.is_empty() {
            let left = at.left() + self.gutter() - scrolled;
            let at = Rect::from_min_size(pos2(left, at.top() + LINE_SPACE / 2.0), at.size());
            let text = RichText::new(cut(text)).font(self.font.clone()).color(tint);
            // A label, so that it can be selected and copied.
            ui.new_child(UiBuilder::new().id_salt((&file.key, row)).max_rect(at))
                .add(Label::new(text).extend());
        }
        // Painted over the text, which scrolls under it.
        let gutter = Rect::from_min_size(at.min, vec2(self.gutter(), at.height()));
        ui.painter().rect_filled(gutter, 0, fill);
        let number = |right: f32, number: u32| {
            if number > 0 {
                ui.painter().text(
                    pos2(gutter.left() + right, at.center().y),
                    Align2::RIGHT_CENTER,
                    number,
                    self.font.clone(),
                    muted.gamma_multiply(0.75),
                );
            }
        };
        number(self.number_width, line.old);
        number(2.0 * self.number_width, line.new);
        if !sign.is_empty() {
            ui.painter().text(
                pos2(gutter.right() - 1.5 * self.glyph, at.center().y),
                Align2::CENTER_CENTER,
                sign,
                self.font.clone(),
                tint,
            );
        }
    }

    /// Returns whether the reader clicked it.
    fn header(&self, ui: &mut Ui, at: Rect, file: &File, folded: bool) -> bool {
        let muted = color(self.tokens.muted);
        let response = ui
            .interact(at, Id::unique(("changes-file", &file.key)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let fill = if response.hovered() {
            color(self.tokens.card).lerp_to_gamma(color(self.tokens.border), 0.6)
        } else {
            color(self.tokens.card)
        };
        let painter = ui.painter();
        painter.rect_filled(at, 0, fill);
        let border = Stroke::new(1.0, color(self.tokens.border));
        painter.hline(at.x_range(), at.bottom() - 0.5, border);
        if response.has_focus() {
            let stroke = ui.visuals().selection.stroke;
            painter.rect_stroke(at, 0, stroke, StrokeKind::Inside);
        }
        chevron(ui, at.left_center() + vec2(10.0, 0.0), !folded, muted);
        let removed = ui.visuals().error_fg_color;
        let (mark, tint) = match file.change {
            Change::Modified => ("M", muted),
            Change::Added => ("A", ADDED),
            Change::Deleted => ("D", removed),
            Change::Renamed => ("R", muted),
        };
        let mark_at = at.left_center() + vec2(26.0, 0.0);
        painter.text(
            mark_at,
            Align2::CENTER_CENTER,
            mark,
            self.font.clone(),
            tint,
        );
        let mut right = at.right() - 8.0;
        for (sign, count, tint) in [("−", file.removed, removed), ("+", file.added, ADDED)] {
            if count > 0 {
                let count = format!("{sign}{count}");
                let place = pos2(right, at.center().y);
                let drawn =
                    painter.text(place, Align2::RIGHT_CENTER, count, self.font.clone(), tint);
                right = drawn.left() - 6.0;
            }
        }
        let left = at.left() + 38.0;
        let format = |tint| TextFormat::simple(FontId::proportional(PATH_TEXT), tint);
        let mut job = LayoutJob::default();
        if let Some(previous) = &file.previous {
            job.append(&format!("{previous} → "), 0.0, format(muted));
        }
        job.append(&file.path, 0.0, format(color(self.tokens.foreground)));
        job.break_on_newline = false;
        job.wrap = TextWrapping::truncate_at_width((right - left - 6.0).max(0.0));
        let galley = painter.layout_job(job);
        let is_cut = galley.elided;
        let place = pos2(left, at.center().y - galley.size().y / 2.0);
        painter.galley(place, galley, muted);
        response.widget_info(|| {
            let message = if folded {
                self.i18n.with("Expand {path}", &[("path", &file.path)])
            } else {
                self.i18n.with("Collapse {path}", &[("path", &file.path)])
            };
            WidgetInfo::selected(Role::DisclosureTriangle, ui.is_enabled(), !folded, message)
        });
        let clicked = response.clicked();
        if is_cut {
            response.on_hover_text(&file.path);
        }
        clicked
    }
}
