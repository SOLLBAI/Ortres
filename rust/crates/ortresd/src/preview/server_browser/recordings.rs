#![allow(dead_code, clippy::type_complexity)]

//! Port of `apps/server/src/preview/ServerBrowser.ts` lines 2720–3176 (the `recordingStop`
//! selection, `executeTabOperation`, `handleRequest`, `mirrorManagerEvent`, `releaseViewerInput`
//! and `dispatchViewerInput`, all nested inside `make`).
//!
//! This range is cut out of `make` and calls sibling parts that are not ported on this branch
//! (`latestThreadTab`, `stopRecording`, `requireTab`, `resolveDialog`, `statusWithTitle`,
//! `recordAction`, `navigate`, `applySetting`, `measureDesktopViewport`, `withScreencastsPaused`,
//! `applyRendering`, `ensureTab`, `dropTab`, `leaveBusyPage`, `takeCopiedText`, `applyZoom`,
//! `broadcastViewport`, `ServerBrowserPage.snapshot/click/type/...`). Per the split rule those
//! functions are left out and listed under NOT DONE; the self-contained helpers are ported here.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::inference::js_number;
use crate::mcp::preview_automation_broker::{
    PreviewAutomationBroker, PreviewAutomationRequest, PreviewAutomationResponse,
    PreviewAutomationResponseError,
};
use crate::preview::server_browser_page::to_operation_error;

use super::SERVER_HOST_CLIENT_ID;

type SharedError = Arc<dyn std::error::Error + Send + Sync>;

/// `remainingMs`: `Math.max(0, deadlineMs - performance.now())`.
pub(super) fn remaining_ms(deadline_ms: f64, now_ms: f64) -> f64 {
    (deadline_ms - now_ms).max(0.0)
}

/// `within`: wait for a promise, or give up after `ms` milliseconds.
pub(super) async fn within<T>(future: impl Future<Output = T>, timeout_ms: f64) -> Option<T> {
    let timeout = Duration::from_secs_f64((timeout_ms.max(0.0)) / 1_000.0);
    tokio::time::timeout(timeout, future).await.ok()
}

fn with_timeout_ms(input: &Value, timeout_ms: f64) -> Value {
    let mut object = input.as_object().cloned().unwrap_or_default();
    object.insert(
        "timeoutMs".to_owned(),
        js_number(timeout_ms).unwrap_or_else(|| json!(1)),
    );
    Value::Object(object)
}

/// `clickInput`: the click input bounded by what is left of the broker's deadline.
pub(super) fn click_input(input: &Value, deadline_ms: f64, now_ms: f64) -> Value {
    with_timeout_ms(input, (deadline_ms - now_ms).floor().max(1.0))
}

/// `typeInput`: the type input bounded by what is left of the broker's deadline.
pub(super) fn type_input(input: &Value, deadline_ms: f64, now_ms: f64) -> Value {
    with_timeout_ms(input, (deadline_ms - now_ms).floor().max(1.0))
}

/// `handleRequest`: run one broker operation against the deadline, map its result or failure, and
/// answer the broker. The sibling `runOperation` and `markUsed` closures are passed in explicitly.
pub(super) async fn handle_request(
    broker: &PreviewAutomationBroker,
    connection_id: String,
    request: PreviewAutomationRequest,
    now_ms: f64,
    run_operation: impl FnOnce(
        PreviewAutomationRequest,
        f64,
    ) -> BoxFuture<'static, Result<Option<Value>, SharedError>>,
    mark_used: impl FnOnce(&PreviewAutomationRequest),
) {
    let deadline_ms = now_ms + request.timeout_ms as f64;
    let outcome = run_operation(request.clone(), deadline_ms).await;
    mark_used(&request);
    let response = match outcome {
        Ok(result) => PreviewAutomationResponse {
            client_id: SERVER_HOST_CLIENT_ID.to_owned(),
            connection_id,
            request_id: request.request_id.clone(),
            ok: true,
            result,
            error: None,
        },
        Err(cause) => {
            let error = to_operation_error(cause.as_ref(), None);
            PreviewAutomationResponse {
                client_id: SERVER_HOST_CLIENT_ID.to_owned(),
                connection_id,
                request_id: request.request_id.clone(),
                ok: false,
                result: None,
                error: Some(PreviewAutomationResponseError {
                    tag: error.tag,
                    message: error.message,
                    detail: error.detail,
                }),
            }
        }
    };
    broker.respond(response);
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn remaining_ms_clamps_at_zero() {
        assert_eq!(remaining_ms(100.0, 40.0), 60.0);
        assert_eq!(remaining_ms(100.0, 100.0), 0.0);
        assert_eq!(remaining_ms(100.0, 140.0), 0.0);
    }

    #[tokio::test(start_paused = true)]
    async fn within_returns_the_value_or_none_when_the_deadline_passes() {
        assert_eq!(within(std::future::ready(42), 10.0).await, Some(42));
        assert_eq!(
            within(
                async {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    7
                },
                10.0
            )
            .await,
            None
        );
        assert_eq!(
            within(
                async {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    7
                },
                10.0
            )
            .await,
            Some(7)
        );
    }

    #[test]
    fn click_and_type_inputs_carry_the_remaining_budget_floor() {
        let input = json!({ "selector": "#save", "timeoutMs": 5 });
        assert_eq!(
            click_input(&input, 100.0, 40.9),
            json!({ "selector": "#save", "timeoutMs": 59 })
        );
        assert_eq!(
            type_input(&input, 100.0, 40.9),
            json!({ "selector": "#save", "timeoutMs": 59 })
        );
        assert_eq!(
            click_input(&input, 40.0, 40.9),
            json!({ "selector": "#save", "timeoutMs": 1 })
        );
        assert_eq!(
            type_input(&input, 40.0, 40.9),
            json!({ "selector": "#save", "timeoutMs": 1 })
        );
    }
}
