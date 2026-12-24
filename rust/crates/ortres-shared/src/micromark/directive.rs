//! The Codex directives: `:codex-file-citation`, `:codex-followup` and `::artifact-template`.
//!
//! Ported from micromark-extension-directive 4.0.0,
//! `lib/{directive-text,directive-leaf,factory-attributes,factory-label,factory-name}.js`, and
//! `directiveNameGate` and `restrictedDirective` of
//! `packages/shared/src/codexMarkdownDirectives.ts`. Text and leaf directives share their
//! token kinds, because nothing treats them differently.

use super::character::{
    Code, EOF, markdown_line_ending, markdown_line_ending_or_space, markdown_space,
    unicode_punctuation, unicode_whitespace,
};
use super::constructs::Construct;
use super::factories::{space, whitespace};
use super::token::{ContentType, Kind, TokenId};
use super::tokenizer::{
    Machine, Next, Step, Tokenize, Tokenizer, attempt, check, machine, nok, ok, ok_if, to,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectiveName {
    FileCitation,
    FollowUp,
    ArtifactTemplate,
}

impl DirectiveName {
    fn marker_and_name(self) -> &'static [u8] {
        match self {
            Self::FileCitation => b":codex-file-citation",
            Self::FollowUp => b":codex-followup",
            Self::ArtifactTemplate => b"::artifact-template",
        }
    }
}

pub fn previous(t: &Tokenizer) -> bool {
    t.previous != 58 || t.tail_kind() == Some(Kind::CharacterEscape)
}

/// Punctuation other than `-` and `_` ends a name.
fn ends_name(code: Code) -> bool {
    code == EOF
        || markdown_line_ending(code)
        || unicode_whitespace(code)
        || (unicode_punctuation(code) && !matches!(code, 45 | 95))
}

/// Looks ahead for one exact directive name.
pub struct DirectiveGate {
    expected: &'static [u8],
    index: usize,
}

#[derive(Clone, Copy)]
pub enum DirectiveGateState {
    Start,
    Inside,
}

impl DirectiveGate {
    pub fn start(name: DirectiveName) -> Box<dyn Machine> {
        let construct = Self {
            expected: name.marker_and_name(),
            index: 0,
        };
        machine(construct, DirectiveGateState::Start)
    }
}

impl Tokenize for DirectiveGate {
    type State = DirectiveGateState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        if let DirectiveGateState::Start = state {
            t.enter(Kind::Data);
            return to(DirectiveGateState::Inside);
        }
        let Some(expected) = self.expected.get(self.index) else {
            t.exit(Kind::Data);
            return ok_if(ends_name(code));
        };
        if code != Code::from(*expected) {
            return nok();
        }
        t.consume(code);
        self.index += 1;
        to(DirectiveGateState::Inside)
    }
}

fn name<S>(next: Next<S>) -> Step<S> {
    Step::Call(machine(FactoryName, NameState::Start), next, Next::Nok)
}

struct FactoryName;

#[derive(Clone, Copy)]
enum NameState {
    Start,
    Inside,
}

impl Tokenize for FactoryName {
    type State = NameState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        match state {
            NameState::Start => {
                if ends_name(code) || matches!(code, 45 | 95) {
                    return nok();
                }
                t.enter(Kind::DirectiveName);
                t.consume(code);
                to(NameState::Inside)
            }
            NameState::Inside => {
                if ends_name(code) {
                    t.exit(Kind::DirectiveName);
                    return ok_if(!matches!(t.previous, 45 | 95));
                }
                t.consume(code);
                to(NameState::Inside)
            }
        }
    }
}

pub struct DirectiveText {
    name: DirectiveName,
}

#[derive(Clone, Copy)]
pub enum DirectiveState {
    Gate,
    Start,
    InStart,
    AfterName,
    AfterLabel,
    AfterAttributes,
    End,
}

impl DirectiveText {
    pub fn start(name: DirectiveName) -> Box<dyn Machine> {
        machine(Self { name }, DirectiveState::Gate)
    }
}

