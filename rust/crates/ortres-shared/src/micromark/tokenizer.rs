//! The state machine that runs constructs over character codes.
//!
//! Ported from micromark 4.0.2, `lib/create-tokenizer.js`, and
//! micromark-util-resolve-all 2.0.1, `index.js`.
//!
//! A JavaScript state is a closure that takes a code and returns the next state. Here a
//! construct is a [`Tokenize`] value whose fields are the closure's variables and whose
//! `State` names its functions. `ok` and `nok` are [`Next::Ok`] and [`Next::Nok`].
//! After each step the code at the current point is read again, so "consume and return
//! a state" and "call a state with this code" are the same step.

use std::collections::{HashMap, HashSet};
use std::mem;

use super::character::{
    CARRIAGE_RETURN, CARRIAGE_RETURN_LINE_FEED, Code, EOF, LINE_FEED, TAB, VIRTUAL_SPACE,
    markdown_line_ending,
};
use super::constructs::{Construct, List, ParseOptions, ResolveAll};
use super::initialize::Initial;
use super::token::{Event, Kind, Point, Token, TokenId};

/// The part of the document one tokenizer reads: `chunks` in the JavaScript.
#[derive(Default)]
pub struct Context {
    pub ranges: Vec<(usize, usize)>,
    pub text_trailing: bool,
}

/// State shared by every tokenizer of one document.
#[derive(Default)]
pub struct Parser {
    pub options: ParseOptions,
    pub codes: Vec<Code>,
    pub contexts: Vec<Context>,
    pub tokens: Vec<Token>,
    /// Events of finished flow tokenizers, by [`Token::flow`].
    pub flows: Vec<Vec<Event>>,
    pub defined: HashSet<String>,
    pub gfm_footnotes: HashSet<String>,
    pub lazy: HashSet<usize>,
}

impl Parser {
    pub fn add_token(&mut self, kind: Kind, start: Point, end: Point) -> TokenId {
        self.tokens.push(Token::new(kind, start, end));
        TokenId(self.tokens.len() - 1)
    }

    pub fn token(&self, id: TokenId) -> &Token {
        &self.tokens[id.0]
    }

    pub fn token_mut(&mut self, id: TokenId) -> &mut Token {
        &mut self.tokens[id.0]
    }

    pub fn kind(&self, event: Event) -> Kind {
        self.token(event.token).kind
    }

    pub fn slice_ranges(&self, context: usize, start: Point, end: Point) -> Vec<(usize, usize)> {
        let ranges = &self.contexts[context].ranges;
        let last = (end.chunk + 1).min(ranges.len());
        let mut result = Vec::new();
        for (chunk, range) in ranges.iter().enumerate().take(last).skip(start.chunk) {
            let from = if chunk == start.chunk {
                start.index.max(range.0)
            } else {
                range.0
            };
            let to = if chunk == end.chunk {
                end.index.min(range.1)
            } else {
                range.1
            };
            if from < to {
                result.push((from, to));
            }
        }
        result
    }

    pub fn slice_codes(
        &self,
        context: usize,
        start: Point,
        end: Point,
    ) -> impl DoubleEndedIterator<Item = Code> + '_ {
        self.slice_ranges(context, start, end)
            .into_iter()
            .flat_map(|(from, to)| self.codes[from..to].iter().copied())
    }

    /// `sliceSerialize(token)` with the token's own context.
    pub fn serialize(&self, event: Event) -> String {
        let token = self.token(event.token);
        self.serialize_points(event.context, token.start, token.end)
    }

    pub fn serialize_points(&self, context: usize, start: Point, end: Point) -> String {
        serialize_chunks(self.slice_codes(context, start, end))
    }

    /// The source text between two positions in the document's codes.
    pub fn serialize_codes(&self, from: usize, to: usize) -> String {
        let codes = self.codes.get(from..to.min(self.codes.len()));
        serialize_chunks(codes.unwrap_or_default().iter().copied())
    }

    /// Length of `sliceSerialize(token, true)` for a token of spaces and tabs.
    pub fn space_size(&self, event: Event) -> usize {
        let token = self.token(event.token);
        self.slice_codes(event.context, token.start, token.end)
            .count()
    }
}

fn serialize_chunks(codes: impl Iterator<Item = Code>) -> String {
    let mut units = Vec::new();
    let mut at_tab = false;
    for code in codes {
        match code {
            CARRIAGE_RETURN => units.push(13),
            LINE_FEED => units.push(10),
            CARRIAGE_RETURN_LINE_FEED => units.extend([13, 10]),
            TAB => units.push(9),
            VIRTUAL_SPACE => {
                // Skipping one keeps `at_tab`, so all spaces of a tab are dropped.
                if at_tab {
                    continue;
                }
                units.push(32);
            }
            _ => units.extend(u16::try_from(code)),
        }
        at_tab = code == TAB;
    }
    String::from_utf16_lossy(&units)
}

