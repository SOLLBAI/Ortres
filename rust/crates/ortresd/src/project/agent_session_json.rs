#![allow(dead_code)]
//! Port of `apps/server/src/project/AgentSessionJson.ts`.
//!
//! `createTranscriptJsonSelector` walks the Effect `SchemaAST`, which has no Rust port yet, so
//! it is left out (see QUESTIONS in the report). The streaming reader, the path type and the limit
//! error are ported.

use serde_json::{Map, Value};

const DEFAULT_MAX_DEPTH: usize = 128;
const DEPTH_LIMIT_MESSAGE: &str = "Transcript JSON nesting exceeds the depth limit";

/// `JsonPath`: object keys, array indices, or `null`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonPathSegment {
    String(String),
    Number(usize),
    Null,
}

pub type JsonPath = Vec<JsonPathSegment>;

/// TS `TranscriptJsonLimitError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptJsonLimitError {
    pub message: String,
}

impl std::fmt::Display for TranscriptJsonLimitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for TranscriptJsonLimitError {}

fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

enum Scanned<T> {
    Done(usize, T),
    NeedMore,
    Invalid,
}

fn hex4(chars: &[char], start: usize) -> Option<u32> {
    let mut value = 0u32;
    for &ch in &chars[start..start + 4] {
        value = value * 16 + ch.to_digit(16)?;
    }
    Some(value)
}

fn scan_string(chars: &[char], start: usize, eof: bool) -> Scanned<String> {
    let len = chars.len();
    let mut index = start + 1;
    let mut out = String::new();
    loop {
        if index >= len {
            return if eof {
                Scanned::Invalid
            } else {
                Scanned::NeedMore
            };
        }
        let ch = chars[index];
        if ch == '"' {
            return Scanned::Done(index + 1, out);
        }
        if ch != '\\' {
            if (ch as u32) < 0x20 {
                return Scanned::Invalid;
            }
            out.push(ch);
            index += 1;
            continue;
        }
        if index + 1 >= len {
            return if eof {
                Scanned::Invalid
            } else {
                Scanned::NeedMore
            };
        }
        match chars[index + 1] {
            '"' => {
                out.push('"');
                index += 2;
            }
            '\\' => {
                out.push('\\');
                index += 2;
            }
            '/' => {
                out.push('/');
                index += 2;
            }
            'b' => {
                out.push('\u{8}');
                index += 2;
            }
            'f' => {
                out.push('\u{c}');
                index += 2;
            }
            'n' => {
                out.push('\n');
                index += 2;
            }
            'r' => {
                out.push('\r');
                index += 2;
            }
            't' => {
                out.push('\t');
                index += 2;
            }
            'u' => {
                if index + 6 > len {
                    return if eof {
                        Scanned::Invalid
                    } else {
                        Scanned::NeedMore
                    };
                }
                let Some(code) = hex4(chars, index + 2) else {
                    return Scanned::Invalid;
                };
                index += 6;
                if (0xD800..=0xDBFF).contains(&code) {
                    // A high surrogate is valid JSON on its own; a low surrogate escape completes it.
                    if index < len && chars[index] == '\\' {
                        if index + 1 >= len {
                            return if eof {
                                Scanned::Invalid
                            } else {
                                Scanned::NeedMore
                            };
                        }
                        if chars[index + 1] == 'u' {
                            if index + 6 > len {
                                return if eof {
                                    Scanned::Invalid
                                } else {
                                    Scanned::NeedMore
                                };
                            }
                            let Some(low) = hex4(chars, index + 2) else {
                                return Scanned::Invalid;
                            };
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let combined = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                out.push(char::from_u32(combined).unwrap_or('\u{FFFD}'));
                                index += 6;
                                continue;
                            }
                        }
                    }
                    out.push('\u{FFFD}');
                    continue;
                }
                if (0xDC00..=0xDFFF).contains(&code) {
                    out.push('\u{FFFD}');
                } else if let Some(ch) = char::from_u32(code) {
                    out.push(ch);
                } else {
                    return Scanned::Invalid;
                }
            }
            _ => return Scanned::Invalid,
        }
    }
}

fn scan_exponent(chars: &[char], after_e: usize, eof: bool) -> Scanned<usize> {
    let len = chars.len();
    let mut index = after_e + 1;
    if index >= len {
        return if eof {
            Scanned::Invalid
        } else {
            Scanned::NeedMore
        };
    }
    if chars[index] == '+' || chars[index] == '-' {
        index += 1;
        if index >= len {
            return if eof {
                Scanned::Invalid
            } else {
                Scanned::NeedMore
            };
        }
    }
    if !chars[index].is_ascii_digit() {
        return Scanned::Invalid;
    }
    while index < len && chars[index].is_ascii_digit() {
        index += 1;
    }
    if index >= len && !eof {
        return Scanned::NeedMore;
    }
    Scanned::Done(index, index)
}

