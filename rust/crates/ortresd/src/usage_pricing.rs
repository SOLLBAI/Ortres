#![allow(dead_code)]

use std::collections::HashMap;

use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TokenRates {
    pub input_cost_per_token: f64,
    pub output_cost_per_token: f64,
    /// Null when unpublished; cost estimation falls back to input pricing while savings stay
    /// unknown.
    pub cache_read_cost_per_token: Option<f64>,
    pub cache_creation_cost_per_token: f64,
    pub cache_creation_1h_cost_per_token: f64,
}

impl TokenRates {
    fn effective_cache_read(&self) -> f64 {
        self.cache_read_cost_per_token
            .unwrap_or(self.input_cost_per_token)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpeedRates {
    pub standard: TokenRates,
    pub fast: Option<TokenRates>,
    pub ultrafast: Option<TokenRates>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ContextTier {
    pub threshold_tokens: u64,
    pub rate: SpeedRates,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelRate {
    pub speeds: SpeedRates,
    /// Sorted by descending threshold.
    pub context_tiers: Vec<ContextTier>,
}

/// A JS `Map`: insertion-ordered; setting an existing key replaces the value in place.
#[derive(Debug, Clone, Default)]
pub struct RateTable {
    entries: Vec<(String, ModelRate)>,
    index: HashMap<String, usize>,
}

impl RateTable {
    pub fn get(&self, key: &str) -> Option<&ModelRate> {
        let at = self.index.get(key)?;
        self.entries.get(*at).map(|(_, rate)| rate)
    }

    pub fn keys(&self) -> Vec<&str> {
        self.entries.iter().map(|(key, _)| key.as_str()).collect()
    }

    fn contains_key(&self, key: &str) -> bool {
        self.index.contains_key(key)
    }

    fn insert(&mut self, key: String, rate: ModelRate) {
        if let Some(at) = self.index.get(&key).copied() {
            if let Some(entry) = self.entries.get_mut(at) {
                entry.1 = rate;
            }
            return;
        }
        let at = self.entries.len();
        self.entries.push((key.clone(), rate));
        self.index.insert(key, at);
    }
}

/// `UsageModelPriceOverride`.
#[derive(Debug, Clone, PartialEq)]
pub struct PriceOverride {
    pub input_cost_per_million_tokens: f64,
    pub output_cost_per_million_tokens: f64,
    pub cache_read_cost_per_million_tokens: Option<f64>,
    pub cache_write_cost_per_million_tokens: Option<f64>,
}

fn js_is_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(js_is_space)
}

/// `createOverrideRateTable`, entries in settings order.
pub fn override_rate_table(overrides: &[(String, PriceOverride)]) -> RateTable {
    let mut table = RateTable::default();
    for (model, prices) in overrides {
        let cache_creation = (prices
            .cache_write_cost_per_million_tokens
            .unwrap_or(prices.input_cost_per_million_tokens))
            / 1_000_000.0;
        let rate = ModelRate {
            speeds: SpeedRates {
                standard: TokenRates {
                    input_cost_per_token: prices.input_cost_per_million_tokens / 1_000_000.0,
                    output_cost_per_token: prices.output_cost_per_million_tokens / 1_000_000.0,
                    cache_read_cost_per_token: Some(
                        (prices
                            .cache_read_cost_per_million_tokens
                            .unwrap_or(prices.input_cost_per_million_tokens))
                            / 1_000_000.0,
                    ),
                    cache_creation_cost_per_token: cache_creation,
                    cache_creation_1h_cost_per_token: cache_creation,
                },
                fast: None,
                ultrafast: None,
            },
            context_tiers: Vec::new(),
        };
        table.insert(js_trim(model).to_owned(), rate);
    }
    table
}

fn finite_number(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => number.as_f64().filter(|value| value.is_finite()),
        _ => None,
    }
}

fn read_token_rates(
    entry: &Map<String, Value>,
    suffix: &str,
    standard: Option<&TokenRates>,
    output_fallback: Option<f64>,
) -> Option<TokenRates> {
    let input = finite_number(entry.get(&format!("input_cost_per_token{suffix}")))?;
    let output =
        finite_number(entry.get(&format!("output_cost_per_token{suffix}"))).or(output_fallback)?;
    let cache_rate = |name: &str, standard_value: Option<f64>, fallback: f64| -> f64 {
        if let Some(explicit) = finite_number(entry.get(&format!("{name}{suffix}"))) {
            return explicit;
        }
        match (standard, standard_value) {
            (Some(standard), Some(standard_value)) if standard.input_cost_per_token > 0.0 => {
                (standard_value / standard.input_cost_per_token) * input
            }
            _ => fallback,
        }
    };
    let cache_creation_cost_per_token = cache_rate(
        "cache_creation_input_token_cost",
        standard.map(|rates| rates.cache_creation_cost_per_token),
        input,
    );
    let cache_read_cost_per_token =
        finite_number(entry.get(&format!("cache_read_input_token_cost{suffix}"))).or_else(|| {
            standard.and_then(|standard| {
                let standard_read = standard.cache_read_cost_per_token?;
                (standard.input_cost_per_token > 0.0)
                    .then_some((standard_read / standard.input_cost_per_token) * input)
            })
        });
    let cache_creation_1h_cost_per_token = cache_rate(
        "cache_creation_input_token_cost_above_1hr",
        standard.map(|rates| rates.cache_creation_1h_cost_per_token),
        cache_creation_cost_per_token,
    );
    Some(TokenRates {
        input_cost_per_token: input,
        output_cost_per_token: output,
        cache_read_cost_per_token,
        cache_creation_cost_per_token,
        cache_creation_1h_cost_per_token,
    })
}

fn scale_token_rates(rates: &TokenRates, multiple: f64) -> TokenRates {
    TokenRates {
        input_cost_per_token: rates.input_cost_per_token * multiple,
        output_cost_per_token: rates.output_cost_per_token * multiple,
        cache_read_cost_per_token: rates
            .cache_read_cost_per_token
            .map(|cache_read| cache_read * multiple),
        cache_creation_cost_per_token: rates.cache_creation_cost_per_token * multiple,
        cache_creation_1h_cost_per_token: rates.cache_creation_1h_cost_per_token * multiple,
    }
}

fn fast_multiplier(entry: &Map<String, Value>) -> Option<f64> {
    let Some(Value::Object(specific)) = entry.get("provider_specific_entry") else {
        return None;
    };
    let fast = finite_number(specific.get("fast"))?;
    if fast > 0.0 { Some(fast) } else { None }
}

fn read_speed_rates(entry: &Map<String, Value>, standard: &TokenRates, suffix: &str) -> SpeedRates {
    let fast = match fast_multiplier(entry) {
        Some(multiple) => Some(scale_token_rates(standard, multiple)),
        None => read_token_rates(entry, &format!("{suffix}_priority"), Some(standard), None),
    };
    let ultrafast = read_token_rates(entry, &format!("{suffix}_ultrafast"), Some(standard), None);
    SpeedRates {
        standard: *standard,
        fast,
        ultrafast,
    }
}

fn context_tier_threshold(key: &str) -> Option<&str> {
    let rest = key.strip_prefix("input_cost_per_token_above_")?;
    let digits_len = rest
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits_len == 0 || digits_len > 7 {
        return None;
    }
    let digits = rest.get(..digits_len)?;
    let after_digits = rest.get(digits_len..)?;
    let tail = after_digits.strip_prefix("k_tokens")?;
    if tail.is_empty() || tail == "_priority" || tail == "_ultrafast" {
        Some(digits)
    } else {
        None
    }
}

fn read_context_tiers(entry: &Map<String, Value>, base: &TokenRates) -> Vec<ContextTier> {
    let mut thresholds: Vec<String> = Vec::new();
    for key in entry.keys() {
        if let Some(threshold) = context_tier_threshold(key) {
            let threshold = threshold.to_owned();
            if !thresholds.contains(&threshold) {
                thresholds.push(threshold);
            }
        }
    }
    let mut tiers: Vec<ContextTier> = thresholds
        .into_iter()
        .map(|threshold| {
            let suffix = format!("_above_{threshold}k_tokens");
            let standard =
                read_token_rates(entry, &suffix, Some(base), Some(base.output_cost_per_token))
                    .unwrap_or(*base);
            let threshold_tokens = threshold
                .bytes()
                .fold(0u64, |acc, byte| acc * 10 + u64::from(byte - b'0'))
                * 1_000;
            let rate = read_speed_rates(entry, &standard, &suffix);
            ContextTier {
                threshold_tokens,
                rate,
            }
        })
        .collect();
    tiers.sort_by_key(|tier| std::cmp::Reverse(tier.threshold_tokens));
    tiers
}

fn is_first_party_provider(name: &str) -> bool {
    matches!(
        name,
        "anthropic" | "deepseek" | "gemini" | "meta" | "mistral" | "openai" | "xai"
    )
}

fn canonical_array_index(key: &str) -> Option<u32> {
    let bytes = key.as_bytes();
    if bytes.is_empty() || !bytes.iter().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if bytes.len() > 1 && bytes[0] == b'0' {
        return None;
    }
    let value: u64 = key.parse().ok()?;
    if value < 4_294_967_295 {
        Some(value as u32)
    } else {
        None
    }
}

fn object_entries_in_js_order(object: &Map<String, Value>) -> Vec<(&str, &Value)> {
    let mut numeric: Vec<(u32, &str, &Value)> = Vec::new();
    let mut others: Vec<(&str, &Value)> = Vec::new();
    for (key, value) in object {
        if let Some(index) = canonical_array_index(key) {
            numeric.push((index, key.as_str(), value));
        } else {
            others.push((key.as_str(), value));
        }
    }
    numeric.sort_by_key(|(index, _, _)| *index);
    let mut ordered = Vec::with_capacity(numeric.len() + others.len());
    for (_, key, value) in numeric {
        ordered.push((key, value));
    }
    ordered.extend(others);
    ordered
}

struct AliasCandidate {
    rate: Option<ModelRate>,
    first_party: bool,
}

/// `parseRateTable`.
pub fn parse_rate_table(document: &Value) -> RateTable {
    let mut table = RateTable::default();
    let Some(object) = document.as_object() else {
        return table;
    };

    for (name, raw) in object_entries_in_js_order(object) {
        let Some(entry) = raw.as_object() else {
            continue;
        };
        let Some(standard) = read_token_rates(entry, "", None, None) else {
            continue;
        };
        let key = normalize_rate_key(name);
        if key.is_empty() {
            continue;
        }
        let speeds = read_speed_rates(entry, &standard, "");
        let context_tiers = read_context_tiers(entry, &standard);
        table.insert(
            key,
            ModelRate {
                speeds,
                context_tiers,
            },
        );
    }

    let mut candidates: Vec<(String, AliasCandidate)> = Vec::new();
    let mut candidate_index: HashMap<String, usize> = HashMap::new();
    for (key, rate) in &table.entries {
        let slash = key.find('/');
        let alias = match slash {
            Some(_) => bare_model_name(key),
            None => bedrock_base_model_name(key),
        };
        if alias.is_empty() || alias == key || table.contains_key(alias) {
            continue;
        }
        let first_party =
            slash.is_some_and(|at| key.get(..at).is_some_and(is_first_party_provider));
        match candidate_index.get(alias).copied() {
            None => {
                let at = candidates.len();
                candidates.push((
                    alias.to_owned(),
                    AliasCandidate {
                        rate: Some(rate.clone()),
                        first_party,
                    },
                ));
                candidate_index.insert(alias.to_owned(), at);
            }
            Some(at) => {
                let (held_has_rate, held_first_party) = candidates
                    .get(at)
                    .map(|(_, held)| (held.rate.is_some(), held.first_party))
                    .unwrap_or((false, false));
                if first_party && !held_first_party {
                    if let Some((_, held)) = candidates.get_mut(at) {
                        held.rate = Some(rate.clone());
                        held.first_party = first_party;
                    }
                } else if held_has_rate && first_party == held_first_party {
                    let merged = candidates
                        .get(at)
                        .and_then(|(_, held)| held.rate.as_ref())
                        .and_then(|held_rate| merge_alias_rate(held_rate, rate));
                    if let Some((_, held)) = candidates.get_mut(at) {
                        held.rate = merged;
                        held.first_party = first_party;
                    }
                }
            }
        }
    }
    for (alias, candidate) in candidates {
        if let Some(rate) = candidate.rate {
            table.insert(alias, rate);
        }
    }
    table
}

fn merge_token_rates(a: &TokenRates, b: &TokenRates) -> Option<TokenRates> {
    // Alias merging compares effective cache read prices so an omitted rate matches an explicit
    // input-rate entry while keeping savings unknown.
    if a.input_cost_per_token != b.input_cost_per_token
        || a.output_cost_per_token != b.output_cost_per_token
        || a.effective_cache_read() != b.effective_cache_read()
        || a.cache_creation_cost_per_token != b.cache_creation_cost_per_token
        || a.cache_creation_1h_cost_per_token != b.cache_creation_1h_cost_per_token
    {
        return None;
    }
    Some(TokenRates {
        input_cost_per_token: a.input_cost_per_token,
        output_cost_per_token: a.output_cost_per_token,
        cache_read_cost_per_token: if a.cache_read_cost_per_token.is_none()
            || b.cache_read_cost_per_token.is_none()
        {
            None
        } else {
            a.cache_read_cost_per_token
        },
        cache_creation_cost_per_token: a.cache_creation_cost_per_token,
        cache_creation_1h_cost_per_token: a.cache_creation_1h_cost_per_token,
    })
}

fn merge_speed_rates(a: &SpeedRates, b: &SpeedRates) -> Option<SpeedRates> {
    let base = merge_token_rates(&a.standard, &b.standard)?;
    let fast = match (a.fast, b.fast) {
        (Some(a), Some(b)) => Some(merge_token_rates(&a, &b)?),
        (Some(rate), None) | (None, Some(rate)) => Some(rate),
        (None, None) => None,
    };
    let ultrafast = match (a.ultrafast, b.ultrafast) {
        (Some(a), Some(b)) => Some(merge_token_rates(&a, &b)?),
        (Some(rate), None) | (None, Some(rate)) => Some(rate),
        (None, None) => None,
    };
    Some(SpeedRates {
        standard: base,
        fast,
        ultrafast,
    })
}

fn merge_context_tiers(a: &[ContextTier], b: &[ContextTier]) -> Option<Vec<ContextTier>> {
    if a.is_empty() {
        return Some(b.to_vec());
    }
    if b.is_empty() {
        return Some(a.to_vec());
    }
    if a.len() != b.len() {
        return None;
    }
    let mut merged = Vec::with_capacity(a.len());
    for (tier, other) in a.iter().zip(b.iter()) {
        let rate = merge_speed_rates(&tier.rate, &other.rate)?;
        if tier.threshold_tokens != other.threshold_tokens {
            return None;
        }
        merged.push(ContextTier {
            threshold_tokens: tier.threshold_tokens,
            rate,
        });
    }
    Some(merged)
}

fn merge_alias_rate(a: &ModelRate, b: &ModelRate) -> Option<ModelRate> {
    let speeds = merge_speed_rates(&a.speeds, &b.speeds)?;
    let context_tiers = merge_context_tiers(&a.context_tiers, &b.context_tiers)?;
    Some(ModelRate {
        speeds,
        context_tiers,
    })
}

fn prompt_tokens(totals: &UsageTokenTotals) -> u64 {
    totals.uncached_input_tokens + totals.cached_input_tokens + totals.cache_creation_tokens
}

fn rates_at(rate: &ModelRate, speed: UsageSpeed, totals: &UsageTokenTotals) -> TokenRates {
    let prompt = prompt_tokens(totals);
    let tier = rate
        .context_tiers
        .iter()
        .find(|tier| prompt > tier.threshold_tokens)
        .map(|tier| &tier.rate);
    match speed {
        UsageSpeed::Standard => tier
            .map(|value| value.standard)
            .unwrap_or(rate.speeds.standard),
        UsageSpeed::Fast => tier
            .and_then(|value| value.fast)
            .or(rate.speeds.fast)
            .or_else(|| tier.map(|value| value.standard))
            .unwrap_or(rate.speeds.standard),
        UsageSpeed::Ultrafast => tier
            .and_then(|value| value.ultrafast)
            .or(rate.speeds.ultrafast)
            .or_else(|| tier.map(|value| value.standard))
            .unwrap_or(rate.speeds.standard),
    }
}

fn normalize_rate_key(model: &str) -> String {
    js_trim(model).to_lowercase()
}

fn bare_model_name(key: &str) -> &str {
    match key.rfind('/') {
        Some(at) => key.get(at + 1..).unwrap_or(""),
        None => key,
    }
}

fn bedrock_base_model_name(key: &str) -> &str {
    key.strip_prefix("anthropic.").unwrap_or(key)
}

fn strip_variant_suffix(key: &str) -> &str {
    match key.find('[') {
        Some(at) => key.get(..at).unwrap_or(key),
        None => key,
    }
}

fn is_unpriceable_model(name: &str) -> bool {
    matches!(
        name,
        "<synthetic>" | "synthetic" | "opus" | "sonnet" | "haiku" | "fable"
    )
}

fn resolve_rate<'a>(table: &'a RateTable, model: &str) -> Option<&'a ModelRate> {
    let normalized = normalize_rate_key(model);
    let key = strip_variant_suffix(&normalized);
    let bare = bare_model_name(key);
    if bare.is_empty() || is_unpriceable_model(bare) {
        return None;
    }
    table.get(key)
}

