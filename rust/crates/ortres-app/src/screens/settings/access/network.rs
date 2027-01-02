//! Network access on this machine: who may reach the app's own server, and the restart that
//! applies the choice (`ConnectionsSettings.tsx`).

use gpui_kit::*;
use serde_json::Value;

use super::super::endpoints::{self, Endpoint};
use super::super::{ENVIRONMENT_MAINTAIN, copy};
use super::{AccessScreen, Open};
use crate::app::local_server::Exposure;
use crate::app::own_server::{self, Change};
use crate::data::LOCAL_ENVIRONMENT;
use crate::live::{self, Live};
use crate::screens::settings::connected::{Notice, holds_scope, ready_config, text};
use crate::ui::input::input_state;
use crate::ui::{
    Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, SettingsRow, SettingsSection, Switch,
};

/// The web's name for the chosen default, among this app's settings.
const DEFAULT_ENDPOINT: &str = "defaultAdvertisedEndpointKey";

/// Whether the page shows the machine this app runs its server on; the rows of the exposure
/// belong to no other.
fn shows_own_server(cx: &App) -> bool {
    own_server::local_environment(cx) == Some(true)
        && Live::get(cx)
            .and_then(Live::data)
            .and_then(|data| data.active_id())
            .is_some_and(|id| id == LOCAL_ENVIRONMENT)
}

/// `managedCapabilityDenial(policy, "remoteClients")`
pub(in crate::screens::settings::access) fn remote_denial(config: &Value) -> Option<String> {
    let policy = &config["managedPolicy"];
    let clients = policy["limits"]["clients"].as_array()?;
    if clients.iter().any(|client| client == "remote") {
        return None;
    }
    let organization = text(policy, "organization").unwrap_or_default();
    Some(copy::REMOTE_DENIED.replace("{organization}", organization))
}

/// What the page knows about the ways to this machine.
pub(super) struct Reach {
    pub exposure: Exposure,
    pub endpoints: Vec<Endpoint>,
    pub default: Option<Endpoint>,
    denial: Option<String>,
}

impl AccessScreen {
    /// `None` for a page about another machine, or an app without a server of its own.
    pub(super) fn reach(&self, cx: &App) -> Option<Reach> {
        if self.recorded.is_some() || !shows_own_server(cx) {
            return None;
        }
        let exposure = own_server::exposure(cx)?;
        let config = ready_config(cx)?;
        let live = Live::get(cx)?;
        let direct = self.direct.as_ref().unwrap_or(&config["directEndpoints"]);
        let endpoints = endpoints::endpoints(
            exposure,
            live.web_base_url(),
            direct,
            self.dns_name.as_deref(),
        );
        let saved = live.preferences().values()[DEFAULT_ENDPOINT].as_str();
        let default = endpoints::default_of(&endpoints, saved).cloned();
        Some(Reach {
            exposure,
            endpoints,
            default,
            denial: remote_denial(&config),
        })
    }

