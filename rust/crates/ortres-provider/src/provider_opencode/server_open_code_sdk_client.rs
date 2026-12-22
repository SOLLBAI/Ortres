#![allow(dead_code)]
//! `createOpencodeClient` of `@opencode-ai/sdk/v2` (1.15.13), for the operations Ortres calls.
//! `event.subscribe` streams and is not one of them.

use std::sync::Arc;

use reqwest::Method;
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE};
use serde_json::{Map, Value, json};

use super::server_open_code_runtime::OpenCodeRuntimeError;
use super::server_open_code_runtime::resolve_open_code_variant::{
    OpencodeClientConfig, error_detail,
};
use super::server_open_code_runtime_inventory::SdkCallFn;
use crate::provider_failure::encode_uri_component;

const DIRECTORY_HEADER: &str = "x-opencode-directory";

struct Operation {
    method: Method,
    /// `{name}` takes the parameter of that name.
    url: &'static str,
    query: Names,
    body: Names,
}

type Names = &'static [&'static str];

fn operation(name: &str) -> Option<Operation> {
    const SCOPE: &[&str] = &["directory", "workspace"];
    const PROMPT: &[&str] = &[
        "messageID",
        "model",
        "agent",
        "noReply",
        "tools",
        "format",
        "system",
        "variant",
        "parts",
    ];
    let get = |url: &'static str| -> (Method, &'static str, Names, Names) {
        (Method::GET, url, SCOPE, &[])
    };
    let post = |url: &'static str, body: Names| -> (Method, &'static str, Names, Names) {
        (Method::POST, url, SCOPE, body)
    };
    let (method, url, query, body): (Method, &'static str, Names, Names) = match name {
        "global.health" => (Method::GET, "/global/health", &[], &[]),
        "app.agents" => get("/agent"),
        "app.skills" => get("/skill"),
        "command.list" => get("/command"),
        "provider.list" => get("/provider"),
        "mcp.add" => post("/mcp", &["name", "config"]),
        "mcp.disconnect" => post("/mcp/{name}/disconnect", &[]),
        "mcp.status" => get("/mcp"),
        "permission.reply" => post("/permission/{requestID}/reply", &["reply", "message"]),
        "question.reply" => post("/question/{requestID}/reply", &["answers"]),
        "session.abort" => post("/session/{sessionID}/abort", &[]),
        "session.children" => get("/session/{sessionID}/children"),
        "session.command" => post(
            "/session/{sessionID}/command",
            &[
                "messageID",
                "agent",
                "model",
                "arguments",
                "command",
                "variant",
                "parts",
            ],
        ),
        "session.create" => post(
            "/session",
            &[
                "parentID",
                "title",
                "agent",
                "model",
                "metadata",
                "permission",
                "workspaceID",
            ],
        ),
        "session.delete" => (Method::DELETE, "/session/{sessionID}", SCOPE, &[]),
        "session.fork" => post("/session/{sessionID}/fork", &["messageID"]),
        "session.get" => get("/session/{sessionID}"),
        "session.messages" => (
            Method::GET,
            "/session/{sessionID}/message",
            &["directory", "workspace", "limit", "before"],
            &[],
        ),
        "session.prompt" => post("/session/{sessionID}/message", PROMPT),
        "session.promptAsync" => post("/session/{sessionID}/prompt_async", PROMPT),
        "session.status" => get("/session/status"),
        "session.summarize" => post(
            "/session/{sessionID}/summarize",
            &["providerID", "modelID", "auto"],
        ),
        "session.update" => (
            Method::PATCH,
            "/session/{sessionID}",
            SCOPE,
            &["title", "metadata", "permission", "time"],
        ),
        _ => return None,
    };
    Some(Operation {
        method,
        url,
        query,
        body,
    })
}

