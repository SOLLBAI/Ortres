#![allow(dead_code)]
//! `mcpResponsePayloads.ts` from `packages/shared/src/`.
//!
//! The TypeScript file works on web `Response` / `ReadableStream` objects and Effect
//! streams. In this crate a response body is a `std::io::Read`; `response_payloads`
//! returns a lazy iterator, and dropping the iterator cancels the body by releasing
//! its reader (the same acquire/release contract as `scopedReader`).

use std::io::{ErrorKind, Read};
use std::marker::PhantomData;

use serde_json::Value;

pub const SSE_EVENT_SEPARATOR: &str = r"(?:\r\n|\r(?!\n)|\n){2}";
/// A separator is at most four characters, so one that a new chunk completes starts within the
/// last three characters already read. Scanning only those plus the chunk keeps parsing linear.
pub const SEPARATOR_OVERLAP: usize = 3;

/// JavaScript whitespace for `String.prototype.trimStart` and `trim`.
fn js_is_space(character: char) -> bool {
    matches!(
        character,
        '\t' | '\n' | '\u{000b}' | '\u{000c}' | '\r' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim_start(value: &str) -> &str {
    value.trim_start_matches(js_is_space)
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(js_is_space)
}

/// `sseEventData`: joins the event's `data:` lines, stripping `"data:"` and leading whitespace.
fn sse_event_data(raw_event: &str) -> String {
    let bytes = raw_event.as_bytes();
    let mut data = String::new();
    let mut first = true;
    let mut line_start = 0usize;
    let mut index = 0usize;
    while index <= bytes.len() {
        let at_end = index == bytes.len();
        if at_end || bytes[index] == b'\n' || bytes[index] == b'\r' {
            let line = &raw_event[line_start..index];
            if let Some(rest) = line.strip_prefix("data:") {
                if !first {
                    data.push('\n');
                }
                data.push_str(js_trim_start(rest));
                first = false;
            }
            if at_end {
                break;
            }
            if bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
                index += 2;
            } else {
                index += 1;
            }
            line_start = index;
        } else {
            index += 1;
        }
    }
    data
}

/// `SSE_EVENT_SEPARATOR.exec(text)`: the byte index and length of the first pair of line endings.
fn find_separator(text: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let line_ending = |at: usize| -> Option<usize> {
        match bytes.get(at)? {
            b'\n' => Some(1),
            b'\r' => {
                if bytes.get(at + 1) == Some(&b'\n') {
                    Some(2)
                } else {
                    Some(1)
                }
            }
            _ => None,
        }
    };
    for at in 0..bytes.len() {
        if let Some(first) = line_ending(at)
            && let Some(second) = line_ending(at + first)
        {
            return Some((at, first + second));
        }
    }
    None
}

/// Streaming `TextDecoder` clone: non-fatal UTF-8, removes a leading BOM, keeps incomplete
/// multi-byte sequences between chunks.
struct Utf8Decoder {
    pending: Vec<u8>,
    bom_handled: bool,
}

impl Utf8Decoder {
    fn new() -> Self {
        Self {
            pending: Vec::new(),
            bom_handled: false,
        }
    }

    fn append_valid(bom_handled: &mut bool, output: &mut String, valid: &str) {
        if valid.is_empty() {
            return;
        }
        if !*bom_handled {
            *bom_handled = true;
            if let Some(rest) = valid.strip_prefix('\u{feff}') {
                output.push_str(rest);
            } else {
                output.push_str(valid);
            }
        } else {
            output.push_str(valid);
        }
    }

    /// `decoder.decode(chunk, { stream })`: `stream = false` is the final flush.
    fn decode(&mut self, chunk: &[u8], stream: bool) -> String {
        self.pending.extend_from_slice(chunk);
        let mut output = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(valid) => {
                    Self::append_valid(&mut self.bom_handled, &mut output, valid);
                    self.pending.clear();
                    break;
                }
                Err(error) => {
                    let valid_up_to = error.valid_up_to();
                    if valid_up_to > 0 {
                        let valid =
                            std::str::from_utf8(&self.pending[..valid_up_to]).unwrap_or_default();
                        Self::append_valid(&mut self.bom_handled, &mut output, valid);
                    }
                    match error.error_len() {
                        Some(invalid_len) => {
                            output.push('\u{fffd}');
                            self.bom_handled = true;
                            let consumed = valid_up_to + invalid_len;
                            self.pending.drain(..consumed);
                        }
                        None => {
                            if stream {
                                if valid_up_to > 0 {
                                    self.pending.drain(..valid_up_to);
                                }
                            } else {
                                output.push('\u{fffd}');
                                self.bom_handled = true;
                                self.pending.clear();
                            }
                            break;
                        }
                    }
                }
            }
        }
        output
    }
}

