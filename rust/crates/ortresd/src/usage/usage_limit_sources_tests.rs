//! `apps/server/src/usage/UsageLimitSources.test.ts`: every case. The hub is a fake
//! [`CliproxyApi`] (`cliproxy_api_tests.rs` has the real one); the HTTP quota source is a loopback
//! server.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use axum::Router;
use axum::http::HeaderMap;
use axum::routing::get;
use futures::future::{pending, ready};
use pretty_assertions::assert_eq;
use tokio::net::TcpListener;

use super::*;
use crate::server_secret_resolver::{self, SecretProviderDriver, SecretProviderSettings};

const NOW: i64 = 1_794_571_200_000;

type ReadAccounts =
    Box<dyn Fn(CliproxyHub) -> Result<Vec<Value>, UsageLimitSourceError> + Send + Sync>;

struct Hub {
    read: ReadAccounts,
    consumed: Mutex<Vec<(String, String)>>,
}

impl Hub {
    fn new(
        read: impl Fn(CliproxyHub) -> Result<Vec<Value>, UsageLimitSourceError> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            read: Box::new(read),
            consumed: Mutex::default(),
        })
    }

    fn unused() -> Arc<Self> {
        Self::new(|_| panic!("Unexpected network request"))
    }
}

impl CliproxyApi for Hub {
    fn read_accounts(
        &self,
        hub: CliproxyHub,
    ) -> BoxFuture<'_, Result<Vec<Value>, UsageLimitSourceError>> {
        ready((self.read)(hub)).boxed()
    }

    fn consume(
        &self,
        _: CliproxyHub,
        account_id: String,
        credit_id: String,
    ) -> BoxFuture<'_, Result<Value, UsageLimitSourceError>> {
        lock(&self.consumed).push((account_id, credit_id));
        ready(Ok(json!({ "outcome": "reset" }))).boxed()
    }
}

/// Knows one secret.
struct Vault;

impl SecretProviderDriver for Vault {
    fn kind(&self) -> &str {
        "fake"
    }

    fn decode_config(&self, config: &Value) -> Option<Value> {
        Some(config.clone())
    }

    fn is_reference(&self, _: &str) -> bool {
        true
    }

    fn read<'a>(
        &'a self,
        _: &'a Value,
        references: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Vec<Option<String>>> + Send + 'a>> {
        let read =
            |reference: &String| (reference == "cliproxy#key").then(|| "resolved-key".to_owned());
        Box::pin(ready(references.iter().map(read).collect()))
    }
}

fn secrets() -> SecretResolver {
    server_secret_resolver::layer(vec![Arc::new(Vault)], || {
        let homelab = SecretProviderSettings {
            kind: "fake".to_owned(),
            label: "homelab".to_owned(),
            config: json!({}),
        };
        HashMap::from([("homelab".to_owned(), homelab)])
    })
}

type Settings = Arc<Mutex<Value>>;

struct Built {
    sources: Arc<dyn UsageLimitSources>,
    settings: Settings,
    changes: mpsc::UnboundedSender<Value>,
}

fn build(api: Arc<dyn CliproxyApi>, sources: Value) -> Built {
    let settings: Settings = Arc::new(Mutex::new(json!({ "usageLimitSources": sources })));
    let current = settings.clone();
    let (changes, received) = mpsc::unbounded_channel();
    let settings_changes = stream::unfold(received, |mut received| async move {
        Some((received.recv().await?, received))
    });
    let sources = make(UsageLimitSourcesServices {
        api,
        get_settings: Arc::new(move || ready(Some(lock(&current).clone())).boxed()),
        settings_changes: settings_changes.boxed(),
        get_background_activity_settings: Arc::new(|| ready(None).boxed()),
        should_run_scope_work: Arc::new(|_| ready(false).boxed()),
        client: crate::fetch_client::direct_client(),
        secrets: Arc::new(secrets()),
        now_millis: Arc::new(|| NOW),
    });
    Built {
        sources,
        settings,
        changes,
    }
}

fn hub_config(url: &str, management_key: Value) -> Value {
    json!({ "kind": "cliproxy", "url": url, "managementKey": management_key, "enabled": true })
}

