//! `subscribeServerConfig` (apps/server/src/ws.ts). ortresd reads the config as `server.getConfig`
//! does, follows the usage limits and model servers it owns, and composes, compares and holds back
//! the provider updates. Node tells what only it sees (OrtresdServerConfigFeed.ts).

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use futures::future::{BoxFuture, RemoteHandle};
use futures::stream::{self, BoxStream, FuturesUnordered};
use futures::{FutureExt as _, StreamExt as _};
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router, StreamWindow};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::inference::inference_host::INFERENCE;
use crate::methods::{hand_back, require_scope};
use crate::orchestrator_host_ports::host_events;
use crate::output_protocol;
use crate::server_config_parts::{ServerParts, read_interfaces};
use crate::server_get_config::{Caller, load, parts};
use crate::server_providers::{Composition, ProviderList, command_coverage, compose, deltas};
use crate::usage::usage_limit_sources_host;

pub const SUBSCRIBE_SERVER_CONFIG: &str = "subscribeServerConfig";
/// How long Node has to tell what it knows, before it gets the whole request.
const READY_TIMEOUT: Duration = Duration::from_secs(10);
/// `PROVIDER_STATUS_DEBOUNCE_MS`.
const DEBOUNCE: Duration = Duration::from_millis(200);
const EDITOR_FIELDS: [&str; 3] = [
    "availableEditors",
    "shellRevealInFileManager",
    "shellRevealInFileManagerKind",
];

