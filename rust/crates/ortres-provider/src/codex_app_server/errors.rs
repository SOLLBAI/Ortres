#![allow(dead_code)]

//! Port of `packages/effect-codex-app-server/src/errors.ts`.
//!
//! The TypeScript also fills `issueCount`, `issueKinds` and `maximumPathDepth` from Effect's schema
//! issues. Payloads are not checked against a schema here, so those fields do not exist.

use serde_json::{Map, Number, Value, json};

use crate::codex_jsonrpc::JsonRpcError;

/// `CodexAppServerRequestOperation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexAppServerRequestOperation {
    DecodePayload,
    EncodePayload,
    HandleRequest,
    ReceiveResponse,
}

impl CodexAppServerRequestOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DecodePayload => "decode-payload",
            Self::EncodePayload => "encode-payload",
            Self::HandleRequest => "handle-request",
            Self::ReceiveResponse => "receive-response",
        }
    }
}

/// `CodexAppServerProtocolParseOperation`, without the operations that need a payload schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexAppServerProtocolParseOperation {
    DecodeWireMessage,
    RouteWireMessage,
}

impl CodexAppServerProtocolParseOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DecodeWireMessage => "decode-wire-message",
            Self::RouteWireMessage => "route-wire-message",
        }
    }
}

/// `CodexAppServerTransportOperation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexAppServerTransportOperation {
    ReadInputStream,
    WriteOutputStream,
    ReadProcessExitStatus,
}

impl CodexAppServerTransportOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadInputStream => "read-input-stream",
            Self::WriteOutputStream => "write-output-stream",
            Self::ReadProcessExitStatus => "read-process-exit-status",
        }
    }
}

const PROTOCOL_MESSAGE_FIELDS: [&str; 5] = ["id", "method", "params", "result", "error"];

/// `payloadKind`.
fn payload_kind(payload: &Value) -> &'static str {
    match payload {
        Value::Null => "null",
        Value::Array(_) => "array",
        Value::String(_) => "string",
        Value::Number(_) => "number",
        Value::Bool(_) => "boolean",
        Value::Object(_) => "object",
    }
}

/// `String(id)` for a JSON-RPC id.
pub fn request_id_text(id: &Value) -> Option<String> {
    match id {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number_text(number)),
        _ => None,
    }
}

/// JavaScript has one number type, so `1.0` reads as `1`.
pub(super) fn number_text(number: &Number) -> String {
    match number.as_f64() {
        Some(float) if number.is_f64() => float.to_string(),
        _ => number.to_string(),
    }
}

/// `CodexAppServerProtocolParseError`.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("Codex App Server protocol operation '{}' failed{}.", .operation.as_str(), .method.as_ref().map(|method| format!(" for method '{method}'")).unwrap_or_default())]
pub struct CodexAppServerProtocolParseError {
    pub operation: CodexAppServerProtocolParseOperation,
    pub method: Option<String>,
    pub request_id: Option<String>,
    pub payload_kind: Option<&'static str>,
    pub present_fields: Option<Vec<&'static str>>,
    pub cause: Option<String>,
}

impl CodexAppServerProtocolParseError {
    /// `fromSchemaError("decode-wire-message", cause)`. The cause keeps the position and never the
    /// line, which can hold secrets.
    pub fn from_json_error(cause: &serde_json::Error) -> Self {
        Self {
            operation: CodexAppServerProtocolParseOperation::DecodeWireMessage,
            method: None,
            request_id: None,
            payload_kind: None,
            present_fields: None,
            cause: Some(format!(
                "Invalid JSON at line {} column {}",
                cause.line(),
                cause.column()
            )),
        }
    }

