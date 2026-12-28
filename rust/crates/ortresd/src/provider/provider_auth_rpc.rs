#![allow(dead_code)]

//! `provider.auth.*`, `provider.chatgpt.import-profile` and `provider.chatgpt.reconnect-profile` of
//! `apps/server/src/ws.ts`, over `ProviderAuthService`. Payloads can hold passwords, redirect
//! addresses and tokens: never log one.
//!
//! A `read_*` function answers `None` for a payload Node refuses, or one it would read differently.

use std::collections::BTreeMap;

use futures::{Stream, StreamExt};
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use ortres_protocol::server::ChunkStream;
use ortres_provider::provider_core::server_provider_auth_flow::{
    ProviderAuthBrowserAction, ProviderAuthMethod, ProviderAuthRespondInput, ProviderAuthResponse,
    ProviderAuthState, ProviderAuthTerminalSize, ProviderSetupError,
};
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::codex_chat_gpt_auth::address::decode_reconnect_profile;
use super::codex_chat_gpt_auth::{
    ChatGptTransferredProfile, SIGN_IN_TEXT_MAX_LENGTH, decode_credentials_object,
};
use super::codex_managed_token_broker::is_provider_instance_id;
use super::provider_auth_service::{
    ProviderAuthCompleteInput, ProviderAuthService, ProviderAuthStartInput,
};
use crate::mcp_apps::mcp_app_rpc::is_sign_in_url;
use crate::methods::{HandBack, hand_back_because, setup_failure};
use crate::settings_plain::utf16_len;

/// `SetupOperationId`.
const OPERATION_ID_MAX_LENGTH: usize = 128;
/// `ProviderAuthCompleteInput.callbackUrl`.
const CALLBACK_URL_MAX_LENGTH: usize = 16_384;
/// A terminal `ProviderAuthResponse.data`.
const TERMINAL_DATA_MAX_LENGTH: usize = 4_096;
/// A credential in `ProviderAuthResponse.values`.
const CREDENTIAL_MAX_LENGTH: usize = 16_384;
const CREDENTIALS_MAX: usize = 16;

/// `TrimmedNonEmptyString`, no longer than `max` UTF-16 code units.
fn trimmed(value: &Value, max: usize) -> Option<String> {
    let text = js_trim(value.as_str()?);
    (!text.is_empty() && utf16_len(text) <= max).then(|| text.to_owned())
}

/// `ProviderInstanceId`.
fn instance_id(payload: &Value) -> Option<String> {
    let id = js_trim(payload.get("instanceId")?.as_str()?);
    is_provider_instance_id(id).then(|| id.to_owned())
}

fn operation_id(payload: &Value, key: &str) -> Option<String> {
    trimmed(payload.get(key)?, OPERATION_ID_MAX_LENGTH)
}

/// `ProviderSetupInput`, of `provider.auth.logout` and `provider.auth.subscribe`.
pub fn read_instance(payload: &Value) -> Option<String> {
    instance_id(payload)
}

/// `ProviderAuthStartInput`.
pub fn read_start(payload: &Value) -> Option<ProviderAuthStartInput> {
    let method_id = match payload.get("methodId") {
        None => None,
        Some(_) => Some(operation_id(payload, "methodId")?),
    };
    let return_url = match payload.get("returnUrl") {
        None => None,
        Some(value) => Some(value.as_str()?.to_owned()),
    };
    let callback_mode = match payload.get("callbackMode") {
        None => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|mode| matches!(*mode, "server" | "client"))?
                .to_owned(),
        ),
    };
    Some(ProviderAuthStartInput {
        instance_id: instance_id(payload)?,
        method_id,
        return_url,
        callback_mode,
    })
}

/// `ProviderAuthCompleteInput`.
pub fn read_complete(payload: &Value) -> Option<ProviderAuthCompleteInput> {
    Some(ProviderAuthCompleteInput {
        instance_id: instance_id(payload)?,
        flow_id: operation_id(payload, "flowId")?,
        callback_url: trimmed(payload.get("callbackUrl")?, CALLBACK_URL_MAX_LENGTH)?,
    })
}

/// `ProviderAuthCancelInput`, as `(instanceId, flowId)`.
pub fn read_cancel(payload: &Value) -> Option<(String, String)> {
    Some((instance_id(payload)?, operation_id(payload, "flowId")?))
}

/// `ProviderAuthRemoveMethodInput`, as `(instanceId, methodId)`.
pub fn read_remove_method(payload: &Value) -> Option<(String, String)> {
    Some((instance_id(payload)?, operation_id(payload, "methodId")?))
}

