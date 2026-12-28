//! `apps/server/src/usage/cliproxyApi.test.ts`: every case, over a fake hub. Nothing here opens a
//! socket.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::future::ready;
use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_github::server_git_hub_rest::HttpResponse;

const KEY: &str = "management-secret";
const NOW: i64 = 1_788_710_400_000;

fn hub_at(url: &str) -> CliproxyHub {
    CliproxyHub {
        url: url.to_owned(),
        management_key: KEY.to_owned(),
    }
}

fn hub() -> CliproxyHub {
    hub_at("http://hub.test:8317")
}

fn accounts() -> Value {
    json!([
        {
            "id": "first.json",
            "auth_index": "a",
            "provider": "codex",
            "email": "first@example.com",
            "id_token": { "chatgpt_account_id": "account-a" },
        },
        {
            "id": "second.json",
            "auth_index": "b",
            "provider": "codex",
            "email": "second@example.com",
            "id_token": { "chatgpt_account_id": "account-b" },
        },
    ])
}

/// The first account of [`accounts`], with these fields over its own.
fn first_with(fields: &Value) -> Value {
    let mut account = accounts()[0].take();
    for (name, value) in fields.as_object().unwrap() {
        account[name] = value.clone();
    }
    json!([account])
}

fn credit(id: &str, expires_at: &str, status: &str) -> Value {
    json!({
        "id": id,
        "expires_at": expires_at,
        "status": status,
        "reset_type": "codex_rate_limits",
    })
}

type Upstream = Box<dyn Fn(&Value) -> (u16, Value) + Send + Sync>;

fn upstream(request: &Value) -> (u16, Value) {
    let url = request["url"].as_str().unwrap();
    let body = if url.ends_with("/consume") {
        json!({ "code": "reset" })
    } else if url.ends_with("/rate-limit-reset-credits") {
        json!({ "credits": [
            credit("later", "2099-02-01T00:00:00Z", "available"),
            credit("first", "2099-01-01T00:00:00Z", "available"),
            credit("expired", "2000-01-01T00:00:00Z", "available"),
            credit("used", "2099-01-01T00:00:00Z", "redeemed"),
        ] })
    } else {
        json!({
            "plan_type": "pro",
            "rate_limit": { "secondary_window": {
                "used_percent": 78,
                "reset_at": 4_070_908_800_i64,
                "limit_window_seconds": 604_800,
            } },
        })
    };
    (200, body)
}

struct Fixture {
    accounts: Value,
    upstream: Upstream,
    cooldown_status: u16,
    /// The models of each auth file; others answer 404.
    models: Value,
}

impl Default for Fixture {
    fn default() -> Self {
        Self {
            accounts: accounts(),
            upstream: Box::new(upstream),
            cooldown_status: 200,
            models: json!({}),
        }
    }
}

struct Request {
    path: String,
    body: Value,
}

struct Test {
    api: HubApi,
    requests: Arc<Mutex<Vec<Request>>>,
}

fn respond(status: u16, body: &Value) -> HttpResponse {
    let body = body.to_string().into_bytes();
    HttpResponse {
        status,
        headers: Default::default(),
        body: stream::iter([Ok(body)]).boxed(),
    }
}

fn api(client: HttpClient) -> HubApi {
    HubApi::new(client, Arc::new(|| NOW))
}

impl Fixture {
    fn start(self) -> Test {
        let requests: Arc<Mutex<Vec<Request>>> = Arc::default();
        let seen = Arc::clone(&requests);
        let client: HttpClient = Arc::new(move |request| {
            let bearer = ("authorization".to_owned(), format!("Bearer {KEY}"));
            assert!(request.headers.contains(&bearer));
            let url = Url::parse(&request.url).unwrap();
            let path = url.path().to_owned();
            let body = request.body.as_deref();
            let body = body.map_or(Value::Null, |body| serde_json::from_slice(body).unwrap());
            let (status, answer) = if path.ends_with("/auth-files/models") {
                let (_, name) = url.query_pairs().next().unwrap();
                match self.models.get(&*name) {
                    Some(models) => (200, json!({ "models": models })),
                    None => (404, json!({})),
                }
            } else if path.ends_with("/auth-files") {
                (200, json!({ "files": self.accounts }))
            } else if path.ends_with("/reset-quota") {
                (self.cooldown_status, json!({}))
            } else {
                assert!(path.ends_with("/v0/management/api-call"), "{path}");
                assert_eq!(body["header"]["Authorization"], "Bearer $TOKEN$");
                let (status, answer) = (self.upstream)(&body);
                (
                    200,
                    json!({ "status_code": status, "body": answer.to_string() }),
                )
            };
            seen.lock().unwrap().push(Request { path, body });
            ready(Ok(respond(status, &answer))).boxed()
        });
        Test {
            api: api(client),
            requests,
        }
    }
}

