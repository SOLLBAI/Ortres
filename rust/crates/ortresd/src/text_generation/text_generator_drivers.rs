#![allow(dead_code)]
#![allow(clippy::type_complexity)]

use std::future::Future;
use std::pin::Pin;
use std::sync::LazyLock;
use std::time::Duration;

use indexmap::IndexMap;
use ortres_shared::js_text::{js_trim, locale_compare};
use serde::Deserialize;
use serde::de::{DeserializeOwned, Deserializer};
use serde_json::{Value, json};

pub const GENERATE_TIMEOUT: &str = "2 minutes";
pub const LIST_MODELS_TIMEOUT: &str = "25 seconds";
pub const MAX_MODEL_PAGES: usize = 10;
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Without `Debug`, which would print the key.
#[derive(Clone, PartialEq, Eq)]
pub struct TextGeneratorConnection {
    pub base_url: String,
    pub api_key: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextGeneratorRequestError {
    pub detail: String,
    pub cause: Option<Value>,
}

impl TextGeneratorRequestError {
    fn new(detail: String, cause: Option<Value>) -> Self {
        Self { detail, cause }
    }
}

impl std::fmt::Display for TextGeneratorRequestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for TextGeneratorRequestError {}

pub struct TextGeneratorDriver {
    pub kind: &'static str,
    pub generate: fn(
        &TextGeneratorConnection,
        &str,
        &str,
    ) -> Pin<
        Box<dyn Future<Output = Result<String, TextGeneratorRequestError>> + Send>,
    >,
    pub list_models: fn(
        &TextGeneratorConnection,
    ) -> Pin<
        Box<dyn Future<Output = Result<Vec<Value>, TextGeneratorRequestError>> + Send>,
    >,
}

impl Clone for TextGeneratorDriver {
    fn clone(&self) -> Self {
        *self
    }
}

impl Copy for TextGeneratorDriver {}

pub type ApiErrorBody = Value;

pub fn decode_api_error_body(body: &Value) -> Option<ApiErrorBody> {
    let message = body.get("error")?.get("message")?.as_str()?;
    Some(json!({ "error": { "message": message } }))
}

fn utf16_slice(value: &str, limit: usize) -> String {
    let units: Vec<u16> = value.encode_utf16().take(limit).collect();
    String::from_utf16_lossy(&units)
}

pub fn describe_status(label: &str, status: i64, message: Option<&str>) -> String {
    let reason = match status {
        401 | 403 => "rejected the API key".to_string(),
        404 => "couldn't find that model or endpoint".to_string(),
        429 => "is rate-limiting requests".to_string(),
        _ => format!("returned HTTP {status}"),
    };
    let detail = message
        .map(js_trim)
        .filter(|trimmed| !trimmed.is_empty())
        .map(|trimmed| utf16_slice(trimmed, 300));
    format!(
        "{label} {reason}{}",
        match detail {
            Some(detail) => format!(": {detail}"),
            None => ".".to_string(),
        }
    )
}

pub fn endpoint(connection: &TextGeneratorConnection, path: &str) -> String {
    format!("{}{}", connection.base_url.trim_end_matches('/'), path)
}

fn http_client() -> reqwest::Client {
    ortres_provider::outbound_client::client_builder()
        .redirect(reqwest::redirect::Policy::none())
        // `fetch` names itself, and some APIs refuse a request that does not.
        .user_agent("node")
        .build()
        .unwrap_or_else(|_| ortres_provider::outbound_client::client())
}

fn reach_error(label: &str, cause: Option<Value>) -> TextGeneratorRequestError {
    TextGeneratorRequestError::new(
        format!("Couldn't reach {label}. Check the base URL and your connection."),
        cause,
    )
}

fn unreadable_reply(label: &str, cause: Option<Value>) -> TextGeneratorRequestError {
    TextGeneratorRequestError::new(
        format!("{label} returned a reply Ortres couldn't read."),
        cause,
    )
}

pub async fn send_json<T: DeserializeOwned>(
    label: &str,
    request: reqwest::RequestBuilder,
) -> Result<T, TextGeneratorRequestError> {
    let response = match crate::fetch_client::send(request).await {
        Ok(response) => response,
        Err(cause) => return Err(reach_error(label, Some(Value::String(cause.to_string())))),
    };
    let status = response.status().as_u16();
    // The statuses `fetch` takes for a redirect.
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        return Err(reach_error(label, None));
    }
    let body = response.bytes().await.ok().and_then(|bytes| {
        // `TextDecoder` replaces invalid UTF-8 and drops a leading byte order mark.
        let text = String::from_utf8_lossy(&bytes);
        serde_json::from_str::<Value>(text.strip_prefix('\u{feff}').unwrap_or(&text)).ok()
    });
    if !(200..300).contains(&status) {
        let message = body
            .as_ref()
            .and_then(decode_api_error_body)
            .and_then(|decoded| decoded["error"]["message"].as_str().map(str::to_string));
        return Err(TextGeneratorRequestError::new(
            describe_status(label, i64::from(status), message.as_deref()),
            None,
        ));
    }
    match body {
        Some(value) => match serde_json::from_value::<T>(value) {
            Ok(decoded) => Ok(decoded),
            Err(cause) => Err(unreadable_reply(
                label,
                Some(Value::String(cause.to_string())),
            )),
        },
        None => {
            let cause = match serde_json::from_value::<T>(Value::Null) {
                Err(error) => Some(Value::String(error.to_string())),
                Ok(_) => None,
            };
            Err(unreadable_reply(label, cause))
        }
    }
}

