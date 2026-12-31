//! Pairing with an environment by its address and a one-time code:
//! `preparePairingRegistration` in `connection/onboarding.ts`, for bearer sessions.

use super::endpoint::{Endpoint, EndpointError};
use super::http::{EnvironmentHttp, HttpError};
use super::tls::http_client;
use super::token::AccessToken;
use serde_json::Value;

pub struct PairingRequest {
    pub address: String,
    /// One-time; it is sent only to `address` and never shown in an error.
    pub code: String,
    /// The environment the user means. Another one at the address does not get the code.
    pub environment_id: Option<String>,
    /// How this app is called in the server's list of clients.
    pub client_label: String,
}

/// A session on the environment that answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paired {
    pub environment_id: String,
    pub label: String,
    pub token: AccessToken,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PairingError {
    #[error(transparent)]
    Address(#[from] EndpointError),
    #[error(
        "That address reaches {0}, a different machine. Add it as its own environment instead."
    )]
    DifferentMachine(String),
    #[error(
        "That address claims to be {0}, which is already saved. Add it as a route from that environment's settings instead."
    )]
    AlreadySaved(String),
    #[error(transparent)]
    Request(#[from] HttpError),
}

pub async fn pair(request: PairingRequest) -> Result<Paired, PairingError> {
    pair_new(request, Vec::new()).await
}

/// Like [`pair`], for an address that must not turn out to be one of `saved`: an address
/// nobody vouched for gets no code when it claims to be a machine this app already knows.
pub async fn pair_new(request: PairingRequest, saved: Vec<String>) -> Result<Paired, PairingError> {
    let endpoint = Endpoint::parse(&request.address)?;
    let client = http_client(&endpoint)?;
    let shown = endpoint.url(&[]).to_string();
    let http = EnvironmentHttp::new(client, endpoint, AccessToken::new(""));
    let descriptor = http.descriptor().await?;
    let text = |key: &str| {
        let value = descriptor.get(key).and_then(Value::as_str);
        value
            .map(str::to_owned)
            .ok_or(HttpError::InvalidJson { url: shown.clone() })
    };
    let (environment_id, label) = (text("environmentId")?, text("label")?);
    if request
        .environment_id
        .is_some_and(|expected| expected != environment_id)
    {
        return Err(PairingError::DifferentMachine(label));
    }
    if saved.contains(&environment_id) {
        return Err(PairingError::AlreadySaved(label));
    }
    let token = http
        .redeem(request.code.trim(), &request.client_label)
        .await?;
    Ok(Paired {
        environment_id,
        label,
        token,
    })
}
