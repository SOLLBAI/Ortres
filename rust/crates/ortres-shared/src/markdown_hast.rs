#![allow(dead_code)]

//! Port of `packages/shared/src/markdownHast.ts`, with the parts of `hast-util-sanitize` 5.0.2
//! (`defaultSchema` and `sanitize`) that its schema uses.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;

use crate::codex_artifact_templates::CODEX_ARTIFACT_TEMPLATE_HAST_PROPERTIES;
use crate::codex_file_citations::safe_decode_uri_component;
use crate::js_json::number_text;
use crate::js_text::{is_js_space, js_trim};
use crate::thread_links::THREAD_LINK_PROTOCOL;

/// One HAST node: a root, element, text, comment, doctype or raw HTML node.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkdownImageHastNode {
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub node_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub properties: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<MarkdownImageHastNode>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<Value>,
}

impl MarkdownImageHastNode {
    fn is_element(&self) -> bool {
        self.node_type.as_deref() == Some("element")
    }

    fn is_tag(&self, name: &str) -> bool {
        self.tag_name.as_deref() == Some(name)
    }

    fn property(&self, key: &str) -> Option<&Value> {
        self.properties.as_ref()?.get(key)
    }

    fn set_property(&mut self, key: &str, value: Value) {
        self.properties
            .get_or_insert_default()
            .insert(key.to_owned(), value);
    }
}

fn is_meaningful_hast_child(child: &MarkdownImageHastNode) -> bool {
    !(child.node_type.as_deref() == Some("text")
        && child
            .value
            .as_deref()
            .is_some_and(|value| js_trim(value).is_empty()))
}

const STANDALONE_IMAGE_BLOCKS: [&str; 8] = [
    "p",
    "div",
    "li",
    "td",
    "th",
    "figure",
    "center",
    "blockquote",
];

fn sole_image_descendant(node: &mut MarkdownImageHastNode) -> Option<&mut MarkdownImageHastNode> {
    let mut children = node
        .children
        .as_mut()?
        .iter_mut()
        .filter(|child| is_meaningful_hast_child(child));
    let only = children.next()?;
    if children.next().is_some() || !only.is_element() {
        return None;
    }
    match only.tag_name.as_deref() {
        Some("img") => Some(only),
        Some("a" | "strong" | "em") => sole_image_descendant(only),
        _ => None,
    }
}

