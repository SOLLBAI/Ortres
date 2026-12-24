//! Headings, thematic breaks, paragraphs and definitions.
//!
//! Ported from micromark-core-commonmark 2.0.3,
//! `lib/{heading-atx,setext-underline,thematic-break,content,definition}.js`.

use super::character::{
    Code, EOF, markdown_line_ending, markdown_line_ending_or_space, markdown_space,
    normalize_identifier,
};
use super::constructs::Construct;
use super::factories::{DestinationKinds, destination, label, space, title, whitespace};
use super::subtokenize::subtokenize;
use super::token::{ContentType, Event, Kind, TokenId};
use super::tokenizer::{
    Machine, Next, Step, Tokenize, Tokenizer, attempt, check, interrupt, machine, nok, ok, ok_if,
    to,
};

pub struct HeadingAtx {
    size: usize,
}

#[derive(Clone, Copy)]
pub enum HeadingAtxState {
    Start,
    SequenceOpen,
    AtBreak,
    SequenceFurther,
    Data,
}

impl HeadingAtx {
    pub fn start() -> Box<dyn Machine> {
        machine(Self { size: 0 }, HeadingAtxState::Start)
    }
}

impl Tokenize for HeadingAtx {
    type State = HeadingAtxState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use HeadingAtxState::*;
        match state {
            Start => {
                t.enter(Kind::AtxHeading);
                t.enter(Kind::AtxHeadingSequence);
                to(SequenceOpen)
            }
            SequenceOpen => {
                if code == 35 && self.size < 6 {
                    self.size += 1;
                    t.consume(code);
                    return to(SequenceOpen);
                }
                if code == EOF || markdown_line_ending_or_space(code) {
                    t.exit(Kind::AtxHeadingSequence);
                    return to(AtBreak);
                }
                nok()
            }
            AtBreak => {
                if code == 35 {
                    t.enter(Kind::AtxHeadingSequence);
                    return to(SequenceFurther);
                }
                if code == EOF || markdown_line_ending(code) {
                    t.exit(Kind::AtxHeading);
                    return ok();
                }
                if markdown_space(code) {
                    return space(Kind::Whitespace, None, Next::To(AtBreak));
                }
                t.enter(Kind::AtxHeadingText);
                to(Data)
            }
            SequenceFurther => {
                if code == 35 {
                    t.consume(code);
                    return to(SequenceFurther);
                }
                t.exit(Kind::AtxHeadingSequence);
                to(AtBreak)
            }
            Data => {
                if code == EOF || code == 35 || markdown_line_ending_or_space(code) {
                    t.exit(Kind::AtxHeadingText);
                    return to(AtBreak);
                }
                t.consume(code);
                to(Data)
            }
        }
    }
}

pub fn resolve_heading_atx(mut events: Vec<Event>, t: &mut Tokenizer) -> Vec<Event> {
    let is = |index: usize, kind: Kind| {
        events
            .get(index)
            .is_some_and(|event| t.parser.kind(*event) == kind)
    };
    let mut content_end = events.len().saturating_sub(2);
    let mut content_start = 3;
    if is(content_start, Kind::Whitespace) {
        content_start += 2;
    }
    if content_end > content_start + 2 && is(content_end, Kind::Whitespace) {
        content_end -= 2;
    }
    if is(content_end, Kind::AtxHeadingSequence)
        && (content_start + 1 == content_end
            || (content_end > content_start + 4 && is(content_end - 2, Kind::Whitespace)))
    {
        content_end -= if content_start + 1 == content_end {
            2
        } else {
            4
        };
    }
    if content_end > content_start && content_end < events.len() {
        let context = t.context;
        let start = t.token(events[content_start].token).start;
        let end = t.token(events[content_end].token).end;
        let content = t.parser.add_token(Kind::AtxHeadingText, start, end);
        let text = t.parser.add_token(Kind::ChunkText, start, end);
        t.token_mut(text).content_type = Some(ContentType::Text);
        events.splice(
            content_start..=content_end,
            [
                Event::enter(content, context),
                Event::enter(text, context),
                Event::exit(text, context),
                Event::exit(content, context),
            ],
        );
    }
    events
}

pub struct ThematicBreak {
    size: usize,
    marker: Code,
}

#[derive(Clone, Copy)]
pub enum ThematicBreakState {
    Start,
    AtBreak,
    Sequence,
}

impl ThematicBreak {
    pub fn start() -> Box<dyn Machine> {
        let construct = Self {
            size: 0,
            marker: EOF,
        };
        machine(construct, ThematicBreakState::Start)
    }
}

