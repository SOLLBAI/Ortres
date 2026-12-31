//! Settings → Access (S4, #4168): signed-in devices, pairing codes/links and guest links,
//! following `_chat.settings.access.tsx`, `AuthorizedClientsSettings.tsx` and
//! `ConnectDeviceApprovalSettings.tsx`. State comes from recorded fixture data, every action is
//! one central mutation callback (F4 `authEnvironment` commands), and colours/sizes come from
//! F2 `Theme`. Controls are private according to F3 #4145 until F3 lands.

pub mod strings;

use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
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
    pub showing_code: bool,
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
            showing_code: false,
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
                if let Some(id) = action.get("id").and_then(Value::as_str) {
                    if let Some(index) = self.connect_requests.iter().position(|r| r.id == id) {
                        let request = self.connect_requests.remove(index);
                        self.connect_devices.push(ConnectDevice {
                            id: request.id,
                            verification_code: request.verification_code,
                            client: request.client,
                            approved_at: "2026-01-01T11:00:00Z".to_owned(),
                        });
                    }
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
            Some("toggleCode") => {
                self.showing_code = !self.showing_code;
            }
            _ => return,
        }
        on_action(&action);
    }
}

pub struct AccessScreen {
    theme: Theme,
    model: AccessModel,
    on_action: OnAction,
}

impl AccessScreen {
    pub fn new(theme: Theme, model: AccessModel, on_action: OnAction) -> Self {
        Self {
            theme,
            model,
            on_action,
        }
    }

    pub fn model(&self) -> &AccessModel {
        &self.model
    }

    fn dispatch(&mut self, action: Value, cx: &mut Context<Self>) {
        self.model.mutate(action, &self.on_action);
        cx.notify();
    }
}

