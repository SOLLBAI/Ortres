//! Block quotes, lists and blank lines.
//!
//! Ported from micromark-core-commonmark 2.0.3, `lib/{blank-line,block-quote,list}.js`,
//! and the container construct of micromark 4.0.2, `lib/initialize/document.js`.

use super::character::{Code, EOF, ascii_digit, markdown_line_ending, markdown_space};
use super::constructs::Construct;
use super::factories::space;
use super::token::Kind;
use super::tokenizer::{
    Machine, Next, Step, Tokenize, Tokenizer, attempt, check, machine, nok, ok, ok_if, to,
};

pub fn exit_container(construct: Construct, t: &mut Tokenizer) {
    let kind = match construct {
        Construct::BlockQuote => Some(Kind::BlockQuote),
        Construct::FootnoteDefinition => Some(Kind::GfmFootnoteDefinition),
        _ => t.container_state().kind,
    };
    if let Some(kind) = kind {
        t.exit(kind);
    }
}

pub struct Container;

#[derive(Clone, Copy)]
pub enum ContainerStep {
    Start,
    AfterPrefix,
}

impl Container {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, ContainerStep::Start)
    }
}

impl Tokenize for Container {
    type State = ContainerStep;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            ContainerStep::Start => space(
                Kind::LinePrefix,
                Some(4),
                Next::To(ContainerStep::AfterPrefix),
            ),
            ContainerStep::AfterPrefix => {
                attempt(t.parser.options.document(code), Next::Ok, Next::Nok)
            }
        }
    }
}

pub struct BlankLine;

#[derive(Clone, Copy)]
pub enum BlankLineState {
    Start,
    After,
}

impl BlankLine {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, BlankLineState::Start)
    }
}

impl Tokenize for BlankLine {
    type State = BlankLineState;

    fn step(&mut self, state: Self::State, _: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            BlankLineState::Start if markdown_space(code) => {
                space(Kind::LinePrefix, None, Next::To(BlankLineState::After))
            }
            BlankLineState::Start | BlankLineState::After => {
                ok_if(code == EOF || markdown_line_ending(code))
            }
        }
    }
}

pub struct BlockQuote;

#[derive(Clone, Copy)]
pub enum BlockQuoteState {
    Start,
    After,
}

impl BlockQuote {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, BlockQuoteState::Start)
    }
}

impl Tokenize for BlockQuote {
    type State = BlockQuoteState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            BlockQuoteState::Start => {
                if code != 62 {
                    return nok();
                }
                if !t.container_state().open {
                    let token = t.enter(Kind::BlockQuote);
                    t.token_mut(token).container = true;
                    t.container_state().open = true;
                }
                t.enter(Kind::BlockQuotePrefix);
                t.single(Kind::BlockQuoteMarker, code);
                to(BlockQuoteState::After)
            }
            BlockQuoteState::After => {
                if markdown_space(code) {
                    t.single(Kind::BlockQuotePrefixWhitespace, code);
                }
                t.exit(Kind::BlockQuotePrefix);
                ok()
            }
        }
    }
}

pub struct BlockQuoteContinuation;

#[derive(Clone, Copy)]
pub enum BlockQuoteContinuationState {
    Start,
    Before,
}

impl BlockQuoteContinuation {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, BlockQuoteContinuationState::Start)
    }
}

impl Tokenize for BlockQuoteContinuation {
    type State = BlockQuoteContinuationState;

    fn step(&mut self, state: Self::State, _: &mut Tokenizer, _: Code) -> Step<Self::State> {
        match state {
            BlockQuoteContinuationState::Start => space(
                Kind::LinePrefix,
                Some(4),
                Next::To(BlockQuoteContinuationState::Before),
            ),
            BlockQuoteContinuationState::Before => {
                attempt(Construct::BlockQuote, Next::Ok, Next::Nok)
            }
        }
    }
}

pub struct ListStart {
    initial_size: usize,
    size: usize,
}

#[derive(Clone, Copy)]
pub enum ListStartState {
    Start,
    Inside,
    AtMarker,
    AfterBlankCheck,
    OnBlank,
    OtherPrefix,
    EndOfPrefix,
}

impl ListStart {
    pub fn start(t: &Tokenizer) -> Box<dyn Machine> {
        let list = Self {
            initial_size: t.tail_space(Kind::LinePrefix).unwrap_or(0),
            size: 0,
        };
        machine(list, ListStartState::Start)
    }
}

