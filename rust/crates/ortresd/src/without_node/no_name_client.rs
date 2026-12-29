//! `makeNoNameClient` (`packages/provider-noname/src/server/api.ts`).

use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use ortres_provider::provider_noname::server_api::{
    NONAME_UI_HEADER, NoNameChatInput, NoNameEvent, NoNameHealth, NoNameModels, NoNameRequestError,
    no_name_chat_body, no_name_error_text, parse_no_name_sse_line,
};
use ortres_provider::provider_noname::server_bridge::NoNameClient;
use ortres_provider::provider_noname::server_status::MakeNoNameClient;
use reqwest::{RequestBuilder, Response};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub fn make(http: reqwest::Client) -> MakeNoNameClient {
    Arc::new(move |base_url| {
        Arc::new(Client {
            http: http.clone(),
            root: base_url.trim_end_matches('/').to_owned(),
        })
    })
}

#[derive(Clone)]
struct Client {
    http: reqwest::Client,
    root: String,
}

impl Client {
    fn no_answer(&self, path: &str, error: reqwest::Error) -> NoNameRequestError {
        NoNameRequestError {
            path: path.to_owned(),
            status: None,
            detail: format!(
                "NoName at {} did not answer. Start it, or check its address in Settings.",
                self.root
            ),
            cause: Some(json!(error.without_url().to_string())),
        }
    }

    async fn send(
        &self,
        path: &str,
        request: RequestBuilder,
    ) -> Result<Response, NoNameRequestError> {
        let response = request.send().await;
        let response = response.map_err(|error| self.no_answer(path, error))?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = i64::from(response.status().as_u16());
        let body = response.text().await.unwrap_or_default();
        Err(NoNameRequestError {
            path: path.to_owned(),
            status: Some(status),
            detail: no_name_error_text(status, &body),
            cause: None,
        })
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, NoNameRequestError> {
        let request = self.http.get(format!("{}{path}", self.root));
        let response = self.send(path, request).await?;
        response.json().await.map_err(|error| NoNameRequestError {
            path: path.to_owned(),
            status: None,
            detail: format!(
                "NoName at {} sent an answer this version does not read.",
                self.root
            ),
            cause: Some(json!(error.without_url().to_string())),
        })
    }

    async fn post(&self, path: &str, body: &Value) -> Result<Response, NoNameRequestError> {
        let mut request = self.http.post(format!("{}{path}", self.root));
        for (name, value) in NONAME_UI_HEADER {
            request = request.header(name, value);
        }
        self.send(path, request.json(body)).await
    }

    fn tell(
        &self,
        path: &'static str,
        body: Value,
    ) -> BoxFuture<'static, Result<(), NoNameRequestError>> {
        let client = self.clone();
        async move {
            let response = client.post(path, &body).await?;
            // Read to its end, so that the connection can be used again.
            let _ = response.bytes().await;
            Ok(())
        }
        .boxed()
    }

    /// The events of an answer; one that breaks off ends with an error.
    fn events(
        self,
        response: Response,
    ) -> BoxStream<'static, Result<NoNameEvent, NoNameRequestError>> {
        let chunks = response.bytes_stream();
        let lines = stream::unfold(
            Some((chunks, Vec::<u8>::new())),
            move |reading| {
                let client = self.clone();
                async move {
                    let (mut chunks, mut rest) = reading?;
                    Some(match chunks.next().await {
                        Some(Ok(chunk)) => {
                            rest.extend_from_slice(&chunk);
                            let end = rest.iter().rposition(|byte| *byte == b'\n');
                            let whole = end.map(|end| rest.drain(..=end).collect());
                            let events = read_lines(&whole.unwrap_or_default());
                            (events, Some((chunks, rest)))
                        }
                        Some(Err(error)) => {
                            (vec![Err(client.no_answer("/ui/chat", error))], None)
                        }
                        None => (read_lines(&rest), None),
                    })
                }
            },
        );
        lines.flat_map(stream::iter).boxed()
    }
}

fn read_lines(text: &[u8]) -> Vec<Result<NoNameEvent, NoNameRequestError>> {
    let text = String::from_utf8_lossy(text);
    text.lines()
        .filter_map(parse_no_name_sse_line)
        .map(Ok)
        .collect()
}