#[derive(Clone, Copy)]
pub enum Next<S> {
    To(S),
    Ok,
    Nok,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HookKind {
    Attempt,
    Check,
    Interrupt,
}

pub enum Step<S> {
    Go(Next<S>),
    Hook(HookKind, List, Next<S>, Next<S>),
    Call(Box<dyn Machine>, Next<S>, Next<S>),
    /// The JavaScript returns `undefined` after consuming the end of the input.
    End,
}

pub fn to<S>(state: S) -> Step<S> {
    Step::Go(Next::To(state))
}

pub fn ok<S>() -> Step<S> {
    Step::Go(Next::Ok)
}

pub fn nok<S>() -> Step<S> {
    Step::Go(Next::Nok)
}

pub fn ok_if<S>(condition: bool) -> Step<S> {
    if condition { ok() } else { nok() }
}

pub fn attempt<S>(list: impl Into<List>, ok: Next<S>, nok: Next<S>) -> Step<S> {
    Step::Hook(HookKind::Attempt, list.into(), ok, nok)
}

pub fn check<S>(list: impl Into<List>, ok: Next<S>, nok: Next<S>) -> Step<S> {
    Step::Hook(HookKind::Check, list.into(), ok, nok)
}

pub fn interrupt<S>(list: impl Into<List>, ok: Next<S>, nok: Next<S>) -> Step<S> {
    Step::Hook(HookKind::Interrupt, list.into(), ok, nok)
}

pub trait Tokenize {
    type State: Copy;
    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State>;
}

pub enum Signal {
    Pause,
    Hook(HookKind, List),
    Call(Box<dyn Machine>),
    Finished(bool),
    End,
}

pub trait Machine {
    fn step(&mut self, t: &mut Tokenizer, code: Code) -> Signal;
    fn child_finished(&mut self, ok: bool);
}

struct Run<T: Tokenize> {
    construct: T,
    state: Next<T::State>,
    after_child: (Next<T::State>, Next<T::State>),
}

pub fn machine<T>(construct: T, state: T::State) -> Box<dyn Machine>
where
    T: Tokenize + 'static,
{
    Box::new(Run {
        construct,
        state: Next::To(state),
        after_child: (Next::Ok, Next::Nok),
    })
}

impl<T: Tokenize> Machine for Run<T> {
    fn step(&mut self, t: &mut Tokenizer, mut code: Code) -> Signal {
        loop {
            let state = match self.state {
                Next::To(state) => state,
                Next::Ok => return Signal::Finished(true),
                Next::Nok => return Signal::Finished(false),
            };
            match self.construct.step(state, t, code) {
                Step::Go(next) => self.state = next,
                Step::Hook(kind, list, ok, nok) => {
                    self.after_child = (ok, nok);
                    return Signal::Hook(kind, list);
                }
                Step::Call(child, ok, nok) => {
                    self.after_child = (ok, nok);
                    return Signal::Call(child);
                }
                Step::End => return Signal::End,
            }
            match t.current() {
                Some(next) => code = next,
                None => return Signal::Pause,
            }
        }
    }

    fn child_finished(&mut self, ok: bool) {
        self.state = if ok {
            self.after_child.0
        } else {
            self.after_child.1
        };
    }
}

struct Snapshot {
    point: Point,
    previous: Code,
    current_construct: Option<Construct>,
    events: usize,
    stack: Vec<TokenId>,
}

struct Hook {
    kind: HookKind,
    list: List,
    index: usize,
    snapshot: Snapshot,
}

struct Frame {
    machine: Box<dyn Machine>,
    /// Set when the construct runs with its own `interrupt`, apart from the tokenizer's.
    interrupt: Option<bool>,
    hook: Option<Hook>,
}

#[derive(Default)]
enum Pending {
    #[default]
    Step,
    Start(HookKind, List),
    End,
}

#[derive(Clone, Copy, Default)]
pub struct ContainerState {
    pub open: bool,
    pub kind: Option<Kind>,
    pub marker: Option<Code>,
    pub size: usize,
    pub initial_blank_line: bool,
    pub further_blank_lines: bool,
    pub close_flow: bool,
}

pub struct Tokenizer {
    pub parser: Parser,
    pub context: usize,
    pub events: Vec<Event>,
    pub previous: Code,
    pub current_construct: Option<Construct>,
    /// `self.interrupt` of the tokenizer itself; constructs read [`Tokenizer::interrupting`].
    pub interrupt: bool,
    pub container_states: Vec<ContainerState>,
    pub container: usize,
    pub first_content_of_list_item: bool,
    own_interrupt: Option<bool>,
    point: Point,
    column_start: HashMap<usize, usize>,
    stack: Vec<TokenId>,
    resolve_all: Vec<ResolveAll>,
    frames: Vec<Frame>,
    pending: Pending,
    ended: bool,
}

impl Tokenizer {
    /// The parser is lent to the tokenizer only while it runs, see [`Tokenizer::write`].
    pub fn new(parser: &mut Parser, initial: Initial, from: Point) -> Self {
        parser.contexts.push(Context::default());
        Self {
            context: parser.contexts.len() - 1,
            parser: Parser::default(),
            events: Vec::new(),
            previous: EOF,
            current_construct: None,
            interrupt: false,
            container_states: vec![ContainerState::default()],
            container: 0,
            first_content_of_list_item: false,
            own_interrupt: None,
            point: Point {
                chunk: 0,
                index: 0,
                ..from
            },
            column_start: HashMap::new(),
            stack: Vec::new(),
            resolve_all: initial.resolve_all().into_iter().collect(),
            frames: vec![Frame {
                machine: initial.tokenize(),
                interrupt: None,
                hook: None,
            }],
            pending: Pending::Step,
            ended: false,
        }
    }

