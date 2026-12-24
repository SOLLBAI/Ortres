//! `remark-rehype` 11.1.2 with `allowDangerousHtml`: `mdast-util-to-hast` 13.2.1 without its
//! other options.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::MarkdownAstNode;
use crate::js_text::is_js_space;
use crate::markdown_hast::MarkdownImageHastNode;

type Hast = MarkdownImageHastNode;

const CLOBBER_PREFIX: &str = "user-content-";

fn text(value: impl Into<String>) -> Hast {
    Hast {
        node_type: Some("text".to_owned()),
        value: Some(value.into()),
        ..Hast::default()
    }
}

fn element(tag_name: impl Into<String>, properties: Value, children: Vec<Hast>) -> Hast {
    Hast {
        node_type: Some("element".to_owned()),
        tag_name: Some(tag_name.into()),
        properties: Some(match properties {
            Value::Object(properties) => properties,
            _ => Map::new(),
        }),
        children: Some(children),
        ..Hast::default()
    }
}

fn is_element(node: &Hast, tag_name: &str) -> bool {
    is_type(node, "element") && node.tag_name.as_deref() == Some(tag_name)
}

fn is_type(node: &Hast, node_type: &str) -> bool {
    node.node_type.as_deref() == Some(node_type)
}

/// `normalizeUri` of micromark-util-sanitize-uri.
fn normalize_uri(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut result = String::with_capacity(value.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let is_encoded = byte == b'%'
            && matches!(
                bytes.get(index + 1..index + 3),
                Some([first, second]) if first.is_ascii_alphanumeric() && second.is_ascii_alphanumeric()
            );
        if is_encoded {
            result.push_str(&value[index..index + 3]);
            index += 3;
            continue;
        }
        if matches!(byte, b'!' | b'#' | b'$' | b'&'..=b';' | b'=' | b'?'..=b'Z' | b'_' | b'a'..=b'z' | b'~')
        {
            result.push(char::from(byte));
        } else {
            result.push_str(&format!("%{byte:02X}"));
        }
        index += 1;
    }
    result
}

const BLANKS: [char; 2] = [' ', '\t'];

/// `trim-lines`: drops the spaces and tabs around each line ending.
fn trim_lines(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut rest = value;
    let mut is_first = true;
    loop {
        let ending = rest.find(['\r', '\n']);
        let mut line = &rest[..ending.unwrap_or(rest.len())];
        if !is_first {
            line = line.trim_start_matches(BLANKS);
        }
        if ending.is_some() {
            line = line.trim_end_matches(BLANKS);
        }
        result.push_str(line);
        let Some(at) = ending else {
            return result;
        };
        let length = if rest[at..].starts_with("\r\n") { 2 } else { 1 };
        result.push_str(&rest[at..at + length]);
        rest = &rest[at + length..];
        is_first = false;
    }
}

fn trim_start_of_text(node: &mut Hast) {
    if is_type(node, "text")
        && let Some(value) = &mut node.value
    {
        *value = value.trim_start_matches(BLANKS).to_owned();
    }
}

fn wrap(nodes: Vec<Hast>, loose: bool) -> Vec<Hast> {
    let mut result = Vec::with_capacity(nodes.len() * 2 + 1);
    let has_nodes = !nodes.is_empty();
    if loose {
        result.push(text("\n"));
    }
    for (index, node) in nodes.into_iter().enumerate() {
        if index > 0 {
            result.push(text("\n"));
        }
        result.push(node);
    }
    if loose && has_nodes {
        result.push(text("\n"));
    }
    result
}

fn position_of(node: &MarkdownAstNode) -> Option<Value> {
    node.position
        .as_ref()
        .and_then(|position| serde_json::to_value(position).ok())
}

fn patch(from: &MarkdownAstNode, to: &mut Hast) {
    if let Some(position) = position_of(from) {
        to.position = Some(position);
    }
}

fn apply_data(from: &MarkdownAstNode, mut to: Hast) -> Hast {
    let Some(data) = from.rest.get("data") else {
        return to;
    };
    if let Some(name) = data.get("hName").and_then(Value::as_str) {
        if is_type(&to, "element") {
            to.tag_name = Some(name.to_owned());
        } else {
            let children = to.children.take().unwrap_or_else(|| vec![to]);
            to = element(name, Value::Null, children);
        }
    }
    if is_type(&to, "element")
        && let Some(Value::Object(properties)) = data.get("hProperties")
    {
        to.properties
            .get_or_insert_default()
            .extend(properties.clone());
    }
    if to.children.is_some()
        && let Some(children) = data.get("hChildren")
        && let Ok(Some(children)) = serde_json::from_value::<Option<Vec<Hast>>>(children.clone())
    {
        to.children = Some(children);
    }
    to
}

