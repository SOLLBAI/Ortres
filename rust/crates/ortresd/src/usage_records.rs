#![allow(dead_code)]
use crate::usage_pricing::{PricedRecord, UsageSpeed, UsageTokenTotals};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, PartialEq)]
pub struct UsageRecord {
    pub provider: String,
    pub timestamp_ms: i64,
    pub model: String,
    pub rate_model: Option<String>,
    pub session_id: String,
    pub totals: UsageTokenTotals,
    pub cache_creation_1h_tokens: Option<u64>,
    pub reported_cost_usd: Option<f64>,
    pub speed: UsageSpeed,
    pub unresolved_service_tier_turn_id: Option<String>,
    pub dedupe_key: Option<String>,
}

impl UsageRecord {
    pub fn priced(&self) -> PricedRecord {
        PricedRecord {
            model: self.model.clone(),
            rate_model: self.rate_model.clone(),
            totals: self.totals,
            cache_creation_1h_tokens: self.cache_creation_1h_tokens,
            speed: self.speed,
            reported_cost_usd: self.reported_cost_usd,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageModelSelector {
    pub provider: Option<String>,
    pub model: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageModelFilter {
    pub include: Option<Vec<UsageModelSelector>>,
    pub exclude: Option<Vec<UsageModelSelector>>,
}

impl UsageModelFilter {
    pub fn to_json(&self) -> Value {
        let mut map = serde_json::Map::new();
        if let Some(include) = &self.include {
            let arr: Vec<Value> = include
                .iter()
                .map(|sel| {
                    let mut m = serde_json::Map::new();
                    if let Some(provider) = &sel.provider {
                        m.insert("provider".to_owned(), Value::String(provider.clone()));
                    }
                    m.insert("model".to_owned(), Value::String(sel.model.clone()));
                    Value::Object(m)
                })
                .collect();
            map.insert("include".to_owned(), Value::Array(arr));
        }
        if let Some(exclude) = &self.exclude {
            let arr: Vec<Value> = exclude
                .iter()
                .map(|sel| {
                    let mut m = serde_json::Map::new();
                    if let Some(provider) = &sel.provider {
                        m.insert("provider".to_owned(), Value::String(provider.clone()));
                    }
                    m.insert("model".to_owned(), Value::String(sel.model.clone()));
                    Value::Object(m)
                })
                .collect();
            map.insert("exclude".to_owned(), Value::Array(arr));
        }
        Value::Object(map)
    }
}

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}' | '\u{20}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

pub fn resolve_model_aliases(aliases: &[(String, String)]) -> HashMap<String, String> {
    let mut alias_map: BTreeMap<String, String> = BTreeMap::new();
    // Treat as JS object: keep first position, later duplicate key replaces value
    // BTreeMap will keep sorted order, but we need first position order for path? Actually memo handles path and first position via insertion order of first appearance
    // The spec: treat aliases as JS object (a later duplicate key replaces earlier value; keys keep first position)
    // So we need to iterate aliases in order, keeping first position of keys, last value
    // Using BTreeMap for alias lookup, but we also need order of models for iteration? The algorithm iterates over models in order (in order of appearance of alias keys?)
    // Actually spec: For each model (in order) not yet in memo...
    // Model order is order of keys in JS object (first appearance order)
    // So we need to preserve order of first appearance
    // We'll build ordered keys list preserving first appearance

    let mut ordered_keys: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (k, v) in aliases {
        if !seen.contains(k) {
            seen.insert(k.clone());
            ordered_keys.push(k.clone());
        }
        alias_map.insert(k.clone(), v.clone());
    }

    let mut memo: HashMap<String, Option<String>> = HashMap::new();
    for model in &ordered_keys {
        if memo.contains_key(model) {
            continue;
        }
        let mut path: Vec<String> = Vec::new();
        let mut target = model.clone();
        while alias_map.contains_key(&target) && !memo.contains_key(&target) {
            path.push(target.clone());
            memo.insert(target.clone(), None);
            if let Some(next) = alias_map.get(&target) {
                target = next.clone();
            } else {
                break;
            }
        }
        let terminal: Option<String> = if alias_map.contains_key(&target) {
            memo.get(&target).cloned().unwrap_or(None)
        } else {
            Some(target)
        };
        for a in &path {
            memo.insert(a.clone(), terminal.clone());
        }
    }

    let mut result = HashMap::new();
    for (k, v) in memo {
        if let Some(t) = v {
            result.insert(k, t);
        }
    }
    result
}

fn canonical_selectors(selectors: Vec<UsageModelSelector>) -> Vec<UsageModelSelector> {
    let mut map: BTreeMap<String, (String, UsageModelSelector)> = BTreeMap::new();
    for sel in selectors {
        let provider_json = match &sel.provider {
            Some(p) => serde_json::to_string(&Value::String(p.clone()))
                .unwrap_or_else(|_| "null".to_owned()),
            None => "null".to_owned(),
        };
        let model_json = serde_json::to_string(&Value::String(sel.model.clone()))
            .unwrap_or_else(|_| "\"\"".to_owned());
        let key = format!("[{},{}]", provider_json, model_json);
        // Keep position of first, value of last
        if let Some((existing_key, _)) = map.get(&key) {
            // Keep existing key position, replace value
            map.insert(key.clone(), (existing_key.clone(), sel));
        } else {
            map.insert(key.clone(), (key.clone(), sel));
        }
    }
    let mut entries: Vec<(String, UsageModelSelector)> =
        map.into_iter().map(|(_, (k, v))| (k, v)).collect();
    entries.sort_by(|(k1, _), (k2, _)| k1.encode_utf16().cmp(k2.encode_utf16()));
    entries.into_iter().map(|(_, v)| v).collect()
}

pub fn canonical_model_filter(filter: Option<&UsageModelFilter>) -> Option<UsageModelFilter> {
    let f = filter?;
    let include = f
        .include
        .as_ref()
        .map(|inc| canonical_selectors(inc.clone()));
    let exclude = match &f.exclude {
        Some(ex) if !ex.is_empty() => Some(canonical_selectors(ex.clone())),
        _ => None,
    };
    if include.is_none() && exclude.is_none() {
        return None;
    }
    Some(UsageModelFilter { include, exclude })
}

pub fn keeps_usage_record(filter: Option<&UsageModelFilter>, record: &UsageRecord) -> bool {
    let Some(f) = filter else {
        return true;
    };
    let m = js_trim(&record.model);
    let matches_selector = |sel: &UsageModelSelector| {
        sel.model == m
            && (sel.provider.is_none() || sel.provider.as_deref() == Some(&record.provider))
    };
    let keep_include = match &f.include {
        None => true,
        Some(inc) => {
            if inc.is_empty() {
                false
            } else {
                inc.iter().any(matches_selector)
            }
        }
    };
    if !keep_include {
        return false;
    }
    if let Some(exclude) = &f.exclude
        && exclude.iter().any(matches_selector)
    {
        return false;
    }
    true
}

pub fn is_local_usage_model(model: &str, local_models: &HashSet<String>) -> bool {
    let key = js_trim(model).to_lowercase();
    let mut keys = vec![key.clone()];
    if let Some(idx) = key.rfind('/')
        && idx + 1 < key.len()
    {
        keys.push(key[idx + 1..].to_owned());
    }
    keys.iter().any(|k| local_models.contains(k))
}

pub fn merge_usage_copies(held: &UsageRecord, copy: &UsageRecord) -> UsageRecord {
    let reported = match (held.reported_cost_usd, copy.reported_cost_usd) {
        (None, None) => None,
        (Some(h), None) => Some(h),
        (None, Some(c)) => Some(c),
        (Some(h), Some(c)) => Some(h.max(c)),
    };

    let held_totals = &held.totals;
    let copy_totals = &copy.totals;

    let same_reported = match (held.reported_cost_usd, reported) {
        (None, None) => true,
        (Some(a), Some(b)) => a == b,
        _ => false,
    };

    if copy_totals.uncached_input_tokens <= held_totals.uncached_input_tokens
        && copy_totals.cached_input_tokens <= held_totals.cached_input_tokens
        && copy_totals.cache_creation_tokens <= held_totals.cache_creation_tokens
        && copy_totals.output_tokens <= held_totals.output_tokens
        && copy_totals.reasoning_tokens <= held_totals.reasoning_tokens
        && copy.cache_creation_1h_tokens.unwrap_or(0) <= held.cache_creation_1h_tokens.unwrap_or(0)
        && same_reported
    {
        return held.clone();
    }

    let max_1h = held
        .cache_creation_1h_tokens
        .unwrap_or(0)
        .max(copy.cache_creation_1h_tokens.unwrap_or(0));
    let cache_1h = if max_1h > 0 {
        Some(max_1h)
    } else {
        held.cache_creation_1h_tokens
    };

    UsageRecord {
        provider: held.provider.clone(),
        timestamp_ms: held.timestamp_ms,
        model: held.model.clone(),
        rate_model: held.rate_model.clone(),
        session_id: held.session_id.clone(),
        totals: UsageTokenTotals {
            uncached_input_tokens: held_totals
                .uncached_input_tokens
                .max(copy_totals.uncached_input_tokens),
            cached_input_tokens: held_totals
                .cached_input_tokens
                .max(copy_totals.cached_input_tokens),
            cache_creation_tokens: held_totals
                .cache_creation_tokens
                .max(copy_totals.cache_creation_tokens),
            output_tokens: held_totals.output_tokens.max(copy_totals.output_tokens),
            reasoning_tokens: held_totals
                .reasoning_tokens
                .max(copy_totals.reasoning_tokens),
        },
        cache_creation_1h_tokens: cache_1h,
        reported_cost_usd: reported,
        speed: held.speed,
        unresolved_service_tier_turn_id: held.unresolved_service_tier_turn_id.clone(),
        dedupe_key: held.dedupe_key.clone(),
    }
}

pub fn smallest_grok_copy(held: &UsageRecord, copy: &UsageRecord) -> UsageRecord {
    let reported = match (held.reported_cost_usd, copy.reported_cost_usd) {
        (None, None) => None,
        (None, Some(c)) => Some(c),
        (Some(h), None) => Some(h),
        (Some(h), Some(c)) => Some(h.min(c)),
    };

    UsageRecord {
        provider: held.provider.clone(),
        timestamp_ms: held.timestamp_ms,
        model: held.model.clone(),
        rate_model: held.rate_model.clone(),
        session_id: held.session_id.clone(),
        totals: UsageTokenTotals {
            uncached_input_tokens: held
                .totals
                .uncached_input_tokens
                .min(copy.totals.uncached_input_tokens),
            cached_input_tokens: held
                .totals
                .cached_input_tokens
                .min(copy.totals.cached_input_tokens),
            cache_creation_tokens: held
                .totals
                .cache_creation_tokens
                .min(copy.totals.cache_creation_tokens),
            output_tokens: held.totals.output_tokens.min(copy.totals.output_tokens),
            reasoning_tokens: held
                .totals
                .reasoning_tokens
                .min(copy.totals.reasoning_tokens),
        },
        cache_creation_1h_tokens: held.cache_creation_1h_tokens,
        reported_cost_usd: reported,
        speed: held.speed,
        unresolved_service_tier_turn_id: held.unresolved_service_tier_turn_id.clone(),
        dedupe_key: held.dedupe_key.clone(),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::usage_pricing::{UsageSpeed, UsageTokenTotals};

    fn t(
        uncached: u64,
        cached: u64,
        cache_write: u64,
        output: u64,
        reasoning: u64,
    ) -> UsageTokenTotals {
        UsageTokenTotals {
            uncached_input_tokens: uncached,
            cached_input_tokens: cached,
            cache_creation_tokens: cache_write,
            output_tokens: output,
            reasoning_tokens: reasoning,
        }
    }

    fn r(totals: UsageTokenTotals, reported: Option<f64>, h1: Option<u64>) -> UsageRecord {
        UsageRecord {
            provider: "claude".to_owned(),
            timestamp_ms: 1,
            model: "m".to_owned(),
            rate_model: None,
            session_id: "s1".to_owned(),
            totals,
            cache_creation_1h_tokens: h1,
            reported_cost_usd: reported,
            speed: UsageSpeed::Standard,
            unresolved_service_tier_turn_id: None,
            dedupe_key: Some("k".to_owned()),
        }
    }

    #[test]
    fn resolve_aliases() {
        let aliases = vec![
            ("a".to_owned(), "b".to_owned()),
            ("b".to_owned(), "c".to_owned()),
            ("x".to_owned(), "y".to_owned()),
        ];
        let res = resolve_model_aliases(&aliases);
        assert_eq!(res.get("a"), Some(&"c".to_owned()));
        assert_eq!(res.get("b"), Some(&"c".to_owned()));
        assert_eq!(res.get("x"), Some(&"y".to_owned()));

        let aliases = vec![
            ("a".to_owned(), "b".to_owned()),
            ("b".to_owned(), "a".to_owned()),
            ("c".to_owned(), "a".to_owned()),
            ("d".to_owned(), "e".to_owned()),
        ];
        let res = resolve_model_aliases(&aliases);
        assert_eq!(res.len(), 1);
        assert_eq!(res.get("d"), Some(&"e".to_owned()));

        let aliases = vec![
            ("s".to_owned(), "s".to_owned()),
            ("t".to_owned(), "u".to_owned()),
            ("u".to_owned(), "v".to_owned()),
            ("v".to_owned(), "t".to_owned()),
            ("w".to_owned(), "t".to_owned()),
        ];
        let res = resolve_model_aliases(&aliases);
        assert!(res.is_empty());

        assert!(resolve_model_aliases(&[]).is_empty());
    }

    #[test]
    fn canonical_filter() {
        assert_eq!(canonical_model_filter(None), None);
        assert_eq!(
            canonical_model_filter(Some(&UsageModelFilter {
                include: None,
                exclude: None
            })),
            None
        );
        assert_eq!(
            canonical_model_filter(Some(&UsageModelFilter {
                include: None,
                exclude: Some(vec![])
            })),
            None
        );
        assert_eq!(
            canonical_model_filter(Some(&UsageModelFilter {
                include: Some(vec![]),
                exclude: None
            }))
            .unwrap()
            .include
            .unwrap()
            .len(),
            0
        );

        let filter = UsageModelFilter {
            include: Some(vec![
                UsageModelSelector {
                    provider: None,
                    model: "b".to_owned(),
                },
                UsageModelSelector {
                    provider: Some("codex".to_owned()),
                    model: "a".to_owned(),
                },
                UsageModelSelector {
                    provider: None,
                    model: "a".to_owned(),
                },
                UsageModelSelector {
                    provider: Some("claude".to_owned()),
                    model: "a".to_owned(),
                },
                UsageModelSelector {
                    provider: None,
                    model: "b".to_owned(),
                },
            ]),
            exclude: Some(vec![
                UsageModelSelector {
                    provider: None,
                    model: "z".to_owned(),
                },
                UsageModelSelector {
                    provider: Some("x".to_owned()),
                    model: "z".to_owned(),
                },
            ]),
        };
        let canon = canonical_model_filter(Some(&filter)).unwrap();
        assert_eq!(
            serde_json::to_string(&canon.to_json()).unwrap(),
            r#"{"include":[{"provider":"claude","model":"a"},{"provider":"codex","model":"a"},{"model":"a"},{"model":"b"}],"exclude":[{"provider":"x","model":"z"},{"model":"z"}]}"#
        );

        let filter = UsageModelFilter {
            include: Some(vec![
                UsageModelSelector {
                    provider: None,
                    model: "\u{ffff}".to_owned(),
                },
                UsageModelSelector {
                    provider: None,
                    model: "\u{1F600}".to_owned(),
                },
                UsageModelSelector {
                    provider: None,
                    model: "é".to_owned(),
                },
                UsageModelSelector {
                    provider: None,
                    model: "Z".to_owned(),
                },
                UsageModelSelector {
                    provider: None,
                    model: "a\"b".to_owned(),
                },
                UsageModelSelector {
                    provider: None,
                    model: "a\nb".to_owned(),
                },
            ]),
            exclude: None,
        };
        let canon = canonical_model_filter(Some(&filter)).unwrap();
        let models: Vec<String> = canon
            .include
            .unwrap()
            .into_iter()
            .map(|s| s.model)
            .collect();
        assert_eq!(models, vec!["Z", "a\"b", "a\nb", "é", "😀", "\u{ffff}"]);
    }

    #[test]
    fn keeps_record() {
        let record = UsageRecord {
            provider: "codex".to_owned(),
            timestamp_ms: 1,
            model: "a".to_owned(),
            rate_model: None,
            session_id: "s".to_owned(),
            totals: t(0, 0, 0, 0, 0),
            cache_creation_1h_tokens: None,
            reported_cost_usd: None,
            speed: UsageSpeed::Standard,
            unresolved_service_tier_turn_id: None,
            dedupe_key: None,
        };
        assert!(keeps_usage_record(None, &record));
        assert!(keeps_usage_record(
            Some(&UsageModelFilter {
                include: Some(vec![UsageModelSelector {
                    provider: None,
                    model: "a".to_owned()
                }]),
                exclude: None
            }),
            &UsageRecord {
                model: " a ".to_owned(),
                ..record.clone()
            }
        ));
        assert!(!keeps_usage_record(
            Some(&UsageModelFilter {
                include: Some(vec![UsageModelSelector {
                    provider: Some("claude".to_owned()),
                    model: "a".to_owned()
                }]),
                exclude: None
            }),
            &record
        ));
        assert!(!keeps_usage_record(
            Some(&UsageModelFilter {
                include: None,
                exclude: Some(vec![UsageModelSelector {
                    provider: None,
                    model: "a".to_owned()
                }])
            }),
            &record
        ));
        assert!(!keeps_usage_record(
            Some(&UsageModelFilter {
                include: Some(vec![UsageModelSelector {
                    provider: None,
                    model: "a".to_owned()
                }]),
                exclude: Some(vec![UsageModelSelector {
                    provider: Some("codex".to_owned()),
                    model: "a".to_owned()
                }])
            }),
            &record
        ));
        assert!(!keeps_usage_record(
            Some(&UsageModelFilter {
                include: Some(vec![]),
                exclude: None
            }),
            &record
        ));
        assert!(!keeps_usage_record(
            Some(&UsageModelFilter {
                include: Some(vec![UsageModelSelector {
                    provider: None,
                    model: " a".to_owned()
                }]),
                exclude: None
            }),
            &record
        ));
    }

    #[test]
    fn local_model() {
        let mut set = HashSet::new();
        set.insert("qwen3-8b".to_owned());
        assert!(is_local_usage_model(" Qwen/Qwen3-8B ", &set));
        let mut set = HashSet::new();
        set.insert("ollama/llama3".to_owned());
        assert!(is_local_usage_model("ollama/llama3", &set));
        assert!(!is_local_usage_model("llama3", &set));
        let mut set = HashSet::new();
        set.insert("c".to_owned());
        assert!(is_local_usage_model("a/b/c", &set));
        let mut set = HashSet::new();
        set.insert("b/c".to_owned());
        assert!(!is_local_usage_model("a/b/c", &set));
    }

    #[test]
    fn merge_copies() {
        let held = r(t(10, 20, 30, 40, 5), None, None);
        let copy = UsageRecord {
            model: "other".to_owned(),
            session_id: "s2".to_owned(),
            timestamp_ms: 9,
            ..r(t(5, 20, 1, 40, 5), None, None)
        };
        assert_eq!(merge_usage_copies(&held, &copy), held);

        let copy2 = r(t(11, 0, 0, 0, 0), None, Some(7));
        let merged = merge_usage_copies(&held, &copy2);
        assert_eq!(merged.totals, t(11, 20, 30, 40, 5));
        assert_eq!(merged.cache_creation_1h_tokens, Some(7));
        assert_eq!(merged.reported_cost_usd, None);

        let held = r(t(10, 20, 30, 40, 5), Some(0.2), None);
        let copy = r(t(1, 1, 1, 1, 1), Some(0.3), None);
        let merged = merge_usage_copies(&held, &copy);
        assert_eq!(merged.totals, t(10, 20, 30, 40, 5));
        assert_eq!(merged.reported_cost_usd, Some(0.3));

        let held = r(t(10, 20, 30, 40, 5), Some(0.2), None);
        let copy = r(t(1, 1, 1, 1, 1), None, None);
        let merged = merge_usage_copies(&held, &copy);
        assert_eq!(merged, held);

        let held = r(t(10, 20, 30, 40, 5), None, None);
        let copy = r(t(1, 1, 1, 1, 1), Some(0.1), None);
        let merged = merge_usage_copies(&held, &copy);
        assert_eq!(merged.reported_cost_usd, Some(0.1));

        let held = r(t(10, 20, 30, 40, 5), None, Some(3));
        let copy = r(t(1, 1, 1, 1, 1), None, Some(2));
        let merged = merge_usage_copies(&held, &copy);
        assert_eq!(merged.cache_creation_1h_tokens, Some(3));
        assert_eq!(merged, held);

        let held = r(t(10, 20, 30, 40, 5), None, Some(0));
        let copy = r(t(11, 1, 1, 1, 1), None, Some(0));
        let merged = merge_usage_copies(&held, &copy);
        assert_eq!(merged.totals, t(11, 20, 30, 40, 5));
        assert_eq!(merged.cache_creation_1h_tokens, Some(0));
    }

    #[test]
    fn smallest_copy() {
        let held = r(t(10, 20, 30, 40, 5), Some(0.2), Some(4));
        let copy = r(t(12, 2, 30, 50, 1), Some(0.1), None);
        let merged = smallest_grok_copy(&held, &copy);
        assert_eq!(merged.totals, t(10, 2, 30, 40, 1));
        assert_eq!(merged.reported_cost_usd, Some(0.1));
        assert_eq!(merged.cache_creation_1h_tokens, Some(4));

        let held = r(t(10, 20, 30, 40, 5), None, None);
        let copy = r(t(12, 2, 30, 50, 1), Some(0.1), None);
        let merged = smallest_grok_copy(&held, &copy);
        assert_eq!(merged.totals, t(10, 2, 30, 40, 1));
        assert_eq!(merged.reported_cost_usd, Some(0.1));
        assert_eq!(merged.cache_creation_1h_tokens, None);
    }
}
