//! Raw HTML in flow and in text.
//!
//! Ported from micromark-core-commonmark 2.0.3, `lib/{html-flow,html-text}.js`, and
//! micromark-util-html-tag-name 2.0.1, `index.js`.

use super::character::{
    Code, EOF, ascii_alpha, ascii_alphanumeric, markdown_line_ending,
    markdown_line_ending_or_space, markdown_space,
};
use super::constructs::Construct;
use super::factories::space;
use super::token::{Event, Kind};
use super::tokenizer::{
    Machine, Next, Step, Tokenize, Tokenizer, attempt, check, machine, nok, ok, to,
};

const HTML_BLOCK_NAMES: [&str; 62] = [
    "address",
    "article",
    "aside",
    "base",
    "basefont",
    "blockquote",
    "body",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hr",
    "html",
    "iframe",
    "legend",
    "li",
    "link",
    "main",
    "menu",
    "menuitem",
    "nav",
    "noframes",
    "ol",
    "optgroup",
    "option",
    "p",
    "param",
    "search",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "track",
    "ul",
];
const HTML_RAW_NAMES: [&str; 4] = ["pre", "script", "style", "textarea"];
const CDATA: [u8; 6] = *b"CDATA[";

fn push_ascii(buffer: &mut String, code: Code) {
    if let Ok(byte) = u8::try_from(code) {
        buffer.push(char::from(byte.to_ascii_lowercase()));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HtmlKind {
    Raw,
    Comment,
    Instruction,
    Declaration,
    Cdata,
    Basic,
    Complete,
}

pub struct HtmlFlow {
    kind: HtmlKind,
    closing_tag: bool,
    /// Lowercase.
    buffer: String,
    index: usize,
    quote: Code,
}

#[derive(Clone, Copy)]
pub enum HtmlFlowState {
    Start,
    Open,
    DeclarationOpen,
    CommentOpenInside,
    CdataOpenInside,
    TagCloseStart,
    TagName,
    BasicSelfClosing,
    CompleteClosingTagAfter,
    CompleteAttributeNameBefore,
    CompleteAttributeName,
    CompleteAttributeNameAfter,
    CompleteAttributeValueBefore,
    CompleteAttributeValueQuoted,
    CompleteAttributeValueUnquoted,
    CompleteAttributeValueQuotedAfter,
    CompleteEnd,
    CompleteAfter,
    Continuation,
    ContinuationStart,
    ContinuationStartNonLazy,
    ContinuationBefore,
    ContinuationCommentInside,
    ContinuationRawTagOpen,
    ContinuationRawEndTag,
    ContinuationCdataInside,
    ContinuationDeclarationInside,
    ContinuationClose,
    ContinuationAfter,
}

impl HtmlFlow {
    pub fn start() -> Box<dyn Machine> {
        let construct = Self {
            kind: HtmlKind::Complete,
            closing_tag: false,
            buffer: String::new(),
            index: 0,
            quote: EOF,
        };
        machine(construct, HtmlFlowState::Start)
    }
}

/// `self.interrupt ? ok : state`: an interrupting construct only needs its start.
fn ok_or(t: &Tokenizer, state: HtmlFlowState) -> Step<HtmlFlowState> {
    if t.interrupting() { ok() } else { to(state) }
}

impl Tokenize for HtmlFlow {
    type State = HtmlFlowState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use HtmlFlowState::*;
        let at_line_end = code == EOF || markdown_line_ending(code);
        match state {
            Start => {
                t.enter(Kind::HtmlFlow);
                t.enter(Kind::HtmlFlowData);
                t.consume(code);
                to(Open)
            }
            Open => match code {
                33 => {
                    t.consume(code);
                    to(DeclarationOpen)
                }
                47 => {
                    t.consume(code);
                    self.closing_tag = true;
                    to(TagCloseStart)
                }
                63 => {
                    t.consume(code);
                    self.kind = HtmlKind::Instruction;
                    ok_or(t, ContinuationDeclarationInside)
                }
                _ => to(TagCloseStart),
            },
            DeclarationOpen => {
                if code == 45 {
                    t.consume(code);
                    self.kind = HtmlKind::Comment;
                    return to(CommentOpenInside);
                }
                if code == 91 {
                    t.consume(code);
                    self.kind = HtmlKind::Cdata;
                    self.index = 0;
                    return to(CdataOpenInside);
                }
                if ascii_alpha(code) {
                    t.consume(code);
                    self.kind = HtmlKind::Declaration;
                    return ok_or(t, ContinuationDeclarationInside);
                }
                nok()
            }
            CommentOpenInside => {
                if code == 45 {
                    t.consume(code);
                    return ok_or(t, ContinuationDeclarationInside);
                }
                nok()
            }
            CdataOpenInside => {
                if CDATA.get(self.index).copied().map(Code::from) != Some(code) {
                    return nok();
                }
                self.index += 1;
                t.consume(code);
                if self.index == CDATA.len() {
                    ok_or(t, Continuation)
                } else {
                    to(CdataOpenInside)
                }
            }
            // The first letter of a tag name, also after `<`.
            TagCloseStart => {
                if ascii_alpha(code) {
                    t.consume(code);
                    push_ascii(&mut self.buffer, code);
                    return to(TagName);
                }
                nok()
            }
            TagName => {
                if matches!(code, EOF | 47 | 62) || markdown_line_ending_or_space(code) {
                    let slash = code == 47;
                    let name = self.buffer.as_str();
                    if !slash && !self.closing_tag && HTML_RAW_NAMES.contains(&name) {
                        self.kind = HtmlKind::Raw;
                        return ok_or(t, Continuation);
                    }
                    if HTML_BLOCK_NAMES.contains(&name) {
                        self.kind = HtmlKind::Basic;
                        if slash {
                            t.consume(code);
                            return to(BasicSelfClosing);
                        }
                        return ok_or(t, Continuation);
                    }
                    self.kind = HtmlKind::Complete;
                    return if t.interrupting() && !t.is_lazy() {
                        nok()
                    } else if self.closing_tag {
                        to(CompleteClosingTagAfter)
                    } else {
                        to(CompleteAttributeNameBefore)
                    };
                }
                if code == 45 || ascii_alphanumeric(code) {
                    t.consume(code);
                    push_ascii(&mut self.buffer, code);
                    return to(TagName);
                }
                nok()
            }
            BasicSelfClosing => {
                if code == 62 {
                    t.consume(code);
                    return ok_or(t, Continuation);
                }
                nok()
            }
            CompleteClosingTagAfter => {
                if markdown_space(code) {
                    t.consume(code);
                    return to(CompleteClosingTagAfter);
                }
                to(CompleteEnd)
            }
            CompleteAttributeNameBefore => {
                if code == 47 {
                    t.consume(code);
                    return to(CompleteEnd);
                }
                if matches!(code, 58 | 95) || ascii_alpha(code) {
                    t.consume(code);
                    return to(CompleteAttributeName);
                }
                if markdown_space(code) {
                    t.consume(code);
                    return to(CompleteAttributeNameBefore);
                }
                to(CompleteEnd)
            }
            CompleteAttributeName => {
                if matches!(code, 45 | 46 | 58 | 95) || ascii_alphanumeric(code) {
                    t.consume(code);
                    return to(CompleteAttributeName);
                }
                to(CompleteAttributeNameAfter)
            }
            CompleteAttributeNameAfter => {
                if code == 61 {
                    t.consume(code);
                    return to(CompleteAttributeValueBefore);
                }
                if markdown_space(code) {
                    t.consume(code);
                    return to(CompleteAttributeNameAfter);
                }
                to(CompleteAttributeNameBefore)
            }
            CompleteAttributeValueBefore => {
                if matches!(code, EOF | 60 | 61 | 62 | 96) {
                    return nok();
                }
                if matches!(code, 34 | 39) {
                    t.consume(code);
                    self.quote = code;
                    return to(CompleteAttributeValueQuoted);
                }
                if markdown_space(code) {
                    t.consume(code);
                    return to(CompleteAttributeValueBefore);
                }
                to(CompleteAttributeValueUnquoted)
            }
            CompleteAttributeValueQuoted => {
                if code == self.quote {
                    t.consume(code);
                    return to(CompleteAttributeValueQuotedAfter);
                }
                if at_line_end {
                    return nok();
                }
                t.consume(code);
                to(CompleteAttributeValueQuoted)
            }
            CompleteAttributeValueUnquoted => {
                if matches!(code, EOF | 34 | 39 | 47 | 60 | 61 | 62 | 96)
                    || markdown_line_ending_or_space(code)
                {
                    return to(CompleteAttributeNameAfter);
                }
                t.consume(code);
                to(CompleteAttributeValueUnquoted)
            }
            CompleteAttributeValueQuotedAfter => {
                if matches!(code, 47 | 62) || markdown_space(code) {
                    return to(CompleteAttributeNameBefore);
                }
                nok()
            }
            CompleteEnd => {
                if code == 62 {
                    t.consume(code);
                    return to(CompleteAfter);
                }
                nok()
            }
            CompleteAfter => {
                if at_line_end {
                    return to(Continuation);
                }
                if markdown_space(code) {
                    t.consume(code);
                    return to(CompleteAfter);
                }
                nok()
            }
            Continuation => {
                let special = match (code, self.kind) {
                    (45, HtmlKind::Comment) => Some(ContinuationCommentInside),
                    (60, HtmlKind::Raw) => Some(ContinuationRawTagOpen),
                    (62, HtmlKind::Declaration) => Some(ContinuationClose),
                    (63, HtmlKind::Instruction) => Some(ContinuationDeclarationInside),
                    (93, HtmlKind::Cdata) => Some(ContinuationCdataInside),
                    _ => None,
                };
                if let Some(special) = special {
                    t.consume(code);
                    return to(special);
                }
                if at_line_end {
                    t.exit(Kind::HtmlFlowData);
                    let ends_at_blank = matches!(self.kind, HtmlKind::Basic | HtmlKind::Complete);
                    return if code != EOF && ends_at_blank {
                        check(
                            Construct::HtmlBlankLineBefore,
                            Next::To(ContinuationAfter),
                            Next::To(ContinuationStart),
                        )
                    } else {
                        to(ContinuationStart)
                    };
                }
                t.consume(code);
                to(Continuation)
            }
            ContinuationStart => check(
                Construct::NonLazyContinuation,
                Next::To(ContinuationStartNonLazy),
                Next::To(ContinuationAfter),
            ),
            ContinuationStartNonLazy => {
                t.single(Kind::LineEnding, code);
                to(ContinuationBefore)
            }
            ContinuationBefore => {
                if at_line_end {
                    return to(ContinuationStart);
                }
                t.enter(Kind::HtmlFlowData);
                to(Continuation)
            }
            ContinuationCommentInside => {
                if code == 45 {
                    t.consume(code);
                    return to(ContinuationDeclarationInside);
                }
                to(Continuation)
            }
            ContinuationRawTagOpen => {
                if code == 47 {
                    t.consume(code);
                    self.buffer.clear();
                    return to(ContinuationRawEndTag);
                }
                to(Continuation)
            }
            ContinuationRawEndTag => {
                if code == 62 {
                    if HTML_RAW_NAMES.contains(&self.buffer.as_str()) {
                        t.consume(code);
                        return to(ContinuationClose);
                    }
                    return to(Continuation);
                }
                if ascii_alpha(code) && self.buffer.len() < 8 {
                    t.consume(code);
                    push_ascii(&mut self.buffer, code);
                    return to(ContinuationRawEndTag);
                }
                to(Continuation)
            }
            ContinuationCdataInside => {
                if code == 93 {
                    t.consume(code);
                    return to(ContinuationDeclarationInside);
                }
                to(Continuation)
            }
            ContinuationDeclarationInside => {
                if code == 62 {
                    t.consume(code);
                    return to(ContinuationClose);
                }
                if code == 45 && self.kind == HtmlKind::Comment {
                    t.consume(code);
                    return to(ContinuationDeclarationInside);
                }
                to(Continuation)
            }
            ContinuationClose => {
                if at_line_end {
                    t.exit(Kind::HtmlFlowData);
                    return to(ContinuationAfter);
                }
                t.consume(code);
                to(ContinuationClose)
            }
            ContinuationAfter => {
                t.exit(Kind::HtmlFlow);
                ok()
            }
        }
    }
}

/// Moves the indent before the HTML into it.
pub fn resolve_to_html_flow(mut events: Vec<Event>, t: &mut Tokenizer) -> Vec<Event> {
    let index = events
        .iter()
        .rposition(|event| event.enter && t.parser.kind(*event) == Kind::HtmlFlow);
    if let Some(index) = index
        && index > 1
        && t.parser.kind(events[index - 2]) == Kind::LinePrefix
    {
        let start = t.token(events[index - 2].token).start;
        t.token_mut(events[index].token).start = start;
        if let Some(data) = events.get(index + 1) {
            t.token_mut(data.token).start = start;
        }
        events.drain(index - 2..index);
    }
    events
}

pub struct HtmlBlankLineBefore;

#[derive(Clone, Copy)]
pub enum HtmlBlankLineState {
    Start,
    AfterEnding,
}

impl HtmlBlankLineBefore {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, HtmlBlankLineState::Start)
    }
}

