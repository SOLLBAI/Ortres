#![allow(dead_code)]
//! Port of `packages/provider-cursor/src/server/usageLimits.ts`.
//!
//! `readCursorUsageLimits` takes an explicit environment map (the TS
//! `NodeJS.ProcessEnv` parameter) and `CursorUsageSettings` models
//! `Pick<CursorSettings, "apiEndpoint">`.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

#[path = "../provider_core/server_usage_limits.rs"]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod core_usage_limits;

use core_usage_limits::{
    MakeUnavailableUsageLimitsInput, MakeUsageLimitsInput, ServerProviderUsageLimits,
    ServerProviderUsageWindow, clamp_percent, make_unavailable_usage_limits, make_usage_limits,
};

const CURSOR_USAGE_WINDOWS: [(&str, &str); 3] = [
    ("totalPercentUsed", "Overall"),
    ("autoPercentUsed", "Cursor Models"),
    ("apiPercentUsed", "Other Models"),
];

pub const DEFAULT_CURSOR_API_ENDPOINT: &str = "https://api2.cursor.sh";

/// `CursorSettings` field used by this file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CursorUsageSettings {
    pub api_endpoint: Option<String>,
}

/// `CursorUsageResponse`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CursorUsageResponse {
    #[serde(
        default,
        rename = "billingCycleStart",
        deserialize_with = "deserialize_cycle_value"
    )]
    pub billing_cycle_start: Option<Value>,
    #[serde(
        default,
        rename = "billingCycleEnd",
        deserialize_with = "deserialize_cycle_value"
    )]
    pub billing_cycle_end: Option<Value>,
    #[serde(default, rename = "planUsage")]
    pub plan_usage: Option<CursorPlanUsage>,
}

/// Inline `planUsage` member of `CursorUsageResponse`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CursorPlanUsage {
    #[serde(default, rename = "totalPercentUsed")]
    pub total_percent_used: Option<f64>,
    #[serde(default, rename = "autoPercentUsed")]
    pub auto_percent_used: Option<f64>,
    #[serde(default, rename = "apiPercentUsed")]
    pub api_percent_used: Option<f64>,
}

fn deserialize_cycle_value<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    match &value {
        Value::String(_) | Value::Number(_) => Ok(Some(value)),
        _ => Err(serde::de::Error::custom("expected string or number")),
    }
}

fn js_number(value: Option<&Value>) -> f64 {
    match value {
        None | Some(Value::Null) => f64::NAN,
        Some(Value::Number(number)) => number.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return 0.0;
            }
            trimmed.parse::<f64>().unwrap_or(f64::NAN)
        }
        Some(Value::Bool(value)) => {
            if *value {
                1.0
            } else {
                0.0
            }
        }
        _ => f64::NAN,
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - if month <= 2 { 1 } else { 0 };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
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
    (year + if month <= 2 { 1 } else { 0 }, month, day)
}

/// `DateTime.formatIso(DateTime.make(ms))`, tested against Effect's output for the fixtures.
fn format_iso_from_epoch_ms(ms: f64) -> Option<String> {
    if !ms.is_finite() || ms.abs() > 8.64e15 {
        return None;
    }
    let millis = ms.trunc() as i64;
    let days = millis.div_euclid(86_400_000);
    let remainder = millis.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let hour = remainder / 3_600_000;
    let minute = (remainder / 60_000) % 60;
    let second = (remainder / 1000) % 60;
    let fraction = remainder % 1000;
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{fraction:03}Z"
    ))
}

fn now_iso() -> String {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_iso_from_epoch_ms(duration.as_millis() as f64)
        .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_string())
}