/// `lookupRate` (no cache needed).
pub fn lookup_rate<'a>(table: &'a RateTable, model: &str) -> Option<&'a ModelRate> {
    resolve_rate(table, model)
}

/// `isUnlistedModel`.
pub fn is_unlisted_model(table: &RateTable, model: &str) -> bool {
    let key = normalize_rate_key(model);
    let bare = bare_model_name(strip_variant_suffix(&key));
    !bare.is_empty() && !is_unpriceable_model(bare) && lookup_rate(table, model).is_none()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageSpeed {
    Standard,
    Fast,
    Ultrafast,
}

/// `UsageTokenTotals`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageTokenTotals {
    pub uncached_input_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_creation_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
}

/// `PricedRecord`.
#[derive(Debug, Clone, PartialEq)]
pub struct PricedRecord {
    pub model: String,
    pub rate_model: Option<String>,
    pub totals: UsageTokenTotals,
    pub cache_creation_1h_tokens: Option<u64>,
    pub speed: UsageSpeed,
    pub reported_cost_usd: Option<f64>,
}

/// `UsageCategoryCost`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UsageCategoryCost {
    pub input: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub output: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageCostSource {
    ProviderReported,
    ModelPriced,
    Unpriced,
}

impl UsageCostSource {
    /// `"providerReported"`, `"modelPriced"`, `"unpriced"`.
    pub fn as_str(self) -> &'static str {
        match self {
            UsageCostSource::ProviderReported => "providerReported",
            UsageCostSource::ModelPriced => "modelPriced",
            UsageCostSource::Unpriced => "unpriced",
        }
    }
}

