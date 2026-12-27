//! The webhook delivery log, and the claims a delivery that did not run gives back.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};

use super::{Cause, Inner, ScheduledTaskError};
use crate::scheduled_tasks::webhook_dedupe::release_webhook_replay;
use crate::webhook_template::{WebhookRequest, redact_headers, redact_query};

const WEBHOOK_DELIVERY_RETENTION: i64 = 50;
const WEBHOOK_DEDUPE_DELIVERY_RETENTION: i64 = 20;
const WEBHOOK_FILTERED_DELIVERY_RETENTION: i64 = 20;
const WEBHOOK_DELIVERY_LOG_BODY_LIMIT: usize = 64 * 1024;
const WEBHOOK_DELIVERY_LOG_PROMPT_LIMIT: usize = 64 * 1024;
pub(super) const PROMPT_TOO_LONG: &str = "The filled-in prompt is too long.";
const RELAY_DELIVERY_PREFIX: &str = "delivery:relay:";

/// `dedupeError`.
pub(super) fn dedupe_error(cause: impl Cause) -> ScheduledTaskError {
    ScheduledTaskError::new("Could not persist webhook dedupe state.").cause(cause)
}

/// The first 64 Ki UTF-16 units, never half a surrogate pair.
pub(super) fn logged_prompt(prompt: &str) -> &str {
    let mut units = 0;
    for (at, character) in prompt.char_indices() {
        units += character.len_utf16();
        if units > WEBHOOK_DELIVERY_LOG_PROMPT_LIMIT {
            return &prompt[..at];
        }
    }
    prompt
}

/// The request as the log keeps it, and whether its body was cut.
fn logged_body(request: &WebhookRequest, body: &[u8]) -> (String, bool) {
    let Some(mut kept) = body.get(..WEBHOOK_DELIVERY_LOG_BODY_LIMIT) else {
        return (request.body_text.clone(), false);
    };
    if body.len() == kept.len() {
        return (request.body_text.clone(), false);
    }
    // A character the limit split is dropped instead of ending in U+FFFD.
    if let Some(last) = kept.utf8_chunks().last()
        && !last.invalid().is_empty()
        && std::str::from_utf8(last.invalid()).is_err_and(|error| error.error_len().is_none())
    {
        kept = &kept[..kept.len() - last.invalid().len()];
    }
    // `TextDecoder` drops a byte order mark.
    let kept = kept.strip_prefix(b"\xef\xbb\xbf").unwrap_or(kept);
    (String::from_utf8_lossy(kept).into_owned(), true)
}

fn headers_json(request: &WebhookRequest) -> String {
    let mut headers = Map::new();
    for (name, value) in redact_headers(&request.headers) {
        headers.insert(name, Value::String(value));
    }
    Value::Object(headers).to_string()
}

/// Each suppression bucket keeps its own rows, never real run history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bucket {
    Main,
    Dedupe,
    Filtered,
}

fn bucket(outcome: &str, error: Option<&str>) -> Bucket {
    match outcome {
        "filtered" => Bucket::Filtered,
        "duplicate" | "coalesced" | "rate_limited" => Bucket::Dedupe,
        _ if error == Some(PROMPT_TOO_LONG) => Bucket::Dedupe,
        _ => Bucket::Main,
    }
}

fn prune(connection: &Connection, task_id: &str, kept: Bucket) -> rusqlite::Result<()> {
    const ROW_BUCKET: &str = "CASE WHEN outcome = 'filtered' THEN 'filtered'
        WHEN outcome IN ('duplicate', 'coalesced', 'rate_limited') OR error = 'The filled-in prompt is too long.' THEN 'dedupe'
        ELSE 'main' END";
    let (name, limit) = match kept {
        Bucket::Main => ("main", WEBHOOK_DELIVERY_RETENTION),
        Bucket::Dedupe => ("dedupe", WEBHOOK_DEDUPE_DELIVERY_RETENTION),
        Bucket::Filtered => ("filtered", WEBHOOK_FILTERED_DELIVERY_RETENTION),
    };
    connection.execute(
        &format!(
            "DELETE FROM scheduled_task_webhook_deliveries
        WHERE task_id = ?1 AND {ROW_BUCKET} = ?2
          AND delivery_id NOT IN (
            SELECT delivery_id FROM scheduled_task_webhook_deliveries
            WHERE task_id = ?1 AND {ROW_BUCKET} = ?2
            ORDER BY received_at DESC, rowid DESC
            LIMIT ?3
          )"
        ),
        params![task_id, name, limit],
    )?;
    Ok(())
}

/// One row of the log.
pub(super) struct Delivery<'a> {
    pub id: &'a str,
    pub task_id: &'a str,
    pub received_at: &'a str,
    pub request: &'a WebhookRequest,
    pub body: &'a [u8],
    pub outcome: &'a str,
    pub signature_verified: bool,
    pub missing: &'a [String],
    pub rendered_prompt: Option<&'a str>,
    pub error: Option<&'a str>,
}

