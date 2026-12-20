//! `orchestration.getThreadFamily`, `orchestration.getArchivedShellSnapshot` and
//! `orchestration.getOlderSettledThreads`, ported from `readOmittableShellRows`,
//! `getOrchestrationV2ArchivedShellSnapshot` and the handlers in `apps/server/src/ws.ts`, with
//! `loadShellSnapshotParts` and `loadOlderSettledThreadsPage` in
//! `apps/server/src/orchestration-v2/ShellStream.ts`. The shells come from
//! `ortres_store::shell_snapshot` (O38).

use std::collections::HashMap;

use ortres_store::shell_snapshot::get_shell_snapshot;
use ortres_store::shell_thread_rows::{ShellLocation, ShellRowOptions};
use rusqlite::Connection;
use serde_json::{Map, Value, json};

use crate::older_settled::{self, Query};

const SAVEPOINT: &str = "ortresd_shell_snapshot_rpc";

/// One read transaction around `read`, like `sql.withTransaction` in `loadShellSnapshotParts`.
fn in_read_transaction<T>(connection: &Connection, read: impl FnOnce() -> Option<T>) -> Option<T> {
    connection
        .execute_batch(&format!("SAVEPOINT {SAVEPOINT}"))
        .ok()?;
    let result = read();
    let released = connection
        .execute_batch(&format!("RELEASE {SAVEPOINT}"))
        .is_ok();
    if released { result } else { None }
}

fn shells(snapshot: &Value, key: &str) -> Option<Vec<Value>> {
    snapshot.get(key)?.as_array().cloned()
}

/// `getThreadFamily`: `readOmittableShellRows({ familyOf: threadId })`. `None` hands the request
/// to Node (a failed read or a payload the shell read cannot decode).
pub fn thread_family(connection: &Connection, thread_id: &str) -> Option<Value> {
    let options = ShellRowOptions {
        location: Some(ShellLocation::Active),
        family_of: Some(thread_id.to_owned()),
        ..ShellRowOptions::default()
    };
    let (snapshot, snapshot_sequence) = in_read_transaction(connection, || {
        let snapshot = get_shell_snapshot(connection, &options)?;
        Some((
            snapshot,
            older_settled::latest_application_sequence(connection)?,
        ))
    })?;
    Some(json!({
        "snapshotSequence": snapshot_sequence,
        "threads": shells(&snapshot, "threads")?,
    }))
}

/// `getArchivedShellSnapshot`. Node adds each project's `repositoryIdentity` from its in-memory
/// enrichment cache, which this process cannot see, so any stored project hands the request to
/// Node; with none the answer is complete.
pub fn archived_shell_snapshot(connection: &Connection) -> Option<Value> {
    let options = ShellRowOptions {
        location: Some(ShellLocation::Archive),
        ..ShellRowOptions::default()
    };
    let (snapshot, projects, snapshot_sequence) = in_read_transaction(connection, || {
        let snapshot = get_shell_snapshot(connection, &options)?;
        let projects = crate::project_shells::list_shells(connection, None)?;
        Some((
            snapshot,
            projects,
            older_settled::latest_application_sequence(connection)?,
        ))
    })?;
    if !projects.is_empty() {
        return None;
    }
    let mut answer = Map::new();
    answer.insert(
        "schemaVersion".to_owned(),
        snapshot.get("schemaVersion")?.clone(),
    );
    answer.insert(
        "snapshotSequence".to_owned(),
        Value::from(snapshot_sequence),
    );
    answer.insert("projects".to_owned(), Value::Array(projects));
    answer.insert(
        "threads".to_owned(),
        Value::Array(shells(&snapshot, "archivedThreads")?),
    );
    Some(Value::Object(answer))
}