impl Render for AccessScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let muted = theme.colors.muted_foreground;
        let heading = |text: &'static str| {
            div()
                .text_size(theme.typography.text_2xs)
                .text_color(muted)
                .child(text)
        };
        let card = |children: Vec<AnyElement>| {
            div()
                .flex()
                .flex_col()
                .rounded(theme.sizes.radius_xl)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.card)
                .px_4()
                .children(children)
                .into_any_element()
        };
        let row = |title: String, description: String, controls: Vec<AnyElement>| {
            let row = div()
                .flex()
                .justify_between()
                .items_center()
                .gap_4()
                .py_3()
                .border_b_1()
                .border_color(theme.colors.border)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().child(title))
                        .when(!description.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(theme.typography.text_2xs)
                                    .text_color(muted)
                                    .child(description),
                            )
                        }),
                )
                .child(div().flex().items_center().gap_2().children(controls));
            row.into_any_element()
        };
        let button = |id: String, label: &'static str, action: Value, cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(id))
                .px_2()
                .py_1()
                .rounded(theme.sizes.radius_sm)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.secondary)
                .text_color(theme.colors.secondary_foreground)
                .child(label)
                .cursor_pointer()
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                        this.dispatch(action.clone(), cx);
                    }),
                )
                .into_any_element()
        };
        let enabled = self.model.can_mutate();

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .child(div().text_size(px(20.0)).child(copy::AUTHORIZED_CLIENTS))
            .child(if enabled && self.model.state == LoadState::Ready {
                button(
                    "access-create-link".to_owned(),
                    copy::CREATE_PAIRING_LINK,
                    json!({ "type": "createPairingLink", "label": self.model.draft_label, "readOnly": self.model.draft_read_only }),
                    cx,
                )
            } else {
                div().into_any_element()
            });

        let content: AnyElement = match self.model.state {
            LoadState::Loading => div()
                .text_color(muted)
                .child(copy::LOADING)
                .into_any_element(),
            LoadState::Failed => div()
                .text_color(theme.colors.muted_foreground)
                .child(copy::FAILED)
                .into_any_element(),
            LoadState::Disconnected => div()
                .text_color(muted)
                .child(copy::DISCONNECTED)
                .into_any_element(),
            LoadState::NoPermission => div()
                .text_color(muted)
                .child(copy::NO_PERMISSION)
                .into_any_element(),
            LoadState::Ready => {
                let mut sections: Vec<AnyElement> = Vec::new();

                let mut sessions: Vec<AnyElement> = self
                    .model
                    .sessions
                    .iter()
                    .map(|session| {
                        let title = if session.connected {
                            format!("{} · {}", session.label, copy::CONNECTED)
                        } else {
                            format!("{} · {}", session.label, copy::NOT_CONNECTED)
                        };
                        let scopes = session.scopes.join(", ");
                        let mut controls = vec![button(
                            format!("access-scopes-{}", session.id),
                            copy::GRANTED_SCOPES,
                            json!({ "type": "toggleCode" }),
                            cx,
                        )];
                        if !session.current && enabled {
                            controls.push(button(
                                format!("access-revoke-session-{}", session.id),
                                copy::REVOKE,
                                json!({ "type": "revokeClientSession", "id": session.id }),
                                cx,
                            ));
                        }
                        row(title, scopes, controls)
                    })
                    .collect();
                if sessions.is_empty() {
                    sessions.push(
                        div()
                            .py_3()
                            .text_size(theme.typography.text_2xs)
                            .text_color(muted)
                            .child(copy::NO_LINKS)
                            .into_any_element(),
                    );
                }
                sections.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(heading(copy::SIGNED_IN_DEVICES))
                        .child(card(sessions))
                        .into_any_element(),
                );

                let links = |items: &[SharingLink], kind: &'static str, cx: &mut Context<Self>| {
                    let mut rows: Vec<AnyElement> = items
                        .iter()
                        .map(|link| {
                            let description = if self.model.showing_code {
                                format!("{} · {}", link.code, link.scopes.join(", "))
                            } else {
                                format!("{} · {}", link.url, link.scopes.join(", "))
                            };
                            let mut controls = vec![button(
                                format!("access-toggle-{}-{}", kind, link.id),
                                if self.model.showing_code {
                                    copy::SHOW_LINK
                                } else {
                                    copy::SHOW_CODE
                                },
                                json!({ "type": "toggleCode" }),
                                cx,
                            )];
                            if enabled {
                                controls.push(button(
                                    format!("access-revoke-{}-{}", kind, link.id),
                                    copy::REVOKE,
                                    json!({ "type": if kind == "pairing" { "revokePairingLink" } else { "revokeGuestLink" }, "id": link.id }),
                                    cx,
                                ));
                            }
                            row(link.label.clone(), description, controls)
                        })
                        .collect();
                    if rows.is_empty() {
                        rows.push(
                            div()
                                .py_3()
                                .text_size(theme.typography.text_2xs)
                                .text_color(muted)
                                .child(copy::NO_LINKS)
                                .into_any_element(),
                        );
                    }
                    rows
                };

                sections.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(heading(copy::PAIRING_LINKS))
                        .child(card(links(&self.model.pairing_links, "pairing", cx)))
                        .into_any_element(),
                );
                sections.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(heading(copy::GUEST_LINKS))
                        .child(card(links(&self.model.guest_links, "guest", cx)))
                        .into_any_element(),
                );

                let mut connect: Vec<AnyElement> = Vec::new();
                for request in &self.model.connect_requests {
                    let mut controls = Vec::new();
                    if enabled {
                        controls.push(button(
                            format!("access-deny-{}", request.id),
                            copy::DENY,
                            json!({ "type": "denyConnectDevice", "id": request.id }),
                            cx,
                        ));
                        controls.push(button(
                            format!("access-approve-{}", request.id),
                            copy::APPROVE,
                            json!({ "type": "approveConnectDevice", "id": request.id }),
                            cx,
                        ));
                    }
                    connect.push(row(
                        format!("Waiting for approval · {}", request.verification_code),
                        format!(
                            "{}. Approve only if the device in front of you shows this code.",
                            request.client
                        ),
                        controls,
                    ));
                }
                for device in &self.model.connect_devices {
                    let mut controls = Vec::new();
                    if enabled {
                        controls.push(button(
                            format!("access-revoke-device-{}", device.id),
                            copy::REVOKE,
                            json!({ "type": "revokeConnectDevice", "id": device.id }),
                            cx,
                        ));
                    }
                    connect.push(row(
                        device.client.clone(),
                        format!(
                            "{} · {} {}",
                            device.verification_code,
                            copy::TRUSTED_SINCE,
                            device.approved_at
                        ),
                        controls,
                    ));
                }
                if connect.is_empty() {
                    connect.push(
                        div()
                            .py_3()
                            .text_size(theme.typography.text_2xs)
                            .text_color(muted)
                            .child(copy::NO_CONNECT_DEVICES)
                            .into_any_element(),
                    );
                }
                sections.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(heading(copy::CONNECT_DEVICES))
                        .child(card(connect))
                        .into_any_element(),
                );

                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .children(sections)
                    .into_any_element()
            }
        };

        div()
            .id("settings-access")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(theme.typography.interface_size)
            .child(
                div()
                    .max_w(px(900.0))
                    .mx_auto()
                    .p_8()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(header)
                    .child(content),
            )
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
