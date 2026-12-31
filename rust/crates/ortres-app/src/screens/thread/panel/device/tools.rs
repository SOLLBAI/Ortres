//! The tools of the open device: what the server can change on it (`DeviceToolsPanel.tsx`).

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::super::shared::tool_button;
use super::model::Device;
use super::strings;
use super::view::DeviceView;
use crate::theme::Theme;
use crate::ui::input::{InputFont, input_state};
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Choice, InputField, InputSize, Spinner, Switch,
};

/// What the fields of the panel hold; it lasts while the panel is open.
pub struct Tools {
    url: Entity<InputState>,
    launch: Entity<InputState>,
    push: Entity<InputState>,
    latitude: Entity<InputState>,
    longitude: Entity<InputState>,
    app_id: Entity<InputState>,
    permission: SharedString,
    _events: Vec<Subscription>,
}

/// The fields that Enter sends.
#[derive(Clone, Copy)]
enum Field {
    Url,
    Launch,
    Push,
}

impl Tools {
    pub fn new(window: &mut Window, cx: &mut Context<DeviceView>) -> Self {
        let url = input_state(window, cx, strings::URL_HINT);
        let launch = input_state(window, cx, strings::BUNDLE_HINT);
        let push = input_state(window, cx, strings::ALERT_HINT);
        let events = [
            (&url, Field::Url),
            (&launch, Field::Launch),
            (&push, Field::Push),
        ]
        .map(|(state, field)| {
            cx.subscribe_in(state, window, move |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_field(field, window, cx);
                }
            })
        });
        Self {
            url,
            launch,
            push,
            latitude: input_state(window, cx, strings::LATITUDE),
            longitude: input_state(window, cx, strings::LONGITUDE),
            app_id: input_state(window, cx, strings::APP_ID),
            permission: "camera".into(),
            _events: events.into(),
        }
    }
}

/// A latitude and longitude the server takes.
pub fn coordinates(latitude: &str, longitude: &str) -> Option<(f64, f64)> {
    let read = |text: &str, limit: f64| {
        let number = text.trim().parse::<f64>().ok()?;
        (number.abs() <= limit).then_some(number)
    };
    Some((read(latitude, 90.)?, read(longitude, 180.)?))
}

fn section(title: &'static str, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .border_b_1()
        .border_color(theme.colors.border)
        .px_3()
        .py(px(10.))
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.colors.muted_foreground)
                .child(title),
        )
}

fn row(label: &'static str, control: impl IntoElement, theme: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .min_h(px(28.))
        .child(
            div()
                .flex_none()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(label),
        )
        .child(control)
}

fn action(id: &'static str, label: &'static str, disabled: bool) -> Button {
    Button::new(id)
        .label(label)
        .size(ButtonSize::Xs)
        .variant(ButtonVariant::Outline)
        .disabled(disabled)
}

fn field(id: &'static str, state: &Entity<InputState>, disabled: bool) -> InputField {
    InputField::new(id, state.clone())
        .size(InputSize::Compact)
        .font(InputFont::Mono)
        .disabled(disabled)
}

