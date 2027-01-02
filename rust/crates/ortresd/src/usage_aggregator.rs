#![allow(dead_code)]

use crate::usage_pricing::{
    RateTable, UsageCategoryCost, UsageCostSource, UsageSpeed, UsageTokenTotals, cache_savings_usd,
    lookup_rate, price_local_usage, price_usage,
};
use crate::usage_records::{
    UsageModelFilter, UsageRecord, is_local_usage_model, keeps_usage_record, merge_usage_copies,
    smallest_grok_copy,
};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

pub const HOUR_MS: i64 = 3_600_000;

const NODE_MAX_TIME_MS: i64 = 8_640_000_000_000_000;
const NODE_MIN_TIME_MS: i64 = -8_640_000_000_000_000;

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// `new Date(timestamp_ms).toISOString()` for Node's accepted time range.
fn format_iso(timestamp_ms: i64) -> Option<String> {
    if !(NODE_MIN_TIME_MS..=NODE_MAX_TIME_MS).contains(&timestamp_ms) {
        return None;
    }
    let (year, month, day) = civil_from_days(timestamp_ms.div_euclid(86_400_000));
    let of_day = timestamp_ms.rem_euclid(86_400_000);
    let year_text = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else if year < 0 {
        format!("-{:06}", -year)
    } else {
        format!("+{year:06}")
    };
    Some(format!(
        "{year_text}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        of_day / 60_000 % 60,
        of_day / 1_000 % 60,
        of_day % 1_000
    ))
}

/// The UTC day `YYYY-MM-DD` of a timestamp: the first 10 characters of `crate::iso::format(ms as f64)`.
/// `None` outside the years `iso::format` covers.
pub fn utc_day(timestamp_ms: i64) -> Option<String> {
    let formatted = crate::iso::format(timestamp_ms as f64)?;
    Some(formatted.chars().take(10).collect())
}

pub struct AggregateOptions {
    /// `makeDayFormatter(timeZone)`: the day `YYYY-MM-DD` of a timestamp in the request's zone.
    pub to_day: Box<dyn Fn(i64) -> String>,
    pub since_day: String,
    pub until_day: String,
    pub rates: RateTable,
    pub price_overrides: Option<RateTable>,
    /// From `resolve_model_aliases`; empty = no aliases.
    pub model_aliases: HashMap<String, String>,
    pub local_models: Option<HashSet<String>>,
    /// `rateModel(provider, model)`.
    #[allow(clippy::type_complexity)]
    pub rate_model: Option<Box<dyn Fn(&str, &str) -> Option<String>>>,
    pub model_filter: Option<UsageModelFilter>,
    /// `resolution: "hour"` with `(sinceTimeMs, untilTimeMs)`; `None` for days.
    pub hourly_window: Option<(i64, i64)>,
}

/// `usageTimestampFilter`. `exact` is `(sinceTimeMs, untilTimeMs)` when both are given.
pub fn in_window(
    to_day: &dyn Fn(i64) -> String,
    since_day: &str,
    until_day: &str,
    exact: Option<(i64, i64)>,
    timestamp_ms: i64,
) -> bool {
    if let Some((since, until)) = exact {
        return timestamp_ms >= since && timestamp_ms < until;
    }
    let day = to_day(timestamp_ms);
    day.as_str() >= since_day && day.as_str() <= until_day
}

pub struct AggregateResult {
    /// `UsageBucket` JSON objects, sorted.
    pub buckets: Vec<Value>,
    pub duplicates_dropped: u64,
    pub out_of_window: u64,
}

/// JavaScript's `Math.round`: halves go up (toward +infinity).
pub fn js_round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    }
}

fn round_usd(value: f64) -> f64 {
    js_round(value * 1e6) / 1e6
}

struct MutableBucket {
    day: String,
    hour_start_ms: Option<i64>,
    provider: String,
    model: String,
    source_path: String,
    totals: UsageTokenTotals,
    cost_usd: f64,
    estimated_cost_usd: f64,
    cache_savings_usd: f64,
    priced_cached_input_tokens: u64,
    category_cost_usd: Option<UsageCategoryCost>,
    fast_cost_usd: f64,
    ultrafast_cost_usd: f64,
    speed_premium_usd: f64,
    records: u64,
    unpriced_records: u64,
    unpriced_tokens: u64,
    provider_reported_records: u64,
    sessions: HashSet<String>,
}

struct Contribution {
    record: UsageRecord,
    alias_mapped: bool,
    bucket: Option<usize>,
    local: bool,
}

type BucketKey = (String, Option<i64>, String, String, String);

pub struct UsageAggregator {
    options: AggregateOptions,
    buckets: Vec<MutableBucket>,
    bucket_index: HashMap<BucketKey, usize>,
    seen: Vec<Contribution>,
    seen_index: HashMap<String, usize>,
    duplicates_dropped: u64,
    out_of_window: u64,
}

