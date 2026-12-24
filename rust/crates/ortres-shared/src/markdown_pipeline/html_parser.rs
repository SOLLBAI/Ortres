//! `rehype-raw` 7.0.0: port of `hast-util-raw` 9.1.0 and of the parts of `hast-util-to-parse5`
//! 8.0.1, `hast-util-from-parse5` 8.0.3 and `hastscript` 9.0.1 it uses, with html5ever in the place
//! of parse5. (MIT license, Copyright (c) Titus Wormer.)
//!
//! As there, the tree's own elements and texts go to the tree builder as tokens, and only raw
//! nodes go through the tokenizer.

use std::cell::{Cell, RefCell};

use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::{RawKind, State};
use html5ever::tokenizer::{
    BufferQueue, Doctype, Tag, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use html5ever::tree_builder::{TreeBuilder, TreeBuilderOpts};
use html5ever::{Attribute, LocalName, Namespace, QualName};
use serde_json::{Map, Value, json};

use super::html_properties::{PropertyInfo, find_property};
use super::html_tree::{
    Handle, HtmlTree, Location, NodeKind, Point, TagChange, TokenSource, close_elements,
};
use crate::js_text::is_js_space;
use crate::markdown_hast::MarkdownImageHastNode;
use crate::micromark::starts_a_character_reference;

/// The passes after this one recurse, which a thread has to have the stack for, so deeper elements
/// keep only their text.
const MAX_DEPTH: usize = 256;

const VOID_ELEMENTS: &str = "area base basefont bgsound br col command embed frame hr image img input keygen link meta param source track wbr";

/// The whitespace of the tree's own texts goes to the tree builder as these: parse5 gets those
/// texts as characters that are not blank, which decides where a table puts them.
const STAND_INS: [(char, char); 5] = [
    ('\t', '\u{FDD0}'),
    ('\n', '\u{FDD1}'),
    ('\u{c}', '\u{FDD2}'),
    ('\r', '\u{FDD3}'),
    (' ', '\u{FDD4}'),
];
const ESCAPE: char = '\u{FDD5}';
/// html5ever drops a text that is empty, and parse5 keeps it.
const EMPTY: char = '\u{FDD6}';

fn is_stand_in(character: char) -> bool {
    ('\u{FDD0}'..=EMPTY).contains(&character)
}

fn escape_stand_ins(text: &str, blanks: bool) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        let stand_in = STAND_INS
            .iter()
            .find(|(blank, _)| blanks && *blank == character);
        if let Some((_, stand_in)) = stand_in {
            escaped.push(*stand_in);
        } else {
            if is_stand_in(character) {
                escaped.push(ESCAPE);
            }
            escaped.push(character);
        }
    }
    escaped
}

fn unescape_stand_ins(text: &str) -> String {
    if !text.contains(is_stand_in) {
        return text.to_owned();
    }
    let mut plain = String::with_capacity(text.len());
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        let blank = STAND_INS
            .iter()
            .find(|(_, stand_in)| *stand_in == character);
        match blank {
            Some((blank, _)) => plain.push(*blank),
            None if character == ESCAPE => plain.extend(characters.next()),
            None if character == EMPTY => {}
            None => plain.push(character),
        }
    }
    plain
}

/// How the tokenizer reads what comes next.
#[derive(Clone, Copy)]
enum Content {
    Data,
    Raw(RawKind),
    Plaintext,
    /// After a `<!` or `</` that `is_cut_short`. A direct text goes back to `Data`.
    CutDeclaration,
    CutEndTag(RawKind),
    /// After anything else that a raw node left unfinished.
    Unfinished,
}

struct Raw {
    builder: TreeBuilder<Handle, HtmlTree>,
    content: Cell<Content>,
    last_start_tag: RefCell<String>,
    /// Inside an element such as `<style>`, which holds only text.
    is_in_text: Cell<bool>,
}

fn point(value: Option<&Value>) -> Option<Point> {
    let number = |name: &str| usize::try_from(value?.get(name)?.as_u64()?).ok();
    Some(Point {
        line: number("line")?,
        column: number("column")?,
        offset: number("offset")?,
    })
}

fn location(node: &MarkdownImageHastNode) -> Location {
    let position = node.position.as_ref();
    Location {
        start: point(position.and_then(|position| position.get("start"))),
        end: point(position.and_then(|position| position.get("end"))),
    }
}

