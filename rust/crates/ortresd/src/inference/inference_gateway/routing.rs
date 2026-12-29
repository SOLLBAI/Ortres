//! Port of `apps/server/src/inference/InferenceRouting.ts`: which servers may take a request, and
//! which one a conversation has to stay on.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::BoxFuture;
use ortres_provider::provider_core::server_inference_gateway::InferenceApiProtocol;
use serde_json::Value;

use crate::git_without_node::ReadSettings;
use crate::inference::inference_server_registry::{Endpoint, parse_base_url, routes_alike};

const MAX_RESPONSE_AFFINITIES: usize = 4_096;

/// Connection-phase failures: the request never left this machine, so another server may take it.
const PRE_DISPATCH_CODES: [&str; 10] = [
    "ECONNREFUSED",
    "ENOTFOUND",
    "EAI_AGAIN",
    "EHOSTUNREACH",
    "ENETUNREACH",
    "CERT_HAS_EXPIRED",
    "DEPTH_ZERO_SELF_SIGNED_CERT",
    "SELF_SIGNED_CERT_IN_CHAIN",
    "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
    "ERR_TLS_CERT_ALTNAME_INVALID",
];

pub fn is_pre_dispatch_failure(code: &str) -> bool {
    PRE_DISPATCH_CODES.contains(&code)
}

/// The trimmed `apiKey` of a server's settings. `None` when its secret cannot be read.
pub type ReadApiKey = Arc<dyn Fn(Value) -> BoxFuture<'static, Option<String>> + Send + Sync>;
/// The registry's snapshots as they are now.
pub type Snapshots = Arc<dyn Fn() -> Vec<Value> + Send + Sync>;

#[derive(Debug, PartialEq, Eq)]
pub enum RoutingError {
    NotRegistered,
    AffinityUnavailable(String),
    SecretUnreadable,
}

impl RoutingError {
    pub fn message(&self) -> String {
        match self {
            Self::NotRegistered => "This inference server is off or not registered.".to_owned(),
            Self::AffinityUnavailable(issuer) => format!(
                "The previous response lives on inference server \"{issuer}\", which is not available; it cannot continue on another server."
            ),
            Self::SecretUnreadable => "Could not read the server's API key.".to_owned(),
        }
    }
}

/// No `Debug`: it holds the server's key.
#[derive(Clone)]
pub struct RouteTarget {
    pub server_id: String,
    pub base: String,
    pub api_key: String,
    /// Per the registry; a target that is not ready is skipped when another follows it.
    pub ready: bool,
    /// The credential's server, when this target is another one.
    pub fallback_from: Option<String>,
}

pub struct RouteRequest<'a> {
    /// The server the credential is for.
    pub primary: &'a str,
    /// The primary's settings when the credential was issued, used instead of its current ones.
    pub pinned: &'a Value,
    pub protocol: InferenceApiProtocol,
    pub model: &'a str,
    pub previous_response_id: Option<&'a str>,
    /// Estimated prompt plus reserved output, for the fallback's context window.
    pub context_tokens: f64,
}

pub struct InferenceRouting {
    settings: ReadSettings,
    snapshots: Snapshots,
    read_api_key: ReadApiKey,
    /// Which server gave each response, the oldest first.
    responses: Mutex<VecDeque<(String, String)>>,
}

/// What one plan is made from.
struct Known<'a> {
    request: &'a RouteRequest<'a>,
    settings: &'a Value,
    snapshots: &'a [Value],
}

impl Known<'_> {
    fn snapshot(&self, id: &str) -> Option<&Value> {
        self.snapshots.iter().find(|snapshot| snapshot["id"] == id)
    }

    fn is_ready(&self, id: &str) -> bool {
        self.snapshot(id)
            .is_some_and(|snapshot| snapshot["status"] == "ready")
    }

    /// The registry probes the current settings, which say nothing about a moved or disabled pin.
    fn pin_was_probed(&self) -> bool {
        let live = self.settings["inferenceServers"].get(self.request.primary);
        live.is_some_and(|live| live["enabled"] == true && routes_alike(self.request.pinned, live))
    }

    fn serves(&self, id: &str) -> bool {
        let Some(snapshot) = self.snapshot(id) else {
            return false;
        };
        let mut models = snapshot["models"].as_array().into_iter().flatten();
        let Some(model) = models.find(|model| model["id"] == self.request.model) else {
            return false;
        };
        let mut protocols = snapshot["apiProtocols"].as_array().into_iter().flatten();
        let window = model["servedContextWindow"].as_f64();
        protocols.any(|served| served == self.request.protocol.as_str())
            && window.is_none_or(|window| window >= self.request.context_tokens)
    }
}

impl InferenceRouting {
    pub fn new(settings: ReadSettings, snapshots: Snapshots, read_api_key: ReadApiKey) -> Self {
        Self {
            settings,
            snapshots,
            read_api_key,
            responses: Mutex::default(),
        }
    }