// UsageLimitSources.test.ts:27. TypeScript also encodes the snapshots as a config event; the
// fields that schema requires are non-empty strings, which is checked here.
#[tokio::test]
async fn keeps_malformed_source_urls_encodable_for_config_subscribers() {
    let mut named = hub_config("localhost:8317", json!(""));
    named["label"] = json!("Named hub");
    let built = build(
        Hub::unused(),
        json!({
            "local-hub": hub_config("localhost:8317", json!("")),
            "opaque-hub": hub_config("file:///tmp/hub", json!("")),
            "named-hub": named,
            "valid-hub": hub_config("https://hub.test:8317/team-a/management.html", json!("")),
            " ": hub_config("localhost:8317", json!("")),
        }),
    );
    built.sources.refresh().await;
    let snapshots = built.sources.current();
    let all = |key: &str| -> Vec<Option<&str>> {
        snapshots.iter().map(|source| text(source, key)).collect()
    };
    assert_eq!(
        all("label"),
        [
            "local-hub",
            "opaque-hub",
            "Named hub",
            "hub.test:8317",
            "Usage limit source"
        ]
        .map(Some)
    );
    // Only an http(s) hub URL names an endpoint an agent can be sent to.
    let origin = Some("https://hub.test:8317");
    assert_eq!(all("origin"), [None, None, None, origin, None]);
    assert_eq!(snapshots[3]["endpoint"], "https://hub.test:8317/team-a");
    assert_eq!(all("checkedAt"), [Some("2026-11-13T12:00:00.000Z"); 5]);
    assert_eq!(all("error"), [Some("No management key configured."); 5]);
}