/// `createProperty` of `hast-util-to-parse5`.
fn attribute(name: &str, value: &Value) -> Option<Attribute> {
    let info = find_property(name, false);
    let text = |value: &Value| match value {
        Value::String(text) => text.clone(),
        value => value.to_string(),
    };
    let value = match value {
        Value::Null | Value::Bool(false) => return None,
        Value::String(text) if text.is_empty() && info.is_boolean() => return None,
        Value::Number(number) if number.as_f64() == Some(0.0) && info.is_boolean() => return None,
        Value::Bool(true) => String::new(),
        Value::Array(items) => {
            let separator = if info.is_comma_separated() { ", " } else { " " };
            let items: Vec<String> = items.iter().map(text).collect();
            items.join(separator)
        }
        value => text(value),
    };
    Some(Attribute {
        name: QualName::new(None, Namespace::from(""), LocalName::from(&*info.attribute)),
        value: StrTendril::from(escape_stand_ins(&value, false)),
    })
}

impl Raw {
    fn new() -> Self {
        let tree = HtmlTree::default();
        let context = tree.context();
        let options = TreeBuilderOpts {
            scripting_enabled: false,
            ..TreeBuilderOpts::default()
        };
        Self {
            builder: TreeBuilder::new_for_fragment(tree, context, None, options),
            content: Cell::new(Content::Data),
            last_start_tag: RefCell::default(),
            is_in_text: Cell::new(false),
        }
    }

    fn process(&self, token: Token, location: Location) -> TokenSinkResult<Handle> {
        let source = match &token {
            Token::TagToken(tag) => TokenSource::tag(tag, location),
            Token::CharacterTokens(text) => TokenSource::text(text.len(), location),
            _ => TokenSource::other(location),
        };
        if let Token::TagToken(tag) = &token
            && tag.kind == TagKind::StartTag
        {
            *self.last_start_tag.borrow_mut() = tag.name.to_string();
        }
        // html5ever panics on other tokens there, which parse5 ignores.
        let was_in_text = self.is_in_text.get();
        if was_in_text {
            match &token {
                Token::CharacterTokens(_) => {}
                Token::TagToken(tag) if tag.kind == TagKind::EndTag => self.is_in_text.set(false),
                _ => return TokenSinkResult::Continue,
            }
        }
        let change = match &token {
            Token::TagToken(tag) if !was_in_text => self.builder.sink.tag_change(tag),
            _ => TagChange::None,
        };
        if let TagChange::EndFirst(name) | TagChange::Replace(name) = change {
            self.end_element(name, location);
        }
        if let TagChange::Ignore | TagChange::Replace(_) = change {
            return TokenSinkResult::Continue;
        }
        self.builder.sink.begin(source);
        let node_count = self.builder.sink.nodes.borrow().len();
        let result = self.builder.process_token(token, 1);
        close_elements(&self.builder, node_count);
        match result {
            TokenSinkResult::RawData(kind) => {
                self.content.set(Content::Raw(kind));
                self.is_in_text.set(true);
            }
            TokenSinkResult::Plaintext => self.content.set(Content::Plaintext),
            _ => {}
        }
        match result {
            TokenSinkResult::Script(_) | TokenSinkResult::EncodingIndicator(_) => {
                TokenSinkResult::Continue
            }
            result => result,
        }
    }

    fn end_element(&self, name: &str, location: Location) {
        self.builder.sink.begin(TokenSource::other(location));
        let node_count = self.builder.sink.nodes.borrow().len();
        let end = Tag {
            kind: TagKind::EndTag,
            name: LocalName::from(name),
            self_closing: false,
            attrs: Vec::new(),
            had_duplicate_attributes: false,
        };
        let _ = self.builder.process_token(Token::TagToken(end), 1);
        close_elements(&self.builder, node_count);
    }

    /// Sends a token that no tokenizer waits for, so what it should do next is only kept.
    fn send(&self, token: Token, location: Location) {
        let _ = self.process(token, location);
    }

