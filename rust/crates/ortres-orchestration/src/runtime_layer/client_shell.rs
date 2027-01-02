//! `subscribeOrchestrationV2Shell` of `apps/server/src/ws.ts`: the projects and thread rows one
//! client gets, as `orchestration.subscribeShell` sends them.

use std::collections::{HashMap, HashSet};
use std::future::ready;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::{self, BoxStream};
use ortres_provider::provider_acp_registry::server_acp_registry_support::validate_archive_entries::sha256_hex;
use ortres_provider::provider_muse::server_adapter::launch_host::encode_base64;
use ortres_store::active_shell_index;
use ortres_store::orchestration_event_store::{
    OrchestrationEventStoreError, latest_application_sequence, pruned_through_sequence,
    read_application_events_page, replay_stats,
};
use ortres_store::project_store::{ProjectStoreV2Error, get_project_shell, list_project_shells};
use ortres_store::shell_snapshot::{
    ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION, read_shell_snapshot,
};
use ortres_store::shell_thread_rows::{ShellLocation, ShellRowOptions};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::{Instant, timeout_at};

use super::OrchestrationRuntime;
use super::client_commands::{is_sequence, orchestrator_defect};
use super::client_thread::{ThreadItems, store_defect};
use crate::event_store_sql::SqlOrchestrationEventStore;
use crate::live_stream_budget::buffer_latest_live_stream;
use crate::orchestrator::closure::projection_error;
use crate::provider_session_manager::ProviderSessionClock;
use crate::sql_client::SqlClient;
use crate::thread_management_service::ThreadManagementService;

#[cfg(test)]
mod tests;
mod trims;

use trims::{SentShells, ShellEvent, ShellTrims, TrimRow, UniqueRefreshes};

/// Each missed event costs a shell read; past this gap one snapshot is cheaper.
const RESUME_MAX_GAP: i64 = 1_000;
const REPLAY_PAYLOAD_BUDGET_BYTES: i64 = 8 * 1024 * 1024;
const EVENTS_AT_ONCE: usize = 512;
const EVENT_WINDOW: Duration = Duration::from_millis(50);
const IDENTITIES_AT_ONCE: usize = 64;
const IDENTITY_WINDOW: Duration = Duration::from_millis(25);

/// `repositoryIdentity` of the project in a folder.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectIdentity {
    pub workspace_root: String,
    /// Null when the folder has none, or when it is not known yet.
    pub identity: Value,
    pub resolved: bool,
}

/// What `ProjectEnrichmentService` tells this stream.
pub trait ShellProjects: Send + Sync {
    /// `getAvailable`: what is known now. The rest comes with [`Self::changes`].
    fn available(&self, workspace_root: &str) -> ProjectIdentity;
    /// `subscribeChanges`, from this call on.
    fn changes(&self) -> BoxStream<'static, ProjectIdentity>;
}

/// `OrchestrationV2SubscribeShellInput`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ShellSubscription {
    pub after_sequence: Option<i64>,
    pub http_snapshot_fallback: bool,
    pub known_project_identities: Option<String>,
    pub request_completion_marker: bool,
    pub omit_idle_subagents: bool,
    pub omit_older_settled: bool,
}

impl ShellSubscription {
    /// `None` for a payload that Node's schema refuses.
    pub fn read(payload: &Value) -> Option<Self> {
        let refused = (payload.as_object()?.iter()).any(|(key, value)| match key.as_str() {
            "afterSequence" => !is_sequence(value),
            "httpSnapshotFallback" => *value != Value::Bool(true),
            "knownProjectIdentities" => !value.is_string(),
            _ => false,
        });
        if refused {
            return None;
        }
        Self::deserialize(payload).ok()
    }
}

/// Items, or what made the stream fail.
type Chunks = BoxStream<'static, Result<Vec<Value>, Value>>;

/// The identities to send first, the missed rows, and the subagents among all active threads.
type Resumed = (Option<Value>, Chunks, HashSet<String>);

