#![allow(dead_code)]

//! Port of `apps/server/src/device/SimlockDeviceHost.ts` lines 1–204: what the host and the
//! settings check share. The host itself is in [`open_lease`].

use std::collections::HashMap;
use std::time::Duration;

use indexmap::IndexMap;
use reqwest::Url;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

pub mod open_lease;

use crate::device::device_hub_operations::HttpClientRequest;
use crate::device::local_device_host::scope::{DeviceClock, HttpClientFn};

use crate::settings_secret_value::{
    SecretResolver, SettingsSecretUnresolvedError, SettingsSecretValue, require_settings_secret,
};

/// `CATALOG_TTL_MS` (line 40).
pub const CATALOG_TTL_MS: u64 = 60_000;
/// `REQUEST_TIMEOUT` (line 41).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// `OPEN_TIMEOUT` (line 43). The gateway queues a lease request for up to five minutes when every device is busy.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(7 * 60);
/// `COMMAND_TIMEOUT` (line 44).
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(2 * 60);
/// `RENEW_INTERVAL` (line 47).
pub const RENEW_INTERVAL: Duration = Duration::from_secs(2 * 60);
/// `STREAM_PATH` (line 48).
pub const STREAM_PATH: &str = r"^/vendor/serve-sim/helper/([^/]+)/stream\.avcc$";
/// `INPUT_PATH` (line 49).
pub const INPUT_PATH: &str = "/vendor/serve-sim/helper/ws";
/// `AGENT_DEVICE_PATH` (line 115).
pub const AGENT_DEVICE_PATH: &str = "/v1/agent-device";

/// `Catalog` schema (lines 51-60).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Catalog {
    pub platforms: Vec<CatalogPlatform>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CatalogPlatform {
    pub platform: String,
    #[serde(rename = "modelRuntimes")]
    pub model_runtimes: IndexMap<String, Vec<String>>,
    #[serde(rename = "modelClasses", default, deserialize_with = "present")]
    pub model_classes: Option<HashMap<String, String>>,
    #[serde(rename = "modelWorkers", default, deserialize_with = "present")]
    pub model_workers: Option<HashMap<String, Vec<String>>>,
}

/// `Schema.optional`: the key may be missing, but not null.
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    value: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(value).map(Some)
}

