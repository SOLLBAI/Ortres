//! The clock of these tests is tokio's, which stands still until everything waits.

use std::collections::VecDeque;
use std::sync::Mutex;

use futures::stream;
use pretty_assertions::assert_eq;

use super::*;
use crate::cloud::managed_endpoint_runtime::CloudManagedEndpointRuntimeStatus;
use crate::cloud::relay_response::RelayRequestError;

fn config(tunnel: &str) -> RelayManagedEndpointRuntimeConfig {
    RelayManagedEndpointRuntimeConfig {
        provider_kind: "cloudflare_tunnel".to_owned(),
        connector_token: "test-token".to_owned(),
        tunnel_id: Some(tunnel.to_owned()),
        tunnel_name: None,
    }
}

fn busy(retry_after_ms: Option<u64>) -> LinkError {
    LinkError::from(RelayRequestError {
        retry_after_ms,
        ..RelayRequestError::unexpected()
    })
}

struct Fake {
    desired: Option<DesiredLink>,
    has_unreadable_mode: bool,
    is_confirmed: bool,
    /// Asked in turn. Without any left the relay is busy.
    registrations: Mutex<VecDeque<Registration>>,
    reconciles: Mutex<VecDeque<Option<DesiredLink>>>,
    ingress: Mutex<VecDeque<Option<String>>>,
    log: Mutex<Vec<String>>,
    started: Instant,
}

impl Fake {
    fn new(desired: Option<DesiredLink>, is_confirmed: bool) -> Self {
        Self {
            desired,
            has_unreadable_mode: false,
            is_confirmed,
            registrations: Mutex::default(),
            reconciles: Mutex::default(),
            ingress: Mutex::default(),
            log: Mutex::default(),
            started: Instant::now(),
        }
    }

    fn registers(self, registrations: impl IntoIterator<Item = Registration>) -> Arc<Self> {
        *self.registrations.lock().unwrap() = registrations.into_iter().collect();
        Arc::new(self)
    }

    fn note(&self, what: impl Into<String>) {
        self.log.lock().unwrap().push(what.into());
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn count(&self, what: &str) -> usize {
        self.log().iter().filter(|entry| *entry == what).count()
    }
}

impl StartedLink for Fake {
    fn is_desired(&self) -> BoxFuture<'_, Result<bool, LinkError>> {
        Box::pin(std::future::ready(Ok(self.desired.is_some())))
    }

    fn desired(&self) -> BoxFuture<'_, Result<Option<DesiredLink>, LinkError>> {
        Box::pin(std::future::ready(if self.has_unreadable_mode {
            Err(busy(None))
        } else {
            Ok(self.desired)
        }))
    }

    fn start_stored(&self, needs_confirmed_origin: bool) -> BoxFuture<'_, Result<bool, LinkError>> {
        self.note(if needs_confirmed_origin {
            "start confirmed"
        } else {
            "start anyway"
        });
        let is_started = self.is_confirmed || !needs_confirmed_origin;
        Box::pin(std::future::ready(Ok(is_started)))
    }

    fn register(&self, _: bool) -> BoxFuture<'_, Result<Registration, LinkError>> {
        self.note("register");
        let next = self.registrations.lock().unwrap().pop_front();
        Box::pin(std::future::ready(next.ok_or_else(|| busy(None))))
    }

    fn recover(
        &self,
        config: RelayManagedEndpointRuntimeConfig,
    ) -> BoxFuture<'_, Result<bool, LinkError>> {
        let minutes = self.started.elapsed().as_secs() / 60;
        self.note(format!(
            "recover {} at {minutes}",
            config.tunnel_id.unwrap()
        ));
        Box::pin(std::future::ready(Ok(true)))
    }

    fn reconcile(&self) -> BoxFuture<'_, Result<Option<DesiredLink>, LinkError>> {
        self.note("reconcile");
        let next = self.reconciles.lock().unwrap().pop_front();
        Box::pin(std::future::ready(next.ok_or_else(|| busy(None))))
    }

    fn request_recovery(&self, config: RelayManagedEndpointRuntimeConfig) {
        self.note(format!("request {}", config.tunnel_id.unwrap()));
    }

    fn ingress_origin(&self) -> BoxFuture<'_, Option<String>> {
        let minutes = self.started.elapsed().as_secs() / 60;
        self.note(format!("look at {minutes}"));
        let next = self.ingress.lock().unwrap().pop_front();
        Box::pin(async move {
            match next {
                Some(ingress) => ingress,
                None => std::future::pending().await,
            }
        })
    }
}

fn ready() -> Registration {
    Registration::Ready(CloudManagedEndpointRuntimeStatus::Disabled)
}