fn timeout_duration(duration: &str) -> Duration {
    if duration == GENERATE_TIMEOUT {
        Duration::from_secs(120)
    } else if duration == LIST_MODELS_TIMEOUT {
        Duration::from_secs(25)
    } else {
        Duration::from_secs(0)
    }
}

pub async fn with_timeout<F, T>(
    label: &str,
    duration: Duration,
    future: F,
) -> Result<T, TextGeneratorRequestError>
where
    F: Future<Output = Result<T, TextGeneratorRequestError>>,
{
    match tokio::time::timeout(duration, future).await {
        Ok(result) => result,
        Err(_) => Err(TextGeneratorRequestError::new(
            format!("{label} took too long to respond."),
            None,
        )),
    }
}

pub fn sort_models(models: impl IntoIterator<Item = Value>) -> Vec<Value> {
    let mut models: Vec<Value> = models.into_iter().collect();
    models.sort_by(|left, right| {
        let left_id = left.get("id").and_then(Value::as_str).unwrap_or("");
        let right_id = right.get("id").and_then(Value::as_str).unwrap_or("");
        locale_compare(left_id, right_id)
    });
    models
}

pub fn read_model(id: &str, name: Option<&str>) -> Option<Value> {
    let id = js_trim(id);
    if id.is_empty() {
        return None;
    }
    let name = name
        .map(js_trim)
        .filter(|trimmed| !trimmed.is_empty())
        .unwrap_or(id);
    Some(json!({ "id": id, "name": name }))
}

fn nullable_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer)
}

fn optional_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer).map(Some)
}

fn optional_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    bool::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize)]
pub struct ChatCompletion {
    choices: Vec<ChatCompletionChoice>,
}

#[derive(Debug, Deserialize)]
struct ChatCompletionChoice {
    #[serde(deserialize_with = "nullable_string")]
    finish_reason: Option<String>,
    message: ChatCompletionMessage,
}

