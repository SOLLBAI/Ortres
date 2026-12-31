//! `server.refreshInferenceServers` and `server.checkInferenceModelImages`, as
//! apps/server/src/ws.ts answers them, and Node's `internal.inference.*`.

use std::sync::Arc;

use ortres_protocol::Failure;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::{INFERENCE, InferenceHost};
use crate::inference::inference_image_checks::InferenceImageCheckInput;
use crate::server_settings_codec::schema::is_slug;

pub const REFRESH: &str = "server.refreshInferenceServers";
pub const CHECK_IMAGES: &str = "server.checkInferenceModelImages";
/// Each method and its scope.
pub const UNARY: [(&str, &str); 2] = [
    (REFRESH, "orchestration:read"),
    (CHECK_IMAGES, "settings:write"),
];

/// `InferenceServerId`.
fn server_id(value: &Value) -> Option<String> {
    let id = js_trim(value.as_str()?);
    is_slug(id, 64, |c| c.is_ascii_alphabetic()).then(|| id.to_owned())
}

/// The `id` of a refresh; the outer `None` is a payload its schema refuses.
fn refresh_input(payload: &Value) -> Option<Option<String>> {
    match payload.as_object()?.get("id") {
        None => Some(None),
        Some(id) => server_id(id).map(Some),
    }
}

fn check_input(payload: &Value) -> Option<InferenceImageCheckInput> {
    let model = js_trim(payload.get("model")?.as_str()?);
    (!model.is_empty()).then_some(())?;
    Some(InferenceImageCheckInput {
        server_id: server_id(payload.get("serverId")?)?,
        model: model.to_owned(),
    })
}

pub fn is_valid_input(tag: &str, payload: &Value) -> bool {
    match tag {
        REFRESH => refresh_input(payload).is_some(),
        CHECK_IMAGES => check_input(payload).is_some(),
        _ => false,
    }
}

fn invalid(tag: &str) -> Failure {
    Failure::Die(json!(format!("Invalid payload for {tag}")))
}

fn not_started() -> Failure {
    Failure::Die(json!("The model servers have not started. Try again."))
}

fn host() -> Result<Arc<InferenceHost>, Failure> {
    INFERENCE.get().cloned().ok_or_else(not_started)
}

/// Answers a client. Nothing goes back to Node, which would ask here again.
pub async fn answer_here(tag: &str, payload: &Value) -> Result<Value, Failure> {
    let host = host()?;
    answer(&host, tag, payload).await
}

pub(super) async fn answer(
    host: &InferenceHost,
    tag: &str,
    payload: &Value,
) -> Result<Value, Failure> {
    match tag {
        REFRESH => {
            let id = refresh_input(payload).ok_or_else(|| invalid(tag))?;
            let services = host.started().await.ok_or_else(not_started)?;
            let servers = services.registry.refresh(id.as_deref()).await;
            Ok(json!({ "inferenceServers": servers }))
        }
        CHECK_IMAGES => {
            let input = check_input(payload).ok_or_else(|| invalid(tag))?;
            let services = host.started().await.ok_or_else(not_started)?;
            let result = services.checks.check(&input).await;
            serde_json::to_value(result).map_err(|error| Failure::Die(json!(error.to_string())))
        }
        _ => Err(invalid(tag)),
    }
}
