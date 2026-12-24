//! Attention, autolinks, escapes, references, code and breaks.
//!
//! Ported from micromark-core-commonmark 2.0.3, `lib/{attention,autolink,character-escape,
//! character-reference,code-text,hard-break-escape,line-ending}.js`.

use super::character::{
    CharacterGroup, Code, EOF, ascii_alpha, ascii_alphanumeric, ascii_atext, ascii_control,
    ascii_digit, ascii_hex_digit, ascii_punctuation, classify_character, markdown_line_ending,
};
use super::decode::decode_named_character_reference;
use super::factories::space;
use super::token::{Event, Kind, TokenId};
use super::tokenizer::{
    Machine, Next, Step, Tokenize, Tokenizer, machine, nok, ok, resolve_inside_span, to,
};

pub struct Attention {
    marker: Code,
    previous: Code,
}

#[derive(Clone, Copy)]
pub enum AttentionState {
    Start,
    Inside,
}

impl Attention {
    pub fn start(t: &Tokenizer) -> Box<dyn Machine> {
        let construct = Self {
            marker: EOF,
            previous: t.previous,
        };
        machine(construct, AttentionState::Start)
    }
}

impl Tokenize for Attention {
    type State = AttentionState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        if let AttentionState::Start = state {
            self.marker = code;
            t.enter(Kind::AttentionSequence);
            return to(AttentionState::Inside);
        }
        if code == self.marker {
            t.consume(code);
            return to(AttentionState::Inside);
        }
        let token = t.exit(Kind::AttentionSequence);
        let before = classify_character(self.previous);
        let after = classify_character(code);
        let is_other = |group| group == CharacterGroup::Other;
        let is_punctuation = |group| group == CharacterGroup::Punctuation;
        let options = t.parser.options;
        let open = is_other(after)
            || (is_punctuation(after) && !is_other(before))
            || options.is_attention_marker(code);
        let close = is_other(before)
            || (is_punctuation(before) && !is_other(after))
            || options.is_attention_marker(self.previous);
        let token = t.token_mut(token);
        if self.marker == 42 {
            token.open = open;
            token.close = close;
        } else {
            token.open = open && (!is_other(before) || !close);
            token.close = close && (!is_other(after) || !open);
        }
        ok()
    }
}

/// The marker of a sequence. Its tokens never span lines.
fn sequence_marker(event: Event, t: &Tokenizer) -> Option<Code> {
    let token = t.token(event.token);
    t.parser
        .slice_codes(event.context, token.start, token.end)
        .next()
}

pub fn resolve_all_attention(mut events: Vec<Event>, t: &mut Tokenizer) -> Vec<Event> {
    let mut index = 0;
    while index < events.len() {
        let closer = events[index];
        let token = t.token(closer.token);
        if closer.enter && token.kind == Kind::AttentionSequence && token.close {
            let marker = sequence_marker(closer, t);
            let (closer_open, closer_size) = (token.open, token.size());
            let opener = events[..index].iter().rposition(|event| {
                let token = t.token(event.token);
                !event.enter
                    && token.kind == Kind::AttentionSequence
                    && token.open
                    && sequence_marker(*event, t) == marker
                    // “Multiple of 3” rule.
                    && !((token.close || closer_open)
                        && !closer_size.is_multiple_of(3)
                        && (token.size() + closer_size).is_multiple_of(3))
            });
            if let Some(open) = opener {
                index = resolve_attention_pair(&mut events, open, index, t);
                continue;
            }
        }
        index += 1;
    }
    for event in &events {
        let token = t.token_mut(event.token);
        if token.kind == Kind::AttentionSequence {
            token.kind = Kind::Data;
        }
    }
    events
}