impl Tokenize for ThematicBreak {
    type State = ThematicBreakState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use ThematicBreakState::*;
        match state {
            Start => {
                t.enter(Kind::ThematicBreak);
                self.marker = code;
                to(AtBreak)
            }
            AtBreak => {
                if code == self.marker {
                    t.enter(Kind::ThematicBreakSequence);
                    return to(Sequence);
                }
                if self.size >= 3 && (code == EOF || markdown_line_ending(code)) {
                    t.exit(Kind::ThematicBreak);
                    return ok();
                }
                nok()
            }
            Sequence => {
                if code == self.marker {
                    t.consume(code);
                    self.size += 1;
                    return to(Sequence);
                }
                t.exit(Kind::ThematicBreakSequence);
                space(Kind::Whitespace, None, Next::To(AtBreak))
            }
        }
    }
}

pub struct SetextUnderline {
    marker: Code,
}

#[derive(Clone, Copy)]
pub enum SetextUnderlineState {
    Start,
    Inside,
    After,
}

impl SetextUnderline {
    pub fn start() -> Box<dyn Machine> {
        machine(Self { marker: EOF }, SetextUnderlineState::Start)
    }
}

impl Tokenize for SetextUnderline {
    type State = SetextUnderlineState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use SetextUnderlineState::*;
        match state {
            Start => {
                let before = t
                    .events
                    .iter()
                    .rev()
                    .map(|event| t.parser.kind(*event))
                    .find(|kind| {
                        !matches!(kind, Kind::LineEnding | Kind::LinePrefix | Kind::Content)
                    });
                if t.is_lazy() || !(t.interrupting() || before == Some(Kind::Paragraph)) {
                    return nok();
                }
                t.enter(Kind::SetextHeadingLine);
                self.marker = code;
                t.enter(Kind::SetextHeadingLineSequence);
                to(Inside)
            }
            Inside => {
                if code == self.marker {
                    t.consume(code);
                    return to(Inside);
                }
                t.exit(Kind::SetextHeadingLineSequence);
                space(Kind::LineSuffix, None, Next::To(After))
            }
            After => {
                if code == EOF || markdown_line_ending(code) {
                    t.exit(Kind::SetextHeadingLine);
                    return ok();
                }
                nok()
            }
        }
    }
}

pub fn resolve_to_setext_underline(mut events: Vec<Event>, t: &mut Tokenizer) -> Vec<Event> {
    let mut content = None;
    let mut text = None;
    let mut definition = None;
    let mut index = events.len();
    while index > 0 {
        index -= 1;
        let event = events[index];
        match t.parser.kind(event) {
            Kind::Content if event.enter => {
                content = Some(index);
                break;
            }
            Kind::Paragraph if event.enter => text = Some(index),
            Kind::Content => {
                events.remove(index);
            }
            Kind::Definition if !event.enter && definition.is_none() => definition = Some(index),
            _ => {}
        }
    }
    let (Some(content), Some(text), Some(last)) = (content, text, events.last().copied()) else {
        return events;
    };
    let context = t.context;
    let content_token = events[content].token;
    let start = t.token(content_token).start;
    let end = t.token(last.token).end;
    let heading = t.parser.add_token(Kind::SetextHeading, start, end);
    t.token_mut(events[text].token).kind = Kind::SetextHeadingText;
    if let Some(definition) = definition {
        let definition_end = t.token(events[definition].token).end;
        events.insert(text, Event::enter(heading, context));
        events.insert(definition + 1, Event::exit(content_token, context));
        t.token_mut(content_token).end = definition_end;
    } else {
        events[content].token = heading;
    }
    events.push(Event::exit(heading, context));
    events
}

/// The `content` construct: paragraphs and definitions, split up later.
pub struct ContentChunks {
    previous: Option<TokenId>,
}

#[derive(Clone, Copy)]
pub enum ContentChunksState {
    Start,
    Inside,
    End,
    Continue,
}

impl ContentChunks {
    pub fn start() -> Box<dyn Machine> {
        machine(Self { previous: None }, ContentChunksState::Start)
    }

    fn enter_chunk(&mut self, t: &mut Tokenizer) {
        let token = t.enter(Kind::ChunkContent);
        t.token_mut(token).content_type = Some(ContentType::Content);
        if let Some(previous) = self.previous.replace(token) {
            t.token_mut(previous).next = Some(token);
        }
    }
}

impl Tokenize for ContentChunks {
    type State = ContentChunksState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use ContentChunksState::*;
        match state {
            Start => {
                t.enter(Kind::Content);
                self.enter_chunk(t);
                to(Inside)
            }
            Inside => {
                if code == EOF {
                    return to(End);
                }
                if markdown_line_ending(code) {
                    return check(
                        Construct::ContentContinuation,
                        Next::To(Continue),
                        Next::To(End),
                    );
                }
                t.consume(code);
                to(Inside)
            }
            End => {
                t.exit(Kind::ChunkContent);
                t.exit(Kind::Content);
                ok()
            }
            Continue => {
                t.consume(code);
                t.exit(Kind::ChunkContent);
                self.enter_chunk(t);
                to(Inside)
            }
        }
    }
}

