//! `apps/server/src/cloud/relayResponse.ts`: what an answer of the relay means for the caller, and
//! one JSON call to it.

use std::collections::HashMap;
use std::time::Duration;

use futures::StreamExt as _;
use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::js_trim;
use reqwest::Method;
use serde_json::Value;

use crate::forge::source_control_github::server_git_hub_rest::{
    HttpClient, HttpRequest, HttpResponse,
};

const MAX_RETRY_AFTER_MS: f64 = 15.0 * 60.0 * 1000.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rejection {
    Unauthorized,
    Forbidden,
    Rejected,
    /// The only one worth another try.
    Unavailable,
}

/// `RelayRequestError`. The description never holds what was sent.
pub struct RelayRequestError {
    pub rejection: Rejection,
    pub description: String,
    /// How long the relay asked callers to wait.
    pub retry_after_ms: Option<u64>,
}

impl RelayRequestError {
    /// `relayRequestError`, with why there is no answer to speak of.
    pub fn incomplete(why: &str) -> Self {
        Self {
            rejection: Rejection::Unavailable,
            description: format!(
                "Could not complete the Ortres Connect relay request. {why} Check this machine's network connection and relay availability, then retry."
            ),
            retry_after_ms: None,
        }
    }

    pub fn unexpected() -> Self {
        Self::incomplete("The relay returned an unexpected response.")
    }
}

/// A member of `RelayProtectedError`: its message, its reason and its trace id.
struct ProtectedError {
    tag: String,
    message: String,
    reason: Option<String>,
    trace_id: String,
}

