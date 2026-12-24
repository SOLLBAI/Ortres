#![allow(dead_code)]

//! Port of `packages/shared/src/markdownPipeline.ts` lines 331-734 (part 2). Where the TypeScript
//! runs `remark-parse`, the caller supplies the parse, whose offsets and columns count UTF-16
//! units.

use std::collections::HashSet;
use std::sync::LazyLock;

use ortres_paths::is_windows_absolute_path;
use regex::Regex;
use serde_json::{Map, Value};

use super::{MarkdownAstNode, MarkdownPoint, MarkdownPosition, RAW_HTML_TAG_PATTERN, is_web_url};
use crate::js_text::js_trim;
use crate::markdown_hast::{
    ChatMarkdownImageProperties, ColorScheme, MarkdownImageHastNode, chat_markdown_image_source,
};

/// Punctuation and symbols from CJK Symbols and Punctuation and from Halfwidth and Fullwidth
/// Forms, plus the Arabic-script comma, semicolon, question mark, and full stop.
static SCRIPT_PUNCTUATION: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"[[\u{3000}-\u{303F}\u{FF00}-\u{FFEF}\u{060C}\u{061B}\u{061F}\u{06D4}]&&[\p{P}\p{S}]]",
    )
    .ok()
});

fn has_script_punctuation(text: &str) -> bool {
    SCRIPT_PUNCTUATION
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(text))
}

fn is_link(node: &MarkdownAstNode) -> bool {
    matches!(node.node_type.as_str(), "link" | "linkReference")
}

fn start_offset(node: &MarkdownAstNode) -> Option<usize> {
    node.position.as_ref()?.start.offset
}

fn end_offset(node: &MarkdownAstNode) -> Option<usize> {
    node.position.as_ref()?.end.offset
}

/// GFM runs a bare URL on until whitespace, so Chinese, Japanese, and Arabic punctuation joins it,
/// along with the rest of the sentence and any `**` that should have closed around it. A URL that
/// is ASCII up to such a mark ends there. Unicode earlier in the URL means the mark may belong to
/// it, so it stays.
fn script_punctuation_index(link: &MarkdownAstNode) -> Option<usize> {
    let Some([label]) = link.children.as_deref() else {
        return None;
    };
    let label = label.text_value()?;
    let url = link.url.as_deref().filter(|url| is_web_url(url))?;
    if url != label && url.strip_prefix("http://") != Some(label) {
        return None;
    }
    // Only ASCII is before it, so this is its UTF-16 index too.
    let index = label.find(|character: char| !character.is_ascii_graphic())?;
    let mark = label.get(index..)?.chars().next()?;
    (index > 0 && has_script_punctuation(mark.encode_utf8(&mut [0; 4]))).then_some(index)
}

/// GFM's text pass links bare URLs without positions; its tokenizer's links span their URL.
fn is_bare_link(link: &MarkdownAstNode, source: &[u16]) -> bool {
    if link.position.is_none() {
        return true;
    }
    let label = link.children.as_deref().and_then(<[_]>::first);
    let (Some(start), Some(end), Some(label)) = (
        start_offset(link),
        end_offset(link),
        label.and_then(MarkdownAstNode::text_value),
    ) else {
        return false;
    };
    source
        .get(start..end)
        .is_some_and(|units| units.iter().copied().eq(label.encode_utf16()))
}

/// Source offsets of the marks that tokenized bare URLs run past.
fn script_punctuation_offsets(node: &MarkdownAstNode, source: &[u16], offsets: &mut Vec<usize>) {
    if node.node_type == "link" {
        if let (Some(index), Some(start)) = (script_punctuation_index(node), start_offset(node))
            && is_bare_link(node, source)
        {
            offsets.push(start + index);
        }
    } else if node.node_type != "linkReference" {
        for child in node.children.iter().flatten() {
            script_punctuation_offsets(child, source, offsets);
        }
    }
}

fn has_reference(node: &MarkdownAstNode) -> bool {
    matches!(
        node.node_type.as_str(),
        "linkReference" | "imageReference" | "footnoteReference"
    ) || node.children.iter().flatten().any(has_reference)
}

/// How many of the ascending numbers are below `value`.
fn count_below(sorted: &[usize], value: usize) -> usize {
    sorted.partition_point(|&number| number < value)
}

/// `/[\r\n][ ]*>/`
fn continues_a_quote(text: &str) -> bool {
    text.split(['\r', '\n'])
        .skip(1)
        .any(|line| line.trim_start_matches(' ').starts_with('>'))
}

/// `/[\r\n] /`
fn has_indented_line(text: &str) -> bool {
    text.split(['\r', '\n'])
        .skip(1)
        .any(|line| line.starts_with(' '))
}

/// Takes the tabs back out of a reparsed node and maps its positions to the source.
struct Restore<'a> {
    from: &'a MarkdownPoint,
    base: usize,
    tabs: &'a [usize],
    tab_count: usize,
}

impl Restore<'_> {
    fn point(&self, point: &mut MarkdownPoint) {
        let Some(offset) = point.offset else {
            return;
        };
        let line_start = (offset + 1).saturating_sub(point.column);
        let tabs_on_line =
            count_below(self.tabs, offset).saturating_sub(count_below(self.tabs, line_start));
        if point.line == 1 {
            point.column += self.from.column.saturating_sub(1);
        }
        point.column = point.column.saturating_sub(tabs_on_line);
        point.line = (point.line + self.from.line).saturating_sub(1);
        point.offset = Some(self.base + offset - count_below(self.tabs, offset));
    }

    fn node(&mut self, node: &mut MarkdownAstNode) -> bool {
        if let Some(position) = &mut node.position {
            self.point(&mut position.start);
            self.point(&mut position.end);
        }
        let has_tab = |text: &Option<String>| text.as_deref().is_some_and(|it| it.contains('\t'));
        if node.node_type == "text" {
            if let Some(value) = &mut node.value {
                self.tab_count += value.matches('\t').count();
                value.retain(|character| character != '\t');
            }
        } else if has_tab(&node.value) || has_tab(&node.url) {
            return false;
        }
        let Some(children) = &mut node.children else {
            return true;
        };
        if !children.iter_mut().all(|child| self.node(child)) {
            return false;
        }
        children.retain(|child| child.text_value() != Some(""));
        true
    }
}