    /// `fromUnroutableMessage`.
    pub fn from_unroutable_message(message: &Value) -> Self {
        let object = message.as_object();
        Self {
            operation: CodexAppServerProtocolParseOperation::RouteWireMessage,
            method: object
                .and_then(|object| object.get("method"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            request_id: object
                .and_then(|object| object.get("id"))
                .and_then(request_id_text),
            payload_kind: Some(payload_kind(message)),
            present_fields: object.map(|object| {
                PROTOCOL_MESSAGE_FIELDS
                    .into_iter()
                    .filter(|field| object.contains_key(*field))
                    .collect()
            }),
            cause: None,
        }
    }

    /// The payload of a `decode_failed` log event.
    pub(super) fn log_payload(&self) -> Value {
        let mut payload = Map::new();
        payload.insert("operation".to_owned(), json!(self.operation.as_str()));
        if let Some(method) = &self.method {
            payload.insert("method".to_owned(), json!(method));
        }
        if let Some(request_id) = &self.request_id {
            payload.insert("requestId".to_owned(), json!(request_id));
        }
        Value::Object(payload)
    }
}

/// `CodexAppServerRequestError`.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{error_message}")]
pub struct CodexAppServerRequestError {
    pub code: Number,
    pub error_message: String,
    pub data: Option<Value>,
    pub method: Option<String>,
    pub request_id: Option<String>,
    pub operation: Option<CodexAppServerRequestOperation>,
    pub payload_kind: Option<&'static str>,
    pub cause: Option<Box<CodexAppServerError>>,
}

impl CodexAppServerRequestError {
    fn new(code: impl Into<Number>, error_message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            error_message: error_message.into(),
            data: None,
            method: None,
            request_id: None,
            operation: None,
            payload_kind: None,
            cause: None,
        }
    }

    /// `fromProtocolError`.
    pub fn from_protocol_error(error: JsonRpcError, method: &str, request_id: &str) -> Self {
        Self {
            data: error.data,
            method: Some(method.to_owned()),
            request_id: Some(request_id.to_owned()),
            operation: Some(CodexAppServerRequestOperation::ReceiveResponse),
            ..Self::new(error.code, error.message)
        }
    }

    /// `fromAppServerError`.
    pub fn from_app_server_error(error: CodexAppServerError, method: &str) -> Self {
        match error {
            CodexAppServerError::Request(error) => error,
            error => Self {
                method: Some(method.to_owned()),
                operation: Some(CodexAppServerRequestOperation::HandleRequest),
                cause: Some(Box::new(error)),
                ..Self::new(
                    -32603,
                    format!("Codex App Server request handler failed for method '{method}'"),
                )
            },
        }
    }

    /// `methodNotFound`.
    pub fn method_not_found(method: &str) -> Self {
        Self::new(-32601, format!("Method not found: {method}"))
    }

    /// `unexpectedPayload`.
    pub fn unexpected_payload(
        method: &str,
        operation: CodexAppServerRequestOperation,
        payload: &Value,
    ) -> Self {
        let kind = payload_kind(payload);
        Self {
            data: Some(json!({ "payloadKind": kind })),
            method: Some(method.to_owned()),
            operation: Some(operation),
            payload_kind: Some(kind),
            ..Self::new(
                -32602,
                format!(
                    "Method '{method}' does not accept a payload during '{}'",
                    operation.as_str()
                ),
            )
        }
    }

    /// `internalError`, whose message is "Internal error" by default.
    pub fn internal_error(message: Option<&str>) -> Self {
        Self::new(-32603, message.unwrap_or("Internal error"))
    }

    /// `overloaded`, whose message is "Server overloaded; retry later." by default.
    pub fn overloaded(message: Option<&str>) -> Self {
        Self::new(-32001, message.unwrap_or("Server overloaded; retry later."))
    }

    /// `toProtocolError`.
    pub fn to_protocol_error(&self) -> JsonRpcError {
        JsonRpcError {
            code: self.code.clone(),
            message: self.error_message.clone(),
            data: self.data.clone(),
        }
    }
}

/// `CodexAppServerError`.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CodexAppServerError {
    #[error(transparent)]
    Request(#[from] CodexAppServerRequestError),
    /// `CodexAppServerSpawnError`.
    #[error("{}", match .command.as_deref().filter(|command| !command.is_empty()) {
        Some(command) => format!("Failed to spawn Codex App Server process for command: {command}"),
        None => "Failed to spawn Codex App Server process".to_owned(),
    })]
    Spawn {
        command: Option<String>,
        cause: String,
    },
    /// `CodexAppServerProcessExitedError`.
    #[error("Codex App Server process exited{}{}",
        match (.signal.as_deref(), .code) {
            (Some(signal), _) => format!(" after signal {signal}"),
            (None, Some(code)) => format!(" with code {code}"),
            (None, None) => String::new(),
        },
        .stderr.as_deref().filter(|stderr| !stderr.is_empty()).map(|stderr| format!(": {stderr}")).unwrap_or_default())]
    ProcessExited {
        code: Option<i32>,
        signal: Option<String>,
        pid: Option<u32>,
        stderr: Option<String>,
    },
    #[error(transparent)]
    ProtocolParse(#[from] CodexAppServerProtocolParseError),
    /// `CodexAppServerTransportError`.
    #[error("Codex App Server transport operation '{}' failed.", .operation.as_str())]
    Transport {
        operation: CodexAppServerTransportOperation,
        pid: Option<u32>,
        cause: String,
    },
    /// `CodexAppServerInputStreamEndedError`.
    #[error("Codex App Server input stream ended.")]
    InputStreamEnded,
}

