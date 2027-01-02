//! `subscribeServerConfig` (apps/server/src/ws.ts): the config, then each change of it. Node tells
//! of the providers it runs (the `serverConfig` feed of OrtresdHostFeeds.ts); the rest is followed
//! here. Nothing is written.
//!
//! A client may read slowly or not at all, so no change waits in a queue: each kind of event has
//! one slot, which holds the newest.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::{self, BoxStream};
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::environment_theme::read_published_themes;
use crate::methods::{hand_back, require_scope};
use crate::orchestrator_host_ports::host_events;
use crate::server_config_parts::{LATE_DISCOVERY_TIMEOUT, ServerParts, read_interfaces};
use crate::server_get_config::{Caller, keybindings, load, parts, settings};
use crate::watch_directory_replacements::{AbortOnDrop, watch_directory_contents};

pub const SUBSCRIBE_SERVER_CONFIG: &str = "subscribeServerConfig";
/// How long Node has to say it follows, before it gets the whole request.
const READY_TIMEOUT: Duration = Duration::from_secs(10);
/// `PROVIDER_STATUS_DEBOUNCE_MS`.
const PROVIDER_STATUS_DEBOUNCE: Duration = Duration::from_millis(200);

/// `ServerConfigSubscribeInput`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    usage_limits_command: bool,
    workspace_snapshots_on_demand: bool,
    provider_catalogs_on_demand: bool,
    provider_catalog_digests: bool,
    provider_status_deltas: bool,
    environment_themes: bool,
    usage_limit_sources: bool,
}

impl Options {
    /// `None` for an input Node's schema would refuse, which Node answers.
    pub fn read(payload: &Value) -> Option<Self> {
        let object = payload.as_object()?;
        let flag = |key: &str| match object.get(key) {
            None => Some(false),
            Some(value) => value.as_bool(),
        };
        Some(Self {
            usage_limits_command: flag("usageLimitsCommand")?,
            workspace_snapshots_on_demand: flag("workspaceSnapshotsOnDemand")?,
            provider_catalogs_on_demand: flag("providerCatalogsOnDemand")?,
            provider_catalog_digests: flag("providerCatalogDigests")?,
            provider_status_deltas: flag("providerStatusDeltas")?,
            environment_themes: flag("environmentThemes")?,
            usage_limit_sources: flag("usageLimitSources")?,
        })
    }

    /// What the providers Node sends must be cut to.
    fn feed(self) -> Value {
        json!({
            "topic": "serverConfig",
            "options": {
                "usageLimitsCommand": self.usage_limits_command,
                "workspaceSnapshotsOnDemand": self.workspace_snapshots_on_demand,
                "providerCatalogsOnDemand": self.provider_catalogs_on_demand,
                "providerCatalogDigests": self.provider_catalog_digests,
            },
        })
    }
}

#[derive(Debug)]
enum Change {
    /// `{ keybindings, issues }`.
    Keybindings(Value),
    HostLoad(Value),
    Settings(Value),
    Themes(Value),
    Providers(Value),
    InferenceServers(Value),
    UsageLimitSources(Value),
    /// The `editorConfig` a slow look for editors found.
    Editors(Value),
    RemoteOpenTargets(Value),
    DirectEndpoints(Value),
    /// A source that the client cannot do without is gone, so it has to subscribe again.
    Lost,
}

const EDITOR_KEYS: [&str; 3] = [
    "availableEditors",
    "shellRevealInFileManager",
    "shellRevealInFileManagerKind",
];

/// `serverProviderDeltas` (packages/contracts/src/server.ts).
fn provider_deltas(previous: &[Value], next: &[Value]) -> Vec<Value> {
    next.iter()
        .map(|provider| {
            let mut delta = provider.clone();
            let base = previous
                .iter()
                .find(|held| held["instanceId"] == provider["instanceId"]);
            if let (Some(base), Some(delta)) = (base, delta.as_object_mut()) {
                for list in ["models", "slashCommands", "skills"] {
                    if delta.get(list) == base.get(list) {
                        delta.shift_remove(list);
                    }
                }
            }
            delta
        })
        .collect()
}

fn event(kind: &str, payload: Value) -> Value {
    json!({ "version": 1, "type": kind, "payload": payload })
}

