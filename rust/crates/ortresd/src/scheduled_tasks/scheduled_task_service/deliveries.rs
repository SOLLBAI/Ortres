//! The webhook delivery log, and the claims a delivery that did not run gives back.

use rusqlite::{Connection, params};
use serde_json::{Map, Value};

use super::{Inner, ScheduledTaskError};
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
pub(super) fn dedupe_error(cause: impl std::fmt::Display) -> ScheduledTaskError {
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
        self.services
            .sql
            .read(|connection| crate::webhook_deliveries::list(connection, id, accept_any_outcome))
            .await
            .ok_or_else(|| ScheduledTaskError::new("Could not list webhook deliveries.").task(id))
    }

    /// `getWebhookDelivery`.
    pub(super) async fn get_webhook_delivery(
        &self,
        id: &str,
        delivery_id: &str,
        accept_any_outcome: bool,
    ) -> Result<Value, ScheduledTaskError> {
        self.services
            .sql
            .read(|connection| {
                crate::webhook_deliveries::get(connection, id, delivery_id, accept_any_outcome)
            })
            .await
            .ok_or_else(|| ScheduledTaskError::new("Webhook delivery not found.").task(id))
    }
}
