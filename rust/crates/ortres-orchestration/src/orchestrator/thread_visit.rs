use ortres_shared::date_time::date_time_make;
use ortres_shared::palette_search::{ThreadOpenPick, ThreadOpenStats, record_thread_open};
use ortres_store::payload_scalars::format_iso_millis;

use super::prelude::*;

/// A JavaScript number, which JSON writes without a fraction when it has none.
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn js_number(value: f64) -> Value {
    let whole = value as i64;
    if whole as f64 == value {
        json!(whole)
    } else {
        json!(value)
    }
}

fn thread_open_stats(opens: &Value) -> Option<ThreadOpenStats> {
    Some(ThreadOpenStats {
        opened_at: opens["openedAt"].as_f64()?,
        score: opens["score"].as_f64()?,
        picks: list(opens, "picks")
            .iter()
            .filter_map(|pick| {
                Some(ThreadOpenPick {
                    query: text(pick, "query")?.to_owned(),
                    at: pick["at"].as_f64()?,
                })
            })
            .collect(),
    })
}

fn encoded_opens(opens: &ThreadOpenStats) -> Value {
    let picks: Vec<Value> = opens
        .picks
        .iter()
        .map(|pick| json!({"query": pick.query, "at": js_number(pick.at)}))
        .collect();
    json!({
        "openedAt": js_number(opens.opened_at),
        "score": js_number(opens.score),
        "picks": picks,
    })
}

impl Orchestrator {
    /// `dispatchThreadVisit`.
    #[allow(clippy::cast_precision_loss)]
    pub(super) async fn dispatch_thread_visit(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let thread = self
            .projection_store
            .get_thread(thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        if !thread["deletedAt"].is_null() {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} is deleted."),
            ));
        }
        let visited = required(command, "visitedAt");
        let Some(visited_at) = date_time_make(visited) else {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} visit time {visited} is not a valid timestamp."),
            ));
        };
        let moves_forward =
            thread["lastVisitedAt"].is_null() || visited_at > millis(&thread, "lastVisitedAt");
        let occurred_at = self.services.clock.now();
        // Opens are timed by the server clock so devices with skewed clocks agree.
        let opens = (command["opened"] == true).then(|| {
            let previous = thread_open_stats(&thread["opens"]);
            record_thread_open(
                previous.as_ref(),
                occurred_at as f64,
                text(command, "searchQuery"),
            )
        });
        if !moves_forward && opens.is_none() {
            return Ok(());
        }
        let last_visited_at = if moves_forward {
            Value::String(format_iso_millis(visited_at))
        } else {
            thread["lastVisitedAt"].clone()
        };
        // Viewing a thread changes read state only, so the event does not carry the thread.
        let payload = spread(
            &json!({"lastVisitedAt": last_visited_at}),
            optional("opens", opens.as_ref().map(encoded_opens)),
        );
        self.emit(
            events,
            command,
            json!({
                "type": "thread.visit-recorded",
                "threadId": thread_id,
                "providerInstanceId": thread["providerInstanceId"],
                "occurredAt": format_iso_millis(occurred_at),
                "payload": payload,
            }),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
