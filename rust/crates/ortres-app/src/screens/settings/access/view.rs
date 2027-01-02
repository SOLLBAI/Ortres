//! The Access page, built from the shared settings controls.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::IconName;
use gpui_kit::component::input::InputState;
use gpui_kit::*;
use serde_json::{Value, json};

use super::{ACCESS_READ, Access, client_name, copy};
use crate::app::local_server::{Exposure, magic_dns_name};
use crate::app::own_server;
use crate::data::{ACCESS_WRITE, Data, DataError};
use crate::live::commands::{Question, ask, now_ms, reason};
use crate::live::{self, Live};
use crate::screens::settings::connected::{
    Form, Notice, ServerState, TextField, flag, holds_scope, ready_config, text,
};
use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Choice, Dialog, InputField, InputSize,
    SettingsPageContainer, SettingsRow, SettingsSection,
};

#[path = "network.rs"]
mod network;
#[cfg(test)]
pub(super) use network::{port_of, remote_denial};

const TIMEOUT: Duration = Duration::from_secs(30);
const LOOKS: u32 = 5;
const LOOK_AGAIN: Duration = Duration::from_secs(3);

/// One request to a route of the server. The answer keeps a failure's text, never a body.
async fn post(
    data: Arc<Data>,
    route: &'static [&'static str],
    body: Value,
) -> Result<Result<Value, String>, DataError> {
    let session = data.environment(None)?.session();
    let session = session.ok_or(DataError::NotConnected)?;
    let answer = session.http().post(route, &body, TIMEOUT).await;
    Ok(answer.map_err(|error| error.to_string()))
}

/// The dialog over the page.
enum Open {
    Create {
        read_only: bool,
        creating: bool,
    },
    /// The value of the pairing link with this id.
    Show(String),
    /// Whether to let other devices in, before the restart that does it.
    Network(bool),
    /// The HTTPS port to set Tailscale Serve up with; the subscription redraws as it is typed.
    ServeOn {
        input: Entity<InputState>,
        _typed: Subscription,
    },
    ServeOff,
}

pub struct AccessScreen {
    /// The machine of the pictures; the running app reads the server.
    recorded: Option<Value>,
    access: Option<Access>,
    failed: Option<String>,
    stream: live::Following,
    /// The code of each link made here, by the link's id. The server does not give it again.
    codes: HashMap<String, String>,
    open: Option<Open>,
    copied: bool,
    /// The address list is open.
    expanded: bool,
    /// The server's `directEndpoints`, asked again for this page.
    direct: Option<Value>,
    /// The name Tailscale gives this machine.
    dns_name: Option<String>,
    /// The server the two above were asked of.
    looked: Option<(String, Exposure)>,
    looking: Option<Task<()>>,
    form: Form,
    notice: Option<Notice>,
    _live: Subscription,
}

