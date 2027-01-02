//! Usage summaries in the shape the model reads: `mergeUsage` of
//! `packages/shared/src/usageMerge.ts`.

use std::collections::{BTreeMap, HashMap, HashSet};

use ortres_shared::date_parse::date_parse;
use serde_json::{Map, Value, json};

use super::UsagePreferences;

/// The client setting that keeps the page's choices, named as the web app's.
pub const PREFERENCES: &str = "usagePagePreferences";

pub fn stored_preferences(preferences: &UsagePreferences) -> Value {
    let hidden: Vec<String> = preferences
        .hidden_providers
        .iter()
        .map(|provider| format!("{provider:?}").to_lowercase())
        .collect();
    json!({
        "metric": preferences.metric.as_str(),
        "windowDays": preferences.window_days,
        "hiddenProviders": hidden,
    })
}

#[derive(Default)]
struct Sum {
    cost: f64,
    estimated: f64,
    tokens: f64,
}

impl Sum {
    fn add(&mut self, bucket: &Value) {
        self.cost += number(&bucket["costUsd"]);
        self.estimated += number(&bucket["estimatedCostUsd"]);
        self.tokens += tokens(bucket);
    }

    fn json(&self) -> Value {
        json!({
            "costUsd": self.cost,
            "estimatedCostUsd": self.estimated,
            "totalTokens": self.tokens,
        })
    }
}

#[derive(Default)]
struct Model {
    sum: Sum,
    input: f64,
    cached: f64,
    creation: f64,
    output: f64,
    records: f64,
    unpriced_records: f64,
    unpriced_tokens: f64,
    category: [f64; 4],
    speed: [f64; 3],
}

#[derive(Default)]
struct Period {
    sum: Sum,
    providers: BTreeMap<String, Sum>,
}

fn number(value: &Value) -> f64 {
    value.as_f64().unwrap_or_default()
}

/// Reasoning tokens are part of the output and are not added again.
fn tokens(bucket: &Value) -> f64 {
    [
        "uncachedInputTokens",
        "cachedInputTokens",
        "cacheCreationTokens",
        "outputTokens",
    ]
    .iter()
    .map(|key| number(&bucket["totals"][*key]))
    .sum()
}

#[derive(Default)]
struct CacheSavings {
    has_records: bool,
    has_priced: bool,
    has_unknown: bool,
    amount: f64,
}

impl CacheSavings {
    fn add(&mut self, bucket: &Value) {
        self.has_records |= number(&bucket["records"]) > 0.0;
        let cached = number(&bucket["totals"]["cachedInputTokens"]);
        if cached == 0.0 {
            return;
        }
        self.amount += number(&bucket["cacheSavingsUsd"]);
        if let Some(priced) = bucket["pricedCachedInputTokens"].as_f64() {
            self.has_priced |= priced > 0.0;
            self.has_unknown |= priced < cached;
            return;
        }
        // Older summaries only price savings for records split by category, so any unsplit cost is unknown.
        let known = number(&bucket["unpricedRecords"]) == 0.0
            && match bucket["categoryCostUsd"].as_object() {
                None => bucket["costSource"].as_str() == Some("modelPriced"),
                Some(_) => {
                    let cost = number(&bucket["costUsd"]);
                    let split = ["input", "cacheRead", "cacheWrite", "output"]
                        .iter()
                        .map(|key| number(&bucket["categoryCostUsd"][*key]))
                        .sum::<f64>();
                    cost - split < 1e-5
                }
            };
        self.has_priced |= known || number(&bucket["cacheSavingsUsd"]) != 0.0;
        self.has_unknown |= !known;
    }

    fn status(&self) -> &'static str {
        if !self.has_records {
            "unavailable"
        } else if !self.has_unknown {
            "complete"
        } else if self.has_priced {
            "partial"
        } else {
            "unavailable"
        }
    }
}

fn share(part: f64, whole: f64) -> f64 {
    if whole == 0.0 { 0.0 } else { part / whole }
}

fn add_category(into: &mut [f64; 4], bucket: &Value) {
    for (slot, key) in into
        .iter_mut()
        .zip(["input", "cacheRead", "cacheWrite", "output"])
    {
        *slot += number(&bucket["categoryCostUsd"][key]);
    }
}

fn add_speed(into: &mut [f64; 3], bucket: &Value) {
    for (slot, key) in into
        .iter_mut()
        .zip(["fastCostUsd", "ultrafastCostUsd", "speedPremiumUsd"])
    {
        *slot += number(&bucket[key]);
    }
}

fn category_json(cost: f64, [input, read, write, output]: [f64; 4]) -> Value {
    json!({
        "input": input,
        "cacheRead": read,
        "cacheWrite": write,
        "output": output,
        "unsplit": (cost - input - read - write - output).max(0.0),
    })
}

