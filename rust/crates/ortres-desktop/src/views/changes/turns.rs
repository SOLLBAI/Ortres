//! What each finished turn of a thread changed, from `state/threadCheckpoints.ts` and
//! `state/threadRepositories.ts` in `packages/client-runtime/src`.

use std::collections::{HashMap, HashSet};

use jiff::Timestamp;
use ortres_client::store::{Row, Rows};
use serde_json::Value;

/// `ThreadCheckpointSummary`, without its file list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn {
    pub run: String,
    /// Which turn of the thread it is, from 1.
    pub count: u64,
    pub files: u64,
    pub added: u64,
    pub removed: u64,
    /// The thread's folder is no Git repository.
    pub missing: bool,
    pub finished: Option<i64>,
    /// Changes when the server records the turn again.
    pub revision: String,
}

fn number(row: &Row, key: &str) -> Option<u64> {
    row.get(key).and_then(Value::as_u64)
}

/// `changedFileTotals`: files, added and removed lines.
fn totals(checkpoint: &Row) -> [u64; 3] {
    let read = |value: &Value, key: &str| value.get(key).and_then(Value::as_u64).unwrap_or(0);
    if let Some(all) = checkpoint.get("filesTotal").filter(|all| all.is_object()) {
        return ["count", "additions", "deletions"].map(|key| read(all, key));
    }
    let files = checkpoint.get("files").and_then(Value::as_array);
    files.into_iter().flatten().fold([0; 3], |sum, file| {
        [
            sum[0] + 1,
            sum[1] + read(file, "additions"),
            sum[2] + read(file, "deletions"),
        ]
    })
}

fn revision(checkpoint: &Row) -> String {
    let text = |key: &str| checkpoint.str(key).unwrap_or_default();
    format!("{}@{};", text("ref"), text("capturedAt"))
}

/// `deriveTurnRepositoryChanges`, by run: what the tracked repositories add to a turn. One that
/// was not recorded before the turn has no patch to show and adds nothing.
fn repositories(checkpoints: &Rows, scopes: &Rows) -> HashMap<String, ([u64; 3], String)> {
    let tracked: HashSet<&str> = scopes
        .iter()
        .filter(|scope| scope.str("repositoryPath").is_some())
        .map(Row::id)
        .collect();
    let mut by_run: HashMap<String, ([u64; 3], String)> = HashMap::new();
    if tracked.is_empty() {
        return by_run;
    }
    for checkpoint in checkpoints.iter() {
        let (Some(run), Some(scope)) = (checkpoint.str("runId"), checkpoint.str("scopeId")) else {
            continue;
        };
        if checkpoint.str("status") != Some("ready") || !tracked.contains(scope) {
            continue;
        }
        let changed = totals(checkpoint);
        if changed[0] == 0 {
            continue;
        }
        let held = by_run.entry(run.to_owned()).or_default();
        for (sum, more) in held.0.iter_mut().zip(changed) {
            *sum += more;
        }
        held.1.push_str(&revision(checkpoint));
    }
    by_run
}

/// The finished turns, newest first.
pub fn turns(checkpoints: &Rows, scopes: &Rows) -> Vec<Turn> {
    let repositories = repositories(checkpoints, scopes);
    let mut turns: Vec<Turn> = checkpoints
        .iter()
        .filter_map(|checkpoint| {
            let run = checkpoint.str("runId")?.to_owned();
            let count = number(checkpoint, "appRunOrdinal")?;
            let mut changed = totals(checkpoint);
            let mut revision = revision(checkpoint);
            if let Some((more, revisions)) = repositories.get(&run) {
                for (sum, more) in changed.iter_mut().zip(more) {
                    *sum += more;
                }
                revision.push_str(revisions);
            }
            let finished = checkpoint.str("capturedAt");
            Some(Turn {
                missing: checkpoint.str("status") == Some("missing")
                    && !repositories.contains_key(&run),
                run,
                count,
                files: changed[0],
                added: changed[1],
                removed: changed[2],
                finished: finished
                    .and_then(|at| at.parse::<Timestamp>().ok())
                    .map(|at| at.as_millisecond()),
                revision,
            })
        })
        .collect();
    turns.sort_by_key(|turn| std::cmp::Reverse((turn.count, turn.finished)));
    turns
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(in crate::views) mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;

    pub fn checkpoint(run: &str, count: u64) -> Value {
        json!({"id": format!("c-{run}"), "scopeId": "root", "runId": run, "appRunOrdinal": count,
            "ref": format!("ref-{run}"), "status": "ready",
            "capturedAt": format!("2026-01-02T0{count}:00:00.000Z"),
            "files": [{"path": "a.rs", "kind": "modified", "additions": 10, "deletions": 2}]})
    }

    pub fn rows(values: Vec<Value>) -> Rows {
        Arc::new(values.into_iter().map(Row::from).collect())
    }

    #[test]
    fn lists_finished_turns_newest_first() {
        let mut start = checkpoint("none", 1);
        start["runId"] = Value::Null;
        let mut unnumbered = checkpoint("unnumbered", 1);
        unnumbered["appRunOrdinal"] = Value::Null;
        let mut cut = checkpoint("b", 2);
        cut["filesTotal"] = json!({"count": 900, "additions": 5000, "deletions": 1});
        let checkpoints = rows(vec![start, checkpoint("a", 1), unnumbered, cut]);
        let turns = turns(&checkpoints, &Rows::default());
        let read: Vec<_> = turns
            .iter()
            .map(|turn| (&*turn.run, turn.count, turn.files, turn.added, turn.removed))
            .collect();
        assert_eq!(read, [("b", 2, 900, 5000, 1), ("a", 1, 1, 10, 2)]);
        assert_eq!(turns[1].finished, Some(1_767_315_600_000));
    }

    #[test]
    fn adds_what_tracked_repositories_changed() {
        let scopes = rows(vec![
            json!({"id": "root"}),
            json!({"id": "api", "repositoryPath": "/work/api"}),
        ]);
        let mut root = checkpoint("a", 1);
        root["status"] = "missing".into();
        root["files"] = json!([]);
        let mut api = checkpoint("a", 1);
        api["scopeId"] = "api".into();
        api["appRunOrdinal"] = Value::Null;
        let alone = turns(&rows(vec![root.clone()]), &scopes);
        assert!(alone[0].missing);
        let both = turns(&rows(vec![root, api]), &scopes);
        assert_eq!(both.len(), 1);
        assert_eq!((both[0].files, both[0].missing), (1, false));
        assert_ne!(both[0].revision, alone[0].revision);
    }
}