#[derive(Clone)]
struct Subscriber {
    threads: Arc<ThreadManagementService>,
    events: SqlOrchestrationEventStore,
    sql: SqlClient,
    clock: Arc<dyn ProviderSessionClock>,
    projects: Arc<dyn ShellProjects>,
    input: Arc<ShellSubscription>,
}

struct Loaded {
    sequence: i64,
    projects: Vec<Value>,
    /// The roots of `projects` whose identity is known.
    resolved_roots: Vec<String>,
    threads: Vec<Value>,
    older_settled: Option<Value>,
    subagents: HashSet<String>,
}

impl Loaded {
    fn into_snapshot(self) -> Value {
        let mut snapshot = snapshot_of(self.sequence, self.projects, self.threads);
        if let Some(older_settled) = self.older_settled {
            snapshot["olderSettled"] = older_settled;
        }
        snapshot
    }
}

fn failed(message: &str, cause: Value) -> Value {
    json!({
        "_tag": "OrchestrationV2GetShellSnapshotError",
        "message": message,
        "cause": cause,
    })
}

fn unreadable() -> Value {
    let error = projection_error::<&str>("thread:shell")("The stored threads cannot be read.");
    orchestrator_defect(&error)
}

fn project_defect(error: &ProjectStoreV2Error) -> Value {
    json!({ "name": "ProjectStoreV2Error", "message": error.to_string() })
}

/// So that the reads agree.
fn in_one_transaction<T>(
    connection: &Connection,
    read: impl FnOnce() -> Result<T, Value>,
) -> Result<T, Value> {
    let run = |statement: &str| {
        let done = connection.execute_batch(statement);
        done.map_err(|error| json!({ "name": "SqlError", "message": error.to_string() }))
    };
    run("SAVEPOINT client_shell")?;
    let result = read();
    run("RELEASE client_shell")?;
    result
}

/// `projectIdentitiesDigest`.
fn identities_digest(projects: &[Value]) -> String {
    let text: String = (projects.iter())
        .map(|project| json!([project["id"], project["repositoryIdentity"]]).to_string())
        .collect();
    let hex = sha256_hex(text.as_bytes());
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .filter_map(|at| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok())
        .collect();
    encode_base64(&bytes)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}

/// `resumeIdentityRoots`: a client that names the current identities has them already, but keeps
/// one of its own over an absent one.
fn resume_identity_roots(
    projects: &[Value],
    mut resolved_roots: Vec<String>,
    known: Option<&str>,
) -> Vec<String> {
    if known == Some(identities_digest(projects).as_str()) {
        let without_identity: HashSet<&str> = (projects.iter())
            .filter(|project| project["repositoryIdentity"].is_null())
            .filter_map(|project| project["workspaceRoot"].as_str())
            .collect();
        resolved_roots.retain(|root| without_identity.contains(root.as_str()));
    }
    resolved_roots
}

fn snapshot_of(sequence: i64, projects: Vec<Value>, threads: Vec<Value>) -> Value {
    json!({
        "schemaVersion": ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION,
        "snapshotSequence": sequence,
        "projects": projects,
        "threads": threads,
        "archivedThreads": [],
    })
}

/// The projects at `roots`, marked as resolved. `None` without roots.
fn marked_snapshot(sequence: i64, projects: &[Value], mut roots: Vec<String>) -> Option<Value> {
    let mut seen = HashSet::new();
    roots.retain(|root| seen.insert(root.clone()));
    if roots.is_empty() {
        return None;
    }
    let is_marked = |project: &&Value| {
        let root = project["workspaceRoot"].as_str();
        root.is_some_and(|root| seen.contains(root))
    };
    let projects = projects.iter().filter(is_marked).cloned().collect();
    Some(json!({
        "kind": "snapshot",
        "snapshot": snapshot_of(sequence, projects, Vec::new()),
        "resolvedRepositoryIdentityRoots": roots,
    }))
}

