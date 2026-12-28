//! The second half of `CodexChatGptAuth.ts`: sign in, renew, sign out and move a connection.

mod callback_server;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod test_harness;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_provider::provider_core::server_provider_auth_flow::{
    Controller, CredentialBinding, ProviderAuthFlowContext, ProviderAuthFlowOptions,
    ProviderAuthInteraction, ProviderAuthMethod, ProviderAuthMethodType, ProviderAuthScope,
    ProviderAuthState, ProviderSetupError, make,
};
use ortres_provider::provider_core::server_snapshot_probe::timeout_option;
use ortres_shared::codex_auth_handoff::codex_callback_url;
use ortres_shared::js_text::is_js_space;
use reqwest::Url;
use reqwest::header::CONTENT_TYPE;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::sync::OwnedSemaphorePermit;

use crate::provider::provider_auth_service::holding;

use self::callback_server::{BrowserRequest, CallbackGate, Page, ReceivedCallback, listen};
use super::id_token::{JoseError, VerifyOptions, verify_with_key_set};
use super::{
    ChatGptAuthClient, ChatGptReconnectProfile, ChatGptTransferredProfile, CodexChatGptAuth,
    CodexChatGptAuthOptions, CodexChatGptCredentials, IdTokenClaims, KeySet, REQUIRED_SCOPE,
    Registration, RegistrationProfiles, SIGN_IN_TEXT_MAX_LENGTH, Sessions, TokenResponse,
    as_object, decode_registration_object, earliest, encode_form, encode_registration, lock,
    optional_string, profile_method_id,
};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::auth_utils::base64_url_encode;
use crate::environment::server_environment::ServerEnvironmentIdentity;
use crate::provider::codex_auth_callback_page::{codex_auth_callback_page, codex_auth_return_url};
use crate::provider::codex_managed_token_broker::CodexChatGptAuthAccess;
use crate::provider::drivers::codex_managed_provider::{self, Scoped};
use crate::settings_plain::utf16_len;

type SetupResult<T = ()> = Result<T, ProviderSetupError>;
type SetupFuture<T = ()> = BoxFuture<'static, SetupResult<T>>;

const PROFILE_METHOD: &str = "chatgpt-profile:";
const CHANGE_ACCOUNT: &str = "chatgpt-change-account";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const NOT_VERIFIED: &str = "ChatGPT sign-in could not be verified. Start again.";

/// The services `makeCodexChatGptAuth` takes from its context.
#[derive(Clone)]
pub struct CodexChatGptAuthServices {
    pub client: ChatGptAuthClient,
    pub secrets: Arc<ServerSecretStore>,
    pub environment: ServerEnvironmentIdentity,
}

/// ID tokens survive renewal but change on sign-in. Bind active children to the launch profile
/// without putting an identity token or subject in their argv.
fn profile_key(record: &CodexChatGptCredentials) -> String {
    let identity = json!([record.client_id, record.subject, record.id_token]);
    hex::encode(Sha256::digest(identity.to_string()))
}

fn shares_tokens(scopes: &[String]) -> bool {
    scopes.iter().any(|scope| scope == REQUIRED_SCOPE)
}

fn is_bearer(tokens: &TokenResponse) -> bool {
    tokens.token_type.to_lowercase() == "bearer"
}

fn granted_scopes(tokens: &TokenResponse) -> Vec<String> {
    let scopes = tokens.scope.split(is_js_space);
    let named = scopes.filter(|scope| !scope.is_empty());
    named.map(str::to_owned).collect()
}

fn find_session<'a>(
    saved: &'a Sessions,
    client_id: Option<&str>,
) -> Option<&'a CodexChatGptCredentials> {
    let mut sessions = saved.sessions.iter();
    sessions.find(|session| Some(session.client_id.as_str()) == client_id)
}

fn find_registration<'a>(
    saved: &'a RegistrationProfiles,
    client_id: Option<&str>,
) -> Option<&'a Registration> {
    let mut profiles = saved.profiles.iter();
    profiles.find(|profile| Some(profile.client_id.as_str()) == client_id)
}

/// The saved email, if it can be shown or sent.
fn known_email(profile: &Registration) -> Option<&str> {
    let email = profile.email.as_ref()?.as_deref()?;
    (!email.is_empty()).then_some(email)
}

/// What `saveRegistration` keeps of a profile: all but the ID token.
fn registered(profile: ChatGptReconnectProfile) -> Registration {
    Registration {
        client_id: profile.client_id,
        subject: profile.subject,
        connection_label: profile.connection_label,
        sharing_enabled: profile.sharing_enabled,
        email: profile.email,
        redirect_uri: profile.redirect_uri,
    }
}

fn reconnecting(
    registration: Registration,
    id_token_hint: Option<String>,
) -> ChatGptReconnectProfile {
    ChatGptReconnectProfile {
        client_id: registration.client_id,
        subject: registration.subject,
        email: registration.email,
        redirect_uri: registration.redirect_uri,
        connection_label: registration.connection_label,
        sharing_enabled: registration.sharing_enabled,
        id_token_hint,
    }
}

/// `ChatGptReconnectProfile` as a client sends it.
pub fn decode_reconnect_profile(raw: &Value) -> Result<ChatGptReconnectProfile, String> {
    let object = as_object(raw)?;
    let registration = decode_registration_object(object)?;
    if !is_client_id(&registration.client_id) {
        return Err("clientId".to_owned());
    }
    let id_token_hint = optional_string(object, "idTokenHint")?;
    if id_token_hint
        .as_deref()
        .is_some_and(|hint| utf16_len(hint) > SIGN_IN_TEXT_MAX_LENGTH)
    {
        return Err("idTokenHint".to_owned());
    }
    Ok(reconnecting(registration, id_token_hint))
}

