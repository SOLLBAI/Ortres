#![allow(dead_code)]
//! Port of `packages/provider-cursor/src/server/CursorAgentSdkWorkerProtocol.ts`.
//!
//! SDK-owned types (`AgentOptions`, `RunResult`, `InteractionUpdate`, …) and thrown values stay
//! JSON, as in the `CursorAgentSdk` port. An error's SDK kind sits under `CURSOR_SDK_ERROR_KIND`.
//! `jsonReplacer` has no counterpart: JSON values hold no bigint or byte array.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::provider_cursor::server_sdk::{CURSOR_SDK_ERROR_KIND, CursorSdkErrorKind};

/// `SerializedBackgroundShellEvent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SerializedBackgroundShellEvent {
    Started {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<i64>,
        command: String,
    },
    Ended {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<i64>,
        command: String,
        stopped: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_path: Option<String>,
    },
}

/// `SerializedWorkerError`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SerializedWorkerError {
    pub name: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<serde_json::Number>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_sdk_error_kind",
        deserialize_with = "deserialize_sdk_error_kind"
    )]
    pub sdk_error_kind: Option<CursorSdkErrorKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Box<SerializedWorkerError>>,
}

fn serialize_sdk_error_kind<S: Serializer>(
    kind: &Option<CursorSdkErrorKind>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    kind.map(CursorSdkErrorKind::as_str).serialize(serializer)
}

fn deserialize_sdk_error_kind<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<CursorSdkErrorKind>, D::Error> {
    let kind = Option::<String>::deserialize(deserializer)?;
    Ok(kind.and_then(|kind| kind.parse().ok()))
}

/// `SerializedRunnerFailure`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SerializedRunnerFailure {
    pub method: String,
    pub cause: SerializedWorkerError,
}

/// `SerializedRunResult`: a `RunResult` whose `error` is a `SerializedWorkerError`.
pub type SerializedRunResult = Value;

/// A `CursorWorkerRequest`: the request's `id`, and its `type` with the fields that type has.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CursorWorkerRequest {
    pub id: u64,
    #[serde(flatten)]
    pub body: CursorWorkerRequestBody,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum CursorWorkerRequestBody {
    Open {
        operation: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        store_cwd: Option<String>,
        options: Value,
        thread_id: String,
        provider_session_id: String,
    },
    Send {
        session_id: u64,
        message: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        options: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summarize: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        listen_background_shells: Option<bool>,
    },
    StopBackgroundShell {
        session_id: u64,
        shell_id: String,
    },
    Steer {
        send_id: u64,
        text: String,
    },
    Cancel {
        send_id: u64,
    },
    ListMessages {
        session_id: u64,
    },
    ReadContextUsage {
        session_id: u64,
    },
    RunCheckpointed {
        session_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
    },
    RewindAfterRun {
        session_id: u64,
        run_id: String,
    },
    CloseSession {
        session_id: u64,
    },
    CancelTextGenerate {
        text_generate_id: u64,
    },
    /// Closes every session and exits the worker.
    Close,
    /// The fields of `CursorAgentSdkTextGenerateInput`.
    TextGenerate {
        prompt: String,
        api_key: String,
        model: Value,
        cwd: String,
        state_root: String,
    },
}

/// `CursorWorkerResponsePayload`.
pub type CursorWorkerResponsePayload = Value;

/// `ok: true` with a `result`, or `ok: false` with an `error`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawOutcome", into = "RawOutcome")]
pub enum CursorWorkerOutcome {
    Ok(Value),
    Err(SerializedRunnerFailure),
}

#[derive(Clone, Serialize, Deserialize)]
struct RawOutcome {
    ok: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present"
    )]
    result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<SerializedRunnerFailure>,
}

/// Keeps a `null` result apart from a missing one.
fn deserialize_present<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

impl TryFrom<RawOutcome> for CursorWorkerOutcome {
    type Error = String;

    fn try_from(raw: RawOutcome) -> Result<Self, Self::Error> {
        match (raw.ok, raw.result, raw.error) {
            (true, result, _) => Ok(Self::Ok(result.unwrap_or(Value::Null))),
            (false, _, Some(error)) => Ok(Self::Err(error)),
            (false, _, None) => Err("missing field `error`".to_owned()),
        }
    }
}

impl From<CursorWorkerOutcome> for RawOutcome {
    fn from(outcome: CursorWorkerOutcome) -> Self {
        match outcome {
            CursorWorkerOutcome::Ok(result) => Self {
                ok: true,
                result: Some(result),
                error: None,
            },
            CursorWorkerOutcome::Err(error) => Self {
                ok: false,
                result: None,
                error: Some(error),
            },
        }
    }
}