fn finish(from: &MarkdownAstNode, mut to: Hast) -> Hast {
    patch(from, &mut to);
    apply_data(from, to)
}

fn children_of(node: &MarkdownAstNode) -> &[MarkdownAstNode] {
    node.children.as_deref().unwrap_or_default()
}

fn field<'a>(node: &'a MarkdownAstNode, key: &str) -> Option<&'a str> {
    node.rest.get(key).and_then(Value::as_str)
}

fn identifier(node: &MarkdownAstNode) -> String {
    field(node, "identifier").unwrap_or_default().to_uppercase()
}

fn is_list_item_loose(node: &MarkdownAstNode) -> bool {
    node.rest
        .get("spread")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| children_of(node).len() > 1)
}

fn is_list_loose(node: &MarkdownAstNode) -> bool {
    node.node_type == "list"
        && (node.rest.get("spread").and_then(Value::as_bool) == Some(true)
            || children_of(node).iter().any(is_list_item_loose))
}

/// What one mdast node becomes. Only a lone node loses the blanks after a line break.
enum Converted {
    Nothing,
    One(Box<Hast>),
    Many(Vec<Hast>),
}

#[derive(Default)]
struct State<'a> {
    definitions: HashMap<String, &'a MarkdownAstNode>,
    footnotes: HashMap<String, &'a MarkdownAstNode>,
    footnote_order: Vec<String>,
    footnote_counts: HashMap<String, usize>,
}

impl<'a> State<'a> {
    fn collect_definitions(&mut self, node: &'a MarkdownAstNode) {
        let map = match node.node_type.as_str() {
            "definition" => Some(&mut self.definitions),
            "footnoteDefinition" => Some(&mut self.footnotes),
            _ => None,
        };
        if let Some(map) = map {
            map.entry(identifier(node)).or_insert(node);
        }
        for child in children_of(node) {
            self.collect_definitions(child);
        }
    }

    fn all(&mut self, parent: &MarkdownAstNode) -> Vec<Hast> {
        let nodes = children_of(parent);
        let mut values = Vec::with_capacity(nodes.len());
        for (index, node) in nodes.iter().enumerate() {
            match self.one(node, Some(parent), index) {
                Converted::Nothing => {}
                Converted::One(mut result) => {
                    if index > 0 && nodes[index - 1].node_type == "break" {
                        trim_start_of_text(&mut result);
                        if is_type(&result, "element")
                            && let Some([head, ..]) = result.children.as_deref_mut()
                        {
                            trim_start_of_text(head);
                        }
                    }
                    values.push(*result);
                }
                Converted::Many(results) => values.extend(results),
            }
        }
        values
    }

    fn container(&mut self, node: &MarkdownAstNode, tag_name: &str) -> Converted {
        let children = self.all(node);
        Converted::One(Box::new(finish(
            node,
            element(tag_name, Value::Null, children),
        )))
    }

    fn one(
        &mut self,
        node: &MarkdownAstNode,
        parent: Option<&MarkdownAstNode>,
        index: usize,
    ) -> Converted {
        let value = node.value.as_deref().unwrap_or_default();
        let result = match node.node_type.as_str() {
            "definition" | "footnoteDefinition" | "toml" | "yaml" => return Converted::Nothing,
            "root" => Hast {
                node_type: Some("root".to_owned()),
                children: Some(wrap(self.all(node), false)),
                ..Hast::default()
            },
            "paragraph" => return self.container(node, "p"),
            "emphasis" => return self.container(node, "em"),
            "strong" => return self.container(node, "strong"),
            "delete" => return self.container(node, "del"),
            "tableCell" => return self.container(node, "td"),
            "heading" => {
                let depth = node.rest.get("depth").and_then(Value::as_u64).unwrap_or(1);
                return self.container(node, &format!("h{depth}"));
            }
            "blockquote" => element("blockquote", Value::Null, wrap(self.all(node), true)),
            "text" => text(trim_lines(value)),
            "html" => Hast {
                node_type: Some("raw".to_owned()),
                value: Some(value.to_owned()),
                ..Hast::default()
            },
            "thematicBreak" => element("hr", Value::Null, vec![]),
            "break" => {
                let line_break = finish(node, element("br", Value::Null, vec![]));
                return Converted::Many(vec![line_break, text("\n")]);
            }
            "inlineCode" => {
                let mut content = text(value.replace("\r\n", " ").replace(['\r', '\n'], " "));
                patch(node, &mut content);
                element("code", Value::Null, vec![content])
            }
            "code" => return Converted::One(Box::new(code(node, value))),
            "link" | "image" => {
                let destination = node.url.as_deref();
                return Converted::One(Box::new(self.resource(node, destination, node)));
            }
            "linkReference" | "imageReference" => {
                return match self.definitions.get(&identifier(node)).copied() {
                    Some(definition) => Converted::One(Box::new(self.resource(
                        node,
                        definition.url.as_deref(),
                        definition,
                    ))),
                    None => Converted::Many(self.revert(node)),
                };
            }
            "footnoteReference" => self.footnote_reference(node),
            "list" => self.list(node),
            "listItem" => self.list_item(node, parent),
            "table" => self.table(node),
            "tableRow" => self.table_row(node, parent, index),
            _ => self.unknown(node),
        };
        Converted::One(Box::new(finish(node, result)))
    }

