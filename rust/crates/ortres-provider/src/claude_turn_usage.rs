#![allow(dead_code)]

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::turn_token_usage::{OtherUsage, TurnTokenUsage, UsageScope, UsageStatus};

/// `RuntimeTurnState` in packages/contracts/src/providerRuntime.ts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeTurnState {
    Completed,
    Failed,
    Interrupted,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaudeLedgerEntry {
    pub input: u64,
    pub output: u64,
}

/// `ClaudeModelLedger`: model id -> totals.
pub type ClaudeModelLedger = BTreeMap<String, ClaudeLedgerEntry>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaudeLedgerUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// `ClaudeTurnObservations`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeTurnObservations {
    /// Models of the turn's root assistant messages, first-seen order, no duplicates.
    pub root_models: Option<Vec<String>>,
    pub ledger: Option<ClaudeLedgerUsage>,
}

const BILLED_USAGE_FIELDS: [&str; 4] = [
    "input_tokens",
    "cache_read_input_tokens",
    "cache_creation_input_tokens",
    "output_tokens",
];

/// `finiteNonNegativeInteger`.
pub fn finite_non_negative_integer(value: Option<&Value>) -> Option<u64> {
    let number = value?.as_number()?;
    let float = number.as_f64()?;
    if !float.is_finite() || float < 0.0 {
        return None;
    }
    let rounded = float.round();
    if !rounded.is_finite() || rounded < 0.0 || rounded >= 18_446_744_073_709_551_616.0 {
        return None;
    }
    Some(rounded as u64)
}

/// `addKnownCount` as a JSON value: `final` unchanged when no count is valid, `None` when absent.
fn add_known_count(final_count: Option<&Value>, earlier: &[Option<&Value>]) -> Option<Value> {
    let mut total: Option<u64> = None;
    for value in std::iter::once(final_count).chain(earlier.iter().copied()) {
        if let Some(count) = finite_non_negative_integer(value) {
            total = Some(total.unwrap_or(0).saturating_add(count));
        }
    }
    match total {
        Some(sum) => Some(Value::from(sum)),
        None => final_count.cloned(),
    }
}

/// `withEarlierSegmentUsage`: the result's usage object with the earlier segments added in.
fn with_earlier_segment_usage(
    usage: Option<&Value>,
    earlier_segment_usage: &[Value],
) -> Map<String, Value> {
    let mut total = match usage {
        Some(Value::Object(object)) => object.clone(),
        _ => Map::new(),
    };
    if earlier_segment_usage.is_empty() {
        return total;
    }
    for field in BILLED_USAGE_FIELDS {
        let final_count = total.get(field).cloned();
        let earlier: Vec<Option<&Value>> = earlier_segment_usage
            .iter()
            .map(|segment| segment.as_object().and_then(|object| object.get(field)))
            .collect();
        match add_known_count(final_count.as_ref(), &earlier) {
            Some(value) => {
                total.insert(field.to_owned(), value);
            }
            None => {
                total.remove(field);
            }
        }
    }
    let mut details = match total.get("output_tokens_details") {
        Some(Value::Object(object)) => object.clone(),
        _ => Map::new(),
    };
    let thinking_final = details.get("thinking_tokens").cloned();
    let earlier_thinking: Vec<Option<&Value>> = earlier_segment_usage
        .iter()
        .map(|segment| {
            segment
                .as_object()
                .and_then(|object| object.get("output_tokens_details"))
                .and_then(Value::as_object)
                .and_then(|object| object.get("thinking_tokens"))
        })
        .collect();
    match add_known_count(thinking_final.as_ref(), &earlier_thinking) {
        Some(value) => {
            details.insert("thinking_tokens".to_owned(), value);
        }
        None => {
            details.remove("thinking_tokens");
        }
    }
    total.insert("output_tokens_details".to_owned(), Value::Object(details));
    total
}

fn entry_field<'a>(entry: &'a Value, key: &str) -> Option<&'a Value> {
    entry.as_object().and_then(|object| object.get(key))
}