impl UsageAggregator {
    pub fn new(options: AggregateOptions) -> Self {
        UsageAggregator {
            options,
            buckets: Vec::new(),
            bucket_index: HashMap::new(),
            seen: Vec::new(),
            seen_index: HashMap::new(),
            duplicates_dropped: 0,
            out_of_window: 0,
        }
    }

    /// `add`. `source_path` `None` is Node's `undefined` (stored as `""`).
    pub fn add(&mut self, input: &UsageRecord, source_path: Option<&str>) -> bool {
        if !keeps_usage_record(self.options.model_filter.as_ref(), input) {
            return false;
        }
        let local = self
            .options
            .local_models
            .as_ref()
            .is_some_and(|set| is_local_usage_model(&input.model, set));
        let (record, alias_mapped) = map_model(&self.options, input);
        if let Some(key) = record.dedupe_key.as_deref()
            && let Some(&at) = self.seen_index.get(key)
        {
            self.duplicates_dropped += 1;
            if let Some(contribution) = self.seen.get_mut(at)
                && contribution.bucket.is_some()
            {
                contribution.record = if record.provider == "grok" {
                    smallest_grok_copy(&contribution.record, &record)
                } else {
                    merge_usage_copies(&contribution.record, &record)
                };
            }
            return false;
        }

        let bucket = self.place_in_window(&record, source_path.unwrap_or(""));
        if let Some(key) = record.dedupe_key.as_ref() {
            let at = self.seen.len();
            self.seen.push(Contribution {
                record: record.clone(),
                alias_mapped,
                bucket,
                local,
            });
            self.seen_index.insert(key.clone(), at);
        }
        let Some(bucket_index) = bucket else {
            self.out_of_window += 1;
            return false;
        };
        let Some(bucket) = self.buckets.get_mut(bucket_index) else {
            return false;
        };
        if record.dedupe_key.is_none() {
            accumulate(&self.options, bucket, &record, alias_mapped, local);
        }
        if !record.session_id.is_empty() {
            bucket.sessions.insert(record.session_id.clone());
        }
        true
    }

    fn place_in_window(&mut self, record: &UsageRecord, source: &str) -> Option<usize> {
        let hourly = self.options.hourly_window;
        if let Some((since, until)) = hourly
            && (record.timestamp_ms < since || record.timestamp_ms >= until)
        {
            return None;
        }
        let day = (self.options.to_day)(record.timestamp_ms);
        if hourly.is_none()
            && (day.as_str() < self.options.since_day.as_str()
                || day.as_str() > self.options.until_day.as_str())
        {
            return None;
        }
        let hour_start_ms = match hourly {
            Some((since, _)) => {
                let hour_index = (record.timestamp_ms - since).div_euclid(HOUR_MS);
                Some(since + hour_index * HOUR_MS)
            }
            None => None,
        };
        Some(self.bucket_for(day, hour_start_ms, &record.provider, &record.model, source))
    }

    fn bucket_for(
        &mut self,
        day: String,
        hour_start_ms: Option<i64>,
        provider: &str,
        model: &str,
        source: &str,
    ) -> usize {
        let key = (
            day.clone(),
            hour_start_ms,
            provider.to_owned(),
            model.to_owned(),
            source.to_owned(),
        );
        if let Some(&at) = self.bucket_index.get(&key) {
            return at;
        }
        let at = self.buckets.len();
        self.bucket_index.insert(key, at);
        self.buckets.push(MutableBucket {
            day,
            hour_start_ms,
            provider: provider.to_owned(),
            model: model.to_owned(),
            source_path: source.to_owned(),
            totals: UsageTokenTotals::default(),
            cost_usd: 0.0,
            estimated_cost_usd: 0.0,
            cache_savings_usd: 0.0,
            priced_cached_input_tokens: 0,
            category_cost_usd: None,
            fast_cost_usd: 0.0,
            ultrafast_cost_usd: 0.0,
            speed_premium_usd: 0.0,
            records: 0,
            unpriced_records: 0,
            unpriced_tokens: 0,
            provider_reported_records: 0,
            sessions: HashSet::new(),
        });
        at
    }

    /// `finish`. `None` when `ortres_fs::browse::COLLATOR` is unavailable or cannot order a
    /// key like Node.
    pub fn finish(self) -> Option<AggregateResult> {
        let UsageAggregator {
            options,
            mut buckets,
            seen,
            duplicates_dropped,
            out_of_window,
            ..
        } = self;
        for contribution in &seen {
            if let Some(at) = contribution.bucket
                && let Some(bucket) = buckets.get_mut(at)
            {
                accumulate(
                    &options,
                    bucket,
                    &contribution.record,
                    contribution.alias_mapped,
                    contribution.local,
                );
            }
        }
        let collator = ortres_fs::browse::COLLATOR.as_ref()?;
        let mut built: Vec<(String, String, String, String, Value)> =
            Vec::with_capacity(buckets.len());
        for bucket in &buckets {
            let hour_start = match bucket.hour_start_ms {
                None => String::new(),
                Some(timestamp_ms) => format_iso(timestamp_ms)?,
            };
            built.push((
                bucket.day.clone(),
                hour_start.clone(),
                bucket.provider.clone(),
                bucket.model.clone(),
                bucket_json(bucket, &hour_start)?,
            ));
        }
        let sortable = |text: &String| ortres_fs::collation::sortable(text);
        if !built.iter().all(|(day, hour, provider, model, _)| {
            [day, hour, provider, model].into_iter().all(sortable)
        }) {
            return None;
        }
        built.sort_by(|left, right| {
            collator
                .compare(&left.0, &right.0)
                .then_with(|| collator.compare(&left.1, &right.1))
                .then_with(|| collator.compare(&left.2, &right.2))
                .then_with(|| collator.compare(&left.3, &right.3))
        });
        Some(AggregateResult {
            buckets: built.into_iter().map(|(_, _, _, _, value)| value).collect(),
            duplicates_dropped,
            out_of_window,
        })
    }
}