impl CodexAppServerError {
    /// The TypeScript `_tag`.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Request(_) => "CodexAppServerRequestError",
            Self::Spawn { .. } => "CodexAppServerSpawnError",
            Self::ProcessExited { .. } => "CodexAppServerProcessExitedError",
            Self::ProtocolParse(_) => "CodexAppServerProtocolParseError",
            Self::Transport { .. } => "CodexAppServerTransportError",
            Self::InputStreamEnded => "CodexAppServerInputStreamEndedError",
        }
    }

    pub(super) fn transport(
        operation: CodexAppServerTransportOperation,
        cause: impl Into<String>,
    ) -> Self {
        Self::Transport {
            operation,
            pid: None,
            cause: cause.into(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    // packages/effect-codex-app-server/src/_internal/shared.test.ts:39 "does not invent a cause
    // when a method has no payload schema"
    #[test]
    fn an_unexpected_payload_reports_only_its_kind() {
        let secret = "unexpected-payload-secret";
        let error = CodexAppServerRequestError::unexpected_payload(
            "initialized",
            CodexAppServerRequestOperation::DecodePayload,
            &json!({ "token": secret }),
        );
        assert_eq!(error.method.as_deref(), Some("initialized"));
        assert_eq!(error.payload_kind, Some("object"));
        assert_eq!(error.data, Some(json!({ "payloadKind": "object" })));
        assert_eq!(error.cause, None);
        assert_eq!(
            error.to_string(),
            "Method 'initialized' does not accept a payload during 'decode-payload'"
        );
        assert!(!format!("{error:?}").contains(secret));
    }

    // packages/effect-codex-app-server/src/_internal/shared.test.ts:81 "retains the
    // request-handler error as the internal error cause"
    #[test]
    fn retains_the_request_handler_error_as_the_internal_error_cause() {
        let source = CodexAppServerError::transport(
            CodexAppServerTransportOperation::ReadInputStream,
            "socket closed",
        );
        let error =
            CodexAppServerRequestError::from_app_server_error(source.clone(), "thread/start");
        assert_eq!(error.code, Number::from(-32603));
        assert_eq!(error.method.as_deref(), Some("thread/start"));
        assert_eq!(
            error.operation,
            Some(CodexAppServerRequestOperation::HandleRequest)
        );
        assert_eq!(
            error.to_string(),
            "Codex App Server request handler failed for method 'thread/start'"
        );
        assert_eq!(error.cause.as_deref(), Some(&source));
        assert_eq!(error.to_protocol_error().data, None);
    }

    #[test]
    fn a_request_error_from_a_handler_stays_as_it_is() {
        let error = CodexAppServerRequestError::overloaded(None);
        assert_eq!(error.to_string(), "Server overloaded; retry later.");
        assert_eq!(
            CodexAppServerRequestError::from_app_server_error(error.clone().into(), "x"),
            error
        );
    }

    #[test]
    fn writes_the_messages() {
        let spawn = |command: Option<&str>| CodexAppServerError::Spawn {
            command: command.map(str::to_owned),
            cause: "ENOENT".to_owned(),
        };
        assert_eq!(
            spawn(Some("codex")).to_string(),
            "Failed to spawn Codex App Server process for command: codex"
        );
        assert_eq!(
            spawn(None).to_string(),
            "Failed to spawn Codex App Server process"
        );
        let exited = |code, stderr: Option<&str>| CodexAppServerError::ProcessExited {
            code,
            signal: None,
            pid: Some(1),
            stderr: stderr.map(str::to_owned),
        };
        assert_eq!(
            exited(None, None).to_string(),
            "Codex App Server process exited"
        );
        assert_eq!(
            exited(Some(1), Some("Error: x")).to_string(),
            "Codex App Server process exited with code 1: Error: x"
        );
        assert_eq!(
            CodexAppServerError::InputStreamEnded.to_string(),
            "Codex App Server input stream ended."
        );
    }

    #[test]
    fn describes_messages_that_are_not_objects() {
        let error = CodexAppServerProtocolParseError::from_unroutable_message(&json!([1]));
        assert_eq!(error.payload_kind, Some("array"));
        assert_eq!(error.present_fields, None);
        assert_eq!(
            error.to_string(),
            "Codex App Server protocol operation 'route-wire-message' failed."
        );
    }

    #[test]
    fn writes_ids_like_javascript() {
        assert_eq!(request_id_text(&json!(1.0)).as_deref(), Some("1"));
        assert_eq!(request_id_text(&json!(1.5)).as_deref(), Some("1.5"));
        assert_eq!(request_id_text(&json!(7)).as_deref(), Some("7"));
        assert_eq!(request_id_text(&json!("a")).as_deref(), Some("a"));
        assert_eq!(request_id_text(&json!(true)), None);
    }
}
