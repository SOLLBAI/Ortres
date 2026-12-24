//! `[ ]` and `[x]` at the start of a list item.
//!
//! Ported from micromark-extension-gfm-task-list-item 2.1.0, `lib/syntax.js`.

use super::character::{
    Code, EOF, markdown_line_ending, markdown_line_ending_or_space, markdown_space,
};
use super::constructs::Construct;
use super::factories::space;
use super::token::Kind;
use super::tokenizer::{
    Machine, Next, Step, Tokenize, Tokenizer, check, machine, nok, ok, ok_if, to,
};

pub struct TasklistCheck;

#[derive(Clone, Copy)]
pub enum TasklistCheckState {
    Open,
    Inside,
    Close,
    After,
}

impl TasklistCheck {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, TasklistCheckState::Open)
    }
}

impl Tokenize for TasklistCheck {
    type State = TasklistCheckState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use TasklistCheckState::*;
        match state {
            Open => {
                if t.previous != EOF || !t.first_content_of_list_item {
                    return nok();
                }
                t.enter(Kind::TaskListCheck);
                t.single(Kind::TaskListCheckMarker, code);
                to(Inside)
            }
            Inside => {
                if markdown_line_ending_or_space(code) {
                    t.single(Kind::TaskListCheckValueUnchecked, code);
                    return to(Close);
                }
                if matches!(code, 88 | 120) {
                    t.single(Kind::TaskListCheckValueChecked, code);
                    return to(Close);
                }
                nok()
            }
            Close => {
                if code == 93 {
                    t.single(Kind::TaskListCheckMarker, code);
                    t.exit(Kind::TaskListCheck);
                    return to(After);
                }
                nok()
            }
            After => {
                if markdown_line_ending(code) {
                    return ok();
                }
                if markdown_space(code) {
                    return check(Construct::SpaceThenNonSpace, Next::Ok, Next::Nok);
                }
                nok()
            }
        }
    }
}

pub struct SpaceThenNonSpace;

#[derive(Clone, Copy)]
pub enum SpaceThenNonSpaceState {
    Start,
    After,
}

impl SpaceThenNonSpace {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, SpaceThenNonSpaceState::Start)
    }
}

impl Tokenize for SpaceThenNonSpace {
    type State = SpaceThenNonSpaceState;

    fn step(&mut self, state: Self::State, _: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            SpaceThenNonSpaceState::Start => space(
                Kind::Whitespace,
                None,
                Next::To(SpaceThenNonSpaceState::After),
            ),
            SpaceThenNonSpaceState::After => ok_if(code != EOF),
        }
    }
}
