use serde_json::{Value, json};

/// Minimal `OrchestrationV2Run` fields read here; `ortres-types` has no generated copy yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestrationV2Run {
    pub id: String,
    pub thread_id: String,
    pub ordinal: i64,
}

/// Minimal `OrchestrationV2ExecutionNode` fields read here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestrationV2ExecutionNode {
    pub id: String,
    pub provider_turn_id: Option<String>,
}

/// Minimal `OrchestrationV2ProviderThread` fields read here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestrationV2ProviderThread {
    pub id: String,
}

/// Input of `makeInterruptResultTurnItem`. `completed_at` is already an ISO string.
#[derive(Debug, Clone)]
pub struct InterruptResultTurnItemInput<'a> {
    pub run: &'a OrchestrationV2Run,
    pub root_node: &'a OrchestrationV2ExecutionNode,
    pub provider_thread: &'a OrchestrationV2ProviderThread,
    pub reason: Option<&'a str>,
    pub completed_at: &'a str,
}

fn is_uri_component_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
        )
}

/// `encodeURIComponent(String(part))` from `IdAllocator.ts`.
fn encode_part(part: &str) -> String {
    let mut encoded = String::new();
    for &byte in part.as_bytes() {
        if is_uri_component_unreserved(byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// `joinId("turn-item", "run", runId, "signal", signal)` from `IdAllocator.ts`.
fn run_signal_turn_item(run_id: &str, signal: &str) -> String {
    format!(
        "turn-item:run:{}:signal:{}",
        encode_part(run_id),
        encode_part(signal)
    )
}

/// `makeInterruptResultTurnItem`.
pub fn make_interrupt_result_turn_item(input: &InterruptResultTurnItemInput<'_>) -> Value {
    let id = run_signal_turn_item(&input.run.id, "interrupt-result");
    let parent_item_id = run_signal_turn_item(&input.run.id, "interrupt-request");
    json!({
        "id": id,
        "threadId": input.run.thread_id,
        "runId": input.run.id,
        "nodeId": input.root_node.id,
        "providerThreadId": input.provider_thread.id,
        "providerTurnId": input.root_node.provider_turn_id,
        "nativeItemRef": Value::Null,
        "parentItemId": parent_item_id,
        "ordinal": input.run.ordinal * 100 + 98,
        "status": "interrupted",
        "title": "Interrupted",
        "startedAt": input.completed_at,
        "completedAt": input.completed_at,
        "updatedAt": input.completed_at,
        "type": "run_interrupt_result",
        "message": input.reason.unwrap_or("Stopped by the provider"),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn run(id: &str, ordinal: i64) -> OrchestrationV2Run {
        OrchestrationV2Run {
            id: id.to_owned(),
            thread_id: "thread:1".to_owned(),
            ordinal,
        }
    }

    fn root_node(provider_turn_id: Option<&str>) -> OrchestrationV2ExecutionNode {
        OrchestrationV2ExecutionNode {
            id: "node:root".to_owned(),
            provider_turn_id: provider_turn_id.map(str::to_owned),
        }
    }

    fn provider_thread() -> OrchestrationV2ProviderThread {
        OrchestrationV2ProviderThread {
            id: "provider-thread:1".to_owned(),
        }
    }

    #[test]
    fn uses_the_reason_and_completed_at_for_the_interrupt_result() {
        let run = run("run:t1:7", 3);
        let node = root_node(Some("provider-turn:9"));
        let thread = provider_thread();
        let item = make_interrupt_result_turn_item(&InterruptResultTurnItemInput {
            run: &run,
            root_node: &node,
            provider_thread: &thread,
            reason: Some("the user stopped it"),
            completed_at: "2026-06-22T12:05:00.000Z",
        });
        assert_eq!(
            serde_json::to_string(&item).unwrap(),
            r#"{"id":"turn-item:run:run%3At1%3A7:signal:interrupt-result","threadId":"thread:1","runId":"run:t1:7","nodeId":"node:root","providerThreadId":"provider-thread:1","providerTurnId":"provider-turn:9","nativeItemRef":null,"parentItemId":"turn-item:run:run%3At1%3A7:signal:interrupt-request","ordinal":398,"status":"interrupted","title":"Interrupted","startedAt":"2026-06-22T12:05:00.000Z","completedAt":"2026-06-22T12:05:00.000Z","updatedAt":"2026-06-22T12:05:00.000Z","type":"run_interrupt_result","message":"the user stopped it"}"#
        );
    }

    #[test]
    fn defaults_the_message_and_allows_a_missing_provider_turn_id() {
        let run = run("run:t1:1", 0);
        let node = root_node(None);
        let thread = provider_thread();
        let item = make_interrupt_result_turn_item(&InterruptResultTurnItemInput {
            run: &run,
            root_node: &node,
            provider_thread: &thread,
            reason: None,
            completed_at: "2026-06-22T12:05:00.000Z",
        });
        assert_eq!(
            serde_json::to_string(&item).unwrap(),
            r#"{"id":"turn-item:run:run%3At1%3A1:signal:interrupt-result","threadId":"thread:1","runId":"run:t1:1","nodeId":"node:root","providerThreadId":"provider-thread:1","providerTurnId":null,"nativeItemRef":null,"parentItemId":"turn-item:run:run%3At1%3A1:signal:interrupt-request","ordinal":98,"status":"interrupted","title":"Interrupted","startedAt":"2026-06-22T12:05:00.000Z","completedAt":"2026-06-22T12:05:00.000Z","updatedAt":"2026-06-22T12:05:00.000Z","type":"run_interrupt_result","message":"Stopped by the provider"}"#
        );
    }
}