#[derive(Debug, Deserialize)]
struct ChatCompletionMessage {
    #[serde(deserialize_with = "nullable_string")]
    content: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct OpenAIModelList {
    data: Vec<OpenAIModelListEntry>,
}

#[derive(Debug, Deserialize)]
struct OpenAIModelListEntry {
    id: String,
    #[serde(default, deserialize_with = "optional_string")]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AnthropicMessage {
    #[serde(deserialize_with = "nullable_string")]
    stop_reason: Option<String>,
    content: Vec<AnthropicContentBlock>,
}

#[derive(Debug, Deserialize)]
struct AnthropicContentBlock {
    #[serde(rename = "type")]
    block_type: String,
    #[serde(default, deserialize_with = "optional_string")]
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AnthropicModelPage {
    data: Vec<AnthropicModelEntry>,
    #[serde(default, deserialize_with = "optional_bool")]
    has_more: Option<bool>,
    #[serde(default)]
    last_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AnthropicModelEntry {
    id: String,
    #[serde(default, deserialize_with = "optional_string")]
    display_name: Option<String>,
}

pub fn anthropic_request(
    request: reqwest::RequestBuilder,
    api_key: &str,
) -> reqwest::RequestBuilder {
    request
        .header("x-api-key", api_key)
        .header("anthropic-version", ANTHROPIC_VERSION)
}

fn open_ai_compatible_generate(
    connection: &TextGeneratorConnection,
    model: &str,
    prompt: &str,
) -> Pin<Box<dyn Future<Output = Result<String, TextGeneratorRequestError>> + Send>> {
    let connection = connection.clone();
    let model = model.to_string();
    let prompt = prompt.to_string();
    Box::pin(async move {
        let label = connection.label.clone();
        let client = http_client();
        let mut request = client
            .post(endpoint(&connection, "/chat/completions"))
            .json(&json!({
                "model": model,
                "messages": [{ "role": "user", "content": prompt }],
            }));
        if !connection.api_key.is_empty() {
            request = request.bearer_auth(&connection.api_key);
        }
        let work = async {
            let completion: ChatCompletion = send_json(&label, request).await?;
            let choice = completion.choices.first();
            let text = choice
                .and_then(|choice| choice.message.content.as_deref())
                .map(js_trim);
            if choice.and_then(|choice| choice.finish_reason.as_deref()) == Some("length") {
                return Err(TextGeneratorRequestError::new(
                    format!("{label} reached its output limit."),
                    None,
                ));
            }
            match text {
                Some(text) if !text.is_empty() => Ok(text.to_string()),
                _ => Err(TextGeneratorRequestError::new(
                    format!("{label} returned no text."),
                    None,
                )),
            }
        };
        with_timeout(&label, timeout_duration(GENERATE_TIMEOUT), work).await
    })
}

fn open_ai_compatible_list_models(
    connection: &TextGeneratorConnection,
) -> Pin<Box<dyn Future<Output = Result<Vec<Value>, TextGeneratorRequestError>> + Send>> {
    let connection = connection.clone();
    Box::pin(async move {
        let label = connection.label.clone();
        let client = http_client();
        let mut request = client.get(endpoint(&connection, "/models"));
        if !connection.api_key.is_empty() {
            request = request.bearer_auth(&connection.api_key);
        }
        let work = async {
            let list: OpenAIModelList = send_json(&label, request).await?;
            let models = list
                .data
                .into_iter()
                .filter_map(|entry| read_model(&entry.id, entry.name.as_deref()))
                .collect::<Vec<_>>();
            Ok(sort_models(models))
        };
        with_timeout(&label, timeout_duration(LIST_MODELS_TIMEOUT), work).await
    })
}

#[allow(non_upper_case_globals)]
pub const open_ai_compatible: TextGeneratorDriver = TextGeneratorDriver {
    kind: "openaiCompatible",
    generate: open_ai_compatible_generate,
    list_models: open_ai_compatible_list_models,
};

fn anthropic_generate(
    connection: &TextGeneratorConnection,
    model: &str,
    prompt: &str,
) -> Pin<Box<dyn Future<Output = Result<String, TextGeneratorRequestError>> + Send>> {
    let connection = connection.clone();
    let model = model.to_string();
    let prompt = prompt.to_string();
    Box::pin(async move {
        let label = connection.label.clone();
        let client = http_client();
        let request = anthropic_request(
            client
                .post(endpoint(&connection, "/messages"))
                .json(&json!({
                    "model": model,
                    "max_tokens": 8192,
                    "messages": [{ "role": "user", "content": prompt }],
                })),
            &connection.api_key,
        );
        let work = async {
            let message: AnthropicMessage = send_json(&label, request).await?;
            if message.stop_reason.as_deref() == Some("max_tokens") {
                return Err(TextGeneratorRequestError::new(
                    format!("{label} reached its output limit."),
                    None,
                ));
            }
            let text = message
                .content
                .into_iter()
                .filter_map(|block| {
                    if block.block_type == "text" {
                        block.text.filter(|text| !text.is_empty())
                    } else {
                        None
                    }
                })
                .collect::<String>();
            let text = js_trim(&text);
            if text.is_empty() {
                Err(TextGeneratorRequestError::new(
                    format!("{label} returned no text."),
                    None,
                ))
            } else {
                Ok(text.to_string())
            }
        };
        with_timeout(&label, timeout_duration(GENERATE_TIMEOUT), work).await
    })
}

fn anthropic_list_models(
    connection: &TextGeneratorConnection,
) -> Pin<Box<dyn Future<Output = Result<Vec<Value>, TextGeneratorRequestError>> + Send>> {
    let connection = connection.clone();
    Box::pin(async move {
        let label = connection.label.clone();
        let work = async {
            let client = http_client();
            let mut models: IndexMap<String, Value> = IndexMap::new();
            let mut after: Option<String> = None;
            for _page in 0..MAX_MODEL_PAGES {
                let mut request = client
                    .get(endpoint(&connection, "/models"))
                    .query(&[("limit", "1000")]);
                if let Some(cursor) = after.as_deref().filter(|cursor| !cursor.is_empty()) {
                    request = request.query(&[("after_id", cursor)]);
                }
                let page: AnthropicModelPage =
                    send_json(&label, anthropic_request(request, &connection.api_key)).await?;
                for entry in page.data {
                    if let Some(model) = read_model(&entry.id, entry.display_name.as_deref()) {
                        let id = model["id"].as_str().unwrap_or("").to_string();
                        models.insert(id, model);
                    }
                }
                let last_id = page.last_id;
                if !page.has_more.unwrap_or(false)
                    || last_id.as_deref().is_none_or(str::is_empty)
                    || last_id == after
                {
                    break;
                }
                after = last_id;
            }
            Ok(sort_models(models.into_values()))
        };
        with_timeout(&label, timeout_duration(LIST_MODELS_TIMEOUT), work).await
    })
}

#[allow(non_upper_case_globals)]
pub const anthropic: TextGeneratorDriver = TextGeneratorDriver {
    kind: "anthropic",
    generate: anthropic_generate,
    list_models: anthropic_list_models,
};

pub static TEXT_GENERATOR_DRIVERS: LazyLock<IndexMap<&'static str, TextGeneratorDriver>> =
    LazyLock::new(|| {
        let mut drivers = IndexMap::new();
        drivers.insert(open_ai_compatible.kind, open_ai_compatible);
        drivers.insert(anthropic.kind, anthropic);
        drivers
    });

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::*;
    use pretty_assertions::assert_eq;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        method: String,
        target: String,
        headers: HashMap<String, String>,
        body: String,
    }

