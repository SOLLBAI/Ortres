//! The server and the preferences as every screen reads them.
//!
//! [`Live`] is a GPUI global. A screen reads it with [`Live::get`], follows it with
//! `cx.observe_global::<Live>` and re-reads its model there; it asks the server through
//! [`call`] and saves a preference through [`save_preferences`]. Without a server every read
//! is `None`, and a screen says that it is not connected instead of showing sample data.

pub mod commands;
mod options;
mod preferences;

pub use options::{Options, ServerTarget, Usage};
pub use preferences::{Preferences, PreferencesError};

use std::future::Future;
use std::sync::Arc;

use gpui_kit::*;
use ortres_client::connection::ConnectionStatus;
use ortres_client::store::{OpenThread, ShellState};
use serde_json::Value;

use crate::data::{Data, DataError, LOCAL_ENVIRONMENT};

#[derive(Debug, thiserror::Error)]
pub enum LiveError {
    #[error("Could not read the token file: {0}")]
    TokenFile(#[source] std::io::Error),
    #[error("Could not start the background runtime: {0}")]
    Runtime(#[source] std::io::Error),
    #[error(transparent)]
    Data(#[from] DataError),
}

pub struct Live {
    data: Option<Arc<Data>>,
    preferences: Preferences,
    web_base_url: Option<String>,
    error: Option<SharedString>,
    /// `None` runs requests on the caller's own executor, as tests need.
    runtime: Option<tokio::runtime::Runtime>,
    wake: Option<Task<()>>,
}

impl Global for Live {}

impl Live {
    /// No server, and preferences that stay in memory.
    pub fn offline() -> Self {
        Self {
            data: None,
            preferences: Preferences::default(),
            web_base_url: None,
            error: None,
            runtime: None,
            wake: None,
        }
    }

    /// Uses `data` as the server; its requests run on the caller's executor.
    pub fn with_data(data: Arc<Data>) -> Self {
        Self {
            data: Some(data),
            ..Self::offline()
        }
    }

    pub fn get(cx: &App) -> Option<&Self> {
        cx.try_global::<Self>()
    }

    /// Reads the preferences, connects to the server of `options` and installs the global.
    pub fn start(options: &Options, cx: &mut App) {
        let mut live = Self::offline();
        if let Some(path) = preferences::default_path(|name| std::env::var(name).ok()) {
            let (preferences, error) = Preferences::load(path);
            live.preferences = preferences;
            live.error = error.map(|error| error.to_string().into());
        }
        if let Some(target) = &options.target
            && let Err(error) = live.connect(target, cx)
        {
            live.error = Some(error.to_string().into());
        }
        cx.set_global(live);
    }

    fn connect(&mut self, target: &ServerTarget, cx: &mut App) -> Result<(), LiveError> {
        let token = std::fs::read_to_string(&target.token_file).map_err(LiveError::TokenFile)?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(LiveError::Runtime)?;
        // Many changes between two wake-ups become one, so a fast answer cannot flood the window.
        let changed = Arc::new(tokio::sync::Notify::new());
        let notify = Arc::clone(&changed);
        let data = Data::new(runtime.handle(), move || notify.notify_one());
        data.connect(LOCAL_ENVIRONMENT, &target.address, token.trim())?;
        self.data = Some(Arc::new(data));
        self.web_base_url = Some(target.address.clone());
        self.runtime = Some(runtime);
        self.wake = Some(cx.spawn(async move |cx| {
            loop {
                changed.notified().await;
                cx.update(|cx| cx.update_global::<Self, _>(|_, _| {}));
            }
        }));
        Ok(())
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
    let live = Live::get(cx);
    let request = live.and_then(|live| live.data.clone()).map(request);
    let runtime = live.and_then(|live| live.runtime.as_ref().map(|it| it.handle().clone()));
    cx.spawn(async move |this, cx| {
        let result = match (request, runtime) {
            (None, _) => Err(DataError::NoActiveEnvironment),
            (Some(request), None) => request.await,
            (Some(request), Some(runtime)) => runtime
                .spawn(request)
                .await
                .unwrap_or(Err(DataError::NotConnected)),
        };
        let _ = this.update(cx, |this, cx| done(this, result, cx));
    })
    .detach();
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

/// Follows a streaming method of the active server: `each` gets every value, `ended` the reason
/// once it stops. The request ends when the task is dropped or the screen is gone.
pub fn follow<V: 'static>(
    cx: &mut Context<V>,
    method: &'static str,
    payload: Value,
    mut each: impl FnMut(&mut V, Value, &mut Context<V>) + 'static,
    ended: impl FnOnce(&mut V, Option<DataError>, &mut Context<V>) + 'static,
) -> Task<()> {
    let data = Live::get(cx).and_then(|live| live.data.clone());
    cx.spawn(async move |this, cx| {
        let end = async {
            let data = data.ok_or(DataError::NoActiveEnvironment)?;
            let mut stream = data.subscribe(None, method, payload).await?;
            while let Some(values) = stream.next().await {
                let values = values?;
                let shown = this.update(cx, |this, cx| {
                    for value in values {
                        each(this, value, cx);
                    }
                });
                if shown.is_err() {
                    break;
                }
            }
            Ok(())
        }
        .await;
        let _ = this.update(cx, |this, cx| ended(this, end.err(), cx));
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

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
