//! What the page decides without drawing: `ConnectionsSettings.logic.ts`, `savedBackendStatus`,
//! `linkRequest.ts` and `state/peerLinks.ts`.

use ortres_client::connection::ConnectionStatus;
use ortres_shared::date_parse::date_parse;
use ortres_shared::host_classification::is_local_loopback_host;
use ortres_shared::remote::{
    get_pairing_server_key_from_url, get_pairing_token_from_url, read_hosted_pairing_request,
    read_pairing_app_link,
};
use ortres_shared::url::parse_url;
use serde::Deserialize;
use serde_json::Value;

use super::strings as copy;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const EXPIRY_WARNING_DAYS: i64 = 5;

/// `ENVIRONMENT_MACHINE_KINDS` with their labels.
pub const KINDS: [(&str, &str); 7] = [
    ("server", "Server"),
    ("cloud", "Cloud VM"),
    ("linux", "Linux/WSL"),
    ("desktop", "Desktop"),
    ("laptop", "Laptop"),
    ("mac-mini", "Mini PC"),
    ("mac-studio", "Workstation"),
];

/// `resolveEnvironmentMachineKind`
pub fn machine_kind(config: Option<&Value>) -> String {
    let config = config.unwrap_or(&Value::Null);
    config["settings"]["environmentIcon"]
        .as_str()
        .or_else(|| detected_kind(config))
        .unwrap_or("server")
        .to_owned()
}

pub fn detected_kind(config: &Value) -> Option<&str> {
    config["environment"]["platform"]["machine"].as_str()
}

/// The state of a saved environment and whether it is a fault. `None` is switched off.
pub fn status(status: Option<&ConnectionStatus>) -> (String, bool) {
    match status {
        None => (copy::OFF.to_owned(), false),
        Some(ConnectionStatus::Connected) => (copy::CONNECTED.to_owned(), false),
        Some(ConnectionStatus::Disconnected) => (copy::NOT_CONNECTED.to_owned(), false),
        Some(ConnectionStatus::Connecting { last_failure, .. }) => match last_failure {
            None => (copy::CONNECTING.to_owned(), false),
            Some(error) => (copy::reconnecting(error), true),
        },
        Some(ConnectionStatus::Offline { reason, .. }) if reason.is_empty() => {
            (copy::OFFLINE.to_owned(), false)
        }
        Some(
            ConnectionStatus::Offline { reason, .. }
            | ConnectionStatus::AuthenticationNeeded { reason },
        ) => (copy::connection_failed(reason), true),
    }
}

/// What a pairing link or two fields hold. It has no `Debug`, as the code is a credential.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingFields {
    pub host: String,
    pub code: String,
    pub label: String,
    /// The link names the key the server must prove to hold.
    pub is_pinned: bool,
}

/// `parsePairingUrlFields`, also for the `ortres://pair` links of the desktop app.
pub fn read_pairing_link(input: &str) -> Option<PairingFields> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    let link = read_pairing_app_link(input).unwrap_or_else(|| input.to_owned());
    let link = if link.contains("://") {
        link
    } else {
        format!("https://{}", link.trim_start_matches('/'))
    };
    let url = parse_url(&link, None)?;
    let is_pinned = get_pairing_server_key_from_url(&url).is_some();
    if let Some(hosted) = read_hosted_pairing_request(&url) {
        return Some(PairingFields {
            host: hosted.host,
            code: hosted.token,
            label: hosted.label,
            is_pinned,
        });
    }
    let code = get_pairing_token_from_url(&url).filter(|code| !code.is_empty())?;
    Some(PairingFields {
        host: url.origin().ascii_serialization(),
        code,
        label: String::new(),
        is_pinned,
    })
}

fn is_loopback(address: &str) -> bool {
    parse_url(address, None)
        .and_then(|url| url.host_str().map(is_local_loopback_host))
        .unwrap_or(false)
}

/// This app cannot check a pinned key, and only this machine needs no check.
pub fn can_pair(fields: &PairingFields) -> bool {
    !fields.is_pinned || is_loopback(&address(&fields.host))
}

/// `parseRemotePairingFields`. A link that pins a key is refused outside this machine: going on
/// without the check would send the code to whoever answers.
pub fn pairing_fields(host: &str, code: &str) -> Result<PairingFields, &'static str> {
    let fields = read_pairing_link(host).unwrap_or_else(|| PairingFields {
        host: host.trim().to_owned(),
        code: code.trim().to_owned(),
        label: String::new(),
        is_pinned: false,
    });
    if fields.host.is_empty() {
        Err(copy::ENTER_HOST)
    } else if fields.code.is_empty() {
        Err(copy::ENTER_CODE)
    } else if !can_pair(&fields) {
        Err(copy::NEEDS_ENCRYPTION)
    } else {
        Ok(fields)
    }
}