    pub fn write(&mut self, parser: &mut Parser, ranges: &[(usize, usize)], end: bool) {
        mem::swap(&mut self.parser, parser);
        for range in ranges.iter().filter(|range| range.0 < range.1) {
            let known = &mut self.parser.contexts[self.context].ranges;
            if self.point.chunk == known.len() {
                self.point.index = range.0;
            }
            known.push(*range);
        }
        self.ended |= end;
        self.main();
        if self.ended {
            let mut events = mem::take(&mut self.events);
            for resolver in mem::take(&mut self.resolve_all) {
                events = resolver.run(events, self);
            }
            self.events = events;
        }
        mem::swap(&mut self.parser, parser);
    }

    pub fn define_skip(&mut self, point: Point) {
        self.column_start.insert(point.line, point.column);
        self.account_for_potential_skip();
    }

    fn account_for_potential_skip(&mut self) {
        if self.point.column < 2
            && let Some(column) = self.column_start.get(&self.point.line)
        {
            self.point.column = *column;
            self.point.offset += column.saturating_sub(1);
        }
    }

    pub fn now(&self) -> Point {
        self.point
    }

    pub fn is_lazy(&self) -> bool {
        self.parser.lazy.contains(&self.point.line)
    }

    pub fn interrupting(&self) -> bool {
        self.own_interrupt.unwrap_or(self.interrupt)
    }

    pub fn set_interrupt(&mut self, value: bool) {
        match &mut self.own_interrupt {
            Some(own) => *own = value,
            None => self.interrupt = value,
        }
    }

    pub fn container_state(&mut self) -> &mut ContainerState {
        &mut self.container_states[self.container]
    }

    pub fn new_container_state(&mut self) {
        self.container_states.push(ContainerState::default());
        self.container = self.container_states.len() - 1;
    }

    pub fn current(&self) -> Option<Code> {
        let ranges = &self.parser.contexts[self.context].ranges;
        if self.point.chunk < ranges.len() {
            return self.parser.codes.get(self.point.index).copied();
        }
        (self.ended && self.point.chunk == ranges.len()).then_some(EOF)
    }

    pub fn consume(&mut self, code: Code) {
        if markdown_line_ending(code) {
            self.point.line += 1;
            self.point.column = 1;
            self.point.offset += if code == CARRIAGE_RETURN_LINE_FEED {
                2
            } else {
                1
            };
            self.account_for_potential_skip();
        } else if code != VIRTUAL_SPACE {
            self.point.column += 1;
            self.point.offset += 1;
        }
        let ranges = &self.parser.contexts[self.context].ranges;
        self.point.index += 1;
        if ranges
            .get(self.point.chunk)
            .is_none_or(|range| self.point.index >= range.1)
        {
            self.point.chunk += 1;
            if let Some(next) = ranges.get(self.point.chunk) {
                self.point.index = next.0;
            }
        }
        self.previous = code;
    }

    pub fn enter(&mut self, kind: Kind) -> TokenId {
        let id = self.parser.add_token(kind, self.point, self.point);
        self.parser.token_mut(id).ended = false;
        self.events.push(Event {
            enter: true,
            token: id,
            context: self.context,
        });
        self.stack.push(id);
        id
    }

    pub fn exit(&mut self, kind: Kind) -> TokenId {
        let id = match self.stack.pop() {
            Some(id) => id,
            None => self.parser.add_token(kind, self.point, self.point),
        };
        debug_assert!(self.parser.token(id).kind == kind);
        let point = self.point;
        let token = self.parser.token_mut(id);
        token.end = point;
        token.ended = true;
        self.events.push(Event {
            enter: false,
            token: id,
            context: self.context,
        });
        id
    }

