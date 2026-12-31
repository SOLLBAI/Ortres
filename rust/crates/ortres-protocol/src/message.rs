//! Wire messages of effect's RPC protocol with JSON serialization, as defined in
//! `.repos/effect/packages/effect/src/rpc/RpcMessage.ts`.

use serde_json::{Map, Number, Value, json};
use std::fmt;

/// A request id as the client sent it: effect accepts a string or a number and
/// echoes it back unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RequestId {
    String(String),
    Number(Number),
}

impl RequestId {
    pub fn to_value(&self) -> Value {
        match self {
            Self::String(id) => Value::String(id.clone()),
            Self::Number(id) => Value::Number(id.clone()),
        }
    }

    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::String(id) => Some(Self::String(id.clone())),
            Value::Number(id) => Some(Self::Number(id.clone())),
            _ => None,
        }
    }
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::String(id) => f.write_str(id),
            Self::Number(id) => write!(f, "{id}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub id: RequestId,
    pub tag: String,
    pub payload: Value,
    pub headers: Vec<(String, String)>,
    pub is_notification: bool,
    pub discard: bool,
}

/// A message from client to server.
#[derive(Clone, Debug, PartialEq)]
pub enum FromClient {
    Request(Request),
    Ack(RequestId),
    Interrupt(RequestId),
    Eof,
    Ping,
}

/// Why a client message was rejected. The server answers the first two with a
/// `Defect` frame and an invalid request with a failed `Exit` for that request.
#[derive(Clone, Debug, PartialEq)]
pub enum DecodeError {
    /// Answered with a `Defect` frame carrying this text.
    Defect(String),
    /// Answered with `Exit` `Die` for this request.
    InvalidRequest { id: RequestId, defect: String },
    /// A notification that cannot run; nothing is sent.
    DroppedNotification,
}

impl FromClient {
    /// Decodes one message the way effect's socket protocol does.
    pub fn decode(message: &Value, notification_index: &mut u64) -> Result<Self, DecodeError> {
        let tag = message.get("_tag");
        match tag.and_then(Value::as_str) {
            Some("Request") => decode_request(message, notification_index),
            Some("Ping") => Ok(Self::Ping),
            Some("Eof") => Ok(Self::Eof),
            Some(kind @ ("Ack" | "Interrupt")) => {
                let id = message
                    .get("requestId")
                    .and_then(RequestId::from_value)
                    .ok_or_else(|| {
                        DecodeError::Defect(format!(
                            "Invalid request id: {}",
                            js_string(message.get("requestId"))
                        ))
                    })?;
                Ok(if kind == "Ack" {
                    Self::Ack(id)
                } else {
                    Self::Interrupt(id)
                })
            }
            _ => Err(DecodeError::Defect(format!(
                "Unknown request tag: {}",
                js_string(tag)
            ))),
        }
    }

    pub fn encode(&self) -> Value {
        match self {
            Self::Request(request) => {
                let mut object = Map::new();
                object.insert("_tag".into(), json!("Request"));
                object.insert("id".into(), request.id.to_value());
                object.insert("tag".into(), json!(request.tag));
                object.insert("payload".into(), request.payload.clone());
                let headers: Vec<Value> = request
                    .headers
                    .iter()
                    .map(|(name, value)| json!([name, value]))
                    .collect();
                object.insert("headers".into(), Value::Array(headers));
                if request.is_notification {
                    object.insert("isNotification".into(), Value::Bool(true));
                }
                if request.discard {
                    object.insert("discard".into(), Value::Bool(true));
                }
                Value::Object(object)
            }
            Self::Ack(id) => json!({ "_tag": "Ack", "requestId": id.to_value() }),
            Self::Interrupt(id) => json!({ "_tag": "Interrupt", "requestId": id.to_value() }),
            Self::Eof => json!({ "_tag": "Eof" }),
            Self::Ping => json!({ "_tag": "Ping" }),
        }
    }
}