/// Parses the block's text again with a tab before each mark. The tab ends the URL as a space
/// would, so emphasis around the URL closes and later URLs and code get their own nodes. The tabs
/// are then dropped and positions mapped back to the source. Returns false and leaves the block
/// alone when its text would parse differently on its own, as a quote's continuation lines do.
fn reparse_at_script_punctuation(
    parse: &dyn Fn(&str) -> MarkdownAstNode,
    block: &mut MarkdownAstNode,
    source: &[u16],
    offsets: &[usize],
) -> bool {
    // A task item's paragraph starts at its checkbox; its first child starts after it.
    let children = block.children.as_deref().unwrap_or_default();
    let from = children.first().and_then(|child| child.position.as_ref());
    let Some((from, base)) =
        from.and_then(|position| Some((position.start.clone(), position.start.offset?)))
    else {
        return false;
    };
    let Some(units) = children
        .last()
        .and_then(end_offset)
        .and_then(|to| source.get(base..to))
    else {
        return false;
    };
    if has_reference(block) {
        return false;
    }
    let text = String::from_utf16_lossy(units);
    // A tab is the marker, a quote's `>` on a later line would read as a new quote, a list's
    // indentation would join a code span, and only a table unescapes `\|` in code.
    if text.contains('\t')
        || continues_a_quote(&text)
        || (has_indented_line(&text) && text.contains('`'))
        || (block.node_type == "tableCell" && text.contains("\\|"))
    {
        return false;
    }
    let mut marks: Vec<usize> = offsets
        .iter()
        .filter_map(|offset| offset.checked_sub(base))
        .collect();
    // Each pass finds the next URL in a run with no spaces, like `http://a，http://b，http://c`.
    for _ in 0..16 {
        marks.sort_unstable();
        let tabs: Vec<usize> = marks
            .iter()
            .enumerate()
            .map(|(index, mark)| mark + index)
            .collect();
        let mut marked = Vec::with_capacity(units.len() + marks.len());
        let mut start = 0;
        for &mark in &marks {
            marked.extend_from_slice(units.get(start..mark).unwrap_or_default());
            marked.push(u16::from(b'\t'));
            start = mark;
        }
        marked.extend_from_slice(units.get(start..).unwrap_or_default());
        let blocks = parse(&String::from_utf16_lossy(&marked)).children;
        let Ok([mut paragraph]) = <[_; 1]>::try_from(blocks.unwrap_or_default()) else {
            return false;
        };
        if paragraph.node_type != "paragraph" {
            return false;
        }
        let mut more = Vec::new();
        script_punctuation_offsets(&paragraph, &marked, &mut more);
        if !more.is_empty() {
            let unmarked = |offset: usize| offset - count_below(&tabs, offset);
            marks.extend(more.into_iter().map(unmarked));
            continue;
        }

        let mut restore = Restore {
            from: &from,
            base,
            tabs: &tabs,
            tab_count: 0,
        };
        if !restore.node(&mut paragraph) || restore.tab_count != tabs.len() {
            return false;
        }
        block.children = paragraph.children;
        return true;
    }
    false
}

/// Cuts `link` before its mark and returns the text that was past the cut.
fn split_link(link: &mut MarkdownAstNode, source: &[u16]) -> Option<MarkdownAstNode> {
    if link.node_type != "link" || !is_bare_link(link, source) {
        return None;
    }
    let at = script_punctuation_index(link)?;
    let label = link.children.as_mut()?.first_mut()?;
    let label_text = label.value.as_mut()?;
    // GFM drops this punctuation from the end of a URL; `remark_keep_autolink_suffixes` restores
    // `_` and `~`.
    let length = label_text
        .get(..at)?
        .trim_end_matches(['!', '"', '\'', '*', ',', '.', ':', ';', '?', '_', '~'])
        .len();
    let url = link.url.as_mut()?;
    url.truncate(url.len() - label_text.len() + length);
    let mut tail = MarkdownAstNode {
        node_type: "text".to_owned(),
        value: Some(label_text.split_off(length)),
        ..MarkdownAstNode::default()
    };
    if let Some(position) = &mut link.position
        && let Some(offset) = position.start.offset
    {
        let end = MarkdownPoint {
            line: position.start.line,
            column: position.start.column + length,
            offset: Some(offset + length),
        };
        tail.position = Some(MarkdownPosition {
            start: end.clone(),
            end: std::mem::replace(&mut position.end, end),
        });
        label.position = Some(position.clone());
    }
    Some(tail)
}

/// Ends the bare URLs a reparse could not, and those GFM's text pass linked after emphasis.
fn split_at_script_punctuation(node: &mut MarkdownAstNode, source: &[u16]) {
    if is_link(node) {
        return;
    }
    let Some(children) = &mut node.children else {
        return;
    };
    let mut split = Vec::with_capacity(children.len());
    for mut child in children.drain(..) {
        split_at_script_punctuation(&mut child, source);
        let tail = split_link(&mut child, source);
        split.push(child);
        split.extend(tail);
    }
    *children = split;
}