fn speed_json(cost: f64, [fast, ultrafast, premium]: [f64; 3]) -> Value {
    json!({
        "standard": (cost - fast - ultrafast).max(0.0),
        "fast": fast,
        "ultrafast": ultrafast,
        "premium": premium,
    })
}

fn periods(periods: BTreeMap<String, Period>, name: &str) -> Vec<Value> {
    periods
        .into_iter()
        .map(|(key, period)| {
            let providers: Map<String, Value> = period
                .providers
                .iter()
                .map(|(provider, sum)| (provider.clone(), sum.json()))
                .collect();
            let mut value = period.sum.json();
            value[name] = json!(key);
            value["byProvider"] = Value::Object(providers);
            value
        })
        .collect()
}

fn text_of(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// What makes two sources one directory.
fn legacy_key(print: &Value) -> String {
    ["hostId", "provider", "resolvedHomePath", "volumeId"]
        .map(|key| text_of(&print[key]))
        .join(" ")
}

fn source_key(parents: &HashMap<String, String>, print: &Value) -> String {
    root(parents, legacy_key(print))
}

fn root(parents: &HashMap<String, String>, mut key: String) -> String {
    while let Some(next) = parents.get(&key).filter(|next| **next != key) {
        key.clone_from(next);
    }
    key
}

/// Sources are one directory when their key or their `physicalSourceId` matches.
fn joined_sources(summaries: &[Reported]) -> HashMap<String, String> {
    let mut parents = HashMap::new();
    for reported in summaries {
        for source in list(&reported.summary["sources"]) {
            let print = &source["fingerprint"];
            let Some(physical) = print["physicalSourceId"].as_str() else {
                continue;
            };
            let legacy = root(&parents, legacy_key(print));
            let provider = text_of(&print["provider"]);
            let physical = root(&parents, format!("\0{provider}\0{physical}"));
            if legacy != physical {
                parents.insert(legacy, physical);
            }
        }
    }
    parents
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

/// One environment's answer.
pub struct Reported<'a> {
    pub id: &'a str,
    pub label: &'a str,
    pub summary: &'a Value,
}

fn cell(bucket: &Value) -> String {
    json!([
        bucket["day"],
        bucket["hourStart"],
        bucket["provider"],
        bucket["model"]
    ])
    .to_string()
}

fn buckets_of<'a>(summary: &'a Value, source: &Value) -> impl Iterator<Item = &'a Value> {
    let print = &source["fingerprint"];
    let (provider, path) = (print["provider"].clone(), print["resolvedHomePath"].clone());
    let alone = list(&summary["sources"])
        .iter()
        .filter(|entry| entry["fingerprint"]["provider"] == provider)
        .count()
        == 1;
    list(&summary["buckets"]).iter().filter(move |bucket| {
        bucket["provider"] == provider
            && (bucket["sourcePath"] == path || (bucket["sourcePath"].is_null() && alone))
    })
}

