//! Which constructs are tried at which code.
//!
//! Ported from micromark 4.0.2, `lib/constructs.js`, with the extensions merged in the
//! order micromark-util-combine-extensions 2.0.1 and micromark-extension-gfm 3.0.0 give:
//! an extension's constructs come before the existing ones, unless marked `add: 'after'`.

use super::character::{Code, TAB, VIRTUAL_SPACE, ascii_alphanumeric, markdown_line_ending};
use super::code::{
    CodeFenced, CodeFencedClose, CodeIndented, CodeIndentedFurther, NonLazyContinuation,
};
use super::container::{
    BlankLine, BlockQuote, BlockQuoteContinuation, Container, ListContinuation, ListIndent,
    ListItemPrefixWhitespace, ListStart,
};
use super::directive::{
    self, DirectiveAttributes, DirectiveGate, DirectiveLabel, DirectiveLeaf, DirectiveName,
    DirectiveText,
};
use super::flow::{
    ContentChunks, ContentContinuation, Definition, DefinitionTitleBefore, HeadingAtx,
    SetextUnderline, ThematicBreak, resolve_content, resolve_heading_atx,
    resolve_to_setext_underline,
};
use super::gfm_autolink_literal::{
    self, Domain, EmailAutolink, EmailDomainDotTrail, Path, ProtocolAutolink, Trail, WwwAutolink,
    WwwPrefix,
};
use super::gfm_footnote::{
    FootnoteCall, FootnoteContinuation, FootnoteDefinition, FootnoteIndent, PotentialFootnoteCall,
    resolve_to_potential_footnote_call,
};
use super::gfm_strikethrough::{Strikethrough, resolve_all_strikethrough};
use super::gfm_table::{Table, resolve_table};
use super::gfm_task_list_item::{SpaceThenNonSpace, TasklistCheck};
use super::html::{HtmlBlankLineBefore, HtmlFlow, HtmlText, resolve_to_html_flow};
use super::initialize::{resolve_all_text, resolve_all_text_with_suffixes};
use super::label::{
    LabelEnd, LabelStart, ReferenceCollapsed, ReferenceFull, Resource, resolve_all_label_end,
    resolve_to_label_end,
};
use super::text::{
    Attention, Autolink, CharacterEscape, CharacterReference, CodeText, HardBreakEscape,
    LineEnding, resolve_all_attention, resolve_code_text,
};
use super::token::{Event, Kind};
use super::tokenizer::{Machine, Tokenizer, machine};

pub type Resolver = fn(Vec<Event>, &mut Tokenizer) -> Vec<Event>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParseOptions {
    pub gfm: bool,
    /// Whether one tilde is enough for strikethrough (`singleTilde`).
    pub single_tilde: bool,
    /// The Codex directives of `codexMarkdownDirectives.ts`.
    pub codex_directives: bool,
    pub windows_paths: WindowsPaths,
}

/// Which backslashes in Windows paths stay as written (`markdownWindowsPaths.ts`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowsPaths {
    #[default]
    Decode,
    /// `remarkKeepWindowsPaths`: in text and in destinations.
    Keep,
    /// `remarkKeepWindowsProsePaths`: only in text outside labels and titles.
    KeepInProse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Construct {
    Container,
    BlockQuote,
    BlockQuoteContinuation,
    List,
    ListContinuation,
    ListIndent,
    ListItemPrefixWhitespace,
    FootnoteDefinition,
    FootnoteContinuation,
    FootnoteIndent,

    BlankLine,
    CodeIndented,
    CodeIndentedFurther,
    CodeFenced,
    CodeFencedClose { marker: Code, size: usize },
    NonLazyContinuation,
    Content,
    ContentContinuation,
    Definition,
    DefinitionTitleBefore,
    HeadingAtx,
    HtmlFlow,
    HtmlBlankLineBefore,
    SetextUnderline,
    Table,
    ThematicBreak,
    DirectiveLeaf,

    Attention,
    Autolink,
    CharacterEscape,
    CharacterReference,
    CodeText,
    HardBreakEscape,
    HtmlText,
    LabelEnd,
    LabelStartImage,
    LabelStartLink,
    LineEnding,
    ReferenceCollapsed,
    ReferenceFull,
    Resource,
    EmailAutolink,
    ProtocolAutolink,
    WwwAutolink,
    WwwPrefix,
    Domain,
    Path,
    Trail,
    EmailDomainDotTrail,
    FootnoteCall,
    PotentialFootnoteCall,
    Strikethrough,
    TasklistCheck,
    SpaceThenNonSpace,
    DirectiveText(DirectiveName),
    DirectiveGate(DirectiveName),
    DirectiveLabel { disallow_eol: bool },
    DirectiveAttributes { disallow_eol: bool },
}