pub fn resolve_content(mut events: Vec<Event>, t: &mut Tokenizer) -> Vec<Event> {
    subtokenize(&mut events, &mut t.parser);
    events
}

pub struct ContentContinuation;

#[derive(Clone, Copy)]
pub enum ContentContinuationState {
    StartLookahead,
    Prefixed,
}

impl ContentContinuation {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, ContentContinuationState::StartLookahead)
    }
}

impl Tokenize for ContentContinuation {
    type State = ContentContinuationState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            ContentContinuationState::StartLookahead => {
                t.exit(Kind::ChunkContent);
                t.single(Kind::LineEnding, code);
                space(
                    Kind::LinePrefix,
                    None,
                    Next::To(ContentContinuationState::Prefixed),
                )
            }
            ContentContinuationState::Prefixed => {
                if code == EOF || markdown_line_ending(code) {
                    return nok();
                }
                if t.tail_space(Kind::LinePrefix).is_some_and(|size| size >= 4) {
                    return ok();
                }
                interrupt(t.parser.options.flow(code), Next::Nok, Next::Ok)
            }
        }
    }
}

const DEFINITION_DESTINATION: DestinationKinds = DestinationKinds {
    destination: Kind::DefinitionDestination,
    literal: Kind::DefinitionDestinationLiteral,
    literal_marker: Kind::DefinitionDestinationLiteralMarker,
    raw: Kind::DefinitionDestinationRaw,
    string: Kind::DefinitionDestinationString,
};

/// The text of a finished label without its brackets.
pub fn label_text(t: &Tokenizer) -> String {
    let label = t
        .events
        .last()
        .map(|event| t.parser.serialize(*event))
        .unwrap_or_default();
    label
        .get(1..label.len().saturating_sub(1))
        .unwrap_or_default()
        .to_owned()
}

pub struct Definition {
    identifier: String,
}

#[derive(Clone, Copy)]
pub enum DefinitionState {
    Start,
    LabelAfter,
    MarkerAfter,
    DestinationBefore,
    DestinationAfter,
    After,
    AfterWhitespace,
}

impl Definition {
    pub fn start() -> Box<dyn Machine> {
        let construct = Self {
            identifier: String::new(),
        };
        machine(construct, DefinitionState::Start)
    }
}

impl Tokenize for Definition {
    type State = DefinitionState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use DefinitionState::*;
        match state {
            Start => {
                t.enter(Kind::Definition);
                let label = label(
                    Kind::DefinitionLabel,
                    Kind::DefinitionLabelMarker,
                    Kind::DefinitionLabelString,
                );
                Step::Call(label, Next::To(LabelAfter), Next::Nok)
            }
            LabelAfter => {
                if code != 58 {
                    return nok();
                }
                self.identifier = normalize_identifier(&label_text(t));
                t.single(Kind::DefinitionMarker, code);
                to(MarkerAfter)
            }
            MarkerAfter => whitespace(Next::To(DestinationBefore)),
            DestinationBefore => Step::Call(
                destination(DEFINITION_DESTINATION, None),
                Next::To(DestinationAfter),
                Next::Nok,
            ),
            DestinationAfter => attempt(
                Construct::DefinitionTitleBefore,
                Next::To(After),
                Next::To(After),
            ),
            After => space(Kind::Whitespace, None, Next::To(AfterWhitespace)),
            AfterWhitespace => {
                if code == EOF || markdown_line_ending(code) {
                    t.exit(Kind::Definition);
                    t.parser
                        .defined
                        .insert(std::mem::take(&mut self.identifier));
                    return ok();
                }
                nok()
            }
        }
    }
}

pub struct DefinitionTitleBefore;

#[derive(Clone, Copy)]
pub enum DefinitionTitleState {
    Before,
    BeforeMarker,
    After,
    AfterOptionalWhitespace,
}

impl DefinitionTitleBefore {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, DefinitionTitleState::Before)
    }
}

impl Tokenize for DefinitionTitleBefore {
    type State = DefinitionTitleState;

    fn step(&mut self, state: Self::State, _: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use DefinitionTitleState::*;
        match state {
            Before => {
                if markdown_line_ending_or_space(code) {
                    whitespace(Next::To(BeforeMarker))
                } else {
                    nok()
                }
            }
            BeforeMarker => {
                let title = title(
                    Kind::DefinitionTitle,
                    Kind::DefinitionTitleMarker,
                    Kind::DefinitionTitleString,
                );
                Step::Call(title, Next::To(After), Next::Nok)
            }
            After => space(Kind::Whitespace, None, Next::To(AfterOptionalWhitespace)),
            AfterOptionalWhitespace => ok_if(code == EOF || markdown_line_ending(code)),
        }
    }
}