/// `parse` is the processor's own parse.
pub fn remark_end_autolinks_at_script_punctuation(
    parse: &dyn Fn(&str) -> MarkdownAstNode,
    tree: &mut MarkdownAstNode,
    source: &str,
) {
    fn visit(parse: &dyn Fn(&str) -> MarkdownAstNode, node: &mut MarkdownAstNode, source: &[u16]) {
        if matches!(
            node.node_type.as_str(),
            "paragraph" | "heading" | "tableCell"
        ) {
            let mut offsets = Vec::new();
            script_punctuation_offsets(node, source, &mut offsets);
            if !offsets.is_empty() {
                reparse_at_script_punctuation(parse, node, source, &offsets);
            }
            split_at_script_punctuation(node, source);
        } else {
            for child in node.children.iter_mut().flatten() {
                visit(parse, child, source);
            }
        }
    }

    if !has_script_punctuation(source) {
        return;
    }
    let source: Vec<u16> = source.encode_utf16().collect();
    for child in tree.children.iter_mut().flatten() {
        visit(parse, child, &source);
    }
}

/// One of `absoluteFilePathMatches`; `index` is a byte index into the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbsoluteFilePathMatch {
    pub index: usize,
    pub path: String,
}

/// Whether `tag` starts with `start`, whatever its case, and then one of `ends` or whitespace.
fn opens_with(tag: &str, start: &str, ends: &[char]) -> bool {
    tag.get(..start.len())
        .is_some_and(|name| name.eq_ignore_ascii_case(start))
        && tag[start.len()..]
            .starts_with(|next| ends.contains(&next) || crate::js_text::is_js_space(next))
}

fn text_node(value: &str) -> MarkdownAstNode {
    MarkdownAstNode {
        node_type: "text".to_owned(),
        value: Some(value.to_owned()),
        ..MarkdownAstNode::default()
    }
}

/// The text around the paths and a link for each, or `None` without a path.
fn link_paths(text: &str, matches: Vec<AbsoluteFilePathMatch>) -> Option<Vec<MarkdownAstNode>> {
    let mut parts = Vec::new();
    let mut offset = 0;
    for AbsoluteFilePathMatch { index, path } in matches {
        if index > offset {
            parts.push(text_node(text.get(offset..index)?));
        }
        offset = index + path.len();
        parts.push(MarkdownAstNode {
            node_type: "link".to_owned(),
            children: Some(vec![text_node(&path)]),
            url: Some(path),
            ..MarkdownAstNode::default()
        });
    }
    if offset == 0 {
        return None;
    }
    if offset < text.len() {
        parts.push(text_node(text.get(offset..)?));
    }
    Some(parts)
}

/// `absolute_file_path_matches` is `absoluteFilePathMatches` of `markdownLinks.ts`.
pub fn remark_link_absolute_file_paths(
    absolute_file_path_matches: &dyn Fn(&str) -> Vec<AbsoluteFilePathMatch>,
    tree: &mut MarkdownAstNode,
) {
    fn visit(
        matches: &dyn Fn(&str) -> Vec<AbsoluteFilePathMatch>,
        node: &mut MarkdownAstNode,
        raw_anchor_depth: &mut usize,
    ) {
        if is_link(node) {
            return;
        }
        let Some(children) = &mut node.children else {
            return;
        };
        let mut linked = Vec::with_capacity(children.len());
        for mut child in children.drain(..) {
            if child.node_type == "html"
                && let Some(pattern) = RAW_HTML_TAG_PATTERN.as_ref()
            {
                for tag in pattern.find_iter(child.value.as_deref().unwrap_or_default()) {
                    if opens_with(tag.as_str(), "<a", &['/', '>']) {
                        *raw_anchor_depth += 1;
                    } else if opens_with(tag.as_str(), "</a", &['>']) {
                        *raw_anchor_depth = raw_anchor_depth.saturating_sub(1);
                    }
                }
            }
            let parts = child
                .text_value()
                .filter(|_| *raw_anchor_depth == 0)
                .and_then(|text| link_paths(text, matches(text)));
            if let Some(parts) = parts {
                linked.extend(parts);
            } else {
                visit(matches, &mut child, raw_anchor_depth);
                linked.push(child);
            }
        }
        *children = linked;
    }

    // Raw `<a>` tags are sibling html nodes, so text inside one is not under a link node.
    let mut raw_anchor_depth = 0;
    visit(absolute_file_path_matches, tree, &mut raw_anchor_depth);
}

/// Sets one of the node's `data.hProperties`, and keeps the rest of its `data`.
fn set_h_property(node: &mut MarkdownAstNode, name: &str, value: String) {
    let data = node
        .rest
        .entry("data")
        .or_insert_with(|| Value::Object(Map::new()));
    if !data.is_object() {
        *data = Value::Object(Map::new());
    }
    let properties = &mut data["hProperties"];
    if !properties.is_object() {
        *properties = Value::Object(Map::new());
    }
    properties[name] = Value::String(value);
}

pub fn remark_preserve_code_meta(node: &mut MarkdownAstNode) {
    if node.node_type == "code" {
        let meta = node.rest.get("meta").and_then(Value::as_str);
        let meta = js_trim(meta.unwrap_or_default()).to_owned();
        if !meta.is_empty() {
            set_h_property(node, "dataCodeMeta", meta);
        }
    }
    node.children
        .iter_mut()
        .flatten()
        .for_each(remark_preserve_code_meta);
}

/// `/^[A-Za-z]:[\\/]/`
fn starts_at_drive(url: &str) -> bool {
    matches!(url.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic())
}

pub fn remark_normalize_links_and_tag_inline_code(tree: &mut MarkdownAstNode) {
    fn visit(node: &mut MarkdownAstNode, inside_link: bool) {
        if matches!(node.node_type.as_str(), "link" | "definition")
            && let Some(url) = &mut node.url
            && starts_at_drive(url)
        {
            *url = format!("file:///{}", url.replace('\\', "/"));
        }
        if node.node_type == "inlineCode" && !inside_link {
            set_h_property(node, "dataInlineCode", String::new());
        }
        let inside_link = inside_link || is_link(node);
        for child in node.children.iter_mut().flatten() {
            visit(child, inside_link);
        }
    }

    visit(tree, false);
}

