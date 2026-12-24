//! Links without brackets: `www.`, `http://`, `https://` and email addresses.
//!
//! Ported from micromark-extension-gfm-autolink-literal 2.1.0, `lib/syntax.js`.

use super::character::{
    Code, EOF, ascii_alpha, ascii_alphanumeric, ascii_control, markdown_line_ending_or_space,
    unicode_punctuation, unicode_whitespace,
};
use super::constructs::Construct;
use super::token::Kind;
use super::tokenizer::{
    Machine, Next, Step, Tokenize, Tokenizer, attempt, check, machine, nok, ok, ok_if, to,
};

pub fn previous_www(code: Code) -> bool {
    matches!(code, EOF | 40 | 42 | 95 | 91 | 93 | 126) || markdown_line_ending_or_space(code)
}

pub fn previous_protocol(code: Code) -> bool {
    !ascii_alpha(code)
}

pub fn previous_email(code: Code) -> bool {
    !(code == 47 || gfm_atext(code))
}

fn gfm_atext(code: Code) -> bool {
    matches!(code, 43 | 45 | 46 | 95) || ascii_alphanumeric(code)
}

/// Whether an open label start comes before: links do not nest. Remembers how far it
/// looked, so that a text is walked through once.
fn previous_unbalanced(t: &mut Tokenizer) -> bool {
    let mut result = false;
    for event in t.events.iter().rev() {
        let token = t.token(event.token);
        if matches!(token.kind, Kind::LabelLink | Kind::LabelImage) && !token.balanced {
            result = true;
            break;
        }
        if token.autolink_walked_into {
            break;
        }
    }
    if !result && let Some(last) = t.events.last().copied() {
        t.token_mut(last.token).autolink_walked_into = true;
    }
    result
}

fn is_whitespace(code: Code) -> bool {
    code == EOF || markdown_line_ending_or_space(code) || unicode_whitespace(code)
}

pub struct EmailAutolink {
    dot: bool,
    data: bool,
}

#[derive(Clone, Copy)]
pub enum EmailAutolinkState {
    Start,
    Atext,
    Domain,
    DomainDot,
    DomainAfter,
}

impl EmailAutolink {
    pub fn start() -> Box<dyn Machine> {
        let construct = Self {
            dot: false,
            data: false,
        };
        machine(construct, EmailAutolinkState::Start)
    }
}

impl Tokenize for EmailAutolink {
    type State = EmailAutolinkState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use EmailAutolinkState::*;
        match state {
            Start => {
                if !gfm_atext(code) || !previous_email(t.previous) || previous_unbalanced(t) {
                    return nok();
                }
                t.enter(Kind::LiteralAutolink);
                t.enter(Kind::LiteralAutolinkEmail);
                to(Atext)
            }
            Atext => {
                if gfm_atext(code) {
                    t.consume(code);
                    return to(Atext);
                }
                if code == 64 {
                    t.consume(code);
                    return to(Domain);
                }
                nok()
            }
            Domain => {
                if code == 46 {
                    return check(
                        Construct::EmailDomainDotTrail,
                        Next::To(DomainAfter),
                        Next::To(DomainDot),
                    );
                }
                if matches!(code, 45 | 95) || ascii_alphanumeric(code) {
                    self.data = true;
                    t.consume(code);
                    return to(Domain);
                }
                to(DomainAfter)
            }
            DomainDot => {
                t.consume(code);
                self.dot = true;
                to(Domain)
            }
            DomainAfter => {
                if self.data && self.dot && ascii_alpha(t.previous) {
                    t.exit(Kind::LiteralAutolinkEmail);
                    t.exit(Kind::LiteralAutolink);
                    return ok();
                }
                nok()
            }
        }
    }
}

pub struct WwwAutolink;

#[derive(Clone, Copy)]
pub enum WwwAutolinkState {
    Start,
    AfterPrefix,
    AfterDomain,
    After,
}

impl WwwAutolink {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, WwwAutolinkState::Start)
    }
}