fn whole_between(value: &Value, max: u16) -> Option<u16> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number >= 1.0 && number <= f64::from(max)).then_some(number as u16)
}

/// `ProviderAuthResponse`.
fn read_response(response: &Value) -> Option<ProviderAuthResponse> {
    match response.get("type")?.as_str()? {
        "browser" => {
            let action = match response.get("action")?.as_str()? {
                "accept" => ProviderAuthBrowserAction::Accept,
                "decline" => ProviderAuthBrowserAction::Decline,
                _ => return None,
            };
            Some(ProviderAuthResponse::Browser { action })
        }
        "terminal" => {
            let data = response.get("data")?.as_str()?;
            if utf16_len(data) > TERMINAL_DATA_MAX_LENGTH {
                return None;
            }
            let binary = match response.get("binary") {
                None => None,
                Some(value) => Some(value.as_bool()?),
            };
            let size = match response.get("size") {
                None => None,
                Some(size) => Some(ProviderAuthTerminalSize {
                    cols: whole_between(size.get("cols")?, 500)?,
                    rows: whole_between(size.get("rows")?, 200)?,
                }),
            };
            Some(ProviderAuthResponse::Terminal {
                data: data.to_owned(),
                binary,
                size,
            })
        }
        "credentials" => {
            let fields = response.get("values")?.as_object()?;
            if fields.len() > CREDENTIALS_MAX {
                return None;
            }
            let mut values = BTreeMap::new();
            for (name, value) in fields {
                // A name Node would trim could collide with another, so Node reads it.
                if name.is_empty()
                    || js_trim(name) != name
                    || utf16_len(name) > OPERATION_ID_MAX_LENGTH
                {
                    return None;
                }
                let value = value.as_str()?;
                if utf16_len(value) > CREDENTIAL_MAX_LENGTH {
                    return None;
                }
                values.insert(name.clone(), value.to_owned());
            }
            Some(ProviderAuthResponse::Credentials { values })
        }
        _ => None,
    }
}

/// `ProviderAuthRespondInput`.
pub fn read_respond(payload: &Value) -> Option<ProviderAuthRespondInput> {
    Some(ProviderAuthRespondInput {
        instance_id: instance_id(payload)?,
        flow_id: operation_id(payload, "flowId")?,
        interaction_id: operation_id(payload, "interactionId")?,
        response: read_response(payload.get("response")?)?,
    })
}

/// `ChatGptReconnectProfileInput`, as `(instanceId, methodId)`; `methodId` is not trimmed.
pub fn read_reconnect_profile(payload: &Value) -> Option<(String, String)> {
    let method_id = payload.get("methodId")?.as_str()?;
    Some((instance_id(payload)?, method_id.to_owned()))
}

/// `ChatGptImportProfileInput`, as `(instanceId, profile)`.
pub fn read_import_profile(payload: &Value) -> Option<(String, ChatGptTransferredProfile)> {
    let profile = payload.get("profile")?;
    let registration = decode_reconnect_profile(profile.get("registration")?).ok()?;
    let credentials = decode_credentials_object(profile.get("credentials")?.as_object()?).ok()?;
    let fits = |text: &str| utf16_len(text) <= SIGN_IN_TEXT_MAX_LENGTH;
    let required = |text: &str| !text.is_empty() && fits(text);
    let is_complete = required(&credentials.access_token)
        && credentials.refresh_token.as_deref().is_none_or(fits)
        && credentials.id_token.as_deref().is_some_and(required)
        && credentials.issuer.is_some();
    if !is_complete {
        return None;
    }
    let profile = ChatGptTransferredProfile {
        registration,
        credentials,
    };
    Some((instance_id(payload)?, profile))
}

fn method(method: &ProviderAuthMethod) -> Value {
    let mut encoded = Map::new();
    encoded.insert("id".to_owned(), json!(js_trim(&method.id)));
    if let Some(email) = &method.account_email {
        encoded.insert("accountEmail".to_owned(), json!(js_trim(email)));
    }
    if let Some(can_remove) = method.can_remove {
        encoded.insert("canRemove".to_owned(), json!(can_remove));
    }
    encoded.insert("name".to_owned(), json!(js_trim(&method.name)));
    encoded.insert("description".to_owned(), json!(method.description));
    encoded.insert("type".to_owned(), json!(method.method_type));
    Value::Object(encoded)
}