/// `decodeCatalog`: `Effect` decode, `None` on shape failure via `Err`.
pub fn decode_catalog(value: &Value) -> Result<Catalog, String> {
    serde_json::from_value(value.clone()).map_err(|e| e.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SessionRecord {
    #[serde(rename = "leaseId")]
    pub lease_id: String,
}

/// `decodeSessionRecord`: JSON string -> `{ leaseId }`.
pub fn decode_session_record(raw: &str) -> Result<SessionRecord, String> {
    serde_json::from_str(raw).map_err(|e| e.to_string())
}

/// `CliFailure` schema (lines 65-73).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CliFailure {
    pub error: CliFailureError,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CliFailureError {
    pub message: String,
    #[serde(default, deserialize_with = "present")]
    pub hint: Option<String>,
    #[serde(rename = "logPath", default, deserialize_with = "present")]
    pub log_path: Option<String>,
    /// An open bag; `line` holds the daemon's raw response when agent-device could not parse it.
    #[serde(default)]
    pub details: Option<Value>,
}

/// `responseLine` (lines 74-80): an object with a string `line`.
pub fn response_line(details: Option<&Value>) -> Option<&str> {
    let details = details?;
    if details.is_object()
        && details
            .as_object()?
            .get("line")
            .is_some_and(|v| v.is_string())
    {
        return details["line"].as_str();
    }
    None
}

/// `decodeCliFailure`: `None` on parse/shape failure.
pub fn decode_cli_failure(raw: &str) -> Option<CliFailure> {
    serde_json::from_str(raw).ok()
}

/// `describeCliFailure` (lines 82-92), using `ortres_shared::truncate` (300).
pub fn describe_cli_failure(failure: &CliFailure) -> String {
    let error = &failure.error;
    let line = response_line(error.details.as_ref());
    let mut parts: Vec<String> = Vec::new();
    parts.push(error.message.clone());
    if let Some(hint) = &error.hint {
        parts.push(hint.clone());
    }
    if let Some(line) = line.filter(|line| !line.is_empty()) {
        parts.push(format!(
            "The daemon answered: {}",
            ortres_shared::string::truncate(line, 300)
        ));
    }
    if let Some(log_path) = error.log_path.as_ref().filter(|path| !path.is_empty()) {
        parts.push(format!("Log: {log_path}"));
    }
    parts.join(" ")
}

/// `Lease` (lines 94-105).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Lease {
    pub lease_id: String,
    pub platform: String,
    pub name: String,
    pub version: String,
    pub session: String,
    pub dir: String,
    pub config_path: String,
    pub install_directory: String,
    /// The token the lease was opened with; ending it must not depend on reading the secret again.
    pub token: String,
}

/// `catalogId` (line 107).
pub fn catalog_id(platform: &str, model: &str) -> String {
    format!("simlock:{platform}:{model}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogId {
    pub platform: String,
    pub model: String,
}

/// `parseCatalogId` (lines 108-111): `^simlock:(ios|android):(.+)$`.
pub fn parse_catalog_id(id: &str) -> Option<CatalogId> {
    let rest = id.strip_prefix("simlock:")?;
    let (platform, model) = rest.split_once(':')?;
    if model.is_empty() || !matches!(platform, "ios" | "android") {
        return None;
    }
    Some(CatalogId {
        platform: platform.to_owned(),
        model: model.to_owned(),
    })
}

/// `platformVersion` (lines 112-113).
pub fn platform_version(platform: &str, runtime: Option<&str>) -> String {
    let label = if platform == "ios" { "iOS" } else { "Android" };
    match runtime {
        Some(runtime) => format!("{label} {runtime}"),
        None => label.to_owned(),
    }
}

/// `sameOrigin` (lines 116-122) via `reqwest::Url`.
pub fn same_origin(left: &str, right: &str) -> bool {
    match (Url::parse(left), Url::parse(right)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin(),
        _ => false,
    }
}

/// The gateway and token this machine's agent-device uses (lines 128-134).
/// `gatewayUrl` is the daemon base URL minus `/v1/agent-device`, trailing
/// slashes stripped before the suffix check, exactly like the TS
/// `trim().replace(/\/+$/, "")` + `endsWith` + `URL.canParse` sequence.
pub fn machine_simlock_token(environment: &HashMap<String, String>) -> Option<MachineSimlockToken> {
    let base_raw = environment.get("AGENT_DEVICE_DAEMON_BASE_URL")?.trim();
    let base = base_raw.trim_end_matches('/');
    let agent_token = environment.get("AGENT_DEVICE_DAEMON_AUTH_TOKEN")?.trim();
    if !base.ends_with(AGENT_DEVICE_PATH) || agent_token.is_empty() {
        return None;
    }
    let gateway_url = &base[..base.len() - AGENT_DEVICE_PATH.len()];
    Url::parse(gateway_url).ok()?;
    Some(MachineSimlockToken {
        gateway_url: gateway_url.to_owned(),
        agent_token: agent_token.to_owned(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineSimlockToken {
    pub gateway_url: String,
    pub agent_token: String,
}

/// Where a resolved token came from (`"settings" | "env"`).
pub type SimlockTokenSource = &'static str;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSimlockToken {
    pub agent_token: String,
    pub source: SimlockTokenSource,
}

/// A saved token bound to its gateway (`{ gatewayUrl, agentToken }` in TS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSimlockToken {
    pub gateway_url: String,
    pub agent_token: SettingsSecretValue,
}

/// `resolveSimlockToken` (lines 141-156): the saved token only for its own
/// gateway; a saved secret reference that cannot be read fails instead of
/// falling back to this machine's token.
pub async fn resolve_simlock_token<R: SecretResolver>(
    secrets: &R,
    gateway_url: &str,
    saved: Option<SavedSimlockToken>,
    environment: &HashMap<String, String>,
) -> Result<Option<ResolvedSimlockToken>, SettingsSecretUnresolvedError> {
    if let Some(saved) = &saved {
        // `saved?.agentToken` truthiness in TS: an empty Literal("") is falsy.
        let has_token = match &saved.agent_token {
            SettingsSecretValue::Literal(value) => !value.is_empty(),
            SettingsSecretValue::Reference(_) => true,
        };
        if has_token && same_origin(&saved.gateway_url, gateway_url) {
            return require_settings_secret(secrets, saved.agent_token.clone())
                .await
                .map(|agent_token| {
                    Some(ResolvedSimlockToken {
                        agent_token,
                        source: "settings",
                    })
                });
        }
    }
    let machine = machine_simlock_token(environment);
    Ok(match machine {
        Some(machine) if same_origin(&machine.gateway_url, gateway_url) => {
            Some(ResolvedSimlockToken {
                agent_token: machine.agent_token,
                source: "env",
            })
        }
        _ => None,
    })
}

/// What went wrong talking to a gateway, without the gateway's own text
/// (lines 159-172). `cause` keeps the discriminant of the gateway failure
/// chain: timeout / http status / transport / other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatewayFailureCause {
    Timeout,
    StatusCode(u16),
    Transport,
    Other,
}

/// `describeGatewayFailure`.
pub fn describe_gateway_failure(
    cause: &GatewayFailureCause,
    gateway_url: &str,
    token_owner: &str,
) -> String {
    match cause {
        GatewayFailureCause::Timeout => {
            format!("Could not reach the Simlock gateway at {gateway_url}.")
        }
        GatewayFailureCause::StatusCode(401 | 403) => {
            format!("The Simlock gateway refused the agent token for {token_owner}.")
        }
        GatewayFailureCause::StatusCode(status) => {
            format!("The Simlock gateway at {gateway_url} answered HTTP {status}.")
        }
        GatewayFailureCause::Transport => {
            format!("Could not reach the Simlock gateway at {gateway_url}.")
        }
        GatewayFailureCause::Other => {
            format!("The Simlock gateway at {gateway_url} sent an answer T3 could not read.")
        }
    }
}

/// `Effect.timeout(REQUEST_TIMEOUT)` over a request that needs a 2xx answer, read as JSON.
pub async fn gateway_request(
    http: &HttpClientFn,
    clock: &dyn DeviceClock,
    request: HttpClientRequest,
) -> Result<Value, GatewayFailureCause> {
    let answer = tokio::select! {
        biased;
        answer = http(request) => answer,
        () = clock.sleep(REQUEST_TIMEOUT) => return Err(GatewayFailureCause::Timeout),
    };
    let response = answer.map_err(|_| GatewayFailureCause::Transport)?;
    if !(200..300).contains(&response.status) {
        return Err(GatewayFailureCause::StatusCode(response.status));
    }
    if response.body.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&response.body).map_err(|_| GatewayFailureCause::Other)
}

/// What `decodeIdentity` reads.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SimlockIdentity {
    pub name: String,
    pub role: String,
}

/// `simlockIdentity`: who the gateway says a token is, via `GET /v1/identity`.
pub async fn simlock_identity(
    http: &HttpClientFn,
    clock: &dyn DeviceClock,
    gateway_url: &str,
    agent_token: &str,
) -> Result<SimlockIdentity, GatewayFailureCause> {
    let gateway = gateway_url.strip_suffix('/').unwrap_or(gateway_url);
    let request = HttpClientRequest {
        method: "GET".to_owned(),
        url: format!("{gateway}/v1/identity"),
        body: None,
        bearer_token: Some(agent_token.to_owned()),
    };
    let identity = gateway_request(http, clock, request).await?;
    serde_json::from_value(identity).map_err(|_| GatewayFailureCause::Other)
}

/// One `DevicePlatformAvailability`; no `reason` leaves its key out.
pub fn status(platform: &str, available: bool, reason: Option<&str>) -> Value {
    let mut record = serde_json::Map::new();
    record.insert("platform".to_owned(), Value::String(platform.to_owned()));
    record.insert("available".to_owned(), Value::Bool(available));
    if let Some(reason) = reason {
        record.insert("reason".to_owned(), Value::String(reason.to_owned()));
    }
    Value::Object(record)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::device::device_hub_operations::HttpClientResponse;
    use crate::device::local_device_host::scope::SystemClock;
    use futures::future::BoxFuture;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    struct MockSecrets {
        values: HashMap<String, String>,
    }

    impl SecretResolver for MockSecrets {
        async fn read(
            &self,
            references: &[crate::settings_secret_value::SecretReference],
        ) -> Vec<Option<String>> {
            references
                .iter()
                .map(|r| {
                    self.values
                        .get(&format!("{}#{}", r.provider, r.reference))
                        .cloned()
                })
                .collect()
        }
        async fn label(&self, provider: &str) -> String {
            provider.to_owned()
        }
    }

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn constants_match_ts_values() {
        assert_eq!(CATALOG_TTL_MS, 60_000);
        assert_eq!(REQUEST_TIMEOUT, Duration::from_secs(15));
        assert_eq!(OPEN_TIMEOUT, Duration::from_secs(7 * 60));
        assert_eq!(COMMAND_TIMEOUT, Duration::from_secs(2 * 60));
        assert_eq!(RENEW_INTERVAL, Duration::from_secs(2 * 60));
        assert_eq!(
            STREAM_PATH,
            r"^/vendor/serve-sim/helper/([^/]+)/stream\.avcc$"
        );
        assert_eq!(INPUT_PATH, "/vendor/serve-sim/helper/ws");
    }

    #[test]
    fn catalog_and_session_record_decode() {
        let catalog = decode_catalog(&json!({
            "platforms": [{
                "platform": "ios",
                "modelRuntimes": {"iPhone 17 Pro": ["27.0"], "iPhone 12": []},
                "modelClasses": {"iPhone 17 Pro": "phone", "iPhone 12": "phone"},
                "modelWorkers": {"iPhone 17 Pro": ["w1"]}
            }]
        }))
        .expect("catalog");
        assert_eq!(catalog.platforms.len(), 1);
        assert_eq!(catalog.platforms[0].platform, "ios");
        assert_eq!(
            catalog.platforms[0].model_runtimes["iPhone 12"],
            Vec::<String>::new()
        );
        assert!(decode_catalog(&json!({"platforms": "nope"})).is_err());
        let record = decode_session_record(r#"{"leaseId":"L1"}"#).expect("record");
        assert_eq!(record.lease_id, "L1");
        assert!(decode_session_record("nope").is_err());
    }

    #[test]
    fn cli_failure_describe_includes_daemon_line_and_log() {
        let failure = decode_cli_failure(
            r#"{"error":{"message":"open failed","hint":"retry","logPath":"/tmp/x.log","details":{"line":"  boom  "}}}"#,
        )
        .expect("failure");
        assert_eq!(
            describe_cli_failure(&failure),
            format!(
                "open failed retry The daemon answered: {} Log: /tmp/x.log",
                ortres_shared::string::truncate("  boom  ", 300)
            )
        );
        assert_eq!(
            response_line(failure.error.details.as_ref()),
            Some("  boom  ")
        );
        let plain = CliFailure {
            error: CliFailureError {
                message: "m".into(),
                hint: None,
                log_path: None,
                details: None,
            },
        };
        assert_eq!(describe_cli_failure(&plain), "m");
        assert!(decode_cli_failure("nope").is_none());
        let long = format!("{}tail", "x".repeat(400));
        let failure = CliFailure {
            error: CliFailureError {
                message: "m".into(),
                hint: None,
                log_path: None,
                details: Some(json!({"line": long})),
            },
        };
        assert!(describe_cli_failure(&failure).contains("..."));
    }

    #[test]
    fn empty_parts_are_left_out_and_null_ones_are_no_failure_report() {
        let raw = r#"{"error":{"message":"m","logPath":"","details":{"line":""}}}"#;
        assert_eq!(describe_cli_failure(&decode_cli_failure(raw).unwrap()), "m");
        assert!(decode_cli_failure(r#"{"error":{"message":"m","hint":null}}"#).is_none());
        let null_classes = json!({
            "platforms": [{ "platform": "ios", "modelRuntimes": {}, "modelClasses": null }],
        });
        assert!(decode_catalog(&null_classes).is_err());
    }

    fn answering(
        status: u16,
        body: &'static str,
    ) -> (HttpClientFn, Arc<Mutex<Vec<HttpClientRequest>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let http: HttpClientFn = Arc::new(move |request| {
            seen.lock().unwrap().push(request);
            Box::pin(async move {
                Ok(HttpClientResponse {
                    status,
                    body: body.as_bytes().to_vec(),
                })
            })
        });
        (http, requests)
    }

    #[tokio::test]
    async fn identity_names_the_token_or_says_what_went_wrong() {
        let (http, requests) = answering(200, r#"{"name":"mini","role":"agent"}"#);
        let identity = simlock_identity(&http, &SystemClock, "https://gw/", "token")
            .await
            .unwrap();
        assert_eq!(
            (identity.name.as_str(), identity.role.as_str()),
            ("mini", "agent")
        );
        assert_eq!(
            requests.lock().unwrap()[0],
            HttpClientRequest {
                method: "GET".to_owned(),
                url: "https://gw/v1/identity".to_owned(),
                body: None,
                bearer_token: Some("token".to_owned()),
            }
        );
        for (status, body, cause) in [
            (401, "{}", GatewayFailureCause::StatusCode(401)),
            (200, "<html>", GatewayFailureCause::Other),
            (200, "{}", GatewayFailureCause::Other),
        ] {
            let (http, _) = answering(status, body);
            assert_eq!(
                simlock_identity(&http, &SystemClock, "https://gw", "t").await,
                Err(cause)
            );
        }
        let http: HttpClientFn = Arc::new(|_| {
            Box::pin(async {
                Err(Arc::new(std::io::Error::other("refused"))
                    as Arc<dyn std::error::Error + Send + Sync>)
            })
        });
        let refused = simlock_identity(&http, &SystemClock, "https://gw", "t").await;
        assert_eq!(refused, Err(GatewayFailureCause::Transport));
    }

    struct ElapsedClock;

    impl DeviceClock for ElapsedClock {
        fn now_ms(&self) -> i64 {
            0
        }

        fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
            assert_eq!(duration, REQUEST_TIMEOUT);
            Box::pin(async {})
        }
    }

    #[tokio::test]
    async fn a_gateway_that_never_answers_times_out() {
        let http: HttpClientFn = Arc::new(|_| Box::pin(std::future::pending()));
        let answer = simlock_identity(&http, &ElapsedClock, "https://gw", "t").await;
        assert_eq!(answer, Err(GatewayFailureCause::Timeout));
    }

    #[test]
    fn catalog_id_roundtrip_and_platform_version() {
        assert_eq!(
            catalog_id("ios", "iPhone 17 Pro"),
            "simlock:ios:iPhone 17 Pro"
        );
        assert_eq!(
            parse_catalog_id("simlock:android:Pixel 9"),
            Some(CatalogId {
                platform: "android".into(),
                model: "Pixel 9".into()
            })
        );
        assert!(parse_catalog_id("simlock:windows:X").is_none());
        assert!(parse_catalog_id("other:ios:X").is_none());
        assert!(parse_catalog_id("simlock:ios:").is_none());
        assert_eq!(platform_version("ios", Some("27.0")), "iOS 27.0");
        assert_eq!(platform_version("android", None), "Android");
    }

    #[test]
    fn same_origin_and_machine_token() {
        assert!(same_origin(
            "https://simlock.test:4700/",
            "https://simlock.test:4700/v1/catalog"
        ));
        assert!(!same_origin(
            "https://simlock.test:4700",
            "https://elsewhere.example:4700"
        ));
        assert!(!same_origin("not a url", "https://simlock.test:4700"));
        let machine = machine_simlock_token(&env(&[
            (
                "AGENT_DEVICE_DAEMON_BASE_URL",
                "https://simlock.test:4700/v1/agent-device/",
            ),
            ("AGENT_DEVICE_DAEMON_AUTH_TOKEN", " agent-token "),
        ]))
        .expect("machine token");
        assert_eq!(machine.gateway_url, "https://simlock.test:4700");
        assert_eq!(machine.agent_token, "agent-token");
        assert!(machine_simlock_token(&env(&[])).is_none());
        assert!(
            machine_simlock_token(&env(&[
                (
                    "AGENT_DEVICE_DAEMON_BASE_URL",
                    "https://simlock.test:4700/other"
                ),
                ("AGENT_DEVICE_DAEMON_AUTH_TOKEN", "t"),
            ]))
            .is_none()
        );
    }

    #[tokio::test]
    async fn resolve_simlock_token_saved_only_for_own_gateway() {
        let secrets = MockSecrets {
            values: HashMap::new(),
        };
        let saved = Some(SavedSimlockToken {
            gateway_url: "https://simlock.test:4700".into(),
            agent_token: SettingsSecretValue::Literal("saved-token".into()),
        });
        let got = resolve_simlock_token(
            &secrets,
            "https://simlock.test:4700",
            saved.clone(),
            &env(&[]),
        )
        .await
        .expect("resolve");
        assert_eq!(got.expect("token").source, "settings");
        let wrong =
            resolve_simlock_token(&secrets, "https://elsewhere.example:4700", saved, &env(&[]))
                .await
                .expect("resolve");
        assert!(wrong.is_none());
        let machine_env = env(&[
            (
                "AGENT_DEVICE_DAEMON_BASE_URL",
                "https://simlock.test:4700/v1/agent-device",
            ),
            ("AGENT_DEVICE_DAEMON_AUTH_TOKEN", "agent-token"),
        ]);
        let from_env =
            resolve_simlock_token(&secrets, "https://simlock.test:4700", None, &machine_env)
                .await
                .expect("resolve");
        assert_eq!(from_env.expect("env token").source, "env");
    }

    #[test]
    fn describe_gateway_failure_messages_and_availability_shape() {
        assert_eq!(
            describe_gateway_failure(&GatewayFailureCause::Timeout, "https://gw", "Device pool"),
            "Could not reach the Simlock gateway at https://gw."
        );
        assert_eq!(
            describe_gateway_failure(
                &GatewayFailureCause::StatusCode(403),
                "https://gw",
                "Device pool"
            ),
            "The Simlock gateway refused the agent token for Device pool."
        );
        assert_eq!(
            describe_gateway_failure(
                &GatewayFailureCause::StatusCode(500),
                "https://gw",
                "Device pool"
            ),
            "The Simlock gateway at https://gw answered HTTP 500."
        );
        assert_eq!(
            status("ios", false, Some("The pool has no iOS devices.")),
            json!({"platform": "ios", "available": false, "reason": "The pool has no iOS devices."})
        );
        assert_eq!(
            status("android", true, None),
            json!({"platform": "android", "available": true})
        );
    }
}
