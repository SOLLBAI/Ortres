#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/v2/usageLimits.ts`.
//!
//! `readServerUsageLimits` receives its HTTP base URL and Basic-auth password from the
//! `OpenCode2Client` connection in TS; the Rust port takes both explicitly.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned, de::Error as _};
use serde_json::Value;

#[path = "../provider_core/server_usage_limits.rs"]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod core_usage_limits;

use core_usage_limits::{
    MakeUnavailableUsageLimitsInput, MakeUsageLimitsInput, ServerProviderExternalUsage,
    ServerProviderUsageLimits, ServerProviderUsageWindow, clamp_percent,
    make_unavailable_usage_limits, make_usage_limits,
};

const OPENCODE_USERNAME: &str = "opencode";
const USAGE_LIMITS_PATH: &str = "/api/experimental/usage/limits";
const PROVIDERS_PATH: &str = "/api/provider";

/// `probeFailedMessage`.
pub const PROBE_FAILED_MESSAGE: &str = "OpenCode could not read workspace usage.";

/// `Instant` (`-8640000000000000..=8640000000000000`, finite).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct Instant(pub f64);

impl<'de> Deserialize<'de> for Instant {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = f64::deserialize(deserializer)?;
        if value.is_finite()
            && (-8_640_000_000_000_000.0..=8_640_000_000_000_000.0).contains(&value)
        {
            Ok(Self(value))
        } else {
            Err(D::Error::custom("Instant"))
        }
    }
}

/// `Meter`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Meter {
    pub percent: f64,
    pub limited: bool,
    #[serde(rename = "resetsAt")]
    pub resets_at: Instant,
}

fn deserialize_optional_non_null<'de, D, T>(
    deserializer: D,
    field: &str,
) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    if value.is_null() {
        return Err(D::Error::custom(field));
    }
    serde_json::from_value(value)
        .map(Some)
        .map_err(D::Error::custom)
}

fn deserialize_optional_spent<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_optional_non_null(deserializer, "spent")
}

fn deserialize_optional_name<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_optional_non_null(deserializer, "name")
}

fn deserialize_optional_go<'de, D>(deserializer: D) -> Result<Option<GoUsage>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_optional_non_null(deserializer, "go")
}

fn deserialize_optional_integration_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_optional_non_null(deserializer, "integrationID")
}

/// `BudgetModel`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetModel {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[serde(rename = "modelID")]
    pub model_id: String,
    pub name: String,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_spent",
        skip_serializing_if = "Option::is_none"
    )]
    pub spent: Option<f64>,
}

fn deserialize_scope<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    match value.as_str() {
        "each" | "combined" => Ok(value),
        _ => Err(D::Error::custom("scope")),
    }
}

fn deserialize_per<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    match value.as_str() {
        "set" | "model" => Ok(value),
        _ => Err(D::Error::custom("per")),
    }
}

fn deserialize_coverage<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    match value.as_str() {
        "all" | "models" => Ok(value),
        _ => Err(D::Error::custom("coverage")),
    }
}

/// Inline `ResponseBody.data.budgets` element.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Budget {
    pub id: String,
    pub limit: f64,
    pub spent: f64,
    #[serde(deserialize_with = "deserialize_scope")]
    pub scope: String,
    #[serde(deserialize_with = "deserialize_per")]
    pub per: String,
    #[serde(deserialize_with = "deserialize_coverage")]
    pub coverage: String,
    pub models: Vec<BudgetModel>,
    pub shared: bool,
    #[serde(rename = "resetsAt")]
    pub resets_at: Instant,
}

/// Inline `ResponseBody.data.workspace`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: String,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_name",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<String>,
    #[serde(rename = "usageURL")]
    pub usage_url: String,
}

/// Inline `ResponseBody.data.go`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoUsage {
    pub rolling: Meter,
    pub weekly: Meter,
    pub monthly: Meter,
}

/// Inline `ResponseBody.data`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResponseBodyData {
    pub workspace: Workspace,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_go",
        skip_serializing_if = "Option::is_none"
    )]
    pub go: Option<GoUsage>,
    pub budgets: Vec<Budget>,
}

/// Inline `ResponseBody.location`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResponseBodyLocation {
    pub directory: String,
}

/// `ResponseBody` (requires both `location` and `data`; `data` may be `null`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResponseBody {
    pub location: ResponseBodyLocation,
    pub data: Option<ResponseBodyData>,
}