/// Returns the index to go on from.
fn resolve_attention_pair(
    events: &mut Vec<Event>,
    open: usize,
    index: usize,
    t: &mut Tokenizer,
) -> usize {
    let context = t.context;
    let (opener, closer) = (events[open].token, events[index].token);
    let strong = t.token(opener).size() > 1 && t.token(closer).size() > 1;
    let (size, group, sequence, text) = if strong {
        (2, Kind::Strong, Kind::StrongSequence, Kind::StrongText)
    } else {
        (
            1,
            Kind::Emphasis,
            Kind::EmphasisSequence,
            Kind::EmphasisText,
        )
    };
    let text_start = t.token(opener).end;
    let text_end = t.token(closer).start;
    let start = text_start.moved_back(size);
    let end = text_end.moved(size);
    let opening = t.parser.add_token(sequence, start, text_start);
    let closing = t.parser.add_token(sequence, text_end, end);
    let text = t.parser.add_token(text, text_start, text_end);
    let group = t.parser.add_token(group, start, end);
    t.token_mut(opener).end = start;
    t.token_mut(closer).start = end;

    let mut next = Vec::with_capacity(index - open + 12);
    if t.token(opener).size() > 0 {
        next.extend(Event::pair(opener, context));
    }
    next.push(Event::enter(group, context));
    next.extend(Event::pair(opening, context));
    next.push(Event::enter(text, context));
    next.extend(resolve_inside_span(events[open + 1..index].to_vec(), t));
    next.push(Event::exit(text, context));
    next.extend(Event::pair(closing, context));
    next.push(Event::exit(group, context));
    let from = open.saturating_sub(1);
    let resume = from + next.len();
    if t.token(closer).size() > 0 {
        // The rest of the closing sequence is looked at again.
        next.extend(Event::pair(closer, context));
    }
    let until = (index + 2).min(events.len());
    events.splice(from..until, next);
    resume
}

pub struct Autolink {
    size: usize,
}

#[derive(Clone, Copy)]
pub enum AutolinkState {
    Start,
    Open,
    SchemeOrEmailAtext,
    SchemeInsideOrEmailAtext,
    UrlInside,
    EmailAtext,
    EmailAtSignOrDot,
    EmailLabel,
    EmailValue,
}

impl Autolink {
    pub fn start() -> Box<dyn Machine> {
        machine(Self { size: 0 }, AutolinkState::Start)
    }
}

fn is_scheme(code: Code) -> bool {
    matches!(code, 43 | 45 | 46) || ascii_alphanumeric(code)
}

fn exit_autolink(t: &mut Tokenizer, code: Code) -> TokenId {
    let protocol = t.exit(Kind::AutolinkProtocol);
    t.single(Kind::AutolinkMarker, code);
    t.exit(Kind::Autolink);
    protocol
}

impl Tokenize for Autolink {
    type State = AutolinkState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use AutolinkState::*;
        match state {
            Start => {
                t.enter(Kind::Autolink);
                t.single(Kind::AutolinkMarker, code);
                t.enter(Kind::AutolinkProtocol);
                to(Open)
            }
            Open => {
                if ascii_alpha(code) {
                    t.consume(code);
                    return to(SchemeOrEmailAtext);
                }
                if code == 64 {
                    return nok();
                }
                to(EmailAtext)
            }
            SchemeOrEmailAtext => {
                if is_scheme(code) {
                    self.size = 1;
                    return to(SchemeInsideOrEmailAtext);
                }
                to(EmailAtext)
            }
            SchemeInsideOrEmailAtext => {
                if code == 58 {
                    t.consume(code);
                    self.size = 0;
                    return to(UrlInside);
                }
                if is_scheme(code) && self.size < 32 {
                    self.size += 1;
                    t.consume(code);
                    return to(SchemeInsideOrEmailAtext);
                }
                self.size = 0;
                to(EmailAtext)
            }
            UrlInside => {
                if code == 62 {
                    exit_autolink(t, code);
                    return ok();
                }
                if matches!(code, EOF | 32 | 60) || ascii_control(code) {
                    return nok();
                }
                t.consume(code);
                to(UrlInside)
            }
            EmailAtext => {
                if code == 64 {
                    t.consume(code);
                    return to(EmailAtSignOrDot);
                }
                if ascii_atext(code) {
                    t.consume(code);
                    return to(EmailAtext);
                }
                nok()
            }
            EmailAtSignOrDot => {
                if ascii_alphanumeric(code) {
                    to(EmailLabel)
                } else {
                    nok()
                }
            }
            EmailLabel => {
                if code == 46 {
                    t.consume(code);
                    self.size = 0;
                    return to(EmailAtSignOrDot);
                }
                if code == 62 {
                    let protocol = exit_autolink(t, code);
                    t.token_mut(protocol).kind = Kind::AutolinkEmail;
                    return ok();
                }
                to(EmailValue)
            }
            EmailValue => {
                if (code == 45 || ascii_alphanumeric(code)) && self.size < 63 {
                    self.size += 1;
                    t.consume(code);
                    return to(if code == 45 { EmailValue } else { EmailLabel });
                }
                nok()
            }
        }
    }
}