/// The summaries of several environments as one, with a directory that more than one of them
/// reads counted once (`claimSources` and `ownedContribution`). Also the copies left out, as
/// `environment: path`.
pub fn combined(mut reported: Vec<Reported>) -> (Value, Vec<String>) {
    let parents = joined_sources(&reported);
    let read_at = |summary: &Value| date_parse(text_of(&summary["readAt"])).unwrap_or_default();
    reported.sort_by(|a, b| {
        read_at(b.summary)
            .cmp(&read_at(a.summary))
            .then_with(|| a.id.cmp(b.id))
    });
    // The scan that counts for each directory: its environment and its place among the sources.
    let mut owners: HashMap<String, (usize, usize)> = HashMap::new();
    let mut sessions: HashMap<String, u64> = HashMap::new();
    let mut duplicates = Vec::new();
    for status in ["ok", "partial", "failed"] {
        for (environment, held) in reported.iter().enumerate() {
            for (place, source) in list(&held.summary["sources"]).iter().enumerate() {
                if source["status"] != status {
                    continue;
                }
                let key = source_key(&parents, &source["fingerprint"]);
                if owners.contains_key(&key) {
                    let path = text_of(&source["fingerprint"]["resolvedHomePath"]);
                    duplicates.push(format!("{}: {path}", held.label));
                    continue;
                }
                let distinct = source["distinctSessions"].as_u64().unwrap_or_default();
                sessions.insert(key.clone(), distinct);
                owners.insert(key, (environment, place));
            }
        }
    }
    // Cells only a newer partial scan has. A scan under another model filter counts other
    // records, so its cells are not missing ones.
    let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
    let mut extra: Vec<Vec<&Value>> = vec![Vec::new(); reported.len()];
    for (environment, held) in reported.iter().enumerate() {
        for source in list(&held.summary["sources"]) {
            let key = source_key(&parents, &source["fingerprint"]);
            let Some(&(owner, place)) = owners.get(&key).filter(|_| source["status"] == "partial")
            else {
                continue;
            };
            let owned = &reported[owner].summary;
            let scan = &owned["sources"][place];
            if scan["status"] != "ok"
                || read_at(held.summary) <= read_at(owned)
                || held.summary["modelFilter"] != owned["modelFilter"]
            {
                continue;
            }
            let cells = seen
                .entry(key.clone())
                .or_insert_with(|| buckets_of(owned, scan).map(cell).collect());
            let added: Vec<&Value> = buckets_of(held.summary, source)
                .filter(|bucket| cells.insert(cell(bucket)))
                .collect();
            if !added.is_empty() {
                extra[environment].extend(added);
                let distinct = source["distinctSessions"].as_u64().unwrap_or_default();
                let count = sessions.entry(key).or_default();
                *count = (*count).max(distinct);
            }
        }
    }
    let mut sources = Vec::new();
    let mut buckets = Vec::new();
    for (environment, held) in reported.iter().enumerate() {
        let mut providers = HashSet::new();
        let mut paths = HashSet::new();
        for (place, source) in list(&held.summary["sources"]).iter().enumerate() {
            let print = &source["fingerprint"];
            let key = source_key(&parents, print);
            if source["status"] == "missing" || owners.get(&key) != Some(&(environment, place)) {
                continue;
            }
            let provider = text_of(&print["provider"]);
            providers.insert(provider);
            paths.insert((provider, text_of(&print["resolvedHomePath"])));
            let mut source = source.clone();
            if let Some(count) = sessions.get(&key) {
                source["distinctSessions"] = json!(count);
            }
            sources.push(source);
        }
        for bucket in list(&held.summary["buckets"]) {
            let provider = text_of(&bucket["provider"]);
            let owned = match bucket["sourcePath"].as_str() {
                Some(path) => paths.contains(&(provider, path)),
                None => providers.contains(provider),
            };
            if owned
                || extra[environment]
                    .iter()
                    .any(|it| std::ptr::eq(*it, bucket))
            {
                buckets.push(bucket.clone());
            }
        }
    }
    let mut summary = reported
        .first()
        .map_or(Value::Null, |held| held.summary.clone());
    if !summary.is_null() {
        summary["sources"] = Value::Array(sources);
        summary["buckets"] = Value::Array(buckets);
    }
    (summary, duplicates)
}