fn label_or(code: Code, disallow_eol: bool) -> Step<DirectiveState> {
    let after = DirectiveState::AfterLabel;
    if code == 91 {
        attempt(
            Construct::DirectiveLabel { disallow_eol },
            Next::To(after),
            Next::To(after),
        )
    } else {
        to(after)
    }
}

fn attributes_or(code: Code, disallow_eol: bool) -> Step<DirectiveState> {
    let after = DirectiveState::AfterAttributes;
    if code == 123 {
        attempt(
            Construct::DirectiveAttributes { disallow_eol },
            Next::To(after),
            Next::To(after),
        )
    } else {
        to(after)
    }
}

impl Tokenize for DirectiveText {
    type State = DirectiveState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use DirectiveState::*;
        match state {
            Gate => check(
                Construct::DirectiveGate(self.name),
                Next::To(Start),
                Next::Nok,
            ),
            Start | InStart => {
                t.enter(Kind::DirectiveText);
                t.single(Kind::DirectiveTextMarker, code);
                name(Next::To(AfterName))
            }
            AfterName => {
                if code == 58 {
                    return nok();
                }
                label_or(code, false)
            }
            AfterLabel => attributes_or(code, false),
            AfterAttributes | End => {
                t.exit(Kind::DirectiveText);
                ok()
            }
        }
    }
}

pub struct DirectiveLeaf;

impl DirectiveLeaf {
    pub fn start() -> Box<dyn Machine> {
        machine(Self, DirectiveState::Gate)
    }
}

impl Tokenize for DirectiveLeaf {
    type State = DirectiveState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use DirectiveState::*;
        match state {
            Gate => check(
                Construct::DirectiveGate(DirectiveName::ArtifactTemplate),
                Next::To(Start),
                Next::Nok,
            ),
            Start => {
                t.enter(Kind::DirectiveLeaf);
                t.enter(Kind::DirectiveLeafSequence);
                t.consume(code);
                to(InStart)
            }
            InStart => {
                if code != 58 {
                    return nok();
                }
                t.consume(code);
                t.exit(Kind::DirectiveLeafSequence);
                name(Next::To(AfterName))
            }
            AfterName => label_or(code, true),
            AfterLabel => attributes_or(code, true),
            AfterAttributes => space(Kind::Whitespace, None, Next::To(End)),
            End => {
                if code == EOF || markdown_line_ending(code) {
                    t.exit(Kind::DirectiveLeaf);
                    return ok();
                }
                nok()
            }
        }
    }
}

pub struct DirectiveLabel {
    disallow_eol: bool,
    size: usize,
    balance: usize,
    previous: Option<TokenId>,
}

#[derive(Clone, Copy)]
pub enum DirectiveLabelState {
    Start,
    AfterStart,
    LineStart,
    Data,
    DataEscape,
    AtClosingBrace,
}

impl DirectiveLabel {
    pub fn start(disallow_eol: bool) -> Box<dyn Machine> {
        let construct = Self {
            disallow_eol,
            size: 0,
            balance: 0,
            previous: None,
        };
        machine(construct, DirectiveLabelState::Start)
    }
}

