#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/status.ts` lines 639–941 (part 3): the catalog
//! watch, and the skills and commands of an OpenCode 2 directory.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Map, Value, json};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinSet;

use super::check_open_code2::open_code2_provider_models;
use super::open_code_release::{
    ListOpenCode2ModelsFn, describe_skill, listed_fingerprint, settle_open_code2_catalog,
    settle_timeout_ms, slash_commands, sort_by_name,
};
use crate::provider_core::server_snapshot_probe::{Sleep, timeout_option};
use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;
use crate::provider_opencode::server_open_code2_catalog::OpenCode2Model;
use crate::provider_opencode::server_version_probe::resolve_provider_probe_timeout_ms;

type Catalog = Vec<OpenCode2Model>;

/// `readSettledOpenCode2Catalog`: `None` when the reads fail or never agree, so a partial catalog
/// never passes for a settled one.
pub async fn read_settled_open_code2_catalog(
    list: &ListOpenCode2ModelsFn,
    environment: &HashMap<String, String>,
    sleep: &Sleep,
) -> Option<Catalog> {
    timeout_option(
        sleep,
        settle_timeout_ms(environment),
        settle_open_code2_catalog(list, None, sleep),
    )
    .await?
    .ok()
}

/// The registry keeps this many per-directory snapshots; older directories need no watch.
const WATCHED_DIRECTORIES: usize = 16;
const REREAD_RETRIES: usize = 3;
const REREAD_RETRY_DELAY: Duration = Duration::from_secs(1);
const REREAD_TIMEOUT_MS: u64 = 30_000;
const REREAD_CONCURRENCY: usize = 4;
/// OpenCode announces one change as a burst of events.
const CHANGE_DEBOUNCE: Duration = Duration::from_millis(250);

struct WatchedCatalog {
    read: ListOpenCode2ModelsFn,
    previous: Mutex<Option<String>>,
}

impl WatchedCatalog {
    fn new(read: ListOpenCode2ModelsFn, previous: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            read,
            previous: Mutex::new(previous),
        })
    }

    fn previous(&self) -> Option<String> {
        lock(&self.previous).clone()
    }
}

#[derive(Default)]
struct Watched {
    machine: Option<Arc<WatchedCatalog>>,
    /// The most recently followed directory is last.
    directories: Vec<(String, Arc<WatchedCatalog>)>,
}

struct Following {
    server: String,
    watched: Mutex<Watched>,
}

struct WatchState {
    environment: HashMap<String, String>,
    sleep: Sleep,
    latest: watch::Sender<Option<Catalog>>,
    rescans: mpsc::UnboundedSender<String>,
    /// The TS sliding queue of one read request.
    reads: Notify,
    following: Mutex<Option<Arc<Following>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Connects to the server's event stream, which yields each event's `type`.
pub type SubscribeOpenCode2Events =
    BoxFuture<'static, Result<BoxStream<'static, String>, OpenCodeRuntimeError>>;

/// The `directory` of a followed read.
#[derive(Debug, Clone, PartialEq)]
pub struct FollowedDirectory {
    pub cwd: String,
    pub settled: Option<Catalog>,
}

/// `makeOpenCode2CatalogWatch`: OpenCode serves a startup snapshot until discovery ends and only
/// `model.updated` says when, so no wait proves a catalog complete. The watch re-reads after each
/// followed read and each change while the server's event stream lasts, borrowing nothing so a
/// managed server still idles out. Dropping it stops it and ends both of its streams.
pub struct OpenCode2CatalogWatch {
    state: Arc<WatchState>,
    watches: Mutex<JoinSet<()>>,
}

/// Also returns `rescans`: directories whose catalog no longer matches the one their scan was
/// given.
pub fn make_open_code2_catalog_watch(
    environment: HashMap<String, String>,
    sleep: Sleep,
) -> (OpenCode2CatalogWatch, mpsc::UnboundedReceiver<String>) {
    let (rescans, rescanned) = mpsc::unbounded_channel();
    let state = Arc::new(WatchState {
        environment,
        sleep,
        latest: watch::Sender::new(None),
        rescans,
        reads: Notify::new(),
        following: Mutex::default(),
    });
    let watches = Mutex::default();
    (OpenCode2CatalogWatch { state, watches }, rescanned)
}

impl OpenCode2CatalogWatch {
    /// `changes`: the newest machine catalog the watch read; `None` when the last check knows
    /// better.
    pub fn changes(&self) -> watch::Receiver<Option<Catalog>> {
        self.state.latest.subscribe()
    }