/// `PricedUsage`.
#[derive(Debug, Clone, PartialEq)]
pub struct PricedUsage {
    pub cost_usd: f64,
    pub cost_source: UsageCostSource,
    pub category_cost_usd: Option<UsageCategoryCost>,
    pub speed_premium_usd: f64,
    /// Set only by `price_local_usage`.
    pub estimated_cost_usd: Option<f64>,
}

fn record_rate<'a>(table: &'a RateTable, record: &PricedRecord) -> Option<&'a ModelRate> {
    let rate = record
        .rate_model
        .as_deref()
        .and_then(|model| lookup_rate(table, model));
    rate.or_else(|| lookup_rate(table, &record.model))
}

fn cost_by_category(record: &PricedRecord, rates: &TokenRates) -> UsageCategoryCost {
    let totals = &record.totals;
    let one_hour = record
        .cache_creation_1h_tokens
        .unwrap_or(0)
        .min(totals.cache_creation_tokens);
    UsageCategoryCost {
        input: totals.uncached_input_tokens as f64 * rates.input_cost_per_token,
        cache_read: totals.cached_input_tokens as f64 * rates.effective_cache_read(),
        cache_write: (totals.cache_creation_tokens - one_hour) as f64
            * rates.cache_creation_cost_per_token
            + one_hour as f64 * rates.cache_creation_1h_cost_per_token,
        output: totals.output_tokens as f64 * rates.output_cost_per_token,
    }
}