impl Tokenize for DirectiveLabel {
    type State = DirectiveLabelState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use DirectiveLabelState::*;
        match state {
            Start => {
                t.enter(Kind::DirectiveLabel);
                t.single(Kind::DirectiveLabelMarker, code);
                to(AfterStart)
            }
            AfterStart => {
                if code == 93 {
                    t.single(Kind::DirectiveLabelMarker, code);
                    t.exit(Kind::DirectiveLabel);
                    return ok();
                }
                t.enter(Kind::DirectiveLabelString);
                to(LineStart)
            }
            LineStart => {
                if code == 93 && self.balance == 0 {
                    return to(AtClosingBrace);
                }
                let id = t.enter(Kind::ChunkText);
                let token = t.token_mut(id);
                token.text_trailing = true;
                token.content_type = Some(ContentType::Text);
                if let Some(previous) = self.previous.replace(id) {
                    t.token_mut(previous).next = Some(id);
                }
                to(Data)
            }
            Data => {
                if code == EOF || self.size > 999 {
                    return nok();
                }
                if code == 91 {
                    self.balance += 1;
                    if self.balance > 32 {
                        return nok();
                    }
                }
                if code == 93 {
                    if self.balance == 0 {
                        t.exit(Kind::ChunkText);
                        return to(AtClosingBrace);
                    }
                    self.balance -= 1;
                }
                if markdown_line_ending(code) {
                    if self.disallow_eol {
                        return nok();
                    }
                    t.consume(code);
                    t.exit(Kind::ChunkText);
                    return to(LineStart);
                }
                t.consume(code);
                to(if code == 92 { DataEscape } else { Data })
            }
            DataEscape => {
                if matches!(code, 91..=93) {
                    t.consume(code);
                    self.size += 1;
                }
                to(Data)
            }
            AtClosingBrace => {
                t.exit(Kind::DirectiveLabelString);
                t.single(Kind::DirectiveLabelMarker, code);
                t.exit(Kind::DirectiveLabel);
                ok()
            }
        }
    }
}

pub struct DirectiveAttributes {
    disallow_eol: bool,
    is_id: bool,
    marker: Code,
}

#[derive(Clone, Copy)]
pub enum DirectiveAttributesState {
    Start,
    Between,
    ShortcutStart,
    ShortcutStartAfter,
    Shortcut,
    Name,
    NameAfter,
    ValueBefore,
    ValueUnquoted,
    ValueQuotedStart,
    ValueQuotedBetween,
    ValueQuoted,
    ValueQuotedAfter,
    End,
}

impl DirectiveAttributes {
    pub fn start(disallow_eol: bool) -> Box<dyn Machine> {
        let construct = Self {
            disallow_eol,
            is_id: false,
            marker: EOF,
        };
        machine(construct, DirectiveAttributesState::Start)
    }

    /// Skips spaces, and line endings where they are allowed.
    fn skip(
        &self,
        code: Code,
        next: DirectiveAttributesState,
    ) -> Option<Step<DirectiveAttributesState>> {
        if self.disallow_eol && markdown_space(code) {
            Some(space(Kind::Whitespace, None, Next::To(next)))
        } else if !self.disallow_eol && markdown_line_ending_or_space(code) {
            Some(whitespace(Next::To(next)))
        } else {
            None
        }
    }

    fn shortcut_kinds(&self) -> [Kind; 3] {
        if self.is_id {
            [
                Kind::DirectiveAttributeId,
                Kind::DirectiveAttributeIdMarker,
                Kind::DirectiveAttributeIdValue,
            ]
        } else {
            [
                Kind::DirectiveAttributeClass,
                Kind::DirectiveAttributeClassMarker,
                Kind::DirectiveAttributeClassValue,
            ]
        }
    }
}

impl Tokenize for DirectiveAttributes {
    type State = DirectiveAttributesState;