    /// Call beside each catalog read. `read` must not borrow the server. A `directory` read
    /// reports the catalog its scan settled on, if any, and is rescanned once that changes.
    pub fn follow(
        &self,
        server: &str,
        subscribe: SubscribeOpenCode2Events,
        read: ListOpenCode2ModelsFn,
        directory: Option<FollowedDirectory>,
    ) {
        let (following, started) = {
            let mut following = lock(&self.state.following);
            match &*following {
                Some(current) if current.server == server => (Arc::clone(current), false),
                _ => {
                    let next = Arc::new(Following {
                        server: server.to_owned(),
                        watched: Mutex::default(),
                    });
                    *following = Some(Arc::clone(&next));
                    (next, true)
                }
            }
        };
        lock(&following.watched).add(read, directory);
        self.state.reads.notify_one();
        if started {
            let mut watches = lock(&self.watches);
            while watches.try_join_next().is_some() {}
            watches.spawn(watch_server(Arc::clone(&self.state), following, subscribe));
        }
    }
}

impl Watched {
    fn add(&mut self, read: ListOpenCode2ModelsFn, directory: Option<FollowedDirectory>) {
        let Some(FollowedDirectory { cwd, settled }) = directory else {
            let previous = self.machine.as_ref().and_then(|machine| machine.previous());
            self.machine = Some(WatchedCatalog::new(read, previous));
            return;
        };
        let known = self.directories.iter().position(|(known, _)| *known == cwd);
        let known = known.map(|index| self.directories.remove(index).1);
        let previous = settled
            .as_deref()
            .and_then(listed_fingerprint)
            .or_else(|| known?.previous());
        self.directories
            .push((cwd, WatchedCatalog::new(read, previous)));
        let excess = self.directories.len().saturating_sub(WATCHED_DIRECTORIES);
        self.directories.drain(..excess);
    }
}

async fn watch_server(
    state: Arc<WatchState>,
    following: Arc<Following>,
    subscribe: SubscribeOpenCode2Events,
) {
    match subscribe.await {
        Ok(events) => {
            state.settle_machine(&following).await;
            state.follow_changes(&following, events).await;
        }
        // Unwatched, a catalog kept from an earlier server would override every later check.
        Err(_) => {
            state.latest.send_replace(None);
        }
    }
    let mut current = lock(&state.following);
    if current
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, &following))
    {
        *current = None;
    }
}

impl WatchState {
    /// Re-reads after each burst of changes and requests, until the server's events end.
    async fn follow_changes(&self, following: &Following, events: BoxStream<'static, String>) {
        let mut changes = events.filter(|kind| std::future::ready(kind == "model.updated"));
        let mut open = true;
        while open {
            tokio::select! {
                change = changes.next() => if change.is_none() { return },
                () = self.reads.notified() => {}
            }
            loop {
                tokio::select! {
                    biased;
                    change = changes.next() => if change.is_none() {
                        open = false;
                        break;
                    },
                    () = self.reads.notified() => {}
                    () = (self.sleep)(CHANGE_DEBOUNCE) => break,
                }
            }
            self.reread_all(following).await;
        }
    }