/// The window Node gives this stream: chunks are counted, not measured.
const WINDOW: StreamWindow = StreamWindow {
    size_of: |_| 0,
    is_full: output_protocol::is_full,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Options {
    pub composition: Composition,
    pub catalogs_on_demand: bool,
    pub environment_themes: bool,
    pub usage_limit_sources: bool,
    pub status_deltas: bool,
}

/// `None` for an input Node's schema rejects.
pub(super) fn options(payload: &Value) -> Option<Options> {
    let fields = payload.as_object()?;
    let flag = |name: &str| match fields.get(name) {
        None => Some(false),
        Some(value) => value.as_bool(),
    };
    let workspace_snapshots_on_demand = flag("workspaceSnapshotsOnDemand")?;
    Some(Options {
        composition: Composition {
            usage_limits_command: flag("usageLimitsCommand")?,
            workspace_snapshots_on_demand,
            catalog_digests: flag("providerCatalogDigests")?,
        },
        catalogs_on_demand: flag("providerCatalogsOnDemand")? && workspace_snapshots_on_demand,
        environment_themes: flag("environmentThemes")?,
        usage_limit_sources: flag("usageLimitSources")?,
        status_deltas: flag("providerStatusDeltas")?,
    })
}

pub fn is_valid_input(payload: &Value) -> bool {
    options(payload).is_some()
}

/// A discovery that the first snapshot did not wait for.
pub(super) enum Late {
    Editors(Value),
    RemoteOpenTargets(Value),
    DirectEndpoints(Value),
}

/// The config without its providers, and the discoveries that go on.
pub(super) struct Begun {
    pub config: Value,
    pub late: Vec<BoxFuture<'static, Option<Late>>>,
}

/// Reads the config, given Node's `os.networkInterfaces()`.
pub(super) type Begin = Box<dyn Fn(Value) -> BoxFuture<'static, Result<Begun, Failure>> + Send>;

pub(super) struct Updates {
    pub options: Options,
    pub begin: Begin,
    pub feed: BoxStream<'static, Value>,
    pub sources_now: Box<dyn Fn() -> Vec<Value> + Send>,
    /// The usage limit sources now, then after each change. It never ends, nor does the next.
    pub sources: BoxStream<'static, Vec<Value>>,
    pub servers: BoxStream<'static, Vec<Value>>,
    pub state: State,
}

#[derive(Default)]
pub(super) struct State {
    begun: bool,
    list: ProviderList,
    seen_sources: Option<Vec<Value>>,
    seen_servers: Option<Vec<Value>>,
    /// The providers and model servers the client has, or gets once `due`.
    last: (Vec<Value>, Vec<Value>),
    due: Option<Instant>,
    /// The providers the client has; kept for deltas only.
    sent: Vec<Value>,
    /// What the client has, while a late discovery may still send it again.
    config: Option<Value>,
    late: FuturesUnordered<BoxFuture<'static, Option<Late>>>,
    events: VecDeque<Value>,
}

enum Input {
    Node(Option<Value>),
    Sources(Vec<Value>),
    Servers(Vec<Value>),
    Late(Option<Late>),
    Due,
}

fn event(kind: &str, payload: &Value) -> Value {
    json!({ "version": 1, "type": kind, "payload": payload })
}

fn snapshot(config: &Value) -> Value {
    json!({ "version": 1, "type": "snapshot", "config": config })
}

fn ended() -> Failure {
    Failure::Die(json!("The server config can no longer be followed"))
}

pub(super) fn subscribe(updates: Updates) -> ChunkStream {
    stream::unfold(Some(updates), |updates| {
        async move {
            let mut updates = updates?;
            Some(match updates.next().await {
                Ok(event) => (Ok(vec![event]), Some(updates)),
                Err(failure) => (Err(failure), None),
            })
        }
        .boxed()
    })
    .boxed()
}

impl Updates {
    async fn next(&mut self) -> Result<Value, Failure> {
        loop {
            if let Some(event) = self.state.events.pop_front() {
                return Ok(event);
            }
            if !self.state.begun {
                let ready = tokio::time::timeout(READY_TIMEOUT, self.feed.next()).await;
                let ready = ready.ok().flatten().ok_or_else(hand_back)?;
                self.start(ready).await?;
                continue;
            }
            let state = &mut self.state;
            let due = state.due.unwrap_or_else(Instant::now);
            let input = tokio::select! {
                told = self.feed.next() => Input::Node(told),
                Some(sources) = self.sources.next() => Input::Sources(sources),
                Some(servers) = self.servers.next() => Input::Servers(servers),
                Some(late) = state.late.next(), if !state.late.is_empty() => Input::Late(late),
                () = tokio::time::sleep_until(due), if state.due.is_some() => Input::Due,
            };
            match input {
                // Sent again when Node had to start the feed again: what it did not tell in
                // between is in a new snapshot.
                Input::Node(Some(ready)) if ready["type"] == "ready" => {
                    self.start(ready).await.map_err(|_| ended())?;
                }
                Input::Node(told) => self.told(told.ok_or_else(ended)?)?,
                Input::Sources(sources) => self.sources_changed(sources),
                Input::Servers(servers) => {
                    self.state.seen_servers = Some(servers);
                    self.providers_changed();
                }
                Input::Late(late) => self.discovered(late),
                Input::Due => self.send_providers(),
            }
        }
    }

    fn compose(&self, sources: &[Value]) -> Vec<Value> {
        compose(&self.state.list, sources, self.options.composition)
    }

    /// Reads the config anew and sends it as a snapshot.
    async fn start(&mut self, mut ready: Value) -> Result<(), Failure> {
        let list = ProviderList::read(&mut ready).ok_or_else(hand_back)?;
        let Begun { mut config, late } = (self.begin)(ready["networkInterfaces"].take()).await?;
        self.state.list = list;
        let providers = self.compose(&(self.sources_now)());
        config["providers"] = json!(providers);
        if let Some(stall) = ready.get_mut("lastEventLoopStall") {
            config["lastEventLoopStall"] = stall.take();
        }
        let servers = config["inferenceServers"].as_array().cloned();
        let state = &mut self.state;
        state.begun = true;
        state.due = None;
        if self.options.status_deltas {
            state.sent.clone_from(&providers);
        }
        state.last = (providers, servers.unwrap_or_default());
        state.events.push_back(snapshot(&config));
        state.config = (!late.is_empty()).then_some(config);
        state.late = late.into_iter().collect();
        self.providers_changed();
        Ok(())
    }

    fn told(&mut self, mut told: Value) -> Result<(), Failure> {
        if told["type"] == "providers" {
            self.state.list = ProviderList::read(&mut told).ok_or_else(ended)?;
            self.providers_changed();
            return Ok(());
        }
        if let Some(Value::Object(config)) = self.state.config.as_mut() {
            // The payload of either names the fields of the config that it replaces.
            let replaces = matches!(
                told["type"].as_str(),
                Some("keybindingsUpdated" | "settingsUpdated")
            );
            if let Some(payload) = told["payload"].as_object().filter(|_| replaces) {
                config.extend(payload.clone());
            }
        }
        self.state.events.push_back(told);
        Ok(())
    }

    fn sources_changed(&mut self, sources: Vec<Value>) {
        if self.options.usage_limit_sources {
            let update = event("usageLimitSourcesUpdated", &json!({ "sources": sources }));
            self.state.events.push_back(update);
        }
        // The providers only depend on which drivers the sources cover.
        let same = self.state.seen_sources.as_ref().is_some_and(|seen| {
            !self.options.composition.usage_limits_command
                || command_coverage(seen) == command_coverage(&sources)
        });
        if !same {
            self.state.seen_sources = Some(sources);
            self.providers_changed();
        }
    }

    /// Holds a changed list back for a moment, as more changes mostly follow.
    fn providers_changed(&mut self) {
        let state = &self.state;
        let (Some(sources), Some(servers)) = (&state.seen_sources, &state.seen_servers) else {
            return;
        };
        let next = (self.compose(sources), servers.clone());
        if next != state.last {
            self.state.last = next;
            self.state.due = Some(Instant::now() + DEBOUNCE);
        }
    }

    fn send_providers(&mut self) {
        let state = &mut self.state;
        state.due = None;
        let (providers, servers) = &state.last;
        if let Some(config) = &mut state.config {
            config["providers"] = json!(providers);
            config["inferenceServers"] = json!(servers);
        }
        let update = if self.options.status_deltas {
            let changed = deltas(&state.sent, providers);
            state.sent.clone_from(providers);
            event("providerStatusDeltas", &json!({ "providers": changed }))
        } else {
            let payload = json!({ "providers": providers, "inferenceServers": servers });
            event("providerStatuses", &payload)
        };
        state.events.push_back(update);
    }

    fn discovered(&mut self, late: Option<Late>) {
        let state = &mut self.state;
        let Some(Value::Object(config)) = state.config.as_mut() else {
            return;
        };
        let changed = match late {
            None => false,
            Some(Late::Editors(editors)) => {
                for field in EDITOR_FIELDS {
                    config.shift_remove(field);
                }
                if let Value::Object(editors) = editors {
                    config.extend(editors);
                }
                true
            }
            Some(Late::RemoteOpenTargets(targets)) => {
                config.insert("remoteOpenTargets".to_owned(), targets);
                true
            }
            Some(Late::DirectEndpoints(endpoints)) => {
                let changed = config.get("directEndpoints") != Some(&endpoints);
                config.insert("directEndpoints".to_owned(), endpoints);
                changed
            }
        };
        if changed && let Some(config) = &state.config {
            state.events.push_back(snapshot(config));
        }
        if state.late.is_empty() {
            state.config = None;
        }
    }
}

/// Runs on while it is not awaited, and ends when it is dropped.
fn started<T: Send + 'static>(work: impl Future<Output = T> + Send + 'static) -> RemoteHandle<T> {
    let (task, handle) = work.remote_handle();
    tokio::spawn(task);
    handle
}

