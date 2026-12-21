#![allow(dead_code)]

//! Cursor account usage cache, ported from
//! `packages/provider-cursor/src/server/accountCache.ts`.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::cursor_models::cursor_rate_model;
use crate::usage_record::{UsageProviderKind, UsageRecord, UsageSpeed, UsageTokenTotals};

/// `CursorCredentialSource`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum CursorCredentialSource {
    #[serde(rename = "apiKey")]
    ApiKey {
        #[serde(rename = "apiKey")]
        api_key: String,
    },
}

impl CursorCredentialSource {
    pub fn api_key(&self) -> &str {
        match self {
            Self::ApiKey { api_key } => api_key,
        }
    }
}

pub const CURSOR_ACCOUNT_TTL_MS: f64 = 60_000.0;
pub const REFETCH_OVERLAP_MS: f64 = 3_600_000.0;
pub const CURSOR_MIN_FETCH_SPAN_MS: f64 = 60_000.0;
pub const CURSOR_ACCOUNT_CACHE_FILE_NAME: &str = "usage-cursor-account-cache-v2.json";
pub const CURSOR_ACCOUNT_CACHE_VERSION: i64 = 2;

/// `CursorAccountCache`.
#[derive(Debug, Clone, PartialEq)]
pub struct CursorAccountCache {
    pub account_key: String,
    pub since_ms: f64,
    pub until_ms: f64,
    pub fetched_at_ms: f64,
    pub records: Vec<UsageRecord>,
}

/// `CursorFetchRange`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorFetchRange {
    pub since_ms: f64,
    pub until_ms: f64,
}

/// `isCursorCacheFresh`.
pub fn is_cursor_cache_fresh(
    cache: Option<&CursorAccountCache>,
    now_ms: f64,
    retention_start_ms: f64,
) -> bool {
    cache.is_some_and(|cache| {
        cache.since_ms <= retention_start_ms && now_ms - cache.fetched_at_ms < CURSOR_ACCOUNT_TTL_MS
    })
}

/// `cursorFetchRange`.
pub fn cursor_fetch_range(
    cache: Option<&CursorAccountCache>,
    retention_start_ms: f64,
    now_ms: f64,
    max_span_ms: f64,
) -> CursorFetchRange {
    let Some(cache) = cache else {
        return CursorFetchRange {
            since_ms: retention_start_ms.max(now_ms - max_span_ms),
            until_ms: now_ms,
        };
    };
    if cache.until_ms - REFETCH_OVERLAP_MS < retention_start_ms {
        return CursorFetchRange {
            since_ms: retention_start_ms.max(now_ms - max_span_ms),
            until_ms: now_ms,
        };
    }
    if cache.until_ms < now_ms || cache.since_ms <= retention_start_ms {
        let since_ms = cache.until_ms - REFETCH_OVERLAP_MS.min(max_span_ms / 2.0);
        return CursorFetchRange {
            since_ms,
            until_ms: now_ms.min(since_ms + max_span_ms),
        };
    }
    CursorFetchRange {
        since_ms: retention_start_ms.max(cache.since_ms - max_span_ms),
        until_ms: cache.since_ms,
    }
}

/// `mergeCursorFetch`; returns `(changed, cache)`.
pub fn merge_cursor_fetch(
    cache: Option<&CursorAccountCache>,
    account_key: &str,
    range: &CursorFetchRange,
    fetched: &[UsageRecord],
    now_ms: f64,
    retention_start_ms: f64,
) -> (bool, CursorAccountCache) {
    let in_range = |record: &UsageRecord| {
        record.timestamp_ms >= range.since_ms && record.timestamp_ms <= range.until_ms
    };
    let base =
        cache.filter(|cache| range.since_ms <= cache.until_ms && range.until_ms >= cache.since_ms);
    let older = base.is_some_and(|base| range.until_ms <= base.since_ms);
    let previous: &[UsageRecord] = base.map(|base| base.records.as_slice()).unwrap_or(&[]);
    let added: Vec<UsageRecord> = fetched
        .iter()
        .filter(|record| in_range(record))
        .cloned()
        .collect();
    let mut replaced_keys: Vec<Option<String>> = Vec::new();
    let mut pruned = false;
    for record in previous {
        if in_range(record) {
            if !replaced_keys.contains(&record.dedupe_key) {
                replaced_keys.push(record.dedupe_key.clone());
            }
        } else if record.timestamp_ms < retention_start_ms {
            pruned = true;
        }
    }
    let changed = base.is_none()
        || base.is_some_and(|base| base.since_ms > retention_start_ms)
        || pruned
        || replaced_keys.len() != added.len()
        || added
            .iter()
            .any(|record| !replaced_keys.contains(&record.dedupe_key));
    let records = if changed {
        let kept: Vec<UsageRecord> = previous
            .iter()
            .filter(|record| !in_range(record) && record.timestamp_ms >= retention_start_ms)
            .cloned()
            .collect();
        if older {
            added.into_iter().chain(kept).collect()
        } else {
            kept.into_iter().chain(added).collect()
        }
    } else {
        previous.to_vec()
    };
    let since_source = base.map(|base| base.since_ms.min(range.since_ms));
    let since_ms = retention_start_ms.max(since_source.unwrap_or(range.since_ms));
    let until_ms = if older {
        base.map(|base| base.until_ms).unwrap_or(range.until_ms)
    } else {
        range.until_ms
    };
    (
        changed,
        CursorAccountCache {
            account_key: account_key.to_string(),
            since_ms,
            until_ms,
            fetched_at_ms: now_ms,
            records,
        },
    )
}