/// `ChatGptReconnectProfile.clientId`, narrower than what a saved registration may hold.
pub fn is_client_id(value: &str) -> bool {
    value.strip_prefix("oaiapp_").is_some_and(|name| {
        !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    })
}

fn form<const SIZE: usize>(body: [(&str, &str); SIZE]) -> Vec<(String, String)> {
    body.map(|(name, value)| (name.to_owned(), value.to_owned()))
        .into()
}

fn search_param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find_map(|(key, value)| (key == name).then(|| value.into_owned()))
}

/// Whether two callback addresses differ in more than their port.
fn is_other_callback(original: &str, current: &str) -> bool {
    match (Url::parse(original), Url::parse(current)) {
        (Ok(original), Ok(current)) => {
            original.scheme() != current.scheme()
                || original.host_str() != current.host_str()
                || original.path() != current.path()
        }
        _ => true,
    }
}

struct Identity {
    subject: String,
    email: Option<String>,
}

/// The browser's open request. Dropping it, as cancelling a sign-in does, answers that the sign-in
/// failed; the listener closes only after that page is written.
struct BrowserAnswer {
    browser: Option<BrowserRequest>,
    return_url: Option<String>,
    nonce: String,
}

impl BrowserAnswer {
    fn page(&self, success: bool) -> Page {
        Page {
            body: codex_auth_callback_page(success, self.return_url.as_deref(), &self.nonce),
            nonce: self.nonce.clone(),
        }
    }

    async fn finish(mut self, success: bool) {
        if let Some(browser) = self.browser.take() {
            browser.answer(self.page(success)).await;
        }
    }
}

impl Drop for BrowserAnswer {
    fn drop(&mut self) {
        if let Some(browser) = self.browser.take() {
            drop(browser.answer(self.page(false)));
        }
    }
}

/// What a sign-in read and chose before it sent the user to OpenAI.
struct Attempt {
    previous: Option<CodexChatGptCredentials>,
    registrations: RegistrationProfiles,
    saved_registration: Option<Registration>,
    registered_client_id: Option<String>,
    state: String,
    nonce: String,
    verifier: String,
    redirect_uri: String,
}

impl CodexChatGptAuth {
    async fn reconnect_profile(
        &self,
        method_id: &str,
    ) -> SetupResult<Option<ChatGptReconnectProfile>> {
        if method_id == CHANGE_ACCOUNT {
            return Ok(None);
        }
        let registrations = self.read_registrations().await?;
        let sessions = self.read_sessions().await?;
        let named = method_id.strip_prefix(PROFILE_METHOD);
        let active = find_session(&sessions, sessions.active_client_id.as_deref());
        let client_id = named
            .or_else(|| active.map(|active| active.client_id.as_str()))
            .or(registrations.last_client_id.as_deref());
        let Some(registration) = find_registration(&registrations, client_id) else {
            if named.is_some() {
                return Err(self.failure("export", "This saved connection is no longer available."));
            }
            return Ok(None);
        };
        let id_token = find_session(&sessions, client_id)
            .and_then(|session| session.id_token.clone())
            .filter(|token| !token.is_empty());
        Ok(Some(reconnecting(registration.clone(), id_token)))
    }

    /// One turn at the connection, in this process.
    async fn permit(&self) -> SetupResult<OwnedSemaphorePermit> {
        let permit = Arc::clone(&self.lock).acquire_owned().await;
        permit.map_err(|_| self.failure("start", "Sign-in failed. Start again."))
    }

    async fn verify_id_token(&self, token: &str, audience: &str) -> Option<IdTokenClaims> {
        let endpoints = self.discover().await.ok()?;
        let verify_with = |keys: &KeySet| {
            verify_with_key_set(
                token,
                keys,
                &VerifyOptions {
                    issuer: &endpoints.issuer,
                    audience,
                    now_ms: self.now_ms(),
                },
            )
        };
        let now = self.now_ms();
        let cached = lock(&self.key_set)
            .as_ref()
            .filter(|cached| cached.expires_at > now)
            .map(|cached| cached.keys.clone());
        if let Some(keys) = cached {
            let verified = verify_with(&keys);
            if verified != Err(JoseError::KeyNotFound) {
                return verified.ok();
            }
        }
        let fresh = self.fetch_key_set(&endpoints.jwks_uri).await.ok()?;
        verify_with(&fresh).ok()
    }

    fn random_bytes<const SIZE: usize>(&self) -> SetupResult<[u8; SIZE]> {
        let mut bytes = [0_u8; SIZE];
        getrandom::fill(&mut bytes)
            .map_err(|_| self.failure("start", "Sign-in failed. Start again."))?;
        Ok(bytes)
    }

    fn random_token<const SIZE: usize>(&self) -> SetupResult<String> {
        Ok(base64_url_encode(self.random_bytes::<SIZE>()?))
    }