/// The `last N` character boundary of `text`: `text[..boundary]` is scanned and the rest is
/// kept as the overlap (`text.slice(0, max(0, text.length - SEPARATOR_OVERLAP))`).
fn overlap_boundary(text: &str, keep: usize) -> usize {
    let total = text.chars().count();
    if total <= keep {
        return 0;
    }
    text.char_indices()
        .nth(total - keep)
        .map_or(text.len(), |(index, _)| index)
}

/// `sseDataLines`: yields each completed event's data, one at a time, as chunks arrive.
struct SseDataLines<R> {
    reader: R,
    decoder: Utf8Decoder,
    event_parts: String,
    unscanned: String,
    /// The rest of the current chunk while the separator loop is suspended at a yield.
    text: String,
    scanning: bool,
    done: bool,
}

/// `sseDataLines(reader)`.
fn sse_data_lines<R: Read>(reader: R) -> SseDataLines<R> {
    SseDataLines {
        reader,
        decoder: Utf8Decoder::new(),
        event_parts: String::new(),
        unscanned: String::new(),
        text: String::new(),
        scanning: false,
        done: false,
    }
}

impl<R: Read> SseDataLines<R> {
    fn read_chunk(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        loop {
            match self.reader.read(buffer) {
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                result => return result,
            }
        }
    }
}

impl<R: Read> Iterator for SseDataLines<R> {
    type Item = Result<String, std::io::Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        loop {
            if !self.scanning {
                let mut buffer = [0u8; 8192];
                let count = match self.read_chunk(&mut buffer) {
                    Ok(count) => count,
                    Err(error) => {
                        self.done = true;
                        return Some(Err(error));
                    }
                };
                if count == 0 {
                    // `sseDataLines` returns on `done` without flushing the decoder or event.
                    self.done = true;
                    return None;
                }
                let decoded = self.decoder.decode(&buffer[..count], true);
                let mut text = std::mem::take(&mut self.unscanned);
                text.push_str(&decoded);
                self.text = text;
                self.scanning = true;
            }
            while let Some((index, length)) = find_separator(&self.text) {
                self.event_parts.push_str(&self.text[..index]);
                let raw_event = std::mem::take(&mut self.event_parts);
                let data = sse_event_data(&raw_event);
                self.text = self.text[index + length..].to_string();
                if !data.is_empty() {
                    return Some(Ok(data));
                }
            }
            let scanned_length = overlap_boundary(&self.text, SEPARATOR_OVERLAP);
            self.event_parts.push_str(&self.text[..scanned_length]);
            self.unscanned = self.text[scanned_length..].to_string();
            self.text.clear();
            self.scanning = false;
        }
    }
}

/// `readText`: reads the whole body with the streaming decoder and flushes at EOF.
fn read_text<R: Read>(reader: &mut R) -> std::io::Result<String> {
    let mut decoder = Utf8Decoder::new();
    let mut text = String::new();
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => {
                text.push_str(&decoder.decode(&[], false));
                return Ok(text);
            }
            Ok(count) => text.push_str(&decoder.decode(&buffer[..count], true)),
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

/// `scopedReader`: takes ownership of the reader; dropping it releases the body (cancel).
fn scoped_reader<R: Read>(body: R) -> R {
    body
}

/// `discardResponseBody`: cancels/releases the body without reading it.
pub fn discard_response_body<R>(body: Option<R>) {
    let _ = body;
}

enum PayloadSource<R, F> {
    Sse {
        lines: SseDataLines<R>,
        on_error: F,
    },
    Json {
        reader: Option<R>,
        on_error: Option<F>,
    },
}

struct ResponsePayloadIter<R, F, E> {
    source: Option<PayloadSource<R, F>>,
    marker: PhantomData<fn() -> E>,
}

impl<R: Read, F: FnMut(String) -> E, E> Iterator for ResponsePayloadIter<R, F, E> {
    type Item = Result<Value, E>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut source = self.source.take()?;
        match &mut source {
            PayloadSource::Sse { lines, on_error } => {
                let outcome = match lines.next() {
                    None => None,
                    Some(Err(error)) => Some(Err(on_error(error.to_string()))),
                    Some(Ok(data)) => match serde_json::from_str::<Value>(&data) {
                        Ok(value) => Some(Ok(value)),
                        Err(error) => Some(Err(on_error(error.to_string()))),
                    },
                };
                if let Some(Ok(value)) = outcome {
                    self.source = Some(source);
                    return Some(Ok(value));
                }
                outcome
            }
            PayloadSource::Json { reader, on_error } => {
                let mut reader = reader.take()?;
                let mut on_error = on_error.take()?;
                match read_text(&mut reader) {
                    Err(error) => Some(Err(on_error(error.to_string()))),
                    Ok(text) => {
                        if js_trim(&text).is_empty() {
                            None
                        } else {
                            match serde_json::from_str::<Value>(&text) {
                                Ok(value) => Some(Ok(value)),
                                Err(error) => Some(Err(on_error(error.to_string()))),
                            }
                        }
                    }
                }
            }
        }
    }
}

