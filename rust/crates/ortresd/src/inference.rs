//! `server.getThreadInferenceRequest`, ported from `latestForThread` in
//! `apps/server/src/persistence/InferenceRequests.ts`. Every `None` hands the
//! request to Node: a row Node's schema would reject or rewrite, a value whose
//! JSON or date text this port does not reproduce, or a database error.

pub mod inference_admission;
pub mod inference_discovery;
pub mod inference_gateway;
pub mod inference_host;
pub mod inference_image_checks;
pub mod inference_server_registry;
pub mod local_engine_manager;

use crate::methods::is_untrimmed;
use ortres_fs::collation::{Unsortable, check_sortable};
use rusqlite::Connection;
use rusqlite::types::ValueRef;
use serde_json::{Map, Value};

/// `MIN_DECODE_WINDOW_MS` in InferenceRequests.ts.
const MIN_DECODE_WINDOW_MS: f64 = 100.0;
const PURPOSES: &[&str] = &["interactive", "scheduled", "background"];
const STATUSES: &[&str] = &["completed", "failed", "cancelled", "rejected"];
/// `InferenceFailureCause` in packages/contracts/src/inference.ts.
const FAILURE_CAUSES: &[&str] = &[
    "unknown",
    "transport",
    "cancelled",
    "upstream-http",
    "context-overflow",
    "unsupported-field",
    "tool-format",
    "empty-completed",
    "watchdog-loop",
    "watchdog-reasoning-limit",
    "watchdog-idle",
];
/// Integers a JavaScript number holds exactly.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// The `{ last }` result for `thread_id`.
pub fn latest_for_thread(connection: &Connection, thread_id: &str) -> Option<Value> {
    let records = read_records(
        connection,
        "SELECT * FROM inference_requests
         WHERE thread_id = ?1 AND status = 'completed'
         ORDER BY received_at DESC
         LIMIT 2",
        thread_id,
    )?;
    let mut records = records.into_iter();
    let Some(latest) = records.next() else {
        return Some(single("last", Value::Null));
    };
    let previous = records.next();
    Some(single(
        "last",
        Value::Object(latest.last_request(previous.as_ref())?),
    ))
}

/// The rows `sql` selects, when Node's `Row` schema decodes every one unchanged.
fn read_records(
    connection: &Connection,
    sql: &str,
    parameter: impl rusqlite::ToSql,
) -> Option<Vec<Record>> {
    let mut statement = connection.prepare_cached(sql).ok()?;
    let names: Vec<String> = statement.column_names().map(str::to_string).collect();
    let mut rows = statement.query([parameter]).ok()?;
    let mut records = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let column = |name: &str| {
            names
                .iter()
                .position(|column| column == name)
                .and_then(|index| row.get_ref(index).ok())
        };
        records.push(Record::read(&column)?);
    }
    Some(records)
}

/// `server.getInferenceUsage`, ported from `summarize`, at `now` in milliseconds.
/// Node turns a row its schema rejects into an empty summary; that goes to Node too.
/// `Some(Err(Unsortable))` when a server, model or purpose may sort unlike Node's collation.
pub fn usage(connection: &Connection, window: &str, now: i64) -> Option<Result<Value, Unsortable>> {
    let window_ms: i64 = match window {
        "24h" => 24 * 60 * 60 * 1_000,
        "7d" => 7 * 24 * 60 * 60 * 1_000,
        _ => return None,
    };
    let records = read_records(
        connection,
        "SELECT * FROM inference_requests WHERE received_at >= ?1",
        now - window_ms,
    )?;
    let mut groups: Vec<Vec<Record>> = Vec::new();
    for record in records {
        let same = |group: &&mut Vec<Record>| {
            group.first().is_some_and(|first| {
                first.server_id == record.server_id
                    && first.model == record.model
                    && first.purpose == record.purpose
            })
        };
        match groups.iter_mut().find(same) {
            Some(group) => group.push(record),
            None => groups.push(vec![record]),
        }
    }
    // `localeCompare` on server, model and purpose; a tie would leave the order to SQLite's.
    let collator = ortres_fs::browse::COLLATOR.as_ref()?;
    let keys = groups
        .iter()
        .flatten()
        .flat_map(|record| [&record.server_id, &record.model, &record.purpose].map(String::as_str));
    if let Err(unsortable) = check_sortable(keys) {
        return Some(Err(unsortable));
    }
    let order = |a: &Record, b: &Record| {
        collator
            .compare(&a.server_id, &b.server_id)
            .then_with(|| collator.compare(&a.model, &b.model))
            .then_with(|| collator.compare(&a.purpose, &b.purpose))
    };
    let mut firsts: Vec<(&Record, usize)> = groups
        .iter()
        .enumerate()
        .filter_map(|(index, group)| group.first().map(|first| (first, index)))
        .collect();
    firsts.sort_by(|(a, _), (b, _)| order(a, b));
    if firsts
        .windows(2)
        .any(|pair| order(pair[0].0, pair[1].0) != std::cmp::Ordering::Less)
    {
        return None;
    }
    let rows = firsts
        .iter()
        .map(|(_, index)| usage_row(groups.get(*index)?))
        .collect::<Option<Vec<_>>>()?;
    let mut summary = Map::new();
    summary.insert("window".into(), Value::String(window.to_string()));
    summary.insert(
        "generatedAt".into(),
        Value::String(crate::iso::format(now as f64)?),
    );
    summary.insert("rows".into(), Value::Array(rows));
    Some(Ok(Value::Object(summary)))
}