/// `String(value)` for a path or query parameter.
fn parameter_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `buildUrl`.
fn build_url(base_url: &str, operation: &Operation, parameters: &Map<String, Value>) -> String {
    let base_url = base_url.strip_suffix('/').unwrap_or(base_url);
    let path = operation
        .url
        .split('/')
        .map(|segment| {
            segment
                .strip_prefix('{')
                .and_then(|name| name.strip_suffix('}'))
                .and_then(|name| parameters.get(name))
                .filter(|value| !value.is_null())
                .map_or_else(
                    || segment.to_owned(),
                    |value| encode_uri_component(&parameter_text(value)),
                )
        })
        .collect::<Vec<_>>()
        .join("/");
    let search: Vec<String> = operation
        .query
        .iter()
        .filter_map(|name| {
            let value = parameters.get(*name).filter(|value| !value.is_null())?;
            Some(format!(
                "{name}={}",
                encode_uri_component(&parameter_text(value))
            ))
        })
        .collect();
    if search.is_empty() {
        format!("{base_url}{path}")
    } else {
        format!("{base_url}{path}?{}", search.join("&"))
    }
}

/// `getParseAs`, reduced to what a JSON envelope can carry.
enum ParseAs {
    Json,
    Text,
    /// A stream, blob or form, which has no JSON fields.
    Opaque,
}

fn parse_as(content_type: Option<&str>) -> ParseAs {
    let Some(content_type) = content_type.filter(|value| !value.is_empty()) else {
        return ParseAs::Opaque;
    };
    let content = content_type.split(';').next().unwrap_or_default().trim();
    if content.starts_with("application/json") || content.ends_with("+json") {
        ParseAs::Json
    } else if content == "multipart/form-data"
        || ["application/", "audio/", "image/", "video/"]
            .iter()
            .any(|kind| content.starts_with(kind))
    {
        ParseAs::Opaque
    } else if content.starts_with("text/") {
        ParseAs::Text
    } else {
        ParseAs::Json
    }
}

/// The message `wrapClientError` gives a non-2xx answer.
fn client_error_message(body: &Value, description: &str) -> String {
    let text = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    match body {
        Value::Object(fields) if !fields.is_empty() => {
            text(fields.get("data").and_then(|data| data.get("message")))
                .or_else(|| text(fields.get("message")))
                .or_else(|| text(fields.get("name")))
                .unwrap_or_else(|| description.to_owned())
        }
        Value::Array(items) if !items.is_empty() => description.to_owned(),
        Value::String(message) if !message.is_empty() => message.clone(),
        _ => format!("opencode server {description}: (empty response body)"),
    }
}

/// `createOpencodeClient`.
pub fn create_opencode_client(config: &OpencodeClientConfig) -> SdkCallFn {
    let client = reqwest::Client::new();
    let config = config.clone();
    Arc::new(move |name, parameters| {
        let (client, config) = (client.clone(), config.clone());
        Box::pin(async move {
            request(&client, &config, name, parameters)
                .await
                .map_err(|message| {
                    let detail = error_detail(&message);
                    OpenCodeRuntimeError::with_cause(name, detail, message)
                })
        })
    })
}

