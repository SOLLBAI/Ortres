//! The part of an XML document that a format reads: names lose their prefixes, and what the
//! document never displays is left out while reading. The depth is bounded, so every walk over a
//! tree may recurse.

use std::collections::HashMap;

use ortres_provider::server_harness_memory_limit::js_number;
use ortres_shared::js_text::js_trim;

use super::output::{MAX_OUTPUT, Stop};
use super::xml::{Event, Reader, XmlError};

const MAX_NODES: usize = 200_000;
const MAX_TEXTS: usize = 1_000_000;
const MAX_DEPTH: usize = 128;

/// Parts the document never displays: the XHTML head, tracked deletions and moves, field codes,
/// phonetic guides, paragraph properties such as tab-stop definitions, drawing anchor layout
/// values and encoded field data.
const HIDDEN: [&str; 23] = [
    "head",
    "script",
    "style",
    "binary-data",
    "rPh",
    "delText",
    "moveFrom",
    "instrText",
    "delInstrText",
    "tracked-changes",
    "pPr",
    "positionH",
    "positionV",
    "sizeRelH",
    "sizeRelV",
    "fldData",
    // An OpenDocument index keeps its templates beside the generated index; only the latter is
    // content.
    "table-of-content-source",
    "illustration-index-source",
    "table-index-source",
    "object-index-source",
    "user-index-source",
    "alphabetical-index-source",
    "bibliography-source",
];

pub enum Child<'a> {
    Text(String),
    Node(Node<'a>),
}

pub struct Node<'a> {
    pub name: &'a str,
    attributes: Vec<(&'a str, String)>,
    pub children: Vec<Child<'a>>,
    /// Of an OpenDocument marker for spaces.
    pub space_count: Option<u64>,
    has_text: bool,
    has_text_choice: bool,
}

impl<'a> Node<'a> {
    fn new(name: &'a str, attributes: Vec<(&'a str, String)>) -> Self {
        Self {
            name,
            attributes,
            children: Vec::new(),
            space_count: None,
            has_text: false,
            has_text_choice: false,
        }
    }

    pub fn empty() -> Self {
        Self::new("root", Vec::new())
    }

    /// By the whole name or by the one without its prefix; the last attribute wins.
    pub fn attribute(&self, name: &str) -> Option<&str> {
        let mut attributes = self.attributes.iter().rev();
        attributes
            .find(|(key, _)| *key == name || local_name(key) == name)
            .map(|(_, value)| value.as_str())
    }

    /// With their prefixes, in the order of the document.
    pub fn attributes(&self) -> impl Iterator<Item = (&'a str, &str)> {
        let attributes = self.attributes.iter();
        attributes.map(|(name, value)| (*name, value.as_str()))
    }

    pub fn is_hidden(&self) -> bool {
        HIDDEN.contains(&self.name)
    }

    pub fn nodes(&self) -> impl DoubleEndedIterator<Item = &Node<'a>> {
        self.children.iter().filter_map(|child| match child {
            Child::Node(node) => Some(node),
            Child::Text(_) => None,
        })
    }

    pub fn first_text(&self) -> Option<&str> {
        self.children.iter().find_map(|child| match child {
            Child::Text(text) => Some(text.as_str()),
            Child::Node(_) => None,
        })
    }

    /// The nodes with one of these names below this one, but not those within another of them.
    pub fn all(&self, names: &[&str]) -> Vec<&Node<'a>> {
        let mut found = Vec::new();
        self.collect(names, &mut found);
        found
    }

    fn collect<'n>(&'n self, names: &[&str], found: &mut Vec<&'n Node<'a>>) {
        for node in self.nodes() {
            if names.contains(&node.name) {
                found.push(node);
            } else {
                node.collect(names, found);
            }
        }
    }

    pub fn first(&self, name: &str) -> Option<&Node<'a>> {
        self.first_outside(name, &[])
    }

    /// The first one that `all` gives, without a look into the nodes that `skip` names.
    pub fn first_outside(&self, name: &str, skip: &[&str]) -> Option<&Node<'a>> {
        self.nodes().find_map(|node| {
            if node.name == name {
                Some(node)
            } else if skip.contains(&node.name) {
                None
            } else {
                node.first_outside(name, skip)
            }
        })
    }

    fn has_inline_tab(&self, names: &[&str]) -> bool {
        !self.is_hidden()
            && (names.contains(&self.name) || self.nodes().any(|node| node.has_inline_tab(names)))
    }
}

fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// `Number(text)`
pub fn to_number(text: &str) -> f64 {
    let text = js_trim(text);
    let letters = |char: char| char.is_ascii_alphabetic();
    match text.trim_start_matches(['+', '-']) {
        "" if text.is_empty() => 0.0,
        // Rust also reads `inf` and `nan`.
        body if body.starts_with(letters) && body != "Infinity" => f64::NAN,
        _ => js_number(text).unwrap_or(f64::NAN),
    }
}

/// How often a cell, a row or a space counts. More than fits is as good as endless.
pub fn repeat_count(value: Option<&str>) -> Result<u64, Stop> {
    let Some(value) = value else {
        return Ok(1);
    };
    let digits = !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
    let count = value.bytes().fold(0_u64, |count, byte| {
        let digit = u64::from(byte.saturating_sub(b'0'));
        count.saturating_mul(10).saturating_add(digit)
    });
    if digits && count > 0 {
        Ok(count)
    } else {
        Err(Stop::Rejected("Invalid repeat count"))
    }
}

/// What a part gave before it ended or reached a limit.
pub struct Parsed<'a> {
    pub node: Node<'a>,
    pub truncated: bool,
}

/// Reads one XML part of a document with this extension, such as `docx`. `Stop::Rejected` stands
/// for a part that is not well-formed. A part past a node, text or depth limit gives the tree read
/// so far, marked truncated, so the text before the limit still counts.
pub fn parse<'a>(
    source: &'a str,
    extension: &str,
    entities: Option<&'a HashMap<String, String>>,
) -> Result<Parsed<'a>, Stop> {
    let mut reader = Reader::new(source, entities);
    let mut builder = Builder {
        extension,
        open_document: ["odt", "ods", "odp"].contains(&extension),
        root: Node::empty(),
        open: Vec::new(),
        nodes: 0,
        texts: 0,
    };
    loop {
        let event = match reader.next_event() {
            Ok(event) => event,
            Err(XmlError::Invalid) => return Err(Stop::Rejected("Invalid XML")),
            Err(XmlError::TooManyAttributes) => return Ok(builder.partial()),
        };
        let stopped = match event {
            Some(Event::Start { name, attributes }) => builder.start(name, attributes),
            Some(Event::Text(text)) => builder.text(text),
            Some(Event::End) => {
                builder.end();
                Ok(())
            }
            None => {
                return Ok(Parsed {
                    node: builder.root,
                    truncated: false,
                });
            }
        };
        match stopped {
            Ok(()) => {}
            Err(Stop::Truncated) => return Ok(builder.partial()),
            Err(stop) => return Err(stop),
        }
    }
}

struct Builder<'a, 'e> {
    extension: &'e str,
    open_document: bool,
    root: Node<'a>,
    open: Vec<Node<'a>>,
    nodes: usize,
    texts: usize,
}

impl<'a> Builder<'a, '_> {
    /// Closes the nodes still open and returns what the part read so far.
    fn partial(mut self) -> Parsed<'a> {
        while !self.open.is_empty() {
            self.end();
        }
        Parsed {
            node: self.root,
            truncated: true,
        }
    }

    fn start(&mut self, name: &'a str, attributes: Vec<(&'a str, String)>) -> Result<(), Stop> {
        self.nodes += 1;
        if self.nodes > MAX_NODES || self.open.len() >= MAX_DEPTH {
            return Err(Stop::Truncated);
        }
        let mut node = Node::new(local_name(name), attributes);
        if self.open_document && node.name == "s" {
            node.space_count = Some(repeat_count(node.attribute("c"))?);
        }
        self.open.push(node);
        Ok(())
    }

    fn text(&mut self, text: String) -> Result<(), Stop> {
        self.texts += 1;
        if self.texts > MAX_TEXTS {
            return Err(Stop::Truncated);
        }
        let node = self.open.last_mut().unwrap_or(&mut self.root);
        node.has_text |= !js_trim(&text).is_empty();
        node.children.push(Child::Text(text));
        Ok(())
    }

    fn end(&mut self) {
        let Some(mut node) = self.open.pop() else {
            return;
        };
        if self.open_document && ["p", "h"].contains(&node.name) {
            collapse_whitespace(&mut node);
        }
        let in_notes = node.name == "page-thumbnail"
            && self.open.iter().any(|ancestor| ancestor.name == "notes");
        let parent = self.open.last_mut().unwrap_or(&mut self.root);
        let removed = match (self.extension, node.name) {
            ("docx", "del") => true,
            ("docx", "r") => is_vanished(&node),
            ("odt" | "ods" | "odp", "annotation") => parent.name != "semantics",
            ("odp", _) => in_notes,
            _ => false,
        };
        if removed {
            return;
        }
        if node.name == "Fallback" {
            // Markup-compatibility fallbacks repeat their mc:Choice content, e.g. Word text boxes.
            // Keep one when no Choice carries text, such as a chart with a VML caption.
            if parent.has_text_choice {
                return;
            }
            if node.has_text || node.has_inline_tab(&["tab", "ptab"]) {
                parent.children.retain(|child| match child {
                    Child::Node(node) => node.name != "Choice" || !node.has_inline_tab(&["ptab"]),
                    Child::Text(_) => true,
                });
            }
        }
        if !node.is_hidden() && (node.has_text || node.name == "noBreakHyphen") {
            parent.has_text = true;
            parent.has_text_choice |= node.name == "Choice";
        }
        parent.children.push(Child::Node(node));
    }
}

