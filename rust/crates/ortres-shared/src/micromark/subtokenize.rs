//! Runs the tokenizers of nested content and puts their events in place.
//!
//! Ported from micromark-util-subtokenize 2.1.0, `index.js` and `lib/splice-buffer.js`,
//! and micromark 4.0.2, `lib/postprocess.js`.

use std::collections::HashMap;

use super::initialize::Initial;
use super::token::{ContentType, Event, Kind, TokenId};
use super::tokenizer::{Parser, Tokenizer};

pub fn postprocess(mut events: Vec<Event>, parser: &mut Parser) -> Vec<Event> {
    while !subtokenize(&mut events, parser) {}
    events
}

/// A list that is cheap to splice near the last splice: a gap buffer.
pub struct SpliceBuffer {
    left: Vec<Event>,
    /// Reversed.
    right: Vec<Event>,
}

impl SpliceBuffer {
    pub fn new(events: Vec<Event>) -> Self {
        let mut right = events;
        right.reverse();
        Self {
            left: Vec::new(),
            right,
        }
    }

    pub fn len(&self) -> usize {
        self.left.len() + self.right.len()
    }

    pub fn get(&self, index: usize) -> Option<Event> {
        match index.checked_sub(self.left.len()) {
            None => self.left.get(index).copied(),
            Some(after) => {
                let index = self.right.len().checked_sub(after + 1)?;
                self.right.get(index).copied()
            }
        }
    }

    fn set_cursor(&mut self, cursor: usize) {
        if cursor < self.left.len() {
            self.right.extend(self.left.drain(cursor..).rev());
        } else {
            let from = self.len().max(cursor) - cursor;
            self.left.extend(self.right.drain(from..).rev());
        }
    }

    pub fn splice(&mut self, start: usize, remove: usize, items: &[Event]) {
        self.set_cursor(start);
        let keep = self.right.len().saturating_sub(remove);
        self.right.truncate(keep);
        self.left.extend(items);
    }

    pub fn into_events(mut self) -> Vec<Event> {
        self.left.extend(self.right.into_iter().rev());
        self.left
    }
}

/// Tokenizes one level of nested content. Returns true when there was none.
pub fn subtokenize(all_events: &mut Vec<Event>, parser: &mut Parser) -> bool {
    // From the start of events that were put in place to the first event after them.
    let mut jumps: HashMap<usize, usize> = HashMap::new();
    let mut events = SpliceBuffer::new(std::mem::take(all_events));
    let mut done = true;
    let mut index = 0;
    while index < events.len() {
        while let Some(target) = jumps.get(&index) {
            index = *target;
        }
        let Some(event) = events.get(index) else {
            break;
        };
        let token = parser.token(event.token);
        // Mark the first text of a list item, for task list checks.
        if token.kind == Kind::ChunkFlow
            && let Some(flow) = token.flow
            && index
                .checked_sub(1)
                .and_then(|previous| events.get(previous))
                .is_some_and(|previous| parser.kind(previous) == Kind::ListItemPrefix)
        {
            mark_first_content_of_list_item(flow, parser);
        }

        let token = parser.token(event.token);
        if event.enter {
            if let Some(content_type) = token.content_type {
                subcontent(&mut events, index, content_type, parser, &mut jumps);
                done = false;
                continue;
            }
        } else if token.container {
            move_line_endings_out(&mut events, index, event, parser);
        }
        index += 1;
    }
    *all_events = events.into_events();
    done
}

fn mark_first_content_of_list_item(flow: usize, parser: &mut Parser) {
    let Parser { flows, tokens, .. } = parser;
    let events = &flows[flow];
    let kind = |index: usize, tokens: &[super::token::Token]| {
        events
            .get(index)
            .map(|event: &Event| tokens[event.token.0].kind)
    };
    let mut index = 0;
    if kind(index, tokens) == Some(Kind::LineEndingBlank) {
        index += 2;
    }
    if kind(index, tokens) != Some(Kind::Content) {
        return;
    }
    index += 1;
    while let Some(event) = events.get(index) {
        let token = &mut tokens[event.token.0];
        match token.kind {
            Kind::Content => return,
            Kind::ChunkText => {
                token.first_content_of_list_item = true;
                index += 1;
            }
            _ => {}
        }
        index += 1;
    }
}

