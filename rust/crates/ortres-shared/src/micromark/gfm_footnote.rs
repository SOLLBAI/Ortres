//! Footnote definitions and calls.
//!
//! Ported from micromark-extension-gfm-footnote 2.1.0, `lib/syntax.js`.

use super::character::{Code, EOF, markdown_line_ending_or_space, normalize_identifier};
use super::constructs::Construct;
use super::factories::{enter_chunk_string, space};
use super::token::{ContentType, Event, Kind, TokenId};
use super::tokenizer::{
    Machine, Next, Step, Tokenize, Tokenizer, attempt, check, machine, nok, ok, ok_if, to,
};

/// The `]` of `![^a]`: an image start that became a footnote call.
pub struct PotentialFootnoteCall {
    label_start: Option<TokenId>,
}

impl PotentialFootnoteCall {
    pub fn start(t: &Tokenizer) -> Box<dyn Machine> {
        let label_start = t
            .events
            .iter()
            .rev()
            .map(|event| event.token)
            .find(|id| {
                matches!(
                    t.token(*id).kind,
                    Kind::LabelImage
                        | Kind::GfmFootnoteCall
                        | Kind::LabelLink
                        | Kind::Label
                        | Kind::Image
                        | Kind::Link
                )
            })
            .filter(|id| t.token(*id).kind == Kind::LabelImage);
        machine(Self { label_start }, ())
    }
}

impl Tokenize for PotentialFootnoteCall {
    type State = ();

    fn step(&mut self, (): (), t: &mut Tokenizer, code: Code) -> Step<()> {
        let Some(label_start) = self.label_start.filter(|id| t.token(*id).balanced) else {
            return nok();
        };
        let start = t.token(label_start).end;
        let text = t.parser.serialize_points(t.context, start, t.now());
        let identifier = normalize_identifier(&text);
        let defined = identifier
            .strip_prefix('^')
            .is_some_and(|name| t.parser.gfm_footnotes.contains(name));
        if !defined {
            return nok();
        }
        t.single(Kind::GfmFootnoteCallLabelMarker, code);
        ok()
    }
}

pub fn resolve_to_potential_footnote_call(mut events: Vec<Event>, t: &mut Tokenizer) -> Vec<Event> {
    let index = events
        .iter()
        .rposition(|event| event.enter && t.parser.kind(*event) == Kind::LabelImage);
    // From the image start: its enter, `!`, `[`, its exit, the text, and `]`.
    let Some(index) = index.filter(|index| index + 7 < events.len()) else {
        return events;
    };
    let context = t.context;
    let bracket = events[index + 3].token;
    let close = events[events.len() - 1].token;
    t.token_mut(events[index + 1].token).kind = Kind::Data;
    t.token_mut(bracket).kind = Kind::GfmFootnoteCallLabelMarker;
    let (bracket_start, bracket_end) = (t.token(bracket).start, t.token(bracket).end);
    let (close_start, close_end) = (t.token(close).start, t.token(close).end);
    let string_start = bracket_end.moved(1);
    let call = t
        .parser
        .add_token(Kind::GfmFootnoteCall, bracket_start, close_end);
    let marker = t
        .parser
        .add_token(Kind::GfmFootnoteCallMarker, bracket_end, string_start);
    let string = t
        .parser
        .add_token(Kind::GfmFootnoteCallString, string_start, close_start);
    let chunk = t
        .parser
        .add_token(Kind::ChunkString, string_start, close_start);
    t.token_mut(chunk).content_type = Some(ContentType::String);

    let mut replacement = vec![
        events[index + 1],
        events[index + 2],
        Event::enter(call, context),
        events[index + 3],
        events[index + 4],
    ];
    replacement.extend(Event::pair(marker, context));
    replacement.push(Event::enter(string, context));
    replacement.extend(Event::pair(chunk, context));
    replacement.push(Event::exit(string, context));
    replacement.extend(&events[events.len() - 2..]);
    replacement.push(Event::exit(call, context));
    events.truncate(index);
    events.extend(replacement);
    events
}

#[derive(Clone, Copy)]
pub enum FootnoteState {
    Start,
    AtMarker,
    Inside,
    Escape,
    LabelAfter,
}

pub struct FootnoteCall {
    size: usize,
}

impl FootnoteCall {
    pub fn start() -> Box<dyn Machine> {
        machine(Self { size: 0 }, FootnoteState::Start)
    }
}

/// Label text ends the construct here: too long, empty, or a character it cannot have.
/// Whitespace is one, so a label with any size has data.
fn label_breaks(size: usize, code: Code) -> bool {
    size > 999
        || (code == 93 && size == 0)
        || code == EOF
        || code == 91
        || markdown_line_ending_or_space(code)
}