    async fn reread_all(&self, following: &Following) {
        let mut rereads: Vec<BoxFuture<'_, ()>> = Vec::new();
        {
            let watched = lock(&following.watched);
            if let Some(machine) = watched.machine.clone() {
                rereads.push(Box::pin(self.reread_machine(machine)));
            }
            for (cwd, directory) in watched.directories.iter().cloned() {
                rereads.push(Box::pin(async move {
                    let read = || (directory.read)();
                    let rescan = |_| {
                        let _ = self.rescans.send(cwd.clone());
                    };
                    self.reread(&directory, read, rescan).await;
                }));
            }
        }
        futures::stream::iter(rereads)
            .for_each_concurrent(REREAD_CONCURRENCY, |reread| reread)
            .await;
    }

    async fn reread_machine(&self, machine: Arc<WatchedCatalog>) {
        self.reread(
            &machine,
            || (machine.read)(),
            |catalog| self.publish(catalog),
        )
        .await;
    }

    /// `settleMachine`: a new server lists its startup snapshot first; nothing else reads it unless
    /// a check did.
    async fn settle_machine(&self, following: &Following) {
        let machine = lock(&following.watched).machine.clone();
        let Some(machine) = machine else {
            return;
        };
        let read = || async {
            let settled =
                read_settled_open_code2_catalog(&machine.read, &self.environment, &self.sleep);
            Ok(settled.await.unwrap_or_default())
        };
        self.reread(&machine, read, |catalog| self.publish(catalog))
            .await;
    }

    fn publish(&self, catalog: Catalog) {
        self.latest.send_replace(Some(catalog));
    }

    async fn reread<Read>(
        &self,
        watched: &WatchedCatalog,
        read: impl Fn() -> Read + Send,
        changed: impl Fn(Catalog) + Send,
    ) where
        Read: Future<Output = Result<Catalog, OpenCodeRuntimeError>> + Send,
    {
        let attempts = async {
            for attempt in 0..=REREAD_RETRIES {
                // A stopped server fails every read; that must not discard the catalog it had
                // listed.
                if let Ok(catalog) = read().await {
                    let fingerprint = listed_fingerprint(&catalog);
                    if fingerprint.is_some() && fingerprint != watched.previous() {
                        *lock(&watched.previous) = fingerprint;
                        changed(catalog);
                    }
                    return;
                }
                if attempt < REREAD_RETRIES {
                    (self.sleep)(REREAD_RETRY_DELAY).await;
                }
            }
        };
        // Nothing else bounds this read, and one that hangs would hold every later change.
        timeout_option(&self.sleep, REREAD_TIMEOUT_MS, attempts).await;
    }
}

/// `openCode2ReadyMessage`.
pub(super) fn open_code2_ready_message(version: &str, count: usize) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("OpenCode {version} lists {count} model{plural}.")
}

/// `withOpenCode2Catalog`: a catalog read after the check reports the same health the check would
/// have. `snapshot` is a `ServerProvider`.
pub fn with_open_code2_catalog(
    mut snapshot: Map<String, Value>,
    custom_models: &[Value],
    catalog: &[OpenCode2Model],
) -> Map<String, Value> {
    let field = |name: &str| snapshot.get(name).and_then(Value::as_str);
    let Some(version) = field("version") else {
        return snapshot;
    };
    if matches!(field("status"), Some("error" | "disabled")) {
        return snapshot;
    }
    let message = open_code2_ready_message(version, catalog.len());
    snapshot.insert("status".to_owned(), json!("ready"));
    if let Some(auth) = snapshot.get_mut("auth") {
        auth["status"] = json!("authenticated");
    }
    snapshot.insert("message".to_owned(), json!(message));
    snapshot.insert(
        "models".to_owned(),
        json!(open_code2_provider_models(custom_models, catalog)),
    );
    snapshot
}

/// A skill of an [`OpenCode2Workspace`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCode2WorkspaceSkill {
    pub id: String,
    pub name: String,
    pub path: String,
    pub description: Option<String>,
}