/// `Stream.groupedWithin`.
fn grouped<T: Send + 'static>(
    source: BoxStream<'static, T>,
    most: usize,
    window: Duration,
) -> BoxStream<'static, Vec<T>> {
    stream::unfold(source.fuse(), move |mut source| async move {
        let mut group = vec![source.next().await?];
        let end = Instant::now() + window;
        while group.len() < most
            && let Ok(Some(item)) = timeout_at(end, source.next()).await
        {
            group.push(item);
        }
        Some((group, source))
    })
    .boxed()
}

fn until_error(chunks: Chunks) -> Chunks {
    stream::unfold(Some(chunks), |chunks| async move {
        let mut chunks = chunks?;
        let chunk = chunks.next().await?;
        let rest = chunk.is_ok().then_some(chunks);
        Some((chunk, rest))
    })
    .boxed()
}

/// Each value of a chunk on its own.
fn one_by_one<T: Send + 'static>(
    chunk: Result<Vec<T>, Value>,
) -> stream::Iter<std::vec::IntoIter<Result<T, Value>>> {
    stream::iter(match chunk {
        Ok(values) => values.into_iter().map(Ok).collect(),
        Err(cause) => vec![Err(cause)],
    })
}

/// The latest item of each key while the client is slow (`bufferLatestLiveStream`). Call it inside
/// a tokio runtime.
fn latest_of_each(chunks: Chunks, key: impl Fn(&Value) -> String + Send + 'static) -> Chunks {
    // The buffer takes no errors, so the one that ends the source waits here.
    let refused: Arc<Mutex<Option<Value>>> = Arc::default();
    let refusal = Arc::clone(&refused);
    let items = chunks
        .map(move |chunk| match chunk {
            Ok(items) => Some(items),
            Err(cause) => {
                *refusal.lock().unwrap_or_else(PoisonError::into_inner) = Some(cause);
                None
            }
        })
        .take_while(|chunk| ready(chunk.is_some()))
        .flat_map(|chunk| stream::iter(chunk.unwrap_or_default()));
    let buffered = buffer_latest_live_stream(items, key, None).map(|batch| {
        batch.map_err(|error| json!({ "name": "LiveStreamBufferError", "message": error.message }))
    });
    let refused = stream::once(async move {
        let mut refused = refused.lock().unwrap_or_else(PoisonError::into_inner);
        refused.take().map(Err)
    });
    until_error(buffered.chain(refused.filter_map(ready)).boxed())
}

/// `bufferShellLiveStream`'s key.
fn delta_key(item: &Value) -> String {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let thread = |id: &Value| format!("thread:{}:{}", text(&item["location"]), text(id));
    match item["kind"].as_str() {
        Some("project.updated") => format!("project:{}", text(&item["project"]["id"])),
        Some("project.removed") => format!("project:{}", text(&item["projectId"])),
        Some("thread.updated") => thread(&item["thread"]["id"]),
        _ => thread(&item["threadId"]),
    }
}

impl Subscriber {
    async fn read<T>(
        &self,
        statements: impl FnOnce(&Connection) -> Result<T, OrchestrationEventStoreError>,
    ) -> Result<T, Value> {
        let read = self.sql.read(statements).await;
        read.map_err(|error| store_defect(&error))
    }

    /// Sets the identity of `project` as far as it is known, and answers its root once it is.
    fn enrich(&self, project: &mut Value) -> Option<String> {
        let root = project["workspaceRoot"].as_str().unwrap_or_default();
        let known = self.projects.available(root);
        project["repositoryIdentity"] = known.identity;
        known.resolved.then_some(known.workspace_root)
    }