fn scan_number(chars: &[char], start: usize, eof: bool) -> Scanned<String> {
    let len = chars.len();
    let mut index = start;
    if chars[index] == '-' {
        index += 1;
        if index >= len {
            return if eof {
                Scanned::Invalid
            } else {
                Scanned::NeedMore
            };
        }
    }
    match chars[index] {
        '0' => index += 1,
        digit if digit.is_ascii_digit() => {
            index += 1;
            while index < len && chars[index].is_ascii_digit() {
                index += 1;
            }
        }
        _ => return Scanned::Invalid,
    }
    if index >= len {
        return if eof {
            Scanned::Done(index, chars[start..index].iter().collect())
        } else {
            Scanned::NeedMore
        };
    }
    if chars[index] == '.' {
        index += 1;
        if index >= len {
            return if eof {
                Scanned::Invalid
            } else {
                Scanned::NeedMore
            };
        }
        if !chars[index].is_ascii_digit() {
            return Scanned::Invalid;
        }
        while index < len && chars[index].is_ascii_digit() {
            index += 1;
        }
        if index >= len {
            return if eof {
                Scanned::Done(index, chars[start..index].iter().collect())
            } else {
                Scanned::NeedMore
            };
        }
    }
    if chars[index] == 'e' || chars[index] == 'E' {
        match scan_exponent(chars, index, eof) {
            Scanned::Done(end, _) => index = end,
            Scanned::NeedMore => return Scanned::NeedMore,
            Scanned::Invalid => return Scanned::Invalid,
        }
    }
    Scanned::Done(index, chars[start..index].iter().collect())
}

