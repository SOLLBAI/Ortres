//! What `getThreadRecords` of `ProjectionStore.ts` does for a command that reads messages: the
//! prompts of a compacted thread, and the message order.

use std::collections::HashSet;

use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::js_trim;

use serde_json::{Value, json};

use super::{ProjectionRecordField, RecordQuery, RecordsRead};
use crate::control_reads::{ControlReadError, ReadCause, control_read_error};
use crate::thread_projection::sort_messages_by_turn_item_order;
use crate::turn_item_payload::decode_turn_item_payload;

/// `IDLE_COMPACTION_TEXT`.
const IDLE_COMPACTION_TEXT: &str = "/compact";

fn text<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key).and_then(Value::as_str)
}

/// `isShownUserMessageItem`: clients hide pending queued messages, fold async answers into their
/// question, and replace `/compact` with a compaction row.
pub fn is_shown_user_message_item(item: &Value) -> bool {
    text(item, "type") == Some("user_message")
        && !(text(item, "inputIntent") == Some("queued_turn")
            && text(item, "status") == Some("pending"))
        && !text(item, "messageId").is_some_and(|id| id.starts_with("async-answer:"))
        && !(js_trim(text(item, "text").unwrap_or_default()).to_lowercase() == IDLE_COMPACTION_TEXT
            && item
                .get("attachments")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty))
}

/// `runRanAfter`: held queues can execute out of ordinal order; unfinished runs count as latest.
pub fn run_ran_after(run: &Value, other: &Value) -> bool {
    let end = |run: &Value| {
        text(run, "completedAt")
            .and_then(date_parse)
            .unwrap_or(i64::MAX)
    };
    if end(run) == end(other) {
        run["ordinal"].as_i64() > other["ordinal"].as_i64()
    } else {
        end(run) > end(other)
    }
}

/// `isModelSwitchCandidate`.
fn is_model_switch_candidate(run: &Value) -> bool {
    !matches!(text(run, "status"), Some("rolled_back" | "queued"))
}