impl AccessScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut screen = Self {
            recorded: None,
            access: None,
            failed: None,
            stream: live::Following::default(),
            codes: HashMap::new(),
            open: None,
            copied: false,
            expanded: false,
            direct: None,
            dns_name: None,
            looked: None,
            looking: None,
            form: Form::default(),
            notice: None,
            _live: cx.observe_global::<Live>(|this, cx| {
                this.follow(cx);
                this.look(cx);
                cx.notify();
            }),
        };
        screen.follow(cx);
        screen.look(cx);
        screen
    }

    pub fn recorded(cx: &mut Context<Self>) -> Self {
        let recorded: Value =
            serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
        let mut access = Access::default();
        for event in recorded["events"].as_array().into_iter().flatten() {
            access.apply(event);
        }
        let mut screen = Self::new(cx);
        screen.access = Some(access);
        screen.recorded = Some(recorded["environment"].clone());
        screen
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        if self.recorded.is_some()
            || !self.stream.is_due(cx)
            || ready_config(cx).is_none()
            || !holds_scope(ACCESS_READ, cx)
        {
            return;
        }
        let stream = live::follow(
            cx,
            "subscribeAuthAccess",
            json!({}),
            |this: &mut Self, event, cx| {
                this.access.get_or_insert_default().apply(&event);
                this.failed = None;
                cx.notify();
            },
            |this, error, cx| {
                this.stream.end();
                this.failed = error.map(|error| reason(&error));
                cx.notify();
            },
        );
        self.stream.start(stream, cx);
    }

    /// Asks how other devices reach this machine, once for each server the app starts.
    fn look(&mut self, cx: &mut Context<Self>) {
        let seen = ready_config(cx)
            .and(own_server::exposure(cx))
            .zip(Live::get(cx).and_then(Live::web_base_url))
            .map(|(exposure, address)| (address.to_owned(), exposure));
        if seen == self.looked {
            return;
        }
        self.looked.clone_from(&seen);
        self.direct = None;
        self.looking = None;
        let Some((_, exposure)) = seen else {
            return;
        };
        // Looking for Tailscale can make the system ask for access, so only for a server that
        // others are to reach.
        if !exposure.network && !exposure.serve {
            self.dns_name = None;
            return;
        }
        self.looking = Some(cx.spawn(async move |this, cx| {
            let name = cx.background_executor().spawn(async { magic_dns_name() });
            let name = name.await;
            let named = this.update(cx, |this, cx| {
                this.dns_name = name;
                cx.notify();
            });
            if named.is_err() {
                return;
            }
            // Serve is set up after the server is ready, so its address takes a moment.
            for _ in 0..LOOKS {
                let asked = this.update(cx, |_, cx| {
                    live::call(cx, "server.getConfig", json!({}), |this, answer, cx| {
                        if let Ok(config) = answer {
                            this.direct = Some(config["directEndpoints"].clone());
                            cx.notify();
                        }
                    });
                });
                if asked.is_err() || !exposure.serve {
                    return;
                }
                cx.background_executor().timer(LOOK_AGAIN).await;
                let served = this.update(cx, |this, cx| {
                    this.reach(cx).is_some_and(|reach| {
                        reach.endpoints.iter().any(|it| {
                            it.kind == super::endpoints::Kind::TailscaleHttps && it.available
                        })
                    })
                });
                if served.unwrap_or(true) {
                    return;
                }
            }
        }));
    }

    fn can_write(&self, cx: &App) -> bool {
        self.recorded.is_some() || holds_scope(ACCESS_WRITE, cx)
    }

    fn send(
        &mut self,
        route: &'static [&'static str],
        body: Value,
        failed: &'static str,
        cx: &mut Context<Self>,
    ) {
        live::run(
            cx,
            move |data| post(data, route, body),
            move |this: &mut Self, answer, cx| {
                let error = match answer {
                    Ok(Ok(_)) => return,
                    Ok(Err(error)) => error,
                    Err(error) => reason(&error),
                };
                this.notice = Some(Notice::error(failed, error));
                cx.notify();
            },
        );
    }

    /// A button that sends one request, after a question where the web asks one.
    fn action(
        &self,
        id: String,
        label: &'static str,
        variant: ButtonVariant,
        request: (&'static [&'static str], Value, &'static str),
        question: Option<String>,
        cx: &mut Context<Self>,
    ) -> Button {
        let (route, body, failed) = request;
        let screen = cx.weak_entity();
        Button::new(id)
            .label(label)
            .variant(variant)
            .size(ButtonSize::Xs)
            .disabled(!self.can_write(cx))
            .on_click(move |_, window, cx| {
                let (screen, body) = (screen.clone(), body.clone());
                let send = move |cx: &mut App| {
                    let body = body.clone();
                    let _ = screen.update(cx, |this, cx| this.send(route, body, failed, cx));
                };
                match &question {
                    Some(title) => {
                        let question = Question {
                            title: title.clone().into(),
                            description: SharedString::default(),
                            confirm: copy::REVOKE.into(),
                            destructive: true,
                        };
                        ask(window, cx, question, move |_, cx| send(cx));
                    }
                    None => send(cx),
                }
            })
    }

    fn machine(&self, cx: &App) -> Value {
        match &self.recorded {
            Some(recorded) => recorded.clone(),
            None => ready_config(cx)
                .map(|config| config["environment"].clone())
                .unwrap_or_default(),
        }
    }

    fn this_machine(&self, cx: &mut Context<Self>) -> SettingsSection {
        let machine = self.machine(cx);
        let title = text(&machine, "label").unwrap_or(copy::THIS_MACHINE);
        let address = Live::get(cx).and_then(Live::web_base_url);
        let address = address.filter(|_| self.recorded.is_none());
        let version: Vec<&str> = [text(&machine, "serverVersion"), address]
            .into_iter()
            .flatten()
            .collect();
        let section = SettingsSection::new("access-machine", title.to_owned()).child(
            SettingsRow::new("access-version", copy::VERSION).description(version.join(" · ")),
        );
        self.exposure_rows(section, cx)
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let Some(Open::Create {
            read_only,
            creating,
        }) = &mut self.open
        else {
            return;
        };
        if *creating {
            return;
        }
        *creating = true;
        let mut body = json!({});
        let label = self.form.value("link-label", cx).trim().to_owned();
        if !label.is_empty() {
            body["label"] = label.into();
        }
        if *read_only {
            body["scopes"] = json!(super::READ_ONLY_SCOPES);
        }
        live::run(
            cx,
            move |data| post(data, &["api", "auth", "pairing-token"], body),
            |this: &mut Self, answer, cx| {
                let answer = answer.map_err(|error: DataError| reason(&error));
                match answer.and_then(|answer| answer) {
                    Ok(created) => {
                        let id = text(&created, "id").unwrap_or_default().to_owned();
                        if let Some(code) = text(&created, "credential") {
                            this.codes.insert(id.clone(), code.to_owned());
                        }
                        this.copied = false;
                        this.open = Some(Open::Show(id));
                    }
                    Err(error) => {
                        this.open = None;
                        this.notice = Some(Notice::error(copy::NOT_CREATED, error));
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn link_row(&self, link: &Value, cx: &mut Context<Self>) -> SettingsRow {
        let id = text(link, "id").unwrap_or_default().to_owned();
        let label = text(link, "label").unwrap_or(copy::PAIRING_LINK);
        let expires = super::expires_in(text(link, "expiresAt").unwrap_or_default(), now_ms());
        let revoke = self.action(
            format!("access-revoke-link-{id}"),
            copy::REVOKE,
            ButtonVariant::DestructiveOutline,
            (
                &["api", "auth", "pairing-links", "revoke"],
                json!({ "id": id }),
                copy::NOT_REVOKED_LINK,
            ),
            None,
            cx,
        );
        let mut control = div().flex().gap_2();
        let mut row = SettingsRow::new(format!("access-link-{id}"), label.to_owned())
            .description(format!("{expires} · {}", super::scope_count(link)));
        if self.codes.contains_key(&id) {
            let shown = id.clone();
            control = control.child(
                Button::new(format!("access-show-{id}"))
                    .label(if self.link_of(&id, cx).is_some() {
                        copy::SHOW_LINK
                    } else {
                        copy::SHOW_CODE
                    })
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.copied = false;
                        this.open = Some(Open::Show(shown.clone()));
                        cx.notify();
                    })),
            );
        } else {
            row = row.status(copy::CREATE_NEW_TO_SHARE);
        }
        row.control(control.child(revoke))
    }

    /// The address to send for a link made here; none when only this computer could open it.
    fn link_of(&self, id: &str, cx: &App) -> Option<String> {
        let code = self.codes.get(id)?;
        if let Some(reach) = self.reach(cx)
            && (reach.exposure.network || reach.exposure.serve)
        {
            let address = reach.default?.url;
            return (!super::is_loopback(&address)).then(|| super::pairing_url(&address, code));
        }
        let address = Live::get(cx).and_then(Live::web_base_url)?;
        (!super::is_loopback(address)).then(|| super::pairing_url(address, code))
    }

    fn session_row(&self, session: &Value, cx: &mut Context<Self>) -> SettingsRow {
        let id = text(session, "sessionId").unwrap_or_default().to_owned();
        let name = client_name(&session["client"]);
        let is_current = flag(session, "current") == Some(true);
        let connected = if is_current || flag(session, "connected") == Some(true) {
            copy::CONNECTED.to_owned()
        } else {
            match text(session, "lastConnectedAt") {
                Some(at) => copy::LAST_CONNECTED.replace("{time}", &super::minute(at)),
                None => copy::NOT_CONNECTED_YET.to_owned(),
            }
        };
        let mut row = SettingsRow::new(format!("access-client-{id}"), name.clone())
            .description(format!("{connected} · {}", super::scope_count(session)));
        if is_current {
            return row.title_suffix(
                Badge::new("access-this-device", copy::THIS_DEVICE).variant(BadgeVariant::Outline),
            );
        }
        let question =
            super::is_connect(session).then(|| copy::REVOKE_NAMED.replace("{name}", &name));
        row = row.control(self.action(
            format!("access-revoke-client-{id}"),
            copy::REVOKE,
            ButtonVariant::DestructiveOutline,
            (
                &["api", "auth", "clients", "revoke"],
                json!({ "sessionId": id }),
                copy::NOT_REVOKED_CLIENT,
            ),
            question,
            cx,
        ));
        row
    }

    fn clients(&self, cx: &mut Context<Self>) -> SettingsSection {
        let can_write = self.can_write(cx);
        let can_read = self.recorded.is_some() || holds_scope(ACCESS_READ, cx);
        let links: Vec<Value> = self
            .access
            .iter()
            .flat_map(|access| access.pairing_links(now_ms()))
            .cloned()
            .collect();
        let sessions = self
            .access
            .as_ref()
            .map_or(&[][..], |access| &access.sessions);
        let others = sessions
            .iter()
            .any(|session| flag(session, "current") != Some(true));
        let question = self
            .access
            .as_ref()
            .is_some_and(Access::revokes_devices)
            .then(|| copy::REVOKE_ALL_OTHERS.to_owned());
        let mut header = div().flex().gap_2();
        if can_write && others {
            header = header.child(self.action(
                "access-revoke-others".to_owned(),
                copy::REVOKE_OTHERS,
                ButtonVariant::GhostDestructive,
                (
                    &["api", "auth", "clients", "revoke-others"],
                    json!({}),
                    copy::NOT_REVOKED_OTHERS,
                ),
                question,
                cx,
            ));
        }
        if can_write {
            header = header.child(
                Button::new("access-create")
                    .label(copy::CREATE_LINK)
                    .icon(IconName::Plus)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.form.forget("link-");
                        this.open = Some(Open::Create {
                            read_only: false,
                            creating: false,
                        });
                        cx.notify();
                    })),
            );
        }
        let section =
            SettingsSection::new("access-clients", copy::AUTHORIZED_CLIENTS).header_action(header);
        let note = |words: String| SettingsRow::new("access-note", words);
        if !can_read {
            return section.child(note(copy::CANNOT_VIEW.to_owned()));
        }
        if self.access.is_none() {
            return match &self.failed {
                Some(error) => {
                    section.child(note(copy::FAILED.to_owned()).description(error.clone()))
                }
                None => section.child(note(copy::LOADING.to_owned())),
            };
        }
        if links.is_empty() && sessions.is_empty() {
            return section.child(note(copy::NO_LINKS.to_owned()));
        }
        let mut section = section.child(SettingsRow::new(
            "access-summary",
            super::summary(sessions.len(), links.len()),
        ));
        for link in &links {
            section = section.child(self.link_row(link, cx));
        }
        for session in sessions {
            section = section.child(self.session_row(session, cx));
        }
        section
    }

    fn devices(&self, cx: &mut Context<Self>) -> Option<SettingsSection> {
        let access = self.access.as_ref()?;
        let requests: Vec<Value> = access.requests().cloned().collect();
        if requests.is_empty() && access.devices.is_empty() {
            return None;
        }
        let mut section = SettingsSection::new("access-devices", copy::CONNECT_DEVICES);
        for request in &requests {
            let id = text(request, "id").unwrap_or_default().to_owned();
            let asked = &request["connectDeviceRequest"];
            let code = text(asked, "verificationCode").unwrap_or_default();
            let deny = self.action(
                format!("access-deny-{id}"),
                copy::DENY,
                ButtonVariant::Outline,
                (
                    &["api", "auth", "pairing-links", "revoke"],
                    json!({ "id": id }),
                    copy::NOT_DENIED,
                ),
                None,
                cx,
            );
            let approve = self.action(
                format!("access-approve-{id}"),
                copy::APPROVE,
                ButtonVariant::Default,
                (
                    &["api", "auth", "connect-devices", "approve"],
                    json!({ "pairingLinkId": id }),
                    copy::NOT_APPROVED,
                ),
                None,
                cx,
            );
            section = section.child(
                SettingsRow::new(
                    format!("access-request-{id}"),
                    format!("{} · {code}", copy::WAITING_FOR_APPROVAL),
                )
                .description(format!(
                    "{}. {}",
                    client_name(&asked["client"]),
                    copy::APPROVE_ONLY_IF
                ))
                .control(div().flex().gap_2().child(deny).child(approve)),
            );
        }
        for device in &access.devices {
            let thumbprint = text(device, "proofKeyThumbprint")
                .unwrap_or_default()
                .to_owned();
            let name = client_name(&device["client"]);
            let code = text(device, "verificationCode").unwrap_or_default();
            let since = super::minute(text(device, "approvedAt").unwrap_or_default());
            let revoke = self.action(
                format!("access-revoke-device-{thumbprint}"),
                copy::REVOKE,
                ButtonVariant::DestructiveOutline,
                (
                    &["api", "auth", "connect-devices", "revoke"],
                    json!({ "proofKeyThumbprint": thumbprint }),
                    copy::NOT_REVOKED_DEVICE,
                ),
                Some(copy::REVOKE_NAMED.replace("{name}", &name)),
                cx,
            );
            section = section.child(
                SettingsRow::new(format!("access-device-{thumbprint}"), name)
                    .description(format!("{} {since} · {code}", copy::TRUSTED_SINCE))
                    .control(revoke),
            );
        }
        Some(section)
    }

    fn copy_button(
        &self,
        id: &'static str,
        label: &'static str,
        value: String,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .label(label)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
                this.copied = true;
                cx.notify();
            }))
    }

    /// Closes the question or the dialog without doing what it asks.
    pub(super) fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.open = None;
        cx.notify();
    }

    fn dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Dialog> {
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.open = None;
                cx.notify();
            }
        });
        let dismiss = |label: &'static str, cx: &mut Context<Self>| {
            Button::new("access-dialog-close")
                .label(label)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.dismiss(cx)))
        };
        let mut body = div().px_6().pb_4().flex().flex_col().gap_3().text_sm();
        let mut footer = div().flex().justify_end().gap_2();
        let (title, description) = match &self.open {
            None => return None,
            Some(Open::ServeOn { input, .. }) => {
                let input = input.clone();
                let port = network::port_of(&input.read(cx).value());
                let url = self.dns_name.as_deref().zip(port);
                let url = url.map_or_else(
                    || copy::PENDING_ENDPOINT.to_owned(),
                    |(name, port)| super::endpoints::https_url(name, port),
                );
                body = body.child(copy::INTERRUPTS).child(copy::HTTPS_PORT).child(
                    InputField::new("access-serve-port", input)
                        .size(InputSize::Sm)
                        .aria_label(copy::HTTPS_PORT),
                );
                if port.is_none() {
                    body = body.child(div().text_xs().child(copy::INVALID_PORT));
                }
                body = body.child(copy::HTTPS_ENDPOINT).child(url);
                let confirm = Button::new("access-dialog-serve")
                    .label(copy::ENABLE)
                    .size(ButtonSize::Sm)
                    .disabled(port.is_none())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.set_up_serve(cx)));
                footer = footer.child(dismiss(copy::CANCEL, cx)).child(confirm);
                (
                    copy::SET_UP_SERVE_TITLE,
                    Some(copy::SET_UP_SERVE_DESCRIPTION),
                )
            }
            Some(Open::ServeOff) => {
                body = body.child(copy::INTERRUPTS);
                let confirm = Button::new("access-dialog-serve-off")
                    .label(copy::RESTART_AND_DISABLE)
                    .variant(ButtonVariant::Destructive)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.disable_serve(cx)));
                footer = footer.child(dismiss(copy::CANCEL, cx)).child(confirm);
                (
                    copy::DISABLE_SERVE_TITLE,
                    Some(copy::DISABLE_SERVE_DESCRIPTION),
                )
            }
            Some(Open::Network(on)) => {
                let on = *on;
                let (title, description, confirm, variant) = if on {
                    (
                        copy::ENABLE_NETWORK_TITLE,
                        copy::ENABLE_NETWORK_DESCRIPTION,
                        copy::RESTART_AND_ENABLE,
                        ButtonVariant::Default,
                    )
                } else {
                    (
                        copy::DISABLE_NETWORK_TITLE,
                        copy::DISABLE_NETWORK_DESCRIPTION,
                        copy::RESTART_AND_DISABLE,
                        ButtonVariant::Default,
                    )
                };
                body = body.child(copy::INTERRUPTS);
                let confirm = Button::new("access-dialog-restart")
                    .label(confirm)
                    .variant(variant)
                    .size(ButtonSize::Sm)
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.choose_network(on, cx)),
                    );
                footer = footer.child(dismiss(copy::CANCEL, cx)).child(confirm);
                (title, Some(description))
            }
            Some(Open::Create {
                read_only,
                creating,
            }) => {
                let (read_only, creating) = (*read_only, *creating);
                let field = TextField::new("", copy::CLIENT_LABEL_PLACEHOLDER);
                let input =
                    self.form
                        .draft("link-label", field, window, cx, |this: &mut Self, _, cx| {
                            this.create(cx)
                        });
                let preset = Choice::new(
                    "access-permissions",
                    if read_only { "read" } else { "standard" },
                )
                .options([("standard", copy::STANDARD), ("read", copy::READ_ONLY)])
                .aria_label(copy::PERMISSIONS)
                .on_pick(cx.listener(|this, value: &SharedString, _, cx| {
                    if let Some(Open::Create { read_only, .. }) = &mut this.open {
                        *read_only = value.as_ref() == "read";
                        cx.notify();
                    }
                }));
                body = body
                    .child(copy::CLIENT_LABEL)
                    .child(
                        InputField::new("access-label", input)
                            .size(InputSize::Sm)
                            .aria_label(copy::CLIENT_LABEL),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(copy::PERMISSIONS_DESCRIPTION)
                            .child(preset),
                    );
                let create = Button::new("access-dialog-create")
                    .label(if creating {
                        copy::CREATING
                    } else {
                        copy::CREATE_LINK
                    })
                    .size(ButtonSize::Sm)
                    .disabled(creating)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.create(cx)));
                footer = footer.child(dismiss(copy::CANCEL, cx)).child(create);
                (
                    copy::CREATE_PAIRING_LINK,
                    Some(copy::CREATE_PAIRING_LINK_DESCRIPTION),
                )
            }
            Some(Open::Show(id)) => {
                let code = self.codes.get(id)?.clone();
                let link = self.link_of(id, cx);
                let value = link.clone().unwrap_or_else(|| code.clone());
                body = body.child(div().text_xs().child(value));
                if self.copied {
                    body = body.child(copy::COPIED);
                }
                if let Some(link) = link.clone() {
                    footer = footer.child(self.copy_button(
                        "access-copy-link",
                        copy::COPY_LINK,
                        link,
                        cx,
                    ));
                }
                footer = footer
                    .child(self.copy_button("access-copy-code", copy::COPY_CODE, code, cx))
                    .child(dismiss(copy::DONE, cx));
                let title = if link.is_some() {
                    copy::PAIRING_LINK
                } else {
                    copy::PAIRING_CODE
                };
                (title, None)
            }
        };
        let mut dialog = Dialog::new("access-dialog")
            .open(true)
            .title(title)
            .on_open_change(move |open, window, cx| close(&open, window, cx));
        if let Some(description) = description {
            dialog = dialog.description(description);
        }
        Some(dialog.child(body).footer(footer))
    }
}