/// `ProviderAuthState` as Node encodes it: the keys in the order of the contract.
pub fn auth_state_value(state: &ProviderAuthState) -> Value {
    let mut encoded = Map::new();
    encoded.insert("instanceId".to_owned(), json!(state.instance_id));
    encoded.insert("phase".to_owned(), json!(state.phase));
    encoded.insert("flowId".to_owned(), json!(state.flow_id));
    encoded.insert(
        "authorizationUrl".to_owned(),
        json!(state.authorization_url),
    );
    encoded.insert("expiresAt".to_owned(), json!(state.expires_at));
    encoded.insert("message".to_owned(), json!(state.message));
    if let Some(methods) = &state.methods {
        let methods: Vec<Value> = methods.iter().map(method).collect();
        encoded.insert("methods".to_owned(), Value::Array(methods));
    }
    encoded.insert("interaction".to_owned(), json!(state.interaction));
    encoded.insert("credentialOwner".to_owned(), json!(state.credential_owner));
    Value::Object(encoded)
}

/// `SignInUrl` is checked when Node encodes a state: the client opens these addresses.
fn encoded_state(state: &ProviderAuthState) -> Result<Value, Failure> {
    let encoded = auth_state_value(state);
    let urls = [&encoded["authorizationUrl"], &encoded["interaction"]["url"]];
    if urls
        .iter()
        .any(|url| url.as_str().is_some_and(|url| !is_sign_in_url(url)))
    {
        return Err(Failure::Die(error_defect(
            "SchemaError",
            "The sign-in state holds an address that is not a sign-in address.",
        )));
    }
    Ok(encoded)
}

fn answer(result: Result<ProviderAuthState, ProviderSetupError>) -> Result<Value, Failure> {
    match result {
        Ok(state) => encoded_state(&state),
        Err(error) => Err(setup_failure(&error)),
    }
}

/// `provider.auth.start`.
pub async fn start(
    service: &ProviderAuthService,
    input: ProviderAuthStartInput,
    session_id: &str,
) -> Result<Value, Failure> {
    answer(service.start(input, session_id).await)
}

/// `provider.auth.respond`.
pub async fn respond(
    service: &ProviderAuthService,
    input: ProviderAuthRespondInput,
    session_id: &str,
) -> Result<Value, Failure> {
    answer(service.respond(input, session_id).await)
}

/// `provider.auth.complete`.
pub async fn complete(
    service: &ProviderAuthService,
    input: ProviderAuthCompleteInput,
    session_id: &str,
) -> Result<Value, Failure> {
    answer(service.complete(input, session_id).await)
}

/// `provider.auth.cancel`.
pub async fn cancel(
    service: &ProviderAuthService,
    (instance_id, flow_id): (String, String),
    session_id: &str,
) -> Result<Value, Failure> {
    answer(service.cancel(&instance_id, &flow_id, session_id).await)
}

/// `provider.auth.removeMethod`.
pub async fn remove_method(
    service: &ProviderAuthService,
    (instance_id, method_id): (String, String),
) -> Result<Value, Failure> {
    answer(service.remove_method(&instance_id, &method_id).await)
}

/// `provider.auth.logout`.
pub async fn logout(service: &ProviderAuthService, instance_id: String) -> Result<Value, Failure> {
    answer(service.logout(&instance_id).await)
}

/// The states of a sign-in, as the client of `provider.auth.subscribe` gets them.
pub fn encode_states(
    states: impl Stream<Item = Result<ProviderAuthState, ProviderSetupError>> + Send + 'static,
) -> ChunkStream {
    states
        .map(|state| answer(state).map(|state| vec![state]))
        .boxed()
}

/// `provider.auth.subscribe`. It ends, and lets go of the controller, when it is dropped.
pub fn subscribe(
    service: &ProviderAuthService,
    instance_id: &str,
    session_id: &str,
) -> ChunkStream {
    encode_states(service.subscribe(instance_id, session_id))
}

/// `provider.chatgpt.reconnect-profile`.
pub async fn reconnect_profile(
    service: &ProviderAuthService,
    (instance_id, method_id): (String, String),
) -> Result<Value, Failure> {
    let profile = service
        .reconnect_profile(&instance_id, &method_id)
        .await
        .map_err(|error| setup_failure(&error))?;
    serde_json::to_value(profile).map_err(|_| hand_back_because(HandBack::Unsupported))
}

/// `provider.chatgpt.import-profile`.
pub async fn import_profile(
    service: &ProviderAuthService,
    (instance_id, profile): (String, ChatGptTransferredProfile),
) -> Result<Value, Failure> {
    answer(service.import_profile(&instance_id, profile).await)
}

#[cfg(test)]
#[path = "provider_auth_rpc_tests.rs"]
mod tests;
