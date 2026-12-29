//! `apps/server/src/cloud/managedTunnelStartup.ts` with the part of `server.ts` that runs it: what
//! brings the tunnel of a stored link up after a start, and has it made anew when it fails.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use reqwest::Url;
use tokio::time::{Instant, sleep};

use super::cloud_link::{CloudLink, LinkError, Registration, Retry, jittered, random_fraction};
use super::link_state::DesiredLink;
use super::managed_endpoint_runtime::RelayManagedEndpointRuntimeConfig;

const MINUTE: Duration = Duration::from_secs(60);
const RETRY_WINDOW: Duration = Duration::from_secs(10 * 60);
const MAX_RELAY_DELAY: Duration = Duration::from_secs(5 * 60);
/// Every host shares one relay, so one that is stuck in a loop must stay slow.
const RECOVERY_COOLDOWN: Duration = Duration::from_secs(2 * 60);
const MAX_RECOVERY_COOLDOWN: Duration = Duration::from_secs(30 * 60);
/// No new request for this long after the cooldown means that the last recovery worked.
const RECOVERY_SETTLED_AFTER: Duration = Duration::from_secs(10 * 60);
/// Updates start many hosts at once, and their first registrations are spread over this time.
const FIRST_REGISTRATION_JITTER: Duration = Duration::from_secs(30);

/// `relayRetrySchedule`.
struct RelayBackoff {
    next: Duration,
}

impl RelayBackoff {
    fn new() -> Self {
        Self {
            next: Duration::from_secs(1),
        }
    }

    fn delay(&mut self, retry: Retry) -> Duration {
        let delay = jittered(self.next).min(MAX_RELAY_DELAY);
        // Doubling stops where even the shortest jitter is over the limit.
        self.next = (self.next * 2).min(MAX_RELAY_DELAY * 2);
        match retry {
            Retry::Relay(Some(asked)) => delay.max(Duration::from_millis(asked)),
            _ => delay,
        }
    }
}

/// What a retry past the window is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PastWindow {
    /// Whatever could be tried again before.
    Same,
    /// Only a relay that is unavailable: a failure on this machine would provision tunnels forever.
    RelayOnly,
}

/// `retryAcrossWindow`. The window closes at the first wait that would end past it: then
/// `on_exhausted` runs once, and the tries go on as `past_window` says.
async fn retry_across_window<'a, T, F: Future<Output = Result<T, LinkError>>>(
    mut attempt: impl FnMut() -> F,
    is_retryable: impl Fn(Retry) -> bool,
    past_window: PastWindow,
    on_exhausted: impl Fn(&LinkError) -> BoxFuture<'a, ()>,
) -> Result<T, LinkError> {
    let mut first_failure = None;
    let mut backoff = RelayBackoff::new();
    let mut is_past = false;
    loop {
        let error = match attempt().await {
            Ok(done) => return Ok(done),
            Err(error) => error,
        };
        let goes_on_past = match past_window {
            PastWindow::Same => is_retryable(error.retry),
            PastWindow::RelayOnly => matches!(error.retry, Retry::Relay(_)),
        };
        let goes_on = if is_past {
            goes_on_past
        } else {
            is_retryable(error.retry)
        };
        if !goes_on {
            return Err(error);
        }
        let delay = backoff.delay(error.retry);
        let since = first_failure.get_or_insert_with(Instant::now).elapsed();
        if !is_past && since + delay >= RETRY_WINDOW {
            if !goes_on_past {
                return Err(error);
            }
            is_past = true;
            on_exhausted(&error).await;
        }
        sleep(delay).await;
    }
}

/// `shouldRetryCloudLink`, but for a connector, which has its own retries.
fn is_retryable_registration(retry: Retry) -> bool {
    matches!(retry, Retry::Local | Retry::Relay(_))
}

/// `makeManagedTunnelRecovery`: one recovery at a time, never sooner than the cooldown allows.
struct Recovery {
    last: Option<Instant>,
    cooldown: Duration,
}

impl Recovery {
    fn new() -> Self {
        Self {
            last: None,
            cooldown: RECOVERY_COOLDOWN,
        }
    }

    /// `waitForCooldown`, which a request right after a recovery doubles.
    fn wait(&mut self) -> Duration {
        let Some(last) = self.last else {
            self.cooldown = RECOVERY_COOLDOWN;
            return Duration::ZERO;
        };
        let elapsed = last.elapsed();
        self.cooldown = if elapsed >= self.cooldown + RECOVERY_SETTLED_AFTER {
            RECOVERY_COOLDOWN
        } else {
            (self.cooldown * 2).min(MAX_RECOVERY_COOLDOWN)
        };
        self.cooldown.saturating_sub(elapsed)
    }