impl Tokenize for ListStart {
    type State = ListStartState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use ListStartState::*;
        match state {
            Start => {
                let container = *t.container_state();
                let kind = container.kind.unwrap_or(if matches!(code, 42 | 43 | 45) {
                    Kind::ListUnordered
                } else {
                    Kind::ListOrdered
                });
                let unordered = kind == Kind::ListUnordered;
                let starts = if unordered {
                    container.marker.is_none_or(|marker| marker == code)
                } else {
                    ascii_digit(code)
                };
                if !starts {
                    return nok();
                }
                if container.kind.is_none() {
                    t.container_state().kind = Some(kind);
                    let token = t.enter(kind);
                    t.token_mut(token).container = true;
                }
                if unordered {
                    t.enter(Kind::ListItemPrefix);
                    return if matches!(code, 42 | 45) {
                        check(Construct::ThematicBreak, Next::Nok, Next::To(AtMarker))
                    } else {
                        to(AtMarker)
                    };
                }
                if !t.interrupting() || code == 49 {
                    t.enter(Kind::ListItemPrefix);
                    t.enter(Kind::ListItemValue);
                    return to(Inside);
                }
                nok()
            }
            Inside => {
                if ascii_digit(code) {
                    self.size += 1;
                    if self.size < 10 {
                        t.consume(code);
                        return to(Inside);
                    }
                }
                let at_marker = match t.container_state().marker {
                    Some(marker) => code == marker,
                    None => matches!(code, 41 | 46),
                };
                if (!t.interrupting() || self.size < 2) && at_marker {
                    t.exit(Kind::ListItemValue);
                    return to(AtMarker);
                }
                nok()
            }
            AtMarker => {
                t.single(Kind::ListItemMarker, code);
                t.container_state().marker.get_or_insert(code);
                let on_blank = if t.interrupting() {
                    Next::Nok
                } else {
                    Next::To(OnBlank)
                };
                check(Construct::BlankLine, on_blank, Next::To(AfterBlankCheck))
            }
            AfterBlankCheck => attempt(
                Construct::ListItemPrefixWhitespace,
                Next::To(EndOfPrefix),
                Next::To(OtherPrefix),
            ),
            OnBlank => {
                t.container_state().initial_blank_line = true;
                self.initial_size += 1;
                to(EndOfPrefix)
            }
            OtherPrefix => {
                if markdown_space(code) {
                    t.single(Kind::ListItemPrefixWhitespace, code);
                    to(EndOfPrefix)
                } else {
                    nok()
                }
            }
            EndOfPrefix => {
                t.exit(Kind::ListItemPrefix);
                let prefix = t.tail_space(Kind::ListItemPrefix).unwrap_or(0);
                t.container_state().size = self.initial_size + prefix;
                ok()
            }
        }
    }
}

pub struct ListContinuation;

#[derive(Clone, Copy)]
pub enum ListContinuationState {
    Start,
    OnBlank,
    NotBlank,
    NotInCurrentItem,
    BeforeItem,
}

impl ListContinuation {
    pub fn start(t: &mut Tokenizer) -> Box<dyn Machine> {
        t.container_state().close_flow = false;
        machine(Self, ListContinuationState::Start)
    }
}

impl Tokenize for ListContinuation {
    type State = ListContinuationState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use ListContinuationState::*;
        match state {
            Start => check(Construct::BlankLine, Next::To(OnBlank), Next::To(NotBlank)),
            OnBlank => {
                let container = t.container_state();
                container.further_blank_lines |= container.initial_blank_line;
                let size = container.size;
                space(Kind::ListItemIndent, Some(size + 1), Next::Ok)
            }
            NotBlank => {
                let container = t.container_state();
                let ends = container.further_blank_lines || !markdown_space(code);
                container.further_blank_lines = false;
                container.initial_blank_line = false;
                if ends {
                    to(NotInCurrentItem)
                } else {
                    attempt(Construct::ListIndent, Next::Ok, Next::To(NotInCurrentItem))
                }
            }
            NotInCurrentItem => {
                t.container_state().close_flow = true;
                t.set_interrupt(false);
                space(Kind::LinePrefix, Some(4), Next::To(BeforeItem))
            }
            BeforeItem => attempt(Construct::List, Next::Ok, Next::Nok),
        }
    }
}

#[derive(Clone, Copy)]
pub enum PrefixState {
    Start,
    AfterPrefix,
}

pub struct ListIndent;

impl ListIndent {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, PrefixState::Start)
    }
}

impl Tokenize for ListIndent {
    type State = PrefixState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, _: Code) -> Step<Self::State> {
        let size = t.container_state().size;
        match state {
            PrefixState::Start => space(
                Kind::ListItemIndent,
                Some(size + 1),
                Next::To(PrefixState::AfterPrefix),
            ),
            PrefixState::AfterPrefix => ok_if(t.tail_space(Kind::ListItemIndent) == Some(size)),
        }
    }
}

pub struct ListItemPrefixWhitespace;

impl ListItemPrefixWhitespace {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, PrefixState::Start)
    }
}

impl Tokenize for ListItemPrefixWhitespace {
    type State = PrefixState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            PrefixState::Start => space(
                Kind::ListItemPrefixWhitespace,
                Some(5),
                Next::To(PrefixState::AfterPrefix),
            ),
            PrefixState::AfterPrefix => ok_if(
                !markdown_space(code) && t.tail_kind() == Some(Kind::ListItemPrefixWhitespace),
            ),
        }
    }
}
