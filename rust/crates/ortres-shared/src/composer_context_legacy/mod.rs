#![allow(dead_code)]

//! Port of `packages/shared/src/composerContextLegacy.ts` lines 1–307 (part 1: parsers and helpers).

pub mod upgrade_legacy_context_message;

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

pub const PLACEHOLDER: &str = "\u{FFFC}";
pub const REVIEW_TOKEN: &str = "\u{E000}";

pub static TRAILING_TERMINAL: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"\n*<terminal_context>\n([\s\S]*)\n</terminal_context>\s*$"));
pub static TRAILING_ELEMENT: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"\n*<element_context>\n([\s\S]*)\n</element_context>\s*$"));
pub static TRAILING_PREVIEW: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"\n*<preview_annotation>\n([\s\S]*)\n</preview_annotation>\s*$"));
pub static REVIEW_OR_CONTEXT_BLOCK: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"<review_comment\b([^>]*)>"));
pub static REVIEW_ATTRIBUTE: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r#"([a-zA-Z][a-zA-Z0-9_-]*)="([^"]*)""#));
pub static LEGACY_MARKERS: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    Regex::new(
        r"<(?:terminal_context|element_context|preview_annotation|review_comment)\b|\u{FFFC}",
    )
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradedLegacyContext {
    pub text: String,
    pub records: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEntry {
    pub header: String,
    pub body: String,
}

fn trim_end_ws(text: &str) -> String {
    text.trim_end().to_owned()
}

pub fn is_review_comment_context_record(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    object.get("kind").and_then(Value::as_str) == Some("review-comment")
        && object.get("version").and_then(Value::as_i64) == Some(1)
        && [
            "contextId",
            "label",
            "sectionId",
            "sectionTitle",
            "filePath",
            "rangeLabel",
            "text",
            "diff",
            "fenceLanguage",
        ]
        .iter()
        .all(|key| object.get(*key).and_then(Value::as_str).is_some())
        && ["startIndex", "endIndex"]
            .iter()
            .all(|key| object.get(*key).and_then(Value::as_i64).is_some())
}

pub fn is_legacy_context_records(records: &[Value]) -> bool {
    records.len() <= 200
        && records.iter().all(|record| {
            record.as_object().is_some_and(|object| {
                ["version", "contextId", "kind", "label"]
                    .iter()
                    .all(|key| object.get(*key).is_some())
            })
        })
}

fn is_terminal_record(record: &Value) -> bool {
    record.get("kind").and_then(Value::as_str) == Some("terminal")
}

pub fn parse_entries(block: &str) -> Option<Vec<ParsedEntry>> {
    let entry_pattern = Regex::new(r"^- (.+):$").ok()?;
    let mut entries: Vec<ParsedEntry> = Vec::new();
    let mut current: Option<(String, Vec<String>)> = None;
    let commit = |entries: &mut Vec<ParsedEntry>, current: &mut Option<(String, Vec<String>)>| {
        if let Some((header, body_lines)) = current.take() {
            entries.push(ParsedEntry {
                header,
                body: trim_end_ws(&body_lines.join("\n")),
            });
        }
    };
    for line in block.split('\n') {
        if let Some(captures) = entry_pattern.captures(line) {
            commit(&mut entries, &mut current);
            current = Some((captures[1].to_owned(), Vec::new()));
            continue;
        }
        if let Some((_, body_lines)) = current.as_mut() {
            if line.starts_with("  ") {
                body_lines.push(line.strip_prefix("  ").unwrap_or(line).to_owned());
            } else if line.trim().is_empty() {
                body_lines.push(String::new());
            } else {
                return None;
            }
        } else if !line.trim().is_empty() {
            return None;
        }
    }
    commit(&mut entries, &mut current);
    Some(entries)
}

fn slugify(text: &str) -> String {
    let whitespace = Regex::new(r"\s+").ok();
    let lower = text.to_lowercase();
    match whitespace {
        Some(pattern) => pattern.replace_all(&lower, "-").into_owned(),
        None => lower,
    }
}

pub fn inline_terminal_label(record: &Value) -> String {
    let label = record
        .get("terminalLabel")
        .and_then(Value::as_str)
        .unwrap_or("");
    let slug = slugify(label.trim());
    let line_start = record.get("lineStart").and_then(Value::as_i64).unwrap_or(0);
    let line_end = record.get("lineEnd").and_then(Value::as_i64).unwrap_or(0);
    let range = if line_start == line_end {
        format!("{line_start}")
    } else {
        format!("{line_start}-{line_end}")
    };
    format!("@{slug}:{range}")
}

pub fn legacy_id(kind: &str, index: i64) -> String {
    format!("legacy_{kind}_{index}")
}

pub fn terminal_record(entry: &ParsedEntry, index: i64) -> Option<Value> {
    let header_re = Regex::new(r"^(.*?) (?:line (\d+)|lines (\d+)-(\d+))$").ok()?;
    let header = header_re.captures(&entry.header)?;
    let terminal_label = header
        .get(1)
        .map(|m| m.as_str())
        .unwrap_or("")
        .trim()
        .to_owned();
    if terminal_label.is_empty() {
        return None;
    }
    let start_text = header.get(2).or_else(|| header.get(3))?.as_str();
    let end_text = header.get(2).or_else(|| header.get(4))?.as_str();
    let line_start: i64 = start_text.parse().ok()?;
    let line_end: i64 = end_text.parse().ok()?;
    let line_prefix = Regex::new(r"^\d+ \| ?").ok()?;
    let text = entry
        .body
        .split('\n')
        .map(|line| line_prefix.replace(line, "").into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    Some(json!({
        "version": 1,
        "contextId": legacy_id("terminal", index),
        "kind": "terminal",
        "label": entry.header,
        "terminalId": slugify(&terminal_label.to_lowercase()),
        "terminalLabel": terminal_label,
        "lineStart": line_start,
        "lineEnd": line_end,
        "text": text,
    }))
}

pub fn parse_source(location: &str) -> Value {
    let pattern = Regex::new(r"^(.*?)(?::(\d+))?(?::(\d+))?$").ok();
    let Some(captures) =
        pattern.and_then(|pattern| pattern.captures(location).map(|c| (c, pattern)))
    else {
        return Value::Null;
    };
    let (captures, _) = captures;
    let file_name = captures.get(1).map(|m| m.as_str()).unwrap_or("");
    if file_name.is_empty() {
        return Value::Null;
    }
    let line = captures
        .get(2)
        .and_then(|m| m.as_str().parse::<i64>().ok())
        .map_or(Value::Null, Value::from);
    let column = captures
        .get(3)
        .and_then(|m| m.as_str().parse::<i64>().ok())
        .map_or(Value::Null, Value::from);
    json!({
        "functionName": null,
        "fileName": file_name,
        "lineNumber": line,
        "columnNumber": column,
    })
}

pub fn element_record(entry: &ParsedEntry, index: i64) -> Option<Value> {
    let header_re = Regex::new(r"^<([^>]+)>").ok()?;
    let inner = header_re
        .captures(&entry.header)?
        .get(1)?
        .as_str()
        .to_owned();
    let mut fields: Map<String, Value> = Map::new();
    let mut sections: HashMap<String, Vec<String>> = HashMap::new();
    let mut section: Option<String> = None;
    let field_re = Regex::new(r"^([a-z]+): (.*)$").ok()?;
    let section_re = Regex::new(r"^(html|styles):$").ok()?;
    for line in entry.body.split('\n') {
        if let Some(current) = &section
            && (line.starts_with("  ") || line.is_empty())
        {
            let part = if line.starts_with("  ") && line.len() >= 2 {
                line[2..].to_owned()
            } else {
                line.to_owned()
            };
            sections.entry(current.clone()).or_default().push(part);
            continue;
        }
        section = None;
        if let Some(captures) = field_re.captures(line) {
            fields.insert(
                captures[1].to_owned(),
                Value::String(captures[2].to_owned()),
            );
            continue;
        }
        if let Some(captures) = section_re.captures(line) {
            let name = captures[1].to_owned();
            sections.insert(name.clone(), Vec::new());
            section = Some(name);
        }
    }
    let section_text = |name: &str| -> String {
        sections
            .get(name)
            .map(|lines| trim_end_ws(&lines.join("\n")))
            .unwrap_or_default()
    };
    let field_string = |name: &str| -> Option<String> {
        fields.get(name).and_then(Value::as_str).map(str::to_owned)
    };
    let component_name = if inner.chars().any(|c| c.is_ascii_uppercase()) {
        Value::String(inner.clone())
    } else {
        Value::Null
    };
    Some(json!({
        "version": 1,
        "contextId": legacy_id("element", index),
        "kind": "element",
        "label": format!("<{inner}>"),
        "pageUrl": field_string("url").unwrap_or_default(),
        "pageTitle": null,
        "tagName": inner.to_lowercase(),
        "selector": field_string("selector").map_or(Value::Null, Value::String),
        "htmlPreview": section_text("html"),
        "componentName": component_name,
        "source": field_string("source").map(|source| parse_source(&source)).unwrap_or(Value::Null),
        "styles": section_text("styles"),
    }))
}

pub fn preview_record(body: &str, index: i64) -> Option<Value> {
    let lines: Vec<&str> = body.split('\n').collect();
    const FIELD_PREFIXES: [&str; 5] = [
        "Preview annotation:",
        "Id: ",
        "Page: ",
        "Comment: ",
        "Targets: ",
    ];
    let delimiter_re =
        Regex::new(r"^</?(?:terminal_context|element_context|preview_annotation|review_comment)\b")
            .ok()?;
    let is_field_start = |line: &str| {
        FIELD_PREFIXES.iter().any(|prefix| line.starts_with(prefix))
            || line == "Requested visual changes:"
            || delimiter_re.is_match(line)
            || line == "The attached screenshot is the annotated preview crop."
    };
    let read = |prefix: &str| -> String {
        let Some(start) = lines.iter().position(|line| line.starts_with(prefix)) else {
            return String::new();
        };
        let mut end = start + 1;
        while end < lines.len() && !is_field_start(lines[end]) {
            end += 1;
        }
        let mut parts: Vec<String> = vec![lines[start][prefix.len()..].to_owned()];
        parts.extend(lines[start + 1..end].iter().map(|line| (*line).to_owned()));
        parts.join("\n").trim().to_owned()
    };
    let style_heading = lines
        .iter()
        .position(|line| *line == "Requested visual changes:");
    let mut style_changes: Vec<Value> = Vec::new();
    if let Some(style_heading) = style_heading {
        for line in &lines[style_heading + 1..] {
            if !line.starts_with("- ") {
                break;
            }
            style_changes.push(Value::String(line[2..].to_owned()));
        }
    }
    let page = read("Page: ");
    let page_lower = page.to_lowercase();
    let page_is_url = page_lower.starts_with("http://") || page_lower.starts_with("https://");
    let elements_re = Regex::new(r"<element_context>\n([\s\S]*?)\n</element_context>").ok()?;
    let mut elements: Vec<Value> = Vec::new();
    for captures in elements_re.captures_iter(body) {
        let entries = parse_entries(&captures[1])?;
        for entry in &entries {
            let record = element_record(entry, elements.len() as i64 + 1)?;
            let mut details = record.as_object().cloned().unwrap_or_default();
            details.remove("version");
            details.remove("contextId");
            details.remove("kind");
            details.remove("label");
            elements.push(Value::Object(details));
        }
    }
    let first_element_page_url = elements
        .first()
        .and_then(|element| element.get("pageUrl"))
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()));
    let page_url = if page_is_url {
        Value::String(page.clone())
    } else {
        Value::String(first_element_page_url.as_str().unwrap_or("").to_owned())
    };
    let page_title = if page_is_url || page.is_empty() {
        Value::Null
    } else {
        Value::String(page.clone())
    };
    let mut out = Map::new();
    out.insert("version".to_owned(), Value::from(1i64));
    out.insert(
        "contextId".to_owned(),
        Value::String(legacy_id("preview-annotation", index)),
    );
    out.insert(
        "kind".to_owned(),
        Value::String("preview-annotation".to_owned()),
    );
    out.insert(
        "label".to_owned(),
        Value::String(if page.is_empty() {
            "Preview annotation".to_owned()
        } else {
            page.clone()
        }),
    );
    out.insert("annotationId".to_owned(), Value::String(read("Id: ")));
    out.insert("pageUrl".to_owned(), page_url);
    out.insert("pageTitle".to_owned(), page_title);
    out.insert("comment".to_owned(), Value::String(read("Comment: ")));
    out.insert("targetSummary".to_owned(), Value::String(read("Targets: ")));
    out.insert("styleChanges".to_owned(), Value::Array(style_changes));
    if !elements.is_empty() {
        out.insert("elements".to_owned(), Value::Array(elements));
    }
    Some(Value::Object(out))
}

