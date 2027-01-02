//! Settings → Access: this machine, the pairing links and clients that may use it, and Ortres
//! Connect devices (`ConnectionsSettings.tsx` with `view="access"`,
//! `AuthorizedClientsSettings.tsx` and `ConnectDeviceApprovalSettings.tsx`). The server streams
//! the lists; changes go to its `/api/auth` routes.
//!
//! The value of a pairing link is kept only in memory, is shown only when the person asks, and
//! is never put into an error or a log.

mod endpoints;
pub mod strings;
mod view;

pub use view::AccessScreen;

use gpui_kit::*;
use serde_json::Value;

use crate::live::commands::{from_local, offset_minutes};
use crate::screens::settings::connected::{flag, list, text};
use crate::screens::snooze::iso_from_ms;

pub use strings as copy;

const CLOUD_CONNECT: &str = "cloud-connect";

/// `access:read`
pub const ACCESS_READ: &str = "access:read";

/// `environment:maintain`
const ENVIRONMENT_MAINTAIN: &str = "environment:maintain";

/// The "Read only" preset of a new link.
pub const READ_ONLY_SCOPES: [&str; 4] = [
    "orchestration:read",
    "filesystem:read",
    "diagnostics:read",
    "terminal:read",
];

/// The lists as the stream of access changes leaves them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Access {
    pub links: Vec<Value>,
    pub sessions: Vec<Value>,
    pub devices: Vec<Value>,
}

fn upsert(rows: &mut Vec<Value>, row: &Value, key: &str) {
    match rows.iter_mut().find(|held| held[key] == row[key]) {
        Some(held) => held.clone_from(row),
        None => rows.push(row.clone()),
    }
}

impl Access {
    /// One event of `subscribeAuthAccess`.
    pub fn apply(&mut self, event: &Value) {
        let payload = &event["payload"];
        match text(event, "type") {
            Some("snapshot") => {
                self.links = list(payload, "pairingLinks").to_vec();
                self.sessions = list(payload, "clientSessions").to_vec();
                self.devices = list(payload, "connectDevices").to_vec();
            }
            Some("pairingLinkUpserted") => upsert(&mut self.links, payload, "id"),
            Some("pairingLinkRemoved") => self.links.retain(|link| link["id"] != payload["id"]),
            Some("clientUpserted") => upsert(&mut self.sessions, payload, "sessionId"),
            Some("clientRemoved") => self
                .sessions
                .retain(|session| session["sessionId"] != payload["sessionId"]),
            _ => {}
        }
    }

    /// The links a person can hand on; a Connect device that waits is listed apart.
    pub fn pairing_links(&self, now: i64) -> impl Iterator<Item = &Value> {
        self.links.iter().filter(move |link| {
            link.get("connectDeviceRequest").is_none()
                && text(link, "expiresAt")
                    .and_then(from_local)
                    .is_none_or(|expires| expires > now)
        })
    }

    pub fn requests(&self) -> impl Iterator<Item = &Value> {
        self.links
            .iter()
            .filter(|link| link.get("connectDeviceRequest").is_some())
    }

    /// Whether revoking every other client revokes a Connect device with it.
    pub fn revokes_devices(&self) -> bool {
        self.sessions
            .iter()
            .any(|session| flag(session, "current") != Some(true) && is_connect(session))
    }
}

pub fn is_connect(session: &Value) -> bool {
    text(session, "subject") == Some(CLOUD_CONNECT)
}

/// What a client or device is called.
pub fn client_name(client: &Value) -> String {
    if let Some(label) = text(client, "label") {
        return label.to_owned();
    }
    let known: Vec<&str> = [text(client, "browser"), text(client, "os")]
        .into_iter()
        .flatten()
        .collect();
    if known.is_empty() {
        copy::UNKNOWN_CLIENT.to_owned()
    } else {
        known.join(" on ")
    }
}

fn counted(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

pub fn scope_count(row: &Value) -> String {
    counted(list(row, "scopes").len(), "scope")
}

/// The header's words for who has access, as `summarizeAuthorizedClients` puts them.
pub fn summary(clients: usize, links: usize) -> String {
    let mut words = counted(clients, "client");
    if links > 0 {
        words = format!("{words} · {}", counted(links, "pairing link"));
    }
    words
}

/// `formatExpiresInLabel`
pub fn expires_in(expires_at: &str, now: i64) -> String {
    let Some(expires) = from_local(expires_at) else {
        return String::new();
    };
    let seconds = (expires - now) / 1000;
    if expires <= now {
        return copy::EXPIRED.to_owned();
    }
    if seconds < 5 {
        return copy::EXPIRES_SOON.to_owned();
    }
    let parts = [
        (seconds / 86_400, "d"),
        (seconds % 86_400 / 3600, "h"),
        (seconds % 3600 / 60, "m"),
        (seconds % 60, "s"),
    ];
    let parts: Vec<String> = parts
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, unit)| format!("{count}{unit}"))
        .collect();
    format!("Expires in {}", parts.join(" "))
}

/// An ISO timestamp down to the minute, on this computer's clock.
pub fn minute(timestamp: &str) -> String {
    let Some(instant) = from_local(timestamp) else {
        return String::new();
    };
    let wall = iso_from_ms(instant + offset_minutes(instant) * 60_000);
    wall.get(..16).unwrap_or_default().replace('T', " ")
}

/// The address another device opens: the server's page with the code after `#`.
pub fn pairing_url(address: &str, credential: &str) -> String {
    let address = address.trim_end_matches('/');
    let address = address
        .strip_prefix("ws://")
        .map(|rest| format!("http://{rest}"))
        .or_else(|| {
            let rest = address.strip_prefix("wss://")?;
            Some(format!("https://{rest}"))
        })
        .unwrap_or_else(|| address.to_owned());
    format!("{address}/pair#token={credential}")
}

/// An address that only this computer can open makes no link for another one.
pub fn is_loopback(address: &str) -> bool {
    let host = address.split("://").nth(1).unwrap_or(address);
    ["localhost", "127.0.0.1", "[::1]"]
        .iter()
        .any(|local| host.starts_with(local))
}

pub const SCREEN_ID: &str = "S4";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    shell.view("main", SCREEN_ID, window, cx, |_, cx| AccessScreen::new(cx))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
