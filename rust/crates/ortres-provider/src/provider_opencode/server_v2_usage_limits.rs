#![allow(dead_code)]
//! Port of `packages/provider-opencode/src/server/v2/usageLimits.ts`.

use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ortres_shared::js_text::js_trim;
use serde::Deserialize;

use crate::claude_result_failure::iso_from_epoch_ms;
use crate::provider_core::server_usage_limits::{
    MakeUnavailableUsageLimitsInput, MakeUsageLimitsInput, ServerProviderExternalUsage,
    ServerProviderUsageLimits, ServerProviderUsageWindow, clamp_percent,
    make_unavailable_usage_limits, make_usage_limits,
};
use crate::provider_opencode::server_v2_open_code2_client::{
    AuthenticatedHttp, ClientErrorCause, schema_body_json,
};
use crate::provider_opencode::server_v2_open_code2_schema::{
    Schema, array, optional, optional_text, required, text,
};

pub const PROBE_FAILED_MESSAGE: &str = "OpenCode could not read workspace usage.";
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meter {
    percent: f64,
    limited: bool,
    resets_at: f64,
}

#[derive(Debug, Clone, Deserialize)]
struct BudgetModel {
    #[serde(rename = "providerID")]
    provider_id: String,
    #[serde(rename = "modelID")]
    model_id: String,
    name: String,
    spent: Option<f64>,
}

