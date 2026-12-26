//! `server.refreshUsageRates`, ported from `UsageService.refreshRates` in
//! `apps/server/src/usage/UsageService.ts`.
//!
//! Node no longer fetches a price table: `refreshRates` only loads the rates saved in
//! `<stateDir>/usage-model-rates.json` and reports the resulting `UsagePricing`. The load is
//! `Effect.cached`, so Node reads that file once per process and later calls report what the
//! first load found, even if the file has since changed. [`RatesCache`] keeps the same
//! once-per-process answer; a rates file [`crate::usage_service::load_saved_rates`] cannot
//! decode exactly hands the request back to Node.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// `WsServerRefreshUsageRatesRpc`'s payload, `Schema.Struct({})`, as Node decodes it: any
/// object. The handler ignores its fields.
pub fn is_valid_input(payload: &Value) -> bool {
    payload.is_object()
}

/// The `UsagePricing` Node reports after its one saved-rates load, per state directory.
#[derive(Default)]
pub struct RatesCache {
    cached: Mutex<Option<(PathBuf, Value)>>,
}

impl RatesCache {
    /// `refreshRates` for `state_dir`: the pricing of the first load in this process.
    /// `None` hands back to Node (a rates file Rust does not decode exactly).
    pub fn pricing(&self, state_dir: &Path) -> Option<Value> {
        let mut cached = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((dir, pricing)) = cached.as_ref()
            && dir == state_dir
        {
            return Some(pricing.clone());
        }
        let pricing = crate::usage_service::load_saved_rates(state_dir)?.pricing;
        *cached = Some((state_dir.to_path_buf(), pricing.clone()));
        Some(pricing)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use std::path::PathBuf;

    fn golden_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/golden/server.refreshUsageRates")
    }

    #[test]
    fn validates_object_payloads_only() {
        assert!(is_valid_input(&json!({})));
        assert!(is_valid_input(&json!({ "anything": 1 })));
        for payload in [json!(null), json!([]), json!("x"), json!(1), json!(true)] {
            assert!(!is_valid_input(&payload), "{payload}");
        }
    }

    /// Node's `refreshRates` on the recorded cases: every case's `usage-model-rates.json`
    /// (absent where `ratesFile` is null) in a fresh state directory, the whole pricing
    /// compared. A case with `ratesFileAfter` rewrites the file and asks the same cache
    /// again, as Node's `Effect.cached` load answers from memory.
    #[test]
    fn refresh_usage_rates_matches_node() {
        let dir = golden_dir();
        let scenario: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("scenario.json")).unwrap())
                .unwrap();
        let golden = std::fs::read_to_string(dir.join("node.ndjson")).unwrap();
        let expected: Vec<Value> = golden
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let cases = scenario["cases"].as_array().unwrap();
        assert_eq!(cases.len(), expected.len(), "golden cases");
        for (case, want) in cases.iter().zip(&expected) {
            assert_eq!(case["name"], want["name"]);
            let temp = tempfile::tempdir().unwrap();
            let state_dir = temp.path();
            let write = |content: &Value| {
                if let Some(raw) = content.as_str() {
                    std::fs::write(state_dir.join("usage-model-rates.json"), raw).unwrap();
                }
            };
            write(&case["ratesFile"]);
            let cache = RatesCache::default();
            assert_eq!(
                cache.pricing(state_dir),
                Some(want["pricing"].clone()),
                "{}",
                case["name"]
            );
            if let Some(after) = case.get("ratesFileAfter") {
                write(after);
                assert_eq!(
                    cache.pricing(state_dir),
                    Some(want["pricingAfter"].clone()),
                    "{} after rewrite",
                    case["name"]
                );
            }
        }
    }

    #[test]
    fn hands_back_rates_rust_cannot_decode_exactly() {
        let temp = tempfile::tempdir().unwrap();
        let cache = RatesCache::default();
        // A fractional fetchedAtMs: Node formats it, Rust hands back.
        std::fs::write(
            temp.path().join("usage-model-rates.json"),
            r#"{"fetchedAtMs":1.5,"document":{"m":{"input_cost_per_token":1,"output_cost_per_token":1}}}"#,
        )
        .unwrap();
        assert_eq!(cache.pricing(temp.path()), None);
        // No document: not the cache file's shape.
        std::fs::write(
            temp.path().join("usage-model-rates.json"),
            r#"{"fetchedAtMs":1}"#,
        )
        .unwrap();
        assert_eq!(cache.pricing(temp.path()), None);
    }

    #[test]
    fn a_new_cache_rereads_but_same_cache_does_not() {
        let temp = tempfile::tempdir().unwrap();
        let write = |models: usize| {
            let document: serde_json::Map<String, Value> = (0..models)
                .map(|index| {
                    (
                        format!("model-{index}"),
                        json!({ "input_cost_per_token": 1, "output_cost_per_token": 2 }),
                    )
                })
                .collect();
            std::fs::write(
                temp.path().join("usage-model-rates.json"),
                json!({ "fetchedAtMs": 1, "document": document }).to_string(),
            )
            .unwrap();
        };
        write(1);
        let cache = RatesCache::default();
        assert_eq!(cache.pricing(temp.path()).unwrap()["knownModels"], 1);
        write(2);
        assert_eq!(cache.pricing(temp.path()).unwrap()["knownModels"], 1);
        assert_eq!(
            RatesCache::default().pricing(temp.path()).unwrap()["knownModels"],
            2
        );
    }
}
