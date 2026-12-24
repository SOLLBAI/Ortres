//! Builds the syntax tree from events.
//!
//! Ported from mdast-util-from-markdown 2.0.3, `lib/index.js`, mdast-util-to-string 4.0.0,
//! `lib/index.js`, the `…FromMarkdown` halves of mdast-util-gfm-autolink-literal 2.0.1,
//! mdast-util-gfm-footnote 2.1.0, mdast-util-gfm-strikethrough 2.0.0, mdast-util-gfm-table 2.0.0,
//! mdast-util-gfm-task-list-item 2.0.0 and mdast-util-directive 3.1.0 (`lib/index.js` of each),
//! and the compile hooks of `packages/shared/src/markdownWindowsPaths.ts`.

use ortres_paths::is_windows_absolute_path;
use serde_json::{Map, Value};

use super::character::normalize_identifier;
use super::constructs::{ParseOptions, WindowsPaths};
use super::decode::{
    decode_named_character_reference, decode_numeric_character_reference, decode_string,
    parse_entities_in_attribute,
};
use super::subtokenize::SpliceBuffer;
use super::token::{Align, Event, Kind, Point, Token, TokenId};
use super::tokenizer::Parser;
use crate::js_text::is_js_space;
use crate::markdown_pipeline::{MarkdownAstNode, MarkdownPoint, MarkdownPosition};

/// The passes over the tree recurse. The JavaScript throws when nesting fills its stack, after
/// some 2000 levels; here that would end the process, so what is deeper stays source text.
const MAX_DEPTH: usize = 256;

struct Node {
    /// Holds the type and every field except children and position.
    fields: MarkdownAstNode,
    children: Option<Vec<usize>>,
    start: Option<Point>,
    end: Option<Point>,
    /// Bytes of a text already searched for whitespace, and where its last word starts.
    word_scan: (usize, usize),
}

impl Node {
    fn new(node_type: &str) -> Self {
        Self {
            fields: MarkdownAstNode {
                node_type: node_type.to_owned(),
                ..MarkdownAstNode::default()
            },
            children: None,
            start: None,
            end: None,
            word_scan: (0, 0),
        }
    }

    fn parent(node_type: &str) -> Self {
        Self {
            children: Some(Vec::new()),
            ..Self::new(node_type)
        }
    }

    fn literal(node_type: &str) -> Self {
        let mut node = Self::new(node_type);
        node.fields.value = Some(String::new());
        node
    }

    fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.set(key, value);
        self
    }

    fn with_url(mut self) -> Self {
        self.fields.url = Some(String::new());
        self
    }

    fn set(&mut self, key: &str, value: impl Into<Value>) {
        self.fields.rest.insert(key.to_owned(), value.into());
    }

    fn is(&self, node_type: &str) -> bool {
        self.fields.node_type == node_type
    }

    fn push_value(&mut self, value: &str) {
        self.fields
            .value
            .get_or_insert_with(String::new)
            .push_str(value);
    }

    /// `config.canContainEols`.
    fn can_contain_eols(&self) -> bool {
        matches!(
            self.fields.node_type.as_str(),
            "emphasis"
                | "fragment"
                | "heading"
                | "paragraph"
                | "strong"
                | "delete"
                | "textDirective"
        )
    }
}

#[derive(Clone, Copy)]
enum ReferenceType {
    Collapsed,
    Full,
}

struct Compiler<'a> {
    parser: &'a Parser,
    options: ParseOptions,
    /// The root first; a node always comes after its parent.
    nodes: Vec<Node>,
    stack: Vec<usize>,
    expecting_first_list_item_value: bool,
    flow_code_inside: bool,
    setext_heading_slurp_line_ending: bool,
    at_hard_break: bool,
    in_reference: bool,
    in_table: bool,
    reference_type: Option<ReferenceType>,
    character_reference_base: Option<u32>,
    directive_attributes: Vec<(String, String)>,
}

