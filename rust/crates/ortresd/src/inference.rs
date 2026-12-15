//! `server.getThreadInferenceRequest`, ported from `latestForThread` in
//! `apps/server/src/persistence/InferenceRequests.ts`. Every `None` hands the
//! request to Node: a row Node's schema would reject or rewrite, a value whose
//! JSON or date text this port does not reproduce, or a database error.

use crate::methods::is_untrimmed;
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
    let mut statement = connection
        .prepare_cached(
            "SELECT * FROM inference_requests
             WHERE thread_id = ?1 AND status = 'completed'
             ORDER BY received_at DESC
             LIMIT 2",
        )
        .ok()?;
    let names: Vec<String> = statement.column_names().map(str::to_string).collect();
    let mut rows = statement.query([thread_id]).ok()?;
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

fn single(key: &str, value: Value) -> Value {
    let mut object = Map::new();
    object.insert(key.to_string(), value);
    Value::Object(object)
}

struct Record {
    server_id: String,
    model: String,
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
        if !one_of(&text("purpose")?, PURPOSES) || !one_of(&text("status")?, STATUSES) {
            return None;
        }
        let fallback_from = nullable("fallback_from")?;
        if !fallback_from.as_deref().is_none_or(is_server_id) {
            return None;
        }
        if !nullable("failure_cause")?
            .as_deref()
            .is_none_or(|cause| one_of(cause, FAILURE_CAUSES))
        {
            return None;
        }
        nullable_number("upstream_http_status")?;
        nullable_number("reasoning_tokens")?;
        Some(Self {
            server_id,
            model,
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

    /// `InferenceThreadLastRequest`, keys in its schema's order, which Node's encoding writes.
    fn last_request(self, previous: Option<&Record>) -> Option<Map<String, Value>> {
        let count = |value: Option<f64>| match value {
            None => Some(Value::Null),
            // NonNegativeInt: anything else fails Node's encoding.
            Some(value) if value >= 0.0 && value.fract() == 0.0 => js_number(value),
            Some(_) => None,
        };
        let decode_speed = match (self.completion_tokens, self.decode_ms) {
            (Some(tokens), Some(decode_ms)) if decode_ms >= MIN_DECODE_WINDOW_MS => {
                js_number(tokens / (decode_ms / 1_000.0))?
            }
            _ => Value::Null,
        };
        let mut last = Map::new();
        last.insert("serverId".into(), Value::String(self.server_id.clone()));
        last.insert("model".into(), Value::String(self.model));
        last.insert(
            "completedAt".into(),
            Value::String(iso_at(self.received_at + self.duration_ms.unwrap_or(0.0))?),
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
fn js_number(value: f64) -> Option<Value> {
    if value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER {
        // Truncation is exact here, and -0 writes as 0 in both.
        return Some(Value::from(value as i64));
    }
    if (1e-4..1e15).contains(&value.abs()) {
        return serde_json::Number::from_f64(value).map(Value::Number);
    }
    None
}

/// `DateTime.formatIso` for whole milliseconds in years 1970 to 9999.
fn iso_at(millis: f64) -> Option<String> {
    if millis.fract() != 0.0 || !(0.0..=253_402_300_799_999.0).contains(&millis) {
        return None;
    }
    let millis = millis as i64;
    let days = millis.div_euclid(86_400_000);
    let of_day = millis.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        of_day / 60_000 % 60,
        of_day / 1_000 % 60,
        of_day % 1_000
    ))
}

/// Howard Hinnant's `civil_from_days`, for days since 1970-01-01.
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

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn formats_dates_like_to_iso_string() {
        assert_eq!(iso_at(0.0).as_deref(), Some("1970-01-01T00:00:00.000Z"));
        assert_eq!(
            iso_at(1_765_800_123_456.0).as_deref(),
            Some("2025-12-15T12:02:03.456Z")
        );
        assert_eq!(
            iso_at(951_782_400_000.0).as_deref(),
            Some("2000-02-29T00:00:00.000Z")
        );
        assert_eq!(
            iso_at(253_402_300_799_999.0).as_deref(),
            Some("9999-12-31T23:59:59.999Z")
        );
        assert_eq!(iso_at(253_402_300_800_000.0), None);
        assert_eq!(iso_at(1.5), None);
        assert_eq!(iso_at(-1.0), None);
    }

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
}