async fn request(
    client: &reqwest::Client,
    config: &OpencodeClientConfig,
    name: &str,
    parameters: Option<Value>,
) -> Result<Value, String> {
    let operation = operation(name)
        .ok_or_else(|| format!("The OpenCode SDK operation {name} is not supported"))?;
    let parameters = match parameters {
        Some(Value::Object(parameters)) => parameters,
        _ => Map::new(),
    };
    let url = build_url(&config.base_url, &operation, &parameters);
    let mut url =
        reqwest::Url::parse(&url).map_err(|_| format!("Failed to parse URL from {url}"))?;
    let has_directory = !config.directory.is_empty();
    let mut request_headers = Vec::new();
    if has_directory {
        if operation.method == Method::GET {
            if !url.query_pairs().any(|(key, _)| key == "directory") {
                url.query_pairs_mut()
                    .append_pair("directory", &config.directory);
            }
        } else {
            request_headers.push((
                DIRECTORY_HEADER.to_owned(),
                encode_uri_component(&config.directory),
            ));
        }
    }
    request_headers.extend(config.headers.iter().cloned());
    let method = operation.method.clone();
    let mut request = client.request(method.clone(), url.clone());
    for (key, value) in request_headers {
        request = request.header(key, value);
    }
    let body: Map<String, Value> = operation
        .body
        .iter()
        .filter_map(|key| Some(((*key).to_owned(), parameters.get(*key)?.clone())))
        .collect();
    if !body.is_empty() {
        request = request.json(&body);
    }
    let response = request
        .send()
        .await
        .map_err(|_| "fetch failed".to_owned())?;
    let header = |name| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let content_type = header(CONTENT_TYPE);
    let is_empty = header(CONTENT_LENGTH).as_deref() == Some("0");
    if content_type.as_deref() == Some("text/html") {
        return Err("Request is not supported by this version of OpenCode Server (Server responded with text/html)".to_owned());
    }
    let status = response.status();
    let text = response.text().await.map_err(|_| "terminated".to_owned())?;
    if status.is_success() {
        let parse_as = parse_as(content_type.as_deref());
        let data = match parse_as {
            ParseAs::Opaque => json!({}),
            ParseAs::Text => Value::String(text),
            ParseAs::Json if is_empty || status.as_u16() == 204 || text.is_empty() => json!({}),
            ParseAs::Json => serde_json::from_str(&text).map_err(|error| error.to_string())?,
        };
        return Ok(json!({ "data": data }));
    }
    let body = serde_json::from_str(&text)
        .ok()
        .filter(|body: &Value| !body.is_null())
        .unwrap_or(Value::String(text));
    if !config.throw_on_error {
        return Ok(json!({ "error": body }));
    }
    let reason = status
        .canonical_reason()
        .map(|reason| format!(" {reason}"))
        .unwrap_or_default();
    let description = format!("{method} {url} → {}{reason}", status.as_u16());
    Err(client_error_message(&body, &description))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(super) mod tests {
    use pretty_assertions::assert_eq;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::mpsc;

    use super::*;

    #[derive(Debug, Clone)]
    pub struct SdkRequest {
        pub method: String,
        pub path: String,
        pub query: String,
        /// Names in lower case.
        pub headers: Vec<(String, String)>,
        pub body: String,
    }

    impl SdkRequest {
        fn header(&self, name: &str) -> Option<&str> {
            let (_, value) = self.headers.iter().find(|(key, _)| key == name)?;
            Some(value)
        }
    }

    /// A loopback server answering each request once with JSON, or never.
    pub struct SdkServer {
        base_url: String,
        pub started: mpsc::UnboundedReceiver<SdkRequest>,
        /// The path of each unanswered request whose connection the client closed.
        pub dropped: mpsc::UnboundedReceiver<String>,
    }

    async fn read_request(stream: &mut TcpStream) -> SdkRequest {
        let mut received = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            let text = String::from_utf8_lossy(&received).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let mut lines = head.lines();
                let mut start = lines.next().unwrap().split(' ');
                let headers: Vec<(String, String)> = lines
                    .filter_map(|line| line.split_once(": "))
                    .map(|(key, value)| (key.to_lowercase(), value.to_owned()))
                    .collect();
                let length: usize = headers
                    .iter()
                    .find(|(key, _)| key == "content-length")
                    .map_or(0, |(_, value)| value.parse().unwrap());
                if body.len() >= length {
                    let method = start.next().unwrap().to_owned();
                    let target = start.next().unwrap();
                    let (path, query) = target.split_once('?').unwrap_or((target, ""));
                    return SdkRequest {
                        method,
                        path: path.to_owned(),
                        query: query.to_owned(),
                        headers,
                        body: body.to_owned(),
                    };
                }
            }
            let read = stream.read(&mut buffer).await.unwrap();
            assert_ne!(read, 0, "the request ended early");
            received.extend_from_slice(&buffer[..read]);
        }
    }

    impl SdkServer {
        pub async fn start(
            answer: impl Fn(&SdkRequest) -> Option<Value> + Send + Sync + 'static,
        ) -> Self {
            Self::start_raw(move |request| {
                answer(request).map(|body| (200, "application/json", body.to_string()))
            })
            .await
        }

        async fn start_raw(
            answer: impl Fn(&SdkRequest) -> Option<(u16, &'static str, String)> + Send + Sync + 'static,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base_url = format!("http://{}", listener.local_addr().unwrap());
            let (start, started) = mpsc::unbounded_channel();
            let (drop, dropped) = mpsc::unbounded_channel();
            let answer = Arc::new(answer);
            tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let (start, drop, answer) = (start.clone(), drop.clone(), answer.clone());
                    tokio::spawn(async move {
                        let request = read_request(&mut stream).await;
                        let _ = start.send(request.clone());
                        let Some((status, content_type, body)) = answer(&request) else {
                            let _ = stream.read(&mut [0; 1]).await;
                            let _ = drop.send(request.path);
                            return;
                        };
                        let head = format!(
                            "HTTP/1.1 {status} Status\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                            body.len()
                        );
                        stream.write_all(head.as_bytes()).await.unwrap();
                        stream.write_all(body.as_bytes()).await.unwrap();
                        let _ = stream.shutdown().await;
                    });
                }
            });
            Self {
                base_url,
                started,
                dropped,
            }
        }

        pub fn client(&self, directory: &str) -> SdkCallFn {
            create_opencode_client(&OpencodeClientConfig {
                base_url: format!("{}/", self.base_url),
                directory: directory.to_owned(),
                headers: vec![("Authorization".to_owned(), "Basic x".to_owned())],
                throw_on_error: true,
            })
        }
    }

    #[tokio::test]
    async fn reads_carry_the_directory_in_the_query_and_writes_in_a_header() {
        let mut server = SdkServer::start(|_| Some(json!({ "id": "ses_1" }))).await;
        let client = server.client("/work dir");
        let input = json!({ "sessionID": "ses/1", "limit": 5, "unknown": true });
        let answer = client("session.messages", Some(input)).await.unwrap();
        assert_eq!(answer, json!({ "data": { "id": "ses_1" } }));
        let request = server.started.recv().await.unwrap();
        assert_eq!(request.method, "GET");
        assert_eq!(request.path, "/session/ses%2F1/message");
        assert_eq!(request.query, "limit=5&directory=%2Fwork+dir");
        assert_eq!(request.header("authorization"), Some("Basic x"));
        assert_eq!(request.header(DIRECTORY_HEADER), None);

        let input = json!({ "sessionID": "ses_1", "title": "Renamed" });
        client("session.update", Some(input)).await.unwrap();
        let request = server.started.recv().await.unwrap();
        assert_eq!(request.method, "PATCH");
        assert_eq!(request.query, "");
        assert_eq!(request.header(DIRECTORY_HEADER), Some("%2Fwork%20dir"));
        assert_eq!(request.header("content-type"), Some("application/json"));
        assert_eq!(request.body, r#"{"title":"Renamed"}"#);

        let input = json!({ "sessionID": "ses_1" });
        client("session.abort", Some(input)).await.unwrap();
        let request = server.started.recv().await.unwrap();
        assert_eq!(
            (request.method.as_str(), request.body.as_str()),
            ("POST", "")
        );
        assert_eq!(request.header("content-type"), None);
    }

    #[tokio::test]
    async fn failures_carry_the_servers_message() {
        for (status, content_type, body, detail) in [
            (
                400,
                "application/json",
                r#"{"name":"BadRequest","data":{"message":"no such model"}}"#,
                "no such model".to_owned(),
            ),
            (500, "text/plain", "broken", "broken".to_owned()),
            (
                200,
                "text/html",
                "<html>",
                "Request is not supported by this version of OpenCode Server (Server responded with text/html)"
                    .to_owned(),
            ),
        ] {
            let server =
                SdkServer::start_raw(move |_| Some((status, content_type, body.to_owned()))).await;
            let error = server.client("")("provider.list", None).await.unwrap_err();
            assert_eq!(error.operation, "provider.list");
            assert_eq!(error.detail, detail);
        }
        let server = SdkServer::start_raw(|_| Some((503, "text/plain", String::new()))).await;
        let error = server.client("")("global.health", None).await.unwrap_err();
        assert_eq!(
            error.detail,
            format!(
                "opencode server GET {}/global/health → 503 Service Unavailable: (empty response body)",
                server.base_url
            )
        );
    }

    #[tokio::test]
    async fn an_unreachable_server_is_a_failed_fetch() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let client = create_opencode_client(&OpencodeClientConfig {
            base_url,
            directory: String::new(),
            headers: Vec::new(),
            throw_on_error: true,
        });
        let error = client("global.health", None).await.unwrap_err();
        assert_eq!(error.detail, "fetch failed");
    }
}
