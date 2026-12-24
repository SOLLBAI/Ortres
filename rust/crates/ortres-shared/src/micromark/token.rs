//! Tokens, events and points.
//!
//! Ported from micromark-util-types 2.0.2 (`index.d.ts`) and the names in
//! micromark-util-symbol 2.0.1 (`lib/types.js`).

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point {
    pub line: usize,
    /// Counts UTF-16 units; a tab is one column.
    pub column: usize,
    /// In UTF-16 units.
    pub offset: usize,
    /// Position in the tokenizer's ranges, `_index` in the JavaScript.
    pub chunk: usize,
    /// Position in the document's codes, `_bufferIndex` in the JavaScript.
    pub index: usize,
}

impl Point {
    /// Only valid inside one line without tabs.
    pub fn moved(self, by: usize) -> Self {
        Self {
            column: self.column + by,
            offset: self.offset + by,
            index: self.index + by,
            ..self
        }
    }

    pub fn moved_back(self, by: usize) -> Self {
        Self {
            column: self.column.saturating_sub(by),
            offset: self.offset.saturating_sub(by),
            index: self.index.saturating_sub(by),
            ..self
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenId(pub usize);

#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub enter: bool,
    pub token: TokenId,
    pub context: usize,
}

impl Event {
    pub fn pair(token: TokenId, context: usize) -> [Self; 2] {
        [Self::enter(token, context), Self::exit(token, context)]
    }

    pub fn enter(token: TokenId, context: usize) -> Self {
        Self {
            enter: true,
            token,
            context,
        }
    }

    pub fn exit(token: TokenId, context: usize) -> Self {
        Self {
            enter: false,
            token,
            context,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentType {
    Flow,
    Content,
    Text,
    String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    None,
    Left,
    Right,
    Center,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub kind: Kind,
    pub start: Point,
    pub end: Point,
    /// False while the token is open; `end` is not set in the JavaScript then.
    pub ended: bool,
    pub content_type: Option<ContentType>,
    pub next: Option<TokenId>,
    /// The flow tokenizer that already read this chunk, `_tokenizer` in the JavaScript.
    pub flow: Option<usize>,
    pub open: bool,
    pub close: bool,
    pub inactive: bool,
    pub balanced: bool,
    pub container: bool,
    pub text_trailing: bool,
    pub first_content_of_list_item: bool,
    pub autolink_walked_into: bool,
    pub spread: bool,
    pub align: Vec<Align>,
}

impl Token {
    pub fn new(kind: Kind, start: Point, end: Point) -> Self {
        Self {
            kind,
            start,
            end,
            ended: true,
            content_type: None,
            next: None,
            flow: None,
            open: false,
            close: false,
            inactive: false,
            balanced: false,
            container: false,
            text_trailing: false,
            first_content_of_list_item: false,
            autolink_walked_into: false,
            spread: false,
            align: Vec::new(),
        }
    }

    pub fn size(&self) -> usize {
        self.end.offset.saturating_sub(self.start.offset)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    AtxHeading,
    AtxHeadingSequence,
    AtxHeadingText,
    AttentionSequence,
    Autolink,
    AutolinkEmail,
    AutolinkMarker,
    AutolinkProtocol,
    BlockQuote,
    BlockQuoteMarker,
    BlockQuotePrefix,
    BlockQuotePrefixWhitespace,
    CharacterEscape,
    CharacterEscapeValue,
    CharacterReference,
    CharacterReferenceMarker,
    CharacterReferenceMarkerHexadecimal,
    CharacterReferenceMarkerNumeric,
    CharacterReferenceValue,
    ChunkContent,
    ChunkFlow,
    ChunkString,
    ChunkText,
    CodeFenced,
    CodeFencedFence,
    CodeFencedFenceInfo,
    CodeFencedFenceMeta,
    CodeFencedFenceSequence,
    CodeFlowValue,
    CodeIndented,
    CodeText,
    CodeTextData,
    CodeTextPadding,
    CodeTextSequence,
    Content,
    Data,
    Definition,
    DefinitionDestination,
    DefinitionDestinationLiteral,
    DefinitionDestinationLiteralMarker,
    DefinitionDestinationRaw,
    DefinitionDestinationString,
    DefinitionLabel,
    DefinitionLabelMarker,
    DefinitionLabelString,
    DefinitionMarker,
    DefinitionTitle,
    DefinitionTitleMarker,
    DefinitionTitleString,
    DirectiveLeaf,
    DirectiveLeafSequence,
    DirectiveText,
    DirectiveTextMarker,
    DirectiveName,
    DirectiveLabel,
    DirectiveLabelMarker,
    DirectiveLabelString,
    DirectiveAttributes,
    DirectiveAttributesMarker,
    DirectiveAttribute,
    DirectiveAttributeId,
    DirectiveAttributeIdMarker,
    DirectiveAttributeIdValue,
    DirectiveAttributeClass,
    DirectiveAttributeClassMarker,
    DirectiveAttributeClassValue,
    DirectiveAttributeName,
    DirectiveAttributeInitializerMarker,
    DirectiveAttributeValueLiteral,
    DirectiveAttributeValue,
    DirectiveAttributeValueMarker,
    DirectiveAttributeValueData,
    Emphasis,
    EmphasisSequence,
    EmphasisText,
    EscapeMarker,
    GfmFootnoteCall,
    GfmFootnoteCallLabelMarker,
    GfmFootnoteCallMarker,
    GfmFootnoteCallString,
    GfmFootnoteDefinition,
    GfmFootnoteDefinitionIndent,
    GfmFootnoteDefinitionLabel,
    GfmFootnoteDefinitionLabelMarker,
    GfmFootnoteDefinitionLabelString,
    GfmFootnoteDefinitionMarker,
    GfmFootnoteDefinitionWhitespace,
    HardBreakEscape,
    HardBreakTrailing,
    HtmlFlow,
    HtmlFlowData,
    HtmlText,
    HtmlTextData,
    Image,
    Label,
    LabelEnd,
    LabelImage,
    LabelImageMarker,
    LabelLink,
    LabelMarker,
    LabelText,
    LineEnding,
    LineEndingBlank,
    LinePrefix,
    LineSuffix,
    Link,
    ListItem,
    ListItemIndent,
    ListItemMarker,
    ListItemPrefix,
    ListItemPrefixWhitespace,
    ListItemValue,
    ListOrdered,
    ListUnordered,
    LiteralAutolink,
    LiteralAutolinkEmail,
    LiteralAutolinkHttp,
    LiteralAutolinkWww,
    Paragraph,
    Reference,
    ReferenceMarker,
    ReferenceString,
    Resource,
    ResourceDestination,
    ResourceDestinationLiteral,
    ResourceDestinationLiteralMarker,
    ResourceDestinationRaw,
    ResourceDestinationString,
    ResourceMarker,
    ResourceTitle,
    ResourceTitleMarker,
    ResourceTitleString,
    SetextHeading,
    SetextHeadingLine,
    SetextHeadingLineSequence,
    SetextHeadingText,
    Space,
    Strikethrough,
    StrikethroughSequence,
    StrikethroughSequenceTemporary,
    StrikethroughText,
    Strong,
    StrongSequence,
    StrongText,
    Table,
    TableBody,
    TableCellDivider,
    TableContent,
    TableData,
    TableDelimiter,
    TableDelimiterFiller,
    TableDelimiterMarker,
    TableDelimiterRow,
    TableHead,
    TableHeader,
    TableRow,
    TaskListCheck,
    TaskListCheckMarker,
    TaskListCheckValueChecked,
    TaskListCheckValueUnchecked,
    ThematicBreak,
    ThematicBreakSequence,
    Whitespace,
}