impl Test {
    async fn read(&self) -> Vec<Value> {
        self.api.read_accounts(hub()).await.unwrap()
    }

    async fn consume(&self, account: &str, credit: &str) -> Result<Value, UsageLimitSourceError> {
        let consumed = self
            .api
            .consume(hub(), account.to_owned(), credit.to_owned());
        consumed.await
    }

    fn paths(&self) -> Vec<String> {
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .map(|request| request.path.clone())
            .collect()
    }

    /// `pointer` in the body of each request whose URL or path ends so.
    fn sent(&self, end: &str, pointer: &str) -> Vec<Value> {
        let requests = self.requests.lock().unwrap();
        let matching = requests.iter().filter(|request| {
            let url = request.body["url"].as_str().unwrap_or(&request.path);
            url.ends_with(end)
        });
        matching
            .map(|request| request.body.pointer(pointer).cloned().unwrap_or_default())
            .collect()
    }
}

/// The id and percentage of each window.
fn windows(account: &Value) -> Vec<(&str, f64)> {
    let windows = account["usageLimits"]["windows"].as_array().unwrap();
    let window = |window: &'_ Value| window["usedPercent"].as_f64().unwrap();
    windows
        .iter()
        .map(|each| (each["id"].as_str().unwrap(), window(each)))
        .collect()
}

fn answers(status: u16, body: Value) -> Upstream {
    Box::new(move |_| (status, body.clone()))
}

async fn failure(answer: Result<(u16, Value), &str>) -> String {
    let answer = answer.map_err(str::to_owned);
    let client: HttpClient = Arc::new(move |_| {
        let answer = answer.clone();
        ready(answer.map(|(status, body)| respond(status, &body))).boxed()
    });
    api(client).read_accounts(hub()).await.unwrap_err().detail
}

#[tokio::test]
async fn names_why_the_hub_failed_and_nothing_it_said() {
    let untrusted = failure(Err("UNABLE_TO_GET_ISSUER_CERT_LOCALLY")).await;
    assert_eq!(
        untrusted,
        "The hub's TLS certificate is not trusted (UNABLE_TO_GET_ISSUER_CERT_LOCALLY). If it comes from a private CA, add that CA to NODE_EXTRA_CA_CERTS."
    );
    assert_eq!(
        failure(Err("ECONNREFUSED")).await,
        "The hub request failed (ECONNREFUSED)."
    );
    // A code that is not a short Node error code.
    for error in ["X".repeat(200), "error sending request".to_owned()] {
        assert_eq!(
            failure(Err(&error)).await,
            "The hub management request failed."
        );
    }
    let refused = failure(Ok((401, json!({ "error": "management-secret is wrong" })))).await;
    assert_eq!(refused, "The hub answered with HTTP 401.");
    assert_eq!(
        failure(Ok((200, json!({ "files": "none" })))).await,
        "The hub could not list accounts."
    );
    let invalid = api(Arc::new(|_| panic!("Unexpected request")));
    let invalid = invalid.read_accounts(hub_at("not a url")).await;
    assert_eq!(invalid.unwrap_err().detail, "The hub URL is not valid.");
}

#[tokio::test(start_paused = true)]
async fn gives_up_on_a_silent_hub() {
    let silent = api(Arc::new(|_| futures::future::pending().boxed()));
    let error = silent.read_accounts(hub()).await.unwrap_err();
    assert_eq!(error.detail, "The hub did not answer within 15 seconds.");
}