/// `replaceDeliveryRequest`: the held window shows the newest request.
pub(super) fn replace_request(
    connection: &Connection,
    delivery_id: &str,
    request: &WebhookRequest,
    body: &[u8],
) -> rusqlite::Result<()> {
    let (logged, truncated) = logged_body(request, body);
    connection.execute(
        "UPDATE scheduled_task_webhook_deliveries SET
        method = ?1, query = ?2,
        headers_json = ?3, body = ?4,
        body_bytes = ?5, body_truncated = ?6
        WHERE delivery_id = ?7",
        params![
            request.method,
            redact_query(&request.query),
            headers_json(request),
            logged,
            i64::try_from(body.len()).unwrap_or(i64::MAX),
            i64::from(truncated),
            delivery_id
        ],
    )?;
    Ok(())
}

impl Inner {
    /// `recordDelivery`.
    pub(super) async fn record_delivery(
        &self,
        delivery: Delivery<'_>,
    ) -> Result<(), ScheduledTaskError> {
        let (body, truncated) = logged_body(delivery.request, delivery.body);
        let sql = &self.services.sql;
        sql.with_transaction(async {
            sql.run(|connection| {
                // The task must exist, so that a delete cannot leave deliveries for a recreated
                // one. A held request retried after a rate limit reuses its relay delivery id;
                // the newer attempt replaces the logged one.
                connection.execute(
                    "INSERT INTO scheduled_task_webhook_deliveries (
                delivery_id, task_id, received_at, method, query, headers_json, body,
                body_bytes, body_truncated, outcome, signature_verified,
                missing_fields_json, rendered_prompt, error
              )
              SELECT
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14
              WHERE EXISTS (SELECT 1 FROM scheduled_tasks WHERE task_id = ?2)
              ON CONFLICT (delivery_id) DO UPDATE SET
                outcome = excluded.outcome,
                signature_verified = excluded.signature_verified,
                missing_fields_json = excluded.missing_fields_json,
                rendered_prompt = excluded.rendered_prompt,
                error = excluded.error",
                    params![
                        delivery.id,
                        delivery.task_id,
                        delivery.received_at,
                        delivery.request.method,
                        redact_query(&delivery.request.query),
                        headers_json(delivery.request),
                        body,
                        i64::try_from(delivery.body.len()).unwrap_or(i64::MAX),
                        i64::from(truncated),
                        delivery.outcome,
                        i64::from(delivery.signature_verified),
                        Value::from(delivery.missing.to_vec()).to_string(),
                        delivery.rendered_prompt.map(logged_prompt),
                        delivery.error,
                    ],
                )?;
                prune(
                    connection,
                    delivery.task_id,
                    bucket(delivery.outcome, delivery.error),
                )
            })
            .await
        })
        .await
        .map_err(|cause: rusqlite::Error| {
            ScheduledTaskError::new("Could not record webhook delivery.")
                .task(delivery.task_id)
                .cause(cause)
        })
    }

    /// `markDeliveryFailed`. A failure is only the log's.
    pub(super) async fn mark_delivery_failed(&self, delivery_id: &str, message: &str) {
        let sql = &self.services.sql;
        let marked: rusqlite::Result<()> = sql
            .with_transaction(async {
                sql.run(|connection| {
                    let updated = connection
                        .prepare(
                            "UPDATE scheduled_task_webhook_deliveries
              SET outcome = 'dispatch_failed', error = ?1
              WHERE delivery_id = ?2
              RETURNING task_id",
                        )?
                        .query_map(params![message, delivery_id], |row| row.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    // An oversized prompt moves the row into the suppression bucket.
                    match updated.first() {
                        Some(task_id) => prune(
                            connection,
                            task_id,
                            bucket("dispatch_failed", Some(message)),
                        ),
                        None => Ok(()),
                    }
                })
                .await
            })
            .await;
        if let Err(cause) = marked {
            tracing::debug!(%cause, "Could not mark a webhook delivery as failed");
        }
    }

    /// `releaseFailedDelivery`: a delivery that did not run may be sent again.
    pub(super) async fn release_failed_delivery(
        &self,
        delivery_id: &str,
    ) -> Result<(), ScheduledTaskError> {
        let sql = &self.services.sql;
        sql.with_transaction(async {
            sql.run(|connection| {
                release_webhook_replay(connection, delivery_id)
                    .map_err(|cause| rusqlite::Error::ToSqlConversionFailure(cause.into()))?;
                connection.execute(
                    "DELETE FROM scheduled_task_webhook_relay_deliveries WHERE relay_delivery_id IN (
          SELECT substr(value, 16) FROM scheduled_task_webhook_pending, json_each(delivery_ids_json)
          WHERE delivery_id = ?1 AND value LIKE 'delivery:relay:%'
        )",
                    params![delivery_id],
                )?;
                if let Some(relay) = delivery_id.strip_prefix(RELAY_DELIVERY_PREFIX) {
                    connection.execute(
                        "DELETE FROM scheduled_task_webhook_relay_deliveries WHERE relay_delivery_id = ?1",
                        params![relay],
                    )?;
                }
                Ok(())
            })
            .await
        })
        .await
        .map_err(|cause: rusqlite::Error| dedupe_error(cause))
    }

    /// `listWebhookDeliveries`.
    pub(super) async fn list_webhook_deliveries(
        &self,
        id: &str,
        accept_any_outcome: bool,
    ) -> Result<Value, ScheduledTaskError> {
        let rows = self
            .services
            .sql
            .read(|connection| {
                connection
                    .prepare(&format!(
                        "{SELECT_DELIVERIES} WHERE task_id = ?1 ORDER BY received_at DESC, rowid DESC"
                    ))?
                    .query_map(params![id], |row| delivery_of(row, false))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .map_err(|cause| {
                ScheduledTaskError::new("Could not list webhook deliveries.")
                    .task(id)
                    .cause(cause)
            })?;
        let deliveries: Vec<Value> = rows
            .into_iter()
            .filter(|delivery| accept_any_outcome || is_legacy(delivery))
            .collect();
        Ok(json!({ "deliveries": deliveries }))
    }

    /// `getWebhookDelivery`.
    pub(super) async fn get_webhook_delivery(
        &self,
        id: &str,
        delivery_id: &str,
        accept_any_outcome: bool,
    ) -> Result<Value, ScheduledTaskError> {
        let delivery = self
            .services
            .sql
            .read(|connection| {
                connection
                    .query_row(
                        &format!("{SELECT_DELIVERIES} WHERE task_id = ?1 AND delivery_id = ?2"),
                        params![id, delivery_id],
                        |row| delivery_of(row, true),
                    )
                    .optional()
            })
            .await
            .map_err(|cause| {
                ScheduledTaskError::new("Could not load webhook delivery.")
                    .task(id)
                    .cause(cause)
            })?;
        match delivery {
            Some(delivery) if accept_any_outcome || is_legacy(&delivery) => {
                Ok(json!({ "delivery": delivery }))
            }
            _ => Err(ScheduledTaskError::new("Webhook delivery not found.").task(id)),
        }
    }
}

const SELECT_DELIVERIES: &str = "SELECT d.*, EXISTS (SELECT 1 FROM scheduled_task_webhook_pending p
          WHERE p.delivery_id = d.delivery_id AND p.state IN ('pending', 'dispatching')) AS pending_window
        FROM scheduled_task_webhook_deliveries d";

