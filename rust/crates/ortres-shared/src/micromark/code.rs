//! Indented and fenced code.
//!
//! Ported from micromark-core-commonmark 2.0.3, `lib/{code-indented,code-fenced}.js`.

use super::character::{Code, EOF, markdown_line_ending, markdown_space};
use super::constructs::Construct;
use super::factories::{enter_chunk_string, space};
use super::token::Kind;
use super::tokenizer::{
    Machine, Next, Step, Tokenize, Tokenizer, attempt, check, machine, nok, ok, ok_if, to,
};

fn after_code_prefix(t: &Tokenizer) -> bool {
    t.tail_space(Kind::LinePrefix).is_some_and(|size| size >= 4)
}

pub struct CodeIndented;

#[derive(Clone, Copy)]
pub enum CodeIndentedState {
    Start,
    AfterPrefix,
    AtBreak,
    Inside,
    After,
}

impl CodeIndented {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, CodeIndentedState::Start)
    }
}

impl Tokenize for CodeIndented {
    type State = CodeIndentedState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use CodeIndentedState::*;
        match state {
            Start => {
                t.enter(Kind::CodeIndented);
                space(Kind::LinePrefix, Some(5), Next::To(AfterPrefix))
            }
            AfterPrefix => {
                if after_code_prefix(t) {
                    to(AtBreak)
                } else {
                    nok()
                }
            }
            AtBreak => {
                if code == EOF {
                    return to(After);
                }
                if markdown_line_ending(code) {
                    return attempt(
                        Construct::CodeIndentedFurther,
                        Next::To(AtBreak),
                        Next::To(After),
                    );
                }
                t.enter(Kind::CodeFlowValue);
                to(Inside)
            }
            Inside => {
                if code == EOF || markdown_line_ending(code) {
                    t.exit(Kind::CodeFlowValue);
                    return to(AtBreak);
                }
                t.consume(code);
                to(Inside)
            }
            After => {
                t.exit(Kind::CodeIndented);
                ok()
            }
        }
    }
}

pub struct CodeIndentedFurther;

#[derive(Clone, Copy)]
pub enum CodeIndentedFurtherState {
    Start,
    AfterPrefix,
}

impl CodeIndentedFurther {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, CodeIndentedFurtherState::Start)
    }
}

impl Tokenize for CodeIndentedFurther {
    type State = CodeIndentedFurtherState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use CodeIndentedFurtherState::*;
        match state {
            Start => {
                if t.is_lazy() {
                    return nok();
                }
                if markdown_line_ending(code) {
                    t.single(Kind::LineEnding, code);
                    return to(Start);
                }
                space(Kind::LinePrefix, Some(5), Next::To(AfterPrefix))
            }
            AfterPrefix => {
                if after_code_prefix(t) {
                    ok()
                } else if markdown_line_ending(code) {
                    to(Start)
                } else {
                    nok()
                }
            }
        }
    }
}

/// Takes one line ending when the next line is not lazy.
pub struct NonLazyContinuation;

#[derive(Clone, Copy)]
pub enum NonLazyContinuationState {
    Start,
    LineStart,
}

impl NonLazyContinuation {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, NonLazyContinuationState::Start)
    }
}

impl Tokenize for NonLazyContinuation {
    type State = NonLazyContinuationState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            NonLazyContinuationState::Start => {
                if !markdown_line_ending(code) {
                    return nok();
                }
                t.single(Kind::LineEnding, code);
                to(NonLazyContinuationState::LineStart)
            }
            NonLazyContinuationState::LineStart => ok_if(!t.is_lazy()),
        }
    }
}

pub struct CodeFenced {
    initial_prefix: usize,
    size_open: usize,
    marker: Code,
}

#[derive(Clone, Copy)]
pub enum CodeFencedState {
    Start,
    SequenceOpen,
    InfoBefore,
    Info,
    MetaBefore,
    Meta,
    AtNonLazyBreak,
    ContentBefore,
    ContentStart,
    BeforeContentChunk,
    ContentChunk,
    After,
}

impl CodeFenced {
    pub fn start() -> Box<dyn Machine> {
        let construct = Self {
            initial_prefix: 0,
            size_open: 0,
            marker: EOF,
        };
        machine(construct, CodeFencedState::Start)
    }
}