    fn step(&mut self, state: Self::State, t: &mut Tokenizer, code: Code) -> Step<Self::State> {
        use DirectiveAttributesState::*;
        match state {
            Start => {
                t.enter(Kind::DirectiveAttributes);
                t.single(Kind::DirectiveAttributesMarker, code);
                to(Between)
            }
            Between => {
                if matches!(code, 35 | 46) {
                    self.is_id = code == 35;
                    return to(ShortcutStart);
                }
                if let Some(skip) = self.skip(code, Between) {
                    return skip;
                }
                if ends_name(code) {
                    return to(End);
                }
                t.enter(Kind::DirectiveAttribute);
                t.enter(Kind::DirectiveAttributeName);
                t.consume(code);
                to(Name)
            }
            ShortcutStart => {
                let [kind, marker, _] = self.shortcut_kinds();
                t.enter(Kind::DirectiveAttribute);
                t.enter(kind);
                t.single(marker, code);
                to(ShortcutStartAfter)
            }
            ShortcutStartAfter => {
                if matches!(code, EOF | 34 | 35 | 39 | 46 | 60 | 61 | 62 | 96 | 125)
                    || markdown_line_ending_or_space(code)
                {
                    return nok();
                }
                t.enter(self.shortcut_kinds()[2]);
                t.consume(code);
                to(Shortcut)
            }
            Shortcut => {
                if matches!(code, EOF | 34 | 39 | 60 | 61 | 62 | 96) {
                    return nok();
                }
                if matches!(code, 35 | 46 | 125) || markdown_line_ending_or_space(code) {
                    let [kind, _, value] = self.shortcut_kinds();
                    t.exit(value);
                    t.exit(kind);
                    t.exit(Kind::DirectiveAttribute);
                    return to(Between);
                }
                t.consume(code);
                to(Shortcut)
            }
            Name => {
                if ends_name(code) && !matches!(code, 46 | 58) {
                    t.exit(Kind::DirectiveAttributeName);
                    return self.skip(code, NameAfter).unwrap_or_else(|| to(NameAfter));
                }
                t.consume(code);
                to(Name)
            }
            NameAfter => {
                if code == 61 {
                    t.single(Kind::DirectiveAttributeInitializerMarker, code);
                    return to(ValueBefore);
                }
                t.exit(Kind::DirectiveAttribute);
                to(Between)
            }
            ValueBefore => {
                if matches!(code, EOF | 60 | 61 | 62 | 96 | 125)
                    || (self.disallow_eol && markdown_line_ending(code))
                {
                    return nok();
                }
                if matches!(code, 34 | 39) {
                    t.enter(Kind::DirectiveAttributeValueLiteral);
                    t.single(Kind::DirectiveAttributeValueMarker, code);
                    self.marker = code;
                    return to(ValueQuotedStart);
                }
                if let Some(skip) = self.skip(code, ValueBefore) {
                    return skip;
                }
                t.enter(Kind::DirectiveAttributeValue);
                t.enter(Kind::DirectiveAttributeValueData);
                t.consume(code);
                to(ValueUnquoted)
            }
            ValueUnquoted => {
                if matches!(code, EOF | 34 | 39 | 60 | 61 | 62 | 96) {
                    return nok();
                }
                if code == 125 || markdown_line_ending_or_space(code) {
                    t.exit(Kind::DirectiveAttributeValueData);
                    t.exit(Kind::DirectiveAttributeValue);
                    t.exit(Kind::DirectiveAttribute);
                    return to(Between);
                }
                t.consume(code);
                to(ValueUnquoted)
            }
            ValueQuotedStart => {
                if code == self.marker {
                    t.single(Kind::DirectiveAttributeValueMarker, code);
                    t.exit(Kind::DirectiveAttributeValueLiteral);
                    t.exit(Kind::DirectiveAttribute);
                    return to(ValueQuotedAfter);
                }
                t.enter(Kind::DirectiveAttributeValue);
                to(ValueQuotedBetween)
            }
            ValueQuotedBetween => {
                if code == self.marker {
                    t.exit(Kind::DirectiveAttributeValue);
                    return to(ValueQuotedStart);
                }
                if code == EOF {
                    return nok();
                }
                if markdown_line_ending(code) {
                    return if self.disallow_eol {
                        nok()
                    } else {
                        whitespace(Next::To(ValueQuotedBetween))
                    };
                }
                t.enter(Kind::DirectiveAttributeValueData);
                t.consume(code);
                to(ValueQuoted)
            }
            ValueQuoted => {
                if code == self.marker || code == EOF || markdown_line_ending(code) {
                    t.exit(Kind::DirectiveAttributeValueData);
                    return to(ValueQuotedBetween);
                }
                t.consume(code);
                to(ValueQuoted)
            }
            ValueQuotedAfter => {
                if code == 125 || markdown_line_ending_or_space(code) {
                    to(Between)
                } else {
                    to(End)
                }
            }
            End => {
                if code == 125 {
                    t.single(Kind::DirectiveAttributesMarker, code);
                    t.exit(Kind::DirectiveAttributes);
                    return ok();
                }
                nok()
            }
        }
    }
}
