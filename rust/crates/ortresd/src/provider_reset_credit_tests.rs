use std::sync::{Mutex, MutexGuard, PoisonError};

use futures::StreamExt as _;
use ortres_protocol::Exit;
use tokio::sync::Semaphore;

use super::*;
use crate::provider::claude_reset_credits::{HttpFuture, HttpRequest, HttpResponse};

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Claims that answer `result`, or nothing at all.
struct FakeHttp {
    result: Option<&'static str>,
    requests: Mutex<Vec<HttpRequest>>,
    /// A claim waits for one permit here.
    gate: Arc<Semaphore>,
}

impl ClaudeHttpClient for FakeHttp {
    fn execute(&self, request: HttpRequest) -> HttpFuture {
        lock(&self.requests).push(request);
        let (result, gate) = (self.result, Arc::clone(&self.gate));
        Box::pin(async move {
            gate.acquire().await.expect("open gate").forget();
            let result = result.ok_or("the line dropped")?;
            Ok(HttpResponse {
                status: 200,
                body: json!({ "result": result }).to_string().into_bytes(),
            })
        })
    }
}

impl FakeHttp {
    fn answering(result: Option<&'static str>) -> Arc<Self> {
        Arc::new(Self {
            result,
            requests: Mutex::new(Vec::new()),
            gate: Arc::new(Semaphore::new(100)),
        })
    }

    fn request_ids(&self) -> Vec<String> {
        let requests = lock(&self.requests);
        let id = |request: &HttpRequest| {
            let body = request.body.as_deref().unwrap_or_default();
            let body: Value = serde_json::from_slice(body).expect("a JSON claim");
            body["request_id"].as_str().expect("an id").to_owned()
        };
        requests.iter().map(id).collect()
    }
}

struct Fixture {
    host: Arc<ResetCredits>,
    /// What Node was asked, in order.
    asked: Arc<Mutex<Vec<(String, Value)>>>,
    confirmed: Arc<Semaphore>,
    _home: tempfile::TempDir,
}

/// A login that exists only in a temporary folder.
fn claude_claim(home: &std::path::Path) -> Value {
    let account = home.join(".claude.json");
    std::fs::write(
        home.join(".credentials.json"),
        r#"{"claudeAiOauth":{"accessToken":"fake-token"}}"#,
    )
    .expect("write credentials");
    std::fs::write(&account, r#"{"oauthAccount":{"organizationUuid":"org-1"}}"#)
        .expect("write account");
    json!({
        "driver": "claudeAgent",
        "accountKey": home,
        "configDir": home,
        "accountConfigPath": account,
        "version": "2.1.0",
        "grantId": "grant-1",
    })
}

/// A host whose Node answers a plan with `plan(claim)` and a confirmation with `confirm`; a
/// `None` confirmation never comes.
fn fixture(
    http: Arc<FakeHttp>,
    plan: impl Fn(Value) -> Value + Send + 'static,
    confirm: Option<Value>,
) -> Fixture {
    let home = tempfile::tempdir().expect("temp directory");
    let claim = claude_claim(home.path());
    let node = Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let confirmed = Arc::new(Semaphore::new(0));
    tokio::spawn({
        let (node, asked, confirmed) = (node.clone(), asked.clone(), confirmed.clone());
        async move {
            while let Some(Ok(chunk)) = requests.next().await {
                for request in chunk {
                    let tag = request["tag"].as_str().unwrap_or_default().to_owned();
                    let id = request["id"].as_u64().unwrap_or_default();
                    lock(&asked).push((tag.clone(), request["payload"].clone()));
                    let answer = if tag == PLAN {
                        Some(plan(claim.clone()))
                    } else {
                        confirmed.add_permits(1);
                        confirm.clone()
                    };
                    match answer {
                        Some(answer) => node.answer(id, Exit::Success(answer)),
                        None => node.answer(id, Exit::Failure(Vec::new())),
                    }
                }
            }
        }
    });
    let host = Arc::new(ResetCredits {
        node,
        coordinator: make(),
        http,
        platform: "linux".to_owned(),
        codex: codex_services(),
        in_flight: Flights::default(),
    });
    Fixture {
        host,
        asked,
        confirmed,
        _home: home,
    }
}

fn planned(claim: Value) -> Value {
    json!({ "claim": claim })
}

fn payload() -> Value {
    json!({ "instanceId": "claudeAgent" })
}

fn detail(result: Result<Value, Failure>) -> String {
    match result {
        Err(Failure::Fail(error)) => {
            assert_eq!(error["_tag"], "ProviderSetupError");
            assert_eq!(error["operation"], "consume-reset-credit");
            error["detail"].as_str().unwrap_or_default().to_owned()
        }
        other => panic!("not a refusal: {other:?}"),
    }
}

fn hands_back(result: &Result<Value, Failure>) -> bool {
    matches!(result, Err(Failure::Die(defect)) if defect["_tag"] == "OrtresdDefer")
}

#[tokio::test]
async fn claims_once_and_has_node_refresh_the_limits() {
    let http = FakeHttp::answering(Some("reset"));
    let fixture = fixture(http.clone(), planned, Some(json!({})));
    let answer = fixture.host.clone().answer(&payload()).await;
    assert_eq!(answer.ok(), Some(json!({ "outcome": "reset" })));
    assert_eq!(http.request_ids().len(), 1);
    let asked = lock(&fixture.asked);
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[1].0, CONFIRM);
    assert_eq!(
        asked[1].1,
        json!({ "instanceId": "claudeAgent", "outcome": "reset" })
    );
}

