//! The diagnoses against those of Node (rust/fixtures/golden/connect/relay.json), and what
//! `ConnectReachability.test.ts` tests of a cloudflared that only believes to be connected.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicI64, Ordering};

use futures::stream;
use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::sync::Semaphore;

use super::*;

#[test]
fn says_what_node_says() {
    let golden: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/golden/connect/relay.json"
    ))
    .unwrap();
    let checked_at = golden["checkedAt"].as_str().unwrap();
    let diagnoses = golden["diagnoses"].as_array().unwrap();
    assert_eq!(diagnoses.len(), 211);
    for diagnosis in diagnoses {
        let known = &diagnosis["facts"];
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let connector = &known["connector"];
        let endpoint = &known["endpoint"];
        let facts = ReachabilityFacts {
            is_tunnel_configured: known["managedTunnelConfigured"].as_bool().unwrap(),
            connector: connector.is_object().then(|| ConnectorFacts {
                pid: 1,
                ready_connections: connector["readyConnections"].as_f64(),
                hostname: text(&connector["hostname"]),
                origin: None,
                protocol: text(&connector["protocol"]),
            }),
            endpoint: endpoint["kind"].as_str().map(|kind| match kind {
                "status" => EndpointProbe::Status {
                    status: u16::try_from(endpoint["status"].as_u64().unwrap()).unwrap(),
                    cloudflare_error: text(&endpoint["cloudflareError"]),
                },
                "dns_failed" => EndpointProbe::DnsFailed {
                    exists_publicly: endpoint["existsPublicly"].as_bool(),
                },
                "timeout" => EndpointProbe::Timeout,
                _ => EndpointProbe::NetworkError,
            }),
            is_edge_reachable: known["edgeReachable"].as_bool(),
            exit_node: known["exitNode"].is_object().then(|| TailscaleExitNode {
                name: text(&known["exitNode"]["name"]),
                online: true,
            }),
        };
        let result = classify(&facts, checked_at.to_owned());
        assert_eq!(
            serde_json::to_string(&result).unwrap(),
            diagnosis["answer"].as_str().unwrap(),
            "{known}"
        );
        assert_eq!(format_result(&result), diagnosis["text"], "{known}");
        let answer = serde_json::to_value(&result).unwrap();
        assert_eq!(Reachability::decode(&answer), Some(result), "{known}");
    }
}

