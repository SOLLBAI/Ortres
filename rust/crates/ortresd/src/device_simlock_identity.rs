//! `device.simlockIdentity`: `DeviceService.simlockIdentity` in
//! `apps/server/src/device/DeviceService.ts` (lines 1630–1690).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::device::device_hub_operations::{
    HttpClientRequest as GatewayRequest, HttpClientResponse as GatewayResponse,
};
use crate::device::expo_api::{HttpClientFn, HttpClientRequest};
use crate::device::local_device_host::scope::{self, SystemClock};
use crate::device::simlock_device_host::{
    ResolvedSimlockToken, describe_gateway_failure, machine_simlock_token, simlock_identity,
};
use crate::device_eas_account::{is_optional_host_id, plain_text_fields};

pub const DEVICE_SIMLOCK_IDENTITY: &str = "device.simlockIdentity";

/// Whether `payload` is one the method takes.
pub fn is_valid_input(payload: &Value) -> bool {
    plain_text_fields(payload, &["gatewayUrl", "hostId", "agentToken"])
        .is_some_and(|payload| is_optional_host_id(payload.get("hostId")))
}

/// The gateway check over the client the Expo check uses.
pub(crate) fn gateway_http(http: HttpClientFn) -> scope::HttpClientFn {
    Arc::new(move |request: GatewayRequest| {
        let token = request.bearer_token.map(|token| format!("Bearer {token}"));
        let headers = token.map(|token| ("authorization".to_owned(), token));
        let answer = http(HttpClientRequest {
            method: request.method,
            url: request.url,
            headers: BTreeMap::from_iter(headers),
            body: request.body,
        });
        Box::pin(async move {
            let response = answer.await?;
            Ok(GatewayResponse {
                status: response.status,
                body: response.body,
            })
        })
    })
}

/// The gateway asked for, else the one this machine's agent-device uses.
pub fn requested_gateway(
    entered: Option<&str>,
    environment: &HashMap<String, String>,
) -> Result<String, String> {
    let entered = entered.filter(|url| !url.is_empty()).map(str::to_owned);
    let machine = || machine_simlock_token(environment).map(|machine| machine.gateway_url);
    let gateway_url = entered.or_else(machine).unwrap_or_default();
    let gateway_url = gateway_url.strip_suffix('/').unwrap_or(&gateway_url);
    if gateway_url.is_empty() {
        let reason = "This machine's agent-device does not point at a Simlock gateway.";
        return Err(reason.to_owned());
    }
    Ok(gateway_url.to_owned())
}

/// Why no token was found for a gateway.
pub fn no_token_reason(has_saved_token: bool) -> &'static str {
    if has_saved_token {
        "The saved token is for another gateway. Enter one for this gateway."
    } else {
        "No agent token for this gateway on this machine."
    }
}

/// The identity behind `token`, or the reason it is no agent of `gateway_url`.
pub async fn check_token(
    http: &scope::HttpClientFn,
    gateway_url: &str,
    token: &ResolvedSimlockToken,
) -> Result<Value, String> {
    let checked = simlock_identity(http, &SystemClock, gateway_url, &token.agent_token).await;
    let identity = checked.map_err(|cause| {
        let owner = if token.source == "env" {
            "this machine"
        } else {
            "this environment"
        };
        describe_gateway_failure(&cause, gateway_url, owner)
    })?;
    if identity.role != "agent" {
        let role = identity.role;
        return Err(format!(
            "That is a {role} token. Create one with --role agent."
        ));
    }
    Ok(json!({
        "gatewayUrl": gateway_url,
        "signedInAs": identity.name,
        "tokenSource": token.source,
    }))
}
