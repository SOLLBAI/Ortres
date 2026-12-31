//! What the manager's dialog shows.

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::*;
use serde_json::json;

use super::list::{DEFAULT_DIR, Plugin};
use super::{Plugins, strings};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, InputField, InputSize};

fn outline(id: impl Into<SharedString>, label: &'static str, busy: bool) -> Button {
    Button::new(id)
        .label(label)
        .variant(ButtonVariant::Outline)
        .size(ButtonSize::Xs)
        .disabled(busy)
}

impl Plugins {
    fn render_plugin(&self, plugin: &Plugin, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let muted = theme.colors.muted_foreground;
        let id = plugin.manifest.id.clone();
        let enabled = plugin.enabled;
        let (toggled, removed) = (id.clone(), id.clone());
        let text = v_flex()
            .min_w_0()
            .gap_0p5()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(plugin.manifest.name.clone()),
                    )
                    .child(div().text_xs().text_color(muted).child(plugin.about())),
            )
            .children(
                plugin
                    .manifest
                    .description
                    .clone()
                    .map(|description| div().text_xs().text_color(muted).child(description)),
            )
            .children(plugin.error_message.clone().map(|error| {
                div()
                    .text_xs()
                    .text_color(theme.colors.error_foreground)
                    .child(error)
            }))
            .child(
                div()
                    .text_size(theme.typography.text_3xs)
                    .text_color(muted)
                    .child(plugin.hooks()),
            );
        let toggle = if enabled {
            strings::DISABLE
        } else {
            strings::ENABLE
        };
        h_flex()
            .justify_between()
            .gap_3()
            .p_2p5()
            .rounded(theme.sizes.control_radius)
            .border_1()
            .border_color(theme.colors.border)
            .text_sm()
            .child(text)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1p5()
                    .child(
                        outline(format!("plugin-toggle-{id}"), toggle, self.busy).on_click(
                            cx.listener(move |this, _, window, cx| {
                                let body = json!({ "pluginId": toggled, "enabled": !enabled });
                                let title = strings::ACTION_FAILED;
                                this.change("toggle", Some(body), title, window, cx);
                            }),
                        ),
                    )
                    .child(
                        outline(format!("plugin-remove-{id}"), strings::REMOVE, self.busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let body = json!({ "pluginId": removed });
                                let title = strings::ACTION_FAILED;
                                this.change("uninstall", Some(body), title, window, cx);
                            })),
                    ),
            )
    }
}

impl Render for Plugins {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let muted = theme.colors.muted_foreground;
        let dir = match self.list.plugins_dir.as_str() {
            "" => DEFAULT_DIR,
            dir => dir,
        };
        let empty = self.source.read(cx).value().trim().is_empty();
        let header = h_flex()
            .justify_between()
            .gap_3()
            // Clear of the dialog's close button.
            .pr_6()
            .child(
                v_flex()
                    .min_w_0()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(strings::TITLE),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(strings::LOADED_FROM.replace("{dir}", dir)),
                    ),
            )
            .child(
                outline("plugins-reload", strings::RELOAD, self.busy).on_click(cx.listener(
                    |this, _, window, cx| {
                        let title = strings::ACTION_FAILED;
                        this.change("reload", None, title, window, cx);
                    },
                )),
            );
        let install = h_flex()
            .gap_2()
            .child(
                div().flex_1().min_w_0().child(
                    InputField::new("plugin-source", self.source.clone())
                        .size(InputSize::Sm)
                        .disabled(self.busy)
                        .aria_label(strings::SOURCE),
                ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .text_xs()
                    .child(
                        Checkbox::new("plugin-symlink")
                            .accessibility_label(strings::SYMLINK)
                            .checked(self.link)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                this.link = *on;
                                cx.notify();
                            })),
                    )
                    .child(strings::SYMLINK),
            )
            .child(
                outline("plugins-install", strings::INSTALL, self.busy || empty)
                    .on_click(cx.listener(|this, _, window, cx| this.install(window, cx))),
            );
        let body = match &self.failed {
            Some(error) => v_flex()
                .items_center()
                .gap_2()
                .py_6()
                .text_xs()
                .child(
                    div()
                        .text_color(theme.colors.error_foreground)
                        .child(error.clone()),
                )
                .child(
                    outline("plugins-retry", strings::RETRY, self.busy)
                        .on_click(cx.listener(|this, _, _, cx| this.fetch(cx))),
                ),
            None if self.list.plugins.is_empty() => div()
                .py_6()
                .text_xs()
                .text_center()
                .text_color(muted)
                .child(strings::EMPTY.replace("{dir}", dir)),
            None => v_flex().gap_2().children(
                self.list
                    .plugins
                    .iter()
                    .map(|plugin| self.render_plugin(plugin, &theme, cx))
                    .collect::<Vec<_>>(),
            ),
        };
        let most = window.viewport_size().height * 0.82;
        v_flex()
            .id("plugins-manager")
            .max_h(most)
            .overflow_y_scroll()
            .p_4()
            .gap_3p5()
            .child(header)
            .child(install)
            .child(body)
    }
}
