//! Tables.
//!
//! Ported from micromark-extension-gfm-table 2.1.1, `lib/{syntax,edit-map,infer}.js`.
//! The repository's patch of that package only matters with math, which is not parsed.

use std::collections::BTreeMap;

use super::character::{
    Code, EOF, markdown_line_ending, markdown_line_ending_or_space, markdown_space,
};
use super::factories::space;
use super::token::{Align, ContentType, Event, Kind, Point, TokenId};
use super::tokenizer::{Machine, Next, Step, Tokenize, Tokenizer, machine, nok, ok, to};

pub struct Table {
    size: usize,
    size_b: usize,
    seen: bool,
}

#[derive(Clone, Copy)]
pub enum TableState {
    Start,
    HeadRowStart,
    HeadRowBreak,
    HeadRowData,
    HeadRowEscape,
    HeadDelimiterStart,
    HeadDelimiterBefore,
    HeadDelimiterCellBefore,
    HeadDelimiterValueBefore,
    HeadDelimiterLeftAlignmentAfter,
    HeadDelimiterFiller,
    HeadDelimiterRightAlignmentAfter,
    HeadDelimiterCellAfter,
    BodyRowBreak,
    BodyRowData,
    BodyRowEscape,
}

impl Table {
    pub fn start() -> Box<dyn Machine> {
        let construct = Self {
            size: 0,
            size_b: 0,
            seen: false,
        };
        machine(construct, TableState::Start)
    }
}

impl Tokenize for Table {
    type State = TableState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use TableState::*;
        match state {
            Start => {
                let tail = t
                    .events
                    .iter()
                    .rev()
                    .map(|event| t.parser.kind(*event))
                    .find(|kind| !matches!(kind, Kind::LineEnding | Kind::LinePrefix));
                if matches!(tail, Some(Kind::TableHead | Kind::TableRow)) {
                    if t.is_lazy() {
                        return nok();
                    }
                    t.enter(Kind::TableRow);
                    return to(BodyRowBreak);
                }
                t.enter(Kind::TableHead);
                t.enter(Kind::TableRow);
                to(HeadRowStart)
            }
            HeadRowStart => {
                if code != 124 {
                    self.seen = true;
                    self.size_b += 1;
                }
                to(HeadRowBreak)
            }
            HeadRowBreak => {
                if code == EOF {
                    return nok();
                }
                if markdown_line_ending(code) {
                    if self.size_b <= 1 {
                        return nok();
                    }
                    self.size_b = 0;
                    t.set_interrupt(true);
                    t.exit(Kind::TableRow);
                    t.single(Kind::LineEnding, code);
                    return to(HeadDelimiterStart);
                }
                if markdown_space(code) {
                    return space(Kind::Whitespace, None, Next::To(HeadRowBreak));
                }
                self.size_b += 1;
                if self.seen {
                    self.seen = false;
                    self.size += 1;
                }
                if code == 124 {
                    t.single(Kind::TableCellDivider, code);
                    self.seen = true;
                    return to(HeadRowBreak);
                }
                t.enter(Kind::Data);
                to(HeadRowData)
            }
            HeadRowData | BodyRowData => {
                let head = matches!(state, HeadRowData);
                if matches!(code, EOF | 124) || markdown_line_ending_or_space(code) {
                    t.exit(Kind::Data);
                    return to(if head { HeadRowBreak } else { BodyRowBreak });
                }
                t.consume(code);
                to(match (code == 92, head) {
                    (true, true) => HeadRowEscape,
                    (true, false) => BodyRowEscape,
                    (false, _) => state,
                })
            }
            HeadRowEscape | BodyRowEscape => {
                if matches!(code, 92 | 124) {
                    t.consume(code);
                }
                to(if matches!(state, HeadRowEscape) {
                    HeadRowData
                } else {
                    BodyRowData
                })
            }
            HeadDelimiterStart => {
                t.set_interrupt(false);
                if t.is_lazy() {
                    return nok();
                }
                t.enter(Kind::TableDelimiterRow);
                self.seen = false;
                space(Kind::LinePrefix, Some(4), Next::To(HeadDelimiterBefore))
            }
            HeadDelimiterBefore => match code {
                45 | 58 => to(HeadDelimiterValueBefore),
                124 => {
                    self.seen = true;
                    t.single(Kind::TableCellDivider, code);
                    to(HeadDelimiterCellBefore)
                }
                _ => nok(),
            },
            HeadDelimiterCellBefore => {
                space(Kind::Whitespace, None, Next::To(HeadDelimiterValueBefore))
            }
            HeadDelimiterValueBefore => match code {
                58 => {
                    self.size_b += 1;
                    self.seen = true;
                    t.single(Kind::TableDelimiterMarker, code);
                    to(HeadDelimiterLeftAlignmentAfter)
                }
                45 => {
                    self.size_b += 1;
                    to(HeadDelimiterLeftAlignmentAfter)
                }
                _ if code == EOF || markdown_line_ending(code) => to(HeadDelimiterCellAfter),
                _ => nok(),
            },
            HeadDelimiterLeftAlignmentAfter => {
                if code == 45 {
                    t.enter(Kind::TableDelimiterFiller);
                    return to(HeadDelimiterFiller);
                }
                nok()
            }
            HeadDelimiterFiller => {
                if code == 45 {
                    t.consume(code);
                    return to(HeadDelimiterFiller);
                }
                t.exit(Kind::TableDelimiterFiller);
                if code == 58 {
                    self.seen = true;
                    t.single(Kind::TableDelimiterMarker, code);
                }
                to(HeadDelimiterRightAlignmentAfter)
            }
            HeadDelimiterRightAlignmentAfter => {
                space(Kind::Whitespace, None, Next::To(HeadDelimiterCellAfter))
            }
            HeadDelimiterCellAfter => {
                if code == 124 {
                    return to(HeadDelimiterBefore);
                }
                let at_line_end = code == EOF || markdown_line_ending(code);
                if at_line_end && self.seen && self.size == self.size_b {
                    t.exit(Kind::TableDelimiterRow);
                    t.exit(Kind::TableHead);
                    return ok();
                }
                nok()
            }
            BodyRowBreak => {
                if code == 124 {
                    t.single(Kind::TableCellDivider, code);
                    return to(BodyRowBreak);
                }
                if code == EOF || markdown_line_ending(code) {
                    t.exit(Kind::TableRow);
                    return ok();
                }
                if markdown_space(code) {
                    return space(Kind::Whitespace, None, Next::To(BodyRowBreak));
                }
                t.enter(Kind::Data);
                to(BodyRowData)
            }
        }
    }
}