/// `getOlderSettledThreads`: `loadOlderSettledThreadsPage`. A listing without thread ids is
/// O3's empty answer; otherwise the listed active shells come back in listing order.
pub fn older_settled_page(connection: &Connection, query: &Query) -> Option<Value> {
    let read = in_read_transaction(connection, || {
        let listing = older_settled::list(connection, query)?;
        if listing.thread_ids.is_empty() {
            return Some(Err(older_settled::answer(connection, query)?));
        }
        let options = ShellRowOptions {
            location: Some(ShellLocation::Active),
            thread_ids: Some(listing.thread_ids.clone()),
            ..ShellRowOptions::default()
        };
        let snapshot = get_shell_snapshot(connection, &options)?;
        let snapshot_sequence = older_settled::latest_application_sequence(connection)?;
        Some(Ok((listing, snapshot, snapshot_sequence)))
    })?;
    let (listing, snapshot, snapshot_sequence) = match read {
        Err(empty_page) => return Some(empty_page),
        Ok(read) => read,
    };
    let order: HashMap<&str, usize> = listing
        .thread_ids
        .iter()
        .enumerate()
        .map(|(index, id)| (id.as_str(), index))
        .collect();
    let mut threads = shells(&snapshot, "threads")?;
    // `toSorted` is stable; every shell read here was listed.
    let position = |shell: &Value| {
        shell
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| order.get(id).copied())
    };
    if threads.iter().any(|shell| position(shell).is_none()) {
        return None;
    }
    threads.sort_by_key(|shell| position(shell).unwrap_or(usize::MAX));
    let counts: Vec<Value> = listing
        .counts
        .iter()
        .map(|(project_id, count)| json!({ "projectId": project_id, "count": count }))
        .collect();
    Some(json!({
        "snapshotSequence": snapshot_sequence,
        "threads": threads,
        "counts": counts,
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const FIXTURES: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden/shell_snapshot"
    );

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{FIXTURES}/{name}")).unwrap()
    }

    fn open(world: &str) -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(&fixture("schema.sql")).unwrap();
        connection
            .execute_batch(&fixture(&format!("{world}.sql")))
            .unwrap();
        connection
    }

    /// Node's answers for the world, keyed `archived`, `family:<id>` and `older:<case>`.
    fn answers(world: &str) -> Map<String, Value> {
        let text = fixture(&format!("{world}_rpcs.json"));
        serde_json::from_str::<Value>(&text)
            .unwrap()
            .as_object()
            .unwrap()
            .clone()
    }

    fn render(value: &Value) -> String {
        serde_json::to_string(value).unwrap()
    }

    fn check_world(world: &str) {
        let connection = open(world);
        for (key, expected) in answers(world) {
            let actual = if key == "archived" {
                archived_shell_snapshot(&connection).unwrap()
            } else if let Some(thread_id) = key.strip_prefix("family:") {
                thread_family(&connection, thread_id).unwrap()
            } else {
                let query = older_settled::parse_input(&expected["input"]).unwrap();
                let actual = older_settled_page(&connection, &query).unwrap();
                assert_eq!(
                    render(&actual),
                    render(&expected["output"]),
                    "{world} {key}"
                );
                continue;
            };
            assert_eq!(render(&actual), render(&expected), "{world} {key}");
        }
    }

    #[test]
    fn shell_snapshot_rpcs_world_matches_node() {
        check_world("world");
    }

    #[test]
    fn shell_snapshot_rpcs_world2_matches_node() {
        check_world("world2");
    }

    #[test]
    fn shell_snapshot_rpcs_older_settled_matches_node() {
        check_world("world3");
    }

    #[test]
    fn shell_snapshot_rpcs_older_settled_lists_in_listing_order() {
        let connection = open("world3");
        let query = older_settled::parse_input(&json!({
            "before": { "settledAt": "2026-01-02T00:00:00.000Z" },
            "limit": 10
        }))
        .unwrap();
        let page = older_settled_page(&connection, &query).unwrap();
        let ids: Vec<&str> = page["threads"]
            .as_array()
            .unwrap()
            .iter()
            .map(|shell| shell["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["s2", "s3", "s1"]);
        assert_eq!(page["counts"], json!([]));
    }

    #[test]
    fn shell_snapshot_rpcs_empty_page_is_o3_answer() {
        let connection = open("world3");
        for payload in [
            json!({ "before": { "settledAt": "2026-01-02T00:00:00.000Z" }, "limit": 0 }),
            json!({ "before": { "settledAt": "2025-01-01T00:00:00.000Z" }, "limit": 5 }),
            json!({ "before": { "settledAt": "2026-01-02T00:00:00.000Z" }, "projectIds": [], "limit": 5 }),
        ] {
            let query = older_settled::parse_input(&payload).unwrap();
            assert_eq!(
                older_settled_page(&connection, &query),
                older_settled::answer(&connection, &query),
            );
        }
    }

    #[test]
    fn shell_snapshot_rpcs_archived_hands_back_with_projects() {
        let connection = open("world");
        connection
            .execute(
                "INSERT INTO projection_projects (project_id, title, workspace_root, scripts_json, created_at, updated_at) VALUES ('project:one', 'One', '/repo', '[]', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
                [],
            )
            .unwrap();
        assert_eq!(archived_shell_snapshot(&connection), None);
    }
}
