#![allow(dead_code)]
use crate::turn_token_usage::{TurnTokenUsage, UsageScope, UsageStatus};
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexTokenUsageBreakdown {
    #[serde(default)]
    pub cache_write_input_tokens: Option<i64>,
    pub cached_input_tokens: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_output_tokens: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CodexThreadTokenUsage {
    pub total: CodexTokenUsageBreakdown,
    pub last: CodexTokenUsageBreakdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodexCumulativeTokenUsage {
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    pub cache_creation_tokens: Option<i64>,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexTurnAccumulator {
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    pub cache_creation_tokens: Option<i64>,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub observed: bool,
    pub has_subagents: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CodexTurnTokenUsageState {
    pub baseline: Option<CodexCumulativeTokenUsage>,
    pub active_turn_id: Option<String>,
    pub by_turn_id: HashMap<String, CodexTurnAccumulator>,
}

fn codex_token_usage_breakdown(b: &CodexTokenUsageBreakdown) -> CodexCumulativeTokenUsage {
    CodexCumulativeTokenUsage {
        input_tokens: b.input_tokens,
        cached_input_tokens: b.cached_input_tokens,
        cache_creation_tokens: b.cache_write_input_tokens,
        output_tokens: b.output_tokens,
        reasoning_tokens: b.reasoning_output_tokens,
    }
}

fn codex_turn_token_usage_delta(
    previous: Option<CodexCumulativeTokenUsage>,
    current: CodexCumulativeTokenUsage,
    last: CodexCumulativeTokenUsage,
) -> CodexCumulativeTokenUsage {
    let Some(prev) = previous else {
        return last;
    };
    if current.input_tokens < prev.input_tokens
        || current.cached_input_tokens < prev.cached_input_tokens
        || current.output_tokens < prev.output_tokens
        || current.reasoning_tokens < prev.reasoning_tokens
    {
        return last;
    }
    let cache_creation_tokens = match (prev.cache_creation_tokens, current.cache_creation_tokens) {
        (Some(p), Some(c)) if c >= p => Some(c - p),
        (Some(_), Some(_)) => None,
        _ => None,
    };
    CodexCumulativeTokenUsage {
        input_tokens: current.input_tokens - prev.input_tokens,
        cached_input_tokens: current.cached_input_tokens - prev.cached_input_tokens,
        cache_creation_tokens,
        output_tokens: current.output_tokens - prev.output_tokens,
        reasoning_tokens: current.reasoning_tokens - prev.reasoning_tokens,
    }
}

impl CodexTurnTokenUsageState {
    pub fn accumulator(&mut self, turn_id: &str) -> &mut CodexTurnAccumulator {
        self.by_turn_id
            .entry(turn_id.to_owned())
            .or_insert_with(|| CodexTurnAccumulator {
                input_tokens: 0,
                cached_input_tokens: 0,
                cache_creation_tokens: Some(0),
                output_tokens: 0,
                reasoning_tokens: 0,
                observed: false,
                has_subagents: false,
            })
    }

    pub fn accumulate(&mut self, turn_id: &str, usage: &CodexThreadTokenUsage) {
        let current = codex_token_usage_breakdown(&usage.total);
        if self.active_turn_id.as_deref() != Some(turn_id) {
            self.baseline = Some(current);
            return;
        }
        let last = codex_token_usage_breakdown(&usage.last);
        let delta = codex_turn_token_usage_delta(self.baseline, current, last);
        self.baseline = Some(current);
        let acc = self.accumulator(turn_id);
        if delta.input_tokens > 0
            || delta.cached_input_tokens > 0
            || delta.output_tokens > 0
            || delta.reasoning_tokens > 0
        {
            acc.observed = true;
        }
        acc.input_tokens += delta.input_tokens;
        acc.cached_input_tokens += delta.cached_input_tokens;
        acc.output_tokens += delta.output_tokens;
        acc.reasoning_tokens += delta.reasoning_tokens;
        if let Some(d) = delta.cache_creation_tokens {
            if let Some(ref mut existing) = acc.cache_creation_tokens {
                *existing += d;
            }
        } else {
            acc.cache_creation_tokens = None;
        }
    }

    pub fn complete(
        &mut self,
        turn_id: &str,
        completed: bool,
        model: Option<&str>,
    ) -> TurnTokenUsage {
        let acc = self.by_turn_id.remove(turn_id);
        if self.active_turn_id.as_deref() == Some(turn_id) {
            self.active_turn_id = None;
        }
        let models = model.map(|m| vec![m.to_owned()]);
        let Some(acc) = acc else {
            return TurnTokenUsage {
                usage_scope: UsageScope::MainAgent,
                cached_input_tokens: None,
                cache_creation_tokens: None,
                reasoning_tokens: None,
                has_subagents: false,
                models,
                local_command: None,
                other_usage: None,
                usage_status: UsageStatus::Unavailable,
                input_tokens: None,
                output_tokens: None,
            };
        };
        if !acc.observed {
            return TurnTokenUsage {
                usage_scope: UsageScope::MainAgent,
                cached_input_tokens: None,
                cache_creation_tokens: None,
                reasoning_tokens: None,
                has_subagents: acc.has_subagents,
                models,
                local_command: None,
                other_usage: None,
                usage_status: UsageStatus::Unavailable,
                input_tokens: None,
                output_tokens: None,
            };
        }
        let input_u64 = u64::try_from(acc.input_tokens).unwrap_or(0);
        let cached_raw = u64::try_from(acc.cached_input_tokens).unwrap_or(0);
        let cached = cached_raw.min(input_u64);
        let cache_creation = acc.cache_creation_tokens.map(|v| {
            let raw = u64::try_from(v).unwrap_or(0);
            raw.min(input_u64)
        });
        let output_u64 = u64::try_from(acc.output_tokens).unwrap_or(0);
        let reasoning_raw = u64::try_from(acc.reasoning_tokens).unwrap_or(0);
        let reasoning = reasoning_raw.min(output_u64);
        TurnTokenUsage {
            usage_scope: UsageScope::MainAgent,
            cached_input_tokens: Some(cached),
            cache_creation_tokens: cache_creation,
            reasoning_tokens: Some(reasoning),
            has_subagents: acc.has_subagents,
            models,
            local_command: None,
            other_usage: None,
            usage_status: if completed {
                UsageStatus::Complete
            } else {
                UsageStatus::Partial
            },
            input_tokens: Some(input_u64),
            output_tokens: Some(output_u64),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn breakdown(input: i64, cached: i64, output: i64) -> CodexTokenUsageBreakdown {
        CodexTokenUsageBreakdown {
            input_tokens: input,
            cached_input_tokens: cached,
            output_tokens: output,
            reasoning_output_tokens: 0,
            cache_write_input_tokens: None,
        }
    }

    fn breakdown_full(
        input: i64,
        cached: i64,
        cache_write: Option<i64>,
        output: i64,
        reasoning: i64,
    ) -> CodexTokenUsageBreakdown {
        CodexTokenUsageBreakdown {
            input_tokens: input,
            cached_input_tokens: cached,
            output_tokens: output,
            reasoning_output_tokens: reasoning,
            cache_write_input_tokens: cache_write,
        }
    }

    fn update(
        total: CodexTokenUsageBreakdown,
        last: CodexTokenUsageBreakdown,
    ) -> CodexThreadTokenUsage {
        CodexThreadTokenUsage { total, last }
    }

    #[test]
    fn each_response_once_resumed_excluded() {
        let mut state = CodexTurnTokenUsageState {
            active_turn_id: Some("turn".to_owned()),
            ..Default::default()
        };
        state.accumulate(
            "turn",
            &update(breakdown(1010, 505, 102), breakdown(10, 5, 2)),
        );
        state.accumulate(
            "turn",
            &update(breakdown(1010, 505, 102), breakdown(10, 5, 2)),
        );
        state.accumulate(
            "turn",
            &update(breakdown(1030, 515, 108), breakdown(20, 10, 6)),
        );
        let usage = state.complete("turn", true, None);
        assert_eq!(
            usage,
            TurnTokenUsage {
                usage_scope: UsageScope::MainAgent,
                cached_input_tokens: Some(15),
                cache_creation_tokens: None,
                reasoning_tokens: Some(0),
                has_subagents: false,
                models: None,
                local_command: None,
                other_usage: None,
                usage_status: UsageStatus::Complete,
                input_tokens: Some(30),
                output_tokens: Some(8),
            }
        );
        assert_eq!(
            serde_json::to_string(&usage).unwrap(),
            r#"{"usageScope":"main_agent","cachedInputTokens":15,"reasoningTokens":0,"hasSubagents":false,"usageStatus":"complete","inputTokens":30,"outputTokens":8}"#
        );
    }

    #[test]
    fn compaction_resets_totals() {
        let mut state = CodexTurnTokenUsageState {
            active_turn_id: Some("turn".to_owned()),
            ..Default::default()
        };
        state.accumulate(
            "turn",
            &update(breakdown(100, 40, 20), breakdown(100, 40, 20)),
        );
        state.accumulate("turn", &update(breakdown(20, 5, 3), breakdown(20, 5, 3)));
        state.accumulator("turn").has_subagents = true;
        let usage = state.complete("turn", false, None);
        assert_eq!(usage.usage_status, UsageStatus::Partial);
        assert!(usage.has_subagents);
        assert_eq!(usage.input_tokens, Some(120));
        assert_eq!(usage.cached_input_tokens, Some(45));
        assert_eq!(usage.output_tokens, Some(23));
    }

    #[test]
    fn late_updates_finished_turn() {
        let mut state = CodexTurnTokenUsageState {
            active_turn_id: Some("next".to_owned()),
            ..Default::default()
        };
        state.accumulate(
            "previous",
            &update(breakdown(100, 10, 20), breakdown(100, 10, 20)),
        );
        state.accumulate("next", &update(breakdown(104, 12, 21), breakdown(4, 2, 1)));
        let usage = state.complete("next", true, None);
        assert_eq!(usage.input_tokens, Some(4));
        assert_eq!(usage.output_tokens, Some(1));
        assert!(!state.by_turn_id.contains_key("previous"));
        assert_eq!(
            state.complete("missing", false, None).usage_status,
            UsageStatus::Unavailable
        );
    }

    #[test]
    fn cache_writes_and_model() {
        let mut state = CodexTurnTokenUsageState {
            active_turn_id: Some("t".to_owned()),
            ..Default::default()
        };
        state.accumulate(
            "t",
            &update(
                breakdown_full(100, 10, Some(5), 10, 4),
                breakdown_full(100, 10, Some(5), 10, 4),
            ),
        );
        state.accumulate(
            "t",
            &update(
                breakdown_full(150, 20, Some(9), 30, 30),
                breakdown_full(50, 10, Some(4), 20, 26),
            ),
        );
        let usage = state.complete("t", true, Some("gpt-5.4"));
        assert_eq!(
            usage,
            TurnTokenUsage {
                usage_scope: UsageScope::MainAgent,
                cached_input_tokens: Some(20),
                cache_creation_tokens: Some(9),
                reasoning_tokens: Some(30),
                has_subagents: false,
                models: Some(vec!["gpt-5.4".to_owned()]),
                local_command: None,
                other_usage: None,
                usage_status: UsageStatus::Complete,
                input_tokens: Some(150),
                output_tokens: Some(30),
            }
        );
        assert_eq!(state.active_turn_id, None);
    }

    #[test]
    fn cache_writes_stop() {
        let mut state = CodexTurnTokenUsageState {
            active_turn_id: Some("t".to_owned()),
            ..Default::default()
        };
        state.accumulate(
            "t",
            &update(
                breakdown_full(10, 0, Some(2), 1, 0),
                breakdown_full(10, 0, Some(2), 1, 0),
            ),
        );
        state.accumulate(
            "t",
            &update(
                breakdown_full(20, 0, None, 2, 0),
                breakdown_full(10, 0, None, 1, 0),
            ),
        );
        let usage = state.complete("t", true, None);
        assert_eq!(usage.cache_creation_tokens, None);
    }

    #[test]
    fn unavailable_keeps_model() {
        let mut state = CodexTurnTokenUsageState::default();
        let usage = state.complete("x", false, Some("m"));
        assert_eq!(
            serde_json::to_string(&usage).unwrap(),
            r#"{"usageScope":"main_agent","hasSubagents":false,"models":["m"],"usageStatus":"unavailable"}"#
        );
    }

    #[test]
    fn wire_decode() {
        let s = r#"{"total":{"totalTokens":112,"inputTokens":100,"cachedInputTokens":40,"outputTokens":12,"reasoningOutputTokens":3},"last":{"totalTokens":112,"inputTokens":100,"cachedInputTokens":40,"outputTokens":12,"reasoningOutputTokens":3,"cacheWriteInputTokens":7},"modelContextWindow":200000}"#;
        let parsed: CodexThreadTokenUsage = serde_json::from_str(s).unwrap();
        assert_eq!(parsed.total.cache_write_input_tokens, None);
        assert_eq!(parsed.last.cache_write_input_tokens, Some(7));
    }
}
