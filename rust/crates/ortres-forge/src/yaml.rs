//! The subset of YAML that front matter and issue templates use.

use std::collections::BTreeMap;

/// Minimal YAML document value for frontmatter parsing (`parseYamlDocument` subset).
#[derive(Debug, Clone, PartialEq)]
pub enum YamlValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Sequence(Vec<YamlValue>),
    Mapping(BTreeMap<String, YamlValue>),
}

/// The document as JSON, for readers that decode it with serde.
pub fn parse_yaml(source: &str) -> Result<serde_json::Value, ()> {
    parse_yaml_document_top(source).map(yaml_to_json)
}

/// Parses a YAML document where a repeated key keeps its last value, as GitHub reads issue forms.
pub fn parse_yaml_allow_duplicate_keys(source: &str) -> Result<serde_json::Value, ()> {
    let mut parser = YamlParser::new(source);
    parser.unique_keys = false;
    parser.parse_document().map(yaml_to_json)
}

fn yaml_to_json(value: YamlValue) -> serde_json::Value {
    use serde_json::Value;
    match value {
        YamlValue::Null => Value::Null,
        YamlValue::Bool(value) => Value::Bool(value),
        // Integral numbers must decode into integer fields, as they pass `Schema.Int`.
        YamlValue::Number(value) if value.fract() == 0.0 && value.abs() < 9e15 => {
            Value::from(value as i64)
        }
        YamlValue::Number(value) => Value::from(value),
        YamlValue::String(value) => Value::String(value),
        YamlValue::Sequence(items) => Value::Array(items.into_iter().map(yaml_to_json).collect()),
        YamlValue::Mapping(entries) => Value::Object(
            entries
                .into_iter()
                .map(|(key, value)| (key, yaml_to_json(value)))
                .collect(),
        ),
    }
}

/// Parses a YAML document into the top-level value; `Err(())` on syntax errors
/// mirroring the JS `yaml` parser throwing.
pub fn parse_yaml_document_top(source: &str) -> Result<YamlValue, ()> {
    let mut parser = YamlParser::new(source);
    parser.parse_document()
}

struct YamlParser {
    lines: Vec<String>,
    pos: usize,
    unique_keys: bool,
}

impl YamlParser {
    fn new(source: &str) -> Self {
        Self {
            lines: source.lines().map(str::to_string).collect(),
            pos: 0,
            unique_keys: true,
        }
    }

    fn parse_document(&mut self) -> Result<YamlValue, ()> {
        self.skip_blank_and_comments();
        if self
            .lines
            .get(self.pos)
            .is_some_and(|line| line.trim_end() == "---")
        {
            self.pos += 1;
            self.skip_blank_and_comments();
        }
        if self.pos >= self.lines.len() {
            return Ok(YamlValue::Null);
        }
        let value = self.parse_block(0)?;
        self.skip_blank_and_comments();
        // A line no block took is a syntax error, or YAML this parser cannot read.
        if self.pos < self.lines.len() {
            return Err(());
        }
        Ok(value)
    }

