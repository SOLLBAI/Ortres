//! `state/shellReducer.ts`: snapshots and deltas of the project and thread lists.

use super::row::{Row, number, remove, upsert};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellSnapshot {
    /// The server event these rows include everything up to.
    pub sequence: i64,
    /// `OrchestrationProjectShell` records.
    pub projects: Arc<Vec<Row>>,
    /// `OrchestrationV2ThreadShell` records.
    pub threads: Arc<Vec<Row>>,
    /// Set when the snapshot left older settled threads out (`omitOlderSettled`).
    pub older_settled: Option<Arc<OlderSettled>>,
    /// Threads dropped since the store began; each one can change the older counts.
    pub removals: u64,
}

/// The cut a shell snapshot made, what it left out, and how far the pages below it were read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OlderSettled {
    /// Threads settled before this time may be missing.
    pub before: String,
    /// The counts are exact for the snapshot of this sequence.
    pub as_of_sequence: i64,
    /// Older settled threads per project, held or not.
    pub counts: HashMap<String, u64>,
    /// Where each scope's next page starts, as the request's `before`; `None` when a short page
    /// ended it.
    pub cursors: HashMap<String, Option<Value>>,
}

fn counts(value: Option<&Value>) -> Option<HashMap<String, u64>> {
    let counts = value?.as_array()?.iter().filter_map(|count| {
        let project = count.get("projectId")?.as_str()?.to_owned();
        Some((project, count.get("count")?.as_u64()?))
    });
    Some(counts.collect())
}

fn older_settled(value: Option<&Value>) -> Option<Arc<OlderSettled>> {
    let value = value?;
    Some(Arc::new(OlderSettled {
        before: value.get("before")?.as_str()?.to_owned(),
        as_of_sequence: value.get("asOfSequence").map(number)?,
        counts: counts(value.get("counts"))?,
        cursors: HashMap::new(),
    }))
}

fn rows(value: Option<Value>) -> Option<Vec<Row>> {
    match value? {
        Value::Array(records) => Some(records.into_iter().map(Row::from).collect()),
        _ => None,
    }
}

fn identity(project: &Row) -> Option<&Value> {
    project
        .get("repositoryIdentity")
        .filter(|identity| !identity.is_null())
}

/// Enrichment is async: a project change can arrive without the identity an earlier snapshot
/// resolved, so the same workspace root keeps it.
fn retain_identity(previous: Option<&Row>, next: Row) -> Row {
    match previous.and_then(|previous| Some((previous, identity(previous)?))) {
        Some((previous, held))
            if identity(&next).is_none()
                && previous.str("workspaceRoot") == next.str("workspaceRoot") =>
        {
            next.with_field("repositoryIdentity", held.clone())
        }
        _ => next,
    }
}

/// Keeps the held object for each record that did not change.
fn reuse(
    previous: &Arc<Vec<Row>>,
    next: Vec<Row>,
    merge: fn(Option<&Row>, Row) -> Row,
) -> Arc<Vec<Row>> {
    let held: HashMap<&str, &Row> = previous.iter().map(|row| (row.id(), row)).collect();
    let next: Vec<Row> = next
        .into_iter()
        .map(|row| {
            let prior = held.get(row.id()).copied();
            let merged = merge(prior, row);
            match prior {
                Some(prior) if *prior == merged => prior.clone(),
                _ => merged,
            }
        })
        .collect();
    let same = next.len() == previous.len() && next.iter().zip(&**previous).all(|(a, b)| a.is(b));
    if same {
        Arc::clone(previous)
    } else {
        Arc::new(next)
    }
}

impl ShellSnapshot {
    /// `mergeShellSnapshotProjects` for a snapshot that replaces what is held. `None` when the
    /// snapshot cannot be read.
    pub(super) fn replace(previous: Option<&Self>, mut snapshot: Value) -> Option<Self> {
        let sequence = snapshot.get("snapshotSequence").map(number)?;
        let projects = rows(snapshot.get_mut("projects").map(Value::take))?;
        let threads = rows(snapshot.get_mut("threads").map(Value::take))?;
        let empty = Self::default();
        let previous = previous.unwrap_or(&empty);
        Some(Self {
            sequence,
            projects: reuse(&previous.projects, projects, retain_identity),
            threads: reuse(&previous.threads, threads, |_, row| row),
            older_settled: older_settled(snapshot.get("olderSettled")),
            removals: previous.removals,
        })
    }