fn map_model(options: &AggregateOptions, record: &UsageRecord) -> (UsageRecord, bool) {
    let Some(alias) = options.model_aliases.get(&record.model) else {
        return (record.clone(), false);
    };
    let mut mapped = record.clone();
    mapped.model = alias.clone();
    mapped.rate_model = if lookup_rate(&options.rates, alias).is_none() {
        options
            .rate_model
            .as_ref()
            .and_then(|rate_model| rate_model(&record.provider, alias))
    } else {
        None
    };
    (mapped, true)
}

fn accumulate(
    options: &AggregateOptions,
    bucket: &mut MutableBucket,
    record: &UsageRecord,
    alias_mapped: bool,
    local: bool,
) {
    let priced_record = record.priced();
    let priced = if local {
        price_local_usage(
            &options.rates,
            &priced_record,
            options.price_overrides.as_ref(),
            record.rate_model.is_some() || alias_mapped,
        )
    } else {
        price_usage(
            &options.rates,
            &priced_record,
            options.price_overrides.as_ref(),
        )
    };

    bucket.totals.uncached_input_tokens += record.totals.uncached_input_tokens;
    bucket.totals.cached_input_tokens += record.totals.cached_input_tokens;
    bucket.totals.cache_creation_tokens += record.totals.cache_creation_tokens;
    bucket.totals.output_tokens += record.totals.output_tokens;
    bucket.totals.reasoning_tokens += record.totals.reasoning_tokens;
    bucket.cost_usd += priced.cost_usd;
    bucket.estimated_cost_usd += priced.estimated_cost_usd.unwrap_or(0.0);
    if let Some(add) = priced.category_cost_usd {
        bucket.category_cost_usd = Some(match bucket.category_cost_usd {
            None => add,
            Some(sum) => UsageCategoryCost {
                input: sum.input + add.input,
                cache_read: sum.cache_read + add.cache_read,
                cache_write: sum.cache_write + add.cache_write,
                output: sum.output + add.output,
            },
        });
    }
    if record.speed == UsageSpeed::Fast {
        bucket.fast_cost_usd += priced.cost_usd;
    }
    if record.speed == UsageSpeed::Ultrafast {
        bucket.ultrafast_cost_usd += priced.cost_usd;
    }
    bucket.speed_premium_usd += priced.speed_premium_usd;
    if !local
        && let Some(savings) = cache_savings_usd(
            &options.rates,
            &priced_record,
            options.price_overrides.as_ref(),
        )
    {
        bucket.cache_savings_usd += savings;
        bucket.priced_cached_input_tokens += record.totals.cached_input_tokens;
    }
    bucket.records += 1;
    if priced.cost_source == UsageCostSource::Unpriced {
        bucket.unpriced_records += 1;
        bucket.unpriced_tokens += record.totals.uncached_input_tokens
            + record.totals.cached_input_tokens
            + record.totals.cache_creation_tokens
            + record.totals.output_tokens;
    }
    if priced.cost_source == UsageCostSource::ProviderReported {
        bucket.provider_reported_records += 1;
    }
}

fn json_float(value: f64) -> Option<Value> {
    if !value.is_finite() {
        return None;
    }
    if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0 {
        return Some(Value::from(value as i64));
    }
    serde_json::Number::from_f64(value).map(Value::Number)
}

fn resolve_cost_source(bucket: &MutableBucket) -> &'static str {
    if bucket.unpriced_records == bucket.records {
        "unpriced"
    } else if bucket.provider_reported_records == bucket.records {
        "providerReported"
    } else {
        "modelPriced"
    }
}