pub fn unescape_attribute(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

fn review_fences(body: &str) -> Vec<(usize, String, String)> {
    let mut fences: Vec<(usize, String, String)> = Vec::new();
    let mut offset = 0usize;
    let mut lines: Vec<(usize, &str)> = Vec::new();
    for line in body.split('\n') {
        lines.push((offset, line));
        offset += line.len() + 1;
    }
    let mut index = 0usize;
    while index < lines.len() {
        let (line_start, line) = lines[index];
        if !line.starts_with("```") {
            index += 1;
            continue;
        }
        let fence_ticks = line.chars().take_while(|c| *c == '`').count();
        let after_ticks = &line[fence_ticks..];
        let language: String = after_ticks
            .chars()
            .take_while(|c| !c.is_whitespace() && *c != '`')
            .collect();
        let content_start = line_start + line.len() + 1;
        let closing = format!("\n{}", "`".repeat(fence_ticks));
        let Some(close_at) = body[content_start.min(body.len())..].find(&closing) else {
            index += 1;
            continue;
        };
        let close_index = content_start + close_at;
        let close_nl = close_index;
        let diff = body[content_start.min(body.len())..close_nl].to_owned();
        fences.push((line_start, language, diff));
        // Continue after the closing fence line.
        let close_end = close_index + closing.len();
        while index < lines.len() && lines[index].0 < close_end {
            index += 1;
        }
    }
    fences
}

pub fn review_record(raw_attributes: &str, raw_body: &str, index: i64) -> Option<Value> {
    let attribute_re = REVIEW_ATTRIBUTE.as_ref().ok()?;
    let mut attributes: Map<String, Value> = Map::new();
    for captures in attribute_re.captures_iter(raw_attributes) {
        attributes.insert(
            captures[1].to_owned(),
            Value::String(unescape_attribute(
                captures.get(2).map(|m| m.as_str()).unwrap_or(""),
            )),
        );
    }
    let attribute = |key: &str| -> Option<String> {
        attributes
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let file_path = attribute("filePath")
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())?;
    let section_id = attribute("sectionId")
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())?;
    let start_index =
        attribute("startIndex").filter(|text| text.chars().all(|c| c.is_ascii_digit()))?;
    let end_index =
        attribute("endIndex").filter(|text| text.chars().all(|c| c.is_ascii_digit()))?;
    let start_number: i64 = start_index.parse().ok()?;
    let end_number: i64 = end_index.parse().ok()?;
    let fences = review_fences(raw_body);
    let fence = fences.last();
    let range_label = attribute("rangeLabel")
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "line".to_owned());
    let basename = file_path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(&file_path)
        .to_owned();
    let fence_index = fence.map(|(index, _, _)| *index).unwrap_or(raw_body.len());
    let text = raw_body[..fence_index.min(raw_body.len())]
        .trim()
        .to_owned();
    let diff = fence.map(|(_, _, diff)| diff.clone()).unwrap_or_default();
    let fence_language = fence
        .map(|(_, language, _)| language.trim().to_owned())
        .filter(|language| !language.is_empty())
        .unwrap_or_else(|| "diff".to_owned());
    let section_title = attribute("sectionTitle")
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "Review".to_owned());
    Some(json!({
        "version": 1,
        "contextId": legacy_id("review-comment", index),
        "kind": "review-comment",
        "label": format!("{basename} {range_label}"),
        "sectionId": section_id,
        "sectionTitle": section_title,
        "filePath": file_path,
        "startIndex": start_number.min(end_number),
        "endIndex": start_number.max(end_number),
        "rangeLabel": range_label,
        "text": text,
        "diff": diff,
        "fenceLanguage": fence_language,
    }))
}

