//! The caller's side of a connection.

use super::driver::Supervisor;
use super::endpoint::{Endpoint, EndpointError};
use super::http::EnvironmentHttp;
use super::session::Session;
use super::status::ConnectionStatus;
use super::token::AccessToken;
use super::wake::watch_for_sleep;
use super::{AbortOnDrop, lock};
use crate::server_clock::ServerClocks;
use crate::supervisor::reducer::{
    ConnectionTargetKind, ConnectionWakeup, NetworkStatus, SupervisorConnectionState,
    SupervisorIntent, SupervisorSignal, initial_state, target_network,
};
use std::sync::atomic::{AtomicBool, Ordering};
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

pub(super) struct Shared {
    client: reqwest::Client,
    pub endpoint: Endpoint,
    token: Mutex<AccessToken>,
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

    pub fn http(&self) -> EnvironmentHttp {
        EnvironmentHttp::new(
            self.client.clone(),
            self.endpoint.clone(),
            lock(&self.token).clone(),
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
        let endpoint = Endpoint::parse(&options.address)?;
        // A proxy would see the bearer token of a plain-HTTP server.
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| EndpointError::Client)?;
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
            client,
            endpoint,
            token: Mutex::new(options.token),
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
        self.shared.endpoint.target() == ConnectionTargetKind::Primary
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
        *lock(&self.shared.token) = token;
        self.shared.wake(ConnectionWakeup::CredentialsChanged);
    }

    /// Reports the device's network, where the platform tells.
    pub fn set_network(&self, network: NetworkStatus) {
        self.shared
            .device_offline
            .store(network == NetworkStatus::Offline, Ordering::Release);
        let next = target_network(network, self.shared.endpoint.target());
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
