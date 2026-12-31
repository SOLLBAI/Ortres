//! Settings → Access (S4, #4168): signed-in devices, pairing codes/links and guest links,
//! following `_chat.settings.access.tsx`, `AuthorizedClientsSettings.tsx` and
//! `ConnectDeviceApprovalSettings.tsx`. State comes from recorded fixture data, every action is
//! one central mutation callback (F4 `authEnvironment` commands), and colours/sizes come from
//! F2 `Theme`.

pub mod strings;
mod view;

pub use view::AccessScreen;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

pub use strings as copy;

type OnAction = Arc<dyn Fn(&Value) + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub struct ClientSession {
    pub id: String,
    pub label: String,
    pub connected: bool,
    pub current: bool,
    pub scopes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SharingLink {
    pub id: String,
    pub label: String,
    pub code: String,
    pub url: String,
    pub endpoint: Option<String>,
    pub scopes: Vec<String>,
    pub created_at: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConnectRequest {
    pub id: String,
    pub verification_code: String,
    pub client: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConnectDevice {
    pub id: String,
    pub verification_code: String,
    pub client: String,
    pub approved_at: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LoadState {
    Loading,
    Failed,
    Disconnected,
    NoPermission,
    Ready,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AccessModel {
    pub state: LoadState,
    pub can_write: bool,
    pub can_manage_access: bool,
    pub sessions: Vec<ClientSession>,
    pub pairing_links: Vec<SharingLink>,
    pub guest_links: Vec<SharingLink>,
    pub connect_requests: Vec<ConnectRequest>,
    pub connect_devices: Vec<ConnectDevice>,
    /// Form for the pairing link dialog (`create link`).
    pub draft_label: String,
    pub draft_read_only: bool,
    pub busy: Option<String>,
}

impl Default for AccessModel {
    fn default() -> Self {
        Self {
            state: LoadState::Ready,
            can_write: true,
            can_manage_access: false,
            sessions: Vec::new(),
            pairing_links: Vec::new(),
            guest_links: Vec::new(),
            connect_requests: Vec::new(),
            connect_devices: Vec::new(),
            draft_label: String::new(),
            draft_read_only: false,
            busy: None,
        }
    }
}

impl AccessModel {
    pub fn from_fixture(value: &Value) -> Self {
        let text = |value: &Value, key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let strings = |value: &Value, key: &str| {
            value
                .get(key)
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let link = |value: &Value| SharingLink {
            id: text(value, "id"),
            label: text(value, "label"),
            code: text(value, "code"),
            url: text(value, "url"),
            endpoint: value
                .get("endpoint")
                .and_then(Value::as_str)
                .map(str::to_owned),
            scopes: strings(value, "scopes"),
            created_at: text(value, "createdAt"),
        };
        let state = match value.get("connection").and_then(Value::as_str) {
            Some("disconnected") => LoadState::Disconnected,
            Some("failed") => LoadState::Failed,
            _ if value.get("canManageAccess").and_then(Value::as_bool) == Some(false) => {
                LoadState::NoPermission
            }
            Some("loading") => LoadState::Loading,
            _ => LoadState::Ready,
        };
        Self {
            state,
            can_write: value
                .get("canWrite")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            can_manage_access: value
                .get("canManageAccess")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            sessions: value
                .get("sessions")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| ClientSession {
                            id: text(item, "id"),
                            label: text(item, "label"),
                            connected: item
                                .get("connected")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            current: item
                                .get("current")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            scopes: strings(item, "scopes"),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            pairing_links: value
                .get("pairingLinks")
                .and_then(Value::as_array)
                .map(|items| items.iter().map(link).collect())
                .unwrap_or_default(),
            guest_links: value
                .get("guestLinks")
                .and_then(Value::as_array)
                .map(|items| items.iter().map(link).collect())
                .unwrap_or_default(),
            connect_requests: value
                .get("connectRequests")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| ConnectRequest {
                            id: text(item, "id"),
                            verification_code: text(item, "verificationCode"),
                            client: text(item, "client"),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            connect_devices: value
                .get("connectDevices")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| ConnectDevice {
                            id: text(item, "id"),
                            verification_code: text(item, "verificationCode"),
                            client: text(item, "client"),
                            approved_at: text(item, "approvedAt"),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            ..Self::default()
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    pub fn can_mutate(&self) -> bool {
        self.state == LoadState::Ready && self.can_write && self.can_manage_access
    }

    /// The one mutation path; the F4 layer turns the action object into the authEnvironment call.
    pub fn mutate(&mut self, action: Value, on_action: &OnAction) {
        if !self.can_mutate() {
            return;
        }
        match action.get("type").and_then(Value::as_str) {
            Some("revokeClientSession") | Some("revokeOtherClients") => {
                if action["type"] == "revokeOtherClients" {
                    self.sessions.retain(|session| session.current);
                } else if let Some(id) = action.get("id").and_then(Value::as_str) {
                    self.sessions.retain(|session| session.id != id);
                }
            }
            Some("revokePairingLink") => {
                if let Some(id) = action.get("id").and_then(Value::as_str) {
                    self.pairing_links.retain(|link| link.id != id);
                }
            }
            Some("revokeGuestLink") => {
                if let Some(id) = action.get("id").and_then(Value::as_str) {
                    self.guest_links.retain(|link| link.id != id);
                }
            }
            Some("approveConnectDevice") => {
                if let Some(id) = action.get("id").and_then(Value::as_str)
                    && let Some(index) = self.connect_requests.iter().position(|r| r.id == id)
                {
                    let request = self.connect_requests.remove(index);
                    self.connect_devices.push(ConnectDevice {
                        id: request.id,
                        verification_code: request.verification_code,
                        client: request.client,
                        approved_at: "2026-01-01T11:00:00Z".to_owned(),
                    });
                }
            }
            Some("denyConnectDevice") | Some("revokeConnectDevice") => {
                if let Some(id) = action.get("id").and_then(Value::as_str) {
                    self.connect_requests.retain(|request| request.id != id);
                    self.connect_devices.retain(|device| device.id != id);
                }
            }
            Some("createPairingLink") => {
                let count = self.pairing_links.len() + 1;
                let label = action
                    .get("label")
                    .and_then(Value::as_str)
                    .filter(|label| !label.trim().is_empty())
                    .unwrap_or(copy::PAIRING_LINK)
                    .to_owned();
                let scopes = if action.get("readOnly").and_then(Value::as_bool) == Some(true) {
                    vec!["orchestration:read".to_owned()]
                } else {
                    vec![
                        "orchestration:read".to_owned(),
                        "orchestration:operate".to_owned(),
                    ]
                };
                self.pairing_links.push(SharingLink {
                    id: format!("link-{count}"),
                    label,
                    code: "NEW-CODE".to_owned(),
                    url: "http://localhost:3773/pair?code=NEW-CODE".to_owned(),
                    endpoint: self
                        .pairing_links
                        .first()
                        .and_then(|link| link.endpoint.clone()),
                    scopes,
                    created_at: "2026-01-01T11:05:00Z".to_owned(),
                });
                self.draft_label.clear();
            }
            _ => return,
        }
        on_action(&action);
    }
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: AccessModel,
    on_action: OnAction,
) -> Task<Result<(AnyWindowHandle, Entity<AccessScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_action = Arc::clone(&on_action);
        cx.new(move |_| AccessScreen::new(theme, model, on_action))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S4";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