    fn skip_blank_and_comments(&mut self) {
        while self.pos < self.lines.len() {
            let trimmed = self.lines[self.pos].trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    /// Whether the next line is a `- ` entry at `indent`.
    fn at_entry(&self, indent: usize) -> bool {
        self.lines.get(self.pos).is_some_and(|line| {
            leading_spaces(line) == indent && is_sequence_entry(&line[indent..])
        })
    }

    fn parse_block(&mut self, min_indent: usize) -> Result<YamlValue, ()> {
        self.skip_blank_and_comments();
        let Some(line) = self.lines.get(self.pos) else {
            return Ok(YamlValue::Null);
        };
        let indent = leading_spaces(line);
        if indent < min_indent {
            return Ok(YamlValue::Null);
        }
        let content = line[indent..].to_string();
        if is_sequence_entry(&content) {
            return self.parse_sequence(indent);
        }
        if !content.starts_with(['[', '{']) && split_yaml_key(&content).is_some() {
            return self.parse_mapping(indent);
        }
        self.pos += 1;
        match min_indent.checked_sub(1) {
            Some(parent_indent) => self.parse_value(content.trim(), parent_indent),
            None => parse_yaml_scalar(strip_yaml_comment(content.trim()).trim()),
        }
    }

    /// The value that starts after a key or a dash, on a line indented by `indent`.
    fn parse_value(&mut self, rest: &str, indent: usize) -> Result<YamlValue, ()> {
        if rest.starts_with(['|', '>']) {
            return self.parse_block_scalar(indent, rest);
        }
        let value = strip_yaml_comment(rest).trim();
        // A comment ends a plain scalar, and only plain scalars are folded here.
        if value != rest || value.starts_with(['"', '\'', '[', '{']) {
            return parse_yaml_scalar(value);
        }
        parse_yaml_scalar(&self.fold_plain(value, indent))
    }

    /// A plain scalar with the more-indented lines that continue it.
    fn fold_plain(&mut self, first: &str, indent: usize) -> String {
        let mut folded = first.to_string();
        let mut breaks = 0;
        for at in self.pos..self.lines.len() {
            let line = &self.lines[at];
            let trimmed = line.trim();
            if trimmed.is_empty() {
                breaks += 1;
                continue;
            }
            if leading_spaces(line) <= indent || trimmed.starts_with('#') {
                break;
            }
            let part = strip_yaml_comment(trimmed).trim_end();
            if breaks == 0 {
                folded.push(' ');
            } else {
                folded.push_str(&"\n".repeat(breaks));
            }
            folded.push_str(part);
            breaks = 0;
            self.pos = at + 1;
            if part.len() != trimmed.len() {
                break;
            }
        }
        folded
    }

    fn parse_sequence(&mut self, indent: usize) -> Result<YamlValue, ()> {
        let mut items = Vec::new();
        loop {
            self.skip_blank_and_comments();
            if !self.at_entry(indent) {
                break;
            }
            let after = self.lines[self.pos][indent + 1..].to_string();
            let item = after.trim();
            if item.is_empty() || item.starts_with('#') {
                self.pos += 1;
                items.push(self.parse_block(indent + 1)?);
            } else if is_sequence_entry(item)
                || (!item.starts_with(['[', '{']) && split_yaml_key(item).is_some())
            {
                // `- key: value` opens a mapping whose keys align past the dash.
                let item_indent = indent + 1 + (after.len() - after.trim_start().len());
                self.lines[self.pos] = format!("{}{}", " ".repeat(item_indent), after.trim_start());
                items.push(self.parse_block(item_indent)?);
            } else {
                self.pos += 1;
                items.push(self.parse_value(item, indent)?);
            }
        }
        Ok(YamlValue::Sequence(items))
    }

    fn parse_mapping(&mut self, indent: usize) -> Result<YamlValue, ()> {
        let mut map = BTreeMap::new();
        loop {
            self.skip_blank_and_comments();
            let Some(line) = self.lines.get(self.pos) else {
                break;
            };
            if leading_spaces(line) != indent {
                break;
            }
            let Some((key, rest)) = split_yaml_key(&line[indent..]) else {
                break;
            };
            let rest = rest.trim().to_string();
            self.pos += 1;
            let value = if rest.is_empty() || rest.starts_with('#') {
                self.skip_blank_and_comments();
                // A list may sit at its key's own indent.
                if self.at_entry(indent) {
                    self.parse_sequence(indent)?
                } else {
                    self.parse_block(indent + 1)?
                }
            } else {
                self.parse_value(&rest, indent)?
            };
            if map.insert(key, value).is_some() && self.unique_keys {
                return Err(());
            }
        }
        Ok(YamlValue::Mapping(map))
    }

    /// `|` and `>` with their chomping and indentation indicators.
    fn parse_block_scalar(&mut self, parent_indent: usize, header: &str) -> Result<YamlValue, ()> {
        let literal = header.starts_with('|');
        let mut chomping = None;
        let mut block_indent = None;
        let mut indicators = header[1..].chars();
        for indicator in indicators.by_ref() {
            match indicator {
                '-' | '+' if chomping.is_none() => chomping = Some(indicator),
                '1'..='9' if block_indent.is_none() => {
                    let width = indicator.to_digit(10).ok_or(())?;
                    block_indent = Some(parent_indent + width as usize);
                }
                ' ' | '\t' => break,
                _ => return Err(()),
            }
        }
        let comment = indicators.as_str().trim();
        if !comment.is_empty() && !comment.starts_with('#') {
            return Err(());
        }

        let mut body: Vec<&str> = Vec::new();
        while let Some(line) = self.lines.get(self.pos) {
            if line.trim().is_empty() {
                body.push(block_indent.and_then(|at| line.get(at..)).unwrap_or(""));
            } else {
                let indent = leading_spaces(line);
                if indent <= parent_indent || block_indent.is_some_and(|at| indent < at) {
                    break;
                }
                let at = *block_indent.get_or_insert(indent);
                body.push(&line[at..]);
            }
            self.pos += 1;
        }
        let trailing = body.iter().rev().take_while(|line| line.is_empty()).count();
        body.truncate(body.len() - trailing);

        let mut value = String::new();
        let mut breaks = 0;
        // Whether the last line with text was indented further than the block.
        let mut previous = None;
        for line in body {
            if line.is_empty() {
                breaks += 1;
                continue;
            }
            let more = line.starts_with([' ', '\t']);
            let newlines = match previous {
                None => breaks,
                Some(previous) if literal || previous || more => breaks + 1,
                Some(_) => breaks,
            };
            if newlines == 0 && previous.is_some() {
                value.push(' ');
            }
            value.push_str(&"\n".repeat(newlines));
            value.push_str(line);
            breaks = 0;
            previous = Some(more);
        }
        let ending = match chomping {
            Some('-') => 0,
            Some(_) => trailing + usize::from(previous.is_some()),
            None => usize::from(previous.is_some()),
        };
        value.push_str(&"\n".repeat(ending));
        Ok(YamlValue::String(value))
    }
}

fn leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|b| *b == b' ').count()
}

