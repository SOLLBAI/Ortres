//! "Publish repository": pick a host, name the repository, see the result
//! (`PublishRepositoryDialog` in `GitActionsControl.tsx`).

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::checkout::Checkout;
use super::rules::{HOSTS, Host};
use super::strings;
use crate::live::commands::reason;
use crate::live::{self, Live};
use crate::shell::navigate;
use crate::theme::Theme;
use crate::ui::input::input_state;
use crate::ui::{
    Alert, AlertVariant, Button, ButtonSize, ButtonVariant, InputField, SegmentedTab,
    SegmentedTabs, Spinner,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Provider,
    Repository,
    Summary,
}

/// Whether a host can be published to, and what is missing (`getPublishProviderReadiness`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Ready {
    Yes,
    No(String),
}

pub(super) fn readiness(discovery: &Value, kind: &str) -> Ready {
    let Some(found) = provider(discovery, kind) else {
        return Ready::No(strings::PROVIDER_UNKNOWN.to_owned());
    };
    let text = |path: &str| found.pointer(path).and_then(Value::as_str);
    if text("/status") != Some("available") {
        return Ready::No(text("/installHint").unwrap_or_default().to_owned());
    }
    if text("/auth/status") == Some("unauthenticated") {
        let label = text("/label").unwrap_or(kind);
        return Ready::No(match option(found.pointer("/auth/detail")) {
            Some(detail) => detail.to_owned(),
            None => strings::PROVIDER_SIGNED_OUT.replace("{provider}", label),
        });
    }
    Ready::Yes
}

fn provider<'a>(discovery: &'a Value, kind: &str) -> Option<&'a Value> {
    let all = discovery.get("sourceControlProviders")?.as_array()?;
    let named = |it: &&Value| it.get("kind").and_then(Value::as_str) == Some(kind);
    all.iter().find(named)
}

/// Effect's `Option` on the wire.
fn option(value: Option<&Value>) -> Option<&str> {
    value?.get("value")?.as_str()
}

/// The hosts that Settings offers, those ready first.
pub(super) fn offered(settings: Option<&Value>, discovery: &Value) -> Vec<&'static Host> {
    let offered = settings.and_then(|settings| settings.get("offeredSourceControlProviders"));
    let mut hosts: Vec<&Host> = HOSTS
        .iter()
        .filter(|host| {
            offered
                .and_then(|offered| offered.get(host.kind)?.as_bool())
                .unwrap_or(host.kind == HOSTS[0].kind)
        })
        .collect();
    hosts.sort_by_key(|host| {
        let ready = readiness(discovery, host.kind) == Ready::Yes;
        (!ready, host.label.to_lowercase())
    });
    hosts
}

/// `owner/name`, both parts there.
pub(super) fn is_repository(path: &str) -> bool {
    path.trim()
        .split_once('/')
        .is_some_and(|(owner, name)| !owner.trim().is_empty() && !name.trim().is_empty())
}

pub struct PublishDialog {
    checkout: Entity<Checkout>,
    /// What the server knows about its hosts; `None` while it looks.
    discovery: Option<Value>,
    settings: Option<Value>,
    step: Step,
    host: Option<&'static str>,
    repository: Entity<InputState>,
    /// The text put in for the user, which another host may replace.
    prefilled: String,
    public: bool,
    advanced: bool,
    remote: Entity<InputState>,
    https: bool,
    busy: bool,
    error: Option<String>,
    result: Option<Value>,
    _typed: Vec<Subscription>,
}