/// Moves line endings at the end of a container after its exit, and marks the ones
/// before the last as blank.
fn move_line_endings_out(
    events: &mut SpliceBuffer,
    index: usize,
    event: Event,
    parser: &mut Parser,
) {
    let mut line_index: Option<(usize, TokenId)> = None;
    let mut other_index = index;
    while other_index > 0 {
        other_index -= 1;
        let Some(other) = events.get(other_index) else {
            break;
        };
        match parser.kind(other) {
            Kind::LineEnding | Kind::LineEndingBlank => {
                if other.enter {
                    if let Some((_, later)) = line_index {
                        parser.token_mut(later).kind = Kind::LineEndingBlank;
                    }
                    parser.token_mut(other.token).kind = Kind::LineEnding;
                    line_index = Some((other_index, other.token));
                }
            }
            Kind::LinePrefix | Kind::ListItemIndent => {}
            _ => break,
        }
    }
    if let Some((line_index, line)) = line_index {
        parser.token_mut(event.token).end = parser.token(line).start;
        let mut moved = vec![event];
        moved.extend((line_index..index).filter_map(|index| events.get(index)));
        events.splice(line_index, index - line_index + 1, &moved);
    }
}

/// Tokenizes linked chunks as one, and adds the new events of each to `jumps`.
fn subcontent(
    events: &mut SpliceBuffer,
    event_index: usize,
    content_type: ContentType,
    parser: &mut Parser,
    jumps: &mut HashMap<usize, usize>,
) {
    let Some(event) = events.get(event_index) else {
        return;
    };
    let mut positions = Vec::new();
    let mut chunks = Vec::new();
    let mut position = event_index;
    let mut current = Some(event.token);
    while let Some(id) = current {
        while events
            .get(position)
            .is_some_and(|candidate| candidate.token != id)
        {
            position += 1;
        }
        if position >= events.len() {
            break;
        }
        positions.push(position);
        chunks.push(id);
        position += 1;
        current = parser.token(id).next;
    }

    let child_events = if let Some(flow) = parser.token(event.token).flow {
        std::mem::take(&mut parser.flows[flow])
    } else {
        tokenize_chunks(&chunks, event.context, content_type, parser)
    };

    // Split the child's events where a chunk ends: after a token with a line ending.
    let mut breaks = vec![0];
    for (index, pair) in child_events.windows(2).enumerate() {
        let token = parser.token(pair[1].token);
        if !pair[1].enter
            && pair[0].enter
            && token.kind == parser.kind(pair[0])
            && token.start.line != token.end.line
        {
            breaks.push(index + 2);
        }
    }
    // The break after the last chunk, when it ends with a line ending, starts nothing.
    breaks.truncate(chunks.len());

    let mut sizes = Vec::with_capacity(breaks.len());
    for (index, from) in breaks.iter().enumerate().rev() {
        let until = breaks.get(index + 1).copied().unwrap_or(child_events.len());
        let slice = child_events.get(*from..until).unwrap_or_default();
        let Some(start) = positions.pop() else {
            break;
        };
        sizes.push((start, slice.len()));
        events.splice(start, 2, slice);
    }
    // Each earlier chunk moved the later ones: its two events became `size` events.
    let (mut added, mut removed) = (0, 0);
    for (start, size) in sizes.into_iter().rev() {
        let start = start + added - removed;
        if size > 0 {
            jumps.insert(start, start + size);
        }
        added += size;
        removed += 2;
    }
}

fn tokenize_chunks(
    chunks: &[TokenId],
    context: usize,
    content_type: ContentType,
    parser: &mut Parser,
) -> Vec<Event> {
    let Some(first) = chunks.first() else {
        return Vec::new();
    };
    let first = parser.token(*first);
    let (from, trailing) = (first.start, first.text_trailing);
    let mut tokenizer = Tokenizer::new(parser, Initial::from(content_type), from);
    parser.contexts[tokenizer.context].text_trailing = trailing;
    for (index, id) in chunks.iter().enumerate() {
        let token = parser.token(*id);
        let (start, end) = (token.start, token.end);
        let first_content = token.first_content_of_list_item;
        let ranges = parser.slice_ranges(context, start, end);
        if index > 0 {
            tokenizer.define_skip(start);
        }
        tokenizer.first_content_of_list_item = first_content;
        tokenizer.write(parser, &ranges, index + 1 == chunks.len());
        tokenizer.first_content_of_list_item = false;
    }
    tokenizer.events
}