/// One `InferenceUsageRow`, keys in its schema's order.
fn usage_row(group: &[Record]) -> Option<Value> {
    let first = group.first()?;
    let failures: Vec<&Record> = group.iter().filter(|record| record.is_failure()).collect();
    let mut row = Map::new();
    row.insert("serverId".into(), Value::String(first.server_id.clone()));
    row.insert("model".into(), Value::String(first.model.clone()));
    row.insert("purpose".into(), Value::String(first.purpose.clone()));
    row.insert("requests".into(), Value::from(group.len()));
    row.insert("failed".into(), Value::from(failures.len()));
    row.insert(
        "promptTokens".into(),
        total(group.iter().map(|record| record.prompt_tokens))?,
    );
    row.insert(
        "cachedPromptTokens".into(),
        total(group.iter().map(|record| record.cached_prompt_tokens))?,
    );
    row.insert(
        "promptTokensWithCacheData".into(),
        total(
            group
                .iter()
                .filter(|record| record.cached_prompt_tokens.is_some())
                .map(|record| record.prompt_tokens),
        )?,
    );
    row.insert(
        "completionTokens".into(),
        total(group.iter().map(|record| record.completion_tokens))?,
    );
    if let Some(latest) = failures
        .iter()
        .map(|record| record.received_at)
        .reduce(f64::max)
    {
        // Node keeps the first of equally recent failures in SQLite's row order.
        let mut tied = failures
            .iter()
            .filter(|record| record.received_at == latest)
            .map(|record| record.last_failure());
        let last_failure = tied.next()??;
        for other in tied {
            if other? != last_failure {
                return None;
            }
        }
        row.insert("lastFailure".into(), Value::Object(last_failure));
    }
    row.insert(
        "queueWaitMs".into(),
        distribution(group.iter().map(|record| record.queue_wait_ms))?,
    );
    row.insert(
        "ttftMs".into(),
        distribution(group.iter().map(|record| record.ttft_ms))?,
    );
    row.insert(
        "decodeTokensPerSecond".into(),
        distribution(group.iter().map(Record::decode_speed))?,
    );
    Some(Value::Object(row))
}

/// `sum` for a `NonNegativeInt` field: whole, non-negative and exact, or Node's
/// encoding may fail or its float order matter.
fn total(values: impl Iterator<Item = Option<f64>>) -> Option<Value> {
    let mut sum = 0.0;
    for value in values.flatten() {
        if value < 0.0 || value.fract() != 0.0 {
            return None;
        }
        sum += value;
        if sum > MAX_SAFE_INTEGER {
            return None;
        }
    }
    js_number(sum)
}

/// `distribution`: nearest-rank p50 and p95 over the measured values.
fn distribution(values: impl Iterator<Item = Option<f64>>) -> Option<Value> {
    let mut known: Vec<f64> = values.flatten().collect();
    known.sort_by(f64::total_cmp);
    let at = |quantile: f64| {
        let rank = (quantile * known.len() as f64).ceil() as usize;
        match known.get(rank.max(1) - 1) {
            Some(value) => js_number(*value),
            None => Some(Value::Null),
        }
    };
    let mut object = Map::new();
    object.insert("n".into(), Value::from(known.len()));
    object.insert("p50".into(), at(0.5)?);
    object.insert("p95".into(), at(0.95)?);
    Some(Value::Object(object))
}