impl NoNameClient for Client {
    fn models(&self) -> BoxFuture<'_, Result<NoNameModels, NoNameRequestError>> {
        self.get("/ui/models").boxed()
    }

    fn health(&self) -> BoxFuture<'_, Result<NoNameHealth, NoNameRequestError>> {
        self.get("/ui/health").boxed()
    }

    fn chat(
        &self,
        input: NoNameChatInput,
    ) -> BoxStream<'static, Result<NoNameEvent, NoNameRequestError>> {
        let client = self.clone();
        let events = async move {
            let asked = client.post("/ui/chat", &no_name_chat_body(&input)).await;
            match asked {
                Ok(response) => client.events(response),
                Err(error) => stream::iter([Err(error)]).boxed(),
            }
        };
        events.flatten_stream().boxed()
    }

    fn approve<'a>(
        &'a self,
        session_id: &'a str,
        call_id: &'a str,
        decision: &'a str,
    ) -> BoxFuture<'a, Result<(), NoNameRequestError>> {
        let body = json!({ "session_id": session_id, "id": call_id, "decision": decision });
        self.tell("/ui/approve", body)
    }

    fn answer<'a>(
        &'a self,
        session_id: &'a str,
        call_id: &'a str,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), NoNameRequestError>> {
        let body = json!({ "session_id": session_id, "id": call_id, "text": text });
        self.tell("/ui/answer", body)
    }

    fn cancel<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<(), NoNameRequestError>> {
        self.tell("/ui/cancel", json!({ "session_id": session_id }))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use axum::http::{HeaderMap, Method, StatusCode, Uri};
    use pretty_assertions::assert_eq;

    use super::*;

    type Seen = Arc<Mutex<Vec<(String, bool, Value)>>>;

    async fn no_name() -> (Arc<dyn NoNameClient>, Seen) {
        let seen = Seen::default();
        let log = Arc::clone(&seen);
        let answer = move |method: Method, uri: Uri, headers: HeaderMap, body: String| {
            let body = serde_json::from_str(&body).unwrap_or_default();
            let marked = headers.contains_key("x-simplex-ui");
            let asked = format!("{method} {}", uri.path());
            log.lock().unwrap().push((asked, marked, body));
            ready_answer(uri.path())
        };
        let app = axum::Router::new().fallback(move |method, uri, headers, body| {
            let answered = answer(method, uri, headers, body);
            async move { answered }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        (make(http)(&format!("http://{address}//")), seen)
    }

    fn ready_answer(path: &str) -> (StatusCode, &'static str) {
        match path {
            "/ui/models" => (
                StatusCode::OK,
                r#"{"providers":[{"id":"spark1","models":["glm"],"off":null}]}"#,
            ),
            "/ui/health" => (StatusCode::OK, "<html>"),
            "/ui/chat" => (
                StatusCode::OK,
                ": keepalive\r\n\r\ndata: {\"type\":\"content\",\"delta\":\"Chào\"}\r\n\n\
                 data: {\"type\":\"step\",\"n\":1}\n\ndata: {\"type\":\"done\"}",
            ),
            "/ui/cancel" => (
                StatusCode::CONFLICT,
                r#"{"error":{"message":"nothing runs","hint":"press Start"}}"#,
            ),
            _ => (StatusCode::OK, ""),
        }
    }

    #[tokio::test]
    async fn talks_to_a_server_as_its_own_page_does() {
        let (client, seen) = no_name().await;
        let models = client.models().await.unwrap();
        assert_eq!(models.providers[0].models, Some(vec!["glm".to_owned()]));
        let unread = client.health().await.unwrap_err();
        assert!(unread.detail.ends_with("this version does not read."));

        let chat = client.chat(NoNameChatInput {
            session_id: "s".to_owned(),
            workspace: "/w".to_owned(),
            content: json!("hi"),
            model: None,
        });
        let events: Vec<_> = chat.map(|event| json!(event.unwrap())).collect().await;
        assert_eq!(
            events,
            [
                json!({ "type": "content", "delta": "Chào" }),
                json!({ "type": "done" })
            ]
        );

        client.approve("s", "c", "allow").await.unwrap();
        client.answer("s", "c", "yes").await.unwrap();
        let refused = client.cancel("s").await.unwrap_err();
        assert_eq!(refused.status, Some(409));
        assert_eq!(refused.detail, "nothing runs. press Start");

        let asked = |path: &str, marked: bool, body: Value| (path.to_owned(), marked, body);
        assert_eq!(
            *seen.lock().unwrap(),
            [
                asked("GET /ui/models", false, Value::Null),
                asked("GET /ui/health", false, Value::Null),
                asked(
                    "POST /ui/chat",
                    true,
                    json!({ "session_id": "s", "mode": "agent", "workspace": "/w", "content": "hi" })
                ),
                asked(
                    "POST /ui/approve",
                    true,
                    json!({ "session_id": "s", "id": "c", "decision": "allow" })
                ),
                asked(
                    "POST /ui/answer",
                    true,
                    json!({ "session_id": "s", "id": "c", "text": "yes" })
                ),
                asked("POST /ui/cancel", true, json!({ "session_id": "s" })),
            ]
        );
    }

    #[tokio::test]
    async fn says_when_nothing_listens() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let client = make(http)(&format!("http://{address}"));
        assert_eq!(
            client.models().await.unwrap_err().detail,
            format!(
                "NoName at http://{address} did not answer. Start it, or check its address in \
                 Settings."
            )
        );
    }
}