/// `SerializedRecord`.
pub type SerializedRecord = (
    f64,
    usize,
    usize,
    f64,
    f64,
    f64,
    f64,
    Option<f64>,
    Option<String>,
);

/// `SerializedAccount`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SerializedAccount {
    pub account_key: String,
    pub since_ms: f64,
    pub until_ms: f64,
    pub fetched_at_ms: f64,
    pub records: Vec<SerializedRecord>,
}

/// `encodeCursorAccountCaches`.
pub fn encode_cursor_account_caches(caches: &[(String, CursorAccountCache)]) -> String {
    let mut strings: Vec<String> = Vec::new();
    let mut indexes: HashMap<String, usize> = HashMap::new();
    let mut intern = |value: &str| -> usize {
        if let Some(index) = indexes.get(value) {
            return *index;
        }
        let index = strings.len();
        strings.push(value.to_string());
        indexes.insert(value.to_string(), index);
        index
    };
    let mut accounts = Map::new();
    for (credential_key, cache) in caches {
        let records: Vec<Value> = cache
            .records
            .iter()
            .map(|record| {
                json!([
                    record.timestamp_ms,
                    intern(&record.model),
                    intern(&record.session_id),
                    record.totals.uncached_input_tokens,
                    record.totals.cached_input_tokens,
                    record.totals.cache_creation_tokens,
                    record.totals.output_tokens,
                    record.reported_cost_usd,
                    record.dedupe_key,
                ])
            })
            .collect();
        accounts.insert(
            credential_key.clone(),
            json!({
                "accountKey": cache.account_key,
                "sinceMs": cache.since_ms,
                "untilMs": cache.until_ms,
                "fetchedAtMs": cache.fetched_at_ms,
                "records": records,
            }),
        );
    }
    json!({
        "version": CURSOR_ACCOUNT_CACHE_VERSION,
        "strings": strings,
        "accounts": Value::Object(accounts),
    })
    .to_string()
}

/// `isFiniteNumber`.
pub fn is_finite_number(value: &Value) -> bool {
    value.as_f64().is_some_and(f64::is_finite)
}

fn number(value: Option<&Value>) -> Option<f64> {
    value
        .filter(|value| is_finite_number(value))
        .and_then(Value::as_f64)
}

