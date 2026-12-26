//! The `projectClone.*` methods and `subscribeProjectClones` over `ProjectCloneTracker`, as
//! `apps/server/src/ws.ts` wires them.
//!
//! A payload the contract schema would reject, or would rewrite by trimming, goes back to Node,
//! which answers with its own schema error.
#![allow(dead_code)]

use std::sync::Arc;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use ortres_protocol::Failure;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::methods::hand_back;
use crate::project::project_clone_tracker::{
    ProjectCloneHooks, ProjectCloneStartError, ProjectCloneStartInput, ProjectCloneTracker,
};
use crate::source_control::source_control_rpc::repository_failure;

pub const SUBSCRIBE: &str = "subscribeProjectClones";

/// Each method with the scope its caller needs.
pub const METHODS: [(&str, &str); 4] = [
    ("projectClone.cancel", "source-control:write"),
    ("projectClone.retry", "source-control:write"),
    ("projectClone.start", "source-control:write"),
    (SUBSCRIBE, "orchestration:read"),
];

/// The method Node calls on ortresd's internal socket when it deletes a project: it stops the
/// project's clone and removes what it wrote. Node's own `clones.discard`.
pub const DISCARD: &str = "internal.projectClones.discard";

fn is_trimmed(text: &str) -> bool {
    let edge = |c: char| c.is_whitespace() || c == '\u{feff}';
    !text.is_empty() && !text.starts_with(edge) && !text.ends_with(edge)
}

/// `SourceControlProviderKind`.
fn is_provider_kind(text: &str) -> bool {
    text.len() <= 64
        && text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The payload's checks; an optional field may be left out but not be `null`.
fn input<T: DeserializeOwned>(payload: Value) -> Result<T, Failure> {
    let valid = payload.as_object().is_some_and(|fields| {
        fields.iter().all(|(name, value)| match name.as_str() {
            "projectId" | "title" | "repository" | "remoteUrl" | "destinationPath" => {
                value.as_str().is_some_and(is_trimmed)
            }
            "provider" => value.as_str().is_some_and(is_provider_kind),
            "protocol" => value.is_string(),
            _ => true,
        })
    });
    if !valid {
        return Err(hand_back());
    }
    serde_json::from_value(payload).map_err(|_| hand_back())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActionInput {
    project_id: String,
}

/// Whether the contract takes `payload` as it is; anything else goes to Node for its own answer.
pub fn is_valid_input(method: &str, payload: &Value) -> bool {
    match method {
        "projectClone.start" => input::<ProjectCloneStartInput>(payload.clone()).is_ok(),
        "projectClone.cancel" | "projectClone.retry" => {
            input::<ActionInput>(payload.clone()).is_ok()
        }
        SUBSCRIBE => payload.is_object(),
        _ => false,
    }
}

/// The action has already run, so an answer that cannot be encoded is a defect rather than a
/// hand-back that would run it twice.
fn encode<T: Serialize>(value: &T) -> Result<Value, Failure> {
    serde_json::to_value(value)
        .map_err(|error| Failure::Die(json!({ "name": "Error", "message": error.to_string() })))
}

// Each method's future is built and boxed in a function of its own: one `match` that awaits them
// all reserves the stack for every one of them at once, and the main thread has 1 MiB on Windows.
type Answer<'a> = BoxFuture<'a, Result<Value, Failure>>;

fn start(
    payload: Value,
    tracker: &ProjectCloneTracker,
    hooks: Arc<dyn ProjectCloneHooks>,
) -> Answer<'_> {
    Box::pin(async move {
        let input = input::<ProjectCloneStartInput>(payload)?;
        match tracker.start(input, hooks).await {
            Ok(result) => encode(&result),
            Err(ProjectCloneStartError::Repository(error)) => Err(repository_failure(error)),
            Err(ProjectCloneStartError::Dispatch(message)) => Err(Failure::Fail(json!({
                "_tag": "OrchestrationDispatchCommandError",
                "message": message,
            }))),
        }
    })
}

fn cancel(payload: Value, tracker: &ProjectCloneTracker) -> Answer<'_> {
    Box::pin(async move {
        let input: ActionInput = input(payload)?;
        let applied = tracker.cancel(&input.project_id).await;
        Ok(json!({ "applied": applied }))
    })
}

fn retry(payload: Value, tracker: &ProjectCloneTracker) -> Answer<'_> {
    Box::pin(async move {
        let input: ActionInput = input(payload)?;
        match tracker.retry(&input.project_id).await {
            Ok(applied) => Ok(json!({ "applied": applied })),
            Err(error) => Err(repository_failure(error)),
        }
    })
}

/// Answers [`DISCARD`] with `null`, once the clone's git has ended.
pub fn discard(payload: Value, tracker: &ProjectCloneTracker) -> Answer<'_> {
    Box::pin(async move {
        let input: ActionInput = input(payload)?;
        tracker.discard(&input.project_id).await;
        Ok(Value::Null)
    })
}

/// Answers one of the unary [`METHODS`]; the caller has checked the scope. `hooks` creates and
/// finishes the project of a clone this call starts.
pub fn call<'a>(
    method: &str,
    payload: Value,
    tracker: &'a ProjectCloneTracker,
    hooks: Arc<dyn ProjectCloneHooks>,
) -> Answer<'a> {
    match method {
        "projectClone.start" => start(payload, tracker, hooks),
        "projectClone.cancel" => cancel(payload, tracker),
        "projectClone.retry" => retry(payload, tracker),
        _ => Box::pin(async { Err(hand_back()) }),
    }
}

/// `subscribeProjectClones`: every clone now, then the whole list after each change.
pub fn subscribe(tracker: &ProjectCloneTracker) -> BoxStream<'static, Result<Vec<Value>, Failure>> {
    let mut subscription = tracker.subscribe();
    let initial = subscription.take_initial();
    let changes = stream::unfold(subscription, |mut subscription| async move {
        let snapshots = subscription.recv().await?;
        Some((snapshots, subscription))
    });
    stream::once(async { initial })
        .chain(changes)
        .map(|snapshots| Ok(vec![encode(&snapshots)?]))
        .boxed()
}

#[cfg(test)]
#[path = "project_clone_rpc_tests.rs"]
mod tests;
