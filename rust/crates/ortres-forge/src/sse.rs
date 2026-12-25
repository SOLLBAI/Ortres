//! Reads server-sent events from the bytes of a stream.

use std::collections::VecDeque;

/// `Sse.Event`, without the id nobody here reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// `message` when the stream names none.
    pub event: String,
    pub data: String,
}

/// `Sse.decode()`, from the bytes of a stream.
#[derive(Default)]
pub struct SseDecoder {
    line: Vec<u8>,
    event: String,
    data: String,
    /// String code units held in `line` and `data`.
    units: usize,
    skip_line_feed: bool,
    past_first_line: bool,
}

impl SseDecoder {
    pub const MAX_EVENT_SIZE: usize = 10 * 1024 * 1024;

    pub fn feed(&mut self, chunk: &[u8], events: &mut VecDeque<SseEvent>) -> Result<(), String> {
        for byte in chunk {
            let after_return = std::mem::take(&mut self.skip_line_feed);
            match byte {
                b'\n' if after_return => {}
                b'\r' | b'\n' => {
                    self.skip_line_feed = *byte == b'\r';
                    let line = std::mem::take(&mut self.line);
                    self.end_line(&String::from_utf8_lossy(&line), events)?;
                }
                byte => {
                    self.units += match byte {
                        0x80..=0xBF => 0,
                        0xF0.. => 2,
                        _ => 1,
                    };
                    self.line.push(*byte);
                }
            }
        }
        if self.units > Self::MAX_EVENT_SIZE {
            return Err(format!(
                "Pending SSE event exceeded the maximum size of {}",
                Self::MAX_EVENT_SIZE
            ));
        }
        Ok(())
    }

    fn end_line(&mut self, line: &str, events: &mut VecDeque<SseEvent>) -> Result<(), String> {
        let line = if std::mem::replace(&mut self.past_first_line, true) {
            line
        } else {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        };
        if line.is_empty() {
            let mut data = std::mem::take(&mut self.data);
            let mut event = std::mem::take(&mut self.event);
            if data.pop().is_some() {
                if event.is_empty() {
                    event.push_str("message");
                }
                events.push_back(SseEvent { event, data });
            }
        } else {
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            if field == "data" {
                self.data.push_str(value);
                self.data.push('\n');
            } else if field == "event" {
                value.clone_into(&mut self.event);
            } else if field == "retry"
                && !value.is_empty()
                && value.bytes().all(|byte| byte.is_ascii_digit())
            {
                // The peer asks the reader to connect again, which ends this stream.
                return Err("Retry".to_owned());
            }
        }
        self.units = self.data.encode_utf16().count();
        Ok(())
    }
}
