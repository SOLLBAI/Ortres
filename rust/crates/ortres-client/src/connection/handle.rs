//! The caller's side of a connection.

use super::driver::Supervisor;
use super::endpoint::{Endpoint, EndpointError};
use super::http::EnvironmentHttp;
use super::session::Session;
use super::status::ConnectionStatus;
use super::tls::http_client;
use super::token::AccessToken;
use super::wake::watch_for_sleep;
use super::{AbortOnDrop, lock};
use crate::server_clock::ServerClocks;
use crate::supervisor::reducer::{
    ConnectionTargetKind, ConnectionWakeup, NetworkStatus, SupervisorConnectionState,
    SupervisorIntent, SupervisorSignal, initial_state, target_network,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch};

/// Called after each change, from a background thread, so a UI can ask for a repaint. It must
/// return quickly and must not call back into the object that owns it.
pub type ChangeCallback = Arc<dyn Fn() + Send + Sync>;

/// Epoch milliseconds.
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

pub struct ConnectionOptions {
    /// The server's address, such as `http://127.0.0.1:3773`.
    pub address: String,
    pub token: AccessToken,
    /// The environment this connection was saved for; a different server at the address is then
    /// refused. `None` accepts the first one that answers and holds on to it.
    pub environment_id: Option<String>,
    pub on_change: ChangeCallback,
}

/// Another address of the same server with its own token, used when the ones before it do not
/// answer. The token goes there only once that address has described the same environment.
pub struct StandbyRoute {
    pub address: String,
    pub token: AccessToken,
}

struct Route {
    address: String,
    client: reqwest::Client,
    endpoint: Endpoint,
    token: Mutex<AccessToken>,
}

impl Route {
    fn new(address: String, token: AccessToken) -> Result<Self, EndpointError> {
        let endpoint = Endpoint::parse(&address)?;
        Ok(Self {
            client: http_client(&endpoint)?,
            address,
            endpoint,
            token: Mutex::new(token),
        })
    }
}

pub(super) struct Shared {
    /// In preference order, never empty.
    routes: Vec<Route>,
    /// The route in use, or the one being tried.
    active: AtomicUsize,
    pub environment_id: Mutex<Option<String>>,
    pub label: Mutex<String>,
    intent: Mutex<SupervisorIntent>,
    /// `resetRetryState`
    pub retry_requested: AtomicBool,
    pub device_offline: AtomicBool,
    signals: mpsc::UnboundedSender<SupervisorSignal>,
    state: watch::Sender<SupervisorConnectionState>,
    session: watch::Sender<Option<Arc<Session>>>,
    /// Counts wakeups after which streams resubscribe.
    resubscribe: watch::Sender<u64>,
    pub clocks: Arc<Mutex<ServerClocks>>,
    pub on_change: ChangeCallback,
}

impl Shared {
    pub fn intent(&self) -> SupervisorIntent {
        *lock(&self.intent)
    }

    pub fn route_count(&self) -> usize {
        self.routes.len()
    }

    pub fn active_route(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    pub fn use_route(&self, index: usize) {
        self.active.store(index, Ordering::Release);
    }

    fn route(&self, index: usize) -> &Route {
        self.routes.get(index).unwrap_or(&self.routes[0])
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.route(self.active_route()).endpoint
    }

    pub fn route_address(&self, index: usize) -> &str {
        &self.route(index).address
    }

    pub fn route_http(&self, index: usize) -> EnvironmentHttp {
        let route = self.route(index);
        EnvironmentHttp::new(
            route.client.clone(),
            route.endpoint.clone(),
            lock(&route.token).clone(),
        )
    }

    pub fn publish(&self, state: SupervisorConnectionState) {
        self.state.send_replace(state);
        (self.on_change)();
    }

    pub fn set_session(&self, session: Option<Arc<Session>>) {
        self.session.send_replace(session);
    }

    fn signal(&self, signal: SupervisorSignal) {
        let _ = self.signals.send(signal);
    }

    /// `shouldResubscribeAfterWakeup`, then the supervisor's wakeup listener.
    fn wake(&self, reason: ConnectionWakeup) {
        if reason.reaches_connection_supervisor() {
            self.signal(SupervisorSignal::Wakeup(reason));
        }
        if matches!(
            reason,
            ConnectionWakeup::ApplicationActive
                | ConnectionWakeup::ApplicationActiveProbe
                | ConnectionWakeup::ApplicationActiveLong
        ) {
            self.resubscribe
                .send_modify(|count| *count = count.wrapping_add(1));
        }
    }
}

/// Keeps one environment connected until dropped.
pub struct Connection {
    shared: Arc<Shared>,
    _tasks: [AbortOnDrop; 2],
}

impl Connection {
    /// Starts connecting on `runtime`. May be called from any thread.
    pub fn open(
        runtime: &tokio::runtime::Handle,
        options: ConnectionOptions,
    ) -> Result<Self, EndpointError> {
        Self::open_with_standby(runtime, options, Vec::new())
    }