    /// `enter(kind); consume(code); exit(kind)`.
    pub fn single(&mut self, kind: Kind, code: Code) {
        self.enter(kind);
        self.consume(code);
        self.exit(kind);
    }

    pub fn token(&self, id: TokenId) -> &Token {
        self.parser.token(id)
    }

    pub fn token_mut(&mut self, id: TokenId) -> &mut Token {
        self.parser.token_mut(id)
    }

    pub fn tail_kind(&self) -> Option<Kind> {
        self.events.last().map(|event| self.parser.kind(*event))
    }

    /// Size in columns of the last event when it is a `kind`, a run of spaces and tabs.
    pub fn tail_space(&self, kind: Kind) -> Option<usize> {
        self.events
            .last()
            .filter(|event| self.parser.kind(**event) == kind)
            .map(|event| self.parser.space_size(*event))
    }

    pub fn serialize_token(&self, id: TokenId) -> String {
        let token = self.token(id);
        self.parser
            .serialize_points(self.context, token.start, token.end)
    }

    fn main(&mut self) {
        while let Some(code) = self.current() {
            match mem::take(&mut self.pending) {
                Pending::End => {
                    self.pending = Pending::End;
                    return;
                }
                Pending::Start(kind, list) => self.start(kind, list, 0),
                Pending::Step => {
                    let Some(mut frame) = self.frames.pop() else {
                        return;
                    };
                    self.own_interrupt = frame.interrupt;
                    let signal = frame.machine.step(self, code);
                    frame.interrupt = self.own_interrupt.take();
                    match signal {
                        Signal::Pause => self.frames.push(frame),
                        Signal::Hook(kind, list) => {
                            self.frames.push(frame);
                            self.pending = Pending::Start(kind, list);
                        }
                        Signal::Call(machine) => {
                            let interrupt = frame.interrupt;
                            self.frames.push(frame);
                            self.frames.push(Frame {
                                machine,
                                interrupt,
                                hook: None,
                            });
                        }
                        Signal::Finished(ok) => self.finish(frame.hook, ok),
                        Signal::End => self.pending = Pending::End,
                    }
                }
            }
        }
    }

    fn start(&mut self, kind: HookKind, list: List, index: usize) {
        let Some(construct) = list.get(index) else {
            self.resume_parent(false);
            return;
        };
        let snapshot = self.store();
        if !construct.partial() {
            self.current_construct = Some(construct);
        }
        let machine = construct.tokenize(self);
        self.frames.push(Frame {
            machine,
            interrupt: (kind == HookKind::Interrupt).then_some(true),
            hook: Some(Hook {
                kind,
                list,
                index,
                snapshot,
            }),
        });
    }

    fn finish(&mut self, hook: Option<Hook>, ok: bool) {
        let Some(hook) = hook else {
            self.resume_parent(ok);
            return;
        };
        if !ok {
            self.restore(hook.snapshot);
            self.start(hook.kind, hook.list, hook.index + 1);
            return;
        }
        if hook.kind == HookKind::Attempt {
            if let Some(construct) = hook.list.get(hook.index) {
                self.add_result(construct, hook.snapshot.events);
            }
        } else {
            self.restore(hook.snapshot);
        }
        self.resume_parent(true);
    }

    fn resume_parent(&mut self, ok: bool) {
        if let Some(parent) = self.frames.last_mut() {
            parent.machine.child_finished(ok);
        }
    }

    fn add_result(&mut self, construct: Construct, from: usize) {
        if let Some(resolver) = construct.resolve_all()
            && !self.resolve_all.contains(&resolver)
        {
            self.resolve_all.push(resolver);
        }
        if let Some(resolve) = construct.resolve() {
            let events = self.events.split_off(from.min(self.events.len()));
            let resolved = resolve(events, self);
            self.events.extend(resolved);
        }
        if let Some(resolve_to) = construct.resolve_to() {
            let events = mem::take(&mut self.events);
            self.events = resolve_to(events, self);
        }
    }

    fn store(&self) -> Snapshot {
        Snapshot {
            point: self.point,
            previous: self.previous,
            current_construct: self.current_construct,
            events: self.events.len(),
            stack: self.stack.clone(),
        }
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.point = snapshot.point;
        self.previous = snapshot.previous;
        self.current_construct = snapshot.current_construct;
        self.events.truncate(snapshot.events);
        self.stack = snapshot.stack;
        self.account_for_potential_skip();
    }
}

/// `resolveAll(context.parser.constructs.insideSpan.null, events, context)`.
pub fn resolve_inside_span(mut events: Vec<Event>, t: &mut Tokenizer) -> Vec<Event> {
    for resolver in t.parser.options.inside_span() {
        events = resolver.run(events, t);
    }
    events
}
