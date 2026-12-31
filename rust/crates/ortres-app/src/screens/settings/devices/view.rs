//! The Devices page, built from the shared settings controls.

use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::data::SETTINGS_WRITE;
use crate::live::commands::reason;
use crate::live::{self, Live};
use crate::screens::settings::connected::{
    Notice, ServerState, holds_scope, ready_config, update_settings,
};
use crate::screens::settings::outbox::Outbox;

use super::editor::HostEditor;
use super::versions::Tool;
use super::{
    DeviceEnvironment, DevicesModel, LoadState, OnMutation, SshHost, copy, eas_session_limits,
    simlock_host_problem, simlock_lease_limits,
};
use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, SettingsPageContainer, SettingsRow,
    SettingsSection, Switch,
};

pub struct DevicesScreen {
    theme: Theme,
    model: DevicesModel,
    on_mutation: OnMutation,
    /// Present in the running app, which reads the server; the pictures have none.
    server: Option<Server>,
    pub(super) notice: Option<Notice>,
    /// An update, a version check or a retry is on its way.
    pub(super) tool_pending: bool,
    pub(super) tool_error: Option<(Tool, String)>,
    /// The SSH host being added or changed.
    pub(super) editor: Option<HostEditor>,
    /// The saved host whose connection is being tested.
    pub(super) testing: Option<String>,
}

struct Server {
    outbox: Outbox<Value>,
    /// The `DeviceServiceState` of the server, for this machine's platforms.
    devices: Value,
    stream: live::Following,
    _live: Subscription,
}

/// The model of the server's settings and device state, in the shape of the recorded one.
fn server_model(config: &Value, devices: &Value, can_write: bool) -> DevicesModel {
    let settings = &config["settings"];
    let local = devices["hosts"]
        .as_array()
        .and_then(|hosts| hosts.iter().find(|host| host["kind"] == "local"));
    DevicesModel::from_fixture(&json!({
        "canWrite": can_write,
        "settings": settings,
        "environments": [{
            "id": config["environment"]["environmentId"],
            "label": config["environment"]["label"],
            "hosts": settings["deviceHosts"],
            "platforms": local.map(|host| &host["platforms"]),
        }],
        "easHosts": settings["easDeviceHosts"],
        "simlockHosts": settings["simlockDeviceHosts"],
    }))
}

/// The patch that takes the host `id` out of one list of the settings, keeping the other
/// entries as the server sent them.
pub(super) fn without_host(settings: &Value, key: &str, id: &Value) -> Value {
    let kept: Vec<&Value> = settings[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|host| host["id"] != *id)
        .collect();
    json!({ key: kept })
}