impl Construct {
    /// Partial constructs do not become `currentConstruct`.
    pub fn partial(self) -> bool {
        matches!(
            self,
            Self::ListIndent
                | Self::ListItemPrefixWhitespace
                | Self::FootnoteIndent
                | Self::BlankLine
                | Self::CodeIndentedFurther
                | Self::CodeFencedClose { .. }
                | Self::NonLazyContinuation
                | Self::ContentContinuation
                | Self::DefinitionTitleBefore
                | Self::HtmlBlankLineBefore
                | Self::WwwPrefix
                | Self::Domain
                | Self::Path
                | Self::Trail
                | Self::EmailDomainDotTrail
                | Self::DirectiveGate(_)
                | Self::DirectiveLabel { .. }
                | Self::DirectiveAttributes { .. }
        )
    }

    /// Concrete constructs cannot be interrupted by a container.
    pub fn concrete(self) -> bool {
        matches!(self, Self::CodeFenced | Self::HtmlFlow)
    }

    pub fn tokenize(self, t: &mut Tokenizer) -> Box<dyn Machine> {
        match self {
            Self::Container => Container::start(),
            Self::BlockQuote => BlockQuote::start(),
            Self::BlockQuoteContinuation => BlockQuoteContinuation::start(),
            Self::List => ListStart::start(t),
            Self::ListContinuation => ListContinuation::start(t),
            Self::ListIndent => ListIndent::start(),
            Self::ListItemPrefixWhitespace => ListItemPrefixWhitespace::start(),
            Self::FootnoteDefinition => FootnoteDefinition::start(),
            Self::FootnoteContinuation => FootnoteContinuation::start(),
            Self::FootnoteIndent => FootnoteIndent::start(),
            Self::BlankLine => BlankLine::start(),
            Self::CodeIndented => CodeIndented::start(),
            Self::CodeIndentedFurther => CodeIndentedFurther::start(),
            Self::CodeFenced => CodeFenced::start(),
            Self::CodeFencedClose { marker, size } => CodeFencedClose::start(marker, size),
            Self::NonLazyContinuation => NonLazyContinuation::start(),
            Self::Content => ContentChunks::start(),
            Self::ContentContinuation => ContentContinuation::start(),
            Self::Definition => Definition::start(),
            Self::DefinitionTitleBefore => DefinitionTitleBefore::start(),
            Self::HeadingAtx => HeadingAtx::start(),
            Self::HtmlFlow => HtmlFlow::start(),
            Self::HtmlBlankLineBefore => HtmlBlankLineBefore::start(),
            Self::SetextUnderline => SetextUnderline::start(),
            Self::Table => Table::start(),
            Self::ThematicBreak => ThematicBreak::start(),
            Self::DirectiveLeaf => DirectiveLeaf::start(),
            Self::Attention => Attention::start(t),
            Self::Autolink => Autolink::start(),
            Self::CharacterEscape => CharacterEscape::start(),
            Self::CharacterReference => CharacterReference::start(),
            Self::CodeText => CodeText::start(),
            Self::HardBreakEscape => HardBreakEscape::start(),
            Self::HtmlText => HtmlText::start(),
            Self::LabelEnd => LabelEnd::start(t),
            Self::LabelStartImage => LabelStart::start_image(),
            Self::LabelStartLink => LabelStart::start_link(),
            Self::LineEnding => LineEnding::start(),
            Self::ReferenceCollapsed => ReferenceCollapsed::start(),
            Self::ReferenceFull => ReferenceFull::start(),
            Self::Resource => Resource::start(),
            Self::EmailAutolink => EmailAutolink::start(),
            Self::ProtocolAutolink => ProtocolAutolink::start(),
            Self::WwwAutolink => WwwAutolink::start(),
            Self::WwwPrefix => WwwPrefix::start(),
            Self::Domain => Domain::start(),
            Self::Path => Path::start(),
            Self::Trail => machine(Trail, gfm_autolink_literal::TrailState::Trail),
            Self::EmailDomainDotTrail => EmailDomainDotTrail::start(),
            Self::FootnoteCall => FootnoteCall::start(),
            Self::PotentialFootnoteCall => PotentialFootnoteCall::start(t),
            Self::Strikethrough => Strikethrough::start(t),
            Self::TasklistCheck => TasklistCheck::start(),
            Self::SpaceThenNonSpace => SpaceThenNonSpace::start(),
            Self::DirectiveText(name) => DirectiveText::start(name),
            Self::DirectiveGate(name) => DirectiveGate::start(name),
            Self::DirectiveLabel { disallow_eol } => DirectiveLabel::start(disallow_eol),
            Self::DirectiveAttributes { disallow_eol } => DirectiveAttributes::start(disallow_eol),
        }
    }