fn mark_standalone_images(node: &mut MarkdownImageHastNode) {
    let is_block = node.node_type.as_deref() == Some("root")
        || node
            .tag_name
            .as_deref()
            .is_some_and(|name| STANDALONE_IMAGE_BLOCKS.contains(&name));
    if is_block && let Some(image) = sole_image_descendant(node) {
        image.set_property("dataStandalone", Value::Bool(true));
    }
    for child in node.children.iter_mut().flatten() {
        if child.is_element() {
            mark_standalone_images(child);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorScheme {
    Dark,
    Light,
}

/// `COLOR_SCHEME_MEDIA`: `/^\(\s*prefers-color-scheme\s*:\s*(dark|light)\s*\)$/i`.
fn color_scheme_media(media: &str) -> Option<ColorScheme> {
    let (feature, scheme) = media
        .strip_prefix('(')?
        .strip_suffix(')')?
        .split_once(':')?;
    if !js_trim(feature).eq_ignore_ascii_case("prefers-color-scheme") {
        return None;
    }
    let scheme = js_trim(scheme);
    if scheme.eq_ignore_ascii_case("dark") {
        Some(ColorScheme::Dark)
    } else if scheme.eq_ignore_ascii_case("light") {
        Some(ColorScheme::Light)
    } else {
        None
    }
}

/// `isWindowsDrivePathHref` of `markdownLinks.ts`.
fn is_windows_drive_path_href(href: &str) -> bool {
    matches!(
        safe_decode_uri_component(href).as_bytes(),
        [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic()
    )
}

/// The renderer resolves an `<img>`'s `src` (workspace files, host media) but never a `<source>`'s
/// `srcset`, which would load unresolved whenever its media matched. A color-scheme source moves
/// onto the `<img>` for the renderer to pick by theme; every source is then dropped.
fn move_color_scheme_sources_to_image(picture: &mut MarkdownImageHastNode) {
    let Some(children) = picture.children.as_mut() else {
        return;
    };
    let mut found = Vec::new();
    for source in children.iter().filter(|child| child.is_tag("source")) {
        let Some(scheme) = source
            .property("media")
            .and_then(Value::as_str)
            .and_then(color_scheme_media)
        else {
            continue;
        };
        let candidate = match source.property("srcSet") {
            Some(Value::Array(candidates)) => candidates.first(),
            candidate => candidate,
        };
        // A candidate's URL runs to the first space (a descriptor such as `2x` may follow).
        let url = candidate
            .and_then(Value::as_str)
            .and_then(|candidate| js_trim(candidate).split(is_js_space).next())
            .unwrap_or_default()
            .trim_end_matches(',');
        if url.is_empty() {
            continue;
        }
        let key = match scheme {
            ColorScheme::Dark => "dataDarkSrc",
            ColorScheme::Light => "dataLightSrc",
        };
        // The sanitizer reads a drive letter as a protocol; as a file URL it resolves to the same path.
        let value = if is_windows_drive_path_href(url) {
            format!("file:///{}", url.replace('\\', "/"))
        } else {
            url.to_owned()
        };
        found.push((key, value));
    }
    if let Some(image) = children.iter_mut().find(|child| child.is_tag("img")) {
        for (key, value) in found {
            // As in a browser, the first source that matches a scheme is the one shown.
            if image.property(key).is_none() {
                image.set_property(key, Value::String(value));
            }
        }
    }
    children.retain(|child| !child.is_tag("source"));
}

pub fn rehype_preserve_image_source_meta(tree: &mut MarkdownImageHastNode) {
    fn visit(node: &mut MarkdownImageHastNode) {
        if node.is_element() && node.is_tag("picture") {
            move_color_scheme_sources_to_image(node);
        }
        if node.is_element() && node.is_tag("img") {
            let string = |key: &str| {
                node.property(key)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            };
            let src = string("src").filter(|src| is_windows_drive_path_href(src));
            let title = string("title");
            if let Some(src) = src {
                node.set_property("dataLocalSrc", Value::String(src));
            }
            if let Some(title) = title {
                node.set_property("dataMarkdownTitle", Value::String(title));
            }
        }
        node.children.iter_mut().flatten().for_each(visit);
    }

    visit(tree);
    mark_standalone_images(tree);
}

const IMAGE_SRC_PROTOCOLS: [&str; 4] = ["http", "https", "file", "t3-context"];

/// `LOCAL_FILE_LINK_SCHEMES` of `packages/contracts/src/editor.ts`: the `goto` editors with a
/// `remoteScheme`.
const LOCAL_FILE_LINK_SCHEMES: [&str; 4] = ["cursor", "vscode", "vscode-insiders", "vscodium"];

/// `isLocalEditorFileUrl` of `packages/contracts/src/editor.ts`.
fn is_local_editor_file_url(url: &Url) -> bool {
    LOCAL_FILE_LINK_SCHEMES.contains(&url.scheme())
        && url.host_str() == Some("file")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none_or(str::is_empty)
        && url.path().len() > 1
}

/// The sanitizer compares schemes case-sensitively, so lowercase accepted editor links first.
fn normalize_local_editor_href(href: &str) -> String {
    match Url::parse(href) {
        Ok(url) if is_local_editor_file_url(&url) => url.into(),
        // Anything else, relative URLs included, is the sanitizer's to decide.
        _ => href.to_owned(),
    }
}

pub fn rehype_normalize_local_editor_links(tree: &mut MarkdownImageHastNode) {
    if tree.is_element()
        && tree.is_tag("a")
        && let Some(href) = tree.property("href").and_then(Value::as_str)
    {
        let normalized = normalize_local_editor_href(href);
        if normalized != href {
            tree.set_property("href", Value::String(normalized));
        }
    }
    tree.children
        .iter_mut()
        .flatten()
        .for_each(rehype_normalize_local_editor_links);
}

#[derive(Debug, Clone, PartialEq)]
pub enum AllowedPropertyValue {
    Value(Value),
    /// `/^language-./`
    Language,
}

/// `PropertyDefinition` of `hast-util-sanitize`.
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyDefinition {
    Any(&'static str),
    OneOf(&'static str, Vec<AllowedPropertyValue>),
}

impl PropertyDefinition {
    fn name(&self) -> &'static str {
        match self {
            Self::Any(name) | Self::OneOf(name, _) => name,
        }
    }
}

/// `Schema` of `hast-util-sanitize`. Comments and doctypes are never allowed.
#[derive(Debug, Clone, PartialEq)]
pub struct SanitizeSchema {
    pub ancestors: Vec<(&'static str, Vec<&'static str>)>,
    /// `*` holds the attributes every element may have.
    pub attributes: Vec<(&'static str, Vec<PropertyDefinition>)>,
    pub clobber: Vec<&'static str>,
    pub clobber_prefix: &'static str,
    pub protocols: Vec<(&'static str, Vec<&'static str>)>,
    pub required: Vec<(&'static str, Vec<(&'static str, Value)>)>,
    pub strip: Vec<&'static str>,
    pub tag_names: Vec<&'static str>,
}

fn entry<'a, T>(entries: &'a [(&'static str, Vec<T>)], key: &str) -> Option<&'a [T]> {
    entries
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, values)| values.as_slice())
}

fn any(names: &[&'static str]) -> Vec<PropertyDefinition> {
    names.iter().copied().map(PropertyDefinition::Any).collect()
}

fn one_of(name: &'static str, value: Value) -> PropertyDefinition {
    PropertyDefinition::OneOf(name, vec![AllowedPropertyValue::Value(value)])
}

const ARIA: [&str; 3] = ["ariaDescribedBy", "ariaLabel", "ariaLabelledBy"];

/// `defaultSchema.attributes["*"]` without `title`.
const COMMON_ATTRIBUTES: [&str; 62] = [
    "abbr",
    "accept",
    "acceptCharset",
    "accessKey",
    "action",
    "align",
    "alt",
    "axis",
    "border",
    "cellPadding",
    "cellSpacing",
    "char",
    "charOff",
    "charSet",
    "checked",
    "clear",
    "colSpan",
    "color",
    "cols",
    "compact",
    "coords",
    "dateTime",
    "dir",
    "encType",
    "frame",
    "hSpace",
    "headers",
    "height",
    "hrefLang",
    "htmlFor",
    "id",
    "isMap",
    "itemProp",
    "label",
    "lang",
    "maxLength",
    "media",
    "method",
    "multiple",
    "name",
    "noHref",
    "noShade",
    "noWrap",
    "open",
    "prompt",
    "readOnly",
    "rev",
    "rowSpan",
    "rows",
    "rules",
    "scope",
    "selected",
    "shape",
    "size",
    "span",
    "start",
    "summary",
    "tabIndex",
    "useMap",
    "vAlign",
    "value",
    "width",
];

pub static CHAT_MARKDOWN_SANITIZE_SCHEMA: LazyLock<SanitizeSchema> = LazyLock::new(|| {
    let with_aria = |rest: Vec<PropertyDefinition>| [any(&ARIA), rest].concat();
    let in_table = |name| (name, vec!["table"]);
    SanitizeSchema {
        ancestors: ["tbody", "td", "th", "thead", "tfoot", "tr"]
            .map(in_table)
            .to_vec(),
        attributes: vec![
            (
                "a",
                with_aria(vec![
                    PropertyDefinition::Any("dataFootnoteBackref"),
                    PropertyDefinition::Any("dataFootnoteRef"),
                    one_of("className", json!("data-footnote-backref")),
                    PropertyDefinition::Any("href"),
                    PropertyDefinition::Any("dataPullRequestAutolink"),
                ]),
            ),
            ("blockquote", any(&["cite", "dataAlert"])),
            (
                "code",
                vec![
                    // Fence languages plus the two math classes the web chat's math plugin emits.
                    PropertyDefinition::OneOf(
                        "className",
                        vec![
                            AllowedPropertyValue::Language,
                            AllowedPropertyValue::Value(json!("math-inline")),
                            AllowedPropertyValue::Value(json!("math-display")),
                        ],
                    ),
                    PropertyDefinition::Any("dataCodeMeta"),
                    PropertyDefinition::Any("dataInlineCode"),
                ],
            ),
            ("del", any(&["cite"])),
            (
                "div",
                [
                    any(&["itemScope", "itemType"]),
                    any(&CODEX_ARTIFACT_TEMPLATE_HAST_PROPERTIES),
                ]
                .concat(),
            ),
            ("dl", any(&ARIA)),
            ("h2", vec![one_of("className", json!("sr-only"))]),
            (
                "img",
                with_aria(any(&[
                    "longDesc",
                    "src",
                    "dataDarkSrc",
                    "dataLightSrc",
                    "dataLocalSrc",
                    "dataMarkdownTitle",
                    "dataStandalone",
                ])),
            ),
            (
                "input",
                vec![
                    one_of("disabled", json!(true)),
                    one_of("type", json!("checkbox")),
                ],
            ),
            ("ins", any(&["cite"])),
            ("li", vec![one_of("className", json!("task-list-item"))]),
            (
                "ol",
                with_aria(vec![one_of("className", json!("contains-task-list"))]),
            ),
            ("q", any(&["cite"])),
            (
                "section",
                vec![
                    PropertyDefinition::Any("dataFootnotes"),
                    one_of("className", json!("footnotes")),
                ],
            ),
            ("source", any(&["srcSet"])),
            // Spaces typed at the start of a user's line (keepLeadingWhitespace).
            ("span", any(&["dataLeadingWhitespace"])),
            ("summary", any(&ARIA)),
            ("table", any(&ARIA)),
            (
                "ul",
                with_aria(vec![one_of("className", json!("contains-task-list"))]),
            ),
            ("*", any(&COMMON_ATTRIBUTES)),
        ],
        clobber: vec!["ariaDescribedBy", "ariaLabelledBy", "id", "name"],
        clobber_prefix: "user-content-",
        protocols: vec![
            ("cite", vec!["http", "https"]),
            (
                "href",
                [
                    &["http", "https", "irc", "ircs", "mailto", "xmpp"][..],
                    &["file", "t3-citation", "t3-context", THREAD_LINK_PROTOCOL],
                    // Scheme only: the renderer's URL transform checks the rest of the link shape.
                    &LOCAL_FILE_LINK_SCHEMES,
                ]
                .concat(),
            ),
            ("longDesc", vec!["http", "https"]),
            ("src", IMAGE_SRC_PROTOCOLS.to_vec()),
            ("dataDarkSrc", IMAGE_SRC_PROTOCOLS.to_vec()),
            ("dataLightSrc", IMAGE_SRC_PROTOCOLS.to_vec()),
        ],
        required: vec![(
            "input",
            vec![("disabled", json!(true)), ("type", json!("checkbox"))],
        )],
        strip: vec!["script"],
        tag_names: vec![
            "a",
            "b",
            "blockquote",
            "br",
            "code",
            "dd",
            "del",
            "details",
            "div",
            "dl",
            "dt",
            "em",
            "h1",
            "h2",
            "h3",
            "h4",
            "h5",
            "h6",
            "hr",
            "i",
            "img",
            "input",
            "ins",
            "kbd",
            "li",
            "ol",
            "p",
            "picture",
            "pre",
            "q",
            "rp",
            "rt",
            "ruby",
            "s",
            "samp",
            "section",
            "source",
            "span",
            "strike",
            "strong",
            "sub",
            "summary",
            "sup",
            "table",
            "tbody",
            "td",
            "tfoot",
            "th",
            "thead",
            "tr",
            "tt",
            "ul",
            "var",
        ],
    }
});

/// JavaScript's `String(value)` for a string, number or boolean; `None` for anything else.
fn primitive_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Number(number) => number.as_f64().map(number_text),
        _ => None,
    }
}

fn is_safe_protocol(schema: &SanitizeSchema, key: &str, url: &str) -> bool {
    let Some(protocols) = entry(&schema.protocols, key) else {
        return true;
    };
    match url.split_once(':') {
        // If the first colon is after a `?`, `#`, or `/`, it's not a protocol.
        Some((scheme, _)) => scheme.contains(['?', '#', '/']) || protocols.contains(&scheme),
        None => true,
    }
}

fn is_language_class(text: &str) -> bool {
    text.strip_prefix("language-")
        .and_then(|rest| rest.chars().next())
        .is_some_and(|next| !matches!(next, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
}

fn safe_primitive(
    schema: &SanitizeSchema,
    definition: &PropertyDefinition,
    key: &str,
    value: &Value,
) -> Option<Value> {
    let text = primitive_text(value)?;
    if !is_safe_protocol(schema, key, &text) {
        return None;
    }
    if let PropertyDefinition::OneOf(_, allowed) = definition
        && !allowed.iter().any(|allowed| match allowed {
            AllowedPropertyValue::Value(allowed) => allowed == value,
            AllowedPropertyValue::Language => is_language_class(&text),
        })
    {
        return None;
    }
    Some(if schema.clobber.contains(&key) {
        Value::String(format!("{}{text}", schema.clobber_prefix))
    } else {
        value.clone()
    })
}

fn safe_property(
    schema: &SanitizeSchema,
    definitions: Option<&[PropertyDefinition]>,
    key: &str,
    value: &Value,
) -> Option<Value> {
    let definition = definitions?
        .iter()
        .find(|definition| definition.name() == key)?;
    match value {
        Value::Array(values) => Some(Value::Array(
            values
                .iter()
                .filter_map(|value| safe_primitive(schema, definition, key, value))
                .filter(|value| !value.is_boolean())
                .collect(),
        )),
        value => safe_primitive(schema, definition, key, value),
    }
}

fn safe_properties(
    schema: &SanitizeSchema,
    tag_name: &str,
    properties: Option<&Map<String, Value>>,
) -> Map<String, Value> {
    let specific = entry(&schema.attributes, tag_name);
    let defaults = entry(&schema.attributes, "*");
    let mut result = Map::new();
    for (key, value) in properties.into_iter().flatten() {
        let safe = safe_property(schema, specific, key, value)
            .or_else(|| safe_property(schema, defaults, key, value));
        if let Some(safe) = safe {
            result.insert(key.clone(), safe);
        }
    }
    for (key, value) in entry(&schema.required, tag_name).unwrap_or_default() {
        if !result.contains_key(*key) {
            result.insert((*key).to_owned(), value.clone());
        }
    }
    result
}

/// `position` of `unist-util-position`: both points with a valid line and column, or nothing.
fn safe_position(position: Option<&Value>) -> Option<Value> {
    let point = |name: &str| {
        let point = position?.get(name)?;
        let number = |key: &str| point.get(key).filter(|value| value.is_number());
        let positive = |key: &str| number(key).filter(|value| value.as_f64() > Some(0.0));
        let mut safe = Map::new();
        safe.insert("line".to_owned(), positive("line")?.clone());
        safe.insert("column".to_owned(), positive("column")?.clone());
        if let Some(offset) = number("offset").filter(|value| value.as_f64() > Some(-1.0)) {
            safe.insert("offset".to_owned(), offset.clone());
        }
        Some(Value::Object(safe))
    };
    Some(json!({ "start": point("start")?, "end": point("end")? }))
}

fn sanitize_children<'a>(
    schema: &SanitizeSchema,
    stack: &mut Vec<&'a str>,
    node: &'a MarkdownImageHastNode,
) -> Vec<MarkdownImageHastNode> {
    node.children
        .iter()
        .flatten()
        .flat_map(|child| sanitize_node(schema, stack, child))
        .collect()
}

/// `transform` of `hast-util-sanitize`: the safe nodes that take the node's place.
fn sanitize_node<'a>(
    schema: &SanitizeSchema,
    stack: &mut Vec<&'a str>,
    node: &'a MarkdownImageHastNode,
) -> Vec<MarkdownImageHastNode> {
    let safe = MarkdownImageHastNode {
        node_type: node.node_type.clone(),
        data: node.data.clone(),
        position: safe_position(node.position.as_ref()),
        ..MarkdownImageHastNode::default()
    };
    match node.node_type.as_deref() {
        Some("root") => vec![MarkdownImageHastNode {
            children: Some(sanitize_children(schema, stack, node)),
            ..safe
        }],
        Some("text") => vec![MarkdownImageHastNode {
            value: Some(node.value.clone().unwrap_or_default()),
            ..safe
        }],
        Some("element") => {
            let name = node.tag_name.as_deref().unwrap_or_default();
            stack.push(name);
            let children = sanitize_children(schema, stack, node);
            stack.pop();
            // Some nodes can break out of their context if they don't have a certain ancestor.
            let is_safe = schema.tag_names.contains(&name)
                && entry(&schema.ancestors, name).is_none_or(|ancestors| {
                    ancestors.iter().any(|ancestor| stack.contains(ancestor))
                });
            if is_safe {
                vec![MarkdownImageHastNode {
                    tag_name: Some(name.to_owned()),
                    properties: Some(safe_properties(schema, name, node.properties.as_ref())),
                    children: Some(children),
                    ..safe
                }]
            } else if schema.strip.contains(&name) {
                Vec::new()
            } else {
                children
            }
        }
        _ => Vec::new(),
    }
}

/// Sanitizes one tree with the chat's schema, as the last rehype plugin does.
pub fn sanitize_chat_hast(tree: &MarkdownImageHastNode) -> MarkdownImageHastNode {
    let mut nodes = sanitize_node(&CHAT_MARKDOWN_SANITIZE_SCHEMA, &mut Vec::new(), tree);
    match nodes.pop() {
        Some(only) if nodes.is_empty() => only,
        last => {
            nodes.extend(last);
            MarkdownImageHastNode {
                node_type: Some("root".to_owned()),
                children: Some(nodes),
                ..MarkdownImageHastNode::default()
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatMarkdownImageProperties {
    pub src: Option<Value>,
    pub data_local_src: Option<Value>,
    pub data_dark_src: Option<Value>,
    pub data_light_src: Option<Value>,
}

/// The result of `chatMarkdownImageSource`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMarkdownImageSource {
    pub authored_src: String,
    pub classified_src: String,
}

/// `normalizeMarkdownLinkDestination` of `markdownLinks.ts`.
fn normalize_markdown_link_destination(value: &str) -> &str {
    let trimmed = js_trim(value);
    trimmed
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .unwrap_or(trimmed)
}

/// Keep the authored path for file links and normalize Windows separators for classification.
pub fn chat_markdown_image_source(
    properties: Option<&ChatMarkdownImageProperties>,
    theme: Option<ColorScheme>,
) -> Option<ChatMarkdownImageSource> {
    let properties = properties?;
    let text = |value: &Option<Value>| value.as_ref().and_then(Value::as_str).map(str::to_owned);
    let theme_src = match theme {
        Some(ColorScheme::Dark) => text(&properties.data_dark_src),
        Some(ColorScheme::Light) => text(&properties.data_light_src),
        None => None,
    };
    let local_src = match theme_src {
        Some(_) => None,
        None => text(&properties.data_local_src),
    };
    let is_local = local_src.is_some();
    let source = theme_src.or(local_src).or_else(|| text(&properties.src))?;
    let authored_src = normalize_markdown_link_destination(&source).to_owned();
    Some(ChatMarkdownImageSource {
        classified_src: if is_local {
            authored_src.replace('\\', "/")
        } else {
            authored_src.clone()
        },
        authored_src,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn node(tree: Value) -> MarkdownImageHastNode {
        serde_json::from_value(tree).unwrap()
    }

    fn element(tag: &str, properties: Value, children: Vec<Value>) -> Value {
        json!({
            "type": "element",
            "tagName": tag,
            "properties": properties,
            "children": children,
        })
    }

    fn root(children: Vec<Value>) -> Value {
        json!({ "type": "root", "children": children })
    }

    fn text(value: &str) -> Value {
        json!({ "type": "text", "value": value })
    }

    fn preserved(tree: Value) -> Value {
        let mut tree = node(tree);
        rehype_preserve_image_source_meta(&mut tree);
        serde_json::to_value(tree).unwrap()
    }

    fn sanitized(tree: Value) -> Value {
        serde_json::to_value(sanitize_chat_hast(&node(tree))).unwrap()
    }

    /// The last three of `CHAT_MARKDOWN_REHYPE_PLUGINS`, in order.
    fn render(tree: Value) -> MarkdownImageHastNode {
        let mut tree = node(tree);
        rehype_preserve_image_source_meta(&mut tree);
        rehype_normalize_local_editor_links(&mut tree);
        sanitize_chat_hast(&tree)
    }

    fn collect<'a>(tree: &'a MarkdownImageHastNode, out: &mut Vec<&'a MarkdownImageHastNode>) {
        if tree.tag_name.is_some() {
            out.push(tree);
        }
        for child in tree.children.iter().flatten() {
            collect(child, out);
        }
    }

    fn hrefs(links: &[&str]) -> Vec<Option<String>> {
        let links = links
            .iter()
            .map(|href| element("a", json!({ "href": href }), vec![text("link")]))
            .collect();
        let tree = render(root(vec![element("p", json!({}), links)]));
        let mut elements = Vec::new();
        collect(&tree, &mut elements);
        elements
            .into_iter()
            .filter(|node| node.is_tag("a"))
            .map(|node| {
                let href = node.property("href")?;
                Some(href.as_str().unwrap().to_owned())
            })
            .collect()
    }

    // markdownPipeline.test.ts runs these cases through the Markdown parser. They start here from
    // the tree it hands to this file's plugins.

    #[test]
    fn preserves_in_app_thread_links_through_the_shared_markdown_sanitizer() {
        assert_eq!(
            hrefs(&[
                "t3-thread://v1/thread",
                "t3-thread://v2/environment/thread:a%3A1",
                "javascript:alert(1)",
            ]),
            [
                Some("t3-thread://v1/thread".to_owned()),
                Some("t3-thread://v2/environment/thread:a%3A1".to_owned()),
                None,
            ]
        );
    }

    #[test]
    fn keeps_local_editor_file_links_but_not_other_schemes() {
        assert_eq!(
            hrefs(&[
                "cursor://file/Users/me/repo/file.md:3",
                "vscode://file/Users/me/repo/file.md:3:7",
                "vscode-insiders://file/Users/me/repo/file.md",
                "foo://file/Users/me/repo/file.md",
                "zed://file/Users/me/repo/file.md",
            ]),
            [
                Some("cursor://file/Users/me/repo/file.md:3".to_owned()),
                Some("vscode://file/Users/me/repo/file.md:3:7".to_owned()),
                Some("vscode-insiders://file/Users/me/repo/file.md".to_owned()),
                None,
                None,
            ]
        );
    }

    #[test]
    fn keeps_mixed_case_local_editor_file_links_by_lowercasing_the_scheme() {
        assert_eq!(
            hrefs(&[
                "VSCODE://file/Users/me/repo/file.md:3:7",
                "Cursor://file/Users/me/repo/file.md:3",
                "FOO://file/Users/me/repo/file.md",
            ]),
            [
                Some("vscode://file/Users/me/repo/file.md:3:7".to_owned()),
                Some("cursor://file/Users/me/repo/file.md:3".to_owned()),
                None,
            ]
        );
    }

    #[test]
    fn moves_a_pictures_color_scheme_sources_onto_its_img() {
        let source = |media: &str, src_set: Value| {
            element(
                "source",
                json!({ "media": media, "srcSet": src_set }),
                vec![],
            )
        };
        let tree = render(root(vec![
            element(
                "picture",
                json!({}),
                vec![
                    source(
                        "(prefers-color-scheme: dark)",
                        json!(["docs/dark.webp 1x", "docs/dark@2x.webp 2x"]),
                    ),
                    source(
                        "(prefers-color-scheme: dark)",
                        json!(["docs/dark-unused.webp"]),
                    ),
                    source("(min-width: 600px)", json!(["docs/wide.webp"])),
                    element(
                        "img",
                        json!({ "src": "docs/light.webp", "alt": "Studio" }),
                        vec![],
                    ),
                ],
            ),
            element(
                "p",
                json!({}),
                vec![element(
                    "picture",
                    json!({}),
                    vec![
                        source(
                            "(prefers-color-scheme: light)",
                            json!(["javascript:alert(1)"]),
                        ),
                        element("img", json!({ "src": "docs/dark.webp" }), vec![]),
                    ],
                )],
            ),
            element(
                "p",
                json!({}),
                vec![element(
                    "picture",
                    json!({}),
                    vec![
                        source(
                            "(prefers-color-scheme: dark)",
                            json!([r"C:\shots\dark.png"]),
                        ),
                        element("img", json!({ "src": r"C:\shots\light.png" }), vec![]),
                    ],
                )],
            ),
        ]));
        let mut elements = Vec::new();
        collect(&tree, &mut elements);
        let tags: Vec<_> = elements
            .iter()
            .filter_map(|node| node.tag_name.as_deref())
            .collect();
        assert_eq!(
            tags,
            [
                "picture", "img", "p", "picture", "img", "p", "picture", "img"
            ]
        );
        let images: Vec<_> = elements
            .iter()
            .filter(|node| node.is_tag("img"))
            .map(|node| Value::Object(node.properties.clone().unwrap()))
            .collect();
        assert_eq!(
            images,
            [
                json!({ "src": "docs/light.webp", "alt": "Studio", "dataDarkSrc": "docs/dark.webp" }),
                json!({ "src": "docs/dark.webp" }),
                json!({
                    "dataLocalSrc": r"C:\shots\light.png",
                    "dataDarkSrc": "file:///C:/shots/dark.png",
                }),
            ]
        );
    }

    #[test]
    fn reads_only_a_color_scheme_media_query() {
        for (media, scheme) in [
            ("(prefers-color-scheme: dark)", Some(ColorScheme::Dark)),
            ("( PREFERS-color-scheme :Light\t)", Some(ColorScheme::Light)),
            ("(prefers-color-scheme: dark) and (width)", None),
            ("(prefers-color-scheme: sepia)", None),
            ("(min-width: 600px)", None),
            (" (prefers-color-scheme: dark)", None),
            ("prefers-color-scheme: dark", None),
        ] {
            assert_eq!(color_scheme_media(media), scheme, "{media}");
        }
    }

    #[test]
    fn a_picture_keeps_an_authored_theme_source_and_reads_a_string_src_set() {
        let picture = element(
            "picture",
            json!({}),
            vec![
                element(
                    "source",
                    json!({ "media": "(prefers-color-scheme: dark)", "srcSet": " new.png,, 2x" }),
                    vec![],
                ),
                element(
                    "source",
                    json!({ "media": "(prefers-color-scheme: light)", "srcSet": "light.png," }),
                    vec![],
                ),
                element("img", json!({ "dataDarkSrc": "old.png" }), vec![]),
            ],
        );
        assert_eq!(
            preserved(picture)["children"],
            json!([element(
                "img",
                json!({ "dataDarkSrc": "old.png", "dataLightSrc": "light.png" }),
                vec![],
            )])
        );
    }

    #[test]
    fn keeps_an_images_local_path_and_title() {
        for src in [r"C:\a.png", "C:/a.png", "C%3A%5Ca.png"] {
            assert_eq!(
                preserved(element("img", json!({ "src": src, "title": "T" }), vec![]))["properties"],
                json!({ "src": src, "title": "T", "dataLocalSrc": src, "dataMarkdownTitle": "T" })
            );
        }
        assert_eq!(
            preserved(element(
                "img",
                json!({ "src": "/a.png", "title": null }),
                vec![]
            ))["properties"],
            json!({ "src": "/a.png", "title": null })
        );
    }

    #[test]
    fn marks_an_image_that_is_alone_in_its_block() {
        let img = || element("img", json!({}), vec![]);
        let is_marked = |tree: Value| preserved(tree).to_string().contains("dataStandalone");
        for tag in STANDALONE_IMAGE_BLOCKS {
            assert!(is_marked(element(tag, json!({}), vec![img()])), "{tag}");
        }
        assert!(is_marked(root(vec![text(" \n"), img()])));
        for tag in ["a", "strong", "em"] {
            let wrapped = element(tag, json!({}), vec![text(" "), img()]);
            assert!(is_marked(element("p", json!({}), vec![wrapped])), "{tag}");
        }
        assert!(!is_marked(element("p", json!({}), vec![text("CI"), img()])));
        assert!(!is_marked(element("p", json!({}), vec![img(), img()])));
        assert!(!is_marked(element("p", json!({}), vec![])));
        assert!(!is_marked(element("span", json!({}), vec![img()])));
        let in_span = element("span", json!({}), vec![img()]);
        assert!(!is_marked(element("p", json!({}), vec![in_span])));
    }

    #[test]
    fn normalizes_only_local_editor_file_links() {
        assert_eq!(
            normalize_local_editor_href("VSCodium://file/a b"),
            "vscodium://file/a%20b"
        );
        for href in [
            "VSCODE://other/a",
            "VSCODE://file",
            "VSCODE://file/",
            "VSCODE://file:80/a",
            "VSCODE://user@file/a",
            "VSCODE://:pass@file/a",
            "ZED://file/a",
            "docs/a.md",
        ] {
            assert_eq!(normalize_local_editor_href(href), href);
        }
    }

    #[test]
    fn sanitizes_by_the_chat_schema() {
        assert_eq!(
            COMMON_ATTRIBUTES
                .iter()
                .filter(|name| **name == "title")
                .count(),
            0
        );
        let cases = [
            // Unknown elements give way to their content; scripts, comments and raw HTML go.
            (
                vec![
                    element("custom", json!({}), vec![text("kept")]),
                    element("script", json!({}), vec![text("gone")]),
                    json!({ "type": "comment", "value": "gone" }),
                    json!({ "type": "raw", "value": "<b>" }),
                    json!({ "type": "doctype" }),
                ],
                vec![text("kept")],
            ),
            // A cell outside a table would break out of its context.
            (
                vec![element("td", json!({}), vec![text("loose")])],
                vec![text("loose")],
            ),
            (
                vec![element(
                    "table",
                    json!({}),
                    vec![element("td", json!({}), vec![])],
                )],
                vec![element(
                    "table",
                    json!({}),
                    vec![element("td", json!({}), vec![])],
                )],
            ),
            (
                vec![element(
                    "code",
                    json!({
                        "className": ["language-rust", "language-", "math-inline", "evil", true],
                        "dataCodeMeta": "a",
                        "dataOther": "b",
                        "title": "t",
                        "onClick": "x",
                    }),
                    vec![],
                )],
                vec![element(
                    "code",
                    json!({ "className": ["language-rust", "math-inline"], "dataCodeMeta": "a" }),
                    vec![],
                )],
            ),
            // Required properties replace unsafe ones, and names cannot clobber the page's.
            (
                vec![element(
                    "input",
                    json!({ "type": "text", "checked": true, "id": 7, "name": "n" }),
                    vec![],
                )],
                vec![element(
                    "input",
                    json!({
                        "checked": true,
                        "id": "user-content-7",
                        "name": "user-content-n",
                        "disabled": true,
                        "type": "checkbox",
                    }),
                    vec![],
                )],
            ),
            (
                vec![element(
                    "img",
                    json!({
                        "src": "t3-context://a",
                        "dataDarkSrc": "data:image/png,a",
                        "dataLightSrc": "file:///a.png",
                        "longDesc": "file:///a",
                        "alt": null,
                    }),
                    vec![],
                )],
                vec![element(
                    "img",
                    json!({ "src": "t3-context://a", "dataLightSrc": "file:///a.png" }),
                    vec![],
                )],
            ),
            // A colon after `/`, `?` or `#` does not end a protocol.
            (
                vec![
                    element("a", json!({ "href": "a/b:c" }), vec![]),
                    element("a", json!({ "href": "?b:c" }), vec![]),
                    element("a", json!({ "href": "#b:c" }), vec![]),
                    element("a", json!({ "href": "HTTP://b" }), vec![]),
                ],
                vec![
                    element("a", json!({ "href": "a/b:c" }), vec![]),
                    element("a", json!({ "href": "?b:c" }), vec![]),
                    element("a", json!({ "href": "#b:c" }), vec![]),
                    element("a", json!({}), vec![]),
                ],
            ),
        ];
        for (unsafe_children, safe_children) in cases {
            assert_eq!(sanitized(root(unsafe_children)), root(safe_children));
        }
    }

    #[test]
    fn keeps_data_and_valid_positions() {
        let point = |line: i64| json!({ "line": line, "column": 1, "offset": 0, "extra": 1 });
        let mut tree = text("a");
        tree["data"] = json!({ "meta": "m" });
        tree["position"] = json!({ "start": point(1), "end": point(2) });
        let safe = |line: i64| json!({ "line": line, "column": 1, "offset": 0 });
        assert_eq!(
            sanitized(tree.clone()),
            json!({
                "type": "text",
                "value": "a",
                "data": { "meta": "m" },
                "position": { "start": safe(1), "end": safe(2) },
            })
        );
        tree["position"]["end"] = point(0);
        assert_eq!(sanitized(tree).get("position"), None);
    }

    #[test]
    fn picks_the_image_source_for_the_theme() {
        let properties: ChatMarkdownImageProperties = serde_json::from_value(json!({
            "src": "<plain.png>",
            "dataLocalSrc": r" C:\a\b.png ",
            "dataDarkSrc": r"dark\a.png",
            "dataLightSrc": 1,
        }))
        .unwrap();
        let pick = |properties: &ChatMarkdownImageProperties, theme| {
            chat_markdown_image_source(Some(properties), theme)
                .map(|source| (source.authored_src, source.classified_src))
        };
        let pair =
            |authored: &str, classified: &str| Some((authored.to_owned(), classified.to_owned()));
        let local = pair(r"C:\a\b.png", "C:/a/b.png");
        assert_eq!(
            pick(&properties, Some(ColorScheme::Dark)),
            pair(r"dark\a.png", r"dark\a.png")
        );
        assert_eq!(pick(&properties, Some(ColorScheme::Light)), local);
        assert_eq!(pick(&properties, None), local);
        let plain = ChatMarkdownImageProperties {
            data_local_src: None,
            ..properties
        };
        assert_eq!(pick(&plain, None), pair("plain.png", "plain.png"));
        assert_eq!(pick(&ChatMarkdownImageProperties::default(), None), None);
        assert_eq!(chat_markdown_image_source(None, None), None);
    }
}