/// A command of an [`OpenCode2Workspace`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCode2WorkspaceCommand {
    pub name: String,
    pub description: Option<String>,
}

/// `OpenCode2Workspace`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpenCode2Workspace {
    pub skills: Vec<OpenCode2WorkspaceSkill>,
    pub commands: Vec<OpenCode2WorkspaceCommand>,
}

/// An event as `followOpenCode2Scans` reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCode2LocationEvent {
    pub kind: String,
    /// `location.directory`.
    pub directory: Option<String>,
}

/// `followOpenCode2Scans`: runs `on_scanned` for each location whose scan ends, which OpenCode
/// announces once, after loading the location, as `command.updated` plus `skill.updated`.
pub async fn follow_open_code2_scans<Scanned>(
    mut events: BoxStream<'_, OpenCode2LocationEvent>,
    on_scanned: impl Fn(String) -> Scanned,
) where
    Scanned: Future<Output = ()>,
{
    let mut pending: HashMap<String, HashSet<String>> = HashMap::new();
    while let Some(event) = events.next().await {
        let Some(directory) = event.directory else {
            continue;
        };
        if event.kind != "command.updated" && event.kind != "skill.updated" {
            continue;
        }
        let seen = pending.entry(directory.clone()).or_default();
        seen.insert(event.kind);
        if seen.len() == 2 {
            pending.remove(&directory);
            on_scanned(directory).await;
        }
    }
}

const SCAN_TIMEOUT_MS: u64 = 10_000;

/// `loadOpenCode2Workspace`: until its scan ends a location lists only built-ins, even once the
/// server lists it as loaded, and nothing but the scan's end tells the two apart. Unless the caller
/// saw that scan end, reads to boot the location, waits for its scan (`scanned` must listen before
/// `read`), and reads again.
pub async fn load_open_code2_workspace<Read, E>(
    read: impl Fn() -> Read,
    scanned: impl Future<Output = ()>,
    saw_scan: bool,
    environment: &HashMap<String, String>,
    sleep: &Sleep,
) -> Result<OpenCode2Workspace, E>
where
    Read: Future<Output = Result<OpenCode2Workspace, E>>,
{
    let first = read().await?;
    if saw_scan {
        return Ok(first);
    }
    let timeout_ms = resolve_provider_probe_timeout_ms("opencode", SCAN_TIMEOUT_MS, environment);
    timeout_option(sleep, timeout_ms, scanned).await;
    read().await
}

/// `openCode2SkillsToServerProviderSkills`.
pub fn open_code2_skills_to_server_provider_skills(
    skills: &[OpenCode2WorkspaceSkill],
) -> Vec<Value> {
    let mut rows: Vec<Value> = skills
        .iter()
        .map(|skill| {
            let mut row = json!({ "name": skill.id, "path": skill.path, "enabled": true });
            if skill.name != skill.id {
                row["displayName"] = json!(skill.name);
            }
            describe_skill(&mut row, skill.description.as_deref());
            row
        })
        .collect();
    sort_by_name(&mut rows);
    rows
}