#[tokio::test]
async fn reads_both_accounts_and_their_earliest_unexpired_credits_without_plugin_endpoints() {
    let test = Fixture::default().start();
    let result = test.read().await;
    let expected = json!({
        "availableCount": 2,
        "nextCreditId": "first",
        "nextExpiresAt": "2099-01-01T00:00:00.000Z",
    });
    for account in &result {
        assert_eq!(account["usageLimits"]["resetCredits"], expected);
    }
    assert_eq!(windows(&result[0]), [("secondary", 78.0)]);
    assert_eq!(result[0]["usageLimits"]["windows"][0]["kind"], "weekly");
    assert_eq!(result[0]["plan"], "ChatGPT Pro 200 Subscription");
    let mut asked = test.sent("/usage", "/auth_index");
    asked.extend(test.sent("-credits", "/auth_index"));
    asked.sort_by_key(ToString::to_string);
    assert_eq!(asked, ["a", "a", "b", "b"]);
    let ids = test.sent("/usage", "/header/Chatgpt-Account-Id");
    assert!(ids.contains(&json!("account-b")), "{ids:?}");
}

#[tokio::test]
async fn sends_the_chat_gpt_account_id_only_to_the_hub_never_to_clients() {
    let result = Fixture::default().start().read().await;
    let workspaces: Vec<_> = result
        .iter()
        .map(|account| &account["workspaceId"])
        .collect();
    let digests = ["account-a", "account-b"].map(provider_workspace_id_digest);
    assert_eq!(workspaces, [&json!(digests[0]), &json!(digests[1])]);
    let text = json!(result).to_string();
    assert!(!text.contains("account-a\"") && !text.contains("account-b\""));
}

#[tokio::test]
async fn names_the_models_the_hub_routes_to_each_account_when_the_hub_lists_them() {
    let mut accounts = accounts();
    let mut third = accounts[1].clone();
    third["id"] = json!("third.json");
    third["auth_index"] = json!("c");
    accounts.as_array_mut().unwrap().push(third);
    let test = Fixture {
        accounts,
        models: json!({ "first.json": [{ "id": "gpt-5.6-sol" }, { "id": " " }], "third.json": [] }),
        ..Fixture::default()
    };
    let result = test.start().read().await;
    let models: Vec<_> = result.iter().map(|account| account.get("models")).collect();
    assert_eq!(
        models,
        [Some(&json!(["gpt-5.6-sol"])), None, Some(&json!([]))]
    );
    assert_eq!(windows(&result[1]).len(), 1);
}

#[tokio::test]
async fn resolves_a_missing_usage_plan_from_current_then_legacy_token_plans() {
    let account = |index: &str, token: Value| json!({ "id": index, "auth_index": index, "provider": "codex", "id_token": token });
    let test = Fixture {
        accounts: json!([
            account(
                "a",
                json!({ "chatgpt_account_id": "a", "plan_type": "free" })
            ),
            account(
                "b",
                json!({ "plan_type": "go", "chatgpt_plan_type": "plus" })
            ),
            account("c", json!({ "chatgpt_plan_type": "free" })),
        ]),
        upstream: Box::new(|request| {
            let mut body = json!({ "rate_limit": { "primary_window": { "used_percent": 12 } } });
            if request["auth_index"] == "a" {
                body["plan_type"] = json!("plus");
            }
            (200, body)
        }),
        ..Fixture::default()
    };
    let result = test.start().read().await;
    let plans: Vec<_> = result
        .iter()
        .map(|account| {
            let kind = &account["usageLimits"]["windows"][0]["kind"];
            (account["plan"].as_str().unwrap(), kind.as_str().unwrap())
        })
        .collect();
    assert_eq!(
        plans,
        [
            ("ChatGPT Plus Subscription", "session"),
            ("ChatGPT Go Subscription", "monthly"),
            ("ChatGPT Free Subscription", "monthly"),
        ]
    );
}