    fn node(&self, node: &MarkdownImageHastNode) {
        let value = node.value.as_deref().unwrap_or_default();
        match node.node_type.as_deref() {
            Some("element") => self.element(node),
            Some("text") => {
                if matches!(
                    self.content.get(),
                    Content::CutDeclaration | Content::CutEndTag(_) | Content::Unfinished
                ) {
                    self.content.set(Content::Data);
                }
                let text = if value.is_empty() {
                    StrTendril::from_char(EMPTY)
                } else {
                    StrTendril::from(escape_stand_ins(value, true))
                };
                self.send(Token::CharacterTokens(text), location(node));
            }
            Some("comment") => {
                let text = StrTendril::from(escape_stand_ins(value, false));
                self.send(Token::CommentToken(text), location(node));
            }
            Some("doctype") => {
                let doctype = Doctype {
                    name: Some("html".into()),
                    ..Doctype::default()
                };
                self.send(Token::DoctypeToken(doctype), location(node));
            }
            Some("raw") => self.raw(value, location(node).start),
            _ => self.children(node),
        }
    }

    fn children(&self, node: &MarkdownImageHastNode) {
        for child in node.children.iter().flatten() {
            self.node(child);
        }
    }

    fn element(&self, node: &MarkdownImageHastNode) {
        let name = node.tag_name.as_deref().unwrap_or_default().to_lowercase();
        let tag = |kind, attrs| {
            Token::TagToken(Tag {
                kind,
                name: LocalName::from(name.as_str()),
                self_closing: false,
                attrs,
                had_duplicate_attributes: false,
            })
        };
        if !matches!(self.content.get(), Content::Plaintext) {
            let attributes = node
                .properties
                .iter()
                .flatten()
                .filter_map(|(name, value)| attribute(name, value))
                .collect();
            self.send(tag(TagKind::StartTag, attributes), location(node));
        }
        self.children(node);
        let is_foreign = self.builder.sink.is_in_foreign_content(&self.builder);
        let is_void = VOID_ELEMENTS.split(' ').any(|void| void == name);
        if (is_void && !is_foreign) || matches!(self.content.get(), Content::Plaintext) {
            return;
        }
        self.send(tag(TagKind::EndTag, Vec::new()), location(node));
        if *self.last_start_tag.borrow() == name {
            self.content.set(Content::Data);
        }
    }

    fn raw(&self, html: &str, start: Option<Point>) {
        let (before, state) = match self.content.get() {
            Content::Data => ("", State::Data),
            Content::Raw(kind) => ("", State::RawData(kind)),
            Content::Plaintext => ("", State::Plaintext),
            Content::Unfinished => {
                self.content.set(Content::Data);
                ("", State::Data)
            }
            Content::CutDeclaration => {
                self.content.set(Content::Data);
                ("<!", State::Data)
            }
            Content::CutEndTag(kind) => {
                self.content.set(Content::Raw(kind));
                ("</", State::RawData(kind))
            }
        };
        let html = format!("{before}{}", escape_stand_ins(html, false));
        let sink = RawTokens {
            raw: self,
            slice: Cell::default(),
            open: Cell::new(start),
            only_text: Cell::new(false),
            is_in_token: Cell::new(false),
        };
        let options = TokenizerOpts {
            discard_bom: false,
            initial_state: Some(state),
            last_start_tag_name: Some(self.last_start_tag.borrow().clone()),
            ..TokenizerOpts::default()
        };
        let tokenizer = Tokenizer::new(sink, options);
        let input = BufferQueue::default();
        let mut start = start;
        let mut index = 0;
        let mut text_start = 0;
        for slice in token_slices(&html) {
            if !tokenizer.sink.is_in_token.get() {
                if let Some(cut) = self.is_cut_short(&html[index..], index < before.len()) {
                    // This passes on text that the tokenizer still holds.
                    tokenizer.sink.only_text.set(true);
                    tokenizer.end();
                    self.content.set(cut);
                    return;
                }
                let opens = slice.strip_prefix('<').is_some_and(|rest| {
                    rest.starts_with(|next: char| {
                        next.is_ascii_alphabetic() || "/!?".contains(next)
                    })
                });
                let is_data = matches!(self.content.get(), Content::Data);
                tokenizer.sink.is_in_token.set(opens && is_data);
            }
            let source = if index == 0 {
                &slice[before.len().min(slice.len())..]
            } else {
                slice
            };
            index += slice.len();
            let was_text = matches!(self.content.get(), Content::Raw(_));
            let end = start.map(|start| start.after(&unescape_stand_ins(source)));
            tokenizer.sink.slice.set(Location { start, end });
            input.push_back(StrTendril::from(slice));
            let _ = tokenizer.feed(&input);
            if !was_text {
                text_start = index;
            }
            start = end;
        }
        // html5ever waits after every reference, also when it is complete.
        if last_reference(&html).is_some() && !ends_in_reference(&html) {
            tokenizer.sink.only_text.set(true);
            tokenizer.end();
        } else if let Content::Raw(kind) = self.content.get()
            && self.is_unfinished(kind, &html[text_start..])
        {
            self.content.set(Content::Unfinished);
        }
    }

