//! Reads what a client sends to `/mcp`, and refuses it in the words of Node's MCP library
//! (`admitHttp` in effect's internal/mcpRuntime.ts). What is not read here is Node's to answer.

use axum::http::{HeaderMap, StatusCode};
use ortres_shared::js_json::stringify;
use serde_json::{Map, Value, json};

pub const VERSION_HEADER: &str = "mcp-protocol-version";
/// The only version that has sessions, so every client agrees to it on `initialize`.
pub const PROTOCOL_VERSION: &str = "2025-06-18";
/// This one has none. `stateless` answers it without Node.
pub const STATELESS_VERSION: &str = "2026-07-28";
pub const VERSION_CLAIM: &str = "io.modelcontextprotocol/protocolVersion";
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

pub const INVALID_PARAMS: i32 = -32602;
pub const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_REQUEST: i32 = -32600;
const UNSUPPORTED_VERSION: i32 = -32022;

/// The methods of a session that are not answered here.
const NODE_METHODS: [&str; 9] = [
    "completion/complete",
    "logging/setLevel",
    "prompts/get",
    "resources/directory/read",
    "resources/read",
    "resources/subscribe",
    "resources/unsubscribe",
    "skills/get",
    "skills/list",
];

#[derive(Debug, PartialEq, Eq)]
pub enum Judged {
    Plain,
    Refused(StatusCode),
    /// Node reads the request.
    Unusual,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Refusal {
    pub status: StatusCode,
    /// Empty without one.
    pub body: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    Accepted,
    Refused(Refusal),
    Node,
}

#[derive(Debug, PartialEq)]
pub enum Asked {
    Open,
    Ping,
    /// A list with nothing in it, by the name of its entries.
    Empty(&'static str),
    /// Every list has one page.
    UnknownCursor,
    UnknownMethod(String),
    Tools,
    Call {
        tool: String,
        arguments: Map<String, Value>,
    },
}

#[derive(Debug, PartialEq)]
pub enum Message {
    Request {
        /// As JSON, so that `1` and `"1"` differ.
        id: String,
        /// `None` for one that Node answers.
        asked: Option<Asked>,
    },
    /// Names the request that it cancels.
    Cancelled(String),
    Notification,
    Response,
    Node,
}

/// The value of a header that was sent once.
pub fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

/// `None` when only Node can tell.
fn media_types(headers: &HeaderMap, name: &str) -> Option<Vec<String>> {
    if !headers.contains_key(name) {
        return Some(Vec::new());
    }
    let value = header(headers, name)?.to_ascii_lowercase();
    if value.contains("q=") {
        return None;
    }
    let kind = |part: &str| part.split(';').next().unwrap_or(part).trim().to_owned();
    Some(value.split(',').map(kind).collect())
}

pub fn judge(headers: &HeaderMap) -> Judged {
    let unusual = ["content-encoding", "mcp-method", "mcp-name"];
    let (Some(sent), Some(accepted)) = (
        media_types(headers, "content-type"),
        media_types(headers, "accept"),
    ) else {
        return Judged::Unusual;
    };
    if unusual.iter().any(|name| headers.contains_key(*name)) {
        return Judged::Unusual;
    }
    if sent.first().is_none_or(|kind| kind != "application/json") {
        return Judged::Refused(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let takes = |kind: &str| accepted.iter().any(|accepted| accepted == kind);
    if !takes("application/json") || !takes("text/event-stream") {
        return Judged::Refused(StatusCode::NOT_ACCEPTABLE);
    }
    let short = header(headers, "content-length")
        .and_then(|length| length.parse::<usize>().ok())
        .is_some_and(|length| length <= MAX_BODY_BYTES);
    let versioned = header(headers, VERSION_HEADER).is_some();
    if short && versioned == headers.contains_key(VERSION_HEADER) {
        Judged::Plain
    } else {
        Judged::Unusual
    }
}

/// A request id as JSON; `None` for a number that JavaScript would write differently.
fn request_id(id: &Value) -> Option<String> {
    let known = id.is_string()
        || id
            .as_i64()
            .is_some_and(|number| number.unsigned_abs() <= MAX_SAFE_INTEGER);
    known.then(|| stringify(id).ok()).flatten()
}

fn refused(status: StatusCode, id: &str, error: &Value) -> Admission {
    Admission::Refused(Refusal {
        status,
        body: Some(format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{error}}}"#)),
    })
}

fn invalid(status: StatusCode, id: &str, message: &str) -> Admission {
    let error = json!({ "code": INVALID_REQUEST, "message": message, "_tag": "InvalidRequest" });
    refused(status, id, &error)
}

/// `version` is what the header says. In a session, that is one that is open.
pub fn admit(version: Option<&str>, in_session: bool, message: &Value) -> Admission {
    if let Value::Array(batch) = message {
        return if batch.is_empty() {
            invalid(StatusCode::BAD_REQUEST, "null", "Invalid Request")
        } else {
            Admission::Refused(Refusal {
                status: StatusCode::BAD_REQUEST,
                body: None,
            })
        };
    }
    let id = message.get("id");
    let named = id.is_some_and(|id| id.is_string() || id.is_number());
    let id_text = match id {
        Some(id) if named => match request_id(id) {
            Some(id) => id,
            None => return Admission::Node,
        },
        _ => "null".to_owned(),
    };
    let method = message.get("method").and_then(Value::as_str);
    let json_rpc = message.get("jsonrpc").and_then(Value::as_str) == Some("2.0");
    let is_request = json_rpc && (id.is_none() || named) && method.is_some();
    let is_response = json_rpc
        && (named || id.is_some_and(Value::is_null))
        && message.get("result").is_some() != message.get("error").is_some();
    let opens = method == Some("initialize");

    let meta = message.get("params").and_then(|params| params.get("_meta"));
    if meta.is_some_and(|meta| meta.get(VERSION_CLAIM).is_some()) {
        return Admission::Node;
    }
    if !(opens && json_rpc && named) {
        match version {
            None | Some(PROTOCOL_VERSION) => {}
            Some(STATELESS_VERSION) => return Admission::Node,
            Some(version) => {
                let error = json!({
                    "code": UNSUPPORTED_VERSION,
                    "message": format!("Unsupported protocol version '{version}'"),
                    "data": {
                        "supported": [PROTOCOL_VERSION, STATELESS_VERSION],
                        "requested": version,
                    },
                });
                return refused(StatusCode::BAD_REQUEST, &id_text, &error);
            }
        }
    }
    if !is_request && !is_response {
        return invalid(StatusCode::OK, &id_text, "Invalid Request");
    }
    let misplaced = match (opens, in_session) {
        (true, true) => "initialize must not include an MCP-Session-Id header",
        (false, false) => "MCP-Session-Id header is required; send initialize to start a session",
        _ => return Admission::Accepted,
    };
    invalid(StatusCode::BAD_REQUEST, &id_text, misplaced)
}

/// What is said in a message that was accepted.
pub fn read(message: Value) -> Message {
    let Value::Object(message) = message else {
        return Message::Node;
    };
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return Message::Response;
    };
    match message.get("id") {
        Some(Value::Null) => Message::Response,
        Some(id) => match request_id(id) {
            Some(id) => Message::Request {
                id,
                asked: read_asked(message),
            },
            None => Message::Node,
        },
        None if method == "notifications/cancelled" => {
            let cancelled = message
                .get("params")
                .and_then(|params| params.get("requestId"));
            match cancelled {
                Some(id @ (Value::String(_) | Value::Number(_))) => {
                    request_id(id).map_or(Message::Node, Message::Cancelled)
                }
                _ => Message::Notification,
            }
        }
        None => Message::Notification,
    }
}

fn plain_meta(meta: &Value) -> bool {
    meta.as_object().is_some_and(|meta| {
        meta.iter().all(|(key, value)| match key.as_str() {
            "progressToken" => request_id(value).is_some(),
            key => !key.starts_with("io.modelcontextprotocol/"),
        })
    })
}

fn read_asked(mut message: Map<String, Value>) -> Option<Asked> {
    let known = |key: &String| matches!(key.as_str(), "jsonrpc" | "id" | "method" | "params");
    if !message.keys().all(known) {
        return None;
    }
    let mut params = match message.remove("params") {
        None => Map::new(),
        Some(Value::Object(params)) => params,
        Some(_) => return None,
    };
    if !params.remove("_meta").as_ref().is_none_or(plain_meta) {
        return None;
    }
    let list = match message.get("method")?.as_str()? {
        "initialize" => return opens(&params).then_some(Asked::Open),
        "ping" => return params.is_empty().then_some(Asked::Ping),
        "tools/call" => return read_call(params),
        "tools/list" => Asked::Tools,
        "prompts/list" => Asked::Empty("prompts"),
        "resources/list" => Asked::Empty("resources"),
        "resources/templates/list" => Asked::Empty("resourceTemplates"),
        method if NODE_METHODS.contains(&method) => return None,
        method => return Some(Asked::UnknownMethod(method.to_owned())),
    };
    let asked = match params.remove("cursor") {
        None => list,
        Some(Value::String(_)) => Asked::UnknownCursor,
        Some(_) => return None,
    };
    params.is_empty().then_some(asked)
}

fn read_call(mut params: Map<String, Value>) -> Option<Asked> {
    let Value::String(tool) = params.remove("name")? else {
        return None;
    };
    let arguments = match params.remove("arguments") {
        None => Map::new(),
        Some(Value::Object(arguments)) => arguments,
        Some(_) => return None,
    };
    params.is_empty().then_some(Asked::Call { tool, arguments })
}

/// Whether Node's schema of `initialize` takes the parameters. It ignores what it does not know.
fn opens(params: &Map<String, Value>) -> bool {
    fn optional(of: &Value, key: &str, is: impl Fn(&Value) -> bool) -> bool {
        of.get(key).is_none_or(is)
    }
    let text = |of: &Value, key: &str| of.get(key).is_some_and(Value::is_string);
    params.get("protocolVersion").is_some_and(Value::is_string)
        && params.get("clientInfo").is_some_and(|client| {
            text(client, "name")
                && text(client, "version")
                && optional(client, "title", Value::is_string)
        })
        && params.get("capabilities").is_some_and(|capabilities| {
            let object = |key: &str| optional(capabilities, key, Value::is_object);
            let experiments = |all: &Value| {
                all.as_object()
                    .is_some_and(|all| all.values().all(Value::is_object))
            };
            capabilities.is_object()
                && ["elicitation", "extensions", "roots", "sampling"]
                    .into_iter()
                    .all(object)
                && optional(capabilities, "experimental", experiments)
                && optional(capabilities, "roots", |roots| {
                    optional(roots, "listChanged", Value::is_boolean)
                })
        })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn headers(sent: &[(&'static str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in sent {
            headers.append(*name, value.parse().unwrap());
        }
        headers
    }

    #[test]
    fn leaves_headers_it_cannot_judge_to_node() {
        let plain = [
            ("content-type", "Application/JSON; charset=utf-8"),
            ("accept", "text/event-stream ; a=b, APPLICATION/JSON"),
            ("content-length", "2"),
        ];
        assert_eq!(judge(&headers(&plain)), Judged::Plain);
        for more in [
            &[("mcp-method", "ping")][..],
            &[("content-encoding", "gzip")],
            &[("accept", "text/html")],
            &[("content-length", "2")],
            &[
                (VERSION_HEADER, PROTOCOL_VERSION),
                (VERSION_HEADER, "2020-01-01"),
            ],
        ] {
            let sent = [&plain[..], more].concat();
            assert_eq!(judge(&headers(&sent)), Judged::Unusual, "{more:?}");
        }
        let [kind, accept, _] = plain;
        for sent in [
            &[kind, accept][..],
            &[kind, accept, ("content-length", "1048577")],
            &[kind, ("accept", "application/json;q=0.5"), plain[2]],
        ] {
            assert_eq!(judge(&headers(sent)), Judged::Unusual, "{sent:?}");
        }
        let none = Judged::Refused(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(judge(&headers(&[accept])), none);
        let none = Judged::Refused(StatusCode::NOT_ACCEPTABLE);
        assert_eq!(judge(&headers(&[kind])), none);
    }

    #[test]
    fn leaves_messages_it_cannot_read_to_node() {
        let request = |method: &str, params: Value| {
            read(json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
        };
        let nodes = Message::Request {
            id: "1".to_owned(),
            asked: None,
        };
        for (method, params) in [
            ("ping", json!([])),
            ("ping", json!({ "a": 1 })),
            ("ping", json!({ "_meta": { "progressToken": 1.5 } })),
            (
                "ping",
                json!({ "_meta": { "io.modelcontextprotocol/logLevel": "info" } }),
            ),
            ("tools/list", json!({ "cursor": 1 })),
            ("tools/list", json!({ "a": 1 })),
            ("tools/call", json!({})),
            ("tools/call", json!({ "name": "a", "arguments": [] })),
            ("resources/read", json!({ "uri": "a://b" })),
            ("initialize", json!({})),
        ] {
            assert_eq!(request(method, params.clone()), nodes, "{method} {params}");
        }
        let known = Message::Request {
            id: "1".to_owned(),
            asked: Some(Asked::Ping),
        };
        let meta = json!({ "_meta": { "progressToken": 1, "claudecode/toolUseId": "a" } });
        assert_eq!(request("ping", meta), known);

        for id in [json!(1.5), json!(9_007_199_254_740_992_u64)] {
            let message = json!({ "jsonrpc": "2.0", "id": id, "method": "ping" });
            assert_eq!(admit(None, true, &message), Admission::Node);
            let method = "notifications/cancelled";
            let message = json!({ "method": method, "params": { "requestId": id } });
            assert_eq!(read(message), Message::Node);
        }
        let claim = json!({ "_meta": { VERSION_CLAIM: STATELESS_VERSION } });
        let claiming = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping", "params": claim });
        assert_eq!(admit(None, true, &claiming), Admission::Node);
    }
}
