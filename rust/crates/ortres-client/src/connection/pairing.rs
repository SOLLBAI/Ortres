//! Pairing with an environment by its address and a one-time code:
//! `preparePairingRegistration` in `connection/onboarding.ts`, for bearer sessions.

use super::endpoint::{Endpoint, EndpointError};
use super::http::{EnvironmentHttp, HttpError};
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
    #[error(transparent)]
    Request(#[from] HttpError),
}

pub async fn pair(request: PairingRequest) -> Result<Paired, PairingError> {
    let endpoint = Endpoint::parse(&request.address)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| EndpointError::Client)?;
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
    let token = http
        .redeem(request.code.trim(), &request.client_label)
        .await?;
    Ok(Paired {
        environment_id,
        label,
        token,
    })
}