#[tokio::test]
async fn hands_back_only_while_nothing_was_sent() {
    let http = FakeHttp::answering(Some("reset"));
    let no_claim = fixture(http.clone(), |_| json!({}), None);
    assert!(hands_back(&no_claim.host.clone().answer(&payload()).await));
    let unknown = fixture(
        http.clone(),
        |_| json!({ "claim": { "driver": "new" } }),
        None,
    );
    assert!(hands_back(&unknown.host.clone().answer(&payload()).await));
    let gone = ResetCredits {
        node: Arc::new(NodeCalls::default()),
        coordinator: make(),
        http: http.clone(),
        platform: "linux".to_owned(),
        codex: codex_services(),
        in_flight: Flights::default(),
    };
    assert!(hands_back(&Arc::new(gone).answer(&payload()).await));
    assert!(http.request_ids().is_empty());
}

#[tokio::test]
async fn answers_node_s_refusal_and_a_missing_credit_without_a_claim() {
    let http = FakeHttp::answering(Some("reset"));
    let disabled = fixture(
        http.clone(),
        |_| json!({ "refused": { "detail": "This provider is disabled." } }),
        None,
    );
    let answer = disabled.host.clone().answer(&payload()).await;
    assert_eq!(detail(answer), "This provider is disabled.");
    let none = fixture(http.clone(), |_| json!({ "claim": null }), Some(json!({})));
    let answer = none.host.clone().answer(&payload()).await;
    assert_eq!(answer.ok(), Some(json!({ "outcome": "noCredit" })));
    assert!(http.request_ids().is_empty());
}

#[tokio::test]
async fn an_unanswered_claim_keeps_its_id_also_for_the_request_node_answers() {
    let http = FakeHttp::answering(None);
    let fixture = fixture(http.clone(), planned, Some(json!({})));
    let answer = fixture.host.clone().answer(&payload()).await;
    assert_eq!(detail(answer), "Claude could not redeem the reset.");
    let claim = claude_claim(fixture._home.path());
    let from_node = json!({ "instanceId": "claudeAgent", "claim": claim });
    let answer = fixture.host.clone().answer_node(&from_node).await;
    assert_eq!(detail(answer), "Claude could not redeem the reset.");
    let ids = http.request_ids();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0], ids[1]);
}

#[tokio::test]
async fn a_client_that_goes_away_does_not_cut_a_claim() {
    let http = Arc::new(FakeHttp {
        result: Some("reset"),
        requests: Mutex::new(Vec::new()),
        gate: Arc::new(Semaphore::new(0)),
    });
    let fixture = fixture(http.clone(), planned, Some(json!({})));
    let host = fixture.host.clone();
    let client = tokio::spawn(async move { host.answer(&payload()).await });
    while lock(&http.requests).is_empty() {
        tokio::task::yield_now().await;
    }
    client.abort();
    assert!(client.await.is_err());
    http.gate.add_permits(1);
    let confirmed = tokio::time::timeout(Duration::from_secs(30), fixture.confirmed.acquire());
    confirmed.await.expect("in time").expect("open").forget();
    assert_eq!(http.request_ids().len(), 1);
}

