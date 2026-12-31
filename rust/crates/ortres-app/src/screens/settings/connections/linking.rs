//! The calls behind both link dialogs (`linkBatch.ts`). A pairing code stays inside its call: it
//! is never kept, shown or logged.

use std::time::Duration;

use ortres_client::connection::{HttpError, RpcError};
use serde_json::{Value, json};

use super::strings as copy;
use crate::data::{Data, DataError};

const MINT_TIMEOUT: Duration = Duration::from_secs(8);

/// A machine to link to.
#[derive(Clone, Debug, PartialEq)]
pub struct Machine {
    /// The name this app has for its connection; the environment's id for a machine that only
    /// another one is linked to.
    pub key: String,
    pub environment_id: String,
    pub label: String,
    /// Its kind, for the icon.
    pub kind: String,
    pub urls: Vec<String>,
    pub is_linked: bool,
    /// This app is connected there and may ask it for a pairing code.
    pub can_mint: bool,
    /// Why it cannot be linked without a pasted code.
    pub blocked: Option<&'static str>,
    /// An environment of this app that links to it at full access: its connection and its name.
    pub through: Option<(String, String)>,
    pub back: Back,
}

/// `LinkBackOffer`
#[derive(Clone, Debug, PartialEq)]
pub enum Back {
    Offered,
    Blocked(String),
    Hidden,
}

/// Why one link was not made: in short, and in the words of the environment.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub label: &'static str,
    pub detail: Option<String>,
}

impl Failure {
    pub fn text(&self) -> String {
        self.detail.clone().unwrap_or_else(|| self.label.to_owned())
    }

    /// Only a link error passes its message on: anything else may carry the request.
    pub fn of(error: &DataError) -> Self {
        let DataError::Rpc {
            error: RpcError::Fail(error),
            ..
        } = error
        else {
            return Self {
                label: copy::COULD_NOT_LINK,
                detail: None,
            };
        };
        let is_link_error = error["_tag"] == "PeerLinkError";
        let label = if !is_link_error {
            copy::COULD_NOT_LINK
        } else if error["answeredAs"].is_string() {
            copy::ANOTHER_ANSWERED
        } else {
            match error["reason"].as_str() {
                Some("unreachable" | "not_a_t3_environment") => copy::UNREACHABLE,
                Some("pairing_rejected") => copy::CODE_REFUSED,
                _ => copy::COULD_NOT_LINK,
            }
        };
        Self {
            label,
            detail: error["message"]
                .as_str()
                .filter(|_| is_link_error)
                .map(str::to_owned),
        }
    }
}

/// `createPeerPairingCodeCommand`: a code from the other machine that only makes this link.
pub async fn mint(data: &Data, key: &str, access: &str) -> Option<String> {
    let session = data.environment(Some(key)).ok()?.session()?;
    let body = json!({ "label": "Ortres link", "access": access, "purpose": "peer-link" });
    let minted: Result<Value, HttpError> = session
        .http()
        .post(&["api", "auth", "pairing-token"], &body, MINT_TIMEOUT)
        .await;
    let minted = minted.ok()?;
    if minted["purpose"] != "peer-link" || minted["access"] != access {
        return None;
    }
    minted["credential"].as_str().map(str::to_owned)
}

/// The addresses this app has for the machine, and who has to answer there.
pub fn destination(machine: &Machine, access: &str) -> Value {
    let mut input = json!({
        "url": machine.urls.first(),
        "expectedEnvironmentId": machine.environment_id,
        "expectedLabel": machine.label,
        "access": access,
    });
    if machine.urls.len() > 1 {
        input["alternateUrls"] = json!(machine.urls[1..]);
    }
    input
}

/// Links `source` to a machine with a code from there.
pub async fn link(
    data: &Data,
    source: &str,
    machine: &Machine,
    access: &str,
) -> Result<(), Failure> {
    let mut input = destination(machine, access);
    let Some(code) = mint(data, &machine.key, access).await else {
        return Err(Failure {
            label: copy::NO_CODE_THERE,
            detail: None,
        });
    };
    input["pairingCode"] = json!(code);
    data.call(Some(source), "peerLinks.link", input)
        .await
        .map(|_| ())
        .map_err(|error| Failure::of(&error))
}
