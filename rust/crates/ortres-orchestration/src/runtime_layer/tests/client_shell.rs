//! What a client gets of the projects and the threads.

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

use futures::stream::BoxStream;
use pretty_assertions::assert_eq;
use tokio::sync::broadcast;

use super::*;

const LIMIT: Duration = Duration::from_secs(30);

/// Every folder has a repository, which is known once [`Self::resolve`] said so.
struct Repositories {
    resolved: Mutex<HashSet<String>>,
    changes: broadcast::Sender<ProjectIdentity>,
}

impl Repositories {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            resolved: Mutex::default(),
            changes: broadcast::channel(256).0,
        })
    }

    fn identity(root: &str) -> Value {
        json!({ "canonicalKey": format!("example.test{root}") })
    }

    fn resolve(&self, root: &str) {
        self.resolved.lock().unwrap().insert(root.to_owned());
        // Nobody may follow yet.
        let _ = self.changes.send(self.available(root));
    }
}

impl ShellProjects for Repositories {
    fn available(&self, root: &str) -> ProjectIdentity {
        let resolved = self.resolved.lock().unwrap().contains(root);
        ProjectIdentity {
            workspace_root: root.to_owned(),
            identity: if resolved {
                Self::identity(root)
            } else {
                Value::Null
            },
            resolved,
        }
    }

    fn changes(&self) -> BoxStream<'static, ProjectIdentity> {
        let changes = self.changes.subscribe();
        futures::stream::unfold(changes, |mut changes| async move {
            Some((changes.recv().await.ok()?, changes))
        })
        .boxed()
    }
}

async fn chunk(items: &mut ThreadItems) -> Vec<Value> {
    let chunk = tokio::time::timeout(LIMIT, items.next()).await.unwrap();
    chunk.unwrap().unwrap()
}

/// The items before the marker.
async fn opening(items: &mut ThreadItems) -> Vec<Value> {
    let mut opening = Vec::new();
    loop {
        for item in chunk(items).await {
            if item["kind"] == "synchronized" {
                return opening;
            }
            opening.push(item);
        }
    }
}

/// The items after the marker, up to the row of this event.
async fn live_until(items: &mut ThreadItems, last: i64) -> Vec<Value> {
    let mut live: Vec<Value> = Vec::new();
    while live.last().is_none_or(|item| item["sequence"] != last) {
        live.extend(chunk(items).await);
    }
    live
}

/// The rows, each as its kind and its id or title.
fn rows(items: &[Value]) -> Vec<(&str, &str)> {
    (items.iter())
        .map(|item| {
            let kind = item["kind"].as_str().unwrap();
            let id = match kind {
                "thread.updated" => &item["thread"]["title"],
                "thread.removed" => &item["threadId"],
                "project.updated" => &item["project"]["title"],
                _ => &item["projectId"],
            };
            (kind, id.as_str().unwrap_or_default())
        })
        .collect()
}

impl World {
    async fn head(&self) -> i64 {
        let sql = &self.runtime.stores.sql;
        let head = sql.read(ortres_store::orchestration_event_store::latest_application_sequence);
        head.await.unwrap()
    }

    fn follow(&self, repositories: &Arc<Repositories>, fields: Value) -> ThreadItems {
        let mut input = json!({ "requestCompletionMarker": true });
        for (key, value) in fields.as_object().unwrap() {
            input[key] = value.clone();
        }
        let input = ShellSubscription::read(&input).unwrap();
        self.runtime.subscribe_shell(input, repositories.clone())
    }

    async fn rename(&self, thread_id: &str, title: &str) -> i64 {
        let fields = json!({ "title": title, "commandId": format!("rename:{title}") });
        self.dispatch(on(thread_id, "thread.metadata.update", fields))
            .await;
        self.head().await
    }