struct ProtectedRange {
    start: usize,
    end: usize,
    code: bool,
}

fn protected_ranges(node: &MarkdownAstNode, ranges: &mut Vec<ProtectedRange>) {
    if let (Some(position), Some(start), Some(end)) =
        (&node.position, start_offset(node), end_offset(node))
    {
        let code = match node.node_type.as_str() {
            "code" | "html" => true,
            "inlineCode" => position.start.line != position.end.line,
            _ => false,
        };
        if code || matches!(node.node_type.as_str(), "list" | "blockquote") {
            ranges.push(ProtectedRange { start, end, code });
        }
    }
    for child in node.children.iter().flatten() {
        protected_ranges(child, ranges);
    }
}

/// The indentation of a fence line, `` /^( {0,3})(`?)<title>─{3,}\2[ \t]*$/ ``.
fn fence_indent<'a>(line: &'a str, title: impl Fn(&'a str) -> Option<&'a str>) -> Option<usize> {
    let rest = line.trim_start_matches(' ');
    let indent = line.len() - rest.len();
    let (rest, quote) = match rest.strip_prefix('`') {
        Some(rest) => (rest, "`"),
        None => (rest, ""),
    };
    let rule = title(rest)?;
    let rest = rule.trim_start_matches('─');
    let long_enough = rule.len() - rest.len() >= 3 * '─'.len_utf8();
    let ends = rest
        .strip_prefix(quote)
        .is_some_and(|rest| rest.trim_matches([' ', '\t']).is_empty());
    (indent <= 3 && long_enough && ends).then_some(indent)
}

/// `/★ Insight[ \t]+/` at the start of `text`, dropped.
fn after_insight_title(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("★ Insight")?;
    let rule = rest.trim_start_matches([' ', '\t']);
    (rule.len() < rest.len()).then_some(rule)
}

/// How an output line maps to the source line it came from.
struct LineOffset {
    original: usize,
    rewritten: usize,
    prefix: usize,
}

impl LineOffset {
    fn restore(&self, point: &mut MarkdownPoint) {
        point.column = point.column.saturating_sub(self.prefix).max(1);
        if let Some(offset) = &mut point.offset {
            *offset = (*offset + self.original).saturating_sub(self.rewritten + self.prefix);
        }
    }
}

fn restore_lines(node: &mut MarkdownAstNode, offsets: &[LineOffset]) {
    if let Some(position) = &mut node.position {
        for point in [&mut position.start, &mut position.end] {
            let line = point
                .line
                .checked_sub(1)
                .and_then(|index| offsets.get(index));
            if let Some(line) = line {
                line.restore(point);
            }
        }
    }
    for child in node.children.iter_mut().flatten() {
        restore_lines(child, offsets);
    }
}

/// `text.split(/(?<=\n)|(?<=\r)(?!\n)/u)`
fn lines_with_endings(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, _) in text.match_indices(['\r', '\n']) {
        let end = index + 1;
        if text[index..].starts_with("\r\n") || end == text.len() {
            continue;
        }
        lines.push(&text[start..end]);
        start = end;
    }
    lines.push(&text[start..]);
    lines
}

/// Groups an assistant's `★ Insight ───` fences into callouts. `parse` is the processor's own
/// parse.
pub fn remark_assistant_insights(
    parse: &dyn Fn(&str) -> MarkdownAstNode,
    tree: &mut MarkdownAstNode,
    source: &str,
) {
    if !source.contains("★ Insight") {
        return;
    }
    let mut ranges = Vec::new();
    for child in tree.children.iter().flatten() {
        protected_ranges(child, &mut ranges);
    }
    let mut starts = HashSet::new();
    let mut offsets = Vec::new();
    let mut indent = None;
    let (mut original, mut rewritten) = (0, 0);
    let mut output = String::with_capacity(source.len());
    for (index, line) in lines_with_endings(source).into_iter().enumerate() {
        let value = line.trim_end_matches(['\r', '\n']);
        let ending = &line[value.len()..];
        let blocked = ranges.iter().any(|range| {
            (range.start..range.end).contains(&original) && (indent.is_none() || range.code)
        });
        let opening = (indent.is_none() && !blocked)
            .then(|| fence_indent(value, after_insight_title))
            .flatten();
        let closes = indent.is_some() && !blocked && fence_indent(value, Some) == indent;
        let (start, kept, prefix) = if opening.is_some() {
            indent = opening;
            starts.insert(index + 1);
            (">", ending, 0)
        } else if closes {
            indent = None;
            ("", ending, 0)
        } else if indent.is_some() {
            ("> ", line, 2)
        } else {
            ("", line, 0)
        };
        offsets.push(LineOffset {
            original,
            rewritten,
            prefix,
        });
        original += line.encode_utf16().count();
        rewritten += start.len() + kept.encode_utf16().count();
        output.push_str(start);
        output.push_str(kept);
    }
    if starts.is_empty() {
        return;
    }
    let mut children = parse(&output).children;
    for node in children.iter_mut().flatten() {
        let line = node.position.as_ref().map(|position| position.start.line);
        if node.node_type == "blockquote" && line.is_some_and(|line| starts.contains(&line)) {
            if let Some(data) = node.rest.get_mut("data").and_then(Value::as_object_mut) {
                data.shift_remove("hProperties");
            }
            set_h_property(node, "dataAlert", "insight".to_owned());
        }
        restore_lines(node, &offsets);
    }
    tree.children = children;
}

