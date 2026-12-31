//! The versions of this machine's device tools and what failed to start them
//! (`DeviceToolVersions.tsx`, `DeviceHostUpdates.tsx`).

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::popover::Popover;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::copy;
use super::view::DevicesScreen;
use crate::live;
use crate::live::commands::reason;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant};

/// One of the two tools a device host runs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Hub,
    Agent,
}

impl Tool {
    /// The name in the server's state and in `updateTool`.
    fn key(self) -> &'static str {
        match self {
            Self::Hub => "hub",
            Self::Agent => "agent",
        }
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn installed(version: &Value) -> impl Iterator<Item = &str> {
    let list = version.get("installedVersions").and_then(Value::as_array);
    list.into_iter().flatten().filter_map(Value::as_str)
}

/// The numbers of a version, so that 1.10 is later than 1.9.
fn order(version: &str) -> Vec<u64> {
    let numbers = version.split(|it: char| !it.is_ascii_digit());
    numbers.filter_map(|number| number.parse().ok()).collect()
}

/// What the button says: the running version, else the required one, else the latest installed.
pub fn version_label(tool: Option<&Value>) -> String {
    let Some(tool) = tool else {
        return copy::VERSION_UNKNOWN.to_owned();
    };
    let required = text(tool, "requiredVersion");
    let version = text(tool, "runningVersion")
        .or_else(|| required.filter(|required| installed(tool).any(|it| it == *required)))
        .or_else(|| installed(tool).max_by_key(|version| order(version)));
    version.map_or_else(
        || copy::NOT_INSTALLED.to_owned(),
        |version| format!("v{version}"),
    )
}

impl DevicesScreen {
    fn local_host(&self) -> Option<&Value> {
        let hosts = self.devices()?.get("hosts")?.as_array()?;
        hosts
            .iter()
            .find(|host| text(host, "kind") == Some("local"))
    }

    fn supports(&self, key: &str) -> bool {
        let flag = self.devices().and_then(|state| state.get(key));
        flag.and_then(Value::as_bool) == Some(true)
    }

    /// Runs `device.list` for an update, a check or a retry, one at a time.
    fn run_tools(&mut self, tool: Tool, payload: Value, cx: &mut Context<Self>) {
        if self.tool_pending {
            return;
        }
        self.tool_pending = true;
        self.tool_error = None;
        cx.notify();
        live::call(cx, "device.list", payload, move |this, result, cx| {
            this.tool_pending = false;
            if let Err(error) = result {
                this.tool_error = Some((tool, reason(&error)));
            }
            cx.notify();
        });
    }

