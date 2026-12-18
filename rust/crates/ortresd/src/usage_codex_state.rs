//! `CodexScanState`'s schema (`apps/server/src/provider/Drivers/codexUsage.ts`): the JSON a
//! transcript read saves in `position.state` and decodes again to resume a grown rollout.
//!
//! [`CodexScanState::encode`] writes Node's encoded form, keys in schema order with the optional
//! ones only when set. [`CodexScanState::decode`] is `Schema.decodeUnknownOption`: `Some(None)`
//! for a value the schema rejects (Node then reads the file from its start), and `None` to hand
//! back where Rust cannot hold what Node accepts: a number past `MAX_SAFE_INTEGER` or a fraction in
//! a `Schema.Finite` timestamp.

use serde_json::{Map, Value, json};

use crate::usage_codex::{
    CODEX_USAGE_FIELDS, CodexScanState, CodexTokenUsage, CodexUnreportedRequest,
};
use crate::usage_pricing::UsageSpeed;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn speed_name(speed: UsageSpeed) -> &'static str {
    match speed {
        UsageSpeed::Standard => "standard",
        UsageSpeed::Fast => "fast",
        UsageSpeed::Ultrafast => "ultrafast",
    }
}

fn usage_json(usage: &CodexTokenUsage) -> Value {
    Value::Object(
        CODEX_USAGE_FIELDS
            .iter()
            .zip(usage.0)
            .map(|(name, value)| ((*name).to_owned(), json!(value)))
            .collect(),
    )
}

fn request_json(request: &CodexUnreportedRequest) -> Value {
    let mut map = Map::new();
    map.insert("timestampMs".into(), json!(request.timestamp_ms));
    map.insert("model".into(), json!(request.model));
    map.insert("turnId".into(), json!(request.turn_id));
    map.insert("speed".into(), json!(speed_name(request.speed)));
    map.insert(
        "sawThreadSettings".into(),
        json!(request.saw_thread_settings),
    );
    map.insert("usage".into(), usage_json(&request.usage));
    Value::Object(map)
}

/// A JSON number as an `i64`: `Some(None)` when it is not a number (or `integer` and has a
/// fraction), `None` past `MAX_SAFE_INTEGER` or, for a `Schema.Finite` (`integer == false`), a
/// fraction Rust cannot hold.
fn number(value: Option<&Value>, integer: bool) -> Option<Option<i64>> {
    let Some(number) = value.and_then(Value::as_f64) else {
        return Some(None);
    };
    if number.abs() > MAX_SAFE_INTEGER {
        return None;
    }
    if number.fract() != 0.0 {
        return if integer { Some(None) } else { None };
    }
    #[allow(clippy::cast_possible_truncation)]
    Some(Some(number as i64))
}

/// `TokenCount`: an integer `>= 0`.
fn token_count(value: Option<&Value>) -> Option<Option<i64>> {
    Some(number(value, true)?.filter(|count| *count >= 0))
}

fn speed(value: Option<&Value>) -> Option<UsageSpeed> {
    match value?.as_str()? {
        "standard" => Some(UsageSpeed::Standard),
        "fast" => Some(UsageSpeed::Fast),
        "ultrafast" => Some(UsageSpeed::Ultrafast),
        _ => None,
    }
}

/// `CodexTokenUsage`: six token counts and the consistency filter.
fn decode_usage(value: &Value) -> Option<Option<CodexTokenUsage>> {
    let Value::Object(fields) = value else {
        return Some(None);
    };
    let mut values = [0; 6];
    for (slot, name) in values.iter_mut().zip(CODEX_USAGE_FIELDS) {
        let Some(count) = token_count(fields.get(name))? else {
            return Some(None);
        };
        *slot = count;
    }
    CodexTokenUsage::checked(values)
}

fn decode_request(value: &Value) -> Option<Option<CodexUnreportedRequest>> {
    let Value::Object(fields) = value else {
        return Some(None);
    };
    let Some(timestamp_ms) = number(fields.get("timestampMs"), false)? else {
        return Some(None);
    };
    let usage = match fields.get("usage") {
        Some(usage) => decode_usage(usage)?,
        None => None,
    };
    let Some(usage) = usage else {
        return Some(None);
    };
    let (Some(model), Some(turn_id), Some(speed), Some(saw_thread_settings)) = (
        fields.get("model").and_then(Value::as_str),
        fields.get("turnId").and_then(Value::as_str),
        speed(fields.get("speed")),
        fields.get("sawThreadSettings").and_then(Value::as_bool),
    ) else {
        return Some(None);
    };
    Some(Some(CodexUnreportedRequest {
        timestamp_ms,
        model: model.to_owned(),
        turn_id: turn_id.to_owned(),
        speed,
        saw_thread_settings,
        usage,
    }))
}