/// `cursorUsageResponseToLimits`.
pub fn cursor_usage_response_to_limits(
    response: &CursorUsageResponse,
    checked_at: &str,
) -> ServerProviderUsageLimits {
    let cycle_end = js_number(response.billing_cycle_end.as_ref());
    let resets_at = if cycle_end > 0.0 {
        format_iso_from_epoch_ms(cycle_end)
    } else {
        None
    };
    let cycle_start = js_number(response.billing_cycle_start.as_ref());
    let window_duration_mins = if resets_at.is_some() && cycle_start > 0.0 {
        ((cycle_end - cycle_start) / 60_000.0).round() as u64
    } else {
        0
    };
    let mut windows: Vec<ServerProviderUsageWindow> = Vec::new();
    if let Some(plan_usage) = &response.plan_usage {
        for (id, label) in CURSOR_USAGE_WINDOWS {
            let used_percent = match id {
                "totalPercentUsed" => plan_usage.total_percent_used,
                "autoPercentUsed" => plan_usage.auto_percent_used,
                "apiPercentUsed" => plan_usage.api_percent_used,
                _ => None,
            };
            let Some(used_percent) = used_percent.filter(|value| value.is_finite()) else {
                continue;
            };
            windows.push(ServerProviderUsageWindow {
                id: id.to_string(),
                kind: "monthly".to_string(),
                label: label.to_string(),
                model_ids: None,
                provider_ids: None,
                used_percent: clamp_percent(used_percent),
                resets_at: resets_at.clone(),
                window_duration_mins: (window_duration_mins > 0).then_some(window_duration_mins),
            });
        }
    }
    if windows.is_empty() {
        make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
            checked_at: checked_at.to_string(),
            reason: "unsupported".to_string(),
            message: None,
        })
    } else {
        make_usage_limits(MakeUsageLimitsInput {
            checked_at: checked_at.to_string(),
            windows,
        })
    }
}

fn trimmed_env(environment: &HashMap<String, String>, key: &str) -> Option<String> {
    environment
        .get(key)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[derive(Debug)]
struct ApiError;

async fn exchange_api_key_at(
    client: &reqwest::Client,
    api_key: &str,
    endpoint: &str,
) -> Result<String, ApiError> {
    let response = client
        .post(format!("{endpoint}/auth/exchange_user_api_key"))
        .bearer_auth(api_key)
        .json(&serde_json::json!({}))
        .send()
        .await
        .map_err(|_| ApiError)?
        .error_for_status()
        .map_err(|_| ApiError)?;
    #[derive(Deserialize)]
    struct ApiKeyExchange {
        #[serde(rename = "accessToken")]
        access_token: String,
    }
    let exchange: ApiKeyExchange = response.json().await.map_err(|_| ApiError)?;
    if exchange.access_token.is_empty() {
        return Err(ApiError);
    }
    Ok(exchange.access_token)
}

async fn fetch_cursor_usage(endpoint: &str, token: &str) -> Result<CursorUsageResponse, ApiError> {
    let client = reqwest::Client::new();
    let response = client
        .post(format!(
            "{endpoint}/aiserver.v1.DashboardService/GetCurrentPeriodUsage"
        ))
        .bearer_auth(token)
        .header("connect-protocol-version", "1")
        .header("x-cursor-client-type", "cli")
        .json(&serde_json::json!({}))
        .send()
        .await
        .map_err(|_| ApiError)?
        .error_for_status()
        .map_err(|_| ApiError)?;
    response.json().await.map_err(|_| ApiError)
}

async fn read_cursor_usage_limits_at(
    settings: &CursorUsageSettings,
    environment: &HashMap<String, String>,
    default_endpoint: &str,
) -> ServerProviderUsageLimits {
    let checked_at = now_iso();
    let operation = async {
        let endpoint = settings
            .api_endpoint
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                environment
                    .get("CURSOR_API_ENDPOINT")
                    .map(|value| value.trim())
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or(default_endpoint);
        let endpoint = endpoint.strip_suffix('/').unwrap_or(endpoint).to_string();
        let mut token = trimmed_env(environment, "CURSOR_AUTH_TOKEN");
        let api_key = trimmed_env(environment, "CURSOR_API_KEY");
        if token.is_none()
            && let Some(api_key) = api_key
        {
            if endpoint != default_endpoint {
                return make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
                    checked_at: checked_at.clone(),
                    reason: "unsupported".to_string(),
                    message: Some(
                        "Cursor usage for an API key requires the default Cursor endpoint."
                            .to_string(),
                    ),
                });
            }
            let client = reqwest::Client::new();
            let exchanged = exchange_api_key_at(&client, &api_key, &endpoint).await.ok();
            match exchanged {
                Some(value) => token = Some(value),
                None => {
                    return make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
                        checked_at: checked_at.clone(),
                        reason: "probeFailed".to_string(),
                        message: Some("Cursor could not read usage limits.".to_string()),
                    });
                }
            }
        }
        let Some(token) = token else {
            return make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
                checked_at: checked_at.clone(),
                reason: "unsupported".to_string(),
                message: None,
            });
        };
        match fetch_cursor_usage(&endpoint, &token).await {
            Ok(body) => cursor_usage_response_to_limits(&body, &checked_at),
            Err(_) => make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
                checked_at: checked_at.clone(),
                reason: "probeFailed".to_string(),
                message: Some("Cursor could not read usage limits.".to_string()),
            }),
        }
    };
    match tokio::time::timeout(Duration::from_secs(10), operation).await {
        Ok(limits) => limits,
        Err(_) => make_unavailable_usage_limits(MakeUnavailableUsageLimitsInput {
            checked_at,
            reason: "probeFailed".to_string(),
            message: Some("Cursor could not read usage limits.".to_string()),
        }),
    }
}