    async fn authenticate(&self, method: &str, context: &ProviderAuthFlowContext) -> SetupResult {
        let endpoints = self.discover().await?;
        let previous = self.read().await?;
        let registrations = self.read_registrations().await?;
        let selected_client_id = match method.strip_prefix(PROFILE_METHOD) {
            Some(client_id) => Some(client_id.to_owned()),
            None => previous
                .as_ref()
                .map(|previous| previous.client_id.clone())
                .or_else(|| registrations.last_client_id.clone()),
        };
        let saved_registration = find_registration(&registrations, selected_client_id.as_deref())
            .filter(|_| method != CHANGE_ACCOUNT)
            .cloned();
        // Legacy localhost registrations cannot change on reauth; register 127.0.0.1 while
        // preserving the verified account.
        let registered_client_id = saved_registration
            .as_ref()
            .filter(|profile| {
                let redirect_uri = profile.redirect_uri.as_deref();
                !redirect_uri.is_some_and(|uri| uri.contains("//localhost:"))
            })
            .map(|profile| profile.client_id.clone());
        let selected_tokens =
            find_session(&self.read_sessions().await?, selected_client_id.as_deref()).cloned();
        let state = self.random_token::<32>()?;
        let nonce = self.random_token::<32>()?;
        let verifier = self.random_token::<64>()?;
        let mut answer = BrowserAnswer {
            browser: None,
            return_url: codex_auth_return_url(context.return_url.as_deref())
                .or_else(|| codex_auth_return_url(self.options.default_return_url.as_deref())),
            nonce: self.random_token::<24>()?,
        };
        let (gate, received) = CallbackGate::new(state.clone());
        // Only the port may vary between attempts; token exchange uses this exact URI.
        let port = if context.callback_mode.as_deref() == Some("client") {
            49_152 + u16::from_be_bytes(self.random_bytes::<2>()?) % 16_384
        } else {
            listen(Arc::clone(&gate), &context.scope)
                .await
                .map_err(|_| {
                    self.failure(
                        "callback",
                        "Could not start the local sign-in callback. Try again.",
                    )
                })?
        };
        let redirect_uri = format!("http://127.0.0.1:{port}/auth/callback");
        let attempt = Attempt {
            previous,
            registrations,
            saved_registration,
            registered_client_id,
            state,
            nonce,
            verifier,
            redirect_uri,
        };
        let url = self.authorization_url(
            &endpoints.authorization_endpoint,
            &attempt,
            selected_tokens.as_ref(),
        )?;
        context.set_interaction(
            ProviderAuthInteraction::Browser {
                id: context.flow_id.clone(),
                url,
                requires_consent: false,
                accepts_callback: Some(true),
            },
            None,
            Some(self.complete(Arc::clone(&gate), &attempt)),
        );
        let received = received
            .await
            .map_err(|_| self.failure("callback", "ChatGPT sign-in could not be completed."))?;
        answer.browser = received.browser;
        let result = self
            .finish_sign_in(&received.url, &attempt, &endpoints.issuer, context)
            .await;
        answer.finish(result.is_ok()).await;
        result
    }

    /// Takes the redirect that the user pasted.
    fn complete(
        &self,
        gate: Arc<CallbackGate>,
        attempt: &Attempt,
    ) -> Arc<dyn Fn(String) -> SetupFuture + Send + Sync> {
        let (redirect_uri, state) = (attempt.redirect_uri.clone(), attempt.state.clone());
        let refused = self.failure(
            "complete",
            "This redirect URL does not belong to the active ChatGPT sign-in.",
        );
        Arc::new(move |callback_url| {
            let returned = codex_callback_url(&callback_url, &redirect_uri, &state);
            let is_taken =
                returned.is_ok_and(|url| gate.resolve(ReceivedCallback { url, browser: None }));
            std::future::ready(if is_taken {
                Ok(())
            } else {
                Err(refused.clone())
            })
            .boxed()
        })
    }

    fn authorization_url(
        &self,
        authorization_endpoint: &str,
        attempt: &Attempt,
        selected_tokens: Option<&CodexChatGptCredentials>,
    ) -> SetupResult<String> {
        let mut url = Url::parse(authorization_endpoint).map_err(|_| {
            self.failure(
                "discover",
                "ChatGPT sign-in configuration could not be verified.",
            )
        })?;
        let registered = attempt.registered_client_id.as_deref();
        let saved = attempt.saved_registration.as_ref();
        let code_challenge = base64_url_encode(Sha256::digest(&attempt.verifier));
        let mut query = vec![("client_id", registered.unwrap_or("dynamic_agent_client"))];
        if registered.is_some() {
            let login_hint = saved.and_then(known_email);
            query.extend(login_hint.map(|email| ("login_hint", email)));
            let reconnecting = self.options.reconnect_profile.as_ref();
            let id_token_hint = selected_tokens
                .and_then(|tokens| tokens.id_token.as_deref())
                .or_else(|| reconnecting.and_then(|profile| profile.id_token_hint.as_deref()))
                .filter(|hint| !hint.is_empty());
            query.extend(id_token_hint.map(|hint| ("id_token_hint", hint)));
            if saved.is_some_and(|profile| profile.sharing_enabled == Some(false))
                || selected_tokens.is_some_and(|tokens| !shares_tokens(&tokens.scopes))
            {
                query.push(("prompt", "consent"));
            }
        } else {
            query.push(("agent_name_hint", "Ortres"));
        }
        query.extend([
            ("ext_agent_host_id", self.host_id.as_str()),
            ("response_type", "code"),
            ("redirect_uri", attempt.redirect_uri.as_str()),
            ("scope", SCOPES),
            ("resource", &self.resource),
            ("state", attempt.state.as_str()),
            ("nonce", attempt.nonce.as_str()),
            ("code_challenge_method", "S256"),
            ("code_challenge", code_challenge.as_str()),
        ]);
        url.query_pairs_mut().clear().extend_pairs(query);
        Ok(url.into())
    }

