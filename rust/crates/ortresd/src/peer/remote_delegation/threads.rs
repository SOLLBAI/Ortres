//! What remote delegation asks of the threads here.

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _};
use ortres_orchestration::event_sink::stream::StreamInput;

use super::*;

/// `getOpenRemoteDelegatedTasks`. A finished task is open while its thread there is owed a stop.
const OPEN_TASKS: &str = "SELECT thread_id, subagent_id FROM orchestration_v2_projection_subagents \
    WHERE origin = 'app_owned' AND child_thread_id IS NULL \
    AND json_type(payload_json, '$.remoteChild') = 'object' \
    AND (json_type(payload_json, '$.result') = 'null' \
      OR (json_extract(payload_json, '$.status') IN ('cancelled', 'interrupted') \
        AND json_type(payload_json, '$.remoteChild.stoppedThere') IS NOT 'true') \
      OR json_type(payload_json, '$.remoteChild.stoppedThere') = 'false')";

type Read<T> = std::result::Result<T, String>;

/// The threads, so that a test can answer in their place.
pub trait DelegationThreads: Send + Sync {
    fn records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [Field],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Read<ThreadRecords>>;
    /// The stored events. Runs to its end even when the caller goes away.
    fn dispatch(&self, command: Value) -> BoxFuture<'_, Read<Vec<Value>>>;
    fn event_sequence<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Read<f64>>;
    /// The stored `subagent.updated` events of a thread after `sequence`.
    fn task_updates(&self, thread_id: &str, sequence: f64) -> BoxStream<'static, Read<Value>>;
    fn domain_events(&self) -> BoxStream<'static, Read<Value>>;
    fn open_tasks(&self) -> BoxFuture<'_, Read<Vec<RemoteTask>>>;
    /// The canonical key of the repository in a project's folder.
    fn repository_key<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, Option<String>>;
}

fn open_tasks(connection: &rusqlite::Connection) -> rusqlite::Result<Vec<RemoteTask>> {
    let mut statement = connection.prepare(OPEN_TASKS)?;
    let tasks = statement.query_map([], |row| {
        Ok(RemoteTask {
            parent_thread_id: row.get(0)?,
            task_id: row.get(1)?,
        })
    })?;
    tasks.collect()
}

impl DelegationThreads for Arc<RunningThreads> {
    fn records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [Field],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Read<ThreadRecords>> {
        async move {
            let threads = self.runtime.threads.management();
            let records = threads.get_thread_records(thread_id, fields, filter).await;
            records.map_err(|error| error.to_string())
        }
        .boxed()
    }

    fn dispatch(&self, command: Value) -> BoxFuture<'_, Read<Vec<Value>>> {
        let threads = self.runtime.threads.management();
        let dispatched = tokio::spawn(async move { threads.dispatch(&command).await });
        async move {
            let dispatched = dispatched.await.map_err(|error| error.to_string())?;
            dispatched
                .map(|dispatched| dispatched.stored_events)
                .map_err(|error| error.to_string())
        }
        .boxed()
    }

    fn event_sequence<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Read<f64>> {
        async move {
            let threads = self.runtime.threads.management();
            let sequence = threads.get_thread_event_sequence(thread_id).await;
            sequence.map_err(|error| error.to_string())
        }
        .boxed()
    }

    fn task_updates(&self, thread_id: &str, sequence: f64) -> BoxStream<'static, Read<Value>> {
        let threads = self.runtime.threads.management();
        let events = threads.stream_stored_events_from(StreamInput {
            thread_id: Some(thread_id.to_owned()),
            after_sequence: Some(sequence),
            event_type: Some("subagent.updated".to_owned()),
            ..StreamInput::default()
        });
        events
            .map(|event| match event {
                Ok(event) => Ok((*event).clone()),
                Err(error) => Err(error.to_string()),
            })
            .boxed()
    }

    fn domain_events(&self) -> BoxStream<'static, Read<Value>> {
        let events = self.runtime.threads.management().stream_domain_events();
        events
            .map(|event| event.map_err(|error| error.to_string()))
            .boxed()
    }

    fn open_tasks(&self) -> BoxFuture<'_, Read<Vec<RemoteTask>>> {
        async move {
            let tasks = self.runtime.stores.sql.read(open_tasks).await;
            tasks.map_err(|error| error.to_string())
        }
        .boxed()
    }

    fn repository_key<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, Option<String>> {
        async move {
            let project = self.projects.get_by_id(project_id, false).await.ok()??;
            let identities = &self.source_control().repository_identities;
            let identity = identities.resolve(&project.workspace_root, false).await?;
            Some(identity.canonical_key).filter(|key| !key.is_empty())
        }
        .boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn follows_open_tasks_and_finished_ones_that_owe_a_stop_there() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE orchestration_v2_projection_subagents \
                 (thread_id TEXT, subagent_id TEXT, origin TEXT, child_thread_id TEXT, payload_json TEXT)",
            )
            .unwrap();
        let there = |stopped: Value| json!({ "threadId": "there", "stoppedThere": stopped });
        let unsaid = json!({ "threadId": "there" });
        for (id, status, result, remote) in [
            ("open", "running", Value::Null, unsaid.clone()),
            ("done", "completed", json!("Done."), unsaid.clone()),
            (
                "cancelled",
                "cancelled",
                json!("Cancelled."),
                unsaid.clone(),
            ),
            (
                "stopped",
                "cancelled",
                json!("Cancelled."),
                there(json!(true)),
            ),
            ("owed", "completed", json!("Done."), there(json!(false))),
            ("local", "running", Value::Null, Value::Null),
        ] {
            let mut payload = json!({ "status": status, "result": result });
            if !remote.is_null() {
                payload["remoteChild"] = remote;
            }
            connection
                .execute(
                    "INSERT INTO orchestration_v2_projection_subagents VALUES ('parent', ?1, 'app_owned', NULL, ?2)",
                    [id, &payload.to_string()],
                )
                .unwrap();
        }
        let open = open_tasks(&connection).unwrap();
        let ids: Vec<&str> = open.iter().map(|task| task.task_id.as_str()).collect();
        assert_eq!(ids, ["open", "cancelled", "owed"]);
    }
}