fn decode_request(
    message: &Value,
    notification_index: &mut u64,
) -> Result<FromClient, DecodeError> {
    let is_notification = message.get("isNotification") == Some(&Value::Bool(true));
    let id = if is_notification {
        // JSON-RPC notifications share an empty id, so effect gives each its own.
        let id = format!("@effect/rpc/notification/{notification_index}");
        *notification_index += 1;
        RequestId::String(id)
    } else {
        message
            .get("id")
            .and_then(RequestId::from_value)
            .ok_or_else(|| {
                DecodeError::Defect(format!(
                    "Invalid request id: {}",
                    js_string(message.get("id"))
                ))
            })?
    };
    let tag = message
        .get("tag")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let headers = decode_headers(message.get("headers")).ok_or_else(|| {
        if is_notification {
            DecodeError::DroppedNotification
        } else {
            DecodeError::InvalidRequest {
                id: id.clone(),
                defect: "Invalid request headers".into(),
            }
        }
    })?;
    Ok(FromClient::Request(Request {
        id,
        tag,
        payload: message.get("payload").cloned().unwrap_or(Value::Null),
        headers,
        is_notification,
        discard: !is_notification && message.get("discard") == Some(&Value::Bool(true)),
    }))
}

fn decode_headers(value: Option<&Value>) -> Option<Vec<(String, String)>> {
    match value {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Array(pairs)) => pairs
            .iter()
            .map(|pair| match pair.as_array().map(Vec::as_slice) {
                Some([Value::String(name), Value::String(value)]) => {
                    Some((name.to_ascii_lowercase(), value.clone()))
                }
                _ => None,
            })
            .collect(),
        Some(_) => None,
    }
}

/// JavaScript `String(value)` for the values effect interpolates into defects.
pub fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(value)) => value.to_string(),
        Some(Value::Number(value)) => value.to_string(),
        Some(Value::String(value)) => value.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// One reason in an encoded `Cause`.