fn sum_categories(cost: UsageCategoryCost) -> f64 {
    cost.input + cost.cache_read + cost.cache_write + cost.output
}

fn unsplit_usage(cost_usd: f64, cost_source: UsageCostSource) -> PricedUsage {
    PricedUsage {
        cost_usd,
        cost_source,
        category_cost_usd: None,
        speed_premium_usd: 0.0,
        estimated_cost_usd: None,
    }
}

/// `priceUsage`. Reasoning tokens are already included in outputTokens; do not charge twice.
pub fn price_usage(
    table: &RateTable,
    record: &PricedRecord,
    overrides: Option<&RateTable>,
) -> PricedUsage {
    let totals = &record.totals;
    let override_rate = overrides.and_then(|table| table.get(js_trim(&record.model)));
    let reported = if override_rate.is_none() {
        record.reported_cost_usd.filter(|value| value.is_finite())
    } else {
        None
    };
    let rate = match override_rate {
        Some(rate) => Some(rate),
        None => record_rate(table, record),
    };
    let Some(rate) = rate else {
        return match reported {
            Some(reported) => unsplit_usage(reported, UsageCostSource::ProviderReported),
            None => unsplit_usage(0.0, UsageCostSource::Unpriced),
        };
    };

    let list_cost = cost_by_category(record, &rates_at(rate, record.speed, totals));
    let list_cost_usd = sum_categories(list_cost);
    if let Some(reported) = reported
        && list_cost_usd <= 0.0
    {
        return unsplit_usage(reported, UsageCostSource::ProviderReported);
    }
    let premium_usd = if record.speed == UsageSpeed::Standard {
        0.0
    } else {
        list_cost_usd
            - sum_categories(cost_by_category(
                record,
                &rates_at(rate, UsageSpeed::Standard, totals),
            ))
    };
    let scale = match reported {
        Some(reported) => reported / list_cost_usd,
        None => 1.0,
    };
    PricedUsage {
        cost_usd: reported.unwrap_or(list_cost_usd),
        cost_source: if reported.is_some() {
            UsageCostSource::ProviderReported
        } else {
            UsageCostSource::ModelPriced
        },
        category_cost_usd: Some(UsageCategoryCost {
            input: list_cost.input * scale,
            cache_read: list_cost.cache_read * scale,
            cache_write: list_cost.cache_write * scale,
            output: list_cost.output * scale,
        }),
        speed_premium_usd: premium_usd * scale,
        estimated_cost_usd: None,
    }
}