    /// A link or an image; `titled` is the node that carries its title.
    fn resource(
        &mut self,
        node: &MarkdownAstNode,
        url: Option<&str>,
        titled: &MarkdownAstNode,
    ) -> Hast {
        let url = normalize_uri(url.unwrap_or_default());
        let is_image = node.node_type.starts_with("image");
        let mut result = if is_image {
            let mut image = element("img", json!({ "src": url }), vec![]);
            if let Some(alt) = field(node, "alt") {
                image
                    .properties
                    .get_or_insert_default()
                    .insert("alt".to_owned(), alt.into());
            }
            image
        } else {
            element("a", json!({ "href": url }), vec![])
        };
        if let Some(title) = field(titled, "title") {
            result
                .properties
                .get_or_insert_default()
                .insert("title".to_owned(), title.into());
        }
        if !is_image {
            result.children = Some(self.all(node));
        }
        finish(node, result)
    }

    /// The source of a reference nothing defines.
    fn revert(&mut self, node: &MarkdownAstNode) -> Vec<Hast> {
        let suffix = match field(node, "referenceType") {
            Some("collapsed") => "][]".to_owned(),
            Some("full") => {
                let label = field(node, "label").filter(|label| !label.is_empty());
                let label = label.or_else(|| field(node, "identifier"));
                format!("][{}]", label.unwrap_or_default())
            }
            _ => "]".to_owned(),
        };
        if node.node_type == "imageReference" {
            let alt = field(node, "alt").unwrap_or_default();
            return vec![text(format!("![{alt}{suffix}"))];
        }
        let mut contents = self.all(node);
        match contents.first_mut() {
            Some(head) if is_type(head, "text") => {
                head.value.get_or_insert_default().insert(0, '[');
            }
            _ => contents.insert(0, text("[")),
        }
        match contents.last_mut() {
            Some(tail) if is_type(tail, "text") => {
                tail.value.get_or_insert_default().push_str(&suffix);
            }
            _ => contents.push(text(suffix)),
        }
        contents
    }

    fn footnote_reference(&mut self, node: &MarkdownAstNode) -> Hast {
        let id = identifier(node);
        let safe_id = normalize_uri(&id.to_lowercase());
        let count = self.footnote_counts.entry(id.clone()).or_insert(0);
        *count += 1;
        let again = if *count > 1 {
            format!("-{count}")
        } else {
            self.footnote_order.push(id.clone());
            String::new()
        };
        let counter = self
            .footnote_order
            .iter()
            .position(|other| *other == id)
            .map_or(0, |index| index + 1);
        let mut link = element(
            "a",
            json!({
                "href": format!("#{CLOBBER_PREFIX}fn-{safe_id}"),
                "id": format!("{CLOBBER_PREFIX}fnref-{safe_id}{again}"),
                "dataFootnoteRef": true,
                "ariaDescribedBy": ["footnote-label"],
            }),
            vec![text(counter.to_string())],
        );
        patch(node, &mut link);
        element("sup", Value::Null, vec![link])
    }

