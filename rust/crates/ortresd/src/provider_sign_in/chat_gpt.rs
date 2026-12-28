//! The ChatGPT sign-ins of managed Codex, whose tokens this process renews and saves.
//!
//! A refresh token works once, so the two records of an instance have one user at a time. Node asks
//! here for an access token as long as its registration lives, and uses the records itself without
//! one. Both take the same lock and read the record under it, so an overlap costs no token.
//!
//! An access token goes to Node, whose sessions use it. A refresh token never does, and neither may
//! reach a log or the text of an error.

use std::sync::Arc;

use futures::future::FutureExt as _;
use futures::stream::{self, StreamExt as _};
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use ortres_provider::provider_core::server_provider_auth_flow::ProviderAuthScope;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{
    Gate, Link, Registration, RemoteSessionsAuth, SIGN_INS, SignIns, decode, failed, lock,
};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::methods::setup_failure;
use crate::provider::codex_chat_gpt_auth::address::{ChatGptAuth, make_codex_chat_gpt_auth_at};
use crate::provider::codex_chat_gpt_auth::{ChatGptAuthClient, CodexChatGptAuthOptions};
use crate::provider::codex_managed_token_broker::CodexChatGptAuthAccess;
use crate::provider_chatgpt_handoff_subscribe::live_client;

#[cfg(feature = "fake-openai")]
#[path = "fake_openai.rs"]
mod fake_openai;

#[cfg(all(feature = "fake-openai", not(debug_assertions)))]
compile_error!("fake-openai sends the tokens of users to another server: no release may have it");

