//! The Devices page, built from the shared settings controls.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::{
    DeviceEnvironment, DevicesModel, LoadState, OnMutation, copy, eas_session_limits,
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
}

impl DevicesScreen {
    pub fn new(theme: Theme, model: DevicesModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
        }
    }

    pub fn model(&self) -> &DevicesModel {
        &self.model
    }

    fn dispatch(&mut self, action: Value, cx: &mut Context<Self>) {
        self.model.mutate(action, &self.on_mutation);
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
                    .control(hub),
            )
            .child(
                SettingsRow::new("devices-agents-row", copy::AGENTS_USE_DEVICES)
                    .description(copy::AGENTS_DESCRIPTION)
                    .control(agents),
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

    fn sources_section(&self, cx: &mut Context<Self>) -> SettingsSection {
        let mut section =
            SettingsSection::new("device-sources", copy::DEVICE_SOURCES).child(self.local_row());
        for host in self.model.environments.iter().flat_map(|env| &env.hosts) {
            section = section.child(self.source_row(
                format!("devices-ssh-{}", host.id),
                host.label.clone(),
                copy::SSH,
                host.target.clone(),
                json!({ "type": "removeSshHost", "id": host.id }),
                cx,
            ));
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
        let notice = match self.model.state {
            LoadState::Loading => Some(copy::LOADING),
            LoadState::Failed => Some(copy::FAILED),
            LoadState::Disconnected => Some(copy::NOT_AVAILABLE),
            LoadState::NoPermission => Some(copy::CONNECTION_CANNOT_CHANGE),
            LoadState::Ready => None,
        };
        let page = SettingsPageContainer::new("settings-devices-page");
        let page = match notice {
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
        div()
            .id("settings-devices")
            .size_full()
            .overflow_y_scroll()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .child(page)
    }
}
