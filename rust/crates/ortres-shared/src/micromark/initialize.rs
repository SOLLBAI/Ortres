//! The outermost state of each content type.
//!
//! Ported from micromark 4.0.2, `lib/initialize/{document,flow,content,text}.js`.

use super::character::{Code, EOF, TAB, VIRTUAL_SPACE, markdown_line_ending};
use super::constructs::{Construct, ParseOptions, ResolveAll};
use super::container::exit_container;
use super::factories::space;
use super::token::{ContentType, Event, Kind, Point, Token, TokenId};
use super::tokenizer::{Machine, Next, Step, Tokenize, Tokenizer, attempt, check, machine, to};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Initial {
    Document,
    Flow,
    Content,
    Text,
    String,
}

impl Initial {
    pub fn tokenize(self) -> Box<dyn Machine> {
        match self {
            Self::Document => machine(Document::default(), DocumentState::Start),
            Self::Flow => machine(Flow, FlowState::Initial),
            Self::Content => machine(Content { previous: None }, ContentState::Start),
            Self::Text => machine(Text { string: false }, TextState::Start),
            Self::String => machine(Text { string: true }, TextState::Start),
        }
    }

    pub fn resolve_all(self) -> Option<ResolveAll> {
        match self {
            Self::Text => Some(ResolveAll::TextWithSuffixes),
            Self::String => Some(ResolveAll::Text),
            Self::Document | Self::Flow | Self::Content => None,
        }
    }
}

impl From<ContentType> for Initial {
    fn from(content: ContentType) -> Self {
        match content {
            ContentType::Flow => Self::Flow,
            ContentType::Content => Self::Content,
            ContentType::Text => Self::Text,
            ContentType::String => Self::String,
        }
    }
}

struct ChildFlow {
    tokenizer: Tokenizer,
    /// Where its events go in [`super::tokenizer::Parser::flows`].
    id: usize,
}

#[derive(Default)]
struct Document {
    /// Open containers with the index of their state.
    stack: Vec<(Construct, usize)>,
    continued: usize,
    child_flow: Option<ChildFlow>,
    child_token: Option<TokenId>,
    line_start_offset: usize,
}

#[derive(Clone, Copy)]
enum DocumentState {
    Start,
    DocumentContinue,
    CheckNewContainers,
    ThereIsANewContainer,
    ThereIsNoNewContainer,
    DocumentContinued,
    ContainerContinue,
    FlowStart,
    FlowContinue,
}