#[tokio::test(start_paused = true)]
async fn a_confirmed_tunnel_runs_before_the_relay_is_asked() {
    let link = Fake::new(None, true).registers([ready()]);
    start(link.clone(), true).await;
    assert_eq!(link.log(), ["start confirmed", "register"]);
    assert_eq!(link.started.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn an_unconfirmed_tunnel_waits_for_the_relay_and_asks_for_a_recovery() {
    let link = Fake::new(None, false).registers([Registration::RecoveryRequired(config("one"))]);
    start(link.clone(), true).await;
    assert_eq!(link.log(), ["start confirmed", "register", "request one"]);
    assert!(link.started.elapsed() <= FIRST_REGISTRATION_JITTER + Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn the_stored_tunnel_starts_once_when_the_relay_stays_unavailable() {
    let link = Fake::new(None, false).registers([]);
    let starting = tokio::spawn(start(link.clone(), true));
    // The first wait that could end past the window begins after five minutes.
    sleep(Duration::from_secs(4 * 60)).await;
    assert_eq!(link.count("start anyway"), 0);
    sleep(Duration::from_secs(60 * 60)).await;
    assert_eq!(link.count("start anyway"), 1);
    // It still asks, a few minutes apart.
    let asked = link.count("register");
    assert!((15..40).contains(&asked), "{asked}");
    link.registrations.lock().unwrap().push_back(ready());
    starting.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_link_that_only_publishes_never_opens_this_host() {
    let link = Fake::new(Some(DesiredLink::PublishOnly), true);
    link.reconciles
        .lock()
        .unwrap()
        .push_back(Some(DesiredLink::PublishOnly));
    let link = Arc::new(link);
    start(link.clone(), true).await;
    assert_eq!(link.log(), ["reconcile"]);
}

#[tokio::test(start_paused = true)]
async fn a_link_whose_mode_cannot_be_read_is_a_managed_one() {
    let mut link = Fake::new(Some(DesiredLink::PublishOnly), true);
    link.has_unreadable_mode = true;
    let link = link.registers([ready()]);
    start(link.clone(), true).await;
    assert_eq!(link.log(), ["start confirmed", "register"]);
}

#[tokio::test(start_paused = true)]
async fn a_wanted_link_is_made_only_when_there_is_none() {
    for (can_link, registration, expected) in [
        (true, Registration::NotLinked, 1),
        (true, Registration::Revoked, 0),
        (true, Registration::Superseded, 0),
        (false, Registration::NotLinked, 0),
    ] {
        let link = Fake::new(Some(DesiredLink::Managed), false);
        link.reconciles
            .lock()
            .unwrap()
            .push_back(Some(DesiredLink::Managed));
        let link = link.registers([registration, ready()]);
        start(link.clone(), can_link).await;
        assert_eq!(link.count("reconcile"), expected);
        assert_eq!(link.count("register"), 1 + expected);
    }
}

#[tokio::test(start_paused = true)]
async fn only_an_unavailable_relay_is_asked_for_a_link_past_the_window() {
    let failing = |retry: Retry| {
        let started = Instant::now();
        async move {
            let result = retry_across_window(
                || {
                    let mut error = busy(None);
                    error.retry = retry;
                    std::future::ready(Err::<(), _>(error))
                },
                |retry| retry != Retry::Never,
                PastWindow::RelayOnly,
                |_| Box::pin(std::future::ready(())),
            );
            let ended = tokio::time::timeout(Duration::from_secs(60 * 60), result).await;
            (ended.is_ok(), started.elapsed())
        }
    };
    assert_eq!(failing(Retry::Never).await, (true, Duration::ZERO));
    let (is_over, after) = failing(Retry::Connector).await;
    assert!(is_over && after < RETRY_WINDOW);
    assert!(!failing(Retry::Relay(None)).await.0);
}

#[test]
fn the_relay_decides_how_long_to_wait() {
    let mut backoff = RelayBackoff::new();
    let asked = Duration::from_secs(900);
    assert_eq!(backoff.delay(Retry::Relay(Some(900_000))), asked);
    let second = backoff.delay(Retry::Relay(Some(1)));
    assert!((Duration::from_millis(1600)..=Duration::from_millis(2400)).contains(&second));
    for _ in 0..20 {
        backoff.delay(Retry::Local);
    }
    assert_eq!(backoff.delay(Retry::Local), MAX_RELAY_DELAY);
}

#[tokio::test(start_paused = true)]
async fn recoveries_that_do_not_help_get_rarer() {
    let link = Arc::new(Fake::new(None, false));
    let requests = stream::iter((0..7).map(|count| config(&count.to_string())));
    recover_on_request(link.clone(), Box::pin(requests)).await;
    let expected = [
        "recover 0 at 0",
        "recover 1 at 4",
        "recover 2 at 12",
        "recover 3 at 28",
        "recover 4 at 58",
        "recover 5 at 88",
        "recover 6 at 118",
    ];
    assert_eq!(link.log(), expected);
}

#[tokio::test(start_paused = true)]
async fn a_recovery_that_worked_starts_over_with_a_short_cooldown() {
    let mut recovery = Recovery::new();
    let recovered = || std::future::ready(Ok(true));
    assert!(recovery.run(recovered).await.is_ok());
    sleep(Duration::from_secs(12 * 60)).await;
    assert_eq!(recovery.wait(), Duration::ZERO);
    assert_eq!(recovery.cooldown, RECOVERY_COOLDOWN);
}

#[tokio::test(start_paused = true)]
async fn an_ingress_of_another_origin_is_registered_again() {
    let link = Fake::new(None, false);
    *link.ingress.lock().unwrap() = [
        None,
        Some("http://127.0.0.1:3773/".to_owned()),
        Some("http://127.0.0.1:1".to_owned()),
        Some("nothing".to_owned()),
        Some("http://127.0.0.1:3773".to_owned()),
    ]
    .into();
    let link = link.registers([Registration::RecoveryRequired(config("one")), ready()]);
    let watching = tokio::spawn(watch_origin(
        link.clone(),
        "http://127.0.0.1:3773".to_owned(),
    ));
    sleep(Duration::from_secs(30 * 60)).await;
    watching.abort();
    let expected = [
        "look at 1",
        "look at 2",
        "look at 3",
        "register",
        "request one",
        "look at 5",
        "register",
        "look at 9",
        "look at 10",
    ];
    assert_eq!(link.log(), expected);
}