impl Tokenize for WwwAutolink {
    type State = WwwAutolinkState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use WwwAutolinkState::*;
        match state {
            Start => {
                if !matches!(code, 87 | 119) || !previous_www(t.previous) || previous_unbalanced(t)
                {
                    return nok();
                }
                t.enter(Kind::LiteralAutolink);
                t.enter(Kind::LiteralAutolinkWww);
                check(Construct::WwwPrefix, Next::To(AfterPrefix), Next::Nok)
            }
            AfterPrefix => attempt(Construct::Domain, Next::To(AfterDomain), Next::Nok),
            AfterDomain => attempt(Construct::Path, Next::To(After), Next::Nok),
            After => {
                t.exit(Kind::LiteralAutolinkWww);
                t.exit(Kind::LiteralAutolink);
                ok()
            }
        }
    }
}

pub struct ProtocolAutolink {
    /// Lowercase.
    buffer: String,
    seen: bool,
}

#[derive(Clone, Copy)]
pub enum ProtocolAutolinkState {
    Start,
    PrefixInside,
    SlashesInside,
    AfterProtocol,
    AfterDomain,
    After,
}

impl ProtocolAutolink {
    pub fn start() -> Box<dyn Machine> {
        let construct = Self {
            buffer: String::new(),
            seen: false,
        };
        machine(construct, ProtocolAutolinkState::Start)
    }

    fn push(&mut self, code: Code) {
        if let Ok(byte) = u8::try_from(code) {
            self.buffer.push(char::from(byte.to_ascii_lowercase()));
        }
    }
}

impl Tokenize for ProtocolAutolink {
    type State = ProtocolAutolinkState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use ProtocolAutolinkState::*;
        match state {
            Start => {
                if !matches!(code, 72 | 104)
                    || !previous_protocol(t.previous)
                    || previous_unbalanced(t)
                {
                    return nok();
                }
                t.enter(Kind::LiteralAutolink);
                t.enter(Kind::LiteralAutolinkHttp);
                self.push(code);
                t.consume(code);
                to(PrefixInside)
            }
            PrefixInside => {
                if ascii_alpha(code) && self.buffer.len() < 5 {
                    self.push(code);
                    t.consume(code);
                    return to(PrefixInside);
                }
                if code == 58 && matches!(self.buffer.as_str(), "http" | "https") {
                    t.consume(code);
                    return to(SlashesInside);
                }
                nok()
            }
            SlashesInside => {
                if code != 47 {
                    return nok();
                }
                t.consume(code);
                if self.seen {
                    return to(AfterProtocol);
                }
                self.seen = true;
                to(SlashesInside)
            }
            AfterProtocol => {
                if is_whitespace(code) || ascii_control(code) || unicode_punctuation(code) {
                    return nok();
                }
                attempt(Construct::Domain, Next::To(AfterDomain), Next::Nok)
            }
            AfterDomain => attempt(Construct::Path, Next::To(After), Next::Nok),
            After => {
                t.exit(Kind::LiteralAutolinkHttp);
                t.exit(Kind::LiteralAutolink);
                ok()
            }
        }
    }
}

pub struct WwwPrefix {
    size: usize,
}

#[derive(Clone, Copy)]
pub enum WwwPrefixState {
    Inside,
    After,
}

impl WwwPrefix {
    pub fn start() -> Box<dyn Machine> {
        machine(Self { size: 0 }, WwwPrefixState::Inside)
    }
}

impl Tokenize for WwwPrefix {
    type State = WwwPrefixState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            WwwPrefixState::Inside => {
                if matches!(code, 87 | 119) && self.size < 3 {
                    self.size += 1;
                    t.consume(code);
                    return to(WwwPrefixState::Inside);
                }
                if code == 46 && self.size == 3 {
                    t.consume(code);
                    return to(WwwPrefixState::After);
                }
                nok()
            }
            WwwPrefixState::After => ok_if(code != EOF),
        }
    }
}

pub struct Domain {
    underscore_in_last_segment: bool,
    underscore_in_last_last_segment: bool,
    seen: bool,
}

#[derive(Clone, Copy)]
pub enum DomainState {
    Inside,
    AtPunctuation,
    After,
}

impl Domain {
    pub fn start() -> Box<dyn Machine> {
        let construct = Self {
            underscore_in_last_segment: false,
            underscore_in_last_last_segment: false,
            seen: false,
        };
        machine(construct, DomainState::Inside)
    }
}