    /// `loadSubscriberShellSnapshot`.
    async fn load(&self) -> Result<Loaded, Value> {
        let trims = ShellTrims {
            omit_idle_subagents: self.input.omit_idle_subagents,
            omit_older_settled: self.input.omit_older_settled,
        };
        let read = |connection: &Connection| {
            in_one_transaction(connection, || {
                let mut facts = None;
                let mut thread_ids = None;
                if trims.any() {
                    let index = active_shell_index::list(connection).ok_or_else(unreadable)?;
                    let rows: Vec<_> = index.iter().map(TrimRow::of_entry).collect();
                    let found = trims::facts(&rows);
                    thread_ids = Some(trims.thread_ids(&rows, &found));
                    facts = Some(found);
                }
                let options = ShellRowOptions {
                    location: Some(ShellLocation::Active),
                    thread_ids,
                    ..ShellRowOptions::default()
                };
                let threads = read_shell_snapshot(connection, &options).ok_or_else(unreadable)?;
                let projects = list_project_shells(connection, None);
                let projects = projects.map_err(|error| project_defect(&error))?;
                let sequence = latest_application_sequence(connection);
                let sequence = sequence.map_err(|error| store_defect(&error))?;
                Ok((facts, threads, projects, sequence))
            })
        };
        let (facts, threads, mut projects, sequence) = self.sql.read(read).await?;
        let mut threads = threads.by_value().decode().ok_or_else(unreadable)?;
        let Value::Array(threads) = threads["threads"].take() else {
            return Err(unreadable());
        };
        let facts = facts.unwrap_or_else(|| {
            let rows: Vec<_> = threads.iter().map(TrimRow::of_shell).collect();
            trims::facts(&rows)
        });
        let (threads, older_settled) = trims.trim(threads, &facts, sequence, self.clock.now());
        let resolved_roots = projects.iter_mut().filter_map(|it| self.enrich(it));
        Ok(Loaded {
            sequence,
            resolved_roots: resolved_roots.collect(),
            projects,
            threads,
            older_settled,
            subagents: facts.subagents,
        })
    }

    /// `canResumeShellFrom`.
    async fn can_resume(&self, after: i64, head: i64) -> Result<bool, Value> {
        if after == head {
            return Ok(true);
        }
        if after > head
            || head - after > RESUME_MAX_GAP
            || after < self.read(pruned_through_sequence).await?
        {
            return Ok(false);
        }
        let stats = self.read(|connection| replay_stats(connection, after, head));
        Ok(stats.await?.raw_payload_bytes <= REPLAY_PAYLOAD_BUDGET_BYTES)
    }

    async fn open(self, changes: BoxStream<'static, ProjectIdentity>) -> Result<Chunks, Value> {
        if let Some(after) = self.input.after_sequence {
            let head = self.read(latest_application_sequence).await?;
            if self.can_resume(after, head).await?
                && let Some((marked, replay, subagents)) = self.resume(after, head).await?
            {
                let marked = marked.into_iter().collect();
                return Ok(self.compose(marked, replay, (head, subagents), changes));
            }
            if self.input.http_snapshot_fallback {
                let required = vec![json!({ "kind": "snapshot-required" })];
                return Ok(stream::iter([Ok(required)]).boxed());
            }
        }
        let mut loaded = self.load().await?;
        let sequence = loaded.sequence;
        let roots = std::mem::take(&mut loaded.resolved_roots);
        let marked = marked_snapshot(sequence, &loaded.projects, roots);
        let subagents = std::mem::take(&mut loaded.subagents);
        let snapshot = loaded.into_snapshot();
        let mut initial = vec![json!({ "kind": "snapshot", "snapshot": snapshot })];
        initial.extend(marked);
        let nothing = stream::empty().boxed();
        Ok(self.compose(initial, nothing, (sequence, subagents), changes))
    }