fn known_reasons(tag: &str) -> Option<(&'static str, &'static [&'static str])> {
    Some(match tag {
        "RelayAuthInvalidError" => (
            "auth_invalid",
            &[
                "missing_bearer",
                "invalid_bearer",
                "invalid_dpop",
                "not_authorized",
            ],
        ),
        "RelayEnvironmentLinkProofExpiredError" => ("environment_link_proof_expired", &[]),
        "RelayEnvironmentLinkProofInvalidError" => (
            "environment_link_proof_invalid",
            &[
                "invalid_signature_or_scope",
                "descriptor_mismatch",
                "replayed_nonce",
                "challenge_invalid",
                "origin_not_allowed",
                "endpoint_not_secure",
                "environment_key_mismatch",
            ],
        ),
        "RelayEnvironmentConnectNotAuthorizedError" => (
            "environment_connect_not_authorized",
            &[
                "client_proof_key_thumbprint_missing",
                "environment_link_not_found",
                "endpoint_provider_not_managed",
                "managed_endpoint_allocation_not_found",
                "managed_endpoint_base_domain_not_configured",
                "managed_endpoint_allocation_not_ready",
                "managed_endpoint_hostname_invalid",
                "managed_endpoint_mismatch",
            ],
        ),
        "RelayEnvironmentEndpointUnavailableError" => (
            "environment_endpoint_unavailable",
            &["endpoint_request_failed", "endpoint_response_invalid"],
        ),
        "RelayEnvironmentEndpointTimedOutError" => ("environment_endpoint_timed_out", &[]),
        "RelayEnvironmentLinkFailedError" => (
            "environment_link_failed",
            &[
                "link_persistence_failed",
                "credential_persistence_failed",
                "replay_persistence_failed",
                "internal_error",
            ],
        ),
        "RelayEnvironmentLinkUnavailableError" => (
            "environment_link_unavailable",
            &[
                "managed_endpoint_not_configured",
                "managed_endpoint_provisioning_failed",
            ],
        ),
        "RelayEnvironmentLinkLimitExceededError" => ("environment_link_limit_exceeded", &[]),
        "RelayAgentActivityPublishProofExpiredError" => {
            ("agent_activity_publish_proof_expired", &[])
        }
        "RelayAgentActivityPublishProofInvalidError" => (
            "agent_activity_publish_proof_invalid",
            &["invalid_signature_or_payload", "replayed_nonce"],
        ),
        "RelayInternalError" => (
            "internal_error",
            &[
                "database_unavailable",
                "persistence_failed",
                "upstream_unavailable",
                "internal_error",
            ],
        ),
        _ => return None,
    })
}

impl ProtectedError {
    fn decode(body: &Value) -> Option<Self> {
        let text = |name: &str| body.get(name).and_then(Value::as_str);
        let tag = text("_tag")?;
        let (code, reasons) = known_reasons(tag)?;
        let trace_id = js_trim(text("traceId")?);
        if text("code")? != code || trace_id.is_empty() || !has_valid_extras(tag, body) {
            return None;
        }
        let may_lack_reason = tag == "RelayEnvironmentConnectNotAuthorizedError"
            && body.get("reason").is_none_or(Value::is_null);
        let reason = if reasons.is_empty() || may_lack_reason {
            None
        } else {
            Some(text("reason").filter(|reason| reasons.contains(reason))?)
        };
        let of = reason.unwrap_or_default();
        let message = match tag {
            "RelayAuthInvalidError" => format!("Relay authentication failed: {of}"),
            "RelayEnvironmentLinkProofExpiredError" => {
                "Relay environment link proof expired".to_owned()
            }
            "RelayEnvironmentLinkProofInvalidError" => {
                format!("Relay environment link proof is invalid: {of}")
            }
            "RelayEnvironmentConnectNotAuthorizedError" => match reason {
                Some(reason) => {
                    format!("Relay environment connection is not authorized: {reason}")
                }
                None => "Relay environment connection is not authorized".to_owned(),
            },
            "RelayEnvironmentEndpointUnavailableError" => {
                format!("Relay environment endpoint is unavailable: {of}")
            }
            "RelayEnvironmentEndpointTimedOutError" => {
                "Relay environment endpoint request timed out".to_owned()
            }
            "RelayEnvironmentLinkFailedError" => format!("Relay environment link failed: {of}"),
            "RelayEnvironmentLinkUnavailableError" => {
                format!("Relay environment link is unavailable: {of}")
            }
            "RelayEnvironmentLinkLimitExceededError" => format!(
                "Relay managed tunnel limit reached: this account allows at most {} tunnels",
                body.get("maxTunnels")?.as_f64()?
            ),
            "RelayAgentActivityPublishProofExpiredError" => {
                "Relay agent activity publish proof expired".to_owned()
            }
            "RelayAgentActivityPublishProofInvalidError" => {
                format!("Relay agent activity publish proof is invalid: {of}")
            }
            _ => format!("Relay internal error: {of}"),
        };
        Some(Self {
            tag: tag.to_owned(),
            message,
            reason: reason.map(str::to_owned),
            trace_id: trace_id.to_owned(),
        })
    }

    /// `recoveryHint`.
    fn hint(&self) -> &'static str {
        match self.tag.as_str() {
            "RelayEnvironmentLinkLimitExceededError" => {
                "Unlink an unused environment in Ortres Connect, then restart Ortres on this machine."
            }
            "RelayAuthInvalidError" => {
                "Run `t3 connect login` to check this machine's authorization. If the stored credential was revoked, sign out with `t3 connect logout`, then run `t3 connect` again. Restart Ortres after signing in."
            }
            "RelayEnvironmentLinkProofInvalidError"
                if self.reason.as_deref() == Some("environment_key_mismatch") =>
            {
                "Ortres Connect already has this environment linked with a different key. Unlink it in Ortres Connect, then restart Ortres on this machine."
            }
            "RelayEnvironmentLinkProofInvalidError" | "RelayEnvironmentLinkProofExpiredError" => {
                "Check this machine's date and time, update Ortres, then restart it."
            }
            _ => {
                "Retry when the relay is available. If this continues, include the trace ID when reporting it."
            }
        }
    }
}

/// The fields that some of these errors have beside their reason, which may be absent.
fn has_valid_extras(tag: &str, body: &Value) -> bool {
    let listed = |name: &str, known: &[&str]| {
        body.get(name)
            .is_none_or(|value| value.as_str().is_some_and(|value| known.contains(&value)))
    };
    match tag {
        "RelayAuthInvalidError" => listed(
            "dpopFailureReason",
            &[
                "time_window",
                "key_mismatch",
                "request_mismatch",
                "token_mismatch",
                "replay",
                "invalid_proof",
            ],
        ),
        "RelayEnvironmentEndpointUnavailableError" => {
            listed(
                "endpointFailure",
                &[
                    "tunnel_down",
                    "origin_unreachable",
                    "dns",
                    "tls",
                    "refused",
                    "timeout",
                    "invalid_response",
                    "unknown",
                ],
            ) && body.get("endpointStatus").is_none_or(Value::is_number)
        }
        "RelayEnvironmentLinkUnavailableError" => {
            body.get("provisioningStage").is_none_or(|stage| {
                stage
                    .as_str()
                    .is_some_and(|stage| !js_trim(stage).is_empty())
            })
        }
        _ => true,
    }
}