fn scan_literal(chars: &[char], start: usize, eof: bool, literal: &str) -> Scanned<()> {
    let expected: Vec<char> = literal.chars().collect();
    let available = chars.len() - start;
    let compared = available.min(expected.len());
    for (offset, want) in expected.iter().enumerate().take(compared) {
        if chars[start + offset] != *want {
            return Scanned::Invalid;
        }
    }
    if compared < expected.len() {
        return if eof {
            Scanned::Invalid
        } else {
            Scanned::NeedMore
        };
    }
    Scanned::Done(start + expected.len(), ())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseState {
    Value,
    AfterRoot,
    ObjectKeyOrEnd,
    ObjectKey,
    ObjectColon,
    ObjectValue,
    ObjectCommaOrEnd,
    ArrayValueOrEnd,
    ArrayValue,
    ArrayCommaOrEnd,
}

enum ContainerKind {
    Object { map: Map<String, Value> },
    Array { items: Vec<Value> },
}

struct Frame {
    kind: ContainerKind,
    /// The current key of an object or index of an array, used for the next child's path.
    key: JsonPathSegment,
    path: JsonPath,
    selected: bool,
}

type ReserveFn = Box<dyn FnMut(usize) -> Result<(), TranscriptJsonLimitError>>;
type SelectPathFn = Box<dyn Fn(&JsonPath) -> bool>;
type TopLevelStringFn = Box<dyn FnMut(&str, &str)>;

/// `createTranscriptJsonReader`'s returned `{ write, finish }` object.
pub struct TranscriptJsonReader {
    reserve: ReserveFn,
    select_path: SelectPathFn,
    max_depth: usize,
    on_top_level_string: Option<TopLevelStringFn>,
    buffer: Vec<char>,
    pos: usize,
    state: ParseState,
    stack: Vec<Frame>,
    root: Option<Value>,
    complete: bool,
    malformed: bool,
}

/// `createTranscriptJsonReader`. The optional `options` object's fields are passed directly:
/// `maxDepth` (default 128) and `onTopLevelString`.
pub fn create_transcript_json_reader(
    reserve: ReserveFn,
    select_path: SelectPathFn,
    max_depth: Option<usize>,
    on_top_level_string: Option<TopLevelStringFn>,
) -> TranscriptJsonReader {
    TranscriptJsonReader {
        reserve,
        select_path,
        max_depth: max_depth.unwrap_or(DEFAULT_MAX_DEPTH),
        on_top_level_string,
        buffer: Vec::new(),
        pos: 0,
        state: ParseState::Value,
        stack: Vec::new(),
        root: None,
        complete: false,
        malformed: false,
    }
}

impl TranscriptJsonReader {
    fn reserve_bytes(&mut self, bytes: usize) -> Result<(), TranscriptJsonLimitError> {
        (self.reserve)(bytes)
    }

    fn begin_value(&self) -> (JsonPath, bool) {
        if let Some(parent) = self.stack.last() {
            if parent.selected {
                let mut path = parent.path.clone();
                path.push(parent.key.clone());
                let selected = (self.select_path)(&path);
                (path, selected)
            } else {
                (Vec::new(), false)
            }
        } else {
            let path = Vec::new();
            let selected = (self.select_path)(&path);
            (path, selected)
        }
    }

    fn start_container(&mut self, object: bool) -> Result<(), TranscriptJsonLimitError> {
        if self.stack.len() + 1 > self.max_depth {
            return Err(TranscriptJsonLimitError {
                message: DEPTH_LIMIT_MESSAGE.to_string(),
            });
        }
        let (path, selected) = self.begin_value();
        if selected {
            self.reserve_bytes(64)?;
        }
        self.stack.push(Frame {
            kind: if object {
                ContainerKind::Object { map: Map::new() }
            } else {
                ContainerKind::Array { items: Vec::new() }
            },
            key: if object {
                JsonPathSegment::Null
            } else {
                JsonPathSegment::Number(0)
            },
            path,
            selected,
        });
        self.state = if object {
            ParseState::ObjectKeyOrEnd
        } else {
            ParseState::ArrayValueOrEnd
        };
        Ok(())
    }

    fn deliver(&mut self, value: Option<Value>, string_callback: Option<(String, String)>) {
        if let Some((key, text)) = string_callback
            && let Some(callback) = self.on_top_level_string.as_mut()
        {
            callback(&key, &text);
        }
        if self.stack.is_empty() {
            if let Some(value) = value {
                self.root = Some(value);
            }
            self.complete = true;
            self.state = ParseState::AfterRoot;
            return;
        }
        self.state = deliver_to_parent(&mut self.stack, value);
    }

    fn close_container(&mut self, object: bool) -> Result<(), TranscriptJsonLimitError> {
        let Some(frame) = self.stack.pop() else {
            self.malformed = true;
            return Ok(());
        };
        let matches = matches!(
            (&frame.kind, object),
            (ContainerKind::Object { .. }, true) | (ContainerKind::Array { .. }, false)
        );
        if !matches {
            self.malformed = true;
            return Ok(());
        }
        if frame.selected {
            self.reserve_bytes(64)?;
        }
        let value = if frame.selected {
            Some(match frame.kind {
                ContainerKind::Object { map } => Value::Object(map),
                ContainerKind::Array { items } => Value::Array(items),
            })
        } else {
            None
        };
        if self.stack.is_empty() {
            if let Some(value) = value {
                self.root = Some(value);
            }
            self.complete = true;
            self.state = ParseState::AfterRoot;
        } else {
            self.state = deliver_to_parent(&mut self.stack, value);
        }
        Ok(())
    }

    fn consume(&mut self, eof: bool) -> Result<(), TranscriptJsonLimitError> {
        if self.malformed {
            return Ok(());
        }
        loop {
            while self.pos < self.buffer.len()
                && matches!(self.buffer[self.pos], ' ' | '\t' | '\n' | '\r')
            {
                self.pos += 1;
            }
            if self.state == ParseState::AfterRoot {
                if self.pos < self.buffer.len() {
                    self.malformed = true;
                }
                return Ok(());
            }
            if self.pos >= self.buffer.len() {
                return Ok(());
            }
            let ch = self.buffer[self.pos];
            match self.state {
                ParseState::Value
                | ParseState::ObjectValue
                | ParseState::ArrayValue
                | ParseState::ArrayValueOrEnd => {
                    if ch == ']' && self.state == ParseState::ArrayValueOrEnd {
                        self.pos += 1;
                        self.close_container(false)?;
                        continue;
                    }
                    match ch {
                        '{' => {
                            self.pos += 1;
                            self.start_container(true)?;
                        }
                        '[' => {
                            self.pos += 1;
                            self.start_container(false)?;
                        }
                        '"' => match scan_string(&self.buffer, self.pos, eof) {
                            Scanned::NeedMore => return Ok(()),
                            Scanned::Invalid => {
                                self.malformed = true;
                                return Ok(());
                            }
                            Scanned::Done(end, text) => {
                                let (_, selected) = self.begin_value();
                                if selected {
                                    self.reserve_bytes(64)?;
                                    self.reserve_bytes(64 + 2 * utf16_len(&text))?;
                                }
                                let callback = if selected
                                    && self.stack.len() == 1
                                    && let JsonPathSegment::String(key) = &self.stack[0].key
                                {
                                    Some((key.clone(), text.clone()))
                                } else {
                                    None
                                };
                                self.pos = end;
                                let value = if selected {
                                    Some(Value::String(text))
                                } else {
                                    None
                                };
                                self.deliver(value, callback);
                            }
                        },
                        '-' | '0'..='9' => match scan_number(&self.buffer, self.pos, eof) {
                            Scanned::NeedMore => return Ok(()),
                            Scanned::Invalid => {
                                self.malformed = true;
                                return Ok(());
                            }
                            Scanned::Done(end, raw) => {
                                let (_, selected) = self.begin_value();
                                let value = if selected {
                                    self.reserve_bytes(64)?;
                                    self.reserve_bytes(64 + 2 * raw.chars().count())?;
                                    match serde_json::from_str::<Value>(&raw) {
                                        Ok(value) => Some(value),
                                        Err(_) => {
                                            self.malformed = true;
                                            return Ok(());
                                        }
                                    }
                                } else {
                                    None
                                };
                                self.pos = end;
                                self.deliver(value, None);
                            }
                        },
                        't' | 'f' | 'n' => {
                            let (literal, literal_value) = match ch {
                                't' => ("true", Value::Bool(true)),
                                'f' => ("false", Value::Bool(false)),
                                _ => ("null", Value::Null),
                            };
                            match scan_literal(&self.buffer, self.pos, eof, literal) {
                                Scanned::NeedMore => return Ok(()),
                                Scanned::Invalid => {
                                    self.malformed = true;
                                    return Ok(());
                                }
                                Scanned::Done(end, ()) => {
                                    let (_, selected) = self.begin_value();
                                    if selected {
                                        self.reserve_bytes(64)?;
                                    }
                                    self.pos = end;
                                    let value = if selected { Some(literal_value) } else { None };
                                    self.deliver(value, None);
                                }
                            }
                        }
                        _ => {
                            self.malformed = true;
                            return Ok(());
                        }
                    }
                }
                ParseState::ObjectKeyOrEnd | ParseState::ObjectKey => {
                    if ch == '}' && self.state == ParseState::ObjectKeyOrEnd {
                        self.pos += 1;
                        self.close_container(true)?;
                        continue;
                    }
                    if ch != '"' {
                        self.malformed = true;
                        return Ok(());
                    }
                    match scan_string(&self.buffer, self.pos, eof) {
                        Scanned::NeedMore => return Ok(()),
                        Scanned::Invalid => {
                            self.malformed = true;
                            return Ok(());
                        }
                        Scanned::Done(end, key) => {
                            let Some(frame) = self.stack.last_mut() else {
                                self.malformed = true;
                                return Ok(());
                            };
                            frame.key = JsonPathSegment::String(key.clone());
                            if !key.is_empty() {
                                self.reserve_bytes(2 * utf16_len(&key))?;
                            }
                            self.pos = end;
                            self.state = ParseState::ObjectColon;
                        }
                    }
                }
                ParseState::ObjectColon => {
                    if ch == ':' {
                        self.pos += 1;
                        self.state = ParseState::ObjectValue;
                    } else {
                        self.malformed = true;
                        return Ok(());
                    }
                }
                ParseState::ObjectCommaOrEnd => {
                    if ch == ',' {
                        self.pos += 1;
                        self.state = ParseState::ObjectKey;
                    } else if ch == '}' {
                        self.pos += 1;
                        self.close_container(true)?;
                    } else {
                        self.malformed = true;
                        return Ok(());
                    }
                }
                ParseState::ArrayCommaOrEnd => {
                    if ch == ',' {
                        self.pos += 1;
                        self.state = ParseState::ArrayValue;
                    } else if ch == ']' {
                        self.pos += 1;
                        self.close_container(false)?;
                    } else {
                        self.malformed = true;
                        return Ok(());
                    }
                }
                ParseState::AfterRoot => return Ok(()),
            }
        }
    }

    /// `write`: feed the next chunk of the transcript.
    pub fn write(&mut self, chunk: &str) -> Result<(), TranscriptJsonLimitError> {
        if self.malformed {
            return Ok(());
        }
        self.buffer.extend(chunk.chars());
        self.consume(false)
    }

    /// `finish`: ends the input and returns the projected value when the transcript was complete.
    pub fn finish(&mut self) -> Option<Value> {
        if self.consume(true).is_err() {
            return None;
        }
        if self.malformed || !self.complete {
            return None;
        }
        self.root.clone()
    }
}

/// Attaches a completed child value to the open container and returns the state to resume in.
fn deliver_to_parent(stack: &mut [Frame], value: Option<Value>) -> ParseState {
    let Some(frame) = stack.last_mut() else {
        return ParseState::AfterRoot;
    };
    match &mut frame.kind {
        ContainerKind::Object { map } => {
            if frame.selected
                && let (JsonPathSegment::String(key), Some(value)) = (&frame.key, value)
            {
                map.insert(key.clone(), value);
            }
            ParseState::ObjectCommaOrEnd
        }
        ContainerKind::Array { items } => {
            if frame.selected
                && let Some(value) = value
            {
                items.push(value);
            }
            if let JsonPathSegment::Number(index) = frame.key {
                frame.key = JsonPathSegment::Number(index + 1);
            }
            ParseState::ArrayCommaOrEnd
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::{
        JsonPath, JsonPathSegment, TranscriptJsonLimitError, create_transcript_json_reader,
    };

    fn read_result(
        text: &str,
        size: usize,
        select: impl Fn(&JsonPath) -> bool + 'static,
    ) -> Result<Option<Value>, TranscriptJsonLimitError> {
        let mut reader =
            create_transcript_json_reader(Box::new(|_bytes| Ok(())), Box::new(select), None, None);
        let chars: Vec<char> = text.chars().collect();
        let mut offset = 0usize;
        while offset < chars.len() {
            let end = (offset + size).min(chars.len());
            let chunk: String = chars[offset..end].iter().collect();
            reader.write(&chunk)?;
            offset = end;
        }
        Ok(reader.finish())
    }

    fn read(text: &str, size: usize) -> Option<Value> {
        read_result(text, size, |_| true).expect("write succeeds")
    }

    #[test]
    fn matches_json_parse_across_character_boundaries() {
        let texts = [
            r#"{"a":1,"a":2,"b":"before","b":"after"}"#,
            r#"{"a":{"x":1},"a":{"y":2},"b":[],"c":{}}"#,
            r#"{"a":[null,true,false,1,-2.3e4,"😀\u0061\\\"",{},[],[1,2]]}"#,
            r#"{"a":"s","a":null,"b":null,"b":"s","c":0,"c":false}"#,
            r#"{"__proto__":{"polluted":true},"constructor":1,"__proto__":2}"#,
        ];
        for size in [1usize, 2, 7, 64, 1024] {
            for text in texts {
                let expected: Value = serde_json::from_str(text).unwrap();
                assert_eq!(read(text, size), Some(expected), "size {size} text {text}");
            }
        }
    }

    #[test]
    fn projects_siblings_and_array_elements_without_merging_repeated_parent_objects() {
        let text = r#"{"message":{"usage":{"input":100},"content":"large"},"message":{"usage":{"output":5},"content":[1,2]},"rows":[{"keep":1,"drop":2},{"keep":3}],"drop":{"keep":4}}"#;
        let projected = read_result(text, 1, |path| {
            if matches!(path.first(), Some(JsonPathSegment::String(key)) if key == "drop") {
                return false;
            }
            !path.iter().any(|segment| {
                matches!(segment, JsonPathSegment::String(key) if key == "content" || key == "drop")
            })
        })
        .expect("write succeeds");
        assert_eq!(
            projected,
            Some(json!({
                "message": {"usage": {"output": 5}},
                "rows": [{"keep": 1}, {"keep": 3}],
            }))
        );
    }

    #[test]
    fn rejects_malformed_input() {
        for text in [
            r#"{"a":"#,
            r#"{"a":1} trailing"#,
            r#"{"a":1}{"a":2}"#,
            r#"{"a":"bad\x"}"#,
            r#"{"a":[1,]}"#,
        ] {
            assert_eq!(read(text, 1), None, "text {text}");
        }
    }

    #[test]
    fn retains_the_import_allocation_and_depth_limits() {
        let mut limited = create_transcript_json_reader(
            Box::new(|_bytes| {
                Err(TranscriptJsonLimitError {
                    message: "budget".to_string(),
                })
            }),
            Box::new(|_| true),
            None,
            None,
        );
        let error = limited.write(r#"{"a":1}"#).unwrap_err();
        assert_eq!(error.message, "budget");

        let nested = format!("{}0{}", "[".repeat(129), "]".repeat(129));
        let error = read_result(&nested, 10, |_| true).unwrap_err();
        assert_eq!(
            error.message,
            "Transcript JSON nesting exceeds the depth limit"
        );
    }
}