/// The editors without the limit of the first snapshot, when they are not those it has.
async fn late_editors(known: Value, known_kind: Option<Value>) -> Option<Late> {
    let launcher = crate::shell_open_in_editor::launcher();
    let runtime = tokio::runtime::Handle::current();
    // Looking for editors waits for the disk.
    let found = tokio::task::spawn_blocking(move || {
        runtime.block_on(async {
            let editors = launcher.resolve_available_editors().await.ok()?;
            let file_manager = editors.iter().any(|editor| editor == "file-manager");
            let same = json!(editors) == known;
            if same && (!file_manager || known_kind.is_some()) {
                return None;
            }
            let kind = if file_manager {
                launcher.resolve_file_manager_reveal_kind().await.ok()?
            } else {
                None
            };
            let kind = kind.map(|kind| json!(kind));
            if same && kind == known_kind {
                return None;
            }
            let mut resolved = json!({ "availableEditors": editors });
            if let Some(kind) = kind {
                resolved["shellRevealInFileManager"] = json!(true);
                resolved["shellRevealInFileManagerKind"] = kind;
            }
            Some(Late::Editors(resolved))
        })
    });
    found.await.ok()?
}

async fn begin(caller: Arc<Caller>, interfaces: Value) -> Result<Begun, Failure> {
    let parts: Arc<ServerParts> = parts().await.ok_or_else(hand_back)?;
    parts.set_interfaces(read_interfaces(&interfaces).ok_or_else(hand_back)?);
    let asked = Arc::clone(&parts);
    let mut targets = started(async move { json!(asked.remote.resolve_targets().await) });
    let asked = Arc::clone(&parts);
    let endpoints = started(async move { json!(asked.direct.resolve().await) });
    let mut config = load(&caller, &parts, true).await?;

    let mut late = vec![
        async move { Some(Late::DirectEndpoints(endpoints.await)) }.boxed(),
        late_editors(
            config["availableEditors"].clone(),
            config.get("shellRevealInFileManagerKind").cloned(),
        )
        .boxed(),
    ];
    if let Some(found) = (&mut targets).now_or_never() {
        config["remoteOpenTargets"] = found;
    } else {
        let before = config["remoteOpenTargets"].clone();
        let changed = async move {
            let found = targets.await;
            (found != before).then_some(Late::RemoteOpenTargets(found))
        };
        late.push(changed.boxed());
    }
    Ok(Begun { config, late })
}