    /// Like [`Self::open`], with further addresses in preference order. They are used only for a
    /// saved environment (`environment_id` is set), since that is what each one has to prove.
    pub fn open_with_standby(
        runtime: &tokio::runtime::Handle,
        options: ConnectionOptions,
        standby: Vec<StandbyRoute>,
    ) -> Result<Self, EndpointError> {
        let mut routes = vec![Route::new(options.address, options.token)?];
        if options.environment_id.is_some() {
            // An address that cannot be used is left out, not a reason to lose the others.
            routes.extend(
                standby
                    .into_iter()
                    .filter_map(|route| Route::new(route.address, route.token).ok()),
            );
        }
        let intent = SupervisorIntent {
            desired: true,
            network: NetworkStatus::Unknown,
        };
        let (signals, receiver) = mpsc::unbounded_channel();
        let label = options
            .environment_id
            .clone()
            .unwrap_or_else(|| "The server".to_owned());
        let shared = Arc::new(Shared {
            routes,
            active: AtomicUsize::new(0),
            environment_id: Mutex::new(options.environment_id),
            label: Mutex::new(label),
            intent: Mutex::new(intent),
            retry_requested: AtomicBool::new(false),
            device_offline: AtomicBool::new(false),
            signals,
            state: watch::Sender::new(initial_state(intent)),
            session: watch::Sender::new(None),
            resubscribe: watch::Sender::new(0),
            clocks: Arc::default(),
            on_change: options.on_change,
        });
        let supervisor = Supervisor::new(Arc::clone(&shared), receiver);
        let sleeper = Arc::clone(&shared);
        let tasks = [
            AbortOnDrop(runtime.spawn(supervisor.run())),
            AbortOnDrop(runtime.spawn(watch_for_sleep(move |reason| sleeper.wake(reason)))),
        ];
        Ok(Self {
            shared,
            _tasks: tasks,
        })
    }

    pub fn status(&self) -> ConnectionStatus {
        ConnectionStatus::from(&*self.shared.state.borrow())
    }

    /// The full supervisor state behind [`Self::status`].
    pub fn state(&self) -> SupervisorConnectionState {
        self.shared.state.borrow().clone()
    }

    /// Follows the state from async code.
    pub fn watch_state(&self) -> watch::Receiver<SupervisorConnectionState> {
        self.shared.state.subscribe()
    }

    /// The live session, while connected.
    pub fn session(&self) -> Option<Arc<Session>> {
        self.shared.session.borrow().clone()
    }

    /// Whether the server runs on this computer, so both see the same files.
    pub fn is_loopback(&self) -> bool {
        self.shared.endpoint().target() == ConnectionTargetKind::Primary
    }

    /// The server's display name, as last heard.
    pub fn label(&self) -> String {
        lock(&self.shared.label).clone()
    }

    /// The address in use, or being tried.
    pub fn address(&self) -> &str {
        &self.shared.route(self.shared.active_route()).address
    }

    pub fn connect(&self) {
        lock(&self.shared.intent).desired = true;
        self.shared.signal(SupervisorSignal::ConnectRequested);
    }

    pub fn disconnect(&self) {
        lock(&self.shared.intent).desired = false;
        self.shared.signal(SupervisorSignal::DisconnectRequested);
    }

    /// Tries again now with a fresh backoff; on a live connection it checks the server's health.
    pub fn retry_now(&self) {
        self.shared.retry_requested.store(true, Ordering::Release);
        self.shared.signal(SupervisorSignal::RetryRequested);
    }

    /// Uses a new token from the next attempt on, and ends a wait for authentication.
    pub fn set_token(&self, token: AccessToken) {
        *lock(&self.shared.routes[0].token) = token;
        self.shared.wake(ConnectionWakeup::CredentialsChanged);
    }

    /// Reports the device's network, where the platform tells.
    pub fn set_network(&self, network: NetworkStatus) {
        self.shared
            .device_offline
            .store(network == NetworkStatus::Offline, Ordering::Release);
        let next = target_network(network, self.shared.endpoint().target());
        let changed = {
            let mut intent = lock(&self.shared.intent);
            let changed = intent.network != next;
            intent.network = next;
            changed
        };
        if changed {
            self.shared
                .signal(SupervisorSignal::NetworkChanged(network));
        }
    }

    /// Reports that the window came back or the machine woke. Long sleeps are also detected.
    pub fn wake(&self, reason: ConnectionWakeup) {
        self.shared.wake(reason);
    }

    /// The client's clock corrected to the server's (`toServerClock`).
    pub fn server_now_ms(&self) -> f64 {
        let now = now_ms() as f64;
        match &*lock(&self.shared.environment_id) {
            Some(environment_id) => lock(&self.shared.clocks).to_server_clock(environment_id, now),
            None => now,
        }
    }

    pub(crate) fn link(&self) -> Link {
        Link {
            state: self.shared.state.subscribe(),
            session: self.shared.session.subscribe(),
            resubscribe: self.shared.resubscribe.subscribe(),
            clocks: Arc::clone(&self.shared.clocks),
        }
    }
}

/// What the store follows. It holds no signal sender, so it cannot keep a connection alive.
#[derive(Clone)]
pub(crate) struct Link {
    pub state: watch::Receiver<SupervisorConnectionState>,
    pub session: watch::Receiver<Option<Arc<Session>>>,
    pub resubscribe: watch::Receiver<u64>,
    pub clocks: Arc<Mutex<ServerClocks>>,
}