/// `responsePayloads`: JSON payloads from an MCP HTTP response. `content_type` is the
/// response's `content-type` header (or `None`); `on_error` maps a failure cause to `E`.
pub fn response_payloads<R, F, E>(
    status: u16,
    content_type: Option<&str>,
    body: Option<R>,
    on_error: F,
) -> impl Iterator<Item = Result<Value, E>>
where
    R: Read,
    F: FnMut(String) -> E,
{
    if status == 202 || status == 204 {
        discard_response_body(body);
        return ResponsePayloadIter {
            source: None,
            marker: PhantomData,
        };
    }
    let Some(body) = body else {
        return ResponsePayloadIter {
            source: None,
            marker: PhantomData,
        };
    };
    let media_type = content_type.unwrap_or("");
    let media_type = media_type.split(';').next().unwrap_or("");
    let media_type = js_trim(media_type).to_lowercase();
    let source = if media_type == "text/event-stream" {
        PayloadSource::Sse {
            lines: sse_data_lines(scoped_reader(body)),
            on_error,
        }
    } else {
        PayloadSource::Json {
            reader: Some(scoped_reader(body)),
            on_error: Some(on_error),
        }
    };
    ResponsePayloadIter {
        source: Some(source),
        marker: PhantomData,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io;
    use std::sync::{Arc, Mutex, MutexGuard};

    struct ChunkedReader {
        chunks: Vec<Vec<u8>>,
        index: usize,
        offset: usize,
    }

    impl ChunkedReader {
        fn new(chunks: Vec<Vec<u8>>) -> Self {
            Self {
                chunks,
                index: 0,
                offset: 0,
            }
        }
    }

    impl Read for ChunkedReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            loop {
                let Some(chunk) = self.chunks.get(self.index) else {
                    return Ok(0);
                };
                if self.offset >= chunk.len() {
                    self.index += 1;
                    self.offset = 0;
                    continue;
                }
                let remaining = &chunk[self.offset..];
                let count = remaining.len().min(buffer.len());
                buffer[..count].copy_from_slice(&remaining[..count]);
                self.offset += count;
                if self.offset >= chunk.len() {
                    self.index += 1;
                    self.offset = 0;
                }
                return Ok(count);
            }
        }
    }

    struct StepReader {
        bytes: Vec<u8>,
        offset: usize,
        step: usize,
    }

    impl Read for StepReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.offset >= self.bytes.len() {
                return Ok(0);
            }
            let remaining = self.bytes.len() - self.offset;
            let count = remaining.min(self.step).min(buffer.len());
            buffer[..count].copy_from_slice(&self.bytes[self.offset..self.offset + count]);
            self.offset += count;
            Ok(count)
        }
    }

    fn payload_values<R: Read>(content_type: &str, body: R) -> Vec<Value> {
        let mut values = Vec::new();
        let mut error: Option<String> = None;
        for item in
            response_payloads::<R, _, String>(200, Some(content_type), Some(body), |cause| cause)
        {
            match item {
                Ok(value) => values.push(value),
                Err(cause) => {
                    if error.is_none() {
                        error = Some(cause);
                    }
                }
            }
        }
        assert!(error.is_none(), "unexpected payload error: {error:?}");
        values
    }

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        match mutex.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    #[test]
    fn reads_sse_line_endings_across_byte_chunk_boundaries_without_splitting_crlf() {
        for separator in [
            "\n\n", "\r\r", "\r\n\r\n", "\r\n\n", "\n\r", "\n\r\n", "\r\r\n", "\r\n\r",
        ] {
            for data_line_separator in ["\n", "\r", "\r\n"] {
                let body = format!(
                    concat!(
                        ": keep-alive{separator}",
                        "data: {{\"id\":1,{data_separator}data: \"result\":{{\"text\":\"café😀\"}}}}{separator}",
                        "data: {{\"id\":2,\"result\":{{}}}}\n\n",
                        "data: {{\"id\":3}}"
                    ),
                    separator = separator,
                    data_separator = data_line_separator,
                );
                let bytes = body.as_bytes().to_vec();
                for cut in 0..=bytes.len() {
                    let reader =
                        ChunkedReader::new(vec![bytes[..cut].to_vec(), bytes[cut..].to_vec()]);
                    let payloads = payload_values("text/event-stream", reader);
                    assert_eq!(
                        payloads,
                        vec![
                            json!({"id": 1, "result": {"text": "café😀"}}),
                            json!({"id": 2, "result": {}}),
                        ],
                        "{separator:?} {data_line_separator:?} {cut}"
                    );
                }
            }
            let body = format!("data: {{\"id\":4}}{separator}");
            let reader = ChunkedReader::new(vec![body.into_bytes()]);
            let mut payloads = response_payloads::<_, _, String>(
                200,
                Some("text/event-stream"),
                Some(reader),
                |cause| cause,
            );
            let first = match payloads.next() {
                Some(Ok(value)) => Some(value),
                _ => None,
            };
            assert_eq!(first, Some(json!({"id": 4})));
        }
    }

    #[test]
    fn reads_a_multi_megabyte_sse_event_delivered_in_small_chunks() {
        let text = "x".repeat(8 * 1024 * 1024);
        let payload = json!({"id": 1, "result": {"text": text}});
        let bytes = format!("data: {payload}\n\n").into_bytes();
        let reader = StepReader {
            bytes,
            offset: 0,
            step: 256,
        };
        let payloads = payload_values("text/event-stream", reader);
        assert_eq!(payloads, vec![payload]);
    }

    #[test]
    fn picks_the_sse_reader_from_the_media_type_alone_whatever_its_case() {
        let body = br#"data: {"id":1}

"#
        .to_vec();
        let payloads = payload_values(
            "Text/Event-Stream; charset=utf-8",
            ChunkedReader::new(vec![body]),
        );
        assert_eq!(payloads, vec![json!({"id": 1})]);

        let body = br#"{"jsonrpc":"2.0","id":1,"result":{}}"#.to_vec();
        let payloads = payload_values(
            r#"application/json; profile="https://example.com/Text/Event-Stream""#,
            ChunkedReader::new(vec![body]),
        );
        assert_eq!(
            payloads,
            vec![json!({"jsonrpc": "2.0", "id": 1, "result": {}})]
        );
    }

    #[derive(Default)]
    struct BodyState {
        locked: bool,
        released: bool,
    }

    struct ControlledBody {
        state: Arc<Mutex<BodyState>>,
    }

    impl ControlledBody {
        fn new() -> (Self, Arc<Mutex<BodyState>>) {
            let state = Arc::new(Mutex::new(BodyState {
                locked: true,
                released: false,
            }));
            (
                Self {
                    state: Arc::clone(&state),
                },
                state,
            )
        }
    }

    impl Drop for ControlledBody {
        fn drop(&mut self) {
            let mut state = lock(&self.state);
            state.locked = false;
            state.released = true;
        }
    }

    impl Read for ControlledBody {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            Ok(0)
        }
    }

    struct ControlledController {
        state: Arc<Mutex<BodyState>>,
    }

    impl ControlledController {
        fn enqueue(&self, _bytes: &[u8]) -> Result<(), ()> {
            let state = lock(&self.state);
            if state.locked || state.released {
                Err(())
            } else {
                Ok(())
            }
        }
    }

    fn assert_stalled_body_released_on_interrupt(content_type: &str) {
        let (body, state) = ControlledBody::new();
        let controller = ControlledController {
            state: Arc::clone(&state),
        };
        let payloads = response_payloads::<ControlledBody, _, String>(
            200,
            Some(content_type),
            Some(body),
            |cause| cause,
        );
        // Interrupting the consumer drops the stream, which cancels and releases the body.
        drop(payloads);
        assert!(
            controller.enqueue(b"late response bytes").is_err(),
            "interrupted MCP response must stop accepting body bytes"
        );
        let state = lock(&state);
        assert!(
            !state.locked,
            "interrupted MCP response must release its body"
        );
    }

    #[test]
    fn releases_a_stalled_text_event_stream_response_body_when_its_consumer_is_interrupted() {
        assert_stalled_body_released_on_interrupt("text/event-stream");
    }

    #[test]
    fn releases_a_stalled_application_json_response_body_when_its_consumer_is_interrupted() {
        assert_stalled_body_released_on_interrupt("application/json");
    }
}