impl DevicesScreen {
    pub fn new(theme: Theme, model: DevicesModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
            server: None,
            notice: None,
            tool_pending: false,
            tool_error: None,
            editor: None,
            testing: None,
        }
    }

    /// The page of the server this app is connected to.
    pub fn connected(cx: &mut Context<Self>) -> Self {
        let outbox = Outbox::default();
        let sink = outbox.clone();
        let mut screen = Self::new(
            Theme::installed(cx).clone(),
            DevicesModel::default(),
            Arc::new(move |action| sink.push(action.clone())),
        );
        screen.server = Some(Server {
            outbox,
            devices: Value::Null,
            stream: live::Following::default(),
            _live: cx.observe_global::<Live>(|this, cx| {
                this.sync(cx);
                cx.notify();
            }),
        });
        screen.sync(cx);
        screen
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let (Some(server), Some(config)) = (&mut self.server, ready_config(cx)) else {
            return;
        };
        self.model = server_model(&config, &server.devices, holds_scope(SETTINGS_WRITE, cx));
        if server.stream.is_due(cx) {
            let stream = live::follow(
                cx,
                "subscribeDeviceState",
                json!({}),
                |this: &mut Self, devices, cx| {
                    if let Some(server) = &mut this.server {
                        server.devices = devices;
                    }
                    this.sync(cx);
                    cx.notify();
                },
                |this, _, _| {
                    if let Some(server) = &mut this.server {
                        server.stream.end();
                    }
                },
            );
            server.stream.start(stream, cx);
        }
    }

    fn failed(&mut self, error: &crate::data::DataError, cx: &mut Context<Self>) {
        self.notice = Some(Notice::error(copy::NOT_SAVED, reason(error)));
        self.sync(cx);
        cx.notify();
    }

    /// Sends what the model has asked of the server.
    fn flush(&mut self, cx: &mut Context<Self>) {
        let Some(server) = &self.server else {
            return;
        };
        let settings = ready_config(cx).map(|config| config["settings"].clone());
        let settings = settings.unwrap_or_default();
        for action in server.outbox.take() {
            let patch = match action["type"].as_str() {
                Some("configure") => {
                    live::call(
                        cx,
                        "device.configure",
                        action["input"].clone(),
                        |this: &mut Self, answer, cx| {
                            if let Err(error) = answer {
                                this.failed(&error, cx);
                            }
                        },
                    );
                    continue;
                }
                Some("removeSshHost") => without_host(&settings, "deviceHosts", &action["id"]),
                Some("updateEasHost") => {
                    without_host(&settings, "easDeviceHosts", &action["host"]["id"])
                }
                Some("updateSimlockHost") => {
                    without_host(&settings, "simlockDeviceHosts", &action["host"]["id"])
                }
                _ => continue,
            };
            update_settings(cx, patch, |this: &mut Self, answer, cx| {
                if let Err(error) = answer {
                    this.failed(&error, cx);
                }
            });
        }
    }

    /// The `DeviceServiceState`, once the server sent it.
    pub(super) fn devices(&self) -> Option<&Value> {
        let devices = &self.server.as_ref()?.devices;
        (!devices.is_null()).then_some(devices)
    }

    pub(super) fn theme(&self) -> &Theme {
        &self.theme
    }

    pub fn model(&self) -> &DevicesModel {
        &self.model
    }

    pub(super) fn is_connected(&self) -> bool {
        self.server.is_some()
    }

    pub(super) fn dispatch(&mut self, action: Value, cx: &mut Context<Self>) {
        self.model.mutate(action, &self.on_mutation);
        self.flush(cx);
        cx.notify();
    }

    fn remove_button(&self, id: String, action: Value, cx: &mut Context<Self>) -> Button {
        Button::new(SharedString::from(id))
            .label(copy::REMOVE)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .disabled(!self.model.can_mutate())
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                    this.dispatch(action.clone(), cx);
                }),
            )
    }

    fn devices_section(&self, cx: &mut Context<Self>) -> SettingsSection {
        let model = &self.model;
        let hub = Switch::new("devices-hub")
            .checked(model.device_support)
            .disabled(!model.can_mutate())
            .aria_label(copy::DEVICE_HUB)
            .on_change(cx.listener(|this, next: &bool, _: &mut Window, cx| {
                let input = if *next {
                    json!({ "enabled": true, "onboardingCompleted": true })
                } else {
                    json!({ "enabled": false, "agentAccessEnabled": false })
                };
                this.dispatch(json!({ "type": "configure", "input": input }), cx);
            }));
        let agents = Switch::new("devices-agents")
            .checked(model.agent_access)
            .disabled(!model.can_mutate() || !model.device_support)
            .aria_label(copy::AGENT_DEVICE_ACCESS)
            .on_change(cx.listener(|this, next: &bool, _: &mut Window, cx| {
                this.dispatch(
                    json!({ "type": "configure", "input": { "agentAccessEnabled": next } }),
                    cx,
                );
            }));
        SettingsSection::new("devices", copy::DEVICES)
            .child(
                SettingsRow::new("devices-hub-row", copy::USE_DEVICES)
                    .description(copy::USE_DEVICES_DESCRIPTION)
                    .control(hub)
                    .when_some(self.versions(Tool::Hub, cx), SettingsRow::child)
                    .when_some(self.host_failure(cx), SettingsRow::child),
            )
            .child(
                SettingsRow::new("devices-agents-row", copy::AGENTS_USE_DEVICES)
                    .description(copy::AGENTS_DESCRIPTION)
                    .control(agents)
                    .when_some(self.versions(Tool::Agent, cx), SettingsRow::child),
            )
    }

    /// The platforms of one machine: plain where available, muted where not.
    fn platforms(&self, environment: &DeviceEnvironment) -> Div {
        let colors = &self.theme.colors;
        environment.platforms.iter().fold(
            div().flex().items_center().gap_2().text_xs(),
            |row, platform| {
                let label = match platform.platform.as_str() {
                    "ios" => copy::IOS,
                    _ => copy::ANDROID,
                };
                let available = platform.status == "available";
                row.child(
                    div()
                        .when(!available, |label| {
                            label.text_color(colors.muted_foreground.opacity(0.45))
                        })
                        .child(label),
                )
            },
        )
    }

    fn local_row(&self) -> SettingsRow {
        let several = self.model.environments.len() > 1;
        let row =
            SettingsRow::new("devices-local-row", copy::LOCAL_SIMULATORS).description(if several {
                copy::EACH_MACHINE
            } else {
                copy::ONE_MACHINE
            });
        if !self.model.device_support {
            return row;
        }
        let mut list = div().flex().flex_col().items_end().gap_1();
        let mut reasons = Vec::new();
        for environment in &self.model.environments {
            let mut line = div().flex().items_center().gap_2();
            if several {
                line = line.child(
                    div()
                        .text_xs()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(environment.label.clone()),
                );
            }
            list = list.child(line.child(self.platforms(environment)));
            reasons.extend(
                environment
                    .platforms
                    .iter()
                    .filter_map(|platform| platform.reason.clone()),
            );
        }
        reasons.dedup();
        let row = row.control(list);
        if reasons.is_empty() {
            row
        } else {
            row.status(reasons.join(" "))
        }
    }

    /// A configured host: its name, what kind it is, and the button that removes it.
    fn source_row(
        &self,
        id: String,
        title: String,
        kind: &'static str,
        description: String,
        remove: Value,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        SettingsRow::new(format!("{id}-row"), title)
            .title_suffix(Badge::new(format!("{id}-kind"), kind).variant(BadgeVariant::Outline))
            .description(description)
            .control(self.remove_button(format!("{id}-remove"), remove, cx))
    }

    /// A machine over SSH: it can also be changed and its connection tested.
    fn ssh_row(&self, host: &SshHost, cx: &mut Context<Self>) -> SettingsRow {
        let id = format!("devices-ssh-{}", host.id);
        let (edited, tested) = (host.clone(), host.clone());
        let button = |suffix: &str, label: &'static str| {
            Button::new(SharedString::from(format!("{id}-{suffix}")))
                .label(label)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Sm)
                .disabled(!self.model.can_mutate())
        };
        let edit = button("edit", copy::EDIT).on_click(cx.listener(
            move |this, _: &ClickEvent, window, cx| {
                this.open_host_editor(Some(&edited), window, cx);
            },
        ));
        let test = button("test", copy::TEST_CONNECTION)
            .disabled(!self.model.can_mutate() || self.testing.is_some() || !self.is_connected())
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.test_saved_host(&tested, cx);
            }));
        let remove = self.remove_button(
            format!("{id}-remove"),
            json!({ "type": "removeSshHost", "id": host.id }),
            cx,
        );
        let row = SettingsRow::new(format!("{id}-row"), host.label.clone())
            .title_suffix(
                Badge::new(format!("{id}-kind"), copy::SSH).variant(BadgeVariant::Outline),
            )
            .description(host.target.clone())
            .control(div().flex().gap_2().child(edit).child(test).child(remove));
        if self.testing.as_ref() == Some(&host.id) {
            row.status(copy::TESTING_CONNECTION)
        } else {
            row
        }
    }

    fn sources_section(&self, cx: &mut Context<Self>) -> SettingsSection {
        let add = Button::new("devices-add-source")
            .label(copy::ADD_SOURCE)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .disabled(!self.model.can_mutate())
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.open_host_editor(None, window, cx);
            }));
        let mut section = SettingsSection::new("device-sources", copy::DEVICE_SOURCES)
            .header_action(add)
            .child(self.local_row());
        for host in self.model.environments.iter().flat_map(|env| &env.hosts) {
            section = section.child(self.ssh_row(host, cx));
        }
        for host in &self.model.eas_hosts {
            section = section.child(self.source_row(
                format!("devices-eas-{}", host.id),
                host.label.clone(),
                copy::EXPO,
                eas_session_limits(host),
                json!({ "type": "updateEasHost", "remove": true, "host": { "id": host.id } }),
                cx,
            ));
        }
        for host in &self.model.simlock_hosts {
            let gateway = host
                .gateway_url
                .trim_start_matches("https://")
                .trim_start_matches("http://");
            let mut row = self.source_row(
                format!("devices-simlock-{}", host.id),
                host.label.clone(),
                copy::SIMLOCK,
                format!("{gateway} · {}", simlock_lease_limits(host)),
                json!({ "type": "updateSimlockHost", "remove": true, "host": { "id": host.id } }),
                cx,
            );
            if let Some(problem) = simlock_host_problem(host) {
                row = row.status(problem);
            }
            section = section.child(row);
        }
        section
    }
}

impl Render for DevicesScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.server.is_some() {
            self.theme = Theme::installed(cx).clone();
        }
        let blocked = ServerState::read(cx)
            .notice()
            .filter(|_| self.server.is_some());
        let notice = match self.model.state {
            LoadState::Loading => Some(copy::LOADING),
            LoadState::Failed => Some(copy::FAILED),
            LoadState::Disconnected => Some(copy::NOT_AVAILABLE),
            LoadState::NoPermission => Some(copy::CONNECTION_CANNOT_CHANGE),
            LoadState::Ready => None,
        };
        let page = SettingsPageContainer::new("settings-devices-page");
        let mut page = match notice {
            _ if blocked.is_some() => match blocked {
                Some(blocked) => page.child(blocked),
                None => page,
            },
            Some(notice) => page.child(
                div()
                    .text_sm()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(notice),
            ),
            None => page
                .child(self.devices_section(cx))
                .child(self.sources_section(cx)),
        };
        if let Some(notice) = &self.notice {
            page = page.child(notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            })));
        }
        let dialog = self.host_dialog(cx);
        div()
            .id("settings-devices")
            .size_full()
            .overflow_y_scroll()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .child(page)
            .children(dialog)
    }
}