/// `CursorWorkerMessage`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum CursorWorkerMessage {
    Response {
        id: u64,
        #[serde(flatten)]
        outcome: CursorWorkerOutcome,
    },
    Delta {
        send_id: u64,
        update: Value,
    },
    StartupPhase {
        send_id: u64,
        phase: String,
    },
    RunDone {
        send_id: u64,
        #[serde(flatten)]
        outcome: CursorWorkerOutcome,
    },
    ProtocolLog {
        provider_session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<u64>,
        event: Value,
    },
    BackgroundShell {
        session_id: u64,
        event: SerializedBackgroundShellEvent,
    },
}

const MAX_ERROR_CAUSE_DEPTH: usize = 8;

/// `String(value)` for a JSON value.
fn safe_error_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Object(_) => "[object Object]".to_owned(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    safe_error_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        other => other.to_string(),
    }
}

/// `serializeWorkerError`; `depth` starts at 0. JSON has no cycles, so nothing tracks seen causes.
pub fn serialize_worker_error(cause: &Value, depth: usize) -> SerializedWorkerError {
    let text = |key: &str| cause.get(key).and_then(Value::as_str).map(str::to_owned);
    SerializedWorkerError {
        name: text("name")
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Error".to_owned()),
        message: text("message").unwrap_or_else(|| safe_error_string(cause)),
        stack: text("stack"),
        code: text("code"),
        status: match cause.get("status") {
            Some(Value::Number(status)) => Some(status.clone()),
            _ => None,
        },
        sdk_error_kind: text(CURSOR_SDK_ERROR_KIND).and_then(|kind| kind.parse().ok()),
        cause: cause
            .get("cause")
            .filter(|_| depth < MAX_ERROR_CAUSE_DEPTH)
            .map(|cause| Box::new(serialize_worker_error(cause, depth + 1))),
    }
}

/// `deserializeWorkerError`: the error `serialize_worker_error` reads back.
pub fn deserialize_worker_error(serialized: &SerializedWorkerError) -> Value {
    let mut error = Map::new();
    let mut set = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            error.insert(key.to_owned(), value);
        }
    };
    set("name", Some(serialized.name.clone().into()));
    set("message", Some(serialized.message.clone().into()));
    set(
        "cause",
        serialized.cause.as_deref().map(deserialize_worker_error),
    );
    set("stack", serialized.stack.clone().map(Value::from));
    set("code", serialized.code.clone().map(Value::from));
    set("status", serialized.status.clone().map(Value::Number));
    set(
        CURSOR_SDK_ERROR_KIND,
        serialized
            .sdk_error_kind
            .map(|kind| Value::from(kind.as_str())),
    );
    Value::Object(error)
}

fn with_error(result: &Value, error: Value) -> Value {
    let mut result = result.clone();
    if let Some(fields) = result.as_object_mut() {
        fields.insert("error".to_owned(), error);
    }
    result
}

/// `serializeRunResult`.
pub fn serialize_run_result(result: &Value) -> Result<SerializedRunResult, serde_json::Error> {
    match result.get("error") {
        None => Ok(result.clone()),
        Some(error) => Ok(with_error(
            result,
            serde_json::to_value(serialize_worker_error(error, 0))?,
        )),
    }
}

/// `deserializeRunResult`.
pub fn deserialize_run_result(result: &SerializedRunResult) -> Result<Value, serde_json::Error> {
    match result.get("error") {
        None => Ok(result.clone()),
        Some(error) => Ok(with_error(
            result,
            deserialize_worker_error(&SerializedWorkerError::deserialize(error)?),
        )),
    }
}

/// `encodeWorkerFrame`, for a `CursorWorkerRequest` or a `CursorWorkerMessage`.
pub fn encode_worker_frame(frame: &impl Serialize) -> Result<String, serde_json::Error> {
    serde_json::to_string(frame).map(|line| line + "\n")
}