fn single(key: &str, value: Value) -> Value {
    let mut object = Map::new();
    object.insert(key.to_string(), value);
    Value::Object(object)
}

struct Record {
    server_id: String,
    model: String,
    purpose: String,
    status: String,
    failure_cause: Option<String>,
    upstream_http_status: Option<f64>,
    fallback_from: Option<String>,
    static_prefix_hash: Option<String>,
    received_at: f64,
    queue_wait_ms: Option<f64>,
    ttft_ms: Option<f64>,
    decode_ms: Option<f64>,
    duration_ms: Option<f64>,
    prompt_tokens: Option<f64>,
    cached_prompt_tokens: Option<f64>,
    completion_tokens: Option<f64>,
}

impl Record {
    /// The row as `Row` in InferenceRequests.ts decodes it, when it decodes unchanged.
    fn read<'a>(column: &dyn Fn(&str) -> Option<ValueRef<'a>>) -> Option<Self> {
        let text = |name: &str| match column(name)? {
            ValueRef::Text(bytes) => std::str::from_utf8(bytes).ok().map(str::to_string),
            _ => None,
        };
        let nullable = |name: &str| match column(name)? {
            ValueRef::Null => Some(None),
            ValueRef::Text(bytes) => std::str::from_utf8(bytes).ok().map(|t| Some(t.to_string())),
            _ => None,
        };
        let number = |value: ValueRef<'_>| match value {
            ValueRef::Integer(int) => {
                let float = int as f64;
                (float.abs() <= MAX_SAFE_INTEGER).then_some(float)
            }
            ValueRef::Real(real) => real.is_finite().then_some(real),
            _ => None,
        };
        let nullable_number = |name: &str| match column(name)? {
            ValueRef::Null => Some(None),
            value => number(value).map(Some),
        };
        let one_of = |value: &str, allowed: &[&str]| allowed.contains(&value);
        let entity_id = |value: &Option<String>| value.as_deref().is_none_or(is_entity_id);

        text("request_id")?;
        let server_id = text("server_id").filter(|id| is_server_id(id))?;
        let model = text("model").filter(|model| is_entity_id(model))?;
        for id in ["thread_id", "run_id", "parent_run_id"] {
            if !entity_id(&nullable(id)?) {
                return None;
            }
        }
        let purpose = text("purpose").filter(|purpose| one_of(purpose, PURPOSES))?;
        let status = text("status").filter(|status| one_of(status, STATUSES))?;
        let fallback_from = nullable("fallback_from")?;
        if !fallback_from.as_deref().is_none_or(is_server_id) {
            return None;
        }
        let failure_cause = nullable("failure_cause")?;
        if !failure_cause
            .as_deref()
            .is_none_or(|cause| one_of(cause, FAILURE_CAUSES))
        {
            return None;
        }
        nullable_number("reasoning_tokens")?;
        Some(Self {
            server_id,
            model,
            purpose,
            status,
            failure_cause,
            upstream_http_status: nullable_number("upstream_http_status")?,
            fallback_from,
            static_prefix_hash: nullable("static_prefix_hash")?,
            received_at: number(column("received_at")?)?,
            queue_wait_ms: nullable_number("queue_wait_ms")?,
            ttft_ms: nullable_number("ttft_ms")?,
            decode_ms: nullable_number("decode_ms")?,
            duration_ms: nullable_number("duration_ms")?,
            prompt_tokens: nullable_number("prompt_tokens")?,
            cached_prompt_tokens: nullable_number("cached_prompt_tokens")?,
            completion_tokens: nullable_number("completion_tokens")?,
        })
    }

    fn is_failure(&self) -> bool {
        self.status == "failed" || self.status == "rejected"
    }

    /// `decodeSpeed`: tokens per second, or `None` for a burst or a missing measure.
    fn decode_speed(&self) -> Option<f64> {
        match (self.completion_tokens, self.decode_ms) {
            (Some(tokens), Some(decode_ms)) if decode_ms >= MIN_DECODE_WINDOW_MS => {
                Some(tokens / (decode_ms / 1_000.0))
            }
            _ => None,
        }
    }

    /// `lastFailure`, keys in its schema's order.
    fn last_failure(&self) -> Option<Map<String, Value>> {
        let status = if self.status == "rejected" {
            "rejected"
        } else {
            "failed"
        };
        let mut failure = Map::new();
        failure.insert("status".into(), Value::String(status.into()));
        failure.insert(
            "at".into(),
            Value::String(crate::iso::format(self.received_at)?),
        );
        if let Some(cause) = &self.failure_cause {
            failure.insert("cause".into(), Value::String(cause.clone()));
        }
        if let Some(http_status) = self.upstream_http_status {
            if http_status < 0.0 || http_status.fract() != 0.0 {
                return None;
            }
            failure.insert("httpStatus".into(), js_number(http_status)?);
        }
        if let Some(cause) = &self.failure_cause {
            failure.insert("advice".into(), Value::String(advice(cause)?.into()));
        }
        Some(failure)
    }

    /// `InferenceThreadLastRequest`, keys in its schema's order, which Node's encoding writes.
    fn last_request(self, previous: Option<&Record>) -> Option<Map<String, Value>> {
        let count = |value: Option<f64>| match value {
            None => Some(Value::Null),
            // NonNegativeInt: anything else fails Node's encoding.
            Some(value) if value >= 0.0 && value.fract() == 0.0 => js_number(value),
            Some(_) => None,
        };
        let decode_speed = match self.decode_speed() {
            Some(speed) => js_number(speed)?,
            None => Value::Null,
        };
        let mut last = Map::new();
        last.insert("serverId".into(), Value::String(self.server_id.clone()));
        last.insert("model".into(), Value::String(self.model));
        last.insert(
            "completedAt".into(),
            Value::String(crate::iso::format(
                self.received_at + self.duration_ms.unwrap_or(0.0),
            )?),
        );
        last.insert("promptTokens".into(), count(self.prompt_tokens)?);
        last.insert(
            "cachedPromptTokens".into(),
            count(self.cached_prompt_tokens)?,
        );
        last.insert("completionTokens".into(), count(self.completion_tokens)?);
        last.insert("queueWaitMs".into(), count(self.queue_wait_ms)?);
        last.insert("ttftMs".into(), count(self.ttft_ms)?);
        last.insert("decodeTokensPerSecond".into(), decode_speed);
        if let Some(fallback_from) = self.fallback_from {
            last.insert("fallbackFrom".into(), Value::String(fallback_from));
        }
        if let Some(previous) = previous {
            if let (Some(before), Some(now)) =
                (&previous.static_prefix_hash, &self.static_prefix_hash)
            {
                last.insert("staticPrefixChanged".into(), Value::Bool(before != now));
            }
            last.insert(
                "serverChanged".into(),
                Value::Bool(previous.server_id != self.server_id),
            );
        }
        Some(last)
    }
}