impl Tokenize for Document {
    type State = DocumentState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use DocumentState::*;
        match state {
            Start => {
                let Some((construct, container)) = self.stack.get(self.continued).copied() else {
                    return to(CheckNewContainers);
                };
                t.container = container;
                let continuation = match construct {
                    Construct::BlockQuote => Construct::BlockQuoteContinuation,
                    Construct::FootnoteDefinition => Construct::FootnoteContinuation,
                    _ => Construct::ListContinuation,
                };
                attempt(
                    continuation,
                    Next::To(DocumentContinue),
                    Next::To(CheckNewContainers),
                )
            }
            DocumentContinue => {
                self.continued += 1;
                if !t.container_state().close_flow {
                    return to(Start);
                }
                t.container_state().close_flow = false;
                self.close_flow(t);
                self.exit_containers_after_flow(t, 1);
                to(CheckNewContainers)
            }
            CheckNewContainers => {
                if self.continued == self.stack.len() {
                    let Some(child) = &self.child_flow else {
                        return to(DocumentContinued);
                    };
                    let current = child.tokenizer.current_construct;
                    if current.is_some_and(Construct::concrete) {
                        return to(FlowStart);
                    }
                    t.interrupt = current.is_some();
                }
                t.new_container_state();
                check(
                    Construct::Container,
                    Next::To(ThereIsANewContainer),
                    Next::To(ThereIsNoNewContainer),
                )
            }
            ThereIsANewContainer => {
                self.close_flow(t);
                self.exit_containers(t, self.continued);
                to(DocumentContinued)
            }
            ThereIsNoNewContainer => {
                let now = t.now();
                if self.continued == self.stack.len() {
                    t.parser.lazy.remove(&now.line);
                } else {
                    t.parser.lazy.insert(now.line);
                }
                self.line_start_offset = now.offset;
                to(FlowStart)
            }
            DocumentContinued => {
                t.new_container_state();
                attempt(
                    Construct::Container,
                    Next::To(ContainerContinue),
                    Next::To(FlowStart),
                )
            }
            ContainerContinue => {
                self.continued += 1;
                if let Some(construct) = t.current_construct {
                    self.stack.push((construct, t.container));
                }
                to(DocumentContinued)
            }
            FlowStart => {
                if code == EOF {
                    self.close_flow(t);
                    self.exit_containers(t, 0);
                    t.consume(code);
                    return Step::End;
                }
                let child = self.child_flow.get_or_insert_with(|| {
                    t.parser.flows.push(Vec::new());
                    let id = t.parser.flows.len() - 1;
                    let from = t.now();
                    ChildFlow {
                        tokenizer: Tokenizer::new(&mut t.parser, Initial::Flow, from),
                        id,
                    }
                });
                let id = child.id;
                let token = t.enter(Kind::ChunkFlow);
                let token = t.token_mut(token);
                token.content_type = Some(ContentType::Flow);
                token.flow = Some(id);
                to(FlowContinue)
            }
            FlowContinue => {
                if code == EOF {
                    let token = t.exit(Kind::ChunkFlow);
                    self.write_to_child(t, token, true);
                    self.store_child_events(t);
                    self.exit_containers(t, 0);
                    t.consume(code);
                    return Step::End;
                }
                t.consume(code);
                if markdown_line_ending(code) {
                    let token = t.exit(Kind::ChunkFlow);
                    self.write_to_child(t, token, false);
                    self.continued = 0;
                    t.interrupt = false;
                    return to(Start);
                }
                to(FlowContinue)
            }
        }
    }
}

impl Document {
    fn write_to_child(&mut self, t: &mut Tokenizer, id: TokenId, end_of_file: bool) {
        let Token { start, end, .. } = *t.token(id);
        let ranges = t.parser.slice_ranges(t.context, start, end);
        if let Some(previous) = self.child_token {
            t.token_mut(previous).next = Some(id);
        }
        self.child_token = Some(id);
        let Some(child) = &mut self.child_flow else {
            return;
        };
        child.tokenizer.define_skip(start);
        child.tokenizer.write(&mut t.parser, &ranges, end_of_file);

        // A lazy line that the flow did not take as a continuation closes the containers.
        if !t.parser.lazy.contains(&start.line) {
            return;
        }
        let continues = child.tokenizer.events.iter().rev().any(|event| {
            let token = t.token(event.token);
            token.start.offset < self.line_start_offset
                && (!token.ended || token.end.offset > self.line_start_offset)
        });
        if !continues {
            self.exit_containers_after_flow(t, 2);
        }
    }