pub fn compile(events: Vec<Event>, parser: &mut Parser) -> MarkdownAstNode {
    let events = prepare_lists(events, parser);
    let mut compiler = Compiler {
        parser,
        options: parser.options,
        nodes: vec![Node::parent("root")],
        stack: vec![0],
        expecting_first_list_item_value: false,
        flow_code_inside: false,
        setext_heading_slurp_line_ending: false,
        at_hard_break: false,
        in_reference: false,
        in_table: false,
        reference_type: None,
        character_reference_base: None,
        directive_attributes: Vec::new(),
    };
    for event in &events {
        let token = compiler.parser.token(event.token);
        if event.enter {
            compiler.enter_token(token);
        } else {
            compiler.exit_token(token, *event);
        }
    }
    let start_of_document = Point {
        line: 1,
        column: 1,
        ..Point::default()
    };
    let start = events
        .first()
        .map(|event| compiler.parser.token(event.token).start);
    let end = events
        .len()
        .checked_sub(2)
        .and_then(|index| events.get(index))
        .map(|event| compiler.parser.token(event.token).end);
    compiler.nodes[0].start = Some(start.unwrap_or(start_of_document));
    compiler.nodes[0].end = Some(end.unwrap_or(start_of_document));
    let mut nodes = compiler.nodes;
    limit_depth(&mut nodes, parser);
    build(nodes)
}

fn limit_depth(nodes: &mut Vec<Node>, parser: &Parser) {
    // Buffers and what was cut off are not in the tree, and keep the deepest value.
    let mut depths = vec![usize::MAX; nodes.len()];
    if let Some(root) = depths.first_mut() {
        *root = 0;
    }
    for index in 0..depths.len() {
        let depth = depths[index];
        let Some(children) = &mut nodes[index].children else {
            continue;
        };
        if depth < MAX_DEPTH {
            for child in children {
                depths[*child] = depth + 1;
            }
        } else if !std::mem::take(children).is_empty() && depth == MAX_DEPTH {
            let mut text = Node::literal("text");
            (text.start, text.end) = (nodes[index].start, nodes[index].end);
            if let (Some(start), Some(end)) = (text.start, text.end) {
                text.push_value(&parser.serialize_codes(start.index, end.index));
            }
            nodes.push(text);
            let text = nodes.len() - 1;
            if let Some(children) = &mut nodes[index].children {
                children.push(text);
            }
        }
    }
}

fn markdown_point(point: Point) -> MarkdownPoint {
    MarkdownPoint {
        line: point.line,
        column: point.column,
        offset: Some(point.offset),
    }
}

/// Without recursion, because nesting is as deep as the text wants.
fn build(nodes: Vec<Node>) -> MarkdownAstNode {
    let mut built: Vec<Option<MarkdownAstNode>> = Vec::with_capacity(nodes.len());
    built.resize_with(nodes.len(), || None);
    for (index, node) in nodes.into_iter().enumerate().rev() {
        let mut result = node.fields;
        result.children = node.children.map(|children| {
            children
                .into_iter()
                .filter_map(|child| built.get_mut(child).and_then(Option::take))
                .collect()
        });
        result.position = node.start.map(|start| MarkdownPosition {
            start: markdown_point(start),
            end: markdown_point(node.end.unwrap_or(start)),
        });
        built[index] = Some(result);
    }
    built.into_iter().next().flatten().unwrap_or_default()
}

/// Adds list items, and finds out which lists and items are spread.
fn prepare_lists(events: Vec<Event>, parser: &mut Parser) -> Vec<Event> {
    let mut events = SpliceBuffer::new(events);
    let mut list_stack = Vec::new();
    let mut index = 0;
    while let Some(event) = events.get(index) {
        if matches!(parser.kind(event), Kind::ListOrdered | Kind::ListUnordered) {
            if event.enter {
                list_stack.push(index);
            } else if let Some(start) = list_stack.pop() {
                index = prepare_list(&mut events, start, index, parser);
            }
        }
        index += 1;
    }
    events.into_events()
}