#[tokio::test]
async fn keeps_the_path_of_a_hub_served_under_a_prefix() {
    let prefixed = [
        "/cliproxy",
        "/cliproxy/",
        "/cliproxy/management.html",
        "/cliproxy/management.html/",
        "/cliproxy/MANAGEMENT.HTML",
        "/cliproxy/management.html?tab=accounts",
        "/cliproxy/management.html#accounts",
        "/cliproxy/management.html/?tab=accounts",
        "/cliproxy/management.html/#accounts",
    ]
    .map(|path| (path, "/cliproxy/v0/management/"));
    // This path only ends with the panel's file name.
    let named = (
        "/team-management.html",
        "/team-management.html/v0/management/",
    );
    for (path, prefix) in prefixed.into_iter().chain([named]) {
        let test = Fixture::default().start();
        let hub = hub_at(&format!("https://tools.test{path}"));
        test.api.read_accounts(hub).await.unwrap();
        let paths = test.paths();
        assert!(!paths.is_empty());
        for sent in paths {
            assert!(sent.starts_with(prefix), "{path}: {sent}");
        }
    }
}

#[tokio::test]
async fn keeps_usage_when_the_credits_endpoint_fails() {
    let test = Fixture {
        upstream: Box::new(|request| {
            if request["url"].as_str().unwrap().ends_with("-credits") {
                (503, json!({ "token": "do-not-publish" }))
            } else {
                (
                    200,
                    json!({ "rate_limit": { "primary_window": { "used_percent": 12 } } }),
                )
            }
        }),
        ..Fixture::default()
    };
    let result = test.start().read().await;
    assert_eq!(windows(&result[0]), [("primary", 12.0)]);
    assert_eq!(result[0]["usageLimits"].get("resetCredits"), None);
}

#[tokio::test]
async fn isolates_a_failed_account_and_never_publishes_upstream_error_bodies() {
    let test = Fixture {
        upstream: Box::new(|request| {
            if request["auth_index"] == "a" {
                (401, json!({ "token": "do-not-publish" }))
            } else if request["url"].as_str().unwrap().ends_with("-credits") {
                (200, json!({ "credits": [] }))
            } else {
                (
                    200,
                    json!({ "rate_limit": { "primary_window": { "used_percent": 12 } } }),
                )
            }
        }),
        ..Fixture::default()
    };
    let result = test.start().read().await;
    assert_eq!(
        result[0]["usageLimits"]["unavailable"],
        json!({
            "reason": "probeFailed",
            "message": "The provider refused the hub request (HTTP 401).",
        })
    );
    assert_eq!(result[0]["email"], "first@example.com");
    assert_eq!(windows(&result[1]), [("primary", 12.0)]);
    assert!(!json!(result).to_string().contains("do-not-publish"));
}

async fn read_claude(body: Value) -> Value {
    let test = Fixture {
        accounts: first_with(&json!({ "provider": "claude" })),
        // The usage endpoint answers 429 to requests without a Claude Code user agent.
        upstream: Box::new(move |request| {
            let agent = request["header"]["User-Agent"].as_str().unwrap_or_default();
            let known = agent.starts_with("claude-code/");
            (if known { 200 } else { 429 }, body.clone())
        }),
        ..Fixture::default()
    };
    let mut result = test.start().read().await;
    assert_eq!(result.len(), 1);
    result.remove(0)
}

#[tokio::test]
async fn maps_claude_windows() {
    let scoped = read_claude(json!({
        "five_hour": { "utilization": 10, "resets_at": null },
        "seven_day": { "utilization": 50, "resets_at": "2099-01-01T00:00:00Z" },
        "limits": [{
            "kind": "weekly_scoped",
            "percent": 80,
            "resets_at": null,
            "scope": { "model": { "display_name": "Fable" } },
        }],
    }))
    .await;
    assert_eq!(
        windows(&scoped),
        [
            ("five_hour", 10.0),
            ("seven_day", 50.0),
            ("seven_day_fable", 80.0)
        ]
    );
    assert_eq!(scoped["driver"], "claudeAgent");
    let resets_at = &scoped["usageLimits"]["windows"][1]["resetsAt"];
    assert_eq!(resets_at, "2099-01-01T00:00:00.000Z");

    let no_utilization = read_claude(json!({
        "five_hour": { "utilization": null, "resets_at": null },
        "seven_day": { "utilization": 50, "resets_at": "2099-01-01T00:00:00Z" },
    }))
    .await;
    assert_eq!(windows(&no_utilization), [("seven_day", 50.0)]);
    assert_eq!(no_utilization["usageLimits"].get("unavailable"), None);

    // A window without its reset is not one.
    let malformed = read_claude(json!({ "five_hour": { "utilization": 10 } })).await;
    assert_eq!(
        malformed["usageLimits"]["unavailable"]["message"],
        "The hub could not read this account's usage."
    );
}

