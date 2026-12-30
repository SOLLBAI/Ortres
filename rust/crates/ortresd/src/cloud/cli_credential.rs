//! The credential that `t3 connect login` stored, renewed when it is about to end, as
//! `apps/server/src/cloud/CliTokenManager.ts` keeps it. Signing in itself, with its browser page and
//! device code, belongs to the `t3` commands alone (`command_line/connect_sign_in.rs`).

use std::sync::Arc;
use std::time::Duration;

use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::connect_credentials::Now;
use super::environment_keys::bytes_to_string;
use super::public_config::CliOAuth;
use super::relay_response::read_body;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::auth_utils::base64_url_decode;
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpRequest};

pub const CLOUD_CLI_OAUTH_TOKEN_SECRET: &str = "cloud-cli-oauth-token";
const REFRESH_EARLY_MS: f64 = 5.0 * 60.0 * 1000.0;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// `PersistedToken`. No `Debug`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedToken {
    access_token: String,
    refresh_token: String,
    expires_at_epoch_ms: serde_json::Number,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<String>,
}

/// Who the `t3` commands are signed in as. No `Debug`.
pub struct SignedIn {
    pub access_token: String,
    pub identity: Option<String>,
}

/// Why there is no credential to use, in fixed words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliCredentialError {
    /// Only `t3 connect login` helps.
    RequiresLogin,
    Failed(&'static str),
}

pub struct CliCredential {
    secrets: Arc<ServerSecretStore>,
    oauth: Option<CliOAuth>,
    http: HttpClient,
    now: Now,
    turn: tokio::sync::Mutex<()>,
}

fn failed(what: &'static str) -> CliCredentialError {
    CliCredentialError::Failed(what)
}

impl CliCredential {
    pub fn new(
        secrets: Arc<ServerSecretStore>,
        oauth: Option<CliOAuth>,
        http: HttpClient,
        now: Now,
    ) -> Self {
        Self {
            secrets,
            oauth,
            http,
            now,
            turn: tokio::sync::Mutex::new(()),
        }
    }

    /// The access token. `None` when nobody signed the `t3` commands in.
    pub async fn existing(self: &Arc<Self>) -> Result<Option<String>, CliCredentialError> {
        let signed_in = self.signed_in().await?;
        Ok(signed_in.map(|signed_in| signed_in.access_token))
    }

    pub async fn signed_in(self: &Arc<Self>) -> Result<Option<SignedIn>, CliCredentialError> {
        // The refresh token can be used up by the time a caller goes away, so its successor is
        // stored whatever happens to the caller.
        let credential = Arc::clone(self);
        let existing = tokio::spawn(async move { credential.read_or_refresh().await });
        let token = existing.await.unwrap_or(Err(failed("task")))?;
        Ok(token.map(|token| SignedIn {
            access_token: token.access_token,
            identity: token.identity,
        }))
    }

    /// `hasCredential`. An unreadable one is an error.
    pub async fn is_stored(&self) -> Result<bool, CliCredentialError> {
        let _turn = self.turn.lock().await;
        Ok(self.read().await?.is_some())
    }

    /// Stores what the sign-in service answered, and returns who that is.
    pub async fn accept_sign_in(
        &self,
        answer: &Value,
    ) -> Result<Option<String>, CliCredentialError> {
        let nothing = PersistedToken {
            access_token: String::new(),
            refresh_token: String::new(),
            expires_at_epoch_ms: 0.into(),
            identity: None,
        };
        let token = self.accept(answer, nothing);
        let token = token.ok_or(failed("the answer of the sign-in service is unreadable"))?;
        let _turn = self.turn.lock().await;
        self.store(&token).await?;
        Ok(token.identity)
    }

    pub async fn clear(&self) -> Result<(), CliCredentialError> {
        let _turn = self.turn.lock().await;
        let secrets = Arc::clone(&self.secrets);
        tokio::task::spawn_blocking(move || secrets.remove(CLOUD_CLI_OAUTH_TOKEN_SECRET))
            .await
            .map_err(|_| failed("task"))?
            .map_err(|error| failed(error.tag()))
    }

    async fn read(&self) -> Result<Option<PersistedToken>, CliCredentialError> {
        let secrets = Arc::clone(&self.secrets);
        let stored = tokio::task::spawn_blocking(move || secrets.get(CLOUD_CLI_OAUTH_TOKEN_SECRET))
            .await
            .map_err(|_| failed("task"))?
            .map_err(|error| failed(error.tag()))?;
        let Some(stored) = stored else {
            return Ok(None);
        };
        serde_json::from_str(&bytes_to_string(&stored))
            .map(Some)
            .map_err(|_| failed("the stored credential is unreadable"))
    }

