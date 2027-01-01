//! The server and the preferences as every screen reads them.
//!
//! [`Live`] is a GPUI global. A screen reads it with [`Live::get`], follows it with
//! `cx.observe_global::<Live>` and re-reads its model there; it asks the server through
//! [`call`] and saves a preference through [`save_preferences`]. Without a server every read
//! is `None`, and a screen says that it is not connected instead of showing sample data.

pub mod commands;
mod options;
mod preferences;
mod profiles;
mod routing;
mod saved;
pub mod ssh;

pub use options::{Options, ServerTarget, Usage};
pub use preferences::{Preferences, PreferencesError};
pub use profiles::report_profiles;
pub use routing::set_routing_permission;
pub use saved::SavedEnvironment;

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Weak};
use std::time::Duration;

use gpui_kit::*;
use ortres_client::connection::{
    ConnectionStatus, Paired, PairingError, PairingRequest, RpcError, Session,
};
use ortres_client::store::{OpenThread, ShellState};
use serde_json::Value;

use saved::SavedEnvironments;

use crate::data::{Data, DataError, LOCAL_ENVIRONMENT};

#[derive(Debug, thiserror::Error)]
pub enum LiveError {
    #[error("Could not read the token file: {0}")]
    TokenFile(#[source] std::io::Error),
    #[error("Could not start the background runtime: {0}")]
    Runtime(#[source] std::io::Error),
    #[error(transparent)]
    Data(#[from] DataError),
    #[error(transparent)]
    Pairing(#[from] PairingError),
    #[error("That address reaches the server this app is already connected to.")]
    OwnServer,
    #[error("The pairing was interrupted.")]
    Interrupted,
    #[error(transparent)]
    Preferences(#[from] PreferencesError),
    /// What ssh or the other computer said.
    #[error("{0}")]
    Ssh(String),
    #[error("Could not start the SSH connection: {0}")]
    SshProgram(#[source] std::io::Error),
}

pub struct Live {
    data: Option<Arc<Data>>,
    preferences: Preferences,
    saved: SavedEnvironments,
    web_base_url: Option<String>,
    error: Option<SharedString>,
    /// `None` runs requests on the caller's own executor, as tests need.
    runtime: Option<tokio::runtime::Runtime>,
    wake: Option<Task<()>>,
    ssh: Option<ssh::Ssh>,
    /// The open connections over SSH by environment; letting go of one closes it.
    tunnels: HashMap<String, Task<()>>,
    ssh_problems: HashMap<String, String>,
}

impl Global for Live {}

/// One environment as a list over all of them reads it.
pub struct EnvironmentView {
    pub id: String,
    pub label: Option<String>,
    pub shell: Option<Arc<ShellState>>,
    pub config: Option<Arc<Value>>,
    pub connected: bool,
}

impl Live {
    /// No server, and preferences that stay in memory.
    pub fn offline() -> Self {
        Self {
            data: None,
            preferences: Preferences::default(),
            saved: SavedEnvironments::default(),
            web_base_url: None,
            error: None,
            runtime: None,
            wake: None,
            ssh: None,
            tunnels: HashMap::new(),
            ssh_problems: HashMap::new(),
        }
    }

    /// Uses `data` as the server; its requests run on the caller's executor.
    pub fn with_data(data: Arc<Data>) -> Self {
        Self {
            data: Some(data),
            ..Self::offline()
        }
    }

    /// Keeps the preferences, and what stands beside them, in `folder`.
    #[cfg(test)]
    pub fn keep_preferences_in(&mut self, folder: &std::path::Path) {
        self.preferences = Preferences::load(folder.join("preferences.json")).0;
    }

    pub fn get(cx: &App) -> Option<&Self> {
        cx.try_global::<Self>()
    }

    /// Reads the preferences, connects to the server of `options` and installs the global.
    pub fn start(options: &Options, cx: &mut App) {
        let mut live = Self::offline();
        if let Some(path) = preferences::default_path(|name| std::env::var(name).ok()) {
            live.ssh = path.parent().and_then(ssh::Ssh::of_this_copy);
            let (saved, saved_error) = SavedEnvironments::load(path.with_file_name(saved::FILE));
            let (mut preferences, error) = Preferences::load(path);
            let user_home = ortres_shared::host_process::home_directory();
            if let Some(values) = preferences::of_electron_app(user_home.as_ref()) {
                preferences.begin_with(values);
            }
            (live.saved, live.preferences) = (saved, preferences);
            live.error = error.or(saved_error).map(|error| error.to_string().into());
        }
        if let Some(target) = &options.target
            && let Err(error) = live.connect(target, cx)
        {
            live.error = Some(error.to_string().into());
        }
        for environment in live.saved.list.clone() {
            if environment.enabled
                && let Err(error) = live.open_saved(&environment, cx)
            {
                live.error = Some(error.to_string().into());
            }
        }
        live.apply_routing();
        cx.set_global(live);
    }

    fn connect(&mut self, target: &ServerTarget, cx: &mut App) -> Result<(), LiveError> {
        let token = std::fs::read_to_string(&target.token_file).map_err(LiveError::TokenFile)?;
        let data = self.data_for_connecting(cx)?;
        data.connect(LOCAL_ENVIRONMENT, &target.address, token.trim())?;
        self.web_base_url = Some(target.address.clone());
        Ok(())
    }

    /// The data, started on first use.
    fn data_for_connecting(&mut self, cx: &mut App) -> Result<Arc<Data>, LiveError> {
        if let Some(data) = &self.data {
            return Ok(Arc::clone(data));
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(LiveError::Runtime)?;
        // Many changes between two wake-ups become one, so a fast answer cannot flood the window.
        let changed = Arc::new(tokio::sync::Notify::new());
        let notify = Arc::clone(&changed);
        let data = Arc::new(Data::new(runtime.handle(), move || notify.notify_one()));
        self.data = Some(Arc::clone(&data));
        self.runtime = Some(runtime);
        self.wake = Some(cx.spawn(async move |cx| {
            loop {
                changed.notified().await;
                cx.update(|cx| cx.update_global::<Self, _>(|_, _| {}));
            }
        }));
        Ok(data)
    }

    fn open_saved(
        &mut self,
        environment: &SavedEnvironment,
        cx: &mut App,
    ) -> Result<(), LiveError> {
        if let Some(target) = &environment.ssh {
            self.open_ssh(&environment.id, target, cx);
            return Ok(());
        }
        self.data_for_connecting(cx)?.connect_with_standby(
            &environment.id,
            &environment.address,
            environment.token(),
            environment.standby(),
        )?;
        Ok(())
    }

    /// The id the server of the command line gives itself.
    pub fn own_environment_id(&self) -> Option<String> {
        let config = self.data.as_ref()?.server_config(Some(LOCAL_ENVIRONMENT));
        let config = config.ok()?;
        Some(config["environment"]["environmentId"].as_str()?.to_owned())
    }

    /// The environments this app was paired with, also those switched off.
    pub fn saved(&self) -> &[SavedEnvironment] {
        &self.saved.list
    }

    /// Saves a pairing and connects. It holds for this run also when the file cannot be written.
    fn accept(&mut self, paired: Paired, address: &str, cx: &mut App) -> Result<(), LiveError> {
        if self.own_environment_id().as_ref() == Some(&paired.environment_id) {
            return Err(LiveError::OwnServer);
        }
        let known = self
            .saved
            .list
            .iter()
            .find(|it| it.id == paired.environment_id);
        // Trust does not carry over to an address it was not given for.
        let is_new_route = known.is_some_and(|it| it.addresses().all(|known| known != address));
        let environment = match known.cloned() {
            // An address of its own takes the place of the tunnel.
            Some(known) if known.ssh.is_some() => {
                self.let_go(&known.id);
                SavedEnvironment::new(known.id, paired.label, address.to_owned(), &paired.token)
            }
            Some(mut known) => {
                known.add_route(address, &paired.token);
                (known.label, known.enabled) = (paired.label, true);
                known
            }
            None => SavedEnvironment::new(
                paired.environment_id,
                paired.label,
                address.to_owned(),
                &paired.token,
            ),
        };
        self.open_saved(&environment, cx)?;
        let id = environment.id.clone();
        self.saved.put(environment);
        if is_new_route {
            self.keep_routing(&id, None)?;
        }
        self.apply_routing();
        Ok(self.saved.save()?)
    }

    pub fn data(&self) -> Option<&Arc<Data>> {
        self.data.as_ref()
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    pub fn web_base_url(&self) -> Option<&str> {
        self.web_base_url.as_deref()
    }

    pub fn preferences(&self) -> &Preferences {
        &self.preferences
    }

    /// The connection of the active environment; `None` without a server.
    pub fn connection(&self) -> Option<ConnectionStatus> {
        let status = self.data.as_ref()?.status(None).ok()?;
        Some(status.connection)
    }

    /// Every environment with what it has sent, the app's own first, under the ids the servers
    /// give themselves.
    pub fn environments(&self) -> Vec<EnvironmentView> {
        let environments = self.data.iter().flat_map(|data| data.environments());
        environments
            .map(|environment| {
                let config = environment.server_config();
                let label = config
                    .as_ref()
                    .and_then(|config| config["environment"]["label"].as_str())
                    .map(str::to_owned);
                EnvironmentView {
                    id: environment
                        .server_id()
                        .unwrap_or_else(|| environment.id().to_owned()),
                    label,
                    shell: environment.shell(),
                    config,
                    connected: environment.status() == ConnectionStatus::Connected,
                }
            })
            .collect()
    }

    /// Makes the environment of the page shown the one screens read; `None` is the app's own.
    pub fn focus(&self, environment_id: Option<&str>) {
        if let Some(data) = &self.data {
            data.focus(environment_id);
        }
    }

    /// What `subscribeServerConfig` sent last: `settings`, `providers`, `environment` and so on.
    pub fn server_config(&self) -> Option<Arc<Value>> {
        self.data.as_ref()?.server_config(None).ok()
    }

    /// The projects and threads.
    pub fn shell(&self) -> Option<Arc<ShellState>> {
        self.data.as_ref()?.shell(None).ok()
    }

    /// One thread's timeline. It stays subscribed while the returned value lives.
    pub fn open_thread(&self, thread_id: &str) -> Option<OpenThread> {
        self.data.as_ref()?.open_thread(None, thread_id).ok()?
    }
}

/// The server's answer to `request`, asked off the window's thread; for a loader that has no
/// screen, such as a gpui asset.
pub fn request<T, F, R>(
    cx: &App,
    request: R,
) -> impl Future<Output = Result<T, DataError>> + Send + 'static + use<T, F, R>
where
    R: FnOnce(Arc<Data>) -> F,
    T: Send + 'static,
    F: Future<Output = Result<T, DataError>> + Send + 'static,
{
    let live = Live::get(cx);
    let data = live.and_then(|live| live.data.as_ref());
    let request = data.map(|data| Arc::new(data.pinned())).map(request);
    let runtime = live.and_then(|live| live.runtime.as_ref().map(|it| it.handle().clone()));
    async move {
        match (request, runtime) {
            (None, _) => Err(DataError::NoActiveEnvironment),
            (Some(request), None) => request.await,
            (Some(request), Some(runtime)) => runtime
                .spawn(request)
                .await
                .unwrap_or(Err(DataError::NotConnected)),
        }
    }
}

/// Runs `request` with the server's data off the window's thread, then `done` on the screen.
/// Nothing happens when the screen is gone by then.
pub fn run<V, T, F>(
    cx: &mut Context<V>,
    request: impl FnOnce(Arc<Data>) -> F,
    done: impl FnOnce(&mut V, Result<T, DataError>, &mut Context<V>) + 'static,
) where
    V: 'static,
    T: Send + 'static,
    F: Future<Output = Result<T, DataError>> + Send + 'static,
{
    let request = self::request(cx, request);
    cx.spawn(async move |this, cx| {
        let result = request.await;
        let _ = this.update(cx, |this, cx| done(this, result, cx));
    })
    .detach();
}

/// [`call`] to the environment `environment_id`, for lists that hold several of them.
pub fn call_in<V: 'static>(
    cx: &mut Context<V>,
    environment_id: Option<String>,
    method: &'static str,
    payload: Value,
    done: impl FnOnce(&mut V, Result<Value, DataError>, &mut Context<V>) + 'static,
) {
    run(
        cx,
        move |data| async move { data.call(environment_id.as_deref(), method, payload).await },
        done,
    );
}

/// One call to the active server, such as `server.updateSettings`.
pub fn call<V: 'static>(
    cx: &mut Context<V>,
    method: &'static str,
    payload: Value,
    done: impl FnOnce(&mut V, Result<Value, DataError>, &mut Context<V>) + 'static,
) {
    run(
        cx,
        move |data| async move { data.call(None, method, payload).await },
        done,
    );
}

/// How this app is called in a server's list of clients.
const CLIENT_LABEL: &str = "Ortres Native";

/// Trades a one-time code for a session, saves the environment and connects to it. `done` gets
/// its name.
pub fn pair<V: 'static>(
    cx: &mut Context<V>,
    address: String,
    code: String,
    done: impl FnOnce(&mut V, Result<String, LiveError>, &mut Context<V>) + 'static,
) {
    pair_route(cx, None, address, code, done);
}

/// Like [`pair`]. With the id of a saved environment the address becomes a route to it, and
/// only that environment gets the code.
pub fn pair_route<V: 'static>(
    cx: &mut Context<V>,
    environment_id: Option<String>,
    address: String,
    code: String,
    done: impl FnOnce(&mut V, Result<String, LiveError>, &mut Context<V>) + 'static,
) {
    if !cx.has_global::<Live>() {
        cx.set_global(Live::offline());
    }
    let request = PairingRequest {
        address: address.clone(),
        code,
        environment_id: environment_id.clone(),
        client_label: CLIENT_LABEL.to_owned(),
    };
    // Saved machines that a new address may not claim to be.
    let saved = match (environment_id, Live::get(cx)) {
        (None, Some(live)) => live
            .saved()
            .iter()
            .filter(|it| it.addresses().all(|known| known != address))
            .map(|it| it.id.clone())
            .collect(),
        _ => Vec::new(),
    };
    let data = cx.update_global::<Live, _>(|live, cx| live.data_for_connecting(cx));
    cx.spawn(async move |this, cx| {
        let result = match data {
            Err(error) => Err(error),
            Ok(data) => match data
                .runtime()
                .spawn(ortres_client::connection::pair_new(request, saved))
                .await
            {
                Err(_) => Err(LiveError::Interrupted),
                Ok(Err(error)) => Err(error.into()),
                Ok(Ok(paired)) => cx.update(|cx| {
                    let label = paired.label.clone();
                    cx.update_global::<Live, _>(|live, cx| live.accept(paired, &address, cx))
                        .map(|()| label)
                }),
            },
        };
        let _ = this.update(cx, |this, cx| done(this, result, cx));
    })
    .detach();
}

/// Connects a saved environment or lets it go, and remembers that.
pub fn set_environment_enabled(cx: &mut App, id: &str, enabled: bool) -> Result<(), LiveError> {
    cx.update_global::<Live, _>(|live, cx| {
        let Some(at) = live.saved.list.iter().position(|it| it.id == id) else {
            return Ok(());
        };
        if live.saved.list[at].enabled == enabled {
            return Ok(());
        }
        if enabled {
            let environment = live.saved.list[at].clone();
            live.open_saved(&environment, cx)?;
        } else if let Some(data) = &live.data {
            data.remove(id);
        }
        if !enabled {
            live.let_go(id);
        }
        live.saved.list[at].enabled = enabled;
        Ok(live.saved.save()?)
    })
}

/// Forgets one address of a saved environment with its token, and connects anew.
pub fn remove_route(cx: &mut App, id: &str, address: &str) -> Result<(), LiveError> {
    cx.update_global::<Live, _>(|live, cx| {
        let Some(at) = live.saved.list.iter().position(|it| it.id == id) else {
            return Ok(());
        };
        live.saved.list[at].remove_route(address);
        live.keep_routing(id, None)?;
        let environment = live.saved.list[at].clone();
        if environment.enabled {
            live.open_saved(&environment, cx)?;
        }
        Ok(live.saved.save()?)
    })
}

/// Forgets a saved environment with its token.
pub fn remove_environment(cx: &mut App, id: &str) -> Result<(), LiveError> {
    cx.update_global::<Live, _>(|live, _| {
        if let Some(data) = &live.data {
            data.remove(id);
        }
        live.let_go(id);
        live.keep_routing(id, None)?;
        live.saved.list.retain(|it| it.id != id);
        Ok(live.saved.save()?)
    })
}

/// How long a broken stream waits before it starts again, doubled each time, as in the web.
const STREAM_RETRY: Duration = Duration::from_secs(1);
const STREAM_RETRY_LONGEST: Duration = Duration::from_secs(30);

/// Follows a streaming method of the active server: `each` gets every value, `ended` the reason
/// once it stops. The request ends when the task is dropped or the screen is gone.
pub fn follow<V: 'static>(
    cx: &mut Context<V>,
    method: &'static str,
    payload: Value,
    each: impl FnMut(&mut V, Value, &mut Context<V>) + 'static,
    ended: impl FnOnce(&mut V, Option<DataError>, &mut Context<V>) + 'static,
) -> Task<()> {
    let data = Live::get(cx).and_then(|live| live.data.as_ref());
    let data = data.map(|data| data.pinned());
    follow_on(cx, data, None, method, payload, each, ended)
}

/// [`follow`] on the environment `environment_id`, for what every connected one sends.
pub fn follow_in<V: 'static>(
    cx: &mut Context<V>,
    environment_id: String,
    method: &'static str,
    payload: Value,
    each: impl FnMut(&mut V, Value, &mut Context<V>) + 'static,
    ended: impl FnOnce(&mut V, Option<DataError>, &mut Context<V>) + 'static,
) -> Task<()> {
    let data = Live::get(cx).and_then(|live| live.data.as_ref());
    let data = data.map(|data| Data::clone(data));
    follow_on(cx, data, Some(environment_id), method, payload, each, ended)
}

fn follow_on<V: 'static>(
    cx: &mut Context<V>,
    data: Option<Data>,
    environment_id: Option<String>,
    method: &'static str,
    payload: Value,
    mut each: impl FnMut(&mut V, Value, &mut Context<V>) + 'static,
    ended: impl FnOnce(&mut V, Option<DataError>, &mut Context<V>) + 'static,
) -> Task<()> {
    cx.spawn(async move |this, cx| {
        let mut wait = STREAM_RETRY;
        let end = loop {
            let end = async {
                let data = data.as_ref().ok_or(DataError::NoActiveEnvironment)?;
                let mut stream = data
                    .subscribe(environment_id.as_deref(), method, payload.clone())
                    .await?;
                while let Some(values) = stream.next().await {
                    let values = values?;
                    wait = STREAM_RETRY;
                    let shown = this.update(cx, |this, cx| {
                        for value in values {
                            each(this, value, cx);
                        }
                    });
                    if shown.is_err() {
                        break;
                    }
                }
                Ok::<_, DataError>(())
            }
            .await;
            let is_broken = matches!(
                &end,
                Err(DataError::Rpc {
                    error: RpcError::Disconnected | RpcError::Overflow,
                    ..
                })
            );
            // The connection is still there, so nothing else would start the stream again.
            if !is_broken || session(data.as_ref(), environment_id.as_deref()).is_none() {
                break end;
            }
            cx.background_executor().timer(wait).await;
            wait = (wait * 2).min(STREAM_RETRY_LONGEST);
        };
        let _ = this.update(cx, |this, cx| ended(this, end.err(), cx));
    })
}

/// A stream that a screen keeps open while it is shown. One that ended is asked for again on a
/// new connection: what the server refused it would refuse at every change.
#[derive(Default)]
pub struct Following {
    task: Option<Task<()>>,
    asked_on: Option<Weak<Session>>,
}

impl Following {
    pub fn is_due(&self, cx: &App) -> bool {
        self.is_due_on(None, cx)
    }