    pub(super) fn exposure_rows(
        &self,
        mut section: SettingsSection,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let Some(reach) = self.reach(cx) else {
            return section;
        };
        if !holds_scope(ENVIRONMENT_MAINTAIN, cx) {
            return section.child(
                SettingsRow::new("access-network", copy::NETWORK_ACCESS)
                    .description(copy::CANNOT_CHANGE_EXPOSURE),
            );
        }
        let network = reach.exposure.network;
        let addresses: Vec<&Endpoint> = reach
            .endpoints
            .iter()
            .filter(|it| it.kind != endpoints::Kind::TailscaleHttps)
            .collect();
        let default = reach
            .default
            .as_ref()
            .filter(|it| network && it.kind != endpoints::Kind::TailscaleHttps);
        let description = match default {
            Some(default) => copy::REACHABLE_AT.replace("{url}", &default.url),
            None if network => copy::EXPOSED_ON_ALL.to_owned(),
            None => copy::LIMITED_TO_THIS_MACHINE.to_owned(),
        };
        let mut control = div().flex().items_center().gap_2();
        let hidden = addresses.len().saturating_sub(1);
        if default.is_some() && hidden > 0 {
            let label = if self.expanded {
                copy::HIDE.to_owned()
            } else {
                format!("+{hidden}")
            };
            control = control.child(
                Button::new("access-network-more")
                    .label(label)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.expanded = !this.expanded;
                        cx.notify();
                    })),
            );
        }
        let denial = reach.denial.clone().filter(|_| !network);
        control = control.child(
            Switch::new("access-network-switch")
                .checked(network)
                .disabled(denial.is_some())
                .aria_label(copy::ENABLE_NETWORK_ACCESS_LABEL)
                .on_change(cx.listener(|this, on: &bool, _: &mut Window, cx| {
                    this.open = Some(Open::Network(*on));
                    cx.notify();
                })),
        );
        section = section.child(
            SettingsRow::new("access-network", copy::NETWORK_ACCESS)
                .description(description)
                .managed(denial.is_some(), denial)
                .control(control),
        );
        if network && self.expanded {
            for endpoint in addresses {
                let chosen = reach.default.as_ref().map(|it| &it.key) == Some(&endpoint.key);
                let mut row = SettingsRow::new(
                    format!("access-endpoint-{}", endpoint.key),
                    endpoint.label(),
                )
                .description(endpoint.url.clone());
                if chosen {
                    row = row.title_suffix(
                        Badge::new("access-endpoint-default", copy::DEFAULT_BADGE)
                            .variant(BadgeVariant::Outline),
                    );
                } else {
                    let key = endpoint.key.clone();
                    row = row.control(
                        Button::new(format!("access-default-{}", endpoint.key))
                            .label(copy::SET_AS_DEFAULT)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.set_default(&key, cx);
                            })),
                    );
                }
                section = section.child(row);
            }
        }
        self.serve_row(section, &reach, cx)
    }

    fn serve_row(
        &self,
        section: SettingsSection,
        reach: &Reach,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let https = reach
            .endpoints
            .iter()
            .find(|it| it.kind == endpoints::Kind::TailscaleHttps);
        let serve = reach.exposure.serve;
        let description = match https {
            Some(https) if https.available => https.url.clone(),
            _ if serve => copy::SERVE_UNREACHABLE.to_owned(),
            Some(_) => copy::USE_SERVE.to_owned(),
            None if !reach.exposure.network => copy::TURN_ON_NETWORK.to_owned(),
            None => copy::START_TAILSCALE.to_owned(),
        };
        let mut row = SettingsRow::new("access-serve", copy::TAILSCALE_HTTPS);
        row = row.description(description);
        // Without an address it can still be turned off.
        if https.is_some() || serve {
            let denial = reach.denial.clone().filter(|_| !serve);
            let port = reach.exposure.serve_port;
            row = row.managed(denial.is_some(), denial.clone()).control(
                Switch::new("access-serve-switch")
                    .checked(serve)
                    .disabled(denial.is_some())
                    .aria_label(copy::ENABLE_SERVE_LABEL)
                    .on_change(cx.listener(move |this, on: &bool, window, cx| {
                        if *on {
                            this.ask_serve_port(port, window, cx);
                        } else {
                            this.open = Some(Open::ServeOff);
                            cx.notify();
                        }
                    })),
            );
        }
        section.child(row)
    }

    pub(in crate::screens::settings::access) fn ask_serve_port(
        &mut self,
        port: u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = input_state(window, cx, "");
        input.update(cx, |input, cx| {
            input.set_value(port.to_string(), window, cx);
        });
        let typed = cx.observe(&input, |_, _, cx| cx.notify());
        self.open = Some(Open::ServeOn {
            input,
            _typed: typed,
        });
        cx.notify();
    }

    pub(in crate::screens::settings::access) fn set_up_serve(&mut self, cx: &mut Context<Self>) {
        let Some(Open::ServeOn { input, .. }) = &self.open else {
            return;
        };
        let Some(serve_port) = port_of(&input.read(cx).value()) else {
            return;
        };
        let exposure = Exposure {
            serve: true,
            serve_port,
            ..chosen(cx)
        };
        self.apply(exposure, Change::ServeOn, cx);
    }

    pub(in crate::screens::settings::access) fn disable_serve(&mut self, cx: &mut Context<Self>) {
        let exposure = Exposure {
            serve: false,
            ..chosen(cx)
        };
        self.apply(exposure, Change::ServeOff, cx);
    }

    pub(super) fn set_default(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Err(error) = live::save_preferences(cx, &[(DEFAULT_ENDPOINT, key.into())]) {
            self.notice = Some(Notice::error(copy::NOT_UPDATED_NETWORK, error));
        }
        cx.notify();
    }

    /// Applies what the open question asks; the server starts again with it.
    pub(super) fn apply(&mut self, exposure: Exposure, change: Change, cx: &mut Context<Self>) {
        self.open = None;
        if let Err(error) = own_server::set_exposure(exposure, change, cx) {
            self.notice = Some(Notice::error(title_of(Some(change)), error));
        }
        cx.notify();
    }

    /// The answer to the question about network access.
    pub(in crate::screens::settings::access) fn choose_network(
        &mut self,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        let exposure = Exposure {
            network: on,
            ..chosen(cx)
        };
        self.apply(exposure, Change::Network, cx);
    }

    /// What the app could not apply, said until it is closed.
    pub(super) fn refused(cx: &App) -> Option<Notice> {
        let refusal = own_server::refusal(cx)?;
        let detail = format!("{}. {}", refusal.reason, copy::WENT_BACK);
        Some(Notice::error(title_of(refusal.change), detail))
    }
}

pub(in crate::screens::settings::access) fn port_of(text: &str) -> Option<u16> {
    let text = text.trim();
    let digits = text.bytes().all(|byte| byte.is_ascii_digit());
    text.parse().ok().filter(|port| digits && *port > 0)
}

/// The running server's exposure; without one, the saved choice.
fn chosen(cx: &App) -> Exposure {
    own_server::exposure(cx).unwrap_or_else(|| {
        Live::get(cx).map_or_else(Exposure::default, |live| {
            Exposure::saved(live.preferences().values())
        })
    })
}

fn title_of(change: Option<Change>) -> &'static str {
    match change {
        None | Some(Change::Network) => copy::NOT_UPDATED_NETWORK,
        Some(Change::ServeOn) => copy::NOT_SET_UP_SERVE,
        Some(Change::ServeOff) => copy::NOT_DISABLED_SERVE,
    }
}
