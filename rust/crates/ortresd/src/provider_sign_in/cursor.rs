//! The Cursor sign-in, whose credential this process alone saves and clears.
//!
//! Only the JavaScript SDK can sign in with Cursor, so Node runs that one call (`CursorLogin`) and
//! hands over what it got. Node still reads the saved credential for its sessions. The credential
//! and the sign-in address pass through: never log a payload.

use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt as _};
use futures::stream::{self, BoxStream, StreamExt as _};
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use ortres_provider::provider_core::server_provider_auth_flow::{
    CredentialBinding, ProviderAuthScope, ProviderAuthStartOptions, ProviderAuthState,
};
use ortres_provider::provider_cursor::server_auth::{
    CursorAuthOptions, LoginFn, OnCursorAuthChanged, ProviderAuthController as CursorController,
    SdkCredentialStore, SdkLoginOptions, SdkLoginResult, StoredSdkCredentials, make_cursor_auth,
};
use ortres_provider::provider_cursor::server_credential_store::{
    Credentials, decode_credentials, encode_credentials,
};
use ortres_provider::provider_cursor::server_sdk::{
    CursorSdkError, CursorSdkErrorKind, tag_cursor_sdk_error,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{
    Asked, Gate, Link, Registration, SetupFuture, SetupResult, SignIns, decode, failed, holding,
};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::provider::provider_auth_service::ProviderAuthController;
use crate::provider::provider_credential_store;

const REGISTER: &str = "internal.providerAuth.registerCursor";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterPayload {
    registration_id: String,
    instance_id: String,
    display_name: String,
    enabled: bool,
    api_key_configured: bool,
    /// Where Node keeps the saved sign-in.
    secrets_directory: String,
}

/// The record Node's `makeCursorCredentialStore` reads and writes.
struct SavedSignIn {
    secrets: Arc<ServerSecretStore>,
    instance_id: String,
}

impl SavedSignIn {
    /// Off the runtime's one thread: the store is files.
    async fn with<T: Send + 'static>(
        &self,
        work: impl FnOnce(provider_credential_store::ProviderCredentialStore<'_>) -> Result<T, String>
        + Send
        + 'static,
    ) -> Result<T, String> {
        let (secrets, instance_id) = (Arc::clone(&self.secrets), self.instance_id.clone());
        tokio::task::spawn_blocking(move || {
            work(provider_credential_store::make(
                &secrets,
                "cursor",
                &instance_id,
            ))
        })
        .await
        .map_err(|_| "The saved sign-in could not be used".to_owned())?
    }
}

impl SdkCredentialStore for SavedSignIn {
    fn load(&self) -> BoxFuture<'_, Result<Option<StoredSdkCredentials>, String>> {
        self.with(|store| {
            let stored = store.get().map_err(|error| error.to_string())?;
            let stored =
                stored.and_then(|bytes| decode_credentials(&String::from_utf8_lossy(&bytes)).ok());
            Ok(stored.map(|saved| StoredSdkCredentials {
                version: saved.version,
                backend_url: saved.backend_url,
                api_key: saved.api_key,
                created_at_ms: saved.created_at_ms,
                api_key_expires_at_ms: saved.api_key_expires_at_ms,
                email: saved.email,
            }))
        })
        .boxed()
    }

    fn save(&self, credentials: StoredSdkCredentials) -> BoxFuture<'_, Result<(), String>> {
        let saved = Credentials {
            version: credentials.version,
            backend_url: credentials.backend_url,
            api_key: credentials.api_key,
            created_at_ms: credentials.created_at_ms,
            api_key_expires_at_ms: credentials.api_key_expires_at_ms,
            email: credentials.email,
        };
        self.with(move |store| {
            let encoded = encode_credentials(&saved)
                .map_err(|_| "Cursor returned an unsupported credential format.".to_owned())?;
            store
                .set(encoded.as_bytes())
                .map_err(|error| error.to_string())
        })
        .boxed()
    }

    fn clear(&self) -> BoxFuture<'_, Result<(), String>> {
        self.with(|store| store.remove().map_err(|error| error.to_string()))
            .boxed()
    }
}

/// One answer of Node to `CursorLogin`.
#[derive(Deserialize)]
struct LoginStep {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    credentials: Option<StoredSdkCredentials>,
    /// How the SDK's message began, when it is one `loginFailureDetail` knows.
    #[serde(default)]
    failed: Option<String>,
}