/// The outcomes clients that do not ask for any outcome can decode.
fn is_legacy(delivery: &Value) -> bool {
    matches!(
        delivery["outcome"].as_str(),
        Some(
            "accepted"
                | "dispatch_failed"
                | "rejected_signature"
                | "disabled"
                | "rate_limited"
                | "expired"
        )
    )
}

/// The stored headers in the order a JavaScript object keeps them: array indexes first, rising.
fn delivery_headers(json: &str) -> Map<String, Value> {
    let Ok(Value::Object(headers)) = serde_json::from_str::<Value>(json) else {
        return Map::new();
    };
    if !headers.values().all(Value::is_string) {
        return Map::new();
    }
    let index = |name: &str| {
        name.parse::<u32>()
            .ok()
            .filter(|index| *index != u32::MAX && index.to_string() == name)
    };
    let mut entries: Vec<(String, Value)> = headers.into_iter().collect();
    // Stable, so the names stay in the order they were stored.
    entries.sort_by_key(|(name, _)| index(name).map_or((1, 0), |index| (0, index)));
    entries.into_iter().collect()
}

/// `decodeDeliverySummary`, and with `detail` the rest of `ScheduledTaskWebhookDelivery`.
fn delivery_of(row: &rusqlite::Row<'_>, detail: bool) -> rusqlite::Result<Value> {
    let headers = delivery_headers(&row.get::<_, String>("headers_json")?);
    let outcome: String = row.get("outcome")?;
    let missing =
        serde_json::from_str::<Vec<String>>(&row.get::<_, String>("missing_fields_json")?)
            .unwrap_or_default();
    let mut delivery = json!({
        "id": row.get::<_, String>("delivery_id")?,
        "taskId": row.get::<_, String>("task_id")?,
        "receivedAt": row.get::<_, String>("received_at")?,
        "method": row.get::<_, String>("method")?,
        "contentType": headers.get("content-type"),
        "bodyBytes": row.get::<_, i64>("body_bytes")?,
        "outcome": outcome,
        "signatureVerified": row.get::<_, i64>("signature_verified")? == 1,
        "pendingWindow": outcome == "accepted" && row.get::<_, i64>("pending_window")? == 1,
        "missingFields": missing,
        "error": row.get::<_, Option<String>>("error")?,
    });
    if detail {
        delivery["query"] = json!(row.get::<_, String>("query")?);
        delivery["headers"] = Value::Object(headers);
        delivery["body"] = json!(row.get::<_, String>("body")?);
        delivery["bodyTruncated"] = json!(row.get::<_, i64>("body_truncated")? == 1);
        delivery["renderedPrompt"] = json!(row.get::<_, Option<String>>("rendered_prompt")?);
    }
    Ok(delivery)
}