impl Tokenize for HtmlBlankLineBefore {
    type State = HtmlBlankLineState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            HtmlBlankLineState::Start => {
                t.single(Kind::LineEnding, code);
                to(HtmlBlankLineState::AfterEnding)
            }
            HtmlBlankLineState::AfterEnding => attempt(Construct::BlankLine, Next::Ok, Next::Nok),
        }
    }
}

pub struct HtmlText {
    marker: Code,
    index: usize,
    return_state: HtmlTextState,
}

#[derive(Clone, Copy)]
pub enum HtmlTextState {
    Start,
    Open,
    DeclarationOpen,
    CommentOpenInside,
    Comment,
    CommentClose,
    CommentEnd,
    CdataOpenInside,
    Cdata,
    CdataClose,
    CdataEnd,
    Declaration,
    Instruction,
    InstructionClose,
    TagCloseStart,
    TagClose,
    TagCloseBetween,
    TagOpen,
    TagOpenBetween,
    TagOpenAttributeName,
    TagOpenAttributeNameAfter,
    TagOpenAttributeValueBefore,
    TagOpenAttributeValueQuoted,
    TagOpenAttributeValueUnquoted,
    TagOpenAttributeValueQuotedAfter,
    End,
    LineEndingBefore,
    LineEndingAfterPrefix,
}