    /// Whether the construct can start after `t.previous`.
    pub fn allowed_after_previous(self, t: &Tokenizer) -> bool {
        match self {
            Self::CodeText => t.previous != 96 || t.tail_kind() == Some(Kind::CharacterEscape),
            Self::EmailAutolink => gfm_autolink_literal::previous_email(t.previous),
            Self::ProtocolAutolink => gfm_autolink_literal::previous_protocol(t.previous),
            Self::WwwAutolink => gfm_autolink_literal::previous_www(t.previous),
            Self::DirectiveText(_) => directive::previous(t),
            _ => true,
        }
    }

    pub fn resolve(self) -> Option<Resolver> {
        match self {
            Self::HeadingAtx => Some(resolve_heading_atx),
            Self::CodeText => Some(resolve_code_text),
            Self::Content => Some(resolve_content),
            _ => None,
        }
    }

    pub fn resolve_to(self) -> Option<Resolver> {
        match self {
            Self::SetextUnderline => Some(resolve_to_setext_underline),
            Self::HtmlFlow => Some(resolve_to_html_flow),
            Self::LabelEnd => Some(resolve_to_label_end),
            Self::PotentialFootnoteCall => Some(resolve_to_potential_footnote_call),
            _ => None,
        }
    }

    pub fn resolve_all(self) -> Option<ResolveAll> {
        match self {
            Self::Attention => Some(ResolveAll::Attention),
            Self::LabelEnd | Self::LabelStartImage | Self::LabelStartLink => {
                Some(ResolveAll::LabelEnd)
            }
            Self::Strikethrough => Some(ResolveAll::Strikethrough),
            Self::Table => Some(ResolveAll::Table),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolveAll {
    /// Joins data.
    Text,
    /// Joins data and finds spaces before line endings.
    TextWithSuffixes,
    Attention,
    LabelEnd,
    Strikethrough,
    Table,
}

impl ResolveAll {
    pub fn run(self, events: Vec<Event>, t: &mut Tokenizer) -> Vec<Event> {
        match self {
            Self::Text => resolve_all_text(events, t),
            Self::TextWithSuffixes => resolve_all_text_with_suffixes(events, t),
            Self::Attention => resolve_all_attention(events, t),
            Self::LabelEnd => resolve_all_label_end(events, t),
            Self::Strikethrough => resolve_all_strikethrough(events, t),
            Self::Table => resolve_table(events, t),
        }
    }
}

/// Constructs to try in order. No code has more than four.
#[derive(Clone, Copy, Debug, Default)]
pub struct List([Option<Construct>; 4]);

impl List {
    fn new(constructs: &[Construct]) -> Self {
        let mut list = Self::default();
        for (slot, construct) in list.0.iter_mut().zip(constructs) {
            *slot = Some(*construct);
        }
        list
    }

    pub fn get(&self, index: usize) -> Option<Construct> {
        self.0.get(index).copied().flatten()
    }

    pub fn iter(&self) -> impl Iterator<Item = Construct> + '_ {
        self.0.iter().map_while(|construct| *construct)
    }
}

impl From<Construct> for List {
    fn from(construct: Construct) -> Self {
        Self([Some(construct), None, None, None])
    }
}

impl ParseOptions {
    pub fn document(self, code: Code) -> List {
        match code {
            42 | 43 | 45 | 48..=57 => Construct::List.into(),
            62 => Construct::BlockQuote.into(),
            91 if self.gfm => Construct::FootnoteDefinition.into(),
            _ => List::default(),
        }
    }

    pub fn content_initial(self, code: Code) -> List {
        match code {
            91 => Construct::Definition.into(),
            _ => List::default(),
        }
    }

    pub fn flow_initial(self, code: Code) -> List {
        match code {
            TAB | VIRTUAL_SPACE | 32 => Construct::CodeIndented.into(),
            _ => List::default(),
        }
    }

    pub fn flow(self, code: Code) -> List {
        let (first, second) = match code {
            35 => (Some(Construct::HeadingAtx), None),
            42 | 95 => (Some(Construct::ThematicBreak), None),
            45 => (
                Some(Construct::SetextUnderline),
                Some(Construct::ThematicBreak),
            ),
            58 if self.codex_directives => (Some(Construct::DirectiveLeaf), None),
            60 => (Some(Construct::HtmlFlow), None),
            61 => (Some(Construct::SetextUnderline), None),
            96 | 126 => (Some(Construct::CodeFenced), None),
            _ => (None, None),
        };
        let table = self.gfm.then_some(Construct::Table);
        let mut list = List::default();
        for (slot, construct) in list
            .0
            .iter_mut()
            .zip([first, second, table].into_iter().flatten())
        {
            *slot = Some(construct);
        }
        list
    }

    pub fn string(self, code: Code) -> List {
        match code {
            38 => Construct::CharacterReference.into(),
            92 => Construct::CharacterEscape.into(),
            _ => List::default(),
        }
    }

    pub fn text(self, code: Code) -> List {
        match code {
            _ if markdown_line_ending(code) => Construct::LineEnding.into(),
            33 => Construct::LabelStartImage.into(),
            38 => Construct::CharacterReference.into(),
            42 => Construct::Attention.into(),
            43 | 45 | 46 if self.gfm => Construct::EmailAutolink.into(),
            58 if self.codex_directives => List::new(&[
                Construct::DirectiveText(DirectiveName::FileCitation),
                Construct::DirectiveText(DirectiveName::FollowUp),
            ]),
            60 => List::new(&[Construct::Autolink, Construct::HtmlText]),
            72 | 104 if self.gfm => {
                List::new(&[Construct::EmailAutolink, Construct::ProtocolAutolink])
            }
            87 | 119 if self.gfm => List::new(&[Construct::EmailAutolink, Construct::WwwAutolink]),
            91 if self.gfm => List::new(&[
                Construct::TasklistCheck,
                Construct::FootnoteCall,
                Construct::LabelStartLink,
            ]),
            91 => Construct::LabelStartLink.into(),
            92 => List::new(&[Construct::HardBreakEscape, Construct::CharacterEscape]),
            93 if self.gfm => List::new(&[Construct::LabelEnd, Construct::PotentialFootnoteCall]),
            93 => Construct::LabelEnd.into(),
            95 if self.gfm => List::new(&[Construct::EmailAutolink, Construct::Attention]),
            95 => Construct::Attention.into(),
            96 => Construct::CodeText.into(),
            126 if self.gfm => Construct::Strikethrough.into(),
            _ if self.gfm && ascii_alphanumeric(code) => Construct::EmailAutolink.into(),
            _ => List::default(),
        }
    }

    pub fn inside_span(self) -> impl Iterator<Item = ResolveAll> {
        self.gfm
            .then_some(ResolveAll::Strikethrough)
            .into_iter()
            .chain([ResolveAll::Attention, ResolveAll::Text])
    }

    pub fn is_attention_marker(self, code: Code) -> bool {
        code == 42 || code == 95 || (self.gfm && code == 126)
    }
}