/// Object entries in JavaScript order: objects keep order, arrays use their indices as keys.
fn object_entries(value: &Value) -> Option<Vec<(String, &Value)>> {
    match value {
        Value::Object(object) => Some(
            object
                .iter()
                .map(|(key, entry)| (key.clone(), entry))
                .collect(),
        ),
        Value::Array(items) => Some(
            items
                .iter()
                .enumerate()
                .map(|(index, entry)| (index.to_string(), entry))
                .collect(),
        ),
        _ => None,
    }
}

/// `claudeModelLedger`.
pub fn claude_model_ledger(model_usage: &Value) -> Option<ClaudeModelLedger> {
    let entries = object_entries(model_usage)?;
    if entries.is_empty() {
        return None;
    }
    let mut ledger = ClaudeModelLedger::new();
    for (model, entry) in entries {
        let input = finite_non_negative_integer(entry_field(entry, "inputTokens"))?;
        let output = finite_non_negative_integer(entry_field(entry, "outputTokens"))?;
        let cache_read =
            finite_non_negative_integer(entry_field(entry, "cacheReadInputTokens")).unwrap_or(0);
        let cache_write =
            finite_non_negative_integer(entry_field(entry, "cacheCreationInputTokens"))
                .unwrap_or(0);
        ledger.insert(
            model,
            ClaudeLedgerEntry {
                input: input.saturating_add(cache_read).saturating_add(cache_write),
                output,
            },
        );
    }
    Some(ledger)
}

/// `claudeReportedContextWindows`.
pub fn claude_reported_context_windows(model_usage: &Value) -> BTreeMap<String, u64> {
    let mut windows = BTreeMap::new();
    let Some(entries) = object_entries(model_usage) else {
        return windows;
    };
    for (model, entry) in entries {
        if let Some(window) = finite_non_negative_integer(entry_field(entry, "contextWindow"))
            && window > 0
        {
            windows.insert(model, window);
        }
    }
    windows
}

/// `claudeLedgerDelta`.
pub fn claude_ledger_delta(
    previous: Option<&ClaudeModelLedger>,
    current: Option<&ClaudeModelLedger>,
) -> Option<ClaudeLedgerUsage> {
    let previous = previous?;
    let current = current?;
    for (model, before) in previous {
        let after = current.get(model)?;
        if after.input < before.input || after.output < before.output {
            return None;
        }
    }
    let mut input_tokens: u64 = 0;
    let mut output_tokens: u64 = 0;
    for (model, after) in current {
        let before = previous.get(model).copied().unwrap_or(ClaudeLedgerEntry {
            input: 0,
            output: 0,
        });
        input_tokens = input_tokens.saturating_add(after.input - before.input);
        output_tokens = output_tokens.saturating_add(after.output - before.output);
    }
    Some(ClaudeLedgerUsage {
        input_tokens,
        output_tokens,
    })
}

/// `addClaudeLedgerUsage`.
pub fn add_claude_ledger_usage(
    left: Option<ClaudeLedgerUsage>,
    right: Option<ClaudeLedgerUsage>,
) -> Option<ClaudeLedgerUsage> {
    let left = left?;
    let right = right?;
    Some(ClaudeLedgerUsage {
        input_tokens: left.input_tokens.saturating_add(right.input_tokens),
        output_tokens: left.output_tokens.saturating_add(right.output_tokens),
    })
}

fn usage_field<'a>(usage: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    usage
        .and_then(Value::as_object)
        .and_then(|object| object.get(key))
}

