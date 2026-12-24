//! Links and images: label starts, label ends, resources and references.
//!
//! Ported from micromark-core-commonmark 2.0.3,
//! `lib/{label-start-image,label-start-link,label-end}.js`.

use super::character::{Code, markdown_line_ending_or_space, normalize_identifier};
use super::constructs::Construct;
use super::factories::{DestinationKinds, destination, label, title, whitespace};
use super::flow::label_text;
use super::token::{Event, Kind, TokenId};
use super::tokenizer::{
    Machine, Next, Step, Tokenize, Tokenizer, attempt, machine, nok, ok, ok_if,
    resolve_inside_span, to,
};

pub struct LabelStart;

#[derive(Clone, Copy)]
pub enum LabelStartState {
    Image,
    ImageOpen,
    Link,
    After,
}

impl LabelStart {
    pub fn start_image() -> Box<dyn Machine> {
        machine(Self, LabelStartState::Image)
    }

    pub fn start_link() -> Box<dyn Machine> {
        machine(Self, LabelStartState::Link)
    }
}

impl Tokenize for LabelStart {
    type State = LabelStartState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use LabelStartState::*;
        match state {
            Image => {
                t.enter(Kind::LabelImage);
                t.single(Kind::LabelImageMarker, code);
                to(ImageOpen)
            }
            ImageOpen => {
                if code == 91 {
                    t.single(Kind::LabelMarker, code);
                    t.exit(Kind::LabelImage);
                    return to(After);
                }
                nok()
            }
            Link => {
                t.enter(Kind::LabelLink);
                t.single(Kind::LabelMarker, code);
                t.exit(Kind::LabelLink);
                to(After)
            }
            After => ok(),
        }
    }
}

pub struct LabelEnd {
    label_start: Option<TokenId>,
    defined: bool,
}

#[derive(Clone, Copy)]
pub enum LabelEndState {
    Start,
    After,
    ReferenceNotFull,
    Nok,
}

impl LabelEnd {
    pub fn start(t: &Tokenizer) -> Box<dyn Machine> {
        let label_start = t.events.iter().rev().map(|event| event.token).find(|id| {
            let token = t.token(*id);
            matches!(token.kind, Kind::LabelImage | Kind::LabelLink) && !token.balanced
        });
        let construct = Self {
            label_start,
            defined: false,
        };
        machine(construct, LabelEndState::Start)
    }
}

impl Tokenize for LabelEnd {
    type State = LabelEndState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        let Some(label_start) = self.label_start else {
            return nok();
        };
        match state {
            LabelEndState::Start => {
                if t.token(label_start).inactive {
                    return to(LabelEndState::Nok);
                }
                let start = t.token(label_start).end;
                let text = t.parser.serialize_points(t.context, start, t.now());
                self.defined = t.parser.defined.contains(&normalize_identifier(&text));
                t.enter(Kind::LabelEnd);
                t.single(Kind::LabelMarker, code);
                t.exit(Kind::LabelEnd);
                to(LabelEndState::After)
            }
            LabelEndState::After => match code {
                40 => attempt(
                    Construct::Resource,
                    Next::Ok,
                    if self.defined {
                        Next::Ok
                    } else {
                        Next::To(LabelEndState::Nok)
                    },
                ),
                91 => attempt(
                    Construct::ReferenceFull,
                    Next::Ok,
                    Next::To(if self.defined {
                        LabelEndState::ReferenceNotFull
                    } else {
                        LabelEndState::Nok
                    }),
                ),
                _ if self.defined => ok(),
                _ => to(LabelEndState::Nok),
            },
            LabelEndState::ReferenceNotFull => attempt(
                Construct::ReferenceCollapsed,
                Next::Ok,
                Next::To(LabelEndState::Nok),
            ),
            LabelEndState::Nok => {
                t.token_mut(label_start).balanced = true;
                nok()
            }
        }
    }
}

/// Turns the label starts and ends that matched nothing into data.
pub fn resolve_all_label_end(events: Vec<Event>, t: &mut Tokenizer) -> Vec<Event> {
    let mut result = Vec::with_capacity(events.len());
    let mut index = 0;
    while let Some(event) = events.get(index) {
        result.push(*event);
        let token = t.token_mut(event.token);
        let inner = match token.kind {
            Kind::LabelImage => 4,
            Kind::LabelLink | Kind::LabelEnd => 2,
            _ => 0,
        };
        if inner > 0 {
            token.kind = Kind::Data;
        }
        index += inner + 1;
    }
    result
}

