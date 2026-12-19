#![allow(dead_code)]
//! Port of `apps/server/src/terminal/OutputProtocol.ts` (pure window helpers).

use serde_json::Value;

pub const MAX_PENDING_CHUNKS: usize = 8;
pub const MAX_PENDING_BYTES: usize = 64 * 1024;
pub const EVENT_OVERHEAD: usize = 128;
pub const MAX_QUEUED_OUTPUT: usize = 8 * 1024 * 1024;
pub const OUTPUT_WINDOW_NANOS: u64 = 2_000_000;

pub const BYTE_WINDOWED_STREAMS: [&str; 2] = ["terminal.attach", "terminal.observe"];
pub const COUNT_WINDOWED_STREAMS: [&str; 3] = [
    "subscribeServerConfig",
    "orchestration.subscribeShell",
    "orchestration.subscribeThread",
];

pub fn is_full(sizes: &[usize]) -> bool {
    sizes.len() >= MAX_PENDING_CHUNKS || sizes.iter().copied().sum::<usize>() >= MAX_PENDING_BYTES
}

pub fn byte_length_of(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len(),
        _ => 0,
    }
}

fn field_bytes(event: &Value, key: &str) -> usize {
    event.get(key).map(byte_length_of).unwrap_or(0)
}

fn snapshot_bytes(snapshot: &Value) -> usize {
    [
        "threadId",
        "terminalId",
        "history",
        "cwd",
        "worktreePath",
        "label",
    ]
    .iter()
    .map(|key| field_bytes(snapshot, key))
    .sum()
}

/// Charges every variable-size field a terminal event can carry.
pub fn queued_size(event: &Value) -> usize {
    let base = if event.get("threadId").is_some() {
        field_bytes(event, "threadId") + field_bytes(event, "terminalId")
    } else {
        0
    };
    let payload = match event.get("type").and_then(Value::as_str) {
        Some("output") => field_bytes(event, "data"),
        Some("error") => field_bytes(event, "message"),
        Some("activity") => field_bytes(event, "label"),
        _ => event
            .get("snapshot")
            .filter(|snapshot| snapshot.is_object())
            .map(snapshot_bytes)
            .unwrap_or(0),
    };
    EVENT_OVERHEAD + base + payload
}

pub fn chunk_size(values: &[Value]) -> usize {
    values
        .iter()
        .fold(EVENT_OVERHEAD, |total, value| total + queued_size(value))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub bytes: bool,
    pub sizes: Vec<usize>,
}

pub type Listener<A> = Box<dyn Fn(A) + Send + Sync>;
pub type Subscribe<A> = Box<dyn Fn(Listener<A>, &mut dyn FnMut(Box<dyn Fn() + Send + Sync>))>;

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn constants_match_the_typescript_budget() {
        assert_eq!(MAX_PENDING_CHUNKS, 8);
        assert_eq!(MAX_PENDING_BYTES, 65_536);
        assert_eq!(EVENT_OVERHEAD, 128);
        assert_eq!(MAX_QUEUED_OUTPUT, 8_388_608);
        assert_eq!(OUTPUT_WINDOW_NANOS, 2_000_000);
        assert_eq!(
            BYTE_WINDOWED_STREAMS,
            ["terminal.attach", "terminal.observe"]
        );
    }

    #[test]
    fn is_full_hits_chunk_or_byte_limit() {
        assert!(!is_full(&[0; 7]));
        assert!(is_full(&[0; 8]));
        assert!(!is_full(&[65_535]));
        assert!(is_full(&[65_536]));
    }

    #[test]
    fn byte_length_only_counts_strings() {
        assert_eq!(byte_length_of(&json!("ç•Œ")), 7);
        assert_eq!(byte_length_of(&json!(12)), 0);
        assert_eq!(byte_length_of(&json!(null)), 0);
    }

    #[test]
    fn queued_size_charges_envelope_and_thread_identity() {
        let event = json!({"type": "output", "threadId": "thread-1", "terminalId": "default", "data": "abc"});
        assert_eq!(queued_size(&event), 128 + 8 + 7 + 3);
        let error = json!({"type": "error", "threadId": "t", "terminalId": "d", "message": "boom"});
        assert_eq!(queued_size(&error), 128 + 1 + 1 + 4);
        let activity =
            json!({"type": "activity", "threadId": "t", "terminalId": "d", "label": "bash"});
        assert_eq!(queued_size(&activity), 128 + 1 + 1 + 4);
    }

    #[test]
    fn queued_size_charges_snapshot_fields_without_outer_thread_identity() {
        let event = json!({"type": "snapshot", "snapshot": {"threadId": "a", "terminalId": "b", "history": "ccc", "cwd": "/x", "worktreePath": null, "label": "bash"}});
        assert_eq!(queued_size(&event), 128 + 1 + 1 + 3 + 2 + 0 + 4);
        let other = json!({"type": "exited", "threadId": "t", "terminalId": "d", "exitCode": 1});
        assert_eq!(queued_size(&other), 128 + 1 + 1);
    }

    #[test]
    fn chunk_size_adds_window_envelope_to_event_sizes() {
        let values = vec![json!({"type": "output", "data": "ab"})];
        assert_eq!(chunk_size(&values), EVENT_OVERHEAD + EVENT_OVERHEAD + 2);
        assert_eq!(chunk_size(&[]), EVENT_OVERHEAD);
    }
}