    /// What was missed after `after`, up to `head`. `None` when it was pruned meanwhile.
    async fn resume(&self, after: i64, head: i64) -> Result<Option<Resumed>, Value> {
        let subagents = self.threads.list_active_subagent_thread_ids().await;
        let subagents = subagents.map_err(|error| orchestrator_defect(&error))?;
        let mut subagents: HashSet<String> = subagents.into_iter().collect();
        let projects = self
            .sql
            .read(|connection| list_project_shells(connection, None));
        let mut projects = projects.await.map_err(|error| project_defect(&error))?;
        let resolved_roots = projects.iter_mut().filter_map(|it| self.enrich(it));
        let resolved_roots = resolved_roots.collect();
        let known = self.input.known_project_identities.as_deref();
        let roots = resume_identity_roots(&projects, resolved_roots, known);
        let marked = marked_snapshot(head, &projects, roots);

        let mut missed = Vec::new();
        let mut from = (after < head).then_some(after);
        while let Some(start) = from {
            // A type that only a newer build knows must not fail every resume.
            let page =
                self.read(|connection| read_application_events_page(connection, start, head, true));
            let page = page.await?;
            let events = page.events.iter();
            missed.extend(events.filter_map(|stored| ShellEvent::read(stored, &mut subagents)));
            from = page.next;
        }
        // Pruning says how far it goes before it deletes, so a pass during the read shows here.
        if after < head && after < self.read(pruned_through_sequence).await? {
            return Ok(None);
        }
        let batches = missed
            .chunks(EVENTS_AT_ONCE)
            .map(|batch| Ok(batch.to_vec()));
        let batches: Vec<_> = batches.collect();
        let replay = self.clone().items(stream::iter(batches).boxed());
        Ok(Some((marked, replay, subagents)))
    }

    /// `composeShellStreamWithEnrichment`: `initial` goes out before any newer identity does.
    fn compose(
        self,
        initial: Vec<Value>,
        replay: Chunks,
        (sequence, subagents): (i64, HashSet<String>),
        changes: BoxStream<'static, ProjectIdentity>,
    ) -> Chunks {
        let marker = self.input.request_completion_marker;
        let marker = marker.then(|| Ok(vec![json!({ "kind": "synchronized" })]));
        let refreshes = self.clone().refreshes(changes);
        // Opened once the client has the rest: until then the events wait in the database.
        let live = stream::once(self.live(sequence, subagents)).flat_map(|live| match live {
            Ok(live) => live,
            Err(cause) => stream::iter([Err(cause)]).boxed(),
        });
        let tail = replay.chain(stream::iter(marker)).chain(live);
        let initial: Vec<_> = initial.into_iter().map(|item| Ok(vec![item])).collect();
        stream::iter(initial)
            .chain(stream::select(tail, refreshes))
            .boxed()
    }

    /// The stored events after `after`, then each one as it is committed.
    async fn live(self, after: i64, mut subagents: HashSet<String>) -> Result<Chunks, Value> {
        // Before the read, so that no commit falls between them.
        let commits = self.events.subscribe();
        let head = self.read(latest_application_sequence).await?;
        let reader = self.clone();
        let missed = stream::unfold((after < head).then_some(after), move |from| {
            let reader = reader.clone();
            async move {
                let start = from?;
                let page = reader.read(|connection| {
                    read_application_events_page(connection, start, head, false)
                });
                Some(match page.await {
                    Ok(page) => (Ok(page.events), page.next),
                    Err(cause) => (Err(cause), None),
                })
            }
        });
        let commits = stream::unfold(commits, |mut commits| async move {
            Some((commits.recv().await?, commits))
        });
        let newer = commits.filter(move |stored| {
            let sequence = stored["sequence"].as_i64();
            ready(sequence.is_some_and(|sequence| sequence > head.max(after)))
        });
        let stored = missed.chain(newer.map(|stored| Ok(vec![stored])));
        let events = stored.flat_map(move |stored| {
            one_by_one(stored.map(|stored| {
                let events = stored.iter();
                let events = events.filter_map(|stored| ShellEvent::read(stored, &mut subagents));
                events.collect::<Vec<_>>()
            }))
        });
        let batches = grouped(events.boxed(), EVENTS_AT_ONCE, EVENT_WINDOW);
        let batches = batches.map(|batch| batch.into_iter().collect::<Result<Vec<_>, _>>());
        Ok(latest_of_each(self.items(batches.boxed()), delta_key))
    }