/// A local run is never cloud spend, whatever cloud model shares its name. Only a price the user
/// set, or a mapping to another model, gives it a cost, kept apart as estimated API spend.
pub fn price_local_usage(
    table: &RateTable,
    record: &PricedRecord,
    overrides: Option<&RateTable>,
    mapped: bool,
) -> PricedUsage {
    let priced =
        if mapped || overrides.is_some_and(|table| table.contains_key(js_trim(&record.model))) {
            let local_record = PricedRecord {
                reported_cost_usd: None,
                ..record.clone()
            };
            Some(price_usage(table, &local_record, overrides))
        } else {
            None
        };
    PricedUsage {
        cost_usd: 0.0,
        cost_source: UsageCostSource::Unpriced,
        category_cost_usd: None,
        speed_premium_usd: 0.0,
        estimated_cost_usd: Some(priced.map_or(0.0, |usage| usage.cost_usd)),
    }
}

fn record_cache_savings_usd(record: &PricedRecord, rates: &TokenRates) -> Option<f64> {
    let cache_read = rates.cache_read_cost_per_token?;
    Some(record.totals.cached_input_tokens as f64 * (rates.input_cost_per_token - cache_read))
}

/// `sameRateTable`: equal model keys and rates in the same order, ignoring aliases that did not
/// land and rate provenance.
pub fn same_rate_table(a: &RateTable, b: &RateTable) -> bool {
    a.entries.len() == b.entries.len()
        && a.entries
            .iter()
            .zip(b.entries.iter())
            .all(|((key_a, rate_a), (key_b, rate_b))| key_a == key_b && rate_a == rate_b)
}