fn model_servers() -> BoxStream<'static, Vec<Value>> {
    stream::once(async {
        match INFERENCE.get() {
            Some(host) => host.when_started().await,
            None => None,
        }
    })
    .flat_map(|services| match services {
        Some(services) => services.registry.stream_changes(),
        None => stream::pending().boxed(),
    })
    .chain(stream::pending())
    .boxed()
}

pub fn routes(router: Router, scopes: &Arc<Vec<String>>, caller: Arc<Caller>) -> Router {
    let scopes = Arc::clone(scopes);
    router.windowed_stream(SUBSCRIBE_SERVER_CONFIG, WINDOW, move |payload, _| {
        let options = require_scope(&scopes, "orchestration:read")
            .and_then(|()| options(&payload).ok_or_else(hand_back));
        let options = match options {
            Ok(options) => options,
            Err(failure) => return stream::iter([Err(failure)]).boxed(),
        };
        let feed = json!({
            "topic": "serverConfig",
            "workspaceSnapshots": !options.composition.workspace_snapshots_on_demand,
            "catalogs": options.catalogs_on_demand,
            "environmentThemes": options.environment_themes,
            "client": {
                "secretReferences": caller.settings_client.secret_references,
                "httpUsageLimitSources": caller.settings_client.http_usage_limit_sources,
            },
        });
        let feed = host_events::follow(&caller.node, feed);
        let caller = Arc::clone(&caller);
        subscribe(Updates {
            options,
            begin: Box::new(move |interfaces| begin(Arc::clone(&caller), interfaces).boxed()),
            feed,
            sources_now: Box::new(usage_limit_sources_host::current_sources),
            sources: usage_limit_sources_host::source_changes(),
            servers: model_servers(),
            state: State::default(),
        })
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "server_config_stream_tests.rs"]
mod tests;