fn is_sequence_entry(content: &str) -> bool {
    content == "-" || content.starts_with("- ") || content.starts_with("-\t")
}

/// Splits `key: rest` where `:` is followed by space/end. Returns `(key, rest_after_colon)`.
fn split_yaml_key(content: &str) -> Option<(String, &str)> {
    if let Some(quote) = content.chars().next().filter(|c| matches!(c, '"' | '\'')) {
        let rest = &content[1..];
        let end = rest.find(quote)?;
        let key = &rest[..end];
        let after = &rest[end + 1..];
        let after = after.strip_prefix(':')?;
        if after.is_empty() || after.starts_with([' ', '\t']) {
            return Some((key.to_string(), after));
        }
        return None;
    }
    let bytes = content.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b':' => {
                let after = &content[i + 1..];
                if after.is_empty() || after.starts_with([' ', '\t']) {
                    let key = content[..i].trim().to_string();
                    if key.is_empty() {
                        return None;
                    }
                    return Some((key, after));
                }
                return None;
            }
            b'#' if i > 0 && (bytes[i - 1] == b' ' || bytes[i - 1] == b'\t') => return None,
            _ => i += 1,
        }
    }
    None
}

fn strip_yaml_comment(value: &str) -> &str {
    let bytes = value.as_bytes();
    // A quote inside a plain scalar is an ordinary character.
    let quoted = value.starts_with(['"', '\'', '[', '{']);
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if in_double => i += 1,
            b'\'' | b'"' if !quoted => {}
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single
                && !in_double
                && i > 0
                && (bytes[i - 1] == b' ' || bytes[i - 1] == b'\t') =>
            {
                return &value[..i];
            }
            _ => {}
        }
        i += 1;
    }
    value
}