    async fn rename_project(&self, title: &str) -> i64 {
        let command_id = format!("project:{title}");
        let event = json!({
            "eventId": format!("event:{command_id}"),
            "aggregateKind": "project",
            "aggregateId": PROJECT,
            "occurredAt": AT,
            "commandId": command_id,
            "causationEventId": null,
            "correlationId": null,
            "metadata": {},
            "type": "project.meta-updated",
            "payload": { "projectId": PROJECT, "title": title, "updatedAt": AT },
        });
        let project = CommitProjectCommandInput {
            command_id,
            project_id: PROJECT.to_owned(),
            command_type: "project.meta-updated".to_owned(),
            accepted_at: AT.to_owned(),
            event,
        };
        let sink = &self.runtime.stores.event_sink;
        sink.commit_project_command(project).await.unwrap();
        self.head().await
    }
}

#[tokio::test]
async fn a_client_gets_the_snapshot_and_then_every_changed_row() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    let repositories = Repositories::new();
    let mut items = world.follow(&repositories, json!({}));
    let opening = opening(&mut items).await;
    assert_eq!(opening.len(), 1);
    let snapshot = &opening[0]["snapshot"];
    assert_eq!(snapshot["snapshotSequence"], world.head().await);
    assert_eq!(snapshot["projects"][0]["id"], PROJECT);
    assert_eq!(snapshot["threads"][0]["id"], "a");
    assert_eq!(snapshot["archivedThreads"], json!([]));
    assert!(snapshot.get("olderSettled").is_none());

    // The live part is opened only by the next read.
    let last = world.rename("a", "Renamed").await;
    let live = live_until(&mut items, last).await;
    assert_eq!(rows(&live), [("thread.updated", "Renamed")]);
    let last = world.rename_project("Moved").await;
    let live = live_until(&mut items, last).await;
    assert_eq!(rows(&live), [("project.updated", "Moved")]);
    world.dispatch(on("a", "thread.archive", json!({}))).await;
    let last = world.head().await;
    let live = live_until(&mut items, last).await;
    assert_eq!(rows(&live), [("thread.removed", "a")]);
    assert!(live[0].get("deleted").is_none());
}

#[tokio::test]
async fn a_deleted_thread_row_says_it_was_deleted() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    let repositories = Repositories::new();
    let mut items = world.follow(&repositories, json!({}));
    opening(&mut items).await;

    world.dispatch(on("a", "thread.delete", json!({}))).await;
    world.work().await;
    let last = world.head().await;
    let live = live_until(&mut items, last).await;
    let removed = live
        .iter()
        .find(|item| item["kind"] == "thread.removed")
        .expect("thread.removed");
    assert_eq!(removed["threadId"], "a");
    assert_eq!(removed["deleted"], json!(true));
}

#[tokio::test]
async fn a_client_that_comes_back_gets_only_what_it_missed() {
    let world = World::new().await;
    for id in ["a", "b", "c"] {
        world.dispatch(create(id, json!({}))).await;
    }
    let cursor = world.head().await;
    world.rename("a", "First").await;
    world.rename("a", "Second").await;
    let missed = world.rename("b", "Other").await;
    let repositories = Repositories::new();

    let mut items = world.follow(&repositories, json!({ "afterSequence": cursor }));
    let replayed = opening(&mut items).await;
    let expected = [("thread.updated", "Second"), ("thread.updated", "Other")];
    assert_eq!(rows(&replayed), expected);
    assert_eq!(replayed[1]["sequence"], missed);
    // Not one of them comes again.
    let last = world.rename("c", "Later").await;
    let live = live_until(&mut items, last).await;
    assert_eq!(rows(&live), [("thread.updated", "Later")]);

    let mut items = world.follow(&repositories, json!({ "afterSequence": last }));
    assert_eq!(opening(&mut items).await, Vec::<Value>::new());
}

#[tokio::test]
async fn a_cursor_that_cannot_be_followed_gets_a_snapshot_or_is_told_to_fetch_one() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    let repositories = Repositories::new();
    let after = world.head().await + 100;

    let mut items = world.follow(&repositories, json!({ "afterSequence": after }));
    let opening = opening(&mut items).await;
    assert_eq!(opening[0]["kind"], "snapshot");
    assert_eq!(opening[0]["snapshot"]["threads"][0]["id"], "a");

    let input = json!({ "afterSequence": after, "httpSnapshotFallback": true });
    let mut items = world.follow(&repositories, input);
    assert_eq!(
        chunk(&mut items).await,
        [json!({ "kind": "snapshot-required" })]
    );
    assert!(items.next().await.is_none());
}