// UsageLimitSources.test.ts:112
#[tokio::test]
async fn publishes_validated_http_quotas_as_display_only_accounts() {
    let account = |used_percent: u32| {
        json!({
            "id": "account",
            "label": "External plan",
            "providerInstanceId": "work-codex",
            "windows": [{
                "id": "monthly",
                "kind": "monthly",
                "label": "Monthly",
                "usedPercent": used_percent,
            }],
        })
    };
    let reply = Arc::new(Mutex::new(String::new()));
    let respond = |used_percent: u32, padding: usize| {
        let body = json!({ "version": 1, "accounts": [account(used_percent)] });
        *lock(&reply) = format!("{body}{}", " ".repeat(padding));
    };
    let served = reply.clone();
    let app = Router::new().route(
        "/v1",
        get(move |headers: HeaderMap| {
            assert_eq!(headers["authorization"], "Bearer test-token");
            ready(lock(&served).clone())
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    respond(35, 0);
    let config =
        json!({ "kind": "http", "url": url, "managementKey": "test-token", "enabled": true });
    let built = build(Hub::unused(), json!({ "quota": config }));
    let refreshed = async || {
        built.sources.refresh().await;
        built.sources.current().remove(0)
    };

    let snapshot = refreshed().await;
    assert_eq!(snapshot["kind"], "http");
    assert_eq!(snapshot["accounts"], json!([]));
    assert_eq!(snapshot["quotaAccounts"], json!([account(35)]));
    assert_eq!(snapshot.get("origin"), None);
    for (used_percent, padding) in [(101, 0), (35, MAX_QUOTA_RESPONSE_BYTES)] {
        respond(used_percent, padding);
        let failed = refreshed().await;
        assert_eq!(failed["accounts"], json!([]));
        assert_eq!(failed["error"], "Could not read the HTTP quota source.");
        assert_eq!(failed.get("quotaAccounts"), None);
    }
    server.abort();
}

// UsageLimitSources.test.ts:188
#[tokio::test]
async fn reads_a_management_key_from_its_secret_provider() {
    let keys = Arc::new(Mutex::new(Vec::new()));
    let seen = keys.clone();
    let hub = Hub::new(move |hub| {
        lock(&seen).push(hub.management_key);
        Ok(Vec::new())
    });
    let key = |reference: &str| json!({ "provider": "homelab", "reference": reference });
    let built = build(
        hub,
        json!({
            "resolved-hub": hub_config("https://resolved.test", key("cliproxy#key")),
            "unresolved-hub": hub_config("https://unresolved.test", key("missing#key")),
        }),
    );
    let mut changes = built.sources.stream_changes();
    let snapshots = loop {
        let next = changes.next().await.unwrap();
        if !next.is_empty() {
            break next;
        }
    };
    let errors: Vec<_> = snapshots
        .iter()
        .map(|source| (text(source, "id").unwrap(), text(source, "error")))
        .collect();
    assert_eq!(
        errors,
        [
            ("resolved-hub", None),
            (
                "unresolved-hub",
                Some("Could not read the management key from its secret provider.")
            ),
        ]
    );
    assert_eq!(*lock(&keys), ["resolved-key"]);
}

struct Login {
    refused: bool,
    workspace: &'static str,
    lists_identity: bool,
}

// UsageLimitSources.test.ts:254
#[tokio::test]
async fn keeps_an_accounts_last_good_reading_when_the_hubs_next_read_of_it_is_refused() {
    let login = Arc::new(Mutex::new(Login {
        refused: true,
        workspace: "account-a",
        lists_identity: true,
    }));
    let listed = login.clone();
    let hub = Hub::new(move |_| {
        let login = lock(&listed);
        let mut account = json!({ "id": "first.json", "driver": "codex" });
        if login.lists_identity {
            account["email"] = json!("first@example.com");
            account["workspaceId"] = json!(login.workspace);
        }
        account["usageLimits"] = if login.refused {
            json!({ "windows": [], "unavailable": { "reason": "probeFailed" } })
        } else {
            json!({ "windows": [{ "id": "weekly", "usedPercent": 78 }] })
        };
        Ok(vec![account])
    });
    let config = hub_config("http://hub.test:8317", json!("management-secret"));
    let built = build(hub, json!({ "hub": config }));
    let read = async || {
        built.sources.refresh().await;
        built.sources.current()[0]["accounts"][0]["usageLimits"].clone()
    };
    let unread = json!({ "windows": [], "unavailable": { "reason": "probeFailed" } });

    // Nothing to keep yet: the account stays listed as unreadable.
    assert_eq!(read().await, unread);
    lock(&login).refused = false;
    let good = read().await;
    assert_eq!(good["windows"][0]["usedPercent"], 78);
    lock(&login).refused = true;
    assert_eq!(read().await, good);
    // The same auth file now holds another login, whose reading is unknown.
    lock(&login).workspace = "account-b";
    assert_eq!(read().await, unread);
    // A file that lists no login cannot show whether the next one is the same.
    lock(&login).lists_identity = false;
    lock(&login).refused = false;
    read().await;
    lock(&login).refused = true;
    assert_eq!(read().await, unread);
}

fn at(hours: i64) -> String {
    crate::iso::format((NOW + hours * 3_600_000) as f64).unwrap()
}

fn spent(id: &str, hours: i64) -> Value {
    json!({
        "id": id,
        "kind": "weekly",
        "label": id,
        "usedPercent": 100,
        "resetsAt": at(hours),
    })
}

/// A `claudeAgent` account with `windows`.
fn account(windows: Value) -> Value {
    json!({ "driver": "claudeAgent", "usageLimits": { "checkedAt": at(0), "windows": windows } })
}

fn account_of(driver: &str, models: Value, windows: Value) -> Value {
    let mut account = account(windows);
    account["driver"] = json!(driver);
    if !models.is_null() {
        account["models"] = models;
    }
    account
}

fn hub(accounts: Vec<Value>) -> Value {
    json!({
        "id": "hub",
        "kind": "cliproxy",
        "label": "hub",
        "checkedAt": at(0),
        "accounts": accounts,
    })
}

// UsageLimitSources.test.ts:388
#[test]
fn hub_pool_reset() {
    let claude = "claude-haiku-5-5";
    let mut no_reset = spent("five_hour", 1);
    no_reset.as_object_mut().unwrap().remove("resetsAt");
    let mut unavailable = account(json!([]));
    unavailable["usageLimits"]["unavailable"] = json!({ "reason": "probeFailed" });
    let none = Value::Null;
    for (name, accounts, model, expected) in [
        (
            "earliest refill when every account is spent, each at its latest spent window",
            vec![
                account(json!([spent("five_hour", 1), spent("seven_day", 3)])),
                account(json!([spent("five_hour", 2)])),
                account_of("codex", none.clone(), json!([])),
            ],
            claude,
            Some(2),
        ),
        (
            "unknown while an account still has room",
            vec![account(json!([spent("five_hour", 1)])), account(json!([]))],
            claude,
            None,
        ),
        (
            "unknown while an account could not be read",
            vec![account(json!([spent("five_hour", 1)])), unavailable],
            claude,
            None,
        ),
        (
            "unknown when a spent window has no reset",
            vec![account(json!([no_reset]))],
            claude,
            None,
        ),
        (
            "unknown when a spent window already reset",
            vec![account(json!([spent("five_hour", 0)]))],
            claude,
            None,
        ),
        (
            "a model-scoped weekly window blocks only its own model",
            vec![account(json!([spent("seven_day_fable", 5)]))],
            claude,
            None,
        ),
        (
            "a model-scoped weekly window blocks its own model",
            vec![account(json!([spent("seven_day_fable", 5)]))],
            "claude-fable-5-2",
            Some(5),
        ),
        (
            "no account of the driver",
            vec![account_of(
                "codex",
                none.clone(),
                json!([spent("five_hour", 1)]),
            )],
            claude,
            None,
        ),
        (
            "an account of another driver the hub routes the model to counts",
            vec![
                account_of(
                    "codex",
                    json!(["gpt-5.6-sol"]),
                    json!([spent("five_hour", 3)]),
                ),
                account_of("claudeAgent", json!(["claude-sonnet-4-6"]), json!([])),
            ],
            "gpt-5.6-sol",
            Some(3),
        ),
        (
            "an account that lists no models is left out of an alias",
            vec![
                account(json!([spent("five_hour", 1)])),
                account_of("claudeAgent", json!([]), json!([])),
            ],
            "opus",
            Some(1),
        ),
        (
            "a spent Gemini quota does not hold back Claude on Antigravity",
            vec![account_of(
                "antigravity",
                json!(["claude-opus-4-6-thinking"]),
                json!([spent("3p-5h", 1), spent("gemini-5h", 24)]),
            )],
            "claude-opus-4-6-thinking",
            Some(1),
        ),
        (
            "a hub thinking suffix routes by its base model",
            vec![
                account_of("codex", json!(["gpt-5.2"]), json!([spent("five_hour", 3)])),
                account_of("claudeAgent", json!(["claude-sonnet-4-6"]), json!([])),
            ],
            "gpt-5.2(high)",
            Some(3),
        ),
        (
            "a prefixed Gemini model is held back by the Gemini quota",
            vec![account_of(
                "antigravity",
                json!(["ag/gemini-3.1-pro-high"]),
                json!([spent("3p-5h", 1), spent("gemini-5h", 24)]),
            )],
            "ag/gemini-3.1-pro-high",
            Some(24),
        ),
        (
            "an alias of unknown family is held back by every Antigravity quota",
            vec![account_of(
                "antigravity",
                json!(["fast"]),
                json!([spent("gemini-5h", 24)]),
            )],
            "fast",
            Some(24),
        ),
        (
            "an own-driver account whose model list was unread still counts",
            vec![
                account(json!([spent("five_hour", 1)])),
                account_of(
                    "antigravity",
                    json!(["claude-sonnet-4-6"]),
                    json!([spent("3p-5h", 8)]),
                ),
            ],
            "claude-sonnet-4-6",
            Some(1),
        ),
        (
            "an Argon model waits only for the Argon quota",
            vec![account_of(
                "antigravity",
                json!(["gemini-4-argon-high"]),
                json!([
                    spent("gemini-argon-5h", 2),
                    spent("gemini-carbon-weekly", 96)
                ]),
            )],
            "gemini-4-argon-high",
            Some(2),
        ),
    ] {
        assert_eq!(
            hub_pool_reset_at(&[hub(accounts)], "claudeAgent", Some(model), NOW),
            expected.map(at),
            "{name}"
        );
    }
}

struct FakeSources {
    current: Mutex<Vec<Value>>,
    refreshed: Vec<Value>,
    stalls: bool,
}

impl UsageLimitSources for FakeSources {
    fn current(&self) -> Vec<Value> {
        lock(&self.current).clone()
    }

    fn stream_changes(&self) -> BoxStream<'static, Vec<Value>> {
        panic!("not used")
    }

    fn refresh(&self) -> BoxFuture<'_, ()> {
        if self.stalls {
            return pending().boxed();
        }
        lock(&self.current).clone_from(&self.refreshed);
        ready(()).boxed()
    }

    fn consume_reset_credit(
        &self,
        _: UsageLimitSourceConsumeResetCreditInput,
    ) -> BoxFuture<'_, Result<Value, UsageLimitSourceError>> {
        panic!("not used")
    }
}