    /// Whether `text`, in an element such as `<style>`, ends inside something the tokenizer reads
    /// as more than text.
    fn is_unfinished(&self, kind: RawKind, text: &str) -> bool {
        let last_tag = text.rfind("</").map(|index| &text[index + 2..]);
        let is_open_tag = last_tag.is_some_and(|tag| {
            let name = self.last_start_tag.borrow();
            tag.is_empty()
                || (!tag.contains('>')
                    && tag
                        .get(..name.len())
                        .is_some_and(|start| start.eq_ignore_ascii_case(&name))
                    && tag[name.len()..].starts_with([' ', '\t', '\n', '\u{c}', '/']))
        });
        match kind {
            _ if is_open_tag || text.ends_with('<') => true,
            RawKind::Rcdata => ends_in_reference(text),
            RawKind::ScriptData => text.rfind("<!--") > text.rfind("-->"),
            _ => false,
        }
    }

    /// parse5 stops reading a raw node where it needs more characters than are left to tell what a
    /// `<!` or `</` starts, and what is left is lost.
    fn is_cut_short(&self, html: &str, continues: bool) -> Option<Content> {
        let has = |text: &str, length: usize| text.encode_utf16().take(length).count() == length;
        match self.content.get() {
            Content::Data => {
                let rest = html.strip_prefix("<!")?;
                let is_short = !rest.starts_with("--") && !has(rest, "DOCTYPE".len());
                is_short.then_some(Content::CutDeclaration)
            }
            Content::Raw(kind) => {
                let rest = html.strip_prefix("</")?;
                let is_name =
                    continues || rest.starts_with(|next: char| next.is_ascii_alphabetic());
                let is_short = is_name && !has(rest, self.last_start_tag.borrow().len());
                is_short.then_some(Content::CutEndTag(kind))
            }
            _ => None,
        }
    }
}

/// `html` cut before each `<` and after each `>`, so that no slice ends inside two tokens.
fn token_slices(html: &str) -> impl Iterator<Item = &str> {
    html.split_inclusive('>').flat_map(|part| {
        let mut rest = part;
        std::iter::from_fn(move || {
            let first = rest.chars().next()?.len_utf8();
            let end = rest[first..]
                .find('<')
                .map_or(rest.len(), |index| first + index);
            let (slice, after) = rest.split_at(end);
            rest = after;
            Some(slice)
        })
    })
}

/// The name of the character reference `html` ends in, and whether it has its `;`.
fn last_reference(html: &str) -> Option<(&str, bool)> {
    let is_name = |character: char| character.is_ascii_alphanumeric() || character == '#';
    let without_end = html.strip_suffix(';');
    let text = without_end.unwrap_or(html);
    let before = text.trim_end_matches(is_name);
    before
        .ends_with('&')
        .then(|| (&text[before.len()..], without_end.is_some()))
}

/// parse5 waits for the rest of a character reference at the end of a raw node, and then loses it.
fn ends_in_reference(html: &str) -> bool {
    last_reference(html).is_some_and(|(name, has_end)| {
        !has_end && (name.starts_with('#') || starts_a_character_reference(name))
    })
}

/// Passes the tokens of one raw node on, with where they are in the source.
struct RawTokens<'a> {
    raw: &'a Raw,
    slice: Cell<Location>,
    /// Where the token being read started.
    open: Cell<Option<Point>>,
    only_text: Cell<bool>,
    /// Between the `<` and the end of a tag, comment or doctype.
    is_in_token: Cell<bool>,
}

