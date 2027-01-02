#![allow(dead_code)]

//! `secrets.answerRequest` of `apps/server/src/ws.ts`, over `SecretRequests`. The payload holds a
//! user's secret: never log it or put it in an error.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};

use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::secret_requests::{
    SecretRequestAnswer, SecretRequestAnswerInput, SecretRequestError, SecretRequests,
};
use crate::auth_server_secret_store::SecretStoreError;
use crate::mcp_apps::mcp_app_rpc::cause_defect;
use crate::nested_defect::caused_by;
use crate::server_secret_resolver::SecretReference;
use crate::server_settings_codec::schema::is_slug;
use crate::settings_plain::utf16_len;

/// `SecretProviderSlug`.
const PROVIDER_MAX_LENGTH: usize = 64;
/// `SecretReferencePath`.
const REFERENCE_MAX_LENGTH: usize = 1024;

/// `SecretRequests.answer`.
pub trait SecretRequestAnswering {
    fn answer(
        &self,
        input: SecretRequestAnswerInput,
    ) -> impl Future<Output = Result<(), SecretRequestError>>;
}

impl SecretRequestAnswering for SecretRequests {
    fn answer(
        &self,
        input: SecretRequestAnswerInput,
    ) -> impl Future<Output = Result<(), SecretRequestError>> {
        SecretRequests::answer(self, input)
    }
}

/// `TrimmedNonEmptyString`.
fn trimmed(value: &Value) -> Option<String> {
    let text = js_trim(value.as_str()?);
    (!text.is_empty()).then(|| text.to_owned())
}

/// `SecretReference`.
pub(super) fn read_reference(reference: &Value) -> Option<SecretReference> {
    let provider = trimmed(reference.get("provider")?)?;
    if !is_slug(&provider, PROVIDER_MAX_LENGTH, |first| {
        first.is_ascii_alphanumeric()
    }) {
        return None;
    }
    let reference = trimmed(reference.get("reference")?)?;
    if utf16_len(&reference) > REFERENCE_MAX_LENGTH || reference.contains(['\r', '\n']) {
        return None;
    }
    Some(SecretReference {
        provider,
        reference,
    })
}

/// The two `save` members of the union, tried in the order of the contract.
fn read_save(answer: &Value) -> Option<SecretRequestAnswer> {
    if let Some(secret) = answer.get("secret").and_then(trimmed) {
        return Some(SecretRequestAnswer::Secret(secret));
    }
    let values: HashMap<String, String> = answer
        .get("values")?
        .as_object()?
        .iter()
        .map(|(name, value)| Some((name.clone(), trimmed(value)?)))
        .collect::<Option<_>>()?;
    Some(SecretRequestAnswer::Values(values))
}

/// `SecretRequestAnswerInput`. `None` is a payload Node refuses.
pub fn read_answer(payload: &Value) -> Option<SecretRequestAnswerInput> {
    let answer = payload.get("answer")?;
    let answer = match answer.get("type")?.as_str()? {
        "save" => read_save(answer)?,
        "decline" => SecretRequestAnswer::Decline,
        "reference" => SecretRequestAnswer::Reference(read_reference(answer.get("reference")?)?),
        _ => return None,
    };
    Some(SecretRequestAnswerInput {
        thread_id: trimmed(payload.get("threadId")?)?,
        turn_item_id: trimmed(payload.get("turnItemId")?)?,
        answer,
    })
}

/// `requiredScopesForRpcCall` of `RpcAuthorization.ts`: a reference answer has the server read a
/// secret the caller names, so it needs both. The type of the answer decides, not its shape.
pub fn required_scopes(input: &SecretRequestAnswerInput) -> &'static [&'static str] {
    match input.answer {
        SecretRequestAnswer::Reference(_) => &["orchestration:operate", "providers:manage"],
        _ => &["orchestration:operate"],
    }
}

/// The `cause` as `Schema.Defect` encodes it, with what caused it in turn.
fn encoded_cause(cause: &(dyn std::error::Error + 'static)) -> Value {
    let Some(store) = cause.downcast_ref::<SecretStoreError>() else {
        return cause_defect(cause);
    };
    match store.cause() {
        Some(inner) => caused_by(
            store.tag(),
            &store.message(),
            error_defect("PlatformError", inner),
        ),
        None => error_defect(store.tag(), &store.message()),
    }
}

/// `SecretRequestError`, the keys in the order of the contract.
fn secret_request_failure(error: &SecretRequestError) -> Failure {
    let mut encoded = Map::new();
    encoded.insert("_tag".to_owned(), json!("SecretRequestError"));
    encoded.insert("reason".to_owned(), json!(error.reason.as_str()));
    if let Some(provider) = &error.provider {
        encoded.insert("provider".to_owned(), json!(provider));
    }
    if let Some(cause) = error.cause.as_deref() {
        encoded.insert("cause".to_owned(), encoded_cause(cause));
    }
    Failure::Fail(Value::Object(encoded))
}

/// `SecretStorePastedInput`.
#[derive(Debug, Clone)]
pub struct StorePastedInput {
    pub thread_id: String,
    pub value: String,
}

pub fn read_store_pasted(payload: &Value) -> Option<StorePastedInput> {
    let thread_id = trimmed(payload.get("threadId")?)?;
    let value = js_trim(payload.get("value")?.as_str()?);
    if value.is_empty() || utf16_len(value) > 4096 {
        return None;
    }
    Some(StorePastedInput {
        thread_id,
        value: value.to_owned(),
    })
}

/// `secrets.storePasted`: writes a pasted key to a private file under a fresh request key.
pub fn store_pasted(requests: &SecretRequests, input: StorePastedInput) -> Result<Value, Failure> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let key = format!(
        "composer-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let file = requests
        .save_pasted(super::secret_requests::SavePastedInput {
            thread_id: &input.thread_id,
            request_namespace: "composer",
            request_key: &key,
            value: &input.value,
        })
        .map_err(|error| secret_request_failure(&error))?;
    Ok(json!({ "file": file.to_string_lossy() }))
}

/// `secrets.answerRequest`.
pub async fn answer_request<S: SecretRequestAnswering>(
    requests: &S,
    input: SecretRequestAnswerInput,
) -> Result<Value, Failure> {
    match requests.answer(input).await {
        Ok(()) => Ok(Value::Null),
        Err(error) => Err(secret_request_failure(&error)),
    }
}

#[cfg(test)]
#[path = "secret_request_rpc_tests.rs"]
mod tests;