    /// `toShellStream`.
    fn items(self, batches: BoxStream<'static, Result<Vec<ShellEvent>, Value>>) -> Chunks {
        let clock = Arc::clone(&self.clock);
        let mut sent = SentShells::default();
        batches
            .then(move |batch| {
                let subscriber = self.clone();
                async move { subscriber.shells(batch?).await }
            })
            .map(move |items| {
                let mut items: Vec<Value> = items?;
                items.retain(|item| sent.is_new(item, clock.now()));
                Ok(items)
            })
            .boxed()
    }

    /// `projectShellItems`.
    async fn shells(&self, events: Vec<ShellEvent>) -> Result<Vec<Value>, Value> {
        let events = ShellEvent::latest_of_each(events);
        let thread_ids: Vec<String> = (events.iter())
            .filter_map(|event| match event {
                ShellEvent::Thread { id, .. } => Some(id.clone()),
                ShellEvent::Project { .. } => None,
            })
            .collect();
        let mut batch = self.batch(thread_ids).await;
        let mut items = Vec::with_capacity(events.len());
        for event in events {
            items.push(match event {
                ShellEvent::Project {
                    id,
                    sequence,
                    deleted,
                } => {
                    let project = if deleted {
                        None
                    } else {
                        self.project(&id).await?
                    };
                    match project {
                        Some(project) => json!({
                            "kind": "project.updated", "sequence": sequence, "project": project,
                        }),
                        None => json!({
                            "kind": "project.removed", "sequence": sequence, "projectId": id,
                        }),
                    }
                }
                ShellEvent::Thread {
                    id,
                    sequence,
                    deleted,
                } => {
                    let shell = match &mut batch {
                        Some(shells) => shells.remove(&id),
                        None => {
                            let shell = self.threads.get_thread_shell(&id).await;
                            shell.map_err(|error| orchestrator_defect(&error))?
                        }
                    };
                    match shell.filter(|shell| shell["archivedAt"].is_null()) {
                        Some(shell) => json!({
                            "kind": "thread.updated",
                            "sequence": sequence,
                            "location": "active",
                            "thread": shell,
                        }),
                        None => {
                            let mut removed = json!({
                                "kind": "thread.removed",
                                "sequence": sequence,
                                "location": "active",
                                "threadId": id,
                            });
                            if deleted {
                                removed["deleted"] = json!(true);
                            }
                            removed
                        }
                    }
                }
            });
        }
        Ok(items)
    }

    /// The shells of several threads. `None` when they are to be read one by one, which also says
    /// which of them cannot be read.
    async fn batch(&self, thread_ids: Vec<String>) -> Option<HashMap<String, Value>> {
        if thread_ids.len() < 2 {
            return None;
        }
        let options = ShellRowOptions {
            thread_ids: Some(thread_ids),
            ..ShellRowOptions::default()
        };
        let mut snapshot = self.threads.get_shell_snapshot(&options).await.ok()?;
        let mut shells = HashMap::new();
        for key in ["threads", "archivedThreads"] {
            let Value::Array(threads) = snapshot[key].take() else {
                continue;
            };
            for shell in threads {
                shells.insert(shell["id"].as_str()?.to_owned(), shell);
            }
        }
        Some(shells)
    }

    async fn project(&self, id: &str) -> Result<Option<Value>, Value> {
        let project = self
            .sql
            .read(|connection| get_project_shell(connection, id));
        let mut project = project.await.map_err(|error| {
            json!({
                "name": "ProjectOperationError",
                "message": format!("Project operation 'read-project' failed for {id}."),
                "cause": project_defect(&error),
            })
        })?;
        if let Some(project) = &mut project {
            self.enrich(project);
        }
        Ok(project)
    }