pub fn strip_trailing(text: &str, pattern: &Regex) -> Option<(String, String)> {
    let matched = pattern.find(text)?;
    let remaining = text[..matched.start()].trim_end_matches('\n').to_owned();
    Some((remaining, matched.as_str().to_owned()))
}

/// Review source can contain literal closing tags inside its dynamically sized code fence.
pub fn replace_review_blocks(text: &str, replace: impl Fn(&str, &str, &str) -> String) -> String {
    let review_open = match Regex::new(r"<review_comment\b([^>]*)>") {
        Ok(pattern) => pattern,
        Err(_) => return text.to_owned(),
    };
    let context_open =
        match Regex::new(r"(?m)^<(terminal_context|element_context|preview_annotation)>") {
            Ok(pattern) => pattern,
            Err(_) => return text.to_owned(),
        };
    let fence_line = match Regex::new(r"^(`{3,})([^\n]*)$") {
        Ok(pattern) => pattern,
        Err(_) => return text.to_owned(),
    };
    let closing = "</review_comment>";
    let mut parts: Vec<String> = Vec::new();
    let mut consumed = 0usize;
    let mut search_from = 0usize;
    loop {
        let next_review = review_open.find_at(text, search_from);
        let next_context = context_open.find_at(text, search_from);
        let choose_review = match (&next_review, &next_context) {
            (None, None) => break,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (Some(review), Some(context)) => review.start() <= context.start(),
        };
        if choose_review {
            let opening = match &next_review {
                Some(opening) => opening,
                None => break,
            };
            let body_start = opening.end();
            let mut fence_length = 0usize;
            let mut cursor = body_start;
            let mut closed = false;
            while cursor <= text.len() {
                let line_end = text[cursor..]
                    .find('\n')
                    .map(|offset| cursor + offset)
                    .unwrap_or(text.len());
                let line = &text[cursor..line_end];
                let is_review_line = cursor == body_start
                    || text.as_bytes().get(cursor.wrapping_sub(1)) == Some(&b'\n');
                if is_review_line && let Some(captures) = fence_line.captures(line) {
                    let ticks = captures[1].len();
                    let rest = captures.get(2).map(|m| m.as_str()).unwrap_or("");
                    if fence_length == 0 {
                        fence_length = ticks;
                    } else if ticks >= fence_length && rest.trim().is_empty() {
                        fence_length = 0;
                    }
                }
                if fence_length == 0 {
                    let search_end = (line_end + 1).min(text.len());
                    if let Some(relative) = text[cursor..search_end].find(closing) {
                        let close_end = cursor + relative + closing.len();
                        parts.push(text[consumed..opening.start()].to_owned());
                        consumed = close_end;
                        let opening_text = &text[opening.start()..opening.end()];
                        let attributes =
                            &opening_text["<review_comment".len()..opening_text.len() - 1];
                        parts.push(replace(
                            &text[opening.start()..consumed],
                            attributes,
                            &text[body_start..cursor + relative],
                        ));
                        search_from = consumed;
                        closed = true;
                        break;
                    }
                }
                if line_end >= text.len() {
                    break;
                }
                cursor = line_end + 1;
            }
            if !closed {
                break;
            }
        } else {
            let context = match &next_context {
                Some(context) => context,
                None => break,
            };
            let tag = text[context.start() + 1..context.end() - 1].to_owned();
            let closing_tag = format!("\n</{tag}>");
            let Some(relative) = text[context.end()..].find(&closing_tag) else {
                break;
            };
            let end = context.end() + relative + closing_tag.len();
            search_from = end;
            if consumed < end {
                // Context blocks own their payload; skip them entirely.
                consumed = consumed.max(context.start());
            }
        }
    }
    parts.push(text[consumed..].to_owned());
    parts.join("")
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_entries_with_headers_bodies_and_blank_lines() {
        let entries = parse_entries("- Alpha:\n  line one\n  line two\n\n- Beta:\n  only").unwrap();
        assert_eq!(
            entries,
            vec![
                ParsedEntry {
                    header: "Alpha".to_owned(),
                    body: "line one\nline two".to_owned(),
                },
                ParsedEntry {
                    header: "Beta".to_owned(),
                    body: "only".to_owned(),
                },
            ]
        );
        assert_eq!(parse_entries("- Alpha:\n  ok\nnot indented"), None);
        assert_eq!(parse_entries(""), Some(vec![]));
    }

    #[test]
    fn builds_terminal_records_and_inline_labels() {
        let entries = parse_entries("- Build line 3:\n  1 | first\n  2 | second").unwrap();
        let record = terminal_record(&entries[0], 1).unwrap();
        assert_eq!(
            record,
            json!({
                "version": 1, "contextId": "legacy_terminal_1", "kind": "terminal",
                "label": "Build line 3", "terminalId": "build", "terminalLabel": "Build",
                "lineStart": 3, "lineEnd": 3, "text": "first\nsecond"
            })
        );
        assert_eq!(inline_terminal_label(&record), "@build:3");
        let multi = json!({"terminalLabel": " My Build ", "lineStart": 4, "lineEnd": 9});
        assert_eq!(inline_terminal_label(&multi), "@my-build:4-9");
        assert_eq!(legacy_id("terminal", 2), "legacy_terminal_2");

        let range_entries = parse_entries("- Build lines 4-9:\n  1 | only").unwrap();
        let ranged = terminal_record(&range_entries[0], 2).unwrap();
        assert_eq!(ranged["lineStart"], 4);
        assert_eq!(ranged["lineEnd"], 9);
        assert_eq!(
            terminal_record(
                &ParsedEntry {
                    header: "no range".to_owned(),
                    body: String::new()
                },
                1
            ),
            None
        );
    }

    #[test]
    fn parses_source_locations_for_element_records() {
        assert_eq!(
            parse_source("src/app.ts"),
            json!({"functionName": null, "fileName": "src/app.ts", "lineNumber": null, "columnNumber": null})
        );
        assert_eq!(
            parse_source("src/app.ts:12"),
            json!({"functionName": null, "fileName": "src/app.ts", "lineNumber": 12, "columnNumber": null})
        );
        assert_eq!(
            parse_source("src/app.ts:12:3"),
            json!({"functionName": null, "fileName": "src/app.ts", "lineNumber": 12, "columnNumber": 3})
        );
        assert_eq!(parse_source(""), Value::Null);

        let entries = parse_entries(
            "- <Counter>:\n  url: https://example.com\n  selector: .counter\n  source: src/Counter.tsx:4:2\n  html:\n    <div class=\"counter\">hi</div>\n  styles:\n    .counter { color: red; }",
        )
        .unwrap();
        let record = element_record(&entries[0], 1).unwrap();
        assert_eq!(
            record,
            json!({
                "version": 1, "contextId": "legacy_element_1", "kind": "element",
                "label": "<Counter>", "pageUrl": "https://example.com", "pageTitle": null,
                "tagName": "counter", "selector": ".counter",
                "htmlPreview": "<div class=\"counter\">hi</div>",
                "componentName": "Counter",
                "source": {"functionName": null, "fileName": "src/Counter.tsx", "lineNumber": 4, "columnNumber": 2},
                "styles": ".counter { color: red; }"
            })
        );
        let plain = parse_entries("- <div>:\n  url: https://example.com").unwrap();
        let plain_record = element_record(&plain[0], 2).unwrap();
        assert_eq!(plain_record["componentName"], Value::Null);
        assert_eq!(plain_record["source"], Value::Null);
    }

    #[test]
    fn parses_preview_annotations_and_embedded_elements() {
        let body = "Page: Example\nId: ann-1\nComment: Line one\nline two\nTargets: .a, .b\nRequested visual changes:\n- color: red\n- margin: 0";
        let record = preview_record(body, 1).unwrap();
        assert_eq!(record["contextId"], "legacy_preview-annotation_1");
        assert_eq!(record["label"], "Example");
        assert_eq!(record["annotationId"], "ann-1");
        assert_eq!(record["pageTitle"], "Example");
        assert_eq!(record["pageUrl"], "");
        assert_eq!(record["comment"], "Line one\nline two");
        assert_eq!(record["targetSummary"], ".a, .b");
        assert_eq!(record["styleChanges"], json!(["color: red", "margin: 0"]));
        assert!(record.get("elements").is_none());

        let with_url = preview_record("Page: https://example.com/x\nComment: hi", 2).unwrap();
        assert_eq!(with_url["pageUrl"], "https://example.com/x");
        assert_eq!(with_url["pageTitle"], Value::Null);

        let with_element = preview_record(
            "Page: Example\n<element_context>\n- <div>:\n  url: https://page.test\n  html:\n    <p>hi</p>\n</element_context>",
            3,
        )
        .unwrap();
        assert_eq!(with_element["elements"][0]["htmlPreview"], "<p>hi</p>");
        assert_eq!(with_element["pageUrl"], "https://page.test");
    }

    #[test]
    fn parses_review_comments_with_fences_and_attributes() {
        let raw_attributes = r#" sectionId=" s " filePath=" dir\file.tsx " startIndex="9" endIndex="3" rangeLabel=" lines " sectionTitle=" Review " "#;
        let body = "Note &amp; more\n```diff\n+ line\n- line\n```";
        let record = review_record(raw_attributes, body, 1).unwrap();
        assert_eq!(record["label"], "file.tsx lines");
        assert_eq!(record["sectionId"], "s");
        assert_eq!(record["sectionTitle"], "Review");
        assert_eq!(record["filePath"], "dir\\file.tsx");
        assert_eq!(record["startIndex"], 3);
        assert_eq!(record["endIndex"], 9);
        assert_eq!(record["text"], "Note &amp; more");
        assert_eq!(record["diff"], "+ line\n- line");
        assert_eq!(record["fenceLanguage"], "diff");
        assert_eq!(
            unescape_attribute("&lt;a&gt;&quot;x&quot; &amp; y"),
            "<a>\"x\" & y"
        );

        assert_eq!(
            review_record("filePath=\"f\" startIndex=\"1\" endIndex=\"1\"", "x", 1),
            None
        );
        assert_eq!(
            review_record("sectionId=\"s\" startIndex=\"1\" endIndex=\"1\"", "x", 1),
            None
        );
        assert_eq!(
            review_record(
                "filePath=\"f\" sectionId=\"s\" startIndex=\"-1\" endIndex=\"1\"",
                "x",
                1
            ),
            None
        );
        let no_fence = review_record(
            "filePath=\"f.ts\" sectionId=\"s\" startIndex=\"1\" endIndex=\"1\"",
            " only text ",
            2,
        )
        .unwrap();
        assert_eq!(no_fence["diff"], "");
        assert_eq!(no_fence["fenceLanguage"], "diff");
        assert_eq!(no_fence["text"], "only text");
    }

    #[test]
    fn strips_trailing_blocks_and_replaces_review_blocks_around_fences() {
        let pattern = TRAILING_TERMINAL.as_ref().unwrap();
        let stripped = strip_trailing(
            "Prompt\n\n<terminal_context>\n- Build line 1:\n  out\n</terminal_context>",
            pattern,
        )
        .unwrap();
        assert_eq!(stripped.0, "Prompt");
        assert!(stripped.1.starts_with("\n\n<terminal_context>"));
        assert_eq!(strip_trailing("Prompt", pattern), None);

        let text = "Before <review_comment sectionId=\"s\" filePath=\"f.ts\" startIndex=\"1\" endIndex=\"1\">\nNote\n```diff\n+ const tag = \"</review_comment>\";\n```\n</review_comment> after";
        let replaced = replace_review_blocks(text, |_whole, attributes, body| {
            format!("[{}|{}]", attributes.trim(), body.trim())
        });
        assert_eq!(
            replaced,
            "Before [sectionId=\"s\" filePath=\"f.ts\" startIndex=\"1\" endIndex=\"1\"|Note\n```diff\n+ const tag = \"</review_comment>\";\n```] after"
        );
    }

    #[test]
    fn validates_review_records_and_legacy_context_arrays() {
        let record = review_record(
            "filePath=\"f.ts\" sectionId=\"s\" startIndex=\"1\" endIndex=\"2\"",
            "text",
            1,
        )
        .unwrap();
        assert!(is_review_comment_context_record(&record));
        assert!(!is_review_comment_context_record(
            &json!({"kind": "terminal"})
        ));
        assert!(is_legacy_context_records(&[
            json!({"version": 1, "contextId": "c", "kind": "k", "label": "l"})
        ]));
        assert!(!is_legacy_context_records(&[json!("nope")]));
        let too_many: Vec<Value> = (0..201)
            .map(|_| json!({"version": 1, "contextId": "c", "kind": "k", "label": "l"}))
            .collect();
        assert!(!is_legacy_context_records(&too_many));
    }
}