/// `Cursor.auth.login`, run by Node. Its request is released, which stops the login, as soon as
/// this future ends or the signal is aborted.
fn node_login(link: Arc<Link>) -> LoginFn {
    Arc::new(move |options: SdkLoginOptions| {
        let link = Arc::clone(&link);
        async move {
            let stopped = || CursorSdkError::new("Cursor sign-in did not finish");
            let mut asked = link.ask("CursorLogin", json!({ "apiKeyName": options.api_key_name }));
            loop {
                let answer = tokio::select! {
                    biased;
                    () = options.signal.wait() => return Err(stopped()),
                    answer = asked.answer() => answer.map_err(|_| stopped())?,
                };
                // The error would quote the answer, which holds a key.
                let step: LoginStep = serde_json::from_value(answer).map_err(|_| stopped())?;
                if let Some(url) = step.url {
                    (options.on_login_url)(url);
                } else if let Some(credentials) = step.credentials {
                    let result = SdkLoginResult {
                        api_key: credentials.api_key.clone(),
                        api_key_expires_at_ms: credentials.api_key_expires_at_ms,
                        email: credentials.email.clone(),
                    };
                    options
                        .store
                        .save(credentials)
                        .await
                        .map_err(|_| stopped())?;
                    return Ok(result);
                } else {
                    let mut error = CursorSdkError::new(step.failed.as_deref().unwrap_or(""));
                    tag_cursor_sdk_error(&mut error, CursorSdkErrorKind::CursorSdkError);
                    return Err(error);
                }
            }
        }
        .boxed()
    })
}

/// `refreshAfterAuth`, which is Node's: it says why a sign-in it cannot verify is rejected.
fn on_changed(link: Arc<Link>, instance_id: String) -> OnCursorAuthChanged {
    Arc::new(move |signed_in| {
        let mut asked = link.ask("Changed", json!({ "authenticated": signed_in }));
        let (link, instance_id) = (Arc::clone(&link), instance_id.clone());
        async move {
            match asked.answer().await {
                Ok(_) => Ok(()),
                // Node went away without refusing the key, so the key stays saved for its next start.
                Err(_) if link.is_closed() => Ok(()),
                Err(refusal) => Err(refusal.setup(&instance_id, "start")),
            }
        }
        .boxed()
    })
}

/// The Cursor sign-in of this process, whose sessions Node runs; see `RemoteSessionsAuth`.
#[derive(Clone)]
struct RemoteCursorAuth {
    instance_id: String,
    controller: CursorController,
    link: Arc<Link>,
    gate: Gate,
}

impl RemoteCursorAuth {
    /// Has Node admit no session until the gate opens.
    async fn close_gate(&self, gate: &mut Option<Asked>, operation: &str) -> SetupResult<()> {
        if gate.is_none() {
            let mut closed = self.link.ask("Begin", json!({ "operation": operation }));
            let answer = closed.answer().await;
            answer.map_err(|refusal| refusal.setup(&self.instance_id, operation))?;
            *gate = Some(closed);
        }
        Ok(())
    }

    async fn open_gate(&self) {
        self.controller.until_idle().await;
        let mut gate = self.gate.lock().await;
        if !self.controller.is_changing_credentials() {
            *gate = None;
        }
    }

    fn stop(&self, operation: &'static str) -> SetupFuture<()> {
        let auth = self.clone();
        async move {
            // The change before this one may have opened it meanwhile.
            let mut gate = auth.gate.lock().await;
            auth.close_gate(&mut gate, operation).await?;
            drop(gate);
            let stopped = auth.link.ask("StopSessions", json!({})).answer().await;
            stopped
                .map(|_| ())
                .map_err(|refusal| refusal.setup(&auth.instance_id, "stopSessions"))
        }
        .boxed()
    }
}

impl ProviderAuthController for RemoteCursorAuth {
    fn credential_binding(&self) -> Option<CredentialBinding> {
        ProviderAuthController::credential_binding(&self.controller)
    }

