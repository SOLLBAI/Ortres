//! Server-sent events, reduced to what MCP uses: the `data:` lines of each event.
//! Lines end in CRLF, LF or CR; an empty line ends an event. UTF-8 never encodes
//! CR or LF inside a multi-byte character, so splitting raw bytes is safe.

#[derive(Default)]
pub struct SseParser {
    pending: Vec<u8>,
    data: Vec<String>,
}

impl SseParser {
    /// Feeds raw body bytes; returns the data of every event they complete.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<String> {
        self.pending.extend_from_slice(chunk);
        self.drain(false)
    }

    /// The body ended: a trailing CR now ends its line. An unterminated event is dropped.
    pub fn finish(&mut self) -> Vec<String> {
        self.drain(true)
    }

    fn drain(&mut self, at_end: bool) -> Vec<String> {
        let mut events = Vec::new();
        let mut start = 0;
        while let Some(offset) = self.pending[start..]
            .iter()
            .position(|byte| *byte == b'\n' || *byte == b'\r')
        {
            let end = start + offset;
            let next = if self.pending[end] == b'\n' {
                end + 1
            } else if end + 1 < self.pending.len() {
                if self.pending[end + 1] == b'\n' {
                    end + 2
                } else {
                    end + 1
                }
            } else if at_end {
                end + 1
            } else {
                // A CR at the end of the buffer may be the first half of CRLF.
                break;
            };
            let line = String::from_utf8_lossy(&self.pending[start..end]).into_owned();
            start = next;
            if line.is_empty() {
                if !self.data.is_empty() {
                    let data = self.data.join("\n");
                    self.data.clear();
                    if !data.is_empty() {
                        events.push(data);
                    }
                }
            } else if let Some(value) = line.strip_prefix("data:") {
                self.data.push(value.trim_start().to_string());
            }
        }
        self.pending.drain(..start);
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_events_across_chunks_and_line_endings() {
        let mut parser = SseParser::default();
        assert!(parser.feed(b"event: message\r\ndata: {\"a\"").is_empty());
        assert!(parser.feed(b":1}\r").is_empty());
        assert_eq!(parser.feed(b"\n\r\n"), vec!["{\"a\":1}"]);
        assert_eq!(
            parser.feed(b"data: [1,\ndata:2]\n\nid: 7\n\n"),
            vec!["[1,\n2]"]
        );
        assert_eq!(parser.feed(b"data: x\r\rdata: y\n"), vec!["x"]);
        assert!(parser.finish().is_empty());
    }

    #[test]
    fn keeps_line_separators_inside_json_strings() {
        let mut parser = SseParser::default();
        let event = "data: {\"t\":\"a\u{2028}b\"}\n\n";
        assert_eq!(
            parser.feed(event.as_bytes()),
            vec!["{\"t\":\"a\u{2028}b\"}"]
        );
    }
}