    /// What happens after the browser came back, up to the saved connection.
    async fn finish_sign_in(
        &self,
        returned: &Url,
        attempt: &Attempt,
        issuer: &str,
        context: &ProviderAuthFlowContext,
    ) -> SetupResult {
        if search_param(returned, "state").as_ref() != Some(&attempt.state) {
            return Err(self.failure("callback", NOT_VERIFIED));
        }
        if let Some(error) = search_param(returned, "error") {
            let detail = if error == "access_denied" {
                "ChatGPT sign-in was declined. Sign in again when you are ready."
            } else {
                "ChatGPT sign-in could not be completed. Start again."
            };
            return Err(self.failure("callback", detail));
        }
        let registered = attempt.registered_client_id.as_ref();
        let returned_client_id = search_param(returned, "client_id");
        let is_conflicting = registered.is_some()
            && returned_client_id.is_some()
            && returned_client_id.as_ref() != registered;
        let code = search_param(returned, "code").filter(|code| !code.is_empty());
        let client_id = registered
            .cloned()
            .or(returned_client_id)
            .filter(|client_id| client_id.starts_with("oaiapp_") && !is_conflicting);
        let (Some(code), Some(client_id)) = (code, client_id) else {
            return Err(self.failure(
                "callback",
                "ChatGPT registration is incomplete. Start sign-in again.",
            ));
        };
        context.verifying();
        let tokens = self.exchange_code(&code, &client_id, attempt).await?;
        let identity = self.verified_identity(&tokens, &client_id, attempt).await?;
        self.check_account(&identity, &client_id, attempt)?;
        if !is_bearer(&tokens) {
            return Err(self.failure(
                "verify",
                "ChatGPT returned an unsupported connection. Sign in again.",
            ));
        }
        let scopes = granted_scopes(&tokens);
        let is_sharing = shares_tokens(&scopes);
        self.with_session_lock(async {
            self.save_registration(Registration {
                client_id: client_id.clone(),
                redirect_uri: Some(attempt.redirect_uri.clone()),
                sharing_enabled: Some(is_sharing),
                subject: Some(identity.subject.clone()),
                email: Some(identity.email.clone()),
                connection_label: None,
            })
            .await?;
            let record = CodexChatGptCredentials {
                client_id: client_id.clone(),
                expires_at: self.now_ms() + tokens.expires_in as f64 * 1000.0,
                earliest_refresh_at: earliest(tokens.earliest_refresh_at.as_ref()),
                access_token: tokens.access_token,
                refresh_token: tokens.refresh_token,
                id_token: tokens.id_token,
                issuer: Some(issuer.to_owned()),
                scopes,
                subject: identity.subject,
                email: identity.email,
            };
            let activate = is_sharing || self.read().await?.is_none();
            self.save(record, activate).await
        })
        .await?;
        if is_sharing {
            return Ok(());
        }
        let is_other_account = attempt
            .previous
            .as_ref()
            .is_some_and(|previous| previous.client_id != client_id);
        Err(self.failure(
            "sharing",
            if is_other_account {
                "Token sharing was not enabled for the new account. Your existing ChatGPT connection is unchanged."
            } else {
                "Signed in with ChatGPT, but token sharing is disabled. Sign in again and enable token sharing, or use another provider."
            },
        ))
    }

    async fn exchange_code(
        &self,
        code: &str,
        client_id: &str,
        attempt: &Attempt,
    ) -> SetupResult<TokenResponse> {
        let body = form([
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("code", code),
            ("code_verifier", &attempt.verifier),
            ("redirect_uri", &attempt.redirect_uri),
            ("resource", &self.resource),
        ]);
        let exchanged = self.exchange(&body).await;
        let error = match exchanged {
            Err(error) if error.operation == "code-expired" => error,
            exchanged => return exchanged,
        };
        if attempt.registered_client_id.is_none() {
            let issued = Registration {
                client_id: client_id.to_owned(),
                redirect_uri: Some(attempt.redirect_uri.clone()),
                subject: None,
                connection_label: None,
                sharing_enabled: None,
                email: None,
            };
            let save = self.save_registration(issued);
            self.with_session_lock(save).await?;
        }
        Err(ProviderSetupError {
            operation: "exchange".to_owned(),
            detail: "This sign-in code expired. Reconnect the saved ChatGPT profile to start a fresh sign-in."
                .to_owned(),
            ..error
        })
    }

    async fn verified_identity(
        &self,
        tokens: &TokenResponse,
        client_id: &str,
        attempt: &Attempt,
    ) -> SetupResult<Identity> {
        let id_token = tokens.id_token.as_deref().filter(|token| !token.is_empty());
        let id_token = id_token.ok_or_else(|| {
            self.failure(
                "verify",
                "ChatGPT did not return a verified identity. Sign in again.",
            )
        })?;
        let claims = self.verify_id_token(id_token, client_id).await;
        let answers_this_sign_in = |claims: &IdTokenClaims| {
            claims.nonce.as_ref().and_then(Value::as_str) == Some(attempt.nonce.as_str())
        };
        let claims = claims
            .filter(answers_this_sign_in)
            .ok_or_else(|| self.failure("verify", NOT_VERIFIED))?;
        Ok(Identity {
            subject: claims.sub,
            email: match claims.email {
                Some(Value::String(email)) => Some(email),
                _ => None,
            },
        })
    }