    fn list(&mut self, node: &MarkdownAstNode) -> Hast {
        let results = self.all(node);
        let mut properties = Map::new();
        if let Some(start) = node.rest.get("start").filter(|start| start.is_number())
            && start.as_f64() != Some(1.0)
        {
            properties.insert("start".to_owned(), start.clone());
        }
        let is_task = |item: &Hast| {
            is_element(item, "li")
                && item
                    .properties
                    .as_ref()
                    .and_then(|properties| properties.get("className")?.as_array())
                    .is_some_and(|names| names.iter().any(|name| name == "task-list-item"))
        };
        if results.iter().any(is_task) {
            properties.insert("className".to_owned(), json!(["contains-task-list"]));
        }
        let is_ordered = node.rest.get("ordered").and_then(Value::as_bool) == Some(true);
        element(
            if is_ordered { "ol" } else { "ul" },
            Value::Object(properties),
            wrap(results, true),
        )
    }

    fn list_item(&mut self, node: &MarkdownAstNode, parent: Option<&MarkdownAstNode>) -> Hast {
        let mut results = self.all(node);
        let loose = parent.map_or_else(|| is_list_item_loose(node), is_list_loose);
        let mut properties = Value::Null;
        if let Some(checked) = node.rest.get("checked").and_then(Value::as_bool) {
            if !results.first().is_some_and(|head| is_element(head, "p")) {
                results.insert(0, element("p", Value::Null, vec![]));
            }
            let checkbox = json!({ "type": "checkbox", "checked": checked, "disabled": true });
            let content = results[0].children.get_or_insert_default();
            if !content.is_empty() {
                content.insert(0, text(" "));
            }
            content.insert(0, element("input", checkbox, vec![]));
            properties = json!({ "className": ["task-list-item"] });
        }
        let ends_line = results
            .last()
            .is_some_and(|tail| loose || !is_element(tail, "p"));
        let mut children = Vec::with_capacity(results.len() * 2 + 1);
        for (index, child) in results.into_iter().enumerate() {
            let is_paragraph = is_element(&child, "p");
            if loose || index != 0 || !is_paragraph {
                children.push(text("\n"));
            }
            if is_paragraph && !loose {
                children.extend(child.children.unwrap_or_default());
            } else {
                children.push(child);
            }
        }
        if ends_line {
            children.push(text("\n"));
        }
        element("li", properties, children)
    }

    fn table(&mut self, node: &MarkdownAstNode) -> Hast {
        let mut rows = self.all(node).into_iter();
        let mut content = Vec::new();
        let sources = children_of(node);
        if let Some(first) = rows.next() {
            let mut head = element("thead", Value::Null, wrap(vec![first], true));
            if let Some(source) = sources.first() {
                patch(source, &mut head);
            }
            content.push(head);
        }
        let rows: Vec<Hast> = rows.collect();
        if !rows.is_empty() {
            let mut body = element("tbody", Value::Null, wrap(rows, true));
            let start = sources.get(1).and_then(|row| row.position.as_ref());
            let end = sources.last().and_then(|row| row.position.as_ref());
            if let (Some(start), Some(end)) = (start, end) {
                body.position = Some(json!({ "start": start.start, "end": end.end }));
            }
            content.push(body);
        }
        element("table", Value::Null, wrap(content, true))
    }

    fn table_row(
        &mut self,
        node: &MarkdownAstNode,
        parent: Option<&MarkdownAstNode>,
        index: usize,
    ) -> Hast {
        let tag_name = if parent.is_some() && index == 0 {
            "th"
        } else {
            "td"
        };
        let align = parent
            .filter(|parent| parent.node_type == "table")
            .and_then(|parent| parent.rest.get("align")?.as_array());
        let sources = children_of(node);
        let length = align.map_or(sources.len(), Vec::len);
        let mut cells = Vec::with_capacity(length);
        for column in 0..length {
            let alignment = align
                .and_then(|align| align.get(column)?.as_str())
                .map_or(Value::Null, |align| json!({ "align": align }));
            let mut cell = element(tag_name, alignment, vec![]);
            if let Some(source) = sources.get(column) {
                cell.children = Some(self.all(source));
                cell = finish(source, cell);
            }
            cells.push(cell);
        }
        element("tr", Value::Null, wrap(cells, true))
    }

    fn unknown(&mut self, node: &MarkdownAstNode) -> Hast {
        let has = |key: &str| {
            node.rest
                .get("data")
                .is_some_and(|data| data.get(key).is_some())
        };
        match &node.value {
            Some(value) if !has("hProperties") && !has("hChildren") => text(value.as_str()),
            _ => element("div", Value::Null, self.all(node)),
        }
    }