pub fn cache_savings_usd(
    table: &RateTable,
    record: &PricedRecord,
    overrides: Option<&RateTable>,
) -> Option<f64> {
    let rate = match overrides.and_then(|table| table.get(js_trim(&record.model))) {
        Some(rate) => Some(rate),
        None => record_rate(table, record),
    };
    let rate = rate?;
    record_cache_savings_usd(record, &rates_at(rate, record.speed, &record.totals))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/usage_rates.json");

    fn r(input: f64, output: f64, cache_read: f64, cache_write: f64, one_hour: f64) -> TokenRates {
        TokenRates {
            input_cost_per_token: input,
            output_cost_per_token: output,
            cache_read_cost_per_token: Some(cache_read),
            cache_creation_cost_per_token: cache_write,
            cache_creation_1h_cost_per_token: one_hour,
        }
    }

    /// Rates of a model whose table does not say what a cached read costs.
    fn no_read(input: f64, output: f64, cache_write: f64) -> TokenRates {
        TokenRates {
            cache_read_cost_per_token: None,
            ..r(input, output, 0.0, cache_write, cache_write)
        }
    }

    fn document_table() -> RateTable {
        let document: Value = serde_json::from_str(FIXTURE).unwrap();
        parse_rate_table(&document)
    }

    fn rec(model: &str, uncached: u64, cached: u64, cache_write: u64, output: u64) -> PricedRecord {
        PricedRecord {
            model: model.to_owned(),
            rate_model: None,
            totals: UsageTokenTotals {
                uncached_input_tokens: uncached,
                cached_input_tokens: cached,
                cache_creation_tokens: cache_write,
                output_tokens: output,
                reasoning_tokens: 0,
            },
            cache_creation_1h_tokens: None,
            speed: UsageSpeed::Standard,
            reported_cost_usd: None,
        }
    }

    fn assert_priced(
        usage: &PricedUsage,
        cost_usd: f64,
        cost_source: UsageCostSource,
        categories: Option<(f64, f64, f64, f64)>,
        speed_premium_usd: f64,
    ) {
        assert_eq!(usage.cost_usd, cost_usd);
        assert_eq!(usage.cost_source, cost_source);
        assert_eq!(
            usage.category_cost_usd,
            categories.map(
                |(input, cache_read, cache_write, output)| UsageCategoryCost {
                    input,
                    cache_read,
                    cache_write,
                    output,
                }
            )
        );
        assert_eq!(usage.speed_premium_usd, speed_premium_usd);
        assert_eq!(usage.estimated_cost_usd, None);
    }

    fn assert_local(usage: &PricedUsage, estimated: f64) {
        assert_eq!(usage.cost_usd, 0.0);
        assert_eq!(usage.cost_source, UsageCostSource::Unpriced);
        assert_eq!(usage.category_cost_usd, None);
        assert_eq!(usage.speed_premium_usd, 0.0);
        assert_eq!(usage.estimated_cost_usd, Some(estimated));
    }

    fn override_prices() -> RateTable {
        override_rate_table(&[
            (
                " my-local ".to_owned(),
                PriceOverride {
                    input_cost_per_million_tokens: 1.0,
                    output_cost_per_million_tokens: 2.0,
                    cache_read_cost_per_million_tokens: None,
                    cache_write_cost_per_million_tokens: None,
                },
            ),
            (
                "claude-sonnet-4-5".to_owned(),
                PriceOverride {
                    input_cost_per_million_tokens: 3.0,
                    output_cost_per_million_tokens: 15.0,
                    cache_read_cost_per_million_tokens: Some(0.3),
                    cache_write_cost_per_million_tokens: Some(3.75),
                },
            ),
        ])
    }

    #[test]
    fn parses_the_litellm_rate_table() {
        let table = document_table();
        assert_eq!(
            table.keys(),
            vec![
                "claude-sonnet-4-5",
                "anthropic/claude-sonnet-4-5",
                "azure/gpt-5",
                "openai/gpt-5",
                "openrouter/x-ai/grok-4",
                "together/x-ai/grok-4",
                "vertex/foo-model",
                "bedrock/foo-model",
                "anthropic.claude-haiku-4-5",
                "us.anthropic.claude-haiku-4-5",
                "mixed-case",
                "gpt-x",
                "tiered",
                "zero-in",
                "gpt-5",
                "grok-4",
                "claude-haiku-4-5",
            ]
        );

        let sonnet = table.get("claude-sonnet-4-5").expect("sonnet");
        assert_eq!(
            sonnet.speeds.standard,
            r(0.000003, 0.000015, 3e-7, 0.00000375, 0.000006)
        );
        assert_eq!(
            sonnet.speeds.fast,
            Some(r(0.000006, 0.00003, 6e-7, 0.0000075, 0.000012))
        );
        assert_eq!(sonnet.speeds.ultrafast, None);
        assert_eq!(sonnet.context_tiers.len(), 1);
        let tier = sonnet.context_tiers.first().expect("sonnet tier");
        assert_eq!(tier.threshold_tokens, 200_000);
        assert_eq!(
            tier.rate.standard,
            r(0.000006, 0.0000225, 6e-7, 0.0000075, 0.000012)
        );
        assert_eq!(
            tier.rate.fast,
            Some(r(0.000012, 0.000045, 0.0000012, 0.000015, 0.000024))
        );
        assert_eq!(tier.rate.ultrafast, None);

        let gpt5 = table.get("gpt-5").expect("gpt-5");
        assert_eq!(
            gpt5.speeds.standard,
            r(0.00000125, 0.00001, 1.25e-7, 0.00000125, 0.00000125)
        );
        assert_eq!(
            gpt5.speeds.fast,
            Some(r(0.0000025, 0.00002, 2.5e-7, 0.0000025, 0.0000025))
        );
        assert_eq!(gpt5.speeds.ultrafast, None);
        assert_eq!(gpt5.context_tiers, Vec::new());

        let grok = table.get("grok-4").expect("grok-4");
        assert_eq!(grok.speeds.standard, no_read(0.000003, 0.000015, 0.000003));
        assert_eq!(grok.speeds.fast, Some(no_read(0.000006, 0.00003, 0.000006)));
        assert_eq!(grok.context_tiers, Vec::new());

        let haiku = table.get("claude-haiku-4-5").expect("haiku");
        assert_eq!(haiku.speeds.standard, no_read(0.000001, 0.000005, 0.000001));
        let mixed = table.get("mixed-case").expect("mixed-case");
        assert_eq!(mixed.speeds.standard, no_read(0.000001, 0.000001, 0.000001));
        assert_eq!(table.get(""), None);
        assert_eq!(table.get("no-output"), None);
        assert_eq!(table.get("string-rates"), None);
        assert_eq!(table.get("not-an-object"), None);

        let tiered = table.get("tiered").expect("tiered");
        assert_eq!(
            tiered.context_tiers,
            vec![
                ContextTier {
                    threshold_tokens: 128_000,
                    rate: SpeedRates {
                        standard: no_read(0.000001, 0.000002, 0.000001),
                        fast: None,
                        ultrafast: None,
                    },
                },
                ContextTier {
                    threshold_tokens: 32_000,
                    rate: SpeedRates {
                        standard: no_read(0.000002, 0.000002, 0.000002),
                        fast: None,
                        ultrafast: None,
                    },
                },
            ]
        );

        let gpt_x = table.get("gpt-x").expect("gpt-x");
        assert_eq!(
            gpt_x.speeds.ultrafast,
            Some(r(
                0.000003,
                0.000006,
                3.0000000000000004e-7,
                0.000003,
                0.000003
            ))
        );
    }

    #[test]
    fn looks_up_and_classifies_models() {
        let table = document_table();
        for model in ["Claude-Sonnet-4-5[1m]", " gpt-5 ", "openai/gpt-5"] {
            assert!(lookup_rate(&table, model).is_some(), "{model}");
        }
        for model in [
            "sonnet",
            "<synthetic>",
            "foo-model",
            "unknown-model",
            "x/opus",
            "",
            "[1m]",
        ] {
            assert!(lookup_rate(&table, model).is_none(), "{model}");
        }
        for model in [
            "Claude-Sonnet-4-5[1m]",
            " gpt-5 ",
            "openai/gpt-5",
            "sonnet",
            "<synthetic>",
            "x/opus",
            "",
            "[1m]",
        ] {
            assert!(!is_unlisted_model(&table, model), "{model}");
        }
        for model in ["foo-model", "unknown-model"] {
            assert!(is_unlisted_model(&table, model), "{model}");
        }
    }

    #[test]
    fn creates_the_override_rate_table() {
        let table = override_prices();
        assert_eq!(table.keys(), vec!["my-local", "claude-sonnet-4-5"]);
        let my_local = table.get("my-local").expect("my-local");
        assert_eq!(
            my_local.speeds.standard,
            r(0.000001, 0.000002, 0.000001, 0.000001, 0.000001)
        );
        assert_eq!(my_local.speeds.fast, None);
        assert_eq!(my_local.speeds.ultrafast, None);
        assert_eq!(my_local.context_tiers, Vec::new());
        let sonnet = table.get("claude-sonnet-4-5").expect("sonnet override");
        assert_eq!(
            sonnet.speeds.standard,
            r(0.000003, 0.000015, 3e-7, 0.00000375, 0.00000375)
        );
    }

    #[test]
    fn prices_records_and_cache_savings() {
        let table = document_table();
        let base = rec("claude-sonnet-4-5", 1000, 2000, 3000, 500);
        let usage = price_usage(&table, &base, None);
        assert_priced(
            &usage,
            0.02235,
            UsageCostSource::ModelPriced,
            Some((0.003, 0.0006, 0.01125, 0.007500000000000001)),
            0.0,
        );
        assert_eq!(cache_savings_usd(&table, &base, None).unwrap(), 0.0054);

        let one_hour = PricedRecord {
            cache_creation_1h_tokens: Some(1000),
            ..base.clone()
        };
        let usage = price_usage(&table, &one_hour, None);
        assert_priced(
            &usage,
            0.0246,
            UsageCostSource::ModelPriced,
            Some((0.003, 0.0006, 0.013500000000000002, 0.007500000000000001)),
            0.0,
        );
        assert_eq!(cache_savings_usd(&table, &one_hour, None).unwrap(), 0.0054);

        let clamped = PricedRecord {
            cache_creation_1h_tokens: Some(1000),
            ..rec("claude-sonnet-4-5", 1000, 0, 300, 500)
        };
        let usage = price_usage(&table, &clamped, None);
        assert_priced(
            &usage,
            0.012300000000000002,
            UsageCostSource::ModelPriced,
            Some((0.003, 0.0, 0.0018, 0.007500000000000001)),
            0.0,
        );
        assert_eq!(cache_savings_usd(&table, &clamped, None).unwrap(), 0.0);

        let over_tier = rec("claude-sonnet-4-5", 150000, 50001, 0, 1000);
        let usage = price_usage(&table, &over_tier, None);
        assert_priced(
            &usage,
            0.9525006,
            UsageCostSource::ModelPriced,
            Some((0.9, 0.0300006, 0.0, 0.022500000000000003)),
            0.0,
        );
        assert_eq!(
            cache_savings_usd(&table, &over_tier, None).unwrap(),
            0.2700054
        );

        let at_tier = rec("claude-sonnet-4-5", 150000, 50000, 0, 1000);
        let usage = price_usage(&table, &at_tier, None);
        assert_priced(
            &usage,
            0.48000000000000004,
            UsageCostSource::ModelPriced,
            Some((0.45, 0.015, 0.0, 0.015000000000000001)),
            0.0,
        );
        assert_eq!(cache_savings_usd(&table, &at_tier, None).unwrap(), 0.135);

        let fast = PricedRecord {
            speed: UsageSpeed::Fast,
            ..base.clone()
        };
        let usage = price_usage(&table, &fast, None);
        assert_priced(
            &usage,
            0.0447,
            UsageCostSource::ModelPriced,
            Some((0.006, 0.0012, 0.0225, 0.015000000000000001)),
            0.02235,
        );
        assert_eq!(cache_savings_usd(&table, &fast, None).unwrap(), 0.0108);

        let fast_tier = PricedRecord {
            speed: UsageSpeed::Fast,
            ..rec("claude-sonnet-4-5", 250000, 0, 0, 1000)
        };
        let usage = price_usage(&table, &fast_tier, None);
        assert_priced(
            &usage,
            3.045,
            UsageCostSource::ModelPriced,
            Some((3.0, 0.0, 0.0, 0.045000000000000005)),
            1.5225,
        );
        assert_eq!(cache_savings_usd(&table, &fast_tier, None).unwrap(), 0.0);

        let mut gpt5 = rec("gpt-5", 1000, 4000, 0, 700);
        gpt5.totals.reasoning_tokens = 300;
        gpt5.speed = UsageSpeed::Fast;
        let usage = price_usage(&table, &gpt5, None);
        assert_priced(
            &usage,
            0.0175,
            UsageCostSource::ModelPriced,
            Some((0.0025, 0.001, 0.0, 0.014)),
            0.00875,
        );
        assert_eq!(
            cache_savings_usd(&table, &gpt5, None).unwrap(),
            0.009000000000000001
        );

        let mut gpt5_ultra = gpt5.clone();
        gpt5_ultra.speed = UsageSpeed::Ultrafast;
        let usage = price_usage(&table, &gpt5_ultra, None);
        assert_priced(
            &usage,
            0.00875,
            UsageCostSource::ModelPriced,
            Some((0.00125, 0.0005, 0.0, 0.007)),
            0.0,
        );
        assert_eq!(
            cache_savings_usd(&table, &gpt5_ultra, None).unwrap(),
            0.0045000000000000005
        );

        let gpt_x_ultra = PricedRecord {
            speed: UsageSpeed::Ultrafast,
            ..rec("gpt-x", 1000, 4000, 0, 700)
        };
        let usage = price_usage(&table, &gpt_x_ultra, None);
        assert_priced(
            &usage,
            0.008400000000000001,
            UsageCostSource::ModelPriced,
            Some((0.003, 0.0012000000000000001, 0.0, 0.0042)),
            0.005600000000000001,
        );
        assert_eq!(
            cache_savings_usd(&table, &gpt_x_ultra, None).unwrap(),
            0.0108
        );

        let reported = PricedRecord {
            reported_cost_usd: Some(0.5),
            ..rec("gpt-5", 1000, 4000, 0, 700)
        };
        let usage = price_usage(&table, &reported, None);
        assert_priced(
            &usage,
            0.5,
            UsageCostSource::ProviderReported,
            Some((
                0.07142857142857142,
                0.02857142857142857,
                0.0,
                0.39999999999999997,
            )),
            0.0,
        );
        assert_eq!(
            cache_savings_usd(&table, &reported, None).unwrap(),
            0.0045000000000000005
        );

        let unknown_reported = PricedRecord {
            reported_cost_usd: Some(0.25),
            ..rec("unknown-model", 1000, 0, 0, 700)
        };
        let usage = price_usage(&table, &unknown_reported, None);
        assert_priced(&usage, 0.25, UsageCostSource::ProviderReported, None, 0.0);
        assert_eq!(cache_savings_usd(&table, &unknown_reported, None), None);

        let unknown = rec("unknown-model", 1000, 0, 0, 700);
        let usage = price_usage(&table, &unknown, None);
        assert_priced(&usage, 0.0, UsageCostSource::Unpriced, None, 0.0);
        let unknown_nan = PricedRecord {
            reported_cost_usd: Some(f64::NAN),
            ..unknown.clone()
        };
        let usage = price_usage(&table, &unknown_nan, None);
        assert_priced(&usage, 0.0, UsageCostSource::Unpriced, None, 0.0);

        let zero_reported = PricedRecord {
            reported_cost_usd: Some(0.1),
            ..rec("zero-in", 1000, 0, 0, 700)
        };
        let usage = price_usage(&table, &zero_reported, None);
        assert_priced(&usage, 0.1, UsageCostSource::ProviderReported, None, 0.0);
        let zero = rec("zero-in", 1000, 0, 0, 700);
        let usage = price_usage(&table, &zero, None);
        assert_priced(
            &usage,
            0.0,
            UsageCostSource::ModelPriced,
            Some((0.0, 0.0, 0.0, 0.0)),
            0.0,
        );

        let my_alias = PricedRecord {
            rate_model: Some("gpt-5".to_owned()),
            ..rec("my-alias", 1000, 0, 0, 700)
        };
        let usage = price_usage(&table, &my_alias, None);
        assert_priced(
            &usage,
            0.00825,
            UsageCostSource::ModelPriced,
            Some((0.00125, 0.0, 0.0, 0.007)),
            0.0,
        );
        let bad_rate_model = PricedRecord {
            rate_model: Some("nope".to_owned()),
            ..rec("gpt-5", 1000, 0, 0, 700)
        };
        let usage = price_usage(&table, &bad_rate_model, None);
        assert_priced(
            &usage,
            0.00825,
            UsageCostSource::ModelPriced,
            Some((0.00125, 0.0, 0.0, 0.007)),
            0.0,
        );

        let tiered_standard = rec("tiered", 200000, 0, 0, 10);
        let usage = price_usage(&table, &tiered_standard, None);
        assert_priced(
            &usage,
            0.20001999999999998,
            UsageCostSource::ModelPriced,
            Some((0.19999999999999998, 0.0, 0.0, 0.000019999999999999998)),
            0.0,
        );
        let tiered_fast = PricedRecord {
            speed: UsageSpeed::Fast,
            ..tiered_standard
        };
        let usage = price_usage(&table, &tiered_fast, None);
        assert_priced(
            &usage,
            0.20001999999999998,
            UsageCostSource::ModelPriced,
            Some((0.19999999999999998, 0.0, 0.0, 0.000019999999999999998)),
            0.0,
        );
        let tiered_small = rec("tiered", 40000, 0, 0, 10);
        let usage = price_usage(&table, &tiered_small, None);
        assert_priced(
            &usage,
            0.08002000000000001,
            UsageCostSource::ModelPriced,
            Some((0.08, 0.0, 0.0, 0.000019999999999999998)),
            0.0,
        );

        let overrides = override_prices();
        let reported_with_override = PricedRecord {
            reported_cost_usd: Some(9.0),
            ..rec(" claude-sonnet-4-5", 1000, 2000, 3000, 500)
        };
        let usage = price_usage(&table, &reported_with_override, Some(&overrides));
        assert_priced(
            &usage,
            0.02235,
            UsageCostSource::ModelPriced,
            Some((0.003, 0.0006, 0.01125, 0.007500000000000001)),
            0.0,
        );
        assert_eq!(
            cache_savings_usd(&table, &reported_with_override, Some(&overrides)).unwrap(),
            0.0054
        );
    }

    #[test]
    fn unpublished_cache_read_keeps_savings_unknown_and_merged_aliases_too() {
        use serde_json::json;

        let unpublished = parse_rate_table(&json!({
            "example-model": {
                "input_cost_per_token": 1e-6,
                "output_cost_per_token": 2e-6,
            }
        }));
        let full_price = parse_rate_table(&json!({
            "example-model": {
                "input_cost_per_token": 1e-6,
                "output_cost_per_token": 2e-6,
                "cache_read_input_token_cost": 1e-6,
            }
        }));
        let record = rec("example-model", 1000, 500, 0, 100);
        assert_eq!(cache_savings_usd(&unpublished, &record, None), None);
        assert_eq!(
            price_usage(&unpublished, &record, None)
                .category_cost_usd
                .unwrap()
                .cache_read,
            500.0 * 1e-6
        );
        assert_eq!(cache_savings_usd(&full_price, &record, None), Some(0.0));
        assert!(!same_rate_table(&unpublished, &full_price));

        let merged = parse_rate_table(&json!({
            "provider-a/mixed": {
                "input_cost_per_token": 1e-6,
                "output_cost_per_token": 2e-6,
            },
            "provider-b/mixed": {
                "input_cost_per_token": 1e-6,
                "output_cost_per_token": 2e-6,
                "cache_read_input_token_cost": 1e-6,
            }
        }));
        assert_eq!(
            cache_savings_usd(&merged, &rec("mixed", 1000, 500, 0, 100), None),
            None
        );
    }

    #[test]
    fn prices_local_usage_as_estimated_spend() {
        let table = document_table();
        let overrides = override_prices();
        let mut gpt5 = rec("gpt-5", 1000, 0, 0, 700);
        gpt5.reported_cost_usd = Some(3.0);
        let usage = price_local_usage(&table, &gpt5, Some(&overrides), false);
        assert_local(&usage, 0.0);
        let usage = price_local_usage(&table, &gpt5, Some(&overrides), true);
        assert_local(&usage, 0.00825);

        let my_local = rec("my-local", 1000, 0, 0, 700);
        let usage = price_local_usage(&table, &my_local, Some(&overrides), false);
        assert_local(&usage, 0.0024000000000000002);
        let usage = price_local_usage(&table, &my_local, None, false);
        assert_local(&usage, 0.0);
    }

    #[test]
    fn cost_source_names_match_the_ts_names() {
        assert_eq!(
            UsageCostSource::ProviderReported.as_str(),
            "providerReported"
        );
        assert_eq!(UsageCostSource::ModelPriced.as_str(), "modelPriced");
        assert_eq!(UsageCostSource::Unpriced.as_str(), "unpriced");
    }
}