impl TokenSink for RawTokens<'_> {
    type Handle = Handle;

    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<Handle> {
        let slice = self.slice.get();
        let start = self.open.get();
        match token {
            Token::EOFToken | Token::ParseError(_) => TokenSinkResult::Continue,
            Token::CharacterTokens(_) | Token::NullCharacterToken => {
                // Text that waited for this slice ends where the slice starts.
                let waited = self.is_in_token.get()
                    || start.map(|start| start.offset) < slice.start.map(|start| start.offset);
                let end = if waited { slice.start } else { slice.end };
                self.open.set(end);
                self.raw.process(token, Location { start, end })
            }
            _ if self.only_text.get() => TokenSinkResult::Continue,
            token => {
                let end = slice.end;
                self.open.set(end);
                self.is_in_token.set(false);
                if matches!(token, Token::TagToken(_)) {
                    self.raw.content.set(Content::Data);
                }
                self.raw.process(token, Location { start, end })
            }
        }
    }

    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        self.raw
            .builder
            .adjusted_current_node_present_but_not_in_html_namespace()
    }
}

/// `Number(value)` of a string that is not empty, or nothing for `NaN`.
fn js_number(text: &str) -> Option<Value> {
    let text = text.trim_matches(is_js_space);
    let radix = |prefix: [&str; 2], radix| {
        let digits = prefix
            .iter()
            .find_map(|prefix| text.strip_prefix(*prefix))?;
        let is_number = !digits.is_empty() && digits.chars().all(|digit| digit.is_digit(radix));
        is_number.then(|| {
            digits.chars().fold(0.0, |number, digit| {
                number * f64::from(radix) + f64::from(digit.to_digit(radix).unwrap_or_default())
            })
        })
    };
    let is_decimal = text.contains(|character: char| character.is_ascii_digit())
        && text
            .chars()
            .all(|character| character.is_ascii_digit() || "+-.eE".contains(character));
    let number = if text.is_empty() {
        0.0
    } else if is_decimal {
        text.parse().ok()?
    } else {
        radix(["0x", "0X"], 16)
            .or_else(|| radix(["0o", "0O"], 8))
            .or_else(|| radix(["0b", "0B"], 2))?
    };
    // JSON has no infinity; the attribute's text stays.
    if number.fract() == 0.0 && number.abs() < 9_007_199_254_740_992.0 {
        #[allow(clippy::cast_possible_truncation)]
        let whole = number as i64;
        return Some(whole.into());
    }
    serde_json::Number::from_f64(number).map(Value::Number)
}

fn primitive(info: &PropertyInfo, value: &str) -> Value {
    if info.is_number()
        && !value.is_empty()
        && let Some(number) = js_number(value)
    {
        return number;
    }
    if info.is_boolean()
        && (value.is_empty() || value.to_lowercase() == info.property.to_lowercase())
    {
        return Value::Bool(true);
    }
    Value::String(value.to_owned())
}

/// `parse` of `comma-separated-tokens`: a last empty token does not count.
fn comma_tokens(value: &str) -> Vec<&str> {
    let mut tokens: Vec<&str> = value
        .split(',')
        .map(|token| token.trim_matches(is_js_space))
        .collect();
    if tokens.last().is_some_and(|token| token.is_empty()) {
        tokens.pop();
    }
    tokens
}

fn space_tokens(value: &str) -> Vec<&str> {
    value
        .split([' ', '\t', '\n', '\r', '\u{c}'])
        .filter(|token| !token.is_empty())
        .collect()
}

/// `addProperty` of `hastscript`.
fn add_property(properties: &mut Map<String, Value>, name: &str, value: &str, is_svg: bool) {
    let info = find_property(name, is_svg);
    let list = |tokens: Vec<&str>| {
        let tokens = tokens.into_iter();
        Value::Array(tokens.map(|token| primitive(&info, token)).collect())
    };
    let mut result = if info.is_space_separated() {
        list(space_tokens(value))
    } else if info.is_comma_separated() {
        list(comma_tokens(value))
    } else if info.is_comma_or_space_separated() {
        list(space_tokens(&comma_tokens(value).join(" ")))
    } else {
        primitive(&info, value)
    };
    if info.property == "className"
        && let Some(Value::Array(earlier)) = properties.get_mut("className")
        && let Value::Array(names) = &mut result
    {
        earlier.append(names);
        return;
    }
    properties.insert(info.property.into_owned(), result);
}

/// `parseSelector`: a tag name with `.` or `#` reads as a CSS selector.
fn parse_selector(selector: &str) -> (&str, Map<String, Value>) {
    let mut properties = Map::new();
    let mut tag_name = "div";
    let mut kind = None;
    let mut rest = selector;
    while !rest.is_empty() {
        let end = rest.find(['.', '#']).unwrap_or(rest.len());
        let part = &rest[..end];
        match kind {
            _ if part.is_empty() => {}
            None => tag_name = part,
            Some('#') => {
                properties.insert("id".to_owned(), part.into());
            }
            Some(_) => add_property(&mut properties, "class", part, false),
        }
        let mut after = rest[end..].chars();
        kind = after.next().or(kind);
        rest = after.as_str();
    }
    (tag_name, properties)
}