    /// Refuses a sign-in that would put another account behind a saved registration.
    fn check_account(
        &self,
        identity: &Identity,
        client_id: &str,
        attempt: &Attempt,
    ) -> SetupResult {
        let registered = attempt.registered_client_id.as_ref();
        let previous = attempt.previous.as_ref();
        let expected_subject = attempt
            .saved_registration
            .as_ref()
            .and_then(|profile| profile.subject.as_ref())
            .or_else(|| {
                let previous = previous.filter(|previous| registered == Some(&previous.client_id));
                previous.map(|previous| &previous.subject)
            });
        // Compare subjects only within a registration; legacy callback migration creates a new
        // client.
        let is_other = |subject: &&String| !subject.is_empty() && **subject != identity.subject;
        if registered.is_some() && expected_subject.filter(is_other).is_some() {
            return Err(self.failure(
                "verify",
                "This sign-in returned a different ChatGPT account. Use the different-account sign-in option instead. Your saved connection is unchanged.",
            ));
        }
        let is_conflicting = find_registration(&attempt.registrations, Some(client_id))
            .is_some_and(|known| {
                let redirect_uri = known.redirect_uri.as_deref();
                redirect_uri.is_some_and(|uri| is_other_callback(uri, &attempt.redirect_uri))
                    || known.subject.as_ref().filter(is_other).is_some()
            });
        if is_conflicting {
            return Err(self.failure(
                "verify",
                "ChatGPT returned a conflicting account registration. Start again.",
            ));
        }
        Ok(())
    }

    /// The body of `access`, which runs while both locks are held.
    async fn renewed(&self) -> SetupResult<CodexChatGptCredentials> {
        let mut record = self
            .read()
            .await?
            .ok_or_else(|| self.failure("access", "Sign in with ChatGPT to use managed Codex."))?;
        let expected = self.options.expected_profile_key.as_ref();
        if expected.is_some_and(|expected| *expected != profile_key(&record)) {
            return Err(self.failure(
                "access",
                "The ChatGPT connection changed. Start a new session.",
            ));
        }
        if !shares_tokens(&record.scopes) {
            return Err(self.failure(
                "sharing",
                "Token sharing is disabled. Sign in with ChatGPT and enable token sharing.",
            ));
        }
        let now = self.now_ms();
        if record.expires_at - now > 60_000.0 {
            return Ok(record);
        }
        if record
            .earliest_refresh_at
            .is_some_and(|earliest| earliest > now)
        {
            if record.expires_at > now {
                return Ok(record);
            }
            return Err(self.failure(
                "refresh",
                "ChatGPT cannot renew this connection yet. Try again shortly.",
            ));
        }
        let refresh_token = record
            .refresh_token
            .take()
            .filter(|token| !token.is_empty());
        let Some(refresh_token) = refresh_token else {
            self.remove().await?;
            return Err(self.failure("refresh", "Your ChatGPT connection expired. Sign in again."));
        };
        let body = form([
            ("grant_type", "refresh_token"),
            ("client_id", &record.client_id),
            ("refresh_token", &refresh_token),
            ("resource", &self.resource),
        ]);
        let exchange = self.exchange(&body);
        let exchanged = timeout_option(&self.client.sleep, 20_000, exchange).await;
        let tokens = match exchanged {
            Some(Ok(tokens)) => tokens,
            Some(Err(error)) if error.operation == "client" => return Err(error),
            _ => {
                return Err(self.failure(
                    "refresh",
                    "Could not renew the ChatGPT connection. Retry, or sign in again.",
                ));
            }
        };
        // Nothing may wait from here to `save`: the old refresh token no longer works.
        if tokens.refresh_token.is_none() || !is_bearer(&tokens) {
            return Err(self.failure(
                "refresh",
                "ChatGPT returned an invalid renewal. Sign in again.",
            ));
        }
        record.expires_at = self.now_ms() + tokens.expires_in as f64 * 1000.0;
        record.earliest_refresh_at = earliest(tokens.earliest_refresh_at.as_ref());
        record.scopes = granted_scopes(&tokens);
        record.access_token = tokens.access_token;
        record.refresh_token = tokens.refresh_token;
        self.save(record.clone(), true).await?;
        if !shares_tokens(&record.scopes) {
            return Err(self.failure(
                "sharing",
                "ChatGPT token sharing is no longer enabled. Sign in again.",
            ));
        }
        Ok(record)
    }

    async fn access(self: Arc<Self>) -> SetupResult<CodexChatGptCredentials> {
        let permit = self.permit().await?;
        let connection = Arc::clone(&self);
        // A refresh token works once. A task of its own finishes the renewal and saves the new
        // token even when the caller goes away.
        let renewal = tokio::spawn(async move {
            let _permit = permit;
            connection.with_session_lock(connection.renewed()).await
        });
        renewal.await.unwrap_or_else(|_| {
            Err(self.failure(
                "refresh",
                "Could not renew the ChatGPT connection. Retry, or sign in again.",
            ))
        })
    }