    /// `enrichmentRefreshes`. However slow the client is, no project's identity is lost. Call it
    /// inside a tokio runtime.
    fn refreshes(self, changes: BoxStream<'static, ProjectIdentity>) -> Chunks {
        let resolved = changes.filter(|change| ready(change.resolved)).enumerate();
        let resolved = resolved.map(|(at, change)| {
            Ok(vec![json!({
                "sequence": at,
                "root": change.workspace_root,
                "identity": change.identity,
            })])
        });
        let root_of = |change: &Value| change["root"].as_str().unwrap_or_default().to_owned();
        let latest = latest_of_each(resolved.boxed(), root_of).flat_map(one_by_one);
        grouped(latest.boxed(), IDENTITIES_AT_ONCE, IDENTITY_WINDOW)
            .then(move |changes| {
                let subscriber = self.clone();
                async move {
                    let changes = changes.into_iter().collect::<Result<Vec<_>, _>>()?;
                    subscriber.refresh(changes).await
                }
            })
            .boxed()
    }

    async fn refresh(&self, changes: Vec<Value>) -> Result<Vec<Value>, Value> {
        let sequence = self.read(latest_application_sequence).await?;
        let projects = self
            .sql
            .read(|connection| list_project_shells(connection, None));
        let mut projects = projects.await.map_err(|error| project_defect(&error))?;
        let mut roots = Vec::new();
        for change in changes {
            for project in &mut projects {
                if project["workspaceRoot"] == change["root"] {
                    project["repositoryIdentity"] = change["identity"].clone();
                }
            }
            roots.extend(change["root"].as_str().map(str::to_owned));
        }
        let marked = marked_snapshot(sequence, &projects, roots);
        Ok(marked.into_iter().collect())
    }
}

impl OrchestrationRuntime {
    fn shell_subscriber(
        &self,
        input: ShellSubscription,
        projects: Arc<dyn ShellProjects>,
    ) -> Subscriber {
        Subscriber {
            threads: Arc::clone(&self.threads),
            events: self.stores.event_sink.events.clone(),
            sql: self.stores.sql.clone(),
            clock: Arc::clone(&self.stores.clock),
            projects,
            input: Arc::new(input),
        }
    }

    /// `answerShellSnapshot` of `orchestration-v2/http.ts`: what a client loads over HTTP, or
    /// `resumable` when it can go on from the rows of its `after_sequence`. Of `input` only that
    /// and what to omit count.
    pub async fn shell_snapshot(
        &self,
        input: ShellSubscription,
        projects: Arc<dyn ShellProjects>,
    ) -> Result<Value, Value> {
        let subscriber = self.shell_subscriber(input, projects);
        if let Some(after) = subscriber.input.after_sequence {
            let head = subscriber.read(latest_application_sequence).await?;
            if subscriber.can_resume(after, head).await? {
                return Ok(json!({ "resumable": true }));
            }
        }
        let loaded = subscriber.load().await?;
        let digest = identities_digest(&loaded.projects);
        let mut snapshot = loaded.into_snapshot();
        snapshot["projectIdentities"] = json!(digest);
        Ok(snapshot)
    }

    /// Call it inside a tokio runtime.
    pub fn subscribe_shell(
        &self,
        input: ShellSubscription,
        projects: Arc<dyn ShellProjects>,
    ) -> ThreadItems {
        // Before the first read, so that an identity found meanwhile is not lost.
        let changes = projects.changes();
        let subscriber = self.shell_subscriber(input, projects);
        let opened = stream::once(subscriber.open(changes)).flat_map(|opened| match opened {
            Ok(chunks) => chunks
                .map(|chunk| {
                    let message = "Failed while streaming the application shell";
                    chunk.map_err(|cause| failed(message, cause))
                })
                .boxed(),
            Err(cause) => {
                let message = "Failed to prepare the application shell stream";
                stream::iter([Err(failed(message, cause))]).boxed()
            }
        });
        let mut refreshes = UniqueRefreshes::default();
        let unique = opened.map(move |chunk| {
            let mut chunk: Vec<Value> = chunk?;
            chunk.retain(|item| refreshes.is_new(item));
            Ok(chunk)
        });
        let sent = unique.filter(|chunk| ready(!matches!(chunk, Ok(items) if items.is_empty())));
        until_error(sent.boxed())
    }
}
