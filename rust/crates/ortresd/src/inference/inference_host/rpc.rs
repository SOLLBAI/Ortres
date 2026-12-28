//! `server.refreshInferenceServers` and `server.checkInferenceModelImages`, as
//! apps/server/src/ws.ts answers them, and Node's `internal.inference.*`.

use std::sync::Arc;

use futures::future::pending;
use futures::stream::{self, StreamExt as _};
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use ortres_shared::js_text::js_trim;
use serde::Deserialize as _;
use serde_json::{Value, json};

use super::{INFERENCE, InferenceHost};
use crate::inference::inference_admission::AdmissionTicket;
use crate::inference::inference_image_checks::InferenceImageCheckInput;
use crate::server_settings_codec::schema::is_slug;

pub const REFRESH: &str = "server.refreshInferenceServers";
pub const CHECK_IMAGES: &str = "server.checkInferenceModelImages";
/// Each method and its scope.
pub const UNARY: [(&str, &str); 2] = [
    (REFRESH, "orchestration:read"),
    (CHECK_IMAGES, "settings:write"),
];

const INTERNAL_SETTINGS: &str = "internal.inference.settings";
const INTERNAL_CURRENT: &str = "internal.inference.current";
const INTERNAL_REFRESH: &str = "internal.inference.refresh";
const INTERNAL_CHECK_IMAGES: &str = "internal.inference.checkImages";
const INTERNAL_CHANGES: &str = "internal.inference.changes";
const INTERNAL_ADMIT: &str = "internal.inference.admit";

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

pub(super) async fn answer_internal(
    host: &InferenceHost,
    tag: &str,
    payload: &Value,
) -> Result<Value, Failure> {
    match tag {
        INTERNAL_SETTINGS => {
            host.receive_settings(payload).ok_or_else(|| invalid(tag))?;
            Ok(Value::Null)
        }
        // No servers are known before the first settings, as in a registry that has just started.
        INTERNAL_CURRENT => {
            let current = host.current().map(|services| services.registry.current());
            Ok(Value::Array(current.unwrap_or_default()))
        }
        INTERNAL_REFRESH => {
            let mut answer = answer(host, REFRESH, payload).await?;
            Ok(answer["inferenceServers"].take())
        }
        INTERNAL_CHECK_IMAGES => answer(host, CHECK_IMAGES, payload).await,
        _ => Err(invalid(tag)),
    }
}

fn failed(failure: Failure) -> ChunkStream {
    stream::iter([Err(failure)]).boxed()
}

/// The snapshots now, then after each change.
pub(super) fn changes(host: Arc<InferenceHost>) -> ChunkStream {
    let started = async move {
        match host.when_started().await {
            Some(services) => {
                let changes = services.registry.stream_changes();
                changes
                    .map(|snapshots| Ok(vec![Value::Array(snapshots)]))
                    .boxed()
            }
            None => stream::empty().boxed(),
        }
    };
    stream::once(started).flatten().boxed()
}

async fn admitted(host: Arc<InferenceHost>, ticket: AdmissionTicket) -> ChunkStream {
    let Some(services) = host.started().await else {
        return failed(not_started());
    };
    match services.admission.admit(ticket).await {
        // The slot is this stream's: it is free again when Node ends the stream or is gone.
        Ok(slot) => stream::iter([Ok(vec![Value::Null])])
            .chain(stream::once(async move {
                let _slot = slot;
                pending().await
            }))
            .boxed(),
        Err(error) => failed(match serde_json::to_value(&error) {
            Ok(error) => Failure::Fail(error),
            Err(error) => Failure::Die(json!(error.to_string())),
        }),
    }
}

/// One null once the ticket has a generation slot, which it holds until the stream ends.
pub(super) fn admit(host: Arc<InferenceHost>, payload: &Value) -> ChunkStream {
    match AdmissionTicket::deserialize(payload) {
        Ok(ticket) => stream::once(admitted(host, ticket)).flatten().boxed(),
        Err(_) => failed(invalid(INTERNAL_ADMIT)),
    }
}

/// What Node calls.
pub fn routes(router: Router) -> Router {
    let unary = [
        INTERNAL_SETTINGS,
        INTERNAL_CURRENT,
        INTERNAL_REFRESH,
        INTERNAL_CHECK_IMAGES,
    ];
    let router = unary.into_iter().fold(router, |router, tag| {
        router.unary(tag, move |payload, _| {
            Box::pin(async move {
                let host = host()?;
                answer_internal(&host, tag, &payload).await
            })
        })
    });
    router
        .stream(INTERNAL_CHANGES, |_, _| host().map_or_else(failed, changes))
        .stream(INTERNAL_ADMIT, |payload, _| {
            host().map_or_else(failed, |host| admit(host, &payload))
        })
}