impl HtmlText {
    pub fn start() -> Box<dyn Machine> {
        let construct = Self {
            marker: EOF,
            index: 0,
            return_state: HtmlTextState::End,
        };
        machine(construct, HtmlTextState::Start)
    }

    fn line_ending(&mut self, return_state: HtmlTextState) -> Step<HtmlTextState> {
        self.return_state = return_state;
        to(HtmlTextState::LineEndingBefore)
    }
}

fn consume_to(t: &mut Tokenizer, code: Code, state: HtmlTextState) -> Step<HtmlTextState> {
    t.consume(code);
    to(state)
}

impl Tokenize for HtmlText {
    type State = HtmlTextState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use HtmlTextState::*;
        match state {
            Start => {
                t.enter(Kind::HtmlText);
                t.enter(Kind::HtmlTextData);
                consume_to(t, code, Open)
            }
            Open => match code {
                33 => consume_to(t, code, DeclarationOpen),
                47 => consume_to(t, code, TagCloseStart),
                63 => consume_to(t, code, Instruction),
                _ if ascii_alpha(code) => consume_to(t, code, TagOpen),
                _ => nok(),
            },
            DeclarationOpen => match code {
                45 => consume_to(t, code, CommentOpenInside),
                91 => {
                    self.index = 0;
                    consume_to(t, code, CdataOpenInside)
                }
                _ if ascii_alpha(code) => consume_to(t, code, Declaration),
                _ => nok(),
            },
            CommentOpenInside => match code {
                45 => consume_to(t, code, CommentEnd),
                _ => nok(),
            },
            Comment => match code {
                EOF => nok(),
                45 => consume_to(t, code, CommentClose),
                _ if markdown_line_ending(code) => self.line_ending(Comment),
                _ => consume_to(t, code, Comment),
            },
            CommentClose => match code {
                45 => consume_to(t, code, CommentEnd),
                _ => to(Comment),
            },
            CommentEnd => match code {
                62 => to(End),
                45 => to(CommentClose),
                _ => to(Comment),
            },
            CdataOpenInside => {
                if CDATA.get(self.index).copied().map(Code::from) != Some(code) {
                    return nok();
                }
                self.index += 1;
                let next = if self.index == CDATA.len() {
                    Cdata
                } else {
                    CdataOpenInside
                };
                consume_to(t, code, next)
            }
            Cdata => match code {
                EOF => nok(),
                93 => consume_to(t, code, CdataClose),
                _ if markdown_line_ending(code) => self.line_ending(Cdata),
                _ => consume_to(t, code, Cdata),
            },
            CdataClose => match code {
                93 => consume_to(t, code, CdataEnd),
                _ => to(Cdata),
            },
            CdataEnd => match code {
                62 => to(End),
                93 => consume_to(t, code, CdataEnd),
                _ => to(Cdata),
            },
            Declaration => match code {
                EOF | 62 => to(End),
                _ if markdown_line_ending(code) => self.line_ending(Declaration),
                _ => consume_to(t, code, Declaration),
            },
            Instruction => match code {
                EOF => nok(),
                63 => consume_to(t, code, InstructionClose),
                _ if markdown_line_ending(code) => self.line_ending(Instruction),
                _ => consume_to(t, code, Instruction),
            },
            InstructionClose => to(if code == 62 { End } else { Instruction }),
            TagCloseStart => {
                if ascii_alpha(code) {
                    consume_to(t, code, TagClose)
                } else {
                    nok()
                }
            }
            TagClose => {
                if code == 45 || ascii_alphanumeric(code) {
                    consume_to(t, code, TagClose)
                } else {
                    to(TagCloseBetween)
                }
            }
            TagCloseBetween => {
                if markdown_line_ending(code) {
                    self.line_ending(TagCloseBetween)
                } else if markdown_space(code) {
                    consume_to(t, code, TagCloseBetween)
                } else {
                    to(End)
                }
            }
            TagOpen => {
                if code == 45 || ascii_alphanumeric(code) {
                    consume_to(t, code, TagOpen)
                } else if matches!(code, 47 | 62) || markdown_line_ending_or_space(code) {
                    to(TagOpenBetween)
                } else {
                    nok()
                }
            }
            TagOpenBetween => {
                if code == 47 {
                    consume_to(t, code, End)
                } else if matches!(code, 58 | 95) || ascii_alpha(code) {
                    consume_to(t, code, TagOpenAttributeName)
                } else if markdown_line_ending(code) {
                    self.line_ending(TagOpenBetween)
                } else if markdown_space(code) {
                    consume_to(t, code, TagOpenBetween)
                } else {
                    to(End)
                }
            }
            TagOpenAttributeName => {
                if matches!(code, 45 | 46 | 58 | 95) || ascii_alphanumeric(code) {
                    consume_to(t, code, TagOpenAttributeName)
                } else {
                    to(TagOpenAttributeNameAfter)
                }
            }
            TagOpenAttributeNameAfter => {
                if code == 61 {
                    consume_to(t, code, TagOpenAttributeValueBefore)
                } else if markdown_line_ending(code) {
                    self.line_ending(TagOpenAttributeNameAfter)
                } else if markdown_space(code) {
                    consume_to(t, code, TagOpenAttributeNameAfter)
                } else {
                    to(TagOpenBetween)
                }
            }
            TagOpenAttributeValueBefore => match code {
                EOF | 60 | 61 | 62 | 96 => nok(),
                34 | 39 => {
                    self.marker = code;
                    consume_to(t, code, TagOpenAttributeValueQuoted)
                }
                _ if markdown_line_ending(code) => self.line_ending(TagOpenAttributeValueBefore),
                _ if markdown_space(code) => consume_to(t, code, TagOpenAttributeValueBefore),
                _ => consume_to(t, code, TagOpenAttributeValueUnquoted),
            },
            TagOpenAttributeValueQuoted => {
                if code == self.marker {
                    consume_to(t, code, TagOpenAttributeValueQuotedAfter)
                } else if code == EOF {
                    nok()
                } else if markdown_line_ending(code) {
                    self.line_ending(TagOpenAttributeValueQuoted)
                } else {
                    consume_to(t, code, TagOpenAttributeValueQuoted)
                }
            }
            TagOpenAttributeValueUnquoted => match code {
                EOF | 34 | 39 | 60 | 61 | 96 => nok(),
                47 | 62 => to(TagOpenBetween),
                _ if markdown_line_ending_or_space(code) => to(TagOpenBetween),
                _ => consume_to(t, code, TagOpenAttributeValueUnquoted),
            },
            TagOpenAttributeValueQuotedAfter => {
                if matches!(code, 47 | 62) || markdown_line_ending_or_space(code) {
                    to(TagOpenBetween)
                } else {
                    nok()
                }
            }
            End => {
                if code == 62 {
                    t.consume(code);
                    t.exit(Kind::HtmlTextData);
                    t.exit(Kind::HtmlText);
                    ok()
                } else {
                    nok()
                }
            }
            LineEndingBefore => {
                t.exit(Kind::HtmlTextData);
                t.single(Kind::LineEnding, code);
                space(Kind::LinePrefix, Some(4), Next::To(LineEndingAfterPrefix))
            }
            LineEndingAfterPrefix => {
                t.enter(Kind::HtmlTextData);
                to(self.return_state)
            }
        }
    }
}