impl RecordsRead<'_> {
    /// `commandTurnItems`: the failed errors of every run, and the prompts of the recent runs, of
    /// fresh-context runs, and of the newest runs back to the one `modelSwitchSince` measures from.
    pub(crate) fn command_turn_items(
        &self,
        runs: &[Value],
        recent_run_ids: &[String],
    ) -> Result<Vec<Value>, ControlReadError> {
        let mut items = self.rows(
            Some(
                RecordQuery::new(self.thread_id).with_sql(
                    "SELECT payload_json
        FROM orchestration_v2_projection_turn_items
          INDEXED BY orchestration_v2_projection_turn_items_failed_error_idx
        WHERE thread_id = ?1 AND type = 'error' AND status = 'failed'"
                        .to_owned(),
                ),
            ),
            |row| decode_turn_item_payload(row).into(),
        )?;
        let read_prompts = |run_ids: &[String]| {
            let mut query = RecordQuery::new(self.thread_id);
            let named = query.list(run_ids);
            self.rows(
                Some(query.with_sql(format!(
                    "SELECT payload_json
          FROM orchestration_v2_projection_turn_items
            INDEXED BY orchestration_v2_projection_turn_items_thread_run_idx
          WHERE thread_id = ?1 AND type = 'user_message'
            AND run_id IN {named}"
                ))),
                |row| decode_turn_item_payload(row).into(),
            )
        };
        let mut read: HashSet<&str> = recent_run_ids.iter().map(String::as_str).collect();
        read.extend(
            runs.iter()
                .filter(|run| run["freshContext"] == true)
                .filter_map(|run| text(run, "id")),
        );
        let wanted: Vec<String> = read.iter().map(|id| (*id).to_owned()).collect();
        let mut prompts = read_prompts(&wanted)?;
        let mut shown: HashSet<String> = HashSet::new();
        let show = |shown: &mut HashSet<String>, items: &[Value]| {
            shown.extend(
                items
                    .iter()
                    .filter(|item| is_shown_user_message_item(item))
                    .filter_map(|item| text(item, "messageId").map(str::to_owned)),
            );
        };
        show(&mut shown, &prompts);
        let mut newest_first: Vec<&Value> = runs
            .iter()
            .filter(|run| is_model_switch_candidate(run))
            .collect();
        newest_first.sort_by(|left, right| {
            if run_ran_after(left, right) {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            }
        });
        // The batches double, so a thread with no such run takes few queries.
        let (mut start, mut size) = (0, 1);
        while start < newest_first.len() {
            let batch = &newest_first[start..newest_first.len().min(start + size)];
            let unread: Vec<&str> = batch
                .iter()
                .filter_map(|run| text(run, "id"))
                .filter(|id| !read.contains(id))
                .collect();
            if !unread.is_empty() {
                read.extend(unread.iter().copied());
                let unread: Vec<String> = unread.iter().map(|id| (*id).to_owned()).collect();
                let more = read_prompts(&unread)?;
                show(&mut shown, &more);
                prompts.extend(more);
            }
            // `anchorsModelSwitch`.
            if batch.iter().any(|run| {
                text(run, "userMessageId").is_some_and(|id| shown.contains(id))
                    || run.get("contextHandoffId") != Some(&Value::Null)
            }) {
                break;
            }
            start += size;
            size *= 2;
        }
        items.extend(prompts);
        items.sort_by(|left, right| {
            left["ordinal"]
                .as_f64()
                .unwrap_or_default()
                .total_cmp(&right["ordinal"].as_f64().unwrap_or_default())
                .then_with(|| text(left, "id").cmp(&text(right, "id")))
        });
        Ok(items)
    }

    /// The order of the messages of `getThreadRecords`: by their turn items, reading the ordinals
    /// the loaded items do not already hold.
    pub(crate) fn order_messages(
        &self,
        messages: Vec<Value>,
        turn_items: &[Value],
        prompts_narrowed: bool,
    ) -> Result<Vec<Value>, ControlReadError> {
        let filter = self.filter;
        let user_only = messages
            .iter()
            .all(|message| text(message, "role") == Some("user"));
        // The loaded items already order the messages when they hold every item the lookup reads.
        let loads_every_item_of = |item_type: &str| {
            !prompts_narrowed
                && self.reads(ProjectionRecordField::TurnItems)
                && filter.turn_item_request_ids.is_none()
                && filter.turn_item_statuses.is_none()
                && filter.turn_item_run_id.is_none()
                && filter.turn_item_run_ids.is_none()
                && filter.turn_item_node_ids.is_none()
                && filter
                    .turn_item_types
                    .as_ref()
                    .is_none_or(|types| types.iter().any(|type_| type_ == item_type))
        };
        let mut items = turn_items.to_vec();
        if self.reads(ProjectionRecordField::Messages)
            && messages.len() > 1
            && !(loads_every_item_of("user_message")
                && (user_only || loads_every_item_of("assistant_message")))
        {
            // Broad role reads keep the original query to avoid per-ID lookup overhead.
            let every_role = filter.message_roles.as_ref().is_none_or(|roles| {
                ["user", "assistant"]
                    .iter()
                    .all(|role| roles.iter().any(|named| named == role))
            });
            let mut query = RecordQuery::new(self.thread_id);
            let loaded =
                if filter.message_ids.is_none() && filter.message_run_ids.is_none() && every_role {
                    String::new()
                } else {
                    let ids: Vec<String> = messages
                        .iter()
                        .filter_map(|message| text(message, "id").map(str::to_owned))
                        .collect();
                    let ids = query.list(&ids);
                    format!("AND json_extract(payload_json, '$.messageId') IN {ids}")
                };
            // Migration 94 indexes exactly this expression, type list and json_valid term.
            let sql = format!(
                "SELECT json_extract(payload_json, '$.messageId') AS message_id, MIN(ordinal) AS ordinal
            FROM orchestration_v2_projection_turn_items
            WHERE thread_id = ?1 AND type IN ('user_message', 'assistant_message')
              AND json_valid(payload_json)
              {loaded}
            GROUP BY json_extract(payload_json, '$.messageId')"
            );
            let ordinals = self
                .connection
                .prepare_cached(&sql)
                .and_then(|mut statement| {
                    statement
                        .query_map(rusqlite::params_from_iter(&query.params), |row| {
                            Ok((row.get::<_, Option<String>>(0)?, row.get::<_, f64>(1)?))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .map_err(control_read_error(self.thread_id))?;
            items.extend(ordinals.into_iter().map(|(message_id, ordinal)| {
                json!({ "type": "user_message", "messageId": message_id, "ordinal": ordinal })
            }));
        }
        sort_messages_by_turn_item_order(messages, &items)
            .ok_or_else(|| ControlReadError::read(self.thread_id, ReadCause::HandBack))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::thread_records::ProjectionRecordField::{Attempts, Messages, Runs, TurnItems};
    use crate::thread_records::records::{ThreadRecords, get_thread_records};
    use crate::thread_records::test_fixture::*;
    use crate::thread_records::{ProjectionRecordFilter, SinceLastCompaction};

    const THREAD: &str = "thread:compacted";

    fn item(run: u32, ordinal: u32, status: &str, id: String, patch: Value) -> Value {
        with(
            turn_item(
                THREAD,
                &id,
                ordinal,
                with(
                    json!({ "runId": format!("run:{run}"), "status": status }),
                    patch,
                ),
            ),
            json!({ "updatedAt": at(run) }),
        )
    }

    /// Runs 1 to 15 of `ProjectionStore.test.ts` "a compacted thread reads every run, but records
    /// and prompts only for recent ones". Run 1 holds only a command item.
    fn compacted(connection: &rusqlite::Connection) {
        apply(connection, "thread.created", THREAD, thread(THREAD));
        for ordinal in 1..=15 {
            let status = match ordinal {
                2 => "queued",
                13 => "rolled_back",
                15 => "running",
                _ => "completed",
            };
            let completed_at = match ordinal {
                2 | 15 => Value::Null,
                // A held queue ran this old run after the compactions.
                4 => json!(at(11 * 60 + 30)),
                _ => json!(at(ordinal * 60 + 30)),
            };
            let id = format!("run:{ordinal}");
            let mut value = with(
                run(THREAD, &id, ordinal, status),
                json!({
                    "requestedAt": at(ordinal * 60),
                    "startedAt": if ordinal == 2 { Value::Null } else { json!(at(ordinal * 60)) },
                    "completedAt": completed_at,
                }),
            );
            if ordinal == 3 {
                value = with(value, json!({ "freshContext": true }));
            }
            apply(connection, "run.created", THREAD, value);
            if ordinal == 1 {
                let command = json!({ "type": "command_execution", "input": "ls" });
                let value = item(1, 1, "completed", "item:command".to_owned(), command);
                apply(connection, "turn-item.updated", THREAD, value);
                continue;
            }
            let message_id = format!("message:{id}");
            apply(
                connection,
                "message.updated",
                THREAD,
                with(
                    message(THREAD, &message_id, "user"),
                    json!({ "runId": id, "createdAt": at(ordinal * 60) }),
                ),
            );
            let prompt = json!({
                "type": "user_message",
                "messageId": message_id,
                "createdBy": "user",
                "creationSource": "web",
                "inputIntent": if ordinal == 2 { "queued_turn" } else { "turn_start" },
                "text": format!("Prompt {ordinal}"),
                "attachments": [],
            });
            let status = if ordinal == 2 { "pending" } else { "completed" };
            let value = item(
                ordinal,
                ordinal * 10,
                status,
                format!("item:prompt-{ordinal}"),
                prompt,
            );
            apply(connection, "turn-item.updated", THREAD, value);
        }
    }

    fn compaction(connection: &rusqlite::Connection, run: u32, status: &str) {
        let value = item(
            run,
            run * 10 + 1,
            status,
            format!("item:compaction-{run}"),
            json!({ "type": "compaction", "driver": "codex" }),
        );
        apply(connection, "turn-item.updated", THREAD, value);
    }

    fn ordinals(rows: &[Value]) -> Vec<u32> {
        let mut runs: Vec<u32> = field(rows, "runId")
            .iter()
            .map(|id| id.rsplit(':').next().unwrap().parse().unwrap_or(1))
            .collect();
        runs.sort_unstable();
        runs.dedup();
        runs
    }

    fn read(
        connection: &rusqlite::Connection,
        keep_run_ids: &[&str],
        keep_message_id: &str,
    ) -> ThreadRecords {
        let filter = ProjectionRecordFilter {
            message_roles: some(&["user"]),
            omit_settled_leaf_nodes: true,
            since_last_compaction: Some(SinceLastCompaction {
                keep_run_ids: strings(keep_run_ids),
                keep_message_id: keep_message_id.to_owned(),
            }),
            ..Default::default()
        };
        let fields = &[Runs, Attempts, Messages, TurnItems];
        get_thread_records(connection, THREAD, fields, &filter).unwrap()
    }

    fn check(records: &ThreadRecords, recent: &[u32]) {
        let mut prompts = recent.to_vec();
        prompts.extend([3, 5]);
        prompts.sort_unstable();
        prompts.dedup();
        assert_eq!(records.runs.len(), 15);
        assert_eq!(ordinals(&records.messages), recent);
        assert_eq!(ordinals(&records.turn_items), prompts);
    }

    #[test]
    fn a_compacted_thread_reads_every_run_but_records_and_prompts_only_for_recent_ones() {
        let connection = database();
        compacted(&connection);
        let all: Vec<u32> = (2..=15).collect();
        let error = item(
            5,
            52,
            "failed",
            "item:error-5".to_owned(),
            json!({
                "type": "error",
                "failure": {
                    "class": "usage_limit", "message": "Plan limit reached.",
                    "resetAt": "2099-01-01T00:00:00.000Z", "code": "usageLimitExceeded",
                    "retryable": null,
                },
            }),
        );
        apply(&connection, "turn-item.updated", THREAD, error);

        // Nothing is compacted yet, so the whole history is current.
        let whole = read(&connection, &[], "none");
        assert_eq!(ordinals(&whole.messages), all);
        assert_eq!(ordinals(&whole.turn_items), (1..=15).collect::<Vec<_>>());

        compaction(&connection, 7, "completed");
        let recent = [2, 4, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        check(&read(&connection, &[], "none"), &recent);

        compaction(&connection, 11, "completed");
        let latest = [2, 4, 11, 12, 13, 14, 15];
        check(&read(&connection, &[], "none"), &latest);

        compaction(&connection, 13, "completed");
        compaction(&connection, 14, "failed");
        compaction(&connection, 15, "running");
        check(&read(&connection, &[], "none"), &latest);

        check(
            &read(&connection, &["run:3"], "message:run:6"),
            &[2, 3, 4, 6, 11, 12, 13, 14, 15],
        );

        // Only an unfiltered read with runs narrows its prompts; any other read keeps its filter.
        let item_runs = |fields: &[ProjectionRecordField], filter: ProjectionRecordFilter| {
            let filter = ProjectionRecordFilter {
                since_last_compaction: Some(SinceLastCompaction::default()),
                ..filter
            };
            ordinals(
                &get_thread_records(&connection, THREAD, fields, &filter)
                    .unwrap()
                    .turn_items,
            )
        };
        let named = ProjectionRecordFilter {
            turn_item_run_ids: Some(vec![Some("run:5".to_owned())]),
            ..Default::default()
        };
        assert_eq!(item_runs(&[Runs, TurnItems], named), [5]);
        let none = ProjectionRecordFilter {
            turn_item_run_ids: Some(vec![]),
            ..Default::default()
        };
        assert_eq!(item_runs(&[Runs, TurnItems], none), Vec::<u32>::new());
        let one = ProjectionRecordFilter {
            run_ids: some(&["run:15"]),
            ..Default::default()
        };
        assert_eq!(
            item_runs(&[Runs, TurnItems], one),
            (1..=15).collect::<Vec<_>>()
        );
        assert_eq!(
            item_runs(&[TurnItems], ProjectionRecordFilter::default()),
            (1..=15).collect::<Vec<_>>()
        );
    }

    #[test]
    fn messages_follow_their_turn_items_even_when_none_are_read() {
        let connection = database();
        apply(&connection, "thread.created", THREAD, thread(THREAD));
        // Written first, shown second.
        for (created, id, ordinal) in [(1, "message:a", 20), (2, "message:b", 10)] {
            apply(
                &connection,
                "message.updated",
                THREAD,
                with(
                    message(THREAD, id, "user"),
                    json!({ "createdAt": at(created) }),
                ),
            );
            let prompt = json!({
                "type": "user_message", "messageId": id, "createdBy": "user",
                "creationSource": "web", "inputIntent": "turn_start", "text": id,
                "attachments": [], "runId": null,
            });
            let value = turn_item(THREAD, &format!("item:{id}"), ordinal, prompt);
            apply(&connection, "turn-item.updated", THREAD, value);
        }
        let order = |fields: &[ProjectionRecordField], filter: ProjectionRecordFilter| {
            let records = get_thread_records(&connection, THREAD, fields, &filter).unwrap();
            ids(&records.messages)
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let shown = ["message:b", "message:a"];
        assert_eq!(order(&[Messages], Default::default()), shown);
        assert_eq!(order(&[Messages, TurnItems], Default::default()), shown);
        let user_only = ProjectionRecordFilter {
            message_roles: some(&["user"]),
            turn_item_types: some(&["compaction"]),
            ..Default::default()
        };
        assert_eq!(order(&[Messages, TurnItems], user_only), shown);
    }

    #[test]
    fn hides_queued_prompts_async_answers_and_compactions() {
        let shown = json!({ "type": "user_message", "messageId": "m", "text": "hi" });
        assert!(is_shown_user_message_item(&shown));
        for hidden in [
            json!({ "type": "assistant_message", "messageId": "m", "text": "hi" }),
            json!({ "type": "user_message", "messageId": "m", "text": "hi",
                "inputIntent": "queued_turn", "status": "pending" }),
            json!({ "type": "user_message", "messageId": "async-answer:1", "text": "hi" }),
            json!({ "type": "user_message", "messageId": "m", "text": " /Compact ", "attachments": [] }),
        ] {
            assert!(!is_shown_user_message_item(&hidden), "{hidden}");
        }
    }
}
