//! A scrolling list that lays out only the rows on screen. Rows keep their measured height; the
//! rest count with an estimate until they come into view, and are measured just before they are
//! drawn so that nothing on screen moves.

use std::ops::Range;

use eframe::egui::scroll_area::ScrollBarVisibility;
use eframe::egui::{IdSalt, Margin, Rect, ScrollArea, Ui, UiBuilder, Vec2, pos2, vec2};

use super::rows::{RowKey, Rows, TimelineRow};
use eframe::egui::emath::GuiRounding as _;

/// The web app's chat lane.
const LANE_WIDTH: f32 = 768.0;
const BOTTOM_PADDING: f32 = 16.0;
/// Rows far outside the window only to measure them: egui skips painting there.
const OFFSCREEN: f32 = 20_000.0;
/// A longer move than this many windows goes by estimates instead of measuring all in between.
const JUMP_WINDOWS: f32 = 3.0;
const AT_END_SLACK: f32 = 1.0;

/// A row and how far the top of the window is below its top; negative when the row starts lower.
#[derive(Clone, Debug, PartialEq)]
pub struct Anchor {
    pub key: RowKey,
    pub within: f32,
    index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Jump {
    PageUp,
    PageDown,
    Start,
    End,
}

/// What the reader did in one frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct Shown {
    pub scrolled_up: bool,
    /// Less than one window from the start.
    pub near_start: bool,
}

pub struct List {
    /// Where each row starts, then where the content ends.
    tops: Vec<f64>,
    stale_tops: bool,
    lead: f32,
    width: f32,
    window: f32,
    /// Stays at the end while text arrives.
    pub follow: bool,
    anchor: Option<Anchor>,
    /// The scroll offset of the last frame, and the one egui moved to since.
    drawn: f32,
    moved_to: f32,
    jump: Option<Jump>,
    #[cfg(test)]
    pub laid_out: usize,
}

impl Default for List {
    fn default() -> Self {
        Self {
            tops: Vec::new(),
            stale_tops: true,
            lead: 0.0,
            width: 0.0,
            window: 0.0,
            follow: true,
            anchor: None,
            drawn: 0.0,
            moved_to: 0.0,
            jump: None,
            #[cfg(test)]
            laid_out: 0,
        }
    }
}

type Draw<'a> = &'a mut dyn FnMut(&mut Ui, &mut TimelineRow);

impl List {
    /// Opens where the reader left.
    pub fn at(anchor: Anchor) -> Self {
        Self {
            follow: false,
            anchor: Some(anchor),
            ..Self::default()
        }
    }

    /// Where the reader is, unless at the end.
    pub fn anchor(&self) -> Option<&Anchor> {
        self.anchor.as_ref().filter(|_| !self.follow)
    }

    pub fn rows_changed(&mut self) {
        self.stale_tops = true;
    }

    pub fn jump(&mut self, jump: Jump) {
        self.jump = Some(jump);
    }

    /// Keeps the row at `index` where it is while rows below it come and go.
    pub fn hold(&mut self, key: RowKey, index: usize) {
        let Some(top) = self.tops.get(index) else {
            return;
        };
        self.follow = false;
        self.anchor = Some(Anchor {
            key,
            within: (f64::from(self.drawn) - top) as f32,
            index,
        });
    }

    #[cfg(test)]
    pub fn offset(&self) -> f32 {
        self.drawn
    }

    fn refresh_tops(&mut self, rows: &[TimelineRow]) {
        if !self.stale_tops {
            return;
        }
        self.stale_tops = false;
        self.tops.clear();
        self.tops.reserve(rows.len() + 1);
        let mut top = f64::from(self.lead);
        for row in rows {
            self.tops.push(top);
            top += f64::from(row.height);
        }
        self.tops.push(top);
    }

    fn end(&self) -> f64 {
        self.tops.last().copied().unwrap_or_default() + f64::from(BOTTOM_PADDING)
    }

    /// The row at this offset.
    fn index_at(&self, offset: f64) -> usize {
        let rows = self.tops.len().saturating_sub(1);
        self.tops[..rows]
            .partition_point(|top| *top <= offset)
            .saturating_sub(1)
    }

    fn lay_out(
        &mut self,
        ui: &mut Ui,
        row: &mut TimelineRow,
        at: Rect,
        probe: bool,
        draw: Draw<'_>,
    ) {
        #[cfg(test)]
        {
            self.laid_out += 1;
        }
        let mut child = ui.new_child(UiBuilder::new().id_salt((&row.key, probe)).max_rect(at));
        draw(&mut child, row);
        let height = child.min_rect().height();
        if !row.measured || height != row.height {
            row.height = height;
            row.measured = true;
            self.stale_tops = true;
        }
    }

    fn measure(&mut self, ui: &mut Ui, row: &mut TimelineRow, draw: Draw<'_>) -> f32 {
        if !row.measured {
            let y = ui.clip_rect().bottom() + OFFSCREEN;
            let at =
                Rect::from_min_size(pos2(ui.max_rect().left(), y), vec2(self.width, self.window));
            self.lay_out(ui, row, at, true, draw);
        }
        row.height
    }

    /// The offset that shows the end, with every row there measured.
    fn end_offset(&mut self, ui: &mut Ui, rows: &mut [TimelineRow], draw: Draw<'_>) -> f64 {
        let mut room = self.window - BOTTOM_PADDING;
        for row in rows.iter_mut().rev() {
            if room <= 0.0 {
                break;
            }
            room -= self.measure(ui, row, draw);
        }
        self.refresh_tops(rows);
        (self.end() - f64::from(self.window)).max(0.0)
    }