    async fn run<F: Future<Output = Result<bool, LinkError>>>(
        &mut self,
        mut recover: impl FnMut() -> F,
    ) -> Result<bool, LinkError> {
        sleep(self.wait()).await;
        let mut backoff = RelayBackoff::new();
        let recovered = loop {
            match recover().await {
                Err(error) if is_retryable_registration(error.retry) => {
                    sleep(backoff.delay(error.retry).max(RECOVERY_COOLDOWN)).await;
                }
                recovered => break recovered,
            }
        };
        // From the end, so that a long outage does not look like a recovery that settled.
        self.last = Some(Instant::now());
        recovered
    }
}

/// The parts of the link that the start needs, and which the tests replace.
pub trait StartedLink: Send + Sync + 'static {
    /// Whether a `t3` command asked for a link.
    fn is_desired(&self) -> BoxFuture<'_, Result<bool, LinkError>>;
    /// `None` when nobody asked for a link.
    fn desired(&self) -> BoxFuture<'_, Result<Option<DesiredLink>, LinkError>>;
    fn start_stored(&self, needs_confirmed_origin: bool) -> BoxFuture<'_, Result<bool, LinkError>>;
    fn register(&self, retries_connector: bool) -> BoxFuture<'_, Result<Registration, LinkError>>;
    fn recover(
        &self,
        config: RelayManagedEndpointRuntimeConfig,
    ) -> BoxFuture<'_, Result<bool, LinkError>>;
    fn reconcile(&self) -> BoxFuture<'_, Result<Option<DesiredLink>, LinkError>>;
    fn request_recovery(&self, config: RelayManagedEndpointRuntimeConfig);
    /// Where cloudflared sends the public hostname's requests.
    fn ingress_origin(&self) -> BoxFuture<'_, Option<String>>;
}

/// The link of this server at the origin that it listens on.
pub struct ServerLink {
    pub link: Arc<CloudLink>,
    pub local_origin: String,
}

impl StartedLink for ServerLink {
    fn is_desired(&self) -> BoxFuture<'_, Result<bool, LinkError>> {
        Box::pin(self.link.is_desired())
    }

    fn desired(&self) -> BoxFuture<'_, Result<Option<DesiredLink>, LinkError>> {
        Box::pin(self.link.desired())
    }

    fn start_stored(&self, needs_confirmed_origin: bool) -> BoxFuture<'_, Result<bool, LinkError>> {
        let start = self
            .link
            .start_stored_tunnel(&self.local_origin, needs_confirmed_origin);
        Box::pin(start)
    }

    fn register(&self, retries_connector: bool) -> BoxFuture<'_, Result<Registration, LinkError>> {
        Box::pin(self.link.register(&self.local_origin, retries_connector))
    }

    fn recover(
        &self,
        config: RelayManagedEndpointRuntimeConfig,
    ) -> BoxFuture<'_, Result<bool, LinkError>> {
        Box::pin(async move {
            self.link
                .recover(&self.local_origin, Some(&config), true)
                .await
        })
    }

    fn reconcile(&self) -> BoxFuture<'_, Result<Option<DesiredLink>, LinkError>> {
        Box::pin(self.link.reconcile_desired(&self.local_origin))
    }

    fn request_recovery(&self, config: RelayManagedEndpointRuntimeConfig) {
        self.link.request_recovery(config);
    }

    fn ingress_origin(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(self.link.ingress_origin())
    }
}

fn warn(what: &'static str, error: &LinkError) {
    tracing::warn!(error = error.message(), "{what}");
}

/// Recovers whatever the runtime asks for. Never ends while the runtime lives.
pub async fn recover_on_request(
    link: Arc<dyn StartedLink>,
    mut requests: BoxStream<'static, RelayManagedEndpointRuntimeConfig>,
) {
    let mut recovery = Recovery::new();
    while let Some(config) = requests.next().await {
        match recovery.run(|| link.recover(config.clone())).await {
            Ok(true) => tracing::info!("Ortres Connect managed tunnel recovered"),
            Ok(false) => {}
            Err(error) => warn(
                "Failed to recover the Ortres Connect managed tunnel",
                &error,
            ),
        }
    }
}

fn url_origin(url: &str) -> Option<String> {
    Some(Url::parse(url).ok()?.origin().ascii_serialization())
}