    async fn store(&self, token: &PersistedToken) -> Result<(), CliCredentialError> {
        let text = serde_json::to_string(token).map_err(|_| failed("encode"))?;
        let secrets = Arc::clone(&self.secrets);
        tokio::task::spawn_blocking(move || {
            secrets.set(CLOUD_CLI_OAUTH_TOKEN_SECRET, text.as_bytes())
        })
        .await
        .map_err(|_| failed("task"))?
        .map_err(|error| failed(error.tag()))
    }

    async fn read_or_refresh(&self) -> Result<Option<PersistedToken>, CliCredentialError> {
        let _turn = self.turn.lock().await;
        let Some(token) = self.read().await? else {
            return Ok(None);
        };
        let expires_at = token.expires_at_epoch_ms.as_f64().unwrap_or_default();
        if expires_at - REFRESH_EARLY_MS > (self.now)() as f64 {
            return Ok(Some(token));
        }
        let refreshed = self.refresh(token).await?;
        self.store(&refreshed).await?;
        Ok(Some(refreshed))
    }

    async fn refresh(&self, token: PersistedToken) -> Result<PersistedToken, CliCredentialError> {
        let oauth = self.oauth.as_ref().ok_or(failed("not configured"))?;
        let mut form = Url::parse("form:").map_err(|_| failed("encode"))?;
        form.query_pairs_mut()
            .append_pair("grant_type", "refresh_token")
            .append_pair("refresh_token", &token.refresh_token)
            .append_pair("client_id", &oauth.client_id);
        let request = HttpRequest {
            method: Method::POST,
            url: oauth.token_endpoint.clone(),
            headers: vec![(
                "content-type".to_owned(),
                "application/x-www-form-urlencoded".to_owned(),
            )],
            body: form.query().map(|form| form.as_bytes().to_vec()),
        };
        let exchange = async {
            let response = (self.http)(request)
                .await
                .map_err(|_| failed("transport"))?;
            match response.status {
                200..=299 => read_body(response).await.ok_or(failed("transport")),
                408 | 429 => Err(failed("the sign-in service is busy")),
                400..=499 => Err(CliCredentialError::RequiresLogin),
                _ => Err(failed("the sign-in service failed")),
            }
        };
        let body = tokio::time::timeout(REQUEST_TIMEOUT, exchange)
            .await
            .map_err(|_| failed("timeout"))??;
        let body: Value = serde_json::from_slice(&body).map_err(|_| failed("the answer"))?;
        self.accept(&body, token)
            .ok_or(failed("the answer of the sign-in service is unreadable"))
    }

    /// `readTokenResponse`.
    fn accept(&self, body: &Value, previous: PersistedToken) -> Option<PersistedToken> {
        let optional = |name: &str| match body.get(name) {
            None | Some(Value::Null) => Some(None),
            Some(value) => value.as_str().map(Some),
        };
        body.get("token_type")?.as_str()?;
        let refresh_token = optional("refresh_token")?;
        let identity = optional("id_token")?.and_then(identity_of);
        let expires_at = (self.now)() as f64 + body.get("expires_in")?.as_f64()? * 1000.0;
        // As JavaScript writes it: whole numbers without a fraction.
        let expires_at_epoch_ms = if expires_at.fract() == 0.0 {
            serde_json::Number::from(expires_at as i64)
        } else {
            serde_json::Number::from_f64(expires_at)?
        };
        Some(PersistedToken {
            access_token: body.get("access_token")?.as_str()?.to_owned(),
            refresh_token: refresh_token.map_or(previous.refresh_token, str::to_owned),
            expires_at_epoch_ms,
            identity: identity.or(previous.identity),
        })
    }
}