/// `normalizeClaudeTurnTokenUsage`.
pub fn normalize_claude_turn_token_usage(
    result: Option<&Value>,
    has_subagents: bool,
    terminal_status: RuntimeTurnState,
    earlier_segment_usage: &[Value],
    observed: &ClaudeTurnObservations,
) -> TurnTokenUsage {
    let models = observed
        .root_models
        .as_ref()
        .filter(|models| !models.is_empty())
        .cloned();
    let local_command = match result
        .and_then(Value::as_object)
        .and_then(|object| object.get("local_command"))
        .and_then(Value::as_str)
    {
        Some(text) if !text.is_empty() => Some(true),
        _ => None,
    };
    let result_object = result.and_then(Value::as_object);
    let subtype = result_object
        .and_then(|object| object.get("subtype"))
        .and_then(Value::as_str);
    let final_usage = result_object.and_then(|object| object.get("usage"));
    let usage = with_earlier_segment_usage(final_usage, earlier_segment_usage);

    let uncached_input_tokens = finite_non_negative_integer(usage.get("input_tokens"));
    let cached_input_tokens = finite_non_negative_integer(usage.get("cache_read_input_tokens"));
    let cache_creation_tokens =
        finite_non_negative_integer(usage.get("cache_creation_input_tokens"));
    let raw_output_tokens = finite_non_negative_integer(usage.get("output_tokens"));
    let thinking_tokens = usage
        .get("output_tokens_details")
        .and_then(Value::as_object)
        .and_then(|details| details.get("thinking_tokens"))
        .and_then(|value| finite_non_negative_integer(Some(value)));

    let cached_contribution = if usage
        .get("cache_read_input_tokens")
        .is_none_or(Value::is_null)
    {
        Some(0)
    } else {
        cached_input_tokens
    };
    let cache_creation_contribution = if usage
        .get("cache_creation_input_tokens")
        .is_none_or(Value::is_null)
    {
        Some(0)
    } else {
        cache_creation_tokens
    };
    let input_tokens = match (
        uncached_input_tokens,
        cached_contribution,
        cache_creation_contribution,
    ) {
        (Some(uncached), Some(cached), Some(cache_creation)) => Some(
            uncached
                .saturating_add(cached)
                .saturating_add(cache_creation),
        ),
        _ => None,
    };
    let has_known_usage = uncached_input_tokens.is_some()
        || cached_input_tokens.is_some()
        || cache_creation_tokens.is_some()
        || raw_output_tokens.is_some();
    let has_positive_usage = [
        uncached_input_tokens,
        cached_input_tokens,
        cache_creation_tokens,
        raw_output_tokens,
    ]
    .into_iter()
    .flatten()
    .fold(0u64, |sum, count| sum.saturating_add(count))
        > 0;

    if !has_known_usage || (subtype != Some("success") && !has_positive_usage) {
        return TurnTokenUsage {
            usage_scope: UsageScope::MainAgent,
            cached_input_tokens: None,
            cache_creation_tokens: None,
            reasoning_tokens: None,
            has_subagents,
            models: models.clone(),
            local_command,
            other_usage: None,
            usage_status: UsageStatus::Unavailable,
            input_tokens: None,
            output_tokens: None,
        };
    }

    let other_usage = match (observed.ledger, input_tokens, raw_output_tokens) {
        (Some(ledger), Some(input_tokens), Some(raw_output_tokens))
            if ledger.input_tokens >= input_tokens && ledger.output_tokens >= raw_output_tokens =>
        {
            Some(OtherUsage {
                input_tokens: ledger.input_tokens - input_tokens,
                output_tokens: ledger.output_tokens - raw_output_tokens,
            })
        }
        _ => None,
    };
    let reasoning_tokens = match (raw_output_tokens, thinking_tokens) {
        (Some(output), Some(thinking)) => Some(output.min(thinking)),
        _ => None,
    };
    let common = TurnTokenUsage {
        usage_scope: UsageScope::MainAgent,
        cached_input_tokens,
        cache_creation_tokens,
        reasoning_tokens,
        has_subagents,
        models,
        local_command,
        other_usage,
        usage_status: UsageStatus::Partial,
        input_tokens,
        output_tokens: raw_output_tokens,
    };
    let final_input = finite_non_negative_integer(usage_field(final_usage, "input_tokens"));
    let final_output = finite_non_negative_integer(usage_field(final_usage, "output_tokens"));
    let billed_valid =
        BILLED_USAGE_FIELDS
            .iter()
            .all(|field| match usage_field(final_usage, field) {
                None => true,
                Some(value) if value.is_null() => true,
                Some(value) => finite_non_negative_integer(Some(value)).is_some(),
            });
    if terminal_status == RuntimeTurnState::Completed
        && subtype == Some("success")
        && final_input.is_some()
        && final_output.is_some()
        && input_tokens.is_some()
        && raw_output_tokens.is_some()
        && billed_valid
    {
        return TurnTokenUsage {
            usage_status: UsageStatus::Complete,
            ..common
        };
    }
    common
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn base() -> TurnTokenUsage {
        TurnTokenUsage {
            usage_scope: UsageScope::MainAgent,
            cached_input_tokens: None,
            cache_creation_tokens: None,
            reasoning_tokens: None,
            has_subagents: false,
            models: None,
            local_command: None,
            other_usage: None,
            usage_status: UsageStatus::Unavailable,
            input_tokens: None,
            output_tokens: None,
        }
    }

    fn ledger(output: u64) -> Option<ClaudeModelLedger> {
        claude_model_ledger(&json!({
            "claude-sonnet-4-6": {"inputTokens": 100, "outputTokens": output}
        }))
    }

    #[test]
    fn counts_cached_input_and_bounds_thinking() {
        let result = json!({
            "subtype": "success",
            "usage": {
                "input_tokens": 100,
                "cache_read_input_tokens": 40,
                "cache_creation_input_tokens": 10,
                "output_tokens": 20,
                "output_tokens_details": {"thinking_tokens": 25}
            }
        });
        assert_eq!(
            normalize_claude_turn_token_usage(
                Some(&result),
                true,
                RuntimeTurnState::Completed,
                &[],
                &ClaudeTurnObservations::default(),
            ),
            TurnTokenUsage {
                usage_status: UsageStatus::Complete,
                has_subagents: true,
                input_tokens: Some(150),
                cached_input_tokens: Some(40),
                cache_creation_tokens: Some(10),
                output_tokens: Some(20),
                reasoning_tokens: Some(20),
                ..base()
            }
        );
    }

    #[test]
    fn keeps_zeroed_crash_result_and_partial_interruption() {
        let result = json!({
            "subtype": "error_during_execution",
            "usage": {"input_tokens": 0, "output_tokens": 0}
        });
        assert_eq!(
            normalize_claude_turn_token_usage(
                Some(&result),
                false,
                RuntimeTurnState::Failed,
                &[],
                &ClaudeTurnObservations::default(),
            )
            .usage_status,
            UsageStatus::Unavailable
        );
        let result = json!({
            "subtype": "success",
            "usage": {"input_tokens": 4, "output_tokens": 2}
        });
        assert_eq!(
            normalize_claude_turn_token_usage(
                Some(&result),
                false,
                RuntimeTurnState::Interrupted,
                &[],
                &ClaudeTurnObservations::default(),
            ),
            TurnTokenUsage {
                usage_status: UsageStatus::Partial,
                input_tokens: Some(4),
                output_tokens: Some(2),
                ..base()
            }
        );
    }

    #[test]
    fn retains_steering_usage_after_every_status_without_final_usage() {
        let segments = vec![
            json!({"input_tokens": 100, "cache_read_input_tokens": 40, "output_tokens": 20}),
            json!({"input_tokens": 5, "cache_read_input_tokens": 2, "output_tokens": 3}),
        ];
        for status in [
            RuntimeTurnState::Failed,
            RuntimeTurnState::Interrupted,
            RuntimeTurnState::Completed,
        ] {
            let result = if status == RuntimeTurnState::Completed {
                Some(json!({"subtype": "success"}))
            } else {
                None
            };
            assert_eq!(
                normalize_claude_turn_token_usage(
                    result.as_ref(),
                    true,
                    status,
                    &segments,
                    &ClaudeTurnObservations::default(),
                ),
                TurnTokenUsage {
                    usage_status: UsageStatus::Partial,
                    has_subagents: true,
                    input_tokens: Some(147),
                    cached_input_tokens: Some(42),
                    output_tokens: Some(23),
                    ..base()
                }
            );
        }
    }

    #[test]
    fn keeps_unavailable_usage_without_measured_segments() {
        let results = [
            json!({"subtype": "success"}),
            json!({"subtype": "success", "usage": null}),
            json!({"subtype": "success", "usage": {}}),
        ];
        for result in results {
            assert_eq!(
                normalize_claude_turn_token_usage(
                    Some(&result),
                    false,
                    RuntimeTurnState::Completed,
                    &[],
                    &ClaudeTurnObservations::default(),
                ),
                base()
            );
        }
    }

    #[test]
    fn retains_measured_thinking_without_final_result() {
        let segments = vec![json!({
            "input_tokens": 4,
            "output_tokens": 3,
            "output_tokens_details": {"thinking_tokens": 2}
        })];
        assert_eq!(
            normalize_claude_turn_token_usage(
                None,
                false,
                RuntimeTurnState::Failed,
                &segments,
                &ClaudeTurnObservations::default(),
            ),
            TurnTokenUsage {
                usage_status: UsageStatus::Partial,
                input_tokens: Some(4),
                output_tokens: Some(3),
                reasoning_tokens: Some(2),
                ..base()
            }
        );
    }

    #[test]
    fn retains_earlier_cache_counts_when_steering_segment_reports_none() {
        for cache in [None, Some(Value::Null)] {
            let mut second = Map::new();
            second.insert("input_tokens".to_owned(), json!(5));
            second.insert("output_tokens".to_owned(), json!(3));
            if let Some(cache) = cache {
                second.insert("cache_read_input_tokens".to_owned(), cache);
            }
            let segments = vec![
                json!({"input_tokens": 100, "cache_read_input_tokens": 40, "output_tokens": 20}),
                Value::Object(second),
            ];
            assert_eq!(
                normalize_claude_turn_token_usage(
                    None,
                    false,
                    RuntimeTurnState::Failed,
                    &segments,
                    &ClaudeTurnObservations::default(),
                ),
                TurnTokenUsage {
                    usage_status: UsageStatus::Partial,
                    input_tokens: Some(145),
                    cached_input_tokens: Some(40),
                    output_tokens: Some(23),
                    ..base()
                }
            );
        }
    }

    #[test]
    fn keeps_partial_when_final_billed_field_is_invalid() {
        for field in ["cache_read_input_tokens", "cache_creation_input_tokens"] {
            let result = json!({
                "subtype": "success",
                "usage": {"input_tokens": 5, "output_tokens": 3, field: -1}
            });
            let segments = vec![json!({
                "input_tokens": 100,
                "output_tokens": 20,
                field: 40
            })];
            let expected = if field == "cache_read_input_tokens" {
                TurnTokenUsage {
                    usage_status: UsageStatus::Partial,
                    input_tokens: Some(145),
                    cached_input_tokens: Some(40),
                    output_tokens: Some(23),
                    ..base()
                }
            } else {
                TurnTokenUsage {
                    usage_status: UsageStatus::Partial,
                    input_tokens: Some(145),
                    cache_creation_tokens: Some(40),
                    output_tokens: Some(23),
                    ..base()
                }
            };
            assert_eq!(
                normalize_claude_turn_token_usage(
                    Some(&result),
                    false,
                    RuntimeTurnState::Completed,
                    &segments,
                    &ClaudeTurnObservations::default(),
                ),
                expected
            );
        }
    }

    #[test]
    fn ledger_delta_and_usage_addition() {
        let l10 = ledger(10);
        let l25 = ledger(25);
        assert_eq!(
            claude_ledger_delta(l10.as_ref(), l25.as_ref()),
            Some(ClaudeLedgerUsage {
                input_tokens: 0,
                output_tokens: 15
            })
        );
        assert_eq!(claude_ledger_delta(l25.as_ref(), l10.as_ref()), None);
        assert_eq!(claude_ledger_delta(None, l10.as_ref()), None);
        assert_eq!(claude_model_ledger(&json!({})), None);
        assert_eq!(
            add_claude_ledger_usage(
                Some(ClaudeLedgerUsage {
                    input_tokens: 1,
                    output_tokens: 2
                }),
                Some(ClaudeLedgerUsage {
                    input_tokens: 3,
                    output_tokens: 4
                }),
            ),
            Some(ClaudeLedgerUsage {
                input_tokens: 4,
                output_tokens: 6
            })
        );
        assert_eq!(
            add_claude_ledger_usage(
                Some(ClaudeLedgerUsage {
                    input_tokens: 1,
                    output_tokens: 2
                }),
                None
            ),
            None
        );
        assert_eq!(
            add_claude_ledger_usage(
                None,
                Some(ClaudeLedgerUsage {
                    input_tokens: 1,
                    output_tokens: 2
                })
            ),
            None
        );
    }

    #[test]
    fn adds_steering_segments_once() {
        let result = json!({
            "subtype": "success",
            "usage": {"input_tokens": 5, "output_tokens": 3}
        });
        let segments = vec![json!({"input_tokens": 4, "output_tokens": 2})];
        assert_eq!(
            normalize_claude_turn_token_usage(
                Some(&result),
                false,
                RuntimeTurnState::Completed,
                &segments,
                &ClaudeTurnObservations::default(),
            ),
            TurnTokenUsage {
                usage_status: UsageStatus::Complete,
                input_tokens: Some(9),
                output_tokens: Some(5),
                ..base()
            }
        );
    }

    #[test]
    fn reports_other_usage_models_and_local_command() {
        let result = json!({
            "subtype": "success",
            "usage": {"input_tokens": 100, "output_tokens": 20},
            "local_command": "/cost"
        });
        let observed = ClaudeTurnObservations {
            root_models: Some(vec!["claude-opus-5".to_owned()]),
            ledger: Some(ClaudeLedgerUsage {
                input_tokens: 130,
                output_tokens: 50,
            }),
        };
        let usage = normalize_claude_turn_token_usage(
            Some(&result),
            false,
            RuntimeTurnState::Completed,
            &[],
            &observed,
        );
        assert_eq!(
            usage,
            TurnTokenUsage {
                usage_status: UsageStatus::Complete,
                has_subagents: false,
                models: Some(vec!["claude-opus-5".to_owned()]),
                local_command: Some(true),
                other_usage: Some(OtherUsage {
                    input_tokens: 30,
                    output_tokens: 30
                }),
                input_tokens: Some(100),
                output_tokens: Some(20),
                ..base()
            }
        );
        assert_eq!(
            serde_json::to_string(&usage).expect("serializes"),
            "{\"usageScope\":\"main_agent\",\"hasSubagents\":false,\"models\":[\"claude-opus-5\"],\"localCommand\":true,\"otherUsage\":{\"inputTokens\":30,\"outputTokens\":30},\"usageStatus\":\"complete\",\"inputTokens\":100,\"outputTokens\":20}"
        );
    }

    #[test]
    fn builds_model_ledger_and_context_windows() {
        assert_eq!(
            claude_model_ledger(&json!({
                "m": {
                    "inputTokens": 10,
                    "outputTokens": 2,
                    "cacheReadInputTokens": 5,
                    "cacheCreationInputTokens": 1
                }
            })),
            Some(BTreeMap::from([(
                "m".to_owned(),
                ClaudeLedgerEntry {
                    input: 16,
                    output: 2
                }
            )]))
        );
        assert_eq!(
            claude_model_ledger(&json!({"m": {"inputTokens": 10}})),
            None
        );
        assert_eq!(claude_model_ledger(&json!({"m": null})), None);
        assert_eq!(
            claude_model_ledger(&json!([{"inputTokens": 1, "outputTokens": 2}])),
            Some(BTreeMap::from([(
                "0".to_owned(),
                ClaudeLedgerEntry {
                    input: 1,
                    output: 2
                }
            )]))
        );
        assert_eq!(
            claude_reported_context_windows(&json!({
                "a": {"contextWindow": 200000},
                "b": {"contextWindow": 0},
                "c": null
            })),
            BTreeMap::from([("a".to_owned(), 200_000u64)])
        );
        assert_eq!(
            claude_reported_context_windows(&Value::Null),
            BTreeMap::new()
        );
    }

    #[test]
    fn parses_finite_non_negative_integers() {
        assert_eq!(finite_non_negative_integer(Some(&json!(2.5))), Some(3));
        assert_eq!(finite_non_negative_integer(Some(&json!(-1))), None);
        assert_eq!(finite_non_negative_integer(Some(&json!("5"))), None);
        assert_eq!(finite_non_negative_integer(Some(&json!(0))), Some(0));
        assert_eq!(finite_non_negative_integer(None), Option::None);
    }
}
