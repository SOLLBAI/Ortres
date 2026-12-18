//! Port of `apps/server/src/orchestration-v2/delegatedTaskMessage.ts`.

/// A user message that marks its run as a monitor update or a delegated-completion wake: what
/// `delegatedTaskProgress` and `delegatedTaskRuns` read. The partial index on it is only used when
/// the read spells this text the same way.
/// `DELEGATED_TASK_MESSAGE_CONDITION`.
pub const DELEGATED_TASK_MESSAGE_CONDITION: &str = "role = 'user' AND json_valid(payload_json) AND (\n  json_extract(payload_json, '$.notification.source.kind') = 'monitor'\n  OR json_extract(payload_json, '$.delegatedCompletion') IS NOT NULL\n)";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegated_task_condition_matches_the_expected_sql_text() {
        assert_eq!(
            DELEGATED_TASK_MESSAGE_CONDITION,
            "role = 'user' AND json_valid(payload_json) AND (\n  json_extract(payload_json, '$.notification.source.kind') = 'monitor'\n  OR json_extract(payload_json, '$.delegatedCompletion') IS NOT NULL\n)"
        );
    }
}