impl<'de> Deserialize<'de> for ResponseBody {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let object = value
            .as_object()
            .ok_or_else(|| D::Error::custom("ResponseBody"))?;
        let location = object
            .get("location")
            .cloned()
            .ok_or_else(|| D::Error::custom("location"))?;
        let data = object
            .get("data")
            .cloned()
            .ok_or_else(|| D::Error::custom("data"))?;
        Ok(Self {
            location: serde_json::from_value(location).map_err(D::Error::custom)?,
            data: if data.is_null() {
                None
            } else {
                Some(serde_json::from_value(data).map_err(D::Error::custom)?)
            },
        })
    }
}

/// Inline `Providers.data` element.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Provider {
    pub id: String,
    #[serde(
        default,
        rename = "integrationID",
        deserialize_with = "deserialize_optional_integration_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub integration_id: Option<String>,
}

/// `Providers`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Providers {
    pub data: Vec<Provider>,
}

/// `ErrorBody`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub message: String,
}

/// `resetTime`.
pub fn reset_time(ms: f64) -> String {
    let millis = ms.trunc() as i64;
    let days = millis.div_euclid(86_400_000);
    let remainder = millis.rem_euclid(86_400_000);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    let year = year + if month <= 2 { 1 } else { 0 };
    let hour = remainder / 3_600_000;
    let minute = (remainder / 60_000) % 60;
    let second = (remainder / 1000) % 60;
    let fraction = remainder % 1000;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{fraction:03}Z")
}

/// `budgetPercent`.
pub fn budget_percent(spent: f64, limit: f64) -> f64 {
    if limit <= 0.0 {
        100.0
    } else {
        clamp_percent((spent / limit) * 100.0)
    }
}

fn now_iso() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as f64;
    reset_time(millis)
}

fn endpoint(base_url: &str, path: &str) -> String {
    format!("{}{}", base_url.trim_end_matches('/'), path)
}

fn has_html_content_type(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(';').next().unwrap_or("").trim() == "text/html")
}

fn unavailable(checked_at: &str, reason: &str, message: Option<&str>) -> ServerProviderUsageLimits {
    make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
        checked_at: checked_at.to_string(),
        reason: reason.to_string(),
        message: message.map(str::to_string),
    })
}

async fn read_probe_body(response: reqwest::Response) -> String {
    response.text().await.unwrap_or_default()
}

async fn console_providers(
    client: &reqwest::Client,
    base_url: &str,
    password: &str,
    directory: &str,
) -> Vec<String> {
    let Ok(response) = client
        .get(endpoint(base_url, PROVIDERS_PATH))
        .basic_auth(OPENCODE_USERNAME, Some(password))
        .query(&[("location[directory]", directory)])
        .send()
        .await
    else {
        return Vec::new();
    };
    if !response.status().is_success() {
        return Vec::new();
    }
    let Ok(text) = response.text().await else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    if !value.is_object() {
        return Vec::new();
    }
    let Ok(page) = serde_json::from_value::<Providers>(value) else {
        return Vec::new();
    };
    page.data
        .into_iter()
        .filter(|provider| {
            provider.integration_id.as_deref() == Some("opencode") && provider.id != "opencode-go"
        })
        .map(|provider| provider.id)
        .collect()
}

