//! The tree html5ever builds for [`super::html_parser`], with the source locations parse5 keeps.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};

use html5ever::interface::Tracer;
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::TokenSink;
use html5ever::tokenizer::{Tag, TagKind};
use html5ever::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeBuilder, TreeSink};
use html5ever::{Attribute, LocalName, Namespace, QualName};

const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";

/// The document is the first node, and the context the second.
const CONTEXT: usize = 1;

/// The elements the parser opens again where wrong nesting closed them.
const FORMATTING: &str = "a b big code em font i nobr s small strike strong tt u";

/// A place in the Markdown source; `offset` and `column` count UTF-16 units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Point {
    pub line: usize,
    pub column: usize,
    pub offset: usize,
}

impl Point {
    pub fn after(self, text: &str) -> Self {
        let mut end = self;
        let mut characters = text.chars().peekable();
        while let Some(character) = characters.next() {
            end.offset += character.len_utf16();
            let is_ending =
                character == '\n' || (character == '\r' && characters.peek() != Some(&'\n'));
            if is_ending {
                end.line += 1;
                end.column = 1;
            } else {
                end.column += character.len_utf16();
            }
        }
        end
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Location {
    pub start: Option<Point>,
    pub end: Option<Point>,
}

/// The token being processed.
#[derive(Default)]
pub struct TokenSource {
    location: Location,
    tag: Option<(TagKind, LocalName)>,
    /// The element made for this start tag.
    element: Option<usize>,
    /// The bytes of a text token that are not in the tree yet.
    text: Option<usize>,
}

impl TokenSource {
    pub fn tag(tag: &Tag, location: Location) -> Self {
        Self {
            location,
            tag: Some((tag.kind, tag.name.clone())),
            ..Self::default()
        }
    }

    pub fn text(length: usize, location: Location) -> Self {
        Self {
            location,
            text: Some(length),
            ..Self::default()
        }
    }

    pub fn other(location: Location) -> Self {
        Self {
            location,
            ..Self::default()
        }
    }

    fn is_tag(&self, kind: TagKind, name: &LocalName) -> bool {
        self.tag.as_ref().is_some_and(|(tag_kind, tag)| {
            let is_named =
                tag.eq_ignore_ascii_case(name) || (&**tag == "image" && &**name == "img");
            *tag_kind == kind && is_named
        })
    }
}

#[derive(Clone, Debug)]
pub struct Handle {
    id: usize,
    name: QualName,
    /// An `<annotation-xml>` whose content is HTML.
    is_html_annotation: bool,
}

impl Handle {
    fn unnamed(id: usize) -> Self {
        Self {
            id,
            name: QualName::new(None, Namespace::from(""), LocalName::from("")),
            is_html_annotation: false,
        }
    }

    /// Whether HTML can follow in this SVG or MathML element.
    fn is_integration_point(&self) -> bool {
        match (&*self.name.ns, &*self.name.local) {
            ("http://www.w3.org/2000/svg", "foreignObject" | "desc" | "title")
            | ("http://www.w3.org/1998/Math/MathML", "mi" | "mo" | "mn" | "ms" | "mtext") => true,
            _ => self.is_html_annotation,
        }
    }
}

pub struct Element {
    pub name: QualName,
    is_integration_point: bool,
    pub attributes: Vec<Attribute>,
    pub has_end_tag: bool,
    template: Option<Handle>,
}

pub enum NodeKind {
    Document,
    Element(Element),
    Text(String),
    Comment(String),
}

pub struct Node {
    pub kind: NodeKind,
    pub children: Vec<usize>,
    pub location: Option<Location>,
    parent: Option<usize>,
}

fn html_name(local: &str) -> QualName {
    QualName::new(
        None,
        Namespace::from(HTML_NAMESPACE),
        LocalName::from(local),
    )
}

/// Only the clones of the "adoption agency" get children before they have a parent, and parse5
/// gives those no location.
fn forget_location_of_clone(parent: Option<&mut Node>) {
    if let Some(parent) = parent
        && parent.parent.is_none()
        && matches!(parent.kind, NodeKind::Element(_))
    {
        parent.location = None;
    }
}

const TABLE_TAGS: [&str; 8] = [
    "caption", "table", "tbody", "tfoot", "thead", "tr", "td", "th",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagChange {
    None,
    /// An end tag with this name goes before the tag.
    EndFirst(&'static str),
    /// An end tag with this name goes in the place of the tag.
    Replace(&'static str),
    Ignore,
}

/// parse5 7.3.0 has the "in select" modes that the HTML standard dropped in 2025 and html5ever does
/// not have. They ignore most tags, so without them more elements would get through.
fn tag_change_in_select<'a, Names>(tag: &Tag, names: impl Fn() -> Names) -> TagChange
where
    Names: Iterator<Item = &'a str>,
{
    let name = &*tag.name;
    let is_table_tag = TABLE_TAGS.contains(&name);
    let mut around = names()
        .skip_while(|name| *name != "select")
        .take_while(|name| !matches!(*name, "template" | "html"));
    if is_table_tag && around.any(|name| TABLE_TAGS.contains(&name)) {
        let mut scope = names().take_while(|name| *name != "html");
        let is_in_scope = scope.find(|open| *open == name || *open == "table") == Some(name);
        return if tag.kind == TagKind::StartTag || is_in_scope {
            TagChange::EndFirst("select")
        } else {
            TagChange::Ignore
        };
    }
    match (&tag.kind, name) {
        (_, "option" | "optgroup" | "select" | "template" | "script")
        | (TagKind::StartTag, "hr" | "html" | "input") => TagChange::None,
        (TagKind::StartTag, "keygen" | "textarea") => TagChange::EndFirst("select"),
        _ => TagChange::Ignore,
    }
}

fn html_element(nodes: &[Node], id: usize) -> Option<&str> {
    match nodes.get(id).map(|node| &node.kind) {
        Some(NodeKind::Element(element)) if &*element.name.ns == HTML_NAMESPACE => {
            Some(&*element.name.local)
        }
        _ => None,
    }
}

/// The name of the last element in the contents of a `<template>`.
fn last_in_template(nodes: &[Node], id: usize) -> Option<&str> {
    let Some(NodeKind::Element(element)) = nodes.get(id).map(|node| &node.kind) else {
        return None;
    };
    let contents = nodes.get(element.template.as_ref()?.id)?;
    let mut children = contents.children.iter().rev();
    children.find_map(|child| html_element(nodes, *child))
}

/// Elements that differ in more than their place in the source have different keys.
fn formatting_key(element: &Element) -> Option<String> {
    let name = &element.name.local;
    FORMATTING
        .split(' ')
        .any(|formatting| *formatting == **name)
        .then(|| {
            let attributes = element.attributes.iter();
            attributes.fold(name.to_string(), |mut key, attribute| {
                key.push('\0');
                key.push_str(&attribute.name.local);
                key.push('\0');
                key.push_str(&attribute.value);
                key
            })
        })
}

pub struct HtmlTree {
    pub nodes: RefCell<Vec<Node>>,
    /// The parser's open elements after the last token.
    open: RefCell<Vec<usize>>,
    /// The element the parser last asked the name of.
    named: Cell<usize>,
    has_select: Cell<bool>,
    /// The HTML standard does not look for an element to end past one such as `<foreignObject>`.
    /// html5ever does, so for such a token it is given this name, of an element it stops at and
    /// treats the same otherwise.
    stand_in: Cell<Option<usize>>,
    /// The second is for a token that names the first.
    stand_ins: [QualName; 2],
    token: RefCell<TokenSource>,
    /// Text in a table waits for the next tag: its bytes, and where they came from.
    waiting: RefCell<VecDeque<(usize, Location)>>,
    /// Where the latest formatting element of each kind came from.
    formatting: RefCell<HashMap<String, Location>>,
}

impl Default for HtmlTree {
    fn default() -> Self {
        let document = Node {
            kind: NodeKind::Document,
            children: Vec::new(),
            location: None,
            parent: None,
        };
        Self {
            nodes: RefCell::new(vec![document]),
            open: RefCell::default(),
            named: Cell::default(),
            has_select: Cell::default(),
            stand_in: Cell::default(),
            stand_ins: [html_name("object"), html_name("marquee")],
            token: RefCell::default(),
            waiting: RefCell::default(),
            formatting: RefCell::default(),
        }
    }
}

impl HtmlTree {
    /// The `<template>` parse5 parses a fragment in when it is given no context.
    pub fn context(&self) -> Handle {
        let name = html_name("template");
        self.create_element(name, Vec::new(), ElementFlags::default())
    }

    pub fn begin(&self, token: TokenSource) {
        self.finish_token();
        *self.token.borrow_mut() = token;
        let names_first = self
            .token
            .borrow()
            .tag
            .as_ref()
            .is_some_and(|(_, name)| &**name == "object");
        let stand_in = self.needs_stand_in().then_some(usize::from(names_first));
        self.stand_in.set(stand_in);
    }

    /// Remembers the formatting element that the last token opened.
    pub fn finish_token(&self) {
        let token = std::mem::take(&mut *self.token.borrow_mut());
        match token.text {
            Some(length) if length > 0 => {
                let mut waiting = self.waiting.borrow_mut();
                waiting.push_back((length, token.location));
            }
            Some(_) => {}
            None => self.waiting.borrow_mut().clear(),
        }
        let nodes = self.nodes.borrow();
        let node = token.element.and_then(|id| nodes.get(id));
        if let Some(Node {
            kind: NodeKind::Element(element),
            location: Some(location),
            ..
        }) = node
            && let Some(key) = formatting_key(element)
        {
            self.formatting.borrow_mut().insert(key, *location);
        }
    }

    /// `getFragment`: what is in the `<html>` element of the document.
    pub fn fragment(&self) -> Vec<usize> {
        let nodes = self.nodes.borrow();
        let root = nodes.first().and_then(|document| document.children.first());
        root.and_then(|root| nodes.get(*root))
            .map(|root| root.children.clone())
            .unwrap_or_default()
    }

    /// Whether any node has a place in the source.
    pub fn has_locations(&self) -> bool {
        let nodes = self.nodes.borrow();
        let mut locations = nodes.iter().filter_map(|node| node.location);
        locations.any(|location| location.start.is_some() || location.end.is_some())
    }

    /// All text in a node, without recursion.
    pub fn text(&self, id: usize) -> String {
        let nodes = self.nodes.borrow();
        let mut text = String::new();
        let mut open = vec![id];
        while let Some(node) = open.pop().and_then(|id| nodes.get(id)) {
            if let NodeKind::Text(value) = &node.kind {
                text.push_str(value);
            }
            open.extend(node.children.iter().rev());
        }
        text
    }

    fn create(&self, kind: NodeKind, location: Option<Location>) -> usize {
        let mut nodes = self.nodes.borrow_mut();
        nodes.push(Node {
            kind,
            children: Vec::new(),
            location,
            parent: None,
        });
        nodes.len() - 1
    }

    fn formatting_location(&self, id: usize) -> Option<Location> {
        match self.nodes.borrow().get(id).map(|node| &node.kind) {
            Some(NodeKind::Element(element)) => {
                let key = formatting_key(element)?;
                self.formatting.borrow().get(&key).copied()
            }
            _ => None,
        }
    }

    /// `_setEndLocation`: an element ends with its end tag, or before the token that closes it.
    fn close(&self, id: usize) {
        let token = self.token.borrow();
        if let Some(Node {
            kind: NodeKind::Element(element),
            location: Some(location),
            ..
        }) = self.nodes.borrow_mut().get_mut(id)
        {
            element.has_end_tag = token.is_tag(TagKind::EndTag, &element.name.local);
            location.end = if element.has_end_tag {
                token.location.end
            } else {
                token.location.start
            };
        }
    }

    /// The parser's current element.
    fn current(&self, builder: &TreeBuilder<Handle, HtmlTree>) -> usize {
        // This asks for the name of the current element, or of the context when only the root is
        // open.
        builder.adjusted_current_node_present_but_not_in_html_namespace();
        self.named.get()
    }

    /// `inForeignNode` of parse5's tokenizer.
    pub fn is_in_foreign_content(&self, builder: &TreeBuilder<Handle, HtmlTree>) -> bool {
        let id = self.current(builder);
        match self.nodes.borrow().get(id).map(|node| &node.kind) {
            Some(NodeKind::Element(element)) => {
                &*element.name.ns != HTML_NAMESPACE && !element.is_integration_point
            }
            _ => false,
        }
    }

    /// Whether the last token looks for the element it ends in the HTML part of the open elements.
    fn needs_stand_in(&self) -> bool {
        let token = self.token.borrow();
        let Some((kind, name)) = &token.tag else {
            return false;
        };
        if *kind == TagKind::StartTag {
            return !matches!(&**name, "mglyph" | "malignmark");
        }
        let nodes = self.nodes.borrow();
        let open = self.open.borrow();
        let mut foreign =
            open.iter()
                .rev()
                .map_while(|id| match nodes.get(*id).map(|node| &node.kind) {
                    Some(NodeKind::Element(element)) if &*element.name.ns != HTML_NAMESPACE => {
                        Some(element)
                    }
                    _ => None,
                });
        !foreign.any(|element| element.name.local.eq_ignore_ascii_case(name))
    }

    /// What to do with a tag that html5ever and parse5 7.3.0 treat differently.
    pub fn tag_change(&self, tag: &Tag) -> TagChange {
        let nodes = self.nodes.borrow();
        let open = self.open.borrow();
        let is_foreign = open
            .last()
            .is_some_and(|id| html_element(&nodes, *id).is_none());
        if is_foreign {
            return TagChange::None;
        }
        let names = || {
            let open = open.iter().rev();
            open.filter_map(|id| html_element(&nodes, *id))
        };
        if self.has_select.get()
            && names().find(|name| matches!(*name, "select" | "template")) == Some("select")
        {
            return tag_change_in_select(tag, names);
        }
        // What the row or section in a stray `<template>` ends in the table around it.
        let is_end = tag.kind == TagKind::EndTag;
        if is_end && names().next() == Some("template") {
            let has_row = names()
                .take_while(|name| !matches!(*name, "table" | "html"))
                .any(|name| name == "tr");
            let last = open.last().and_then(|id| last_in_template(&nodes, *id));
            return match (last, &*tag.name) {
                (Some("td" | "th"), "tr") if has_row => TagChange::Replace("template"),
                (Some("tr"), "tbody" | "tfoot" | "thead") if has_row => {
                    TagChange::Replace("template")
                }
                (Some("td" | "th" | "tr"), "table" | "tbody" | "tfoot" | "thead") if has_row => {
                    TagChange::EndFirst("template")
                }
                (Some("caption" | "colgroup" | "tbody" | "tfoot" | "thead"), "table")
                    if names().any(|name| name == "table") =>
                {
                    TagChange::EndFirst("template")
                }
                _ => TagChange::None,
            };
        }
        let table = || {
            names()
                .take_while(|name| !matches!(*name, "template" | "html"))
                .filter(|name| TABLE_TAGS.contains(name))
        };
        match (&tag.kind, &*tag.name) {
            // parse5 ends the row also when no such section is around it.
            (TagKind::EndTag, name @ ("tbody" | "tfoot" | "thead"))
                if table().next() == Some("tr")
                    && !table()
                        .take_while(|open| *open != "table")
                        .any(|open| open == name) =>
            {
                TagChange::EndFirst("tr")
            }
            // html5ever forgets `<thead>` here when no `<table>` is around it.
            (TagKind::EndTag, "table")
            | (TagKind::StartTag, "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead") => {
                let mut sections = table().filter(|name| !matches!(*name, "td" | "th" | "tr"));
                if sections.next() == Some("thead") && sections.all(|name| name == "thead") {
                    TagChange::EndFirst("thead")
                } else {
                    TagChange::None
                }
            }
            _ => TagChange::None,
        }
    }

    /// Whether `id` was put straight into the element `parent`, or into its template contents.
    fn is_directly_in(&self, id: usize, parent: usize) -> bool {
        let actual = self.parent_of(id);
        let nodes = self.nodes.borrow();
        let template = match nodes.get(parent).map(|node| &node.kind) {
            Some(NodeKind::Element(element)) => element.template.as_ref(),
            _ => None,
        };
        actual == Some(parent) || (actual.is_some() && actual == template.map(|node| node.id))
    }

    fn set_location(&self, id: usize, location: Option<Location>) {
        if let Some(node) = self.nodes.borrow_mut().get_mut(id) {
            node.location = location;
        }
    }

    fn detach(&self, id: usize) {
        let mut nodes = self.nodes.borrow_mut();
        let parent = nodes.get_mut(id).and_then(|node| node.parent.take());
        if let Some(parent) = parent.and_then(|parent| nodes.get_mut(parent)) {
            parent.children.retain(|child| *child != id);
        }
    }

    /// Where the next text to go in the tree came from.
    fn text_location(&self, length: usize) -> Location {
        let mut token = self.token.borrow_mut();
        let mut waiting = self.waiting.borrow_mut();
        if let Some(left) = &mut token.text {
            *left = left.saturating_sub(length);
            waiting.clear();
        } else if let Some((left, location)) = waiting.front_mut() {
            let location = *location;
            *left = left.saturating_sub(length);
            if *left == 0 {
                waiting.pop_front();
            }
            return location;
        }
        token.location
    }

    /// Puts `child` in `parent` before the child at `index`; text joins the text before it.
    fn insert(&self, parent: usize, index: usize, child: NodeOrText<Handle>) {
        let id = match child {
            NodeOrText::AppendNode(handle) => handle.id,
            NodeOrText::AppendText(text) => {
                let location = self.text_location(text.len());
                if self.extend_text(parent, index, &text, location) {
                    return;
                }
                self.create(NodeKind::Text(text.to_string()), Some(location))
            }
        };
        let mut nodes = self.nodes.borrow_mut();
        forget_location_of_clone(nodes.get_mut(parent));
        if let Some(node) = nodes.get_mut(id) {
            node.parent = Some(parent);
        }
        if let Some(parent) = nodes.get_mut(parent) {
            let index = index.min(parent.children.len());
            parent.children.insert(index, id);
        }
    }

    fn extend_text(&self, parent: usize, index: usize, text: &str, location: Location) -> bool {
        let mut nodes = self.nodes.borrow_mut();
        let previous = nodes
            .get(parent)
            .and_then(|parent| parent.children.get(index.checked_sub(1)?).copied());
        let Some(Node {
            kind: NodeKind::Text(value),
            location: previous,
            ..
        }) = previous.and_then(|previous| nodes.get_mut(previous))
        else {
            return false;
        };
        value.push_str(text);
        if let Some(previous) = previous {
            previous.end = location.end;
        }
        true
    }

    fn child_count(&self, id: usize) -> usize {
        self.nodes
            .borrow()
            .get(id)
            .map_or(0, |node| node.children.len())
    }

    fn parent_of(&self, id: usize) -> Option<usize> {
        self.nodes.borrow().get(id)?.parent
    }
}

impl TreeSink for HtmlTree {
    type Handle = Handle;
    type Output = Self;
    type ElemName<'a> = &'a QualName;

    fn finish(self) -> Self {
        self
    }

    fn parse_error(&self, _message: Cow<'static, str>) {}

    fn get_document(&self) -> Handle {
        Handle::unnamed(0)
    }

    fn elem_name<'a>(&'a self, target: &'a Handle) -> &'a QualName {
        self.named.set(target.id);
        // `</p>` and `</br>` leave SVG and MathML first.
        let is_end_tag = || match &self.token.borrow().tag {
            Some((TagKind::EndTag, name)) => !matches!(&**name, "p" | "br"),
            _ => false,
        };
        let stand_in = self.stand_in.get().filter(|_| {
            target.is_integration_point()
                || (&*target.name.local == "annotation-xml"
                    && &*target.name.ns == "http://www.w3.org/1998/Math/MathML"
                    && is_end_tag())
        });
        stand_in
            .and_then(|index| self.stand_ins.get(index))
            .unwrap_or(&target.name)
    }

    fn create_element(
        &self,
        name: QualName,
        attributes: Vec<Attribute>,
        flags: ElementFlags,
    ) -> Handle {
        let template = flags
            .template
            .then(|| Handle::unnamed(self.create(NodeKind::Document, None)));
        let mut handle = Handle {
            id: 0,
            name,
            is_html_annotation: flags.mathml_annotation_xml_integration_point,
        };
        let element = Element {
            name: handle.name.clone(),
            is_integration_point: handle.is_integration_point(),
            attributes,
            has_end_tag: false,
            template,
        };
        if &*handle.name.local == "select" {
            self.has_select.set(true);
        }
        let id = self.create(NodeKind::Element(element), None);
        let (location, earlier) = {
            let mut token = self.token.borrow_mut();
            if token.is_tag(TagKind::StartTag, &handle.name.local) {
                (Some(token.location), token.element.replace(id))
            } else {
                (self.formatting_location(id), None)
            }
        };
        self.set_location(id, location);
        // The start tag's own element comes last; an earlier one was open formatting.
        if let Some(earlier) = earlier {
            self.set_location(earlier, self.formatting_location(earlier));
        }
        handle.id = id;
        handle
    }

    fn create_comment(&self, text: StrTendril) -> Handle {
        let location = self.token.borrow().location;
        Handle::unnamed(self.create(NodeKind::Comment(text.to_string()), Some(location)))
    }

    fn create_pi(&self, _target: StrTendril, data: StrTendril) -> Handle {
        self.create_comment(data)
    }

    fn append(&self, parent: &Handle, child: NodeOrText<Handle>) {
        self.insert(parent.id, self.child_count(parent.id), child);
    }

    fn append_based_on_parent_node(
        &self,
        element: &Handle,
        previous: &Handle,
        child: NodeOrText<Handle>,
    ) {
        if self.parent_of(element.id).is_some() {
            self.append_before_sibling(element, child);
        } else {
            self.append(previous, child);
        }
    }

    fn append_doctype_to_document(&self, _: StrTendril, _: StrTendril, _: StrTendril) {}

    fn is_mathml_annotation_xml_integration_point(&self, node: &Handle) -> bool {
        node.is_html_annotation
    }

    fn get_template_contents(&self, target: &Handle) -> Handle {
        let template = match self.nodes.borrow().get(target.id).map(|node| &node.kind) {
            Some(NodeKind::Element(element)) => element.template.clone(),
            _ => None,
        };
        template.unwrap_or_else(|| target.clone())
    }

    fn same_node(&self, left: &Handle, right: &Handle) -> bool {
        left.id == right.id
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &Handle, child: NodeOrText<Handle>) {
        if let NodeOrText::AppendNode(child) = &child {
            self.detach(child.id);
        }
        let Some(parent) = self.parent_of(sibling.id) else {
            return;
        };
        let index = self.nodes.borrow().get(parent).and_then(|parent| {
            let children = &parent.children;
            children.iter().rposition(|child| *child == sibling.id)
        });
        self.insert(parent, index.unwrap_or_default(), child);
    }

    fn add_attrs_if_missing(&self, target: &Handle, attributes: Vec<Attribute>) {
        if let Some(Node {
            kind: NodeKind::Element(element),
            ..
        }) = self.nodes.borrow_mut().get_mut(target.id)
        {
            for attribute in attributes {
                if !element
                    .attributes
                    .iter()
                    .any(|own| own.name == attribute.name)
                {
                    element.attributes.push(attribute);
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &Handle) {
        self.detach(target.id);
    }

    fn reparent_children(&self, node: &Handle, new_parent: &Handle) {
        let mut nodes = self.nodes.borrow_mut();
        let children = nodes
            .get_mut(node.id)
            .map(|node| std::mem::take(&mut node.children))
            .unwrap_or_default();
        for child in &children {
            if let Some(child) = nodes.get_mut(*child) {
                child.parent = Some(new_parent.id);
            }
        }
        forget_location_of_clone(nodes.get_mut(new_parent.id));
        if let Some(parent) = nodes.get_mut(new_parent.id) {
            parent.children.extend(children);
        }
    }

    fn allow_declarative_shadow_roots(&self, _intended_parent: &Handle) -> bool {
        false
    }
}

#[derive(Default)]
struct Traced(RefCell<Vec<usize>>);

impl Tracer for Traced {
    type Handle = Handle;

    fn trace_handle(&self, node: &Handle) {
        self.0.borrow_mut().push(node.id);
    }
}

/// Closes the elements the last token closed, given how many nodes there were before it.
/// html5ever does not report most of them, so its open elements are compared with those before.
pub fn close_elements(builder: &TreeBuilder<Handle, HtmlTree>, node_count: usize) {
    let tree = &builder.sink;
    let mut open = tree.open.borrow_mut();
    let named = tree.current(builder);
    let current = match open.first() {
        Some(root) if named == CONTEXT => *root,
        _ => named,
    };
    let created = tree.nodes.borrow().len() - node_count;
    if created == 0 || (created == 1 && open.last() == Some(&current)) {
        if let Some(index) = open.iter().rposition(|id| *id == current) {
            for id in open.drain(index + 1..) {
                tree.close(id);
            }
            return;
        }
    } else if let Some(top) = open.last().copied() {
        let mut opened = vec![current];
        while let Some(id) = opened.last().copied()
            && id >= node_count
        {
            if tree.is_directly_in(id, top) {
                open.extend(opened.into_iter().rev());
                return;
            }
            opened.extend(tree.parent_of(id));
            if opened.last() == Some(&id) {
                break;
            }
        }
    }
    let traced = Traced::default();
    builder.trace_handles(&traced);
    // The document comes first, then the open elements and then others, some of them again.
    let mut now: Vec<usize> = traced.0.into_inner().split_off(1);
    let depth = now.iter().position(|id| *id == current);
    now.truncate(depth.unwrap_or(0) + 1);
    let kept: HashSet<usize> = now.iter().copied().collect();
    for id in open.iter().filter(|id| !kept.contains(id)) {
        tree.close(*id);
    }
    *open = now;
}
