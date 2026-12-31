//! The screen of one terminal as shapes: cells keep their columns whatever font draws them.

use gpui_kit::*;

use super::screen::{At, Screen};
use crate::theme::Theme;
use crate::theme::terminal::{color, indexed};

/// Where the cells are, which the mouse and the server's size both need.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cells {
    pub origin: Point<Pixels>,
    pub width: Pixels,
    pub height: Pixels,
}

impl Cells {
    /// The cell under a point, held inside a screen of `rows` by `cols`.
    pub fn at(&self, position: Point<Pixels>, rows: u16, cols: u16) -> At {
        let index = |length: Pixels, cell: Pixels, count: u16| {
            if cell <= px(0.) {
                return 0;
            }
            // The cast saturates, and a point before the first cell is the first cell.
            ((f32::from(length) / f32::from(cell)).floor() as u16).min(count.saturating_sub(1))
        };
        (
            index(position.y - self.origin.y, self.height, rows),
            index(position.x - self.origin.x, self.width, cols),
        )
    }

    fn cell(&self, row: u16, col: u16, cols: u16) -> Bounds<Pixels> {
        let origin = point(
            self.origin.x + self.width * f32::from(col),
            self.origin.y + self.height * f32::from(row),
        );
        Bounds::new(origin, size(self.width * f32::from(cols), self.height))
    }
}

/// What one frame paints.
pub struct Frame {
    cells: Cells,
    backgrounds: Vec<PaintQuad>,
    text: Vec<(Point<Pixels>, ShapedLine)>,
    cursor: Option<PaintQuad>,
}

impl Frame {
    pub fn paint(self, window: &mut Window, cx: &mut App) {
        for quad in self.backgrounds {
            window.paint_quad(quad);
        }
        if let Some(quad) = self.cursor {
            window.paint_quad(quad);
        }
        for (origin, line) in self.text {
            // A line that cannot be painted leaves a gap; the next frame tries again.
            let _ = line.paint(origin, self.cells.height, TextAlign::Left, None, window, cx);
        }
    }
}

/// Text that is shaped together, from its first column on.
#[derive(Default)]
struct Segment {
    col: u16,
    text: String,
    runs: Vec<TextRun>,
}

impl Segment {
    fn push(&mut self, col: u16, text: &str, style: TextRun) {
        if self.text.is_empty() {
            self.col = col;
        }
        self.text.push_str(text);
        match self.runs.last_mut() {
            Some(last)
                if last.color == style.color
                    && last.font == style.font
                    && last.underline == style.underline =>
            {
                last.len += text.len();
            }
            _ => self.runs.push(TextRun {
                len: text.len(),
                ..style
            }),
        }
    }
}

fn cell_color(value: vt100::Color, theme: &Theme) -> Option<Hsla> {
    match value {
        vt100::Color::Default => None,
        vt100::Color::Idx(index) => Some(indexed(theme.appearance, index)),
        vt100::Color::Rgb(red, green, blue) => Some(color((red, green, blue))),
    }
}

pub fn frame(
    screen: &Screen,
    cells: Cells,
    selection: Option<(At, At)>,
    focused: bool,
    theme: &Theme,
    window: &mut Window,
) -> Frame {
    let (rows, cols) = screen.size();
    let vt = screen.vt();
    let family = theme.typography.terminal_font_family.clone();
    let base = font(family);
    let font_size = theme.typography.terminal_size;
    let foreground = theme.colors.terminal_foreground;
    let background = theme.colors.terminal_background;
    let selected = selection.map(|(one, other)| (one.min(other), one.max(other)));
    let cursor_at = (!vt.hide_cursor() && vt.scrollback() == 0).then(|| vt.cursor_position());

    let mut backgrounds = Vec::new();
    let mut text = Vec::new();
    let mut shape = |row: u16, segment: &mut Segment| {
        let segment = std::mem::take(segment);
        if segment.text.trim_end().is_empty() && segment.runs.iter().all(|r| r.underline.is_none())
        {
            return;
        }
        let line = window.text_system().shape_line(
            segment.text.into(),
            font_size,
            &segment.runs,
            Some(cells.width),
        );
        text.push((cells.cell(row, segment.col, 1).origin, line));
    };
    for row in 0..rows {
        let mut segment = Segment::default();
        for col in 0..cols {
            let Some(cell) = vt.cell(row, col) else {
                break;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let width = if cell.is_wide() { 2 } else { 1 };
            let mut fg = cell_color(cell.fgcolor(), theme).unwrap_or(foreground);
            let mut bg = cell_color(cell.bgcolor(), theme);
            if cell.inverse() {
                (fg, bg) = (bg.unwrap_or(background), Some(fg));
            }
            if cell.dim() {
                fg.a *= 0.6;
            }
            if let Some(bg) = bg {
                backgrounds.push(fill(cells.cell(row, col, width), bg));
            }
            if selected.is_some_and(|(start, end)| (row, col) >= start && (row, col) <= end) {
                backgrounds.push(fill(
                    cells.cell(row, col, width),
                    theme.colors.terminal_selection_background,
                ));
            }
            if focused && cursor_at == Some((row, col)) {
                fg = background;
            }
            let mut font = base.clone();
            if cell.bold() {
                font.weight = FontWeight::BOLD;
            }
            if cell.italic() {
                font.style = FontStyle::Italic;
            }
            let style = TextRun {
                len: 0,
                font,
                color: fg,
                background_color: None,
                underline: cell.underline().then(|| UnderlineStyle {
                    thickness: px(1.),
                    color: Some(fg),
                    wavy: false,
                }),
                strikethrough: None,
            };
            let contents = cell.contents();
            let contents = if contents.is_empty() { " " } else { contents };
            // A wide or combined character takes another width than one glyph in one cell.
            let alone = width == 2 || contents.chars().nth(1).is_some();
            if alone {
                shape(row, &mut segment);
            }
            segment.push(col, contents, style);
            if alone {
                shape(row, &mut segment);
            }
        }
        shape(row, &mut segment);
    }
    let cursor = cursor_at.map(|(row, col)| {
        let bounds = cells.cell(row, col.min(cols.saturating_sub(1)), 1);
        let color = theme.colors.terminal_cursor;
        if focused {
            fill(bounds, color)
        } else {
            outline(bounds, color, BorderStyle::Solid)
        }
    });
    Frame {
        cells,
        backgrounds,
        text,
        cursor,
    }
}