    /// Asks OpenAI to end the refresh token: whether it did, and whether to ask again. `None` is a
    /// request that got no answer.
    async fn revoke_remotely(&self, client_id: &str, refresh_token: &str) -> Option<(bool, bool)> {
        let endpoints = self.discover().await.ok()?;
        let endpoint = endpoints.revocation_endpoint.as_deref();
        let Some(endpoint) = endpoint.filter(|endpoint| !endpoint.is_empty()) else {
            return Some((false, false));
        };
        let body = form([
            ("token", refresh_token),
            ("token_type_hint", "refresh_token"),
            ("client_id", client_id),
        ]);
        let request = self.client.http.post(endpoint);
        let request = request.header(CONTENT_TYPE, "application/x-www-form-urlencoded");
        let response = request.body(encode_form(&body)).send().await.ok()?;
        let status = response.status().as_u16();
        Some((status == 200, status >= 500))
    }

    async fn logout(&self) -> SetupResult<Option<String>> {
        let credentials = self.read().await?;
        let refresh_token = credentials.as_ref().and_then(|credentials| {
            let token = credentials.refresh_token.as_deref()?;
            (!token.is_empty()).then_some((credentials.client_id.as_str(), token))
        });
        let mut confirmed = refresh_token.is_none();
        if let Some((client_id, refresh_token)) = refresh_token {
            for attempt in 0..3 {
                let revoking = self.revoke_remotely(client_id, refresh_token);
                let answer = timeout_option(&self.client.sleep, 10_000, revoking).await;
                let (is_revoked, retry) = answer.flatten().unwrap_or((false, true));
                confirmed = is_revoked;
                if confirmed || !retry || attempt == 2 {
                    break;
                }
                let pause = if attempt == 0 { 250 } else { 1_000 };
                (self.client.sleep)(Duration::from_millis(pause)).await;
            }
        }
        self.remove().await?;
        Ok((!confirmed).then(|| {
            "Signed out locally. Remote revocation could not be confirmed. Disconnect the app in ChatGPT Settings."
                .to_owned()
        }))
    }

    async fn methods(&self) -> SetupResult<Vec<ProviderAuthMethod>> {
        let mut saved = self.read_registrations().await?;
        let sessions = self.read_sessions().await?;
        let current = find_session(&sessions, sessions.active_client_id.as_deref())
            .map(|active| active.client_id.as_str())
            .or(saved.last_client_id.as_deref());
        let current = find_registration(&saved, current).cloned();
        if let Some(current) = &current {
            saved
                .profiles
                .retain(|profile| profile.client_id != current.client_id);
            saved.profiles.insert(0, current.clone());
        }
        let email = current.as_ref().and_then(known_email);
        let mut methods = vec![
            ProviderAuthMethod {
                id: "chatgpt".to_owned(),
                account_email: email.map(str::to_owned),
                can_remove: None,
                name: "Sign in with ChatGPT".to_owned(),
                description: email.map(|email| format!("Reconnect {email}.")),
                method_type: ProviderAuthMethodType::Agent,
            },
            ProviderAuthMethod {
                id: CHANGE_ACCOUNT.to_owned(),
                account_email: None,
                can_remove: None,
                name: "Use a different ChatGPT account".to_owned(),
                description: Some("Register a connection for another ChatGPT account.".to_owned()),
                method_type: ProviderAuthMethodType::Agent,
            },
        ];
        methods.extend(saved.profiles.iter().take(30).map(|profile| {
            let email = profile.email.as_ref().and_then(Option::as_deref);
            let label = profile.connection_label.as_deref().unwrap_or_default();
            ProviderAuthMethod {
                id: profile_method_id(&profile.client_id),
                account_email: known_email(profile).map(str::to_owned),
                can_remove: Some(
                    profile.subject.is_none()
                        && find_session(&sessions, Some(&profile.client_id)).is_none(),
                ),
                name: format!("{} · {label}", email.unwrap_or("ChatGPT account")),
                description: Some("Reuse this account's original sign-in registration.".to_owned()),
                method_type: ProviderAuthMethodType::Agent,
            }
        }));
        Ok(methods)
    }

    async fn remove_method(&self, method_id: &str) -> SetupResult {
        let mut saved = self.read_registrations().await?;
        let mut removable = saved
            .profiles
            .iter()
            .find(|entry| profile_method_id(&entry.client_id) == method_id)
            .filter(|profile| profile.subject.is_none())
            .map(|profile| profile.client_id.clone());
        if removable.is_some() {
            let sessions = self.read_sessions().await?;
            removable.take_if(|client_id| find_session(&sessions, Some(client_id)).is_some());
        }
        let client_id = removable.ok_or_else(|| {
            self.failure(
                "removeMethod",
                "Only incomplete ChatGPT connections can be removed.",
            )
        })?;
        saved.profiles.retain(|entry| entry.client_id != client_id);
        if saved.last_client_id.as_ref() == Some(&client_id) {
            let first = saved.profiles.first();
            saved.last_client_id = first.map(|profile| profile.client_id.clone());
        }
        let failed = || {
            self.failure(
                "removeMethod",
                "Could not remove the saved ChatGPT connection. Try again.",
            )
        };
        let json = encode_registration(&saved).map_err(|_| failed())?;
        let written = self.registration_store().set(json.as_bytes());
        written.map_err(|_| failed())
    }