/// `readCursorUsageLimits`.
pub async fn read_cursor_usage_limits(
    settings: &CursorUsageSettings,
    environment: &HashMap<String, String>,
) -> ServerProviderUsageLimits {
    read_cursor_usage_limits_at(settings, environment, DEFAULT_CURSOR_API_ENDPOINT).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const CHECKED_AT: &str = "2026-09-16T00:00:00.000Z";

    fn response(value: Value) -> CursorUsageResponse {
        serde_json::from_value(value).expect("cursor usage response")
    }

    #[test]
    fn uses_the_advertised_percentages_and_billing_cycle_reset() {
        let limits = cursor_usage_response_to_limits(
            &response(json!({
                "billingCycleEnd": "1789876386000",
                "planUsage": {
                    "totalPercentUsed": 72.4,
                    "autoPercentUsed": 69.5,
                    "apiPercentUsed": 100
                }
            })),
            CHECKED_AT,
        );
        let expected = [
            ("totalPercentUsed", "Overall", 72.4),
            ("autoPercentUsed", "Cursor Models", 69.5),
            ("apiPercentUsed", "Other Models", 100.0),
        ];
        for (id, label, used) in expected {
            let window = limits
                .windows
                .iter()
                .find(|window| window.id == id)
                .expect("window");
            assert_eq!(window.kind, "monthly");
            assert_eq!(window.label, label);
            assert_eq!(window.used_percent, used);
            assert_eq!(
                window.resets_at.as_deref(),
                Some("2026-09-20T03:53:06.000Z")
            );
        }
    }

    #[test]
    fn reports_the_billing_cycle_length_so_pace_can_be_computed() {
        let plan_usage = json!({
            "totalPercentUsed": 40,
            "autoPercentUsed": 30,
            "apiPercentUsed": 20
        });
        let durations = |start: Value, end: &str| {
            cursor_usage_response_to_limits(
                &response(json!({
                    "billingCycleStart": start,
                    "billingCycleEnd": end,
                    "planUsage": plan_usage
                })),
                CHECKED_AT,
            )
            .windows
            .iter()
            .map(|window| window.window_duration_mins)
            .collect::<Vec<_>>()
        };
        assert_eq!(
            durations(json!("1794045847072"), "1796637847072"),
            vec![Some(43_200), Some(43_200), Some(43_200)]
        );
        assert_eq!(
            durations(json!(1_796_637_847_072u64), "1799316247072"),
            vec![Some(44_640), Some(44_640), Some(44_640)]
        );
    }

    #[test]
    fn omits_the_cycle_length_when_the_start_is_missing_or_invalid() {
        for start in [
            None,
            Some(json!("")),
            Some(json!("0")),
            Some(json!("not-a-number")),
            Some(json!("1796637847072")),
        ] {
            let mut body = json!({
                "billingCycleEnd": "1796637847072",
                "planUsage": { "totalPercentUsed": 40 }
            });
            if let Some(start) = start {
                body["billingCycleStart"] = start;
            }
            let limits = cursor_usage_response_to_limits(&response(body), CHECKED_AT);
            assert_eq!(
                limits.windows,
                vec![ServerProviderUsageWindow {
                    id: "totalPercentUsed".to_string(),
                    kind: "monthly".to_string(),
                    label: "Overall".to_string(),
                    model_ids: None,
                    provider_ids: None,
                    used_percent: 40.0,
                    resets_at: Some("2026-12-07T10:04:07.072Z".to_string()),
                    window_duration_mins: None,
                }]
            );
        }
    }

    #[test]
    fn retains_unified_totals_for_account_aggregation() {
        let ids = |value: Value| {
            cursor_usage_response_to_limits(&response(value), CHECKED_AT)
                .windows
                .into_iter()
                .map(|window| window.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(json!({ "planUsage": { "totalPercentUsed": 1.77, "autoPercentUsed": 1.77 } })),
            vec!["autoPercentUsed", "totalPercentUsed"]
        );
        assert_eq!(
            ids(json!({ "planUsage": { "totalPercentUsed": 100, "apiPercentUsed": 100 } })),
            vec!["apiPercentUsed", "totalPercentUsed"]
        );
    }

    #[test]
    fn does_not_invent_unused_allowance_for_absent_buckets() {
        assert_eq!(
            cursor_usage_response_to_limits(&response(json!({ "planUsage": {} })), CHECKED_AT)
                .unavailable
                .map(|unavailable| unavailable.reason)
                .as_deref(),
            Some("unsupported")
        );
        assert_eq!(
            cursor_usage_response_to_limits(
                &response(json!({ "planUsage": { "totalPercentUsed": 0 } })),
                CHECKED_AT,
            )
            .windows,
            vec![ServerProviderUsageWindow {
                id: "totalPercentUsed".to_string(),
                kind: "monthly".to_string(),
                label: "Overall".to_string(),
                model_ids: None,
                provider_ids: None,
                used_percent: 0.0,
                resets_at: None,
                window_duration_mins: None,
            }]
        );
        let clamped = cursor_usage_response_to_limits(
            &response(json!({ "planUsage": { "totalPercentUsed": 150 } })),
            CHECKED_AT,
        );
        assert_eq!(clamped.windows[0].used_percent, 100.0);
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
        let mut request = Vec::new();
        let mut buffer = [0u8; 1024];
        loop {
            let read = socket.read(&mut buffer).await.unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&request);
            if let Some(headers_end) = text.find("\r\n\r\n") {
                let content_length = text[..headers_end]
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0);
                if request.len() >= headers_end + 4 + content_length {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&request).to_string()
    }

    async fn serve(
        status: &'static str,
        handler: impl Fn(&str) -> &'static str + Send + Sync + 'static,
    ) -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let request = read_request(&mut socket).await;
                let path = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                let _ = sender.send(request);
                let body = handler(&path);
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        (format!("http://{address}"), receiver)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn requires_explicit_credentials_and_accepts_an_auth_token() {
        let (endpoint, mut requests) =
            serve("200 OK", |_| r#"{"planUsage":{"totalPercentUsed":10}}"#).await;
        let mut environment = HashMap::new();
        let limits = read_cursor_usage_limits_at(
            &CursorUsageSettings {
                api_endpoint: Some(endpoint.clone()),
            },
            &environment,
            &endpoint,
        )
        .await;
        assert_eq!(
            limits
                .unavailable
                .as_ref()
                .map(|unavailable| unavailable.reason.as_str()),
            Some("unsupported")
        );
        assert!(requests.try_recv().is_err());

        environment.insert(
            "CURSOR_AUTH_TOKEN".to_string(),
            "explicit-token".to_string(),
        );
        let limits = read_cursor_usage_limits_at(
            &CursorUsageSettings {
                api_endpoint: Some(endpoint.clone()),
            },
            &environment,
            &endpoint,
        )
        .await;
        assert_eq!(limits.windows[0].used_percent, 10.0);
        let request = requests.recv().await.expect("request");
        assert!(
            request.starts_with(
                "POST /aiserver.v1.DashboardService/GetCurrentPeriodUsage HTTP/1.1\r\n"
            )
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer explicit-token")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reports_failed_requests_without_exposing_credentials_or_response_bodies() {
        let (endpoint, _requests) = serve("401 Unauthorized", |_| "private response").await;
        let mut environment = HashMap::new();
        environment.insert("CURSOR_AUTH_TOKEN".to_string(), "private-token".to_string());
        let limits = read_cursor_usage_limits_at(
            &CursorUsageSettings {
                api_endpoint: Some(endpoint.clone()),
            },
            &environment,
            &endpoint,
        )
        .await;
        let unavailable = limits.unavailable.expect("unavailable");
        assert_eq!(unavailable.reason, "probeFailed");
        assert_eq!(
            unavailable.message.as_deref(),
            Some("Cursor could not read usage limits.")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn exchanges_an_api_key_to_read_its_account_limits() {
        let (endpoint, mut requests) = serve("200 OK", |path| {
            if path.ends_with("/auth/exchange_user_api_key") {
                r#"{"accessToken":"api-key-access-token"}"#
            } else {
                r#"{"planUsage":{"totalPercentUsed":37}}"#
            }
        })
        .await;
        let mut environment = HashMap::new();
        environment.insert("CURSOR_API_KEY".to_string(), "api-key".to_string());
        let limits = read_cursor_usage_limits_at(
            &CursorUsageSettings { api_endpoint: None },
            &environment,
            &endpoint,
        )
        .await;
        assert_eq!(limits.windows[0].used_percent, 37.0);
        let first = requests.recv().await.expect("first request");
        let second = requests.recv().await.expect("second request");
        assert!(first.starts_with("POST /auth/exchange_user_api_key HTTP/1.1\r\n"));
        assert!(
            first
                .to_ascii_lowercase()
                .contains("authorization: bearer api-key")
        );
        assert!(
            second.starts_with(
                "POST /aiserver.v1.DashboardService/GetCurrentPeriodUsage HTTP/1.1\r\n"
            )
        );
        assert!(
            second
                .to_ascii_lowercase()
                .contains("authorization: bearer api-key-access-token")
        );
        assert!(
            second
                .to_ascii_lowercase()
                .contains("x-cursor-client-type: cli")
        );
        assert!(
            second
                .to_ascii_lowercase()
                .contains("connect-protocol-version: 1")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn does_not_send_an_api_key_to_a_custom_endpoint() {
        for (api_endpoint, environment) in [
            (
                Some("http://localhost:3000".to_string()),
                vec![("CURSOR_API_KEY", "api-key")],
            ),
            (
                None,
                vec![
                    ("CURSOR_API_ENDPOINT", "http://localhost:3000"),
                    ("CURSOR_API_KEY", "api-key"),
                ],
            ),
            (
                None,
                vec![
                    ("CURSOR_API_ENDPOINT", "https://cursor-proxy.example"),
                    ("CURSOR_API_KEY", "api-key"),
                ],
            ),
            (
                Some("https://cursor-proxy.example".to_string()),
                vec![("CURSOR_API_KEY", "api-key")],
            ),
        ] {
            let environment: HashMap<String, String> = environment
                .into_iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect();
            let limits = read_cursor_usage_limits_at(
                &CursorUsageSettings { api_endpoint },
                &environment,
                DEFAULT_CURSOR_API_ENDPOINT,
            )
            .await;
            let unavailable = limits.unavailable.expect("unavailable");
            assert_eq!(unavailable.reason, "unsupported");
            assert!(
                unavailable
                    .message
                    .as_deref()
                    .is_some_and(|message| message.contains("default Cursor endpoint"))
            );
        }
    }
}