fn parse_retry_after(value: &str, now_ms: i64) -> Option<u64> {
    let trimmed = js_trim(value);
    let millis = if !trimmed.is_empty() && trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        trimmed.parse::<f64>().ok()? * 1000.0
    } else {
        (date_parse(trimmed)? - now_ms) as f64
    };
    (millis.is_finite() && millis > 0.0).then(|| millis.min(MAX_RETRY_AFTER_MS) as u64)
}

/// `filterRelayResponse` of an answer that is no success.
pub fn refused_by_relay(
    status: u16,
    headers: &HashMap<String, String>,
    body: &[u8],
    now_ms: i64,
) -> RelayRequestError {
    let decoded = serde_json::from_slice(body)
        .ok()
        .and_then(|body| ProtectedError::decode(&body));
    let description = match &decoded {
        Some(error) => format!(
            "Ortres Connect: {}. {} Trace ID: {}.",
            error.message,
            error.hint(),
            error.trace_id
        ),
        None => {
            let is_ray = |ray: &&String| {
                (1..=128).contains(&ray.len())
                    && ray
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            };
            let ray = headers.get("cf-ray").filter(is_ray);
            let ray = ray.map(|ray| format!(" Cloudflare Ray ID: {ray}."));
            format!(
                "Ortres Connect relay returned HTTP {status} without a recognized error response. Check relay access and any proxy or firewall restrictions, then restart Ortres.{}",
                ray.unwrap_or_default()
            )
        }
    };
    // An expired proof can come of a wrong clock; every other 401 is permanent.
    let is_expired = decoded
        .as_ref()
        .is_some_and(|error| error.tag == "RelayEnvironmentLinkProofExpiredError");
    let rejection = match status {
        401 if is_expired => Rejection::Unavailable,
        401 => Rejection::Unauthorized,
        403 => Rejection::Forbidden,
        408 | 429 => Rejection::Unavailable,
        400..=499 => Rejection::Rejected,
        _ => Rejection::Unavailable,
    };
    let retry_after = headers
        .get("retry-after")
        .filter(|_| rejection == Rejection::Unavailable && status != 401);
    RelayRequestError {
        rejection,
        description,
        retry_after_ms: retry_after.and_then(|value| parse_retry_after(value, now_ms)),
    }
}

/// The whole body. `None` when it broke off.
pub async fn read_body(response: HttpResponse) -> Option<Vec<u8>> {
    let mut stream = response.body;
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        body.extend_from_slice(&chunk.ok()?);
    }
    Some(body)
}

/// A request to the relay, which only its bearer may make. No `Debug`.
pub struct RelayCall<'a> {
    pub method: Method,
    pub url: String,
    pub token: &'a str,
    pub payload: Option<Value>,
    pub timeout: Duration,
}

/// `relayClientRequest`: the JSON of a success, whose shape the caller still checks. The timeout
/// covers the body too.
pub async fn call_relay(
    http: &HttpClient,
    call: RelayCall<'_>,
    now_ms: i64,
) -> Result<Value, RelayRequestError> {
    let mut headers = vec![("authorization".to_owned(), format!("Bearer {}", call.token))];
    if call.payload.is_some() {
        headers.push(("content-type".to_owned(), "application/json".to_owned()));
    }
    let request = HttpRequest {
        method: call.method,
        url: call.url,
        headers,
        body: call.payload.map(|payload| payload.to_string().into_bytes()),
    };
    let answer = async {
        let failed = |reason: &str| {
            RelayRequestError::incomplete(&format!("The relay request failed ({reason})."))
        };
        let response = http(request).await.map_err(|_| failed("TransportError"))?;
        let (status, headers) = (response.status, response.headers.clone());
        let body = read_body(response).await;
        if !(200..300).contains(&status) {
            let body = body.unwrap_or_default();
            return Err(refused_by_relay(status, &headers, &body, now_ms));
        }
        serde_json::from_slice(&body.unwrap_or_default()).map_err(|_| failed("DecodeError"))
    };
    match tokio::time::timeout(call.timeout, answer).await {
        Ok(answer) => answer,
        Err(_) => Err(RelayRequestError::unexpected()),
    }
}