const REGISTER: &str = "internal.providerAuth.registerChatGpt";
const PROFILE: &str = "internal.providerAuth.chatGptProfile";
const ACCESS: &str = "internal.providerAuth.chatGptAccess";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterPayload {
    registration_id: String,
    instance_id: String,
    /// Where Node keeps the records, and the server they belong to.
    secrets_directory: String,
    environment_id: String,
    default_return_url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectionPayload {
    registration_id: String,
    /// The connection a session was started with. It gets no token of another one.
    #[serde(default)]
    profile_key: Option<String>,
}

/// Where OpenAI's identity service is, when it is not the real one.
#[derive(Clone, Default)]
struct Endpoints {
    discovery_url: Option<String>,
    resource: Option<String>,
}

#[cfg(not(feature = "fake-openai"))]
fn endpoints() -> Result<Endpoints, Failure> {
    Ok(Endpoints::default())
}

#[cfg(feature = "fake-openai")]
fn endpoints() -> Result<Endpoints, Failure> {
    let origin = std::env::var(fake_openai::ORIGIN_ENV).ok();
    let discovery_url = origin.as_deref().and_then(fake_openai::discovery_url);
    let refused = || Failure::Die(json!("This build signs in only at a fake OpenAI"));
    Ok(Endpoints {
        discovery_url: Some(discovery_url.ok_or_else(refused)?),
        resource: None,
    })
}

fn register(sign_ins: &SignIns, payload: Value) -> ChunkStream {
    let Some(client) = live_client(std::env::var_os("NODE_EXTRA_CA_CERTS").as_deref()) else {
        return failed(Failure::Die(json!("Only Node trusts these certificates")));
    };
    match endpoints() {
        Ok(endpoints) => register_with(sign_ins, payload, client, endpoints),
        Err(failure) => failed(failure),
    }
}

fn register_with(
    sign_ins: &SignIns,
    payload: Value,
    client: ChatGptAuthClient,
    endpoints: Endpoints,
) -> ChunkStream {
    let payload: RegisterPayload = match decode(REGISTER, payload) {
        Ok(payload) => payload,
        Err(failure) => return failed(failure),
    };
    let sign_ins = sign_ins.clone();
    stream::once(async move {
        let (requests, asked) = mpsc::unbounded_channel();
        let _ = requests.send(json!({ "_tag": "Registered" }));
        match registration(payload, client, endpoints, requests).await {
            Ok(registration) => sign_ins.enter(Arc::new(registration), asked),
            Err(failure) => failed(failure),
        }
    })
    .flatten()
    .boxed()
}

async fn registration(
    payload: RegisterPayload,
    client: ChatGptAuthClient,
    endpoints: Endpoints,
    requests: mpsc::UnboundedSender<Value>,
) -> Result<Registration, Failure> {
    let unreadable = || Failure::Die(json!("The saved connections cannot be read here"));
    if payload.secrets_directory.is_empty() {
        return Err(unreadable());
    }
    let secrets = ServerSecretStore::open(&payload.secrets_directory).map_err(|_| unreadable())?;
    let options = CodexChatGptAuthOptions {
        instance_id: payload.instance_id.clone(),
        discovery_url: endpoints.discovery_url,
        resource: endpoints.resource,
        default_return_url: Some(payload.default_return_url),
        reconnect_profile: None,
        expected_profile_key: None,
    };
    let scope = ProviderAuthScope::make();
    let secrets = Arc::new(secrets);
    let environment_id = &payload.environment_id;
    let auth = make_codex_chat_gpt_auth_at(options, client, secrets, environment_id, &scope)
        .await
        .map_err(|error| setup_failure(&error))?;
    let link = Link::new(requests);
    Ok(Registration {
        id: payload.registration_id,
        instance_id: payload.instance_id.clone(),
        auth: Arc::new(RemoteSessionsAuth {
            instance_id: payload.instance_id,
            controller: auth.controller.clone(),
            chat_gpt: Some(auth.clone()),
            link: Arc::clone(&link),
            gate: Gate::default(),
        }),
        link,
        controller: Some(auth.controller.clone()),
        antigravity: None,
        chat_gpt: Some(auth),
        scope,
    })
}

/// Finds who keeps the ChatGPT connection of an instance, if anybody does. Ask it for each use:
/// Node registers an instance again when its settings change.
pub type ChatGptOwners = Arc<dyn Fn(&str) -> Option<ChatGptAuth> + Send + Sync>;

fn owners_among(sign_ins: &SignIns) -> ChatGptOwners {
    let sign_ins = sign_ins.clone();
    Arc::new(move |instance_id| {
        let table = lock(&sign_ins.instances.table);
        table.of_instance(instance_id)?.chat_gpt.clone()
    })
}

// ortresd runs no managed Codex yet.
#[allow(dead_code)]
pub fn chat_gpt_owners() -> ChatGptOwners {
    owners_among(&SIGN_INS)
}

/// What `CodexManagedTokenBroker` does for each request: the token of the connection the session
/// was started with, from whoever keeps it.
#[allow(dead_code)]
pub fn owned_chat_gpt_access(owners: ChatGptOwners) -> CodexChatGptAuthAccess {
    Arc::new(move |input| {
        let owner = owners(&input.instance_id);
        async move {
            let owner = owner.ok_or_else(|| "Nothing keeps this ChatGPT connection.".to_owned())?;
            let credentials = owner.access_for(input.expected_profile_key).await;
            let credentials = credentials.map_err(|error| error.detail)?;
            Ok(credentials.access_token)
        }
        .boxed()
    })
}

fn chat_gpt_of(sign_ins: &SignIns, registration_id: &str) -> Result<ChatGptAuth, Failure> {
    let registration = sign_ins.registration(registration_id)?;
    let auth = registration.chat_gpt.clone();
    auth.ok_or_else(|| Failure::Die(json!("This provider instance has no ChatGPT sign-in")))
}

/// Who is signed in, without a token.
async fn profile(sign_ins: &SignIns, payload: Value) -> Result<Value, Failure> {
    let payload: ConnectionPayload = decode(PROFILE, payload)?;
    let auth = chat_gpt_of(sign_ins, &payload.registration_id)?;
    let saved = auth.read().await.map_err(|error| setup_failure(&error))?;
    Ok(saved.map_or(Value::Null, |saved| {
        json!({
            "clientId": saved.client_id,
            "email": saved.email,
            "scopes": saved.scopes,
            "profileKey": auth.profile_key(&saved),
        })
    }))
}

async fn access(sign_ins: &SignIns, payload: Value) -> Result<Value, Failure> {
    let payload: ConnectionPayload = decode(ACCESS, payload)?;
    let auth = chat_gpt_of(sign_ins, &payload.registration_id)?;
    let credentials = match payload.profile_key {
        Some(profile_key) => auth.access_for(profile_key).await,
        None => auth.access().await,
    };
    let credentials = credentials.map_err(|error| setup_failure(&error))?;
    Ok(json!({
        "accessToken": credentials.access_token,
        "profileKey": auth.profile_key(&credentials),
    }))
}

pub(super) fn internal_routes(router: Router, sign_ins: &SignIns) -> Router {
    let (registering, reading, accessing) = (sign_ins.clone(), sign_ins.clone(), sign_ins.clone());
    router
        .stream(REGISTER, move |payload, _| register(&registering, payload))
        .unary(PROFILE, move |payload, _| {
            let sign_ins = reading.clone();
            async move { profile(&sign_ins, payload).await }.boxed()
        })
        .unary(ACCESS, move |payload, _| {
            let sign_ins = accessing.clone();
            async move { access(&sign_ins, payload).await }.boxed()
        })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "chat_gpt_tests.rs"]
mod tests;
