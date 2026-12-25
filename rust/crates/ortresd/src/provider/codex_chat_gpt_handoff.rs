#![allow(dead_code)]

//! Port of `apps/server/src/provider/CodexChatGptHandoff.ts`: this machine signs in to ChatGPT
//! for another environment and hands the connection over without saving it.

use futures::stream::BoxStream;
use futures::{Stream, StreamExt as _};
use ortres_provider::provider_core::server_provider_auth_flow::{
    ProviderAuthStartOptions, ProviderAuthState, ProviderSetupError,
};
use serde::Serialize;

use crate::environment::server_environment::ServerEnvironmentIdentity;
use crate::provider::codex_chat_gpt_auth::address::{
    ChatGptAuth, ChatGptAuthClient, make_codex_chat_gpt_handoff_auth,
};
use crate::provider::codex_chat_gpt_auth::{
    ChatGptReconnectProfile, ChatGptTransferredProfile, CodexChatGptAuthOptions,
};
use crate::provider::drivers::codex_managed_provider::Scoped;

/// `ChatGptHandoffInput`. The profile can hold an ID token, so it has no `Debug`.
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatGptHandoffInput {
    pub instance_id: String,
    pub environment_id: String,
    pub attempt_id: String,
    pub return_url: String,
    pub profile: Option<ChatGptReconnectProfile>,
}

/// `ChatGptHandoffState`. The finished one holds tokens, so it has no `Debug`.
#[derive(Clone, PartialEq, Serialize)]
#[serde(tag = "phase", rename_all = "camelCase")]
pub enum ChatGptHandoffState {
    Auth { state: ProviderAuthState },
    Finished { profile: ChatGptTransferredProfile },
}

/// `endpoints`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatGptHandoffEndpoints {
    pub discovery_url: String,
    pub resource: String,
}

struct Handoff {
    auth: ChatGptAuth,
    states: BoxStream<'static, ProviderAuthState>,
    /// Ends the sign-in when the subscriber goes away; its tokens go with `auth`.
    scope: Scoped,
}

impl Handoff {
    async fn start(
        input: ChatGptHandoffInput,
        owner: String,
        endpoints: Option<ChatGptHandoffEndpoints>,
        client: ChatGptAuthClient,
        environment: ServerEnvironmentIdentity,
    ) -> Result<Self, ProviderSetupError> {
        let scope = Scoped::make();
        let (discovery_url, resource) = match endpoints {
            Some(endpoints) => (Some(endpoints.discovery_url), Some(endpoints.resource)),
            None => (None, None),
        };
        let auth = make_codex_chat_gpt_handoff_auth(
            CodexChatGptAuthOptions {
                instance_id: input.instance_id,
                discovery_url,
                resource,
                default_return_url: Some(input.return_url.clone()),
                reconnect_profile: input.profile,
                expected_profile_key: None,
            },
            client,
            &environment,
            &input.environment_id,
            &scope.0,
        )
        .await?;
        let options = ProviderAuthStartOptions {
            stop_sessions: None,
            method_id: Some("chatgpt".to_owned()),
            return_url: Some(input.return_url),
            callback_mode: Some("server".to_owned()),
        };
        auth.controller.start(&owner, options).await?;
        Ok(Self {
            states: auth.controller.subscribe(&owner).boxed(),
            auth,
            scope,
        })
    }
}

async fn handoff_state(
    auth: &ChatGptAuth,
    state: ProviderAuthState,
) -> Result<ChatGptHandoffState, ProviderSetupError> {
    if state.phase != "succeeded" {
        return Ok(ChatGptHandoffState::Auth { state });
    }
    let profile = auth.export_profile().await?;
    Ok(ChatGptHandoffState::Finished { profile })
}

enum Step<Starting> {
    Start(Starting),
    Run(Handoff),
    Close(Handoff),
    End,
}

/// `subscribeChatGptHandoff`. The sign-in starts with the first poll and ends with the stream.
/// `environment` is this server; the sign-in itself is for `input.environment_id`.
pub fn subscribe_chat_gpt_handoff(
    input: ChatGptHandoffInput,
    owner: String,
    endpoints: Option<ChatGptHandoffEndpoints>,
    client: ChatGptAuthClient,
    environment: ServerEnvironmentIdentity,
) -> impl Stream<Item = Result<ChatGptHandoffState, ProviderSetupError>> + Send + 'static {
    let start = Handoff::start(input, owner, endpoints, client, environment);
    futures::stream::unfold(Step::Start(start), |step| async move {
        let mut handoff = match step {
            Step::Start(start) => match start.await {
                Ok(handoff) => handoff,
                Err(error) => return Some((Err(error), Step::End)),
            },
            Step::Run(handoff) => handoff,
            Step::Close(handoff) => {
                handoff.scope.0.close().await;
                return None;
            }
            Step::End => return None,
        };
        let state = handoff.states.next().await?;
        let is_last = matches!(state.phase.as_str(), "succeeded" | "failed" | "cancelled");
        let item = handoff_state(&handoff.auth, state).await;
        let next = if is_last || item.is_err() {
            Step::Close(handoff)
        } else {
            Step::Run(handoff)
        };
        Some((item, next))
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "codex_chat_gpt_handoff_tests.rs"]
mod tests;