    async fn check_transferred(&self, profile: &ChatGptTransferredProfile) -> SetupResult {
        let endpoints = self.discover().await?;
        let credentials = &profile.credentials;
        let id_token = credentials
            .id_token
            .as_deref()
            .filter(|_| {
                credentials.client_id == profile.registration.client_id
                    && credentials.issuer.as_ref() == Some(&endpoints.issuer)
                    && shares_tokens(&credentials.scopes)
                    && credentials.expires_at > self.now_ms()
            })
            .ok_or_else(|| {
                self.failure(
                    "import",
                    "The transferred ChatGPT connection is invalid or expired.",
                )
            })?;
        let claims = self
            .verify_id_token(id_token, &credentials.client_id)
            .await
            .ok_or_else(|| {
                self.failure(
                    "import",
                    "The transferred ChatGPT identity could not be verified.",
                )
            })?;
        let email = claims.email.unwrap_or(Value::Null);
        let registered_email = profile.registration.email.as_ref();
        if claims.sub != credentials.subject
            || profile.registration.subject.as_ref() != Some(&credentials.subject)
            || email != json!(credentials.email)
            || registered_email.is_some_and(|email| *email != credentials.email)
        {
            return Err(self.failure(
                "import",
                "The transferred ChatGPT identity does not match its profile.",
            ));
        }
        Ok(())
    }

    async fn save_imported(&self, profile: ChatGptTransferredProfile) -> SetupResult {
        let ChatGptTransferredProfile {
            registration,
            credentials,
        } = profile;
        let saved = self.read_registrations().await?;
        let subject = find_registration(&saved, Some(&registration.client_id))
            .and_then(|existing| existing.subject.as_ref())
            .filter(|subject| !subject.is_empty());
        if subject.is_some_and(|subject| *subject != credentials.subject) {
            return Err(self.failure(
                "import",
                "The transferred identity conflicts with the saved ChatGPT connection.",
            ));
        }
        self.save_registration(registered(registration)).await?;
        self.save(credentials, true).await
    }
}

/// What `makeCodexChatGptAuth` returns.
#[derive(Clone)]
pub struct ChatGptAuth {
    pub controller: Controller,
    connection: Arc<CodexChatGptAuth>,
}

impl ChatGptAuth {
    pub async fn read(&self) -> SetupResult<Option<CodexChatGptCredentials>> {
        self.connection.read().await
    }

    /// The credentials, renewed if they are about to expire.
    pub async fn access(&self) -> SetupResult<CodexChatGptCredentials> {
        Arc::clone(&self.connection).access().await
    }

    /// `access` for a session that was started with `profile_key`, as `expectedProfileKey` does.
    pub async fn access_for(&self, profile_key: String) -> SetupResult<CodexChatGptCredentials> {
        let connection = &self.connection;
        let options = CodexChatGptAuthOptions {
            expected_profile_key: Some(profile_key),
            ..connection.options.clone()
        };
        let (client, secrets) = (connection.client.clone(), Arc::clone(&connection.secrets));
        // The environment id only names this host to OpenAI in a sign-in.
        let bound = CodexChatGptAuth::new(options, client, secrets, "");
        Arc::new(bound).access().await
    }

    /// Waits until this process changes nothing of the connection. A renewal that has begun must
    /// save its token.
    pub async fn settled(&self) {
        drop(self.connection.permit().await);
    }

    pub fn profile_key(&self, record: &CodexChatGptCredentials) -> String {
        profile_key(record)
    }

    pub async fn revoke(&self) -> SetupResult {
        let _permit = self.connection.permit().await?;
        let auth = &self.connection;
        auth.with_session_lock(auth.remove()).await
    }

    /// `controller.reconnectProfile`: what another environment needs to sign this account in.
    pub async fn reconnect_profile(
        &self,
        method_id: &str,
    ) -> SetupResult<Option<ChatGptReconnectProfile>> {
        self.connection.reconnect_profile(method_id).await
    }

    pub async fn export_profile(&self) -> SetupResult<ChatGptTransferredProfile> {
        let auth = &self.connection;
        let is_set = |text: &Option<String>| text.as_deref().is_some_and(|text| !text.is_empty());
        let credentials = auth
            .read()
            .await?
            .filter(|credentials| is_set(&credentials.id_token) && is_set(&credentials.issuer));
        let registration = match &credentials {
            Some(credentials) => {
                let saved = auth.read_registrations().await?;
                find_registration(&saved, Some(&credentials.client_id)).cloned()
            }
            None => None,
        };
        match (registration, credentials) {
            (Some(registration), Some(credentials)) => Ok(ChatGptTransferredProfile {
                registration: reconnecting(registration, None),
                credentials,
            }),
            _ => Err(auth.failure(
                "export",
                "Complete ChatGPT sign-in before transferring this connection.",
            )),
        }
    }

    /// `controller.importProfile`.
    pub async fn import_profile(
        &self,
        profile: ChatGptTransferredProfile,
        stop_sessions: SetupFuture,
        held: impl Send + 'static,
    ) -> SetupResult<ProviderAuthState> {
        let permit = self.connection.permit().await?;
        self.connection.check_transferred(&profile).await?;
        let connection = Arc::clone(&self.connection);
        // `adopt_credentials` outlives its caller, so the permit goes with the update.
        let update = async move {
            let _permit = permit;
            let save = connection.save_imported(profile);
            connection.with_session_lock(save).await
        };
        // Up to here the caller can leave and nothing changes. `adopt_credentials` cannot be given
        // up, so `held` stays with it.
        let controller = self.controller.clone();
        holding(held, async move {
            controller
                .adopt_credentials(update.boxed(), stop_sessions)
                .await
        })
        .await
    }
}