#[derive(Clone, Debug, PartialEq)]
pub enum CauseReason {
    Fail(Value),
    Die(Value),
    Interrupt(Option<u64>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Exit {
    Success(Value),
    Failure(Vec<CauseReason>),
}

impl Exit {
    pub fn fail(error: Value) -> Self {
        Self::Failure(vec![CauseReason::Fail(error)])
    }

    pub fn die(defect: impl Into<Value>) -> Self {
        Self::Failure(vec![CauseReason::Die(defect.into())])
    }

    pub fn interrupt() -> Self {
        Self::Failure(vec![CauseReason::Interrupt(Some(0))])
    }

    pub fn encode(&self) -> Value {
        match self {
            Self::Success(value) => json!({ "_tag": "Success", "value": value }),
            Self::Failure(reasons) => {
                let cause: Vec<Value> = reasons
                    .iter()
                    .map(|reason| match reason {
                        CauseReason::Fail(error) => json!({ "_tag": "Fail", "error": error }),
                        CauseReason::Die(defect) => json!({ "_tag": "Die", "defect": defect }),
                        CauseReason::Interrupt(fiber) => {
                            json!({ "_tag": "Interrupt", "fiberId": fiber })
                        }
                    })
                    .collect();
                json!({ "_tag": "Failure", "cause": cause })
            }
        }
    }

    pub fn decode(value: &Value) -> Option<Self> {
        match value.get("_tag")?.as_str()? {
            "Success" => Some(Self::Success(
                value.get("value").cloned().unwrap_or(Value::Null),
            )),
            "Failure" => {
                let reasons = value.get("cause")?.as_array()?;
                reasons
                    .iter()
                    .map(|reason| match reason.get("_tag")?.as_str()? {
                        "Fail" => Some(CauseReason::Fail(reason.get("error")?.clone())),
                        "Die" => Some(CauseReason::Die(
                            reason.get("defect").cloned().unwrap_or(Value::Null),
                        )),
                        "Interrupt" => Some(CauseReason::Interrupt(
                            reason.get("fiberId").and_then(Value::as_u64),
                        )),
                        _ => None,
                    })
                    .collect::<Option<Vec<_>>>()
                    .map(Self::Failure)
            }
            _ => None,
        }
    }
}

/// A message from server to client.
#[derive(Clone, Debug, PartialEq)]
pub enum FromServer {
    Chunk {
        request_id: RequestId,
        values: Vec<Value>,
    },
    Exit {
        request_id: RequestId,
        exit: Exit,
    },
    Defect(Value),
    Pong,
}

impl FromServer {
    pub fn encode(&self) -> Value {
        match self {
            Self::Chunk { request_id, values } => {
                json!({ "_tag": "Chunk", "requestId": request_id.to_value(), "values": values })
            }
            Self::Exit { request_id, exit } => {
                json!({ "_tag": "Exit", "requestId": request_id.to_value(), "exit": exit.encode() })
            }
            Self::Defect(defect) => json!({ "_tag": "Defect", "defect": defect }),
            Self::Pong => json!({ "_tag": "Pong" }),
        }
    }

    /// `encode().to_string()`. An answer goes straight into the text: `encode` copies it twice.
    pub fn encode_text(&self) -> String {
        let (tag, request_id, field, value) = match self {
            Self::Chunk { request_id, values } => ("Chunk", request_id, "values", Ok(values)),
            Self::Exit {
                request_id,
                exit: Exit::Success(value),
            } => ("Exit", request_id, "exit", Err(value)),
            _ => return self.encode().to_string(),
        };
        let head = format!(
            r#"{{"_tag":"{tag}","requestId":{},"{field}":"#,
            request_id.to_value()
        );
        // One buffer of about the final length: a buffer that grows holds the text twice.
        let length = match value {
            Ok(values) => values.iter().map(written_length).sum(),
            Err(value) => written_length(value),
        };
        let mut text = Vec::with_capacity(head.len() + length + 64);
        text.extend_from_slice(head.as_bytes());
        // Writing a `Value` into memory cannot fail.
        let written = match value {
            Ok(values) => serde_json::to_writer(&mut text, values),
            Err(value) => {
                text.extend_from_slice(br#"{"_tag":"Success","value":"#);
                let written = serde_json::to_writer(&mut text, value);
                text.push(b'}');
                written
            }
        };
        text.push(b'}');
        match (written, String::from_utf8(text)) {
            (Ok(()), Ok(text)) => text,
            _ => self.encode().to_string(),
        }
    }

    /// Decodes a server message; unknown or malformed messages are `None`.
    pub fn decode(value: &Value) -> Option<Self> {
        let request_id = || value.get("requestId").and_then(RequestId::from_value);
        match value.get("_tag")?.as_str()? {
            "Chunk" => Some(Self::Chunk {
                request_id: request_id()?,
                values: value.get("values")?.as_array()?.clone(),
            }),
            "Exit" => Some(Self::Exit {
                request_id: request_id()?,
                exit: Exit::decode(value.get("exit")?)?,
            }),
            "Defect" => Some(Self::Defect(
                value.get("defect").cloned().unwrap_or(Value::Null),
            )),
            "Pong" => Some(Self::Pong),
            _ => None,
        }
    }
}

/// About the length of `value` as JSON text, and no less for what makes an answer large.
fn written_length(value: &Value) -> usize {
    let string = |text: &str| {
        let escaped = text
            .bytes()
            .filter(|b| matches!(b, b'"' | b'\\' | 0..=0x1f));
        text.len() + escaped.count() + 2
    };
    match value {
        Value::String(text) => string(text),
        Value::Array(items) => {
            items
                .iter()
                .map(|item| written_length(item) + 1)
                .sum::<usize>()
                + 2
        }
        Value::Object(members) => {
            let member = |(key, value): (&String, &Value)| string(key) + written_length(value) + 2;
            members.iter().map(member).sum::<usize>() + 2
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => 8,
    }
}

/// effect's `Schema.Defect` encoding of a JavaScript `Error`.
pub fn error_defect(name: &str, message: &str) -> Value {
    json!({ "name": name, "message": message })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_the_text_of_the_encoded_message() {
        let value = json!({ "b": [1, 2.5, "\u{7}\n\"é", null], "a": {} });
        let id = RequestId::String("7\"".into());
        for message in [
            FromServer::Chunk {
                request_id: id.clone(),
                values: vec![value.clone(), Value::Null],
            },
            FromServer::Chunk {
                request_id: id.clone(),
                values: Vec::new(),
            },
            FromServer::Exit {
                request_id: id.clone(),
                exit: Exit::Success(value.clone()),
            },
            FromServer::Exit {
                request_id: id.clone(),
                exit: Exit::fail(value),
            },
            FromServer::Pong,
        ] {
            assert_eq!(message.encode_text(), message.encode().to_string());
        }
    }
}
