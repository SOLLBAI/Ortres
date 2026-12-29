//! `server.getProcessDiagnostics`, `server.getProcessResourceHistory`,
//! `server.getResourceMonitorHistory`, `server.retryResourceMonitor`, `server.signalProcess` and
//! `subscribeResourceMonitor`.
//! Answered while Node has the monitor running here; otherwise, and for any input Node's schema
//! might read differently, Node answers.

use std::sync::Arc;

use futures::future::FutureExt as _;
use futures::stream::{self, StreamExt as _};
use ortres_protocol::{Failure, Router};
use serde::Serialize;
use serde_json::{Value, json};

use super::bridge::{RESOURCES, Resources, history_json, retry_json};
use crate::diagnostics::process_diagnostics::ServerSignalProcessInput;
use crate::diagnostics::process_resource_monitor::ServerProcessResourceHistoryInput;

const PROCESS_DIAGNOSTICS: &str = "server.getProcessDiagnostics";
const PROCESS_HISTORY: &str = "server.getProcessResourceHistory";
const MONITOR_HISTORY: &str = "server.getResourceMonitorHistory";
const RETRY: &str = "server.retryResourceMonitor";
const SIGNAL: &str = "server.signalProcess";
const SUBSCRIBE: &str = "subscribeResourceMonitor";
const METHODS: [&str; 5] = [
    PROCESS_DIAGNOSTICS,
    PROCESS_HISTORY,
    MONITOR_HISTORY,
    RETRY,
    SIGNAL,
];

/// JavaScript's largest safe integer.
const MAX_INTEGER: u64 = (1 << 53) - 1;

pub fn handles(tag: &str) -> bool {
    tag == SUBSCRIBE || METHODS.contains(&tag)
}

fn integer(value: Option<&Value>, minimum: u64) -> bool {
    value
        .and_then(Value::as_u64)
        .is_some_and(|value| (minimum..=MAX_INTEGER).contains(&value))
}

fn is_valid_input(tag: &str, payload: &Value) -> bool {
    let Some(fields) = payload.as_object() else {
        return false;
    };
    match tag {
        PROCESS_DIAGNOSTICS | RETRY | SUBSCRIBE => fields.is_empty(),
        PROCESS_HISTORY | MONITOR_HISTORY => {
            fields.len() == 2
                && integer(fields.get("windowMs"), 0)
                && integer(fields.get("bucketMs"), 0)
        }
        SIGNAL => {
            fields.len() == 3
                && integer(fields.get("pid"), 1)
                && integer(fields.get("startTimeMs"), 0)
                && matches!(
                    fields.get("signal").and_then(Value::as_str),
                    Some("SIGINT" | "SIGKILL")
                )
        }
        _ => false,
    }
}

/// Whether ortresd answers this request.
pub fn is_local(tag: &str, payload: &Value) -> bool {
    is_valid_input(tag, payload) && RESOURCES.running().is_some()
}

fn wire(value: impl Serialize) -> Result<Value, Failure> {
    serde_json::to_value(value).map_err(|error| Failure::Die(json!(error.to_string())))
}

async fn answer(resources: &Resources, tag: &str, payload: Value) -> Result<Value, Failure> {
    // Node let go of the monitor after the request was routed here.
    let Some(running) = resources.running() else {
        return Err(crate::methods::hand_back());
    };
    let history = |payload: &Value| {
        Some(ServerProcessResourceHistoryInput {
            window_ms: payload["windowMs"].as_i64()?,
            bucket_ms: payload["bucketMs"].as_i64()?,
        })
    };
    match tag {
        PROCESS_DIAGNOSTICS => wire(running.diagnostics.read().await),
        PROCESS_HISTORY => match history(&payload) {
            Some(input) => wire(running.history.read_history(input).await),
            None => Err(crate::methods::hand_back()),
        },
        MONITOR_HISTORY => match history(&payload) {
            Some(input) => Ok(history_json(
                &running
                    .monitor
                    .read_history(input.window_ms, input.bucket_ms)
                    .await,
            )),
            None => Err(crate::methods::hand_back()),
        },
        RETRY => Ok(retry_json(&running).await),
        SIGNAL => match serde_json::from_value::<ServerSignalProcessInput>(payload) {
            Ok(input) => wire(running.diagnostics.signal(input).await),
            Err(_) => Err(crate::methods::hand_back()),
        },
        _ => Err(crate::methods::hand_back()),
    }
}

/// Checks a scope of the connection's token.
pub type RequireScope = Arc<dyn Fn(&str) -> Result<(), Failure> + Send + Sync>;

/// `requiredScopesForRpcCall` of `apps/server/src/auth/RpcAuthorization.ts`.
fn scopes(tag: &str) -> &'static [&'static str] {
    match tag {
        SIGNAL => &["environment:maintain"],
        RETRY => &["environment:maintain", "diagnostics:read"],
        _ => &["diagnostics:read"],
    }
}

fn require(require_scope: &RequireScope, tag: &str) -> Result<(), Failure> {
    scopes(tag)
        .iter()
        .try_for_each(|scope| require_scope(scope))
}

fn routes_of(resources: &Resources, router: Router, require_scope: RequireScope) -> Router {
    let (streamed, allowed) = (resources.clone(), require_scope.clone());
    let router = router.stream(SUBSCRIBE, move |_, _| match require(&allowed, SUBSCRIBE) {
        Ok(()) => streamed.client_stream(),
        Err(failure) => stream::iter([Err(failure)]).boxed(),
    });
    METHODS.into_iter().fold(router, |router, tag| {
        let (resources, require_scope) = (resources.clone(), require_scope.clone());
        router.unary(tag, move |payload, _| {
            let (resources, require_scope) = (resources.clone(), require_scope.clone());
            async move {
                require(&require_scope, tag)?;
                answer(&resources, tag, payload).await
            }
            .boxed()
        })
    })
}

/// Adds the five methods and the stream.
pub fn routes(router: Router, require_scope: RequireScope) -> Router {
    routes_of(&RESOURCES, router, require_scope)
}

#[cfg(test)]
#[path = "bridge_tests.rs"]
mod bridge_tests;