pub struct CharacterEscape;

#[derive(Clone, Copy)]
pub enum CharacterEscapeState {
    Start,
    Inside,
}

impl CharacterEscape {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, CharacterEscapeState::Start)
    }
}

impl Tokenize for CharacterEscape {
    type State = CharacterEscapeState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            CharacterEscapeState::Start => {
                t.enter(Kind::CharacterEscape);
                t.single(Kind::EscapeMarker, code);
                to(CharacterEscapeState::Inside)
            }
            CharacterEscapeState::Inside => {
                if ascii_punctuation(code) {
                    t.single(Kind::CharacterEscapeValue, code);
                    t.exit(Kind::CharacterEscape);
                    return ok();
                }
                nok()
            }
        }
    }
}

pub struct CharacterReference {
    size: usize,
    max: usize,
    test: fn(Code) -> bool,
    named: bool,
}

#[derive(Clone, Copy)]
pub enum CharacterReferenceState {
    Start,
    Open,
    Numeric,
    Value,
}

impl CharacterReference {
    pub fn start() -> Box<dyn Machine> {
        let construct = Self {
            size: 0,
            max: 31,
            test: ascii_alphanumeric,
            named: true,
        };
        machine(construct, CharacterReferenceState::Start)
    }
}

impl Tokenize for CharacterReference {
    type State = CharacterReferenceState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use CharacterReferenceState::*;
        match state {
            Start => {
                t.enter(Kind::CharacterReference);
                t.single(Kind::CharacterReferenceMarker, code);
                to(Open)
            }
            Open => {
                if code == 35 {
                    t.single(Kind::CharacterReferenceMarkerNumeric, code);
                    self.named = false;
                    return to(Numeric);
                }
                t.enter(Kind::CharacterReferenceValue);
                to(Value)
            }
            Numeric => {
                if matches!(code, 88 | 120) {
                    t.single(Kind::CharacterReferenceMarkerHexadecimal, code);
                    self.max = 6;
                    self.test = ascii_hex_digit;
                } else {
                    self.max = 7;
                    self.test = ascii_digit;
                }
                t.enter(Kind::CharacterReferenceValue);
                to(Value)
            }
            Value => {
                if code == 59 && self.size > 0 {
                    let token = t.exit(Kind::CharacterReferenceValue);
                    if self.named
                        && decode_named_character_reference(&t.serialize_token(token)).is_none()
                    {
                        return nok();
                    }
                    t.single(Kind::CharacterReferenceMarker, code);
                    t.exit(Kind::CharacterReference);
                    return ok();
                }
                if (self.test)(code) && self.size < self.max {
                    self.size += 1;
                    t.consume(code);
                    return to(Value);
                }
                nok()
            }
        }
    }
}

pub struct CodeText {
    size_open: usize,
    size: usize,
    token: Option<TokenId>,
}

#[derive(Clone, Copy)]
pub enum CodeTextState {
    Start,
    SequenceOpen,
    Between,
    Data,
    SequenceClose,
}

impl CodeText {
    pub fn start() -> Box<dyn Machine> {
        let construct = Self {
            size_open: 0,
            size: 0,
            token: None,
        };
        machine(construct, CodeTextState::Start)
    }
}