/// `watchManagedTunnelOrigin`: only this server runs the connector, so an ingress that names
/// another origin is out of date. Never ends.
pub async fn watch_origin(link: Arc<dyn StartedLink>, local_origin: String) {
    let own = url_origin(&local_origin);
    let mut wait = MINUTE;
    loop {
        sleep(wait).await;
        let Some(ingress) = link.ingress_origin().await else {
            continue;
        };
        let ingress = url_origin(&ingress);
        if ingress.is_some() && ingress == own {
            wait = MINUTE;
            continue;
        }
        tracing::warn!(
            "Ortres Connect routes this server's tunnel to another origin; registering this server again"
        );
        if let Err(error) = register_again(link.as_ref()).await {
            warn(
                "Failed to register this server's Ortres Connect origin again",
                &error,
            );
        }
        wait = (wait * 2).min(MAX_RECOVERY_COOLDOWN);
    }
}

async fn register_again(link: &dyn StartedLink) -> Result<(), LinkError> {
    // A link that only publishes never routes a tunnel to this host.
    if link.desired().await? == Some(DesiredLink::PublishOnly) {
        return Ok(());
    }
    if let Registration::RecoveryRequired(config) = link.register(false).await? {
        link.request_recovery(config);
    }
    Ok(())
}

async fn start_unconfirmed(link: &dyn StartedLink) {
    match link.start_stored(false).await {
        Ok(true) => {
            tracing::warn!("Ortres Connect started the stored tunnel without relay confirmation")
        }
        Ok(false) => {}
        Err(error) => warn("Failed to start the stored Ortres Connect tunnel", &error),
    }
}

/// `registerManagedTunnel`. `None` when the relay stayed unavailable.
async fn register(link: &dyn StartedLink, is_started: bool) -> Option<Registration> {
    let registered = retry_across_window(
        || link.register(true),
        is_retryable_registration,
        PastWindow::Same,
        |_| {
            Box::pin(async move {
                if !is_started {
                    start_unconfirmed(link).await;
                }
            })
        },
    )
    .await;
    match registered {
        Ok(registration) => {
            if matches!(registration, Registration::Ready(_)) {
                tracing::info!("Ortres Connect managed tunnel recovery registered");
            }
            Some(registration)
        }
        Err(error) => {
            warn(
                "Failed to register Ortres Connect managed tunnel recovery",
                &error,
            );
            None
        }
    }
}

/// The link to bring up. One whose mode cannot be read is a managed one, as in `server.ts`.
async fn desired_at_start(link: &dyn StartedLink) -> Option<DesiredLink> {
    match link.is_desired().await {
        Ok(true) => {}
        Ok(false) => return None,
        Err(error) => {
            warn("Failed to read the desired Ortres Connect link", &error);
            return None;
        }
    }
    match link.desired().await {
        Ok(mode) => Some(mode.unwrap_or(DesiredLink::Managed)),
        Err(error) => {
            warn(
                "Failed to read the desired Ortres Connect link mode",
                &error,
            );
            Some(DesiredLink::Managed)
        }
    }
}

/// Brings the stored link up once. `can_link` is `hasCloudPublicConfig`: without it the wish of the
/// `t3` commands is not carried out.
pub async fn start(link: Arc<dyn StartedLink>, can_link: bool) {
    let link = link.as_ref();
    let desired = if can_link {
        desired_at_start(link).await
    } else {
        None
    };
    let mut registration = Some(Registration::NotLinked);
    // A link that only publishes must not open this host through the tunnel of an older one.
    if desired != Some(DesiredLink::PublishOnly) {
        let is_started = link.start_stored(true).await.unwrap_or_else(|error| {
            warn(
                "Failed to start the confirmed Ortres Connect tunnel",
                &error,
            );
            false
        });
        if !is_started {
            sleep(FIRST_REGISTRATION_JITTER.mul_f64(random_fraction())).await;
        }
        registration = register(link, is_started).await;
        if registration.is_none() && !is_started {
            start_unconfirmed(link).await;
        }
    }
    match registration {
        Some(Registration::RecoveryRequired(config)) => link.request_recovery(config),
        Some(Registration::NotLinked) if desired.is_some() => link_as_desired(link).await,
        _ => {}
    }
}

async fn link_as_desired(link: &dyn StartedLink) {
    let linked = retry_across_window(
        || link.reconcile(),
        |retry| retry != Retry::Never,
        PastWindow::RelayOnly,
        |error| {
            warn(
                "Ortres Connect relay is still unavailable; retrying the desired link in the background",
                error,
            );
            Box::pin(std::future::ready(()))
        },
    )
    .await;
    match linked {
        Ok(Some(mode)) => {
            tracing::info!("Ortres Connect desired link reconciled on startup");
            if mode == DesiredLink::Managed
                && let Some(Registration::RecoveryRequired(config)) = register(link, false).await
            {
                link.request_recovery(config);
            }
        }
        Ok(None) => {}
        Err(error) => warn(
            "Failed to reconcile Ortres Connect desired link on startup",
            &error,
        ),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tunnel_startup_tests.rs"]
mod tests;