    fn responses(&self) -> MutexGuard<'_, VecDeque<(String, String)>> {
        self.responses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    async fn target(
        &self,
        known: &Known<'_>,
        server_id: &str,
    ) -> Result<Option<RouteTarget>, RoutingError> {
        let is_primary = server_id == known.request.primary;
        let config = if is_primary {
            Some(known.request.pinned)
        } else {
            let config = known.settings["inferenceServers"].get(server_id);
            config.filter(|config| config["enabled"] == true)
        };
        let base_url = config.and_then(|config| config["baseUrl"].as_str());
        let (Some(config), Some(Endpoint::Usable { base, .. })) =
            (config, base_url.map(parse_base_url))
        else {
            return Ok(None);
        };
        let api_key = (self.read_api_key)(config.clone()).await;
        let unprobed = is_primary && !known.pin_was_probed();
        Ok(Some(RouteTarget {
            server_id: server_id.to_owned(),
            base,
            api_key: api_key.ok_or(RoutingError::SecretUnreadable)?,
            ready: unprobed || known.is_ready(server_id),
            fallback_from: (!is_primary).then(|| known.request.primary.to_owned()),
        }))
    }

    /// Servers to try in order; later ones only take requests that never reached earlier ones.
    pub async fn plan(
        &self,
        request: &RouteRequest<'_>,
    ) -> Result<VecDeque<RouteTarget>, RoutingError> {
        let settings = (self.settings)().await;
        let snapshots = (self.snapshots)();
        let known = Known {
            request,
            settings: settings.as_deref().unwrap_or(&Value::Null),
            snapshots: &snapshots,
        };
        let primary = self.target(&known, request.primary).await?;
        let primary = primary.ok_or(RoutingError::NotRegistered)?;
        let fallback = request.pinned["fallbackServerId"].as_str();

        if let Some(previous) = request.previous_response_id {
            let issuer = self.issuer_of(previous);
            let allowed = issuer
                .filter(|issuer| issuer == request.primary || Some(issuer.as_str()) == fallback);
            // An id this gateway did not see stays on the credential's server, never a fallback.
            let Some(issuer) = allowed else {
                return Ok([primary].into());
            };
            let pinned = self.target(&known, &issuer).await?;
            return match pinned.filter(|target| target.ready) {
                Some(target) => Ok([target].into()),
                None => Err(RoutingError::AffinityUnavailable(issuer)),
            };
        }

        // A ready primary always goes first: the fallback only covers it being down.
        let mut targets = VecDeque::from([primary]);
        if let Some(fallback) = fallback
            && fallback != request.primary
            && known.is_ready(fallback)
            && known.serves(fallback)
        {
            targets.extend(self.target(&known, fallback).await?);
        }
        Ok(targets)
    }

    fn issuer_of(&self, response_id: &str) -> Option<String> {
        let responses = self.responses();
        let mut found = responses.iter().filter(|(id, _)| id == response_id);
        found.next().map(|(_, server_id)| server_id.clone())
    }

    pub fn remember_response(&self, response_id: &str, server_id: &str) {
        let mut responses = self.responses();
        responses.retain(|(id, _)| id != response_id);
        responses.push_back((response_id.to_owned(), server_id.to_owned()));
        while responses.len() > MAX_RESPONSE_AFFINITIES {
            responses.pop_front();
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use futures::FutureExt as _;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn routing(status: &'static str) -> InferenceRouting {
        let server = json!({ "baseUrl": "http://rtx.test/v1", "enabled": true });
        let settings = Arc::new(json!({ "inferenceServers": { "rtx": server } }));
        InferenceRouting::new(
            Arc::new(move || std::future::ready(Some(Arc::clone(&settings))).boxed()),
            Arc::new(move || vec![json!({ "id": "rtx", "status": status, "models": [] })]),
            Arc::new(|_| std::future::ready(Some(String::new())).boxed()),
        )
    }

    #[tokio::test]
    async fn keeps_a_conversation_on_the_server_that_holds_it_or_refuses() {
        let pinned = json!({ "baseUrl": "http://rtx.test/v1", "enabled": true });
        let request = RouteRequest {
            primary: "rtx",
            pinned: &pinned,
            protocol: InferenceApiProtocol::Responses,
            model: "m",
            previous_response_id: Some("resp_1"),
            context_tokens: 1.0,
        };
        for (status, planned) in [
            ("ready", Ok(1)),
            (
                "unreachable",
                Err("The previous response lives on inference server \"rtx\", which is not available; it cannot continue on another server.".to_owned()),
            ),
        ] {
            let routing = routing(status);
            routing.remember_response("resp_1", "rtx");
            let plan = routing.plan(&request).await;
            let plan = plan.map(|plan| plan.len()).map_err(|error| error.message());
            assert_eq!(plan, planned);
        }
    }

    #[test]
    fn forgets_the_oldest_responses() {
        let routing = routing("ready");
        for index in 0..=MAX_RESPONSE_AFFINITIES {
            routing.remember_response(&format!("resp_{index}"), "rtx");
            routing.remember_response("resp_kept", "rtx");
        }
        assert_eq!(routing.issuer_of("resp_1"), None);
        assert_eq!(routing.issuer_of("resp_2").as_deref(), Some("rtx"));
        assert_eq!(routing.issuer_of("resp_kept").as_deref(), Some("rtx"));
    }
}