impl PublishDialog {
    pub fn open(checkout: Entity<Checkout>, window: &mut Window, cx: &mut App) {
        let body = cx.new(|cx| Self::new(checkout, window, cx));
        body.update(cx, |_, cx| {
            live::call(
                cx,
                "server.discoverSourceControl",
                json!({}),
                |this, answer, cx| {
                    match answer {
                        Ok(found) => this.discovery = Some(found),
                        Err(error) => {
                            this.discovery = Some(Value::Null);
                            this.error = Some(reason(&error));
                        }
                    }
                    cx.notify();
                },
            );
        });
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title(strings::PUBLISH)
                .w(px(560.))
                .child(body.clone())
        });
    }

    fn new(checkout: Entity<Checkout>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let repository = input_state(window, cx, HOSTS[0].path_hint);
        let remote = input_state(window, cx, "origin");
        remote.update(cx, |remote, cx| remote.set_value("origin", window, cx));
        let typed = cx.subscribe(&repository, |this, _, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { .. } => this.publish(cx),
            _ => cx.notify(),
        });
        let config = Live::get(cx).and_then(Live::server_config);
        Self {
            checkout,
            discovery: None,
            settings: config.and_then(|config| config.get("settings").cloned()),
            step: Step::Provider,
            host: None,
            repository,
            prefilled: String::new(),
            public: false,
            advanced: false,
            remote,
            https: false,
            busy: false,
            error: None,
            result: None,
            _typed: vec![typed],
        }
    }

    fn hosts(&self) -> Vec<&'static Host> {
        let found = self.discovery.as_ref().unwrap_or(&Value::Null);
        offered(self.settings.as_ref(), found)
    }

    fn is_ready(&self, kind: &str) -> bool {
        let found = self.discovery.as_ref();
        found.is_some_and(|found| readiness(found, kind) == Ready::Yes)
    }

    /// The host picked, or the first that can be used.
    fn current(&self) -> Option<&'static Host> {
        let mut ready = self
            .hosts()
            .into_iter()
            .filter(|host| self.is_ready(host.kind));
        let first = ready.next()?;
        if Some(first.kind) == self.host {
            return Some(first);
        }
        Some(
            ready
                .find(|host| Some(host.kind) == self.host)
                .unwrap_or(first),
        )
    }

    fn next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.current() else {
            return;
        };
        let account = self
            .discovery
            .as_ref()
            .and_then(|found| provider(found, host.kind))
            .and_then(|found| option(found.pointer("/auth/account")));
        let prefill = account.map(|it| format!("{it}/")).unwrap_or_default();
        self.repository.update(cx, |input, cx| {
            input.set_placeholder(host.path_hint, window, cx);
            if input.value().as_str() == self.prefilled {
                input.set_value(prefill.clone(), window, cx);
            }
            input.focus(window, cx);
        });
        self.prefilled = prefill;
        self.step = Step::Repository;
        cx.notify();
    }

    fn can_publish(&self, cx: &App) -> bool {
        !self.busy && self.current().is_some() && is_repository(&self.repository.read(cx).value())
    }

    fn publish(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.current().filter(|_| self.can_publish(cx)) else {
            return;
        };
        let remote = self.remote.read(cx).value().trim().to_owned();
        let request = json!({
            "cwd": self.checkout.read(cx).cwd(),
            "provider": host.kind,
            "repository": self.repository.read(cx).value().trim(),
            "visibility": if self.public { "public" } else { "private" },
            "remoteName": if remote.is_empty() { "origin" } else { &remote },
            "protocol": if self.https { "https" } else { "ssh" },
        });
        self.busy = true;
        self.error = None;
        cx.notify();
        let method = "sourceControl.publishRepository";
        live::call(cx, method, request, |this, answer, cx| {
            this.busy = false;
            match answer {
                Ok(result) => {
                    this.result = Some(result);
                    this.step = Step::Summary;
                    this.checkout
                        .update(cx, |checkout, cx| checkout.refresh(cx));
                }
                Err(error) => this.error = Some(reason(&error)),
            }
            cx.notify();
        });
    }

    fn card(
        &self,
        id: &'static str,
        title: &'static str,
        detail: Option<&'static str>,
        selected: bool,
        theme: &Theme,
    ) -> Stateful<Div> {
        let colors = &theme.colors;
        v_flex()
            .id(id)
            .role(Role::RadioButton)
            .aria_label(title)
            .aria_selected(selected)
            .tab_index(0)
            .flex_1()
            .min_w(px(180.))
            .px_3()
            .py_2()
            .rounded(theme.sizes.radius_lg)
            .border_1()
            .border_color(if selected {
                colors.primary
            } else {
                colors.border
            })
            .cursor_pointer()
            .hover(|card| card.bg(colors.muted))
            .focus_visible(|card| card.border_color(colors.ring))
            .child(title)
            .children(detail.map(|detail| {
                div()
                    .text_size(theme.typography.text_2xs)
                    .text_color(colors.muted_foreground)
                    .child(detail)
            }))
    }

    fn render_providers(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(found) = &self.discovery else {
            return Spinner::new("publish-discovery").into_any_element();
        };
        let current = self.current().map(|host| host.kind);
        let mut cards = h_flex().gap_2().flex_wrap();
        for host in self.hosts() {
            let card = match readiness(found, host.kind) {
                Ready::Yes => self
                    .card(
                        host.kind,
                        host.label,
                        None,
                        current == Some(host.kind),
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.host = Some(host.kind);
                        cx.notify();
                    }))
                    .into_any_element(),
                Ready::No(hint) => h_flex()
                    .flex_1()
                    .min_w(px(180.))
                    .px_3()
                    .py_2()
                    .gap_2()
                    .justify_between()
                    .rounded(theme.sizes.radius_lg)
                    .border_1()
                    .border_color(theme.colors.border)
                    .text_color(theme.colors.muted_foreground)
                    .child(host.label)
                    .child(
                        Button::new(format!("publish-setup-{}", host.kind))
                            .label(strings::SETUP_REQUIRED)
                            .variant(ButtonVariant::WarningOutline)
                            .size(ButtonSize::Micro)
                            .tooltip(hint)
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                                navigate("/settings/source-control", cx);
                            }),
                    )
                    .into_any_element(),
            };
            cards = cards.child(card);
        }
        v_flex()
            .gap_2()
            .child(strings::PROVIDER)
            .child(cards)
            .into_any_element()
    }

    fn render_repository(
        &self,
        host: &'static Host,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let signed_in = self
            .discovery
            .as_ref()
            .and_then(|found| provider(found, host.kind))
            .and_then(|found| option(found.pointer("/auth/host")));
        let address = host
            .address
            .or(signed_in)
            .unwrap_or(strings::YOUR_SERVER)
            .to_owned();
        let view = cx.entity();
        let advanced = self.advanced.then(|| {
            h_flex()
                .gap_4()
                .items_start()
                .child(
                    v_flex().flex_1().gap_1().child(strings::REMOTE_NAME).child(
                        InputField::new("publish-remote", self.remote.clone())
                            .aria_label(strings::REMOTE_NAME)
                            .disabled(self.busy),
                    ),
                )
                .child(
                    v_flex().gap_1().child(strings::PROTOCOL).child(
                        SegmentedTabs::new(
                            "publish-protocol",
                            vec![
                                SegmentedTab::new("ssh", "SSH"),
                                SegmentedTab::new("https", "HTTPS"),
                            ],
                            if self.https { "https" } else { "ssh" },
                        )
                        .aria_label(strings::PROTOCOL)
                        .on_change(move |value, _, cx| {
                            let https = value == "https";
                            view.update(cx, |this, cx| {
                                this.https = https;
                                cx.notify();
                            });
                        }),
                    ),
                )
        });
        v_flex()
            .gap_4()
            .child(
                v_flex().gap_1().child(strings::REPOSITORY).child(
                    h_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_color(theme.colors.muted_foreground)
                                .child(format!("{address}/")),
                        )
                        .child(
                            div().flex_1().child(
                                InputField::new("publish-repository", self.repository.clone())
                                    .aria_label(strings::REPOSITORY)
                                    .disabled(self.busy),
                            ),
                        ),
                ),
            )
            .child(
                v_flex().gap_1().child(strings::VISIBILITY).child(
                    h_flex()
                        .gap_2()
                        .child(
                            self.card(
                                "publish-private",
                                strings::PRIVATE,
                                Some(strings::PRIVATE_DETAIL),
                                !self.public,
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.public = false;
                                cx.notify();
                            })),
                        )
                        .child(
                            self.card(
                                "publish-public",
                                strings::PUBLIC,
                                Some(strings::PUBLIC_DETAIL),
                                self.public,
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.public = true;
                                cx.notify();
                            })),
                        ),
                ),
            )
            .child(
                h_flex().child(
                    Button::new("publish-advanced")
                        .icon(if self.advanced {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .label(strings::ADVANCED)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.advanced = !this.advanced;
                            cx.notify();
                        })),
                ),
            )
            .children(advanced)
            .when(self.busy, |body| {
                let text = strings::PUBLISHING.replace("{provider}", host.label);
                body.child(
                    h_flex()
                        .gap_2()
                        .child(Spinner::new("publish-busy"))
                        .child(text),
                )
            })
            .into_any_element()
    }

    fn render_summary(&self, theme: &Theme) -> Option<AnyElement> {
        let result = self.result.as_ref()?;
        let text = |path: &str| {
            let value = result.pointer(path).and_then(Value::as_str);
            value.unwrap_or_default().to_owned()
        };
        let label = self.current().map_or("", |host| host.label);
        let (title, detail) = if text("/status") == "pushed" {
            (strings::PUBLISHED, strings::PUBLISHED_DETAIL)
        } else {
            (strings::REPOSITORY_CREATED, strings::CREATED_DETAIL)
        };
        let detail = detail
            .replace("{branch}", &text("/branch"))
            .replace("{provider}", label)
            .replace("{remote}", &text("/remoteName"));
        let url = text("/repository/url");
        Some(
            v_flex()
                .gap_3()
                .items_center()
                .child(div().font_weight(FontWeight::MEDIUM).child(title))
                .child(
                    div()
                        .text_center()
                        .text_color(theme.colors.muted_foreground)
                        .child(detail),
                )
                .child(text("/repository/nameWithOwner"))
                .child(
                    Button::new("publish-open")
                        .label(strings::OPEN_ON.replace("{provider}", label))
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                )
                .into_any_element(),
        )
    }
}

