#![allow(dead_code)]
//! `orchestration.subscribePromptSuggestion` of `apps/server/src/ws.ts`.
//!
//! Not routed yet. The suggestions live in the memory of the `ProviderSessionManager` that runs the
//! provider sessions, and that is still Node's: answered here, a thread would never have one.

use futures::StreamExt as _;
use futures::stream::BoxStream;
use ortres_protocol::server::ChunkStream;
use serde_json::Value;

use crate::methods::is_untrimmed;

/// `ThreadId` as `TrimmedNonEmptyString` takes it without changing it.
fn thread_id(payload: &Value) -> Option<&str> {
    payload
        .get("threadId")?
        .as_str()
        .filter(|id| !id.is_empty() && is_untrimmed(id))
}

pub fn is_valid_input(payload: &Value) -> bool {
    thread_id(payload).is_some()
}

/// One chunk per suggestion, `null` when the thread has none. `subscribe_prompt_suggestion` is the
/// manager's; `None` for a payload that `is_valid_input` refuses.
pub fn subscribe(
    payload: &Value,
    subscribe_prompt_suggestion: impl FnOnce(&str) -> BoxStream<'static, Option<Value>>,
) -> Option<ChunkStream> {
    let suggestions = subscribe_prompt_suggestion(thread_id(payload)?);
    Some(
        suggestions
            .map(|suggestion| Ok(vec![suggestion.unwrap_or(Value::Null)]))
            .boxed(),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::stream;
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn answers_each_suggestion_of_the_thread_as_its_own_chunk() {
        let suggestion = json!({ "runId": "run-1", "text": "Run the tests" });
        let served = suggestion.clone();
        let chunks = subscribe(&json!({ "threadId": "thread-1" }), |thread_id| {
            assert_eq!(thread_id, "thread-1");
            stream::iter([None, Some(served)]).boxed()
        })
        .expect("a valid input");
        let chunks: Vec<Vec<Value>> = chunks
            .map(|chunk| chunk.expect("no failure"))
            .collect()
            .await;
        assert_eq!(chunks, [vec![Value::Null], vec![suggestion]]);
    }

    #[test]
    fn leaves_inputs_node_would_refuse_or_change_to_node() {
        for payload in [
            json!({}),
            json!({ "threadId": "" }),
            json!({ "threadId": " thread-1" }),
            json!({ "threadId": 1 }),
        ] {
            assert!(!is_valid_input(&payload), "{payload}");
        }
        assert!(is_valid_input(
            &json!({ "threadId": "thread-1", "extra": 1 })
        ));
    }
}