/// The part that the managed Codex driver reads.
impl From<&ChatGptAuth> for codex_managed_provider::CodexChatGptAuth {
    fn from(auth: &ChatGptAuth) -> Self {
        let (reading, accessing) = (auth.clone(), auth.clone());
        Self {
            controller: auth.controller.clone(),
            read: Arc::new(move || {
                let auth = reading.clone();
                async move { auth.read().await }.boxed()
            }),
            access: Arc::new(move || {
                let auth = accessing.clone();
                async move { auth.access().await }.boxed()
            }),
            profile_key: Arc::new(profile_key),
        }
    }
}

/// `reconnectProfile` over what is saved for `instance_id`. It only reads, and needs no sign-in
/// controller: Node keeps that.
pub async fn saved_reconnect_profile(
    secrets: Arc<ServerSecretStore>,
    instance_id: &str,
    method_id: &str,
) -> SetupResult<Option<ChatGptReconnectProfile>> {
    let options = CodexChatGptAuthOptions {
        instance_id: instance_id.to_owned(),
        discovery_url: None,
        resource: None,
        default_return_url: None,
        reconnect_profile: None,
        expected_profile_key: None,
    };
    // The environment id only names this host to OpenAI, and nothing here sends a request.
    let auth = CodexChatGptAuth::new(options, ChatGptAuthClient::live(), secrets, "");
    auth.reconnect_profile(method_id).await
}

/// `makeCodexChatGptAuth`. Closing `scope` ends a running sign-in.
pub async fn make_codex_chat_gpt_auth(
    options: CodexChatGptAuthOptions,
    services: CodexChatGptAuthServices,
    scope: &ProviderAuthScope,
) -> SetupResult<ChatGptAuth> {
    let CodexChatGptAuthServices {
        client,
        secrets,
        environment,
    } = services;
    let environment_id = environment.get_environment_id();
    make_codex_chat_gpt_auth_at(options, client, secrets, environment_id, scope).await
}

/// `makeCodexChatGptAuth` over the records of the server that has `environment_id`.
pub async fn make_codex_chat_gpt_auth_at(
    options: CodexChatGptAuthOptions,
    client: ChatGptAuthClient,
    secrets: Arc<ServerSecretStore>,
    environment_id: &str,
    scope: &ProviderAuthScope,
) -> SetupResult<ChatGptAuth> {
    let auth = CodexChatGptAuth::new(options, client, secrets, environment_id);
    connect(auth, scope).await
}

/// `makeCodexChatGptAuth` as `subscribeChatGptHandoff` provides it: for `environment_id`, which is
/// not this server, with nothing saved on this machine.
pub async fn make_codex_chat_gpt_handoff_auth(
    options: CodexChatGptAuthOptions,
    client: ChatGptAuthClient,
    environment_id: &str,
    scope: &ProviderAuthScope,
) -> SetupResult<ChatGptAuth> {
    let secrets = Arc::new(ServerSecretStore::in_memory());
    make_codex_chat_gpt_auth_at(options, client, secrets, environment_id, scope).await
}

async fn connect(auth: CodexChatGptAuth, scope: &ProviderAuthScope) -> SetupResult<ChatGptAuth> {
    let connection = Arc::new(auth);
    if let Some(profile) = connection.options.reconnect_profile.clone() {
        let profile = registered(profile);
        connection.save_registration(profile).await?;
    }
    let shared = || Arc::clone(&connection);
    let (listing, signing_in, removing, signing_out) = (shared(), shared(), shared(), shared());
    let controller = make(
        ProviderAuthFlowOptions {
            instance_id: connection.options.instance_id.clone(),
            credential_binding: CredentialBinding {
                owner: "t3".to_owned(),
                key: connection.store_key.clone(),
            },
            refresh_methods_after_auth: true,
            methods: Arc::new(move || {
                let connection = Arc::clone(&listing);
                async move { connection.methods().await }.boxed()
            }),
            default_method_id: None,
            authenticate: Arc::new(move |method, context| {
                let connection = Arc::clone(&signing_in);
                async move {
                    let _permit = connection.permit().await?;
                    connection.authenticate(&method, &context).await
                }
                .boxed()
            }),
            remove_method: Some(Arc::new(move |method_id| {
                let connection = Arc::clone(&removing);
                async move {
                    let _permit = connection.permit().await?;
                    let remove = connection.remove_method(&method_id);
                    connection.with_session_lock(remove).await
                }
                .boxed()
            })),
            logout: Arc::new(move || {
                let connection = Arc::clone(&signing_out);
                async move {
                    let _permit = connection.permit().await?;
                    connection.with_session_lock(connection.logout()).await
                }
                .boxed()
            }),
            timeout_ms: None,
        },
        scope,
    );
    Ok(ChatGptAuth {
        controller,
        connection,
    })
}

/// What `CodexManagedTokenBroker` does for each request: `makeCodexChatGptAuth` bound to the
/// session's profile, then its access token.
pub fn chat_gpt_auth_access(services: CodexChatGptAuthServices) -> CodexChatGptAuthAccess {
    Arc::new(move |input| {
        let services = services.clone();
        async move {
            let scope = Scoped::make();
            let options = CodexChatGptAuthOptions {
                instance_id: input.instance_id,
                discovery_url: None,
                resource: None,
                default_return_url: None,
                reconnect_profile: None,
                expected_profile_key: Some(input.expected_profile_key),
            };
            let auth = make_codex_chat_gpt_auth(options, services, &scope.0)
                .await
                .map_err(|error| error.detail)?;
            let credentials = auth.access().await.map_err(|error| error.detail)?;
            Ok(credentials.access_token)
        }
        .boxed()
    })
}