// UsageLimitSources.test.ts:526. The clock cannot be moved, so the stalled lookup gets a shorter
// limit than the 5 seconds of `layerResetFallback`.
#[tokio::test]
async fn the_reset_fallback_refreshes_its_hub_and_a_stalled_hub_cannot_hold_the_failure() {
    let source = |used_percent: u32| {
        let mut window = spent("five_hour", 2);
        window["usedPercent"] = json!(used_percent);
        let mut source = hub(vec![account(json!([window]))]);
        source["origin"] = json!("http://hub.test");
        source
    };
    let lookup = async |stalls: bool, endpoint: &str| {
        let sources = FakeSources {
            current: Mutex::new(vec![source(99)]),
            refreshed: vec![source(100)],
            stalls,
        };
        let mut fallback = layer_reset_fallback(Arc::new(sources), Arc::new(|| NOW));
        let settings = fallback.0.as_mut().unwrap();
        assert_eq!(settings.refresh_timeout, Duration::from_secs(5));
        if stalls {
            settings.refresh_timeout = Duration::from_millis(1);
        }
        fallback.reset_at("claudeAgent", endpoint, None).await
    };
    // The last poll saw room; the account was spent after it.
    assert_eq!(lookup(false, "http://hub.test").await, Some(at(2)));
    assert_eq!(lookup(true, "http://hub.test").await, None);
    assert_eq!(lookup(false, "http://other.test").await, None);
    let default = UsageLimitResetFallback::default();
    let unset = default.reset_at("claudeAgent", "http://hub.test", None);
    assert_eq!(unset.await, None);
}