async fn read_usage_limits_inner(
    checked_at: String,
    base_url: &str,
    password: &str,
    directory: &str,
) -> Result<Option<ServerProviderUsageLimits>, ()> {
    let client = reqwest::Client::new();
    let response = client
        .get(endpoint(base_url, USAGE_LIMITS_PATH))
        .basic_auth(OPENCODE_USERNAME, Some(password))
        .query(&[("location[directory]", directory)])
        .send()
        .await
        .map_err(|_| ())?;
    let status = response.status().as_u16();
    if status == 404 || status == 405 || (status == 200 && has_html_content_type(&response)) {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        let text = read_probe_body(response).await;
        let message = serde_json::from_str::<Value>(&text)
            .ok()
            .filter(Value::is_object)
            .and_then(|value| serde_json::from_value::<ErrorBody>(value).ok())
            .map(|error| error.message.trim().to_string())
            .filter(|message| !message.is_empty())
            .unwrap_or_else(|| PROBE_FAILED_MESSAGE.to_string());
        return Ok(Some(unavailable(
            &checked_at,
            "probeFailed",
            Some(&message),
        )));
    }
    let text = response.text().await.map_err(|_| ())?;
    let value: Value = serde_json::from_str(&text).map_err(|_| ())?;
    if !value.is_object() {
        return Err(());
    }
    let body: ResponseBody = serde_json::from_value(value).map_err(|_| ())?;
    let Some(data) = body.data else {
        // OpenCode needs no Console workspace, so its absence is not worth a notice.
        return Ok(Some(unavailable(&checked_at, "unsupported", None)));
    };
    let external_usage = reqwest::Url::parse(&data.workspace.usage_url)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .map(|url| ServerProviderExternalUsage {
            label: data
                .workspace
                .name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(&data.workspace.id)
                .to_string(),
            url: url.to_string(),
        });
    if data.go.is_none() && data.budgets.is_empty() {
        let mut limits = unavailable(&checked_at, "unsupported", None);
        limits.external_usage = external_usage;
        return Ok(Some(limits));
    }
    let console_providers = if data
        .budgets
        .iter()
        .any(|budget| budget.coverage == "all" && budget.per == "set")
    {
        console_providers(&client, base_url, password, directory).await
    } else {
        Vec::new()
    };
    let mut windows: Vec<ServerProviderUsageWindow> = Vec::new();
    if let Some(go) = &data.go {
        let meters = [
            ("rolling", "session", "Session", Some(300)),
            ("weekly", "weekly", "Weekly", Some(10_080)),
            ("monthly", "monthly", "Monthly", None),
        ];
        for (key, kind, label, duration) in meters {
            let meter = match key {
                "rolling" => &go.rolling,
                "weekly" => &go.weekly,
                _ => &go.monthly,
            };
            windows.push(ServerProviderUsageWindow {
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
                resets_at: Some(reset_time(meter.resets_at.0)),
                window_duration_mins: duration,
            });
        }
    }
    for budget in &data.budgets {
        let scope = if budget.shared || budget.scope == "combined" {
            "Shared"
        } else {
            "Individual"
        };
        let covered = if budget.coverage == "all" {
            "All spend".to_string()
        } else {
            let names = budget
                .models
                .iter()
                .map(|model| model.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            if names.is_empty() {
                "Models".to_string()
            } else {
                names
            }
        };
        if budget.per == "model"
            && budget.coverage == "models"
            && !budget.models.is_empty()
            && budget.models.iter().all(|model| model.spent.is_some())
        {
            for model in &budget.models {
                windows.push(ServerProviderUsageWindow {
                    id: format!(
                        "budget_{}_{}_{}",
                        budget.id, model.provider_id, model.model_id
                    ),
                    kind: "other".to_string(),
                    label: format!("Console · {scope} · {}", model.name),
                    model_ids: Some(vec![format!("{}/{}", model.provider_id, model.model_id)]),
                    provider_ids: None,
                    used_percent: budget_percent(model.spent.unwrap_or(budget.spent), budget.limit),
                    resets_at: Some(reset_time(budget.resets_at.0)),
                    window_duration_mins: None,
                });
            }
        } else {
            let label = format!(
                "Console · {scope} · {covered}{}",
                if budget.per == "model" {
                    " · Most used model"
                } else {
                    ""
                }
            );
            let model_ids = if budget.per == "model" {
                Some(Vec::new())
            } else if budget.coverage == "models" {
                Some(
                    budget
                        .models
                        .iter()
                        .map(|model| format!("{}/{}", model.provider_id, model.model_id))
                        .collect(),
                )
            } else {
                None
            };
            let provider_ids = if budget.per != "model" && budget.coverage != "models" {
                Some(console_providers.clone())
            } else {
                None
            };
            windows.push(ServerProviderUsageWindow {
                id: format!("budget_{}", budget.id),
                kind: "other".to_string(),
                label,
                model_ids,
                provider_ids,
                used_percent: budget_percent(budget.spent, budget.limit),
                resets_at: Some(reset_time(budget.resets_at.0)),
                window_duration_mins: None,
            });
        }
    }
    let mut limits = make_usage_limits(MakeUsageLimitsInput {
        checked_at,
        windows,
    });
    limits.external_usage = external_usage;
    Ok(Some(limits))
}

async fn read_server_usage_limits_with(
    base_url: &str,
    password: &str,
    directory: &str,
    timeout_duration: Duration,
) -> Option<ServerProviderUsageLimits> {
    let checked_at = now_iso();
    let result = tokio::time::timeout(
        timeout_duration,
        read_usage_limits_inner(checked_at.clone(), base_url, password, directory),
    )
    .await;
    match result {
        Ok(result) => match result {
            Ok(limits) => limits,
            Err(()) => Some(unavailable(
                &checked_at,
                "probeFailed",
                Some(PROBE_FAILED_MESSAGE),
            )),
        },
        Err(_) => Some(unavailable(
            &checked_at,
            "probeFailed",
            Some(PROBE_FAILED_MESSAGE),
        )),
    }
}

/// `readServerUsageLimits`.
pub async fn read_server_usage_limits(
    base_url: &str,
    password: &str,
    directory: &str,
) -> Option<ServerProviderUsageLimits> {
    read_server_usage_limits_with(base_url, password, directory, Duration::from_secs(5)).await
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::type_complexity
)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct ResponseSpec {
        status: &'static str,
        content_type: &'static str,
        body: String,
    }

    impl ResponseSpec {
        fn json(status: &'static str, body: Value) -> Self {
            Self {
                status,
                content_type: "application/json",
                body: body.to_string(),
            }
        }
    }

    async fn serve(
        handler: impl Fn(&str) -> ResponseSpec + Send + Sync + 'static,
    ) -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = Vec::new();
                let mut buffer = [0u8; 2048];
                loop {
                    let read = socket.read(&mut buffer).await.unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&request);
                    if let Some(index) = text.find("\r\n\r\n") {
                        let content_length = text[..index]
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        if request.len() >= index + 4 + content_length {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&request).to_string();
                let _ = sender.send(text.clone());
                let spec = handler(&text);
                let response = format!(
                    "HTTP/1.1 {}\r\ncontent-type: {}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    spec.status,
                    spec.content_type,
                    spec.body.len(),
                    spec.body
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        (format!("http://{address}"), receiver)
    }

    fn usage_body(workspace: &str, usage_url: &str) -> Value {
        json!({
            "location": { "directory": "/remote/project" },
            "data": {
                "workspace": {
                    "id": workspace,
                    "name": workspace,
                    "usageURL": usage_url,
                },
                "go": {
                    "rolling": { "percent": 23, "limited": false, "resetsAt": 1793491200000.0 },
                    "weekly": { "percent": 99, "limited": true, "resetsAt": 1793491200000.0 },
                    "monthly": { "percent": 12, "limited": false, "resetsAt": 1793491200000.0 },
                },
                "budgets": [
                    {
                        "id": "all", "limit": 20.0, "spent": 15.0, "scope": "combined",
                        "per": "set", "coverage": "all", "models": [], "shared": true,
                        "resetsAt": 1793491200000.0,
                    },
                    {
                        "id": "models", "limit": 10.0, "spent": 12.0, "scope": "each",
                        "per": "model", "coverage": "models",
                        "models": [
                            { "providerID": "opencode", "modelID": "a", "name": "Model A", "spent": 12.0 },
                            { "providerID": "opencode", "modelID": "b", "name": "Model B", "spent": 2.0 },
                        ],
                        "shared": false, "resetsAt": 1793491200000.0,
                    },
                    {
                        "id": "zz_missing", "limit": 10.0, "spent": 10.0, "scope": "each",
                        "per": "model", "coverage": "models",
                        "models": [{ "providerID": "opencode", "modelID": "unknown", "name": "Unknown spend" }],
                        "shared": false, "resetsAt": 1793491200000.0,
                    },
                    {
                        "id": "zero", "limit": 0.0, "spent": 0.0, "scope": "each",
                        "per": "set", "coverage": "all", "models": [], "shared": false,
                        "resetsAt": 1793491200000.0,
                    },
                ],
            },
        })
    }

    fn provider_page() -> Value {
        json!({
            "data": [
                { "id": "opencode", "integrationID": "opencode" },
                { "id": "console-custom", "integrationID": "opencode" },
                { "id": "opencode-go", "integrationID": "opencode" },
                { "id": "anthropic", "integrationID": "anthropic" },
                { "id": "byok" },
            ]
        })
    }

    #[test]
    fn reset_time_and_budget_percent_match_the_expected_branches() {
        assert_eq!(reset_time(1_793_491_200_000.0), "2026-11-01T00:00:00.000Z");
        assert_eq!(budget_percent(15.0, 20.0), 75.0);
        assert_eq!(budget_percent(12.0, 10.0), 100.0);
        assert_eq!(budget_percent(0.0, 0.0), 100.0);
        assert_eq!(budget_percent(5.0, -1.0), 100.0);
    }

    #[test]
    fn instant_rejects_out_of_range_and_non_finite_values() {
        let max = serde_json::to_value(8_640_000_000_000_000.0).unwrap();
        assert_eq!(
            serde_json::from_value::<Instant>(max).unwrap(),
            Instant(8_640_000_000_000_000.0)
        );
        assert!(serde_json::from_value::<Instant>(json!(8_640_000_000_000_001.0)).is_err());
        assert!(serde_json::from_value::<Instant>(json!("2026-11-01")).is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reads_connected_workspace_maps_go_and_console_budgets_and_external_usage() {
        let workspace = Arc::new(Mutex::new("wrk_remote".to_string()));
        let usage_url: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let workspace_for_handler = Arc::clone(&workspace);
        let usage_url_for_handler = Arc::clone(&usage_url);
        let (endpoint, mut requests) = serve(move |request| {
            let first_line = request.lines().next().unwrap_or("");
            if first_line.starts_with("GET /prefix/api/provider") {
                return ResponseSpec::json("200 OK", provider_page());
            }
            let current_workspace = workspace_for_handler.lock().unwrap().clone();
            let current_url = usage_url_for_handler
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| format!("https://opencode.ai/console/{current_workspace}"));
            ResponseSpec::json("200 OK", usage_body(&current_workspace, &current_url))
        })
        .await;
        let base_url = format!("{endpoint}/prefix");
        let first = read_server_usage_limits(&base_url, "remote-password", "/remote/project")
            .await
            .expect("limits");
        let request = requests.recv().await.expect("usage request");
        let request_line = request.lines().next().unwrap();
        assert!(request_line.starts_with("GET /prefix/api/experimental/usage/limits?"));
        let request_target = request_line.split_whitespace().nth(1).unwrap_or("");
        let parsed = reqwest::Url::parse(&format!("http://localhost{request_target}")).unwrap();
        assert_eq!(
            parsed.query_pairs().collect::<Vec<_>>(),
            vec![("location[directory]".into(), "/remote/project".into())]
        );
        let request_lower = request.to_ascii_lowercase();
        let expected_auth = base64_encode("opencode:remote-password");
        assert!(request_lower.contains(&format!(
            "authorization: basic {}",
            expected_auth.to_ascii_lowercase()
        )));
        let provider_request = requests.recv().await.expect("provider request");
        assert!(provider_request.starts_with("GET /prefix/api/provider?"));
        assert_eq!(
            first
                .windows
                .iter()
                .map(|window| window.used_percent)
                .collect::<Vec<_>>(),
            vec![23.0, 100.0, 12.0, 75.0, 100.0, 20.0, 100.0, 100.0]
        );
        assert!(
            first
                .windows
                .iter()
                .all(|window| window.resets_at.as_deref() == Some("2026-11-01T00:00:00.000Z"))
        );
        assert!(first.windows[3].label.contains("Shared"));
        assert!(first.windows[4].label.contains("Model A"));
        assert_eq!(
            first.windows[4].model_ids,
            Some(vec!["opencode/a".to_string()])
        );
        assert_eq!(first.windows[3].model_ids, None);
        assert_eq!(
            first.windows[3].provider_ids,
            Some(vec!["opencode".to_string(), "console-custom".to_string()])
        );
        assert_eq!(first.windows[7].model_ids, Some(Vec::new()));
        assert!(first.windows[7].label.contains("Most used model"));
        assert_eq!(first.credential_fingerprint, None);
        assert_eq!(
            first
                .external_usage
                .as_ref()
                .map(|usage| (usage.label.as_str(), usage.url.as_str())),
            Some(("wrk_remote", "https://opencode.ai/console/wrk_remote"))
        );
        *workspace.lock().unwrap() = "wrk_switched".to_string();
        let next = read_server_usage_limits(&base_url, "remote-password", "/remote/project")
            .await
            .expect("next limits");
        let _ = requests.recv().await;
        let _ = requests.recv().await;
        assert_eq!(
            next.external_usage
                .as_ref()
                .map(|usage| usage.label.as_str()),
            Some("wrk_switched")
        );
        assert_eq!(
            next.external_usage.as_ref().map(|usage| usage.url.as_str()),
            Some("https://opencode.ai/console/wrk_switched")
        );
        for url in [
            "not a URL",
            "javascript:alert(1)",
            "custom-app://usage",
            "file:///tmp/usage",
        ] {
            *usage_url.lock().unwrap() = Some(url.to_string());
            let invalid = read_server_usage_limits(&base_url, "remote-password", "/remote/project")
                .await
                .expect("invalid url limits");
            let _ = requests.recv().await;
            let _ = requests.recv().await;
            assert_eq!(invalid.external_usage, None);
            assert_eq!(invalid.windows, next.windows);
        }
        *usage_url.lock().unwrap() = Some("http://console.example/workspace/usage".to_string());
        let http_usage = read_server_usage_limits(&base_url, "remote-password", "/remote/project")
            .await
            .expect("http usage");
        let _ = requests.recv().await;
        let _ = requests.recv().await;
        assert_eq!(
            http_usage
                .external_usage
                .as_ref()
                .map(|usage| usage.url.as_str()),
            Some("http://console.example/workspace/usage")
        );
    }

    fn base64_encode(value: &str) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let bytes = value.as_bytes();
        let mut output = String::new();
        for chunk in bytes.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = *chunk.get(1).unwrap_or(&0) as u32;
            let b2 = *chunk.get(2).unwrap_or(&0) as u32;
            let triple = (b0 << 16) | (b1 << 8) | b2;
            output.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
            output.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
            output.push(if chunk.len() > 1 {
                TABLE[((triple >> 6) & 0x3f) as usize] as char
            } else {
                '='
            });
            output.push(if chunk.len() > 2 {
                TABLE[(triple & 0x3f) as usize] as char
            } else {
                '='
            });
        }
        output
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn recognizes_an_older_servers_spa_fallback() {
        let (endpoint, mut requests) = serve(|_| ResponseSpec {
            status: "200 OK",
            content_type: "text/html; charset=utf-8",
            body: "<!doctype html><title>OpenCode</title>".to_string(),
        })
        .await;
        let result = read_server_usage_limits(&endpoint, "secret", "/remote").await;
        assert_eq!(result, None);
        assert!(requests.recv().await.is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn distinguishes_missing_endpoints_signed_out_and_failed_remote_probes() {
        let cases: Vec<(&'static str, Value, Option<&'static str>)> = vec![
            ("404 Not Found", json!({}), None),
            ("405 Method Not Allowed", json!({}), None),
            (
                "200 OK",
                json!({ "location": { "directory": "/remote" }, "data": null }),
                Some("unsupported"),
            ),
            (
                "200 OK",
                json!({
                    "location": { "directory": "/remote" },
                    "data": { "workspace": { "id": "wrk_zen", "usageURL": "https://opencode.ai" }, "budgets": [] },
                }),
                Some("unsupported"),
            ),
            ("503 Service Unavailable", json!({}), Some("probeFailed")),
            (
                "503 Service Unavailable",
                json!({
                    "_tag": "ServiceUnavailableError",
                    "message": "OpenCode Console budgets are unavailable: StatusCode: non 2xx status code (401 GET https://opencode.ai/console/api/policies/current-budgets)",
                    "service": "opencode",
                }),
                Some("probeFailed"),
            ),
            ("401 Unauthorized", json!({}), Some("probeFailed")),
            (
                "200 OK",
                json!({ "data": { "workspace": {} } }),
                Some("probeFailed"),
            ),
        ];
        for (status, body, reason) in cases {
            let body_for_server = body.clone();
            let (endpoint, _requests) =
                serve(move |_| ResponseSpec::json(status, body_for_server.clone())).await;
            let result = read_server_usage_limits(&endpoint, "secret", "/remote").await;
            match reason {
                None => assert_eq!(result, None, "status {status}"),
                Some(reason) => {
                    let limits = result.expect("limits");
                    let unavailable = limits.unavailable.expect("unavailable");
                    assert_eq!(unavailable.reason, reason, "status {status}");
                    if reason == "unsupported" {
                        assert_eq!(unavailable.message, None);
                    }
                    if body.get("message").is_some() {
                        assert!(unavailable
                            .message
                            .as_deref()
                            .is_some_and(|message| message.contains("OpenCode Console budgets")));
                    }
                }
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn times_out_to_probe_failed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(5)).await;
                drop(socket);
            }
        });
        let result = read_server_usage_limits_with(
            &format!("http://{address}"),
            "secret",
            "/remote",
            Duration::from_millis(50),
        )
        .await
        .expect("limits");
        let unavailable = result.unavailable.expect("unavailable");
        assert_eq!(unavailable.reason, "probeFailed");
        assert_eq!(
            unavailable.message.as_deref(),
            Some("OpenCode could not read workspace usage.")
        );
    }
}
