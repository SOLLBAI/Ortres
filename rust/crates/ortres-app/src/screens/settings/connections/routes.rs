//! `EnvironmentRoutesList`: the addresses of one environment, the preferred one first.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::connection::route_kind;
use ortres_client::supervisor::reducer::ConnectionRouteKind;

use super::strings as copy;
use super::{ConnectionsScreen, Place, Question};
use crate::theme::Theme;
use crate::ui::{Badge, BadgeSize, BadgeVariant, Button, ButtonSize, ButtonVariant};

/// `connectionRouteLabel`
pub(super) fn route_name(address: &str) -> String {
    let (scheme, rest) = address.split_once("://").unwrap_or(("", address));
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = match host.rsplit_once(':') {
        Some((name, port)) if port.chars().all(|it| it.is_ascii_digit()) => name,
        _ => host,
    };
    match route_kind(address) {
        _ if scheme == "ssh" => "SSH".to_owned(),
        Some(ConnectionRouteKind::Loopback) => copy::THIS_DEVICE.to_owned(),
        Some(ConnectionRouteKind::Lan) => copy::LAN.to_owned(),
        Some(ConnectionRouteKind::Tailnet) if scheme == "https" => copy::TAILSCALE_HTTPS.to_owned(),
        Some(ConnectionRouteKind::Tailnet) => copy::TAILSCALE.to_owned(),
        Some(ConnectionRouteKind::Vpn) => copy::VPN.to_owned(),
        _ if host.is_empty() => copy::REMOTE_LINK.to_owned(),
        _ => host.to_owned(),
    }
}

/// The text of the row's button that unfolds the routes.
pub(super) fn routes_label(count: usize) -> SharedString {
    if count > 1 {
        format!("{count} routes").into()
    } else {
        copy::ROUTES.into()
    }
}

impl ConnectionsScreen {
    pub(super) fn routes(&self, place: &Place, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let can_remove = place.routes.len() > 1;
        let rows = place.routes.iter().enumerate().map(|(index, address)| {
            let in_use = place.is_connected() && place.active.as_deref() == Some(address.as_str());
            let is_refused = place.refused.contains(address);
            let label = route_name(address);
            let badge = |id: &str, text: &'static str, variant| {
                Badge::new(format!("{id}-{}-{index}", place.key), text)
                    .variant(variant)
                    .size(BadgeSize::Sm)
            };
            let muted = theme.colors.muted_foreground;
            let text = div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .font_weight(FontWeight::MEDIUM)
                        .child(label.clone())
                        .when(in_use, |it| {
                            it.child(badge("route-in-use", copy::IN_USE, BadgeVariant::Secondary))
                        })
                        .when(is_refused, |it| {
                            it.child(badge(
                                "route-refused",
                                copy::SIGN_IN_REFUSED,
                                BadgeVariant::Error,
                            ))
                        }),
                )
                .child(div().truncate().text_color(muted).child(address.clone()))
                .when(is_refused, |it| {
                    it.child(div().text_color(muted).child(copy::SIGN_IN_REFUSED_NOTE))
                });
            let remove = can_remove.then(|| {
                let question = Question::RemoveRoute {
                    key: place.key.clone(),
                    label: label.clone(),
                    address: address.clone(),
                };
                Button::new(format!("route-remove-{}-{index}", place.key))
                    .icon(IconName::X)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::IconXs)
                    .tooltip(copy::REMOVE_ROUTE)
                    .aria_label(copy::remove_route_label(&label))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.question = Some(question.clone());
                        cx.notify();
                    }))
            });
            div()
                .flex()
                .items_center()
                .gap_2()
                .py_2()
                .child(text)
                .children(remove)
        });
        let environment = place.key.clone();
        div()
            .mt_2()
            .pt_2()
            .border_t_1()
            .border_color(theme.colors.border.opacity(0.5))
            .text_xs()
            .children(rows)
            .child(
                div().flex().child(
                    Button::new(format!("route-add-{}", place.key))
                        .icon(IconName::Plus)
                        .label(copy::ADD_ROUTE)
                        .variant(ButtonVariant::GhostMuted)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.show_add(None, Some(environment.clone()), window, cx);
                        })),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_route_is_named_after_how_it_reaches_the_server() {
        assert_eq!(route_name("http://127.0.0.1:3773"), copy::THIS_DEVICE);
        assert_eq!(route_name("http://192.168.1.20:3773"), copy::LAN);
        assert_eq!(
            route_name("https://box.tail1234.ts.net"),
            copy::TAILSCALE_HTTPS
        );
        assert_eq!(
            route_name("https://ortres.example.com/"),
            "ortres.example.com"
        );
        assert_eq!(route_name("ssh://dev@box.example.test:2222"), "SSH");
    }
}