/// What the client has been sent and what it has still to read.
struct Outbox {
    /// The config as this client knows it once it has read all that waits.
    config: Value,
    deltas: bool,
    /// The providers the client holds, which the next deltas are taken from.
    sent: Vec<Value>,
    /// The newest providers and model servers, before they have been quiet long enough.
    providers: Value,
    inference_servers: Value,
    themes: Option<Value>,
    snapshot_waits: bool,
    keybindings_wait: bool,
    host_load_wait: bool,
    statuses_wait: bool,
    settings_wait: bool,
    themes_wait: bool,
    sources_wait: Option<Value>,
    lost: bool,
}

impl Outbox {
    fn new(config: Value, deltas: bool) -> Self {
        Self {
            sent: config["providers"].as_array().cloned().unwrap_or_default(),
            providers: config["providers"].clone(),
            inference_servers: config["inferenceServers"].clone(),
            config,
            deltas,
            themes: None,
            snapshot_waits: false,
            keybindings_wait: false,
            host_load_wait: false,
            statuses_wait: false,
            settings_wait: false,
            themes_wait: false,
            sources_wait: None,
            lost: false,
        }
    }

    /// Whether the providers or model servers changed, which `settle_statuses` reports once they
    /// are quiet.
    fn apply(&mut self, change: Change) -> bool {
        match change {
            Change::Keybindings(state) => {
                for key in ["keybindings", "issues"] {
                    if self.config[key] != state[key] {
                        self.config[key] = state[key].clone();
                        self.keybindings_wait = true;
                    }
                }
            }
            Change::HostLoad(load) => {
                if self.config["hostLoad"] != load {
                    self.config["hostLoad"] = load;
                    self.host_load_wait = true;
                }
            }
            Change::Settings(settings) => {
                if self.config["settings"] != settings {
                    self.config["settings"] = settings;
                    self.settings_wait = true;
                }
            }
            Change::Themes(themes) => {
                if self.themes.as_ref() != Some(&themes) {
                    self.themes = Some(themes);
                    self.themes_wait = true;
                }
            }
            Change::Providers(providers) => {
                let changed = self.providers != providers;
                self.providers = providers;
                return changed;
            }
            Change::InferenceServers(servers) => {
                let changed = self.inference_servers != servers;
                self.inference_servers = servers;
                return changed;
            }
            Change::UsageLimitSources(sources) => self.sources_wait = Some(sources),
            Change::Editors(editors) => {
                let differs = ["availableEditors", "shellRevealInFileManagerKind"]
                    .iter()
                    .any(|key| self.config.get(key) != editors.get(key));
                if let (true, Some(config)) = (differs, self.config.as_object_mut()) {
                    for key in EDITOR_KEYS {
                        config.shift_remove(key);
                        if let Some(value) = editors.get(key) {
                            config.insert(key.to_owned(), value.clone());
                        }
                    }
                    self.snapshot_waits = true;
                }
            }
            Change::RemoteOpenTargets(found) => self.discovered("remoteOpenTargets", found),
            Change::DirectEndpoints(found) => self.discovered("directEndpoints", found),
            Change::Lost => self.lost = true,
        }
        false
    }

    fn discovered(&mut self, key: &str, found: Value) {
        if self.config[key] != found {
            self.config[key] = found;
            self.snapshot_waits = true;
        }
    }

    fn settle_statuses(&mut self) {
        if self.config["providers"] == self.providers
            && self.config["inferenceServers"] == self.inference_servers
        {
            return;
        }
        self.config["providers"] = self.providers.clone();
        self.config["inferenceServers"] = self.inference_servers.clone();
        self.statuses_wait = true;
    }

    fn take(&mut self) -> Vec<Value> {
        let mut events = Vec::new();
        let providers = |config: &Value| config["providers"].as_array().cloned();
        if std::mem::take(&mut self.snapshot_waits) {
            events.push(json!({ "version": 1, "type": "snapshot", "config": self.config }));
            self.sent = providers(&self.config).unwrap_or_default();
            self.statuses_wait = false;
        }
        if std::mem::take(&mut self.keybindings_wait) {
            let payload = json!({
                "keybindings": self.config["keybindings"],
                "issues": self.config["issues"],
            });
            events.push(event("keybindingsUpdated", payload));
        }
        if std::mem::take(&mut self.statuses_wait) {
            let next = providers(&self.config).unwrap_or_default();
            events.push(if self.deltas {
                let deltas = provider_deltas(&self.sent, &next);
                event("providerStatusDeltas", json!({ "providers": deltas }))
            } else {
                let payload = json!({
                    "providers": next,
                    "inferenceServers": self.config["inferenceServers"],
                });
                event("providerStatuses", payload)
            });
            self.sent = next;
        }
        if std::mem::take(&mut self.host_load_wait) {
            let payload = json!({ "hostLoad": self.config["hostLoad"] });
            events.push(event("hostLoadUpdated", payload));
        }
        if std::mem::take(&mut self.settings_wait) {
            let payload = json!({ "settings": self.config["settings"] });
            events.push(event("settingsUpdated", payload));
        }
        if std::mem::take(&mut self.themes_wait) {
            let payload = json!({ "themes": self.themes });
            events.push(event("environmentThemesUpdated", payload));
        }
        if let Some(sources) = self.sources_wait.take() {
            let payload = json!({ "sources": sources });
            events.push(event("usageLimitSourcesUpdated", payload));
        }
        events
    }
}