impl Tokenize for Domain {
    type State = DomainState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use DomainState::*;
        match state {
            Inside => {
                if matches!(code, 46 | 95) {
                    return check(Construct::Trail, Next::To(After), Next::To(AtPunctuation));
                }
                if is_whitespace(code) || (code != 45 && unicode_punctuation(code)) {
                    return to(After);
                }
                self.seen = true;
                t.consume(code);
                to(Inside)
            }
            AtPunctuation => {
                if code == 95 {
                    self.underscore_in_last_segment = true;
                } else {
                    self.underscore_in_last_last_segment = self.underscore_in_last_segment;
                    self.underscore_in_last_segment = false;
                }
                t.consume(code);
                to(Inside)
            }
            After => ok_if(
                !self.underscore_in_last_last_segment
                    && !self.underscore_in_last_segment
                    && self.seen,
            ),
        }
    }
}

pub struct Path {
    size_open: usize,
    size_close: usize,
}

#[derive(Clone, Copy)]
pub enum PathState {
    Inside,
    AtPunctuation,
}

impl Path {
    pub fn start() -> Box<dyn Machine> {
        let construct = Self {
            size_open: 0,
            size_close: 0,
        };
        machine(construct, PathState::Inside)
    }
}

impl Tokenize for Path {
    type State = PathState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            PathState::Inside => match code {
                40 => {
                    self.size_open += 1;
                    t.consume(code);
                    to(PathState::Inside)
                }
                41 if self.size_close < self.size_open => to(PathState::AtPunctuation),
                33 | 34 | 38 | 39 | 41 | 42 | 44 | 46 | 58 | 59 | 60 | 63 | 93 | 95 | 126 => check(
                    Construct::Trail,
                    Next::Ok,
                    Next::To(PathState::AtPunctuation),
                ),
                _ if is_whitespace(code) => ok(),
                _ => {
                    t.consume(code);
                    to(PathState::Inside)
                }
            },
            PathState::AtPunctuation => {
                if code == 41 {
                    self.size_close += 1;
                }
                t.consume(code);
                to(PathState::Inside)
            }
        }
    }
}

/// Punctuation at the end of a link, which is not part of it.
pub struct Trail;

#[derive(Clone, Copy)]
pub enum TrailState {
    Trail,
    BracketAfter,
    CharacterReferenceStart,
    CharacterReferenceInside,
}

impl Tokenize for Trail {
    type State = TrailState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            TrailState::Trail => match code {
                33 | 34 | 39 | 41 | 42 | 44 | 46 | 58 | 59 | 63 | 95 | 126 => {
                    t.consume(code);
                    to(TrailState::Trail)
                }
                38 => {
                    t.consume(code);
                    to(TrailState::CharacterReferenceStart)
                }
                93 => {
                    t.consume(code);
                    to(TrailState::BracketAfter)
                }
                _ => ok_if(code == 60 || is_whitespace(code)),
            },
            TrailState::BracketAfter => {
                if matches!(code, 40 | 91) || is_whitespace(code) {
                    return ok();
                }
                to(TrailState::Trail)
            }
            TrailState::CharacterReferenceStart => {
                if ascii_alpha(code) {
                    to(TrailState::CharacterReferenceInside)
                } else {
                    nok()
                }
            }
            TrailState::CharacterReferenceInside => {
                if code == 59 {
                    t.consume(code);
                    return to(TrailState::Trail);
                }
                if ascii_alpha(code) {
                    t.consume(code);
                    return to(TrailState::CharacterReferenceInside);
                }
                nok()
            }
        }
    }
}

pub struct EmailDomainDotTrail;

#[derive(Clone, Copy)]
pub enum EmailDomainDotTrailState {
    Start,
    After,
}

impl EmailDomainDotTrail {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, EmailDomainDotTrailState::Start)
    }
}

impl Tokenize for EmailDomainDotTrail {
    type State = EmailDomainDotTrailState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            EmailDomainDotTrailState::Start => {
                t.consume(code);
                to(EmailDomainDotTrailState::After)
            }
            EmailDomainDotTrailState::After => ok_if(!ascii_alphanumeric(code)),
        }
    }
}