#[tokio::test]
async fn a_pruned_cursor_gets_a_snapshot() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    let cursor = world.head().await;
    let last = world.rename("a", "Renamed").await;
    let sql = &world.runtime.stores.sql;
    let pruned = sql.run(|connection| {
        connection.execute(
            "INSERT INTO orchestration_v2_projection_metadata
               (projection_name, schema_version, last_sequence, updated_at)
             VALUES ('event-log-pruned-through', 2, ?1, ?2)",
            rusqlite::params![last, AT],
        )
    });
    pruned.await.unwrap();
    let repositories = Repositories::new();
    let mut items = world.follow(&repositories, json!({ "afterSequence": cursor }));
    assert_eq!(opening(&mut items).await[0]["kind"], "snapshot");
    // At the head nothing was missed, though pruning reached it.
    let mut items = world.follow(&repositories, json!({ "afterSequence": last }));
    assert_eq!(opening(&mut items).await, Vec::<Value>::new());
}

#[tokio::test]
async fn an_identity_known_already_follows_the_snapshot_and_a_later_one_comes_live() {
    let world = World::new().await;
    let repositories = Repositories::new();
    let root = world.host.workspace_root.clone();
    let mut early = world.follow(&repositories, json!({}));
    let first = opening(&mut early).await;
    assert_eq!(first.len(), 1);
    let project = &first[0]["snapshot"]["projects"][0];
    assert_eq!(project["repositoryIdentity"], Value::Null);

    repositories.resolve(&root);
    let refreshed = chunk(&mut early).await;
    assert_eq!(refreshed.len(), 1);
    assert_eq!(
        refreshed[0]["resolvedRepositoryIdentityRoots"],
        json!([root])
    );
    let identity = Repositories::identity(&root);
    let project = &refreshed[0]["snapshot"]["projects"][0];
    assert_eq!(project["repositoryIdentity"], identity);
    assert_eq!(refreshed[0]["snapshot"]["threads"], json!([]));

    let mut late = world.follow(&repositories, json!({}));
    let opened = opening(&mut late).await;
    assert_eq!(opened.len(), 2);
    assert!(opened[0].get("resolvedRepositoryIdentityRoots").is_none());
    assert_eq!(opened[1], refreshed[0]);
}

/// ShellStream.test.ts:383
#[tokio::test]
async fn a_slow_client_loses_no_identity() {
    let world = World::new().await;
    let repositories = Repositories::new();
    let mut items = world.follow(&repositories, json!({}));
    opening(&mut items).await;
    let mut expected = HashSet::new();
    for batch in 0..4 {
        for at in 0..200 {
            let root = format!("/workspace/{batch}-{at}");
            repositories.resolve(&root);
            expected.insert(root);
        }
        // The client reads nothing meanwhile.
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }
    let mut resolved = HashSet::new();
    while resolved.len() < expected.len() {
        for item in chunk(&mut items).await {
            let roots = item["resolvedRepositoryIdentityRoots"].as_array().unwrap();
            resolved.extend(roots.iter().map(|root| root.as_str().unwrap().to_owned()));
        }
    }
    assert_eq!(resolved, expected);
}

#[tokio::test]
async fn a_trimmed_snapshot_counts_what_it_leaves_out() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    let repositories = Repositories::new();
    let input = json!({ "omitIdleSubagents": true, "omitOlderSettled": true });
    let mut items = world.follow(&repositories, input);
    let opening = opening(&mut items).await;
    let snapshot = &opening[0]["snapshot"];
    assert_eq!(snapshot["threads"][0]["id"], "a");
    assert_eq!(
        snapshot["olderSettled"],
        json!({ "before": AT, "asOfSequence": world.head().await, "counts": [] })
    );
}