    /// `mergeShellSnapshotProjects` for an enrichment refresh: only repository identities
    /// change, and only listed roots may lose theirs.
    pub(super) fn enrich(&mut self, snapshot: &Value, resolved_roots: &[Value]) {
        let resolved: HashSet<&str> = resolved_roots.iter().filter_map(Value::as_str).collect();
        let refreshed: HashMap<&str, &Value> = snapshot
            .get("projects")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|project| Some((project.get("id")?.as_str()?, project)))
            .collect();
        let mut changes = Vec::new();
        for (index, project) in self.projects.iter().enumerate() {
            let root = project.str("workspaceRoot");
            let Some(candidate) = refreshed
                .get(project.id())
                .filter(|candidate| candidate.get("workspaceRoot").and_then(Value::as_str) == root)
            else {
                continue;
            };
            let next = candidate.get("repositoryIdentity");
            let held = project.get("repositoryIdentity");
            let accepts = if root.is_some_and(|root| resolved.contains(root)) {
                next != held
            } else {
                identity(project).is_none() && next.is_some_and(|next| !next.is_null())
            };
            if accepts {
                let next = next.cloned().unwrap_or_default();
                changes.push((index, project.with_field("repositoryIdentity", next)));
            }
        }
        if !changes.is_empty() {
            let projects = Arc::make_mut(&mut self.projects);
            for (index, project) in changes {
                projects[index] = project;
            }
        }
    }

    /// Takes in a page of `orchestration.getOlderSettledThreads` read below the cut `before` for
    /// `scope`. Its rows join the held ones, so later deltas keep them current. False when the
    /// cut has changed since the read, or the page cannot be read.
    pub(super) fn add_older_page(
        &mut self,
        before: &str,
        scope: &str,
        limit: usize,
        mut page: Value,
    ) -> bool {
        let Some(older) = self.older_settled.as_mut().filter(|o| o.before == before) else {
            return false;
        };
        let Some(page) = rows(page.get_mut("threads").map(Value::take)) else {
            return false;
        };
        let next = page
            .last()
            .filter(|_| page.len() >= limit)
            .and_then(|last| {
                let settled_at = last.str("settledAt")?;
                Some(serde_json::json!({"settledAt": settled_at, "threadId": last.id()}))
            });
        Arc::make_mut(older).cursors.insert(scope.to_owned(), next);
        let held: HashSet<&str> = self.threads.iter().map(Row::id).collect();
        let added: Vec<Row> = page
            .into_iter()
            .filter(|row| !held.contains(row.id()))
            .collect();
        if !added.is_empty() {
            Arc::make_mut(&mut self.threads).extend(added);
        }
        true
    }

    /// Takes in the counts of a `limit: 0` read below the cut `before`.
    pub(super) fn set_older_counts(&mut self, before: &str, page: &Value) -> bool {
        let Some(older) = self.older_settled.as_mut().filter(|o| o.before == before) else {
            return false;
        };
        let Some(counts) = counts(page.get("counts")) else {
            return false;
        };
        if older.counts != counts {
            Arc::make_mut(older).counts = counts;
        }
        true
    }

    /// `applyShellStreamEvent`: applies one delta, once. False when it was old or unknown.
    pub(super) fn apply(&mut self, event: &mut Value) -> bool {
        let Some(sequence) = event.get("sequence").map(number) else {
            return false;
        };
        if sequence <= self.sequence {
            return false;
        }
        let kind = event
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let text = |key: &str| event.get(key).and_then(Value::as_str).unwrap_or_default();
        match kind.as_str() {
            "project.updated" => {
                let project = Row::from(event["project"].take());
                let previous = self.projects.iter().find(|held| held.id() == project.id());
                let project = retain_identity(previous, project);
                upsert(&mut self.projects, project);
            }
            "project.removed" => remove(&mut self.projects, text("projectId")),
            "thread.updated" => {
                let active = text("location") == "active";
                let thread = Row::from(event["thread"].take());
                if !active {
                    // The archive has its own query; older servers still send its deltas here.
                    remove(&mut self.threads, thread.id());
                    self.removals += 1;
                } else if self.threads.iter().find(|held| held.id() == thread.id()) != Some(&thread)
                {
                    upsert(&mut self.threads, thread);
                }
            }
            "thread.removed" => {
                remove(&mut self.threads, text("threadId"));
                self.removals += 1;
            }
            _ => return false,
        }
        self.sequence = sequence;
        true
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn project(id: &str, root: &str, identity: Value) -> Value {
        json!({"id": id, "workspaceRoot": root, "repositoryIdentity": identity})
    }

    fn shell(sequence: i64, projects: Value, threads: Value) -> ShellSnapshot {
        ShellSnapshot::replace(
            None,
            json!({"snapshotSequence": sequence, "projects": projects, "threads": threads}),
        )
        .unwrap()
    }

    fn ids(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(Row::id).collect()
    }

    #[test]
    fn keeps_the_older_counts_and_reads_pages_below_the_cut() {
        let cut = "2026-01-01T00:00:00.000Z";
        let mut held = ShellSnapshot::replace(
            None,
            json!({"snapshotSequence": 3, "projects": [], "threads": [{"id": "a"}],
                "olderSettled": {"before": cut, "asOfSequence": 3,
                    "counts": [{"projectId": "p", "count": 2}]}}),
        )
        .unwrap();
        let older = |held: &ShellSnapshot| held.older_settled.clone().unwrap();
        assert_eq!(older(&held).counts.get("p"), Some(&2));

        let page =
            json!({"threads": [{"id": "a"}, {"id": "b", "settledAt": "2025-12-01T00:00:00.000Z"}]});
        assert!(!held.add_older_page("another cut", "p", 2, page.clone()));
        assert!(held.add_older_page(cut, "p", 2, page));
        assert_eq!(ids(&held.threads), ["a", "b"]);
        assert_eq!(
            older(&held).cursors.get("p"),
            Some(&Some(
                json!({"settledAt": "2025-12-01T00:00:00.000Z", "threadId": "b"})
            ))
        );
        assert!(held.add_older_page(cut, "p", 2, json!({"threads": []})));
        assert_eq!(older(&held).cursors.get("p"), Some(&None));

        held.apply(&mut json!({"kind": "thread.removed", "sequence": 4, "threadId": "b"}));
        assert_eq!((ids(&held.threads), held.removals), (vec!["a"], 1));
        assert!(held.set_older_counts(cut, &json!({"counts": []})));
        assert!(older(&held).counts.is_empty());

        let next = ShellSnapshot::replace(
            Some(&held),
            json!({"snapshotSequence": 9, "projects": [], "threads": []}),
        )
        .unwrap();
        assert!(next.older_settled.is_none());
    }

    #[test]
    fn ignores_stale_project_updates() {
        let mut shell = shell(5, json!([project("p", "/a", json!(null))]), json!([]));
        let before = shell.clone();
        assert!(!shell.apply(
            &mut json!({"kind":"project.updated","sequence":5,"project":{"id":"p","title":"x"}})
        ));
        assert!(Arc::ptr_eq(&shell.projects, &before.projects));
    }

    #[test]
    fn keeps_the_identity_when_a_delta_has_none_unless_the_root_moved() {
        let mut shell = shell(1, json!([project("p", "/a", json!({"k":1}))]), json!([]));
        shell.apply(&mut json!({"kind":"project.updated","sequence":2,"project":project("p", "/a", json!(null))}));
        assert_eq!(
            shell.projects[0].get("repositoryIdentity"),
            Some(&json!({"k":1}))
        );
        shell.apply(&mut json!({"kind":"project.updated","sequence":3,"project":project("p", "/b", json!(null))}));
        assert_eq!(
            shell.projects[0].get("repositoryIdentity"),
            Some(&json!(null))
        );
    }

    #[test]
    fn an_authoritative_snapshot_with_a_lower_sequence_replaces_newer_rows() {
        let ahead = shell(
            9,
            json!([
                project("p", "/a", json!({"k":1})),
                project("q", "/q", json!(null))
            ]),
            json!([{"id":"t"}]),
        );
        let next = ShellSnapshot::replace(
            Some(&ahead),
            json!({"snapshotSequence": 4, "projects": [project("p", "/a", json!(null))], "threads": []}),
        )
        .unwrap();
        assert_eq!(next.sequence, 4);
        assert_eq!(ids(&next.projects), ["p"]);
        assert!(next.projects[0].is(&ahead.projects[0]));
        assert!(next.threads.is_empty());
    }

    #[test]
    fn enrichment_changes_identities_only() {
        let mut held = shell(
            9,
            json!([
                project("p", "/a", json!({"k":1})),
                project("q", "/q", json!(null)),
                project("r", "/r", json!({"k":2}))
            ]),
            json!([{"id":"t","title":"live"}]),
        );
        let refresh = json!({"snapshotSequence": 3, "threads": [], "projects": [
            project("p", "/a", json!(null)), project("q", "/q", json!({"k":3})),
            project("r", "/r", json!({"k":9})), project("gone", "/g", json!(null)),
        ]});
        held.enrich(&refresh, &[json!("/a")]);
        assert_eq!(held.sequence, 9);
        assert_eq!(ids(&held.projects), ["p", "q", "r"]);
        assert_eq!(
            held.projects[0].get("repositoryIdentity"),
            Some(&json!(null))
        );
        assert_eq!(
            held.projects[1].get("repositoryIdentity"),
            Some(&json!({"k":3}))
        );
        assert_eq!(
            held.projects[2].get("repositoryIdentity"),
            Some(&json!({"k":2}))
        );
        assert_eq!(ids(&held.threads), ["t"]);

        let projects = Arc::clone(&held.projects);
        held.enrich(&refresh, &[json!("/a")]);
        assert!(Arc::ptr_eq(&projects, &held.projects));

        let mut empty = shell(5, json!([]), json!([]));
        empty.enrich(&refresh, &[json!("/a")]);
        assert!(empty.projects.is_empty());
    }

    #[test]
    fn keeps_archived_threads_out() {
        let mut shell = shell(1, json!([]), json!([{"id":"t"},{"id":"u"}]));
        shell.apply(&mut json!({"kind":"thread.updated","sequence":2,"location":"archive","thread":{"id":"t"}}));
        assert_eq!(ids(&shell.threads), ["u"]);
        assert_eq!(shell.sequence, 2);
    }

    #[test]
    fn an_unknown_event_does_not_move_the_cursor() {
        let mut shell = shell(1, json!([]), json!([]));
        assert!(!shell.apply(&mut json!({"kind":"future.event","sequence":2})));
        assert_eq!(shell.sequence, 1);
    }

    #[test]
    fn equal_rows_keep_their_objects() {
        let mut held = shell(1, json!([]), json!([{"id":"t","title":"a"}]));
        let threads = Arc::clone(&held.threads);
        assert!(held.apply(&mut json!({"kind":"thread.updated","sequence":2,"location":"active","thread":{"id":"t","title":"a"}})));
        assert!(Arc::ptr_eq(&threads, &held.threads));
        let next = ShellSnapshot::replace(
            Some(&held),
            json!({"snapshotSequence":3,"projects":[],"threads":[{"id":"t","title":"a"}]}),
        )
        .unwrap();
        assert!(Arc::ptr_eq(&threads, &next.threads));
    }

    #[test]
    fn mixed_deltas_apply_in_order() {
        let mut shell = shell(
            1,
            json!([project("p", "/a", json!(null))]),
            json!([{"id":"t"},{"id":"u"}]),
        );
        for mut event in [
            json!({"kind":"thread.removed","sequence":2,"threadId":"t"}),
            json!({"kind":"thread.updated","sequence":4,"location":"active","thread":{"id":"t","title":"back"}}),
            json!({"kind":"thread.removed","sequence":3,"threadId":"u"}),
            json!({"kind":"project.removed","sequence":7,"projectId":"p"}),
        ] {
            shell.apply(&mut event);
        }
        assert_eq!(ids(&shell.threads), ["u", "t"]);
        assert!(shell.projects.is_empty());
        assert_eq!(shell.sequence, 7);
    }
}