#[tokio::test]
async fn keeps_claude_s_monthly_spend_beside_rolling_windows() {
    let money = |amount: u32| json!({ "amount_minor": amount, "currency": "USD", "exponent": 2 });
    let spend = json!({ "enabled": true, "used": money(4_631), "limit": money(50_000) });
    let extra = json!({
        "is_enabled": true,
        "used_credits": 4_631,
        "monthly_limit": 50_000,
        "utilization": 9,
    });
    for (name, budget) in [("spend", spend), ("extra_usage", extra)] {
        let mut body = json!({ "five_hour": { "utilization": 10, "resets_at": null } });
        body[name] = budget;
        let read = read_claude(body).await;
        let windows = windows(&read);
        assert_eq!(windows[0], ("five_hour", 10.0));
        assert_eq!(windows[1].0, "monthly_spend");
        assert!((windows[1].1 - 9.262).abs() < 1e-10, "{name}");
    }
    let disabled = read_claude(json!({
        "five_hour": { "utilization": 10, "resets_at": null },
        "spend": { "enabled": false, "used": null, "limit": null },
        "extra_usage": {
            "is_enabled": false,
            "used_credits": null,
            "monthly_limit": null,
            "utilization": null,
        },
    }))
    .await;
    assert_eq!(windows(&disabled), [("five_hour", 10.0)]);
}

fn xai(upstream: Upstream) -> Test {
    let account = json!({
        "id": "xai.json",
        "auth_index": "x",
        "provider": "xai",
        "email": "x@example.com",
        "project_id": "project-7",
    });
    let fixture = Fixture {
        accounts: json!([account]),
        upstream,
        ..Fixture::default()
    };
    fixture.start()
}

#[tokio::test]
async fn reads_an_xai_account_as_grok_with_grok_cli_headers() {
    let period = json!({ "type": "USAGE_PERIOD_TYPE_WEEKLY", "end": "2099-01-01T00:00:00Z" });
    let config = json!({ "creditUsagePercent": 40, "currentPeriod": period });
    let test = xai(answers(200, json!({ "config": config })));
    let result = test.read().await;
    assert_eq!(result[0]["driver"], "grok");
    assert_eq!(result[0]["email"], "x@example.com");
    assert_eq!(windows(&result[0]), [("subscription", 40.0)]);
    assert_eq!(result[0]["usageLimits"]["windows"][0]["kind"], "weekly");
    let billing = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";
    assert_eq!(test.sent(billing, "/method"), ["GET"]);
    let header = test.sent(billing, "/header").remove(0);
    assert_eq!(header["x-xai-token-auth"], "xai-grok-cli");
    assert_eq!(header["x-grok-client-version"], GROK_CLI_VERSION);
    assert!(
        header["User-Agent"]
            .as_str()
            .unwrap()
            .starts_with("grok-cli/")
    );

    for (status, body) in [
        (403, json!({ "error": "denied" })),
        (200, json!({ "config": "x" })),
    ] {
        let read = xai(answers(status, body)).read().await;
        let reason = &read[0]["usageLimits"]["unavailable"]["reason"];
        assert_eq!(reason, "probeFailed");
    }
}

