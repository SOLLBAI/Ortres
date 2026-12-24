//! States shared by several constructs.
//!
//! Ported from micromark-factory-space 2.0.1, micromark-factory-destination 2.0.1,
//! micromark-factory-label 2.0.1, micromark-factory-title 2.0.1 and
//! micromark-factory-whitespace 2.0.1 (`index.js` of each).

use super::character::{
    Code, EOF, ascii_control, markdown_line_ending, markdown_line_ending_or_space, markdown_space,
};
use super::token::{ContentType, Kind};
use super::tokenizer::{Machine, Next, Step, Tokenize, Tokenizer, machine, nok, ok, to};

pub fn enter_chunk_string(t: &mut Tokenizer) {
    let token = t.enter(Kind::ChunkString);
    t.token_mut(token).content_type = Some(ContentType::String);
}

struct Space {
    kind: Kind,
    limit: usize,
    size: usize,
}

#[derive(Clone, Copy)]
enum SpaceState {
    Start,
    Prefix,
}

/// `factorySpace(effects, next, kind, max)`: up to `max - 1` spaces and tabs.
pub fn space<S>(kind: Kind, max: Option<usize>, next: Next<S>) -> Step<S> {
    let limit = max.map_or(usize::MAX, |max| max - 1);
    let space = Space {
        kind,
        limit,
        size: 0,
    };
    Step::Call(machine(space, SpaceState::Start), next, Next::Nok)
}

impl Tokenize for Space {
    type State = SpaceState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            SpaceState::Start => {
                if markdown_space(code) {
                    t.enter(self.kind);
                    to(SpaceState::Prefix)
                } else {
                    ok()
                }
            }
            SpaceState::Prefix => {
                if markdown_space(code) && self.size < self.limit {
                    self.size += 1;
                    t.consume(code);
                    to(SpaceState::Prefix)
                } else {
                    t.exit(self.kind);
                    ok()
                }
            }
        }
    }
}

struct Whitespace {
    seen: bool,
}

/// `factoryWhitespace(effects, next)`: spaces, tabs and line endings.
pub fn whitespace<S>(next: Next<S>) -> Step<S> {
    Step::Call(machine(Whitespace { seen: false }, ()), next, Next::Nok)
}

impl Tokenize for Whitespace {
    type State = ();

    fn step(&mut self, (): (), t: &mut Tokenizer, code: Code) -> Step<()> {
        if markdown_line_ending(code) {
            t.single(Kind::LineEnding, code);
            self.seen = true;
            return to(());
        }
        if markdown_space(code) {
            let kind = if self.seen {
                Kind::LinePrefix
            } else {
                Kind::LineSuffix
            };
            return space(kind, None, Next::To(()));
        }
        ok()
    }
}

#[derive(Clone, Copy)]
pub struct DestinationKinds {
    pub destination: Kind,
    pub literal: Kind,
    pub literal_marker: Kind,
    pub raw: Kind,
    pub string: Kind,
}

struct Destination {
    kinds: DestinationKinds,
    limit: usize,
    balance: usize,
}

#[derive(Clone, Copy)]
enum DestinationState {
    Start,
    EnclosedBefore,
    Enclosed,
    EnclosedEscape,
    Raw,
    RawEscape,
}

/// `factoryDestination(effects, next, nok, …, max)`.
pub fn destination(kinds: DestinationKinds, max: Option<usize>) -> Box<dyn Machine> {
    let destination = Destination {
        kinds,
        limit: max.unwrap_or(usize::MAX),
        balance: 0,
    };
    machine(destination, DestinationState::Start)
}

impl Tokenize for Destination {
    type State = DestinationState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use DestinationState::*;
        let kinds = self.kinds;
        match state {
            Start => {
                if code == 60 {
                    t.enter(kinds.destination);
                    t.enter(kinds.literal);
                    t.single(kinds.literal_marker, code);
                    return to(EnclosedBefore);
                }
                // ascii_control also covers line endings, tabs and virtual spaces.
                if code == EOF || code == 32 || code == 41 || ascii_control(code) {
                    return nok();
                }
                t.enter(kinds.destination);
                t.enter(kinds.raw);
                t.enter(kinds.string);
                enter_chunk_string(t);
                to(Raw)
            }
            EnclosedBefore => {
                if code == 62 {
                    t.single(kinds.literal_marker, code);
                    t.exit(kinds.literal);
                    t.exit(kinds.destination);
                    return ok();
                }
                t.enter(kinds.string);
                enter_chunk_string(t);
                to(Enclosed)
            }
            Enclosed => {
                if code == 62 {
                    t.exit(Kind::ChunkString);
                    t.exit(kinds.string);
                    return to(EnclosedBefore);
                }
                if code == EOF || code == 60 || markdown_line_ending(code) {
                    return nok();
                }
                t.consume(code);
                to(if code == 92 { EnclosedEscape } else { Enclosed })
            }
            EnclosedEscape => {
                if matches!(code, 60 | 62 | 92) {
                    t.consume(code);
                }
                to(Enclosed)
            }
            Raw => {
                if self.balance == 0
                    && (code == EOF || code == 41 || markdown_line_ending_or_space(code))
                {
                    t.exit(Kind::ChunkString);
                    t.exit(kinds.string);
                    t.exit(kinds.raw);
                    t.exit(kinds.destination);
                    return ok();
                }
                if self.balance < self.limit && code == 40 {
                    t.consume(code);
                    self.balance += 1;
                    return to(Raw);
                }
                if code == 41 {
                    t.consume(code);
                    self.balance -= 1;
                    return to(Raw);
                }
                if code == EOF || code == 32 || code == 40 || ascii_control(code) {
                    return nok();
                }
                t.consume(code);
                to(if code == 92 { RawEscape } else { Raw })
            }
            RawEscape => {
                if matches!(code, 40 | 41 | 92) {
                    t.consume(code);
                }
                to(Raw)
            }
        }
    }
}