struct Shared {
    outbox: Mutex<Outbox>,
    ready: Notify,
}

impl Shared {
    fn outbox(&self) -> MutexGuard<'_, Outbox> {
        self.outbox.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Reads every change as it comes, whether or not the client is reading.
async fn collect(mut changes: BoxStream<'static, Change>, shared: Arc<Shared>) {
    let mut quiet_at = None;
    loop {
        let quiet = async {
            match quiet_at {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            change = changes.next() => {
                let Some(change) = change else { break };
                if shared.outbox().apply(change) {
                    quiet_at = Some(Instant::now() + PROVIDER_STATUS_DEBOUNCE);
                }
            }
            () = quiet => {
                quiet_at = None;
                shared.outbox().settle_statuses();
            }
        }
        shared.ready.notify_one();
    }
}

/// The snapshot, then what `changes` bring.
fn events(config: Value, deltas: bool, changes: BoxStream<'static, Change>) -> ChunkStream {
    let snapshot = json!({ "version": 1, "type": "snapshot", "config": config });
    let shared = Arc::new(Shared {
        outbox: Mutex::new(Outbox::new(config, deltas)),
        ready: Notify::new(),
    });
    // Dropped with the stream, which ends the feed and the watches.
    let collecting = AbortOnDrop(tokio::spawn(collect(changes, Arc::clone(&shared))));
    let later = stream::unfold(Some((shared, collecting)), |state| async move {
        let (shared, collecting) = state?;
        loop {
            let (events, lost) = {
                let mut outbox = shared.outbox();
                (outbox.take(), outbox.lost)
            };
            if !events.is_empty() {
                return Some((Ok(events), Some((shared, collecting))));
            }
            if lost {
                let message = "The server config can no longer be followed";
                return Some((Err(Failure::Die(json!(message))), None));
            }
            shared.ready.notified().await;
        }
    });
    stream::iter([Ok(vec![snapshot])]).chain(later).boxed()
}

/// The feeds of a server without Node, where the owner in this process knows of a change later than
/// the file at `path` shows it. Each begins with an event, for a change made before it was followed.
pub const KEYBINDINGS_CHANGES: &str = "ownKeybindings";
pub const SETTINGS_CHANGES: &str = "ownSettings";

/// An event for each write of the file at `path`. The watch is registered before this returns.
fn changes_of(caller: &Caller, own_topic: &str) -> BoxStream<'static, ()> {
    host_events::follow(&caller.node, json!({ "topic": own_topic }))
        .map(drop)
        .boxed()
}

/// The published themes now and after each change of their folder.
fn theme_changes(directory: PathBuf) -> BoxStream<'static, Change> {
    watch_directory_contents(&directory)
        .filter_map(move |event| {
            let directory = directory.to_string_lossy().into_owned();
            async move {
                event.ok()?;
                let read = move || read_published_themes(&directory, &mut || {});
                let themes = tokio::task::spawn_blocking(read).await.ok()?;
                Some(Change::Themes(serde_json::to_value(themes).ok()?))
            }
        })
        .boxed()
}

fn once<F>(change: F) -> BoxStream<'static, Change>
where
    F: Future<Output = Option<Change>> + Send + 'static,
{
    stream::once(change).filter_map(std::future::ready).boxed()
}

fn inference_changes() -> BoxStream<'static, Change> {
    let started = async {
        let engines = crate::inference::inference_host::INFERENCE.get()?;
        let services = engines.when_started().await?;
        Some(services.registry.stream_changes())
    };
    stream::once(started)
        .filter_map(std::future::ready)
        .flatten()
        .map(|servers| Change::InferenceServers(Value::Array(servers)))
        .boxed()
}

