use std::cmp::Ordering;

use serde_json::Value;

use crate::payload_scalars::iso_millis;
use crate::provider_thread_payload::ShellProviderThread;

const RANK: &str = " _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789abcdefghijklmnopqrstuvwxyz";

fn rank_of_char(ch: char) -> usize {
    let lower = ch.to_ascii_lowercase();
    if let Some(idx) = RANK.find(lower) {
        idx
    } else {
        // Non-ASCII/control: Node's ICU ordering differs, but provider thread ids are ASCII, so rank after rank string by code point.
        RANK.len() + (ch as usize) + 1
    }
}

/// JS `left.localeCompare(right)` for ASCII text (see Rules).
pub fn locale_compare(left: &str, right: &str) -> Ordering {
    let left_chars: Vec<char> = left.chars().collect();
    let right_chars: Vec<char> = right.chars().collect();

    let min_len = left_chars.len().min(right_chars.len());
    for i in 0..min_len {
        let lr = rank_of_char(left_chars[i]);
        let rr = rank_of_char(right_chars[i]);
        if lr != rr {
            return lr.cmp(&rr);
        }
    }
    if left_chars.len() != right_chars.len() {
        return left_chars.len().cmp(&right_chars.len());
    }
    // Primary equal: find first differing position (case only) – lowercase is smaller.
    for i in 0..left_chars.len() {
        let lc = left_chars[i];
        let rc = right_chars[i];
        if lc != rc {
            let lc_is_lower = lc.is_ascii_lowercase();
            let rc_is_lower = rc.is_ascii_lowercase();
            if lc_is_lower != rc_is_lower && lc.eq_ignore_ascii_case(&rc) {
                return if lc_is_lower {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
            // Fallback: if not pure case difference (should not happen for ASCII ids),
            // treat lowercase smaller.
            if lc_is_lower && !rc_is_lower {
                return Ordering::Less;
            }
            if !lc_is_lower && rc_is_lower {
                return Ordering::Greater;
            }
            // Same case but different (should be caught by primary) – compare code point.
            return lc.cmp(&rc);
        }
    }
    Ordering::Equal
}

/// `providerInstanceHistoryForShell`.
pub fn provider_instance_history(
    thread_id: &str,
    provider_threads: &[ShellProviderThread],
) -> Vec<String> {
    let mut filtered: Vec<&ShellProviderThread> = provider_threads
        .iter()
        .filter(|pt| pt.app_thread_id.as_deref() == Some(thread_id) && pt.owner_node_id.is_none())
        .collect();

    filtered.sort_by(|a, b| {
        let a_ms = iso_millis(&a.created_at).unwrap_or(0);
        let b_ms = iso_millis(&b.created_at).unwrap_or(0);
        match a_ms.cmp(&b_ms) {
            Ordering::Equal => locale_compare(&a.id, &b.id),
            other => other,
        }
    });

    let mut history: Vec<String> = Vec::new();
    for pt in filtered {
        if !history.contains(&pt.provider_instance_id) {
            history.push(pt.provider_instance_id.clone());
        }
    }
    history
}

/// `activeProviderGoalForShell`: the goal JSON, or `Value::Null`.
pub fn active_provider_goal(
    provider_threads: &[ShellProviderThread],
    active_provider_thread_id: Option<&str>,
) -> Value {
    if let Some(active_id) = active_provider_thread_id
        && let Some(pt) = provider_threads.iter().find(|pt| pt.id == active_id)
        && let Some(goal) = &pt.goal
    {
        return goal.clone();
    }
    Value::Null
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_thread(
        id: &str,
        provider_instance_id: &str,
        app_thread_id: Option<&str>,
        owner_node_id: Option<&str>,
        created_at: &str,
        goal: Option<Value>,
    ) -> ShellProviderThread {
        ShellProviderThread {
            id: id.to_owned(),
            provider_instance_id: provider_instance_id.to_owned(),
            app_thread_id: app_thread_id.map(|s| s.to_owned()),
            owner_node_id: owner_node_id.map(|s| s.to_owned()),
            status: "idle".to_owned(),
            created_at: created_at.to_owned(),
            pending_background_tasks: Vec::new(),
            goal,
        }
    }

    #[test]
    fn provider_history_and_goals() {
        let threads = vec![
            make_thread(
                "b",
                "codex",
                Some("t"),
                None,
                "2026-01-01T02:00:00.000Z",
                None,
            ),
            make_thread(
                "a",
                "claudeAgent",
                Some("t"),
                None,
                "2026-01-01T02:00:00.000Z",
                Some(json!({"objective":"G","status":"active"})),
            ),
            make_thread(
                "z",
                "cursor",
                Some("t"),
                Some("n"),
                "2026-01-01T01:00:00.000Z",
                None,
            ),
            make_thread(
                "y",
                "grok",
                Some("other"),
                None,
                "2026-01-01T00:00:00.000Z",
                None,
            ),
            make_thread(
                "c",
                "codex",
                Some("t"),
                None,
                "2026-01-01T00:30:00.000Z",
                None,
            ),
            make_thread(
                "B",
                "opencode",
                Some("t"),
                None,
                "2026-01-01T02:00:00.000Z",
                None,
            ),
        ];

        assert_eq!(
            provider_instance_history("t", &threads),
            vec!["codex", "claudeAgent", "opencode"]
        );

        assert_eq!(
            active_provider_goal(&threads, Some("a")),
            json!({"objective":"G","status":"active"})
        );
        assert_eq!(active_provider_goal(&threads, Some("b")), Value::Null);
        assert_eq!(active_provider_goal(&threads, None), Value::Null);
        assert_eq!(active_provider_goal(&threads, Some("q")), Value::Null);
    }

    #[test]
    fn locale_compare_cases() {
        let cases = vec![
            ("pt-1", "pt_1", Ordering::Greater),
            ("a", "B", Ordering::Less),
            ("B", "b", Ordering::Greater),
            ("ab", "aB", Ordering::Less),
            ("aB", "Ab", Ordering::Less),
            ("x1", "x-1", Ordering::Greater),
            ("", "a", Ordering::Less),
            ("Zed", "alpha", Ordering::Greater),
            ("a", "a", Ordering::Equal),
        ];
        for (left, right, expected) in cases {
            assert_eq!(
                locale_compare(left, right),
                expected,
                "left={left:?} right={right:?}"
            );
        }
    }
}