fn string_at(strings: &[Value], index: Option<&Value>) -> Option<String> {
    let index = number(index)?;
    if index < 0.0 || index.fract() != 0.0 {
        return None;
    }
    strings
        .get(index as usize)
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn token_total(value: Option<&Value>) -> Option<u64> {
    let value = number(value)?;
    if value < 0.0 || value.fract() != 0.0 || value > u64::MAX as f64 {
        return None;
    }
    Some(value as u64)
}

fn decode_record(row: &Value, strings: &[Value]) -> Option<UsageRecord> {
    let row = row.as_array()?;
    let timestamp_ms = number(row.first())?;
    let model = string_at(strings, row.get(1))?;
    let session_id = string_at(strings, row.get(2))?;
    let uncached = token_total(row.get(3))?;
    let cached = token_total(row.get(4))?;
    let creation = token_total(row.get(5))?;
    let output = token_total(row.get(6))?;
    let cost = match row.get(7) {
        None => return None,
        Some(Value::Null) => None,
        Some(value) => Some(number(Some(value))?),
    };
    let dedupe_key = match row.get(8) {
        None => return None,
        Some(Value::Null) => None,
        Some(Value::String(key)) => Some(key.clone()),
        Some(_) => return None,
    };
    Some(UsageRecord {
        provider: UsageProviderKind::Cursor,
        timestamp_ms,
        rate_model: Some(cursor_rate_model(&model)),
        model,
        session_id,
        totals: UsageTokenTotals {
            uncached_input_tokens: uncached,
            cached_input_tokens: cached,
            cache_creation_tokens: creation,
            output_tokens: output,
            reasoning_tokens: 0,
        },
        cache_creation_1h_tokens: None,
        reported_cost_usd: cost,
        speed: UsageSpeed::Standard,
        unresolved_service_tier_turn_id: None,
        dedupe_key,
    })
}

/// `decodeCursorAccountCaches`.
pub fn decode_cursor_account_caches(document: &Value) -> HashMap<String, CursorAccountCache> {
    let mut caches = HashMap::new();
    let Some(root) = document.as_object() else {
        return caches;
    };
    if number(root.get("version")) != Some(CURSOR_ACCOUNT_CACHE_VERSION as f64) {
        return caches;
    }
    let Some(strings) = root.get("strings").and_then(Value::as_array) else {
        return caches;
    };
    if !strings.iter().all(Value::is_string) {
        return caches;
    }
    let Some(accounts) = root.get("accounts").and_then(Value::as_object) else {
        return caches;
    };
    for (credential_key, raw) in accounts {
        let Some(account) = raw.as_object() else {
            continue;
        };
        let Some(account_key) = account.get("accountKey").and_then(Value::as_str) else {
            continue;
        };
        let (Some(since_ms), Some(until_ms), Some(fetched_at_ms)) = (
            number(account.get("sinceMs")),
            number(account.get("untilMs")),
            number(account.get("fetchedAtMs")),
        ) else {
            continue;
        };
        let Some(raw_records) = account.get("records").and_then(Value::as_array) else {
            continue;
        };
        let mut records = Vec::new();
        let mut valid = true;
        for row in raw_records {
            match decode_record(row, strings) {
                Some(record) => records.push(record),
                None => {
                    valid = false;
                    break;
                }
            }
        }
        if !valid {
            continue;
        }
        caches.insert(
            credential_key.clone(),
            CursorAccountCache {
                account_key: account_key.to_string(),
                since_ms,
                until_ms,
                fetched_at_ms,
                records,
            },
        );
    }
    caches
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const DAY_MS: f64 = 86_400_000.0;

    fn record(timestamp_ms: f64) -> UsageRecord {
        UsageRecord {
            provider: UsageProviderKind::Cursor,
            timestamp_ms,
            model: "claude-fable-5".to_string(),
            rate_model: Some(cursor_rate_model("claude-fable-5")),
            session_id: "conversation-1".to_string(),
            totals: UsageTokenTotals {
                uncached_input_tokens: 0,
                cached_input_tokens: 0,
                cache_creation_tokens: 0,
                output_tokens: 1,
                reasoning_tokens: 0,
            },
            cache_creation_1h_tokens: None,
            reported_cost_usd: None,
            speed: UsageSpeed::Standard,
            unresolved_service_tier_turn_id: None,
            dedupe_key: Some(format!("cursor-account:a:{timestamp_ms}:0")),
        }
    }

    fn make_cache(
        account_key: &str,
        since_ms: f64,
        until_ms: f64,
        fetched_at_ms: f64,
        records: Vec<UsageRecord>,
    ) -> CursorAccountCache {
        CursorAccountCache {
            account_key: account_key.to_string(),
            since_ms,
            until_ms,
            fetched_at_ms,
            records,
        }
    }

    #[test]
    fn reads_only_the_history_the_cache_is_missing() {
        let cache = make_cache(
            "a",
            0.0,
            10.0 * DAY_MS,
            10.0 * DAY_MS,
            vec![record(5.0 * DAY_MS)],
        );
        assert!(is_cursor_cache_fresh(Some(&cache), 10.0 * DAY_MS, 0.0));
        let narrow = make_cache(
            "a",
            DAY_MS,
            10.0 * DAY_MS,
            10.0 * DAY_MS,
            vec![record(5.0 * DAY_MS)],
        );
        assert!(!is_cursor_cache_fresh(Some(&narrow), 10.0 * DAY_MS, 0.0));
        let widened_range = cursor_fetch_range(Some(&narrow), 0.0, 10.0 * DAY_MS, f64::INFINITY);
        assert_eq!(
            widened_range,
            CursorFetchRange {
                since_ms: 0.0,
                until_ms: DAY_MS,
            }
        );
        let (changed, widened) = merge_cursor_fetch(
            Some(&narrow),
            "a",
            &widened_range,
            &cache.records,
            10.0 * DAY_MS,
            0.0,
        );
        assert!(changed);
        assert!(is_cursor_cache_fresh(Some(&widened), 10.0 * DAY_MS, 0.0));
        assert_eq!(
            cursor_fetch_range(Some(&widened), 0.0, 11.0 * DAY_MS, f64::INFINITY),
            CursorFetchRange {
                since_ms: 10.0 * DAY_MS - 3_600_000.0,
                until_ms: 11.0 * DAY_MS,
            }
        );
        let now_ms = 100.0 * DAY_MS;
        let range = cursor_fetch_range(Some(&cache), 10.0 * DAY_MS, now_ms, f64::INFINITY);
        assert_eq!(
            range,
            CursorFetchRange {
                since_ms: 10.0 * DAY_MS,
                until_ms: now_ms,
            }
        );
        let (_, merged) = merge_cursor_fetch(
            Some(&cache),
            "a",
            &range,
            &[record(50.0 * DAY_MS)],
            now_ms,
            10.0 * DAY_MS,
        );
        assert_eq!(
            merged
                .records
                .iter()
                .map(|entry| entry.timestamp_ms)
                .collect::<Vec<_>>(),
            vec![50.0 * DAY_MS]
        );
        assert_eq!(
            cursor_fetch_range(Some(&merged), 11.0 * DAY_MS, now_ms + DAY_MS, f64::INFINITY),
            CursorFetchRange {
                since_ms: now_ms - 3_600_000.0,
                until_ms: now_ms + DAY_MS,
            }
        );
    }

    #[test]
    fn reports_an_edge_that_only_confirms_the_cache_as_unchanged() {
        let cache = make_cache(
            "a",
            0.0,
            10.0 * DAY_MS,
            10.0 * DAY_MS,
            vec![record(DAY_MS), record(10.0 * DAY_MS)],
        );
        let range = cursor_fetch_range(Some(&cache), 0.0, 11.0 * DAY_MS, f64::INFINITY);
        assert!(
            !merge_cursor_fetch(
                Some(&cache),
                "a",
                &range,
                &[record(10.0 * DAY_MS)],
                11.0 * DAY_MS,
                0.0,
            )
            .0
        );
        let (changed, pruned) = merge_cursor_fetch(
            Some(&cache),
            "a",
            &range,
            &[record(10.0 * DAY_MS)],
            11.0 * DAY_MS,
            2.0 * DAY_MS,
        );
        assert!(changed);
        assert_eq!(pruned.records, vec![record(10.0 * DAY_MS)]);
        assert!(
            merge_cursor_fetch(
                Some(&cache),
                "a",
                &range,
                &[record(10.0 * DAY_MS)],
                11.0 * DAY_MS,
                2.0 * DAY_MS,
            )
            .0
        );
        let mut narrowed = cache.clone();
        narrowed.since_ms = DAY_MS;
        narrowed.records = Vec::new();
        assert!(
            merge_cursor_fetch(
                Some(&narrowed),
                "a",
                &CursorFetchRange {
                    since_ms: 0.0,
                    until_ms: 11.0 * DAY_MS,
                },
                &[],
                11.0 * DAY_MS,
                0.0,
            )
            .0
        );
        assert!(
            merge_cursor_fetch(
                Some(&cache),
                "a",
                &range,
                &[record(10.0 * DAY_MS), record(10.5 * DAY_MS)],
                11.0 * DAY_MS,
                0.0,
            )
            .0
        );
    }

    #[test]
    fn encoded_caches_round_trip_and_malformed_accounts_are_dropped() {
        let original = make_cache(
            "a",
            0.0,
            10.0 * DAY_MS,
            10.0 * DAY_MS,
            vec![record(5.0 * DAY_MS)],
        );
        let encoded = encode_cursor_account_caches(&[("a".to_string(), original.clone())]);
        let document: Value = serde_json::from_str(&encoded).expect("json");
        let decoded = decode_cursor_account_caches(&document);
        assert_eq!(decoded.get("a"), Some(&original));
        assert!(
            decode_cursor_account_caches(&json!({"version": 1, "strings": [], "accounts": {}}))
                .is_empty()
        );
        assert!(is_finite_number(&json!(1.5)));
        assert!(!is_finite_number(&json!("1")));
    }
}