impl Tokenize for FootnoteCall {
    type State = FootnoteState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use FootnoteState::*;
        match state {
            Start => {
                t.enter(Kind::GfmFootnoteCall);
                t.single(Kind::GfmFootnoteCallLabelMarker, code);
                to(AtMarker)
            }
            AtMarker => {
                if code != 94 {
                    return nok();
                }
                t.single(Kind::GfmFootnoteCallMarker, code);
                t.enter(Kind::GfmFootnoteCallString);
                enter_chunk_string(t);
                to(Inside)
            }
            Inside => {
                if label_breaks(self.size, code) {
                    return nok();
                }
                if code == 93 {
                    t.exit(Kind::ChunkString);
                    let token = t.exit(Kind::GfmFootnoteCallString);
                    let identifier = normalize_identifier(&t.serialize_token(token));
                    if !t.parser.gfm_footnotes.contains(&identifier) {
                        return nok();
                    }
                    t.single(Kind::GfmFootnoteCallLabelMarker, code);
                    t.exit(Kind::GfmFootnoteCall);
                    return ok();
                }
                self.size += 1;
                t.consume(code);
                to(if code == 92 { Escape } else { Inside })
            }
            Escape => {
                if matches!(code, 91..=93) {
                    t.consume(code);
                    self.size += 1;
                }
                to(Inside)
            }
            LabelAfter => ok(),
        }
    }
}

pub struct FootnoteDefinition {
    size: usize,
    identifier: String,
}

impl FootnoteDefinition {
    pub fn start() -> Box<dyn Machine> {
        let construct = Self {
            size: 0,
            identifier: String::new(),
        };
        machine(construct, FootnoteState::Start)
    }
}

impl Tokenize for FootnoteDefinition {
    type State = FootnoteState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use FootnoteState::*;
        match state {
            Start => {
                let token = t.enter(Kind::GfmFootnoteDefinition);
                t.token_mut(token).container = true;
                t.enter(Kind::GfmFootnoteDefinitionLabel);
                t.single(Kind::GfmFootnoteDefinitionLabelMarker, code);
                to(AtMarker)
            }
            AtMarker => {
                if code != 94 {
                    return nok();
                }
                t.single(Kind::GfmFootnoteDefinitionMarker, code);
                t.enter(Kind::GfmFootnoteDefinitionLabelString);
                enter_chunk_string(t);
                to(Inside)
            }
            Inside => {
                if label_breaks(self.size, code) {
                    return nok();
                }
                if code == 93 {
                    t.exit(Kind::ChunkString);
                    let token = t.exit(Kind::GfmFootnoteDefinitionLabelString);
                    self.identifier = normalize_identifier(&t.serialize_token(token));
                    t.single(Kind::GfmFootnoteDefinitionLabelMarker, code);
                    t.exit(Kind::GfmFootnoteDefinitionLabel);
                    return to(LabelAfter);
                }
                self.size += 1;
                t.consume(code);
                to(if code == 92 { Escape } else { Inside })
            }
            Escape => {
                if matches!(code, 91..=93) {
                    t.consume(code);
                    self.size += 1;
                }
                to(Inside)
            }
            LabelAfter => {
                if code != 58 {
                    return nok();
                }
                t.single(Kind::DefinitionMarker, code);
                t.parser
                    .gfm_footnotes
                    .insert(std::mem::take(&mut self.identifier));
                space(Kind::GfmFootnoteDefinitionWhitespace, None, Next::Ok)
            }
        }
    }
}

pub struct FootnoteContinuation;

#[derive(Clone, Copy)]
pub enum FootnoteContinuationState {
    Start,
    NotBlank,
}

impl FootnoteContinuation {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, FootnoteContinuationState::Start)
    }
}

impl Tokenize for FootnoteContinuation {
    type State = FootnoteContinuationState;

    fn step(&mut self, state: Self::State, _: &mut Tokenizer, _: Code) -> Step<Self::State> {
        match state {
            FootnoteContinuationState::Start => check(
                Construct::BlankLine,
                Next::Ok,
                Next::To(FootnoteContinuationState::NotBlank),
            ),
            FootnoteContinuationState::NotBlank => {
                attempt(Construct::FootnoteIndent, Next::Ok, Next::Nok)
            }
        }
    }
}

pub struct FootnoteIndent;

#[derive(Clone, Copy)]
pub enum FootnoteIndentState {
    Start,
    AfterPrefix,
}

impl FootnoteIndent {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, FootnoteIndentState::Start)
    }
}

impl Tokenize for FootnoteIndent {
    type State = FootnoteIndentState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, _: Code) -> Step<Self::State> {
        match state {
            FootnoteIndentState::Start => space(
                Kind::GfmFootnoteDefinitionIndent,
                Some(5),
                Next::To(FootnoteIndentState::AfterPrefix),
            ),
            FootnoteIndentState::AfterPrefix => {
                ok_if(t.tail_space(Kind::GfmFootnoteDefinitionIndent) == Some(4))
            }
        }
    }
}