    fn is_changing_credentials(&self) -> Option<BoxFuture<'static, bool>> {
        ProviderAuthController::is_changing_credentials(&self.controller)
    }

    fn is_logout_prompt(&self, text: &str, has_attachments: bool) -> bool {
        self.controller.is_logout_prompt(text, has_attachments)
    }

    fn stop_sessions(&self) -> Option<SetupFuture<()>> {
        Some(self.stop("start"))
    }

    fn start(&self, owner_session_id: String, options: ProviderAuthStartOptions) -> SetupFuture {
        let auth = self.clone();
        // To its end, so that a caller that goes away does not leave the gate closed.
        holding((), async move {
            // Held until the sign-in has begun, so that nothing opens the gate before it.
            let mut gate = auth.gate.lock().await;
            auth.close_gate(&mut gate, "start").await?;
            let started = auth
                .controller
                .start(&owner_session_id, options.stop_sessions)
                .await;
            drop(gate);
            tokio::spawn(async move { auth.open_gate().await });
            started
        })
        .boxed()
    }

    fn complete(
        &self,
        owner_session_id: String,
        flow_id: String,
        callback_url: String,
    ) -> SetupFuture {
        ProviderAuthController::complete(&self.controller, owner_session_id, flow_id, callback_url)
    }

    fn cancel(&self, owner_session_id: String, flow_id: String) -> SetupFuture {
        let auth = self.clone();
        async move {
            let cancelled = auth.controller.cancel(&owner_session_id, &flow_id).await?;
            // Before the answer, after which the user may start a session.
            auth.open_gate().await;
            Ok(cancelled)
        }
        .boxed()
    }

    fn logout(&self, _stop_sessions: SetupFuture<()>) -> SetupFuture {
        let auth = self.clone();
        holding((), async move {
            let mut gate = auth.gate.lock().await;
            auth.close_gate(&mut gate, "logout").await?;
            drop(gate);
            let stopping = auth.clone();
            let signed_out: SetupResult<ProviderAuthState> = auth
                .controller
                .logout(move || stopping.stop("logout"))
                .await;
            auth.open_gate().await;
            signed_out
        })
        .boxed()
    }

    fn subscribe(&self, owner_session_id: &str) -> BoxStream<'static, ProviderAuthState> {
        ProviderAuthController::subscribe(&self.controller, owner_session_id)
    }
}

async fn registration(
    payload: RegisterPayload,
    requests: mpsc::UnboundedSender<Value>,
) -> Result<Registration, Failure> {
    let unreadable = || Failure::Die(json!("The saved sign-in cannot be read here"));
    let directory = payload.secrets_directory;
    if directory.is_empty() {
        return Err(unreadable());
    }
    let secrets = tokio::task::spawn_blocking(move || ServerSecretStore::open(&directory))
        .await
        .map_err(|_| unreadable())?
        .map_err(|_| unreadable())?;
    let link = Link::new(requests);
    let cursor = make_cursor_auth(CursorAuthOptions {
        instance_id: payload.instance_id.clone(),
        display_name: payload.display_name,
        enabled: payload.enabled,
        // Only its presence counts here: it refuses a sign-in, and the key stays with Node.
        api_key: payload.api_key_configured.then(|| "configured".to_owned()),
        store: Arc::new(SavedSignIn {
            secrets: Arc::new(secrets),
            instance_id: payload.instance_id.clone(),
        }),
        credential_binding: None,
        on_changed: on_changed(Arc::clone(&link), payload.instance_id.clone()),
        login: Some(node_login(Arc::clone(&link))),
        log_warning: None,
    });
    let scope = ProviderAuthScope::make();
    let controller = cursor.controller.clone();
    scope.add_finalizer(async move { controller.close().await });
    Ok(Registration {
        id: payload.registration_id,
        instance_id: payload.instance_id.clone(),
        auth: Arc::new(RemoteCursorAuth {
            instance_id: payload.instance_id,
            controller: cursor.controller,
            link: Arc::clone(&link),
            gate: Gate::default(),
        }),
        link,
        controller: None,
        antigravity: None,
        chat_gpt: None,
        scope,
    })
}

fn register(sign_ins: &SignIns, payload: Value) -> ChunkStream {
    let payload: RegisterPayload = match decode(REGISTER, payload) {
        Ok(payload) => payload,
        Err(failure) => return failed(failure),
    };
    let sign_ins = sign_ins.clone();
    stream::once(async move {
        let (requests, asked) = mpsc::unbounded_channel();
        let _ = requests.send(json!({ "_tag": "Registered" }));
        match registration(payload, requests).await {
            Ok(registration) => sign_ins.enter(Arc::new(registration), asked),
            Err(failure) => failed(failure),
        }
    })
    .flatten()
    .boxed()
}

pub(super) fn internal_routes(router: Router, sign_ins: &SignIns) -> Router {
    let sign_ins = sign_ins.clone();
    router.stream(REGISTER, move |payload, _| register(&sign_ins, payload))
}

#[cfg(test)]
#[path = "cursor_tests.rs"]
mod tests;
