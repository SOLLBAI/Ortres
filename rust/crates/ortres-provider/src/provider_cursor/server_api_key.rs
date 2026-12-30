#![allow(dead_code)]
//! Port of `packages/provider-cursor/src/server/apiKey.ts`.

use std::time::Duration;

use serde::Deserialize;

/// `DEFAULT_CURSOR_API_ENDPOINT`.
pub const DEFAULT_CURSOR_API_ENDPOINT: &str = "https://api2.cursor.sh";

/// `ApiKeyExchange` (`Schema.Struct({ accessToken: Schema.NonEmptyString })`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct ApiKeyExchange {
    #[serde(rename = "accessToken")]
    access_token: String,
}

/// Error of `exchangeCursorApiKey`: the Effect `HttpClientError`/schema failure is one request
/// error, and an empty `accessToken` fails the schema's `NonEmptyString`.
#[derive(Debug)]
pub enum ExchangeCursorApiKeyError {
    Request(reqwest::Error),
    InvalidAccessToken,
}

impl std::fmt::Display for ExchangeCursorApiKeyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for ExchangeCursorApiKeyError {}

impl From<reqwest::Error> for ExchangeCursorApiKeyError {
    fn from(error: reqwest::Error) -> Self {
        Self::Request(error)
    }
}

/// Trades a user API key for the access token Cursor's RPCs accept, as `@cursor/sdk` does.
/// `exchangeCursorApiKey` with its 10 second timeout.
pub async fn exchange_cursor_api_key(api_key: &str) -> Result<String, ExchangeCursorApiKeyError> {
    let client = crate::outbound_client::client_builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    exchange_with_client(&client, api_key, DEFAULT_CURSOR_API_ENDPOINT).await
}

pub(crate) async fn exchange_with_client(
    client: &reqwest::Client,
    api_key: &str,
    endpoint: &str,
) -> Result<String, ExchangeCursorApiKeyError> {
    let response = client
        .post(format!("{endpoint}/auth/exchange_user_api_key"))
        .bearer_auth(api_key)
        .json(&serde_json::json!({}))
        .send()
        .await?
        .error_for_status()?;
    let exchange: ApiKeyExchange = response.json().await?;
    if exchange.access_token.is_empty() {
        return Err(ExchangeCursorApiKeyError::InvalidAccessToken);
    }
    Ok(exchange.access_token)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::oneshot;

    use super::*;

    async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
        let mut request = Vec::new();
        let mut buffer = [0u8; 1024];
        loop {
            let read = socket.read(&mut buffer).await.unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&request);
            if let Some(headers_end) = text.find("\r\n\r\n") {
                let content_length = text[..headers_end]
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0);
                if request.len() >= headers_end + 4 + content_length {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&request).to_string()
    }

    async fn one_shot_server(
        status: &'static str,
        body: &'static str,
    ) -> (String, oneshot::Receiver<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = oneshot::channel();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            let _ = sender.send(request);
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            let _ = socket.shutdown().await;
        });
        (format!("http://{address}"), receiver)
    }

    #[test]
    fn default_api_endpoint_matches_the_ts() {
        assert_eq!(DEFAULT_CURSOR_API_ENDPOINT, "https://api2.cursor.sh");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn exchanges_a_user_api_key_for_an_access_token() {
        let (endpoint, request) = one_shot_server("200 OK", r#"{"accessToken":"token-123"}"#).await;
        let client = reqwest::Client::new();
        let token = exchange_with_client(&client, "user-api-key", &endpoint)
            .await
            .unwrap();
        assert_eq!(token, "token-123");

        let request = request.await.unwrap();
        let (head, body) = request.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("POST /auth/exchange_user_api_key HTTP/1.1\r\n"));
        assert!(
            head.to_ascii_lowercase()
                .contains("authorization: bearer user-api-key")
        );
        assert!(
            head.to_ascii_lowercase()
                .contains("content-type: application/json")
        );
        assert_eq!(body, "{}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reports_a_rejected_key_as_a_request_error() {
        let (endpoint, _request) =
            one_shot_server("401 Unauthorized", r#"{"error":"invalid key"}"#).await;
        let client = reqwest::Client::new();
        let error = exchange_with_client(&client, "bad-key", &endpoint)
            .await
            .unwrap_err();
        assert!(matches!(error, ExchangeCursorApiKeyError::Request(_)));
        assert!(!error.to_string().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reports_malformed_or_missing_tokens_as_request_errors() {
        for body in [
            "not json",
            r#"{}"#,
            r#"{"accessToken":null}"#,
            r#"{"accessToken":7}"#,
        ] {
            let (endpoint, _request) = one_shot_server("200 OK", body).await;
            let client = reqwest::Client::new();
            let error = exchange_with_client(&client, "key", &endpoint)
                .await
                .unwrap_err();
            assert!(
                matches!(error, ExchangeCursorApiKeyError::Request(_)),
                "body {body}"
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_an_empty_access_token() {
        let (endpoint, _request) = one_shot_server("200 OK", r#"{"accessToken":""}"#).await;
        let client = reqwest::Client::new();
        let error = exchange_with_client(&client, "key", &endpoint)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            ExchangeCursorApiKeyError::InvalidAccessToken
        ));
    }
}