/// `inferenceFailureAdvice` in apps/server/src/inference/InferenceDiagnostics.ts.
fn advice(cause: &str) -> Option<&'static str> {
    Some(match cause {
        "transport" => "Check that the model server is running and reachable.",
        "cancelled" => "The request was stopped before it completed.",
        "upstream-http" => "The model server answered with an error; check its status and logs.",
        "context-overflow" => "Compact the conversation or reduce its prompt and output budget.",
        "unsupported-field" => "Check the model server's supported request fields and protocol.",
        "tool-format" => "Check the server's tool-call format and schema compatibility.",
        "empty-completed" => {
            "The server completed without content; check its response protocol and model profile."
        }
        "watchdog-loop" => "The model repeated itself; try a different model or reasoning profile.",
        "watchdog-reasoning-limit" => {
            "The model reasoned without answering; lower reasoning or choose another model."
        }
        "watchdog-idle" => {
            "The server stopped producing output; check its health and loaded model."
        }
        "unknown" => "Inspect the model server's error logs for the request failure.",
        _ => return None,
    })
}

/// `TrimmedNonEmptyString` that decodes to itself.
fn is_entity_id(text: &str) -> bool {
    !text.is_empty() && is_untrimmed(text)
}

/// `InferenceServerId`: at most 64 characters, `^[a-zA-Z][a-zA-Z0-9_-]*$`.
fn is_server_id(id: &str) -> bool {
    id.len() <= 64
        && id.starts_with(|c: char| c.is_ascii_alphabetic())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// A number as `JSON.stringify` writes it, where Rust's text is known to agree:
/// safe integers, and fractions in plain decimal notation.
pub(crate) fn js_number(value: f64) -> Option<Value> {
    if value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER {
        // Truncation is exact here, and -0 writes as 0 in both.
        return Some(Value::from(value as i64));
    }
    if (1e-4..1e15).contains(&value.abs()) {
        return serde_json::Number::from_f64(value).map(Value::Number);
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn writes_numbers_like_json_stringify() {
        assert_eq!(js_number(12.0), Some(json!(12)));
        assert_eq!(js_number(-0.0), Some(json!(0)));
        assert_eq!(
            js_number(12.5).map(|v| v.to_string()).as_deref(),
            Some("12.5")
        );
        assert_eq!(
            js_number(1000.0 / 3.0).map(|v| v.to_string()).as_deref(),
            Some("333.3333333333333")
        );
        assert_eq!(js_number(0.00001), None);
        assert_eq!(js_number(1e300), None);
    }

    #[test]
    fn checks_server_ids() {
        assert!(is_server_id("ollama-1_x"));
        assert!(!is_server_id("1ollama"));
        assert!(!is_server_id("a b"));
        assert!(!is_server_id(&"a".repeat(65)));
    }

    fn database() -> Connection {
        let connection = Connection::open_in_memory().expect("memory");
        connection
            .execute_batch(
                "CREATE TABLE inference_requests (
                    request_id TEXT PRIMARY KEY, server_id TEXT NOT NULL, model TEXT NOT NULL,
                    thread_id TEXT, run_id TEXT, purpose TEXT NOT NULL, status TEXT NOT NULL,
                    received_at INTEGER NOT NULL, queue_wait_ms INTEGER, ttft_ms INTEGER,
                    decode_ms INTEGER, duration_ms INTEGER, prompt_tokens INTEGER,
                    cached_prompt_tokens INTEGER, completion_tokens INTEGER, parent_run_id TEXT,
                    fallback_from TEXT, static_prefix_hash TEXT, failure_cause TEXT,
                    upstream_http_status INTEGER, reasoning_tokens INTEGER)",
            )
            .expect("table");
        connection
    }

    fn insert(
        connection: &Connection,
        id: &str,
        server: &str,
        received_at: i64,
        hash: Option<&str>,
    ) {
        connection
            .execute(
                "INSERT INTO inference_requests (request_id, server_id, model, thread_id, purpose,
                 status, received_at, queue_wait_ms, ttft_ms, decode_ms, duration_ms, prompt_tokens,
                 cached_prompt_tokens, completion_tokens, static_prefix_hash)
                 VALUES (?1, ?2, 'm', 't', 'interactive', 'completed', ?3, 5, 40, 1500, 2000,
                 900, NULL, 100, ?4)",
                rusqlite::params![id, server, received_at, hash],
            )
            .expect("insert");
    }

    #[test]
    fn answers_from_the_two_latest_completed_rows() {
        let connection = database();
        assert_eq!(
            latest_for_thread(&connection, "t"),
            Some(json!({ "last": null }))
        );
        insert(&connection, "a", "one", 1_000, Some("h1"));
        insert(&connection, "b", "two", 2_000, Some("h2"));
        assert_eq!(
            latest_for_thread(&connection, "t").map(|v| v.to_string()),
            Some(
                r#"{"last":{"serverId":"two","model":"m","completedAt":"1970-01-01T00:00:04.000Z","promptTokens":900,"cachedPromptTokens":null,"completionTokens":100,"queueWaitMs":5,"ttftMs":40,"decodeTokensPerSecond":66.66666666666667,"staticPrefixChanged":true,"serverChanged":true}}"#
                    .to_string()
            )
        );
    }

    #[test]
    fn hands_back_rows_node_would_reject() {
        let connection = database();
        insert(&connection, "a", "1bad", 1_000, None);
        assert_eq!(latest_for_thread(&connection, "t"), None);
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_usage(
        connection: &Connection,
        id: &str,
        server: &str,
        model: &str,
        status: &str,
        received_at: i64,
        cause: Option<&str>,
        http_status: Option<i64>,
    ) {
        connection
            .execute(
                "INSERT INTO inference_requests (request_id, server_id, model, purpose, status,
                 received_at, queue_wait_ms, ttft_ms, decode_ms, prompt_tokens,
                 cached_prompt_tokens, completion_tokens, failure_cause, upstream_http_status)
                 VALUES (?1, ?2, ?3, 'interactive', ?4, ?5, 7, 30, 300, 1000, 200, 100, ?6, ?7)",
                rusqlite::params![id, server, model, status, received_at, cause, http_status],
            )
            .expect("insert");
    }

    const DAY: i64 = 86_400_000;

    fn answered(connection: &Connection, window: &str, now: i64) -> Option<Value> {
        usage(connection, window, now).and_then(Result::ok)
    }

    #[test]
    fn summarizes_the_window_like_node() {
        let connection = database();
        let now = 10 * DAY;
        insert_usage(
            &connection,
            "old",
            "b",
            "m",
            "completed",
            now - 2 * DAY,
            None,
            None,
        );
        insert_usage(
            &connection,
            "x",
            "b",
            "m",
            "completed",
            now - 1_000,
            None,
            None,
        );
        insert_usage(
            &connection,
            "y",
            "b",
            "m",
            "failed",
            now - 5_000,
            Some("upstream-http"),
            Some(503),
        );
        insert_usage(
            &connection,
            "z",
            "a",
            "m",
            "rejected",
            now - 9_000,
            None,
            None,
        );
        assert_eq!(
            answered(&connection, "24h", now).map(|v| v.to_string()),
            Some(
                concat!(
                    r#"{"window":"24h","generatedAt":"1970-01-11T00:00:00.000Z","rows":["#,
                    r#"{"serverId":"a","model":"m","purpose":"interactive","requests":1,"failed":1,"promptTokens":1000,"cachedPromptTokens":200,"promptTokensWithCacheData":1000,"completionTokens":100,"lastFailure":{"status":"rejected","at":"1970-01-10T23:59:51.000Z"},"queueWaitMs":{"n":1,"p50":7,"p95":7},"ttftMs":{"n":1,"p50":30,"p95":30},"decodeTokensPerSecond":{"n":1,"p50":333.33333333333337,"p95":333.33333333333337}},"#,
                    r#"{"serverId":"b","model":"m","purpose":"interactive","requests":2,"failed":1,"promptTokens":2000,"cachedPromptTokens":400,"promptTokensWithCacheData":2000,"completionTokens":200,"lastFailure":{"status":"failed","at":"1970-01-10T23:59:55.000Z","cause":"upstream-http","httpStatus":503,"advice":"The model server answered with an error; check its status and logs."},"queueWaitMs":{"n":2,"p50":7,"p95":7},"ttftMs":{"n":2,"p50":30,"p95":30},"decodeTokensPerSecond":{"n":2,"p50":333.33333333333337,"p95":333.33333333333337}}"#,
                    "]}"
                )
                .to_string()
            )
        );
        assert_eq!(
            answered(&connection, "7d", now).and_then(|v| v["rows"][1]["requests"].as_u64()),
            Some(3)
        );
        assert_eq!(answered(&connection, "1h", now), None);
    }

    #[test]
    fn summarizes_nothing() {
        let connection = database();
        assert_eq!(
            answered(&connection, "7d", DAY),
            Some(json!({ "window": "7d", "generatedAt": "1970-01-02T00:00:00.000Z", "rows": [] }))
        );
    }

    #[test]
    fn hands_back_what_node_could_order_or_read_differently() {
        let connection = database();
        insert_usage(
            &connection,
            "a",
            "s",
            "m",
            "failed",
            DAY,
            Some("transport"),
            None,
        );
        insert_usage(
            &connection,
            "b",
            "s",
            "m",
            "failed",
            DAY,
            Some("unknown"),
            None,
        );
        assert_eq!(answered(&connection, "24h", DAY), None);

        let connection = database();
        insert_usage(&connection, "a", "s", "m", "failed", DAY, None, None);
        insert_usage(&connection, "b", "s", "m", "failed", DAY, None, None);
        assert!(answered(&connection, "24h", DAY).is_some());
        insert_usage(&connection, "c", "s", "m", "weird", DAY, None, None);
        assert_eq!(answered(&connection, "24h", DAY), None);
    }

    #[test]
    fn sorts_like_locale_compare() {
        let connection = database();
        for (id, model) in [
            ("1", "b"),
            ("2", "B"),
            ("3", "a-2"),
            ("4", "a10"),
            ("5", "a2"),
        ] {
            insert_usage(&connection, id, "s", model, "completed", DAY, None, None);
        }
        let models: Vec<String> = answered(&connection, "24h", DAY).expect("usage")["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .map(|row| row["model"].as_str().unwrap_or_default().to_string())
            .collect();
        assert_eq!(models, ["a-2", "a10", "a2", "b", "B"]);

        // A model name icu4x may order unlike Node goes to Node with the locale reason.
        insert_usage(&connection, "6", "s", "模型", "completed", DAY, None, None);
        assert_eq!(usage(&connection, "24h", DAY), Some(Err(Unsortable)));
    }
}