/// Collect the fallback and every theme variant so images are available to all viewers.
/// `render` is `imageSourceProcessor`: the parse, `CHAT_MARKDOWN_REMARK_PLUGINS`, the conversion
/// to HTML nodes and `CHAT_MARKDOWN_REHYPE_PLUGINS`.
pub fn chat_markdown_image_sources(
    render: &dyn Fn(&str) -> MarkdownImageHastNode,
    markdown: &str,
) -> Vec<String> {
    fn visit(node: &MarkdownImageHastNode, sources: &mut Vec<String>) {
        if node.node_type.as_deref() == Some("element") && node.tag_name.as_deref() == Some("img") {
            let property = |name: &str| node.properties.as_ref()?.get(name).cloned();
            let properties = ChatMarkdownImageProperties {
                src: property("src"),
                data_local_src: property("dataLocalSrc"),
                data_dark_src: property("dataDarkSrc"),
                data_light_src: property("dataLightSrc"),
            };
            let is_text = |variant: &Option<Value>| variant.as_ref().is_some_and(Value::is_string);
            let themes = [
                (None, true),
                (Some(ColorScheme::Dark), is_text(&properties.data_dark_src)),
                (
                    Some(ColorScheme::Light),
                    is_text(&properties.data_light_src),
                ),
            ];
            for (theme, _) in themes.into_iter().filter(|(_, present)| *present) {
                let source = chat_markdown_image_source(Some(&properties), theme);
                sources.extend(source.map(|source| source.classified_src));
            }
        }
        for child in node.children.iter().flatten() {
            visit(child, sources);
        }
    }

    let mut sources = Vec::new();
    visit(&render(markdown), &mut sources);
    sources
}

/// An angle destination cannot hold an unescaped `<` or `>`, or end on a lone backslash.
static ANGLE_DESTINATION_CONTENT: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(?:[^\\<>]|\\[^\n\r\u{2028}\u{2029}])*$").ok());