    fn version_details(&self, tool: Tool, view: &Entity<Self>, theme: &Theme) -> Div {
        let muted = theme.colors.muted_foreground;
        let held = self
            .local_host()
            .and_then(|host| host.get("tools")?.get(tool.key()));
        let title = match tool {
            Tool::Hub => copy::DEVICE_HUB,
            Tool::Agent => copy::AGENT_DEVICE,
        };
        let line = |label: &'static str, value: String| {
            h_flex()
                .justify_between()
                .gap_6()
                .child(div().text_color(muted).child(label))
                .child(
                    div()
                        .font_family(theme.typography.code_font_family.clone())
                        .child(value),
                )
        };
        let details = match held {
            Some(held) => {
                let all: Vec<&str> = installed(held).collect();
                v_flex()
                    .gap_1()
                    .child(line(
                        copy::RUNNING,
                        text(held, "runningVersion")
                            .unwrap_or(copy::NOT_RUNNING)
                            .to_owned(),
                    ))
                    .child(line(
                        copy::REQUIRED,
                        text(held, "requiredVersion").unwrap_or_default().to_owned(),
                    ))
                    .child(line(
                        copy::INSTALLED,
                        if all.is_empty() {
                            copy::NONE.to_owned()
                        } else {
                            all.join(", ")
                        },
                    ))
            }
            None => v_flex().text_color(muted).child(copy::NOT_CHECKED),
        };
        let outdated = held.is_some_and(|held| {
            text(held, "requiredVersion")
                .is_some_and(|required| !installed(held).any(|it| it == required))
        });
        let action = |id: &'static str, words: &'static str, payload: Value| {
            let view = view.clone();
            Button::new(id)
                .label(words)
                .size(ButtonSize::Sm)
                .disabled(self.tool_pending)
                .on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| this.run_tools(tool, payload.clone(), cx));
                })
        };
        let update = (self.supports("supportsToolUpdate") && outdated).then(|| {
            action(
                "devices-tool-update",
                copy::UPDATE,
                json!({ "updateTool": tool.key() }),
            )
        });
        let check = self.supports("supportsToolInspection").then(|| {
            action(
                "devices-tool-check",
                copy::CHECK_VERSIONS,
                json!({ "inspectOnly": true }),
            )
            .variant(ButtonVariant::Outline)
        });
        let error = self
            .tool_error
            .as_ref()
            .filter(|(of, _)| *of == tool)
            .map(|(_, why)| {
                div()
                    .text_color(theme.colors.destructive)
                    .child(why.clone())
            });
        v_flex()
            .w(px(288.))
            .gap_3()
            .text_xs()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
            .child(details)
            .child(div().text_color(muted).child(copy::UPDATES_BY_ITSELF))
            .children(error)
            .child(h_flex().gap_2().children(update).children(check))
    }

    /// The line under a row of the page: the tool and its version, which opens the details.
    pub(super) fn versions(&self, tool: Tool, cx: &mut Context<Self>) -> Option<Div> {
        self.devices()?;
        let held = self
            .local_host()
            .and_then(|host| host.get("tools")?.get(tool.key()));
        let (id, name) = match tool {
            Tool::Hub => ("devices-hub-version", copy::HUB_LINE),
            Tool::Agent => ("devices-agent-version", copy::AGENT_LINE),
        };
        let view = cx.entity();
        let trigger = KitButton::new(id)
            .label(version_label(held))
            .ghost()
            .xsmall();
        Some(
            h_flex()
                .gap_1()
                .text_xs()
                .text_color(self.theme().colors.muted_foreground)
                .child(name)
                .child(
                    Popover::new(SharedString::from(format!("{id}-popover")))
                        .trigger(trigger)
                        .content(move |_, _, cx| {
                            let theme = Theme::installed(cx);
                            view.read(cx).version_details(tool, &view, theme)
                        }),
                ),
        )
    }

    /// Why this machine's device tools did not start, with the way to try again.
    pub(super) fn host_failure(&self, cx: &mut Context<Self>) -> Option<Div> {
        let host = self.local_host()?;
        let id = text(host, "id")?.to_owned();
        let status = self.devices()?.get("hostStatuses")?.get(&id)?;
        if text(status, "status") != Some("failed") {
            return None;
        }
        let why = text(status, "detail").unwrap_or(copy::COULD_NOT_START);
        let retry = self.supports("supportsHostRetry").then(|| {
            Button::new("devices-host-retry")
                .label(if self.tool_pending {
                    copy::RETRYING
                } else {
                    copy::RETRY
                })
                .size(ButtonSize::Xs)
                .variant(ButtonVariant::Outline)
                .disabled(self.tool_pending)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.run_tools(Tool::Hub, json!({ "retryHostId": id }), cx);
                }))
        });
        let theme = self.theme();
        Some(
            h_flex()
                .gap_3()
                .text_xs()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(theme.colors.destructive)
                        .child(why.to_owned()),
                )
                .when_some(retry, |line, retry| line.child(retry)),
        )
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn names_the_running_version_then_the_required_then_the_latest() {
        let tool = |running: Value, installed: Value| {
            json!({
                "requiredVersion": "1.2.0",
                "runningVersion": running,
                "installedVersions": installed,
            })
        };
        let running = tool(json!("1.1.0"), json!(["1.2.0"]));
        assert_eq!(version_label(Some(&running)), "v1.1.0");
        let required = tool(Value::Null, json!(["1.3.0", "1.2.0"]));
        assert_eq!(version_label(Some(&required)), "v1.2.0");
        let latest = tool(Value::Null, json!(["1.10.0", "1.9.0"]));
        assert_eq!(version_label(Some(&latest)), "v1.10.0");
        let none = tool(Value::Null, json!([]));
        assert_eq!(version_label(Some(&none)), "Not installed");
        assert_eq!(version_label(None), "Version unknown");
    }
}