/// Where a host typed without a scheme is asked: over https, as the web app does.
pub fn address(host: &str) -> String {
    if host.contains("://") {
        host.to_owned()
    } else {
        format!("https://{}", host.trim_start_matches('/'))
    }
}

/// The `/mcp` address of an environment, for an agent.
pub fn mcp_url(address: &str) -> String {
    format!("{}/mcp", address.trim_end_matches('/'))
}

/// `offersLinkedEnvironments`
pub fn offers_links(config: &Value) -> bool {
    config["environment"]["capabilities"]["peerLinks"] == true
        && config["settings"]["linkedEnvironmentsEnabled"] == true
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    pub environment_id: String,
    pub label: String,
    pub urls: Vec<String>,
    pub access: String,
    pub expires_at: String,
    pub linked_at: Option<String>,
    pub last_reached_at: Option<String>,
    last_error: Option<String>,
    status: String,
}

/// `PeerLinkHealth`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    /// With the days left once they are few.
    Reachable(Option<i64>),
    Unreachable,
    Failing,
    Expired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Good,
    Expiring,
    Bad,
    Silent,
}

impl Link {
    /// `peerLinkHealth`
    pub fn state(&self, now: i64) -> LinkState {
        let left = date_parse(&self.expires_at).map_or(0, |at| at - now);
        if self.status == "expired" || left <= 0 {
            return LinkState::Expired;
        }
        if self.status == "unreachable" {
            return LinkState::Unreachable;
        }
        if self.last_error.is_some() {
            return LinkState::Failing;
        }
        let days = (left + DAY_MS - 1) / DAY_MS;
        LinkState::Reachable((days <= EXPIRY_WARNING_DAYS).then_some(days))
    }

    /// `peerLinkStatusText`
    pub fn health(&self, now: i64) -> (Health, String) {
        let error = || self.last_error.clone();
        match self.state(now) {
            LinkState::Expired => (Health::Bad, copy::EXPIRED.to_owned()),
            LinkState::Unreachable => (
                Health::Silent,
                error().unwrap_or_else(|| copy::NOT_ANSWERING.to_owned()),
            ),
            LinkState::Failing => (Health::Bad, error().unwrap_or_default()),
            LinkState::Reachable(Some(days)) => (Health::Expiring, copy::expires_in(days)),
            LinkState::Reachable(None) => (Health::Good, copy::REACHABLE.to_owned()),
        }
    }

    pub fn is_expired(&self) -> bool {
        self.status == "expired"
    }
}

/// Where another machine can reach this one: what it reports, then the saved address. A loopback
/// address names whichever machine opens it.
pub fn link_urls(config: Option<&Value>, address: Option<&str>) -> Vec<String> {
    let reported = config.and_then(|config| config["directEndpoints"].as_array());
    let reported = reported
        .into_iter()
        .flatten()
        .filter_map(|endpoint| endpoint["httpBaseUrl"].as_str());
    let mut urls: Vec<String> = Vec::new();
    for url in reported.chain(address) {
        if !is_loopback(url) && !urls.iter().any(|known| known == url) {
            urls.push(url.to_owned());
        }
    }
    urls
}

/// `linkDestination`: a username or a path can hide where an address leads.
pub fn link_destination(address: &str) -> String {
    let address = address.trim();
    parse_url(address, None)
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .map_or(address.to_owned(), |url| url.origin().ascii_serialization())
}

/// `loadPreferenceForWeight`
pub fn load_preference(weights: &Value, environment: &str) -> &'static str {
    match weights[environment].as_f64() {
        None => "50",
        Some(50.) => "50",
        Some(0.) => "0",
        Some(weight) if weight < 50. => "25",
        Some(_) => "100",
    }
}

pub enum Scopes {
    Granted(Vec<String>),
    Rejected,
}

/// The answer of `/api/auth/session`.
pub fn session_scopes(session: &Value) -> Scopes {
    if session["authenticated"] != true {
        return Scopes::Rejected;
    }
    let list = |key: &str| {
        let scopes = session[key].as_array()?;
        let scopes = scopes.iter().filter_map(Value::as_str).map(str::to_owned);
        Some(scopes.collect())
    };
    Scopes::Granted(
        list("permissions")
            .or_else(|| list("scopes"))
            .unwrap_or_default(),
    )
}
