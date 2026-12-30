//! `Cursor.auth.login` of `@cursor/sdk`, which makes an API key for the account that signs in at
//! cursor.com. The addresses and the answers hold secrets: never log one.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use ortres_provider::outbound_client;
use ortres_provider::provider_cursor::server_auth::{
    LoginFn, SdkLoginOptions, SdkLoginResult, StoredSdkCredentials,
};
use ortres_provider::provider_cursor::server_sdk::{
    CursorSdkError, CursorSdkErrorKind, tag_cursor_sdk_error,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::auth_utils::base64_url_encode;
use crate::owned_tables::now_millis;

const API: &str = "https://api2.cursor.sh";
const WEBSITE: &str = "https://cursor.com";
const MAX_ATTEMPTS: i32 = 150;
const BASE_DELAY: Duration = Duration::from_secs(1);
const MAX_DELAY: Duration = Duration::from_secs(10);
const MAX_FAILURES: u32 = 3;
const API_KEY_TTL_MS: i64 = 90 * 24 * 60 * 60 * 1_000;

/// `environment` can name another Cursor, as it does for the SDK.
pub fn login(environment: &HashMap<String, String>) -> LoginFn {
    let from = |name: &str, default: &str| {
        let url = environment.get(name).map_or(default, String::as_str);
        url.trim_end_matches('/').to_owned()
    };
    login_at(Cursor {
        api: from("CURSOR_BACKEND_URL", API),
        website: from("CURSOR_WEBSITE_URL", WEBSITE),
        client: outbound_client::client,
        base_delay: BASE_DELAY,
    })
}

fn login_at(cursor: Cursor) -> LoginFn {
    let cursor = Arc::new(cursor);
    Arc::new(move |options| {
        let cursor = Arc::clone(&cursor);
        async move { cursor.login(options).await }.boxed()
    })
}

struct Cursor {
    api: String,
    website: String,
    client: fn() -> reqwest::Client,
    base_delay: Duration,
}

/// Proves that the one who asks for the account is the one who opened the page.
struct Challenge {
    uuid: String,
    verifier: String,
}

enum Polled {
    Token(String),
    /// Nobody has signed in yet.
    Pending,
    /// This server only knows the older way to ask.
    OnlyGet,
    Refused,
}

fn failed(message: impl AsRef<str>) -> CursorSdkError {
    let mut error = CursorSdkError::new(message.as_ref());
    tag_cursor_sdk_error(&mut error, CursorSdkErrorKind::CursorSdkError);
    error
}

/// What an old server answers for a path it does not have.
fn is_unknown_route(body: &str) -> bool {
    let body: Value = serde_json::from_str(body).unwrap_or_default();
    body["message"].as_str().is_some_and(|message| {
        let method = message
            .strip_prefix("Route ")
            .and_then(|rest| rest.split_once(':'));
        let is_word = |word: &str| {
            let mut letters = word.bytes();
            !word.is_empty() && letters.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        };
        method.is_some_and(|(method, _)| is_word(method)) && message.contains("not found")
    })
}

impl Cursor {
    async fn login(&self, options: SdkLoginOptions) -> Result<SdkLoginResult, CursorSdkError> {
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|error| failed(error.to_string()))?;
        let challenge = Challenge {
            uuid: uuid::Uuid::new_v4().to_string(),
            verifier: base64_url_encode(random),
        };
        (options.on_login_url)(format!(
            "{}/loginDeepControl?challenge={}&uuid={}&mode=login&redirectTarget=sdk",
            self.website,
            base64_url_encode(Sha256::digest(&challenge.verifier)),
            challenge.uuid,
        ));

        let http = (self.client)();
        let token = tokio::select! {
            biased;
            () = options.signal.wait() => return Err(failed("Login was cancelled.")),
            token = self.wait_for_token(&http, &challenge) => token,
        };
        let token = token.ok_or_else(|| failed("Login failed or timed out. Please try again."))?;

        let expires_at = now_millis() + API_KEY_TTL_MS;
        let request = json!({ "name": options.api_key_name, "expiresAt": expires_at.to_string() });
        let made = self.call(&http, &token, "CreateUserApiKey", request).await;
        let made = made.map_err(|message| {
            failed(format!(
                "Login succeeded, but creating an SDK API key failed: {message} (your team's settings may restrict user API keys — ask a team admin, or pass an existing API key directly)"
            ))
        })?;
        let api_key = made["apiKey"].as_str().unwrap_or_default().to_owned();
        if api_key.is_empty() {
            return Err(failed(
                "Login succeeded, but the server returned an empty API key.",
            ));
        }
        let account = self.call(&http, &token, "GetMe", json!({})).await;
        let account = account.unwrap_or_default();
        let email = account["email"].as_str().filter(|email| !email.is_empty());

        let result = SdkLoginResult {
            api_key,
            api_key_expires_at_ms: Some(expires_at as f64),
            email: email.map(str::to_owned),
        };
        let credentials = StoredSdkCredentials {
            version: 1,
            backend_url: self.api.clone(),
            api_key: result.api_key.clone(),
            created_at_ms: now_millis() as f64,
            api_key_expires_at_ms: result.api_key_expires_at_ms,
            email: result.email.clone(),
        };
        options.store.save(credentials).await.map_err(failed)?;
        Ok(result)
    }

    /// `None` when nobody signed in, or Cursor cannot be reached.
    async fn wait_for_token(
        &self,
        http: &reqwest::Client,
        challenge: &Challenge,
    ) -> Option<String> {
        let (mut failures, mut only_get, mut is_known) = (0, false, false);
        for attempt in 0..MAX_ATTEMPTS {
            let polled = self.poll(http, challenge, only_get, &mut is_known).await;
            match polled {
                Ok(Polled::Token(token)) => return Some(token),
                Ok(Polled::Refused) => return None,
                Ok(Polled::OnlyGet) => {
                    only_get = true;
                    continue;
                }
                Ok(Polled::Pending) => failures = 0,
                Err(()) => {
                    failures += 1;
                    if failures >= MAX_FAILURES {
                        return None;
                    }
                }
            }
            let delay = self.base_delay.as_secs_f64() * 1.2_f64.powi(attempt);
            let delay = Duration::from_secs_f64(delay.min(MAX_DELAY.as_secs_f64()));
            tokio::time::sleep(delay).await;
        }
        None
    }

    /// The error holds nothing, because reqwest's own would quote the address.
    async fn poll(
        &self,
        http: &reqwest::Client,
        challenge: &Challenge,
        only_get: bool,
        is_known: &mut bool,
    ) -> Result<Polled, ()> {
        let Challenge { uuid, verifier } = challenge;
        let url = format!("{}/auth/poll", self.api);
        let request = if only_get {
            http.get(url)
                .query(&[("uuid", uuid), ("verifier", verifier)])
        } else {
            http.post(url)
                .json(&json!({ "uuid": uuid, "verifier": verifier }))
        };
        let request = request.header("accept", "application/json");
        let response = request.send().await.map_err(drop)?;
        if response.status() == StatusCode::NOT_FOUND {
            if !*is_known {
                let body = response.text().await.map_err(drop)?;
                let body = body.trim();
                if !only_get && body != "Not found" {
                    return Ok(Polled::OnlyGet);
                }
                if only_get && is_unknown_route(body) {
                    return Ok(Polled::Refused);
                }
                *is_known = true;
            }
            return Ok(Polled::Pending);
        }
        if !response.status().is_success() {
            return Err(());
        }
        let answer: Value = response.json().await.map_err(drop)?;
        let token = |name: &str| answer[name].as_str().map(str::to_owned);
        Ok(match (token("accessToken"), token("refreshToken")) {
            (Some(token), Some(_)) => Polled::Token(token),
            _ => Polled::Refused,
        })
    }

    /// A Connect call. The error is Cursor's own text.
    async fn call(
        &self,
        http: &reqwest::Client,
        token: &str,
        method: &str,
        request: Value,
    ) -> Result<Value, String> {
        let url = format!("{}/aiserver.v1.DashboardService/{method}", self.api);
        let request = http
            .post(url)
            .bearer_auth(token)
            .header("connect-protocol-version", "1")
            .json(&request);
        let unreachable = |error: reqwest::Error| error.without_url().to_string();
        let response = request.send().await.map_err(unreachable)?;
        let status = response.status();
        if status.is_success() {
            return response.json().await.map_err(unreachable);
        }
        let error: Value = response.json().await.unwrap_or_default();
        let message = error["message"].as_str().map(str::to_owned);
        Err(message.unwrap_or_else(|| format!("HTTP {}", status.as_u16())))
    }
}

#[cfg(test)]
#[path = "cursor_login_tests.rs"]
mod tests;
