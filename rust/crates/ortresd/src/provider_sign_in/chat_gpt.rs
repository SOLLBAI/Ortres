//! The ChatGPT sign-ins of managed Codex, whose tokens this process renews and saves.
//!
//! A refresh token never reaches a log or the text of an error, and neither does an access token.

use std::sync::Arc;

use futures::future::FutureExt as _;
use ortres_protocol::Failure;
use ortres_provider::provider_core::server_provider_auth_flow::{
    ProviderAuthScope, ProviderSetupError,
};

use crate::auth_server_secret_store::ServerSecretStore;
use crate::provider::codex_chat_gpt_auth::address::{ChatGptAuth, make_codex_chat_gpt_auth_at};
use crate::provider::codex_chat_gpt_auth::{ChatGptAuthClient, CodexChatGptAuthOptions};
use crate::provider::codex_managed_token_broker::CodexChatGptAuthAccess;

#[cfg(feature = "fake-openai")]
#[path = "fake_openai.rs"]
mod fake_openai;

#[cfg(all(feature = "fake-openai", not(debug_assertions)))]
compile_error!("fake-openai sends the tokens of users to another server: no release may have it");

/// Where OpenAI's identity service is, when it is not the real one.
#[derive(Clone, Default)]
pub(super) struct Endpoints {
    pub(super) discovery_url: Option<String>,
    pub(super) resource: Option<String>,
}

#[cfg(not(feature = "fake-openai"))]
pub(super) fn endpoints() -> Result<Endpoints, Failure> {
    Ok(Endpoints::default())
}

#[cfg(feature = "fake-openai")]
pub(super) fn endpoints() -> Result<Endpoints, Failure> {
    let origin = std::env::var(fake_openai::ORIGIN_ENV).ok();
    let discovery_url = origin.as_deref().and_then(fake_openai::discovery_url);
    let refused = || Failure::Die("This build signs in only at a fake OpenAI".into());
    Ok(Endpoints {
        discovery_url: Some(discovery_url.ok_or_else(refused)?),
        resource: None,
    })
}

/// Whose connection it is, and the records and the server it belongs to.
pub(super) struct Kept<'a> {
    pub(super) instance_id: &'a str,
    pub(super) secrets: Arc<ServerSecretStore>,
    pub(super) environment_id: &'a str,
    pub(super) return_url: String,
}

/// Closing `scope` ends a running sign-in.
pub(super) async fn keep(
    kept: Kept<'_>,
    client: ChatGptAuthClient,
    endpoints: Endpoints,
    scope: &ProviderAuthScope,
) -> Result<ChatGptAuth, ProviderSetupError> {
    let options = CodexChatGptAuthOptions {
        instance_id: kept.instance_id.to_owned(),
        discovery_url: endpoints.discovery_url,
        resource: endpoints.resource,
        default_return_url: Some(kept.return_url),
        reconnect_profile: None,
        expected_profile_key: None,
    };
    make_codex_chat_gpt_auth_at(options, client, kept.secrets, kept.environment_id, scope).await
}

/// Finds who keeps the ChatGPT connection of an instance, if anybody does. Ask it for each use:
/// an instance is made again when its settings change.
pub type ChatGptOwners = Arc<dyn Fn(&str) -> Option<ChatGptAuth> + Send + Sync>;

/// What `CodexManagedTokenBroker` does for each request: the token of the connection the session
/// was started with, from whoever keeps it.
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