type Answer = Result<(u16, &'static str), &'static str>;

struct Fake {
    pid: u32,
    /// Asked for the environment in turn; the last one stays.
    answers: Mutex<VecDeque<Answer>>,
    /// An answer waits for a permit where there is one to wait for.
    held: Mutex<VecDeque<Arc<Semaphore>>>,
    dns: &'static str,
    asked: Mutex<Vec<String>>,
    restarts: Mutex<Vec<bool>>,
    /// Lets a restart go on.
    restart_turn: Semaphore,
    now: AtomicI64,
}

struct Watched(Arc<Fake>);

impl WatchedConnector for Watched {
    fn inspect(&self) -> BoxFuture<'static, Option<ConnectorFacts>> {
        let facts = ConnectorFacts {
            pid: self.0.pid,
            ready_connections: Some(4.0),
            hostname: Some("one.example.test".to_owned()),
            origin: None,
            protocol: Some("quic".to_owned()),
        };
        std::future::ready(Some(facts)).boxed()
    }

    fn restart(&self, pid: u32, still_dead: BoxFuture<'static, bool>) -> BoxFuture<'static, bool> {
        let fake = Arc::clone(&self.0);
        async move {
            assert_eq!(pid, fake.pid);
            fake.restart_turn.acquire().await.unwrap().forget();
            let is_restarted = still_dead.await;
            fake.restarts.lock().unwrap().push(is_restarted);
            is_restarted
        }
        .boxed()
    }
}

fn checks(answers: &[Answer], dns: &'static str) -> (Arc<ConnectReachability>, Arc<Fake>) {
    let fake = Arc::new(Fake {
        pid: 7,
        answers: Mutex::new(answers.iter().copied().collect()),
        held: Mutex::default(),
        dns,
        asked: Mutex::default(),
        restarts: Mutex::default(),
        restart_turn: Semaphore::new(Semaphore::MAX_PERMITS),
        now: AtomicI64::new(1_800_000_000_000),
    });
    let secrets = Arc::new(ServerSecretStore::in_memory());
    secrets.set(CLOUD_ENDPOINT_RUNTIME_CONFIG, b"{}").unwrap();
    let (world, clock) = (Arc::clone(&fake), Arc::clone(&fake));
    let http: HttpClient = Arc::new(move |request| {
        world.asked.lock().unwrap().push(request.url.clone());
        let is_dns = request.url.starts_with(PUBLIC_DNS_OVER_HTTPS);
        let answer = if is_dns {
            Ok((200, world.dns))
        } else {
            let mut answers = world.answers.lock().unwrap();
            let next = *answers.front().unwrap();
            if answers.len() > 1 {
                answers.pop_front();
            }
            next
        };
        let gate = world.held.lock().unwrap().pop_front();
        async move {
            if let Some(gate) = gate {
                gate.acquire().await.unwrap().forget();
            }
            let (status, body) = answer?;
            Ok(HttpResponse {
                status,
                headers: HashMap::new(),
                body: stream::iter([Ok(body.as_bytes().to_vec())]).boxed(),
            })
        }
        .boxed()
    });
    let checks = ConnectReachability::new(ReachabilityDeps {
        connector: Arc::new(Watched(Arc::clone(&fake))),
        secrets,
        http,
        opens_tcp: Arc::new(|_, _| std::future::ready(true).boxed()),
        read_exit_node: Arc::new(|| std::future::ready(None).boxed()),
        now: Arc::new(move || clock.now.load(Ordering::SeqCst)),
    });
    (checks, fake)
}

const DEAD: Answer = Ok((530, r#"{"error_code":1033}"#));
const HEALTHY: Answer = Ok((200, "{}"));

impl Fake {
    /// Both clocks: the one that dates checks, and tokio's.
    async fn pass(&self, duration: Duration) {
        let ms = i64::try_from(duration.as_millis()).unwrap();
        self.now.fetch_add(ms, Ordering::SeqCst);
        sleep(duration).await;
        // What woke up then runs before the test goes on.
        sleep(Duration::from_millis(1)).await;
    }

    fn restarts(&self) -> Vec<bool> {
        self.restarts.lock().unwrap().clone()
    }
}

const MINUTE: Duration = Duration::from_secs(60);

#[tokio::test(start_paused = true)]
async fn a_dead_connector_is_restarted_once_it_lasts_and_less_often_after_that() {
    let (checks, fake) = checks(&[DEAD], "");
    let result = checks.check().await;
    assert_eq!(result.cause(), Some("no_connector"));
    assert_eq!(checks.latest(), Some(result));
    fake.pass(MINUTE).await;
    checks.check().await;
    assert!(fake.restarts().is_empty());
    // The check that confirms the streak comes by itself.
    fake.pass(MINUTE).await;
    assert_eq!(fake.restarts(), [true]);

    checks.check().await;
    fake.pass(3 * MINUTE).await;
    checks.check().await;
    assert_eq!(fake.restarts(), [true]);
    fake.pass(MINUTE).await;
    assert_eq!(fake.restarts(), [true, true]);
}

#[tokio::test(start_paused = true)]
async fn a_healthy_check_ends_the_streak() {
    let (checks, fake) = checks(&[DEAD, HEALTHY, DEAD], "");
    checks.check().await;
    checks.check().await;
    let asked = fake.asked.lock().unwrap().len();
    // Nothing is confirmed any more.
    fake.pass(2 * MINUTE).await;
    assert_eq!(fake.asked.lock().unwrap().len(), asked);
    checks.check().await;
    assert!(fake.restarts().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_healthy_check_that_ends_while_the_restart_waits_calls_it_off() {
    let (checks, fake) = checks(&[DEAD, HEALTHY, DEAD], "");
    fake.restart_turn.forget_permits(Semaphore::MAX_PERMITS);
    checks.check().await;
    // The slow check must not time out before the streak is confirmed.
    let last = Duration::from_secs(5);
    fake.pass(2 * MINUTE - last).await;
    let gate = Arc::new(Semaphore::new(0));
    fake.held.lock().unwrap().push_back(Arc::clone(&gate));
    let slow = tokio::spawn({
        let checks = Arc::clone(&checks);
        async move { checks.check().await }
    });
    fake.pass(last).await;
    assert_eq!(fake.asked.lock().unwrap().len(), 3);
    gate.add_permits(1);
    // It started before the check that restarts, whose result therefore stays.
    assert_eq!(slow.await.unwrap().cause(), None);
    assert_eq!(checks.latest().unwrap().cause(), Some("no_connector"));
    fake.restart_turn.add_permits(1);
    fake.pass(Duration::ZERO).await;
    assert_eq!(fake.restarts(), [false]);
}

#[tokio::test(start_paused = true)]
async fn a_name_that_does_not_resolve_is_looked_up_in_public_dns() {
    for (code, dns, expected) in [
        ("ENOTFOUND", r#"{"Status":0}"#, Some(true)),
        ("ENOTFOUND", r#"{"Status":3}"#, Some(false)),
        ("ENOTFOUND", r#"{"Status":2}"#, None),
        ("ENOTFOUND", "", None),
        ("EAI_AGAIN", r#"{"Status":0}"#, None),
    ] {
        let (checks, fake) = checks(&[Err(code)], dns);
        let probe = checks.probe_endpoint("one.example.test").await;
        let exists_publicly = expected;
        assert_eq!(probe, EndpointProbe::DnsFailed { exists_publicly });
        let asked = fake.asked.lock().unwrap();
        assert_eq!(asked.len(), if code == "ENOTFOUND" { 2 } else { 1 });
        if let Some(url) = asked.get(1) {
            assert_eq!(
                url,
                "https://1.1.1.1/dns-query?name=one.example.test&type=A"
            );
        }
    }
    let (checks, _) = checks(&[Err("ECONNREFUSED")], "");
    let probe = checks.probe_endpoint("one.example.test").await;
    assert_eq!(probe, EndpointProbe::NetworkError);
}

#[tokio::test(start_paused = true)]
async fn a_check_follows_a_change_once_it_settled() {
    let (checks, fake) = checks(&[HEALTHY], "");
    let changes = stream::iter([(); 4]).chain(stream::pending());
    let watching = tokio::spawn(check_on_change(Arc::clone(&checks), changes.boxed()));
    fake.pass(Duration::from_secs(2)).await;
    assert!(checks.latest().is_none());
    fake.pass(Duration::from_secs(2)).await;
    assert_eq!(fake.asked.lock().unwrap().len(), 1);
    watching.abort();
    let expected = json!({
        "status": "reachable",
        "checkedAt": "2027-01-15T08:00:04.000Z",
        "readyConnections": 4,
        "protocol": "quic",
    });
    assert_eq!(json!(checks.latest()), expected);
}