impl Render for AccessScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let mut page = SettingsPageContainer::new("settings-access-page");
        if let Some(notice) = &self.notice {
            page = page.child(notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            })));
        }
        if let Some(refused) = Self::refused(cx) {
            page = page.child(refused.alert(|_, _, cx| {
                own_server::clear_refusal(cx);
                cx.refresh_windows();
            }));
        }
        let state = ServerState::read(cx);
        if let Some(blocked) = state.notice().filter(|_| self.recorded.is_none()) {
            page = page.child(blocked);
        } else {
            let can_access = self.recorded.is_some()
                || holds_scope(ACCESS_READ, cx)
                || holds_scope(ACCESS_WRITE, cx);
            page = page.child(self.this_machine(cx));
            if can_access {
                page = page.child(self.clients(cx));
                if let Some(devices) = self.devices(cx) {
                    page = page.child(devices);
                }
            } else {
                page = page.child(
                    SettingsSection::new("access-denied", copy::AUTHORIZED_CLIENTS)
                        .child(SettingsRow::new("access-denied-row", copy::NO_PERMISSION)),
                );
            }
        }
        let mut root = div().relative().size_full().child(
            div()
                .id("settings-access")
                .size_full()
                .overflow_y_scroll()
                .bg(theme.colors.background)
                .text_color(theme.colors.foreground)
                .child(page),
        );
        if let Some(dialog) = self.dialog(window, cx) {
            root = root.child(dialog);
        }
        root
    }
}