/// `idTokenIdentity`: only shown to the person who signed in, so the token is not verified.
fn identity_of(id_token: &str) -> Option<String> {
    let payload = base64_url_decode(id_token.split('.').nth(1)?)?;
    let claims: Value = serde_json::from_slice(&payload).ok()?;
    let named = |name: &str| match claims.get(name) {
        None | Some(Value::Null) => Some(None),
        Some(value) => value.as_str().map(Some),
    };
    // One claim of another type makes all of them unusable.
    let names = [named("email")?, named("preferred_username")?, named("sub")?];
    let name = names.into_iter().flatten().find(|name| !name.is_empty());
    name.map(str::to_owned)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use futures::{FutureExt as _, StreamExt as _, stream};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::auth_utils::base64_url_encode;
    use crate::forge::source_control_github::server_git_hub_rest::HttpResponse;

    const NOW: i64 = 1_800_000_000_000;

    type Asked = Arc<Mutex<Vec<String>>>;

    fn credential(
        expires_at: i64,
        status: u16,
        answer: &Value,
    ) -> (Arc<CliCredential>, Arc<ServerSecretStore>, Asked) {
        let secrets = Arc::new(ServerSecretStore::in_memory());
        let stored = json!({
            "accessToken": "test-access-1",
            "refreshToken": "test refresh+1",
            "expiresAtEpochMs": expires_at,
            "identity": "old@example.test",
        });
        secrets
            .set(CLOUD_CLI_OAUTH_TOKEN_SECRET, stored.to_string().as_bytes())
            .unwrap();
        let asked = Asked::default();
        let (seen, answer) = (Arc::clone(&asked), answer.to_string());
        let http: HttpClient = Arc::new(move |request| {
            assert_eq!(request.url, "https://clerk.example.test/oauth/token");
            seen.lock()
                .unwrap()
                .push(String::from_utf8(request.body.unwrap()).unwrap());
            let body = answer.clone().into_bytes();
            async move {
                Ok(HttpResponse {
                    status,
                    headers: HashMap::new(),
                    body: stream::iter([Ok(body)]).boxed(),
                })
            }
            .boxed()
        });
        let oauth = CliOAuth {
            token_endpoint: "https://clerk.example.test/oauth/token".to_owned(),
            client_id: "client".to_owned(),
        };
        let credential =
            CliCredential::new(Arc::clone(&secrets), Some(oauth), http, Arc::new(|| NOW));
        (Arc::new(credential), secrets, asked)
    }

    #[tokio::test]
    async fn a_credential_that_still_lasts_is_used_as_it_is() {
        let (credential, _, asked) = credential(NOW + 300_001, 500, &json!({}));
        let token = credential.existing().await.unwrap();
        assert_eq!(token.as_deref(), Some("test-access-1"));
        assert!(asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn one_that_ends_soon_is_renewed_once_and_stored() {
        let claims = base64_url_encode(json!({ "email": "", "sub": "user" }).to_string());
        let answer = json!({
            "access_token": "test-access-2",
            "id_token": format!("a.{claims}.b"),
            "expires_in": 3600,
            "token_type": "bearer",
        });
        let (credential, secrets, asked) = credential(NOW + 300_000, 200, &answer);
        let (first, second) = tokio::join!(credential.existing(), credential.existing());
        assert_eq!(first.unwrap().as_deref(), Some("test-access-2"));
        assert_eq!(second.unwrap().as_deref(), Some("test-access-2"));
        assert_eq!(
            *asked.lock().unwrap(),
            ["grant_type=refresh_token&refresh_token=test+refresh%2B1&client_id=client"]
        );
        let stored = secrets.get(CLOUD_CLI_OAUTH_TOKEN_SECRET).unwrap().unwrap();
        let expected = json!({
            "accessToken": "test-access-2",
            "refreshToken": "test refresh+1",
            "expiresAtEpochMs": NOW + 3_600_000,
            "identity": "user",
        });
        assert_eq!(String::from_utf8(stored).unwrap(), expected.to_string());
    }

    #[tokio::test]
    async fn keeps_a_new_sign_in_until_it_is_cleared() {
        let (credential, secrets, asked) = credential(0, 500, &json!({}));
        let claims = base64_url_encode(json!({ "email": "me@example.test" }).to_string());
        let answer = json!({
            "access_token": "test-access-3",
            "refresh_token": "test-refresh-3",
            "id_token": format!("a.{claims}.b"),
            "expires_in": 3600,
            "token_type": "bearer",
        });
        let identity = credential.accept_sign_in(&answer).await.unwrap();
        assert_eq!(identity.as_deref(), Some("me@example.test"));
        let signed_in = credential.signed_in().await.unwrap().unwrap();
        assert_eq!(signed_in.access_token, "test-access-3");
        assert_eq!(signed_in.identity, identity);
        assert!(credential.accept_sign_in(&json!({})).await.is_err());
        assert!(credential.is_stored().await.unwrap());

        credential.clear().await.unwrap();
        assert!(!credential.is_stored().await.unwrap());
        assert_eq!(credential.existing().await.unwrap(), None);
        secrets.set(CLOUD_CLI_OAUTH_TOKEN_SECRET, b"{}").unwrap();
        assert!(credential.is_stored().await.is_err());
        assert!(asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn only_a_lasting_refusal_asks_for_a_new_sign_in() {
        for (status, requires_login) in [
            (400, true),
            (401, true),
            (408, false),
            (429, false),
            (503, false),
        ] {
            let (credential, secrets, _) = credential(0, status, &json!({ "error": "x" }));
            let refused = credential.existing().await.unwrap_err();
            let expected = refused == CliCredentialError::RequiresLogin;
            assert_eq!(expected, requires_login, "{status}");
            let stored = secrets.get(CLOUD_CLI_OAUTH_TOKEN_SECRET).unwrap().unwrap();
            assert!(String::from_utf8(stored).unwrap().contains("test-access-1"));
        }
    }
}
