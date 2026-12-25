#![allow(dead_code)]

//! `device.simlockIdentity`: `DeviceService.simlockIdentity` in
//! `apps/server/src/device/DeviceService.ts` (lines 1630–1690).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use ortres_protocol::Failure;
use serde_json::{Value, json};

use crate::device::device_hub_operations::{
    HttpClientRequest as GatewayRequest, HttpClientResponse as GatewayResponse,
};
use crate::device::expo_api::{HttpClientFn, HttpClientRequest};
use crate::device::local_device_host::scope::{self, SystemClock};
use crate::device::simlock_device_host::{
    ResolvedSimlockToken, describe_gateway_failure, machine_simlock_token, same_origin,
    simlock_identity,
};
use crate::device_eas_account::{DeviceCredentials, is_optional_host_id, plain_text_fields};
use crate::methods::{HandBack, hand_back_because};

pub const DEVICE_SIMLOCK_IDENTITY: &str = "device.simlockIdentity";

/// Whether Rust answers `payload`; anything else goes to Node.
pub fn is_valid_input(payload: &Value) -> bool {
    plain_text_fields(payload, &["gatewayUrl", "hostId", "agentToken"])
        .is_some_and(|payload| is_optional_host_id(payload.get("hostId")))
}

fn failed(reason: impl Into<String>) -> Failure {
    let reason: String = reason.into();
    Failure::Fail(json!({ "_tag": "DeviceSimlockIdentityError", "reason": reason }))
}

/// The gateway check over the client the Expo check uses.
fn gateway_http(http: HttpClientFn) -> scope::HttpClientFn {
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

/// Who a Simlock agent token is; without a gateway or token, this machine's agent-device's.
pub async fn identity(credentials: &DeviceCredentials, payload: &Value) -> Result<Value, Failure> {
    let entered = |key: &str| {
        let text = payload.get(key).and_then(Value::as_str);
        text.filter(|text| !text.is_empty()).map(str::to_owned)
    };
    let machine = machine_simlock_token(&credentials.environment);
    let gateway_url = entered("gatewayUrl")
        .or_else(|| machine.as_ref().map(|machine| machine.gateway_url.clone()))
        .map(|url| url.strip_suffix('/').unwrap_or(&url).to_owned())
        .filter(|url| !url.is_empty());
    let Some(gateway_url) = gateway_url else {
        let reason = "This machine's agent-device does not point at a Simlock gateway.";
        return Err(failed(reason));
    };
    let host = match payload.get("hostId").and_then(Value::as_str) {
        Some(id) => credentials.saved_host("simlockDeviceHosts", id)?,
        None => None,
    };
    let token = if let Some(agent_token) = entered("agentToken") {
        ResolvedSimlockToken {
            agent_token,
            source: "entered",
        }
    } else {
        let saved = match &host {
            Some(host) => credentials.saved_token(host, "simlock-device-host", "agentToken")?,
            None => String::new(),
        };
        // `resolveSimlockToken`: each token only for the gateway it belongs to.
        let saved_gateway = host.as_ref().and_then(|host| host["gatewayUrl"].as_str());
        let is_saved = !saved.is_empty();
        if is_saved && saved_gateway.is_some_and(|saved| same_origin(saved, &gateway_url)) {
            ResolvedSimlockToken {
                agent_token: saved,
                source: "settings",
            }
        } else {
            let machine = machine.filter(|machine| same_origin(&machine.gateway_url, &gateway_url));
            let Some(machine) = machine else {
                return Err(failed(if is_saved {
                    "The saved token is for another gateway. Enter one for this gateway."
                } else {
                    "No agent token for this gateway on this machine."
                }));
            };
            ResolvedSimlockToken {
                agent_token: machine.agent_token,
                source: "env",
            }
        }
    };
    let (http, unanswered) = credentials.watched_http();
    let http = gateway_http(http);
    let checked = simlock_identity(&http, &SystemClock, &gateway_url, &token.agent_token);
    let identity = match checked.await {
        Ok(identity) => identity,
        Err(_) if unanswered.load(Ordering::SeqCst) => {
            return Err(hand_back_because(HandBack::Io));
        }
        Err(cause) => {
            let owner = if token.source == "env" {
                "this machine"
            } else {
                "this environment"
            };
            return Err(failed(describe_gateway_failure(
                &cause,
                &gateway_url,
                owner,
            )));
        }
    };
    if identity.role != "agent" {
        let role = identity.role;
        let reason = format!("That is a {role} token. Create one with --role agent.");
        return Err(failed(reason));
    }
    Ok(json!({
        "gatewayUrl": gateway_url,
        "signedInAs": identity.name,
        "tokenSource": token.source,
    }))
}
