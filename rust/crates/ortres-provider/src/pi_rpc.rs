use serde_json::{Map, Value};

pub const MAX_PI_RECORD_CHARS: usize = 232_084_864;
pub const PI_ERROR_DETAIL_MAX_CHARS: usize = 200;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PiFramed {
    pub lines: Vec<String>,
    pub dropped_lengths: Vec<usize>,
}

pub struct PiJsonlFramer {
    buffer: String,
    buffer_units: usize,
    dropping: bool,
    max: usize,
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

impl PiJsonlFramer {
    pub fn new() -> Self {
        Self::with_max(MAX_PI_RECORD_CHARS)
    }

    pub fn with_max(max_record_chars: usize) -> Self {
        Self {
            buffer: String::new(),
            buffer_units: 0,
            dropping: false,
            max: max_record_chars,
        }
    }

    pub fn push(&mut self, chunk: &str) -> PiFramed {
        let mut lines = Vec::new();
        let mut dropped_lengths = Vec::new();
        let mut start = 0usize;
        let chunk_len = chunk.len();
        // We need to iterate over char boundaries to find \n
        while start < chunk_len {
            let remaining = &chunk[start..];
            let newline_pos = remaining.find('\n');
            let end = match newline_pos {
                Some(pos) => start + pos,
                None => chunk_len,
            };
            let segment = &chunk[start..end];
            let segment_units = utf16_len(segment);

            if !self.dropping {
                if self.buffer_units + segment_units > self.max {
                    dropped_lengths.push(self.buffer_units + segment_units);
                    self.buffer.clear();
                    self.buffer_units = 0;
                    self.dropping = true;
                } else {
                    self.buffer.push_str(segment);
                    self.buffer_units += segment_units;
                }
            }

            if newline_pos.is_none() {
                break;
            }

            if !self.dropping && !self.buffer.is_empty() {
                let line = if self.buffer.ends_with('\r') {
                    self.buffer[..self.buffer.len() - 1].to_owned()
                } else {
                    self.buffer.clone()
                };
                // Empty lines never emitted? Spec says empty lines are never emitted. But CR handling says buffer holding only \r is non-empty, emitted as "".
                // So we need to emit even if after stripping \r we get "". The check is buffer non-empty before strip.
                lines.push(line);
            }
            self.buffer.clear();
            self.buffer_units = 0;
            self.dropping = false;
            start = end + 1; // skip \n
        }
        PiFramed {
            lines,
            dropped_lengths,
        }
    }
}

impl Default for PiJsonlFramer {
    fn default() -> Self {
        Self::new()
    }
}

pub fn parse_pi_record(line: &str) -> Option<Map<String, Value>> {
    let v: Value = serde_json::from_str(line).ok()?;
    match v {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

pub fn summarize_pi_error(error: &Value) -> String {
    let text = match error {
        Value::String(s) => s.clone(),
        _ => serde_json::to_string(error).unwrap_or_else(|_| "null".to_owned()),
    };
    let len = utf16_len(&text);
    if len > PI_ERROR_DETAIL_MAX_CHARS {
        // Keep longest prefix of whole chars that fits in 200 units, then append …
        let mut kept_units = 0usize;
        let mut kept_chars = 0usize;
        for ch in text.chars() {
            let ch_units = ch.len_utf16();
            if kept_units + ch_units > PI_ERROR_DETAIL_MAX_CHARS {
                break;
            }
            kept_units += ch_units;
            kept_chars += 1;
        }
        let prefix: String = text.chars().take(kept_chars).collect();
        format!("{prefix}…")
    } else {
        text
    }
}

pub fn describe_pi_stdout_closure(exit_code: Option<i64>) -> String {
    match exit_code {
        None => "pi process closed stdout".to_owned(),
        Some(code) => format!("pi process exited with code {code}"),
    }
}

pub fn pi_record_string<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    let obj = input.as_object()?;
    obj.get(key)?.as_str()
}

pub fn pi_record_number(input: &Value, key: &str) -> Option<f64> {
    let obj = input.as_object()?;
    let n = obj.get(key)?.as_f64()?;
    if n.is_finite() { Some(n) } else { None }
}

pub fn find_reported_pi_model(slug: &str, reported_models: &Value) -> Option<(String, String)> {
    let arr = reported_models.as_array()?;
    for model in arr {
        if let (Some(provider), Some(id)) = (
            pi_record_string(model, "provider"),
            pi_record_string(model, "id"),
        ) && format!("{provider}/{id}") == slug
        {
            return Some((provider.to_owned(), id.to_owned()));
        }
    }
    None
}

pub fn resolve_pi_model_slug(slug: &str, reported_models: &Value) -> Option<(String, String)> {
    if let Some(found) = find_reported_pi_model(slug, reported_models) {
        return Some(found);
    }
    let idx = slug.find('/')?;
    if idx == 0 || idx == slug.len() - 1 {
        return None;
    }
    Some((slug[..idx].to_owned(), slug[idx + 1..].to_owned()))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reassemble_records() {
        let mut framer = PiJsonlFramer::new();
        let r1 = framer.push("{\"type\":\"agent_");
        assert!(r1.lines.is_empty());
        let r2 = framer.push(
            "start\"}\r\n{\"type\":\"agent_settled\"}\nnot json\n{\"type\":\"queue_update\"}\n",
        );
        assert_eq!(
            r2.lines,
            vec![
                "{\"type\":\"agent_start\"}",
                "{\"type\":\"agent_settled\"}",
                "not json",
                "{\"type\":\"queue_update\"}"
            ]
        );
        assert!(r2.dropped_lengths.is_empty());
        assert_eq!(
            parse_pi_record(&r2.lines[0]).unwrap().get("type").unwrap(),
            "agent_start"
        );
        assert_eq!(
            parse_pi_record(&r2.lines[1]).unwrap().get("type").unwrap(),
            "agent_settled"
        );
        assert!(parse_pi_record(&r2.lines[2]).is_none());
        assert_eq!(
            parse_pi_record(&r2.lines[3]).unwrap().get("type").unwrap(),
            "queue_update"
        );
    }

    #[test]
    fn dropping_small_size() {
        let mut framer = PiJsonlFramer::with_max(64);
        let head = "{\"type\":\"must_not_emit\",\"text\":\"";
        assert_eq!(utf16_len(head), 32);
        let r1 = framer.push(head);
        assert!(r1.lines.is_empty() && r1.dropped_lengths.is_empty());

        let r2 = framer.push(&"x".repeat(16));
        assert!(r2.lines.is_empty() && r2.dropped_lengths.is_empty());

        let r3 = framer.push(&"x".repeat(16));
        assert!(r3.lines.is_empty() && r3.dropped_lengths.is_empty());

        let r4 = framer.push(&"x".repeat(16));
        assert_eq!(r4.dropped_lengths, vec![80]);
        assert!(r4.lines.is_empty());

        let r5 = framer.push(&format!(
            "{}{}",
            "x".repeat(16),
            "\"}\n{\"type\":\"after_oversized\"}\n"
        ));
        assert_eq!(r5.lines, vec!["{\"type\":\"after_oversized\"}"]);
    }

    #[test]
    fn drop_recovers_next_newline() {
        let mut framer = PiJsonlFramer::with_max(4);
        let r = framer.push("abcdef\nok\n");
        assert_eq!(r.lines, vec!["ok"]);
        assert_eq!(r.dropped_lengths, vec![6]);
    }

    #[test]
    fn utf16_counting() {
        let mut framer = PiJsonlFramer::with_max(3);
        let r1 = framer.push("🙂a\n");
        assert_eq!(r1.lines, vec!["🙂a"]);
        let r2 = framer.push("🙂🙂\n");
        assert_eq!(r2.dropped_lengths, vec![4]);
        assert!(r2.lines.is_empty());
    }

    #[test]
    fn cr_handling() {
        let mut framer = PiJsonlFramer::new();
        let r = framer.push("a\r\r\n\r\n\n");
        assert_eq!(r.lines, vec!["a\r", ""]);
    }

    #[test]
    fn parse_invalid() {
        assert!(parse_pi_record("[1]").is_none());
        let m = parse_pi_record("{\"a\":1}").unwrap();
        assert_eq!(m.get("a").unwrap(), 1);
    }

    #[test]
    fn summarize_error() {
        assert_eq!(
            summarize_pi_error(&json!({"message":"boom","code":7})),
            "{\"message\":\"boom\",\"code\":7}"
        );
        let long = "x".repeat(201);
        let expected = format!("{}…", "x".repeat(200));
        assert_eq!(summarize_pi_error(&json!(long)), expected);
        assert_eq!(summarize_pi_error(&Value::Null), "null");
    }

    #[test]
    fn describe_closure() {
        assert_eq!(describe_pi_stdout_closure(None), "pi process closed stdout");
        assert_eq!(
            describe_pi_stdout_closure(Some(1)),
            "pi process exited with code 1"
        );
    }

    #[test]
    fn slugs() {
        let reported = json!([{"provider":"openrouter/meta","id":"llama"},{"provider":"openai","id":"gpt-5/mini"}]);
        assert_eq!(
            resolve_pi_model_slug("openrouter/meta/llama", &reported),
            Some(("openrouter/meta".to_owned(), "llama".to_owned()))
        );
        assert_eq!(
            resolve_pi_model_slug("openai/gpt-5/mini", &reported),
            Some(("openai".to_owned(), "gpt-5/mini".to_owned()))
        );
        assert_eq!(
            resolve_pi_model_slug("anthropic/claude", &reported),
            Some(("anthropic".to_owned(), "claude".to_owned()))
        );
        assert_eq!(resolve_pi_model_slug("/x", &reported), None);
        assert_eq!(resolve_pi_model_slug("x/", &reported), None);
        assert_eq!(resolve_pi_model_slug("plain", &reported), None);
        assert_eq!(
            find_reported_pi_model("openai/gpt-5/mini", &json!("not a list")),
            None
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(pi_record_number(&json!({"n":1.5}), "n"), Some(1.5));
        assert_eq!(pi_record_string(&json!([1]), "0"), None);
    }
}