/// Whether a Word run is hidden text.
fn is_vanished(run: &Node) -> bool {
    let mut properties = run.nodes().filter(|node| node.name == "rPr");
    properties.any(|properties| {
        properties.nodes().any(|property| {
            let value = property.attribute("val").unwrap_or("1");
            property.name == "vanish" && ["true", "1", "on"].contains(&value)
        })
    })
}

/// ODF 1.3 Part 3 §6.1.2: paragraph character data turns TAB, CR and LF into spaces, collapses
/// space runs and trims the ends; only `<text:s>`, `<text:tab>` and `<text:line-break>` keep
/// literal ones.
fn collapse_whitespace(paragraph: &mut Node) {
    let mut last = None;
    if collapse_below(paragraph, true, &mut last)
        && let Some(last) = last
    {
        last.pop();
    }
}

/// Gives whether the text so far ends in a space, and in `last` the text that holds it.
fn collapse_below<'n>(
    node: &'n mut Node<'_>,
    mut after_space: bool,
    last: &mut Option<&'n mut String>,
) -> bool {
    for child in &mut node.children {
        match child {
            Child::Text(text) => {
                let mut value = String::with_capacity(text.len());
                for char in text.chars() {
                    let space = matches!(char, ' ' | '\t' | '\r' | '\n');
                    if !space {
                        value.push(char);
                    } else if !after_space {
                        value.push(' ');
                    }
                    after_space = space;
                }
                *text = value;
                if !text.is_empty() {
                    *last = Some(text);
                }
            }
            Child::Node(node) if node.is_hidden() => {}
            Child::Node(node)
                if node.space_count.is_some()
                    || ["tab", "line-break", "p", "h"].contains(&node.name) =>
            {
                after_space = false;
                *last = None;
            }
            Child::Node(node) => after_space = collapse_below(node, after_space, last),
        }
    }
    after_space
}

/// What `odfValue` gives: the value of an OpenDocument cell without a text.
pub fn cell_value(cell: &Node) -> String {
    if cell.attributes.is_empty() {
        return String::new();
    }
    let attribute = |name: &str| {
        let value = cell.attribute(&format!("office:{name}"));
        value.or_else(|| cell.attribute(name)).unwrap_or_default()
    };
    let value = || attribute("value");
    let blank = || js_trim(value()).is_empty();
    match attribute("value-type") {
        "void" => String::new(),
        "string" => attribute("string-value").to_owned(),
        "boolean" => attribute("boolean-value").to_owned(),
        "date" => attribute("date-value").to_owned(),
        "time" => attribute("time-value").to_owned(),
        "currency" | "percentage" if blank() => String::new(),
        "currency" => js_trim(&format!("{} {}", value(), attribute("currency"))).to_owned(),
        "percentage" => format!("{} [ODF value-type=percentage]", value()),
        _ => value().to_owned(),
    }
}

pub fn has_cell_text(cell: &Node) -> bool {
    if cell.name == "covered-table-cell" {
        return false;
    }
    if !js_trim(&cell_value(cell)).is_empty() || cell.name == "noBreakHyphen" {
        return true;
    }
    // Space markers can have enormous repeat counts; emptiness never requires expanding them.
    if cell.is_hidden() || cell.space_count.is_some() {
        return false;
    }
    cell.children.iter().any(|child| match child {
        Child::Text(text) => !js_trim(text).is_empty(),
        Child::Node(node) => has_cell_text(node),
    })
}

/// The spaces of an OpenDocument marker, as many as fit.
pub fn spaces(count: u64) -> impl Iterator<Item = u16> {
    let count = usize::try_from(count).unwrap_or(usize::MAX);
    std::iter::repeat_n(u16::from(b' '), count.min(MAX_OUTPUT))
}