    /// [`Self::is_due`] for a stream of the environment `environment_id`.
    pub fn is_due_on(&self, environment_id: Option<&str>, cx: &App) -> bool {
        let asked_on = self.asked_on.as_ref();
        let now = connection(environment_id, cx);
        self.task.is_none() && asked_on.is_none_or(|it| !it.ptr_eq(&now))
    }

    pub fn start(&mut self, task: Task<()>, cx: &App) {
        self.start_on(task, None, cx);
    }

    pub fn start_on(&mut self, task: Task<()>, environment_id: Option<&str>, cx: &App) {
        self.task = Some(task);
        self.asked_on = Some(connection(environment_id, cx));
    }

    pub fn end(&mut self) {
        self.task = None;
    }
}

fn session(data: Option<&Data>, environment_id: Option<&str>) -> Option<Arc<Session>> {
    data?.environment(environment_id).ok()?.session()
}

fn connection(environment_id: Option<&str>, cx: &App) -> Weak<Session> {
    let data = Live::get(cx).and_then(Live::data);
    let session = session(data.map(Arc::as_ref), environment_id);
    session.as_ref().map(Arc::downgrade).unwrap_or_default()
}

/// Connects to the server this app runs itself, or signs in to it again.
pub fn use_session(cx: &mut App, address: &str, token: &str) -> Result<(), LiveError> {
    if !cx.has_global::<Live>() {
        cx.set_global(Live::offline());
    }
    cx.update_global::<Live, _>(|live, cx| {
        live.data_for_connecting(cx)?
            .connect(LOCAL_ENVIRONMENT, address, token)?;
        live.web_base_url = Some(address.to_owned());
        live.apply_routing();
        Ok(())
    })
}

/// Applies and saves preferences under the web app's `ClientSettings` names. Every screen that
/// follows [`Live`] sees them at once, also when the file could not be written.
pub fn save_preferences(cx: &mut App, changes: &[(&str, Value)]) -> Result<(), PreferencesError> {
    if !cx.has_global::<Live>() {
        cx.set_global(Live::offline());
    }
    cx.update_global::<Live, _>(|live, _| live.preferences.set(changes))
}

/// Puts preferences back to their defaults.
pub fn reset_preferences(cx: &mut App, keys: &[&str]) -> Result<(), PreferencesError> {
    if !cx.has_global::<Live>() {
        return Ok(());
    }
    cx.update_global::<Live, _>(|live, _| live.preferences.remove(keys))
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