impl DeviceView {
    pub(super) fn toggle_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tools = match self.tools {
            Some(_) => None,
            None => Some(Tools::new(window, cx)),
        };
        self.sync_extras(cx);
        cx.notify();
    }

    fn submit_field(&mut self, which: Field, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tools) = &self.tools else {
            return;
        };
        let state = match which {
            Field::Url => &tools.url,
            Field::Launch => &tools.launch,
            Field::Push => &tools.push,
        }
        .clone();
        let value = state.read(cx).value().trim().to_owned();
        if value.is_empty() {
            return;
        }
        let action = match which {
            Field::Url => json!({ "type": "openUrl", "url": value }),
            Field::Launch => json!({ "type": "launchApp", "appId": value }),
            Field::Push => {
                let Some(app) = &self.settings.foreground else {
                    return;
                };
                json!({ "type": "sendPush", "appId": app, "payload": value })
            }
        };
        self.run(action, Some((state, window.window_handle())), cx);
    }

    fn submit_row(
        &self,
        ids: (&'static str, &'static str),
        label: &'static str,
        state: &Entity<InputState>,
        which: Field,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let empty = state.read(cx).value().trim().is_empty();
        div()
            .flex()
            .gap(px(6.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(field(ids.0, state, disabled)),
            )
            .child(action(ids.1, label, disabled || empty).on_click(
                cx.listener(move |this, _, window, cx| this.submit_field(which, window, cx)),
            ))
    }

    fn switch_row(
        &self,
        setting: &'static str,
        label: &'static str,
        disabled: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let checked = self.settings.all.get(setting).and_then(Value::as_bool);
        let view = cx.entity();
        let control = Switch::new(setting)
            .checked(checked.unwrap_or(false))
            .disabled(disabled || checked.is_none())
            .aria_label(label)
            .on_change(move |on, _, cx| {
                let action = json!({ "type": "setToggle", "setting": setting, "value": *on });
                view.update(cx, |this, cx| this.run(action, None, cx));
            });
        row(label, control, theme)
    }

    /// A list of the values of one setting.
    fn choice_row(
        &self,
        (id, label, kind): (&'static str, &'static str, &'static str),
        value: Option<&str>,
        options: &'static [(&'static str, &'static str)],
        disabled: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let view = cx.entity();
        let control = Choice::new(id, value.unwrap_or(strings::UNKNOWN).to_owned())
            .options(options.iter().copied())
            .disabled(disabled)
            .aria_label(label)
            .on_pick(move |value, _, cx| {
                let action = json!({ "type": kind, "value": value.as_ref() });
                view.update(cx, |this, cx| this.run(action, None, cx));
            });
        row(label, control, theme)
    }

    /// Two buttons, the one of the current value filled.
    fn pair_row(
        &self,
        (label, setting, kind): (&'static str, &'static str, &'static str),
        options: [(&'static str, &'static str); 2],
        disabled: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let held = self.settings.all.get(setting).and_then(Value::as_str);
        let buttons = options.map(|(value, words)| {
            let variant = if held == Some(value) {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Outline
            };
            Button::new(format!("device-{setting}-{value}"))
                .label(words)
                .size(ButtonSize::Xs)
                .variant(variant)
                .disabled(disabled || held.is_none())
                .on_click(cx.listener(move |this, _, _, cx| this.act(kind, value, cx)))
        });
        row(label, div().flex().gap_1().children(buttons), theme)
    }

    fn location(&self, ios: bool, disabled: bool, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let Some(tools) = &self.tools else {
            return div();
        };
        let (latitude, longitude) = (tools.latitude.clone(), tools.longitude.clone());
        let place = coordinates(&latitude.read(cx).value(), &longitude.read(cx).value());
        let view = cx.entity();
        let fields = (latitude.clone(), longitude.clone());
        let preset = Choice::new("device-location-preset", strings::PRESET)
            .options(strings::PLACES.iter().map(|(name, _, _)| (*name, *name)))
            .disabled(disabled)
            .aria_label(strings::LOCATION_PRESET)
            .on_pick(move |name, window, cx| {
                let Some((_, north, east)) = strings::PLACES
                    .iter()
                    .find(|(held, _, _)| *held == name.as_ref())
                else {
                    return;
                };
                let (north, east) = (*north, *east);
                fields.0.update(cx, |input, cx| {
                    input.set_value(north.to_string(), window, cx);
                });
                fields.1.update(cx, |input, cx| {
                    input.set_value(east.to_string(), window, cx);
                });
                view.update(cx, |this, cx| this.set_location(north, east, cx));
            });
        let clear = ios.then(|| {
            let fields = (latitude.clone(), longitude.clone());
            Button::new("device-location-clear")
                .label(strings::CLEAR)
                .size(ButtonSize::Xs)
                .variant(ButtonVariant::Ghost)
                .disabled(disabled)
                .on_click(cx.listener(move |this, _, window, cx| {
                    fields
                        .0
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    fields
                        .1
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    this.run(json!({ "type": "clearLocation" }), None, cx);
                }))
        });
        section(strings::LOCATION, theme)
            .child(
                div()
                    .flex()
                    .gap(px(6.))
                    .child(div().flex_1().min_w_0().child(field(
                        "device-latitude",
                        &latitude,
                        disabled,
                    )))
                    .child(div().flex_1().min_w_0().child(field(
                        "device-longitude",
                        &longitude,
                        disabled,
                    ))),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(preset)
                    .child(
                        action(
                            "device-location-set",
                            strings::SET,
                            disabled || place.is_none(),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some((north, east)) = place {
                                this.set_location(north, east, cx);
                            }
                        })),
                    )
                    .children(clear),
            )
    }

    fn set_location(&mut self, latitude: f64, longitude: f64, cx: &mut Context<Self>) {
        let action = json!({ "type": "setLocation", "latitude": latitude, "longitude": longitude });
        self.run(action, None, cx);
    }

    fn permissions(&self, ios: bool, disabled: bool, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let Some(tools) = &self.tools else {
            return div();
        };
        let written = tools.app_id.read(cx).value().trim().to_owned();
        let app = if written.is_empty() {
            self.settings.foreground.clone()
        } else {
            Some(written)
        };
        let permission = tools.permission.clone();
        let view = cx.entity();
        let options = if ios {
            strings::IOS_PERMISSIONS
        } else {
            strings::ANDROID_PERMISSIONS
        };
        let choice = Choice::new("device-permission", permission.clone())
            .options(options.iter().copied())
            .disabled(disabled)
            .aria_label(strings::PERMISSION)
            .on_pick(move |value, _, cx| {
                view.update(cx, |this, cx| {
                    if let Some(tools) = &mut this.tools {
                        tools.permission = value.clone();
                        cx.notify();
                    }
                });
            });
        let decisions = [
            ("device-grant", strings::GRANT, "grant"),
            ("device-revoke", strings::REVOKE, "revoke"),
            ("device-reset", strings::RESET, "reset"),
        ];
        let buttons = decisions
            .into_iter()
            .filter(|(_, _, decision)| ios || *decision != "reset")
            .map(|(id, words, decision)| {
                let (app, permission) = (app.clone(), permission.clone());
                action(id, words, disabled || app.is_none()).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let action = json!({
                            "type": "setPermission",
                            "appId": app,
                            "permission": permission.as_ref(),
                            "decision": decision,
                        });
                        this.run(action, None, cx);
                    },
                ))
            })
            .collect::<Vec<_>>();
        section(strings::PERMISSIONS, theme)
            .child(field("device-app-id", &tools.app_id, disabled))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(choice)
                    .children(buttons),
            )
    }

    pub(super) fn render_tools(
        &self,
        device: &Device,
        theme: &Theme,
        beside: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let tools = self.tools.as_ref()?;
        let ios = device.ios;
        let disabled = self.acting || !self.settings.loaded;
        let muted = theme.colors.muted_foreground;
        let foreground = self.settings.foreground.clone();

        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(px(36.))
            .px_3()
            .border_b_1()
            .border_color(theme.colors.border)
            .child(div().font_weight(FontWeight::MEDIUM).child(strings::TOOLS))
            .children(self.acting.then(|| Spinner::new("device-tools-spinner")))
            .child(div().flex_1())
            .child(
                tool_button(
                    "device-tools-close",
                    AssetIcon::X,
                    strings::CLOSE_TOOLS,
                    false,
                )
                .on_click(cx.listener(|this, _, window, cx| this.toggle_tools(window, cx))),
            );

        let relaunch = foreground.clone().map(|app| {
            let buttons = [
                ("device-terminate", strings::TERMINATE, "terminateApp"),
                ("device-relaunch", strings::RELAUNCH, "launchApp"),
            ]
            .map(|(id, words, kind)| {
                let app = app.clone();
                action(id, words, disabled).on_click(cx.listener(move |this, _, _, cx| {
                    this.run(json!({ "type": kind, "appId": app }), None, cx);
                }))
            });
            div().flex().gap(px(6.)).children(buttons)
        });
        let diagnostics = self
            .state
            .as_ref()
            .and_then(|state| state.diagnostics(&device.host_id))
            .map(|detail| {
                section(strings::HOST_DIAGNOSTICS, theme)
                    .child(div().text_xs().text_color(muted).child(detail.to_owned()))
            });
        // The frames lie over the picture, which only a simulator has here.
        let accessibility = ios.then(|| {
            let view = cx.entity();
            let overlay = Switch::new("device-overlay")
                .checked(self.extras.overlay)
                .aria_label(strings::OVERLAY)
                .on_change(move |on, _, cx| {
                    let on = *on;
                    view.update(cx, |this, cx| {
                        this.extras.overlay = on;
                        this.sync_extras(cx);
                        cx.notify();
                    });
                });
            section(strings::ACCESSIBILITY, theme).child(row(strings::OVERLAY, overlay, theme))
        });

        let app = section(strings::APP, theme)
            .child(row(
                strings::FOREGROUND,
                div()
                    .truncate()
                    .font_family(theme.typography.code_font_family.clone())
                    .text_xs()
                    .child(foreground.clone().unwrap_or_else(|| "-".to_owned())),
                theme,
            ))
            .children(relaunch)
            .child(self.submit_row(
                ("device-url", "device-open-url"),
                strings::OPEN,
                &tools.url,
                Field::Url,
                disabled,
                cx,
            ))
            .child(self.submit_row(
                ("device-launch-id", "device-launch"),
                strings::LAUNCH,
                &tools.launch,
                Field::Launch,
                disabled,
                cx,
            ));

        let title = if ios {
            strings::SIMULATOR
        } else {
            strings::EMULATOR
        };
        let mut simulator = section(title, theme)
            .child(self.pair_row(
                (strings::APPEARANCE, "appearance", "setAppearance"),
                [("light", strings::LIGHT), ("dark", strings::DARK)],
                disabled,
                theme,
                cx,
            ))
            .child(self.choice_row(
                (
                    "device-tools-text-size",
                    strings::TEXT_SIZE_ROW,
                    "setTextSize",
                ),
                self.settings.text_size.as_deref(),
                &strings::TEXT_SIZES,
                disabled,
                theme,
                cx,
            ));
        simulator = if ios {
            let filter = self.settings.all.get("colorFilter").and_then(Value::as_str);
            simulator
                .child(self.pair_row(
                    (strings::LIQUID_GLASS, "liquidGlass", "setLiquidGlass"),
                    [("clear", strings::GLASS_CLEAR), ("tinted", strings::TINTED)],
                    disabled,
                    theme,
                    cx,
                ))
                .child(self.choice_row(
                    (
                        "device-color-filter",
                        strings::COLOR_FILTER,
                        "setColorFilter",
                    ),
                    filter,
                    &strings::COLOR_FILTERS,
                    disabled,
                    theme,
                    cx,
                ))
        } else {
            simulator.child(self.choice_row(
                (
                    "device-orientation",
                    strings::ORIENTATION_ROW,
                    "setOrientation",
                ),
                Some(strings::ROTATE_TO),
                &strings::ORIENTATIONS,
                disabled,
                theme,
                cx,
            ))
        };
        let switches: &[(&'static str, &'static str)] = if ios {
            &strings::IOS_SWITCHES
        } else {
            &strings::ANDROID_SWITCHES
        };
        for &(setting, label) in switches {
            simulator = simulator.child(self.switch_row(setting, label, disabled, theme, cx));
        }

        let push = ios.then(|| {
            let none = foreground.is_none();
            section(strings::PUSH, theme)
                .child(self.submit_row(
                    ("device-push", "device-push-send"),
                    strings::SEND,
                    &tools.push,
                    Field::Push,
                    disabled || none,
                    cx,
                ))
                .children(none.then(|| {
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(strings::OPEN_APP_FIRST)
                }))
        });

        let reading = (!self.settings.loaded && self.error.is_none()).then(|| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .p_3()
                .text_xs()
                .text_color(muted)
                .child(Spinner::new("device-tools-reading"))
                .child(strings::READING)
        });

        Some(
            div()
                .id("device-tools")
                .role(Role::Group)
                .aria_label(strings::TOOLS)
                .occlude()
                .map(|panel| {
                    if beside {
                        panel.flex_none()
                    } else {
                        panel.absolute().top_0().bottom_0().right_0().shadow_lg()
                    }
                })
                .w(px(288.))
                .max_w_full()
                .flex()
                .flex_col()
                .bg(theme.colors.background)
                .border_l_1()
                .border_color(theme.colors.border)
                .text_sm()
                .child(header)
                .child(
                    div()
                        .id("device-tools-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(reading)
                        .children(diagnostics)
                        .child(app)
                        .child(simulator)
                        .children(accessibility)
                        .child(self.location(ios, disabled, theme, cx))
                        .child(self.permissions(ios, disabled, theme, cx))
                        .children(push)
                        .children(ios.then(|| self.event_log(theme, cx))),
                )
                .into_any_element(),
        )
    }
}
