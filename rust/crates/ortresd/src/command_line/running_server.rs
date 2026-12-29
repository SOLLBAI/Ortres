//! Port of `apps/server/src/cli/runningServer.ts`: a change goes through the server that runs, so
//! that its clients see it, and is made here only while no server can start.

use std::time::Duration;

use reqwest::Method;
use serde_json::Value;

use super::Failure;
use super::home::Home;
use super::sign_in::{SignIn, millis};
use crate::auth::cli_channel::CliCall;
use crate::auth::mtls_server::create_local_cli_mtls_fetch;
use crate::server_ownership::AcquireServerOwnershipError;
use crate::server_runtime_state::{
    clear_persisted_server_runtime_state, read_live_server_runtime_state,
};

/// Bounds a session whose command was killed.
const SESSION_TTL: Duration = Duration::from_secs(2 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub enum Failed {
    /// The request reached no server.
    NotConnected,
    /// The server may have made the change.
    Unanswered,
    Refused(Failure),
}

impl From<Failure> for Failed {
    fn from(failure: Failure) -> Self {
        Self::Refused(failure)
    }
}

/// For the server at `origin`, with the certificate that a server with mutual TLS asks for.
pub fn http_client(home: &Home, origin: &str) -> Result<reqwest::Client, String> {
    if origin.starts_with("https://") {
        let folder = home.state_dir.join("mtls");
        if let Some(client) = create_local_cli_mtls_fetch(&folder.to_string_lossy())? {
            return Ok(client);
        }
    }
    let client = reqwest::Client::builder().no_proxy().build();
    client.map_err(|error| error.to_string())
}

/// Signed in to the server at `origin` for one change. No `Debug`, for its token.
pub struct ServerClient {
    origin: String,
    http: reqwest::Client,
    session_id: String,
    token: String,
}

impl ServerClient {
    async fn sign_in(
        home: &Home,
        sign_in: &SignIn<'_>,
        origin: &str,
        scopes: &[&str],
    ) -> Result<Self, Failure> {
        let http = http_client(home, origin)?;
        let session = sign_in
            .call(CliCall::IssueSession {
                scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
                subject: Some("cli".to_owned()),
                label: Some("t3 cli".to_owned()),
                ttl_ms: millis(Some(SESSION_TTL)),
            })
            .await?;
        let text = |name: &str| session[name].as_str().unwrap_or_default().to_owned();
        Ok(Self {
            origin: origin.trim_end_matches('/').to_owned(),
            http,
            session_id: text("sessionId"),
            token: text("token"),
        })
    }

    pub async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, Failed> {
        let url = format!("{}{path}", self.origin);
        let mut request = self.http.request(method, url).bearer_auth(&self.token);
        if let Some(body) = body {
            request = request
                .header("content-type", "application/json")
                .body(body.to_string());
        }
        let reply = request.send().await.map_err(|error| {
            if error.is_connect() {
                Failed::NotConnected
            } else {
                Failed::Unanswered
            }
        })?;
        let status = reply.status();
        let body = reply.bytes().await.map_err(|_| Failed::Unanswered)?;
        let body: Option<Value> = serde_json::from_slice(&body).ok();
        if status.is_success() {
            return body.ok_or(Failed::Unanswered);
        }
        let text = |name: &str| body.as_ref()?.get(name)?.as_str();
        let message = match text("code").zip(text("traceId")) {
            Some((code, trace)) => format!("Server request failed ({code}, trace {trace})."),
            None => format!(
                "Server request failed with undeclared status {}.",
                status.as_u16()
            ),
        };
        Err(Failed::Refused(Failure::from(message)))
    }
}

/// Signed in to the server at an origin, for no longer than the given time.
async fn ask<T>(
    home: &Home,
    sign_in: &SignIn<'_>,
    scopes: &[&str],
    (origin, time): (&str, Duration),
    by_server: impl AsyncFnOnce(&ServerClient) -> Result<T, Failed>,
) -> Result<T, Failed> {
    let client = ServerClient::sign_in(home, sign_in, origin, scopes).await?;
    let answer = tokio::time::timeout(time, by_server(&client)).await;
    // Its lifetime bounds a session that this cannot end.
    let session_id = client.session_id;
    let _ = sign_in.call(CliCall::RevokeSession { session_id }).await;
    answer.unwrap_or(Err(Failed::Unanswered))
}

/// For what only a server that runs can do. [`Failed::NotConnected`] when there is none.
pub async fn with_server<T>(
    home: &Home,
    sign_in: &SignIn<'_>,
    scopes: &[&str],
    time: Duration,
    by_server: impl AsyncFnOnce(&ServerClient) -> Result<T, Failed>,
) -> Result<T, Failed> {
    let running = read_live_server_runtime_state(&home.runtime_state());
    let Some(state) = running else {
        return Err(Failed::NotConnected);
    };
    ask(
        home,
        sign_in,
        scopes,
        (state.origin.as_str(), time),
        by_server,
    )
    .await
}

/// `changeState`. `here` runs while this process owns the home.
pub async fn change_state<T>(
    home: &Home,
    sign_in: &SignIn<'_>,
    scopes: &[&str],
    by_server: impl AsyncFnOnce(&ServerClient) -> Result<T, Failed>,
    here: impl AsyncFnOnce() -> Result<T, Failure>,
) -> Result<T, Failure> {
    let state_path = home.runtime_state();
    let running = read_live_server_runtime_state(&state_path).map(|state| state.origin);
    if let Some(origin) = &running {
        let asked = (origin.as_str(), REQUEST_TIMEOUT);
        match ask(home, sign_in, scopes, asked, by_server).await {
            Ok(changed) => return Ok(changed),
            Err(Failed::Refused(failure)) => return Err(failure),
            // Whether a server still runs is for the lock to say.
            Err(Failed::NotConnected) => {}
            Err(Failed::Unanswered) => {
                return Err(Failure::from(format!(
                    "The Ortres server at {origin} did not reply, so the change may or may not have been made. Check the current state before you retry."
                )));
            }
        }
    }
    let _held = match (home.own().await, running) {
        (Ok(held), _) => held,
        (Err(AcquireServerOwnershipError::AlreadyRunning(_)), Some(origin)) => {
            return Err(Failure::from(format!(
                "The Ortres server at {origin} is running but refused the connection, so nothing was changed. Retry, or restart the server and retry."
            )));
        }
        (Err(error), _) => return Err(error.into()),
    };
    let changed = here().await?;
    // The lock proves that the recorded server is gone.
    clear_persisted_server_runtime_state(&state_path);
    Ok(changed)
}
