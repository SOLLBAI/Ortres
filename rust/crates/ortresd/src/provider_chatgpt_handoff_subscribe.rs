//! `WS_METHODS.chatGptHandoffSubscribe` of `apps/server/src/ws.ts`: this machine signs in to
//! ChatGPT for another environment. The request can hold an ID token and the last reply holds the
//! account's tokens: never log a payload.

use std::ffi::OsStr;

use futures::{StreamExt as _, stream};
use ortres_protocol::Failure;
use ortres_protocol::server::ChunkStream;
use serde_json::{Value, json};

use crate::methods::{HandBack, hand_back_because, is_untrimmed, setup_failure};
use crate::provider::codex_chat_gpt_auth::address::{decode_reconnect_profile, is_client_id};
use crate::provider::codex_chat_gpt_auth::{
    ChatGptAuthClient, ChatGptReconnectProfile, SIGN_IN_TEXT_MAX_LENGTH,
};
use crate::provider::codex_chat_gpt_handoff::{
    ChatGptHandoffEndpoints, ChatGptHandoffInput, ChatGptHandoffState, subscribe_chat_gpt_handoff,
};
use crate::provider::codex_managed_token_broker::is_provider_instance_id;
use crate::settings_plain::utf16_len;

const ATTEMPT_ID_MAX_LENGTH: usize = 128;
const RETURN_URL_MAX_LENGTH: usize = 4_096;
/// Node names the client's session here. Nothing else can reach this sign-in: each request has a
/// controller of its own.
const OWNER: &str = "client";

/// `ChatGptHandoffInput`; `None` for anything it would reject, or change on the way in or out.
fn decode_input(payload: &Value) -> Option<ChatGptHandoffInput> {
    let text = |key: &str| payload.get(key)?.as_str();
    let up_to = |key: &str, length: usize| text(key).filter(|text| utf16_len(text) <= length);
    let instance_id = text("instanceId").filter(|id| is_provider_instance_id(id))?;
    let environment_id = text("environmentId").filter(|id| is_kept(id))?;
    let attempt_id = up_to("attemptId", ATTEMPT_ID_MAX_LENGTH)?;
    let return_url = up_to("returnUrl", RETURN_URL_MAX_LENGTH)?;
    let profile = match payload.get("profile")? {
        Value::Null => None,
        profile => {
            let profile = decode_reconnect_profile(profile).ok()?;
            Some(names_are_kept(&profile).then_some(profile)?)
        }
    };
    Some(ChatGptHandoffInput {
        instance_id: instance_id.to_owned(),
        environment_id: environment_id.to_owned(),
        attempt_id: attempt_id.to_owned(),
        return_url: return_url.to_owned(),
        profile,
    })
}

/// Whether `TrimmedNonEmptyString` takes this text as it is.
fn is_kept(text: &str) -> bool {
    !text.is_empty() && is_untrimmed(text)
}

/// The names of the sign-in methods show these two, and Node trims those names.
fn names_are_kept(profile: &ChatGptReconnectProfile) -> bool {
    let email = profile.email.as_ref().and_then(Option::as_deref);
    email.is_none_or(is_kept) && profile.connection_label.as_deref().is_none_or(is_kept)
}

/// Whether this process answers this payload; Node answers the others.
pub fn is_valid_input(payload: &Value) -> bool {
    decode_input(payload).is_some()
}

/// What the contract's encoder lets through. Node ends the stream instead of sending an address or
/// a token that is longer.
fn fits_contract(state: &ChatGptHandoffState) -> bool {
    let fits = |text: &str| utf16_len(text) <= SIGN_IN_TEXT_MAX_LENGTH;
    match state {
        ChatGptHandoffState::Auth { state } => state.authorization_url.as_deref().is_none_or(fits),
        ChatGptHandoffState::Finished { profile } => {
            let credentials = &profile.credentials;
            is_client_id(&profile.registration.client_id)
                && fits(&credentials.access_token)
                && credentials.refresh_token.as_deref().is_none_or(fits)
                && credentials.id_token.as_deref().is_none_or(fits)
        }
    }
}

fn reply(state: &ChatGptHandoffState) -> Result<Vec<Value>, Failure> {
    let value = fits_contract(state).then(|| serde_json::to_value(state));
    match value {
        Some(Ok(value)) => Ok(vec![value]),
        // Node's text goes on with the value that did not fit.
        _ => Err(Failure::Die(json!(
            "Failed to encode response for RPC \"provider.chatgpt.handoff.subscribe\""
        ))),
    }
}

/// `None` when Node was told of more certificates. OpenSSL accepts some that rustls does not, so
/// Node reaches OpenAI then.
pub fn live_client(extra_certificates: Option<&OsStr>) -> Option<ChatGptAuthClient> {
    extra_certificates
        .is_none_or(OsStr::is_empty)
        .then(ChatGptAuthClient::live)
}

fn hand_over(reason: HandBack) -> ChunkStream {
    stream::once(async move { Err(hand_back_because(reason)) }).boxed()
}

/// `is_alone`: whether there is no Node to hand over to.
pub fn subscribe(payload: &Value, is_alone: bool) -> ChunkStream {
    let extra = std::env::var_os("NODE_EXTRA_CA_CERTS").filter(|_| !is_alone);
    match live_client(extra.as_deref()) {
        Some(client) => answer(payload, None, client),
        None => hand_over(HandBack::Unsupported),
    }
}

fn answer(
    payload: &Value,
    endpoints: Option<ChatGptHandoffEndpoints>,
    client: ChatGptAuthClient,
) -> ChunkStream {
    let Some(input) = decode_input(payload) else {
        return hand_over(HandBack::Gate);
    };
    subscribe_chat_gpt_handoff(input, OWNER.to_owned(), endpoints, client)
        .map(|state| match state {
            Ok(state) => reply(&state),
            Err(error) => Err(setup_failure(&error)),
        })
        .boxed()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "provider_chatgpt_handoff_subscribe_tests.rs"]
mod tests;