/// `openCode2CommandsToServerProviderSlashCommands`.
pub fn open_code2_commands_to_server_provider_slash_commands(
    commands: &[OpenCode2WorkspaceCommand],
) -> Vec<Value> {
    slash_commands(
        commands
            .iter()
            .map(|command| (command.name.as_str(), command.description.as_deref(), None)),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::channel::mpsc as events_channel;
    use pretty_assertions::assert_eq;
    use tokio::sync::oneshot;

    use super::super::open_code_release::make_open_code2_model_loader;
    use super::super::open_code_release::tests::{TestClock, model as named_model, settle};
    use super::*;
    use crate::provider_core::server_snapshot_probe::compact_slash_command;

    fn model(id: &str) -> OpenCode2Model {
        named_model("github-copilot", id, id, &[])
    }

    fn second(count: u64) -> Duration {
        Duration::from_secs(count)
    }

    type Listed = Arc<Mutex<Result<Catalog, OpenCodeRuntimeError>>>;

    /// A catalog the test changes, and a read of it.
    fn listed(catalog: &Catalog) -> (Listed, ListOpenCode2ModelsFn) {
        let listed: Listed = Arc::new(Mutex::new(Ok(catalog.clone())));
        let read = Arc::clone(&listed);
        let read: ListOpenCode2ModelsFn = Arc::new(move || {
            let read = lock(&read).clone();
            Box::pin(async move { read })
        });
        (listed, read)
    }

    type Events = events_channel::UnboundedSender<String>;

    fn event_stream() -> (Events, SubscribeOpenCode2Events) {
        let (events, stream) = events_channel::unbounded();
        (events, Box::pin(async move { Ok(stream.boxed()) }))
    }

    fn never_events() -> SubscribeOpenCode2Events {
        Box::pin(async { Ok(futures::stream::pending().boxed()) })
    }

    fn offer(events: &Events, kind: &str) {
        events.unbounded_send(kind.to_owned()).unwrap();
    }

    struct Harness {
        clock: TestClock,
        watch: Arc<OpenCode2CatalogWatch>,
        seen: Arc<Mutex<Vec<Option<Catalog>>>>,
        rescans: Arc<Mutex<Vec<String>>>,
    }

    fn harness() -> Harness {
        let clock = TestClock::default();
        let (watch, mut rescanned) = make_open_code2_catalog_watch(HashMap::new(), clock.sleep());
        let seen = Arc::<Mutex<Vec<Option<Catalog>>>>::default();
        let rescans = Arc::<Mutex<Vec<String>>>::default();
        let (mut changes, record) = (watch.changes(), Arc::clone(&seen));
        tokio::spawn(async move {
            loop {
                let catalog = changes.borrow_and_update().clone();
                lock(&record).push(catalog);
                if changes.changed().await.is_err() {
                    return;
                }
            }
        });
        let record = Arc::clone(&rescans);
        tokio::spawn(async move {
            while let Some(cwd) = rescanned.recv().await {
                lock(&record).push(cwd);
            }
        });
        Harness {
            clock,
            watch: Arc::new(watch),
            seen,
            rescans,
        }
    }

    impl Harness {
        fn last_seen(&self) -> Option<Catalog> {
            lock(&self.seen).last().unwrap().clone()
        }

        fn rescanned(&self) -> Vec<String> {
            lock(&self.rescans).clone()
        }
    }

    // status.test.ts:1314
    #[tokio::test]
    async fn publishes_the_catalog_open_code_lists_after_its_startup_snapshot_had_settled() {
        let harness = harness();
        let (startup, live) = (vec![model("startup-only")], vec![model("live-only")]);
        let (listed, read) = listed(&startup);
        let (events, stream) = event_stream();
        let subscribe = Mutex::new(Some(stream));
        let watch = Arc::clone(&harness.watch);
        let list: ListOpenCode2ModelsFn = Arc::new(move || {
            let subscribe = lock(&subscribe).take().unwrap_or_else(never_events);
            watch.follow("server", subscribe, Arc::clone(&read), None);
            read()
        });
        let loader = make_open_code2_model_loader(list, HashMap::new(), harness.clock.sleep());
        let check = tokio::spawn(async move { loader.load().await });
        harness.clock.adjust(second(1)).await;
        assert!(check.is_finished());
        assert_eq!(check.await.unwrap(), Ok(startup.clone()));

        // Discovery ends long after two reads agreed, and only the event says so.
        harness.clock.adjust(second(6)).await;
        *lock(&listed) = Ok(live.clone());
        offer(&events, "session.updated");
        harness.clock.adjust(second(1)).await;
        assert_eq!(harness.last_seen(), Some(startup));
        offer(&events, "model.updated");
        harness.clock.adjust(second(1)).await;
        assert_eq!(harness.last_seen(), Some(live));
    }

    // status.test.ts:1347
    #[tokio::test]
    async fn lists_a_newly_followed_servers_catalog_once_its_startup_snapshot_has_passed() {
        let harness = harness();
        let live = vec![model("live-only")];
        let listings = Mutex::new(vec![vec![model("startup-only")], Vec::new(), Vec::new()]);
        let listed = live.clone();
        let read: ListOpenCode2ModelsFn = Arc::new(move || {
            let next = lock(&listings).pop().unwrap_or_else(|| listed.clone());
            Box::pin(async move { Ok(next) })
        });
        harness.watch.follow("server", never_events(), read, None);
        harness.clock.adjust(second(3)).await;
        assert_eq!(*lock(&harness.seen), [None, Some(live)]);
    }

    // status.test.ts:1365
    #[tokio::test]
    async fn keeps_the_last_listed_catalog_once_its_server_has_stopped() {
        let harness = harness();
        let live = vec![model("live-only")];
        let (listed, read) = listed(&live);
        let (events, stream) = event_stream();
        harness
            .watch
            .follow("server", stream, Arc::clone(&read), None);
        harness.clock.adjust(second(1)).await;
        assert_eq!(harness.last_seen(), Some(live.clone()));

        *lock(&listed) = Err(OpenCodeRuntimeError::new("model.list", "stopped"));
        offer(&events, "model.updated");
        drop(events);
        harness.clock.adjust(second(10)).await;
        assert_eq!(harness.last_seen(), Some(live));

        // The next check's read follows the restarted server instead of the ended stream.
        let next = vec![model("after-restart")];
        *lock(&listed) = Ok(next.clone());
        let (_restarted, stream) = event_stream();
        harness.watch.follow("server", stream, read, None);
        harness.clock.adjust(second(1)).await;
        assert_eq!(harness.last_seen(), Some(next));
    }

    // status.test.ts:1410
    #[tokio::test]
    async fn rescans_a_directory_whose_catalog_changes_after_its_scan_settled() {
        let harness = harness();
        let (startup, live) = (vec![model("startup-only")], vec![model("live-only")]);
        let (listed, read) = listed(&startup);
        let (events, stream) = event_stream();
        let directory = |cwd: &str, settled: Option<&Catalog>| {
            Some(FollowedDirectory {
                cwd: cwd.to_owned(),
                settled: settled.cloned(),
            })
        };
        let follow = |subscribe, directory| {
            harness
                .watch
                .follow("server", subscribe, Arc::clone(&read), directory);
        };
        follow(stream, directory("/project", Some(&startup)));
        // A scan that never settled keeps what the watch last read, so it cannot rescan forever.
        follow(never_events(), directory("/unsettled", None));
        harness.clock.adjust(second(1)).await;
        assert_eq!(harness.rescanned(), ["/unsettled"]);
        follow(never_events(), directory("/unsettled", None));
        harness.clock.adjust(second(1)).await;
        assert_eq!(harness.rescanned(), ["/unsettled"]);

        *lock(&listed) = Ok(live.clone());
        offer(&events, "model.updated");
        harness.clock.adjust(second(1)).await;
        assert_eq!(
            harness.rescanned(),
            ["/unsettled", "/project", "/unsettled"]
        );

        // The rescan settles on the live catalog, and its own follow asks for nothing more.
        follow(never_events(), directory("/project", Some(&live)));
        harness.clock.adjust(second(1)).await;
        assert_eq!(
            harness.rescanned(),
            ["/unsettled", "/project", "/unsettled"]
        );
    }

    // status.test.ts:1444
    #[tokio::test]
    async fn reads_later_changes_after_a_catalog_read_that_never_answered() {
        let harness = harness();
        let live = vec![model("live-only")];
        let answering = Arc::new(Mutex::new(false));
        let (answers, listed) = (Arc::clone(&answering), live.clone());
        let read: ListOpenCode2ModelsFn = Arc::new(move || {
            if *lock(&answers) {
                Box::pin(std::future::ready(Ok(listed.clone())))
            } else {
                Box::pin(std::future::pending())
            }
        });
        let (events, stream) = event_stream();
        harness.watch.follow("server", stream, read, None);
        // The new server's settle gives up after 5 seconds, then the queued re-read hangs for 30.
        harness.clock.adjust(second(36)).await;
        *lock(&answering) = true;
        offer(&events, "model.updated");
        harness.clock.adjust(second(1)).await;
        assert_eq!(harness.last_seen(), Some(live));
    }

    #[tokio::test]
    async fn an_unwatched_server_drops_the_catalog_and_old_directories_are_forgotten() {
        let harness = harness();
        let live = vec![model("live-only")];
        let (_, read) = listed(&live);
        harness
            .watch
            .follow("one", never_events(), Arc::clone(&read), None);
        harness.clock.adjust(second(1)).await;
        assert_eq!(harness.last_seen(), Some(live));
        let refused = Box::pin(async { Err(OpenCodeRuntimeError::new("event", "refused")) });
        harness
            .watch
            .follow("two", refused, Arc::clone(&read), None);
        settle().await;
        assert_eq!(harness.last_seen(), None);

        let mut watched = Watched::default();
        for index in 0..=WATCHED_DIRECTORIES {
            let cwd = format!("/{index}");
            let settled = None;
            watched.add(Arc::clone(&read), Some(FollowedDirectory { cwd, settled }));
        }
        assert_eq!(watched.directories.len(), WATCHED_DIRECTORIES);
        assert_eq!(watched.directories[0].0, "/1");
    }

    fn command(name: &str, description: &str) -> OpenCode2WorkspaceCommand {
        OpenCode2WorkspaceCommand {
            name: name.to_owned(),
            description: Some(description.to_owned()),
        }
    }

    fn skill(id: &str, name: &str, path: &str, description: &str) -> OpenCode2WorkspaceSkill {
        OpenCode2WorkspaceSkill {
            id: id.to_owned(),
            name: name.to_owned(),
            path: path.to_owned(),
            description: (!description.is_empty()).then(|| description.to_owned()),
        }
    }

    fn builtins() -> OpenCode2Workspace {
        OpenCode2Workspace {
            commands: vec![
                command("init", "guided AGENTS.md setup"),
                command(
                    "review",
                    "review changes [commit|branch|pr], defaults to uncommitted",
                ),
            ],
            skills: vec![
                skill("opencode", "OpenCode", "/builtin/opencode.md", ""),
                skill("report", "Report", "/builtin/report.md", ""),
            ],
        }
    }

    fn scanned() -> OpenCode2Workspace {
        let mut workspace = builtins();
        workspace
            .commands
            .push(command("hello", "Say hello to the workspace"));
        workspace.skills.push(skill(
            "greet",
            "greet",
            "/work/.opencode/skills/greet/SKILL.md",
            "Greets the user with the secret word MANGO.",
        ));
        workspace
    }

    // status.test.ts:1256
    #[tokio::test]
    async fn waits_for_the_scan_of_a_directory_that_lists_built_ins_before_t3_saw_its_scan_end() {
        let clock = TestClock::default();
        let reads = Arc::new(Mutex::new(vec![scanned(), builtins()]));
        let (scan_ended, scan) = oneshot::channel::<()>();
        let (remaining, sleep) = (Arc::clone(&reads), clock.sleep());
        let load = tokio::spawn(async move {
            let read = || std::future::ready(lock(&remaining).pop().ok_or("no more reads"));
            let ended = async {
                let _ = scan.await;
            };
            load_open_code2_workspace(read, ended, false, &HashMap::new(), &sleep).await
        });
        settle().await;
        assert_eq!(lock(&reads).len(), 1);
        scan_ended.send(()).unwrap();
        assert_eq!(load.await.unwrap(), Ok(scanned()));
    }

    // status.test.ts:1277
    #[tokio::test]
    async fn reads_a_directory_whose_scan_t3_saw_end_once_without_waiting() {
        let calls = Mutex::new(Vec::new());
        let read = || {
            lock(&calls).push("read");
            std::future::ready(Ok::<_, ()>(scanned()))
        };
        let ended = async { lock(&calls).push("scanned") };
        let sleep = TestClock::default().sleep();
        let workspace = load_open_code2_workspace(read, ended, true, &HashMap::new(), &sleep).await;
        assert_eq!(workspace, Ok(scanned()));
        assert_eq!(*lock(&calls), ["read"]);
    }

    #[tokio::test]
    async fn a_scan_ends_once_both_of_its_events_came() {
        let event = |kind: &str, directory: Option<&str>| OpenCode2LocationEvent {
            kind: kind.to_owned(),
            directory: directory.map(str::to_owned),
        };
        let events = [
            event("command.updated", Some("/a")),
            event("command.updated", Some("/a")),
            event("skill.updated", None),
            event("model.updated", Some("/a")),
            event("skill.updated", Some("/b")),
            event("skill.updated", Some("/a")),
            event("skill.updated", Some("/a")),
            event("command.updated", Some("/b")),
        ];
        let ended = Mutex::new(Vec::new());
        follow_open_code2_scans(futures::stream::iter(events).boxed(), |directory| {
            lock(&ended).push(directory);
            std::future::ready(())
        })
        .await;
        assert_eq!(*lock(&ended), ["/a", "/b"]);
    }

    #[test]
    fn lists_a_workspaces_skills_and_commands() {
        let workspace = scanned();
        assert_eq!(
            open_code2_skills_to_server_provider_skills(&workspace.skills)[..2],
            [
                json!({
                    "name": "greet",
                    "path": "/work/.opencode/skills/greet/SKILL.md",
                    "enabled": true,
                    "description": "Greets the user with the secret word MANGO.",
                    "shortDescription": "Greets the user with the secret word MANGO.",
                }),
                json!({
                    "name": "opencode",
                    "path": "/builtin/opencode.md",
                    "enabled": true,
                    "displayName": "OpenCode",
                }),
            ]
        );
        let commands = open_code2_commands_to_server_provider_slash_commands(&workspace.commands);
        assert_eq!(commands[0], compact_slash_command());
        assert_eq!(
            commands[3],
            json!({ "name": "hello", "description": "Say hello to the workspace" })
        );
    }

    #[test]
    fn a_later_catalog_makes_a_checked_snapshot_ready() {
        let snapshot = |status: &str, version: Value| {
            let snapshot = json!({
                "status": status,
                "version": version,
                "auth": { "status": "unknown", "type": "opencode" },
                "message": "before",
                "models": [],
            });
            snapshot.as_object().unwrap().clone()
        };
        let catalog = [model("live-only")];
        let ready = with_open_code2_catalog(snapshot("warning", json!("2.0.18")), &[], &catalog);
        assert_eq!(ready["status"], "ready");
        assert_eq!(
            ready["auth"],
            json!({ "status": "authenticated", "type": "opencode" })
        );
        assert_eq!(ready["message"], "OpenCode 2.0.18 lists 1 model.");
        assert_eq!(ready["models"][0]["slug"], "github-copilot/live-only");
        for unchanged in [
            snapshot("warning", Value::Null),
            snapshot("error", json!("2.0.18")),
            snapshot("disabled", json!("2.0.18")),
        ] {
            assert_eq!(
                with_open_code2_catalog(unchanged.clone(), &[], &catalog),
                unchanged
            );
        }
    }
}