fn prepare_list(
    events: &mut SpliceBuffer,
    start: usize,
    mut length: usize,
    parser: &mut Parser,
) -> usize {
    let mut index = start;
    let mut container_balance = -1;
    let mut list_spread = false;
    let mut list_item: Option<TokenId> = None;
    let mut first_blank_line_index: Option<usize> = None;
    let mut at_marker = false;
    while index <= length {
        let Some(event) = events.get(index) else {
            break;
        };
        let kind = parser.kind(event);
        match kind {
            Kind::ListUnordered | Kind::ListOrdered | Kind::BlockQuote => {
                container_balance += if event.enter { 1 } else { -1 };
                at_marker = false;
            }
            Kind::LineEndingBlank => {
                if event.enter {
                    if list_item.is_some() && !at_marker && container_balance == 0 {
                        first_blank_line_index.get_or_insert(index);
                    }
                    at_marker = false;
                }
            }
            Kind::LinePrefix
            | Kind::ListItemValue
            | Kind::ListItemMarker
            | Kind::ListItemPrefix
            | Kind::ListItemPrefixWhitespace => {}
            _ => at_marker = false,
        }
        let is_item_start = container_balance == 0 && event.enter && kind == Kind::ListItemPrefix;
        let is_list_end = container_balance == -1
            && !event.enter
            && matches!(kind, Kind::ListUnordered | Kind::ListOrdered);
        if !is_item_start && !is_list_end {
            index += 1;
            continue;
        }
        if let Some(item) = list_item.take() {
            let (line_index, spread) = line_before_item(events, index, parser);
            list_spread |= spread;
            let end = line_index.and_then(|line| events.get(line)).map_or_else(
                || parser.token(event.token).end,
                |line| parser.token(line.token).start,
            );
            let token = parser.token_mut(item);
            token.end = end;
            token.spread = first_blank_line_index
                .is_some_and(|blank| line_index.is_none_or(|line| blank < line));
            let exit = Event::exit(item, event.context);
            events.splice(line_index.unwrap_or(index), 0, &[exit]);
            index += 1;
            length += 1;
        }
        if is_item_start {
            let start = parser.token(event.token).start;
            let item = parser.add_token(Kind::ListItem, start, start);
            events.splice(index, 0, &[Event::enter(item, event.context)]);
            list_item = Some(item);
            index += 1;
            length += 1;
            first_blank_line_index = None;
            at_marker = true;
        }
        index += 1;
    }
    if let Some(list) = events.get(start) {
        parser.token_mut(list.token).spread = list_spread;
    }
    length
}

/// The first of the line endings right before `index`, and whether there are several.
fn line_before_item(
    events: &SpliceBuffer,
    index: usize,
    parser: &mut Parser,
) -> (Option<usize>, bool) {
    let mut line: Option<(usize, TokenId)> = None;
    let mut spread = false;
    let mut tail_index = index;
    while tail_index > 0 {
        tail_index -= 1;
        let Some(tail) = events.get(tail_index) else {
            break;
        };
        match parser.kind(tail) {
            Kind::LineEnding | Kind::LineEndingBlank => {
                if !tail.enter {
                    continue;
                }
                if let Some((_, later)) = line {
                    parser.token_mut(later).kind = Kind::LineEndingBlank;
                    spread = true;
                }
                parser.token_mut(tail.token).kind = Kind::LineEnding;
                line = Some((tail_index, tail.token));
            }
            Kind::LinePrefix
            | Kind::BlockQuotePrefix
            | Kind::BlockQuotePrefixWhitespace
            | Kind::BlockQuoteMarker
            | Kind::ListItemIndent => {}
            _ => break,
        }
    }
    (line.map(|(index, _)| index), spread)
}