impl Tokenize for CodeText {
    type State = CodeTextState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use CodeTextState::*;
        match state {
            Start => {
                t.enter(Kind::CodeText);
                t.enter(Kind::CodeTextSequence);
                to(SequenceOpen)
            }
            SequenceOpen => {
                if code == 96 {
                    t.consume(code);
                    self.size_open += 1;
                    return to(SequenceOpen);
                }
                t.exit(Kind::CodeTextSequence);
                to(Between)
            }
            Between => {
                if code == EOF {
                    return nok();
                }
                if code == 32 {
                    t.single(Kind::Space, code);
                    return to(Between);
                }
                if code == 96 {
                    self.token = Some(t.enter(Kind::CodeTextSequence));
                    self.size = 0;
                    return to(SequenceClose);
                }
                if markdown_line_ending(code) {
                    t.single(Kind::LineEnding, code);
                    return to(Between);
                }
                t.enter(Kind::CodeTextData);
                to(Data)
            }
            Data => {
                if matches!(code, EOF | 32 | 96) || markdown_line_ending(code) {
                    t.exit(Kind::CodeTextData);
                    return to(Between);
                }
                t.consume(code);
                to(Data)
            }
            SequenceClose => {
                if code == 96 {
                    t.consume(code);
                    self.size += 1;
                    return to(SequenceClose);
                }
                if self.size == self.size_open {
                    t.exit(Kind::CodeTextSequence);
                    t.exit(Kind::CodeText);
                    return ok();
                }
                if let Some(token) = self.token {
                    t.token_mut(token).kind = Kind::CodeTextData;
                }
                to(Data)
            }
        }
    }
}

pub fn resolve_code_text(events: Vec<Event>, t: &mut Tokenizer) -> Vec<Event> {
    // Two events for the code itself and two for each sequence around the contents.
    let mut head = 3;
    let Some(mut tail) = events.len().checked_sub(4).filter(|tail| *tail >= head) else {
        return events;
    };
    let is_padding = |event: Event, t: &Tokenizer| {
        matches!(t.parser.kind(event), Kind::LineEnding | Kind::Space)
    };
    if is_padding(events[head], t)
        && is_padding(events[tail], t)
        && events[head..tail]
            .iter()
            .skip(1)
            .any(|event| t.parser.kind(*event) == Kind::CodeTextData)
    {
        t.token_mut(events[head].token).kind = Kind::CodeTextPadding;
        t.token_mut(events[tail].token).kind = Kind::CodeTextPadding;
        head += 2;
        tail -= 2;
    }

    let mut result = events[..head].to_vec();
    let mut index = head;
    while index <= tail {
        if t.parser.kind(events[index]) == Kind::LineEnding {
            result.push(events[index]);
            index += 1;
            continue;
        }
        let enter = index;
        while index <= tail && t.parser.kind(events[index]) != Kind::LineEnding {
            index += 1;
        }
        let end = t.token(events[index - 1].token).end;
        let token = t.token_mut(events[enter].token);
        token.kind = Kind::CodeTextData;
        token.end = end;
        result.extend(Event::pair(events[enter].token, events[enter].context));
    }
    result.extend(&events[tail + 1..]);
    result
}

pub struct HardBreakEscape;

#[derive(Clone, Copy)]
pub enum HardBreakEscapeState {
    Start,
    After,
}

impl HardBreakEscape {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, HardBreakEscapeState::Start)
    }
}

impl Tokenize for HardBreakEscape {
    type State = HardBreakEscapeState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            HardBreakEscapeState::Start => {
                t.enter(Kind::HardBreakEscape);
                t.consume(code);
                to(HardBreakEscapeState::After)
            }
            HardBreakEscapeState::After => {
                if markdown_line_ending(code) {
                    t.exit(Kind::HardBreakEscape);
                    return ok();
                }
                nok()
            }
        }
    }
}

pub struct LineEnding;

impl LineEnding {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, ())
    }
}

impl Tokenize for LineEnding {
    type State = ();

    fn step(&mut self, (): (), t: &mut Tokenizer, code: Code) -> Step<()> {
        t.single(Kind::LineEnding, code);
        space(Kind::LinePrefix, None, Next::Ok)
    }
}