struct Label {
    kind: Kind,
    marker: Kind,
    string: Kind,
    size: usize,
    seen: bool,
}

#[derive(Clone, Copy)]
enum LabelState {
    Start,
    AtBreak,
    Inside,
    Escape,
}

/// `factoryLabel(effects, next, nok, kind, marker, string)`: `[…]` without nested brackets.
pub fn label(kind: Kind, marker: Kind, string: Kind) -> Box<dyn Machine> {
    let label = Label {
        kind,
        marker,
        string,
        size: 0,
        seen: false,
    };
    machine(label, LabelState::Start)
}

impl Tokenize for Label {
    type State = LabelState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use LabelState::*;
        match state {
            Start => {
                t.enter(self.kind);
                t.single(self.marker, code);
                t.enter(self.string);
                to(AtBreak)
            }
            AtBreak => {
                if self.size > 999 || code == EOF || code == 91 || (code == 93 && !self.seen) {
                    return nok();
                }
                if code == 93 {
                    t.exit(self.string);
                    t.single(self.marker, code);
                    t.exit(self.kind);
                    return ok();
                }
                if markdown_line_ending(code) {
                    t.single(Kind::LineEnding, code);
                    return to(AtBreak);
                }
                enter_chunk_string(t);
                to(Inside)
            }
            Inside => {
                let ends = matches!(code, EOF | 91 | 93) || markdown_line_ending(code);
                if ends || self.size > 999 {
                    if !ends {
                        self.size += 1;
                    }
                    t.exit(Kind::ChunkString);
                    return to(AtBreak);
                }
                self.size += 1;
                t.consume(code);
                self.seen |= !markdown_space(code);
                to(if code == 92 { Escape } else { Inside })
            }
            Escape => {
                if matches!(code, 91..=93) {
                    t.consume(code);
                    self.size += 1;
                }
                to(Inside)
            }
        }
    }
}

struct Title {
    kind: Kind,
    marker_kind: Kind,
    string: Kind,
    marker: Code,
}

#[derive(Clone, Copy)]
enum TitleState {
    Start,
    Begin,
    AtBreak,
    Inside,
    Escape,
}

/// `factoryTitle(effects, next, nok, kind, marker, string)`.
pub fn title(kind: Kind, marker_kind: Kind, string: Kind) -> Box<dyn Machine> {
    let title = Title {
        kind,
        marker_kind,
        string,
        marker: EOF,
    };
    machine(title, TitleState::Start)
}

impl Tokenize for Title {
    type State = TitleState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use TitleState::*;
        match state {
            Start => {
                if !matches!(code, 34 | 39 | 40) {
                    return nok();
                }
                t.enter(self.kind);
                t.single(self.marker_kind, code);
                self.marker = if code == 40 { 41 } else { code };
                to(Begin)
            }
            Begin => {
                if code == self.marker {
                    t.single(self.marker_kind, code);
                    t.exit(self.kind);
                    return ok();
                }
                t.enter(self.string);
                to(AtBreak)
            }
            AtBreak => {
                if code == self.marker {
                    t.exit(self.string);
                    return to(Begin);
                }
                if code == EOF {
                    return nok();
                }
                if markdown_line_ending(code) {
                    t.single(Kind::LineEnding, code);
                    return space(Kind::LinePrefix, None, Next::To(AtBreak));
                }
                enter_chunk_string(t);
                to(Inside)
            }
            Inside => {
                if code == self.marker || code == EOF || markdown_line_ending(code) {
                    t.exit(Kind::ChunkString);
                    return to(AtBreak);
                }
                t.consume(code);
                to(if code == 92 { Escape } else { Inside })
            }
            Escape => {
                if code == self.marker || code == 92 {
                    t.consume(code);
                }
                to(Inside)
            }
        }
    }
}