impl Compiler<'_> {
    fn top(&mut self) -> &mut Node {
        let index = self.stack.last().copied().unwrap_or(0);
        &mut self.nodes[index]
    }

    /// The node `depth` below the top of the stack.
    fn ancestor(&mut self, depth: usize) -> &mut Node {
        let index = self
            .stack
            .iter()
            .rev()
            .nth(depth)
            .copied()
            .unwrap_or_default();
        &mut self.nodes[index]
    }

    fn append(&mut self, node: Node) -> usize {
        self.nodes.push(node);
        let index = self.nodes.len() - 1;
        if let Some(children) = &mut self.top().children {
            children.push(index);
        }
        index
    }

    fn enter(&mut self, mut node: Node, token: &Token) {
        node.start = Some(token.start);
        let index = self.append(node);
        self.stack.push(index);
    }

    fn exit(&mut self, token: &Token) {
        self.top().end = Some(token.end);
        self.pop();
    }

    /// Keeps the root.
    fn pop(&mut self) -> usize {
        if self.stack.len() > 1 {
            self.stack.pop().unwrap_or_default()
        } else {
            0
        }
    }

    fn buffer(&mut self) {
        self.nodes.push(Node::parent("fragment"));
        self.stack.push(self.nodes.len() - 1);
    }

    /// Ends a buffer and returns its text.
    fn resume(&mut self) -> String {
        let fragment = self.pop();
        let mut result = String::new();
        let mut pending = vec![fragment];
        while let Some(index) = pending.pop() {
            let node = &self.nodes[index];
            if let Some(value) = &node.fields.value {
                result.push_str(value);
            } else if let Some(alt) = node.fields.rest.get("alt").and_then(Value::as_str)
                && !alt.is_empty()
            {
                result.push_str(alt);
            } else if let Some(children) = &node.children {
                pending.extend(children.iter().rev());
            }
        }
        result
    }

    fn enter_data(&mut self, token: &Token) {
        let last = self
            .top()
            .children
            .as_ref()
            .and_then(|children| children.last().copied());
        let text = match last.filter(|index| self.nodes[*index].is("text")) {
            Some(text) => text,
            None => {
                let mut text = Node::literal("text");
                text.start = Some(token.start);
                self.append(text)
            }
        };
        self.stack.push(text);
    }

    fn exit_data(&mut self, token: &Token, event: Event) {
        let value = self.parser.serialize(event);
        let text = self.pop();
        let text = &mut self.nodes[text];
        text.push_value(&value);
        text.end = Some(token.end);
    }

    fn enter_token(&mut self, token: &Token) {
        match token.kind {
            Kind::Autolink | Kind::Link | Kind::LiteralAutolink => {
                let link = Node::parent("link").with("title", Value::Null).with_url();
                self.enter(link, token);
            }
            Kind::AutolinkProtocol
            | Kind::AutolinkEmail
            | Kind::LiteralAutolinkEmail
            | Kind::LiteralAutolinkHttp
            | Kind::LiteralAutolinkWww
            | Kind::CharacterEscape
            | Kind::CharacterReference
            | Kind::CodeTextData
            | Kind::Data
            | Kind::CodeFlowValue
            | Kind::HtmlFlowData
            | Kind::HtmlTextData => self.enter_data(token),
            Kind::AtxHeading | Kind::SetextHeading => {
                self.enter(Node::parent("heading").with("depth", 0), token);
            }
            Kind::BlockQuote => self.enter(Node::parent("blockquote"), token),
            Kind::CodeFenced | Kind::CodeIndented => {
                let code = Node::literal("code")
                    .with("lang", Value::Null)
                    .with("meta", Value::Null);
                self.enter(code, token);
                if token.kind == Kind::CodeIndented {
                    self.buffer();
                }
            }
            Kind::CodeText => {
                self.enter(Node::literal("inlineCode"), token);
                self.buffer();
            }
            Kind::CodeFencedFenceInfo
            | Kind::CodeFencedFenceMeta
            | Kind::DefinitionDestinationString
            | Kind::DefinitionLabelString
            | Kind::DefinitionTitleString
            | Kind::GfmFootnoteCallString
            | Kind::GfmFootnoteDefinitionLabelString
            | Kind::Label
            | Kind::ReferenceString
            | Kind::ResourceDestinationString
            | Kind::ResourceTitleString => self.buffer(),
            Kind::Definition => {
                let definition = Node::new("definition")
                    .with("identifier", "")
                    .with("label", Value::Null)
                    .with("title", Value::Null)
                    .with_url();
                self.enter(definition, token);
            }
            Kind::Emphasis => self.enter(Node::parent("emphasis"), token),
            Kind::Strong => self.enter(Node::parent("strong"), token),
            Kind::Strikethrough => self.enter(Node::parent("delete"), token),
            Kind::HardBreakEscape | Kind::HardBreakTrailing => {
                self.enter(Node::new("break"), token);
            }
            Kind::HtmlFlow | Kind::HtmlText => {
                self.enter(Node::literal("html"), token);
                self.buffer();
            }
            Kind::Image => {
                let image = Node::new("image")
                    .with("title", Value::Null)
                    .with_url()
                    .with("alt", Value::Null);
                self.enter(image, token);
            }
            Kind::ListItem => {
                let item = Node::parent("listItem")
                    .with("spread", token.spread)
                    .with("checked", Value::Null);
                self.enter(item, token);
            }
            Kind::ListItemValue => {}
            Kind::ListOrdered | Kind::ListUnordered => {
                let ordered = token.kind == Kind::ListOrdered;
                let list = Node::parent("list")
                    .with("ordered", ordered)
                    .with("start", Value::Null)
                    .with("spread", token.spread);
                self.enter(list, token);
                self.expecting_first_list_item_value |= ordered;
            }
            Kind::Paragraph => self.enter(Node::parent("paragraph"), token),
            Kind::Reference => self.reference_type = Some(ReferenceType::Collapsed),
            Kind::ThematicBreak => self.enter(Node::new("thematicBreak"), token),
            Kind::GfmFootnoteCall => {
                let call = Node::new("footnoteReference")
                    .with("identifier", "")
                    .with("label", "");
                self.enter(call, token);
            }
            Kind::GfmFootnoteDefinition => {
                let definition = Node::parent("footnoteDefinition")
                    .with("identifier", "")
                    .with("label", "");
                self.enter(definition, token);
            }
            Kind::Table => {
                let align: Vec<Value> = token
                    .align
                    .iter()
                    .map(|align| match align {
                        Align::None => Value::Null,
                        Align::Left => "left".into(),
                        Align::Right => "right".into(),
                        Align::Center => "center".into(),
                    })
                    .collect();
                self.enter(Node::parent("table").with("align", align), token);
                self.in_table = true;
            }
            Kind::TableRow => self.enter(Node::parent("tableRow"), token),
            Kind::TableData | Kind::TableHeader => {
                self.enter(Node::parent("tableCell"), token);
            }
            Kind::DirectiveLeaf | Kind::DirectiveText => {
                let node_type = if token.kind == Kind::DirectiveLeaf {
                    "leafDirective"
                } else {
                    "textDirective"
                };
                let directive = Node::parent(node_type)
                    .with("name", "")
                    .with("attributes", Map::new());
                self.enter(directive, token);
            }
            Kind::DirectiveAttributes => {
                self.directive_attributes.clear();
                self.buffer();
            }
            _ => {}
        }
    }

    fn exit_token(&mut self, token: &Token, event: Event) {
        match token.kind {
            Kind::Autolink
            | Kind::LiteralAutolink
            | Kind::AtxHeading
            | Kind::BlockQuote
            | Kind::Definition
            | Kind::DirectiveLeaf
            | Kind::DirectiveText
            | Kind::Emphasis
            | Kind::GfmFootnoteCall
            | Kind::GfmFootnoteDefinition
            | Kind::ListItem
            | Kind::ListOrdered
            | Kind::ListUnordered
            | Kind::Strikethrough
            | Kind::Strong
            | Kind::TableData
            | Kind::TableHeader
            | Kind::TableRow
            | Kind::ThematicBreak => self.exit(token),
            Kind::AtxHeadingSequence => {
                let depth = self.parser.serialize(event).len();
                let heading = self.top();
                if heading.fields.rest.get("depth") == Some(&Value::from(0)) {
                    heading.set("depth", depth);
                }
            }
            Kind::AutolinkProtocol | Kind::LiteralAutolinkHttp => {
                self.exit_autolink_text("", token, event);
            }
            Kind::AutolinkEmail | Kind::LiteralAutolinkEmail => {
                self.exit_autolink_text("mailto:", token, event);
            }
            Kind::LiteralAutolinkWww => self.exit_autolink_text("http://", token, event),
            Kind::CharacterEscapeValue
            | Kind::CodeFlowValue
            | Kind::CodeTextData
            | Kind::Data
            | Kind::HtmlFlowData
            | Kind::HtmlTextData => self.exit_data(token, event),
            Kind::CharacterEscape => self.exit_character_escape(),
            Kind::CharacterReferenceMarkerHexadecimal => {
                self.character_reference_base = Some(16);
            }
            Kind::CharacterReferenceMarkerNumeric => self.character_reference_base = Some(10),
            Kind::CharacterReferenceValue => {
                let data = self.parser.serialize(event);
                match self.character_reference_base.take() {
                    Some(base) => {
                        let decoded = decode_numeric_character_reference(&data, base);
                        self.top().push_value(decoded.encode_utf8(&mut [0; 4]));
                    }
                    None => {
                        let decoded = decode_named_character_reference(&data);
                        self.top().push_value(decoded.unwrap_or_default());
                    }
                }
            }
            Kind::CharacterReference => self.exit(token),
            Kind::CodeFenced => {
                let data = self.resume();
                self.top().fields.value = Some(trim_line_endings(&data, true).to_owned());
                self.flow_code_inside = false;
                self.exit(token);
            }
            Kind::CodeFencedFence => {
                if !self.flow_code_inside {
                    self.buffer();
                    self.flow_code_inside = true;
                }
            }
            Kind::CodeFencedFenceInfo => self.resume_into("lang"),
            Kind::CodeFencedFenceMeta => self.resume_into("meta"),
            Kind::CodeIndented => {
                let data = self.resume();
                self.top().fields.value = Some(trim_line_endings(&data, false).to_owned());
                self.exit(token);
            }
            Kind::CodeText => {
                let mut value = self.resume();
                if self.in_table {
                    value = unescape_pipes(&value);
                }
                self.top().fields.value = Some(value);
                self.exit(token);
            }
            Kind::DefinitionDestinationString | Kind::ResourceDestinationString => {
                let decoded = self.resume();
                let url = if self.options.windows_paths == WindowsPaths::Keep {
                    let authored = self.parser.serialize(event);
                    if is_windows_absolute_path(&authored) {
                        decode_string(&authored.replace('\\', "\\\\"))
                    } else {
                        decoded
                    }
                } else {
                    decoded
                };
                self.top().fields.url = Some(url);
            }
            Kind::DefinitionLabelString
            | Kind::GfmFootnoteCallString
            | Kind::GfmFootnoteDefinitionLabelString => self.exit_label_string(event),
            Kind::ReferenceString => {
                self.exit_label_string(event);
                self.reference_type = Some(ReferenceType::Full);
            }
            Kind::DefinitionTitleString | Kind::ResourceTitleString => {
                self.resume_into("title");
            }
            Kind::HardBreakEscape | Kind::HardBreakTrailing => {
                self.at_hard_break = true;
                self.exit(token);
            }
            Kind::HtmlFlow | Kind::HtmlText => {
                let data = self.resume();
                self.top().fields.value = Some(data);
                self.exit(token);
            }
            Kind::Image | Kind::Link => self.exit_media(token),
            Kind::Label => self.exit_label(),
            Kind::LabelText => {
                let string = self.parser.serialize(event);
                let media = self.ancestor(1);
                media.set("label", decode_string(&string));
                media.set("identifier", normalize_identifier(&string).to_lowercase());
            }
            Kind::LineEnding => self.exit_line_ending(token, event),
            Kind::ListItemValue => {
                if std::mem::take(&mut self.expecting_first_list_item_value) {
                    let start: u64 = self.parser.serialize(event).parse().unwrap_or_default();
                    self.ancestor(1).set("start", start);
                }
            }
            Kind::Paragraph => self.exit_paragraph(token),
            Kind::Resource => self.in_reference = false,
            Kind::SetextHeading => {
                self.setext_heading_slurp_line_ending = false;
                self.exit(token);
            }
            Kind::SetextHeadingLineSequence => {
                let depth = if self.parser.serialize(event).starts_with('=') {
                    1
                } else {
                    2
                };
                self.top().set("depth", depth);
            }
            Kind::SetextHeadingText => self.setext_heading_slurp_line_ending = true,
            Kind::Table => {
                self.exit(token);
                self.in_table = false;
            }
            Kind::TaskListCheckValueChecked | Kind::TaskListCheckValueUnchecked => {
                let checked = token.kind == Kind::TaskListCheckValueChecked;
                self.ancestor(1).set("checked", checked);
            }
            Kind::DirectiveName => {
                let name = self.parser.serialize(event);
                self.top().set("name", name);
            }
            Kind::DirectiveAttributeIdValue
            | Kind::DirectiveAttributeClassValue
            | Kind::DirectiveAttributeName
            | Kind::DirectiveAttributeValue => {
                self.exit_directive_attribute(token.kind, event);
            }
            Kind::DirectiveAttributes => self.exit_directive_attributes(),
            _ => {}
        }
    }

    fn resume_into(&mut self, field: &str) {
        let data = self.resume();
        self.top().set(field, data);
    }

    fn exit_label_string(&mut self, event: Event) {
        let label = self.resume();
        let identifier = normalize_identifier(&self.parser.serialize(event)).to_lowercase();
        let node = self.top();
        node.set("label", label);
        node.set("identifier", identifier);
    }

    fn exit_autolink_text(&mut self, protocol: &str, token: &Token, event: Event) {
        self.exit_data(token, event);
        let url = format!("{protocol}{}", self.parser.serialize(event));
        self.top().fields.url = Some(url);
    }

    fn exit_line_ending(&mut self, token: &Token, event: Event) {
        if std::mem::take(&mut self.at_hard_break) {
            let last = self
                .top()
                .children
                .as_ref()
                .and_then(|children| children.last().copied());
            if let Some(last) = last {
                self.nodes[last].end = Some(token.end);
            }
        } else if !self.setext_heading_slurp_line_ending && self.top().can_contain_eols() {
            self.enter_data(token);
            self.exit_data(token, event);
        }
    }

    fn exit_media(&mut self, token: &Token) {
        let reference_type = self.reference_type.take();
        let in_reference = self.in_reference;
        let node = self.top();
        if in_reference {
            node.fields.node_type.push_str("Reference");
            node.fields.url = None;
            node.fields.rest.shift_remove("title");
            node.set(
                "referenceType",
                match reference_type {
                    None => "shortcut",
                    Some(ReferenceType::Collapsed) => "collapsed",
                    Some(ReferenceType::Full) => "full",
                },
            );
        } else {
            node.fields.rest.shift_remove("identifier");
            node.fields.rest.shift_remove("label");
        }
        self.exit(token);
    }

    fn exit_label(&mut self) {
        self.in_reference = true;
        let is_link = self.ancestor(1).is("link");
        if is_link {
            let fragment = self.pop();
            let children = self.nodes[fragment].children.take();
            self.top().children = children;
        } else {
            self.resume_into("alt");
        }
    }

    /// Drops the space between a task list check and the text.
    fn exit_paragraph(&mut self, token: &Token) {
        let paragraph = self.stack.last().copied().unwrap_or_default();
        let parent = self.ancestor(1);
        let is_task = parent.is("listItem")
            && parent
                .fields
                .rest
                .get("checked")
                .is_some_and(Value::is_boolean);
        let siblings = parent.children.clone().filter(|_| is_task);
        let is_first = siblings
            .into_iter()
            .flatten()
            .find(|sibling| self.nodes[*sibling].is("paragraph"))
            == Some(paragraph);
        let head = self.nodes[paragraph]
            .children
            .as_ref()
            .and_then(|children| children.first().copied())
            .filter(|head| is_first && self.nodes[*head].is("text"));
        if let Some(head) = head {
            let text = &mut self.nodes[head];
            if let Some(value) = &mut text.fields.value
                && !value.is_empty()
            {
                value.remove(0);
            }
            if text.fields.value.as_deref().is_none_or(str::is_empty) {
                if let Some(children) = &mut self.nodes[paragraph].children {
                    children.remove(0);
                }
            } else if let Some(start) = &mut text.start {
                start.column += 1;
                start.offset += 1;
                self.nodes[paragraph].start = self.nodes[head].start;
            }
        }
        self.exit(token);
    }

    /// `keepWindowsPathEscape`: puts back the backslash of an escape inside a drive path.
    fn exit_character_escape(&mut self) {
        let keep = match self.options.windows_paths {
            WindowsPaths::Decode => false,
            WindowsPaths::Keep => true,
            WindowsPaths::KeepInProse => !self.top().is("fragment"),
        };
        let last = self
            .top()
            .children
            .as_ref()
            .and_then(|children| children.last().copied())
            .filter(|_| keep);
        let Some(text) = last.map(|index| &mut self.nodes[index]) else {
            return;
        };
        let Some(value) = text.fields.value.as_mut().filter(|value| !value.is_empty()) else {
            return;
        };
        let (scanned, word_start) = &mut text.word_scan;
        if let Some((index, space)) = value[*scanned..]
            .char_indices()
            .rfind(|(_, c)| is_js_space(*c))
        {
            *word_start = *scanned + index + space.len_utf8();
        }
        // The escaped character itself is ASCII punctuation.
        let end = value.len() - 1;
        if value
            .get(*word_start..end)
            .is_some_and(is_unfinished_drive_path)
        {
            value.insert(end, '\\');
        }
        *scanned = value.len();
    }

    fn exit_directive_attribute(&mut self, kind: Kind, event: Event) {
        let text = self.parser.serialize(event);
        match kind {
            Kind::DirectiveAttributeName => {
                self.directive_attributes.push((text, String::new()));
            }
            Kind::DirectiveAttributeValue => {
                if let Some(last) = self.directive_attributes.last_mut() {
                    last.1 = parse_entities_in_attribute(&text);
                }
            }
            _ => {
                let name = if kind == Kind::DirectiveAttributeIdValue {
                    "id"
                } else {
                    "class"
                };
                self.directive_attributes
                    .push((name.to_owned(), parse_entities_in_attribute(&text)));
            }
        }
    }

    fn exit_directive_attributes(&mut self) {
        let mut cleaned = Map::new();
        for (name, value) in std::mem::take(&mut self.directive_attributes) {
            let classes = cleaned
                .get("class")
                .and_then(Value::as_str)
                .filter(|classes| name == "class" && !classes.is_empty());
            let value = match classes {
                Some(classes) => format!("{classes} {value}"),
                None => value,
            };
            cleaned.insert(name, value.into());
        }
        self.resume();
        self.top().set("attributes", cleaned);
    }
}