pub fn resolve_to_label_end(mut events: Vec<Event>, t: &mut Tokenizer) -> Vec<Event> {
    let mut offset = 0;
    let mut open = None;
    let mut close = None;
    for (index, event) in events.iter().enumerate().rev() {
        let token = t.token_mut(event.token);
        if open.is_some() {
            // Stop at an earlier link: its label starts are inactive already.
            if token.kind == Kind::Link || (token.kind == Kind::LabelLink && token.inactive) {
                break;
            }
            if event.enter && token.kind == Kind::LabelLink {
                token.inactive = true;
            }
        } else if close.is_some() {
            if event.enter
                && matches!(token.kind, Kind::LabelImage | Kind::LabelLink)
                && !token.balanced
            {
                open = Some(index);
                if token.kind != Kind::LabelLink {
                    offset = 2;
                    break;
                }
            }
        } else if token.kind == Kind::LabelEnd {
            close = Some(index);
        }
    }
    let (Some(open), Some(close), Some(last)) = (open, close, events.last().copied()) else {
        return events;
    };
    if close < open + offset + 7 {
        return events;
    }

    let context = t.context;
    let start = t.token(events[open].token).start;
    let is_link = t.parser.kind(events[open]) == Kind::LabelLink;
    let group_kind = if is_link { Kind::Link } else { Kind::Image };
    let group_end = t.token(last.token).end;
    let label_end = t.token(events[close].token).end;
    let text_start = t.token(events[open + offset + 2].token).end;
    let text_end = t.token(events[close - 2].token).start;
    let group = t.parser.add_token(group_kind, start, group_end);
    let label = t.parser.add_token(Kind::Label, start, label_end);
    let text = t.parser.add_token(Kind::LabelText, text_start, text_end);

    let mut media = Vec::with_capacity(events.len() - open + 6);
    media.push(Event::enter(group, context));
    media.push(Event::enter(label, context));
    media.extend(&events[open + 1..open + offset + 3]);
    media.push(Event::enter(text, context));
    let between = events[open + offset + 4..close - 3].to_vec();
    media.extend(resolve_inside_span(between, t));
    media.push(Event::exit(text, context));
    media.extend(&events[close - 2..close]);
    media.push(Event::exit(label, context));
    media.extend(&events[close + 1..]);
    media.push(Event::exit(group, context));
    events.truncate(open);
    events.extend(media);
    events
}

const RESOURCE_DESTINATION: DestinationKinds = DestinationKinds {
    destination: Kind::ResourceDestination,
    literal: Kind::ResourceDestinationLiteral,
    literal_marker: Kind::ResourceDestinationLiteralMarker,
    raw: Kind::ResourceDestinationRaw,
    string: Kind::ResourceDestinationString,
};

pub struct Resource;

#[derive(Clone, Copy)]
pub enum ResourceState {
    Start,
    Before,
    Open,
    DestinationAfter,
    Between,
    TitleAfter,
    End,
}

impl Resource {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, ResourceState::Start)
    }
}

impl Tokenize for Resource {
    type State = ResourceState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use ResourceState::*;
        match state {
            Start => {
                t.enter(Kind::Resource);
                t.single(Kind::ResourceMarker, code);
                to(Before)
            }
            Before => whitespace(Next::To(Open)),
            Open => {
                if code == 41 {
                    return to(End);
                }
                Step::Call(
                    destination(RESOURCE_DESTINATION, Some(32)),
                    Next::To(DestinationAfter),
                    Next::Nok,
                )
            }
            DestinationAfter => {
                if markdown_line_ending_or_space(code) {
                    whitespace(Next::To(Between))
                } else {
                    to(End)
                }
            }
            Between => {
                if !matches!(code, 34 | 39 | 40) {
                    return to(End);
                }
                let title = title(
                    Kind::ResourceTitle,
                    Kind::ResourceTitleMarker,
                    Kind::ResourceTitleString,
                );
                Step::Call(title, Next::To(TitleAfter), Next::Nok)
            }
            TitleAfter => whitespace(Next::To(End)),
            End => {
                if code == 41 {
                    t.single(Kind::ResourceMarker, code);
                    t.exit(Kind::Resource);
                    return ok();
                }
                nok()
            }
        }
    }
}

pub struct ReferenceFull;

#[derive(Clone, Copy)]
pub enum ReferenceFullState {
    Start,
    After,
}

impl ReferenceFull {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, ReferenceFullState::Start)
    }
}

impl Tokenize for ReferenceFull {
    type State = ReferenceFullState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, _: Code) -> Step<Self::State> {
        match state {
            ReferenceFullState::Start => Step::Call(
                label(
                    Kind::Reference,
                    Kind::ReferenceMarker,
                    Kind::ReferenceString,
                ),
                Next::To(ReferenceFullState::After),
                Next::Nok,
            ),
            ReferenceFullState::After => {
                let identifier = normalize_identifier(&label_text(t));
                ok_if(t.parser.defined.contains(&identifier))
            }
        }
    }
}

pub struct ReferenceCollapsed;

#[derive(Clone, Copy)]
pub enum ReferenceCollapsedState {
    Start,
    Open,
}

impl ReferenceCollapsed {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, ReferenceCollapsedState::Start)
    }
}

impl Tokenize for ReferenceCollapsed {
    type State = ReferenceCollapsedState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            ReferenceCollapsedState::Start => {
                t.enter(Kind::Reference);
                t.single(Kind::ReferenceMarker, code);
                to(ReferenceCollapsedState::Open)
            }
            ReferenceCollapsedState::Open => {
                if code == 93 {
                    t.single(Kind::ReferenceMarker, code);
                    t.exit(Kind::Reference);
                    return ok();
                }
                nok()
            }
        }
    }
}