/// Edits by event index: how many events to drop there and what to put before the rest.
#[derive(Default)]
struct EditMap(BTreeMap<usize, (usize, Vec<Event>)>);

impl EditMap {
    fn add(&mut self, at: usize, remove: usize, add: impl IntoIterator<Item = Event>) {
        let edit = self.0.entry(at).or_default();
        edit.0 += remove;
        edit.1.extend(add);
    }

    fn consume(self, events: &[Event]) -> Vec<Event> {
        let mut result = Vec::with_capacity(events.len() + self.0.len());
        let mut copied = 0;
        for (at, (remove, add)) in self.0 {
            result.extend(events.get(copied..at).unwrap_or_default());
            result.extend(add);
            copied = at + remove;
        }
        result.extend(events.get(copied..).unwrap_or_default());
        result
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowKind {
    None,
    Head,
    Delimiter,
    Body,
}

/// Event indexes: the end of the previous cell, the start of the cell, and the start and
/// end of its content. Zero is not set.
type CellRange = [usize; 4];

struct TableResolver<'a> {
    events: &'a [Event],
    context: usize,
    map: EditMap,
    row_kind: RowKind,
    current_table: Option<TokenId>,
    current_body: Option<TokenId>,
    current_cell: Option<TokenId>,
}

pub fn resolve_table(events: Vec<Event>, t: &mut Tokenizer) -> Vec<Event> {
    let mut resolver = TableResolver {
        events: &events,
        context: t.context,
        map: EditMap::default(),
        row_kind: RowKind::None,
        current_table: None,
        current_body: None,
        current_cell: None,
    };
    let mut in_first_cell_awaiting_pipe = true;
    let mut last_cell: CellRange = [0; 4];
    let mut cell: CellRange = [0; 4];
    let mut after_head_awaiting_first_body_row = false;
    let mut last_table_end = 0;

    for (index, event) in events.iter().enumerate() {
        let (kind, start, end) = {
            let token = t.token(event.token);
            (token.kind, token.start, token.end)
        };
        let is_content = resolver.row_kind != RowKind::None
            && matches!(
                kind,
                Kind::Data | Kind::TableDelimiterMarker | Kind::TableDelimiterFiller
            );
        match kind {
            Kind::TableHead if event.enter => {
                after_head_awaiting_first_body_row = false;
                if last_table_end != 0 {
                    resolver.flush_table_end(last_table_end, t);
                    resolver.current_body = None;
                    last_table_end = 0;
                }
                let table = t.parser.add_token(Kind::Table, start, end);
                resolver.current_table = Some(table);
                let context = resolver.context;
                resolver.map.add(index, 0, [Event::enter(table, context)]);
            }
            Kind::TableHead => {
                after_head_awaiting_first_body_row = true;
                last_table_end = index;
            }
            Kind::TableRow | Kind::TableDelimiterRow if event.enter => {
                in_first_cell_awaiting_pipe = true;
                resolver.current_cell = None;
                last_cell = [0; 4];
                cell = [0, index + 1, 0, 0];
                if after_head_awaiting_first_body_row {
                    after_head_awaiting_first_body_row = false;
                    let body = t.parser.add_token(Kind::TableBody, start, end);
                    resolver.current_body = Some(body);
                    let context = resolver.context;
                    resolver.map.add(index, 0, [Event::enter(body, context)]);
                }
                resolver.row_kind = if kind == Kind::TableDelimiterRow {
                    RowKind::Delimiter
                } else if resolver.current_body.is_some() {
                    RowKind::Body
                } else {
                    RowKind::Head
                };
            }
            Kind::TableRow | Kind::TableDelimiterRow => {
                last_table_end = index;
                if last_cell[1] != 0 {
                    cell[0] = cell[1];
                    resolver.flush_cell(last_cell, Some(index), t);
                } else if cell[1] != 0 {
                    resolver.flush_cell(cell, Some(index), t);
                }
                resolver.row_kind = RowKind::None;
            }
            _ if is_content && event.enter => {
                in_first_cell_awaiting_pipe = false;
                if cell[2] == 0 {
                    if last_cell[1] != 0 {
                        cell[0] = cell[1];
                        resolver.flush_cell(last_cell, None, t);
                        last_cell = [0; 4];
                    }
                    cell[2] = index;
                }
            }
            _ if is_content => cell[3] = index,
            Kind::TableCellDivider if event.enter => {
                if in_first_cell_awaiting_pipe {
                    in_first_cell_awaiting_pipe = false;
                } else {
                    if last_cell[1] != 0 {
                        cell[0] = cell[1];
                        resolver.flush_cell(last_cell, None, t);
                    }
                    last_cell = cell;
                    cell = [last_cell[1], index, 0, 0];
                }
            }
            _ => {}
        }
    }
    if last_table_end != 0 {
        resolver.flush_table_end(last_table_end, t);
    }

    let events = resolver.map.consume(&events);
    for (index, event) in events.iter().enumerate() {
        if event.enter && t.parser.kind(*event) == Kind::Table {
            t.token_mut(event.token).align = gfm_table_align(&events[index..], t);
        }
    }
    events
}

impl TableResolver<'_> {
    fn point(&self, index: usize, t: &Tokenizer) -> Point {
        self.events.get(index).map_or_else(Point::default, |event| {
            let token = t.token(event.token);
            if event.enter { token.start } else { token.end }
        })
    }