#[tokio::test]
async fn skips_accounts_of_providers_the_hub_table_does_not_know() {
    let mut accounts = first_with(&json!({ "provider": "claude" }));
    for (index, provider) in [("g", "antigravity"), ("k", "kiro")] {
        let account = json!({ "id": provider, "auth_index": index, "provider": provider });
        accounts.as_array_mut().unwrap().push(account);
    }
    let window = json!({ "five_hour": { "utilization": 1, "resets_at": null } });
    let test = Fixture {
        accounts,
        upstream: answers(200, window),
        ..Fixture::default()
    }
    .start();
    let result = test.read().await;
    let drivers: Vec<_> = result.iter().map(|account| &account["driver"]).collect();
    assert_eq!(drivers, ["claudeAgent"]);
    // The list, one reading and one model list: nothing for the others.
    assert_eq!(test.paths().len(), 3);
    assert_eq!(test.sent("/usage", "/auth_index"), ["a"]);
}

#[tokio::test]
async fn pins_redemption_to_the_displayed_credit_and_clears_only_that_account_s_cooldown() {
    let test = Fixture::default().start();
    for _ in 0..2 {
        let result = test.consume("second.json", "credit-b").await;
        assert_eq!(result, Ok(json!({ "outcome": "reset" })));
    }
    let data = json!({
        "redeem_request_id": "519d5243-011a-5b7b-91f3-44d85f095705",
        "credit_id": "credit-b",
    });
    let data = json!(data.to_string());
    assert_eq!(test.sent("/consume", "/data"), [data.clone(), data]);
    assert_eq!(test.sent("/consume", "/method"), ["POST", "POST"]);
    assert_eq!(test.sent("/reset-quota", "/auth_index"), ["b", "b"]);
}

#[tokio::test]
async fn reports_redemption_success_even_if_cooldown_clearing_fails() {
    let test = Fixture {
        cooldown_status: 404,
        ..Fixture::default()
    }
    .start();
    let result = test.consume("first.json", "credit").await.unwrap();
    assert_eq!(result["outcome"], "reset");
    assert!(result["warning"].as_str().unwrap().contains("cooldown"));
}

#[tokio::test]
async fn answers_the_outcomes_that_redeem_nothing() {
    for (code, outcome) in [
        ("nothing_to_reset", "nothingToReset"),
        ("no_credit", "noCredit"),
    ] {
        let test = Fixture {
            upstream: answers(200, json!({ "code": code })),
            ..Fixture::default()
        }
        .start();
        let result = test.consume("first.json", "credit").await;
        assert_eq!(result, Ok(json!({ "outcome": outcome })));
        assert!(test.sent("/reset-quota", "").is_empty());
    }
    let test = Fixture {
        upstream: answers(200, json!({ "code": "later" })),
        ..Fixture::default()
    };
    let error = test.start().consume("first.json", "credit").await;
    assert_eq!(
        error.unwrap_err().detail,
        "The hub returned an unexpected reset-credit response."
    );
}

#[tokio::test]
async fn skips_disabled_accounts_and_rejects_redemption_on_them() {
    let test = Fixture {
        accounts: first_with(&json!({ "disabled": true })),
        ..Fixture::default()
    }
    .start();
    assert!(test.read().await.is_empty());
    let missing = "The Codex hub account is missing or disabled.";
    for account in ["first.json", "missing.json"] {
        let error = test.consume(account, "credit").await.unwrap_err();
        assert_eq!(error.detail, missing);
    }
    assert_eq!(test.paths(), ["/v0/management/auth-files"; 3]);
}

#[tokio::test]
async fn keeps_the_same_redemption_id_after_an_uncertain_upstream_failure() {
    let attempts = AtomicUsize::new(0);
    let test = Fixture {
        upstream: Box::new(move |_| match attempts.fetch_add(1, Ordering::SeqCst) {
            0 => (503, json!({})),
            _ => (200, json!({ "code": "already_redeemed" })),
        }),
        ..Fixture::default()
    }
    .start();
    let error = test.consume("first.json", "credit").await.unwrap_err();
    assert_eq!(
        error.detail,
        "The provider refused the hub request (HTTP 503)."
    );
    let again = test.consume("first.json", "credit").await;
    assert_eq!(again, Ok(json!({ "outcome": "alreadyRedeemed" })));
    let data = test.sent("/consume", "/data");
    assert_eq!(data[0], data[1]);
    assert_eq!(test.sent("/reset-quota", "/auth_index"), ["a"]);
}