fn bucket_json(bucket: &MutableBucket, hour_start: &str) -> Option<Value> {
    let mut object = Map::new();
    object.insert("day".to_owned(), Value::String(bucket.day.clone()));
    if !hour_start.is_empty() {
        object.insert("hourStart".to_owned(), Value::String(hour_start.to_owned()));
    }
    object.insert(
        "provider".to_owned(),
        Value::String(bucket.provider.clone()),
    );
    object.insert("model".to_owned(), Value::String(bucket.model.clone()));
    if !bucket.source_path.is_empty() {
        object.insert(
            "sourcePath".to_owned(),
            Value::String(bucket.source_path.clone()),
        );
    }
    let mut totals = Map::new();
    totals.insert(
        "uncachedInputTokens".to_owned(),
        Value::from(bucket.totals.uncached_input_tokens),
    );
    totals.insert(
        "cachedInputTokens".to_owned(),
        Value::from(bucket.totals.cached_input_tokens),
    );
    totals.insert(
        "cacheCreationTokens".to_owned(),
        Value::from(bucket.totals.cache_creation_tokens),
    );
    totals.insert(
        "outputTokens".to_owned(),
        Value::from(bucket.totals.output_tokens),
    );
    totals.insert(
        "reasoningTokens".to_owned(),
        Value::from(bucket.totals.reasoning_tokens),
    );
    object.insert("totals".to_owned(), Value::Object(totals));
    object.insert("costUsd".to_owned(), json_float(bucket.cost_usd)?);
    object.insert(
        "cacheSavingsUsd".to_owned(),
        json_float(bucket.cache_savings_usd)?,
    );
    if bucket.totals.cached_input_tokens > 0 {
        object.insert(
            "pricedCachedInputTokens".to_owned(),
            Value::from(bucket.priced_cached_input_tokens),
        );
    }
    if let Some(category) = bucket.category_cost_usd {
        let mut categories = Map::new();
        categories.insert("input".to_owned(), json_float(round_usd(category.input))?);
        categories.insert(
            "cacheRead".to_owned(),
            json_float(round_usd(category.cache_read))?,
        );
        categories.insert(
            "cacheWrite".to_owned(),
            json_float(round_usd(category.cache_write))?,
        );
        categories.insert("output".to_owned(), json_float(round_usd(category.output))?);
        object.insert("categoryCostUsd".to_owned(), Value::Object(categories));
    }
    let optional_usd = [
        ("fastCostUsd", bucket.fast_cost_usd),
        ("ultrafastCostUsd", bucket.ultrafast_cost_usd),
        ("speedPremiumUsd", bucket.speed_premium_usd),
        ("estimatedCostUsd", bucket.estimated_cost_usd),
    ];
    for (key, value) in optional_usd {
        let rounded = round_usd(value);
        if rounded != 0.0 {
            object.insert(key.to_owned(), json_float(rounded)?);
        }
    }
    object.insert(
        "costSource".to_owned(),
        Value::String(resolve_cost_source(bucket).to_owned()),
    );
    object.insert("records".to_owned(), Value::from(bucket.records));
    object.insert(
        "unpricedRecords".to_owned(),
        Value::from(bucket.unpriced_records),
    );
    object.insert(
        "unpricedTokens".to_owned(),
        Value::from(bucket.unpriced_tokens),
    );
    object.insert(
        "sessions".to_owned(),
        Value::from(bucket.sessions.len() as u64),
    );
    Some(Value::Object(object))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::usage_pricing::{
        PriceOverride, UsageSpeed, UsageTokenTotals, override_rate_table, parse_rate_table,
    };
    use crate::usage_records::{UsageModelSelector, resolve_model_aliases};
    use pretty_assertions::assert_eq;

    const FIXTURE: &str = include_str!("../tests/fixtures/usage_rates.json");

    fn ms(text: &str) -> i64 {
        crate::iso::parse(text).expect("timestamp")
    }

    fn base_options() -> AggregateOptions {
        let document: Value = serde_json::from_str(FIXTURE).expect("fixture");
        let rates = parse_rate_table(&document);
        let overrides = override_rate_table(&[(
            "qwen3-8b".to_owned(),
            PriceOverride {
                input_cost_per_million_tokens: 1.0,
                output_cost_per_million_tokens: 2.0,
                cache_read_cost_per_million_tokens: None,
                cache_write_cost_per_million_tokens: None,
            },
        )]);
        let aliases =
            resolve_model_aliases(&[("my-sonnet".to_owned(), "claude-sonnet-4-5".to_owned())]);
        let mut local_models = HashSet::new();
        local_models.insert("qwen3-8b".to_owned());
        AggregateOptions {
            to_day: Box::new(|timestamp| utc_day(timestamp).expect("utc day")),
            since_day: "2026-03-01".to_owned(),
            until_day: "2026-03-02".to_owned(),
            rates,
            price_overrides: Some(overrides),
            model_aliases: aliases,
            local_models: Some(local_models),
            rate_model: None,
            model_filter: Some(UsageModelFilter {
                include: None,
                exclude: Some(vec![UsageModelSelector {
                    provider: None,
                    model: "excluded".to_owned(),
                }]),
            }),
            hourly_window: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record(
        provider: &str,
        timestamp: &str,
        model: &str,
        session: &str,
        totals: (u64, u64, u64, u64, u64),
        dedupe_key: Option<&str>,
        reported_cost_usd: Option<f64>,
        speed: UsageSpeed,
        cache_creation_1h_tokens: Option<u64>,
    ) -> UsageRecord {
        UsageRecord {
            provider: provider.to_owned(),
            timestamp_ms: ms(timestamp),
            model: model.to_owned(),
            rate_model: None,
            session_id: session.to_owned(),
            totals: UsageTokenTotals {
                uncached_input_tokens: totals.0,
                cached_input_tokens: totals.1,
                cache_creation_tokens: totals.2,
                output_tokens: totals.3,
                reasoning_tokens: totals.4,
            },
            cache_creation_1h_tokens,
            reported_cost_usd,
            speed,
            unresolved_service_tier_turn_id: None,
            dedupe_key: dedupe_key.map(str::to_owned),
        }
    }

    fn cases() -> Vec<(UsageRecord, Option<&'static str>)> {
        vec![
            (
                record(
                    "claude",
                    "2026-03-01T10:00:00.000Z",
                    "claude-sonnet-4-5",
                    "s1",
                    (1000, 2000, 3000, 500, 0),
                    Some("d1"),
                    None,
                    UsageSpeed::Standard,
                    None,
                ),
                Some("/a.jsonl"),
            ),
            (
                record(
                    "claude",
                    "2026-03-01T10:05:00.000Z",
                    "claude-sonnet-4-5",
                    "s9",
                    (1000, 2000, 3000, 600, 0),
                    Some("d1"),
                    None,
                    UsageSpeed::Standard,
                    None,
                ),
                Some("/b.jsonl"),
            ),
            (
                record(
                    "claude",
                    "2026-03-01T11:00:00.000Z",
                    "sonnet",
                    "s2",
                    (10, 0, 0, 5, 0),
                    None,
                    None,
                    UsageSpeed::Standard,
                    None,
                ),
                Some("/a.jsonl"),
            ),
            (
                record(
                    "codex",
                    "2026-03-02T00:30:00.000Z",
                    "gpt-5",
                    "s3",
                    (1000, 4000, 0, 700, 300),
                    None,
                    None,
                    UsageSpeed::Fast,
                    None,
                ),
                None,
            ),
            (
                record(
                    "codex",
                    "2026-03-03T00:00:00.000Z",
                    "gpt-5",
                    "s3",
                    (1, 1, 1, 1, 0),
                    None,
                    None,
                    UsageSpeed::Standard,
                    None,
                ),
                None,
            ),
            (
                record(
                    "grok",
                    "2026-03-01T12:00:00.000Z",
                    "grok-4",
                    "g",
                    (100, 50, 0, 40, 0),
                    Some("g1"),
                    Some(0.01),
                    UsageSpeed::Standard,
                    None,
                ),
                None,
            ),
            (
                record(
                    "grok",
                    "2026-03-01T12:00:00.000Z",
                    "grok-4",
                    "g",
                    (90, 60, 0, 30, 0),
                    Some("g1"),
                    Some(0.02),
                    UsageSpeed::Standard,
                    None,
                ),
                None,
            ),
            (
                record(
                    "opencode",
                    "2026-03-01T13:00:00.000Z",
                    "Ollama/Qwen3-8B",
                    "s4",
                    (1000, 0, 0, 700, 0),
                    None,
                    None,
                    UsageSpeed::Standard,
                    None,
                ),
                None,
            ),
            (
                record(
                    "claude",
                    "2026-03-01T14:00:00.000Z",
                    "my-sonnet",
                    "s5",
                    (100, 0, 0, 10, 0),
                    None,
                    None,
                    UsageSpeed::Standard,
                    None,
                ),
                None,
            ),
            (
                record(
                    "claude",
                    "2026-03-01T14:00:00.000Z",
                    "excluded",
                    "s6",
                    (100, 0, 0, 10, 0),
                    None,
                    None,
                    UsageSpeed::Standard,
                    None,
                ),
                None,
            ),
            (
                record(
                    "claude",
                    "2026-02-28T23:00:00.000Z",
                    "claude-sonnet-4-5",
                    "s7",
                    (1, 0, 0, 1, 0),
                    Some("d2"),
                    None,
                    UsageSpeed::Standard,
                    None,
                ),
                None,
            ),
            (
                record(
                    "claude",
                    "2026-03-01T09:00:00.000Z",
                    "claude-sonnet-4-5",
                    "s7",
                    (5, 0, 0, 5, 0),
                    Some("d2"),
                    None,
                    UsageSpeed::Standard,
                    None,
                ),
                None,
            ),
            (
                record(
                    "pi",
                    "2026-03-02T05:00:00.000Z",
                    "unknown-model",
                    "",
                    (10, 0, 0, 10, 0),
                    None,
                    Some(0.25),
                    UsageSpeed::Standard,
                    None,
                ),
                None,
            ),
            (
                record(
                    "pi",
                    "2026-03-02T06:00:00.000Z",
                    "unknown-model",
                    "s8",
                    (10, 0, 0, 10, 0),
                    None,
                    None,
                    UsageSpeed::Standard,
                    None,
                ),
                None,
            ),
            (
                record(
                    "claude",
                    "2026-03-01T15:00:00.000Z",
                    "claude-sonnet-4-5",
                    "s1",
                    (0, 0, 3000, 0, 0),
                    None,
                    None,
                    UsageSpeed::Fast,
                    Some(1000),
                ),
                Some("/a.jsonl"),
            ),
        ]
    }

    fn add_all(aggregator: &mut UsageAggregator) -> Vec<bool> {
        cases()
            .iter()
            .map(|(record, source)| aggregator.add(record, *source))
            .collect()
    }

    fn bucket_strings(result: &AggregateResult) -> Vec<String> {
        result
            .buckets
            .iter()
            .map(|bucket| serde_json::to_string(bucket).expect("json"))
            .collect()
    }

    const BASE_BUCKETS: [&str; 7] = [
        r#"{"day":"2026-03-01","provider":"claude","model":"claude-sonnet-4-5","sourcePath":"/a.jsonl","totals":{"uncachedInputTokens":1000,"cachedInputTokens":2000,"cacheCreationTokens":6000,"outputTokens":600,"reasoningTokens":0},"costUsd":0.050850000000000006,"cacheSavingsUsd":0.0054,"pricedCachedInputTokens":2000,"categoryCostUsd":{"input":0.003,"cacheRead":0.0006,"cacheWrite":0.03825,"output":0.009},"fastCostUsd":0.027,"speedPremiumUsd":0.0135,"costSource":"modelPriced","records":2,"unpricedRecords":0,"unpricedTokens":0,"sessions":1}"#,
        r#"{"day":"2026-03-01","provider":"claude","model":"claude-sonnet-4-5","totals":{"uncachedInputTokens":100,"cachedInputTokens":0,"cacheCreationTokens":0,"outputTokens":10,"reasoningTokens":0},"costUsd":0.00045000000000000004,"cacheSavingsUsd":0,"categoryCostUsd":{"input":0.0003,"cacheRead":0,"cacheWrite":0,"output":0.00015},"costSource":"modelPriced","records":1,"unpricedRecords":0,"unpricedTokens":0,"sessions":1}"#,
        r#"{"day":"2026-03-01","provider":"claude","model":"sonnet","sourcePath":"/a.jsonl","totals":{"uncachedInputTokens":10,"cachedInputTokens":0,"cacheCreationTokens":0,"outputTokens":5,"reasoningTokens":0},"costUsd":0,"cacheSavingsUsd":0,"costSource":"unpriced","records":1,"unpricedRecords":1,"unpricedTokens":15,"sessions":1}"#,
        r#"{"day":"2026-03-01","provider":"grok","model":"grok-4","totals":{"uncachedInputTokens":90,"cachedInputTokens":50,"cacheCreationTokens":0,"outputTokens":30,"reasoningTokens":0},"costUsd":0.01,"cacheSavingsUsd":0,"pricedCachedInputTokens":50,"categoryCostUsd":{"input":0.003103,"cacheRead":0.001724,"cacheWrite":0,"output":0.005172},"costSource":"providerReported","records":1,"unpricedRecords":0,"unpricedTokens":0,"sessions":1}"#,
        r#"{"day":"2026-03-01","provider":"opencode","model":"Ollama/Qwen3-8B","totals":{"uncachedInputTokens":1000,"cachedInputTokens":0,"cacheCreationTokens":0,"outputTokens":700,"reasoningTokens":0},"costUsd":0,"cacheSavingsUsd":0,"costSource":"unpriced","records":1,"unpricedRecords":1,"unpricedTokens":1700,"sessions":1}"#,
        r#"{"day":"2026-03-02","provider":"codex","model":"gpt-5","totals":{"uncachedInputTokens":1000,"cachedInputTokens":4000,"cacheCreationTokens":0,"outputTokens":700,"reasoningTokens":300},"costUsd":0.0175,"cacheSavingsUsd":0.009000000000000001,"pricedCachedInputTokens":4000,"categoryCostUsd":{"input":0.0025,"cacheRead":0.001,"cacheWrite":0,"output":0.014},"fastCostUsd":0.0175,"speedPremiumUsd":0.00875,"costSource":"modelPriced","records":1,"unpricedRecords":0,"unpricedTokens":0,"sessions":1}"#,
        r#"{"day":"2026-03-02","provider":"pi","model":"unknown-model","totals":{"uncachedInputTokens":20,"cachedInputTokens":0,"cacheCreationTokens":0,"outputTokens":20,"reasoningTokens":0},"costUsd":0.25,"cacheSavingsUsd":0,"costSource":"modelPriced","records":2,"unpricedRecords":1,"unpricedTokens":20,"sessions":1}"#,
    ];

    #[test]
    fn aggregates_daily_buckets() {
        let mut aggregator = UsageAggregator::new(base_options());
        assert_eq!(
            add_all(&mut aggregator),
            vec![
                true, false, true, true, false, true, false, true, true, false, false, false, true,
                true, true
            ]
        );
        let result = aggregator.finish().expect("result");
        assert_eq!(result.duplicates_dropped, 3);
        assert_eq!(result.out_of_window, 2);
        assert_eq!(
            bucket_strings(&result),
            BASE_BUCKETS.map(str::to_owned).to_vec()
        );
    }

    #[test]
    fn aggregates_hourly_buckets() {
        let mut options = base_options();
        options.hourly_window = Some((
            ms("2026-03-01T10:00:00.000Z"),
            ms("2026-03-01T13:00:00.000Z"),
        ));
        let mut aggregator = UsageAggregator::new(options);
        assert_eq!(
            add_all(&mut aggregator),
            vec![
                true, false, true, false, false, true, false, false, false, false, false, false,
                false, false, false
            ]
        );
        let result = aggregator.finish().expect("result");
        assert_eq!(result.duplicates_dropped, 3);
        assert_eq!(result.out_of_window, 8);
        assert_eq!(
            bucket_strings(&result),
            vec![
                r#"{"day":"2026-03-01","hourStart":"2026-03-01T10:00:00.000Z","provider":"claude","model":"claude-sonnet-4-5","sourcePath":"/a.jsonl","totals":{"uncachedInputTokens":1000,"cachedInputTokens":2000,"cacheCreationTokens":3000,"outputTokens":600,"reasoningTokens":0},"costUsd":0.02385,"cacheSavingsUsd":0.0054,"pricedCachedInputTokens":2000,"categoryCostUsd":{"input":0.003,"cacheRead":0.0006,"cacheWrite":0.01125,"output":0.009},"costSource":"modelPriced","records":1,"unpricedRecords":0,"unpricedTokens":0,"sessions":1}"#,
                r#"{"day":"2026-03-01","hourStart":"2026-03-01T11:00:00.000Z","provider":"claude","model":"sonnet","sourcePath":"/a.jsonl","totals":{"uncachedInputTokens":10,"cachedInputTokens":0,"cacheCreationTokens":0,"outputTokens":5,"reasoningTokens":0},"costUsd":0,"cacheSavingsUsd":0,"costSource":"unpriced","records":1,"unpricedRecords":1,"unpricedTokens":15,"sessions":1}"#,
                r#"{"day":"2026-03-01","hourStart":"2026-03-01T12:00:00.000Z","provider":"grok","model":"grok-4","totals":{"uncachedInputTokens":90,"cachedInputTokens":50,"cacheCreationTokens":0,"outputTokens":30,"reasoningTokens":0},"costUsd":0.01,"cacheSavingsUsd":0,"pricedCachedInputTokens":50,"categoryCostUsd":{"input":0.003103,"cacheRead":0.001724,"cacheWrite":0,"output":0.005172},"costSource":"providerReported","records":1,"unpricedRecords":0,"unpricedTokens":0,"sessions":1}"#,
            ]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<String>>()
        );
    }

    #[test]
    fn aggregates_in_a_fixed_offset_zone() {
        let mut options = base_options();
        options.to_day = Box::new(|timestamp| utc_day(timestamp + 7 * HOUR_MS).expect("utc day"));
        let mut aggregator = UsageAggregator::new(options);
        assert_eq!(
            add_all(&mut aggregator),
            vec![
                true, false, true, true, false, true, false, true, true, false, true, false, true,
                true, true
            ]
        );
        let result = aggregator.finish().expect("result");
        assert_eq!(result.duplicates_dropped, 3);
        assert_eq!(result.out_of_window, 1);
        let mut expected: Vec<String> = BASE_BUCKETS.map(str::to_owned).to_vec();
        expected[1] = r#"{"day":"2026-03-01","provider":"claude","model":"claude-sonnet-4-5","totals":{"uncachedInputTokens":105,"cachedInputTokens":0,"cacheCreationTokens":0,"outputTokens":15,"reasoningTokens":0},"costUsd":0.00054,"cacheSavingsUsd":0,"categoryCostUsd":{"input":0.000315,"cacheRead":0,"cacheWrite":0,"output":0.000225},"costSource":"modelPriced","records":2,"unpricedRecords":0,"unpricedTokens":0,"sessions":2}"#.to_owned();
        assert_eq!(bucket_strings(&result), expected);
    }

    #[test]
    fn formats_the_node_date_range() {
        assert_eq!(
            format_iso(-8_640_000_000_000_000).as_deref(),
            Some("-271821-04-20T00:00:00.000Z")
        );
        assert_eq!(format_iso(-1).as_deref(), Some("1969-12-31T23:59:59.999Z"));
        assert_eq!(format_iso(0).as_deref(), Some("1970-01-01T00:00:00.000Z"));
        assert_eq!(
            format_iso(8_640_000_000_000_000).as_deref(),
            Some("+275760-09-13T00:00:00.000Z")
        );
        assert_eq!(format_iso(8_640_000_000_000_001), None);
        assert_eq!(format_iso(-8_640_000_000_000_001), None);
    }

    #[test]
    fn hourly_window_spanning_the_epoch_keeps_distinct_hour_starts() {
        let mut options = base_options();
        options.to_day = Box::new(|timestamp| {
            format_iso(timestamp)
                .map(|text| text.chars().take(10).collect())
                .unwrap_or_default()
        });
        options.hourly_window = Some((-7_200_001, 3_600_001));
        let mut aggregator = UsageAggregator::new(options);
        let make = |timestamp_ms: i64, session: &str, uncached: u64, output: u64| UsageRecord {
            provider: "claude".to_owned(),
            timestamp_ms,
            model: "claude-sonnet-4-5".to_owned(),
            rate_model: None,
            session_id: session.to_owned(),
            totals: UsageTokenTotals {
                uncached_input_tokens: uncached,
                cached_input_tokens: 0,
                cache_creation_tokens: 0,
                output_tokens: output,
                reasoning_tokens: 0,
            },
            cache_creation_1h_tokens: None,
            reported_cost_usd: None,
            speed: UsageSpeed::Standard,
            unresolved_service_tier_turn_id: None,
            dedupe_key: None,
        };
        let records = [
            make(-5_400_000, "s1", 10, 1),
            make(-1_800_000, "s2", 20, 2),
            make(0, "s3", 30, 3),
            make(3_600_000, "s4", 40, 4),
        ];
        assert_eq!(
            records
                .iter()
                .map(|record| aggregator.add(record, None))
                .collect::<Vec<_>>(),
            vec![true, true, true, true]
        );
        let result = aggregator.finish().expect("result");
        assert_eq!(result.duplicates_dropped, 0);
        assert_eq!(result.out_of_window, 0);
        assert_eq!(
            bucket_strings(&result),
            vec![
                r#"{"day":"1969-12-31","hourStart":"1969-12-31T21:59:59.999Z","provider":"claude","model":"claude-sonnet-4-5","totals":{"uncachedInputTokens":10,"cachedInputTokens":0,"cacheCreationTokens":0,"outputTokens":1,"reasoningTokens":0},"costUsd":0.000045,"cacheSavingsUsd":0,"categoryCostUsd":{"input":0.00003,"cacheRead":0,"cacheWrite":0,"output":0.000015},"costSource":"modelPriced","records":1,"unpricedRecords":0,"unpricedTokens":0,"sessions":1}"#,
                r#"{"day":"1969-12-31","hourStart":"1969-12-31T22:59:59.999Z","provider":"claude","model":"claude-sonnet-4-5","totals":{"uncachedInputTokens":20,"cachedInputTokens":0,"cacheCreationTokens":0,"outputTokens":2,"reasoningTokens":0},"costUsd":0.00009,"cacheSavingsUsd":0,"categoryCostUsd":{"input":0.00006,"cacheRead":0,"cacheWrite":0,"output":0.00003},"costSource":"modelPriced","records":1,"unpricedRecords":0,"unpricedTokens":0,"sessions":1}"#,
                r#"{"day":"1970-01-01","hourStart":"1969-12-31T23:59:59.999Z","provider":"claude","model":"claude-sonnet-4-5","totals":{"uncachedInputTokens":30,"cachedInputTokens":0,"cacheCreationTokens":0,"outputTokens":3,"reasoningTokens":0},"costUsd":0.000135,"cacheSavingsUsd":0,"categoryCostUsd":{"input":0.00009,"cacheRead":0,"cacheWrite":0,"output":0.000045},"costSource":"modelPriced","records":1,"unpricedRecords":0,"unpricedTokens":0,"sessions":1}"#,
                r#"{"day":"1970-01-01","hourStart":"1970-01-01T00:59:59.999Z","provider":"claude","model":"claude-sonnet-4-5","totals":{"uncachedInputTokens":40,"cachedInputTokens":0,"cacheCreationTokens":0,"outputTokens":4,"reasoningTokens":0},"costUsd":0.00018,"cacheSavingsUsd":0,"categoryCostUsd":{"input":0.00012,"cacheRead":0,"cacheWrite":0,"output":0.00006},"costSource":"modelPriced","records":1,"unpricedRecords":0,"unpricedTokens":0,"sessions":1}"#,
            ]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<String>>()
        );
    }

    #[test]
    fn filters_by_day_or_exact_time() {
        let utc = |timestamp: i64| utc_day(timestamp).expect("utc day");
        assert!(in_window(
            &utc,
            "2026-03-01",
            "2026-03-01",
            None,
            ms("2026-03-01T23:59:59.999Z")
        ));
        assert!(!in_window(
            &utc,
            "2026-03-01",
            "2026-03-01",
            Some((0, 10)),
            10
        ));
    }

    #[test]
    fn rounds_halves_up() {
        assert_eq!(js_round(0.49999999999999994), 0.0);
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(-2.5), -2.0);
        assert_eq!(js_round(3103.5), 3104.0);
    }
}