#[tokio::test]
async fn redeems_a_credit_and_reads_its_hub_again() {
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let hub = Hub::new(move |_| {
        let read = count.fetch_add(1, Ordering::SeqCst);
        Ok(vec![json!({ "id": format!("read-{read}") })])
    });
    let mut disabled = hub_config("http://off.test", json!("key"));
    disabled["enabled"] = json!(false);
    let built = build(
        hub.clone(),
        json!({
            "hub": hub_config("http://hub.test", json!("key")),
            "keyless": hub_config("http://keyless.test", json!("")),
            "disabled": disabled,
        }),
    );
    built.sources.refresh().await;
    let before = reads.load(Ordering::SeqCst);
    let consume = |source_id: &str| {
        built
            .sources
            .consume_reset_credit(UsageLimitSourceConsumeResetCreditInput {
                source_id: source_id.to_owned(),
                account_id: "account".to_owned(),
                credit_id: "credit".to_owned(),
            })
    };
    assert_eq!(consume("hub").await, Ok(json!({ "outcome": "reset" })));
    assert_eq!(
        *lock(&hub.consumed),
        [("account".to_owned(), "credit".to_owned())]
    );
    assert_eq!(
        built.sources.current()[0]["accounts"][0]["id"],
        format!("read-{before}")
    );
    for (source_id, detail) in [
        ("disabled", "The usage limit source is missing or disabled."),
        ("gone", "The usage limit source is missing or disabled."),
        ("keyless", "No management key configured."),
    ] {
        assert_eq!(consume(source_id).await, Err(source_error(detail)));
    }
}

#[tokio::test]
async fn reads_the_sources_again_when_their_settings_change() {
    let failing = Arc::new(AtomicBool::new(false));
    let fails = failing.clone();
    let built = build(
        Hub::new(move |_| {
            if fails.load(Ordering::SeqCst) {
                Err(source_error("The hub did not answer within 15 seconds."))
            } else {
                Ok(Vec::new())
            }
        }),
        json!({}),
    );
    let mut changes = built.sources.stream_changes();
    assert_eq!(changes.next().await, Some(Vec::new()));
    let config = hub_config("http://hub.test", json!("key"));
    let settings = json!({ "usageLimitSources": { "hub": config } });
    lock(&built.settings).clone_from(&settings);
    built.changes.send(settings).unwrap();
    assert_eq!(changes.next().await.unwrap()[0]["accounts"], json!([]));
    failing.store(true, Ordering::SeqCst);
    built.sources.refresh().await;
    assert_eq!(
        changes.next().await.unwrap()[0]["error"],
        "The hub did not answer within 15 seconds."
    );
}

#[test]
fn drops_the_management_page_from_a_hub_path() {
    for (pathname, expected) in [
        ("/", ""),
        ("/team-a/", "/team-a"),
        ("/team-a/Management.HTML//", "/team-a"),
        ("/management.html", ""),
        ("/x//management.html", "/x/"),
        ("/management.html/more", "/management.html/more"),
    ] {
        assert_eq!(hub_path(pathname), expected);
    }
}