fn point_value(point: Point) -> Value {
    json!({ "line": point.line, "column": point.column, "offset": point.offset })
}

fn position_value(location: Location) -> Option<Value> {
    let mut position = Map::new();
    for (name, point) in [("start", location.start), ("end", location.end)] {
        if let Some(point) = point {
            position.insert(name.to_owned(), point_value(point));
        }
    }
    (!position.is_empty()).then_some(Value::Object(position))
}

/// `one` of `hast-util-from-parse5`.
fn hast_node(tree: &HtmlTree, id: usize, depth: usize) -> MarkdownImageHastNode {
    let nodes = tree.nodes.borrow();
    let mut result = MarkdownImageHastNode::default();
    let Some(node) = nodes.get(id) else {
        return result;
    };
    let position = node.location.and_then(position_value);
    let element = match &node.kind {
        NodeKind::Element(element) if depth < MAX_DEPTH => element,
        NodeKind::Comment(text) => {
            result.node_type = Some("comment".to_owned());
            result.value = Some(unescape_stand_ins(text));
            result.position = position;
            return result;
        }
        NodeKind::Text(text) => {
            result.node_type = Some("text".to_owned());
            result.value = Some(unescape_stand_ins(text));
            result.position = position;
            return result;
        }
        _ => {
            result.node_type = Some("text".to_owned());
            result.value = Some(unescape_stand_ins(&tree.text(id)));
            return result;
        }
    };
    let is_svg = &*element.name.ns == "http://www.w3.org/2000/svg";
    let (tag_name, mut properties) = parse_selector(&element.name.local);
    for attribute in &element.attributes {
        let local = &attribute.name.local;
        let name = match &attribute.name.prefix {
            Some(prefix) if !prefix.is_empty() => format!("{prefix}:{local}"),
            _ => local.to_string(),
        };
        let name = unescape_stand_ins(&name);
        let value = unescape_stand_ins(&attribute.value);
        add_property(&mut properties, &name, &value, is_svg);
    }
    let tag_name = unescape_stand_ins(tag_name);
    result.node_type = Some("element".to_owned());
    result.properties = Some(properties);
    let children: Vec<MarkdownImageHastNode> = if tag_name == "template" {
        // Its content is not among its children, and the sanitizer drops both.
        Vec::new()
    } else {
        let children = node.children.iter();
        children
            .map(|child| hast_node(tree, *child, depth + 1))
            .collect()
    };
    result.position = position.map(|mut position| {
        let tail = children.last().and_then(|tail| tail.position.as_ref());
        if !element.has_end_tag
            && let Some(end) = tail.and_then(|tail| tail.get("end"))
        {
            position["end"] = end.clone();
        }
        position
    });
    result.tag_name = Some(if is_svg {
        tag_name
    } else {
        tag_name.to_lowercase()
    });
    result.children = Some(children);
    result
}

/// `rehypeRaw`: parses the raw HTML in the tree as a browser would, together with the elements
/// around it. `source` is the file, which the root covers.
pub fn rehype_raw(tree: &mut MarkdownImageHastNode, source: &str) {
    let raw = Raw::new();
    raw.node(tree);
    raw.builder.sink.finish_token();
    let html = &raw.builder.sink;
    let children = html.fragment();
    let children: Vec<MarkdownImageHastNode> = children
        .into_iter()
        .map(|child| hast_node(html, child, 0))
        .collect();
    let position = html.has_locations().then(|| {
        let lines = source.rsplit('\n');
        let last_line = lines.clone().next().unwrap_or_default();
        position_value(Location {
            start: Some(Point {
                line: 1,
                column: 1,
                offset: 0,
            }),
            end: Some(Point {
                line: lines.count(),
                column: last_line.encode_utf16().count() + 1,
                offset: source.encode_utf16().count(),
            }),
        })
    });
    *tree = MarkdownImageHastNode {
        node_type: Some("root".to_owned()),
        children: Some(children),
        data: Some(Map::from_iter([("quirksMode".to_owned(), false.into())])),
        position: position.flatten(),
        ..MarkdownImageHastNode::default()
    };
}