/// `decodeWorkerFrame`.
pub fn decode_worker_frame(line: &str) -> Result<Value, serde_json::Error> {
    serde_json::from_str(line)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn errors_round_trip_with_their_sdk_kind_and_causes() {
        let error = json!({
            "name": "AuthenticationError",
            "message": "Sign in",
            "stack": "at x",
            "code": "UNAUTHENTICATED",
            "status": 401,
            CURSOR_SDK_ERROR_KIND: "AuthenticationError",
            "cause": { "name": "Error", "message": "inner" },
        });
        let serialized = serialize_worker_error(&error, 0);
        assert_eq!(
            serde_json::to_value(&serialized).unwrap(),
            json!({
                "name": "AuthenticationError",
                "message": "Sign in",
                "stack": "at x",
                "code": "UNAUTHENTICATED",
                "status": 401,
                "sdkErrorKind": "AuthenticationError",
                "cause": { "name": "Error", "message": "inner" },
            })
        );
        assert_eq!(deserialize_worker_error(&serialized), error);
    }

    #[test]
    fn describes_values_that_are_not_errors_and_ignores_fields_of_another_type() {
        let message = |value: Value| {
            let error = serialize_worker_error(&value, 0);
            assert_eq!(error.name, "Error");
            error.message
        };
        assert_eq!(message(json!("boom")), "boom");
        assert_eq!(message(json!(null)), "null");
        assert_eq!(message(json!(7)), "7");
        assert_eq!(
            message(json!({ "name": "", "message": 1 })),
            "[object Object]"
        );
        let error = serialize_worker_error(&json!({ "code": 5, "status": "x" }), 0);
        assert_eq!((error.code, error.status), (None, None));
    }

    #[test]
    fn stops_at_the_deepest_cause() {
        let mut error = json!({ "message": "0" });
        for level in 1..=10 {
            error = json!({ "message": level.to_string(), "cause": error });
        }
        let serialized = serialize_worker_error(&error, 0);
        let mut depth = 0;
        let mut next = serialized.cause.as_deref();
        while let Some(cause) = next {
            depth += 1;
            next = cause.cause.as_deref();
        }
        assert_eq!(depth, MAX_ERROR_CAUSE_DEPTH);
    }

    #[test]
    fn run_results_only_change_their_error() {
        let finished = json!({ "id": "run", "status": "finished" });
        assert_eq!(serialize_run_result(&finished).unwrap(), finished);
        assert_eq!(deserialize_run_result(&finished).unwrap(), finished);
        let failed = json!({ "id": "run", "error": { "name": "Error", "message": "no", CURSOR_SDK_ERROR_KIND: "CursorSdkError" } });
        let serialized = serialize_run_result(&failed).unwrap();
        assert_eq!(
            serialized,
            json!({ "id": "run", "error": { "name": "Error", "message": "no", "sdkErrorKind": "CursorSdkError" } })
        );
        assert_eq!(deserialize_run_result(&serialized).unwrap(), failed);
    }

    #[test]
    fn request_frames_use_the_worker_field_names() {
        for (frame, expected) in [
            (
                CursorWorkerRequestBody::Open {
                    operation: "create".to_owned(),
                    agent_id: None,
                    store_cwd: Some("/repo".to_owned()),
                    options: json!({}),
                    thread_id: "thread".to_owned(),
                    provider_session_id: "session".to_owned(),
                },
                json!({ "id": 1, "type": "open", "operation": "create", "storeCwd": "/repo", "options": {}, "threadId": "thread", "providerSessionId": "session" }),
            ),
            (
                CursorWorkerRequestBody::StopBackgroundShell {
                    session_id: 2,
                    shell_id: "s".to_owned(),
                },
                json!({ "id": 1, "type": "stopBackgroundShell", "sessionId": 2, "shellId": "s" }),
            ),
            (
                CursorWorkerRequestBody::Close,
                json!({ "id": 1, "type": "close" }),
            ),
            (
                CursorWorkerRequestBody::TextGenerate {
                    prompt: "p".to_owned(),
                    api_key: "k".to_owned(),
                    model: json!({ "id": "m" }),
                    cwd: "/c".to_owned(),
                    state_root: "/s".to_owned(),
                },
                json!({ "id": 1, "type": "textGenerate", "prompt": "p", "apiKey": "k", "model": { "id": "m" }, "cwd": "/c", "stateRoot": "/s" }),
            ),
        ] {
            let request = CursorWorkerRequest { id: 1, body: frame };
            let line = encode_worker_frame(&request).unwrap();
            assert!(line.ends_with("}\n"));
            let decoded = decode_worker_frame(&line).unwrap();
            assert_eq!(decoded, expected);
            assert_eq!(CursorWorkerRequest::deserialize(decoded).unwrap(), request);
        }
    }

    #[test]
    fn message_frames_use_the_worker_field_names() {
        let failure = SerializedRunnerFailure {
            method: "send".to_owned(),
            cause: serialize_worker_error(&json!("boom"), 0),
        };
        let failure_json =
            json!({ "method": "send", "cause": { "name": "Error", "message": "boom" } });
        for (message, expected) in [
            (
                CursorWorkerMessage::Response {
                    id: 1,
                    outcome: CursorWorkerOutcome::Ok(Value::Null),
                },
                json!({ "type": "response", "id": 1, "ok": true, "result": null }),
            ),
            (
                CursorWorkerMessage::RunDone {
                    send_id: 3,
                    outcome: CursorWorkerOutcome::Err(failure),
                },
                json!({ "type": "runDone", "sendId": 3, "ok": false, "error": failure_json }),
            ),
            (
                CursorWorkerMessage::BackgroundShell {
                    session_id: 2,
                    event: SerializedBackgroundShellEvent::Ended {
                        id: "s".to_owned(),
                        pid: None,
                        command: "ls".to_owned(),
                        stopped: false,
                        exit_code: Some(0),
                        output_path: None,
                    },
                },
                json!({ "type": "backgroundShell", "sessionId": 2, "event": { "type": "ended", "id": "s", "command": "ls", "stopped": false, "exitCode": 0 } }),
            ),
        ] {
            let decoded = decode_worker_frame(&encode_worker_frame(&message).unwrap()).unwrap();
            assert_eq!(decoded, expected);
            assert_eq!(CursorWorkerMessage::deserialize(decoded).unwrap(), message);
        }
    }
}