    fn exit_cell(&mut self, index: usize, t: &mut Tokenizer) {
        if let Some(cell) = self.current_cell.take() {
            t.token_mut(cell).end = self.point(index, t);
            self.map.add(index, 0, [Event::exit(cell, self.context)]);
        }
    }

    fn flush_cell(&mut self, range: CellRange, row_end: Option<usize>, t: &mut Tokenizer) {
        let group = match self.row_kind {
            RowKind::Head => Kind::TableHeader,
            RowKind::Delimiter => Kind::TableDelimiter,
            RowKind::Body | RowKind::None => Kind::TableData,
        };
        // The divider before a cell also ends the previous cell.
        if range[0] != 0 {
            self.exit_cell(range[0], t);
        }
        let now = self.point(range[1], t);
        let cell = t.parser.add_token(group, now, now);
        self.current_cell = Some(cell);
        self.map
            .add(range[1], 0, [Event::enter(cell, self.context)]);

        let token_at = |index: usize| self.events.get(index).map(|event| event.token);
        if range[2] != 0
            && let (Some(first), Some(last)) = (token_at(range[2]), token_at(range[3]))
        {
            let start = self.point(range[2], t);
            let end = self.point(range[3], t);
            let value = t.parser.add_token(Kind::TableContent, start, end);
            self.map
                .add(range[2], 0, [Event::enter(value, self.context)]);
            if self.row_kind != RowKind::Delimiter {
                let content_end = t.token(last).end;
                let content = t.token_mut(first);
                content.end = content_end;
                content.kind = Kind::ChunkText;
                content.content_type = Some(ContentType::Text);
                if range[3] > range[2] + 1 {
                    self.map.add(range[2] + 1, range[3] - range[2] - 1, []);
                }
            }
            self.map
                .add(range[3] + 1, 0, [Event::exit(value, self.context)]);
        }
        if let Some(row_end) = row_end {
            self.exit_cell(row_end, t);
        }
    }

    fn flush_table_end(&mut self, index: usize, t: &mut Tokenizer) {
        let end = self.point(index, t);
        for token in [self.current_body, self.current_table]
            .into_iter()
            .flatten()
        {
            t.token_mut(token).end = end;
            self.map
                .add(index + 1, 0, [Event::exit(token, self.context)]);
        }
    }
}

/// `events` start at the table.
fn gfm_table_align(events: &[Event], t: &Tokenizer) -> Vec<Align> {
    let kind = |index: usize| events.get(index).map(|event| t.parser.kind(*event));
    let mut in_delimiter_row = false;
    let mut align = Vec::new();
    for (index, event) in events.iter().enumerate() {
        match t.parser.kind(*event) {
            Kind::TableDelimiterRow if event.enter => in_delimiter_row = true,
            Kind::TableDelimiterRow => break,
            Kind::TableContent if in_delimiter_row && event.enter => {
                align.push(if kind(index + 1) == Some(Kind::TableDelimiterMarker) {
                    Align::Left
                } else {
                    Align::None
                });
            }
            Kind::TableContent if in_delimiter_row => {
                if index > 0
                    && kind(index - 1) == Some(Kind::TableDelimiterMarker)
                    && let Some(last) = align.last_mut()
                {
                    *last = if *last == Align::Left {
                        Align::Center
                    } else {
                        Align::Right
                    };
                }
            }
            _ => {}
        }
    }
    align
}