    fn parse_request(raw: &str) -> RecordedRequest {
        let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw, ""));
        let mut lines = head.split("\r\n");
        let request_line = lines.next().unwrap_or("");
        let mut parts = request_line.split(' ');
        let method = parts.next().unwrap_or("").to_string();
        let target = parts.next().unwrap_or("").to_string();
        let mut headers = HashMap::new();
        for line in lines {
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
            }
        }
        RecordedRequest {
            method,
            target,
            headers,
            body: body.to_string(),
        }
    }

    async fn start_server<F>(responder: F) -> (String, Arc<Mutex<Vec<RecordedRequest>>>)
    where
        F: Fn(&RecordedRequest, usize) -> (u16, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        tokio::spawn(async move {
            let responder = Arc::new(responder);
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let read = socket.read(&mut chunk).await.unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8_lossy(&buffer);
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        if body.len() >= length {
                            break;
                        }
                    }
                }
                let raw = String::from_utf8_lossy(&buffer).to_string();
                let request = parse_request(&raw);
                let index = {
                    let mut recorded = recorded.lock().expect("lock");
                    recorded.push(request.clone());
                    recorded.len() - 1
                };
                let (status, body) = responder(&request, index);
                let reason = match status {
                    200 => "OK",
                    302 => "Found",
                    429 => "Too Many Requests",
                    _ => "Error",
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        (format!("http://{address}"), requests)
    }

    fn connection(base_url: &str) -> TextGeneratorConnection {
        TextGeneratorConnection {
            base_url: base_url.to_string(),
            api_key: "secret".to_string(),
            label: "Lab".to_string(),
        }
    }

    #[test]
    fn constants_endpoint_and_models_match_the_ts_rules() {
        assert_eq!(GENERATE_TIMEOUT, "2 minutes");
        assert_eq!(LIST_MODELS_TIMEOUT, "25 seconds");
        assert_eq!(MAX_MODEL_PAGES, 10);
        assert_eq!(ANTHROPIC_VERSION, "2023-06-01");
        let mut conn = connection("https://example.test/v1///");
        assert_eq!(endpoint(&conn, "/models"), "https://example.test/v1/models");
        conn.base_url = "https://example.test/user/".to_string();
        assert_eq!(
            endpoint(&conn, "/messages"),
            "https://example.test/user/messages"
        );

        assert_eq!(
            read_model("  gpt-4  ", Some("  GPT Four  ")),
            Some(json!({ "id": "gpt-4", "name": "GPT Four" }))
        );
        assert_eq!(
            read_model("gpt-4", Some("   ")),
            Some(json!({ "id": "gpt-4", "name": "gpt-4" }))
        );
        assert_eq!(
            read_model("gpt-4", None),
            Some(json!({ "id": "gpt-4", "name": "gpt-4" }))
        );
        assert_eq!(read_model("   ", Some("Name")), None);

        let sorted = sort_models(vec![
            json!({ "id": "B", "name": "B" }),
            json!({ "id": "a", "name": "a" }),
        ]);
        assert_eq!(
            sorted,
            vec![
                json!({ "id": "a", "name": "a" }),
                json!({ "id": "B", "name": "B" })
            ]
        );
    }

    #[test]
    fn describe_status_and_error_body_cover_each_branch() {
        assert_eq!(
            describe_status("Lab", 401, None),
            "Lab rejected the API key."
        );
        assert_eq!(
            describe_status("Lab", 403, Some("  forbidden  ")),
            "Lab rejected the API key: forbidden"
        );
        assert_eq!(
            describe_status("Lab", 404, Some("")),
            "Lab couldn't find that model or endpoint."
        );
        assert_eq!(
            describe_status("Lab", 429, Some("slow down")),
            "Lab is rate-limiting requests: slow down"
        );
        assert_eq!(
            describe_status("Lab", 503, Some(&"x".repeat(305))),
            format!("Lab returned HTTP 503: {}", "x".repeat(300))
        );
        assert_eq!(
            describe_status("Lab", 500, Some("   ")),
            "Lab returned HTTP 500."
        );

        assert_eq!(
            decode_api_error_body(&json!({ "error": { "message": "bad", "extra": 1 } })),
            Some(json!({ "error": { "message": "bad" } }))
        );
        assert_eq!(
            decode_api_error_body(&json!({ "error": { "message": 1 } })),
            None
        );
        assert_eq!(decode_api_error_body(&json!({ "error": {} })), None);
        assert_eq!(decode_api_error_body(&json!(null)), None);
    }

    #[tokio::test]
    async fn openai_compatible_generate_and_errors_cover_branches() {
        let (base, requests) = start_server(|request, index| match index {
            0 => {
                assert_eq!(request.method, "POST");
                assert_eq!(request.target, "/v1/chat/completions");
                assert_eq!(
                    request.headers.get("authorization").map(String::as_str),
                    Some("Bearer secret")
                );
                let body: Value = serde_json::from_str(&request.body).expect("body");
                assert_eq!(body["model"], "gpt-4");
                assert_eq!(body["messages"][0]["role"], "user");
                assert_eq!(body["messages"][0]["content"], "hello");
                (
                    200,
                    json!({ "choices": [{ "finish_reason": "stop", "message": { "content": "  hi  " } }] })
                        .to_string(),
                )
            }
            1 => (
                200,
                json!({ "choices": [{ "finish_reason": "length", "message": { "content": "partial" } }] })
                    .to_string(),
            ),
            2 => (
                200,
                json!({ "choices": [{ "finish_reason": "stop", "message": { "content": null } }] })
                    .to_string(),
            ),
            3 => (
                429,
                json!({ "error": { "message": " slow down " } }).to_string(),
            ),
            _ => (200, "{".to_string()),
        })
        .await;
        let conn = connection(&format!("{base}/v1///"));

        let answer = (open_ai_compatible.generate)(&conn, "gpt-4", "hello")
            .await
            .expect("answer");
        assert_eq!(answer, "hi");

        let limited = (open_ai_compatible.generate)(&conn, "gpt-4", "hello")
            .await
            .expect_err("limit");
        assert_eq!(limited.detail, "Lab reached its output limit.");

        let empty = (open_ai_compatible.generate)(&conn, "gpt-4", "hello")
            .await
            .expect_err("empty");
        assert_eq!(empty.detail, "Lab returned no text.");

        let status = (open_ai_compatible.generate)(&conn, "gpt-4", "hello")
            .await
            .expect_err("status");
        assert_eq!(status.detail, "Lab is rate-limiting requests: slow down");
        assert_eq!(status.cause, None);

        let unreadable = (open_ai_compatible.generate)(&conn, "gpt-4", "hello")
            .await
            .expect_err("unreadable");
        assert_eq!(
            unreadable.detail,
            "Lab returned a reply Ortres couldn't read."
        );
        assert!(unreadable.cause.is_some());
        assert_eq!(requests.lock().expect("lock").len(), 5);
    }

    #[tokio::test]
    async fn openai_compatible_list_models_skips_empty_and_sorts() {
        let (base, requests) = start_server(|request, _| {
            assert_eq!(request.method, "GET");
            assert_eq!(request.target, "/models");
            assert!(!request.headers.contains_key("authorization"));
            (
                200,
                json!({
                    "data": [
                        { "id": " b ", "name": " Bee " },
                        { "id": "   ", "name": "Drop" },
                        { "id": "a" },
                        { "id": "c", "name": "  " }
                    ]
                })
                .to_string(),
            )
        })
        .await;
        let mut conn = connection(&base);
        conn.api_key = String::new();
        let models = (open_ai_compatible.list_models)(&conn)
            .await
            .expect("models");
        assert_eq!(
            models,
            vec![
                json!({ "id": "a", "name": "a" }),
                json!({ "id": "b", "name": "Bee" }),
                json!({ "id": "c", "name": "c" })
            ]
        );
        assert_eq!(requests.lock().expect("lock").len(), 1);
        assert!(
            !requests.lock().expect("lock")[0]
                .headers
                .contains_key("authorization")
        );
    }

    #[tokio::test]
    async fn reads_a_reply_with_a_byte_order_mark_or_invalid_utf_8_as_fetch_does() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let app = axum::Router::new().fallback(|| async {
            b"\xef\xbb\xbf{\"data\":[{\"id\":\"a\",\"name\":\"\xff\"}]}".to_vec()
        });
        tokio::spawn(axum::serve(listener, app).into_future());
        let models = (open_ai_compatible.list_models)(&connection(&format!("http://{address}")))
            .await
            .expect("models");
        assert_eq!(models, vec![json!({ "id": "a", "name": "\u{fffd}" })]);
    }

    #[tokio::test]
    async fn anthropic_generate_and_models_cover_branches() {
        let (base, requests) = start_server(|request, index| match index {
            0 => {
                assert_eq!(request.method, "POST");
                assert_eq!(request.target, "/v1/messages");
                assert_eq!(
                    request.headers.get("x-api-key").map(String::as_str),
                    Some("secret")
                );
                assert_eq!(
                    request.headers.get("anthropic-version").map(String::as_str),
                    Some("2023-06-01")
                );
                let body: Value = serde_json::from_str(&request.body).expect("body");
                assert_eq!(body["model"], "claude");
                assert_eq!(body["max_tokens"], 8192);
                assert_eq!(body["messages"][0]["content"], "hello");
                (
                    200,
                    json!({
                        "stop_reason": "end_turn",
                        "content": [
                            { "type": "text", "text": " Hel" },
                            { "type": "tool_use", "text": "skip" },
                            { "type": "text", "text": "lo " }
                        ]
                    })
                    .to_string(),
                )
            }
            1 => (
                200,
                json!({ "stop_reason": "max_tokens", "content": [] }).to_string(),
            ),
            2 => (
                200,
                json!({ "stop_reason": null, "content": [{ "type": "text", "text": "  " }] })
                    .to_string(),
            ),
            _ => (500, String::new()),
        })
        .await;
        let conn = connection(&format!("{base}/v1"));
        let answer = (anthropic.generate)(&conn, "claude", "hello")
            .await
            .expect("answer");
        assert_eq!(answer, "Hello");
        let limited = (anthropic.generate)(&conn, "claude", "hello")
            .await
            .expect_err("limit");
        assert_eq!(limited.detail, "Lab reached its output limit.");
        let empty = (anthropic.generate)(&conn, "claude", "hello")
            .await
            .expect_err("empty");
        assert_eq!(empty.detail, "Lab returned no text.");
        assert_eq!(requests.lock().expect("lock").len(), 3);

        let (base, requests) = start_server(|request, index| match index {
            0 => {
                assert_eq!(request.target, "/models?limit=1000");
                (
                    200,
                    json!({
                        "data": [{ "id": " b ", "display_name": " Bee " }, { "id": "  " }],
                        "has_more": true,
                        "last_id": "cursor/2"
                    })
                    .to_string(),
                )
            }
            1 => {
                assert_eq!(request.target, "/models?limit=1000&after_id=cursor%2F2");
                (
                    200,
                    json!({
                        "data": [{ "id": "a" }, { "id": "c" }],
                        "has_more": false,
                        "last_id": null
                    })
                    .to_string(),
                )
            }
            _ => (200, "{}".to_string()),
        })
        .await;
        let conn = connection(&base);
        let models = (anthropic.list_models)(&conn).await.expect("models");
        assert_eq!(
            models,
            vec![
                json!({ "id": "a", "name": "a" }),
                json!({ "id": "b", "name": "Bee" }),
                json!({ "id": "c", "name": "c" })
            ]
        );
        assert_eq!(requests.lock().expect("lock").len(), 2);
    }

    #[tokio::test]
    async fn driver_table_and_redirect_error_cover_branches() {
        assert_eq!(
            TEXT_GENERATOR_DRIVERS.keys().copied().collect::<Vec<_>>(),
            vec!["openaiCompatible", "anthropic"]
        );
        let (base, _) = start_server(|_, _| (302, String::new())).await;
        let conn = connection(&base);
        let error = (open_ai_compatible.list_models)(&conn)
            .await
            .expect_err("redirect");
        assert_eq!(
            error.detail,
            "Couldn't reach Lab. Check the base URL and your connection."
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        drop(listener);
        let unreachable = connection(&format!("http://{address}"));
        let error = (open_ai_compatible.list_models)(&unreachable)
            .await
            .expect_err("unreachable");
        assert_eq!(
            error.detail,
            "Couldn't reach Lab. Check the base URL and your connection."
        );
        assert!(error.cause.is_some());

        // `fetch` follows none of these five, and hands every other status to its caller.
        for status in [301, 303, 307, 308] {
            let (base, _) = start_server(move |_, _| (status, String::new())).await;
            let error = (open_ai_compatible.list_models)(&connection(&base))
                .await
                .expect_err("redirect");
            assert_eq!(
                error.detail,
                "Couldn't reach Lab. Check the base URL and your connection."
            );
        }
        let (base, _) = start_server(|_, _| (300, r#"{"error":{"message":"pick"}}"#.into())).await;
        let error = (open_ai_compatible.list_models)(&connection(&base))
            .await
            .expect_err("choices");
        assert_eq!(error.detail, "Lab returned HTTP 300: pick");

        let pending = std::future::pending::<Result<(), TextGeneratorRequestError>>();
        let error = with_timeout("Lab", Duration::from_millis(1), pending)
            .await
            .expect_err("timeout");
        assert_eq!(error.detail, "Lab took too long to respond.");
    }
}