    /// Exits the containers past `continued` and moves their exits right after an earlier
    /// flow chunk: the `nth` from the end.
    fn exit_containers_after_flow(&mut self, t: &mut Tokenizer, nth: usize) {
        let before_exits = t.events.len();
        let flow = t
            .events
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, event)| !event.enter && t.parser.kind(**event) == Kind::ChunkFlow)
            .nth(nth - 1)
            .map(|(index, event)| (index, t.token(event.token).end));
        self.exit_containers(t, self.continued);
        let exits = t.events.split_off(before_exits);
        let mut after_flow = 0;
        if let Some((index, point)) = flow {
            for event in &exits {
                t.token_mut(event.token).end = point;
            }
            after_flow = index + 1;
        }
        t.events.splice(after_flow..after_flow, exits);
    }

    fn exit_containers(&mut self, t: &mut Tokenizer, size: usize) {
        while self.stack.len() > size {
            if let Some((construct, container)) = self.stack.pop() {
                t.container = container;
                exit_container(construct, t);
            }
        }
    }

    fn close_flow(&mut self, t: &mut Tokenizer) {
        if let Some(child) = &mut self.child_flow {
            child.tokenizer.write(&mut t.parser, &[], true);
            self.store_child_events(t);
            t.container_state().close_flow = false;
        }
    }

    fn store_child_events(&mut self, t: &mut Tokenizer) {
        if let Some(child) = self.child_flow.take() {
            t.parser.flows[child.id] = child.tokenizer.events;
        }
        self.child_token = None;
    }
}

struct Flow;

#[derive(Clone, Copy)]
enum FlowState {
    Initial,
    BeforeInitialConstruct,
    BeforePrefix,
    BeforeConstruct,
    BeforeContent,
    AtBlankEnding,
    AfterConstruct,
}

impl Tokenize for Flow {
    type State = FlowState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use FlowState::*;
        match state {
            Initial => attempt(
                Construct::BlankLine,
                Next::To(AtBlankEnding),
                Next::To(BeforeInitialConstruct),
            ),
            BeforeInitialConstruct => attempt(
                t.parser.options.flow_initial(code),
                Next::To(AfterConstruct),
                Next::To(BeforePrefix),
            ),
            BeforePrefix => space(Kind::LinePrefix, None, Next::To(BeforeConstruct)),
            BeforeConstruct => attempt(
                t.parser.options.flow(code),
                Next::To(AfterConstruct),
                Next::To(BeforeContent),
            ),
            BeforeContent => attempt(Construct::Content, Next::To(AfterConstruct), Next::Nok),
            AtBlankEnding | AfterConstruct => {
                if code == EOF {
                    t.consume(code);
                    return Step::End;
                }
                let kind = if matches!(state, AtBlankEnding) {
                    Kind::LineEndingBlank
                } else {
                    Kind::LineEnding
                };
                t.single(kind, code);
                t.current_construct = None;
                to(Initial)
            }
        }
    }
}

struct Content {
    previous: Option<TokenId>,
}

#[derive(Clone, Copy)]
enum ContentState {
    Start,
    AfterStartConstruct,
    ParagraphInitial,
    LineStart,
    Data,
}

impl Tokenize for Content {
    type State = ContentState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use ContentState::*;
        match state {
            Start => attempt(
                t.parser.options.content_initial(code),
                Next::To(AfterStartConstruct),
                Next::To(ParagraphInitial),
            ),
            AfterStartConstruct => {
                if code == EOF {
                    t.consume(code);
                    return Step::End;
                }
                t.single(Kind::LineEnding, code);
                space(Kind::LinePrefix, None, Next::To(Start))
            }
            ParagraphInitial => {
                t.enter(Kind::Paragraph);
                to(LineStart)
            }
            LineStart => {
                let token = t.enter(Kind::ChunkText);
                t.token_mut(token).content_type = Some(ContentType::Text);
                if let Some(previous) = self.previous.replace(token) {
                    t.token_mut(previous).next = Some(token);
                }
                to(Data)
            }
            Data => {
                if code == EOF {
                    t.exit(Kind::ChunkText);
                    t.exit(Kind::Paragraph);
                    t.consume(code);
                    return Step::End;
                }
                t.consume(code);
                if markdown_line_ending(code) {
                    t.exit(Kind::ChunkText);
                    return to(LineStart);
                }
                to(Data)
            }
        }
    }
}

struct Text {
    string: bool,
}

#[derive(Clone, Copy)]
enum TextState {
    Start,
    NotText,
    Data,
}