/// The totals, rankings and periods of `summary`, under the model's keys. Hidden providers
/// are left out of every figure.
pub fn merged(summary: &Value, hidden: &[String]) -> Map<String, Value> {
    let shown = |provider: &str| !hidden.iter().any(|it| it == provider);
    let mut totals = Model::default();
    let mut savings = CacheSavings::default();
    let mut providers: BTreeMap<String, (Sum, u64)> = BTreeMap::new();
    let mut models: BTreeMap<(String, String), Model> = BTreeMap::new();
    let mut days: BTreeMap<String, Period> = BTreeMap::new();
    let mut hours: BTreeMap<String, Period> = BTreeMap::new();
    let mut sessions = 0;
    for source in summary["sources"].as_array().into_iter().flatten() {
        let provider = source["fingerprint"]["provider"]
            .as_str()
            .unwrap_or_default();
        if source["status"] == "missing" || !shown(provider) {
            continue;
        }
        let distinct = source["distinctSessions"].as_u64().unwrap_or_default();
        sessions += distinct;
        if distinct > 0 {
            providers.entry(provider.to_owned()).or_default().1 += distinct;
        }
    }
    for bucket in summary["buckets"].as_array().into_iter().flatten() {
        let provider = bucket["provider"].as_str().unwrap_or_default();
        if !shown(provider) {
            continue;
        }
        let name = bucket["model"].as_str().unwrap_or_default();
        let records = number(&bucket["records"]);
        let unpriced = number(&bucket["unpricedRecords"]);
        savings.add(bucket);
        providers
            .entry(provider.to_owned())
            .or_default()
            .0
            .add(bucket);
        let model = models
            .entry((provider.to_owned(), name.to_owned()))
            .or_default();
        for it in [model, &mut totals] {
            it.sum.add(bucket);
            it.input += number(&bucket["totals"]["uncachedInputTokens"]);
            it.cached += number(&bucket["totals"]["cachedInputTokens"]);
            it.creation += number(&bucket["totals"]["cacheCreationTokens"]);
            it.output += number(&bucket["totals"]["outputTokens"]);
            it.records += records;
            it.unpriced_records += unpriced;
            it.unpriced_tokens += match bucket["unpricedTokens"].as_f64() {
                Some(counted) => counted,
                None => share(tokens(bucket) * unpriced, records),
            };
            add_category(&mut it.category, bucket);
            add_speed(&mut it.speed, bucket);
        }
        let day = bucket["day"].as_str().map(|day| (&mut days, day));
        let hour = bucket["hourStart"].as_str().map(|hour| (&mut hours, hour));
        for (periods, key) in day.into_iter().chain(hour) {
            let period = periods.entry(key.to_owned()).or_default();
            period.sum.add(bucket);
            period
                .providers
                .entry(provider.to_owned())
                .or_default()
                .add(bucket);
        }
    }

    let cost = totals.sum.cost;
    let all_cost = cost + totals.sum.estimated;
    let all_tokens = totals.sum.tokens;
    let mut ranked: Vec<_> = providers.into_iter().collect();
    ranked.sort_by(|(_, (a, _)), (_, (b, _))| {
        (b.cost + b.estimated)
            .total_cmp(&(a.cost + a.estimated))
            .then_with(|| b.tokens.total_cmp(&a.tokens))
    });
    let providers: Vec<Value> = ranked
        .into_iter()
        .map(|(provider, (sum, sessions))| {
            let mut value = sum.json();
            value["provider"] = json!(provider);
            value["sessions"] = json!(sessions);
            value["costShare"] = json!(share(sum.cost + sum.estimated, all_cost));
            value["tokenShare"] = json!(share(sum.tokens, all_tokens));
            value
        })
        .collect();
    let mut ranked: Vec<_> = models.into_iter().collect();
    ranked.sort_by(|(_, a), (_, b)| {
        (b.sum.cost)
            .total_cmp(&a.sum.cost)
            .then_with(|| b.sum.tokens.total_cmp(&a.sum.tokens))
    });
    let models: Vec<Value> = ranked
        .into_iter()
        .map(|((provider, name), model)| {
            let mut value = model.sum.json();
            value["provider"] = json!(provider);
            value["model"] = json!(name);
            value["costShare"] = json!(share(model.sum.cost, cost));
            value["tokenShare"] = json!(share(model.sum.tokens, all_tokens));
            value["unpricedTokens"] = json!(model.unpriced_tokens);
            let unknown = model.records > 0.0 && model.unpriced_records >= model.records;
            value["isCostUnknown"] = json!(unknown && model.sum.estimated == 0.0);
            value["uncachedInputTokens"] = json!(model.input);
            value["cachedInputTokens"] = json!(model.cached);
            value["cacheCreationTokens"] = json!(model.creation);
            value["outputTokens"] = json!(model.output);
            value["categoryCost"] = category_json(model.sum.cost, model.category);
            value["speedCost"] = speed_json(model.sum.cost, model.speed);
            value
        })
        .collect();

    let mut total = totals.sum.json();
    total["cachedInputTokens"] = json!(totals.cached);
    total["uncachedInputTokens"] = json!(totals.input);
    total["outputTokens"] = json!(totals.output);
    total["sessions"] = json!(sessions);
    total["unpricedShare"] = json!(share(totals.unpriced_records, totals.records));
    total["cacheSavingsUsd"] = json!(savings.amount);
    total["cacheSavingsStatus"] = json!(savings.status());
    let mut merged = Map::new();
    merged.insert("totals".to_owned(), total);
    merged.insert("providers".to_owned(), json!(providers));
    merged.insert("models".to_owned(), json!(models));
    merged.insert("daily".to_owned(), json!(periods(days, "day")));
    merged.insert("hourly".to_owned(), json!(periods(hours, "hourStart")));
    merged.insert(
        "categoryCost".to_owned(),
        category_json(cost, totals.category),
    );
    merged.insert("speedCost".to_owned(), speed_json(cost, totals.speed));
    merged
}

/// The warnings of the sources behind the figures.
pub fn source_messages(summary: &Value, hidden: &[String]) -> Vec<String> {
    use ortres_shared::usage_format::{UsageSource, UsageSourceFingerprint, usage_source_messages};
    let sources: Vec<UsageSource> = summary["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|source| {
            let print = &source["fingerprint"];
            let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
            let provider = text(&print["provider"]);
            (!hidden.contains(&provider)).then(|| UsageSource {
                fingerprint: UsageSourceFingerprint {
                    host_id: text(&print["hostId"]),
                    provider,
                    resolved_home_path: text(&print["resolvedHomePath"]),
                    volume_id: print["volumeId"].as_str().map(str::to_owned),
                },
                status: text(&source["status"]),
                malformed_records: source["malformedRecords"].as_u64().unwrap_or_default(),
                message: source["message"].as_str().map(str::to_owned),
            })
        })
        .collect();
    usage_source_messages(&sources, None)
}
