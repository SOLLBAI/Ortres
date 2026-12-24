//! `~~strikethrough~~`.
//!
//! Ported from micromark-extension-gfm-strikethrough 2.1.0, `lib/syntax.js`.

use super::character::{CharacterGroup, Code, classify_character};
use super::token::{Event, Kind};
use super::tokenizer::{
    Machine, Step, Tokenize, Tokenizer, machine, nok, ok, resolve_inside_span, to,
};

pub struct Strikethrough {
    previous: Code,
    size: usize,
}

#[derive(Clone, Copy)]
pub enum StrikethroughState {
    Start,
    More,
}

impl Strikethrough {
    pub fn start(t: &Tokenizer) -> Box<dyn Machine> {
        let construct = Self {
            previous: t.previous,
            size: 0,
        };
        machine(construct, StrikethroughState::Start)
    }
}

impl Tokenize for Strikethrough {
    type State = StrikethroughState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        if let StrikethroughState::Start = state {
            if self.previous == 126 && t.tail_kind() != Some(Kind::CharacterEscape) {
                return nok();
            }
            t.enter(Kind::StrikethroughSequenceTemporary);
            return to(StrikethroughState::More);
        }
        if code == 126 {
            if self.size > 1 {
                return nok();
            }
            t.consume(code);
            self.size += 1;
            return to(StrikethroughState::More);
        }
        if self.size < 2 && !t.parser.options.single_tilde {
            return nok();
        }
        let token = t.exit(Kind::StrikethroughSequenceTemporary);
        let before = classify_character(self.previous);
        let after = classify_character(code);
        let token = t.token_mut(token);
        token.open = after == CharacterGroup::Other
            || (after == CharacterGroup::Punctuation && before != CharacterGroup::Other);
        token.close = before == CharacterGroup::Other
            || (before == CharacterGroup::Punctuation && after != CharacterGroup::Other);
        ok()
    }
}

pub fn resolve_all_strikethrough(mut events: Vec<Event>, t: &mut Tokenizer) -> Vec<Event> {
    let mut index = 0;
    while index < events.len() {
        let closer = events[index];
        let token = t.token(closer.token);
        if closer.enter && token.kind == Kind::StrikethroughSequenceTemporary && token.close {
            let size = token.size();
            let opener = events[..index].iter().rposition(|event| {
                let token = t.token(event.token);
                !event.enter
                    && token.kind == Kind::StrikethroughSequenceTemporary
                    && token.open
                    && token.size() == size
            });
            if let Some(open) = opener {
                index = resolve_pair(&mut events, open, index, t);
                continue;
            }
        }
        index += 1;
    }
    for event in &events {
        let token = t.token_mut(event.token);
        if token.kind == Kind::StrikethroughSequenceTemporary {
            token.kind = Kind::Data;
        }
    }
    events
}

/// Returns the index to go on from.
fn resolve_pair(events: &mut Vec<Event>, open: usize, index: usize, t: &mut Tokenizer) -> usize {
    let context = t.context;
    let (opener, closer) = (events[open].token, events[index].token);
    t.token_mut(opener).kind = Kind::StrikethroughSequence;
    t.token_mut(closer).kind = Kind::StrikethroughSequence;
    let (start, text_start) = (t.token(opener).start, t.token(opener).end);
    let (text_end, end) = (t.token(closer).start, t.token(closer).end);
    let group = t.parser.add_token(Kind::Strikethrough, start, end);
    let text = t
        .parser
        .add_token(Kind::StrikethroughText, text_start, text_end);

    let mut next = Vec::with_capacity(index - open + 8);
    next.push(Event::enter(group, context));
    next.extend(Event::pair(opener, context));
    next.push(Event::enter(text, context));
    next.extend(resolve_inside_span(events[open + 1..index].to_vec(), t));
    next.push(Event::exit(text, context));
    next.extend(Event::pair(closer, context));
    next.push(Event::exit(group, context));
    let from = open.saturating_sub(1);
    let resume = from + next.len();
    let until = (index + 2).min(events.len());
    events.splice(from..until, next);
    resume
}