impl Text {
    fn constructs(&self, options: ParseOptions, code: Code) -> super::constructs::List {
        if self.string {
            options.string(code)
        } else {
            options.text(code)
        }
    }
}

impl Tokenize for Text {
    type State = TextState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        let list = self.constructs(t.parser.options, code);
        let at_break = code == EOF
            || list
                .iter()
                .any(|construct| construct.allowed_after_previous(t));
        match state {
            TextState::Start | TextState::Data if at_break => {
                if matches!(state, TextState::Data) {
                    t.exit(Kind::Data);
                }
                attempt(
                    list,
                    Next::To(TextState::Start),
                    Next::To(TextState::NotText),
                )
            }
            TextState::Data => {
                t.consume(code);
                to(TextState::Data)
            }
            TextState::Start | TextState::NotText => {
                if code == EOF {
                    t.consume(code);
                    return Step::End;
                }
                t.enter(Kind::Data);
                t.consume(code);
                to(TextState::Data)
            }
        }
    }
}

/// Joins adjacent data.
pub fn resolve_all_text(events: Vec<Event>, t: &mut Tokenizer) -> Vec<Event> {
    let mut result: Vec<Event> = Vec::with_capacity(events.len());
    let mut index = 0;
    while let Some(event) = events.get(index) {
        result.push(*event);
        index += 1;
        if t.parser.kind(*event) != Kind::Data {
            continue;
        }
        let mut end = index;
        while events
            .get(end)
            .is_some_and(|event| t.parser.kind(*event) == Kind::Data)
        {
            end += 1;
        }
        if end > index {
            let last = t.token(events[end - 1].token).end;
            t.token_mut(event.token).end = last;
            result.push(events[index]);
        }
        index = end;
    }
    result
}

pub fn resolve_all_text_with_suffixes(events: Vec<Event>, t: &mut Tokenizer) -> Vec<Event> {
    let events = resolve_all_text(events, t);
    let mut result: Vec<Event> = Vec::with_capacity(events.len());
    let trailing = t.parser.contexts[t.context].text_trailing;
    for (index, event) in events.iter().enumerate() {
        result.push(*event);
        if event.enter || t.parser.kind(*event) != Kind::Data {
            continue;
        }
        let next = events.get(index + 1);
        if next.is_none_or(|next| t.parser.kind(*next) == Kind::LineEnding) {
            resolve_line_suffix(*event, next.is_none(), trailing, t, &mut result);
        }
    }
    result
}

fn resolve_line_suffix(
    data: Event,
    at_end: bool,
    trailing: bool,
    t: &mut Tokenizer,
    result: &mut Vec<Event>,
) {
    let Token { start, end, .. } = *t.token(data.token);
    let mut size = 0;
    let mut tabs = false;
    let mut length = 0;
    for code in t.parser.slice_codes(data.context, start, end).rev() {
        match code {
            32 => size += 1,
            TAB => {
                tabs = true;
                size += 1;
            }
            VIRTUAL_SPACE => {}
            _ => break,
        }
        length += 1;
    }
    let ranges = t.parser.slice_ranges(data.context, start, end);
    let Some(last) = ranges.last().filter(|_| size > 0 && !(trailing && at_end)) else {
        return;
    };
    let kind = if at_end || tabs || size < 2 {
        Kind::LineSuffix
    } else {
        Kind::HardBreakTrailing
    };
    let suffix_start = Point {
        column: end.column.saturating_sub(size),
        offset: end.offset.saturating_sub(size),
        line: end.line,
        chunk: start.chunk + ranges.len() - 1,
        index: last.1.saturating_sub(length),
    };
    t.token_mut(data.token).end = suffix_start;
    if start.offset == suffix_start.offset {
        let token = t.token_mut(data.token);
        token.kind = kind;
        token.start = suffix_start;
        token.end = end;
    } else {
        let token = t.parser.add_token(kind, suffix_start, end);
        result.extend(Event::pair(token, data.context));
    }
}