impl Tokenize for CodeFenced {
    type State = CodeFencedState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use CodeFencedState::*;
        let at_line_end = code == EOF || markdown_line_ending(code);
        match state {
            Start => {
                self.initial_prefix = t.tail_space(Kind::LinePrefix).unwrap_or(0);
                self.marker = code;
                t.enter(Kind::CodeFenced);
                t.enter(Kind::CodeFencedFence);
                t.enter(Kind::CodeFencedFenceSequence);
                to(SequenceOpen)
            }
            SequenceOpen => {
                if code == self.marker {
                    self.size_open += 1;
                    t.consume(code);
                    return to(SequenceOpen);
                }
                if self.size_open < 3 {
                    return nok();
                }
                t.exit(Kind::CodeFencedFenceSequence);
                space(Kind::Whitespace, None, Next::To(InfoBefore))
            }
            InfoBefore => {
                if at_line_end {
                    t.exit(Kind::CodeFencedFence);
                    return if t.interrupting() {
                        ok()
                    } else {
                        check(
                            Construct::NonLazyContinuation,
                            Next::To(AtNonLazyBreak),
                            Next::To(After),
                        )
                    };
                }
                t.enter(Kind::CodeFencedFenceInfo);
                enter_chunk_string(t);
                to(Info)
            }
            Info => {
                if at_line_end || markdown_space(code) {
                    t.exit(Kind::ChunkString);
                    t.exit(Kind::CodeFencedFenceInfo);
                    return if at_line_end {
                        to(InfoBefore)
                    } else {
                        space(Kind::Whitespace, None, Next::To(MetaBefore))
                    };
                }
                if code == 96 && code == self.marker {
                    return nok();
                }
                t.consume(code);
                to(Info)
            }
            MetaBefore => {
                if at_line_end {
                    return to(InfoBefore);
                }
                t.enter(Kind::CodeFencedFenceMeta);
                enter_chunk_string(t);
                to(Meta)
            }
            Meta => {
                if at_line_end {
                    t.exit(Kind::ChunkString);
                    t.exit(Kind::CodeFencedFenceMeta);
                    return to(InfoBefore);
                }
                if code == 96 && code == self.marker {
                    return nok();
                }
                t.consume(code);
                to(Meta)
            }
            AtNonLazyBreak => attempt(
                Construct::CodeFencedClose {
                    marker: self.marker,
                    size: self.size_open,
                },
                Next::To(After),
                Next::To(ContentBefore),
            ),
            ContentBefore => {
                t.single(Kind::LineEnding, code);
                to(ContentStart)
            }
            ContentStart => {
                if self.initial_prefix > 0 && markdown_space(code) {
                    space(
                        Kind::LinePrefix,
                        Some(self.initial_prefix + 1),
                        Next::To(BeforeContentChunk),
                    )
                } else {
                    to(BeforeContentChunk)
                }
            }
            BeforeContentChunk => {
                if at_line_end {
                    return check(
                        Construct::NonLazyContinuation,
                        Next::To(AtNonLazyBreak),
                        Next::To(After),
                    );
                }
                t.enter(Kind::CodeFlowValue);
                to(ContentChunk)
            }
            ContentChunk => {
                if at_line_end {
                    t.exit(Kind::CodeFlowValue);
                    return to(BeforeContentChunk);
                }
                t.consume(code);
                to(ContentChunk)
            }
            After => {
                t.exit(Kind::CodeFenced);
                ok()
            }
        }
    }
}

pub struct CodeFencedClose {
    marker: Code,
    size_open: usize,
    size: usize,
}

#[derive(Clone, Copy)]
pub enum CodeFencedCloseState {
    StartBefore,
    Start,
    BeforeSequence,
    Sequence,
    SequenceAfter,
}

impl CodeFencedClose {
    pub fn start(marker: Code, size_open: usize) -> Box<dyn Machine> {
        let construct = Self {
            marker,
            size_open,
            size: 0,
        };
        machine(construct, CodeFencedCloseState::StartBefore)
    }
}

impl Tokenize for CodeFencedClose {
    type State = CodeFencedCloseState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use CodeFencedCloseState::*;
        match state {
            StartBefore => {
                t.single(Kind::LineEnding, code);
                to(Start)
            }
            Start => {
                t.enter(Kind::CodeFencedFence);
                space(Kind::LinePrefix, Some(4), Next::To(BeforeSequence))
            }
            BeforeSequence => {
                if code == self.marker {
                    t.enter(Kind::CodeFencedFenceSequence);
                    return to(Sequence);
                }
                nok()
            }
            Sequence => {
                if code == self.marker {
                    self.size += 1;
                    t.consume(code);
                    return to(Sequence);
                }
                if self.size >= self.size_open {
                    t.exit(Kind::CodeFencedFenceSequence);
                    return space(Kind::Whitespace, None, Next::To(SequenceAfter));
                }
                nok()
            }
            SequenceAfter => {
                if code == EOF || markdown_line_ending(code) {
                    t.exit(Kind::CodeFencedFence);
                    return ok();
                }
                nok()
            }
        }
    }
}