impl BudgetModel {
    fn key(&self) -> String {
        format!("{}/{}", self.provider_id, self.model_id)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Budget {
    id: String,
    limit: f64,
    spent: f64,
    scope: String,
    per: String,
    coverage: String,
    models: Vec<BudgetModel>,
    shared: bool,
    resets_at: f64,
}

#[derive(Debug, Clone, Deserialize)]
struct Workspace {
    id: String,
    name: Option<String>,
    #[serde(rename = "usageURL")]
    usage_url: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GoUsage {
    rolling: Meter,
    weekly: Meter,
    monthly: Meter,
}

#[derive(Debug, Clone, Deserialize)]
struct WorkspaceUsage {
    workspace: Workspace,
    go: Option<GoUsage>,
    budgets: Vec<Budget>,
}

#[derive(Debug, Clone, Deserialize)]
struct ResponseBody {
    data: Option<WorkspaceUsage>,
}

#[derive(Debug, Clone, Deserialize)]
struct Provider {
    id: String,
    #[serde(rename = "integrationID")]
    integration_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Providers {
    data: Vec<Provider>,
}

#[derive(Debug, Clone, Deserialize)]
struct ErrorBody {
    message: String,
}

/// Decodes only the fields T3 needs, independently of the pinned 2.0 client.
static RESPONSE_BODY: LazyLock<Schema> = LazyLock::new(|| {
    let meter = || {
        Schema::Struct(vec![
            required("percent", Schema::Number),
            required("limited", Schema::Boolean),
            required("resetsAt", Schema::DateMs),
        ])
    };
    let model = Schema::Struct(vec![
        text("providerID"),
        text("modelID"),
        text("name"),
        optional("spent", Schema::Number),
    ]);
    let budget = Schema::Struct(vec![
        text("id"),
        required("limit", Schema::Number),
        required("spent", Schema::Number),
        required("scope", Schema::Literals(&["each", "combined"])),
        required("per", Schema::Literals(&["set", "model"])),
        required("coverage", Schema::Literals(&["all", "models"])),
        required("models", array(model)),
        required("shared", Schema::Boolean),
        required("resetsAt", Schema::DateMs),
    ]);
    let workspace = Schema::Struct(vec![text("id"), optional_text("name"), text("usageURL")]);
    let data = Schema::Struct(vec![
        required("workspace", workspace),
        optional(
            "go",
            Schema::Struct(vec![
                required("rolling", meter()),
                required("weekly", meter()),
                required("monthly", meter()),
            ]),
        ),
        required("budgets", array(budget)),
    ]);
    Schema::Struct(vec![
        required("location", Schema::Struct(vec![text("directory")])),
        required(
            "data",
            Schema::Union(vec![Schema::Literal(serde_json::Value::Null), data]),
        ),
    ])
});

static PROVIDERS: LazyLock<Schema> = LazyLock::new(|| {
    let provider = Schema::Struct(vec![text("id"), optional_text("integrationID")]);
    Schema::Struct(vec![required("data", array(provider))])
});

static ERROR_BODY: LazyLock<Schema> = LazyLock::new(|| Schema::Struct(vec![text("message")]));

/// Outer `None` for anything the schema or its struct rejects.
fn decode<Body: serde::de::DeserializeOwned>(schema: &Schema, bytes: &[u8]) -> Option<Body> {
    serde_json::from_value(schema_body_json(schema, bytes).ok()?).ok()
}

fn reset_time(ms: f64) -> String {
    // A JavaScript `Date` drops the fraction; the schema bounds the rest.
    iso_from_epoch_ms(ms.trunc() as i64)
}

fn budget_percent(spent: f64, limit: f64) -> f64 {
    if limit <= 0.0 {
        return 100.0;
    }
    clamp_percent((spent / limit) * 100.0)
}

fn go_windows(go: &GoUsage) -> impl Iterator<Item = ServerProviderUsageWindow> {
    [
        ("rolling", "session", "Session", Some(300), &go.rolling),
        ("weekly", "weekly", "Weekly", Some(10_080), &go.weekly),
        ("monthly", "monthly", "Monthly", None, &go.monthly),
    ]
    .into_iter()
    .map(
        |(key, kind, label, duration, meter)| ServerProviderUsageWindow {
            id: format!("go_{key}"),
            kind: kind.to_string(),
            label: format!("Go · {label}"),
            model_ids: None,
            provider_ids: None,
            used_percent: if meter.limited {
                100.0
            } else {
                clamp_percent(meter.percent)
            },
            resets_at: Some(reset_time(meter.resets_at)),
            window_duration_mins: duration,
        },
    )
}

fn budget_windows(budget: &Budget, console_providers: &[String]) -> Vec<ServerProviderUsageWindow> {
    let scope = if budget.shared || budget.scope == "combined" {
        "Shared"
    } else {
        "Individual"
    };
    let window = |id: String, label: String, spent: f64| ServerProviderUsageWindow {
        id,
        kind: "other".to_string(),
        label,
        model_ids: None,
        provider_ids: None,
        used_percent: budget_percent(spent, budget.limit),
        resets_at: Some(reset_time(budget.resets_at)),
        window_duration_mins: None,
    };
    let per_model = budget.per == "model";
    let all_spend = budget.coverage == "all";
    if per_model
        && !all_spend
        && !budget.models.is_empty()
        && budget.models.iter().all(|model| model.spent.is_some())
    {
        return budget
            .models
            .iter()
            .map(|model| ServerProviderUsageWindow {
                model_ids: Some(vec![model.key()]),
                ..window(
                    format!(
                        "budget_{}_{}_{}",
                        budget.id, model.provider_id, model.model_id
                    ),
                    format!("Console · {scope} · {}", model.name),
                    model.spent.unwrap_or(budget.spent),
                )
            })
            .collect();
    }
    let names: Vec<&str> = budget
        .models
        .iter()
        .map(|model| model.name.as_str())
        .collect();
    let covered = match names.join(", ") {
        _ if all_spend => "All spend".to_string(),
        names if names.is_empty() => "Models".to_string(),
        names => names,
    };
    let most_used = if per_model { " · Most used model" } else { "" };
    let mut aggregate = window(
        format!("budget_{}", budget.id),
        format!("Console · {scope} · {covered}{most_used}"),
        budget.spent,
    );
    if per_model {
        // Aggregate per-model spend cannot identify the exhausted model.
        aggregate.model_ids = Some(Vec::new());
    } else if all_spend {
        aggregate.provider_ids = Some(console_providers.to_vec());
    } else {
        aggregate.model_ids = Some(budget.models.iter().map(BudgetModel::key).collect());
    }
    vec![aggregate]
}

fn external_usage(workspace: &Workspace) -> Option<ServerProviderExternalUsage> {
    let url = reqwest::Url::parse(&workspace.usage_url).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let name = js_trim(workspace.name.as_deref().unwrap_or_default());
    Some(ServerProviderExternalUsage {
        label: if name.is_empty() { &workspace.id } else { name }.to_string(),
        url: url.to_string(),
    })
}

async fn console_providers(http: &AuthenticatedHttp, params: Vec<(String, String)>) -> Vec<String> {
    let page = async {
        let response = http.get("/api/provider", params).await?;
        response.filter_status_ok()?.bytes().await
    };
    page.await
        .ok()
        .and_then(|bytes| decode::<Providers>(&PROVIDERS, &bytes))
        .into_iter()
        .flat_map(|page| page.data)
        .filter(|provider| {
            provider.integration_id.as_deref() == Some("opencode") && provider.id != "opencode-go"
        })
        .map(|provider| provider.id)
        .collect()
}

fn unavailable(
    checked_at: &str,
    reason: &str,
    message: Option<String>,
) -> ServerProviderUsageLimits {
    make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
        checked_at: checked_at.to_string(),
        reason: reason.to_string(),
        message,
    })
}

async fn probe(
    http: &AuthenticatedHttp,
    directory: &str,
    checked_at: &str,
) -> Result<Option<ServerProviderUsageLimits>, ClientErrorCause> {
    let params = vec![("location[directory]".to_string(), directory.to_string())];
    let response = http
        .get("/api/experimental/usage/limits", params.clone())
        .await?;
    let status = response.status;
    let html = response
        .headers
        .get("content-type")
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| js_trim(value) == "text/html");
    if matches!(status, 404 | 405) || (status == 200 && html) {
        return Ok(None);
    }
    // OpenCode names the upstream cause, such as an expired Console login, in its error body.
    if !(200..300).contains(&status) {
        let message = response
            .bytes()
            .await
            .ok()
            .and_then(|bytes| decode::<ErrorBody>(&ERROR_BODY, &bytes))
            .map(|error| js_trim(&error.message).to_string())
            .filter(|message| !message.is_empty())
            .unwrap_or_else(|| PROBE_FAILED_MESSAGE.to_string());
        return Ok(Some(unavailable(checked_at, "probeFailed", Some(message))));
    }
    let bytes = response.bytes().await?;
    let Some(body) = decode::<ResponseBody>(&RESPONSE_BODY, &bytes) else {
        let message = Some(PROBE_FAILED_MESSAGE.to_string());
        return Ok(Some(unavailable(checked_at, "probeFailed", message)));
    };
    // OpenCode needs no Console workspace, so its absence is not worth a notice.
    let Some(usage) = body.data else {
        return Ok(Some(unavailable(checked_at, "unsupported", None)));
    };
    let external_usage = external_usage(&usage.workspace);
    // A Zen-only workspace has neither a Go subscription nor spend limits.
    if usage.go.is_none() && usage.budgets.is_empty() {
        return Ok(Some(ServerProviderUsageLimits {
            external_usage,
            ..unavailable(checked_at, "unsupported", None)
        }));
    }
    let covers_everything = |budget: &Budget| budget.coverage == "all" && budget.per == "set";
    let console_providers = if usage.budgets.iter().any(covers_everything) {
        console_providers(http, params).await
    } else {
        Vec::new()
    };
    let budgets = usage
        .budgets
        .iter()
        .flat_map(|budget| budget_windows(budget, &console_providers));
    let limits = make_usage_limits(MakeUsageLimitsInput {
        checked_at: checked_at.to_string(),
        windows: usage
            .go
            .iter()
            .flat_map(go_windows)
            .chain(budgets)
            .collect(),
    });
    Ok(Some(ServerProviderUsageLimits {
        external_usage,
        ..limits
    }))
}

/// `None` alone permits the legacy credential reader; null data is authoritative.
pub async fn read_server_usage_limits(
    http: &AuthenticatedHttp,
    directory: &str,
) -> Option<ServerProviderUsageLimits> {
    read_within(http, directory, PROBE_TIMEOUT).await
}

async fn read_within(
    http: &AuthenticatedHttp,
    directory: &str,
    timeout: Duration,
) -> Option<ServerProviderUsageLimits> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let checked_at = iso_from_epoch_ms(i64::try_from(now.as_millis()).unwrap_or(i64::MAX));
    match tokio::time::timeout(timeout, probe(http, directory, &checked_at)).await {
        Ok(Ok(limits)) => limits,
        Ok(Err(_)) | Err(_) => {
            let message = Some(PROBE_FAILED_MESSAGE.to_string());
            Some(unavailable(&checked_at, "probeFailed", message))
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::provider_opencode::server_v2_open_code2_client::{
        HttpRequest, HttpResponse, OpenCode2Api, OpenCode2Client,
    };
    use futures::StreamExt;
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    const RESETS_AT: i64 = 1_793_491_200_000;

    fn answer(status: u16, content_type: &str, body: String) -> HttpResponse {
        HttpResponse {
            status,
            headers: HashMap::from([("content-type".to_string(), content_type.to_string())]),
            body: futures::stream::iter([Ok(body.into_bytes())]).boxed(),
        }
    }

    fn json_answer(status: u16, body: &Value) -> HttpResponse {
        answer(status, "application/json", body.to_string())
    }

    fn connect_to(
        base_url: &str,
        password: &str,
        reply: impl Fn(HttpRequest) -> HttpResponse + Send + Sync + 'static,
    ) -> OpenCode2Api {
        OpenCode2Client::make(Arc::new(move |request| {
            let response = reply(request);
            Box::pin(async move { Ok(response) })
        }))
        .connect(base_url, password)
    }

    fn usage_body(workspace: &str, usage_url: &str) -> Value {
        let meter = |percent: i64, limited: bool| json!({ "percent": percent, "limited": limited, "resetsAt": RESETS_AT });
        json!({
            "location": { "directory": "/remote/project" },
            "data": {
                "workspace": { "id": workspace, "name": workspace, "usageURL": usage_url },
                "go": {
                    "rolling": meter(23, false),
                    "weekly": meter(99, true),
                    "monthly": meter(12, false),
                },
                "budgets": [
                    {
                        "id": "all", "limit": 20, "spent": 15, "scope": "combined",
                        "per": "set", "coverage": "all", "models": [], "vendors": [],
                        "picked": false, "shared": true, "resetsAt": RESETS_AT,
                    },
                    {
                        "id": "models", "limit": 10, "spent": 12, "scope": "each",
                        "per": "model", "coverage": "models",
                        "models": [
                            { "providerID": "opencode", "modelID": "a", "name": "Model A", "spent": 12 },
                            { "providerID": "opencode", "modelID": "b", "name": "Model B", "spent": 2 },
                        ],
                        "vendors": [], "picked": true, "shared": false, "resetsAt": RESETS_AT,
                    },
                    {
                        "id": "zz_missing", "limit": 10, "spent": 10, "scope": "each",
                        "per": "model", "coverage": "models",
                        "models": [
                            { "providerID": "opencode", "modelID": "unknown", "name": "Unknown spend" },
                        ],
                        "shared": false, "resetsAt": RESETS_AT,
                    },
                    {
                        "id": "zero", "limit": 0, "spent": 0, "scope": "each",
                        "per": "set", "coverage": "all", "models": [], "vendors": [],
                        "picked": false, "shared": false, "resetsAt": RESETS_AT,
                    },
                ],
            },
        })
    }

    // TS: "reads the connected workspace and maps Go and Console budgets"
    #[tokio::test]
    async fn reads_the_connected_workspace_and_maps_go_and_console_budgets() {
        let answered = Arc::new(Mutex::new((
            "wrk_remote",
            "https://opencode.ai/console/wrk_remote",
        )));
        let current = Arc::clone(&answered);
        let api = connect_to(
            "https://remote.example/prefix",
            "remote-password",
            move |request| {
                assert_eq!(
                    request.headers["Authorization"],
                    "Basic b3BlbmNvZGU6cmVtb3RlLXBhc3N3b3Jk"
                );
                assert_eq!(
                    request.params,
                    [(
                        "location[directory]".to_string(),
                        "/remote/project".to_string()
                    )]
                );
                if request.url == "https://remote.example/prefix/api/provider" {
                    return json_answer(
                        200,
                        &json!({ "data": [
                            { "id": "opencode", "integrationID": "opencode" },
                            { "id": "console-custom", "integrationID": "opencode" },
                            { "id": "opencode-go", "integrationID": "opencode" },
                            { "id": "anthropic", "integrationID": "anthropic" },
                            { "id": "byok" },
                        ] }),
                    );
                }
                assert_eq!(
                    request.url,
                    "https://remote.example/prefix/api/experimental/usage/limits"
                );
                let (workspace, usage_url) = *current.lock().unwrap();
                json_answer(200, &usage_body(workspace, usage_url))
            },
        );
        let read = || async { api.usage_limits("/remote/project").await.expect("limits") };

        let first = read().await;
        let windows = &first.windows;
        let percents: Vec<f64> = windows.iter().map(|window| window.used_percent).collect();
        assert_eq!(
            percents,
            [23.0, 100.0, 12.0, 75.0, 100.0, 20.0, 100.0, 100.0]
        );
        assert!(
            windows
                .iter()
                .all(|window| window.resets_at.as_deref() == Some("2026-11-01T00:00:00.000Z"))
        );
        let durations: Vec<Option<u64>> = windows[..3]
            .iter()
            .map(|window| window.window_duration_mins)
            .collect();
        assert_eq!(durations, [Some(300), Some(10_080), None]);
        let strings = |values: &[&str]| -> Option<Vec<String>> {
            Some(values.iter().map(ToString::to_string).collect())
        };
        assert_eq!(windows[3].label, "Console · Shared · All spend");
        assert_eq!(windows[3].model_ids, None);
        assert_eq!(
            windows[3].provider_ids,
            strings(&["opencode", "console-custom"])
        );
        assert_eq!(windows[4].label, "Console · Individual · Model A");
        assert_eq!(windows[4].model_ids, strings(&["opencode/a"]));
        assert_eq!(windows[7].model_ids, strings(&[]));
        assert_eq!(
            windows[7].label,
            "Console · Individual · Unknown spend · Most used model"
        );
        assert_eq!(first.credential_fingerprint, None);

        let switched = "https://opencode.ai/console/wrk_switched";
        *answered.lock().unwrap() = ("wrk_switched", switched);
        let next = read().await;
        assert_eq!(
            next.external_usage,
            Some(ServerProviderExternalUsage {
                label: "wrk_switched".to_string(),
                url: switched.to_string(),
            })
        );
        for url in [
            "not a URL",
            "javascript:alert(1)",
            "custom-app://usage",
            "file:///tmp/usage",
        ] {
            answered.lock().unwrap().1 = url;
            let invalid = read().await;
            assert_eq!(invalid.external_usage, None, "{url}");
            assert_eq!(invalid.windows, next.windows);
        }
        let plain = "http://console.example/workspace/usage";
        answered.lock().unwrap().1 = plain;
        assert_eq!(read().await.external_usage.expect("usage").url, plain);
    }

    // TS: "recognizes an older server's SPA fallback"
    #[tokio::test]
    async fn recognizes_an_older_servers_spa_fallback() {
        let api = connect_to("https://old.example", "secret", |_| {
            answer(
                200,
                "text/html; charset=utf-8",
                "<!doctype html><title>OpenCode</title>".to_string(),
            )
        });
        assert_eq!(api.usage_limits("/remote").await, None);
    }

    // TS: "distinguishes missing endpoints, signed out, and failed remote probes"
    #[tokio::test]
    async fn distinguishes_missing_endpoints_signed_out_and_failed_probes() {
        let upstream = "OpenCode Console budgets are unavailable: StatusCode: non 2xx status code \
                        (401 GET https://opencode.ai/console/api/policies/current-budgets)";
        let signed_out = json!({ "location": { "directory": "/remote" }, "data": null });
        let zen = json!({
            "location": { "directory": "/remote" },
            "data": {
                "workspace": { "id": "wrk_zen", "usageURL": "https://opencode.ai" },
                "budgets": [],
            },
        });
        let named = json!({
            "_tag": "ServiceUnavailableError",
            "message": upstream,
            "service": "opencode",
        });
        let failed = Some(("probeFailed", Some(PROBE_FAILED_MESSAGE)));
        for (status, body, expected) in [
            (404, json!({}), None),
            (405, json!({}), None),
            (200, signed_out, Some(("unsupported", None))),
            (200, zen, Some(("unsupported", None))),
            (503, json!({}), failed),
            (503, named, Some(("probeFailed", Some(upstream)))),
            (401, json!({}), failed),
            (200, json!({ "data": { "workspace": {} } }), failed),
        ] {
            let api = connect_to("https://remote.example", "secret", move |_| {
                json_answer(status, &body)
            });
            let limits = api.usage_limits("/remote").await;
            let unavailable = limits.map(|limits| limits.unavailable.expect("unavailable"));
            let found = unavailable
                .as_ref()
                .map(|found| (found.reason.as_str(), found.message.as_deref()));
            assert_eq!(found, expected, "HTTP {status}");
        }
    }

    #[tokio::test]
    async fn a_failed_provider_read_leaves_the_budget_without_providers() {
        let api = connect_to("https://remote.example", "secret", |request| {
            if request.url.ends_with("/api/provider") {
                return json_answer(500, &json!({}));
            }
            json_answer(200, &usage_body("wrk", "https://opencode.ai"))
        });
        let limits = api.usage_limits("/remote").await.expect("limits");
        assert_eq!(limits.windows[3].provider_ids, Some(Vec::new()));
    }

    #[test]
    fn schema_rejects_nulls_and_instants_no_date_holds() {
        let mut body = usage_body("wrk", "https://opencode.ai");
        let accepts =
            |body: &Value| decode::<ResponseBody>(&RESPONSE_BODY, body.to_string().as_bytes());
        assert!(accepts(&body).is_some());
        body["data"]["go"] = Value::Null;
        assert!(accepts(&body).is_none());
        body = usage_body("wrk", "https://opencode.ai");
        body["data"]["budgets"][0]["resetsAt"] = json!(8_640_000_000_000_001_i64);
        assert!(accepts(&body).is_none());
    }

    #[test]
    fn budget_percent_cases() {
        assert_eq!(budget_percent(50.0, 100.0), 50.0);
        assert_eq!(budget_percent(0.0, 0.0), 100.0);
        assert_eq!(budget_percent(150.0, 100.0), 100.0);
        assert_eq!(reset_time(-1.5), "1969-12-31T23:59:59.999Z");
    }
}