fn parse_yaml_scalar(text: &str) -> Result<YamlValue, ()> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed == "~" || trimmed.eq_ignore_ascii_case("null") {
        return Ok(YamlValue::Null);
    }
    if trimmed.starts_with('[') {
        return parse_yaml_flow_sequence(trimmed);
    }
    if trimmed.starts_with('{') {
        return parse_yaml_flow_mapping(trimmed);
    }
    if trimmed.starts_with('"') {
        return parse_double_quoted(trimmed).map(YamlValue::String);
    }
    if trimmed.starts_with('\'') {
        return parse_single_quoted(trimmed).map(YamlValue::String);
    }
    match trimmed.to_lowercase().as_str() {
        "true" => return Ok(YamlValue::Bool(true)),
        "false" => return Ok(YamlValue::Bool(false)),
        _ => {}
    }
    if let Ok(n) = trimmed.parse::<f64>() {
        // YAML 1.2 numbers: plain integers/floats only (no leading-zero rules needed here).
        if trimmed
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit() || c == '-' || c == '+')
            && trimmed
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))
        {
            return Ok(YamlValue::Number(n));
        }
    }
    // A plain scalar containing ': ' is a YAML error (mapping values are not allowed here).
    if contains_colon_space(trimmed) {
        return Err(());
    }
    Ok(YamlValue::String(trimmed.to_string()))
}

fn parse_double_quoted(text: &str) -> Result<String, ()> {
    let mut out = String::new();
    let mut chars = text[1..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Ok(out),
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => return Err(()),
            },
            other => out.push(other),
        }
    }
    Err(())
}

fn parse_single_quoted(text: &str) -> Result<String, ()> {
    let mut out = String::new();
    let mut chars = text[1..].chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\'' {
            if chars.peek() == Some(&'\'') {
                chars.next();
                out.push('\'');
            } else {
                return Ok(out);
            }
        } else {
            out.push(c);
        }
    }
    Err(())
}

fn parse_yaml_flow_sequence(text: &str) -> Result<YamlValue, ()> {
    let inner = text.strip_prefix('[').ok_or(())?;
    let inner = inner.strip_suffix(']').ok_or(())?;
    let inner = inner.trim();
    if inner.is_empty() {
        return Ok(YamlValue::Sequence(Vec::new()));
    }
    let items = split_flow_items(inner)?;
    let mut values = Vec::new();
    for item in items {
        values.push(parse_yaml_scalar(item.trim())?);
    }
    Ok(YamlValue::Sequence(values))
}

fn parse_yaml_flow_mapping(text: &str) -> Result<YamlValue, ()> {
    let inner = text.strip_prefix('{').ok_or(())?;
    let inner = inner.strip_suffix('}').ok_or(())?;
    let inner = inner.trim();
    let mut map = BTreeMap::new();
    if inner.is_empty() {
        return Ok(YamlValue::Mapping(map));
    }
    for pair in split_flow_items(inner)? {
        let Some((key, value)) = pair.split_once(':') else {
            return Err(());
        };
        map.insert(
            key.trim().trim_matches(['"', '\'']).to_string(),
            parse_yaml_scalar(value.trim())?,
        );
    }
    Ok(YamlValue::Mapping(map))
}

fn split_flow_items(inner: &str) -> Result<Vec<String>, ()> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut depth = 0i32;
    for c in inner.chars() {
        match c {
            '\'' if !in_double => {
                in_single = !in_single;
                current.push(c);
            }
            '"' if !in_single => {
                in_double = !in_double;
                current.push(c);
            }
            '[' | '{' if !in_single && !in_double => {
                depth += 1;
                current.push(c);
            }
            ']' | '}' if !in_single && !in_double => {
                depth -= 1;
                if depth < 0 {
                    return Err(());
                }
                current.push(c);
            }
            ',' if !in_single && !in_double && depth == 0 => {
                items.push(current.clone());
                current.clear();
            }
            _ => current.push(c),
        }
    }
    if in_single || in_double || depth != 0 {
        return Err(());
    }
    if !current.trim().is_empty() || !items.is_empty() {
        items.push(current);
    }
    Ok(items)
}

pub fn contains_colon_space(scalar: &str) -> bool {
    let bytes = scalar.as_bytes();
    bytes
        .windows(2)
        .any(|w| w[0] == b':' && (w[1] == b' ' || w[1] == b'\t'))
}