/// Reads a destination from `extractMarkdownLinkHrefs` as the renderer's parser does. `parse` is
/// `linkDestinationProcessor.parse`: Markdown with `remarkKeepWindowsPaths`.
pub fn decode_markdown_link_escapes(parse: &dyn Fn(&str) -> MarkdownAstNode, href: &str) -> String {
    // Only the parser knows character references, so destinations that may have one go through it.
    if href.contains('&') {
        // The extractor drops angle brackets, and only that form keeps an unmatched `)` in the
        // path.
        let angled = ANGLE_DESTINATION_CONTENT
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(href));
        let tree = parse(&if angled {
            format!("[](<{href}>)")
        } else {
            format!("[]({href})")
        });
        let first = |node: MarkdownAstNode| node.children?.into_iter().next();
        let link = first(tree)
            .filter(|node| node.node_type == "paragraph")
            .and_then(first)
            .filter(|node| node.node_type == "link");
        if let Some(url) = link.and_then(|link| link.url) {
            return url;
        }
    }
    if is_windows_absolute_path(href) {
        return href.to_owned();
    }
    let mut decoded = String::with_capacity(href.len());
    let mut characters = href.chars().peekable();
    while let Some(character) = characters.next() {
        let escaped =
            (character == '\\').then(|| characters.next_if(|next| next.is_ascii_punctuation()));
        decoded.push(escaped.flatten().unwrap_or(character));
    }
    decoded
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::cell::RefCell;

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    const URL: &str = "http://localhost:18780";

    fn mdast(tree: Value) -> MarkdownAstNode {
        serde_json::from_value(tree).unwrap()
    }

    fn text(value: &str) -> Value {
        json!({ "type": "text", "value": value })
    }

    fn at(line: usize, column: usize, offset: usize) -> Value {
        json!({ "line": line, "column": column, "offset": offset })
    }

    /// A node of `kind` on one line, `length` units long.
    fn placed(mut node: Value, line: usize, column: usize, offset: usize, length: usize) -> Value {
        node["position"] = json!({
            "start": at(line, column, offset),
            "end": at(line, column + length, offset + length),
        });
        node
    }

    fn parent(kind: &str, children: Vec<Value>) -> Value {
        json!({ "type": kind, "children": children })
    }

    fn link(url: &str, label: Value) -> Value {
        json!({ "type": "link", "url": url, "children": [label] })
    }

    fn units(text: &str) -> usize {
        text.encode_utf16().count()
    }

    /// Text and links one after the other on line 1, with their positions from `offset`.
    fn inline(parts: &[&str], offset: usize) -> Vec<Value> {
        let mut start = offset;
        parts
            .iter()
            .map(|part| {
                let length = units(part);
                let node = placed(text(part), 1, start + 1, start, length);
                let node = if part.starts_with("http") {
                    placed(link(part, node), 1, start + 1, start, length)
                } else {
                    node
                };
                start += length;
                node
            })
            .collect()
    }

    fn no_parse(markdown: &str) -> MarkdownAstNode {
        panic!("parsed {markdown:?}")
    }

    fn shape(node: &MarkdownAstNode) -> String {
        let children: String = node.children.iter().flatten().map(shape).collect();
        match node.node_type.as_str() {
            "text" => node.value.clone().unwrap(),
            "inlineCode" => format!("`{}`", node.value.as_deref().unwrap()),
            "link" => format!("[{children}]({})", node.url.as_deref().unwrap()),
            "strong" => format!("**{children}**"),
            _ => children,
        }
    }

    // markdownPipeline.test.ts:182, its first tree: the parser's nodes are written out here.
    #[test]
    fn a_reparse_closes_the_emphasis_and_keeps_source_positions() {
        let source = format!("第一行\n可以看了：**{URL}**（已重启）。");
        let run_on = format!("{URL}**（已重启）。");
        let parsed = |tab: &str| {
            let strong = json!({
                "type": "strong",
                "position": { "start": at(2, 6, 9), "end": at(2, 32, 35) },
                "children": [placed(link(URL, placed(text(URL), 2, 8, 11, 22)), 2, 8, 11, 22)],
            });
            let before = json!({
                "type": "text",
                "value": "第一行\n可以看了：",
                "position": { "start": at(1, 1, 0), "end": at(2, 6, 9) },
            });
            let after = format!("{tab}（已重启）。");
            let after = placed(text(&after), 2, 32, 35, units(&after));
            vec![before, strong, after]
        };
        let mut tree = mdast(parent(
            "root",
            vec![parent(
                "paragraph",
                vec![
                    json!({
                        "type": "text",
                        "value": "第一行\n可以看了：**",
                        "position": { "start": at(1, 1, 0), "end": at(2, 8, 11) },
                    }),
                    placed(
                        link(&run_on, placed(text(&run_on), 2, 8, 11, units(&run_on))),
                        2,
                        8,
                        11,
                        units(&run_on),
                    ),
                ],
            )],
        ));
        // The mark the URL ran past is after `**`, where the tab goes.
        let parse = |markdown: &str| {
            assert_eq!(
                markdown,
                format!("第一行\n可以看了：**{URL}**\t（已重启）。")
            );
            mdast(parent("root", vec![parent("paragraph", parsed("\t"))]))
        };
        remark_end_autolinks_at_script_punctuation(&parse, &mut tree, &source);
        assert_eq!(
            tree,
            mdast(parent("root", vec![parent("paragraph", parsed(""))]))
        );
    }

    #[test]
    fn a_run_of_urls_takes_a_pass_for_each() {
        let source = "- http://a，http://b，c";
        let marked = RefCell::new(Vec::new());
        let parse = |markdown: &str| {
            marked.borrow_mut().push(markdown.to_owned());
            let parts: &[&str] = if markdown == "http://a\t，http://b，c" {
                &["http://a", "\t，", "http://b，c"]
            } else {
                &["http://a", "\t，", "http://b", "\t，c"]
            };
            mdast(parent("root", vec![parent("paragraph", inline(parts, 0))]))
        };
        let paragraph = parent("paragraph", inline(&["http://a，http://b，c"], 2));
        let mut tree = mdast(parent("root", vec![parent("list", vec![paragraph])]));
        remark_end_autolinks_at_script_punctuation(&parse, &mut tree, source);
        assert_eq!(
            *marked.borrow(),
            ["http://a\t，http://b，c", "http://a\t，http://b\t，c"]
        );
        let ended = inline(&["http://a", "，", "http://b", "，c"], 2);
        let paragraph = parent("paragraph", ended);
        assert_eq!(
            tree,
            mdast(parent("root", vec![parent("list", vec![paragraph])]))
        );
    }

    #[test]
    fn a_block_that_reads_otherwise_alone_is_only_cut() {
        let run_on = format!("{URL}._，b");
        for (kind, before) in [
            ("paragraph", "a\n> "),
            ("paragraph", "a\t"),
            ("paragraph", "`a\n b` "),
            ("tableCell", "`a\\|b` "),
        ] {
            let source = format!("{before}{run_on}");
            let start = units(before);
            let mut tree = mdast(parent(
                "root",
                vec![parent(kind, inline(&[before, &run_on], 0))],
            ));
            remark_end_autolinks_at_script_punctuation(&no_parse, &mut tree, &source);
            let expected = inline(&[before, URL, "._，b"], 0);
            assert_eq!(start + units(URL) + 4, units(&source));
            assert_eq!(tree, mdast(parent("root", vec![parent(kind, expected)])));
        }
    }

    #[test]
    fn a_reparse_that_is_not_the_same_block_is_dropped() {
        let run_on = format!("{URL}，b");
        let reference = json!({ "type": "footnoteReference", "identifier": "n" });
        let code = json!({ "type": "inlineCode", "value": "\t，b" });
        for blocks in [
            vec![],
            vec![parent("heading", vec![])],
            vec![parent("paragraph", vec![]), parent("paragraph", vec![])],
            // Its tab is gone, or is in code.
            vec![parent("paragraph", vec![text(URL)])],
            vec![parent("paragraph", vec![text(URL), code])],
        ] {
            let mut tree = mdast(parent(
                "root",
                vec![parent("paragraph", inline(&[&run_on], 0))],
            ));
            let parse = |_: &str| mdast(parent("root", blocks.clone()));
            remark_end_autolinks_at_script_punctuation(&parse, &mut tree, &run_on);
            assert_eq!(shape(&tree), format!("[{URL}]({URL})，b"));
        }
        let mut children = inline(&[&run_on], 0);
        children.push(reference);
        let mut tree = mdast(parent("root", vec![parent("paragraph", children)]));
        remark_end_autolinks_at_script_punctuation(&no_parse, &mut tree, &run_on);
        assert_eq!(shape(&tree), format!("[{URL}]({URL})，b"));
    }

    // The URLs of markdownPipeline.test.ts:17 whose links carry no position.
    #[test]
    fn a_url_ends_at_script_punctuation_after_ascii_only() {
        for (url, kept) in [
            ("https://example.com/a。下一句", "https://example.com/a"),
            ("https://example.com/a.，下一句", "https://example.com/a"),
            (
                "https://example.com/report، ونسخته",
                "https://example.com/report",
            ),
            (
                "https://example.com/日本語，続き",
                "https://example.com/日本語，続き",
            ),
            (
                "https://zh.wikipedia.org/wiki/北京（城市）",
                "https://zh.wikipedia.org/wiki/北京（城市）",
            ),
            (
                "https://example.com/a%EF%BC%8Cb",
                "https://example.com/a%EF%BC%8Cb",
            ),
        ] {
            let mut tree = mdast(parent(
                "root",
                vec![parent("paragraph", vec![link(url, text(url))])],
            ));
            remark_end_autolinks_at_script_punctuation(&no_parse, &mut tree, &format!("{url}，"));
            let tail = &url[kept.len()..];
            assert_eq!(shape(&tree), format!("[{kept}]({kept}){tail}"));
        }
        let www = "www.example.com/preview。下一句";
        let mut tree = mdast(parent(
            "root",
            vec![parent(
                "paragraph",
                vec![link(&format!("http://{www}"), text(www))],
            )],
        ));
        remark_end_autolinks_at_script_punctuation(&no_parse, &mut tree, www);
        assert_eq!(
            shape(&tree),
            "[www.example.com/preview](http://www.example.com/preview)。下一句"
        );
    }

    #[test]
    fn an_authored_link_keeps_its_script_punctuation() {
        let label = "http://example.com/a，b";
        let source = format!("[{label}]({label})");
        let node = link(label, placed(text(label), 1, 2, 1, units(label)));
        let node = placed(node, 1, 1, 0, units(&source));
        let before = mdast(parent("root", vec![parent("paragraph", vec![node])]));
        let mut tree = before.clone();
        remark_end_autolinks_at_script_punctuation(&no_parse, &mut tree, &source);
        assert_eq!(tree, before);
    }

    fn path_matches(text: &str) -> Vec<AbsoluteFilePathMatch> {
        text.match_indices("/tmp/a.md")
            .map(|(index, path)| AbsoluteFilePathMatch {
                index,
                path: path.to_owned(),
            })
            .collect()
    }

    // The anchors and links of markdownPipeline.test.ts:918.
    #[test]
    fn links_paths_in_prose_outside_links_and_raw_anchors() {
        let html = |value: &str| json!({ "type": "html", "value": value });
        let path = || text("/tmp/a.md");
        for (children, expected) in [
            (
                vec![text("Saved to /tmp/a.md and é/tmp/a.md.")],
                "Saved to [/tmp/a.md](/tmp/a.md) and é[/tmp/a.md](/tmp/a.md).",
            ),
            (vec![path()], "[/tmp/a.md](/tmp/a.md)"),
            (vec![text("no path")], "no path"),
            (
                vec![
                    html("<a title=\"</a>\" href=\"https://example.com\">"),
                    path(),
                    html("</a>"),
                    path(),
                ],
                "/tmp/a.md[/tmp/a.md](/tmp/a.md)",
            ),
            (
                vec![html("<A\n>"), parent("strong", vec![path()]), html("</A >")],
                "**/tmp/a.md**",
            ),
            (
                vec![html("</a>"), html("<abbr>"), path()],
                "[/tmp/a.md](/tmp/a.md)",
            ),
            (vec![link("x", path())], "[/tmp/a.md](x)"),
            (
                vec![json!({ "type": "inlineCode", "value": "/tmp/a.md" })],
                "`/tmp/a.md`",
            ),
        ] {
            let mut tree = mdast(parent("root", vec![parent("paragraph", children)]));
            remark_link_absolute_file_paths(&path_matches, &mut tree);
            assert_eq!(shape(&tree), expected);
        }
    }

    #[test]
    fn code_keeps_its_meta_and_inline_code_outside_links_is_tagged() {
        let mut tree = mdast(parent(
            "root",
            vec![
                json!({ "type": "code", "meta": " title=x ", "data": { "a": 1 } }),
                json!({ "type": "code", "meta": " " }),
                json!({ "type": "inlineCode", "value": "x" }),
                link("C:\\a\\b.md", json!({ "type": "inlineCode", "value": "y" })),
                json!({ "type": "definition", "url": "c:/a.md" }),
                json!({ "type": "image", "url": "C:\\a.png" }),
            ],
        ));
        remark_preserve_code_meta(&mut tree);
        remark_normalize_links_and_tag_inline_code(&mut tree);
        assert_eq!(
            serde_json::to_value(&tree.children).unwrap(),
            json!([
                {
                    "type": "code",
                    "meta": " title=x ",
                    "data": { "a": 1, "hProperties": { "dataCodeMeta": "title=x" } },
                },
                { "type": "code", "meta": " " },
                {
                    "type": "inlineCode",
                    "value": "x",
                    "data": { "hProperties": { "dataInlineCode": "" } },
                },
                link("file:///C:/a/b.md", json!({ "type": "inlineCode", "value": "y" })),
                { "type": "definition", "url": "file:///c:/a.md" },
                { "type": "image", "url": "C:\\a.png" },
            ])
        );
    }

    const RULE: &str = "────────────────────";

    // markdownPipeline.test.ts:306 and 388, over the text the parser gets and one of its nodes.
    #[test]
    fn an_insight_fence_becomes_a_quote_with_the_positions_of_the_source() {
        for wrap in ["", "`"] {
            let fence = format!("{wrap}★ Insight {RULE}{wrap}");
            let source = format!("Before\r\n\n{fence}\ncode\n{wrap}{RULE}{wrap}\nAfter");
            let code = source.find("code").map(|at| units(&source[..at])).unwrap();
            let parse = |markdown: &str| {
                assert_eq!(markdown, "Before\r\n\n>\n> code\n\nAfter");
                mdast(parent(
                    "root",
                    vec![
                        placed(parent("paragraph", vec![]), 1, 1, 0, 6),
                        json!({
                            "type": "blockquote",
                            "position": { "start": at(3, 1, 9), "end": at(4, 7, 17) },
                            "children": [placed(text("code"), 4, 3, 13, 4)],
                        }),
                    ],
                ))
            };
            let mut tree = mdast(parent("root", vec![]));
            remark_assistant_insights(&parse, &mut tree, &source);
            let children = tree.children.unwrap();
            assert_eq!(
                serde_json::to_value(&children[1]).unwrap(),
                json!({
                    "type": "blockquote",
                    "children": [placed(text("code"), 4, 1, code, 4)],
                    "position": { "start": at(3, 1, 9), "end": at(4, 5, code + 4) },
                    "data": { "hProperties": { "dataAlert": "insight" } },
                })
            );
        }
    }

    // The texts of markdownPipeline.test.ts:334, with the ranges their parse protects.
    #[test]
    fn literal_and_nested_insight_examples_stay() {
        let fence = format!("★ Insight {RULE}");
        for (source, kind, lines) in [
            (format!("```text\n{fence}\nliteral\n{RULE}\n```"), "code", 5),
            (
                format!("- ```text\n  {fence}\n  x\n  {RULE}\n  ```"),
                "list",
                5,
            ),
            (
                format!("`example\n{fence}\nliteral\n{RULE}\n`"),
                "inlineCode",
                5,
            ),
            (
                format!("Paragraph.\n    {fence}\n    x\n    {RULE}"),
                "paragraph",
                4,
            ),
            (format!("> {fence}\n> quoted\n> {RULE}"), "blockquote", 3),
        ] {
            let node = json!({
                "type": kind,
                "position": { "start": at(1, 1, 0), "end": at(lines, 2, units(&source)) },
            });
            let mut tree = mdast(parent("root", vec![node]));
            let before = tree.clone();
            remark_assistant_insights(&no_parse, &mut tree, &source);
            assert_eq!(tree, before);
        }
    }

    // The texts of markdownPipeline.test.ts:350.
    #[test]
    fn a_rule_in_code_and_an_open_fence_stay_in_their_quotes() {
        let fence = format!("★ Insight {RULE}");
        let source = format!(
            "## Setup\n\n{fence}\n```text\n{RULE}\n```\n{RULE}\n\n## Setup\n\n{fence}\nStill **streaming**"
        );
        let start = units(&format!("## Setup\n\n{fence}\n"));
        let code = json!({
            "type": "code",
            "position": {
                "start": at(4, 1, start),
                "end": at(6, 4, start + units(&format!("```text\n{RULE}\n```"))),
            },
        });
        let parse = |markdown: &str| {
            assert_eq!(
                markdown,
                format!(
                    "## Setup\n\n>\n> ```text\n> {RULE}\n> ```\n\n\n## Setup\n\n>\n> Still **streaming**"
                )
            );
            mdast(parent("root", vec![]))
        };
        let mut tree = mdast(parent("root", vec![code]));
        remark_assistant_insights(&parse, &mut tree, &source);
        assert_eq!(tree.children, Some(vec![]));
    }

    #[test]
    fn reads_fence_lines_as_the_pattern_does() {
        let opens = |line: &str| fence_indent(line, after_insight_title);
        assert_eq!(opens("★ Insight ───"), Some(0));
        assert_eq!(opens("   `★ Insight \t───` \t"), Some(3));
        for line in [
            "    ★ Insight ───",
            "★ Insight ──",
            "★ Insight───",
            "`★ Insight ───",
            "★ Insight ───`",
            "★ Insight ─── x",
        ] {
            assert_eq!(opens(line), None, "{line}");
        }
        assert_eq!(
            lines_with_endings("a\r\nb\rc\n\nd"),
            ["a\r\n", "b\r", "c\n", "\n", "d"]
        );
        assert_eq!(lines_with_endings("a\n"), ["a\n"]);
    }

    // The images of markdownPipeline.test.ts:880.
    #[test]
    fn collects_the_fallback_and_every_theme_variant() {
        let image = |properties: Value| json!({ "type": "element", "tagName": "img", "properties": properties });
        let render = |markdown: &str| {
            assert_eq!(markdown, "images");
            serde_json::from_value(parent(
                "root",
                vec![
                    parent(
                        "element",
                        vec![image(json!({
                            "src": "docs/light.webp",
                            "alt": "Studio",
                            "dataDarkSrc": "docs/dark.webp",
                        }))],
                    ),
                    image(json!({ "src": "docs/dark.webp", "dataLightSrc": 1 })),
                    image(json!({
                        "dataLocalSrc": "C:\\shots\\light.png",
                        "dataDarkSrc": "file:///C:/shots/dark.png",
                    })),
                    image(json!({ "alt": "none" })),
                ],
            ))
            .unwrap()
        };
        assert_eq!(
            chat_markdown_image_sources(&render, "images"),
            [
                "docs/light.webp",
                "docs/dark.webp",
                "docs/dark.webp",
                "C:/shots/light.png",
                "file:///C:/shots/dark.png",
            ]
        );
    }

    #[test]
    fn decodes_a_destination_and_leaves_references_to_the_parser() {
        for (href, expected) in [
            (r"/a\_b\\c\d", r"/a_b\c\d"),
            (r"C:\a\_b", r"C:\a\_b"),
            ("/plain", "/plain"),
        ] {
            assert_eq!(decode_markdown_link_escapes(&no_parse, href), expected);
        }
        for (href, markdown) in [
            ("/a)&amp;b", "[](</a)&amp;b>)"),
            ("/a<&amp;b", "[](/a<&amp;b)"),
            (r"/a&amp;\", r"[](/a&amp;\)"),
        ] {
            let parse = |text: &str| {
                assert_eq!(text, markdown);
                let node = json!({ "type": "link", "url": "decoded", "children": [] });
                mdast(parent("root", vec![parent("paragraph", vec![node])]))
            };
            assert_eq!(decode_markdown_link_escapes(&parse, href), "decoded");
        }
        let unlinked = |_: &str| mdast(parent("root", vec![parent("paragraph", vec![])]));
        assert_eq!(decode_markdown_link_escapes(&unlinked, r"/a&\_"), "/a&_");
    }
}