impl Render for PublishDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let current = self.current();
        let body = match (self.step, current) {
            (Step::Repository, Some(host)) => Some(self.render_repository(host, &theme, cx)),
            (Step::Summary, _) => self.render_summary(&theme),
            _ => Some(self.render_providers(&theme, cx)),
        };
        let close = |id: &'static str, label: &'static str| {
            Button::new(id)
                .label(label)
                .variant(ButtonVariant::Outline)
                .on_click(|_, window, cx| window.close_dialog(cx))
        };
        let buttons = h_flex().gap_2().justify_end();
        let buttons = match self.step {
            Step::Provider => buttons
                .child(close("publish-cancel", strings::CANCEL))
                .child(
                    Button::new("publish-next")
                        .label(strings::NEXT)
                        .disabled(current.is_none())
                        .on_click(cx.listener(|this, _, window, cx| this.next(window, cx))),
                ),
            Step::Repository => buttons
                .child(
                    Button::new("publish-back")
                        .label(strings::BACK)
                        .variant(ButtonVariant::Outline)
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.step = Step::Provider;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("publish-now")
                        .label(if self.busy {
                            strings::PUBLISHING_NOW
                        } else {
                            strings::PUBLISH_NOW
                        })
                        .disabled(!self.can_publish(cx))
                        .on_click(cx.listener(|this, _, _, cx| this.publish(cx))),
                ),
            Step::Summary => buttons.child(close("publish-done", strings::DONE)),
        };
        v_flex()
            .gap_4()
            .text_size(theme.typography.interface_size)
            .child(
                div()
                    .text_color(theme.colors.muted_foreground)
                    .child(strings::PUBLISH_DETAIL),
            )
            .children(body)
            .children(self.error.clone().map(|error| {
                Alert::new("publish-error")
                    .variant(AlertVariant::Error)
                    .title(strings::PUBLISH_FAILED)
                    .description(error)
            }))
            .child(buttons)
    }
}
