//! The pinned "Frequently used" model ranking, ported from
//! `packages/client-runtime/src/modelFrequency.ts`.

use std::collections::HashSet;

pub const FREQUENT_MODEL_LIMIT: i64 = 5;

#[derive(Debug, Clone, PartialEq)]
pub struct ModelUsageTally {
    /// a `ProviderInstanceId`
    pub provider: String,
    pub model: String,
    pub count: i64,
    /// `lastUsedAt`, epoch milliseconds
    pub last_used_at: i64,
}

pub struct RankFrequentlyUsedModelsInput<'a> {
    pub usage: &'a [ModelUsageTally],
    pub provider: &'a str,
    /// `availableSlugs`
    pub available_slugs: &'a HashSet<String>,
    /// `None` means `FREQUENT_MODEL_LIMIT`.
    pub limit: Option<i64>,
    /// `excludedSlugs` (optional in TS)
    pub excluded_slugs: Option<&'a HashSet<String>>,
}

pub fn rank_frequently_used_models(input: &RankFrequentlyUsedModelsInput<'_>) -> Vec<String> {
    let limit = input.limit.unwrap_or(FREQUENT_MODEL_LIMIT);
    if limit <= 0 {
        return Vec::new();
    }
    let mut entries: Vec<&ModelUsageTally> = input
        .usage
        .iter()
        .filter(|entry| {
            entry.provider == input.provider
                && entry.count > 0
                && input.available_slugs.contains(&entry.model)
                && !input
                    .excluded_slugs
                    .is_some_and(|excluded| excluded.contains(&entry.model))
        })
        .collect();
    entries.sort_by(|left, right| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| right.last_used_at.cmp(&left.last_used_at))
    });
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    entries
        .into_iter()
        .take(limit)
        .map(|entry| entry.model.clone())
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn tally(provider: &str, model: &str, count: i64, last_used_at: i64) -> ModelUsageTally {
        ModelUsageTally {
            provider: provider.to_string(),
            model: model.to_string(),
            count,
            last_used_at,
        }
    }

    fn slugs(values: &[&str]) -> HashSet<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn rank(
        usage: &[ModelUsageTally],
        provider: &str,
        available: &HashSet<String>,
        limit: Option<i64>,
        excluded: Option<&HashSet<String>>,
    ) -> Vec<String> {
        rank_frequently_used_models(&RankFrequentlyUsedModelsInput {
            usage,
            provider,
            available_slugs: available,
            limit,
            excluded_slugs: excluded,
        })
    }

    fn u1() -> Vec<ModelUsageTally> {
        vec![
            tally("codex", "opus", 2, 10),
            tally("codex", "sonnet", 2, 20),
            tally("codex", "gpt-5", 7, 5),
            tally("codex", "gpt-5-mini", 1, 30),
            tally("codex", "haiku", 1, 40),
            tally("codex", "claude", 9, 50),
        ]
    }

    #[test]
    fn ranks_by_count_then_recency() {
        let available = slugs(&["opus", "sonnet", "haiku", "gpt-5", "gpt-5-mini"]);
        let usage = u1();
        assert_eq!(
            rank(&usage, "codex", &available, None, None),
            ["gpt-5", "sonnet", "opus", "haiku", "gpt-5-mini"]
        );
        assert_eq!(
            rank(&usage, "codex", &available, Some(2), None),
            ["gpt-5", "sonnet"]
        );
        assert_eq!(
            rank(&usage, "codex", &available, Some(0), None),
            Vec::<String>::new()
        );
    }

    #[test]
    fn filters_by_provider() {
        let available = slugs(&["opus", "gpt-5"]);
        let usage = vec![
            tally("codex", "gpt-5", 10, 10),
            tally("claude", "opus", 1, 5),
        ];
        assert_eq!(rank(&usage, "claude", &available, None, None), ["opus"]);
    }

    #[test]
    fn excluded_and_unavailable_models_never_surface() {
        let available = slugs(&["gpt-5"]);
        let excluded = slugs(&["gpt-5"]);
        let usage = vec![
            tally("codex", "gpt-5", 5, 10),
            tally("codex", "removed", 4, 10),
        ];
        assert_eq!(
            rank(&usage, "codex", &available, None, Some(&excluded)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn empty_usage_and_non_positive_limits_are_empty() {
        let available = slugs(&["opus"]);
        assert_eq!(
            rank(&[], "codex", &available, None, None),
            Vec::<String>::new()
        );
        assert_eq!(
            rank(&[], "codex", &available, Some(-1), None),
            Vec::<String>::new()
        );
    }

    #[test]
    fn zero_counts_drop_and_full_ties_keep_input_order() {
        let available = slugs(&["opus", "haiku", "sonnet"]);
        let usage = vec![
            tally("codex", "opus", 0, 99),
            tally("codex", "haiku", 3, 1),
            tally("codex", "sonnet", 3, 1),
        ];
        assert_eq!(
            rank(&usage, "codex", &available, None, None),
            ["haiku", "sonnet"]
        );
    }
}