    /// The section after the document with the footnotes it calls.
    fn footer(&mut self) -> Option<Hast> {
        let mut items = Vec::new();
        let mut index = 0;
        // A footnote may call others, which joins them to the end.
        while let Some(id) = self.footnote_order.get(index).cloned() {
            index += 1;
            let Some(definition) = self.footnotes.get(&id).copied() else {
                continue;
            };
            let mut content = self.all(definition);
            let safe_id = normalize_uri(&id.to_lowercase());
            let count = self.footnote_counts.get(&id).copied().unwrap_or(0);
            let mut back_references = Vec::new();
            for call in 1..=count {
                if call > 1 {
                    back_references.push(text(" "));
                }
                back_references.push(back_reference(&safe_id, index, call));
            }
            match content.last_mut() {
                Some(tail) if is_element(tail, "p") => {
                    let children = tail.children.get_or_insert_default();
                    match children.last_mut() {
                        Some(last) if is_type(last, "text") => {
                            last.value.get_or_insert_default().push(' ');
                        }
                        _ => children.push(text(" ")),
                    }
                    children.extend(back_references);
                }
                _ => content.extend(back_references),
            }
            let mut item = element(
                "li",
                json!({ "id": format!("{CLOBBER_PREFIX}fn-{safe_id}") }),
                wrap(content, true),
            );
            patch(definition, &mut item);
            items.push(item);
        }
        if items.is_empty() {
            return None;
        }
        let label = json!({ "className": ["sr-only"], "id": "footnote-label" });
        Some(element(
            "section",
            json!({ "dataFootnotes": true, "className": ["footnotes"] }),
            vec![
                element("h2", label, vec![text("Footnotes")]),
                text("\n"),
                element("ol", Value::Null, wrap(items, true)),
                text("\n"),
            ],
        ))
    }
}

/// The link from footnote number `footnote` back to its `call`th call.
fn back_reference(safe_id: &str, footnote: usize, call: usize) -> Hast {
    let mut children = vec![text("↩")];
    let mut again = String::new();
    if call > 1 {
        again = format!("-{call}");
        children.push(element("sup", Value::Null, vec![text(call.to_string())]));
    }
    element(
        "a",
        json!({
            "href": format!("#{CLOBBER_PREFIX}fnref-{safe_id}{again}"),
            "dataFootnoteBackref": "",
            "ariaLabel": format!("Back to reference {footnote}{again}"),
            "className": ["data-footnote-backref"],
        }),
        children,
    )
}

fn code(node: &MarkdownAstNode, value: &str) -> Hast {
    let content = if value.is_empty() {
        String::new()
    } else {
        format!("{value}\n")
    };
    let properties = field(node, "lang")
        .filter(|lang| !lang.is_empty())
        .and_then(|lang| lang.split(is_js_space).next())
        .map_or(
            Value::Null,
            |language| json!({ "className": [format!("language-{language}")] }),
        );
    let mut inner = element("code", properties, vec![text(content)]);
    if let Some(meta) = field(node, "meta").filter(|meta| !meta.is_empty()) {
        inner.data = Some(Map::from_iter([("meta".to_owned(), meta.into())]));
    }
    let mut outer = element("pre", Value::Null, vec![finish(node, inner)]);
    patch(node, &mut outer);
    outer
}

/// `remarkRehype` with `{ allowDangerousHtml: true }`.
pub fn remark_rehype(tree: &MarkdownAstNode) -> MarkdownImageHastNode {
    let mut state = State::default();
    state.collect_definitions(tree);
    let mut result = match state.one(tree, None, 0) {
        Converted::One(node) => *node,
        Converted::Nothing => wrapped_root(vec![]),
        Converted::Many(nodes) => wrapped_root(nodes),
    };
    if let Some(footer) = state.footer() {
        result
            .children
            .get_or_insert_default()
            .extend([text("\n"), footer]);
    }
    result
}

fn wrapped_root(children: Vec<Hast>) -> Hast {
    Hast {
        node_type: Some("root".to_owned()),
        children: Some(children),
        ..Hast::default()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Trees that `remark-rehype` 11.1.2 made from the trees of `CHAT_MARKDOWN_REMARK_PLUGINS`.
    #[test]
    fn builds_the_html_trees_the_javascript_builds() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/markdown/hast.json"
        );
        let cases: Vec<Value> =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert!(cases.len() > 20);
        for case in &cases {
            let tree: MarkdownAstNode = serde_json::from_value(case["mdast"].clone()).unwrap();
            let actual = serde_json::to_value(remark_rehype(&tree)).unwrap();
            assert_eq!(actual, case["hast"], "{}", case["markdown"]);
        }
    }
}