impl CodexScanState {
    /// `Schema.encodeSync(CodexScanState)`.
    pub fn encode(&self) -> Value {
        let mut map = Map::new();
        map.insert("model".into(), json!(self.model));
        map.insert("speed".into(), json!(speed_name(self.speed)));
        map.insert("sessionId".into(), json!(self.session_id));
        map.insert(
            "lastUsageSignature".into(),
            json!(self.last_usage_signature),
        );
        map.insert(
            "lastCumulativeUsage".into(),
            self.last_cumulative_usage
                .as_ref()
                .map_or(Value::Null, usage_json),
        );
        if let Some(signature) = &self.sequence_start_signature {
            map.insert("sequenceStartSignature".into(), json!(signature));
        }
        if let Some(at) = self.latest_cumulative_at_ms {
            map.insert("latestCumulativeAtMs".into(), json!(at));
        }
        if let Some(requests) = &self.unreported_requests {
            map.insert(
                "unreportedRequests".into(),
                Value::Array(requests.iter().map(request_json).collect()),
            );
        }
        if let Some(active) = self.request_ledger_active {
            map.insert("requestLedgerActive".into(), json!(active));
        }
        map.insert("malformedRecords".into(), json!(self.malformed_records));
        if let Some(timestamps) = &self.malformed_record_timestamps {
            map.insert("malformedRecordTimestamps".into(), json!(timestamps));
        }
        map.insert("sawSessionMeta".into(), json!(self.saw_session_meta));
        map.insert("modelProvider".into(), json!(self.model_provider));
        map.insert("turnId".into(), json!(self.turn_id));
        map.insert("sawThreadSettings".into(), json!(self.saw_thread_settings));
        map.insert(
            "suppressingForkCopies".into(),
            json!(self.suppressing_fork_copies),
        );
        map.insert("forkCopyAnchorMs".into(), json!(self.fork_copy_anchor_ms));
        Value::Object(map)
    }

    /// `Schema.decodeUnknownOption(CodexScanState)`; see the module docs.
    pub fn decode(value: &Value) -> Option<Option<Self>> {
        let Value::Object(fields) = value else {
            return Some(None);
        };
        let string = |key: &str| fields.get(key).and_then(Value::as_str).map(str::to_owned);
        let boolean = |key: &str| fields.get(key).and_then(Value::as_bool);
        let (
            Some(model),
            Some(session_id),
            Some(model_provider),
            Some(turn_id),
            Some(speed),
            Some(saw_session_meta),
            Some(saw_thread_settings),
            Some(suppressing_fork_copies),
        ) = (
            string("model"),
            string("sessionId"),
            string("modelProvider"),
            string("turnId"),
            speed(fields.get("speed")),
            boolean("sawSessionMeta"),
            boolean("sawThreadSettings"),
            boolean("suppressingForkCopies"),
        )
        else {
            return Some(None);
        };
        let last_usage_signature = match fields.get("lastUsageSignature") {
            Some(Value::Null) => None,
            Some(Value::String(signature)) => Some(signature.clone()),
            _ => return Some(None),
        };
        let last_cumulative_usage = match fields.get("lastCumulativeUsage") {
            Some(Value::Null) => None,
            Some(usage) => match decode_usage(usage)? {
                Some(usage) => Some(usage),
                None => return Some(None),
            },
            None => return Some(None),
        };
        let sequence_start_signature = match fields.get("sequenceStartSignature") {
            None => None,
            Some(Value::String(signature)) => Some(signature.clone()),
            Some(_) => return Some(None),
        };
        let latest_cumulative_at_ms = match fields.get("latestCumulativeAtMs") {
            None => None,
            Some(at) => match number(Some(at), false)? {
                Some(at) => Some(at),
                None => return Some(None),
            },
        };
        let unreported_requests = match fields.get("unreportedRequests") {
            None => None,
            Some(Value::Array(items)) => {
                let mut requests = Vec::with_capacity(items.len());
                for item in items {
                    match decode_request(item)? {
                        Some(request) => requests.push(request),
                        None => return Some(None),
                    }
                }
                Some(requests)
            }
            Some(_) => return Some(None),
        };
        let request_ledger_active = match fields.get("requestLedgerActive") {
            None => None,
            Some(Value::Bool(active)) => Some(*active),
            Some(_) => return Some(None),
        };
        let Some(malformed_records) = token_count(fields.get("malformedRecords"))? else {
            return Some(None);
        };
        let malformed_record_timestamps = match fields.get("malformedRecordTimestamps") {
            None => None,
            Some(Value::Array(items)) => {
                let mut timestamps = Vec::with_capacity(items.len());
                for item in items {
                    match number(Some(item), false)? {
                        Some(at) => timestamps.push(at),
                        None => return Some(None),
                    }
                }
                Some(timestamps)
            }
            Some(_) => return Some(None),
        };
        let Some(fork_copy_anchor_ms) = number(fields.get("forkCopyAnchorMs"), false)? else {
            return Some(None);
        };
        Some(Some(Self {
            model,
            speed,
            session_id,
            last_usage_signature,
            last_cumulative_usage,
            sequence_start_signature,
            latest_cumulative_at_ms,
            unreported_requests,
            request_ledger_active,
            malformed_records: u64::try_from(malformed_records).ok()?,
            malformed_record_timestamps,
            saw_session_meta,
            model_provider,
            turn_id,
            saw_thread_settings,
            suppressing_fork_copies,
            fork_copy_anchor_ms,
        }))
    }
}