#[tokio::test]
async fn a_click_while_a_claim_is_on_its_way_sends_no_second_claim() {
    let http = Arc::new(FakeHttp {
        result: Some("reset"),
        requests: Mutex::new(Vec::new()),
        gate: Arc::new(Semaphore::new(0)),
    });
    let fixture = fixture(http.clone(), planned, Some(json!({})));
    let claim = claude_claim(fixture._home.path());
    let from_node = json!({ "instanceId": "claudeAgent", "claim": claim });
    let (host, first) = (fixture.host.clone(), from_node.clone());
    let gone = tokio::spawn(async move { host.answer_node(&first).await });
    while lock(&http.requests).is_empty() {
        tokio::task::yield_now().await;
    }
    gone.abort();
    assert!(gone.await.is_err());
    let host = fixture.host.clone();
    let again = tokio::spawn(async move { host.answer_node(&from_node).await });
    // The second click joins before the answer comes.
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    http.gate.add_permits(2);
    let answer = tokio::time::timeout(Duration::from_secs(30), again).await;
    let answer = answer.expect("in time").expect("joined");
    assert_eq!(answer.ok(), Some(json!({ "outcome": "reset" })));
    assert_eq!(http.request_ids().len(), 1);
}

#[tokio::test]
async fn says_so_when_a_reset_s_new_limits_are_not_confirmed() {
    let applied =
        "The reset was applied, but Claude could not confirm the new limits. Refresh to check.";
    let http = FakeHttp::answering(Some("reset"));
    let unanswered = fixture(http.clone(), planned, None);
    let answer = unanswered.host.clone().answer(&payload()).await;
    assert_eq!(detail(answer), applied);
    let refusing = fixture(
        http,
        planned,
        Some(json!({ "refused": { "detail": "stale" } })),
    );
    let answer = refusing.host.clone().answer(&payload()).await;
    assert_eq!(detail(answer), "stale");
}

#[tokio::test]
async fn starts_the_codex_node_named_for_a_codex_claim() {
    let http = FakeHttp::answering(Some("reset"));
    let fixture = fixture(http, planned, None);
    let commands = Arc::new(Mutex::new(Vec::new()));
    let mut codex = codex_services();
    codex.open_app_server = Arc::new({
        let commands = commands.clone();
        move |command| {
            lock(&commands).push((command.command, command.args));
            Err(std::io::Error::other("fake"))
        }
    });
    let host = Arc::new(ResetCredits {
        node: fixture.host.node.clone(),
        coordinator: make(),
        http: fixture.host.http.clone(),
        platform: "linux".to_owned(),
        codex,
        in_flight: Flights::default(),
    });
    let claim = json!({
        "driver": "codex",
        "accountKey": "/fake/codex",
        "binaryPath": "/fake/bin/codex",
        "homePath": "/fake/codex",
        "launchArgs": "",
        "environment": {},
    });
    let answer = host
        .answer_node(&json!({ "instanceId": "codex", "claim": claim }))
        .await;
    assert_eq!(detail(answer), "Codex could not redeem the reset credit.");
    let commands = lock(&commands);
    assert_eq!(commands.len(), 1);
    assert!(commands[0].0.contains("codex"), "{}", commands[0].0);
}

#[test]
fn takes_only_an_instance_s_request_the_contract_takes() {
    assert!(is_valid_input(&json!({ "instanceId": "codex" })));
    assert!(is_valid_input(
        &json!({ "instanceId": "codex", "creditId": "c" })
    ));
    for payload in [
        json!({}),
        json!({ "instanceId": 1 }),
        json!({ "instanceId": "codex", "creditId": " " }),
        json!({ "instanceId": "codex", "creditId": null }),
    ] {
        assert!(!is_valid_input(&payload), "{payload}");
    }
}
