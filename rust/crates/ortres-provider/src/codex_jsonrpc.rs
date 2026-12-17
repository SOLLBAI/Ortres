#![allow(dead_code)]

use serde_json::{Map, Number, Value};

/// `MAX_INCOMING_MESSAGE_BYTES` (128 MiB).
pub const MAX_INCOMING_MESSAGE_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// Node: CodexAppServerTransportError, operation "read-input-stream".
    #[error("Incoming message exceeded {0} bytes.")]
    MessageTooLarge(usize),
}

/// Splits stdout bytes into JSONL lines.
#[derive(Debug)]
pub struct LineDecoder {
    max_message_bytes: usize,
    bytes: Vec<u8>,
    byte_count: usize,
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

impl LineDecoder {
    pub fn new(max_message_bytes: usize) -> Self {
        Self {
            max_message_bytes,
            bytes: Vec::new(),
            byte_count: 0,
        }
    }

    /// Appends `chunk`; pushes every completed, non-blank line onto `out` in order.
    /// Returns `Err` as soon as the unfinished line grows past the limit; lines completed
    /// earlier in the same chunk are already in `out`.
    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<String>) -> Result<(), FrameError> {
        let mut start = 0;
        while start < chunk.len() {
            let newline = chunk[start..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map(|offset| start + offset);
            let fragment_end = newline.unwrap_or(chunk.len());
            let fragment = &chunk[start..fragment_end];
            self.byte_count += fragment.len();
            if self.byte_count > self.max_message_bytes {
                self.bytes.clear();
                self.byte_count = 0;
                return Err(FrameError::MessageTooLarge(self.max_message_bytes));
            }
            self.bytes.extend_from_slice(fragment);
            let Some(newline) = newline else {
                break;
            };
            let mut line_bytes = std::mem::take(&mut self.bytes);
            self.byte_count = 0;
            if line_bytes.last() == Some(&b'\r') {
                line_bytes.pop();
            }
            let line = String::from_utf8_lossy(&line_bytes).into_owned();
            if !js_trim(&line).is_empty() {
                out.push(line);
            }
            start = newline + 1;
        }
        Ok(())
    }

    /// End of input: the unterminated last line, if it is not blank.
    pub fn finish(&mut self) -> Option<String> {
        let line_bytes = std::mem::take(&mut self.bytes);
        self.byte_count = 0;
        let line = String::from_utf8_lossy(&line_bytes).into_owned();
        if js_trim(&line).is_empty() {
            None
        } else {
            Some(line)
        }
    }
}

/// `JsonRpcId`: a JSON number or string.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonRpcId {
    Number(Number),
    String(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonRpcError {
    pub code: Number,
    pub message: String,
    pub data: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IncomingMessage {
    Request {
        id: JsonRpcId,
        method: String,
        params: Option<Value>,
    },
    Notification {
        method: String,
        params: Option<Value>,
    },
    Response {
        id: JsonRpcId,
        result: Option<Value>,
        error: Option<JsonRpcError>,
    },
    /// Node: CodexAppServerProtocolParseError.fromUnroutableMessage.
    Unroutable(Value),
}

fn json_rpc_id(value: &Value) -> Option<JsonRpcId> {
    match value {
        Value::Number(number) => Some(JsonRpcId::Number(number.clone())),
        Value::String(text) => Some(JsonRpcId::String(text.clone())),
        _ => None,
    }
}

fn parse_response_error(value: Option<&Value>) -> Option<Option<JsonRpcError>> {
    match value {
        None => Some(None),
        Some(Value::Object(error)) => {
            let code = error.get("code")?.as_number()?.clone();
            let message = error.get("message")?.as_str()?.to_owned();
            Some(Some(JsonRpcError {
                code,
                message,
                data: error.get("data").cloned(),
            }))
        }
        Some(_) => None,
    }
}

/// `decodeWireMessage` + `routeMessage`. `Err` is Node's "decode-wire-message" parse error.
pub fn decode_line(line: &str) -> Result<IncomingMessage, serde_json::Error> {
    let value = serde_json::from_str::<Value>(line)?;
    Ok(classify(value))
}

pub fn classify(value: Value) -> IncomingMessage {
    let Value::Object(map) = &value else {
        return IncomingMessage::Unroutable(value);
    };
    let method = map.get("method").and_then(Value::as_str);
    let id = map.get("id").and_then(json_rpc_id);
    if let (Some(method), Some(id)) = (method, id.as_ref()) {
        return IncomingMessage::Request {
            id: id.clone(),
            method: method.to_owned(),
            params: map.get("params").cloned(),
        };
    }
    if let Some(method) = method
        && !map.contains_key("id")
    {
        return IncomingMessage::Notification {
            method: method.to_owned(),
            params: map.get("params").cloned(),
        };
    }
    let Some(error) = parse_response_error(map.get("error")) else {
        return IncomingMessage::Unroutable(value);
    };
    if let Some(id) = id {
        return IncomingMessage::Response {
            id,
            result: map.get("result").cloned(),
            error,
        };
    }
    IncomingMessage::Unroutable(value)
}

fn id_value(id: &JsonRpcId) -> Value {
    match id {
        JsonRpcId::Number(number) => Value::Number(number.clone()),
        JsonRpcId::String(text) => Value::String(text.clone()),
    }
}

fn encode_map(map: Map<String, Value>) -> String {
    let mut line = Value::Object(map).to_string();
    line.push('\n');
    line
}

/// `{"id":<id>,"method":<method>[,"params":<params>]}` + "\n".
pub fn encode_request(id: u64, method: &str, params: Option<&Value>) -> String {
    let mut map = Map::new();
    map.insert("id".to_owned(), Value::from(id));
    map.insert("method".to_owned(), Value::String(method.to_owned()));
    if let Some(params) = params {
        map.insert("params".to_owned(), params.clone());
    }
    encode_map(map)
}

/// `{"method":<method>[,"params":<params>]}` + "\n".
pub fn encode_notification(method: &str, params: Option<&Value>) -> String {
    let mut map = Map::new();
    map.insert("method".to_owned(), Value::String(method.to_owned()));
    if let Some(params) = params {
        map.insert("params".to_owned(), params.clone());
    }
    encode_map(map)
}

/// `{"id":<id>,"result":<result>}` + "\n"; `result` is left out when `None`.
pub fn encode_result(id: &JsonRpcId, result: Option<&Value>) -> String {
    let mut map = Map::new();
    map.insert("id".to_owned(), id_value(id));
    if let Some(result) = result {
        map.insert("result".to_owned(), result.clone());
    }
    encode_map(map)
}

/// `{"id":<id>,"error":{"code":..,"message":..[,"data":..]}}` + "\n".
pub fn encode_error(id: &JsonRpcId, error: &JsonRpcError) -> String {
    let mut error_map = Map::new();
    error_map.insert("code".to_owned(), Value::Number(error.code.clone()));
    error_map.insert("message".to_owned(), Value::String(error.message.clone()));
    if let Some(data) = &error.data {
        error_map.insert("data".to_owned(), data.clone());
    }
    let mut map = Map::new();
    map.insert("id".to_owned(), id_value(id));
    map.insert("error".to_owned(), Value::Object(error_map));
    encode_map(map)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn splits_crlf_blanks_and_split_utf8_chunks() {
        let first = "{\"method\":\"x/first\",\r\"params\":{\"text\":\"hé🙂\"}}";
        let second = "{\"method\":\"x/second\",\"params\":{\"value\":2}}";
        let last = "{\"method\":\"x/final\",\"params\":{\"text\":\"最後\"}}\r";
        let input = format!("\n \t\r\n{first}\r\n\n{second}\n{last}");
        let bytes = input.as_bytes();
        for chunk_size in [1, 2, 3, 5, 7, 64, 4096] {
            let mut decoder = LineDecoder::new(MAX_INCOMING_MESSAGE_BYTES);
            let mut lines = Vec::new();
            for chunk in bytes.chunks(chunk_size) {
                decoder
                    .push(chunk, &mut lines)
                    .expect("valid chunks decode");
            }
            assert_eq!(lines, vec![first.to_owned(), second.to_owned()]);
            assert_eq!(decoder.finish(), Some(last.to_owned()));
            assert_eq!(
                decode_line(first).expect("first line parses"),
                IncomingMessage::Notification {
                    method: "x/first".to_owned(),
                    params: Some(json!({"text": "hé🙂"})),
                }
            );
            assert_eq!(
                decode_line(second).expect("second line parses"),
                IncomingMessage::Notification {
                    method: "x/second".to_owned(),
                    params: Some(json!({"value": 2})),
                }
            );
            assert_eq!(
                decode_line(last).expect("last line parses"),
                IncomingMessage::Notification {
                    method: "x/final".to_owned(),
                    params: Some(json!({"text": "最後"})),
                }
            );
        }
    }

    #[test]
    fn limit_counts_utf8_bytes_for_newline_terminated_lines() {
        let bytes = "{\"method\":\"xé\"}\n{\"method\":\"x/a\"}\n{\"method\":\"éé\"}\n".as_bytes();
        let first_split = bytes
            .iter()
            .position(|byte| *byte == 0xc3)
            .expect("first UTF-8 lead byte")
            + 1;
        let mut decoder = LineDecoder::new(16);
        let mut out = Vec::new();
        assert_eq!(decoder.push(&bytes[..first_split], &mut out), Ok(()));
        assert_eq!(
            decoder.push(&bytes[first_split..], &mut out),
            Err(FrameError::MessageTooLarge(16))
        );
        assert_eq!(out, vec!["{\"method\":\"xé\"}", "{\"method\":\"x/a\"}"]);
    }

    #[test]
    fn limit_counts_utf8_bytes_for_unfinished_lines() {
        let bytes = "{\"method\":\"xé\"}\n{\"method\":\"x/a\"}\n{\"method\":\"éé\"}".as_bytes();
        let first_split = bytes
            .iter()
            .position(|byte| *byte == 0xc3)
            .expect("first UTF-8 lead byte")
            + 1;
        let last_split = bytes
            .iter()
            .rposition(|byte| *byte == 0xc3)
            .expect("last UTF-8 lead byte")
            + 1;
        let mut decoder = LineDecoder::new(16);
        let mut out = Vec::new();
        assert_eq!(decoder.push(&bytes[..first_split], &mut out), Ok(()));
        assert_eq!(
            decoder.push(&bytes[first_split..last_split], &mut out),
            Ok(())
        );
        assert_eq!(
            decoder.push(&bytes[last_split..], &mut out),
            Err(FrameError::MessageTooLarge(16))
        );
        assert_eq!(out, vec!["{\"method\":\"xé\"}", "{\"method\":\"x/a\"}"]);
    }

    #[test]
    fn reports_fragmented_malformed_final_line() {
        let mut decoder = LineDecoder::new(MAX_INCOMING_MESSAGE_BYTES);
        let mut out = Vec::new();
        assert_eq!(decoder.push(b"{\"id\":1,", &mut out), Ok(()));
        assert_eq!(decoder.push(b"\"result\":", &mut out), Ok(()));
        assert!(out.is_empty());
        let line = decoder.finish().expect("final line is returned");
        assert_eq!(line, "{\"id\":1,\"result\":");
        assert!(decode_line(&line).is_err());
    }

    #[test]
    fn classifies_requests_notifications_responses_and_unroutable_values() {
        assert_eq!(
            classify(json!({"id": 7, "method": "item/tool/requestUserInput", "params": {"a": 1}})),
            IncomingMessage::Request {
                id: JsonRpcId::Number(7.into()),
                method: "item/tool/requestUserInput".to_owned(),
                params: Some(json!({"a": 1})),
            }
        );
        assert_eq!(
            classify(json!({"id": "abc", "method": "x"})),
            IncomingMessage::Request {
                id: JsonRpcId::String("abc".to_owned()),
                method: "x".to_owned(),
                params: None,
            }
        );
        assert_eq!(
            classify(json!({"method": "turn/started", "params": null})),
            IncomingMessage::Notification {
                method: "turn/started".to_owned(),
                params: Some(Value::Null),
            }
        );
        assert_eq!(
            classify(json!({"id": 3, "result": {"ok": true}})),
            IncomingMessage::Response {
                id: JsonRpcId::Number(3.into()),
                result: Some(json!({"ok": true})),
                error: None,
            }
        );
        assert_eq!(
            classify(json!({
                "id": 3,
                "error": {"code": -32601, "message": "Method not found", "data": {"m": "x"}}
            })),
            IncomingMessage::Response {
                id: JsonRpcId::Number(3.into()),
                result: None,
                error: Some(JsonRpcError {
                    code: (-32601).into(),
                    message: "Method not found".to_owned(),
                    data: Some(json!({"m": "x"})),
                }),
            }
        );
        assert_eq!(
            classify(json!({"id": 3})),
            IncomingMessage::Response {
                id: JsonRpcId::Number(3.into()),
                result: None,
                error: None,
            }
        );
        assert_eq!(
            classify(json!({"id": null, "method": "x"})),
            IncomingMessage::Unroutable(json!({"id": null, "method": "x"}))
        );
        assert_eq!(
            classify(json!({"id": 3, "error": null})),
            IncomingMessage::Unroutable(json!({"id": 3, "error": null}))
        );
        assert_eq!(
            classify(json!({"id": 3, "error": {"code": "bad", "message": "m"}})),
            IncomingMessage::Unroutable(json!({"id": 3, "error": {"code": "bad", "message": "m"}}))
        );
        assert_eq!(
            classify(json!({"id": true, "result": 1})),
            IncomingMessage::Unroutable(json!({"id": true, "result": 1}))
        );
        assert_eq!(
            classify(json!([1, 2])),
            IncomingMessage::Unroutable(json!([1, 2]))
        );
        assert_eq!(
            classify(json!("text")),
            IncomingMessage::Unroutable(json!("text"))
        );
        assert_eq!(
            classify(json!({"id": 1, "method": 5, "result": 2})),
            IncomingMessage::Response {
                id: JsonRpcId::Number(1.into()),
                result: Some(json!(2)),
                error: None,
            }
        );
    }

    #[test]
    fn encodes_messages_in_protocol_key_order() {
        assert_eq!(
            encode_request(1, "thread/read", Some(&json!({"threadId": "t"}))),
            "{\"id\":1,\"method\":\"thread/read\",\"params\":{\"threadId\":\"t\"}}\n"
        );
        assert_eq!(
            encode_request(2, "initialized", None),
            "{\"id\":2,\"method\":\"initialized\"}\n"
        );
        assert_eq!(
            encode_notification("initialized", None),
            "{\"method\":\"initialized\"}\n"
        );
        assert_eq!(
            encode_result(
                &JsonRpcId::String("r1".to_owned()),
                Some(&json!({"decision": "accept"}))
            ),
            "{\"id\":\"r1\",\"result\":{\"decision\":\"accept\"}}\n"
        );
        assert_eq!(
            encode_result(&JsonRpcId::String("r1".to_owned()), None),
            "{\"id\":\"r1\"}\n"
        );
        assert_eq!(
            encode_error(
                &JsonRpcId::Number(5.into()),
                &JsonRpcError {
                    code: (-32601).into(),
                    message: "Method not found".to_owned(),
                    data: None,
                }
            ),
            "{\"id\":5,\"error\":{\"code\":-32601,\"message\":\"Method not found\"}}\n"
        );
    }

    #[test]
    fn trims_whitespace_like_javascript_trim() {
        assert!(js_trim("\u{feff} \n").is_empty());
        assert_eq!(js_trim("\u{85}"), "\u{85}");
    }
}