/// Removes one line ending at the end, and with `both` one at the start.
fn trim_line_endings(value: &str, both: bool) -> &str {
    let mut value = value;
    if both {
        value = value
            .strip_prefix("\r\n")
            .or_else(|| value.strip_prefix(['\n', '\r']))
            .unwrap_or(value);
    }
    value
        .strip_suffix("\r\n")
        .or_else(|| value.strip_suffix(['\n', '\r']))
        .unwrap_or(value)
}

/// `value.replace(/\\([\\|])/g, …)`: an escaped pipe loses its backslash.
fn unescape_pipes(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut characters = value.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\\' {
            if characters.next_if_eq(&'|').is_some() {
                result.push('|');
                continue;
            }
            if characters.next_if_eq(&'\\').is_some() {
                result.push('\\');
            }
        }
        result.push(character);
    }
    result
}

/// `/(?:^|\W)[A-Za-z]:(?:[\\/]\S*)?$/` on a word, which has no whitespace.
fn is_unfinished_drive_path(word: &str) -> bool {
    let bytes = word.as_bytes();
    bytes.iter().enumerate().any(|(colon, byte)| {
        *byte == b':'
            && colon > 0
            && bytes[colon - 1].is_ascii_alphabetic()
            && (colon < 2
                || !(bytes[colon - 2].is_ascii_alphanumeric() || bytes[colon - 2] == b'_'))
            && matches!(bytes.get(colon + 1), None | Some(b'/' | b'\\'))
    })
}
