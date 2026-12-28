//! The `DispatchModeLimit` of a caller in Node: an agent may not act on a thread whose modes are
//! above its own. ortresd checks it again under the thread's lock, and answers which thread refused
//! the call beside the error (`OrtresdThreads.call`).

use std::sync::{Arc, Mutex, PoisonError};

use ortres_orchestration::dispatch_mode_limit::{
    DispatchModeLimitValue, DispatchModeRefusal, ProviderInteractionMode, RuntimeMode,
};
use ortres_orchestration::orchestrator::with_dispatch_mode_limit;
use ortres_protocol::Failure;
use serde_json::{Value, json};

use super::node_threads::Answer;

const REFUSAL: &str = "dispatchModeRefusal";

/// Runs `call` under the limit that Node sent, if it sent one. A limit that cannot be read must not
/// become none.
pub(super) async fn limited(limit: &Value, call: impl Future<Output = Answer>) -> Answer {
    if limit.is_null() {
        return call.await;
    }
    let mode = |key: &str| limit[key].as_str();
    let modes = mode("runtimeMode")
        .and_then(RuntimeMode::parse)
        .zip(mode("interactionMode").and_then(ProviderInteractionMode::parse));
    let Some((runtime_mode, interaction_mode)) = modes else {
        return Err(Failure::Die(json!(
            "The limit of the caller cannot be read"
        )));
    };
    let refused = Arc::<Mutex<Option<DispatchModeRefusal>>>::default();
    let limit = DispatchModeLimitValue {
        runtime_mode,
        interaction_mode,
        refused: Some(Arc::clone(&refused)),
    };
    let answer = with_dispatch_mode_limit(limit, call).await;
    let refusal = refused
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    match (answer, refusal) {
        (Err(Failure::Fail(Value::Object(mut error))), Some(refusal)) => {
            error.insert(
                REFUSAL.to_owned(),
                json!({
                    "threadId": refusal.thread_id,
                    "mode": refusal.mode.as_str(),
                    "runtimeMode": refusal.runtime_mode.as_str(),
                    "interactionMode": refusal.interaction_mode.as_str(),
                }),
            );
            Err(Failure::Fail(Value::Object(error)))
        }
        (answer, _) => answer,
    }
}

#[cfg(test)]
mod tests {
    use ortres_orchestration::dispatch_mode_limit::ExceededMode;
    use ortres_orchestration::orchestrator::dispatch_mode_limit;
    use pretty_assertions::assert_eq;

    use super::*;

    /// Refuses as the orchestrator does, for a thread in Full access.
    async fn refusing() -> Answer {
        let limit = dispatch_mode_limit();
        if let Some(refused) = limit.as_ref().and_then(|limit| limit.refused.as_ref()) {
            let refusal = DispatchModeRefusal {
                thread_id: "t".to_owned(),
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: ProviderInteractionMode::Default,
                mode: ExceededMode::Runtime,
            };
            *refused.lock().unwrap_or_else(PoisonError::into_inner) = Some(refusal);
        }
        let limit = limit.map(|limit| limit.runtime_mode.as_str());
        Err(Failure::Fail(json!({ "_tag": "Refused", "limit": limit })))
    }

    #[tokio::test]
    async fn a_call_runs_under_the_callers_limit_and_tells_which_thread_refused_it() {
        let limit = json!({ "runtimeMode": "auto", "interactionMode": "plan" });
        assert_eq!(
            limited(&limit, refusing()).await,
            Err(Failure::Fail(json!({
                "_tag": "Refused",
                "limit": "auto",
                "dispatchModeRefusal": {
                    "threadId": "t",
                    "mode": "runtime",
                    "runtimeMode": "full-access",
                    "interactionMode": "default",
                },
            })))
        );
        assert_eq!(
            limited(&Value::Null, refusing()).await,
            Err(Failure::Fail(json!({ "_tag": "Refused", "limit": null })))
        );
    }

    #[tokio::test]
    async fn a_limit_that_cannot_be_read_stops_the_call() {
        for limit in [
            json!({ "runtimeMode": "auto" }),
            json!({ "runtimeMode": "anything", "interactionMode": "default" }),
            json!("auto"),
        ] {
            let call = async { Ok(json!("ran")) };
            let answer = limited(&limit, call).await;
            assert!(matches!(answer, Err(Failure::Die(_))), "{limit}");
        }
    }
}