    /// Where this frame scrolls to: the reader's own movement, applied to the rows they see.
    fn target(&mut self, ui: &mut Ui, rows: &mut Rows, draw: Draw<'_>) -> f64 {
        self.refresh_tops(&rows.items);
        let mut moved = self.moved_to - self.drawn;
        let page = (self.window - 40.0).max(40.0);
        match self.jump.take() {
            Some(Jump::PageUp) => moved -= page.min(self.drawn),
            Some(Jump::PageDown) => moved += page,
            Some(Jump::Start) => moved = -self.drawn,
            Some(Jump::End) => self.follow = true,
            None => {}
        }
        if moved < -0.5 {
            self.follow = false;
        }
        let anchor = self.anchor.clone().filter(|_| !self.follow);
        let found = anchor.and_then(|anchor| {
            let index = rows.position(&anchor.key, anchor.index)?;
            Some((index, anchor.within))
        });
        let items = &mut rows.items[..];
        let Some((mut index, within)) = found else {
            // The row is gone, or this is the first frame.
            self.follow = true;
            return self.end_offset(ui, items, draw);
        };
        let mut within = within + moved;
        if moved.abs() > self.window * JUMP_WINDOWS {
            let offset = (self.tops[index] + f64::from(within)).max(0.0);
            index = self.index_at(offset);
            within = (offset - self.tops[index]) as f32;
        }
        while within < 0.0 && index > 0 {
            index -= 1;
            within += self.measure(ui, &mut items[index], draw);
        }
        while index + 1 < items.len() {
            let height = self.measure(ui, &mut items[index], draw);
            if within < height {
                break;
            }
            within -= height;
            index += 1;
        }
        if index == 0 {
            within = within.max(-self.lead);
        }
        let mut below = -within;
        for row in &mut items[index..] {
            if below > self.window {
                break;
            }
            below += self.measure(ui, row, draw);
        }
        self.refresh_tops(items);
        let offset = self.tops[index] + f64::from(within);
        if offset + f64::from(self.window + AT_END_SLACK) >= self.end() {
            self.follow = true;
            return self.end_offset(ui, items, draw);
        }
        offset.max(0.0)
    }

    /// Draws the rows in view below `lead`, a block of `lead_height` at the start.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        rows: &mut Rows,
        lead_height: f32,
        lead: impl FnOnce(&mut Ui),
        draw: Draw<'_>,
    ) -> Shown {
        let full = ui.available_size();
        let width = full.x.min(LANE_WIDTH);
        let side = ((full.x - width) / 2.0).floor();
        if width != self.width {
            self.width = width;
            for row in &mut rows.items {
                row.measured = false;
            }
        }
        if lead_height != self.lead {
            self.lead = lead_height;
            self.stale_tops = true;
        }
        self.window = full.y;
        let window = self.window;
        let before = self.drawn;
        let resting = self.moved_to;
        let target = self.target(ui, rows, draw);
        // Rubber-banding would read as a scroll the reader did not make.
        ui.spacing_mut().scroll.kinetic.rubber_band = false;
        let output = ScrollArea::vertical()
            .id_salt(IdSalt::new("timeline"))
            .auto_shrink(false)
            .animated(false)
            .content_margin(Margin::ZERO)
            .scroll_bar_visibility(ScrollBarVisibility::VisibleWhenNeeded)
            .vertical_scroll_offset(target as f32)
            .show_viewport(ui, |ui, viewport| {
                let origin = ui.clip_rect().min;
                ui.allocate_space(Vec2::new(full.x, self.end() as f32));
                let pixels = ui.pixels_per_point();
                let offset = f64::from(viewport.min.y);
                let place = |top: f64| {
                    let y = origin.y + (top - offset) as f32;
                    let at = pos2(origin.x + side, y.round_to_pixels(pixels));
                    Rect::from_min_size(at, vec2(width, window))
                };
                if viewport.min.y < self.lead {
                    let at = Rect::from_min_size(place(0.0).min, vec2(width, self.lead));
                    lead(&mut ui.new_child(UiBuilder::new().id_salt("lead").max_rect(at)));
                }
                self.draw_rows(
                    ui,
                    &mut rows.items,
                    viewport.min.y..viewport.max.y,
                    &place,
                    draw,
                );
            });
        self.moved_to = output.state.clamped_offset().y;
        Shown {
            scrolled_up: resting < before - 0.5,
            near_start: self.drawn < self.window,
        }
    }

    fn draw_rows(
        &mut self,
        ui: &mut Ui,
        rows: &mut [TimelineRow],
        view: Range<f32>,
        place: &dyn Fn(f64) -> Rect,
        draw: Draw<'_>,
    ) {
        self.drawn = view.start;
        if rows.is_empty() {
            self.anchor = None;
            return;
        }
        let (start, end) = (f64::from(view.start), f64::from(view.end));
        let first = self.index_at(start);
        let mut top = self.tops[first];
        // The first row that starts in view stays put when the one above it changes height, as a
        // table does once it knows its columns.
        let below = self.tops[first + 1];
        let half = start + f64::from(self.window) / 2.0;
        let anchor = if first + 1 < rows.len() && below < half {
            (first + 1, below)
        } else {
            (first, top)
        };
        for row in &mut rows[first..] {
            if top >= end {
                break;
            }
            self.lay_out(ui, row, place(top), false, draw);
            top += f64::from(row.height);
        }
        let (index, top) = anchor;
        self.anchor = Some(Anchor {
            key: rows[index].key.clone(),
            within: (start - top) as f32,
            index,
        });
    }
}