fn usage_limit_changes() -> BoxStream<'static, Change> {
    let started = async {
        let host = crate::usage::usage_limit_sources_host::USAGE_LIMIT_SOURCES.get()?;
        Some(host.when_started().await?.stream_changes())
    };
    stream::once(started)
        .filter_map(std::future::ready)
        .flatten()
        .map(|sources| Change::UsageLimitSources(Value::Array(sources)))
        .boxed()
}

fn host_load_changes() -> BoxStream<'static, Change> {
    crate::resource_monitor::host_load::start();
    let changes = crate::resource_monitor::host_load::subscribe();
    stream::unfold(changes, |mut changes| async move {
        changes.changed().await.ok()?;
        let load = changes.borrow_and_update().clone();
        Some((Change::HostLoad(load), changes))
    })
    .boxed()
}

async fn open(caller: Arc<Caller>, options: Options) -> Result<ChunkStream, Failure> {
    let parts = parts().await.ok_or_else(hand_back)?;
    crate::resource_monitor::host_load::start();
    let mut feed = host_events::follow(&caller.node, options.feed());
    let first = tokio::time::timeout(READY_TIMEOUT, feed.next()).await;
    let mut first = first.ok().flatten().ok_or_else(hand_back)?;
    let interfaces = read_interfaces(&first["networkInterfaces"]).ok_or_else(hand_back)?;
    parts.set_interfaces(interfaces);
    let providers = first["providers"].take();
    if !providers.is_array() {
        return Err(hand_back());
    }

    // Watched before the config is read, so no change falls between the two.
    let (reader, of_parts) = (Arc::clone(&caller), Arc::clone(&parts));
    let keybindings = changes_of(&caller, KEYBINDINGS_CHANGES)
        .filter_map(move |()| {
            let (reader, parts) = (Arc::clone(&reader), Arc::clone(&of_parts));
            async move {
                let read = keybindings(&reader, &parts).await;
                read.ok().map(Change::Keybindings)
            }
        })
        .boxed();
    let reader = Arc::clone(&caller);
    let settings_changes = changes_of(&caller, SETTINGS_CHANGES)
        .then(move |()| {
            let reader = Arc::clone(&reader);
            async move { (settings(&reader).await).map_or_else(|_| Change::Lost, Change::Settings) }
        })
        .boxed();
    let themes = options
        .environment_themes
        .then(|| theme_changes(parts.state_file("themes")));

    let mut config = load(&caller, &parts, true).await?;
    config["providers"] = providers;
    if let Some(stall) = first.get_mut("lastEventLoopStall") {
        config["lastEventLoopStall"] = stall.take();
    }

    let feed = feed
        .map(|mut told| Change::Providers(told["providers"].take()))
        .chain(stream::iter([Change::Lost]));
    let for_targets = Arc::clone(&parts);
    let mut sources = vec![
        feed.boxed(),
        keybindings,
        settings_changes,
        host_load_changes(),
        inference_changes(),
        once(async {
            let editors = ServerParts::editor_config(LATE_DISCOVERY_TIMEOUT).await?;
            Some(Change::Editors(editors))
        }),
        once(async move {
            let targets = for_targets.remote_open_targets(LATE_DISCOVERY_TIMEOUT);
            Some(Change::RemoteOpenTargets(targets.await))
        }),
        once(async move {
            let endpoints = parts.direct_endpoints(false, LATE_DISCOVERY_TIMEOUT);
            Some(Change::DirectEndpoints(endpoints.await))
        }),
    ];
    sources.extend(themes);
    if options.usage_limit_sources {
        sources.push(usage_limit_changes());
    }
    let changes = stream::select_all(sources).boxed();
    Ok(events(config, options.provider_status_deltas, changes))
}

pub fn routes(router: Router, scopes: &Arc<Vec<String>>, caller: Arc<Caller>) -> Router {
    let scopes = Arc::clone(scopes);
    router.stream(SUBSCRIBE_SERVER_CONFIG, move |payload, _| {
        if let Err(failure) = require_scope(&scopes, "orchestration:read") {
            return stream::once(async { Err(failure) }).boxed();
        }
        let Some(options) = Options::read(&payload) else {
            return stream::once(async { Err(hand_back()) }).boxed();
        };
        let opened = stream::once(open(Arc::clone(&caller), options));
        opened
            .flat_map(|opened| match opened {
                Ok(events) => events,
                Err(failure) => stream::once(async { Err(failure) }).boxed(),
            })
            .boxed()
    })
}

#[cfg(test)]
#[path = "subscribe_server_config_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
